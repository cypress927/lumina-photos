use anyhow::Result;
use jieba_rs::Jieba;
use parking_lot::Mutex;
use std::path::Path;
use std::sync::Arc;
use tantivy::collector::TopDocs;
use tantivy::query::QueryParser;
use tantivy::schema::*;
use tantivy::tokenizer::{Token, TokenStream, Tokenizer};
use tantivy::{doc, Index, IndexReader, IndexWriter, ReloadPolicy, Term};

/// Pure-Rust Chinese + English tokenizer backed by Jieba (`cut_for_search`).
#[derive(Clone)]
struct JiebaTokenizer {
    jieba: Arc<Jieba>,
}

struct JiebaTokenStream {
    tokens: Vec<Token>,
    index: usize,
}

impl TokenStream for JiebaTokenStream {
    fn advance(&mut self) -> bool {
        if self.index < self.tokens.len() {
            self.index += 1;
            true
        } else {
            false
        }
    }

    fn token(&self) -> &Token {
        &self.tokens[self.index - 1]
    }

    fn token_mut(&mut self) -> &mut Token {
        &mut self.tokens[self.index - 1]
    }
}

impl Tokenizer for JiebaTokenizer {
    type TokenStream<'a> = JiebaTokenStream;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Self::TokenStream<'a> {
        let mut tokens = Vec::new();
        let mut pos = 0usize;
        let words = self.jieba.cut_for_search(text, true);
        let mut byte_cursor = 0usize;

        for word in words {
            let w_start = byte_cursor.min(text.len());
            let w_end = (byte_cursor + word.len()).min(text.len());
            byte_cursor = w_end;

            // Split around ASCII punctuation (e.g. `OrderID:LUMINA-2026-OK` -> `orderid`, `lumina`, `2026`, `ok`)
            for sub in word.split(|c: char| c.is_ascii_punctuation() || c.is_whitespace()) {
                let trimmed = sub.trim();
                if trimmed.is_empty() {
                    continue;
                }
                tokens.push(Token {
                    offset_from: w_start,
                    offset_to: w_end,
                    position: pos,
                    text: trimmed.to_lowercase(),
                    position_length: 1,
                });
                pos += 1;
            }
        }

        JiebaTokenStream { tokens, index: 0 }
    }
}

pub struct FullTextDocument {
    pub photo_id: u64,
    pub ocr_text: String,
    pub location: String,
    pub tags: String,
    pub people: String,
    pub albums: String,
    pub filename: String,
    pub camera: String,
}

pub struct FullTextIndex {
    index: Index,
    reader: IndexReader,
    writer: Mutex<IndexWriter>,
    f_photo_id: Field,
    f_ocr: Field,
    f_location: Field,
    f_tags: Field,
    f_people: Field,
    f_albums: Field,
    f_filename: Field,
    f_camera: Field,
}

impl FullTextIndex {
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        std::fs::create_dir_all(dir.as_ref())?;

        let mut schema_builder = Schema::builder();
        let f_photo_id = schema_builder.add_u64_field("photo_id", INDEXED | STORED | FAST);

        let text_indexing = TextFieldIndexing::default()
            .set_tokenizer("jieba")
            .set_index_option(IndexRecordOption::WithFreqsAndPositions);
        let text_opts = TextOptions::default().set_indexing_options(text_indexing);

        let f_ocr = schema_builder.add_text_field("ocr", text_opts.clone());
        let f_location = schema_builder.add_text_field("location", text_opts.clone());
        let f_tags = schema_builder.add_text_field("tags", text_opts.clone());
        let f_people = schema_builder.add_text_field("people", text_opts.clone());
        let f_albums = schema_builder.add_text_field("albums", text_opts.clone());
        let f_filename = schema_builder.add_text_field("filename", text_opts.clone());
        let f_camera = schema_builder.add_text_field("camera", text_opts);

        let schema = schema_builder.build();
        let index = Index::open_or_create(tantivy::directory::MmapDirectory::open(dir)?, schema)?;

        let jieba = Arc::new(Jieba::new());
        index
            .tokenizers()
            .register("jieba", JiebaTokenizer { jieba });

        let writer = index.writer(32_000_000)?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;

        Ok(Self {
            index,
            reader,
            writer: Mutex::new(writer),
            f_photo_id,
            f_ocr,
            f_location,
            f_tags,
            f_people,
            f_albums,
            f_filename,
            f_camera,
        })
    }

    pub fn upsert(&self, doc_in: &FullTextDocument, commit: bool) -> Result<()> {
        let mut w = self.writer.lock();
        w.delete_term(Term::from_field_u64(self.f_photo_id, doc_in.photo_id));
        w.add_document(doc!(
            self.f_photo_id => doc_in.photo_id,
            self.f_ocr => doc_in.ocr_text.as_str(),
            self.f_location => doc_in.location.as_str(),
            self.f_tags => doc_in.tags.as_str(),
            self.f_people => doc_in.people.as_str(),
            self.f_albums => doc_in.albums.as_str(),
            self.f_filename => doc_in.filename.as_str(),
            self.f_camera => doc_in.camera.as_str(),
        ))?;
        if commit {
            w.commit()?;
            drop(w);
            self.reader.reload()?;
        }
        Ok(())
    }

    pub fn delete(&self, photo_id: u64) -> Result<()> {
        let mut w = self.writer.lock();
        w.delete_term(Term::from_field_u64(self.f_photo_id, photo_id));
        w.commit()?;
        drop(w);
        self.reader.reload()?;
        Ok(())
    }

    pub fn commit(&self) -> Result<()> {
        let mut w = self.writer.lock();
        w.commit()?;
        drop(w);
        self.reader.reload()?;
        Ok(())
    }

    pub fn search(&self, query_text: &str, ocr_only: bool, limit: usize) -> Result<Vec<(u64, f32)>> {
        let cleaned = query_text.trim();
        if cleaned.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }

        let searcher = self.reader.searcher();
        let fields = if ocr_only {
            vec![self.f_ocr]
        } else {
            vec![
                self.f_tags,
                self.f_people,
                self.f_location,
                self.f_ocr,
                self.f_albums,
                self.f_camera,
                self.f_filename,
            ]
        };

        let mut parser = QueryParser::for_index(&self.index, fields);
        if !ocr_only {
            parser.set_field_boost(self.f_tags, 3.0);
            parser.set_field_boost(self.f_people, 3.0);
            parser.set_field_boost(self.f_location, 2.5);
            parser.set_field_boost(self.f_ocr, 2.2);
            parser.set_field_boost(self.f_albums, 1.8);
            parser.set_field_boost(self.f_camera, 1.4);
            parser.set_field_boost(self.f_filename, 1.1);
        }

        let (query, _errs) = parser.parse_query_lenient(cleaned);
        let top_docs = searcher.search(&query, &TopDocs::with_limit(limit))?;

        let mut results = Vec::with_capacity(top_docs.len());
        for (score, doc_addr) in top_docs {
            let doc: TantivyDocument = searcher.doc(doc_addr)?;
            if let Some(id) = doc.get_first(self.f_photo_id).and_then(|v| v.as_u64()) {
                results.push((id, score));
            }
        }
        Ok(results)
    }
}

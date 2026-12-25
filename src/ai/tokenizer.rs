use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenizerKind {
    WordPiece,
    Unigram,
    Bpe,
}

/// Pure-Rust HuggingFace `tokenizer.json` implementation supporting:
/// - Real rank-based BPE merges + `▁` normalizer + `<0xXX>` byte fallback (SigLIP 2 / Gemma / CLIP)
/// - WordPiece (Chinese-CLIP / BERT)
/// - Unigram / SentencePiece (SigLIP v1 / XLM-R)
pub struct SimpleTokenizer {
    kind: TokenizerKind,
    vocab: HashMap<String, i64>,
    merges: HashMap<(String, String), usize>,
    bos_id: Option<i64>,
    eos_id: Option<i64>,
    pad_id: i64,
    unk_id: i64,
    max_len: usize,
    lowercase: bool,
    replace_space_with_sp: bool,
    byte_fallback: bool,
}

impl SimpleTokenizer {
    pub fn from_file(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read tokenizer {}", path.display()))?;
        let json: Value = serde_json::from_str(&raw)?;

        let model = json
            .get("model")
            .context("tokenizer.json missing `model` section")?;
        let model_type = model
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("BPE");

        let mut vocab: HashMap<String, i64> = HashMap::new();
        let mut merges: HashMap<(String, String), usize> = HashMap::new();

        let kind = match model_type {
            "WordPiece" => {
                if let Some(obj) = model.get("vocab").and_then(|v| v.as_object()) {
                    for (k, v) in obj {
                        if let Some(id) = v.as_i64() {
                            vocab.insert(k.clone(), id);
                        }
                    }
                }
                TokenizerKind::WordPiece
            }
            "Unigram" => {
                if let Some(arr) = model.get("vocab").and_then(|v| v.as_array()) {
                    for (idx, item) in arr.iter().enumerate() {
                        if let Some(tok) = item.get(0).and_then(|v| v.as_str()) {
                            vocab.insert(tok.to_string(), idx as i64);
                        }
                    }
                }
                TokenizerKind::Unigram
            }
            _ => {
                if let Some(obj) = model.get("vocab").and_then(|v| v.as_object()) {
                    vocab.reserve(obj.len());
                    for (k, v) in obj {
                        if let Some(id) = v.as_i64() {
                            vocab.insert(k.clone(), id);
                        }
                    }
                }
                if let Some(arr) = model.get("merges").and_then(|v| v.as_array()) {
                    merges.reserve(arr.len());
                    for (rank, entry) in arr.iter().enumerate() {
                        if let Some(pair) = entry.as_array() {
                            if pair.len() == 2 {
                                if let (Some(a), Some(b)) = (pair[0].as_str(), pair[1].as_str()) {
                                    merges.insert((a.to_string(), b.to_string()), rank);
                                }
                            }
                        } else if let Some(s) = entry.as_str() {
                            if let Some((a, b)) = s.split_once(' ') {
                                merges.insert((a.to_string(), b.to_string()), rank);
                            }
                        }
                    }
                }
                TokenizerKind::Bpe
            }
        };

        // Include added_tokens
        if let Some(added) = json.get("added_tokens").and_then(|v| v.as_array()) {
            for item in added {
                if let (Some(content), Some(id)) = (
                    item.get("content").and_then(|v| v.as_str()),
                    item.get("id").and_then(|v| v.as_i64()),
                ) {
                    vocab.insert(content.to_string(), id);
                }
            }
        }

        let find_any = |names: &[&str]| -> Option<i64> {
            names.iter().find_map(|n| vocab.get(*n).copied())
        };

        // Determine exact BOS/EOS from `post_processor.single` when present!
        let mut bos_id: Option<i64> = None;
        let mut eos_id: Option<i64> = None;
        if let Some(single) = json
            .get("post_processor")
            .and_then(|pp| pp.get("single"))
            .and_then(|v| v.as_array())
        {
            let mut seen_seq = false;
            for step in single {
                if step.get("Sequence").is_some() {
                    seen_seq = true;
                } else if let Some(st) = step.get("SpecialToken") {
                    if let Some(tok_name) = st.get("id").and_then(|v| v.as_str()) {
                        let resolved = json
                            .get("post_processor")
                            .and_then(|pp| pp.get("special_tokens"))
                            .and_then(|m| m.get(tok_name))
                            .and_then(|t| t.get("ids"))
                            .and_then(|ids| ids.get(0))
                            .and_then(|v| v.as_i64())
                            .or_else(|| vocab.get(tok_name).copied());
                        if !seen_seq {
                            bos_id = resolved;
                        } else {
                            eos_id = resolved;
                        }
                    }
                }
            }
        } else {
            bos_id = find_any(&["[CLS]", "<s>", "<|startoftext|>"]);
            eos_id = find_any(&["[SEP]", "</s>", "<|endoftext|>", "<eos>"]);
        }

        let pad_id = json
            .get("padding")
            .and_then(|p| p.get("pad_id"))
            .and_then(|v| v.as_i64())
            .or_else(|| find_any(&["<pad>", "[PAD]", "<|endoftext|>"]))
            .or(eos_id)
            .unwrap_or(0);
        let unk_id = find_any(&["<unk>", "[UNK]"]).unwrap_or(0);

        let max_len = json
            .get("padding")
            .and_then(|p| p.get("strategy"))
            .and_then(|s| s.get("Fixed"))
            .and_then(|v| v.as_u64())
            .or_else(|| {
                json.get("truncation")
                    .and_then(|t| t.get("max_length"))
                    .and_then(|v| v.as_u64())
            })
            .map(|v| v as usize)
            .unwrap_or_else(|| match kind {
                TokenizerKind::Unigram => 64,
                TokenizerKind::WordPiece => 52,
                TokenizerKind::Bpe => 77,
            });

        let normalizer_str = json
            .get("normalizer")
            .map(|v| v.to_string())
            .unwrap_or_default();
        let replace_space_with_sp = normalizer_str.contains('▁');
        let byte_fallback = model
            .get("byte_fallback")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
            || vocab.contains_key("<0x20>");

        let lowercase = json
            .get("normalizer")
            .and_then(|n| n.get("lowercase"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        Ok(Self {
            kind,
            vocab,
            merges,
            bos_id,
            eos_id,
            pad_id,
            unk_id,
            max_len,
            lowercase,
            replace_space_with_sp,
            byte_fallback,
        })
    }

    /// Encode text into `(input_ids, attention_mask)` padded/truncated to `max_len`.
    pub fn encode(&self, text: &str) -> (Vec<i64>, Vec<i64>) {
        let normalized = if self.lowercase {
            text.trim().to_lowercase()
        } else {
            text.trim().to_string()
        };

        let mut ids = Vec::with_capacity(self.max_len);
        if let Some(bos) = self.bos_id {
            ids.push(bos);
        }

        let body_ids = match self.kind {
            TokenizerKind::WordPiece => self.encode_wordpiece(&normalized),
            TokenizerKind::Unigram => self.encode_unigram(&normalized),
            TokenizerKind::Bpe => self.encode_bpe(&normalized),
        };

        let reserve_eos = usize::from(self.eos_id.is_some());
        for id in body_ids {
            if ids.len() + reserve_eos >= self.max_len {
                break;
            }
            ids.push(id);
        }
        if let Some(eos) = self.eos_id {
            if ids.len() < self.max_len {
                ids.push(eos);
            }
        }

        let real_len = ids.len();
        let mut mask = vec![1i64; real_len];
        while ids.len() < self.max_len {
            ids.push(self.pad_id);
            mask.push(0);
        }
        (ids, mask)
    }

    fn encode_bpe(&self, text: &str) -> Vec<i64> {
        if text.is_empty() {
            return Vec::new();
        }
        let prepared = if self.replace_space_with_sp {
            text.replace(' ', "▁")
        } else {
            text.to_string()
        };

        // If real BPE merges are loaded (SigLIP 2 / Gemma / OpenCLIP), run exact iterative BPE merges!
        if !self.merges.is_empty() {
            let mut out = Vec::new();
            // Split on whitespace if not already replaced by ▁
            let segments: Vec<&str> = if self.replace_space_with_sp {
                vec![prepared.as_str()]
            } else {
                prepared.split_whitespace().collect()
            };

            for seg in segments {
                let mut symbols: Vec<String> = seg.chars().map(|c| c.to_string()).collect();
                if symbols.len() >= 2 {
                    loop {
                        let mut best_rank = usize::MAX;
                        let mut best_pos = None;
                        for i in 0..symbols.len() - 1 {
                            let key = (symbols[i].clone(), symbols[i + 1].clone());
                            if let Some(&rank) = self.merges.get(&key) {
                                if rank < best_rank {
                                    best_rank = rank;
                                    best_pos = Some(i);
                                }
                            }
                        }
                        let Some(pos) = best_pos else {
                            break;
                        };
                        let merged = format!("{}{}", symbols[pos], symbols[pos + 1]);
                        symbols[pos] = merged;
                        symbols.remove(pos + 1);
                        if symbols.len() < 2 {
                            break;
                        }
                    }
                }
                for sym in symbols {
                    if let Some(&id) = self.vocab.get(&sym) {
                        out.push(id);
                    } else if self.byte_fallback {
                        for b in sym.as_bytes() {
                            let hex_tok = format!("<0x{b:02X}>");
                            out.push(self.vocab.get(&hex_tok).copied().unwrap_or(self.unk_id));
                        }
                    } else {
                        out.push(self.unk_id);
                    }
                }
            }
            return out;
        }

        // Fallback greedy longest match if merges absent
        let mut out = Vec::new();
        for (wi, word) in prepared.split_whitespace().enumerate() {
            let w_end = format!("{word}</w>");
            if let Some(&id) = self.vocab.get(&w_end) {
                out.push(id);
                continue;
            }
            let g_pref = if wi > 0 { format!("Ġ{word}") } else { word.to_string() };
            if let Some(&id) = self.vocab.get(&g_pref) {
                out.push(id);
                continue;
            }
            let chars: Vec<char> = word.chars().collect();
            let mut i = 0usize;
            while i < chars.len() {
                let mut matched = None;
                for end in (i + 1..=chars.len()).rev() {
                    let sub: String = chars[i..end].iter().collect();
                    if let Some(&id) = self.vocab.get(&sub) {
                        matched = Some((id, end));
                        break;
                    }
                }
                if let Some((id, next_i)) = matched {
                    out.push(id);
                    i = next_i;
                } else {
                    out.push(self.unk_id);
                    i += 1;
                }
            }
        }
        out
    }

    fn encode_wordpiece(&self, text: &str) -> Vec<i64> {
        let mut out = Vec::new();
        for piece in split_cjk_and_words(text) {
            if let Some(&id) = self.vocab.get(&piece) {
                out.push(id);
                continue;
            }
            let chars: Vec<char> = piece.chars().collect();
            let mut start = 0usize;
            while start < chars.len() {
                let mut end = chars.len();
                let mut matched = None;
                while start < end {
                    let sub: String = chars[start..end].iter().collect();
                    let cand = if start > 0 { format!("##{sub}") } else { sub };
                    if let Some(&id) = self.vocab.get(&cand) {
                        matched = Some((id, end));
                        break;
                    }
                    end -= 1;
                }
                if let Some((id, next_start)) = matched {
                    out.push(id);
                    start = next_start;
                } else {
                    out.push(self.unk_id);
                    start += 1;
                }
            }
        }
        out
    }

    fn encode_unigram(&self, text: &str) -> Vec<i64> {
        let sp = format!(
            "▁{}",
            text.split_whitespace().collect::<Vec<_>>().join("▁")
        );
        let chars: Vec<char> = sp.chars().collect();
        let mut out = Vec::new();
        let mut i = 0usize;
        while i < chars.len() {
            let max_end = (i + 16).min(chars.len());
            let mut matched = None;
            for end in (i + 1..=max_end).rev() {
                let sub: String = chars[i..end].iter().collect();
                if let Some(&id) = self.vocab.get(&sub) {
                    matched = Some((id, end));
                    break;
                }
            }
            if let Some((id, next_i)) = matched {
                out.push(id);
                i = next_i;
            } else {
                let mut bytes = [0u8; 4];
                let s = chars[i].encode_utf8(&mut bytes);
                for b in s.as_bytes() {
                    let hex_tok = format!("<0x{b:02X}>");
                    out.push(self.vocab.get(&hex_tok).copied().unwrap_or(self.unk_id));
                }
                i += 1;
            }
        }
        out
    }
}

fn split_cjk_and_words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if is_cjk(ch) {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            out.push(ch.to_string());
        } else if ch.is_whitespace() || ch.is_ascii_punctuation() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0xF900..=0xFAFF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
}

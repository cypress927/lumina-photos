use crate::ai::runtime::AiManager;
use crate::search::fulltext::{FullTextDocument, FullTextIndex};
use crate::search::geo::OfflineGeocoder;
use crate::search::query_parser::{parse_query, ParsedChip};
use crate::search::vector::VectorIndex;
use crate::storage::db::{Database, FilterCriteria, TimelineItem};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::time::Instant;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchRequest {
    #[serde(default)]
    pub q: String,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub offset: Option<usize>,
    #[serde(default)]
    pub date_from: Option<i64>,
    #[serde(default)]
    pub date_to: Option<i64>,
    #[serde(default)]
    pub media_type: Option<String>,
    #[serde(default)]
    pub orientation: Option<String>,
    #[serde(default)]
    pub favorite_only: Option<bool>,
    #[serde(default)]
    pub camera: Option<String>,
    #[serde(default)]
    pub lens: Option<String>,
    #[serde(default)]
    pub location: Option<String>,
    #[serde(default)]
    pub album_id: Option<i64>,
    #[serde(default)]
    pub person_ids: Option<Vec<i64>>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub bbox: Option<[f64; 4]>, // [min_lat, min_lon, max_lat, max_lon]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    #[serde(flatten)]
    pub item: TimelineItem,
    pub score: f32,
    pub match_reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResponse {
    pub total: usize,
    pub took_ms: u64,
    pub semantic_used: bool,
    pub chips: Vec<ParsedChip>,
    pub items: Vec<SearchHit>,
}

/// Unified Hybrid Search Engine combining:
/// 1. Exact SQLite RoaringBitmap structured pre-filtering
/// 2. Tantivy + Jieba Chinese/English full-text BM25 retrieval (OCR/location/tags/people/camera/filename)
/// 3. Million-scale quantized SIMD vector search (ONNX CLIP/SigLIP semantic embeddings)
/// 4. Reciprocal Rank Fusion (RRF) ranking with transparent match reasons
pub struct SearchEngine;

impl SearchEngine {
    pub fn execute(
        db: &Database,
        fulltext: &FullTextIndex,
        clip_vectors: &VectorIndex,
        geo: &OfflineGeocoder,
        ai: &AiManager,
        req: &SearchRequest,
    ) -> Result<SearchResponse> {
        let start = Instant::now();
        let limit = req.limit.unwrap_or(120).clamp(1, 500);
        let offset = req.offset.unwrap_or(0);

        let known_people = db.list_named_people().unwrap_or_default();
        let mut parsed = parse_query(&req.q, &known_people, geo.known_place_names());

        // Merge explicit UI filters onto parsed natural language filters
        Self::merge_explicit_filters(&mut parsed.filter, req);

        if !req.q.trim().is_empty() {
            let _ = db.record_search_history(&req.q);
        }

        let has_filter = parsed.filter.has_any_filter();
        let (allowed_bitmap, ordered_filtered_ids) = if has_filter {
            let (bm, ids) = db.query_filtered_bitmap(&parsed.filter)?;
            (Some(bm), Some(ids))
        } else {
            (None, None)
        };

        // Exclude negative text terms via Tantivy
        let mut excluded_ids: HashSet<u64> = HashSet::new();
        for neg in &parsed.exclude_terms {
            if let Ok(hits) = fulltext.search(neg, false, 2000) {
                for (id, _) in hits {
                    excluded_ids.insert(id);
                }
            }
        }

        let has_text_query = !parsed.fulltext_text.is_empty() || !parsed.semantic_text.is_empty();

        // Case A: Pure filter search (no free text) -> return chronological order instantaneously
        if !has_text_query {
            let all_ids: Vec<i64> = match ordered_filtered_ids {
                Some(ids) => ids
                    .into_iter()
                    .filter(|id| !excluded_ids.contains(&(*id as u64)))
                    .collect(),
                None => {
                    let (_, ids) = db.query_filtered_bitmap(&FilterCriteria::default())?;
                    ids.into_iter()
                        .filter(|id| !excluded_ids.contains(&(*id as u64)))
                        .collect()
                }
            };
            let total = all_ids.len();
            let page_ids: Vec<i64> = all_ids.into_iter().skip(offset).take(limit).collect();
            let items = db
                .get_photos_by_ids(&page_ids)?
                .into_iter()
                .map(|item| SearchHit {
                    item,
                    score: 1.0,
                    match_reasons: vec!["筛选匹配".to_string()],
                })
                .collect();

            return Ok(SearchResponse {
                total,
                took_ms: start.elapsed().as_millis() as u64,
                semantic_used: false,
                chips: parsed.chips,
                items,
            });
        }

        // Case B: Hybrid Search (Full-Text BM25 + CLIP Semantic Vector Search -> RRF Fusion)
        let mut rrf_scores: HashMap<u64, f32> = HashMap::new();
        let mut reasons: HashMap<u64, Vec<String>> = HashMap::new();
        let mut fulltext_matched_ids: HashSet<u64> = HashSet::new();
        const RRF_K: f32 = 45.0;

        // Branch 1: OCR-only or Full-text Tantivy search
        let ft_limit = (limit + offset + 300).min(2000);
        if let Some(ref ocr_q) = parsed.ocr_only_text {
            if let Ok(hits) = fulltext.search(ocr_q, true, ft_limit) {
                for (rank, (id, _score)) in hits.into_iter().enumerate() {
                    if excluded_ids.contains(&id) {
                        continue;
                    }
                    if let Some(ref bm) = allowed_bitmap {
                        if !bm.contains(id as u32) {
                            continue;
                        }
                    }
                    fulltext_matched_ids.insert(id);
                    *rrf_scores.entry(id).or_default() += 1.5 / (RRF_K + rank as f32 + 1.0);
                    reasons.entry(id).or_default().push("图内文字(OCR)".into());
                }
            }
        }

        if !parsed.fulltext_text.is_empty() {
            if let Ok(hits) = fulltext.search(&parsed.fulltext_text, false, ft_limit) {
                for (rank, (id, _score)) in hits.into_iter().enumerate() {
                    if excluded_ids.contains(&id) {
                        continue;
                    }
                    if let Some(ref bm) = allowed_bitmap {
                        if !bm.contains(id as u32) {
                            continue;
                        }
                    }
                    fulltext_matched_ids.insert(id);
                    *rrf_scores.entry(id).or_default() += 1.35 / (RRF_K + rank as f32 + 1.0);
                    let r = reasons.entry(id).or_default();
                    if !r.iter().any(|s| s == "文字/标签/地点") {
                        r.push("文字/标签/地点".into());
                    }
                }
            }
        }

        // Branch 2: Semantic Multimodal Vector Search (ONNX SigLIP 2 / CLIP)
        let mut semantic_used = false;
        if !parsed.semantic_text.is_empty() && !clip_vectors.is_empty() {
            if let Ok(Some(text_vec)) = ai.encode_text(&parsed.semantic_text) {
                semantic_used = true;
                let is_siglip = ai.is_siglip();
                // SigLIP 2 uses sigmoid loss with cosine range ~0.04..0.22 for matches; classic CLIP ~0.16..0.38
                let base_min = if is_siglip { 0.04 } else { 0.16 };
                let mut vec_hits = clip_vectors.search(
                    &text_vec,
                    (limit + offset + 300).min(1500),
                    allowed_bitmap.as_ref(),
                    base_min,
                );

                // Dampen dense-OCR documents/screenshots that had ZERO text match with the query
                // (prevents multilingual ViT typographic script bias from polluting scene searches!)
                if !vec_hits.is_empty() {
                    let cand_ids: Vec<u64> = vec_hits.iter().map(|m| m.id).collect();
                    if let Ok(dense_ocr) = db.find_dense_ocr_subset(&cand_ids, 20) {
                        if !dense_ocr.is_empty() {
                            for m in &mut vec_hits {
                                if dense_ocr.contains(&m.id) && !fulltext_matched_ids.contains(&m.id) {
                                    m.score *= 0.72;
                                }
                            }
                            vec_hits.sort_unstable_by(|a, b| {
                                b.score
                                    .partial_cmp(&a.score)
                                    .unwrap_or(std::cmp::Ordering::Equal)
                            });
                        }
                    }
                }

                let top_score = vec_hits.first().map(|m| m.score).unwrap_or(0.0);
                // Keep only genuinely relevant semantic matches relative to the best hit
                let dynamic_floor = if is_siglip {
                    (top_score * 0.62).max(base_min)
                } else {
                    (top_score * 0.72).max(base_min)
                };
                for (rank, m) in vec_hits.into_iter().enumerate() {
                    if m.score < dynamic_floor || excluded_ids.contains(&m.id) {
                        continue;
                    }
                    let contribution = (1.6 / (RRF_K + rank as f32 + 1.0)) + m.score * 0.12;
                    *rrf_scores.entry(m.id).or_default() += contribution;
                    let display_pct = if is_siglip {
                        // Calibrate SigLIP 2 cosine [0.04..0.18] -> intuitive [55%..99%]
                        ((m.score - 0.03) / 0.15 * 45.0 + 54.0).clamp(50.0, 99.0)
                    } else {
                        (m.score * 100.0).clamp(0.0, 99.0)
                    };
                    reasons
                        .entry(m.id)
                        .or_default()
                        .push(format!("AI语义 {:.0}%", display_pct));
                }
            }
        }

        let mut ranked: Vec<(u64, f32)> = rrf_scores.into_iter().collect();
        ranked.sort_unstable_by(|a, b| {
            b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal)
        });

        let total = ranked.len();
        let page: Vec<(u64, f32)> = ranked.into_iter().skip(offset).take(limit).collect();
        let page_ids: Vec<i64> = page.iter().map(|(id, _)| *id as i64).collect();
        let score_map: HashMap<i64, f32> = page.iter().map(|(id, sc)| (*id as i64, *sc)).collect();

        let items = db
            .get_photos_by_ids(&page_ids)?
            .into_iter()
            .map(|item| {
                let sc = score_map.get(&item.id).copied().unwrap_or(0.0);
                let rs = reasons.remove(&(item.id as u64)).unwrap_or_default();
                SearchHit {
                    item,
                    score: sc,
                    match_reasons: rs,
                }
            })
            .collect();

        Ok(SearchResponse {
            total,
            took_ms: start.elapsed().as_millis() as u64,
            semantic_used,
            chips: parsed.chips,
            items,
        })
    }

    fn merge_explicit_filters(f: &mut FilterCriteria, req: &SearchRequest) {
        if let Some(v) = req.date_from {
            f.date_from_ms = Some(v);
        }
        if let Some(v) = req.date_to {
            f.date_to_ms = Some(v);
        }
        if let Some(ref v) = req.media_type {
            if !v.is_empty() {
                f.media_type = Some(v.clone());
            }
        }
        if let Some(ref v) = req.orientation {
            if !v.is_empty() {
                f.orientation = Some(v.clone());
            }
        }
        if req.favorite_only.unwrap_or(false) {
            f.favorite_only = true;
        }
        if let Some(ref v) = req.camera {
            if !v.is_empty() {
                f.camera_like = Some(v.clone());
            }
        }
        if let Some(ref v) = req.lens {
            if !v.is_empty() {
                f.lens_like = Some(v.clone());
            }
        }
        if let Some(ref v) = req.location {
            if !v.is_empty() {
                f.location_like = Some(v.clone());
            }
        }
        if let Some(v) = req.album_id {
            f.album_id = Some(v);
        }
        if let Some(ref pids) = req.person_ids {
            for &pid in pids {
                if !f.person_ids.contains(&pid) {
                    f.person_ids.push(pid);
                }
            }
        }
        if let Some(ref tags) = req.tags {
            for t in tags {
                if !t.is_empty() && !f.tag_names.contains(t) {
                    f.tag_names.push(t.clone());
                }
            }
        }
        if let Some([min_lat, min_lon, max_lat, max_lon]) = req.bbox {
            f.bbox = Some((min_lat, min_lon, max_lat, max_lon));
        }
    }

    /// Rebuild/sync a single photo's full-text document in Tantivy from SQLite.
    pub fn sync_photo_fulltext(
        db: &Database,
        fulltext: &FullTextIndex,
        photo_id: i64,
        commit: bool,
    ) -> Result<()> {
        let Some(p) = db.get_photo(photo_id)? else {
            let _ = fulltext.delete(photo_id as u64);
            return Ok(());
        };
        if p.is_deleted {
            let _ = fulltext.delete(photo_id as u64);
            return Ok(());
        }
        let tags = db.get_photo_tags(photo_id).unwrap_or_default().join(" ");
        let albums = db
            .get_photo_albums(photo_id)
            .unwrap_or_default()
            .into_iter()
            .map(|(_, n)| n)
            .collect::<Vec<_>>()
            .join(" ");
        let people = db
            .get_photo_faces(photo_id)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|f| f.person_name)
            .collect::<Vec<_>>()
            .join(" ");

        let location = [
            p.country.as_deref().unwrap_or(""),
            p.admin1.as_deref().unwrap_or(""),
            p.city.as_deref().unwrap_or(""),
            p.location_name.as_deref().unwrap_or(""),
        ]
        .join(" ");

        let camera = [
            p.camera_make.as_deref().unwrap_or(""),
            p.camera_model.as_deref().unwrap_or(""),
            p.lens_model.as_deref().unwrap_or(""),
        ]
        .join(" ");

        let doc = FullTextDocument {
            photo_id: photo_id as u64,
            ocr_text: p.ocr_text.unwrap_or_default(),
            location,
            tags,
            people,
            albums,
            filename: p.filename,
            camera,
        };
        fulltext.upsert(&doc, commit)?;
        Ok(())
    }
}

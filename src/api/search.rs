use crate::ai::visual_embed::compute_visual_embedding;
use crate::search::engine::{SearchEngine, SearchHit, SearchRequest, SearchResponse};
use crate::state::AppState;
use crate::storage::db::{FilterCriteria, MapCluster, TimelineItem};
use axum::extract::{Multipart, Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Instant;

pub async fn hybrid_search(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SearchRequest>,
) -> Result<Json<SearchResponse>, (StatusCode, String)> {
    let st = Arc::clone(&state);
    let resp = tokio::task::spawn_blocking(move || {
        SearchEngine::execute(
            &st.db,
            &st.fulltext,
            &st.clip_vectors,
            &st.video_clip_vectors,
            &st.geocoder,
            &st.ai,
            &req,
        )
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(resp))
}

#[derive(Deserialize)]
pub struct SuggestQuery {
    #[serde(default)]
    pub q: String,
}

#[derive(Serialize)]
pub struct SuggestionItem {
    pub kind: String,
    pub label: String,
    pub query: String,
    pub count: Option<i64>,
    pub avatar_face_id: Option<i64>,
}

pub async fn suggest(
    State(state): State<Arc<AppState>>,
    Query(q): Query<SuggestQuery>,
) -> Result<Json<Vec<SuggestionItem>>, (StatusCode, String)> {
    let prefix = q.q.trim().to_string();
    let mut out = Vec::new();

    if let Ok(people) = state.db.list_people() {
        for p in people.into_iter().take(6) {
            if let Some(ref name) = p.name {
                if prefix.is_empty() || name.to_lowercase().contains(&prefix.to_lowercase()) {
                    out.push(SuggestionItem {
                        kind: "person".into(),
                        label: name.clone(),
                        query: format!("person:{name}"),
                        count: Some(p.photo_count),
                        avatar_face_id: p.cover_face_id,
                    });
                }
            }
        }
    }

    if let Ok(locs) = state.db.list_distinct_locations(&prefix, 5) {
        for (loc, cnt) in locs {
            out.push(SuggestionItem {
                kind: "location".into(),
                label: loc.clone(),
                query: format!("loc:{loc}"),
                count: Some(cnt),
                avatar_face_id: None,
            });
        }
    }

    if let Ok(tags) = state.db.list_tags() {
        for (tag, cnt) in tags
            .into_iter()
            .filter(|(t, _)| prefix.is_empty() || t.to_lowercase().contains(&prefix.to_lowercase()))
            .take(5)
        {
            out.push(SuggestionItem {
                kind: "tag".into(),
                label: format!("#{tag}"),
                query: format!("tag:{tag}"),
                count: Some(cnt),
                avatar_face_id: None,
            });
        }
    }

    if let Ok(cams) = state.db.list_distinct_cameras(&prefix, 4) {
        for (cam, cnt) in cams {
            out.push(SuggestionItem {
                kind: "camera".into(),
                label: cam.clone(),
                query: format!("camera:\"{cam}\""),
                count: Some(cnt),
                avatar_face_id: None,
            });
        }
    }

    if let Ok(hist) = state.db.get_search_history(&prefix, 5) {
        for h in hist {
            out.push(SuggestionItem {
                kind: "history".into(),
                label: h.clone(),
                query: h,
                count: None,
                avatar_face_id: None,
            });
        }
    }

    Ok(Json(out))
}

#[derive(Deserialize)]
pub struct SimilarQuery {
    pub limit: Option<usize>,
}

#[derive(Serialize)]
pub struct SimilarResp {
    pub source_engine: String,
    pub took_ms: u64,
    pub items: Vec<SearchHit>,
}

pub async fn find_similar(
    State(state): State<Arc<AppState>>,
    Path(photo_id): Path<i64>,
    Query(q): Query<SimilarQuery>,
) -> Result<Json<SimilarResp>, (StatusCode, String)> {
    let limit = q.limit.unwrap_or(40).clamp(1, 200);
    let st = Arc::clone(&state);

    let resp = tokio::task::spawn_blocking(move || -> anyhow::Result<SimilarResp> {
        let start = Instant::now();
        let (allowed, _) = st.db.query_filtered_bitmap(&FilterCriteria::default())?;

        // Prefer CLIP semantic similarity when indexed, otherwise fall back seamlessly to 256d visual similarity!
        let (engine_name, matches) = if let Some(vec) = st.clip_vectors.get_vector_f32(photo_id as u64) {
            (
                "clip",
                st.clip_vectors
                    .search(&vec, limit + 1, Some(&allowed), 0.35),
            )
        } else if let Some(vec) = st.visual_vectors.get_vector_f32(photo_id as u64) {
            (
                "visual",
                st.visual_vectors
                    .search(&vec, limit + 1, Some(&allowed), 0.55),
            )
        } else {
            ("none", Vec::new())
        };

        let filtered: Vec<_> = matches
            .into_iter()
            .filter(|m| m.id as i64 != photo_id)
            .take(limit)
            .collect();
        let ids: Vec<i64> = filtered.iter().map(|m| m.id as i64).collect();
        let scores: std::collections::HashMap<i64, f32> =
            filtered.iter().map(|m| (m.id as i64, m.score)).collect();

        let items = st
            .db
            .get_photos_by_ids(&ids)?
            .into_iter()
            .map(|item| {
                let sc = scores.get(&item.id).copied().unwrap_or(0.0);
                SearchHit {
                    item,
                    score: sc,
                    match_reasons: vec![format!(
                        "{}相似 {:.0}%",
                        if engine_name == "clip" { "语义" } else { "视觉" },
                        (sc * 100.0).clamp(0.0, 99.0)
                    )],
                    matched_timestamp_ms: None,
                }
            })
            .collect();

        Ok(SimilarResp {
            source_engine: engine_name.into(),
            took_ms: start.elapsed().as_millis() as u64,
            items,
        })
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(resp))
}

pub async fn search_by_image(
    State(state): State<Arc<AppState>>,
    mut multipart: Multipart,
) -> Result<Json<SimilarResp>, (StatusCode, String)> {
    let mut img_bytes = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
    {
        if field.name() == Some("file") {
            img_bytes = Some(
                field
                    .bytes()
                    .await
                    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?,
            );
            break;
        }
    }
    let bytes = img_bytes.ok_or_else(|| (StatusCode::BAD_REQUEST, "Missing `file` field".into()))?;
    let st = Arc::clone(&state);

    let resp = tokio::task::spawn_blocking(move || -> anyhow::Result<SimilarResp> {
        let start = Instant::now();
        let img = image::load_from_memory(&bytes)?;
        let (allowed, _) = st.db.query_filtered_bitmap(&FilterCriteria::default())?;

        let (engine_name, matches) = if !st.clip_vectors.is_empty() {
            if let Ok(Some(vec)) = st.ai.encode_image_clip(&img) {
                (
                    "clip",
                    st.clip_vectors.search(&vec, 60, Some(&allowed), 0.30),
                )
            } else {
                let vec = compute_visual_embedding(&img);
                (
                    "visual",
                    st.visual_vectors.search(&vec, 60, Some(&allowed), 0.50),
                )
            }
        } else {
            let vec = compute_visual_embedding(&img);
            (
                "visual",
                st.visual_vectors.search(&vec, 60, Some(&allowed), 0.50),
            )
        };

        let ids: Vec<i64> = matches.iter().map(|m| m.id as i64).collect();
        let scores: std::collections::HashMap<i64, f32> =
            matches.iter().map(|m| (m.id as i64, m.score)).collect();

        let items = st
            .db
            .get_photos_by_ids(&ids)?
            .into_iter()
            .map(|item| {
                let sc = scores.get(&item.id).copied().unwrap_or(0.0);
                SearchHit {
                    item,
                    score: sc,
                    match_reasons: vec![format!("以图搜图 {:.0}%", (sc * 100.0).clamp(0.0, 99.0))],
                    matched_timestamp_ms: None,
                }
            })
            .collect();

        Ok(SimilarResp {
            source_engine: engine_name.into(),
            took_ms: start.elapsed().as_millis() as u64,
            items,
        })
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(resp))
}

#[derive(Deserialize)]
pub struct DuplicatesQuery {
    pub threshold: Option<f32>,
}

#[derive(Serialize)]
pub struct DuplicateGroupResp {
    pub items: Vec<TimelineItem>,
}

pub async fn find_duplicates(
    State(state): State<Arc<AppState>>,
    Query(q): Query<DuplicatesQuery>,
) -> Result<Json<Vec<DuplicateGroupResp>>, (StatusCode, String)> {
    let thresh = q.threshold.unwrap_or(0.93).clamp(0.75, 0.995);
    let st = Arc::clone(&state);

    let groups = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<DuplicateGroupResp>> {
        let (allowed, _) = st.db.query_filtered_bitmap(&FilterCriteria::default())?;
        let raw_groups = st
            .visual_vectors
            .find_duplicate_groups(thresh, 60, Some(&allowed));
        let mut out = Vec::with_capacity(raw_groups.len());
        for g in raw_groups {
            let ids: Vec<i64> = g.into_iter().map(|v| v as i64).collect();
            let items = st.db.get_photos_by_ids(&ids)?;
            if items.len() >= 2 {
                out.push(DuplicateGroupResp { items });
            }
        }
        Ok(out)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(groups))
}

#[derive(Deserialize)]
pub struct MapClusterQuery {
    pub zoom: Option<i32>,
    pub min_lat: Option<f64>,
    pub min_lon: Option<f64>,
    pub max_lat: Option<f64>,
    pub max_lon: Option<f64>,
}

pub async fn map_clusters(
    State(state): State<Arc<AppState>>,
    Query(q): Query<MapClusterQuery>,
) -> Result<Json<Vec<MapCluster>>, (StatusCode, String)> {
    let bbox = match (q.min_lat, q.min_lon, q.max_lat, q.max_lon) {
        (Some(a), Some(b), Some(c), Some(d)) => Some((a, b, c, d)),
        _ => None,
    };
    let clusters = state
        .db
        .get_map_clusters(q.zoom.unwrap_or(3), bbox)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(clusters))
}

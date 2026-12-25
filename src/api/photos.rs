use crate::search::engine::SearchEngine;
use crate::state::AppState;
use crate::storage::db::{FaceRecord, PhotoRecord, TimeBucket, TimelineItem, VideoFrameRecord};
use crate::storage::pack::PackLocation;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::sync::Arc;

#[derive(Deserialize)]
pub struct BucketFilterQuery {
    #[serde(default)]
    pub favorite: bool,
    pub media_type: Option<String>,
    #[serde(default)]
    pub trash: bool,
    pub album_id: Option<i64>,
    pub person_id: Option<i64>,
}

pub async fn get_buckets(
    State(state): State<Arc<AppState>>,
    Query(q): Query<BucketFilterQuery>,
) -> Result<Json<Vec<TimeBucket>>, (StatusCode, String)> {
    let buckets = state
        .db
        .get_time_buckets(
            q.favorite,
            q.media_type.as_deref(),
            q.trash,
            q.album_id,
            q.person_id,
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(buckets))
}

pub async fn get_bucket_items(
    State(state): State<Arc<AppState>>,
    Path(month): Path<String>,
    Query(q): Query<BucketFilterQuery>,
) -> Result<Json<Vec<TimelineItem>>, (StatusCode, String)> {
    let items = state
        .db
        .get_bucket_items(
            &month,
            q.favorite,
            q.media_type.as_deref(),
            q.trash,
            q.album_id,
            q.person_id,
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(items))
}

#[derive(Serialize)]
pub struct PhotoDetailResp {
    #[serde(flatten)]
    pub photo: PhotoRecord,
    pub tags: Vec<String>,
    pub albums: Vec<(i64, String)>,
    pub faces: Vec<FaceRecord>,
    pub video_frames: Vec<VideoFrameRecord>,
}

pub async fn get_photo_detail(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<PhotoDetailResp>, (StatusCode, String)> {
    let photo = state
        .db
        .get_photo(id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Photo not found".into()))?;
    let tags = state.db.get_photo_tags(id).unwrap_or_default();
    let albums = state.db.get_photo_albums(id).unwrap_or_default();
    let faces = state.db.get_photo_faces(id).unwrap_or_default();
    let video_frames = if photo.media_type == "video" {
        state.db.get_video_frames(id).unwrap_or_default()
    } else {
        Vec::new()
    };
    Ok(Json(PhotoDetailResp {
        photo,
        tags,
        albums,
        faces,
        video_frames,
    }))
}

pub async fn get_photo_thumb(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Response, StatusCode> {
    let photo = state
        .db
        .get_photo(id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;

    let (Some(pid), Some(off), Some(len)) =
        (photo.thumb_pack_id, photo.thumb_offset, photo.thumb_len)
    else {
        return Err(StatusCode::NOT_FOUND);
    };

    let pack = Arc::clone(&state.thumb_pack);
    let data = tokio::task::spawn_blocking(move || {
        pack.read(PackLocation {
            pack_id: pid,
            offset: off,
            length: len,
        })
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .map_err(|_| StatusCode::NOT_FOUND)?;

    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/webp")
        .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
        .body(Body::from(data))
        .unwrap())
}

pub async fn get_photo_preview(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Response, StatusCode> {
    let photo = state
        .db
        .get_photo(id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;

    if let (Some(pid), Some(off), Some(len)) = (
        photo.preview_pack_id,
        photo.preview_offset,
        photo.preview_len,
    ) {
        let pack = Arc::clone(&state.preview_pack);
        if let Ok(Ok(data)) = tokio::task::spawn_blocking(move || {
            pack.read(PackLocation {
                pack_id: pid,
                offset: off,
                length: len,
            })
        })
        .await
        {
            return Ok(Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "image/webp")
                .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
                .body(Body::from(data))
                .unwrap());
        }
    }

    get_photo_thumb(State(state), Path(id)).await
}

pub async fn get_face_thumb(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Response, StatusCode> {
    let face = state
        .db
        .get_face(id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let (Some(pid), Some(off), Some(len)) =
        (face.thumb_pack_id, face.thumb_offset, face.thumb_len)
    else {
        return Err(StatusCode::NOT_FOUND);
    };
    let pack = Arc::clone(&state.face_pack);
    let data = tokio::task::spawn_blocking(move || {
        pack.read(PackLocation {
            pack_id: pid,
            offset: off,
            length: len,
        })
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .map_err(|_| StatusCode::NOT_FOUND)?;

    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/webp")
        .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
        .body(Body::from(data))
        .unwrap())
}

pub async fn get_video_frame_thumb(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Response, StatusCode> {
    let frame = state
        .db
        .get_video_frame(id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let (Some(pid), Some(off), Some(len)) =
        (frame.thumb_pack_id, frame.thumb_offset, frame.thumb_len)
    else {
        return Err(StatusCode::NOT_FOUND);
    };
    let pack = Arc::clone(&state.thumb_pack);
    let data = tokio::task::spawn_blocking(move || {
        pack.read(PackLocation {
            pack_id: pid,
            offset: off,
            length: len,
        })
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .map_err(|_| StatusCode::NOT_FOUND)?;

    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/webp")
        .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
        .body(Body::from(data))
        .unwrap())
}

/// Serve untouched original file with full HTTP Range (`206 Partial Content`) support for smooth video scrubbing!
pub async fn get_photo_original(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let photo = state
        .db
        .get_photo(id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;

    let path = state.cfg.resolve_original_path(&photo.orig_path);
    let meta = tokio::fs::metadata(&path)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    let total_len = meta.len();

    if let Some(range_hdr) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        if let Some((start, end)) = parse_byte_range(range_hdr, total_len) {
            let chunk_len = (end - start + 1).min(8 * 1024 * 1024);
            let actual_end = start + chunk_len - 1;
            let p_clone = path.clone();
            let buf = tokio::task::spawn_blocking(move || -> std::io::Result<Vec<u8>> {
                let mut f = std::fs::File::open(p_clone)?;
                f.seek(SeekFrom::Start(start))?;
                let mut b = vec![0u8; chunk_len as usize];
                f.read_exact(&mut b)?;
                Ok(b)
            })
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

            return Ok(Response::builder()
                .status(StatusCode::PARTIAL_CONTENT)
                .header(header::CONTENT_TYPE, &photo.mime_type)
                .header(header::ACCEPT_RANGES, "bytes")
                .header(
                    header::CONTENT_RANGE,
                    format!("bytes {start}-{actual_end}/{total_len}"),
                )
                .header(header::CONTENT_LENGTH, buf.len().to_string())
                .body(Body::from(buf))
                .unwrap());
        }
    }

    let data = tokio::fs::read(&path)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, &photo.mime_type)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "public, max-age=86400")
        .body(Body::from(data))
        .unwrap())
}

fn parse_byte_range(hdr: &str, total: u64) -> Option<(u64, u64)> {
    let spec = hdr.strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (s_str, e_str) = first.split_once('-')?;
    if total == 0 {
        return None;
    }
    let start: u64 = if s_str.is_empty() {
        let suffix: u64 = e_str.parse().ok()?;
        total.saturating_sub(suffix)
    } else {
        s_str.parse().ok()?
    };
    let end: u64 = if e_str.is_empty() || s_str.is_empty() {
        total - 1
    } else {
        e_str.parse::<u64>().ok()?.min(total - 1)
    };
    if start <= end && start < total {
        Some((start, end))
    } else {
        None
    }
}

// ---- Batch Operations ----

#[derive(Deserialize)]
pub struct BatchIdsReq {
    pub ids: Vec<i64>,
}

#[derive(Deserialize)]
pub struct BatchFavReq {
    pub ids: Vec<i64>,
    pub favorite: bool,
}

pub async fn batch_favorite(
    State(state): State<Arc<AppState>>,
    Json(req): Json<BatchFavReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let n = state
        .db
        .set_favorite(&req.ids, req.favorite)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({ "updated": n })))
}

pub async fn batch_soft_delete(
    State(state): State<Arc<AppState>>,
    Json(req): Json<BatchIdsReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let n = state
        .db
        .soft_delete(&req.ids)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    for &id in &req.ids {
        let _ = state.fulltext.delete(id as u64);
    }
    Ok(Json(serde_json::json!({ "deleted": n })))
}

pub async fn batch_restore(
    State(state): State<Arc<AppState>>,
    Json(req): Json<BatchIdsReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let n = state
        .db
        .restore_photos(&req.ids)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    for &id in &req.ids {
        let _ = SearchEngine::sync_photo_fulltext(&state.db, &state.fulltext, id, false);
    }
    let _ = state.fulltext.commit();
    Ok(Json(serde_json::json!({ "restored": n })))
}

pub async fn batch_permanent_delete(
    State(state): State<Arc<AppState>>,
    Json(req): Json<BatchIdsReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let vf_ids = state
        .db
        .list_video_frame_ids_for_photos(&req.ids)
        .unwrap_or_default();
    let paths = state
        .db
        .permanently_delete(&req.ids)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    for &id in &req.ids {
        let _ = state.fulltext.delete(id as u64);
        let _ = state.clip_vectors.remove(id as u64);
        let _ = state.visual_vectors.remove(id as u64);
    }
    for vfid in vf_ids {
        let _ = state.video_clip_vectors.remove(vfid as u64);
    }
    for rel in &paths {
        let _ = std::fs::remove_file(state.cfg.resolve_original_path(rel));
    }
    Ok(Json(serde_json::json!({ "removed": paths.len() })))
}

#[derive(Deserialize)]
pub struct BatchMetaReq {
    pub ids: Vec<i64>,
    pub taken_at: Option<i64>,
    pub gps_lat: Option<f64>,
    pub gps_lon: Option<f64>,
}

pub async fn batch_update_metadata(
    State(state): State<Arc<AppState>>,
    Json(req): Json<BatchMetaReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let gps = match (req.gps_lat, req.gps_lon) {
        (Some(lat), Some(lon)) => {
            let g = state.geocoder.reverse(lat, lon);
            Some((
                lat,
                lon,
                g.as_ref().map(|x| x.country.clone()),
                g.as_ref().map(|x| x.admin1.clone()),
                g.as_ref().map(|x| x.city.clone()),
                g.as_ref().map(|x| x.display_name.clone()),
            ))
        }
        _ => None,
    };
    let n = state
        .db
        .batch_update_datetime_location(&req.ids, req.taken_at, gps)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    for &id in &req.ids {
        let _ = SearchEngine::sync_photo_fulltext(&state.db, &state.fulltext, id, false);
    }
    let _ = state.fulltext.commit();
    Ok(Json(serde_json::json!({ "updated": n })))
}

#[derive(Deserialize)]
pub struct BatchTagsReq {
    pub ids: Vec<i64>,
    pub tags: Vec<String>,
}

pub async fn batch_add_tags(
    State(state): State<Arc<AppState>>,
    Json(req): Json<BatchTagsReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .db
        .add_tags_to_photos(&req.ids, &req.tags)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    for &id in &req.ids {
        let _ = SearchEngine::sync_photo_fulltext(&state.db, &state.fulltext, id, false);
    }
    let _ = state.fulltext.commit();
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn remove_photo_tag(
    State(state): State<Arc<AppState>>,
    Path((id, tag)): Path<(i64, String)>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .db
        .remove_tag_from_photo(id, &tag)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let _ = SearchEngine::sync_photo_fulltext(&state.db, &state.fulltext, id, true);
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn batch_download_zip(
    State(state): State<Arc<AppState>>,
    Json(req): Json<BatchIdsReq>,
) -> Result<Response, (StatusCode, String)> {
    if req.ids.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "No photo IDs specified".into()));
    }
    let st = Arc::clone(&state);
    let ids = req.ids;
    let zip_bytes = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<u8>> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            let mut seen = std::collections::HashSet::new();
            for id in ids {
                if let Some(p) = st.db.get_photo(id)? {
                    let disk_path = st.cfg.resolve_original_path(&p.orig_path);
                    if !disk_path.exists() {
                        continue;
                    }
                    let mut entry_name = p.filename.clone();
                    if !seen.insert(entry_name.clone()) {
                        entry_name = format!("{}_{}", p.id, p.filename);
                    }
                    zip.start_file(entry_name, opts)?;
                    let bytes = std::fs::read(&disk_path)?;
                    zip.write_all(&bytes)?;
                }
            }
            zip.finish()?;
        }
        Ok(cursor.into_inner())
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/zip"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"lumina_photos.zip\"",
            ),
        ],
        zip_bytes,
    )
        .into_response())
}

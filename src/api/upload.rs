use crate::media::processor::process_media_file;
use crate::search::engine::SearchEngine;
use crate::state::AppState;
use crate::storage::db::{
    NewPhotoInput, FLAG_EXIF, FLAG_FULLTEXT, FLAG_GEO, FLAG_THUMB, FLAG_VISUAL,
};
use crate::storage::files::{hash_file_blake3, store_original_from_temp, write_upload_chunk};
use axum::body::Bytes;
use axum::extract::{Multipart, Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Deserialize)]
pub struct CheckHashesReq {
    pub hashes: Vec<String>,
}

#[derive(Serialize)]
pub struct CheckHashesResp {
    pub existing: HashMap<String, i64>,
}

pub async fn check_hashes(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CheckHashesReq>,
) -> Result<Json<CheckHashesResp>, (StatusCode, String)> {
    let found = state
        .db
        .find_existing_hashes(&req.hashes)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(CheckHashesResp {
        existing: found.into_iter().collect(),
    }))
}

#[derive(Deserialize)]
pub struct InitUploadReq {
    pub filename: String,
    pub blake3: Option<String>,
    pub total_size: i64,
    pub album_name: Option<String>,
    pub album_id: Option<i64>,
    pub last_modified_ms: Option<i64>,
}

#[derive(Serialize)]
pub struct InitUploadResp {
    pub upload_id: Option<String>,
    pub duplicate: bool,
    pub resumed: bool,
    pub received_bytes: i64,
    pub photo_id: Option<i64>,
}

/// Reconcile recorded `received_bytes` against actual `.part` file length on disk so we never
/// resume past bytes that were actually flushed before a sudden crash or power loss.
fn safe_received_bytes(uploads_dir: &std::path::Path, upload_id: &str, recorded: i64, total: i64) -> i64 {
    let part = uploads_dir.join(format!("{upload_id}.part"));
    let disk_len = std::fs::metadata(&part).map(|m| m.len() as i64).unwrap_or(0);
    disk_len.min(recorded).min(total.max(0)).max(0)
}

pub async fn init_session(
    State(state): State<Arc<AppState>>,
    Json(req): Json<InitUploadReq>,
) -> Result<Json<InitUploadResp>, (StatusCode, String)> {
    let resolved_album_id = resolve_album(&state, req.album_id, req.album_name.as_deref())
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    if let Some(ref hash) = req.blake3 {
        if let Ok(Some(existing_id)) = state.db.find_photo_id_by_blake3(hash) {
            if let Some(aid) = resolved_album_id {
                let _ = state.db.add_photos_to_album(aid, &[existing_id]);
            }
            return Ok(Json(InitUploadResp {
                upload_id: None,
                duplicate: true,
                resumed: false,
                received_bytes: req.total_size,
                photo_id: Some(existing_id),
            }));
        }
    }

    // Resume existing interrupted session for the same file if present (survives refresh & server restart!)
    if let Ok(Some(existing)) =
        state
            .db
            .find_resumable_upload_session(&req.filename, req.total_size, req.last_modified_ms)
    {
        let safe_pos = safe_received_bytes(
            &state.cfg.uploads_dir,
            &existing.id,
            existing.received_bytes,
            existing.total_size,
        );
        return Ok(Json(InitUploadResp {
            upload_id: Some(existing.id),
            duplicate: false,
            resumed: safe_pos > 0,
            received_bytes: safe_pos,
            photo_id: None,
        }));
    }

    let upload_id = Uuid::new_v4().to_string();
    state
        .db
        .create_upload_session(
            &upload_id,
            &req.filename,
            req.blake3.as_deref(),
            req.total_size,
            resolved_album_id,
            req.last_modified_ms,
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(InitUploadResp {
        upload_id: Some(upload_id),
        duplicate: false,
        resumed: false,
        received_bytes: 0,
        photo_id: None,
    }))
}

#[derive(Serialize)]
pub struct UploadSessionInfo {
    pub upload_id: String,
    pub filename: String,
    pub total_size: i64,
    pub received_bytes: i64,
    pub last_modified_ms: Option<i64>,
    pub created_at: i64,
}

pub async fn list_sessions(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<UploadSessionInfo>>, (StatusCode, String)> {
    let sessions = state
        .db
        .list_upload_sessions()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let now_ms = chrono::Utc::now().timestamp_millis();
    let max_age_ms = 7 * 24 * 3600 * 1000i64;
    let mut active = Vec::new();

    for s in sessions {
        let part = state.cfg.uploads_dir.join(format!("{}.part", s.id));
        let disk_exists = part.exists();
        // Auto-prune abandoned sessions older than 7 days
        if now_ms - s.created_at > max_age_ms {
            let _ = std::fs::remove_file(&part);
            let _ = state.db.delete_upload_session(&s.id);
            continue;
        }
        let safe_pos = if disk_exists {
            safe_received_bytes(&state.cfg.uploads_dir, &s.id, s.received_bytes, s.total_size)
        } else {
            0
        };
        active.push(UploadSessionInfo {
            upload_id: s.id,
            filename: s.filename,
            total_size: s.total_size,
            received_bytes: safe_pos,
            last_modified_ms: s.last_modified_ms,
            created_at: s.created_at,
        });
    }
    Ok(Json(active))
}

pub async fn get_session_status(
    State(state): State<Arc<AppState>>,
    Path(upload_id): Path<String>,
) -> Result<Json<UploadSessionInfo>, (StatusCode, String)> {
    let s = state
        .db
        .get_upload_session(&upload_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Upload session not found".to_string()))?;
    let safe_pos = safe_received_bytes(&state.cfg.uploads_dir, &s.id, s.received_bytes, s.total_size);
    Ok(Json(UploadSessionInfo {
        upload_id: s.id,
        filename: s.filename,
        total_size: s.total_size,
        received_bytes: safe_pos,
        last_modified_ms: s.last_modified_ms,
        created_at: s.created_at,
    }))
}

pub async fn cancel_session(
    State(state): State<Arc<AppState>>,
    Path(upload_id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let staging = state.cfg.uploads_dir.join(format!("{upload_id}.part"));
    let _ = std::fs::remove_file(&staging);
    let _ = state.db.delete_upload_session(&upload_id);
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct ChunkQuery {
    pub offset: u64,
}

#[derive(Serialize)]
pub struct ChunkResp {
    pub ok: bool,
    pub received: u64,
}

pub async fn upload_chunk(
    State(state): State<Arc<AppState>>,
    Path(upload_id): Path<String>,
    Query(q): Query<ChunkQuery>,
    body: Bytes,
) -> Result<Json<ChunkResp>, (StatusCode, String)> {
    let Some(_) = state
        .db
        .get_upload_session(&upload_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    else {
        return Err((StatusCode::NOT_FOUND, "Upload session not found".to_string()));
    };

    let staging = state.cfg.uploads_dir.join(format!("{upload_id}.part"));
    let offset = q.offset;
    let end_pos = offset + body.len() as u64;

    tokio::task::spawn_blocking(move || write_upload_chunk(&staging, offset, &body))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let _ = state.db.update_upload_received(&upload_id, end_pos as i64);

    Ok(Json(ChunkResp {
        ok: true,
        received: end_pos,
    }))
}

#[derive(Serialize)]
pub struct UploadCompleteResp {
    pub photo_id: i64,
    pub duplicate: bool,
    pub filename: String,
    pub width: i32,
    pub height: i32,
    pub media_type: String,
}

pub async fn complete_session(
    State(state): State<Arc<AppState>>,
    Path(upload_id): Path<String>,
) -> Result<Json<UploadCompleteResp>, (StatusCode, String)> {
    let session = state
        .db
        .get_upload_session(&upload_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Upload session not found".to_string()))?;

    let staging = state.cfg.uploads_dir.join(format!("{upload_id}.part"));
    if !staging.exists() {
        return Err((StatusCode::BAD_REQUEST, "No uploaded data found".into()));
    }
    let disk_len = std::fs::metadata(&staging).map(|m| m.len() as i64).unwrap_or(0);
    if session.total_size > 0 && disk_len < session.total_size {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("Upload incomplete: {disk_len} / {} bytes received", session.total_size),
        ));
    }

    let st = Arc::clone(&state);
    let filename = session.filename;
    let album_id = session.album_id;
    let last_modified_ms = session.last_modified_ms;
    let resp = tokio::task::spawn_blocking(move || {
        ingest_staged_file(&st, staging, filename, album_id, last_modified_ms)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let _ = state.db.delete_upload_session(&upload_id);
    Ok(Json(resp))
}

/// Convenient single-request multipart upload (`file`, optional `album_name`, `album_id`, `last_modified_ms`).
pub async fn direct_upload(
    State(state): State<Arc<AppState>>,
    mut multipart: Multipart,
) -> Result<Json<UploadCompleteResp>, (StatusCode, String)> {
    let mut filename = "photo.jpg".to_string();
    let mut album_name: Option<String> = None;
    let mut album_id: Option<i64> = None;
    let mut last_modified_ms: Option<i64> = None;
    let temp_id = Uuid::new_v4().to_string();
    let staging = state.cfg.uploads_dir.join(format!("direct_{temp_id}.part"));
    let mut got_file = false;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
    {
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "file" => {
                if let Some(fname) = field.file_name() {
                    filename = fname.to_string();
                }
                let data = field
                    .bytes()
                    .await
                    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
                tokio::fs::write(&staging, &data)
                    .await
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                got_file = true;
            }
            "album_name" => {
                if let Ok(t) = field.text().await {
                    if !t.trim().is_empty() {
                        album_name = Some(t.trim().to_string());
                    }
                }
            }
            "album_id" => {
                if let Ok(t) = field.text().await {
                    album_id = t.trim().parse().ok();
                }
            }
            "last_modified_ms" => {
                if let Ok(t) = field.text().await {
                    last_modified_ms = t.trim().parse().ok();
                }
            }
            _ => {}
        }
    }

    if !got_file {
        return Err((StatusCode::BAD_REQUEST, "Missing `file` field".into()));
    }

    let resolved_album = resolve_album(&state, album_id, album_name.as_deref())
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let st = Arc::clone(&state);
    let resp = tokio::task::spawn_blocking(move || {
        ingest_staged_file(&st, staging, filename, resolved_album, last_modified_ms)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(resp))
}

fn resolve_album(
    state: &AppState,
    album_id: Option<i64>,
    album_name: Option<&str>,
) -> anyhow::Result<Option<i64>> {
    if let Some(id) = album_id {
        return Ok(Some(id));
    }
    if let Some(name) = album_name {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return Ok(Some(state.db.find_or_create_album(trimmed)?));
        }
    }
    Ok(None)
}

/// Core ingestion pipeline executed on blocking pool:
/// 1. BLAKE3 hash & dedup
/// 2. Single-decode EXIF + Offline Geo + SIMD Thumb/Preview WebP + ThumbHash + 256d Visual Embedding
/// 3. Clean YYYY/MM original storage + append-only PackStore write
/// 4. SQLite insert + Tantivy full-text immediate indexing + Visual Vector upsert
/// 5. Enqueue background AI job (CLIP / OCR / Face) if ONNX models are loaded
pub fn ingest_staged_file(
    state: &AppState,
    staging: PathBuf,
    filename: String,
    album_id: Option<i64>,
    last_modified_ms: Option<i64>,
) -> anyhow::Result<UploadCompleteResp> {
    let file_size = std::fs::metadata(&staging)?.len() as i64;
    let blake3_hex = hash_file_blake3(&staging)?;

    if let Some(existing_id) = state.db.find_photo_id_by_blake3(&blake3_hex)? {
        let _ = std::fs::remove_file(&staging);
        if let Some(aid) = album_id {
            let _ = state.db.add_photos_to_album(aid, &[existing_id]);
            let _ = SearchEngine::sync_photo_fulltext(&state.db, &state.fulltext, existing_id, true);
        }
        let existing = state.db.get_photo(existing_id)?;
        return Ok(UploadCompleteResp {
            photo_id: existing_id,
            duplicate: true,
            filename: existing.as_ref().map(|p| p.filename.clone()).unwrap_or(filename),
            width: existing.as_ref().map(|p| p.width).unwrap_or(0),
            height: existing.as_ref().map(|p| p.height).unwrap_or(0),
            media_type: existing
                .as_ref()
                .map(|p| p.media_type.clone())
                .unwrap_or_else(|| "photo".into()),
        });
    }

    let processed = process_media_file(
        &staging,
        &filename,
        last_modified_ms,
        &state.geocoder,
        state.cfg.models_root(),
    )?;

    let (rel_path, _dest) = store_original_from_temp(
        &state.cfg.originals_dir,
        &staging,
        &blake3_hex,
        &filename,
        processed.taken_at_ms,
    )?;

    let thumb_loc = if let Some(ref bytes) = processed.thumb_webp {
        let loc = state.thumb_pack.append(bytes)?;
        let _ = state.thumb_pack.flush();
        Some(loc)
    } else {
        None
    };

    let preview_loc = if let Some(ref bytes) = processed.preview_webp {
        let loc = state.preview_pack.append(bytes)?;
        let _ = state.preview_pack.flush();
        Some(loc)
    } else {
        None
    };

    let mut flags = FLAG_EXIF | FLAG_FULLTEXT;
    if thumb_loc.is_some() {
        flags |= FLAG_THUMB;
    }
    if processed.location_name.is_some() {
        flags |= FLAG_GEO;
    }
    if processed.visual_embedding.is_some() {
        flags |= FLAG_VISUAL;
    }

    let photo_id = state.db.insert_photo(&NewPhotoInput {
        blake3: blake3_hex,
        filename: filename.clone(),
        orig_path: rel_path,
        file_size,
        mime_type: processed.mime_type,
        media_type: processed.media_type.clone(),
        width: processed.width,
        height: processed.height,
        thumbhash: processed.thumbhash_b64,
        thumb_pack_id: thumb_loc.map(|l| l.pack_id),
        thumb_offset: thumb_loc.map(|l| l.offset),
        thumb_len: thumb_loc.map(|l| l.length),
        preview_pack_id: preview_loc.map(|l| l.pack_id),
        preview_offset: preview_loc.map(|l| l.offset),
        preview_len: preview_loc.map(|l| l.length),
        taken_at: processed.taken_at_ms,
        camera_make: processed.exif.camera_make,
        camera_model: processed.exif.camera_model,
        lens_model: processed.exif.lens_model,
        focal_length: processed.exif.focal_length,
        aperture: processed.exif.aperture,
        shutter_speed: processed.exif.shutter_speed,
        iso: processed.exif.iso,
        gps_lat: processed.exif.gps_lat,
        gps_lon: processed.exif.gps_lon,
        country: processed.country,
        admin1: processed.admin1,
        city: processed.city,
        location_name: processed.location_name,
        dominant_color: processed.dominant_color,
        duration_ms: processed.duration_ms,
        index_flags: flags,
    })?;

    if let Some(ref vis) = processed.visual_embedding {
        let _ = state.visual_vectors.upsert(photo_id as u64, vis);
    }

    if let Some(aid) = album_id {
        let _ = state.db.add_photos_to_album(aid, &[photo_id]);
    }

    let _ = SearchEngine::sync_photo_fulltext(&state.db, &state.fulltext, photo_id, true);

    // Enqueue high-priority AI indexing job if any ONNX model is ready
    if state.ai.has_clip() || state.ai.has_ocr() || state.ai.has_face() {
        let _ = state.db.enqueue_job(photo_id, "ai_index", 100);
        state.pipeline.notify_new_work();
    }

    state.emit(
        "photo_added",
        serde_json::json!({ "id": photo_id, "filename": filename }),
    );

    Ok(UploadCompleteResp {
        photo_id,
        duplicate: false,
        filename,
        width: processed.width,
        height: processed.height,
        media_type: processed.media_type,
    })
}

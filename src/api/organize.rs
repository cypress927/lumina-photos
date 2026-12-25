use crate::search::engine::SearchEngine;
use crate::state::AppState;
use crate::storage::db::{AlbumRecord, PersonRecord};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use std::sync::Arc;

pub async fn list_albums(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<AlbumRecord>>, (StatusCode, String)> {
    let albums = state
        .db
        .list_albums()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(albums))
}

#[derive(Deserialize)]
pub struct CreateAlbumReq {
    pub name: String,
    pub description: Option<String>,
    #[serde(default)]
    pub is_smart: bool,
    pub smart_query: Option<String>,
    #[serde(default)]
    pub photo_ids: Vec<i64>,
}

pub async fn create_album(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateAlbumReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    if req.name.trim().is_empty() {
        return Err((StatusCode::BAD_REQUEST, "Album name cannot be empty".into()));
    }
    let id = state
        .db
        .create_album(
            &req.name,
            req.description.as_deref(),
            req.is_smart,
            req.smart_query.as_deref(),
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    if !req.photo_ids.is_empty() && !req.is_smart {
        let _ = state.db.add_photos_to_album(id, &req.photo_ids);
        for &pid in &req.photo_ids {
            let _ = SearchEngine::sync_photo_fulltext(&state.db, &state.fulltext, pid, false);
        }
        let _ = state.fulltext.commit();
    }
    Ok(Json(serde_json::json!({ "id": id })))
}

pub async fn delete_album(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .db
        .delete_album(id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct AlbumPhotosReq {
    pub photo_ids: Vec<i64>,
}

pub async fn add_album_photos(
    State(state): State<Arc<AppState>>,
    Path(album_id): Path<i64>,
    Json(req): Json<AlbumPhotosReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let added = state
        .db
        .add_photos_to_album(album_id, &req.photo_ids)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    for &pid in &req.photo_ids {
        let _ = SearchEngine::sync_photo_fulltext(&state.db, &state.fulltext, pid, false);
    }
    let _ = state.fulltext.commit();
    Ok(Json(serde_json::json!({ "added": added })))
}

pub async fn remove_album_photos(
    State(state): State<Arc<AppState>>,
    Path(album_id): Path<i64>,
    Json(req): Json<AlbumPhotosReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let removed = state
        .db
        .remove_photos_from_album(album_id, &req.photo_ids)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    for &pid in &req.photo_ids {
        let _ = SearchEngine::sync_photo_fulltext(&state.db, &state.fulltext, pid, false);
    }
    let _ = state.fulltext.commit();
    Ok(Json(serde_json::json!({ "removed": removed })))
}

pub async fn list_tags(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<(String, i64)>>, (StatusCode, String)> {
    let tags = state
        .db
        .list_tags()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(tags))
}

pub async fn list_people(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<PersonRecord>>, (StatusCode, String)> {
    let people = state
        .db
        .list_people()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(people))
}

#[derive(Deserialize)]
pub struct RenamePersonReq {
    pub name: String,
}

pub async fn rename_person(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(req): Json<RenamePersonReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .db
        .rename_person(id, &req.name)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct MergePeopleReq {
    pub source_id: i64,
    pub target_id: i64,
}

pub async fn merge_people(
    State(state): State<Arc<AppState>>,
    Json(req): Json<MergePeopleReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .db
        .merge_people(req.source_id, req.target_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn empty_trash(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (ids, paths) = state
        .db
        .empty_trash()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let vf_ids = state
        .db
        .list_video_frame_ids_for_photos(&ids)
        .unwrap_or_default();
    for id in &ids {
        let _ = state.fulltext.delete(*id as u64);
        let _ = state.clip_vectors.remove(*id as u64);
        let _ = state.visual_vectors.remove(*id as u64);
    }
    for vfid in vf_ids {
        let _ = state.video_clip_vectors.remove(vfid as u64);
    }
    for rel in &paths {
        let _ = std::fs::remove_file(state.cfg.resolve_original_path(rel));
    }
    Ok(Json(serde_json::json!({ "purged": ids.len() })))
}

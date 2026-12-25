use crate::ai::runtime::ModelStatus;
use crate::pipeline::worker::{PipelineStatus, ThrottleMode};
use crate::search::engine::SearchEngine;
use crate::state::AppState;
use crate::storage::db::{LibraryStats, FLAG_CLIP, FLAG_FACE, FLAG_OCR};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::Json;
use futures::stream::Stream;
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;

#[derive(Serialize)]
pub struct StorageBreakdown {
    pub data_dir: String,
    pub originals_bytes: i64,
    pub packs_bytes: u64,
    pub vectors_bytes: u64,
    pub db_bytes: u64,
    pub geo_places: usize,
    pub cpu_cores: usize,
}

#[derive(Serialize)]
pub struct SystemStatusResp {
    pub stats: LibraryStats,
    pub pipeline: PipelineStatus,
    pub models: ModelStatus,
    pub storage: StorageBreakdown,
}

pub async fn get_status(
    State(state): State<Arc<AppState>>,
) -> Result<Json<SystemStatusResp>, (StatusCode, String)> {
    let stats = state
        .db
        .get_stats()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let pipeline = state.pipeline.status(&state);
    let models = state.ai.status();
    let packs_bytes = state.thumb_pack.total_bytes()
        + state.preview_pack.total_bytes()
        + state.face_pack.total_bytes();
    let vectors_bytes = state.clip_vectors.disk_bytes()
        + state.video_clip_vectors.disk_bytes()
        + state.visual_vectors.disk_bytes()
        + state.face_vectors.disk_bytes();
    let db_bytes = std::fs::metadata(&state.cfg.db_path)
        .map(|m| m.len())
        .unwrap_or(0);

    let storage = StorageBreakdown {
        data_dir: state.cfg.data_dir.display().to_string(),
        originals_bytes: stats.total_bytes,
        packs_bytes,
        vectors_bytes,
        db_bytes,
        geo_places: state.geocoder.place_count(),
        cpu_cores: num_cpus::get(),
    };

    Ok(Json(SystemStatusResp {
        stats,
        pipeline,
        models,
        storage,
    }))
}

#[derive(Deserialize)]
pub struct SetThrottleReq {
    pub mode: ThrottleMode,
}

pub async fn set_throttle(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SetThrottleReq>,
) -> Result<Json<PipelineStatus>, (StatusCode, String)> {
    state.pipeline.set_mode(req.mode);
    let _ = state.db.set_setting("throttle_mode", req.mode.as_str());
    let status = state.pipeline.status(&state);
    state.emit("pipeline", serde_json::to_value(&status).unwrap_or_default());
    Ok(Json(status))
}

pub async fn reload_models(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let st = Arc::clone(&state);
    let (models, queued) = tokio::task::spawn_blocking(move || {
        let threads = (num_cpus::get() / 2).clamp(2, 8);
        st.ai.reload_models(threads);
        let mut q = 0usize;
        if st.ai.has_clip() {
            q += st.db.enqueue_missing_stage_jobs("ai_index", FLAG_CLIP, 50).unwrap_or(0);
        }
        if st.ai.has_ocr() {
            q += st.db.enqueue_missing_stage_jobs("ai_index", FLAG_OCR, 50).unwrap_or(0);
        }
        if st.ai.has_face() {
            q += st.db.enqueue_missing_stage_jobs("ai_index", FLAG_FACE, 50).unwrap_or(0);
        }
        if q > 0 {
            st.pipeline.notify_new_work();
        }
        (st.ai.status(), q)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(serde_json::json!({
        "models": models,
        "enqueued_jobs": queued
    })))
}

#[derive(Deserialize)]
pub struct ReindexReq {
    #[serde(default)]
    pub target: String, // "ai" | "fulltext"
}

pub async fn trigger_reindex(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ReindexReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let st = Arc::clone(&state);
    let target = req.target;
    let count = tokio::task::spawn_blocking(move || -> anyhow::Result<usize> {
        if target == "fulltext" {
            let ids = st.db.list_all_active_photo_ids()?;
            let n = ids.len();
            for id in ids {
                let _ = SearchEngine::sync_photo_fulltext(&st.db, &st.fulltext, id, false);
            }
            st.fulltext.commit()?;
            return Ok(n);
        }
        let mut queued = 0usize;
        if st.ai.has_clip() {
            queued += st.db.enqueue_missing_stage_jobs("ai_index", FLAG_CLIP, 40)?;
        }
        if st.ai.has_ocr() {
            queued += st.db.enqueue_missing_stage_jobs("ai_index", FLAG_OCR, 40)?;
        }
        if st.ai.has_face() {
            queued += st.db.enqueue_missing_stage_jobs("ai_index", FLAG_FACE, 40)?;
        }
        if queued > 0 {
            st.pipeline.notify_new_work();
        }
        Ok(queued)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(serde_json::json!({ "queued": count })))
}

pub async fn sse_events(
    State(state): State<Arc<AppState>>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = state.events.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|msg| match msg {
        Ok(ev) => {
            let data = serde_json::to_string(&ev.payload).unwrap_or_else(|_| "{}".to_string());
            Some(Ok(Event::default().event(ev.kind).data(data)))
        }
        Err(_) => None,
    });
    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(20))
            .text("ping"),
    )
}

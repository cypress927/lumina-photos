use crate::ai::autotune::{self, AutotuneReport};
use crate::ai::hardware::{HardwareInfo, PerfProfile};
use crate::ai::runtime::ModelStatus;
use crate::pipeline::worker::{PipelineStatus, ThrottleMode};
use crate::search::engine::SearchEngine;
use crate::state::{detect_lan_ipv4s, AppState};
use crate::storage::db::{LibraryStats, FLAG_CLIP, FLAG_FACE, FLAG_OCR};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::Json;
use futures::stream::Stream;
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkStatus {
    pub allow_lan: bool,
    pub bind_host: String,
    pub port: u16,
    pub local_url: String,
    pub lan_urls: Vec<String>,
    pub cli_pinned_host: Option<String>,
}

fn build_network_status(state: &AppState) -> NetworkStatus {
    let allow_lan = state.allow_lan();
    let bind_host = state.bind_host();
    let port = state.cfg.port;
    let lan_urls = detect_lan_ipv4s()
        .into_iter()
        .map(|ip| format!("http://{ip}:{port}"))
        .collect();
    NetworkStatus {
        allow_lan,
        bind_host,
        port,
        local_url: format!("http://127.0.0.1:{port}"),
        lan_urls,
        cli_pinned_host: state.cfg.host_override.clone(),
    }
}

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
    pub hardware: HardwareInfo,
    pub perf: PerfProfile,
    pub network: NetworkStatus,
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
        cpu_cores: state.hardware.logical_cores,
    };

    Ok(Json(SystemStatusResp {
        stats,
        pipeline,
        models,
        storage,
        hardware: state.hardware.clone(),
        perf: state.current_perf(),
        network: build_network_status(&state),
    }))
}

#[derive(Deserialize)]
pub struct UpdateNetworkReq {
    pub allow_lan: bool,
}

pub async fn update_network(
    State(state): State<Arc<AppState>>,
    Json(req): Json<UpdateNetworkReq>,
) -> Result<Json<NetworkStatus>, (StatusCode, String)> {
    let prev_host = state.bind_host();
    state.allow_lan.store(req.allow_lan, Ordering::Relaxed);
    let _ = state
        .db
        .set_setting("allow_lan", if req.allow_lan { "true" } else { "false" });

    let next_host = state.bind_host();
    let status = build_network_status(&state);

    if next_host != prev_host {
        let st = Arc::clone(&state);
        // Trigger listener hot-rebind right after this HTTP response flushes to the client
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            st.trigger_rebind();
        });
    }

    Ok(Json(status))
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

/// Safely pause background AI workers, drain in-flight jobs (up to 15s), execute a blocking
/// engine reconfiguration/autotune operation under `autotune_lock`, and restore previous mode.
async fn run_with_paused_pipeline<T, F>(
    state: Arc<AppState>,
    work: F,
) -> Result<T, (StatusCode, String)>
where
    T: Send + 'static,
    F: FnOnce(Arc<AppState>) -> anyhow::Result<T> + Send + 'static,
{
    let _guard = state.autotune_lock.lock().await;
    let prev_mode = state.pipeline.mode();
    state.pipeline.set_mode(ThrottleMode::Paused);

    let deadline = Instant::now() + Duration::from_secs(15);
    while state.pipeline.active_workers() > 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let st_for_work = Arc::clone(&state);
    let join_res = tokio::task::spawn_blocking(move || work(st_for_work)).await;

    state.pipeline.set_mode(prev_mode);
    let p_status = state.pipeline.status(&state);
    state.emit("pipeline", serde_json::to_value(&p_status).unwrap_or_default());

    match join_res {
        Ok(Ok(val)) => Ok(val),
        Ok(Err(e)) => Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
        Err(e) => Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    }
}

pub async fn reload_models(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (models, queued) = run_with_paused_pipeline(state, |st| {
        let profile = st.current_perf();
        st.ai.reload_models(&profile);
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
        Ok((st.ai.status(), q))
    })
    .await?;

    Ok(Json(serde_json::json!({
        "models": models,
        "enqueued_jobs": queued
    })))
}

#[derive(Deserialize)]
pub struct UpdatePerfReq {
    pub clip_backend: Option<String>,
    pub clip_batch_size: Option<usize>,
    pub clip_workers: Option<usize>,
    pub cpu_workers: Option<usize>,
    pub intra_threads: Option<usize>,
    pub vector_threads: Option<usize>,
}

pub async fn update_perf(
    State(state): State<Arc<AppState>>,
    Json(req): Json<UpdatePerfReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (perf, models, pipeline) = run_with_paused_pipeline(state, move |st| {
        let mut next = st.current_perf();
        if let Some(b) = req.clip_backend {
            next.clip_backend = b;
        }
        if let Some(bs) = req.clip_batch_size {
            next.clip_batch_size = bs;
        }
        if let Some(cw) = req.clip_workers {
            next.clip_workers = cw;
        }
        if let Some(w) = req.cpu_workers {
            next.cpu_workers = w;
        }
        if let Some(t) = req.intra_threads {
            next.intra_threads = t;
        }
        if let Some(vt) = req.vector_threads {
            next.vector_threads = vt;
        }
        next.source = "manual".into();
        next.measured_tps = None;
        next.notes = Some("用户手动微调配置（已绑定本机硬件指纹持久化保存）".into());

        let applied = st.apply_perf_profile(next, true);
        Ok((applied, st.ai.status(), st.pipeline.status(&st)))
    })
    .await?;

    Ok(Json(serde_json::json!({
        "perf": perf,
        "models": models,
        "pipeline": pipeline
    })))
}

pub async fn reset_perf(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (perf, models, pipeline) = run_with_paused_pipeline(state, |st| {
        let default_prof = PerfProfile::heuristic(&st.hardware);
        let applied = st.apply_perf_profile(default_prof, true);
        Ok((applied, st.ai.status(), st.pipeline.status(&st)))
    })
    .await?;

    Ok(Json(serde_json::json!({
        "perf": perf,
        "models": models,
        "pipeline": pipeline
    })))
}

pub async fn run_autotune_api(
    State(state): State<Arc<AppState>>,
) -> Result<Json<AutotuneReport>, (StatusCode, String)> {
    let report = run_with_paused_pipeline(state, |st| {
        // Drop active ONNX sessions so RAM/GPU is completely free for live benchmarking
        st.ai.unload_engines();
        match autotune::run_autotune(st.ai.env(), &st.cfg, &st.hardware) {
            Ok(mut rep) => {
                let applied = st.apply_perf_profile(rep.selected_profile.clone(), true);
                rep.selected_profile = applied;
                Ok(rep)
            }
            Err(e) => {
                // Recover previous engines cleanly on failure
                let prev = st.current_perf();
                st.ai.reload_models(&prev);
                Err(e)
            }
        }
    })
    .await?;

    Ok(Json(report))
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
    let mut rebind_rx = state.rebind_tx.subscribe();
    let base_stream = BroadcastStream::new(rx).filter_map(|msg| match msg {
        Ok(ev) => {
            let data = serde_json::to_string(&ev.payload).unwrap_or_else(|_| "{}".to_string());
            Some(Ok(Event::default().event(ev.kind).data(data)))
        }
        Err(_) => None,
    });
    // Terminate SSE cleanly when server shuts down or rebinds listener so socket releases in <10ms
    let stream = futures::StreamExt::take_until(base_stream, async move {
        let _ = rebind_rx.changed().await;
    });
    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(20))
            .text("ping"),
    )
}

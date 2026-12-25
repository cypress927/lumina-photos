use crate::ai::autotune;
use crate::ai::hardware::{detect_hardware, HardwareInfo, PerfProfile};
use crate::ai::runtime::AiManager;
use crate::config::AppConfig;
use crate::pipeline::worker::PipelineController;
use crate::search::fulltext::FullTextIndex;
use crate::search::geo::OfflineGeocoder;
use crate::search::vector::VectorIndex;
use crate::storage::db::Database;
use crate::storage::pack::PackStore;
use anyhow::Result;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::broadcast;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveEvent {
    pub kind: String,
    pub payload: serde_json::Value,
}

pub struct AppState {
    pub cfg: AppConfig,
    pub hardware: HardwareInfo,
    pub perf: RwLock<PerfProfile>,
    pub autotune_lock: tokio::sync::Mutex<()>,
    pub db: Arc<Database>,
    pub thumb_pack: Arc<PackStore>,
    pub preview_pack: Arc<PackStore>,
    pub face_pack: Arc<PackStore>,
    pub clip_vectors: Arc<VectorIndex>,
    pub video_clip_vectors: Arc<VectorIndex>,
    pub visual_vectors: Arc<VectorIndex>,
    pub face_vectors: Arc<VectorIndex>,
    pub fulltext: Arc<FullTextIndex>,
    pub geocoder: Arc<OfflineGeocoder>,
    pub ai: Arc<AiManager>,
    pub pipeline: Arc<PipelineController>,
    pub events: broadcast::Sender<LiveEvent>,
}

impl AppState {
    pub fn initialize(cfg: AppConfig) -> Result<Arc<Self>> {
        let db = Arc::new(Database::open(&cfg.db_path)?);
        let _ = db.reset_running_jobs();

        let hardware = detect_hardware(cfg.models_root());
        let profile_key = PerfProfile::db_key(&hardware.machine_id);
        let mut active_profile = db
            .get_setting(&profile_key)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<PerfProfile>(&raw).ok())
            .map(|p| p.sanitized(&hardware))
            .unwrap_or_else(|| PerfProfile::heuristic(&hardware));

        let thumb_pack = Arc::new(PackStore::open(&cfg.packs_dir, "thumbs")?);
        let preview_pack = Arc::new(PackStore::open(&cfg.packs_dir, "previews")?);
        let face_pack = Arc::new(PackStore::open(&cfg.packs_dir, "faces")?);

        let clip_vectors = Arc::new(VectorIndex::open(cfg.vectors_dir.join("clip.lvec"))?);
        let video_clip_vectors =
            Arc::new(VectorIndex::open(cfg.vectors_dir.join("video_clip.lvec"))?);
        let visual_vectors = Arc::new(VectorIndex::open(cfg.vectors_dir.join("visual.lvec"))?);
        let face_vectors = Arc::new(VectorIndex::open(cfg.vectors_dir.join("face.lvec"))?);

        let fulltext = Arc::new(FullTextIndex::open(&cfg.fulltext_dir)?);
        let geocoder = Arc::new(OfflineGeocoder::load(&cfg.geo_dir()));

        let ai = if cfg.autotune {
            tracing::info!("--autotune requested: running live hardware calibration before model load...");
            let mgr = AiManager::init_env_only(&cfg);
            match autotune::run_autotune(mgr.env(), &cfg, &hardware) {
                Ok(report) => {
                    tracing::info!(
                        "Autotune complete in {:.1}s -> selected {} (tps={:?}, vector={}T)",
                        report.elapsed_sec,
                        report.selected_profile.clip_backend,
                        report.selected_profile.measured_tps,
                        report.vector_threads
                    );
                    active_profile = report.selected_profile.sanitized(&hardware);
                    if let Ok(json) = serde_json::to_string(&active_profile) {
                        let _ = db.set_setting(&profile_key, &json);
                    }
                }
                Err(e) => {
                    tracing::warn!("Startup autotune failed ({e}), falling back to profile");
                }
            }
            mgr.reload_models(&active_profile);
            Arc::new(mgr)
        } else {
            Arc::new(AiManager::new(&cfg, &active_profile))
        };

        let saved_mode = db
            .get_setting("throttle_mode")
            .ok()
            .flatten()
            .unwrap_or_else(|| "balanced".to_string());
        let pipeline = Arc::new(PipelineController::new(
            &saved_mode,
            active_profile.turbo_workers(),
        ));
        let (events, _) = broadcast::channel(256);

        let state = Arc::new(Self {
            cfg,
            hardware,
            perf: RwLock::new(active_profile.clone()),
            autotune_lock: tokio::sync::Mutex::new(()),
            db,
            thumb_pack,
            preview_pack,
            face_pack,
            clip_vectors,
            video_clip_vectors,
            visual_vectors,
            face_vectors,
            fulltext,
            geocoder,
            ai,
            pipeline,
            events,
        });

        state.apply_vector_threads(active_profile.vector_threads);
        Ok(state)
    }

    pub fn current_perf(&self) -> PerfProfile {
        self.perf.read().clone()
    }

    pub fn apply_vector_threads(&self, threads: usize) {
        let n = threads.clamp(1, self.hardware.logical_cores.max(1).min(16));
        if let Ok(pool) = rayon::ThreadPoolBuilder::new()
            .num_threads(n)
            .thread_name(|i| format!("lumina-vec-{i}"))
            .build()
        {
            let shared = Arc::new(pool);
            self.clip_vectors.set_thread_pool(Arc::clone(&shared));
            self.video_clip_vectors.set_thread_pool(Arc::clone(&shared));
            self.visual_vectors.set_thread_pool(Arc::clone(&shared));
            self.face_vectors.set_thread_pool(shared);
        }
    }

    /// Sanitize, optionally persist under this machine's hardware fingerprint, and hot-reload
    /// AI pools + pipeline concurrency + vector search thread pool cleanly.
    pub fn apply_perf_profile(&self, profile: PerfProfile, persist: bool) -> PerfProfile {
        let clean = profile.sanitized(&self.hardware);
        if persist {
            if let Ok(json) = serde_json::to_string(&clean) {
                let _ = self
                    .db
                    .set_setting(&PerfProfile::db_key(&self.hardware.machine_id), &json);
            }
        }
        *self.perf.write() = clean.clone();
        self.pipeline.set_turbo_workers(clean.turbo_workers());
        self.apply_vector_threads(clean.vector_threads);
        self.ai.reload_models(&clean);
        clean
    }

    pub fn emit(&self, kind: &str, payload: serde_json::Value) {
        let _ = self.events.send(LiveEvent {
            kind: kind.to_string(),
            payload,
        });
    }
}

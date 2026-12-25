use crate::ai::runtime::AiManager;
use crate::config::AppConfig;
use crate::pipeline::worker::PipelineController;
use crate::search::fulltext::FullTextIndex;
use crate::search::geo::OfflineGeocoder;
use crate::search::vector::VectorIndex;
use crate::storage::db::Database;
use crate::storage::pack::PackStore;
use anyhow::Result;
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
        let ai = Arc::new(AiManager::new(&cfg));

        let saved_mode = db
            .get_setting("throttle_mode")
            .ok()
            .flatten()
            .unwrap_or_else(|| "balanced".to_string());
        let pipeline = Arc::new(PipelineController::new(&saved_mode));
        let (events, _) = broadcast::channel(256);

        let state = Arc::new(Self {
            cfg,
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

        Ok(state)
    }

    pub fn emit(&self, kind: &str, payload: serde_json::Value) {
        let _ = self.events.send(LiveEvent {
            kind: kind.to_string(),
            payload,
        });
    }
}

use crate::media::video::{extract_video_keyframes, find_ffmpeg};
use crate::search::engine::SearchEngine;
use crate::state::AppState;
use crate::storage::db::{FLAG_CLIP, FLAG_FACE, FLAG_OCR};
use crate::storage::pack::PackLocation;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Notify;

const MAX_WORKER_SLOTS: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThrottleMode {
    Silent,
    Balanced,
    Turbo,
    Paused,
}

impl ThrottleMode {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "silent" => Self::Silent,
            "turbo" => Self::Turbo,
            "paused" => Self::Paused,
            _ => Self::Balanced,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Silent => "silent",
            Self::Balanced => "balanced",
            Self::Turbo => "turbo",
            Self::Paused => "paused",
        }
    }

    pub fn delay_ms(&self) -> u64 {
        match self {
            Self::Silent => 120,
            Self::Balanced => 15,
            Self::Turbo => 0,
            Self::Paused => 500,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineStatus {
    pub mode: ThrottleMode,
    pub active_workers: u64,
    pub max_workers: usize,
    pub processed_session: u64,
    pub rate_per_sec: f64,
    pub pending_jobs: i64,
    pub failed_jobs: i64,
    pub stages: Vec<StageCount>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StageCount {
    pub stage: String,
    pub pending: i64,
    pub running: i64,
    pub done: i64,
    pub failed: i64,
}

pub struct PipelineController {
    mode: RwLock<ThrottleMode>,
    max_turbo_workers: AtomicUsize,
    wake: Notify,
    active_workers: AtomicU64,
    processed_session: AtomicU64,
    rate_window: RwLock<(Instant, u64)>,
}

impl PipelineController {
    pub fn new(initial_mode: &str, turbo_workers: usize) -> Self {
        Self {
            mode: RwLock::new(ThrottleMode::from_str_lossy(initial_mode)),
            max_turbo_workers: AtomicUsize::new(turbo_workers.clamp(1, MAX_WORKER_SLOTS)),
            wake: Notify::new(),
            active_workers: AtomicU64::new(0),
            processed_session: AtomicU64::new(0),
            rate_window: RwLock::new((Instant::now(), 0)),
        }
    }

    pub fn mode(&self) -> ThrottleMode {
        *self.mode.read()
    }

    pub fn set_mode(&self, mode: ThrottleMode) {
        *self.mode.write() = mode;
        self.wake.notify_waiters();
    }

    pub fn set_turbo_workers(&self, turbo_workers: usize) {
        self.max_turbo_workers
            .store(turbo_workers.clamp(1, MAX_WORKER_SLOTS), Ordering::Relaxed);
        self.wake.notify_waiters();
    }

    pub fn active_workers(&self) -> u64 {
        self.active_workers.load(Ordering::Relaxed)
    }

    pub fn allowed_workers(&self) -> usize {
        let turbo = self
            .max_turbo_workers
            .load(Ordering::Relaxed)
            .clamp(1, MAX_WORKER_SLOTS);
        match self.mode() {
            ThrottleMode::Paused => 0,
            ThrottleMode::Silent => 1,
            ThrottleMode::Balanced => ((turbo + 1) / 2).max(1),
            ThrottleMode::Turbo => turbo,
        }
    }

    pub fn notify_new_work(&self) {
        self.wake.notify_waiters();
    }

    fn record_processed(&self) {
        self.processed_session.fetch_add(1, Ordering::Relaxed);
        let mut rw = self.rate_window.write();
        if rw.0.elapsed() > Duration::from_secs(60) {
            *rw = (Instant::now(), 1);
        } else {
            rw.1 += 1;
        }
    }

    pub fn status(&self, state: &AppState) -> PipelineStatus {
        let raw_counts = state.db.get_job_stage_counts().unwrap_or_default();
        let mut map: std::collections::BTreeMap<String, StageCount> = std::collections::BTreeMap::new();
        let mut pending_total = 0i64;
        let mut failed_total = 0i64;

        for (stage, status, cnt) in raw_counts {
            let entry = map.entry(stage.clone()).or_insert_with(|| StageCount {
                stage,
                pending: 0,
                running: 0,
                done: 0,
                failed: 0,
            });
            match status.as_str() {
                "pending" => {
                    entry.pending += cnt;
                    pending_total += cnt;
                }
                "running" => {
                    entry.running += cnt;
                    pending_total += cnt;
                }
                "done" => entry.done += cnt,
                "failed" => {
                    entry.failed += cnt;
                    failed_total += cnt;
                }
                _ => {}
            }
        }

        let rw = self.rate_window.read();
        let secs = rw.0.elapsed().as_secs_f64().max(1.0);
        let rate = if pending_total == 0 && self.active_workers.load(Ordering::Relaxed) == 0 {
            0.0
        } else {
            (rw.1 as f64 / secs * 10.0).round() / 10.0
        };

        PipelineStatus {
            mode: self.mode(),
            active_workers: self.active_workers.load(Ordering::Relaxed),
            max_workers: self.allowed_workers(),
            processed_session: self.processed_session.load(Ordering::Relaxed),
            rate_per_sec: rate,
            pending_jobs: pending_total,
            failed_jobs: failed_total,
            stages: map.into_values().collect(),
        }
    }
}

/// Spawn background worker pool respecting adaptive `PerfProfile` + CPU/iGPU throttle settings.
/// Idle worker slots park asynchronously at zero CPU cost and wake immediately upon hot-reload.
pub fn spawn_workers(state: Arc<AppState>) {
    for worker_idx in 0..MAX_WORKER_SLOTS {
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            worker_loop(st, worker_idx).await;
        });
    }
}

async fn worker_loop(state: Arc<AppState>, worker_idx: usize) {
    loop {
        let mode = state.pipeline.mode();
        let allowed_workers = state.pipeline.allowed_workers();
        if mode == ThrottleMode::Paused || worker_idx >= allowed_workers {
            tokio::select! {
                _ = state.pipeline.wake.notified() => {},
                _ = tokio::time::sleep(Duration::from_millis(800)) => {},
            }
            continue;
        }

        // Only dequeue AI stages if at least one ONNX model is loaded
        let has_any_ai = state.ai.has_clip() || state.ai.has_ocr() || state.ai.has_face();
        let stages: Vec<&str> = if has_any_ai {
            vec!["ai_index", "fulltext"]
        } else {
            vec!["fulltext"]
        };

        let job = {
            let db = Arc::clone(&state.db);
            let owned_stages: Vec<String> = stages.iter().map(|s| s.to_string()).collect();
            tokio::task::spawn_blocking(move || {
                let refs: Vec<&str> = owned_stages.iter().map(|s| s.as_str()).collect();
                db.dequeue_job(&refs)
            })
            .await
            .ok()
            .and_then(|r| r.ok())
            .flatten()
        };

        let Some(job) = job else {
            tokio::select! {
                _ = state.pipeline.wake.notified() => {},
                _ = tokio::time::sleep(Duration::from_secs(2)) => {},
            }
            continue;
        };

        state.pipeline.active_workers.fetch_add(1, Ordering::Relaxed);
        let st_clone = Arc::clone(&state);
        let job_clone = job.clone();

        let res = tokio::task::spawn_blocking(move || run_job(&st_clone, &job_clone)).await;
        state.pipeline.active_workers.fetch_sub(1, Ordering::Relaxed);

        match res {
            Ok(Ok(())) => {
                let _ = state.db.complete_job(job.id);
                state.pipeline.record_processed();
                let status = state.pipeline.status(&state);
                state.emit("pipeline", serde_json::to_value(&status).unwrap_or_default());
            }
            Ok(Err(e)) => {
                tracing::warn!("Job {} ({} photo={}) failed: {}", job.id, job.stage, job.photo_id, e);
                let _ = state.db.fail_job(job.id, &e.to_string(), 3);
            }
            Err(e) => {
                let _ = state.db.fail_job(job.id, &e.to_string(), 3);
            }
        }

        let delay = state.pipeline.mode().delay_ms();
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
    }
}

/// Single-decode AI execution: loads the fast 1440px WebP preview from PackStore ONCE,
/// then runs whichever ONNX engines (CLIP / OCR / Face) are loaded and not yet indexed!
fn run_job(state: &AppState, job: &crate::storage::db::JobRecord) -> anyhow::Result<()> {
    match job.stage.as_str() {
        "fulltext" => {
            SearchEngine::sync_photo_fulltext(&state.db, &state.fulltext, job.photo_id, true)?;
            Ok(())
        }
        "ai_index" => {
            let Some(photo) = state.db.get_photo(job.photo_id)? else {
                return Ok(());
            };
            if photo.is_deleted {
                return Ok(());
            }

            let need_clip = state.ai.has_clip() && (photo.index_flags & FLAG_CLIP) == 0;
            let need_ocr = state.ai.has_ocr() && (photo.index_flags & FLAG_OCR) == 0;
            let need_face = state.ai.has_face() && (photo.index_flags & FLAG_FACE) == 0;

            if !need_clip && !need_ocr && !need_face {
                return Ok(());
            }

            // Multi-keyframe AI indexing for videos (deduplicated keyframes -> CLIP + OCR + Face!)
            if photo.media_type == "video" {
                return run_video_ai_job(state, &photo, need_clip, need_ocr, need_face);
            }

            // Decode preview from PackStore ONCE (fast WebP ~100KB -> <5ms!)
            let img = if let (Some(pid), Some(off), Some(len)) = (
                photo.preview_pack_id,
                photo.preview_offset,
                photo.preview_len,
            ) {
                let bytes = state.preview_pack.read(PackLocation {
                    pack_id: pid,
                    offset: off,
                    length: len,
                })?;
                image::load_from_memory(&bytes)?
            } else if let (Some(pid), Some(off), Some(len)) = (
                photo.thumb_pack_id,
                photo.thumb_offset,
                photo.thumb_len,
            ) {
                let bytes = state.thumb_pack.read(PackLocation {
                    pack_id: pid,
                    offset: off,
                    length: len,
                })?;
                image::load_from_memory(&bytes)?
            } else {
                let orig = state.cfg.resolve_original_path(&photo.orig_path);
                if photo.media_type == "video" {
                    return Ok(());
                }
                image::open(&orig)?
            };

            let mut fulltext_dirty = false;

            if need_clip {
                if let Some(vec) = state.ai.encode_image_clip(&img)? {
                    state.clip_vectors.upsert(photo.id as u64, &vec)?;
                    state.db.set_photo_index_flag(photo.id, FLAG_CLIP)?;
                }
            }

            if need_ocr {
                if let Some(text) = state.ai.run_ocr(&img)? {
                    state.db.update_photo_ocr(photo.id, &text)?;
                    if !text.is_empty() {
                        fulltext_dirty = true;
                    }
                }
            }

            if need_face {
                if let Some(faces) = state.ai.run_face(&img)? {
                    let old_face_ids = state.db.clear_faces_for_photo(photo.id)?;
                    for old_fid in old_face_ids {
                        let _ = state.face_vectors.remove(old_fid as u64);
                    }
                    for face in faces {
                        // Incremental nearest-neighbor person clustering (cosine >= 0.52)
                        let nearest = state.face_vectors.search(&face.embedding, 3, None, 0.52);
                        let person_id = if let Some(hit) = nearest.first() {
                            match state.db.get_person_id_by_face(hit.id as i64)? {
                                Some(pid) => pid,
                                None => state.db.create_person(None)?,
                            }
                        } else {
                            state.db.create_person(None)?
                        };

                        let avatar_loc = if let Some(ref webp) = face.avatar_webp {
                            let loc = state.face_pack.append(webp)?;
                            Some((loc.pack_id, loc.offset, loc.length))
                        } else {
                            None
                        };

                        let fid = state.db.insert_face(
                            photo.id,
                            Some(person_id),
                            face.x,
                            face.y,
                            face.w,
                            face.h,
                            face.score,
                            avatar_loc,
                        )?;
                        state.face_vectors.upsert(fid as u64, &face.embedding)?;
                        fulltext_dirty = true;
                    }
                    let _ = state.face_pack.flush();
                    state.db.set_photo_index_flag(photo.id, FLAG_FACE)?;
                }
            }

            if fulltext_dirty {
                SearchEngine::sync_photo_fulltext(&state.db, &state.fulltext, photo.id, true)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Multi-keyframe video AI pipeline:
/// Extracts deduplicated visual keyframes via portable FFmpeg input-seek, then runs
/// SigLIP 2 (per-frame vector in `video_clip.lvec`), RapidOCR (per-frame + aggregated),
/// and InsightFace (person-deduplicated across frames so one person isn't duplicated 10x!).
fn run_video_ai_job(
    state: &AppState,
    photo: &crate::storage::db::PhotoRecord,
    need_clip: bool,
    need_ocr: bool,
    need_face: bool,
) -> anyhow::Result<()> {
    let Some(ffmpeg) = find_ffmpeg(state.cfg.models_root()) else {
        tracing::debug!("Skipping multi-frame video AI for photo {}: ffmpeg not found", photo.id);
        return Ok(());
    };
    let orig_path = state.cfg.resolve_original_path(&photo.orig_path);
    if !orig_path.exists() {
        return Ok(());
    }

    let keyframes = extract_video_keyframes(&ffmpeg, &orig_path, photo.duration_ms);
    if keyframes.is_empty() {
        return Ok(());
    }

    // Clear previous video frame entries & tombstones cleanly before writing fresh keyframes
    let old_frame_ids = state.db.clear_video_frames(photo.id)?;
    for old_fid in old_frame_ids {
        let _ = state.video_clip_vectors.remove(old_fid as u64);
    }

    if need_face {
        let old_face_ids = state.db.clear_faces_for_photo(photo.id)?;
        for old_fid in old_face_ids {
            let _ = state.face_vectors.remove(old_fid as u64);
        }
    }

    // Precompute CLIP embeddings for all video keyframes in parallel (up to 4 threads) so
    // DirectML Fixed-Batch GPU processes 4 keyframes in a single dispatch AND CPU SessionPool saturates!
    let clip_vecs: Vec<Option<Vec<f32>>> = if need_clip {
        if keyframes.len() <= 1 {
            keyframes
                .iter()
                .map(|kf| state.ai.encode_image_clip(&kf.image).ok().flatten())
                .collect()
        } else {
            let slots: Vec<parking_lot::Mutex<Option<Vec<f32>>>> = (0..keyframes.len())
                .map(|_| parking_lot::Mutex::new(None))
                .collect();
            let cursor = AtomicUsize::new(0);
            let n_threads = keyframes.len().min(4);
            std::thread::scope(|s| {
                for _ in 0..n_threads {
                    let kfs = &keyframes;
                    let out = &slots;
                    let cur = &cursor;
                    s.spawn(move || loop {
                        let idx = cur.fetch_add(1, Ordering::Relaxed);
                        if idx >= kfs.len() {
                            break;
                        }
                        if let Ok(Some(vec)) = state.ai.encode_image_clip(&kfs[idx].image) {
                            *out[idx].lock() = Some(vec);
                        }
                    });
                }
            });
            slots.into_iter().map(|m| m.into_inner()).collect()
        }
    } else {
        vec![None; keyframes.len()]
    };

    let mut seen_ocr_lines = std::collections::HashSet::new();
    let mut agg_ocr_lines = Vec::new();
    let mut seen_people_in_video = std::collections::HashSet::new();
    let mut stored_poster_clip = false;

    for (kf, clip_vec) in keyframes.into_iter().zip(clip_vecs.into_iter()) {
        let frame_ocr = if need_ocr {
            state.ai.run_ocr(&kf.image).ok().flatten().unwrap_or_default()
        } else {
            String::new()
        };

        if !frame_ocr.is_empty() {
            for line in frame_ocr.lines() {
                let t = line.trim();
                if !t.is_empty() && seen_ocr_lines.insert(t.to_string()) {
                    agg_ocr_lines.push(t.to_string());
                }
            }
        }

        let thumb_loc = if let Some(ref webp) = kf.thumb_webp {
            let loc = state.thumb_pack.append(webp)?;
            Some((loc.pack_id, loc.offset, loc.length))
        } else {
            None
        };

        let frame_id = state.db.insert_video_frame(
            photo.id,
            kf.timestamp_ms,
            if frame_ocr.is_empty() {
                None
            } else {
                Some(frame_ocr.as_str())
            },
            thumb_loc,
        )?;

        if need_clip {
            if let Some(vec) = clip_vec {
                state.video_clip_vectors.upsert(frame_id as u64, &vec)?;
                if !stored_poster_clip {
                    state.clip_vectors.upsert(photo.id as u64, &vec)?;
                    stored_poster_clip = true;
                }
            }
        }

        if need_face {
            if let Ok(Some(faces)) = state.ai.run_face(&kf.image) {
                for face in faces {
                    let nearest = state.face_vectors.search(&face.embedding, 3, None, 0.52);
                    let person_id = if let Some(hit) = nearest.first() {
                        match state.db.get_person_id_by_face(hit.id as i64)? {
                            Some(pid) => pid,
                            None => state.db.create_person(None)?,
                        }
                    } else {
                        state.db.create_person(None)?
                    };

                    // Keep one representative face entry per person in this video
                    if !seen_people_in_video.insert(person_id) {
                        continue;
                    }

                    let avatar_loc = if let Some(ref webp) = face.avatar_webp {
                        let loc = state.face_pack.append(webp)?;
                        Some((loc.pack_id, loc.offset, loc.length))
                    } else {
                        None
                    };
                    let fid = state.db.insert_face(
                        photo.id,
                        Some(person_id),
                        face.x,
                        face.y,
                        face.w,
                        face.h,
                        face.score,
                        avatar_loc,
                    )?;
                    state.face_vectors.upsert(fid as u64, &face.embedding)?;
                }
            }
        }
    }

    let _ = state.thumb_pack.flush();
    let _ = state.face_pack.flush();

    if need_clip && stored_poster_clip {
        state.db.set_photo_index_flag(photo.id, FLAG_CLIP)?;
    }
    if need_ocr {
        let joined = agg_ocr_lines.join("\n");
        state.db.update_photo_ocr(photo.id, &joined)?;
    }
    if need_face {
        state.db.set_photo_index_flag(photo.id, FLAG_FACE)?;
    }

    SearchEngine::sync_photo_fulltext(&state.db, &state.fulltext, photo.id, true)?;
    Ok(())
}

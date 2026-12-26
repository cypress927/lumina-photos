use crate::backup::backend::{connect_backend, BackupBackend};
use crate::backup::BackupProgress;
use crate::media::processor::process_media_file;
use crate::search::engine::SearchEngine;
use crate::search::vector::VectorIndex;
use crate::state::AppState;
use crate::storage::db::{
    BackupRunRecord, BackupTargetRecord, NewPhotoInput, FLAG_CLIP, FLAG_EXIF, FLAG_FACE,
    FLAG_FULLTEXT, FLAG_GEO, FLAG_OCR, FLAG_THUMB, FLAG_VISUAL,
};
use crate::storage::files::{
    hash_file_blake3, hash_file_quick_sha256, store_original_from_temp,
};
use crate::storage::pack::{PackLocation, PackStore};
use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use uuid::Uuid;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotObject {
    pub blake3: String,
    pub orig_path: String,
    pub filename: String,
    pub file_size: i64,
    pub media_type: String,
    pub taken_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotManifest {
    pub version: u32,
    pub snapshot_id: String,
    pub created_at: i64,
    pub total_photos: usize,
    pub total_videos: usize,
    pub total_bytes: i64,
    pub uploaded_new_files: usize,
    pub uploaded_new_bytes: i64,
    pub has_indexes: bool,
    pub objects: Vec<SnapshotObject>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteLatestCache {
    pub latest_snapshot_id: String,
    pub updated_at: i64,
    #[serde(default)]
    pub known_objects: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteSnapshotSummary {
    pub snapshot_id: String,
    pub created_at: i64,
    pub total_photos: usize,
    pub total_videos: usize,
    pub total_bytes: i64,
    pub uploaded_new_files: usize,
    pub uploaded_new_bytes: i64,
    pub has_indexes: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotDiffPreview {
    pub snapshot_id: String,
    pub created_at: i64,
    pub total_photos: usize,
    pub already_local: usize,
    pub missing_local: usize,
    pub missing_bytes: i64,
    pub has_indexes: bool,
    pub sample_missing_filenames: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PruneResult {
    pub removed_snapshots: Vec<String>,
    pub removed_objects: usize,
    pub remaining_snapshots: usize,
}

pub fn test_target_connection(target: &BackupTargetRecord) -> Result<String> {
    let mut backend = connect_backend(target)?;
    backend.test_connection()
}

/// Run a true incremental backup to `target`:
/// 1. Diffs local active photos against local `backup_synced_objects` + remote `latest.json`
/// 2. Uploads ONLY brand-new originals to remote `objects/<orig_path>`
/// 3. Exports an online transaction-consistent SQLite hot snapshot (`VACUUM INTO`) -> `library.zip`
/// 4. Optionally packages ALL indexes (`vectors/`, `packs/`, `fulltext/`) -> `indexes.zip`
/// 5. Commits `snapshots/<snap_id>/manifest.json` + updates `latest.json` + optional retention GC
pub fn run_incremental_backup(
    state: &AppState,
    target: &BackupTargetRecord,
    include_indexes_override: Option<bool>,
    cancel: &AtomicBool,
) -> Result<BackupRunRecord> {
    let started_at = Utc::now().timestamp_millis();
    let include_indexes = include_indexes_override.unwrap_or(target.include_indexes);
    let snapshot_id = format!(
        "{}_{}",
        Utc::now().format("%Y%m%d_%H%M%S"),
        &Uuid::new_v4().to_string()[..4]
    );

    let mut progress = BackupProgress {
        running: true,
        kind: "backup".into(),
        target_id: Some(target.id),
        target_name: Some(target.name.clone()),
        snapshot_id: Some(snapshot_id.clone()),
        phase: "正在连接远端存储...".into(),
        total_files: 0,
        done_files: 0,
        skipped_files: 0,
        total_bytes: 0,
        done_bytes: 0,
        current_file: None,
        speed_bps: 0,
        started_at,
        message: None,
    };
    state.backup.set_progress(state, progress.clone());

    let run_inner = (|| -> Result<BackupRunRecord> {
        let mut backend = connect_backend(target)?;
        backend.ensure_dir("objects")?;
        backend.ensure_dir("snapshots")?;

        // Merge local sync table with remote latest.json cache so fresh machines also stay incremental!
        let mut known_objects = state.db.get_synced_objects_map(target.id)?;
        if let Ok(raw) = backend.download_bytes("latest.json") {
            if let Ok(cache) = serde_json::from_slice::<RemoteLatestCache>(&raw) {
                for (b3, rel) in cache.known_objects {
                    known_objects.entry(b3).or_insert(rel);
                }
            }
        }

        let photos = state.db.list_all_active_photos_for_backup()?;
        let mut to_upload = Vec::new();
        let mut manifest_objects = Vec::with_capacity(photos.len());
        let mut total_videos = 0usize;
        let mut total_library_bytes = 0i64;
        let mut new_upload_bytes = 0u64;
        let mut skipped = 0usize;

        for p in &photos {
            if p.media_type == "video" {
                total_videos += 1;
            }
            total_library_bytes += p.file_size;
            manifest_objects.push(SnapshotObject {
                blake3: p.blake3.clone(),
                orig_path: p.orig_path.clone(),
                filename: p.filename.clone(),
                file_size: p.file_size,
                media_type: p.media_type.clone(),
                taken_at: p.taken_at,
            });
            if known_objects.contains_key(&p.blake3) {
                skipped += 1;
            } else {
                let local_orig = state.cfg.resolve_original_path(&p.orig_path);
                if local_orig.exists() {
                    let sz = fs::metadata(&local_orig).map(|m| m.len()).unwrap_or(0);
                    new_upload_bytes += sz;
                    to_upload.push((p.clone(), local_orig, sz));
                }
            }
        }

        progress.phase = if to_upload.is_empty() {
            "增量比对完成：原图无新增，正在导出数据库快照...".into()
        } else {
            format!("正在增量上传 {} 个新文件（跳过 {} 个已备份）...", to_upload.len(), skipped)
        };
        progress.total_files = to_upload.len();
        progress.skipped_files = skipped;
        progress.total_bytes = new_upload_bytes;
        state.backup.set_progress(state, progress.clone());

        let t_xfer = Instant::now();
        let mut last_emit = Instant::now();
        let mut uploaded_files = 0usize;
        let mut uploaded_bytes = 0u64;

        for (p, local_orig, _sz) in &to_upload {
            if cancel.load(Ordering::Relaxed) {
                anyhow::bail!("备份任务已取消");
            }
            let remote_obj_rel = format!("objects/{}", p.orig_path.replace('\\', "/"));
            progress.current_file = Some(p.filename.clone());
            state.backup.set_progress(state, progress.clone());

            // Check remote existence if local cache didn't know about it (extra safety for cross-PC reuse)
            let already_there = backend.exists(&remote_obj_rel).unwrap_or(false);
            if !already_there {
                let mut cb = |delta: u64| {
                    uploaded_bytes += delta;
                    progress.done_bytes = uploaded_bytes;
                    let secs = t_xfer.elapsed().as_secs_f64().max(0.1);
                    progress.speed_bps = (uploaded_bytes as f64 / secs) as u64;
                    if last_emit.elapsed() >= Duration::from_millis(250) {
                        state.backup.set_progress(state, progress.clone());
                        last_emit = Instant::now();
                    }
                };
                backend.upload_file(&remote_obj_rel, local_orig, cancel, &mut cb)?;
                uploaded_files += 1;
            } else {
                skipped += 1;
                progress.skipped_files = skipped;
            }

            state
                .db
                .record_synced_object(target.id, &p.blake3, &p.orig_path, p.file_size)?;
            known_objects.insert(p.blake3.clone(), p.orig_path.clone());
            progress.done_files += 1;
            state.backup.set_progress(state, progress.clone());
        }

        // Export consistent SQLite hot snapshot via VACUUM INTO + zip
        let tmp_dir = std::env::temp_dir().join(format!("lumina_backup_{}", Uuid::new_v4()));
        fs::create_dir_all(&tmp_dir)?;
        let cleanup_guard = TempDirGuard(tmp_dir.clone());

        progress.phase = "正在生成 SQLite 在线一致性快照并上传...".into();
        progress.current_file = Some("library.zip".into());
        state.backup.set_progress(state, progress.clone());

        let snap_db_path = tmp_dir.join("library.db");
        state.db.vacuum_into_file(&snap_db_path)?;
        let lib_zip_path = tmp_dir.join("library.zip");
        zip_single_file(&snap_db_path, "library.db", &lib_zip_path)?;
        let _ = fs::remove_file(&snap_db_path);

        let snap_dir_rel = format!("snapshots/{snapshot_id}");
        backend.ensure_dir(&snap_dir_rel)?;

        let mut db_cb = |delta: u64| {
            uploaded_bytes += delta;
            progress.done_bytes = uploaded_bytes;
            if last_emit.elapsed() >= Duration::from_millis(250) {
                state.backup.set_progress(state, progress.clone());
                last_emit = Instant::now();
            }
        };
        backend.upload_file(
            &format!("{snap_dir_rel}/library.zip"),
            &lib_zip_path,
            cancel,
            &mut db_cb,
        )?;
        let _ = fs::remove_file(&lib_zip_path);

        // Optional: package ALL indexes (vectors + thumbnail/preview/face packs + Tantivy fulltext)
        if include_indexes {
            if cancel.load(Ordering::Relaxed) {
                anyhow::bail!("备份任务已取消");
            }
            progress.phase = "正在打包全部索引（向量/缩略图包/全文索引）...".into();
            progress.current_file = Some("indexes.zip".into());
            state.backup.set_progress(state, progress.clone());

            let _ = state.thumb_pack.flush();
            let _ = state.preview_pack.flush();
            let _ = state.face_pack.flush();
            let _ = state.fulltext.commit();

            let idx_zip_path = tmp_dir.join("indexes.zip");
            build_indexes_zip(
                &idx_zip_path,
                &state.cfg.vectors_dir,
                &state.cfg.packs_dir,
                &state.cfg.fulltext_dir,
                cancel,
            )?;

            progress.phase = "正在上传全部索引包 (indexes.zip)...".into();
            state.backup.set_progress(state, progress.clone());

            let mut idx_cb = |delta: u64| {
                uploaded_bytes += delta;
                progress.done_bytes = uploaded_bytes;
                let secs = t_xfer.elapsed().as_secs_f64().max(0.1);
                progress.speed_bps = (uploaded_bytes as f64 / secs) as u64;
                if last_emit.elapsed() >= Duration::from_millis(250) {
                    state.backup.set_progress(state, progress.clone());
                    last_emit = Instant::now();
                }
            };
            backend.upload_file(
                &format!("{snap_dir_rel}/indexes.zip"),
                &idx_zip_path,
                cancel,
                &mut idx_cb,
            )?;
            let _ = fs::remove_file(&idx_zip_path);
        }

        // Commit manifest.json LAST so snapshot is atomic and complete
        let finished_at = Utc::now().timestamp_millis();
        let manifest = SnapshotManifest {
            version: 1,
            snapshot_id: snapshot_id.clone(),
            created_at: finished_at,
            total_photos: photos.len(),
            total_videos,
            total_bytes: total_library_bytes,
            uploaded_new_files: uploaded_files,
            uploaded_new_bytes: uploaded_bytes as i64,
            has_indexes: include_indexes,
            objects: manifest_objects,
        };
        let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
        backend.upload_bytes(&format!("{snap_dir_rel}/manifest.json"), &manifest_bytes)?;

        // Update latest.json cache
        let latest = RemoteLatestCache {
            latest_snapshot_id: snapshot_id.clone(),
            updated_at: finished_at,
            known_objects,
        };
        if let Ok(latest_bytes) = serde_json::to_vec(&latest) {
            let _ = backend.upload_bytes("latest.json", &latest_bytes);
        }

        // Apply retention policy automatically if configured
        let mut prune_note = String::new();
        if target.retention_count > 0 {
            progress.phase = format!("正在执行快照保留策略（保留最近 {} 份）...", target.retention_count);
            state.backup.set_progress(state, progress.clone());
            if let Ok(pr) = prune_snapshots_with_backend(
                &mut *backend,
                state,
                target,
                target.retention_count as usize,
            ) {
                if !pr.removed_snapshots.is_empty() {
                    prune_note = format!(
                        " · 已自动清理 {} 个过期快照与 {} 个孤儿对象",
                        pr.removed_snapshots.len(),
                        pr.removed_objects
                    );
                }
            }
        }

        drop(cleanup_guard);

        let msg = format!(
            "增量备份完成：新增上传 {} 个文件，跳过 {} 个未变更文件{}{}",
            uploaded_files,
            skipped,
            if include_indexes { " · 已包含全部索引" } else { " · 仅原图与数据库" },
            prune_note
        );
        let run = BackupRunRecord {
            id: 0,
            target_id: target.id,
            target_name: target.name.clone(),
            kind: "backup".into(),
            snapshot_id: Some(snapshot_id.clone()),
            status: "success".into(),
            include_indexes,
            total_files: photos.len() as i64,
            transferred_files: uploaded_files as i64,
            transferred_bytes: uploaded_bytes as i64,
            skipped_files: skipped as i64,
            message: Some(msg.clone()),
            started_at,
            finished_at,
        };
        let run_id = state.db.record_backup_run(&run)?;
        let _ = state.db.update_backup_target_status(
            target.id,
            Some(finished_at),
            "success",
            Some(&snapshot_id),
        );
        Ok(BackupRunRecord { id: run_id, ..run })
    })();

    let finished_at = Utc::now().timestamp_millis();
    match run_inner {
        Ok(run) => {
            state.backup.clear_running(state, run.message.clone());
            Ok(run)
        }
        Err(err) => {
            let cancelled = cancel.load(Ordering::Relaxed);
            let status_str = if cancelled { "cancelled" } else { "failed" };
            let msg = format!("{err:#}");
            let fail_run = BackupRunRecord {
                id: 0,
                target_id: target.id,
                target_name: target.name.clone(),
                kind: "backup".into(),
                snapshot_id: Some(snapshot_id),
                status: status_str.into(),
                include_indexes,
                total_files: progress.total_files as i64,
                transferred_files: progress.done_files as i64,
                transferred_bytes: progress.done_bytes as i64,
                skipped_files: progress.skipped_files as i64,
                message: Some(msg.clone()),
                started_at,
                finished_at,
            };
            let _ = state.db.record_backup_run(&fail_run);
            let _ = state
                .db
                .update_backup_target_status(target.id, None, status_str, None);
            state.backup.clear_running(state, Some(msg));
            Err(err)
        }
    }
}

pub fn list_remote_snapshots(target: &BackupTargetRecord) -> Result<Vec<RemoteSnapshotSummary>> {
    let mut backend = connect_backend(target)?;
    let dirs = backend.list_dir("snapshots")?;
    let mut out = Vec::new();
    for snap_id in dirs {
        let rel = format!("snapshots/{snap_id}/manifest.json");
        if let Ok(bytes) = backend.download_bytes(&rel) {
            if let Ok(m) = serde_json::from_slice::<SnapshotManifest>(&bytes) {
                out.push(RemoteSnapshotSummary {
                    snapshot_id: m.snapshot_id,
                    created_at: m.created_at,
                    total_photos: m.total_photos,
                    total_videos: m.total_videos,
                    total_bytes: m.total_bytes,
                    uploaded_new_files: m.uploaded_new_files,
                    uploaded_new_bytes: m.uploaded_new_bytes,
                    has_indexes: m.has_indexes,
                });
            }
        }
    }
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(out)
}

pub fn preview_snapshot_diff(
    state: &AppState,
    target: &BackupTargetRecord,
    snapshot_id: &str,
) -> Result<SnapshotDiffPreview> {
    let mut backend = connect_backend(target)?;
    let raw = backend
        .download_bytes(&format!("snapshots/{snapshot_id}/manifest.json"))
        .with_context(|| format!("找不到远端快照 {snapshot_id}"))?;
    let manifest: SnapshotManifest = serde_json::from_slice(&raw)?;

    let all_hashes: Vec<String> = manifest.objects.iter().map(|o| o.blake3.clone()).collect();
    let existing_map: HashMap<String, i64> = state
        .db
        .find_existing_hashes(&all_hashes)?
        .into_iter()
        .collect();

    let mut already_local = 0usize;
    let mut missing_local = 0usize;
    let mut missing_bytes = 0i64;
    let mut sample_missing = Vec::new();

    for obj in &manifest.objects {
        let has_local_row = existing_map.contains_key(&obj.blake3);
        let has_local_file = if let Some(&pid) = existing_map.get(&obj.blake3) {
            state
                .db
                .get_photo(pid)
                .ok()
                .flatten()
                .map(|p| state.cfg.resolve_original_path(&p.orig_path).exists())
                .unwrap_or(false)
        } else {
            false
        };

        if has_local_row && has_local_file {
            already_local += 1;
        } else {
            missing_local += 1;
            missing_bytes += obj.file_size;
            if sample_missing.len() < 12 {
                sample_missing.push(obj.filename.clone());
            }
        }
    }

    Ok(SnapshotDiffPreview {
        snapshot_id: manifest.snapshot_id,
        created_at: manifest.created_at,
        total_photos: manifest.total_photos,
        already_local,
        missing_local,
        missing_bytes,
        has_indexes: manifest.has_indexes,
        sample_missing_filenames: sample_missing,
    })
}

/// Restore photos (and optionally ALL indexes: CLIP / VideoCLIP / Face vectors + OCR + Pack thumbs)
/// from ANY historical snapshot cleanly without Windows file-lock issues or server restarts!
/// - `mode`: `"missing_only"` (default, safe merge) | `"full"` (full restore/reconcile)
/// - `restore_indexes`: when `false`, skips downloading `indexes.zip` completely and restores ONLY photos + metadata!
pub fn run_restore_snapshot(
    state: &AppState,
    target: &BackupTargetRecord,
    snapshot_id: &str,
    mode: &str,
    restore_indexes: bool,
    cancel: &AtomicBool,
) -> Result<BackupRunRecord> {
    let started_at = Utc::now().timestamp_millis();
    let full_mode = mode.eq_ignore_ascii_case("full");

    let mut progress = BackupProgress {
        running: true,
        kind: "restore".into(),
        target_id: Some(target.id),
        target_name: Some(target.name.clone()),
        snapshot_id: Some(snapshot_id.to_string()),
        phase: "正在读取快照清单与数据库...".into(),
        total_files: 0,
        done_files: 0,
        skipped_files: 0,
        total_bytes: 0,
        done_bytes: 0,
        current_file: None,
        speed_bps: 0,
        started_at,
        message: None,
    };
    state.backup.set_progress(state, progress.clone());

    let run_inner = (|| -> Result<BackupRunRecord> {
        let mut backend = connect_backend(target)?;
        let raw_manifest = backend
            .download_bytes(&format!("snapshots/{snapshot_id}/manifest.json"))
            .with_context(|| format!("无法读取远端快照清单 snapshots/{snapshot_id}/manifest.json"))?;
        let manifest: SnapshotManifest = serde_json::from_slice(&raw_manifest)?;

        let tmp_dir = std::env::temp_dir().join(format!("lumina_restore_{}", Uuid::new_v4()));
        fs::create_dir_all(&tmp_dir)?;
        let _cleanup = TempDirGuard(tmp_dir.clone());

        // Download & extract snapshot SQLite database (read-only)
        let lib_zip = tmp_dir.join("library.zip");
        let mut dummy_cb = |_: u64| {};
        backend.download_file(
            &format!("snapshots/{snapshot_id}/library.zip"),
            &lib_zip,
            cancel,
            &mut dummy_cb,
        )?;
        unzip_to_dir(&lib_zip, &tmp_dir)?;
        let _ = fs::remove_file(&lib_zip);

        let snap_db_path = tmp_dir.join("library.db");
        let snap_conn = Connection::open_with_flags(&snap_db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| "无法打开快照中的 library.db")?;

        // Optionally download & extract snapshot indexes ONLY when requested AND available!
        let use_snap_indexes = restore_indexes && manifest.has_indexes;
        let idx_dir = tmp_dir.join("idx");
        let mut snap_clip: Option<VectorIndex> = None;
        let mut snap_video_clip: Option<VectorIndex> = None;
        let mut snap_visual: Option<VectorIndex> = None;
        let mut snap_face_vec: Option<VectorIndex> = None;
        let mut snap_thumb_pack: Option<PackStore> = None;
        let mut snap_preview_pack: Option<PackStore> = None;
        let mut snap_face_pack: Option<PackStore> = None;

        if use_snap_indexes {
            progress.phase = "正在下载并解压快照索引包 (indexes.zip)...".into();
            progress.current_file = Some("indexes.zip".into());
            state.backup.set_progress(state, progress.clone());

            let idx_zip = tmp_dir.join("indexes.zip");
            let mut last_e = Instant::now();
            let t0 = Instant::now();
            let mut idx_bytes = 0u64;
            let mut idx_cb = |d: u64| {
                idx_bytes += d;
                progress.done_bytes = idx_bytes;
                progress.speed_bps = (idx_bytes as f64 / t0.elapsed().as_secs_f64().max(0.1)) as u64;
                if last_e.elapsed() >= Duration::from_millis(250) {
                    state.backup.set_progress(state, progress.clone());
                    last_e = Instant::now();
                }
            };
            if backend
                .download_file(
                    &format!("snapshots/{snapshot_id}/indexes.zip"),
                    &idx_zip,
                    cancel,
                    &mut idx_cb,
                )
                .is_ok()
            {
                let _ = unzip_to_dir(&idx_zip, &idx_dir);
                let _ = fs::remove_file(&idx_zip);

                let vdir = idx_dir.join("vectors");
                let pdir = idx_dir.join("packs");
                if vdir.join("clip.lvec").exists() {
                    snap_clip = VectorIndex::open(vdir.join("clip.lvec")).ok();
                }
                if vdir.join("video_clip.lvec").exists() {
                    snap_video_clip = VectorIndex::open(vdir.join("video_clip.lvec")).ok();
                }
                if vdir.join("visual.lvec").exists() {
                    snap_visual = VectorIndex::open(vdir.join("visual.lvec")).ok();
                }
                if vdir.join("face.lvec").exists() {
                    snap_face_vec = VectorIndex::open(vdir.join("face.lvec")).ok();
                }
                if pdir.exists() {
                    snap_thumb_pack = PackStore::open(&pdir, "thumbs").ok();
                    snap_preview_pack = PackStore::open(&pdir, "previews").ok();
                    snap_face_pack = PackStore::open(&pdir, "faces").ok();
                }
            }
        }

        // Load all active photo metadata from snap.db keyed by blake3
        let snap_photos = load_snap_photos(&snap_conn)?;
        let snap_albums_by_photo = load_snap_photo_albums(&snap_conn)?;
        let snap_tags_by_photo = load_snap_photo_tags(&snap_conn)?;
        let snap_smart_albums = load_snap_smart_albums(&snap_conn)?;

        let all_hashes: Vec<String> = manifest.objects.iter().map(|o| o.blake3.clone()).collect();
        let existing_map: HashMap<String, i64> = state
            .db
            .find_existing_hashes(&all_hashes)?
            .into_iter()
            .collect();

        // Filter worklist
        let mut work = Vec::new();
        let mut skipped = 0usize;
        let mut est_bytes = 0u64;

        for obj in &manifest.objects {
            let existing_id = existing_map.get(&obj.blake3).copied();
            let file_ok = existing_id
                .and_then(|pid| state.db.get_photo(pid).ok().flatten())
                .map(|p| state.cfg.resolve_original_path(&p.orig_path).exists())
                .unwrap_or(false);

            if existing_id.is_some() && file_ok && !full_mode {
                skipped += 1;
                continue;
            }
            if !file_ok {
                est_bytes += obj.file_size.max(0) as u64;
            }
            work.push((obj.clone(), existing_id, file_ok));
        }

        progress.phase = format!(
            "正在从快照恢复 {} 张照片（跳过 {} 张本地已有）...",
            work.len(),
            skipped
        );
        progress.total_files = work.len();
        progress.skipped_files = skipped;
        progress.total_bytes = est_bytes;
        progress.done_bytes = 0;
        state.backup.set_progress(state, progress.clone());

        let t_dl = Instant::now();
        let mut last_emit = Instant::now();
        let mut downloaded_bytes = 0u64;
        let mut restored_files = 0usize;
        let mut snap_person_map: HashMap<i64, i64> = HashMap::new(); // snap_person_id -> local_person_id

        for (obj, existing_id, file_ok) in &work {
            if cancel.load(Ordering::Relaxed) {
                anyhow::bail!("恢复任务已取消");
            }
            progress.current_file = Some(obj.filename.clone());
            state.backup.set_progress(state, progress.clone());

            let sp = snap_photos.get(&obj.blake3);

            // Reconcile existing photo in `full` mode without re-downloading its intact original
            if let (Some(pid), true) = (*existing_id, *file_ok) {
                if let Some(meta) = sp {
                    if let Some(ref cid) = meta.cloud_asset_id {
                        let _ = state.db.backfill_cloud_asset_id(pid, cid);
                    }
                    if let Some(ref qh) = meta.quick_hash {
                        let _ = state.db.set_photo_quick_hash(pid, qh);
                    }
                    restore_photo_associations(
                        state,
                        pid,
                        meta,
                        snap_albums_by_photo.get(&meta.id),
                        snap_tags_by_photo.get(&meta.id),
                    )?;
                    if use_snap_indexes {
                        restore_photo_indexes_from_snap(
                            state,
                            &snap_conn,
                            meta,
                            pid,
                            snap_clip.as_ref(),
                            snap_video_clip.as_ref(),
                            snap_visual.as_ref(),
                            snap_face_vec.as_ref(),
                            snap_thumb_pack.as_ref(),
                            snap_face_pack.as_ref(),
                            &mut snap_person_map,
                        )?;
                    }
                    let _ = SearchEngine::sync_photo_fulltext(&state.db, &state.fulltext, pid, false);
                }
                let _ = state
                    .db
                    .record_synced_object(target.id, &obj.blake3, &obj.orig_path, obj.file_size);
                skipped += 1;
                progress.done_files += 1;
                progress.skipped_files = skipped;
                state.backup.set_progress(state, progress.clone());
                continue;
            }

            // Download original from remote `objects/<orig_path>` and verify BLAKE3 integrity!
            let remote_rel = format!("objects/{}", obj.orig_path.replace('\\', "/"));
            let staged = tmp_dir.join(format!("dl_{}.part", Uuid::new_v4()));
            let mut dl_ok = false;
            for attempt in 0..2 {
                let mut cb = |delta: u64| {
                    downloaded_bytes += delta;
                    progress.done_bytes = downloaded_bytes;
                    let secs = t_dl.elapsed().as_secs_f64().max(0.1);
                    progress.speed_bps = (downloaded_bytes as f64 / secs) as u64;
                    if last_emit.elapsed() >= Duration::from_millis(250) {
                        state.backup.set_progress(state, progress.clone());
                        last_emit = Instant::now();
                    }
                };
                backend.download_file(&remote_rel, &staged, cancel, &mut cb)?;
                let got_hash = hash_file_blake3(&staged)?;
                if got_hash == obj.blake3 {
                    dl_ok = true;
                    break;
                }
                tracing::warn!(
                    "BLAKE3 mismatch restoring {} (attempt {}): expected {}, got {}",
                    obj.filename,
                    attempt + 1,
                    obj.blake3,
                    got_hash
                );
                let _ = fs::remove_file(&staged);
            }
            if !dl_ok {
                anyhow::bail!("恢复文件 {} 完整性校验失败 (BLAKE3 不匹配)", obj.filename);
            }

            // If DB row already existed but disk original was missing, simply put the original file back!
            if let Some(pid) = *existing_id {
                if let Some(existing_photo) = state.db.get_photo(pid)? {
                    let dest = state.cfg.resolve_original_path(&existing_photo.orig_path);
                    if let Some(parent) = dest.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    if fs::rename(&staged, &dest).is_err() {
                        fs::copy(&staged, &dest)?;
                        let _ = fs::remove_file(&staged);
                    }
                    restored_files += 1;
                    progress.done_files += 1;
                    state.backup.set_progress(state, progress.clone());
                    continue;
                }
            }

            // Brand-new local restore: store original and rebuild/copy metadata & optional mirror indexes!
            let taken_at = sp.map(|m| m.taken_at).unwrap_or(obj.taken_at);
            let filename = sp
                .map(|m| m.filename.clone())
                .unwrap_or_else(|| obj.filename.clone());
            let file_size = fs::metadata(&staged).map(|m| m.len() as i64).unwrap_or(obj.file_size);
            // Preserve cross-platform mobile sync fingerprints (`quick_hash` + `cloud_asset_id`) ALWAYS,
            // even on photos-only restore, so iOS/Android phones keep zero-reupload incremental sync!
            let quick_hash = sp
                .and_then(|m| m.quick_hash.clone())
                .filter(|s| !s.is_empty())
                .or_else(|| hash_file_quick_sha256(&staged).ok());
            let cloud_asset_id = sp.and_then(|m| m.cloud_asset_id.clone());

            // Try reusing cached WebP thumb, preview & 256d visual vector from snapshot PackStore/VectorIndex
            // when `use_snap_indexes` -> ZERO image re-decoding needed (pure mirror-speed restore!)
            let mut thumb_loc: Option<PackLocation> = None;
            let mut preview_loc: Option<PackLocation> = None;
            let mut snap_visual_vec: Option<Vec<f32>> = None;
            if use_snap_indexes {
                if let (Some(meta), Some(ref stp)) = (sp, &snap_thumb_pack) {
                    if let (Some(pid), Some(off), Some(len)) =
                        (meta.thumb_pack_id, meta.thumb_offset, meta.thumb_len)
                    {
                        if let Ok(bytes) = stp.read(PackLocation {
                            pack_id: pid,
                            offset: off,
                            length: len,
                        }) {
                            thumb_loc = state.thumb_pack.append(&bytes).ok();
                        }
                    }
                }
                if let (Some(meta), Some(ref spp)) = (sp, &snap_preview_pack) {
                    if let (Some(pid), Some(off), Some(len)) =
                        (meta.preview_pack_id, meta.preview_offset, meta.preview_len)
                    {
                        if let Ok(bytes) = spp.read(PackLocation {
                            pack_id: pid,
                            offset: off,
                            length: len,
                        }) {
                            preview_loc = state.preview_pack.append(&bytes).ok();
                        }
                    }
                }
                if let (Some(meta), Some(ref sv)) = (sp, &snap_visual) {
                    snap_visual_vec = sv.get_vector_f32(meta.id as u64);
                }
            }

            let processed = if thumb_loc.is_none() || sp.is_none() {
                Some(process_media_file(
                    &staged,
                    &filename,
                    Some(taken_at),
                    &state.geocoder,
                    state.cfg.models_root(),
                )?)
            } else {
                None
            };

            if thumb_loc.is_none() {
                if let Some(ref proc) = processed {
                    if let Some(ref b) = proc.thumb_webp {
                        thumb_loc = state.thumb_pack.append(b).ok();
                    }
                }
            }
            if preview_loc.is_none() {
                if let Some(ref proc) = processed {
                    if let Some(ref b) = proc.preview_webp {
                        preview_loc = state.preview_pack.append(b).ok();
                    }
                }
            }

            let (rel_path, _) = store_original_from_temp(
                &state.cfg.originals_dir,
                &staged,
                &obj.blake3,
                &filename,
                taken_at,
            )?;

            let mut flags = FLAG_EXIF | FLAG_FULLTEXT;
            if thumb_loc.is_some() {
                flags |= FLAG_THUMB;
            }
            let loc_name = sp
                .and_then(|m| m.location_name.clone())
                .or_else(|| processed.as_ref().and_then(|p| p.location_name.clone()));
            if loc_name.is_some() {
                flags |= FLAG_GEO;
            }
            let visual_emb = snap_visual_vec
                .or_else(|| processed.as_ref().and_then(|p| p.visual_embedding.clone()));
            if visual_emb.is_some() {
                flags |= FLAG_VISUAL;
            }

            let new_id = state.db.insert_photo(&NewPhotoInput {
                blake3: obj.blake3.clone(),
                filename: filename.clone(),
                orig_path: rel_path,
                file_size,
                mime_type: sp
                    .map(|m| m.mime_type.clone())
                    .or_else(|| processed.as_ref().map(|p| p.mime_type.clone()))
                    .unwrap_or_else(|| "application/octet-stream".into()),
                media_type: sp
                    .map(|m| m.media_type.clone())
                    .or_else(|| processed.as_ref().map(|p| p.media_type.clone()))
                    .unwrap_or_else(|| obj.media_type.clone()),
                width: sp
                    .map(|m| m.width)
                    .filter(|&w| w > 0)
                    .or_else(|| processed.as_ref().map(|p| p.width))
                    .unwrap_or(0),
                height: sp
                    .map(|m| m.height)
                    .filter(|&h| h > 0)
                    .or_else(|| processed.as_ref().map(|p| p.height))
                    .unwrap_or(0),
                thumbhash: sp
                    .and_then(|m| m.thumbhash.clone())
                    .or_else(|| processed.as_ref().and_then(|p| p.thumbhash_b64.clone())),
                thumb_pack_id: thumb_loc.map(|l| l.pack_id),
                thumb_offset: thumb_loc.map(|l| l.offset),
                thumb_len: thumb_loc.map(|l| l.length),
                preview_pack_id: preview_loc.map(|l| l.pack_id),
                preview_offset: preview_loc.map(|l| l.offset),
                preview_len: preview_loc.map(|l| l.length),
                taken_at,
                camera_make: sp
                    .and_then(|m| m.camera_make.clone())
                    .or_else(|| processed.as_ref().and_then(|p| p.exif.camera_make.clone())),
                camera_model: sp
                    .and_then(|m| m.camera_model.clone())
                    .or_else(|| processed.as_ref().and_then(|p| p.exif.camera_model.clone())),
                lens_model: sp
                    .and_then(|m| m.lens_model.clone())
                    .or_else(|| processed.as_ref().and_then(|p| p.exif.lens_model.clone())),
                focal_length: sp
                    .and_then(|m| m.focal_length)
                    .or_else(|| processed.as_ref().and_then(|p| p.exif.focal_length)),
                aperture: sp
                    .and_then(|m| m.aperture)
                    .or_else(|| processed.as_ref().and_then(|p| p.exif.aperture)),
                shutter_speed: sp
                    .and_then(|m| m.shutter_speed.clone())
                    .or_else(|| processed.as_ref().and_then(|p| p.exif.shutter_speed.clone())),
                iso: sp
                    .and_then(|m| m.iso)
                    .or_else(|| processed.as_ref().and_then(|p| p.exif.iso)),
                gps_lat: sp
                    .and_then(|m| m.gps_lat)
                    .or_else(|| processed.as_ref().and_then(|p| p.exif.gps_lat)),
                gps_lon: sp
                    .and_then(|m| m.gps_lon)
                    .or_else(|| processed.as_ref().and_then(|p| p.exif.gps_lon)),
                country: sp
                    .and_then(|m| m.country.clone())
                    .or_else(|| processed.as_ref().and_then(|p| p.country.clone())),
                admin1: sp
                    .and_then(|m| m.admin1.clone())
                    .or_else(|| processed.as_ref().and_then(|p| p.admin1.clone())),
                city: sp
                    .and_then(|m| m.city.clone())
                    .or_else(|| processed.as_ref().and_then(|p| p.city.clone())),
                location_name: loc_name,
                dominant_color: sp
                    .and_then(|m| m.dominant_color.clone())
                    .or_else(|| processed.as_ref().and_then(|p| p.dominant_color.clone())),
                duration_ms: sp
                    .and_then(|m| m.duration_ms)
                    .or_else(|| processed.as_ref().and_then(|p| p.duration_ms)),
                index_flags: flags,
                quick_hash,
                cloud_asset_id,
            })?;

            if let Some(ref vis) = visual_emb {
                let _ = state.visual_vectors.upsert(new_id as u64, vis);
            }

            if let Some(meta) = sp {
                restore_photo_associations(
                    state,
                    new_id,
                    meta,
                    snap_albums_by_photo.get(&meta.id),
                    snap_tags_by_photo.get(&meta.id),
                )?;

                if use_snap_indexes {
                    restore_photo_indexes_from_snap(
                        state,
                        &snap_conn,
                        meta,
                        new_id,
                        snap_clip.as_ref(),
                        snap_video_clip.as_ref(),
                        snap_visual.as_ref(),
                        snap_face_vec.as_ref(),
                        snap_thumb_pack.as_ref(),
                        snap_face_pack.as_ref(),
                        &mut snap_person_map,
                    )?;
                }
            }

            // Record remote object as synced so next incremental backup skips it cleanly!
            let _ = state
                .db
                .record_synced_object(target.id, &obj.blake3, &obj.orig_path, file_size);

            let _ = SearchEngine::sync_photo_fulltext(&state.db, &state.fulltext, new_id, false);

            // If user opted NOT to restore indexes (or snapshot had none), enqueue fresh AI indexing if models exist
            if !use_snap_indexes && (state.ai.has_clip() || state.ai.has_ocr() || state.ai.has_face()) {
                let _ = state.db.enqueue_job(new_id, "ai_index", 50);
            }

            restored_files += 1;
            progress.done_files += 1;
            state.backup.set_progress(state, progress.clone());
        }

        // Restore smart albums (deduplicated by name)
        if !snap_smart_albums.is_empty() {
            let existing_albums: HashSet<String> = state
                .db
                .list_albums()
                .unwrap_or_default()
                .into_iter()
                .map(|a| a.name)
                .collect();
            for (name, desc, smart_q) in snap_smart_albums {
                if !existing_albums.contains(&name) {
                    let _ = state.db.create_album(
                        &name,
                        desc.as_deref(),
                        true,
                        smart_q.as_deref(),
                    );
                }
            }
        }

        // Mirror-grade auxiliary state restoration in `full` mode:
        // Restore search_history & non-hardware user preferences (throttle_mode) seamlessly
        // without clobbering the restored machine's own hardware fingerprint PerfProfile!
        if full_mode {
            restore_mirror_auxiliary_state(state, &snap_conn);
        }

        let _ = state.thumb_pack.flush();
        let _ = state.preview_pack.flush();
        let _ = state.face_pack.flush();
        let _ = state.fulltext.commit();
        if !use_snap_indexes {
            state.pipeline.notify_new_work();
        }
        state.emit(
            "photo_added",
            serde_json::json!({ "restored": restored_files }),
        );

        let finished_at = Utc::now().timestamp_millis();
        let msg = format!(
            "恢复完成：成功恢复 {} 个原文件（跳过 {} 个已有）· {}",
            restored_files,
            skipped,
            if use_snap_indexes {
                "已同步恢复快照中的 AI 向量、OCR 与人脸聚类索引"
            } else if restore_indexes && !manifest.has_indexes {
                "该快照未含索引包，仅恢复照片与元数据"
            } else {
                "仅恢复照片与元数据（未恢复索引）"
            }
        );
        let run = BackupRunRecord {
            id: 0,
            target_id: target.id,
            target_name: target.name.clone(),
            kind: "restore".into(),
            snapshot_id: Some(snapshot_id.to_string()),
            status: "success".into(),
            include_indexes: use_snap_indexes,
            total_files: manifest.total_photos as i64,
            transferred_files: restored_files as i64,
            transferred_bytes: downloaded_bytes as i64,
            skipped_files: skipped as i64,
            message: Some(msg.clone()),
            started_at,
            finished_at,
        };
        let run_id = state.db.record_backup_run(&run)?;
        Ok(BackupRunRecord { id: run_id, ..run })
    })();

    let finished_at = Utc::now().timestamp_millis();
    match run_inner {
        Ok(run) => {
            state.backup.clear_running(state, run.message.clone());
            Ok(run)
        }
        Err(err) => {
            let cancelled = cancel.load(Ordering::Relaxed);
            let status_str = if cancelled { "cancelled" } else { "failed" };
            let msg = format!("{err:#}");
            let fail_run = BackupRunRecord {
                id: 0,
                target_id: target.id,
                target_name: target.name.clone(),
                kind: "restore".into(),
                snapshot_id: Some(snapshot_id.to_string()),
                status: status_str.into(),
                include_indexes: restore_indexes,
                total_files: progress.total_files as i64,
                transferred_files: progress.done_files as i64,
                transferred_bytes: progress.done_bytes as i64,
                skipped_files: progress.skipped_files as i64,
                message: Some(msg.clone()),
                started_at,
                finished_at,
            };
            let _ = state.db.record_backup_run(&fail_run);
            state.backup.clear_running(state, Some(msg));
            Err(err)
        }
    }
}

pub fn run_prune_snapshots(
    state: &AppState,
    target: &BackupTargetRecord,
    keep_count: usize,
) -> Result<PruneResult> {
    let started_at = Utc::now().timestamp_millis();
    let mut backend = connect_backend(target)?;
    let res = prune_snapshots_with_backend(&mut *backend, state, target, keep_count)?;
    let finished_at = Utc::now().timestamp_millis();
    let msg = format!(
        "清理完成：删除 {} 个旧快照、回收 {} 个无引用远端对象，剩余 {} 个快照",
        res.removed_snapshots.len(),
        res.removed_objects,
        res.remaining_snapshots
    );
    let _ = state.db.record_backup_run(&BackupRunRecord {
        id: 0,
        target_id: target.id,
        target_name: target.name.clone(),
        kind: "prune".into(),
        snapshot_id: None,
        status: "success".into(),
        include_indexes: false,
        total_files: res.removed_snapshots.len() as i64,
        transferred_files: res.removed_objects as i64,
        transferred_bytes: 0,
        skipped_files: res.remaining_snapshots as i64,
        message: Some(msg),
        started_at,
        finished_at,
    });
    Ok(res)
}

fn prune_snapshots_with_backend(
    backend: &mut dyn BackupBackend,
    state: &AppState,
    target: &BackupTargetRecord,
    keep_count: usize,
) -> Result<PruneResult> {
    let keep = keep_count.max(1);
    let dirs = backend.list_dir("snapshots")?;
    let mut manifests = Vec::new();
    for snap_id in dirs {
        if let Ok(raw) = backend.download_bytes(&format!("snapshots/{snap_id}/manifest.json")) {
            if let Ok(m) = serde_json::from_slice::<SnapshotManifest>(&raw) {
                manifests.push(m);
            }
        }
    }
    manifests.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    if manifests.len() <= keep {
        return Ok(PruneResult {
            removed_snapshots: Vec::new(),
            removed_objects: 0,
            remaining_snapshots: manifests.len(),
        });
    }

    let kept = &manifests[..keep];
    let to_remove = &manifests[keep..];

    let mut referenced_blake3: HashMap<String, String> = HashMap::new();
    for m in kept {
        for obj in &m.objects {
            referenced_blake3.insert(obj.blake3.clone(), obj.orig_path.clone());
        }
    }

    let mut orphan_objects: HashMap<String, String> = HashMap::new();
    let mut removed_snaps = Vec::new();
    for m in to_remove {
        for obj in &m.objects {
            if !referenced_blake3.contains_key(&obj.blake3) {
                orphan_objects.insert(obj.blake3.clone(), obj.orig_path.clone());
            }
        }
        let _ = backend.delete_dir_all(&format!("snapshots/{}", m.snapshot_id));
        removed_snaps.push(m.snapshot_id.clone());
    }

    let mut removed_obj_count = 0usize;
    let mut removed_b3s = Vec::new();
    for (b3, orig_path) in orphan_objects {
        let rel = format!("objects/{}", orig_path.replace('\\', "/"));
        if backend.delete_file(&rel).is_ok() {
            removed_obj_count += 1;
            removed_b3s.push(b3);
        }
    }
    let _ = state.db.remove_synced_objects(target.id, &removed_b3s);

    // Refresh remote latest.json
    if let Some(latest_snap) = kept.first() {
        let latest = RemoteLatestCache {
            latest_snapshot_id: latest_snap.snapshot_id.clone(),
            updated_at: Utc::now().timestamp_millis(),
            known_objects: referenced_blake3,
        };
        if let Ok(bytes) = serde_json::to_vec(&latest) {
            let _ = backend.upload_bytes("latest.json", &bytes);
        }
    }

    Ok(PruneResult {
        removed_snapshots: removed_snaps,
        removed_objects: removed_obj_count,
        remaining_snapshots: kept.len(),
    })
}

// ---- Snapshot SQLite Read & Restore Helpers ----

struct SnapPhotoMeta {
    id: i64,
    blake3: String,
    filename: String,
    mime_type: String,
    media_type: String,
    width: i32,
    height: i32,
    thumbhash: Option<String>,
    thumb_pack_id: Option<u32>,
    thumb_offset: Option<u64>,
    thumb_len: Option<u32>,
    preview_pack_id: Option<u32>,
    preview_offset: Option<u64>,
    preview_len: Option<u32>,
    taken_at: i64,
    camera_make: Option<String>,
    camera_model: Option<String>,
    lens_model: Option<String>,
    focal_length: Option<f64>,
    aperture: Option<f64>,
    shutter_speed: Option<String>,
    iso: Option<i32>,
    gps_lat: Option<f64>,
    gps_lon: Option<f64>,
    country: Option<String>,
    admin1: Option<String>,
    city: Option<String>,
    location_name: Option<String>,
    ocr_text: Option<String>,
    dominant_color: Option<String>,
    duration_ms: Option<i64>,
    is_favorite: bool,
    index_flags: i64,
    quick_hash: Option<String>,
    cloud_asset_id: Option<String>,
}

fn snap_table_has_col(conn: &Connection, table: &str, col: &str) -> bool {
    conn.prepare(&format!("PRAGMA table_info({table})"))
        .ok()
        .and_then(|mut s| {
            let found = s
                .query_map([], |r| r.get::<_, String>(1))
                .ok()?
                .flatten()
                .any(|c| c.eq_ignore_ascii_case(col));
            Some(found)
        })
        .unwrap_or(false)
}

fn load_snap_photos(conn: &Connection) -> Result<HashMap<String, SnapPhotoMeta>> {
    let has_qh = snap_table_has_col(conn, "photos", "quick_hash");
    let has_cid = snap_table_has_col(conn, "photos", "cloud_asset_id");
    let qh_expr = if has_qh { "quick_hash" } else { "NULL" };
    let cid_expr = if has_cid { "cloud_asset_id" } else { "NULL" };
    let sql = format!(
        "SELECT id, blake3, filename, mime_type, media_type, width, height, thumbhash,
                thumb_pack_id, thumb_offset, thumb_len, preview_pack_id, preview_offset, preview_len,
                taken_at, camera_make, camera_model, lens_model, focal_length, aperture,
                shutter_speed, iso, gps_lat, gps_lon, country, admin1, city, location_name,
                ocr_text, dominant_color, duration_ms, is_favorite, index_flags,
                {qh_expr}, {cid_expr}
         FROM photos WHERE is_deleted = 0"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut map = HashMap::new();
    let rows = stmt.query_map([], |r| {
        Ok(SnapPhotoMeta {
            id: r.get(0)?,
            blake3: r.get(1)?,
            filename: r.get(2)?,
            mime_type: r.get(3)?,
            media_type: r.get(4)?,
            width: r.get(5)?,
            height: r.get(6)?,
            thumbhash: r.get(7)?,
            thumb_pack_id: r.get::<_, Option<i64>>(8)?.map(|v| v as u32),
            thumb_offset: r.get::<_, Option<i64>>(9)?.map(|v| v as u64),
            thumb_len: r.get::<_, Option<i64>>(10)?.map(|v| v as u32),
            preview_pack_id: r.get::<_, Option<i64>>(11)?.map(|v| v as u32),
            preview_offset: r.get::<_, Option<i64>>(12)?.map(|v| v as u64),
            preview_len: r.get::<_, Option<i64>>(13)?.map(|v| v as u32),
            taken_at: r.get(14)?,
            camera_make: r.get(15)?,
            camera_model: r.get(16)?,
            lens_model: r.get(17)?,
            focal_length: r.get(18)?,
            aperture: r.get(19)?,
            shutter_speed: r.get(20)?,
            iso: r.get(21)?,
            gps_lat: r.get(22)?,
            gps_lon: r.get(23)?,
            country: r.get(24)?,
            admin1: r.get(25)?,
            city: r.get(26)?,
            location_name: r.get(27)?,
            ocr_text: r.get(28)?,
            dominant_color: r.get(29)?,
            duration_ms: r.get(30)?,
            is_favorite: r.get::<_, i64>(31)? != 0,
            index_flags: r.get(32)?,
            quick_hash: r.get(33)?,
            cloud_asset_id: r.get(34)?,
        })
    })?;
    for r in rows {
        let m = r?;
        map.insert(m.blake3.clone(), m);
    }
    Ok(map)
}

fn restore_mirror_auxiliary_state(state: &AppState, snap_conn: &Connection) {
    if let Ok(mut stmt) = snap_conn.prepare("SELECT query, used_at, hits FROM search_history") {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
        }) {
            for r in rows.flatten() {
                let _ = state.db.restore_search_history_entry(&r.0, r.1, r.2);
            }
        }
    }
    if let Ok(mut stmt) = snap_conn.prepare("SELECT key, value FROM kv_settings") {
        if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
            for (k, v) in rows.flatten() {
                // Keep per-machine hardware perf_profile scoped cleanly to its own machine_id!
                if k == "throttle_mode" {
                    let _ = state.db.set_setting(&k, &v);
                    state
                        .pipeline
                        .set_mode(crate::pipeline::worker::ThrottleMode::from_str_lossy(&v));
                }
            }
        }
    }
}

fn load_snap_photo_albums(conn: &Connection) -> Result<HashMap<i64, Vec<String>>> {
    let mut stmt = conn.prepare(
        "SELECT ap.photo_id, a.name
         FROM album_photos ap
         JOIN albums a ON a.id = ap.album_id
         WHERE a.is_smart = 0",
    )?;
    let mut map: HashMap<i64, Vec<String>> = HashMap::new();
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    for r in rows {
        let (pid, name) = r?;
        map.entry(pid).or_default().push(name);
    }
    Ok(map)
}

fn load_snap_photo_tags(conn: &Connection) -> Result<HashMap<i64, Vec<String>>> {
    let mut stmt = conn.prepare(
        "SELECT pt.photo_id, t.name FROM photo_tags pt JOIN tags t ON t.id = pt.tag_id",
    )?;
    let mut map: HashMap<i64, Vec<String>> = HashMap::new();
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    for r in rows {
        let (pid, name) = r?;
        map.entry(pid).or_default().push(name);
    }
    Ok(map)
}

fn load_snap_smart_albums(conn: &Connection) -> Result<Vec<(String, Option<String>, Option<String>)>> {
    let mut stmt = conn.prepare(
        "SELECT name, description, smart_query FROM albums WHERE is_smart = 1",
    )?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn restore_photo_associations(
    state: &AppState,
    local_photo_id: i64,
    meta: &SnapPhotoMeta,
    albums: Option<&Vec<String>>,
    tags: Option<&Vec<String>>,
) -> Result<()> {
    if meta.is_favorite {
        let _ = state.db.set_photo_favorite_single(local_photo_id, true);
    }
    if let Some(album_names) = albums {
        for aname in album_names {
            if let Ok(aid) = state.db.find_or_create_album(aname) {
                let _ = state.db.add_photos_to_album(aid, &[local_photo_id]);
            }
        }
    }
    if let Some(tag_names) = tags {
        if !tag_names.is_empty() {
            let _ = state.db.add_tags_to_photos(&[local_photo_id], tag_names);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn restore_photo_indexes_from_snap(
    state: &AppState,
    snap_conn: &Connection,
    meta: &SnapPhotoMeta,
    local_photo_id: i64,
    snap_clip: Option<&VectorIndex>,
    snap_video_clip: Option<&VectorIndex>,
    snap_visual: Option<&VectorIndex>,
    snap_face_vec: Option<&VectorIndex>,
    snap_thumb_pack: Option<&PackStore>,
    snap_face_pack: Option<&PackStore>,
    snap_person_map: &mut HashMap<i64, i64>,
) -> Result<()> {
    // 0. 256-dim visual similarity vector (ensures burst/similar cleanup works identically after restore!)
    if let Some(sv) = snap_visual {
        if let Some(vec) = sv.get_vector_f32(meta.id as u64) {
            let _ = state.visual_vectors.upsert(local_photo_id as u64, &vec);
            let _ = state.db.set_photo_index_flag(local_photo_id, FLAG_VISUAL);
        }
    }

    // 1. OCR text
    if let Some(ref ocr) = meta.ocr_text {
        let _ = state.db.update_photo_ocr(local_photo_id, ocr);
    } else if (meta.index_flags & FLAG_OCR) != 0 {
        let _ = state.db.set_photo_index_flag(local_photo_id, FLAG_OCR);
    }

    // 2. CLIP embedding
    if let Some(sc) = snap_clip {
        if let Some(vec) = sc.get_vector_f32(meta.id as u64) {
            let _ = state.clip_vectors.upsert(local_photo_id as u64, &vec);
            let _ = state.db.set_photo_index_flag(local_photo_id, FLAG_CLIP);
        }
    }

    // 3. Video keyframes + per-frame CLIP embeddings
    if meta.media_type == "video" {
        if let Ok(mut stmt) = snap_conn.prepare(
            "SELECT id, timestamp_ms, ocr_text, thumb_pack_id, thumb_offset, thumb_len
             FROM video_frames WHERE photo_id = ?1 ORDER BY timestamp_ms ASC",
        ) {
            let frames: Vec<(i64, i64, Option<String>, Option<u32>, Option<u64>, Option<u32>)> =
                stmt.query_map(params![meta.id], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get::<_, Option<i64>>(3)?.map(|v| v as u32),
                        r.get::<_, Option<i64>>(4)?.map(|v| v as u64),
                        r.get::<_, Option<i64>>(5)?.map(|v| v as u32),
                    ))
                })
                .ok()
                .map(|rows| rows.flatten().collect())
                .unwrap_or_default();

            if !frames.is_empty() {
                let old_fids = state.db.clear_video_frames(local_photo_id).unwrap_or_default();
                for fid in old_fids {
                    let _ = state.video_clip_vectors.remove(fid as u64);
                }
                for (snap_fid, ts_ms, ocr_opt, tpid, toff, tlen) in frames {
                    let new_thumb = match (snap_thumb_pack, tpid, toff, tlen) {
                        (Some(stp), Some(pid), Some(off), Some(len)) => stp
                            .read(PackLocation {
                                pack_id: pid,
                                offset: off,
                                length: len,
                            })
                            .ok()
                            .and_then(|b| state.thumb_pack.append(&b).ok())
                            .map(|l| (l.pack_id, l.offset, l.length)),
                        _ => None,
                    };
                    if let Ok(new_fid) = state.db.insert_video_frame(
                        local_photo_id,
                        ts_ms,
                        ocr_opt.as_deref(),
                        new_thumb,
                    ) {
                        if let Some(svc) = snap_video_clip {
                            if let Some(v) = svc.get_vector_f32(snap_fid as u64) {
                                let _ = state.video_clip_vectors.upsert(new_fid as u64, &v);
                                let _ = state.db.set_photo_index_flag(local_photo_id, FLAG_CLIP);
                            }
                        }
                    }
                }
            }
        }
    }

    // 4. Faces & People clusters
    if let Ok(mut stmt) = snap_conn.prepare(
        "SELECT f.id, f.person_id, p.name, f.x, f.y, f.w, f.h, f.score,
                f.thumb_pack_id, f.thumb_offset, f.thumb_len
         FROM faces f
         LEFT JOIN people p ON p.id = f.person_id
         WHERE f.photo_id = ?1",
    ) {
        let faces: Vec<(
            i64,
            Option<i64>,
            Option<String>,
            f64,
            f64,
            f64,
            f64,
            f64,
            Option<u32>,
            Option<u64>,
            Option<u32>,
        )> = stmt
            .query_map(params![meta.id], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get::<_, Option<i64>>(8)?.map(|v| v as u32),
                    r.get::<_, Option<i64>>(9)?.map(|v| v as u64),
                    r.get::<_, Option<i64>>(10)?.map(|v| v as u32),
                ))
            })
            .ok()
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default();

        if !faces.is_empty() {
            let old_fids = state.db.clear_faces_for_photo(local_photo_id).unwrap_or_default();
            for fid in old_fids {
                let _ = state.face_vectors.remove(fid as u64);
            }
            for (snap_fid, snap_pid, pname, x, y, w, h, score, fpid, foff, flen) in faces {
                let local_pid = if let Some(spid) = snap_pid {
                    if let Some(&mapped) = snap_person_map.get(&spid) {
                        Some(mapped)
                    } else {
                        let created = if let Some(ref n) = pname {
                            state.db.find_or_create_named_person(n).ok()
                        } else {
                            state.db.create_person(None).ok()
                        };
                        if let Some(cid) = created {
                            snap_person_map.insert(spid, cid);
                        }
                        created
                    }
                } else {
                    None
                };

                let avatar_loc = match (snap_face_pack, fpid, foff, flen) {
                    (Some(sfp), Some(pid), Some(off), Some(len)) => sfp
                        .read(PackLocation {
                            pack_id: pid,
                            offset: off,
                            length: len,
                        })
                        .ok()
                        .and_then(|b| state.face_pack.append(&b).ok())
                        .map(|l| (l.pack_id, l.offset, l.length)),
                    _ => None,
                };

                if let Ok(new_fid) = state.db.insert_face(
                    local_photo_id,
                    local_pid,
                    x,
                    y,
                    w,
                    h,
                    score,
                    avatar_loc,
                ) {
                    if let Some(sfv) = snap_face_vec {
                        if let Some(v) = sfv.get_vector_f32(snap_fid as u64) {
                            let _ = state.face_vectors.upsert(new_fid as u64, &v);
                        }
                    }
                }
            }
            let _ = state.db.set_photo_index_flag(local_photo_id, FLAG_FACE);
        } else if (meta.index_flags & FLAG_FACE) != 0 {
            let _ = state.db.set_photo_index_flag(local_photo_id, FLAG_FACE);
        }
    }

    Ok(())
}

// ---- ZIP Packaging Helpers (reusing existing `zip` crate, zero new deps!) ----

fn zip_single_file(src: &Path, entry_name: &str, dest_zip: &Path) -> Result<()> {
    let f = File::create(dest_zip)?;
    let mut zw = ZipWriter::new(f);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zw.start_file(entry_name, opts)?;
    let mut src_f = File::open(src)?;
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = src_f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        zw.write_all(&buf[..n])?;
    }
    zw.finish()?;
    Ok(())
}

fn build_indexes_zip(
    dest_zip: &Path,
    vectors_dir: &Path,
    packs_dir: &Path,
    fulltext_dir: &Path,
    cancel: &AtomicBool,
) -> Result<()> {
    let f = File::create(dest_zip)?;
    let mut zw = ZipWriter::new(f);
    add_dir_to_zip(&mut zw, vectors_dir, "vectors", CompressionMethod::Deflated, cancel)?;
    // Packs hold WebP blobs (already compressed) -> Stored avoids wasting CPU while keeping 100% speed!
    add_dir_to_zip(&mut zw, packs_dir, "packs", CompressionMethod::Stored, cancel)?;
    add_dir_to_zip(&mut zw, fulltext_dir, "fulltext", CompressionMethod::Deflated, cancel)?;
    zw.finish()?;
    Ok(())
}

fn add_dir_to_zip(
    zw: &mut ZipWriter<File>,
    dir: &Path,
    prefix: &str,
    method: CompressionMethod,
    cancel: &AtomicBool,
) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    let opts = SimpleFileOptions::default().compression_method(method);
    let mut buf = vec![0u8; 256 * 1024];

    for entry in fs::read_dir(dir)? {
        if cancel.load(Ordering::Relaxed) {
            anyhow::bail!("备份任务已取消");
        }
        let entry = entry?;
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        // Skip lockfiles (e.g. Tantivy `.tantivy-writer.lock`)
        if name.ends_with(".lock") || name.starts_with(".tantivy") {
            continue;
        }
        let rel = format!("{prefix}/{name}");
        if path.is_dir() {
            add_dir_to_zip(zw, &path, &rel, method, cancel)?;
        } else if path.is_file() {
            if let Ok(mut src) = File::open(&path) {
                zw.start_file(&rel, opts)?;
                loop {
                    let n = src.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    zw.write_all(&buf[..n])?;
                }
            }
        }
    }
    Ok(())
}

fn unzip_to_dir(zip_path: &Path, dest_dir: &Path) -> Result<()> {
    fs::create_dir_all(dest_dir)?;
    let f = File::open(zip_path)?;
    let mut archive = ZipArchive::new(f)?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let Some(rel) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
            continue;
        };
        let out_path = dest_dir.join(rel);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out_f = File::create(&out_path)?;
            std::io::copy(&mut entry, &mut out_f)?;
        }
    }
    Ok(())
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

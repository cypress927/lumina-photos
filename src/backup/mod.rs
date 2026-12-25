pub mod backend;
pub mod engine;
pub mod ftp;
pub mod local;

use crate::state::AppState;
use chrono::{Local, Timelike, Utc};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BackupProgress {
    pub running: bool,
    /// "backup" | "restore" | "prune" | ""
    pub kind: String,
    pub target_id: Option<i64>,
    pub target_name: Option<String>,
    pub snapshot_id: Option<String>,
    pub phase: String,
    pub total_files: usize,
    pub done_files: usize,
    pub skipped_files: usize,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub current_file: Option<String>,
    pub speed_bps: u64,
    pub started_at: i64,
    pub message: Option<String>,
}

pub struct BackupController {
    pub run_lock: Arc<tokio::sync::Mutex<()>>,
    cancel: Arc<AtomicBool>,
    progress: RwLock<BackupProgress>,
}

impl BackupController {
    pub fn new() -> Self {
        Self {
            run_lock: Arc::new(tokio::sync::Mutex::new(())),
            cancel: Arc::new(AtomicBool::new(false)),
            progress: RwLock::new(BackupProgress::default()),
        }
    }

    pub fn try_acquire_run_lock(&self) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        Arc::clone(&self.run_lock).try_lock_owned().ok()
    }

    pub fn progress(&self) -> BackupProgress {
        self.progress.read().clone()
    }

    pub fn reset_cancel(&self) -> Arc<AtomicBool> {
        self.cancel.store(false, Ordering::Relaxed);
        Arc::clone(&self.cancel)
    }

    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn set_progress(&self, state: &AppState, next: BackupProgress) {
        *self.progress.write() = next.clone();
        state.emit("backup", serde_json::to_value(&next).unwrap_or_default());
    }

    pub fn clear_running(&self, state: &AppState, final_msg: Option<String>) {
        let mut p = self.progress.write();
        p.running = false;
        p.current_file = None;
        p.speed_bps = 0;
        p.message = final_msg;
        let snap = p.clone();
        drop(p);
        state.emit("backup", serde_json::to_value(&snap).unwrap_or_default());
    }
}

/// Lightweight background scheduler: checks every 60s whether any enabled backup target
/// has reached its scheduled interval / preferred local hour and runs incremental backup automatically.
pub fn spawn_backup_scheduler(state: Arc<AppState>) {
    tokio::spawn(async move {
        // Short initial grace delay so startup finishes cleanly before scheduled runs
        tokio::time::sleep(Duration::from_secs(30)).await;
        let mut ticker = tokio::time::interval(Duration::from_secs(60));
        loop {
            ticker.tick().await;
            let targets = match state.db.list_backup_targets() {
                Ok(t) => t,
                Err(_) => continue,
            };
            let now_ms = Utc::now().timestamp_millis();
            let local_hour = Local::now().hour() as i32;

            for target in targets {
                if !target.schedule_enabled {
                    continue;
                }
                if !is_target_due(&target, now_ms, local_hour) {
                    continue;
                }
                // Non-blocking try_lock: skip if a manual backup/restore is already running
                let Ok(_guard) = state.backup.run_lock.try_lock() else {
                    break;
                };
                let cancel = state.backup.reset_cancel();
                let st = Arc::clone(&state);
                let tgt = target.clone();
                tracing::info!(
                    "Scheduled incremental backup triggered for target '{}' (id={})",
                    tgt.name,
                    tgt.id
                );
                let res = tokio::task::spawn_blocking(move || {
                    engine::run_incremental_backup(&st, &tgt, None, &cancel)
                })
                .await;
                match res {
                    Ok(Ok(run)) => tracing::info!(
                        "Scheduled backup '{}' finished: {:?}",
                        target.name,
                        run.message
                    ),
                    Ok(Err(e)) => {
                        tracing::warn!("Scheduled backup '{}' failed: {e:#}", target.name)
                    }
                    Err(e) => {
                        tracing::warn!("Scheduled backup '{}' panicked: {e}", target.name)
                    }
                }
            }
        }
    });
}

pub fn is_target_due(
    target: &crate::storage::db::BackupTargetRecord,
    now_ms: i64,
    local_hour: i32,
) -> bool {
    let interval_ms = target.schedule_interval_hours.max(1) * 3600 * 1000;
    let last_ms = target.last_backup_at.unwrap_or(0);
    let elapsed = now_ms.saturating_sub(last_ms);

    if target.schedule_hour >= 0 && target.schedule_interval_hours >= 24 {
        // Daily/weekly preferred hour mode: fire within the target hour if at least (interval - 1h) passed
        local_hour == target.schedule_hour && elapsed >= (interval_ms - 3_600_000).max(3_600_000)
    } else {
        // Pure periodic interval mode (e.g. every 1h / 6h / 12h)
        elapsed >= interval_ms
    }
}

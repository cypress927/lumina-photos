use crate::backup::engine;
use crate::state::AppState;
use crate::storage::db::{BackupTargetInput, BackupTargetRecord};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use std::sync::Arc;

pub async fn get_overview(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let targets = state
        .db
        .list_backup_targets()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let runs = state
        .db
        .list_backup_runs(30)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let progress = state.backup.progress();

    Ok(Json(serde_json::json!({
        "targets": targets,
        "runs": runs,
        "progress": progress,
    })))
}

pub async fn create_target(
    State(state): State<Arc<AppState>>,
    Json(inp): Json<BackupTargetInput>,
) -> Result<Json<BackupTargetRecord>, (StatusCode, String)> {
    if inp.name.trim().is_empty() {
        return Err((StatusCode::BAD_REQUEST, "目标名称不能为空".into()));
    }
    if inp.remote_path.trim().is_empty() {
        return Err((StatusCode::BAD_REQUEST, "备份路径不能为空".into()));
    }
    if inp.kind.eq_ignore_ascii_case("ftp")
        && inp
            .ftp_host
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
    {
        return Err((StatusCode::BAD_REQUEST, "FTP 主机地址不能为空".into()));
    }
    let rec = state
        .db
        .create_backup_target(&inp)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(rec))
}

pub async fn update_target(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(inp): Json<BackupTargetInput>,
) -> Result<Json<BackupTargetRecord>, (StatusCode, String)> {
    let rec = state
        .db
        .update_backup_target(id, &inp)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "备份目标不存在".into()))?;
    Ok(Json(rec))
}

pub async fn delete_target(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .db
        .delete_backup_target(id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn test_inline_target(
    Json(inp): Json<BackupTargetInput>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let dummy = BackupTargetRecord {
        id: 0,
        name: inp.name,
        kind: if inp.kind.eq_ignore_ascii_case("ftp") {
            "ftp".into()
        } else {
            "local".into()
        },
        remote_path: inp.remote_path,
        ftp_host: inp.ftp_host,
        ftp_port: inp.ftp_port.unwrap_or(21),
        ftp_user: inp.ftp_user,
        has_password: inp.ftp_pass.as_deref().map(|s| !s.is_empty()).unwrap_or(false),
        ftp_pass: inp.ftp_pass,
        include_indexes: inp.include_indexes,
        schedule_enabled: false,
        schedule_interval_hours: 24,
        schedule_hour: 3,
        retention_count: 0,
        last_backup_at: None,
        last_status: None,
        last_snapshot_id: None,
        created_at: 0,
        updated_at: 0,
    };

    let msg = tokio::task::spawn_blocking(move || engine::test_target_connection(&dummy))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;

    Ok(Json(serde_json::json!({ "ok": true, "message": msg })))
}

pub async fn test_saved_target(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let target = state
        .db
        .get_backup_target(id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "备份目标不存在".into()))?;

    let msg = tokio::task::spawn_blocking(move || engine::test_target_connection(&target))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;

    Ok(Json(serde_json::json!({ "ok": true, "message": msg })))
}

#[derive(Deserialize, Default)]
pub struct RunBackupReq {
    pub include_indexes: Option<bool>,
    #[serde(default)]
    pub wait: bool,
}

pub async fn trigger_backup(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    body: Option<Json<RunBackupReq>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let req = body.map(|b| b.0).unwrap_or_default();
    let target = state
        .db
        .get_backup_target(id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "备份目标不存在".into()))?;

    let guard = state
        .backup
        .try_acquire_run_lock()
        .ok_or_else(|| (StatusCode::CONFLICT, "当前已有备份或恢复任务正在运行，请等待完成或先取消".into()))?;
    let cancel = state.backup.reset_cancel();

    if req.wait {
        let st = Arc::clone(&state);
        let inc = req.include_indexes;
        let res = tokio::task::spawn_blocking(move || {
            let _g = guard;
            engine::run_incremental_backup(&st, &target, inc, &cancel)
        })
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
        return Ok(Json(serde_json::json!({ "started": true, "run": res })));
    }

    let st = Arc::clone(&state);
    let inc = req.include_indexes;
    tokio::spawn(async move {
        let _g = guard;
        let _ = tokio::task::spawn_blocking(move || {
            engine::run_incremental_backup(&st, &target, inc, &cancel)
        })
        .await;
    });

    Ok(Json(serde_json::json!({ "started": true })))
}

pub async fn cancel_active(
    State(state): State<Arc<AppState>>,
) -> Json<serde_json::Value> {
    state.backup.request_cancel();
    Json(serde_json::json!({ "ok": true }))
}

pub async fn list_snapshots(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let target = state
        .db
        .get_backup_target(id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "备份目标不存在".into()))?;

    let list = tokio::task::spawn_blocking(move || engine::list_remote_snapshots(&target))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;

    Ok(Json(serde_json::json!({ "snapshots": list })))
}

pub async fn diff_snapshot(
    State(state): State<Arc<AppState>>,
    Path((id, snapshot_id)): Path<(i64, String)>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let target = state
        .db
        .get_backup_target(id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "备份目标不存在".into()))?;

    let st = Arc::clone(&state);
    let diff = tokio::task::spawn_blocking(move || {
        engine::preview_snapshot_diff(&st, &target, &snapshot_id)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;

    Ok(Json(serde_json::to_value(diff).unwrap_or_default()))
}

#[derive(Deserialize)]
pub struct RestoreReq {
    pub snapshot_id: String,
    /// "missing_only" | "full"
    #[serde(default = "default_restore_mode")]
    pub mode: String,
    #[serde(default)]
    pub restore_indexes: bool,
    #[serde(default)]
    pub wait: bool,
}

fn default_restore_mode() -> String {
    "missing_only".to_string()
}

pub async fn trigger_restore(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(req): Json<RestoreReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let target = state
        .db
        .get_backup_target(id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "备份目标不存在".into()))?;

    let guard = state
        .backup
        .try_acquire_run_lock()
        .ok_or_else(|| (StatusCode::CONFLICT, "当前已有备份或恢复任务正在运行，请稍后重试".into()))?;
    let cancel = state.backup.reset_cancel();

    if req.wait {
        let st = Arc::clone(&state);
        let snap = req.snapshot_id;
        let mode = req.mode;
        let r_idx = req.restore_indexes;
        let res = tokio::task::spawn_blocking(move || {
            let _g = guard;
            engine::run_restore_snapshot(&st, &target, &snap, &mode, r_idx, &cancel)
        })
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
        return Ok(Json(serde_json::json!({ "started": true, "run": res })));
    }

    let st = Arc::clone(&state);
    let snap = req.snapshot_id;
    let mode = req.mode;
    let r_idx = req.restore_indexes;
    tokio::spawn(async move {
        let _g = guard;
        let _ = tokio::task::spawn_blocking(move || {
            engine::run_restore_snapshot(&st, &target, &snap, &mode, r_idx, &cancel)
        })
        .await;
    });

    Ok(Json(serde_json::json!({ "started": true })))
}

#[derive(Deserialize)]
pub struct PruneReq {
    pub keep_count: usize,
}

pub async fn prune_snapshots(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(req): Json<PruneReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let target = state
        .db
        .get_backup_target(id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "备份目标不存在".into()))?;

    let _guard = state
        .backup
        .try_acquire_run_lock()
        .ok_or_else(|| (StatusCode::CONFLICT, "当前已有备份或恢复任务正在运行".into()))?;

    let st = Arc::clone(&state);
    let keep = req.keep_count.max(1);
    let res = tokio::task::spawn_blocking(move || engine::run_prune_snapshots(&st, &target, keep))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;

    Ok(Json(serde_json::to_value(res).unwrap_or_default()))
}

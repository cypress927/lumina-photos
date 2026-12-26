pub mod backup;
pub mod organize;
pub mod photos;
pub mod search;
pub mod system;
pub mod upload;

use crate::state::AppState;
use axum::body::Body;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Request, State};
use axum::http::{header, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::Router;
use rust_embed::Embed;
use std::net::SocketAddr;
use std::sync::Arc;
use tower_http::compression::CompressionLayer;
use tower_http::cors::CorsLayer;

#[derive(Embed)]
#[folder = "web/"]
struct WebAssets;

pub fn build_router(state: Arc<AppState>) -> Router {
    let api = Router::new()
        // Upload, Ingestion & Cross-Platform Mobile Sync Reconciliation
        .route("/upload/check", post(upload::check_hashes))
        .route("/upload/reconcile", post(upload::reconcile_sync))
        .route("/upload/init", post(upload::init_session))
        .route("/upload/sessions", get(upload::list_sessions))
        .route(
            "/upload/session/{upload_id}",
            get(upload::get_session_status).delete(upload::cancel_session),
        )
        .route("/upload/chunk/{upload_id}", put(upload::upload_chunk))
        .route("/upload/complete/{upload_id}", post(upload::complete_session))
        .route("/upload/direct", post(upload::direct_upload))
        .route("/sync/state", get(upload::get_sync_state))
        .route("/sync/cloud-ids", get(upload::list_sync_cloud_ids))
        // Timeline & Photos
        .route("/timeline/buckets", get(photos::get_buckets))
        .route("/timeline/bucket/{month}", get(photos::get_bucket_items))
        .route("/photos/{id}", get(photos::get_photo_detail))
        .route("/photos/{id}/thumb", get(photos::get_photo_thumb))
        .route("/photos/{id}/preview", get(photos::get_photo_preview))
        .route("/photos/{id}/original", get(photos::get_photo_original))
        .route("/photos/{id}/similar", get(search::find_similar))
        .route("/photos/{id}/tags/{tag}", delete(photos::remove_photo_tag))
        .route("/photos/batch/favorite", post(photos::batch_favorite))
        .route("/photos/batch/delete", post(photos::batch_soft_delete))
        .route("/photos/batch/restore", post(photos::batch_restore))
        .route("/photos/batch/permanent-delete", post(photos::batch_permanent_delete))
        .route("/photos/batch/metadata", post(photos::batch_update_metadata))
        .route("/photos/batch/tags", post(photos::batch_add_tags))
        .route("/photos/batch/download", post(photos::batch_download_zip))
        // Faces & Video Keyframes
        .route("/faces/{id}/thumb", get(photos::get_face_thumb))
        .route("/video-frames/{id}/thumb", get(photos::get_video_frame_thumb))
        // Search & Discovery
        .route("/search", post(search::hybrid_search))
        .route("/search/suggest", get(search::suggest))
        .route("/search/by-image", post(search::search_by_image))
        .route("/search/duplicates", get(search::find_duplicates))
        .route("/map/clusters", get(search::map_clusters))
        // Organization
        .route("/albums", get(organize::list_albums).post(organize::create_album))
        .route("/albums/{id}", delete(organize::delete_album))
        .route(
            "/albums/{id}/photos",
            post(organize::add_album_photos).delete(organize::remove_album_photos),
        )
        .route("/tags", get(organize::list_tags))
        .route("/people", get(organize::list_people))
        .route("/people/{id}", patch(organize::rename_person))
        .route("/people/merge", post(organize::merge_people))
        .route("/trash/empty", post(organize::empty_trash))
        // System & Pipeline
        .route("/system/status", get(system::get_status))
        .route("/system/throttle", post(system::set_throttle))
        .route("/system/reload-models", post(system::reload_models))
        .route("/system/reindex", post(system::trigger_reindex))
        .route("/system/perf", post(system::update_perf))
        .route("/system/perf/reset", post(system::reset_perf))
        .route("/system/autotune", post(system::run_autotune_api))
        .route("/system/network", post(system::update_network))
        // Backup & Restore (Local/SMB & FTP Incremental)
        .route("/backup/overview", get(backup::get_overview))
        .route("/backup/test", post(backup::test_inline_target))
        .route("/backup/cancel", post(backup::cancel_active))
        .route("/backup/targets", post(backup::create_target))
        .route(
            "/backup/targets/{id}",
            put(backup::update_target).delete(backup::delete_target),
        )
        .route("/backup/targets/{id}/test", post(backup::test_saved_target))
        .route("/backup/targets/{id}/run", post(backup::trigger_backup))
        .route("/backup/targets/{id}/snapshots", get(backup::list_snapshots))
        .route(
            "/backup/targets/{id}/snapshots/{snapshot_id}/diff",
            get(backup::diff_snapshot),
        )
        .route("/backup/targets/{id}/restore", post(backup::trigger_restore))
        .route("/backup/targets/{id}/prune", post(backup::prune_snapshots))
        .route("/events", get(system::sse_events));

    Router::new()
        .nest("/api", api)
        .fallback(serve_web_asset)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            enforce_lan_policy,
        ))
        .layer(DefaultBodyLimit::max(64 * 1024 * 1024)) // 64MB per chunk/direct upload request
        .layer(CompressionLayer::new())
        .layer(CorsLayer::permissive())
        .with_state(state)
}

async fn enforce_lan_policy(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req: Request,
    next: Next,
) -> Response {
    if !state.allow_lan() && !addr.ip().is_loopback() {
        return (
            StatusCode::FORBIDDEN,
            "局域网访问已关闭，请在主机 Lumina 控制台开启「允许局域网访问」。",
        )
            .into_response();
    }
    next.run(req).await
}

async fn serve_web_asset(State(state): State<Arc<AppState>>, uri: Uri) -> Response {
    let raw_path = uri.path().trim_start_matches('/');
    let rel = if raw_path.is_empty() {
        "index.html"
    } else {
        raw_path
    };

    // Optional disk hot-reload during development (`--dev-web ./web`)
    if let Some(ref dev_dir) = state.cfg.dev_web {
        let candidate = dev_dir.join(rel);
        let target = if candidate.is_file() {
            candidate
        } else {
            dev_dir.join("index.html")
        };
        if let Ok(bytes) = tokio::fs::read(&target).await {
            let mime = mime_guess::from_path(&target).first_or_octet_stream();
            return Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, mime.as_ref())
                .header(header::CACHE_CONTROL, "no-cache")
                .body(Body::from(bytes))
                .unwrap();
        }
    }

    let asset = WebAssets::get(rel).or_else(|| WebAssets::get("index.html"));
    match asset {
        Some(file) => {
            let mime = mime_guess::from_path(rel).first_or_octet_stream();
            let cache = if rel == "index.html" {
                "no-cache"
            } else {
                "public, max-age=86400"
            };
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, mime.as_ref())
                .header(header::CACHE_CONTROL, cache)
                .body(Body::from(file.data.into_owned()))
                .unwrap()
        }
        None => (StatusCode::NOT_FOUND, "Not Found").into_response(),
    }
}

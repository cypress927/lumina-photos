mod ai;
mod api;
mod backup;
mod config;
mod media;
mod pipeline;
mod search;
mod state;
mod storage;
#[cfg(test)]
mod tests;

use crate::config::{AppConfig, CliArgs};
use crate::pipeline::worker::spawn_workers;
use crate::state::{detect_lan_ipv4s, AppState};
use clap::Parser;
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("lumina=info,warn")),
        )
        .with_target(false)
        .init();

    let args = CliArgs::parse();
    let cfg = AppConfig::from_args(args)?;

    tracing::info!("Starting Lumina Personal Local Photo Vault");
    tracing::info!("  Data dir   : {}", cfg.data_dir.display());
    tracing::info!("  Models dir : {}", cfg.models_dir.display());

    let state = AppState::initialize(cfg.clone())?;
    let models = state.ai.status();
    let perf = state.current_perf();
    tracing::info!(
        "  Hardware   : {} ({}T, {:.1} GB RAM, GPU={:?}, id={})",
        state.hardware.cpu_name,
        state.hardware.logical_cores,
        state.hardware.total_ram_mb as f64 / 1024.0,
        state.hardware.gpus,
        state.hardware.machine_id
    );
    tracing::info!(
        "  PerfProfile: [{}] CLIP={}(batch={},w={}) | CPU={}w x {}T | Vec={}T | TurboWorkers={}",
        perf.source,
        perf.clip_backend,
        perf.clip_batch_size,
        perf.clip_workers,
        perf.cpu_workers,
        perf.intra_threads,
        perf.vector_threads,
        perf.turbo_workers()
    );
    tracing::info!(
        "  Engines    : Visual256=OK | FullText(Jieba+Tantivy)=OK | Geo={} places | CLIP={} | OCR={} | Face={}",
        state.geocoder.place_count(),
        models.clip_loaded,
        models.ocr_loaded,
        models.face_loaded
    );

    spawn_workers(state.clone());
    backup::spawn_backup_scheduler(state.clone());
    spawn_quick_hash_backfill(state.clone());

    let app = api::build_router(state.clone());

    let should_exit = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let exit_flag = std::sync::Arc::clone(&should_exit);
        let st_sig = std::sync::Arc::clone(&state);
        tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            tracing::info!("Shutting down cleanly...");
            exit_flag.store(true, Ordering::SeqCst);
            st_sig.trigger_rebind();
        });
    }

    let mut first_bind = true;

    loop {
        if should_exit.load(Ordering::SeqCst) {
            break;
        }
        // Subscribe BEFORE serving so no rebind or Ctrl-C trigger can ever be missed
        let mut shutdown_rx = state.rebind_tx.subscribe();
        let host = state.bind_host();
        let addr: SocketAddr = format!("{}:{}", host, cfg.port)
            .parse()
            .unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], cfg.port)));

        let (listener, actual_addr) = match tokio::net::TcpListener::bind(addr).await {
            Ok(l) => (l, addr),
            Err(e) if host == "0.0.0.0" => {
                tracing::warn!(
                    "Failed to bind LAN address {addr} ({e}); falling back to 127.0.0.1:{}",
                    cfg.port
                );
                state.allow_lan.store(false, Ordering::Relaxed);
                let fb = SocketAddr::from(([127, 0, 0, 1], cfg.port));
                (tokio::net::TcpListener::bind(fb).await?, fb)
            }
            Err(e) => return Err(e.into()),
        };

        if first_bind {
            first_bind = false;
            let lan_ips = if state.allow_lan() {
                detect_lan_ipv4s()
            } else {
                Vec::new()
            };
            println!();
            println!("  =======================================================");
            println!("    Lumina Local Photo Vault is running!");
            println!("    Local access    : http://127.0.0.1:{}", cfg.port);
            if state.allow_lan() {
                if lan_ips.is_empty() {
                    println!("    LAN access      : http://<your-lan-ip>:{} (bound {})", cfg.port, actual_addr);
                } else {
                    for ip in &lan_ips {
                        println!("    LAN access      : http://{}:{}", ip, cfg.port);
                    }
                }
            } else {
                println!("    LAN access      : Disabled (bound 127.0.0.1; enable in Web UI)");
            }
            println!("    Data directory  : {}", cfg.data_dir.display());
            println!("    Models directory: {}", cfg.models_dir.display());
            println!("  =======================================================");
            println!();
        } else {
            tracing::info!(
                "HTTP listener rebound cleanly to {} (LAN access: {})",
                actual_addr,
                if state.allow_lan() { "enabled" } else { "disabled" }
            );
        }

        let srv_app = app.clone().into_make_service_with_connect_info::<SocketAddr>();
        axum::serve(listener, srv_app)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.changed().await;
            })
            .await?;

        if should_exit.load(Ordering::SeqCst) {
            break;
        }
        tracing::info!("Network access setting changed; rebinding listener...");
    }

    let _ = state.thumb_pack.flush();
    let _ = state.preview_pack.flush();
    let _ = state.face_pack.flush();
    let _ = state.fulltext.commit();
    Ok(())
}

/// One-shot lightweight background pass on startup that computes 128 KiB `quick_hash`
/// for any legacy photos ingested before the cross-platform sync upgrade (~0.2ms/photo).
fn spawn_quick_hash_backfill(state: std::sync::Arc<AppState>) {
    tokio::spawn(async move {
        let _ = tokio::task::spawn_blocking(move || {
            let mut total_filled = 0usize;
            loop {
                let Ok(batch) = state.db.list_photos_missing_quick_hash(500) else {
                    break;
                };
                if batch.is_empty() {
                    break;
                }
                let mut progressed = false;
                for (pid, rel) in batch {
                    let full = state.cfg.resolve_original_path(&rel);
                    if let Ok(qh) = crate::storage::files::hash_file_quick_sha256(&full) {
                        if state.db.set_photo_quick_hash(pid, &qh).is_ok() {
                            total_filled += 1;
                            progressed = true;
                        }
                    }
                }
                if !progressed {
                    break;
                }
            }
            if total_filled > 0 {
                tracing::info!("Backfilled fast quick_hash fingerprint for {total_filled} legacy photos");
            }
        })
        .await;
    });
}

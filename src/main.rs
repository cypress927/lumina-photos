mod ai;
mod api;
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
use crate::state::AppState;
use clap::Parser;
use std::net::SocketAddr;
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

    let app = api::build_router(state.clone());
    let addr: SocketAddr = format!("{}:{}", cfg.host, cfg.port).parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;

    println!();
    println!("  =======================================================");
    println!("    Lumina Local Photo Vault is running!");
    println!("    Open in browser : http://{}:{}", cfg.host, cfg.port);
    println!("    Data directory  : {}", cfg.data_dir.display());
    println!("    Models directory: {}", cfg.models_dir.display());
    println!("  =======================================================");
    println!();

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    let _ = state.thumb_pack.flush();
    let _ = state.preview_pack.flush();
    let _ = state.face_pack.flush();
    let _ = state.fulltext.commit();
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    tracing::info!("Shutting down cleanly...");
}

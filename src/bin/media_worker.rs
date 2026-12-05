//! The media worker (`cargo run --bin media_worker`; its own service in production, built into
//! the `media-worker` image with libheif, ffmpeg and poppler): processes uploads and
//! regenerations queued in `media_jobs`. Same configuration as the API. Several workers may run:
//! jobs are claimed with `SKIP LOCKED`. Stops on SIGTERM/Ctrl+C after the jobs in progress.

use mouzoun_api::{
    app,
    config::Config,
    infra::{db, storage},
    modules::media::{process::tools::Tools, runner::MediaWorker},
};
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    app::install_crypto_provider();
    dotenvy::dotenv().ok();
    let config = Config::from_env()?;
    app::init_tracing(config.log_json);

    let concurrency: usize = std::env::var("MEDIA_WORKER_CONCURRENCY")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(|v| v.trim().parse())
        .transpose()
        .map_err(|_| anyhow::anyhow!("MEDIA_WORKER_CONCURRENCY must be a number"))?
        .unwrap_or(1);
    let pool = db::connect(&config.database_url, concurrency as u32 + 3).await?;
    let buckets = storage::gcs::connect(&config.storage).await?;
    let tools = Tools::discover();
    tracing::info!(tools = %tools.summary(), concurrency, "media worker starting");

    let shutdown = CancellationToken::new();
    let tasks = MediaWorker::new(pool, buckets, tools).spawn(concurrency, shutdown.clone());

    wait_for_signal().await;
    tracing::info!("media worker stopping");
    shutdown.cancel();
    for task in tasks {
        let _ = task.await;
    }
    Ok(())
}

async fn wait_for_signal() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

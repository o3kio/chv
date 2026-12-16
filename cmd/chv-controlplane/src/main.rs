mod bootstrap;

use chv_config::load_controlplane_config;
use chv_observability::init_logger;
use std::path::PathBuf;
use tracing::info;

fn config_path_from_args() -> Option<PathBuf> {
    std::env::args().nth(1).map(PathBuf::from)
}

#[allow(
    clippy::print_stdout,
    reason = "CLI --version output is part of the daemon operator interface"
)]
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Capture the true process start before any work so the metrics listener
    // reports a truthful uptime / `process_start_time_seconds` (issue #657).
    let process_started = std::time::Instant::now();

    if std::env::args().any(|a| a == "--version" || a == "-V") {
        println!(
            "{} {} (commit {}, build {}, channel {})",
            env!("CARGO_PKG_NAME"),
            env!("CHV_VERSION"),
            env!("CHV_GIT_SHA"),
            env!("CHV_BUILD_DATE"),
            env!("CHV_RELEASE_CHANNEL"),
        );
        return Ok(());
    }

    // ring is the workspace-wide provider (root Cargo.toml; sqlx
    // `tls-rustls-ring`). Rustls 0.23.48 deprecates it only to prefer a
    // post-quantum-capable provider; that migration is separate.
    #[allow(deprecated)]
    if rustls::crypto::ring::default_provider()
        .install_default()
        .is_err()
    {
        return Err("failed to install rustls ring crypto provider".into());
    }

    let config_path = config_path_from_args();
    let config = load_controlplane_config(config_path.as_deref())?;
    init_logger(&config.log_level)?;

    info!(
        "{} starting (version {}, commit {}, channel {})",
        env!("CARGO_PKG_NAME"),
        env!("CHV_VERSION"),
        env!("CHV_GIT_SHA"),
        env!("CHV_RELEASE_CHANNEL"),
    );

    let service = bootstrap::build_service(&config, process_started).await?;
    let shutdown_tx = service.shutdown_tx();

    tokio::spawn(async move {
        let mut sigterm =
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                Ok(signal) => signal,
                Err(error) => {
                    tracing::error!(%error, "failed to install SIGTERM handler");
                    let _ = shutdown_tx.send(());
                    return;
                }
            };
        let mut sigint =
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()) {
                Ok(signal) => signal,
                Err(error) => {
                    tracing::error!(%error, "failed to install SIGINT handler");
                    let _ = shutdown_tx.send(());
                    return;
                }
            };

        tokio::select! {
            _ = sigterm.recv() => info!("received SIGTERM, shutting down gracefully"),
            _ = sigint.recv() => info!("received SIGINT, shutting down gracefully"),
        }

        let _ = shutdown_tx.send(());
    });

    service.run().await?;
    service.shutdown().await;

    info!("chv-controlplane stopped");
    Ok(())
}

#![allow(
    clippy::print_stdout,
    reason = "chvctl is a CLI; stdout is its user-facing output (ADR-009)"
)]

use clap::Parser;

use chvctl::cli::{Cli, Commands};
use chvctl::client;
use chvctl::commands::{auth, health, image, migrate, network, node, task, user, vm, volume};
use chvctl::compat;
use chvctl::completion;
use chvctl::config;
use chvctl::confirmation::Confirmation;

/// Restore the OS-default `SIGPIPE` disposition.
///
/// Rust ignores `SIGPIPE` for the whole process, which turns a reader that
/// closes early (`chvctl … | head`) into a panic from `println!`. The
/// conventional Unix behavior is for the writer to die silently, so reset
/// the disposition before any output.
#[cfg(unix)]
fn restore_default_sigpipe() {
    // SAFETY: `signal` only changes this process's disposition for SIGPIPE.
    // No Rust memory-safety invariant depends on the previous handler, and
    // the process never relies on SIGPIPE being ignored.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

#[cfg(not(unix))]
fn restore_default_sigpipe() {}

#[tokio::main]
async fn main() {
    // Issue #909: Rust ignores SIGPIPE, so a closed reader (`chvctl … | head`)
    // would surface as a `println!` panic. Unix CLIs terminate quietly
    // instead; reset the disposition before parsing or writing anything.
    restore_default_sigpipe();

    let cli = Cli::parse();

    // Shell completion is local-only: do not load connection config, build a
    // TLS client, or probe the control plane.
    if let Commands::Completion { shell } = &cli.command {
        print!("{}", completion::render(*shell));
        return;
    }

    let confirmation = Confirmation::from_terminal(cli.yes);
    if let Some((action, target)) = cli.command.destructive_confirmation_target() {
        if let Err(e) = confirmation.ensure_prompt_available(action, target) {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    }

    let overrides = config::Overrides {
        server: cli.server.clone(),
        token: cli.token.clone(),
        ca_cert: cli.ca_cert.clone(),
        profile: cli.profile.clone(),
    };
    let cfg = match config::load() {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    };
    let stored_credentials = config::load_credentials();
    let resolved = match config::resolve(
        &cfg,
        overrides,
        |name| std::env::var(name).ok(),
        stored_credentials,
    ) {
        Ok(resolved) => resolved,
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    };

    if resolved.server_url_defaulted {
        eprintln!(
            "Hint: no BFF server configured; using default {}. Set --server, \
             CHVCTL_SERVER, or a [profiles.<name>] config entry.",
            config::DEFAULT_SERVER_URL
        );
    }

    let client = match client::BffClient::with_ca_cert(
        resolved.server_url,
        resolved.token,
        resolved.ca_cert.as_deref(),
    ) {
        Ok(client) => client,
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    };

    let client_info = chv_common::build_info::BuildInfo::new(
        env!("CHV_VERSION"),
        env!("CHV_GIT_SHA"),
        env!("CHV_BUILD_DATE"),
        env!("CHV_RELEASE_CHANNEL"),
    );

    // Verify the control plane build before any command that talks to it
    // (#856). `version` performs its own probe below and reports the server
    // identity rather than hard-failing on skew.
    if !matches!(&cli.command, Commands::Version) {
        if let Err(e) = compat::enforce(&client_info, &client, cli.allow_version_mismatch).await {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    }

    let result = match cli.command {
        Commands::Login(args) => auth::execute(&client, args, &cli.output).await,
        Commands::Vm { command } => {
            vm::execute_with_confirmation(&client, command, &cli.output, &confirmation).await
        }
        Commands::Node { command } => {
            node::execute_with_confirmation(&client, command, &cli.output, &confirmation).await
        }
        Commands::Image { command } => {
            image::execute_with_confirmation(&client, command, &cli.output, &confirmation).await
        }
        Commands::Volume { command } => {
            volume::execute_with_confirmation(&client, command, &cli.output, &confirmation).await
        }
        Commands::Network { command } => {
            network::execute_with_confirmation(&client, command, &cli.output, &confirmation).await
        }
        Commands::Task { command } => task::execute(&client, command, &cli.output).await,
        Commands::User { command } => {
            user::execute_with_confirmation(&client, command, &cli.output, &confirmation).await
        }
        Commands::Migrate { command } => migrate::execute(&client, command, &cli.output).await,
        Commands::Health { command } => health::execute(&client, command, &cli.output).await,
        Commands::Completion { .. } => {
            unreachable!("shell completion is rendered and returned before startup checks")
        }
        Commands::Version => {
            let server_result = compat::fetch_server_build(&client, &client_info.api_schema).await;
            if cli.output.is_machine() {
                let server_value = match &server_result {
                    Ok(Some(server)) => serde_json::json!({
                        "status": "available",
                        "version": server.version,
                        "commit": server.commit,
                        "build_date": server.build_date,
                        "channel": server.channel,
                        "api_schema": server.api_schema,
                    }),
                    Ok(None) => serde_json::json!({
                        "status": "unavailable",
                        "api_schema_checked": client_info.api_schema,
                        "reason": format!(
                            "does not expose /api/{}/version (404); compatibility cannot be \
                             verified — check the server URL and version",
                            client_info.api_schema
                        ),
                    }),
                    Err(e) => serde_json::json!({
                        "status": "unavailable",
                        "api_schema_checked": client_info.api_schema,
                        "reason": e.to_string(),
                    }),
                };
                let value = serde_json::json!({
                    "client": {
                        "version": env!("CHV_VERSION"),
                        "commit": env!("CHV_GIT_SHA"),
                        "build_date": env!("CHV_BUILD_DATE"),
                        "channel": env!("CHV_RELEASE_CHANNEL"),
                        "api_schema": client_info.api_schema,
                    },
                    "server": server_value,
                });
                chvctl::output::print_value(&value, &cli.output)
            } else {
                println!(
                    "chvctl {} (commit {}, build {}, channel {})",
                    env!("CHV_VERSION"),
                    env!("CHV_GIT_SHA"),
                    env!("CHV_BUILD_DATE"),
                    env!("CHV_RELEASE_CHANNEL"),
                );
                match server_result {
                    Ok(Some(server)) => println!(
                        "server: {} (commit {}, build {}, channel {}, api schema {})",
                        server.version,
                        server.commit,
                        server.build_date,
                        server.channel,
                        server.api_schema,
                    ),
                    Ok(None) => println!(
                        "server: unavailable (does not expose /api/{}/version (404); compatibility \
                         cannot be verified — check the server URL and version)",
                        client_info.api_schema,
                    ),
                    Err(e) => println!("server: unavailable ({e})"),
                }
                Ok(())
            }
        }
    };

    if let Err(e) = result {
        eprintln!("Error: {e}");
        std::process::exit(1);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::restore_default_sigpipe;

    #[test]
    fn restoring_sigpipe_replaces_an_ignored_disposition() {
        // SAFETY: process-local signal disposition, restored from the
        // captured original before the test returns.
        let original = unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };

        restore_default_sigpipe();

        // SAFETY: `original` is the disposition returned by the preceding
        // `signal` call; restoring it is process-local and test-scoped.
        let previous = unsafe { libc::signal(libc::SIGPIPE, original) };
        assert_eq!(previous, libc::SIG_DFL);
    }
}

#![allow(
    clippy::print_stdout,
    reason = "chvctl is a CLI; stdout is its user-facing output (ADR-009)"
)]

use clap::{Parser, Subcommand};

use chvctl::client;
use chvctl::commands::{auth, health, image, migrate, network, node, task, user, vm, volume};
use chvctl::compat;
use chvctl::config;
use chvctl::output::OutputFormat;

#[derive(Parser)]
#[command(
    name = "chvctl",
    version,
    about = "CLI for managing the CHV hypervisor platform"
)]
struct Cli {
    /// BFF server URL (default: http://localhost:8080 or from config)
    #[arg(long, global = true)]
    server: Option<String>,

    /// Auth token (overrides stored credential)
    #[arg(long, global = true)]
    token: Option<String>,

    /// Output format: table (default), json, yaml
    #[arg(long, global = true, default_value = "table")]
    output: OutputFormat,

    /// Allow talking to a control plane with a different major API schema
    /// (normally refused by the build handshake, #856)
    #[arg(long, global = true)]
    allow_version_mismatch: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Authenticate and store token
    Login(auth::LoginArgs),
    /// Manage virtual machines
    Vm {
        #[command(subcommand)]
        command: vm::VmCommands,
    },
    /// Manage compute nodes
    Node {
        #[command(subcommand)]
        command: node::NodeCommands,
    },
    /// Manage disk images
    Image {
        #[command(subcommand)]
        command: image::ImageCommands,
    },
    /// Manage storage volumes
    Volume {
        #[command(subcommand)]
        command: volume::VolumeCommands,
    },
    /// Manage networks
    Network {
        #[command(subcommand)]
        command: network::NetworkCommands,
    },
    /// Manage tasks/operations
    Task {
        #[command(subcommand)]
        command: task::TaskCommands,
    },
    /// Manage users (admin only)
    User {
        #[command(subcommand)]
        command: user::UserCommands,
    },
    /// Manage live migrations
    Migrate {
        #[command(subcommand)]
        command: migrate::MigrateCommands,
    },
    /// Health checks
    Health {
        #[command(subcommand)]
        command: health::HealthCommands,
    },
    /// Show version info
    Version,
}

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

    let cfg = config::load();

    let server_url = cli
        .server
        .or(cfg.server_url.clone())
        .unwrap_or_else(|| "http://localhost:8080".to_string());

    let token = cli.token.or_else(config::load_credentials);

    let client = client::BffClient::new(server_url, token);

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
        Commands::Login(args) => auth::execute(&client, args).await,
        Commands::Vm { command } => vm::execute(&client, command, &cli.output).await,
        Commands::Node { command } => node::execute(&client, command, &cli.output).await,
        Commands::Image { command } => image::execute(&client, command, &cli.output).await,
        Commands::Volume { command } => volume::execute(&client, command, &cli.output).await,
        Commands::Network { command } => network::execute(&client, command, &cli.output).await,
        Commands::Task { command } => task::execute(&client, command, &cli.output).await,
        Commands::User { command } => user::execute(&client, command, &cli.output).await,
        Commands::Migrate { command } => migrate::execute(&client, command, &cli.output).await,
        Commands::Health { command } => health::execute(&client, command, &cli.output).await,
        Commands::Version => {
            println!(
                "chvctl {} (commit {}, build {}, channel {})",
                env!("CHV_VERSION"),
                env!("CHV_GIT_SHA"),
                env!("CHV_BUILD_DATE"),
                env!("CHV_RELEASE_CHANNEL"),
            );
            match compat::fetch_server_build(&client, &client_info.api_schema).await {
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

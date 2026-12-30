#![allow(
    clippy::print_stdout,
    reason = "chv-node-join is a CLI; stdout reports public staging metadata and never secrets"
)]

//! `chv-node-join`: strict join-bundle validation and token-only CSR
//! enrollment for a fresh compute node (#1350, Phase 2 / 2.5).
//!
//! The helper never parses secrets in shell and never logs or prints bundle
//! contents, join tokens, private keys, or certificate PEM bodies. All output
//! is written into a root-only staging directory with mode 0600 files; the
//! installer owns final ownership/modes and service startup.

mod bundle;
mod stage;
mod tls;
mod token;
mod validate;

use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "chv-node-join",
    version,
    about = "Validate a CHV join bundle or enroll a compute node with a shared join token"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Validate a one-time join bundle and stage normalized node files
    Bundle {
        /// Path to the strict versioned `chv-join-<node>.chvjoin` file
        #[arg(long)]
        bundle: PathBuf,
        /// Root-only staging directory to populate
        #[arg(long)]
        out_dir: PathBuf,
        /// Optional advertise address override (must equal a bundle address)
        #[arg(long)]
        advertise_addr: Option<String>,
    },
    /// Discover CP trust, enroll with a shared join token, and stage a managed
    /// identity generation for the agent
    Token {
        /// Control-plane HTTPS endpoint, e.g. https://cp.example:8443
        #[arg(long)]
        control_plane_url: String,
        /// Out-of-band SHA-256 (lowercase hex) of the CP server CA DER
        #[arg(long)]
        ca_fingerprint: String,
        /// Immutable node id (CN/DNS SAN of the issued certificates)
        #[arg(long)]
        node_id: String,
        /// Unicast IP literal the control plane dials for this node's agent
        #[arg(long)]
        advertise_addr: String,
        /// Agent gRPC listener port reported in inventory
        #[arg(long, default_value_t = 9443)]
        agent_grpc_port: u16,
        /// Read the join token from this environment variable
        #[arg(long, conflicts_with_all = ["token_file", "token_stdin"])]
        token_env: Option<String>,
        /// Read the join token from this regular file
        #[arg(long, conflicts_with_all = ["token_env", "token_stdin"])]
        token_file: Option<PathBuf>,
        /// Read the join token from stdin (one line / trimmed)
        #[arg(long, conflicts_with_all = ["token_env", "token_file"])]
        token_stdin: bool,
        /// Root-only staging directory to populate
        #[arg(long)]
        out_dir: PathBuf,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    #[allow(deprecated)]
    if rustls::crypto::ring::default_provider()
        .install_default()
        .is_err()
    {
        eprintln!("chv-node-join: failed to install rustls ring crypto provider");
        return ExitCode::from(1);
    }

    let cli = Cli::parse();
    let result = match cli.command {
        Command::Bundle {
            bundle,
            out_dir,
            advertise_addr,
        } => bundle::run_bundle(&bundle, &out_dir, advertise_addr.as_deref()).await,
        Command::Token {
            control_plane_url,
            ca_fingerprint,
            node_id,
            advertise_addr,
            agent_grpc_port,
            token_env,
            token_file,
            token_stdin,
            out_dir,
        } => {
            let token =
                match token::read_token(token_env.as_deref(), token_file.as_deref(), token_stdin)
                    .await
                {
                    Ok(token) => token,
                    Err(error) => {
                        eprintln!("chv-node-join: {error}");
                        return ExitCode::from(2);
                    }
                };
            token::run_token(token::TokenJoinInput {
                control_plane_url,
                ca_fingerprint,
                node_id,
                advertise_addr,
                agent_grpc_port,
                token,
                out_dir,
            })
            .await
        }
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("chv-node-join: {error}");
            ExitCode::from(1)
        }
    }
}

use clap::{Parser, Subcommand};

use crate::commands::{auth, health, image, migrate, network, node, task, user, vm, volume};
use crate::completion::CompletionShell;
use crate::output::OutputFormat;

#[derive(Parser)]
#[command(
    name = "chvctl",
    version,
    about = "CLI for managing the CHV hypervisor platform"
)]
pub struct Cli {
    /// BFF server URL (env: CHVCTL_SERVER; default: http://localhost:8080 or
    /// from the config file/profile)
    #[arg(long, global = true)]
    pub server: Option<String>,

    /// Auth token (env: CHVCTL_TOKEN; overrides stored credential)
    #[arg(long, global = true)]
    pub token: Option<String>,

    /// Named profile from [profiles.<name>] in the config file
    #[arg(long, global = true)]
    pub profile: Option<String>,

    /// CA certificate bundle (PEM) to trust for the BFF TLS connection
    /// (env: CHVCTL_CA_CERT)
    #[arg(long, global = true, value_name = "PATH")]
    pub ca_cert: Option<String>,

    /// Output format: table (default), json, yaml
    #[arg(long, global = true, default_value = "table")]
    pub output: OutputFormat,

    /// Skip the destructive-action confirmation prompt
    #[arg(long, global = true)]
    pub yes: bool,

    /// Allow talking to a control plane with a different major API schema
    /// (normally refused by the build handshake, #856)
    #[arg(long, global = true)]
    pub allow_version_mismatch: bool,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand)]
pub enum Commands {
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
    /// Generate a shell completion script
    Completion {
        /// Shell to generate completions for
        #[arg(value_enum)]
        shell: CompletionShell,
    },
    /// Show version info
    Version,
}

impl Commands {
    /// The destructive action/target pair requiring confirmation, if this
    /// command is destructive. Used by the binary to refuse non-interactive
    /// invocations before any compatibility/network probe.
    pub fn destructive_confirmation_target(&self) -> Option<(&'static str, &str)> {
        match self {
            Commands::Vm { command } => match command {
                vm::VmCommands::Delete { vm_id } => Some(("delete VM", vm_id)),
                vm::VmCommands::Nmi { vm_id } => Some(("inject NMI into", vm_id)),
                vm::VmCommands::Disk {
                    command: vm::VmDiskCommands::Detach { volume_id, .. },
                } => Some(("detach disk", volume_id)),
                vm::VmCommands::Nic {
                    command: vm::VmNicCommands::Remove { attachment_id, .. },
                } => Some(("remove NIC", attachment_id)),
                vm::VmCommands::Iso {
                    command: vm::VmIsoCommands::Detach { attachment_id, .. },
                } => Some(("detach ISO media", attachment_id)),
                vm::VmCommands::Snapshot {
                    command: vm::VmSnapshotCommands::Restore { snapshot_id, .. },
                } => Some(("restore snapshot", snapshot_id)),
                vm::VmCommands::Snapshot {
                    command: vm::VmSnapshotCommands::Delete { snapshot_id, .. },
                } => Some(("delete snapshot", snapshot_id)),
                _ => None,
            },
            Commands::Volume { command } => match command {
                volume::VolumeCommands::Delete { volume_id } => Some(("delete volume", volume_id)),
                volume::VolumeCommands::Detach { volume_id, .. } => {
                    Some(("detach volume", volume_id))
                }
                volume::VolumeCommands::ForceReclaimCloneTarget { volume_id, .. } => {
                    Some(("reclaim clone target", volume_id))
                }
                volume::VolumeCommands::ForceReleaseLease { volume_id, .. } => {
                    Some(("clear lease on volume", volume_id))
                }
                _ => None,
            },
            Commands::Image { command } => match command {
                image::ImageCommands::Delete { image_id } => Some(("delete image", image_id)),
                _ => None,
            },
            Commands::Network { command } => match command {
                network::NetworkCommands::Delete { network_id } => {
                    Some(("delete network", network_id))
                }
                _ => None,
            },
            Commands::Node { command } => match command {
                node::NodeCommands::Remove { node_id, .. } => Some(("remove node", node_id)),
                node::NodeCommands::RevokeCertificate { node_id, .. } => {
                    Some(("revoke node certificate", node_id))
                }
                _ => None,
            },
            Commands::User { command } => match command {
                user::UserCommands::Delete { user_id } => Some(("delete user", user_id)),
                _ => None,
            },
            Commands::Login(_)
            | Commands::Task { .. }
            | Commands::Migrate { .. }
            | Commands::Health { .. }
            | Commands::Completion { .. }
            | Commands::Version => None,
        }
    }
}

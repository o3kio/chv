use clap::Subcommand;
use serde_json::json;

use crate::client::{BffClient, CliError};
use crate::confirmation::Confirmation;
use crate::output::{self, OutputFormat};

#[derive(Subcommand)]
pub enum NodeCommands {
    /// List all compute nodes
    List,
    /// Get details of a specific node
    Get {
        /// Node identifier
        node_id: String,
    },
    /// Drain a node (block new placement; stop workloads only with opt-in)
    Drain {
        /// Node identifier
        node_id: String,
        /// Stop workloads that still run on the node
        #[arg(long)]
        allow_workload_stop: bool,
    },
    /// Put a node into maintenance mode
    Maintenance {
        /// Node identifier
        node_id: String,
        /// Enable or disable maintenance mode
        #[arg(long)]
        enable: bool,
        /// Enter maintenance even with workloads still running
        #[arg(long)]
        force: bool,
        /// Operator reason recorded on the request
        #[arg(long)]
        reason: Option<String>,
    },
    /// Pause (cordon) a node's scheduling
    Pause {
        /// Node identifier
        node_id: String,
    },
    /// Resume a node's scheduling
    Resume {
        /// Node identifier
        node_id: String,
    },
    /// Remove (tombstone) a node (admin)
    Remove {
        /// Node identifier
        node_id: String,
        /// Stop workloads that still run on the node
        #[arg(long)]
        allow_workload_stop: bool,
        /// Why the node is being removed (required)
        #[arg(long)]
        reason: String,
    },
    /// Revoke a node certificate (admin; denylist checked per-RPC by the gRPC interceptor)
    RevokeCertificate {
        /// Node identifier
        node_id: String,
        /// Certificate serial to revoke (defaults to the node's active serial)
        #[arg(long)]
        certificate_serial: Option<String>,
        /// Why the certificate is being revoked (recorded in the audit trail)
        #[arg(long)]
        reason: String,
        /// Optional RFC 3339 timestamp for pruning this denylist row later
        #[arg(long)]
        expires_at: Option<String>,
    },
}

pub async fn execute(
    client: &BffClient,
    command: NodeCommands,
    format: &OutputFormat,
) -> Result<(), CliError> {
    let confirmation = Confirmation::from_terminal(false);
    execute_with_confirmation(client, command, format, &confirmation).await
}

pub async fn execute_with_confirmation(
    client: &BffClient,
    command: NodeCommands,
    format: &OutputFormat,
    confirmation: &Confirmation,
) -> Result<(), CliError> {
    match command {
        NodeCommands::List => {
            let resp = client.post("/v1/nodes", &json!({})).await?;
            let items = resp
                .get("items")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            output::print_list(
                &items,
                &[
                    "node_id",
                    "name",
                    "state",
                    "health",
                    "schedulable",
                    "cpu",
                    "memory",
                ],
                format,
            )?;
        }
        NodeCommands::Get { node_id } => {
            let resp = client
                .post("/v1/nodes/get", &json!({ "node_id": node_id }))
                .await?;
            output::print_value(&resp, format)?;
        }
        NodeCommands::Drain {
            node_id,
            allow_workload_stop,
        } => {
            let body = json!({
                "node_id": node_id,
                "action": "drain",
                "allow_workload_stop": allow_workload_stop,
            });
            client.post("/v1/nodes/mutate", &body).await?;
            output::print_status(format, format!("Node {node_id} draining."));
        }
        NodeCommands::Maintenance {
            node_id,
            enable,
            force,
            reason,
        } => {
            let action = if enable {
                "enter_maintenance"
            } else {
                "exit_maintenance"
            };
            let mut body = json!({ "node_id": node_id, "action": action });
            if enable {
                body["force"] = json!(force);
                if let Some(reason) = reason {
                    body["reason"] = json!(reason);
                }
            }
            client.post("/v1/nodes/mutate", &body).await?;
            if enable {
                output::print_status(format, format!("Node {node_id} entering maintenance mode."));
            } else {
                output::print_status(format, format!("Node {node_id} exiting maintenance mode."));
            }
        }
        NodeCommands::Pause { node_id } => {
            let body = json!({ "node_id": node_id, "action": "pause_scheduling" });
            client.post("/v1/nodes/mutate", &body).await?;
            output::print_status(format, format!("Node {node_id} scheduling paused."));
        }
        NodeCommands::Resume { node_id } => {
            let body = json!({ "node_id": node_id, "action": "resume_scheduling" });
            client.post("/v1/nodes/mutate", &body).await?;
            output::print_status(format, format!("Node {node_id} scheduling resumed."));
        }
        NodeCommands::Remove {
            node_id,
            allow_workload_stop,
            reason,
        } => {
            confirmation.confirm("remove node", &node_id)?;
            let body = json!({
                "node_id": node_id,
                "action": "remove",
                "allow_workload_stop": allow_workload_stop,
                "reason": reason,
            });
            client.post("/v1/nodes/mutate", &body).await?;
            output::print_status(format, format!("Node {node_id} removed."));
        }
        NodeCommands::RevokeCertificate {
            node_id,
            certificate_serial,
            reason,
            expires_at,
        } => {
            confirmation.confirm("revoke node certificate", &node_id)?;
            let mut body = json!({ "node_id": node_id, "reason": reason });
            if let Some(serial) = certificate_serial {
                body["certificate_serial"] = json!(serial);
            }
            if let Some(expires_at) = expires_at {
                body["expires_at"] = json!(expires_at);
            }
            let resp = client.post("/v1/nodes/revoke-certificate", &body).await?;
            let serials: Vec<String> = resp
                .get("revoked_serials")
                .and_then(|value| value.as_array())
                .map(|values| {
                    values
                        .iter()
                        .filter_map(|value| value.as_str().map(str::to_string))
                        .collect()
                })
                .filter(|values: &Vec<String>| !values.is_empty())
                .unwrap_or_else(|| {
                    vec![resp
                        .get("certificate_serial")
                        .and_then(|value| value.as_str())
                        .unwrap_or("<unknown>")
                        .to_string()]
                });
            let serials = serials.join(", ");
            let already = resp
                .get("already_revoked")
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            if already {
                output::print_status(
                    format,
                    format!(
                        "Certificate serial(s) {serials} for node {node_id} were already revoked."
                    ),
                );
            } else {
                output::print_status(
                    format,
                    format!(
                        "Revoked certificate serial(s) {serials} for node {node_id}. \
                         The node must re-enroll with a fresh bootstrap token before it can \
                         authenticate or rotate again."
                    ),
                );
            }
        }
    }
    Ok(())
}

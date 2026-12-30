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
    /// Manage shared one-time enrollment join tokens (admin; enrollment only)
    JoinToken {
        #[command(subcommand)]
        command: JoinTokenCommands,
    },
}

#[derive(Subcommand)]
pub enum JoinTokenCommands {
    /// Create a shared join token and print the one-time token/one-liner
    Create {
        /// Operator label shown in the token list
        #[arg(long)]
        label: String,
        /// Lifetime (e.g. 30m, 1h, 1800s); default 30m, max 1h
        #[arg(long)]
        ttl: Option<String>,
        /// Maximum enrollments using this token (default 1, max 1000)
        #[arg(long)]
        max_uses: Option<i64>,
        /// Optional node id this token is bound to
        #[arg(long)]
        intended_node_id: Option<String>,
    },
    /// List join tokens (never includes token material)
    List,
    /// Revoke a join token (future joins only; enrolled nodes unaffected)
    Revoke {
        /// Token identifier
        token_id: String,
        /// Optional operator reason
        #[arg(long)]
        reason: Option<String>,
    },
}

fn parse_ttl_seconds(raw: &str) -> Result<u64, CliError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(CliError::Usage("--ttl must not be empty".into()));
    }
    let (digits, multiplier) = match raw.as_bytes().last().copied() {
        Some(b's' | b'S') => (&raw[..raw.len() - 1], 1u64),
        Some(b'm' | b'M') => (&raw[..raw.len() - 1], 60u64),
        Some(b'h' | b'H') => (&raw[..raw.len() - 1], 3600u64),
        Some(byte) if byte.is_ascii_digit() => (raw, 1u64),
        _ => {
            return Err(CliError::Usage(format!(
                "invalid --ttl {raw:?}: use an integer with optional s/m/h suffix (e.g. 30m)"
            )))
        }
    };
    let value: u64 = digits.parse().map_err(|_| {
        CliError::Usage(format!(
            "invalid --ttl {raw:?}: use an integer with optional s/m/h suffix (e.g. 30m)"
        ))
    })?;
    value
        .checked_mul(multiplier)
        .ok_or_else(|| CliError::Usage(format!("--ttl {raw:?} is too large")))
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
        NodeCommands::JoinToken { command } => match command {
            JoinTokenCommands::Create {
                label,
                ttl,
                max_uses,
                intended_node_id,
            } => {
                let mut body = json!({ "label": label });
                if let Some(ttl) = ttl.as_deref() {
                    body["ttl_seconds"] = json!(parse_ttl_seconds(ttl)?);
                }
                if let Some(max_uses) = max_uses {
                    body["max_uses"] = json!(max_uses);
                }
                if let Some(intended_node_id) = intended_node_id {
                    body["intended_node_id"] = json!(intended_node_id);
                }
                let resp = client.post("/v1/nodes/join-tokens", &body).await?;
                if format.is_machine() {
                    output::print_value(&resp, format)?;
                } else {
                    let token = resp
                        .get("token")
                        .and_then(|v| v.as_str())
                        .unwrap_or("<missing>");
                    let token_id = resp
                        .get("token_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("<unknown>");
                    let expires_at = resp
                        .get("expires_at")
                        .and_then(|v| v.as_str())
                        .unwrap_or("<unknown>");
                    let max_uses = resp.get("max_uses").and_then(|v| v.as_i64()).unwrap_or(0);
                    let cp_url = resp
                        .get("control_plane_url")
                        .and_then(|v| v.as_str())
                        .unwrap_or("<unknown>");
                    let fingerprint = resp
                        .get("ca_fingerprint_sha256")
                        .and_then(|v| v.as_str())
                        .unwrap_or("<unknown>");
                    let one_liner = resp
                        .get("one_liner")
                        .and_then(|v| v.as_str())
                        .unwrap_or("<missing>");
                    println!("Join token (shown once; store securely): {token}");
                    println!("Token ID:       {token_id}");
                    println!("Expires at:     {expires_at}");
                    println!("Max uses:       {max_uses}");
                    println!("Control plane:  {cp_url}");
                    println!("CP server CA SHA-256: {fingerprint}");
                    println!("One-liner (prompts for the token; never put it in a URL or log):");
                    println!("{one_liner}");
                }
            }
            JoinTokenCommands::List => {
                let resp = client.get("/v1/nodes/join-tokens").await?;
                let items = resp
                    .get("join_tokens")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                output::print_list(
                    &items,
                    &[
                        "token_id",
                        "label",
                        "intended_node_id",
                        "max_uses",
                        "use_count",
                        "expires_at",
                        "revoked_at",
                        "created_by",
                    ],
                    format,
                )?;
            }
            JoinTokenCommands::Revoke { token_id, reason } => {
                let mut body = json!({ "token_id": token_id });
                if let Some(reason) = reason {
                    body["reason"] = json!(reason);
                }
                let resp = client.post("/v1/nodes/join-tokens/revoke", &body).await?;
                let changed = resp
                    .get("changed")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if format.is_machine() {
                    output::print_value(&resp, format)?;
                } else if changed {
                    output::print_status(format, format!("Join token {token_id} revoked."));
                } else {
                    output::print_status(
                        format,
                        format!("Join token {token_id} was already revoked."),
                    );
                }
            }
        },
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse_ttl_seconds;

    #[test]
    fn parse_ttl_supports_seconds_minutes_hours_and_machine_units() {
        assert_eq!(parse_ttl_seconds("300").expect("seconds"), 300);
        assert_eq!(parse_ttl_seconds("300s").expect("suffix seconds"), 300);
        assert_eq!(parse_ttl_seconds("15m").expect("minutes"), 900);
        assert_eq!(parse_ttl_seconds("1H").expect("hours"), 3600);
    }

    #[test]
    fn parse_ttl_rejects_empty_fractional_and_invalid_suffixes() {
        for raw in ["", "  ", "1.5h", "30d", "-5m", "18446744073709551615h"] {
            assert!(parse_ttl_seconds(raw).is_err(), "{raw:?} must be rejected");
        }
    }
}

use clap::Subcommand;
use serde_json::json;

use crate::client::{BffClient, CliError};
use crate::output::{self, OutputFormat};

#[derive(Subcommand)]
pub enum MigrateCommands {
    /// Start a migration for a VM
    Start {
        /// VM identifier to migrate
        vm_id: String,
        /// Target node to migrate to
        target_node: String,
        /// Migration mode: `local_precopy` (default, legacy carrier) or
        /// `shared_storage_memory` (E09 shared-storage, memory only).
        #[arg(long, value_name = "MODE")]
        mode: Option<String>,
        /// Required for `local_precopy`: pause the VM for the full transfer
        /// (stop-the-world). Live migration is disabled until #394 is
        /// proven; omitting this flag fails closed without sending a
        /// request. Must be absent/false for `shared_storage_memory`.
        #[arg(long)]
        pause_first: bool,
        /// Optional advanced CHV v53 migration maximum downtime in
        /// milliseconds (>= 1; default 300 when omitted).
        #[arg(long, value_name = "MS")]
        downtime_ms: Option<u64>,
        /// Optional advanced CHV v53 migration timeout in seconds
        /// (>= 1; default 3600 when omitted; timeout_strategy is Cancel).
        #[arg(long, value_name = "SECONDS")]
        timeout_s: Option<u64>,
    },
    /// Check status of a migration
    Status {
        /// Migration identifier
        migration_id: String,
    },
    /// Cancel an in-progress migration (admin role required)
    Cancel {
        /// Migration identifier
        migration_id: String,
    },
    /// List all migrations
    List,
}

pub async fn execute(
    client: &BffClient,
    command: MigrateCommands,
    format: &OutputFormat,
) -> Result<(), CliError> {
    match command {
        MigrateCommands::Start {
            vm_id,
            target_node,
            mode,
            pause_first,
            downtime_ms,
            timeout_s,
        } => {
            // E09: shared-storage mode is memory-only and refuses
            // pause-first, so the legacy #656 gate applies only to the
            // legacy/absent mode. The server still re-checks both.
            let shared_storage = mode.as_deref() == Some("shared_storage_memory");
            if shared_storage {
                if pause_first {
                    return Err(CliError::Usage(
                        "--pause-first is not supported with \
                         --mode shared_storage_memory: shared-storage migration transfers \
                         memory only"
                            .to_string(),
                    ));
                }
            } else {
                crate::commands::require_pause_first(pause_first)?;
            }
            // #372 DP4: there is no POST /v1/migrations route — the real
            // entry point is the vm-mutate migrate action, the exact path
            // `chvctl vm migrate` drives. The wire field is
            // `target_node_id`; the old body's `target_node` key was read
            // by nothing (the route it targeted did not exist).
            let mut body = json!({
                "vm_id": vm_id,
                "action": "migrate",
                "target_node_id": target_node,
                "pause_first": pause_first,
            });
            // Omit the key entirely for the legacy carrier so the legacy
            // request body stays byte-identical to the pre-E09 shape.
            if let Some(mode) = mode {
                body["mode"] = json!(mode);
            }
            // Issue #1247: validate optional advanced tuning with shared
            // CHV rules; omitted keys preserve the pre-#1247 body shape.
            crate::commands::validate_migration_tuning(downtime_ms, timeout_s)?;
            if let Some(ms) = downtime_ms {
                body["downtime_ms"] = json!(ms);
            }
            if let Some(secs) = timeout_s {
                body["timeout_s"] = json!(secs);
            }
            let resp = client.post("/v1/vms/mutate", &body).await?;
            output::print_status(
                format,
                format!("Migration initiated for VM {vm_id} to node {target_node}."),
            );
            output::print_value(&resp, format)?;
        }
        MigrateCommands::Status { migration_id } => {
            // #372 DP4b: the viewer-tier read route this command always
            // targeted — it 404'd from introduction until the route
            // existed. Unknown ids are a 404.
            let resp = client
                .get(&format!("/v1/migrations/{}", migration_id))
                .await?;
            output::print_value(&resp, format)?;
        }
        MigrateCommands::Cancel { migration_id } => {
            // #372 DP4: the real cancel route is the control plane's
            // admin-tier POST /admin/migrations/{id}/cancel — admin role
            // required (an operator-role token gets a 403), and the
            // server must be a CP admin endpoint, not a plain BFF bind.
            // The cancel is cooperative and best-effort: the migration
            // loop observes the flag at a safe point and rolls back; the
            // response's `outcome` says whether this call set the flag
            // (`requested`) or was a no-op (`already_requested`,
            // `already_terminal`). The route takes no body.
            let resp = client
                .post(
                    &format!("/admin/migrations/{}/cancel", migration_id),
                    &json!({}),
                )
                .await?;
            output::print_status(
                format,
                format!("Migration {migration_id} cancel requested."),
            );
            output::print_value(&resp, format)?;
        }
        MigrateCommands::List => {
            // #372 DP4b: the viewer-tier list route; the items carry the
            // migrations table's own column names (the old code read a
            // `migrations` key the BFF never served and printed columns
            // — `source_node`, `target_node`, `status`, `progress` —
            // that existed nowhere).
            let resp = client.get("/v1/migrations").await?;
            let items = resp
                .get("items")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            output::print_list(
                &items,
                &[
                    "migration_id",
                    "vm_id",
                    "source_node_id",
                    "destination_node_id",
                    "phase",
                    "cancel_requested",
                ],
                format,
            )?;
        }
    }
    Ok(())
}

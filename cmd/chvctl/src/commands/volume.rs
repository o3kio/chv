use clap::Subcommand;
use serde_json::json;

use super::vm::{parse_size_bytes, validate_storage_class};
use crate::client::{BffClient, CliError};
use crate::output::{self, OutputFormat};

#[derive(Subcommand)]
pub enum VolumeCommands {
    /// List all storage volumes
    List,
    /// Create a standalone data volume on a named node
    Create {
        /// Name for the new volume
        name: String,
        /// Placement node id (required — standalone volumes have no VM
        /// to place them and there is no default node)
        #[arg(long)]
        node: String,
        /// Capacity in BYTES (e.g. "1073741824", "512M", "10G"; a bare
        /// number is bytes, K/M/G/T suffixes are binary KiB/MiB/GiB/TiB),
        /// bounded 1 byte ..= 64 TiB. NOTE: unlike `vm create`'s
        /// GiB-valued --disk-size-gb, this flag is bytes-denominated —
        /// the volume-create contract field is `capacity_bytes` (#513
        /// DP9).
        #[arg(long)]
        size: String,
        /// Storage class (local, iscsi, ceph, lvm, nfs) — validated
        /// client-side against the same shared vocabulary the BFF
        /// checks (#372 DP9 / #513 DP5)
        #[arg(long)]
        storage_class: Option<String>,
    },
    /// Create a snapshot of a volume
    Snapshot {
        /// Volume identifier
        volume_id: String,
        /// Snapshot name (required — the BFF rejects the request without it)
        #[arg(long)]
        name: String,
    },
    /// Clone a volume
    Clone {
        /// Source volume identifier
        volume_id: String,
        /// Target volume id for the clone (the new volume's id)
        #[arg(long)]
        name: String,
    },
    /// Reclaim a retained re-dispatched clone target after an operator
    /// artifact probe (admin-only). Refuses without --confirm.
    ForceReclaimCloneTarget {
        /// Retained clone target volume identifier
        volume_id: String,
        /// Required explicit confirmation; the server also probes the
        /// target artifact and refuses if it exists or a publish is in
        /// flight.
        #[arg(long)]
        confirm: bool,
    },
    /// Delete a standalone data volume
    Delete {
        /// Volume identifier
        volume_id: String,
    },
    /// Clear a `suspect` or `fenced` NFS volume lease after operator
    /// inspection (D-CL1). The only way to clear those states; a healthy
    /// `held` lease is refused. The holder and epoch you observed are
    /// required, the holder must be re-typed as a second confirmation, and
    /// the reason is recorded as durable evidence. This is an operator
    /// attestation, not proof the old holder is dead.
    ForceReleaseLease {
        /// Volume identifier
        volume_id: String,
        /// Holder node id observed in the lease status
        #[arg(long)]
        holder: String,
        /// Lease epoch observed in the lease status
        #[arg(long)]
        epoch: u64,
        /// Second confirmation: re-type the observed holder node id
        #[arg(long)]
        confirm_holder: String,
        /// For a `suspect` lease, echo the reported `violation_reason`
        #[arg(long)]
        confirm_violation_reason: Option<String>,
        /// Why this row is being cleared (recorded with the admin identity)
        #[arg(long)]
        reason: String,
        /// Destructive-action confirmation; must be exactly "force-release"
        #[arg(long)]
        confirm: String,
    },
}

pub async fn execute(
    client: &BffClient,
    command: VolumeCommands,
    format: &OutputFormat,
) -> Result<(), CliError> {
    match command {
        VolumeCommands::List => {
            let resp = client.post("/v1/volumes", &json!({})).await?;
            let items = resp
                .get("items")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            // `attached_to` was a phantom column — the BFF serves
            // `attached_vm_id`/`attached_vm_name` (#372 DP10/§2.7(a)).
            output::print_list(
                &items,
                &[
                    "volume_id",
                    "name",
                    "size",
                    "status",
                    "attached_vm_id",
                    "attached_vm_name",
                ],
                format,
            );
        }
        VolumeCommands::Create {
            name,
            node,
            size,
            storage_class,
        } => {
            // #513 DP9: the wire contract is POST /v1/volumes/create —
            // `name`, a REQUIRED `node_id` (the flag is clap-required,
            // so the client never sends a node-less create; the BFF has
            // no first-enrolled-node default for storage placement),
            // `capacity_bytes` in BYTES, and an optional
            // `storage_class`. The capacity is deliberately NOT
            // GiB-denominated like `vm create`'s --disk-size-gb: the
            // route's field is `capacity_bytes`, so --size goes through
            // parse_size_bytes and the help text spells the unit out.
            let capacity_bytes = parse_size_bytes(&size)?;
            // Client-side mirror of the BFF's bound — the single shared
            // constant (chv_hypervisor_api::resources::MAX_VOLUME_BYTES,
            // the same shared home as the class vocabulary) — so a
            // typo'd or oversized --size fails locally with the same
            // rule the server enforces; the server check stays
            // authoritative. parse_size_bytes accepts "0", so the
            // lower bound is checked here too.
            if capacity_bytes <= 0
                || capacity_bytes > chv_hypervisor_api::resources::MAX_VOLUME_BYTES
            {
                return Err(CliError::Parse(format!(
                    "invalid --size {size:?}: must be between 1 and {} bytes (64 TiB)",
                    chv_hypervisor_api::resources::MAX_VOLUME_BYTES
                )));
            }
            let mut body = json!({
                "name": name,
                "node_id": node,
                "capacity_bytes": capacity_bytes,
            });
            if let Some(class) = storage_class {
                // Trim before validating AND before sending (the #519
                // discipline, parity with `vm create --storage-class`
                // and the BFF's trim-before-check): an untrimmed
                // client-side compare would over-reject where the
                // server trims first.
                let class = class.trim();
                validate_storage_class(class)?;
                body["storage_class"] = json!(class);
            }
            // The reserved keys (`attached_vm_id`, `seed_image_ref`)
            // are deliberately NOT expressible from the CLI — the BFF
            // rejects both with a loud 400 (DP4), and chvctl has no
            // flag for them; attach is the mutate path's job.
            let resp = client.post("/v1/volumes/create", &body).await?;
            println!("Volume created successfully.");
            output::print_value(&resp, format);
        }
        VolumeCommands::Snapshot { volume_id, name } => {
            // Field names are the BFF/proto contract (#372): the request
            // is rejected without a snapshot_name.
            let body = json!({ "volume_id": volume_id, "snapshot_name": name });
            let resp = client.post("/v1/volumes/snapshot", &body).await?;
            println!("Snapshot created.");
            output::print_value(&resp, format);
        }
        VolumeCommands::Clone { volume_id, name } => {
            // Field names are the BFF/proto contract (#372): the clone
            // target is a full volume id, not a display name.
            let body = json!({ "source_volume_id": volume_id, "target_volume_id": name });
            let resp = client.post("/v1/volumes/clone", &body).await?;
            println!("Volume cloned.");
            output::print_value(&resp, format);
        }
        VolumeCommands::ForceReclaimCloneTarget { volume_id, confirm } => {
            // #990: an audited operator repair, not a routine lifecycle
            // verb. Fail closed client-side before any probe: without the
            // explicit flag nothing is sent.
            if !confirm {
                return Err(CliError::Usage(
                    "refusing to reclaim a retained clone target without --confirm; \
                     the server first runs a read-only artifact probe on the target's \
                     node and refuses when the carrier exists or a .part publish is \
                     in flight"
                        .to_string(),
                ));
            }
            let resp = client
                .post(
                    "/v1/volumes/reclaim-clone-target",
                    &json!({ "volume_id": volume_id, "confirm": true }),
                )
                .await?;
            let node_id = resp
                .get("node_id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let locator = resp
                .get("locator")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let exists = resp
                .pointer("/probe/exists")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let part_in_flight = resp
                .pointer("/probe/part_in_flight")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let size_bytes = resp
                .pointer("/probe/size_bytes")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let reclaim_operation_id = resp
                .get("reclaim_operation_id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let removed = resp
                .get("removed_rows")
                .and_then(serde_json::Value::as_array)
                .map(|rows| {
                    rows.iter()
                        .filter_map(serde_json::Value::as_str)
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            println!("Reclaimed clone target {volume_id}.");
            println!("  node: {node_id}");
            println!("  locator: {locator}");
            println!(
                "  probe: exists={exists} part_in_flight={part_in_flight} size_bytes={size_bytes}"
            );
            println!("  removed rows: {removed}");
            println!("  audit operation: {reclaim_operation_id}");
            output::print_value(&resp, format);
        }
        VolumeCommands::Delete { volume_id } => {
            // #522 DP11: the wire contract is POST /v1/volumes/delete
            // with the `volume_id` field — the verb-POST
            // convention of `vms/delete`, the same body shape as
            // `vm delete` (`{"vm_id"}`) plus the contract §4 rule 10
            // `expected_generation`. The CLI reads the detail surface
            // first and sends the generation it observed; a concurrent
            // mutation is the BFF's typed 409, so the operator reruns
            // the command instead of silently deleting a moved target.
            // Deliberately NO --force flag
            // (DP5: the attached guard is the operator's safety net —
            // force-on-delete is data-loss-plus-live-disk in one key)
            // and NO --kind override (DP6: the 'data'-only kind gate
            // is also the locator gate); an attached or non-data
            // volume is the server's loud 400, surfaced through the
            // CLI's existing error path with the message naming the
            // detach-first / VM-lifecycle path.
            let view = client
                .post("/v1/volumes/get", &json!({ "volume_id": volume_id }))
                .await?;
            let expected_generation = view
                .pointer("/summary/desired_generation")
                .and_then(serde_json::Value::as_u64)
                .filter(|generation| *generation > 0)
                .ok_or_else(|| {
                    CliError::Usage(format!(
                        "volume {volume_id} did not report a desired_generation; \
                         refusing to delete without the contract rule 10 precondition"
                    ))
                })?;
            let body = json!({
                "volume_id": volume_id,
                "expected_generation": expected_generation,
            });
            // The output mirrors `volume create`'s accept-time shape
            // (`vm delete`'s message): the response is task-carrying —
            // `task_id` feeds `chvctl task watch`, which prints the
            // journaled terminal-failure cause (#530) if the
            // DeleteVolume dispatch fails.
            let resp = client.post("/v1/volumes/delete", &body).await?;
            println!("Volume {volume_id} deleted.");
            output::print_value(&resp, format);
        }
        VolumeCommands::ForceReleaseLease {
            volume_id,
            holder,
            epoch,
            confirm_holder,
            confirm_violation_reason,
            reason,
            confirm,
        } => {
            // Admin-only reconciliation surface (D-CL1). Fail closed
            // client-side on the same explicit confirmation markers the
            // server requires: an accidental invocation must not clear a
            // lease.
            if confirm != "force-release" {
                return Err(CliError::Usage(
                    "--confirm must be exactly \"force-release\"".to_string(),
                ));
            }
            if reason.trim().is_empty() {
                return Err(CliError::Usage(
                    "--reason is required and is recorded as evidence".to_string(),
                ));
            }
            if confirm_holder != holder {
                return Err(CliError::Usage(
                    "--confirm-holder must repeat --holder exactly".to_string(),
                ));
            }
            let mut body = json!({
                "holder_node_id": holder,
                "epoch": epoch,
                "confirm_holder_node_id": confirm_holder,
                "reason": reason,
                "confirm": confirm,
            });
            if let Some(violation_reason) = confirm_violation_reason {
                body["confirm_violation_reason"] = json!(violation_reason);
            }
            let resp = client
                .post(
                    &format!("/admin/volumes/{volume_id}/lease/force-release"),
                    &body,
                )
                .await?;
            println!("Volume {volume_id} lease cleared by operator reconciliation.");
            output::print_value(&resp, format);
        }
    }
    Ok(())
}

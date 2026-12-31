use clap::Subcommand;
use serde_json::json;
use std::time::{Duration, Instant};

use super::vm::{parse_size_bytes, validate_storage_class};
use crate::client::{BffClient, CliError};
use crate::confirmation::Confirmation;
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
        /// #1258: sustained bandwidth cap in bytes/second
        #[arg(long, value_name = "BYTES_PER_SEC")]
        max_bytes_per_sec: Option<i64>,
        /// #1258: sustained I/O operations cap per second
        #[arg(long, value_name = "IOPS")]
        max_iops: Option<i64>,
        /// #1258: optional one-time bandwidth burst in bytes (requires --max-bytes-per-sec)
        #[arg(long, value_name = "BYTES")]
        max_bytes_burst: Option<i64>,
        /// #1258: optional one-time operations burst (requires --max-iops)
        #[arg(long, value_name = "IOPS")]
        max_iops_burst: Option<i64>,
    },
    /// Update a volume's durable per-disk QoS (existing attachments require
    /// detach/re-attach or VM recreation; never live)
    ///
    /// Replaces the whole QoS configuration (absent fields are cleared).
    /// Cloud Hypervisor enforces the token buckets when a disk is created or
    /// newly attached; for an existing attached disk, changes take effect only
    /// after detach/re-attach or VM recreation/new attachment. This command
    /// never changes a live disk's limits.
    UpdateQos {
        /// Volume identifier
        volume_id: String,
        /// Sustained bandwidth cap in bytes/second
        #[arg(long, value_name = "BYTES_PER_SEC")]
        max_bytes_per_sec: Option<i64>,
        /// Sustained I/O operations cap per second
        #[arg(long, value_name = "IOPS")]
        max_iops: Option<i64>,
        /// Optional one-time bandwidth burst in bytes (requires --max-bytes-per-sec)
        #[arg(long, value_name = "BYTES")]
        max_bytes_burst: Option<i64>,
        /// Optional one-time operations burst (requires --max-iops)
        #[arg(long, value_name = "IOPS")]
        max_iops_burst: Option<i64>,
        /// Clear all configured QoS (mutually exclusive with QoS flags)
        #[arg(long)]
        clear: bool,
        /// Caller-observed desired generation (positive) for CAS fencing
        #[arg(long, value_name = "GENERATION")]
        expected_generation: Option<u64>,
    },
    /// Attach a standalone volume to a VM
    Attach {
        /// Volume identifier
        volume_id: String,
        /// Target VM identifier
        #[arg(long, value_name = "VM_ID")]
        vm: String,
        /// Wait for the attach task to reach a terminal status
        #[arg(long)]
        wait: bool,
        /// Give up after this many seconds when --wait is set (default 900)
        #[arg(long, default_value_t = 900)]
        timeout: u64,
    },
    /// Detach a volume from its VM
    Detach {
        /// Volume identifier
        volume_id: String,
        /// Wait for the detach task to reach a terminal status
        #[arg(long)]
        wait: bool,
        /// Give up after this many seconds when --wait is set (default 900)
        #[arg(long, default_value_t = 900)]
        timeout: u64,
    },
    /// Resize a standalone data volume (capacity in GiB)
    ///
    /// Core-managed offline resize is qualified only for detached local raw
    /// data volumes, growth-only, and requires a positive expected_generation.
    /// `--online` is the capability-gated #1203 path for a local raw `data`
    /// volume attached to a strictly Running VM and requires the durable
    /// `--attachment-id` reported by `/v1/volumes/get`; it fails closed unless
    /// the owning node durably advertises `online-volume-resize`.
    Resize {
        /// Volume identifier
        volume_id: String,
        /// New capacity in GiB (growth-only; 1..=65536)
        #[arg(long, value_name = "GIB")]
        size: i64,
        /// Caller-observed desired generation (required by Core-managed
        /// resize; omitted lets the legacy path proceed without fencing)
        #[arg(long, value_name = "GENERATION")]
        expected_generation: Option<u64>,
        /// #1203: request online growth for an attached volume on a running VM.
        /// Fails closed unless the durable online_resize_gate is supported.
        #[arg(long)]
        online: bool,
        /// #1203: durable attachment identity (required with --online; never
        /// derived from the volume id)
        #[arg(long, value_name = "ID")]
        attachment_id: Option<String>,
        /// Wait for the resize task to reach a terminal status
        #[arg(long)]
        wait: bool,
        /// Give up after this many seconds when --wait is set (default 900)
        #[arg(long, default_value_t = 900)]
        timeout: u64,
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
    /// Offline-migrate a local raw volume to the shared NFS class
    ///
    /// This is an OFFLINE operation: detach the volume first. The source
    /// stays authoritative until the destination copy verifies and commits,
    /// and no attach or VM start is allowed in the meantime.
    Migrate {
        /// Volume identifier
        volume_id: String,
        /// Destination storage class (only `nfs` is supported)
        #[arg(long, default_value = "nfs", value_name = "CLASS")]
        to_class: String,
        /// Contract rule 10 precondition; read from `/v1/volumes/get` when
        /// omitted
        #[arg(long, value_name = "GENERATION")]
        expected_generation: Option<u64>,
        /// Optional portable-export linkage (`exports.export_id`); omitted
        /// means derive by matching the node's fresh mount identity
        #[arg(long, value_name = "EXPORT_REF")]
        export_ref: Option<String>,
        /// Poll migration status until the copy is terminal
        #[arg(long)]
        wait: bool,
        /// Give up after this many seconds when --wait is set (default 7200)
        #[arg(long, default_value_t = 7200)]
        timeout: u64,
    },
    /// Show the latest offline-migration status for a volume
    ///
    /// Reports the real phase, bytes copied, digests, and any terminal error
    /// code for the most recent `volume migrate` attempt.
    MigrationStatus {
        /// Volume identifier
        volume_id: String,
    },
}

/// #1258: validate and normalize client-supplied disk QoS flags with the same
/// shared rules the BFF/runtime enforce. All absent means "no QoS configured".
pub(crate) fn parse_disk_qos_flags(
    max_bytes_per_sec: Option<i64>,
    max_iops: Option<i64>,
    max_bytes_burst: Option<i64>,
    max_iops_burst: Option<i64>,
) -> Result<Option<chv_common::disk_qos::DiskQos>, CliError> {
    chv_common::disk_qos::DiskQos::validated_option(Some(chv_common::disk_qos::DiskQos {
        max_bytes_per_sec,
        max_iops,
        max_bytes_burst,
        max_iops_burst,
    }))
    .map_err(|reason| CliError::Usage(format!("invalid disk QoS: {reason}")))
}

/// Render a task-bearing mutation response as `, task <id>` so acceptance
/// output names the operation without claiming it completed.
pub(crate) fn task_suffix(resp: &serde_json::Value) -> String {
    match resp.get("task_id").and_then(serde_json::Value::as_str) {
        Some(task_id) => format!(", task {task_id}"),
        None => String::new(),
    }
}

pub async fn execute(
    client: &BffClient,
    command: VolumeCommands,
    format: &OutputFormat,
) -> Result<(), CliError> {
    let confirmation = Confirmation::from_terminal(false);
    execute_with_confirmation(client, command, format, &confirmation).await
}

pub async fn execute_with_confirmation(
    client: &BffClient,
    command: VolumeCommands,
    format: &OutputFormat,
    confirmation: &Confirmation,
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
            )?;
        }
        VolumeCommands::Create {
            name,
            node,
            size,
            storage_class,
            max_bytes_per_sec,
            max_iops,
            max_bytes_burst,
            max_iops_burst,
        } => {
            let qos =
                parse_disk_qos_flags(max_bytes_per_sec, max_iops, max_bytes_burst, max_iops_burst)?;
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
            if let Some(qos) = qos {
                body["qos"] = json!(qos);
            }
            // The reserved keys (`attached_vm_id`, `seed_image_ref`)
            // are deliberately NOT expressible from the CLI — the BFF
            // rejects both with a loud 400 (DP4), and chvctl has no
            // flag for them; attach is the mutate path's job.
            let resp = client.post("/v1/volumes/create", &body).await?;
            output::print_status(format, "Volume created successfully.");
            output::print_value(&resp, format)?;
        }
        VolumeCommands::UpdateQos {
            volume_id,
            max_bytes_per_sec,
            max_iops,
            max_bytes_burst,
            max_iops_burst,
            clear,
            expected_generation,
        } => {
            let has_qos_flags = max_bytes_per_sec.is_some()
                || max_iops.is_some()
                || max_bytes_burst.is_some()
                || max_iops_burst.is_some();
            if clear && has_qos_flags {
                return Err(CliError::Usage(
                    "--clear is mutually exclusive with QoS flags".into(),
                ));
            }
            if !clear && !has_qos_flags {
                return Err(CliError::Usage(
                    "provide at least one QoS flag (--max-bytes-per-sec, --max-iops, \
                     --max-bytes-burst, --max-iops-burst) or --clear"
                        .into(),
                ));
            }
            if matches!(expected_generation, Some(0)) {
                return Err(CliError::Usage(
                    "--expected-generation must be greater than zero".into(),
                ));
            }
            let qos = if clear {
                None
            } else {
                parse_disk_qos_flags(max_bytes_per_sec, max_iops, max_bytes_burst, max_iops_burst)?
            };
            let mut body = json!({
                "volume_id": volume_id,
                "action": "update_qos",
                "qos": qos,
            });
            if let Some(generation) = expected_generation {
                body["expected_generation"] = json!(generation);
            }
            let resp = client.post("/v1/volumes/mutate", &body).await?;
            let summary = resp
                .get("summary")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("Volume QoS updated");
            output::print_status(format, summary);
            output::print_value(&resp, format)?;
        }
        VolumeCommands::Attach {
            volume_id,
            vm,
            wait,
            timeout,
        } => {
            let deadline = if wait {
                Some(super::timeout_deadline(timeout)?)
            } else {
                None
            };
            let body = json!({
                "volume_id": volume_id,
                "action": "attach",
                "force": false,
                "vm_id": vm,
            });
            let resp = client.post("/v1/volumes/mutate", &body).await?;
            output::print_status(
                format,
                format!(
                    "Volume {volume_id} attach accepted for VM {vm}{}.",
                    task_suffix(&resp)
                ),
            );
            super::task::finish_task_command(client, resp, wait, timeout, deadline, format).await?;
        }
        VolumeCommands::Detach {
            volume_id,
            wait,
            timeout,
        } => {
            let deadline = if wait {
                Some(super::timeout_deadline(timeout)?)
            } else {
                None
            };
            confirmation.confirm("detach volume", &volume_id)?;
            let body = json!({
                "volume_id": volume_id,
                "action": "detach",
                "force": false,
            });
            let resp = client.post("/v1/volumes/mutate", &body).await?;
            output::print_status(
                format,
                format!("Volume {volume_id} detach accepted{}.", task_suffix(&resp)),
            );
            super::task::finish_task_command(client, resp, wait, timeout, deadline, format).await?;
        }
        VolumeCommands::Resize {
            volume_id,
            size,
            expected_generation,
            online,
            attachment_id,
            wait,
            timeout,
        } => {
            let resize_bytes = super::parse_size_gib(size, "--size")?;
            let expected_generation = match expected_generation {
                Some(0) => {
                    return Err(CliError::Usage(
                        "--expected-generation must be greater than zero".into(),
                    ))
                }
                other => other,
            };
            let attachment_id =
                super::validate_online_resize_flags(&volume_id, online, attachment_id.as_deref())?;
            if online && expected_generation.is_none() {
                return Err(CliError::Usage(
                    "--online resize requires a positive --expected-generation (core-managed resize fences on the durable desired generation)"
                        .into(),
                ));
            }
            let deadline = if wait {
                Some(super::timeout_deadline(timeout)?)
            } else {
                None
            };
            let online_attachment_id = if let Some(attachment_id) = attachment_id.as_deref() {
                // #1203: never send online intent based on a stale or absent
                // read projection; the durable capability/authority/scope/VM
                // gate is checked before the mutation, and the server remains
                // authoritative for admission.
                let volume_view = client
                    .post("/v1/volumes/get", &json!({ "volume_id": volume_id }))
                    .await?;
                let summary = volume_view
                    .get("summary")
                    .ok_or_else(|| CliError::Parse("unexpected /v1/volumes/get shape".into()))?;
                super::verify_online_resize_gate(summary, &volume_id, attachment_id)?;
                Some(attachment_id)
            } else {
                None
            };
            let mut body = json!({
                "volume_id": volume_id,
                "action": "resize",
                "force": false,
                "resize_bytes": resize_bytes,
            });
            if let Some(generation) = expected_generation {
                body["expected_generation"] = json!(generation);
            }
            if let Some(attachment_id) = online_attachment_id {
                body["online"] = json!(true);
                body["attachment_id"] = json!(attachment_id);
            }
            let resp = client.post("/v1/volumes/mutate", &body).await?;
            if online {
                output::print_status(
                    format,
                    format!(
                        "Volume {volume_id} online resize accepted{}; this is acceptance, not completion.",
                        task_suffix(&resp)
                    ),
                );
                output::print_status(format, super::ONLINE_RESIZE_ACCEPTED_NOTE);
            } else {
                output::print_status(
                    format,
                    format!("Volume {volume_id} resize accepted{}.", task_suffix(&resp)),
                );
            }
            super::task::finish_task_command(client, resp, wait, timeout, deadline, format).await?;
        }
        VolumeCommands::Snapshot { volume_id, name } => {
            // Field names are the BFF/proto contract (#372): the request
            // is rejected without a snapshot_name.
            let body = json!({ "volume_id": volume_id, "snapshot_name": name });
            let resp = client.post("/v1/volumes/snapshot", &body).await?;
            output::print_status(format, "Snapshot created.");
            output::print_value(&resp, format)?;
        }
        VolumeCommands::Clone { volume_id, name } => {
            // Field names are the BFF/proto contract (#372): the clone
            // target is a full volume id, not a display name.
            let body = json!({ "source_volume_id": volume_id, "target_volume_id": name });
            let resp = client.post("/v1/volumes/clone", &body).await?;
            output::print_status(format, "Volume cloned.");
            output::print_value(&resp, format)?;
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
            confirmation.confirm("reclaim clone target", &volume_id)?;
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
            output::print_status(format, format!("Reclaimed clone target {volume_id}."));
            output::print_status(format, format!("  node: {node_id}"));
            output::print_status(format, format!("  locator: {locator}"));
            output::print_status(
                format,
                format!(
                    "  probe: exists={exists} part_in_flight={part_in_flight} size_bytes={size_bytes}"
                ),
            );
            output::print_status(format, format!("  removed rows: {removed}"));
            output::print_status(format, format!("  audit operation: {reclaim_operation_id}"));
            output::print_value(&resp, format)?;
        }
        VolumeCommands::Delete { volume_id } => {
            confirmation.confirm("delete volume", &volume_id)?;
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
            output::print_status(format, format!("Volume {volume_id} deleted."));
            output::print_value(&resp, format)?;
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
            confirmation.confirm("clear lease on volume", &volume_id)?;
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
            output::print_status(
                format,
                format!("Volume {volume_id} lease cleared by operator reconciliation."),
            );
            output::print_value(&resp, format)?;
        }
        VolumeCommands::Migrate {
            volume_id,
            to_class,
            expected_generation,
            export_ref,
            wait,
            timeout,
        } => {
            let to_class = to_class.trim();
            if to_class != "nfs" {
                return Err(CliError::Usage(format!(
                    "unsupported --to-class {to_class:?}: only 'nfs' is supported"
                )));
            }
            // Validate the bounded-wait deadline before any POST (including
            // the expected-generation read) so an out-of-range --timeout is a
            // local usage error and sends no migration request.
            if wait {
                super::timeout_deadline(timeout)?;
            }
            let expected_generation = match expected_generation {
                Some(generation) if generation > 0 => generation,
                Some(_) => {
                    return Err(CliError::Usage(
                        "--expected-generation must be greater than zero".into(),
                    ))
                }
                None => {
                    let view = client
                        .post("/v1/volumes/get", &json!({ "volume_id": volume_id }))
                        .await?;
                    view.pointer("/summary/desired_generation")
                        .and_then(serde_json::Value::as_u64)
                        .filter(|generation| *generation > 0)
                        .ok_or_else(|| {
                            CliError::Usage(format!(
                                "volume {volume_id} did not report a desired_generation; \
                                 pass --expected-generation"
                            ))
                        })?
                }
            };

            // The downtime disclosure is deliberate (epic §10): an operator
            // must never infer zero-downtime from this verb.
            output::print_status(
                format,
                "WARNING: this is an OFFLINE volume migration. The volume must be \
                 detached and stays offline for the whole copy; attach/VM start are \
                 refused until it verifies and commits.",
            );
            let mut body = json!({
                "volume_id": volume_id,
                "target_class": to_class,
                "expected_generation": expected_generation,
            });
            if let Some(export_ref) = export_ref
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                body["export_ref"] = json!(export_ref);
            }
            let resp = client.post("/v1/volumes/migrate", &body).await?;
            let operation_id = resp
                .get("task_id")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            output::print_status(
                format,
                format!("Volume migration accepted for {volume_id} -> {to_class}."),
            );
            if !wait {
                output::print_value(&resp, format)?;
            } else {
                let deadline = super::timeout_deadline(timeout)?;
                let mut last_phase = String::new();
                let mut terminal_seen = false;
                let last_status = loop {
                    let mut status_body = json!({ "volume_id": volume_id });
                    if let Some(operation_id) = operation_id.as_deref() {
                        status_body["operation_id"] = json!(operation_id);
                    }
                    let status = client
                        .post("/v1/volumes/migration-status", &status_body)
                        .await?;
                    let phase = status
                        .get("phase")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown")
                        .to_string();
                    let copied = status
                        .get("bytes_copied")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let total = status
                        .get("total_bytes")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let percent = status
                        .get("progress_percent")
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.0);
                    if phase != last_phase || phase == "copying" || phase == "verifying" {
                        output::print_status(
                            format,
                            format!("phase={phase} progress={copied}/{total} ({percent:.1}%)"),
                        );
                        last_phase = phase.clone();
                    }
                    let terminal = status
                        .get("terminal")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    if terminal {
                        terminal_seen = true;
                        if phase != "completed" {
                            let code = status
                                .get("error_code")
                                .and_then(|v| v.as_str())
                                .unwrap_or("VOLUME_MIGRATION_FAILED");
                            let message = status
                                .get("error_message")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            output::print_value(
                                &json!({ "accepted": &resp, "status": &status }),
                                format,
                            )?;
                            return Err(CliError::Task(format!(
                                "volume {volume_id} migration ended {phase}: {code}: {message}"
                            )));
                        }
                        output::print_status(
                            format,
                            format!("Volume {volume_id} migration completed; source retained."),
                        );
                        output::print_value(
                            &json!({ "accepted": &resp, "status": &status }),
                            format,
                        )?;
                        break status;
                    }
                    if Instant::now() >= deadline {
                        break status;
                    }
                    tokio::time::sleep(Duration::from_secs(2)).await;
                };
                if !terminal_seen {
                    output::print_value(
                        &json!({ "accepted": &resp, "status": &last_status }),
                        format,
                    )?;
                    return Err(CliError::Task(format!(
                        "volume {volume_id} migration did not reach a terminal phase before \
                         --wait timed out after {timeout}s; run `chvctl volume migration-status \
                         {volume_id}`"
                    )));
                }
            }
        }
        VolumeCommands::MigrationStatus { volume_id } => {
            let status = client
                .post(
                    "/v1/volumes/migration-status",
                    &json!({ "volume_id": volume_id }),
                )
                .await?;
            output::print_value(&status, format)?;
        }
    }
    Ok(())
}

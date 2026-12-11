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
        /// Storage class (local, iscsi, ceph, lvm) — validated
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
    /// Delete a standalone data volume
    Delete {
        /// Volume identifier
        volume_id: String,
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
        /// Poll migration status until the copy is terminal
        #[arg(long)]
        wait: bool,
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
        VolumeCommands::Migrate {
            volume_id,
            to_class,
            expected_generation,
            wait,
        } => {
            let to_class = to_class.trim();
            if to_class != "nfs" {
                return Err(CliError::Usage(format!(
                    "unsupported --to-class {to_class:?}: only 'nfs' is supported"
                )));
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
            println!(
                "WARNING: this is an OFFLINE volume migration. The volume must be \
                 detached and stays offline for the whole copy; attach/VM start are \
                 refused until it verifies and commits."
            );
            let body = json!({
                "volume_id": volume_id,
                "target_class": to_class,
                "expected_generation": expected_generation,
            });
            let resp = client.post("/v1/volumes/migrate", &body).await?;
            println!("Volume migration accepted for {volume_id} -> {to_class}.");
            output::print_value(&resp, format);

            if wait {
                let mut last_phase = String::new();
                let mut terminal_seen = false;
                for _ in 0..3600 {
                    let status = client
                        .post(
                            "/v1/volumes/migration-status",
                            &json!({ "volume_id": volume_id }),
                        )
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
                        println!("phase={phase} progress={copied}/{total} ({percent:.1}%)");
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
                            return Err(CliError::Task(format!(
                                "volume {volume_id} migration ended {phase}: {code}: {message}"
                            )));
                        }
                        println!("Volume {volume_id} migration completed; source retained.");
                        output::print_value(&status, format);
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                }
                if !terminal_seen {
                    return Err(CliError::Task(format!(
                        "volume {volume_id} migration did not reach a terminal phase before \
                         --wait gave up; run `chvctl volume migration-status {volume_id}`"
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
            output::print_value(&status, format);
        }
    }
    Ok(())
}

//! Lossless translation from the legacy lifecycle RPC vocabulary to Core mutations.
//!
//! This adapter is wired in core-managed authority mode: the legacy
//! lifecycle handlers call [`crate::AgentServer`]'s core-managed mutation path,
//! which routes through [`adapt_legacy_vm_mutation`]. The caller's audit
//! metadata (requester, external operation ID, request timestamp, legacy
//! desired generation) is carried into the `SubmitMutation` envelope and
//! durably journaled by `OperationService::submit`, never kept memory-only.

use crate::VmSpec;
use cellhv_core_operations::{MutationCommand, SubmitMutation};
use cellhv_core_types::{
    canonical_mac_address, migration_cancel_operation_id, migration_operation_id,
    validate_migration_receiver_url, BootSpec, ComputeSpec, HostId, HypervisorTuning,
    IdempotencyKey, MigrationId, MigrationMode, MigrationRole, NetworkAttachmentL2,
    NetworkAttachmentRef, NicAddressing, ObservedPowerState, OperationId, OperationRequestMetadata,
    RequestedPowerState, ResourceVersion, StorageAttachmentRef, VmDefinition, VmId,
    VsockDeviceSpec, LEGACY_OPERATION_ID_PREFIX,
};
use cellhv_nodecache_migration::{legacy_network_attachment_id, legacy_storage_attachment_id};
use chv_errors::ChvError;
use control_plane_node_api::control_plane_node_api as proto;
use std::path::{Component, Path};

const SCOPE_PREFIX: &str = "control-plane-node.v1";

#[derive(Debug, Clone, PartialEq)]
pub struct LegacyRequestMeta {
    pub operation_id: String,
    pub requested_by: String,
    pub target_node_id: String,
    pub desired_state_version: String,
    pub request_unix_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegacyVersionContext {
    pub desired_generation: u64,
    /// Expected Core VM version for VM-subject mutations. Volume snapshot/
    /// clone commands are volume-subject and carry no VM version.
    pub expected_core_version: Option<ResourceVersion>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LegacyMutationIntent {
    pub external_operation_id: String,
    pub requested_by: String,
    pub request_unix_ms: i64,
    pub version: LegacyVersionContext,
    pub submission: SubmitMutation,
}

/// Core-managed live-migration fields carried by a `MigrateVmRequest`.
///
/// `mode` is the raw proto `MigrationMode` value; `None` represents an absent
/// config/mode and is refused (there is no pause-first fallback on the Core
/// path). `destination_receiver_url` is the destination agent's locally bound
/// receiver endpoint, created from the validated `[migration] advertise_address`;
/// it is required for the destination role and forbidden for the source role,
/// whose receiver URL comes from `receiver_url` (the CP-forwarded destination
/// endpoint).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreMigrateVmInput {
    pub migration_id: String,
    pub vm_id: String,
    pub source_node_id: String,
    pub destination_node_id: String,
    pub role: i32,
    pub mode: Option<i32>,
    pub pause_first: bool,
    pub volume_authorization_count: usize,
    /// `MigrationConfig.receiver_url` as supplied by the caller. For the source
    /// role this is the validated destination receiver endpoint. For the
    /// destination role it must be empty: the destination must not accept a
    /// caller-chosen bind/redirect endpoint.
    pub receiver_url: String,
    /// Issue #1247: optional raw prototype tuning scalars carried from the
    /// additive proto fields. Absent values default to CHV-owned v53 policy.
    pub downtime_ms: Option<u64>,
    pub timeout_s: Option<u64>,
    pub timeout_strategy: Option<i32>,
    pub connections: Option<u32>,
    /// ADR-056 stream security enum value from `MigrationConfig`.
    pub stream_security: i32,
    /// ADR-056 public migration CA SHA-256 fingerprint from `MigrationConfig`.
    pub migration_tls_ca_sha256: String,
    /// Trusted locally-bound destination receiver URL (destination role only).
    pub destination_receiver_url: Option<String>,
    pub expected_placement_generation: u64,
    pub handoff_epoch: u64,
    pub expected_vm_version: u64,
    /// P7-5 destination-only canonical `VmDefinition` JSON bytes.
    pub destination_vm_definition_json: Vec<u8>,
}

/// Core-managed cancellation fields carried by a `CancelMigrationRequest`.
///
/// `original_operation_id` is `CancelMigrationRequest.operation_id`: the
/// original migrate operation id retained for correlation. The Core cancel
/// operation id and target migrate operation id are always derived
/// deterministically from `(migration_id, target_role)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreCancelMigrationInput {
    pub migration_id: String,
    pub vm_id: String,
    pub target_role: i32,
    pub original_operation_id: String,
    pub expected_placement_generation: u64,
    pub handoff_epoch: u64,
    pub expected_vm_version: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LegacyVmMutation {
    Create {
        vm_id: String,
        spec: Box<VmSpec>,
    },
    Start {
        vm_id: String,
    },
    Stop {
        vm_id: String,
        force: bool,
    },
    Reboot {
        vm_id: String,
        force: bool,
    },
    Pause {
        vm_id: String,
    },
    Resume {
        vm_id: String,
    },
    Delete {
        vm_id: String,
        force: bool,
    },
    /// Journal-only diagnostic NMI injection. No desired-state mutation.
    InjectNmi {
        vm_id: String,
    },
    /// E07: dynamic volume attach. `spec_json` is the CP attach carrier
    /// (`{"backend_class": ..., "locator": ..., "nfs": {...}, ...}`); it is
    /// parsed into the same validated [`StorageAttachmentRef`] a create
    /// definition carries, so the Core journal, not an inline side effect,
    /// owns the topology change.
    AttachVolume {
        vm_id: String,
        volume_id: String,
        spec_json: Vec<u8>,
        attachment_id: String,
        online: bool,
    },
    /// E07: dynamic volume detach. `volume_id` is the stord session identity;
    /// the legacy attachment id is the same volume id by convention.
    DetachVolume {
        vm_id: String,
        volume_id: String,
    },
    Snapshot {
        vm_id: String,
        snapshot_name: String,
    },
    /// B1 (#1201): stopped-VM network attachment changes. The explicit
    /// attachment is validated and journaled as a Core network command so
    /// the durable desired topology changes only through Core authority.
    AttachNetwork {
        vm_id: String,
        attachment: NetworkAttachmentRef,
        online: bool,
    },
    DetachNetwork {
        vm_id: String,
        attachment_id: String,
    },
    ReplaceNetworkAttachment {
        vm_id: String,
        attachment_id: String,
        attachment: NetworkAttachmentRef,
    },
    /// #1213: stopped-VM ISO media (read-only raw disk) attach/detach.
    AttachIsoMedia {
        vm_id: String,
        attachment: cellhv_core_types::IsoMediaAttachmentRef,
    },
    DetachIsoMedia {
        vm_id: String,
        attachment_id: String,
    },
    /// #1213: stopped-VM firmware boot-order hint update.
    UpdateBootOrder {
        vm_id: String,
        ordered_attachment_ids: Vec<String>,
    },
    /// Row 4: Core-managed VM snapshot restore. The command is VM-subject and
    /// journal-only (no desired-state or VM version bump); the caller's
    /// observed generation is validated and bound into the Core command so it
    /// participates in the canonical request fingerprint and journal row.
    RestoreSnapshot {
        vm_id: String,
        snapshot_path: String,
        expected_generation: u64,
        restore_options: chv_common::restore_options::RestoreOptions,
    },
}

/// The legacy volume snapshot/clone vocabulary (E04).
///
/// These commands journal against a volume subject, so they cannot use
/// [`LegacyVmMutation`] / [`adapt_legacy_vm_mutation`]: the Core command
/// carries no `expected_vm_version` and binds its source generation inside
/// the command instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LegacyVolumeMutation {
    Snapshot {
        volume_id: String,
        snapshot_name: String,
    },
    Clone {
        source_volume_id: String,
        target_volume_id: String,
        /// Materialized artifact name for the copy. The legacy clone RPC has
        /// no snapshot-name field; the target volume id is the clone name
        /// the stord local backend navigates (`{target}.img`).
        clone_name: String,
    },
    /// Row 1: standalone data-volume create. Only the local backend class is
    /// qualified for Core-managed create; non-local classes and NFS export
    /// fields are refused here, before any Core journal row or desired-state
    /// write. The carrier's spec is parsed into typed fields rather than
    /// forwarding an opaque JSON blob into the journal.
    Create {
        volume_id: String,
        volume_spec_json: Vec<u8>,
        owner_id: String,
        volume_kind: String,
    },
    /// #1080: standalone data-volume delete. The destroy carrier's class and
    /// export identity are parsed and validated here before journaling; the
    /// durable ownership/kind provenance travels in the Core command so the
    /// runtime can enforce it again without trusting the control plane.
    Delete {
        volume_id: String,
        /// #1080 F1: the caller's explicit pre-delete generation, distinct
        /// from `meta.desired_state_version` (the dispatch target generation).
        expected_generation: u64,
        backend_class: String,
        volume_spec_json: Vec<u8>,
        owner_id: String,
        volume_kind: String,
        /// #974: additive optional safe creating-operation/VM identity for the
        /// deterministic never-materialised boot-volume create-reclaim.
        create_reclaim_operation_id: Option<String>,
        create_reclaim_vm_id: Option<String>,
    },
    /// Core-managed deletion of one named snapshot of a detached standalone
    /// volume. The operation subject is the owning volume; the snapshot name
    /// remains the canonical correlation payload.
    ///
    /// `expected_generation` is the caller-observed volume generation. It is
    /// deliberately NOT the dispatch generation in
    /// `meta.desired_state_version`: the command carries both independently.
    DeleteSnapshot {
        volume_id: String,
        snapshot_name: String,
        expected_generation: u64,
        backend_class: String,
        volume_spec_json: Vec<u8>,
        owner_id: String,
        volume_kind: String,
    },
    /// Row 3: Core-managed restore of one named snapshot onto a detached
    /// standalone raw data volume. Only the local backend class, `data` kind,
    /// raw/absent image type, and canonical snapshot name are qualified;
    /// NFS/export fields and unknown spec fields are refused before journaling.
    Restore {
        volume_id: String,
        snapshot_name: String,
        /// Caller-observed pre-restore generation, distinct from
        /// `meta.desired_state_version` (the dispatch target generation).
        expected_generation: u64,
        backend_class: String,
        volume_spec_json: Vec<u8>,
        owner_id: String,
        volume_kind: String,
    },
    /// Row 16 / B3: standalone data-volume resize. Only the local class,
    /// raw image format, and growth-only sizes are qualified; NFS/export
    /// fields and unknown spec fields are refused before any journal row.
    /// `attached_vm_id` is the optional durable owner for an offline attached
    /// resize; absent/empty preserves the detached path.
    Resize {
        volume_id: String,
        /// Caller-observed pre-resize generation, distinct from
        /// `meta.desired_state_version` (the dispatch target generation).
        expected_generation: u64,
        backend_class: String,
        volume_spec_json: Vec<u8>,
        owner_id: String,
        volume_kind: String,
        current_size_bytes: u64,
        new_size_bytes: u64,
        attached_vm_id: String,
        /// ADR-053 O2a explicit online resize intent.
        online: bool,
        /// ADR-053 O2a disk/stord attachment handle (non-empty only online).
        attachment_id: String,
    },
}

/// Translate a legacy request without executing or persisting it.
///
/// The scope includes the target node and VM, while the key includes both the
/// caller's operation ID and generation. Replays are therefore stable and the
/// same operation ID cannot accidentally alias a different desired generation.
pub fn adapt_legacy_vm_mutation(
    meta: &LegacyRequestMeta,
    node_id: &str,
    mutation: LegacyVmMutation,
    expected_core_version: ResourceVersion,
) -> Result<LegacyMutationIntent, ChvError> {
    require_non_empty("node_id", node_id)?;
    require_non_empty("target_node_id", &meta.target_node_id)?;
    if meta.target_node_id != node_id {
        return invalid("target_node_id", "must match request node_id");
    }

    require_non_empty("operation_id", &meta.operation_id)?;
    let desired_generation = parse_generation(&meta.desired_state_version)?;
    let (vm_id, command) = match mutation {
        LegacyVmMutation::Create { vm_id, spec } => {
            if expected_core_version.get() != 1 {
                return invalid("expected_core_version", "create requires Core version 1");
            }
            let definition = convert_create_spec(&vm_id, *spec)?;
            (
                definition.id.clone(),
                MutationCommand::CreateVm { definition },
            )
        }
        LegacyVmMutation::Start { vm_id } => {
            let vm_id = VmId::new(vm_id)?;
            (vm_id.clone(), MutationCommand::StartVm { vm_id })
        }
        LegacyVmMutation::Stop { vm_id, force } => {
            reject_force(force, "stop")?;
            let vm_id = VmId::new(vm_id)?;
            (vm_id.clone(), MutationCommand::StopVm { vm_id })
        }
        LegacyVmMutation::Reboot { vm_id, force } => {
            reject_force(force, "reboot")?;
            let vm_id = VmId::new(vm_id)?;
            (vm_id.clone(), MutationCommand::RebootVm { vm_id })
        }
        LegacyVmMutation::Pause { vm_id } => {
            let vm_id = VmId::new(vm_id)?;
            (vm_id.clone(), MutationCommand::PauseVm { vm_id })
        }
        LegacyVmMutation::Resume { vm_id } => {
            let vm_id = VmId::new(vm_id)?;
            (vm_id.clone(), MutationCommand::ResumeVm { vm_id })
        }
        LegacyVmMutation::InjectNmi { vm_id } => {
            if !chv_common::is_safe_id(&vm_id) {
                return invalid(
                    "vm_id",
                    &format!(
                        "'{vm_id}' is not a safe vm id (letters, digits, '.', '_', '-'; no '..')"
                    ),
                );
            }
            let vm_id = VmId::new(vm_id)?;
            (vm_id.clone(), MutationCommand::InjectNmiVm { vm_id })
        }
        LegacyVmMutation::Delete { vm_id, force } => {
            reject_force(force, "delete")?;
            let vm_id = VmId::new(vm_id)?;
            (vm_id.clone(), MutationCommand::DeleteVm { vm_id })
        }
        LegacyVmMutation::AttachVolume {
            vm_id,
            volume_id,
            spec_json,
            attachment_id,
            online,
        } => {
            let attachment =
                convert_attach_spec_with_intent(&volume_id, &spec_json, &attachment_id, online)?;
            let vm_id = VmId::new(vm_id)?;
            (
                vm_id.clone(),
                MutationCommand::AttachVolume {
                    vm_id,
                    attachment,
                    online,
                },
            )
        }
        LegacyVmMutation::DetachVolume { vm_id, volume_id } => {
            let vm_id = VmId::new(vm_id)?;
            (
                vm_id.clone(),
                MutationCommand::DetachVolume {
                    vm_id,
                    attachment_id: cellhv_nodecache_migration::legacy_storage_attachment_id(
                        &volume_id,
                    ),
                    storage_ref: volume_id,
                },
            )
        }
        LegacyVmMutation::AttachNetwork {
            vm_id,
            attachment,
            online,
        } => {
            attachment.validate()?;
            let vm_id = VmId::new(vm_id)?;
            (
                vm_id.clone(),
                MutationCommand::AttachNetwork {
                    vm_id,
                    attachment,
                    online,
                },
            )
        }
        LegacyVmMutation::DetachNetwork {
            vm_id,
            attachment_id,
        } => {
            cellhv_core_types::require_safe_network_attachment_id(
                &attachment_id,
                "network.attachment_id",
            )?;
            let vm_id = VmId::new(vm_id)?;
            (
                vm_id.clone(),
                MutationCommand::DetachNetwork {
                    vm_id,
                    attachment_id,
                },
            )
        }
        LegacyVmMutation::ReplaceNetworkAttachment {
            vm_id,
            attachment_id,
            attachment,
        } => {
            require_non_empty("attachment_id", &attachment_id)?;
            attachment.validate()?;
            if attachment.attachment_id != attachment_id {
                return invalid(
                    "attachment_id",
                    "must equal attachment.attachment_id for replacement",
                );
            }
            let vm_id = VmId::new(vm_id)?;
            (
                vm_id.clone(),
                MutationCommand::ReplaceNetworkAttachment {
                    vm_id,
                    attachment_id,
                    attachment,
                },
            )
        }
        LegacyVmMutation::AttachIsoMedia { vm_id, attachment } => {
            attachment.validate()?;
            let vm_id = VmId::new(vm_id)?;
            (
                vm_id.clone(),
                MutationCommand::AttachIsoMedia { vm_id, attachment },
            )
        }
        LegacyVmMutation::DetachIsoMedia {
            vm_id,
            attachment_id,
        } => {
            cellhv_core_types::require_safe_network_attachment_id(
                &attachment_id,
                "media.attachment_id",
            )?;
            let vm_id = VmId::new(vm_id)?;
            (
                vm_id.clone(),
                MutationCommand::DetachIsoMedia {
                    vm_id,
                    attachment_id,
                },
            )
        }
        LegacyVmMutation::UpdateBootOrder {
            vm_id,
            ordered_attachment_ids,
        } => {
            let mut seen = std::collections::HashSet::new();
            for id in &ordered_attachment_ids {
                cellhv_core_types::require_safe_id(id, "boot_order.attachment_id")?;
                if !seen.insert(id.as_str()) {
                    return invalid("boot_order", &format!("duplicate attachment id '{id}'"));
                }
            }
            let vm_id = VmId::new(vm_id)?;
            (
                vm_id.clone(),
                MutationCommand::UpdateBootOrder {
                    vm_id,
                    ordered_attachment_ids,
                },
            )
        }
        LegacyVmMutation::Snapshot {
            vm_id,
            snapshot_name,
        } => {
            require_non_empty("snapshot_name", &snapshot_name)?;
            validate_restore_snapshot_path(&snapshot_name)?;
            let vm_id = VmId::new(vm_id)?;
            (
                vm_id.clone(),
                MutationCommand::SnapshotVm {
                    vm_id,
                    snapshot_name,
                },
            )
        }
        LegacyVmMutation::RestoreSnapshot {
            vm_id,
            snapshot_path,
            expected_generation,
            restore_options,
        } => {
            if !chv_common::is_safe_id(&vm_id) {
                return invalid(
                    "vm_id",
                    &format!(
                        "'{vm_id}' is not a safe vm id (letters, digits, '.', '_', '-'; no '..')"
                    ),
                );
            }
            let vm_id = VmId::new(vm_id)?;
            validate_restore_snapshot_path(&snapshot_path)?;
            if expected_generation == 0 {
                return invalid("expected_generation", "must be greater than zero");
            }
            if i64::try_from(expected_generation).is_err() {
                return invalid(
                    "expected_generation",
                    &format!("must fit the signed journal column (1..={})", i64::MAX),
                );
            }
            let expected_generation = ResourceVersion::new(expected_generation)?;
            if let Err(error) = restore_options.validate() {
                return invalid(error.field, &error.reason);
            }
            (
                vm_id.clone(),
                MutationCommand::RestoreSnapshot {
                    vm_id,
                    snapshot_path,
                    expected_generation,
                    restore_options,
                },
            )
        }
    };

    build_vm_intent(
        meta,
        node_id,
        vm_id,
        command,
        expected_core_version,
        desired_generation,
    )
}

fn build_vm_intent(
    meta: &LegacyRequestMeta,
    node_id: &str,
    vm_id: VmId,
    command: MutationCommand,
    expected_core_version: ResourceVersion,
    desired_generation: u64,
) -> Result<LegacyMutationIntent, ChvError> {
    let submission = SubmitMutation {
        operation_id: legacy_operation_id(node_id, &vm_id, &meta.operation_id)?,
        idempotency_scope: format!(
            "{SCOPE_PREFIX}/node/{}:{node_id}/vm/{}:{vm_id}",
            node_id.len(),
            vm_id.as_str().len()
        ),
        idempotency_key: IdempotencyKey::new(format!(
            "operation/{}:{}/generation/{}:{}",
            meta.operation_id.len(),
            meta.operation_id,
            meta.desired_state_version.len(),
            meta.desired_state_version
        ))?,
        expected_vm_version: Some(expected_core_version),
        metadata: OperationRequestMetadata {
            requested_by: meta.requested_by.clone(),
            external_operation_id: meta.operation_id.clone(),
            request_unix_ms: meta.request_unix_ms,
            legacy_generation: Some(desired_generation),
        },
        command,
    };
    Ok(LegacyMutationIntent {
        external_operation_id: meta.operation_id.clone(),
        requested_by: meta.requested_by.clone(),
        request_unix_ms: meta.request_unix_ms,
        version: LegacyVersionContext {
            desired_generation,
            expected_core_version: Some(expected_core_version),
        },
        submission,
    })
}

/// Parse and validate the additive proto migration tuning (#1247).
///
/// Absent optional fields select the CHV-owned v53 defaults; explicit zero,
/// out-of-range values, or an unknown enum value fail closed with a typed
/// `InvalidArgument`.
pub fn migration_send_options_from_proto(
    config: Option<&proto::MigrationConfig>,
) -> Result<chv_common::migration_tuning::MigrationSendOptions, ChvError> {
    use chv_common::migration_tuning::{MigrationSendOptions, MigrationTimeoutStrategy};
    let Some(config) = config else {
        return Ok(MigrationSendOptions::default());
    };
    let timeout_strategy = match config.timeout_strategy {
        None => None,
        Some(value) if value == proto::MigrationTimeoutStrategy::Unspecified as i32 => None,
        Some(value) if value == proto::MigrationTimeoutStrategy::Cancel as i32 => {
            Some(MigrationTimeoutStrategy::Cancel)
        }
        Some(value) if value == proto::MigrationTimeoutStrategy::Ignore as i32 => {
            Some(MigrationTimeoutStrategy::Ignore)
        }
        Some(other) => {
            return Err(ChvError::InvalidArgument {
                field: "config.timeout_strategy".to_owned(),
                reason: format!(
                    "unknown migration timeout_strategy {other}: expected CANCEL or IGNORE"
                ),
            });
        }
    };
    MigrationSendOptions::resolve_optional(
        config.downtime_ms,
        config.timeout_s,
        timeout_strategy,
        config.connections,
    )
    .map_err(|error| ChvError::InvalidArgument {
        field: format!("config.{}", error.field),
        reason: error.reason,
    })
}

/// Translate a Core-managed `MigrateVmRequest` into a journalable Core
/// `MigrateVm` submission.
///
/// Pure and side-effect-free: no receiver socket, Core journal row, or
/// migration record is created. `destination_receiver_url` is only meaningful
/// for the destination role; it is the validated endpoint returned by
/// [`crate::migration::prepare_destination_receiver`]. A destination request
/// that carries a caller-supplied `MigrationConfig.receiver_url` is refused.
pub fn adapt_core_migrate_vm_request(
    request: &proto::MigrateVmRequest,
    destination_receiver_url: Option<&str>,
) -> Result<LegacyMutationIntent, ChvError> {
    let meta = proto_request_meta(request.meta.as_ref())?;
    let config = request.config.as_ref();
    let input = CoreMigrateVmInput {
        migration_id: request.migration_id.clone(),
        vm_id: request.vm_id.clone(),
        source_node_id: request.source_node_id.clone(),
        destination_node_id: request.destination_node_id.clone(),
        role: request.role,
        mode: config.map(|config| config.mode),
        pause_first: config.is_some_and(|config| config.pause_first),
        volume_authorization_count: config
            .map(|config| config.volume_authorizations.len())
            .unwrap_or(0),
        receiver_url: config
            .map(|config| config.receiver_url.clone())
            .unwrap_or_default(),
        downtime_ms: config.and_then(|config| config.downtime_ms),
        timeout_s: config.and_then(|config| config.timeout_s),
        timeout_strategy: config.and_then(|config| config.timeout_strategy),
        connections: config.and_then(|config| config.connections),
        stream_security: config.map(|config| config.stream_security).unwrap_or(0),
        migration_tls_ca_sha256: config
            .map(|config| config.migration_tls_ca_sha256.clone())
            .unwrap_or_default(),
        destination_receiver_url: destination_receiver_url.map(str::to_owned),
        expected_placement_generation: request.expected_placement_generation,
        handoff_epoch: request.handoff_epoch,
        expected_vm_version: request.expected_vm_version,
        destination_vm_definition_json: request.destination_vm_definition_json.clone(),
    };
    adapt_core_migrate_vm(&meta, &request.node_id, input)
}

/// Translate Core-managed migration fields into a Core `MigrateVm` submission.
///
/// Validates the role, source/destination/peer identities, shared-storage
/// mode, pause-first refusal, receiver endpoint policy, positive authority and
/// VM fences, deterministic operation id, and idempotency envelope before
/// returning. The resulting operation id is the deterministic non-legacy
/// `migration:{migration_id}:{source|destination}` binding.
pub fn adapt_core_migrate_vm(
    meta: &LegacyRequestMeta,
    node_id: &str,
    input: CoreMigrateVmInput,
) -> Result<LegacyMutationIntent, ChvError> {
    require_non_empty("node_id", node_id)?;
    require_non_empty("target_node_id", &meta.target_node_id)?;
    if meta.target_node_id != node_id {
        return invalid("target_node_id", "must match request node_id");
    }
    require_non_empty("operation_id", &meta.operation_id)?;

    let mode = match input.mode {
        Some(value) if value == proto::MigrationMode::SharedStorageMemory as i32 => {
            MigrationMode::SharedStorageMemory
        }
        Some(value) if value == proto::MigrationMode::Unspecified as i32 => {
            return invalid(
                "config.mode",
                "shared_storage_memory is required; absent migration mode cannot use the legacy pause-first fallback",
            );
        }
        Some(value) if value == proto::MigrationMode::LocalPrecopy as i32 => {
            return invalid(
                "config.mode",
                "local_precopy is legacy-only and unsupported for Core-managed migration",
            );
        }
        Some(value) => {
            return invalid(
                "config.mode",
                &format!("unknown migration mode {value}: expected shared_storage_memory"),
            );
        }
        None => {
            return invalid(
                "config.mode",
                "shared_storage_memory is required; absent migration mode cannot use the legacy pause-first fallback",
            );
        }
    };
    match mode {
        MigrationMode::SharedStorageMemory => {}
    }

    if input.pause_first {
        return Err(ChvError::Precondition {
            code: "MIGRATION_PAUSE_FIRST_UNSUPPORTED".to_owned(),
            reason: "pause_first=true is not supported with mode=shared_storage_memory; the shared-storage migration path transfers memory only".to_owned(),
        });
    }
    if input.volume_authorization_count != 0 {
        return invalid(
            "config.volume_authorizations",
            "shared_storage_memory must not carry per-volume migration authorizations",
        );
    }

    let role = proto_migration_role(input.role, "role")?;
    require_strict_safe_id("node_id", node_id)?;
    require_strict_safe_id("source_node_id", &input.source_node_id)?;
    require_strict_safe_id("destination_node_id", &input.destination_node_id)?;
    if input.source_node_id == input.destination_node_id {
        return invalid("destination_node_id", "must differ from source_node_id");
    }
    let peer_node_id_text = match role {
        MigrationRole::Source => {
            if node_id != input.source_node_id {
                return invalid("node_id", "source role request must target source_node_id");
            }
            input.destination_node_id.as_str()
        }
        MigrationRole::Destination => {
            if node_id != input.destination_node_id {
                return invalid(
                    "node_id",
                    "destination role request must target destination_node_id",
                );
            }
            input.source_node_id.as_str()
        }
    };
    let peer_node_id = HostId::new(peer_node_id_text)?;

    require_strict_safe_id("migration_id", &input.migration_id)?;
    require_strict_safe_id("vm_id", &input.vm_id)?;
    let migration_id = MigrationId::new(input.migration_id)?;
    let vm_id = VmId::new(input.vm_id)?;

    let expected_placement_generation = positive_migration_fence(
        "expected_placement_generation",
        input.expected_placement_generation,
    )?;
    let handoff_epoch = positive_migration_fence("handoff_epoch", input.handoff_epoch)?;
    let expected_vm_version =
        positive_migration_fence("expected_vm_version", input.expected_vm_version)?;

    let receiver_url = match role {
        MigrationRole::Source => {
            if input.destination_receiver_url.is_some() {
                return invalid(
                    "destination_receiver_url",
                    "must not be supplied for the source role; use config.receiver_url",
                );
            }
            let receiver_url = input.receiver_url;
            validate_migration_receiver_url(&receiver_url)?;
            receiver_url
        }
        MigrationRole::Destination => {
            if !input.receiver_url.is_empty() {
                return invalid(
                    "config.receiver_url",
                    "destination role must not accept a caller-supplied receiver_url; the destination binds its configured advertise_address",
                );
            }
            let receiver_url =
                input
                    .destination_receiver_url
                    .ok_or_else(|| ChvError::InvalidArgument {
                        field: "destination_receiver_url".to_owned(),
                        reason: "destination role requires the locally bound receiver_url"
                            .to_owned(),
                    })?;
            validate_migration_receiver_url(&receiver_url)?;
            receiver_url
        }
    };

    // ADR-056: validate transport security against the resolved endpoint
    // before any journal submission or side effect. `tcp:` requires TLS and
    // the expected CA fingerprint; `unix:` must carry no TLS fields.
    let _expected_migration_tls_ca_sha256 =
        crate::migration_tls_material::validate_migration_tls_config(
            &receiver_url,
            input.stream_security,
            &input.migration_tls_ca_sha256,
        )
        .map_err(|error| chv_errors::ChvError::Precondition {
            code: error.code().to_string(),
            reason: error.reason().to_string(),
        })?;

    let resolved_options = chv_common::migration_tuning::MigrationSendOptions::resolve_optional(
        input.downtime_ms,
        input.timeout_s,
        input
            .timeout_strategy
            .map(|value| match value {
                x if x == proto::MigrationTimeoutStrategy::Unspecified as i32 => Ok(None),
                x if x == proto::MigrationTimeoutStrategy::Cancel as i32 => Ok(Some(
                    chv_common::migration_tuning::MigrationTimeoutStrategy::Cancel,
                )),
                x if x == proto::MigrationTimeoutStrategy::Ignore as i32 => Ok(Some(
                    chv_common::migration_tuning::MigrationTimeoutStrategy::Ignore,
                )),
                other => Err(ChvError::InvalidArgument {
                    field: "config.timeout_strategy".to_owned(),
                    reason: format!(
                        "unknown migration timeout_strategy {other}: expected CANCEL or IGNORE"
                    ),
                }),
            })
            .transpose()?
            .flatten(),
        input.connections,
    )
    .map_err(|error| ChvError::InvalidArgument {
        field: format!("config.{}", error.field),
        reason: error.reason,
    })?;
    resolved_options
        .validate_for_destination_url(&receiver_url)
        .map_err(|error| ChvError::InvalidArgument {
            field: format!("config.{}", error.field),
            reason: error.reason,
        })?;
    let (downtime_ms, timeout_s, timeout_strategy, connections) =
        if resolved_options == chv_common::migration_tuning::MigrationSendOptions::default() {
            (None, None, None, None)
        } else {
            (
                Some(resolved_options.downtime_ms),
                Some(resolved_options.timeout_s),
                Some(resolved_options.timeout_strategy),
                Some(resolved_options.connections),
            )
        };

    let destination_vm_definition = if input.destination_vm_definition_json.is_empty() {
        None
    } else {
        if role != MigrationRole::Destination {
            return invalid(
                "destination_vm_definition_json",
                "is valid only for Core role=destination shared-storage memory migration",
            );
        }
        let definition: VmDefinition =
            serde_json::from_slice(&input.destination_vm_definition_json).map_err(|error| {
                ChvError::InvalidArgument {
                    field: "destination_vm_definition_json".to_owned(),
                    reason: format!("must be canonical VmDefinition JSON: {error}"),
                }
            })?;
        if definition.id != vm_id {
            return invalid(
                "destination_vm_definition_json",
                "definition vm id must match request vm_id",
            );
        }
        definition.validate()?;
        cellhv_core_types::validate_migration_definition(
            &definition,
            chv_hypervisor_api::resources::DEFAULT_BACKEND_CLASS,
        )?;
        Some(definition)
    };

    let operation_id = migration_operation_id(&migration_id, role)?;
    if operation_id
        .as_str()
        .starts_with(LEGACY_OPERATION_ID_PREFIX)
    {
        return Err(ChvError::InvalidArgument {
            field: "migration_id".to_owned(),
            reason: "migration operation id must not carry the legacy prefix".to_owned(),
        });
    }

    let (generation_text, legacy_generation) =
        migration_idempotency_generation(meta, input.expected_placement_generation)?;
    let metadata = OperationRequestMetadata {
        requested_by: meta.requested_by.clone(),
        external_operation_id: meta.operation_id.clone(),
        request_unix_ms: meta.request_unix_ms,
        legacy_generation,
    };
    metadata
        .validate()
        .map_err(|reason| ChvError::InvalidArgument {
            field: "meta".to_owned(),
            reason,
        })?;

    let role_text = role.as_str();
    let idempotency_scope = format!(
        "{SCOPE_PREFIX}/node/{}:{node_id}/vm/{}:{vm_id}/migration-role/{}:{role_text}",
        node_id.len(),
        vm_id.as_str().len(),
        role_text.len(),
    );
    let idempotency_key = IdempotencyKey::new(format!(
        "operation/{}:{}/generation/{}:{}",
        meta.operation_id.len(),
        meta.operation_id,
        generation_text.len(),
        generation_text
    ))?;

    let command = MutationCommand::MigrateVm {
        migration_id,
        vm_id,
        role,
        peer_node_id,
        mode: MigrationMode::SharedStorageMemory,
        expected_placement_generation,
        handoff_epoch,
        receiver_url,
        destination_vm_definition,
        downtime_ms,
        timeout_s,
        timeout_strategy,
        connections,
        stream_security: input.stream_security,
        migration_tls_ca_sha256: input.migration_tls_ca_sha256,
    };
    let submission = SubmitMutation {
        operation_id,
        idempotency_scope,
        idempotency_key,
        expected_vm_version: Some(expected_vm_version),
        metadata: metadata.clone(),
        command,
    };
    Ok(LegacyMutationIntent {
        external_operation_id: metadata.external_operation_id,
        requested_by: metadata.requested_by,
        request_unix_ms: metadata.request_unix_ms,
        version: LegacyVersionContext {
            desired_generation: parse_generation(&generation_text)?,
            expected_core_version: Some(expected_vm_version),
        },
        submission,
    })
}

/// Translate a Core-managed `CancelMigrationRequest` into a journalable Core
/// `CancelMigration` submission.
///
/// Pure and side-effect-free. The cancel operation id is the deterministic
/// `migration:{migration_id}:cancel:{target_role}` binding; the command's
/// `target_operation_id` is the deterministic migrate role id
/// `migration:{migration_id}:{target_role}`. A non-empty
/// `CancelMigrationRequest.operation_id` is preserved as the original migrate
/// operation correlation in the idempotency key and request metadata.
pub fn adapt_core_cancel_migration_request(
    request: &proto::CancelMigrationRequest,
) -> Result<LegacyMutationIntent, ChvError> {
    let meta = proto_request_meta(request.meta.as_ref())?;
    let input = CoreCancelMigrationInput {
        migration_id: request.migration_id.clone(),
        vm_id: request.vm_id.clone(),
        target_role: request.target_role,
        original_operation_id: request.operation_id.clone(),
        expected_placement_generation: request.expected_placement_generation,
        handoff_epoch: request.handoff_epoch,
        expected_vm_version: request.expected_vm_version,
    };
    adapt_core_cancel_migration(&meta, &request.node_id, input)
}

/// Translate Core-managed cancellation fields into a Core `CancelMigration`
/// submission, validating every identity and fence before returning.
pub fn adapt_core_cancel_migration(
    meta: &LegacyRequestMeta,
    node_id: &str,
    input: CoreCancelMigrationInput,
) -> Result<LegacyMutationIntent, ChvError> {
    require_non_empty("node_id", node_id)?;
    require_non_empty("target_node_id", &meta.target_node_id)?;
    if meta.target_node_id != node_id {
        return invalid("target_node_id", "must match request node_id");
    }
    require_strict_safe_id("node_id", node_id)?;
    require_non_empty("operation_id", &meta.operation_id)?;

    if !input.original_operation_id.is_empty() && input.original_operation_id.trim().is_empty() {
        return invalid("operation_id", "must not be whitespace-only");
    }
    let target_role = proto_migration_role(input.target_role, "target_role")?;

    require_strict_safe_id("migration_id", &input.migration_id)?;
    require_strict_safe_id("vm_id", &input.vm_id)?;
    let migration_id = MigrationId::new(input.migration_id)?;
    let vm_id = VmId::new(input.vm_id)?;

    let expected_placement_generation = positive_migration_fence(
        "expected_placement_generation",
        input.expected_placement_generation,
    )?;
    let handoff_epoch = positive_migration_fence("handoff_epoch", input.handoff_epoch)?;
    let expected_vm_version =
        positive_migration_fence("expected_vm_version", input.expected_vm_version)?;

    let target_operation_id = migration_operation_id(&migration_id, target_role)?;
    let operation_id = migration_cancel_operation_id(&migration_id, target_role)?;

    let (generation_text, legacy_generation) = cancel_migration_idempotency_generation(meta)?;
    let correlation = if input.original_operation_id.is_empty() {
        meta.operation_id.as_str()
    } else {
        input.original_operation_id.as_str()
    };
    let metadata = OperationRequestMetadata {
        requested_by: meta.requested_by.clone(),
        external_operation_id: correlation.to_owned(),
        request_unix_ms: meta.request_unix_ms,
        legacy_generation,
    };
    metadata
        .validate()
        .map_err(|reason| ChvError::InvalidArgument {
            field: "meta".to_owned(),
            reason,
        })?;

    let role_text = target_role.as_str();
    let idempotency_scope = format!(
        "{SCOPE_PREFIX}/node/{}:{node_id}/vm/{}:{vm_id}/migration-role/{}:{role_text}/cancel",
        node_id.len(),
        vm_id.as_str().len(),
        role_text.len(),
    );
    let idempotency_key = IdempotencyKey::new(format!(
        "operation/{}:{}/generation/{}:{}",
        correlation.len(),
        correlation,
        generation_text.len(),
        generation_text
    ))?;

    let command = MutationCommand::CancelMigration {
        migration_id,
        vm_id,
        target_role,
        target_operation_id,
        expected_placement_generation,
        handoff_epoch,
    };
    let submission = SubmitMutation {
        operation_id,
        idempotency_scope,
        idempotency_key,
        expected_vm_version: Some(expected_vm_version),
        metadata: metadata.clone(),
        command,
    };
    Ok(LegacyMutationIntent {
        external_operation_id: metadata.external_operation_id,
        requested_by: metadata.requested_by,
        request_unix_ms: metadata.request_unix_ms,
        version: LegacyVersionContext {
            desired_generation: parse_generation(&generation_text)?,
            expected_core_version: Some(expected_vm_version),
        },
        submission,
    })
}

fn proto_request_meta(meta: Option<&proto::RequestMeta>) -> Result<LegacyRequestMeta, ChvError> {
    let meta = meta.ok_or_else(|| ChvError::InvalidArgument {
        field: "meta".to_owned(),
        reason: "request metadata is required".to_owned(),
    })?;
    Ok(LegacyRequestMeta {
        operation_id: meta.operation_id.clone(),
        requested_by: meta.requested_by.clone(),
        target_node_id: meta.target_node_id.clone(),
        desired_state_version: meta.desired_state_version.clone(),
        request_unix_ms: meta.request_unix_ms,
    })
}

/// Parse a wire `MigrationRole` for the Core-managed migration lane without
/// falling back to legacy role derivation.
pub fn proto_migration_role_for_core(raw: i32, field: &str) -> Result<MigrationRole, ChvError> {
    proto_migration_role(raw, field)
}

fn proto_migration_role(raw: i32, field: &str) -> Result<MigrationRole, ChvError> {
    if raw == proto::MigrationRole::Source as i32 {
        return Ok(MigrationRole::Source);
    }
    if raw == proto::MigrationRole::Destination as i32 {
        return Ok(MigrationRole::Destination);
    }
    if raw == proto::MigrationRole::Unspecified as i32 {
        return invalid(
            field,
            "migration role is required; UNSPECIFIED must not fall back to legacy role derivation",
        );
    }
    invalid(field, &format!("unknown migration role {raw}"))
}

fn positive_migration_fence(field: &str, value: u64) -> Result<ResourceVersion, ChvError> {
    if value == 0 || i64::try_from(value).is_err() {
        return invalid(
            field,
            "must be greater than zero and fit the signed journal column",
        );
    }
    ResourceVersion::new(value)
}

fn require_strict_safe_id(field: &str, value: &str) -> Result<(), ChvError> {
    chv_common::validate_safe_id(value).map_err(|reason| ChvError::InvalidArgument {
        field: field.to_owned(),
        reason: format!(
            "must be a safe ASCII identifier (letters, digits, '.', '_', '-'; max 128 characters; no '.', '..', or ':'): {reason}"
        ),
    })
}

fn migration_idempotency_generation(
    meta: &LegacyRequestMeta,
    expected_placement_generation: u64,
) -> Result<(String, Option<u64>), ChvError> {
    if meta.desired_state_version.is_empty() {
        return Ok((expected_placement_generation.to_string(), None));
    }
    let generation = parse_generation(&meta.desired_state_version)?;
    Ok((meta.desired_state_version.clone(), Some(generation)))
}

/// Core cancel lifecycle metadata must carry the migration operation's global
/// generation; it never falls back to the placement generation, and a
/// missing/non-positive value fails closed before journaling.
fn cancel_migration_idempotency_generation(
    meta: &LegacyRequestMeta,
) -> Result<(String, Option<u64>), ChvError> {
    if meta.desired_state_version.is_empty() {
        return Err(ChvError::InvalidArgument {
            field: "desired_state_version".to_owned(),
            reason: "Core cancel requires the migration operation's positive global generation"
                .to_owned(),
        });
    }
    let generation = parse_generation(&meta.desired_state_version)?;
    Ok((meta.desired_state_version.clone(), Some(generation)))
}

/// Translate a legacy `ApplyVmDesiredState` update (generation >= 2) into a
/// Core `UpdateVm` (compute and/or operator metadata).
///
/// The target definition is built from the **current** Core definition with
/// only `compute` replaced from the legacy spec. Every other modeled field
/// (identity, name, boot, attachment topology, cloud-init, tuning, vsock,
/// requested power state) must agree with the current definition; a
/// disagreement is refused rather than silently ignored or allowed to mutate
/// an immutable field. The target version is `expected_core_version + 1`,
/// which keeps an idempotent replay of the same task byte-identical even
/// after the first acceptance advanced the live VM row.
pub fn adapt_legacy_vm_update(
    meta: &LegacyRequestMeta,
    node_id: &str,
    vm_id: &str,
    spec: VmSpec,
    current: &VmDefinition,
    expected_core_version: ResourceVersion,
) -> Result<LegacyMutationIntent, ChvError> {
    require_non_empty("node_id", node_id)?;
    require_non_empty("target_node_id", &meta.target_node_id)?;
    if meta.target_node_id != node_id {
        return invalid("target_node_id", "must match request node_id");
    }
    require_non_empty("operation_id", &meta.operation_id)?;
    let desired_generation = parse_generation(&meta.desired_state_version)?;
    let vm_id = VmId::new(vm_id)?;
    if current.id != vm_id {
        return invalid("vm_id", "must match the current Core VM id");
    }
    let display_name_present = spec.display_name.is_some();
    let description_present = spec.description.is_some();
    let labels_present = spec.labels.is_some();
    let profile_present = spec.profile.is_some();
    let topology_present = spec.topology.is_some();
    let core_scheduling_present = spec.core_scheduling.is_some();
    let supplied_max_vcpus = spec.max_vcpus;
    let supplied_max_memory_bytes = spec.max_memory_bytes;
    let supplied_memory_hotplug_method = spec.memory_hotplug_method;
    let converted = convert_create_spec(vm_id.as_str(), spec)?;
    let next_max_vcpus = supplied_max_vcpus.or(current.compute.max_vcpus);
    let next_max_memory_bytes = supplied_max_memory_bytes.or(current.compute.max_memory_bytes);
    let next_memory_hotplug_method =
        if supplied_max_memory_bytes.is_some() || supplied_memory_hotplug_method.is_some() {
            converted.compute.memory_hotplug_method
        } else {
            current.compute.memory_hotplug_method
        };
    if next_max_vcpus != current.compute.max_vcpus {
        return invalid(
            "compute.max_vcpus",
            "UpdateVm cannot change the immutable vCPU reservation ceiling; recreate the VM to change it",
        );
    }
    if next_max_memory_bytes != current.compute.max_memory_bytes {
        return invalid(
            "compute.max_memory_bytes",
            "UpdateVm cannot change the immutable memory reservation ceiling; recreate the VM to change it",
        );
    }
    if next_memory_hotplug_method != current.compute.memory_hotplug_method {
        return invalid(
            "compute.memory_hotplug_method",
            "UpdateVm cannot change the immutable memory hotplug method; recreate the VM to change it",
        );
    }
    reject_immutable_update_changes(current, &converted, display_name_present)?;
    let mut definition = current.clone();
    let (topology, core_scheduling) = if profile_present {
        // A named profile resolves both knobs together; `standard` resolves
        // to explicit absence and thus clears any prior placement.
        (
            converted.compute.topology,
            converted.compute.core_scheduling,
        )
    } else {
        (
            if topology_present {
                converted.compute.topology
            } else {
                current.compute.topology
            },
            if core_scheduling_present {
                converted.compute.core_scheduling
            } else {
                current.compute.core_scheduling
            },
        )
    };
    definition.compute = ComputeSpec::new_with_reservation(
        converted.compute.vcpus,
        converted.compute.memory_bytes,
        topology,
        core_scheduling,
        next_max_vcpus,
        next_max_memory_bytes,
        next_memory_hotplug_method,
    )?;
    // #1250: permit the one-time identity assignment (`None -> Some`);
    // reject_immutable_update_changes has already refused removal/drift.
    if current.platform.is_none() {
        definition.platform = converted.platform.clone();
    }
    // #1254: only the balloon target size may change after create; device
    // presence/features were already checked immutable by
    // `reject_immutable_update_changes`.
    definition.balloon = converted.balloon;
    // #1256 slice 2: the coherent hugepage policy pair is mutable on a
    // non-live VM; every other tuning field was already rejected above.
    if converted.hypervisor_tuning != current.hypervisor_tuning {
        if !matches!(
            current.observed_power_state,
            ObservedPowerState::Created | ObservedPowerState::Stopped | ObservedPowerState::Failed
        ) {
            return Err(ChvError::Precondition {
                code: "HUGE_PAGE_UPDATE_REQUIRES_STOPPED".to_owned(),
                reason: format!(
                    "hugepage policy update requires a non-live VM (observed state {:?})",
                    current.observed_power_state
                ),
            });
        }
        definition.hypervisor_tuning = converted.hypervisor_tuning.clone();
    }
    // Metadata is tri-state on the legacy wire: omitted fields preserve the
    // stored value, an explicit description `null` clears it, and an explicit
    // labels map (including `{}`) replaces the stored map. Compute and metadata
    // travel together through the existing UpdateVm command; Core acceptance
    // derives whether execution is metadata-only.
    if display_name_present {
        definition.display_name = converted.display_name;
    }
    if description_present {
        definition.description = converted.description;
    }
    if labels_present {
        definition.labels = converted.labels;
    }
    definition.resource_version = expected_core_version.next()?;
    definition.validate()?;
    build_vm_intent(
        meta,
        node_id,
        vm_id,
        MutationCommand::UpdateVm { definition },
        expected_core_version,
        desired_generation,
    )
}

/// Translate a legacy direct `ResizeVm` RPC into the same Core `UpdateVm`
/// contract. Absent fields keep the current compute value.
#[allow(clippy::too_many_arguments)] // mirrors the resize carrier fields
pub fn adapt_legacy_vm_resize(
    meta: &LegacyRequestMeta,
    node_id: &str,
    vm_id: &str,
    desired_vcpus: Option<u32>,
    desired_memory_bytes: Option<u64>,
    desired_balloon_bytes: Option<u64>,
    current: &VmDefinition,
    expected_core_version: ResourceVersion,
) -> Result<LegacyMutationIntent, ChvError> {
    require_non_empty("node_id", node_id)?;
    require_non_empty("target_node_id", &meta.target_node_id)?;
    if meta.target_node_id != node_id {
        return invalid("target_node_id", "must match request node_id");
    }
    require_non_empty("operation_id", &meta.operation_id)?;
    let desired_generation = parse_generation(&meta.desired_state_version)?;
    let vm_id = VmId::new(vm_id)?;
    if current.id != vm_id {
        return invalid("vm_id", "must match the current Core VM id");
    }
    if desired_balloon_bytes.is_some()
        && (desired_vcpus.is_some() || desired_memory_bytes.is_some())
    {
        return invalid(
            "balloon",
            "balloon target resize cannot be combined with vCPU/memory resize",
        );
    }
    let compute = ComputeSpec::new_with_reservation(
        desired_vcpus.unwrap_or(current.compute.vcpus),
        desired_memory_bytes.unwrap_or(current.compute.memory_bytes),
        current.compute.topology,
        current.compute.core_scheduling,
        current.compute.max_vcpus,
        current.compute.max_memory_bytes,
        current.compute.memory_hotplug_method,
    )?;
    let mut definition = current.clone();
    definition.compute = compute;
    if let Some(target) = desired_balloon_bytes {
        let mut balloon = current.balloon.ok_or_else(|| ChvError::InvalidArgument {
            field: "balloon".to_owned(),
            reason: "vm has no virtio-balloon device configured".to_owned(),
        })?;
        balloon.size_bytes = target;
        balloon
            .validate_for_memory(definition.compute.memory_bytes)
            .map_err(|reason| ChvError::InvalidArgument {
                field: "balloon".to_owned(),
                reason,
            })?;
        definition.balloon = Some(balloon);
    }
    definition.resource_version = expected_core_version.next()?;
    definition.validate()?;
    build_vm_intent(
        meta,
        node_id,
        vm_id,
        MutationCommand::UpdateVm { definition },
        expected_core_version,
        desired_generation,
    )
}

fn reject_immutable_update_changes(
    current: &VmDefinition,
    converted: &VmDefinition,
    display_name_present: bool,
) -> Result<(), ChvError> {
    let reject = |field: &str| {
        invalid::<()>(
            field,
            "UpdateVm may only change compute or metadata; this field is immutable and must use its own operation",
        )
    };
    if converted.id != current.id {
        return reject("id").map(|_| ());
    }
    // The legacy spec's `name` field has historically carried the CP's
    // operator display name. A B2 spec that carries the additive
    // `display_name` field renames through metadata while the Core identity
    // `name` stays immutable; specs without `display_name` retain the
    // pre-B2 refusal.
    if converted.name != current.name && !display_name_present {
        return reject("name").map(|_| ());
    }
    if converted.boot != current.boot {
        return reject("boot").map(|_| ());
    }
    if converted.storage != current.storage {
        return reject("storage").map(|_| ());
    }
    if converted.networks != current.networks {
        return reject("networks").map(|_| ());
    }
    if converted.requested_power_state != current.requested_power_state {
        return reject("requested_power_state").map(|_| ());
    }
    if converted.cloud_init_userdata != current.cloud_init_userdata {
        return reject("cloud_init_userdata").map(|_| ());
    }
    if converted.hypervisor_tuning != current.hypervisor_tuning {
        let pair = |tuning: Option<&cellhv_core_types::HypervisorTuning>| {
            tuning.map(|tuning| (tuning.memory_hugepages, tuning.memory_hugepage_size_bytes))
        };
        let normalize = |tuning: Option<&cellhv_core_types::HypervisorTuning>| {
            let mut normalized = tuning.cloned().unwrap_or_default();
            normalized.memory_hugepages = None;
            normalized.memory_hugepage_size_bytes = None;
            normalized
        };
        if pair(converted.hypervisor_tuning.as_ref()) != pair(current.hypervisor_tuning.as_ref())
            && normalize(converted.hypervisor_tuning.as_ref())
                == normalize(current.hypervisor_tuning.as_ref())
        {
            // Coherent hugepage policy pair change; Core acceptance enforces
            // the non-live/in-flight contract.
        } else {
            return reject("hypervisor_tuning").map(|_| ());
        }
    }
    if converted.vsock != current.vsock {
        return reject("vsock").map(|_| ());
    }
    match (&current.balloon, &converted.balloon) {
        (None, None) => {}
        (Some(current_balloon), Some(next_balloon))
            if current_balloon.enabled == next_balloon.enabled
                && current_balloon.deflate_on_oom == next_balloon.deflate_on_oom
                && current_balloon.free_page_reporting == next_balloon.free_page_reporting => {}
        _ => return reject("balloon").map(|_| ()),
    }
    if cellhv_core_types::validate_platform_identity_transition(
        current.platform.as_ref(),
        converted.platform.as_ref(),
    )
    .is_err()
    {
        return reject("platform").map(|_| ());
    }
    Ok(())
}

/// Translate a legacy volume snapshot/clone request into a Core
/// `SnapshotVolume`/`CloneVolume` submission.
///
/// The submission is volume-subject: `expected_vm_version` is `None` and the
/// caller's desired generation is carried as the command's
/// `source_generation` (Core validates it is non-zero; execution serializes
/// through the volume's single-writer lock). The journal subject is the
/// target volume for a clone and the source volume for a snapshot.
pub fn adapt_legacy_volume_mutation(
    meta: &LegacyRequestMeta,
    node_id: &str,
    mutation: LegacyVolumeMutation,
) -> Result<LegacyMutationIntent, ChvError> {
    require_non_empty("node_id", node_id)?;
    require_non_empty("target_node_id", &meta.target_node_id)?;
    if meta.target_node_id != node_id {
        return invalid("target_node_id", "must match request node_id");
    }
    require_non_empty("operation_id", &meta.operation_id)?;
    let desired_generation = parse_generation(&meta.desired_state_version)?;
    let source_generation = ResourceVersion::new(desired_generation)?;

    let (subject_volume_id, command) = match mutation {
        LegacyVolumeMutation::Snapshot {
            volume_id,
            snapshot_name,
        } => {
            require_non_empty("snapshot_name", &snapshot_name)?;
            let volume_id = cellhv_core_types::VolumeId::new(volume_id)?;
            (
                volume_id.clone(),
                MutationCommand::SnapshotVolume {
                    volume_id,
                    snapshot_name,
                    source_generation,
                },
            )
        }
        LegacyVolumeMutation::Clone {
            source_volume_id,
            target_volume_id,
            clone_name,
        } => {
            require_non_empty("clone_name", &clone_name)?;
            let source_volume_id = cellhv_core_types::VolumeId::new(source_volume_id)?;
            let target_volume_id = cellhv_core_types::VolumeId::new(target_volume_id)?;
            if source_volume_id == target_volume_id {
                return invalid("target_volume_id", "must differ from the source volume");
            }
            (
                target_volume_id.clone(),
                MutationCommand::CloneVolume {
                    source_volume_id,
                    target_volume_id,
                    snapshot_name: clone_name,
                    source_generation,
                },
            )
        }
        LegacyVolumeMutation::Create {
            volume_id,
            volume_spec_json,
            owner_id,
            volume_kind,
        } => {
            cellhv_core_types::require_safe_id(&volume_id, "volume_id")?;
            let volume_id = cellhv_core_types::VolumeId::new(volume_id)?;
            cellhv_core_types::require_safe_id(&owner_id, "owner_id")?;
            if volume_kind != "data" {
                return invalid(
                    "volume_kind",
                    "must be 'data' for core-managed create_volume",
                );
            }
            let spec = parse_create_volume_spec(&volume_spec_json)?;
            (
                volume_id.clone(),
                MutationCommand::CreateVolume {
                    volume_id,
                    source_generation,
                    backend_class: spec.backend_class,
                    size_bytes: spec.size_bytes,
                    image_type: spec.image_type,
                    migratable: spec.migratable,
                    nfs_mount_path: None,
                    nfs_fsid: None,
                    owner_id,
                    volume_kind,
                },
            )
        }
        LegacyVolumeMutation::Restore {
            volume_id,
            snapshot_name,
            expected_generation,
            backend_class,
            volume_spec_json,
            owner_id,
            volume_kind,
        } => {
            if !chv_common::is_safe_id(&volume_id) {
                return invalid(
                    "volume_id",
                    &format!(
                        "'{volume_id}' is not a safe volume id (must be a single path component)"
                    ),
                );
            }
            let volume_id = cellhv_core_types::VolumeId::new(volume_id)?;
            require_non_empty("snapshot_name", &snapshot_name)?;
            if snapshot_name.len() > 255 {
                return invalid("snapshot_name", "must be at most 255 bytes");
            }
            if !chv_common::is_safe_id(&snapshot_name) {
                return invalid(
                    "snapshot_name",
                    &format!(
                        "'{snapshot_name}' is not a safe snapshot name (must be a single path component)"
                    ),
                );
            }
            if snapshot_name.trim() != snapshot_name || snapshot_name.starts_with("snapshot_name=")
            {
                return invalid(
                    "snapshot_name",
                    "must be canonical (no surrounding whitespace and no 'snapshot_name=' prefix)",
                );
            }
            if expected_generation == 0 {
                return invalid("expected_generation", "must be greater than zero");
            }
            if i64::try_from(expected_generation).is_err() {
                return invalid(
                    "expected_generation",
                    &format!("must fit the signed journal column (1..={})", i64::MAX),
                );
            }
            let expected_generation = ResourceVersion::new(expected_generation)?;
            let backend_class = if backend_class.is_empty() {
                "local".to_owned()
            } else {
                backend_class
            };
            if !chv_hypervisor_api::resources::is_known_backend_class(&backend_class) {
                return invalid(
                    "backend_class",
                    "must be one of local, iscsi, ceph, lvm, nfs",
                );
            }
            if backend_class != "local" {
                return invalid(
                    "backend_class",
                    &format!(
                        "core-managed restore_volume only qualifies backend class local, got '{backend_class}'"
                    ),
                );
            }
            if !chv_common::is_safe_id(&owner_id) {
                return invalid("owner_id", &format!("'{owner_id}' is not a safe owner id"));
            }
            if volume_kind != "data" {
                return invalid(
                    "volume_kind",
                    "must be 'data' for core-managed restore_volume",
                );
            }
            parse_restore_volume_spec(&volume_spec_json)?;
            (
                volume_id.clone(),
                MutationCommand::RestoreVolume {
                    volume_id,
                    snapshot_name,
                    source_generation,
                    expected_generation,
                    backend_class,
                    volume_spec_json,
                    owner_id,
                    volume_kind,
                },
            )
        }
        LegacyVolumeMutation::Resize {
            volume_id,
            expected_generation,
            backend_class,
            volume_spec_json,
            owner_id,
            volume_kind,
            current_size_bytes,
            new_size_bytes,
            attached_vm_id,
            online,
            attachment_id,
        } => {
            cellhv_core_types::require_safe_id(&volume_id, "volume_id")?;
            let volume_id = cellhv_core_types::VolumeId::new(volume_id)?;
            if expected_generation == 0 {
                return invalid("expected_generation", "must be greater than zero");
            }
            let expected_generation = ResourceVersion::new(expected_generation)?;
            let backend_class = if backend_class.is_empty() {
                "local".to_owned()
            } else {
                backend_class
            };
            if !chv_hypervisor_api::resources::is_known_backend_class(&backend_class) {
                return invalid(
                    "backend_class",
                    "must be one of local, iscsi, ceph, lvm, nfs",
                );
            }
            if backend_class != "local" {
                return invalid(
                    "backend_class",
                    &format!(
                        "core-managed resize_volume only qualifies backend class local, got '{backend_class}'"
                    ),
                );
            }
            cellhv_core_types::require_safe_id(&owner_id, "owner_id")?;
            if volume_kind != "data" {
                return invalid(
                    "volume_kind",
                    "must be 'data' for core-managed resize_volume",
                );
            }
            let max = chv_hypervisor_api::resources::MAX_VOLUME_BYTES as u64;
            for (field, value) in [
                ("current_size_bytes", current_size_bytes),
                ("new_size_bytes", new_size_bytes),
            ] {
                if value == 0 || value > max || i64::try_from(value).is_err() {
                    return invalid(field, &format!("{field} must be between 1 and {max} bytes"));
                }
            }
            if new_size_bytes <= current_size_bytes {
                return invalid(
                    "new_size_bytes",
                    "core-managed resize_volume is growth-only: new_size_bytes must be greater than current_size_bytes",
                );
            }
            let attached_vm_id = if attached_vm_id.is_empty() {
                None
            } else {
                cellhv_core_types::require_safe_id(&attached_vm_id, "attached_vm_id")?;
                Some(VmId::new(attached_vm_id)?)
            };
            let spec = parse_resize_volume_spec(&volume_spec_json)?;
            let attachment_id = match (online, attachment_id.as_str()) {
                (true, value) => {
                    if attached_vm_id.is_none() {
                        return invalid(
                            "attached_vm_id",
                            "online resize requires a non-empty safe attached_vm_id",
                        );
                    }
                    if value.is_empty() {
                        return invalid(
                            "attachment_id",
                            "online resize requires a non-empty safe attachment_id",
                        );
                    }
                    cellhv_core_types::require_safe_id(value, "attachment_id")?;
                    Some(value.to_owned())
                }
                (false, "") => None,
                (false, _) => {
                    return invalid(
                        "attachment_id",
                        "attachment_id is only valid with explicit online=true resize intent",
                    )
                }
            };
            (
                volume_id.clone(),
                MutationCommand::ResizeVolume {
                    volume_id,
                    source_generation,
                    expected_generation,
                    backend_class,
                    size_bytes: new_size_bytes,
                    current_size_bytes,
                    image_type: spec.image_type,
                    migratable: spec.migratable,
                    nfs_mount_path: None,
                    nfs_fsid: None,
                    owner_id,
                    volume_kind,
                    attached_vm_id,
                    online,
                    attachment_id,
                },
            )
        }
        LegacyVolumeMutation::Delete {
            volume_id,
            expected_generation,
            backend_class,
            volume_spec_json,
            owner_id,
            volume_kind,
            create_reclaim_operation_id,
            create_reclaim_vm_id,
        } => {
            // VolumeId::new only enforces non-empty; the path-safe gate is the
            // shared Core rule so a crafted id cannot reach a destroy locator.
            cellhv_core_types::require_safe_id(&volume_id, "volume_id")?;
            let volume_id = cellhv_core_types::VolumeId::new(volume_id)?;
            if expected_generation == 0 {
                return invalid("expected_generation", "must be greater than zero");
            }
            let expected_generation = ResourceVersion::new(expected_generation)?;
            let backend_class = if backend_class.is_empty() {
                "local".to_owned()
            } else {
                backend_class
            };
            if !chv_hypervisor_api::resources::is_known_backend_class(&backend_class) {
                return invalid(
                    "backend_class",
                    "must be one of local, iscsi, ceph, lvm, nfs",
                );
            }
            cellhv_core_types::require_safe_id(&owner_id, "owner_id")?;
            let create_reclaim = match (
                create_reclaim_operation_id.as_deref(),
                create_reclaim_vm_id.as_deref(),
            ) {
                (None, None) => false,
                (Some(create_operation_id), Some(create_vm_id)) => {
                    cellhv_core_types::require_safe_id(
                        create_operation_id,
                        "create_reclaim_operation_id",
                    )?;
                    cellhv_core_types::require_safe_id(create_vm_id, "create_reclaim_vm_id")?;
                    true
                }
                _ => {
                    return invalid(
                        "create_reclaim_operation_id",
                        "create_reclaim_operation_id and create_reclaim_vm_id must be provided together",
                    )
                }
            };
            if create_reclaim {
                if !matches!(volume_kind.as_str(), "" | "boot") {
                    return invalid(
                        "volume_kind",
                        "must be boot/NULL for core-managed create-reclaim delete_volume",
                    );
                }
                if !matches!(backend_class.as_str(), "local" | "lvm" | "nfs") {
                    return invalid(
                        "backend_class",
                        "core-managed create-reclaim delete_volume supports only local, lvm, and nfs",
                    );
                }
                if create_reclaim_operation_id.as_deref() == Some(meta.operation_id.as_str()) {
                    return invalid(
                        "create_reclaim_operation_id",
                        "must not equal the delete operation_id",
                    );
                }
                if desired_generation <= expected_generation.get() {
                    return invalid(
                        "expected_generation",
                        "create-reclaim source_generation must be a fresh generation greater than expected_generation",
                    );
                }
                let spec: serde_json::Value = if volume_spec_json.is_empty() {
                    serde_json::json!({})
                } else {
                    serde_json::from_slice(&volume_spec_json).map_err(|error| {
                        ChvError::InvalidArgument {
                            field: "volume_spec_json".to_owned(),
                            reason: format!("is not valid JSON: {error}"),
                        }
                    })?
                };
                if let Some(object) = spec.as_object() {
                    for key in object.keys() {
                        if !matches!(key.as_str(), "image_type" | "nfs") {
                            return invalid(
                                "volume_spec_json",
                                &format!(
                                    "create-reclaim boot delete refuses unknown/explicit locator field '{key}'"
                                ),
                            );
                        }
                    }
                } else {
                    return invalid("volume_spec_json", "must be a JSON object");
                }
            } else if volume_kind != "data" {
                return invalid(
                    "volume_kind",
                    "must be 'data' for core-managed delete_volume",
                );
            }
            let (nfs_mount_path, nfs_fsid, image_type, migratable) =
                parse_delete_volume_spec(&backend_class, &volume_spec_json)?;
            (
                volume_id.clone(),
                MutationCommand::DeleteVolume {
                    volume_id,
                    source_generation,
                    expected_generation,
                    backend_class,
                    nfs_mount_path,
                    nfs_fsid,
                    image_type,
                    migratable,
                    owner_id,
                    volume_kind,
                    create_reclaim_operation_id,
                    create_reclaim_vm_id,
                },
            )
        }
        LegacyVolumeMutation::DeleteSnapshot {
            volume_id,
            snapshot_name,
            expected_generation,
            backend_class,
            volume_spec_json,
            owner_id,
            volume_kind,
        } => {
            cellhv_core_types::require_safe_id(&volume_id, "volume_id")?;
            let volume_id = cellhv_core_types::VolumeId::new(volume_id)?;
            require_non_empty("snapshot_name", &snapshot_name)?;
            cellhv_core_types::require_safe_id(&snapshot_name, "snapshot_name")?;
            if snapshot_name.trim() != snapshot_name || snapshot_name.starts_with("snapshot_name=")
            {
                return invalid(
                    "snapshot_name",
                    "must be canonical (no surrounding whitespace and no 'snapshot_name=' prefix)",
                );
            }
            let expected_generation = ResourceVersion::new(expected_generation)?;
            if expected_generation.get() == 0 {
                return invalid("expected_generation", "must be greater than zero");
            }
            let backend_class = if backend_class.is_empty() {
                "local".to_owned()
            } else {
                backend_class
            };
            if !matches!(backend_class.as_str(), "local" | "local-file" | "localdisk") {
                return invalid(
                    "backend_class",
                    "core-managed snapshot deletion supports only the local carrier family",
                );
            }
            cellhv_core_types::require_safe_id(&owner_id, "owner_id")?;
            if volume_kind != "data" {
                return invalid(
                    "volume_kind",
                    "must be 'data' for core-managed snapshot deletion",
                );
            }
            // Parse the durable provenance before journaling. Local carriers
            // may carry a top-level image_type hint but never an nfs block.
            let (nfs_mount_path, nfs_fsid, _, _) =
                parse_delete_volume_spec(&backend_class, &volume_spec_json)?;
            if nfs_mount_path.is_some() || nfs_fsid.is_some() {
                return invalid(
                    "volume_spec_json",
                    "local snapshot deletion must not carry an nfs export identity",
                );
            }
            (
                volume_id.clone(),
                MutationCommand::DeleteVolumeSnapshot {
                    volume_id,
                    snapshot_name,
                    // G: auto-reserved dispatch generation from the meta.
                    source_generation,
                    // E: caller-observed destructive precondition.
                    expected_generation,
                    backend_class,
                    volume_spec_json,
                    owner_id,
                    volume_kind,
                },
            )
        }
    };

    let submission = SubmitMutation {
        operation_id: legacy_volume_operation_id(node_id, &subject_volume_id, &meta.operation_id)?,
        idempotency_scope: format!(
            "{SCOPE_PREFIX}/node/{}:{node_id}/volume/{}:{}",
            node_id.len(),
            subject_volume_id.as_str().len(),
            subject_volume_id.as_str()
        ),
        idempotency_key: IdempotencyKey::new(format!(
            "operation/{}:{}/generation/{}:{}",
            meta.operation_id.len(),
            meta.operation_id,
            meta.desired_state_version.len(),
            meta.desired_state_version
        ))?,
        expected_vm_version: None,
        metadata: OperationRequestMetadata {
            requested_by: meta.requested_by.clone(),
            external_operation_id: meta.operation_id.clone(),
            request_unix_ms: meta.request_unix_ms,
            legacy_generation: Some(desired_generation),
        },
        command,
    };
    Ok(LegacyMutationIntent {
        external_operation_id: meta.operation_id.clone(),
        requested_by: meta.requested_by.clone(),
        request_unix_ms: meta.request_unix_ms,
        version: LegacyVersionContext {
            desired_generation,
            expected_core_version: None,
        },
        submission,
    })
}

/// Derives the Core operation id for a legacy volume snapshot/clone. The
/// length-prefixed segments keep the id unambiguous for any safe-id
/// content; the volume id is the journal subject (the clone target).
pub(crate) fn legacy_volume_operation_id(
    node_id: &str,
    volume_id: &cellhv_core_types::VolumeId,
    operation_id: &str,
) -> Result<OperationId, ChvError> {
    OperationId::new(format!(
        "{LEGACY_OPERATION_ID_PREFIX}{SCOPE_PREFIX}:node:{}:{node_id}:volume:{}:{volume_id}:operation:{}:{}",
        node_id.len(),
        volume_id.as_str().len(),
        operation_id.len(),
        operation_id
    ))
}

/// Derives the Core operation id for a legacy control-plane task. This is
/// the durable task identity shared by every boundary that journals or
/// looks up the task's Core operation: the direct lifecycle handlers, the
/// desired-state dispatch shim, and (via [`legacy_requeue_operation_id`])
/// its re-drive twin. Length-prefixed segments keep the id unambiguous
/// for any safe-id content.
pub(crate) fn legacy_operation_id(
    node_id: &str,
    vm_id: &VmId,
    operation_id: &str,
) -> Result<OperationId, ChvError> {
    OperationId::new(format!(
        "{LEGACY_OPERATION_ID_PREFIX}{SCOPE_PREFIX}:node:{}:{node_id}:vm:{}:{vm_id}:operation:{}:{}",
        node_id.len(),
        vm_id.as_str().len(),
        operation_id.len(),
        operation_id
    ))
}

/// #368 C1: the re-drive twin of [`legacy_operation_id`] — the same
/// derivation with a trailing `:requeue` discriminator, so a re-drive
/// task's journaled operation can never collide with (or be mistaken
/// for) the original create task's operation under the same
/// control-plane operation id. The dispatch shim routes verbatim
/// retries on exactly this distinction: a retry of the original create
/// task replays the create, a retry of a re-drive task replays the
/// requeue, and neither is a fresh submission.
pub(crate) fn legacy_requeue_operation_id(
    node_id: &str,
    vm_id: &VmId,
    operation_id: &str,
) -> Result<OperationId, ChvError> {
    OperationId::new(format!(
        "{LEGACY_OPERATION_ID_PREFIX}{SCOPE_PREFIX}:node:{}:{node_id}:vm:{}:{vm_id}:operation:{}:{}:requeue",
        node_id.len(),
        vm_id.as_str().len(),
        operation_id.len(),
        operation_id
    ))
}

/// Translate a legacy generation-1 create task whose Core journal
/// already holds a terminally failed create for the SAME vm id into a
/// requeue submission (see `CoreStore::requeue_failed_create`).
///
/// Identity derivation mirrors [`adapt_legacy_vm_mutation`] — same scope
/// and metadata, from the caller's operation id and generation — with two
/// deliberate differences so a re-drive can never alias the original
/// create's journal identity: the operation id carries a `:requeue`
/// discriminator ([`legacy_requeue_operation_id`]), and the idempotency
/// key carries a `requeue` discriminator so it can NEVER resolve to the
/// original create's mapping (which would replay-return the failed
/// original instead of inserting the re-drive). Consequences:
///
/// - a dispatcher retry of the SAME re-drive task (same control-plane
///   operation id) converges on the one requeued Core operation;
/// - every NEW re-drive task (fresh control-plane operation id, as the
///   orchestrator's re-drive pass issues) derives a fresh operation id and
///   key, so each re-drive is a new journaled operation.
///
/// The create request envelope is NOT carried: the store re-derives it
/// from the live journal row inside the requeue transaction, so the
/// re-drive re-executes exactly the journaled spec (a generation-1 task is
/// fixed at accept and retried verbatim — a different spec would be a
/// different, refused generation).
pub fn adapt_legacy_create_redrive(
    meta: &LegacyRequestMeta,
    node_id: &str,
    vm_id: &str,
    expected_core_version: ResourceVersion,
) -> Result<cellhv_core_operations::RequeueCreateSubmission, ChvError> {
    require_non_empty("node_id", node_id)?;
    require_non_empty("target_node_id", &meta.target_node_id)?;
    if meta.target_node_id != node_id {
        return invalid("target_node_id", "must match request node_id");
    }
    require_non_empty("operation_id", &meta.operation_id)?;
    let desired_generation = parse_generation(&meta.desired_state_version)?;
    let vm_id = VmId::new(vm_id)?;
    Ok(cellhv_core_operations::RequeueCreateSubmission {
        vm_id: vm_id.clone(),
        expected_vm_version: expected_core_version,
        operation_id: legacy_requeue_operation_id(node_id, &vm_id, &meta.operation_id)?,
        idempotency_scope: format!(
            "{SCOPE_PREFIX}/node/{}:{node_id}/vm/{}:{vm_id}",
            node_id.len(),
            vm_id.as_str().len()
        ),
        idempotency_key: IdempotencyKey::new(format!(
            "operation/{}:{}/generation/{}:{}/requeue",
            meta.operation_id.len(),
            meta.operation_id,
            meta.desired_state_version.len(),
            meta.desired_state_version
        ))?,
        metadata: OperationRequestMetadata {
            requested_by: meta.requested_by.clone(),
            external_operation_id: meta.operation_id.clone(),
            request_unix_ms: meta.request_unix_ms,
            legacy_generation: Some(desired_generation),
        },
    })
}

/// Translate the legacy hypervisor override surface into the Core mirror,
/// field for field. Field parity with `chv_common::HypervisorOverrides` is
/// pinned by `hypervisor_tuning_parity_with_legacy_surface` below: adding a
/// field to either side without mirroring it fails that test (the fixture
/// is a fully populated struct literal, so the compiler forces it).
fn tuning_from_legacy(overrides: chv_common::hypervisor::HypervisorOverrides) -> HypervisorTuning {
    HypervisorTuning {
        cpu_nested: overrides.cpu_nested,
        cpu_amx: overrides.cpu_amx,
        cpu_kvm_hyperv: overrides.cpu_kvm_hyperv,
        memory_mergeable: overrides.memory_mergeable,
        memory_hugepages: overrides.memory_hugepages,
        memory_hugepage_size_bytes: overrides.memory_hugepage_size_bytes,
        memory_shared: overrides.memory_shared,
        memory_prefault: overrides.memory_prefault,
        iommu: overrides.iommu,
        rng_src: overrides.rng_src,
        watchdog: overrides.watchdog,
        landlock_enable: overrides.landlock_enable,
        serial_mode: overrides.serial_mode,
        console_mode: overrides.console_mode,
        pvpanic: overrides.pvpanic,
        tpm_type: overrides.tpm_type,
        tpm_socket_path: overrides.tpm_socket_path,
    }
}

/// Parse the CP attach carrier (`volume_spec_json`) into the validated
/// storage attachment a Core AttachVolume command carries.
///
/// Mirrors the legacy `open_and_attach_volume` parser field for field so the
/// Core path and the legacy handler cannot drift: absent class means the
/// node-level default, absent `read_only` means writable, an absent/`null`
/// `lease_purpose` means the write lease, and the `nfs` identity is parsed
/// only when present (the Core validator then enforces all-or-nothing).
///
/// An empty payload is treated as `{}`: the pre-#533 NULL-class carrier
/// emitted empty bytes, and the legacy handler's serde parse rejected them
/// at the seam. The Core adapter normalizes to the documented "no keys means
/// defaults" shape rather than refusing an otherwise attachable volume.
#[cfg(test)]
fn convert_attach_spec(
    volume_id: &str,
    spec_json: &[u8],
) -> Result<StorageAttachmentRef, ChvError> {
    convert_attach_spec_with_intent(volume_id, spec_json, "", false)
}

/// ADR-053 O2b: parse the legacy attach carrier with explicit online intent.
/// Offline/absent online intent keeps the historical derived identity and
/// permissive carrier byte-for-byte. Online intent requires an explicit safe
/// `attachment_id` distinct from the volume id and a strict local raw detached
/// carrier; it never derives an identity or falls back to the stopped path.
fn convert_attach_spec_with_intent(
    volume_id: &str,
    spec_json: &[u8],
    attachment_id: &str,
    online: bool,
) -> Result<StorageAttachmentRef, ChvError> {
    require_non_empty("volume_id", volume_id)?;
    if !online {
        if !attachment_id.is_empty() {
            return Err(ChvError::InvalidArgument {
                field: "attachment_id".to_owned(),
                reason: "must be empty unless online attach intent is set".to_owned(),
            });
        }
    } else {
        if attachment_id.is_empty() {
            return Err(ChvError::InvalidArgument {
                field: "attachment_id".to_owned(),
                reason: "is required for online attach and must not be derived from volume_id"
                    .to_owned(),
            });
        }
        if attachment_id == volume_id {
            return Err(ChvError::InvalidArgument {
                field: "attachment_id".to_owned(),
                reason: "online attach requires an explicit attachment_id distinct from volume_id"
                    .to_owned(),
            });
        }
    }
    let spec: serde_json::Value = if spec_json.is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_slice(spec_json).map_err(|error| ChvError::InvalidArgument {
            field: "volume_spec_json".to_owned(),
            reason: format!("is not valid JSON: {error}"),
        })?
    };
    let backend_class = match spec.get("backend_class") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .ok_or_else(|| ChvError::InvalidArgument {
                    field: "backend_class".to_owned(),
                    reason: "must be a string".to_owned(),
                })?
                .to_owned(),
        ),
    };
    let read_only = match spec.get("read_only") {
        None | Some(serde_json::Value::Null) => false,
        Some(value) => value.as_bool().ok_or_else(|| ChvError::InvalidArgument {
            field: "read_only".to_owned(),
            reason: "must be a boolean".to_owned(),
        })?,
    };
    let qos = parse_disk_qos_value(spec.get("qos"), "qos")?;
    let locator = match spec.get("locator") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .ok_or_else(|| ChvError::InvalidArgument {
                    field: "locator".to_owned(),
                    reason: "must be a string".to_owned(),
                })?
                .to_owned(),
        ),
    };
    // #984: the top-level `image_type` carrier declares the format for any
    // class. A value that disagrees with the `nfs` export block is refused
    // rather than letting one silently win; the Core validator then
    // normalises the surviving declaration.
    let declared_image_type = match spec.get("image_type") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .ok_or_else(|| ChvError::InvalidArgument {
                    field: "image_type".to_owned(),
                    reason: "must be a string".to_owned(),
                })?
                .to_owned(),
        ),
    };
    let (nfs_mount_path, nfs_fsid, image_type, migratable) =
        match spec.get("nfs") {
            None | Some(serde_json::Value::Null) => (None, None, declared_image_type, None),
            Some(value) => {
                let nfs: crate::spec::NfsVolumeSpec = serde_json::from_value(value.clone())
                    .map_err(|error| ChvError::InvalidArgument {
                        field: "nfs".to_owned(),
                        reason: format!("is not a valid export identity: {error}"),
                    })?;
                if let Some(declared) = declared_image_type.as_deref() {
                    let declared = normalize_declared_image_type_field(declared)?;
                    let block = normalize_declared_image_type_field(&nfs.image_type)?;
                    if declared != block {
                        return Err(ChvError::InvalidArgument {
                            field: "image_type".to_owned(),
                            reason: format!("'{declared}' does not match nfs.image_type '{block}'"),
                        });
                    }
                    (
                        Some(nfs.mount_path),
                        Some(nfs.fsid),
                        Some(declared.to_string()),
                        Some(nfs.migratable),
                    )
                } else {
                    (
                        Some(nfs.mount_path),
                        Some(nfs.fsid),
                        Some(nfs.image_type),
                        Some(nfs.migratable),
                    )
                }
            }
        };
    if online {
        let object = spec.as_object().ok_or_else(|| ChvError::InvalidArgument {
            field: "volume_spec_json".to_owned(),
            reason: "online attach requires a JSON object carrier".to_owned(),
        })?;
        for key in object.keys() {
            if !matches!(
                key.as_str(),
                "backend_class" | "locator" | "image_type" | "read_only" | "qos"
            ) {
                return Err(ChvError::InvalidArgument {
                    field: key.clone(),
                    reason: format!(
                        "online attach does not accept spec field '{key}' (only backend_class, locator, image_type, read_only, qos)"
                    ),
                });
            }
        }
        if read_only {
            return Err(ChvError::InvalidArgument {
                field: "read_only".to_owned(),
                reason: "online attach only qualifies writable data volumes".to_owned(),
            });
        }
        if !matches!(backend_class.as_deref(), None | Some("local")) {
            return Err(ChvError::InvalidArgument {
                field: "backend_class".to_owned(),
                reason: "online attach only qualifies backend class local".to_owned(),
            });
        }
        if !matches!(image_type.as_deref(), None | Some("raw")) {
            return Err(ChvError::InvalidArgument {
                field: "image_type".to_owned(),
                reason: "online attach only qualifies raw image type".to_owned(),
            });
        }
        let canonical_locator = format!("{volume_id}.img");
        if locator.as_deref() != Some(canonical_locator.as_str()) {
            return Err(ChvError::InvalidArgument {
                field: "locator".to_owned(),
                reason: format!("online attach requires canonical locator '{canonical_locator}'"),
            });
        }
    }
    let explicit_id = if online {
        attachment_id.to_owned()
    } else {
        cellhv_nodecache_migration::legacy_storage_attachment_id(volume_id)
    };
    let attachment = StorageAttachmentRef {
        attachment_id: explicit_id,
        storage_ref: volume_id.to_owned(),
        read_only,
        size_bytes: None,
        seed_from: None,
        backend_class,
        nfs_mount_path,
        nfs_fsid,
        image_type,
        migratable,
        direct: match spec.get("direct") {
            None | Some(serde_json::Value::Null) => None,
            Some(value) => Some(value.as_bool().ok_or_else(|| ChvError::InvalidArgument {
                field: "direct".to_owned(),
                reason: "must be a boolean".to_owned(),
            })?),
        },
        locator,
        qos,
    };
    attachment.validate()?;
    Ok(attachment)
}

/// Parse, validate, and normalize the optional `qos` carrier field.
fn parse_disk_qos_value(
    value: Option<&serde_json::Value>,
    field: &str,
) -> Result<Option<chv_hypervisor_api::DiskQos>, ChvError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let qos: chv_hypervisor_api::DiskQos =
        serde_json::from_value(value.clone()).map_err(|error| ChvError::InvalidArgument {
            field: field.to_owned(),
            reason: format!("is not a valid disk QoS object: {error}"),
        })?;
    chv_hypervisor_api::DiskQos::validated_option(Some(qos)).map_err(|reason| {
        ChvError::InvalidArgument {
            field: field.to_owned(),
            reason,
        }
    })
}

/// Parsed and validated CreateVolume carrier payload for the Core adapter.
struct ParsedCreateVolumeSpec {
    backend_class: String,
    size_bytes: u64,
    image_type: Option<String>,
    migratable: Option<bool>,
}

/// Parse the standalone CreateVolume carrier for Core-managed create (row 1).
///
/// The qualified class set is strictly local: any non-local or unknown class
/// is refused before journaling, and NFS/export or otherwise unrecognized
/// fields are rejected rather than silently dropped. The size must be positive
/// and fit both `MAX_VOLUME_BYTES` and `i64` (the CP/BFF row shape stores it
/// signed).
fn parse_create_volume_spec(spec_json: &[u8]) -> Result<ParsedCreateVolumeSpec, ChvError> {
    if spec_json.is_empty() {
        return invalid(
            "volume_spec_json",
            "requires size_bytes (a standalone create must provision its backing store)",
        );
    }
    let spec: serde_json::Value =
        serde_json::from_slice(spec_json).map_err(|error| ChvError::InvalidArgument {
            field: "volume_spec_json".to_owned(),
            reason: format!("is not valid JSON: {error}"),
        })?;
    let object = spec.as_object().ok_or_else(|| ChvError::InvalidArgument {
        field: "volume_spec_json".to_owned(),
        reason: "must be a JSON object".to_owned(),
    })?;
    for key in object.keys() {
        if key == "nfs"
            || key.contains("nfs")
            || matches!(key.as_str(), "mount_path" | "fsid" | "export_ref")
        {
            return invalid(key, "local volume create must not carry nfs export fields");
        }
        if !matches!(
            key.as_str(),
            "size_bytes" | "backend_class" | "image_type" | "migratable" | "qos"
        ) {
            return invalid(
                key,
                &format!(
                    "local volume create does not accept spec field '{key}' (only size_bytes, backend_class, image_type, migratable, and qos)"
                ),
            );
        }
    }
    let _qos = parse_disk_qos_value(object.get("qos"), "qos")?;
    let size_bytes = object
        .get("size_bytes")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| ChvError::InvalidArgument {
            field: "size_bytes".to_owned(),
            reason:
                "must be a positive integer (a standalone create must provision its backing store)"
                    .to_owned(),
        })?;
    if size_bytes == 0 {
        return invalid("size_bytes", "must be greater than zero");
    }
    if size_bytes > chv_hypervisor_api::resources::MAX_VOLUME_BYTES as u64
        || i64::try_from(size_bytes).is_err()
    {
        return invalid(
            "size_bytes",
            &format!(
                "must be at most {} bytes",
                chv_hypervisor_api::resources::MAX_VOLUME_BYTES
            ),
        );
    }
    let backend_class = match object.get("backend_class") {
        None | Some(serde_json::Value::Null) => "local".to_owned(),
        Some(value) => value
            .as_str()
            .ok_or_else(|| ChvError::InvalidArgument {
                field: "backend_class".to_owned(),
                reason: "must be a string".to_owned(),
            })?
            .trim()
            .to_owned(),
    };
    let backend_class = if backend_class.is_empty() {
        "local".to_owned()
    } else {
        backend_class
    };
    if !chv_hypervisor_api::resources::is_known_backend_class(&backend_class) {
        return invalid(
            "backend_class",
            "must be one of local, iscsi, ceph, lvm, nfs",
        );
    }
    if backend_class != "local" {
        return invalid(
            "backend_class",
            &format!(
                "core-managed create_volume only qualifies backend class local, got '{backend_class}'"
            ),
        );
    }
    let image_type = match object.get("image_type") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(raw)) => {
            let normalized = chv_hypervisor_api::resources::normalize_declared_image_type(raw)
                .map_err(|reason| ChvError::InvalidArgument {
                    field: "image_type".to_owned(),
                    reason,
                })?;
            Some(normalized.to_owned())
        }
        Some(_) => return invalid("image_type", "must be a string"),
    };
    let migratable = match object.get("migratable") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::Bool(value)) => Some(*value),
        Some(_) => return invalid("migratable", "must be a boolean"),
    };
    if image_type.as_deref() == Some("qcow2") {
        if migratable == Some(true) {
            return invalid(
                "migratable",
                "a migratable volume must be raw because two hosts cannot share a qcow2 image",
            );
        }
        return invalid(
            "image_type",
            "core-managed create_volume only qualifies image_type raw, got 'qcow2'",
        );
    }
    Ok(ParsedCreateVolumeSpec {
        backend_class,
        size_bytes,
        image_type,
        migratable,
    })
}

/// Parse the restore carrier's `volume_spec_json`: only durable row facts
/// `image_type` and `migratable` are accepted. NFS/export or unrecognized
/// fields are refused rather than silently dropped. Only raw (or absent,
/// defaulting to raw) is qualified for local detached restore.
fn parse_restore_volume_spec(spec_json: &[u8]) -> Result<(), ChvError> {
    if spec_json.is_empty() {
        return Ok(());
    }
    let spec: serde_json::Value =
        serde_json::from_slice(spec_json).map_err(|error| ChvError::InvalidArgument {
            field: "volume_spec_json".to_owned(),
            reason: format!("is not valid JSON: {error}"),
        })?;
    let object = spec.as_object().ok_or_else(|| ChvError::InvalidArgument {
        field: "volume_spec_json".to_owned(),
        reason: "must be a JSON object".to_owned(),
    })?;
    for key in object.keys() {
        if key == "nfs"
            || key.contains("nfs")
            || matches!(key.as_str(), "mount_path" | "fsid" | "export_ref")
        {
            return invalid(key, "local volume restore must not carry nfs export fields");
        }
        if !matches!(key.as_str(), "image_type" | "migratable") {
            return invalid(
                key,
                &format!(
                    "local volume restore does not accept spec field '{key}' (only image_type and migratable)"
                ),
            );
        }
    }
    match object.get("image_type") {
        None | Some(serde_json::Value::Null) => {}
        Some(serde_json::Value::String(raw)) => {
            let normalized = chv_hypervisor_api::resources::normalize_declared_image_type(raw)
                .map_err(|reason| ChvError::InvalidArgument {
                    field: "image_type".to_owned(),
                    reason,
                })?;
            if normalized != "raw" {
                return invalid(
                    "image_type",
                    &format!(
                        "core-managed restore_volume only qualifies image_type raw, got '{normalized}'"
                    ),
                );
            }
        }
        Some(_) => return invalid("image_type", "must be a string"),
    }
    match object.get("migratable") {
        None | Some(serde_json::Value::Null) | Some(serde_json::Value::Bool(_)) => {}
        Some(_) => return invalid("migratable", "must be a boolean"),
    }
    Ok(())
}

/// Parsed durable row facts for a Core-managed resize carrier.
struct ParsedResizeVolumeSpec {
    image_type: Option<String>,
    migratable: Option<bool>,
}

/// Parse the resize carrier's `volume_spec_json`: only the durable row facts
/// `image_type` and `migratable` are accepted. NFS/export or unrecognized
/// fields are refused rather than silently dropped. Only raw (or absent,
/// defaulting to raw) is qualified for local detached growth-only resize.
fn parse_resize_volume_spec(spec_json: &[u8]) -> Result<ParsedResizeVolumeSpec, ChvError> {
    if spec_json.is_empty() {
        return Ok(ParsedResizeVolumeSpec {
            image_type: None,
            migratable: None,
        });
    }
    let spec: serde_json::Value =
        serde_json::from_slice(spec_json).map_err(|error| ChvError::InvalidArgument {
            field: "volume_spec_json".to_owned(),
            reason: format!("is not valid JSON: {error}"),
        })?;
    let object = spec.as_object().ok_or_else(|| ChvError::InvalidArgument {
        field: "volume_spec_json".to_owned(),
        reason: "must be a JSON object".to_owned(),
    })?;
    for key in object.keys() {
        if key == "nfs"
            || key.contains("nfs")
            || matches!(key.as_str(), "mount_path" | "fsid" | "export_ref")
        {
            return invalid(key, "local volume resize must not carry nfs export fields");
        }
        if !matches!(key.as_str(), "image_type" | "migratable") {
            return invalid(
                key,
                &format!(
                    "local volume resize does not accept spec field '{key}' (only image_type and migratable)"
                ),
            );
        }
    }
    let image_type = match object.get("image_type") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(raw)) => {
            let normalized = chv_hypervisor_api::resources::normalize_declared_image_type(raw)
                .map_err(|reason| ChvError::InvalidArgument {
                    field: "image_type".to_owned(),
                    reason,
                })?;
            if normalized != "raw" {
                return invalid(
                    "image_type",
                    &format!(
                        "core-managed resize_volume only qualifies image_type raw, got '{normalized}'"
                    ),
                );
            }
            Some(normalized.to_owned())
        }
        Some(_) => return invalid("image_type", "must be a string"),
    };
    let migratable = match object.get("migratable") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::Bool(value)) => Some(*value),
        Some(_) => return invalid("migratable", "must be a boolean"),
    };
    Ok(ParsedResizeVolumeSpec {
        image_type,
        migratable,
    })
}

/// Parse and validate the delete carrier's `volume_spec_json` (`{"nfs": {...}}`)
/// against the declared backend class (#1080).
///
/// Mirrors the legacy `DiskSpec::locator_options` identity rules: `nfs`
/// requires a complete export block with an absolute mount path, non-empty
/// fsid, and canonical image format; every other class must not carry the
/// block. A top-level `image_type`, when present, is normalized and must
/// agree with an `nfs.image_type`.
type DeleteVolumeNfsIdentity = (Option<String>, Option<String>, Option<String>, Option<bool>);

fn parse_delete_volume_spec(
    backend_class: &str,
    spec_json: &[u8],
) -> Result<DeleteVolumeNfsIdentity, ChvError> {
    let spec: serde_json::Value = if spec_json.is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_slice(spec_json).map_err(|error| ChvError::InvalidArgument {
            field: "volume_spec_json".to_owned(),
            reason: format!("is not valid JSON: {error}"),
        })?
    };
    let declared_image_type = match spec.get("image_type") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .ok_or_else(|| ChvError::InvalidArgument {
                    field: "image_type".to_owned(),
                    reason: "must be a string".to_owned(),
                })?
                .to_owned(),
        ),
    };
    let declared = declared_image_type
        .as_deref()
        .map(|raw| {
            chv_hypervisor_api::resources::normalize_declared_image_type(raw)
                .map(str::to_owned)
                .map_err(|reason| ChvError::InvalidArgument {
                    field: "image_type".to_owned(),
                    reason,
                })
        })
        .transpose()?;
    match (backend_class, spec.get("nfs")) {
        ("nfs", None | Some(serde_json::Value::Null)) => invalid(
            "nfs",
            "class nfs delete requires the export identity (nfs.mount_path, nfs.fsid, nfs.image_type, nfs.migratable)",
        ),
        ("nfs", Some(value)) => {
            let nfs: crate::spec::NfsVolumeSpec = serde_json::from_value(value.clone())
                .map_err(|error| ChvError::InvalidArgument {
                    field: "nfs".to_owned(),
                    reason: format!("is not a valid export identity: {error}"),
                })?;
            let nfs_image = chv_hypervisor_api::resources::normalize_declared_image_type(
                &nfs.image_type,
            )
            .map_err(|reason| ChvError::InvalidArgument {
                field: "nfs.image_type".to_owned(),
                reason,
            })?;
            if let Some(declared) = declared.as_deref() {
                if declared != nfs_image {
                    return invalid(
                        "image_type",
                        &format!(
                            "'{declared}' does not match nfs.image_type '{nfs_image}'"
                        ),
                    );
                }
            }
            chv_hypervisor_api::resources::nfs_locator_options(
                &nfs.mount_path,
                &nfs.fsid,
                nfs_image,
                nfs.migratable,
            )
            .map_err(|reason| ChvError::InvalidArgument {
                field: "nfs".to_owned(),
                reason,
            })?;
            Ok((
                Some(nfs.mount_path),
                Some(nfs.fsid),
                Some(nfs_image.to_owned()),
                Some(nfs.migratable),
            ))
        }
        (_, Some(_)) => invalid(
            "nfs",
            &format!("backend class '{backend_class}' must not carry the nfs export identity"),
        ),
        (_, None) => Ok((None, None, declared, None)),
    }
}

fn convert_create_spec(vm_id: &str, spec: VmSpec) -> Result<VmDefinition, ChvError> {
    spec.validate()?;
    let placement = if spec.profile.is_some() {
        cellhv_core_types::resolve_cpu_placement(spec.cpus, spec.profile, None, None)?
    } else {
        cellhv_core_types::ResolvedCpuPlacement {
            topology: spec.topology.flatten(),
            core_scheduling: spec.core_scheduling.flatten(),
        }
    };
    // Legacy fields Core does not model are still rejected explicitly —
    // never silently dropped. Cloud-init userdata, the hypervisor override
    // surface, disk sizing/seed, the `nfs` export identity, O_DIRECT intent,
    // and control-plane NIC addressing are all modeled in VmDefinition now
    // and translate below. Tap configuration remains runtime-owned and
    // unsupported here.
    if spec.nics.iter().any(|nic| !nic.tap_name.is_empty()) {
        return unsupported("nics.tap_name");
    }

    let requested_power_state = match spec.desired_state.as_str() {
        "Running" => RequestedPowerState::Running,
        "Stopped" => RequestedPowerState::Stopped,
        "Paused" => RequestedPowerState::Paused,
        _ => return invalid("desired_state", "must be Running, Stopped, or Paused"),
    };
    let hypervisor_tuning = spec.hypervisor_overrides.map(tuning_from_legacy);
    // G5 vsock opt-in: the spec marker maps one-to-one onto the Core
    // mirror (the legacy boundary has already rejected the
    // enabled:false double negative before we get here; the definition
    // validator re-checks it — defense in depth at the Core boundary).
    let vsock = spec.vsock.map(|v| VsockDeviceSpec { enabled: v.enabled });
    let balloon =
        chv_common::balloon::BalloonConfig::validated_option(spec.balloon, Some(spec.memory_bytes))
            .map_err(|reason| invalid_config("balloon", reason))?;
    let platform = spec.platform;
    // An empty (or whitespace) seed path is semantically absent — the
    // executor treats it that way, and normalizing here keeps the durable
    // definition free of Some("") sentinel values that older validators
    // would reject.
    let seed_path = spec
        .disk_seed_path
        .as_deref()
        .filter(|path| !path.trim().is_empty());
    let boot = match spec.boot_mode {
        Some(cellhv_core_types::BootMode::Firmware) => {
            if spec.firmware_path.is_some() || !spec.kernel_path.is_empty() {
                return invalid(
                    "boot_mode",
                    "v1 firmware boot selects artifacts by digest, not host paths",
                );
            }
            if spec.boot_set_digest.is_some() || spec.cmdline.is_some() {
                return invalid(
                    "boot_mode",
                    "firmware boot forbids boot_set_digest and cmdline",
                );
            }
            let firmware = spec
                .firmware_artifact
                .ok_or_else(|| ChvError::InvalidArgument {
                    field: "firmware_artifact".to_string(),
                    reason: "v1 firmware boot requires firmware_artifact".to_string(),
                })?;
            BootSpec::firmware_v1(firmware)?
        }
        Some(cellhv_core_types::BootMode::DirectKernel) => {
            if spec.firmware_path.is_some() {
                return invalid("firmware_path", "direct_kernel boot forbids firmware_path");
            }
            if spec.firmware_artifact.is_some() {
                return invalid(
                    "firmware_artifact",
                    "direct_kernel boot forbids firmware_artifact",
                );
            }
            if !spec.kernel_path.is_empty() {
                return invalid(
                    "kernel_path",
                    "direct_kernel boot selects artifacts by digest, not kernel_path",
                );
            }
            let digest =
                spec.boot_set_digest
                    .as_deref()
                    .ok_or_else(|| ChvError::InvalidArgument {
                        field: "boot_set_digest".to_string(),
                        reason: "direct_kernel boot requires boot_set_digest".to_string(),
                    })?;
            let boot_set = cellhv_core_types::BootArtifactSetRef::new(digest)?;
            let cmdline = spec
                .cmdline
                .as_deref()
                .ok_or_else(|| ChvError::InvalidArgument {
                    field: "cmdline".to_string(),
                    reason: "direct_kernel boot requires cmdline".to_string(),
                })?;
            BootSpec::direct_kernel(boot_set, cmdline)?
        }
        None => {
            if spec.boot_set_digest.is_some()
                || spec.cmdline.is_some()
                || spec.firmware_artifact.is_some()
            {
                return invalid(
                    "boot_mode",
                    "boot_set_digest/cmdline/firmware_artifact require explicit v1 boot mode",
                );
            }
            BootSpec {
                kernel: spec.kernel_path,
                firmware: spec.firmware_path,
                initial_disk: seed_path.map(str::to_string),
                v1: None,
            }
        }
    };
    let definition = VmDefinition {
        id: VmId::new(vm_id)?,
        display_name: spec.display_name,
        description: spec.description.flatten(),
        labels: spec.labels.unwrap_or_default(),
        name: spec.name,
        boot,
        compute: ComputeSpec::new_with_reservation(
            spec.cpus,
            spec.memory_bytes,
            placement.topology,
            placement.core_scheduling,
            spec.max_vcpus,
            spec.max_memory_bytes,
            spec.memory_hotplug_method,
        )?,
        storage: spec
            .disks
            .into_iter()
            .enumerate()
            .map(|(index, disk)| {
                // E07: the validated `nfs` export identity travels with the
                // disk so a Core-managed open can shape the same locator and
                // option map as the legacy sites. It is already all-or-
                // nothing in the spec model (`DiskSpec::locator_options`),
                // and the Core validator re-checks it.
                let (nfs_mount_path, nfs_fsid, mut image_type, migratable) = match disk.nfs {
                    Some(nfs) => (
                        Some(nfs.mount_path),
                        Some(nfs.fsid),
                        Some(nfs.image_type),
                        Some(nfs.migratable),
                    ),
                    None => (None, None, None, None),
                };
                // #984: the top-level carrier declares the format for any
                // class. It must agree with the `nfs` block when both are
                // present; the runtime's open then normalises it through the
                // same shared helper.
                if let Some(declared) = disk.image_type.as_deref() {
                    let declared = normalize_declared_image_type_field(declared)?;
                    if let Some(block) = image_type.as_deref() {
                        let block = normalize_declared_image_type_field(block)?;
                        if declared != block {
                            return Err(ChvError::InvalidArgument {
                                field: "image_type".to_owned(),
                                reason: format!(
                                    "'{declared}' does not match nfs.image_type '{block}'"
                                ),
                            });
                        }
                    }
                    image_type = Some(declared.to_string());
                }
                Ok(StorageAttachmentRef {
                    attachment_id: legacy_storage_attachment_id(&disk.volume_id),
                    storage_ref: disk.volume_id,
                    read_only: disk.read_only,
                    size_bytes: disk.size_bytes,
                    // #379 PR 2 (A7 producer): the per-disk stord backend
                    // class from the CP's VM spec rides the Core definition so
                    // the executor's volume opens dispatch with it — absent
                    // stays absent (the runtime's node-level "local" default),
                    // never materialized.
                    backend_class: disk.backend_class,
                    nfs_mount_path,
                    nfs_fsid,
                    image_type,
                    migratable,
                    // E07.2d: O_DIRECT is a data-integrity requirement, so it
                    // is carried rather than refused; absent stays absent
                    // (the executor's historical buffered open).
                    direct: disk.direct,
                    // Create definitions never carry an explicit attach
                    // locator: the runtime derives the class/VM-dir path.
                    locator: None,
                    // The legacy seed path is per-VM and applies to the boot
                    // disk only — a deliberate divergence from the legacy
                    // reconcile loop, which would seed every absent disk from
                    // the same image; existing (already-provisioned) volumes
                    // skip seeding in stord either way.
                    seed_from: if index == 0 {
                        seed_path.map(str::to_string)
                    } else {
                        None
                    },
                    qos: chv_hypervisor_api::DiskQos::validated_option(disk.qos).map_err(
                        |reason| ChvError::InvalidArgument {
                            field: "qos".to_owned(),
                            reason,
                        },
                    )?,
                })
            })
            .collect::<Result<Vec<_>, ChvError>>()?,
        networks: spec
            .nics
            .into_iter()
            .map(|nic| {
                let addressing =
                    if nic.ip_address.is_empty() && nic.cidr.is_empty() && nic.gateway.is_empty() {
                        None
                    } else {
                        Some(NicAddressing {
                            ip_address: nic.ip_address,
                            cidr: nic.cidr,
                            gateway: nic.gateway,
                        })
                    };
                NetworkAttachmentRef {
                    attachment_id: nic
                        .attachment_id
                        .unwrap_or_else(|| legacy_network_attachment_id(vm_id, &nic.network_id)),
                    network_ref: nic.network_id,
                    mac_address: Some(nic.mac_address),
                    addressing,
                    // Normalize a blank snapshot to None, matching the
                    // serde TryFrom path — the durable definition never
                    // carries Some("") sentinels. (Empty ARRAYS ride
                    // through; the executor's attach path resolves
                    // those to the DP4 baseline, #355 PR 3.)
                    firewall_policy_json: nic.firewall_policy_json.filter(|p| !p.trim().is_empty()),
                    l2: {
                        let l2 = NetworkAttachmentL2 {
                            vlan_id: nic.vlan_id,
                            uplink_iface: nic.uplink_iface,
                            l2_segment_id: nic.l2_segment_id,
                            mtu: nic.mtu,
                            dhcp_mode: nic.dhcp_mode,
                            migratable: nic.migratable.unwrap_or(false),
                            role: nic.role,
                        };
                        // All-absent (including a bare `migratable: Some(false)`)
                        // is the historical topology; normalizing keeps the
                        // serialized definition byte-identical.
                        NetworkAttachmentL2::normalize(l2)
                    },
                }
            })
            .collect(),
        requested_power_state,
        observed_power_state: ObservedPowerState::Unknown,
        resource_version: ResourceVersion::ONE,
        cloud_init_userdata: spec.cloud_init_userdata,
        hypervisor_tuning,
        vsock,
        platform,
        balloon,
        media: spec.media,
        boot_order: spec.boot_order,
    };
    definition.validate()?;
    Ok(definition)
}

/// Convert the explicit proto attachment carrier into the validated Core
/// network attachment model. Optional L2 strings normalize blank/whitespace to
/// `None`. `mac_address` matches the control-plane converter exactly: `None`
/// and the empty string mean absent, while any other value (including
/// whitespace-only) is validated verbatim via `canonical_mac_address` with no
/// trimming, so uppercase hex normalizes to lowercase and surrounding
/// whitespace/malformed values fail closed. `attachment.validate()` enforces
/// the Core invariants once converted.
pub fn network_attachment_from_proto(
    attachment: proto::NetworkAttachmentSpec,
) -> Result<NetworkAttachmentRef, ChvError> {
    let normalize_string = |value: Option<String>| {
        value.and_then(|value| (!value.trim().is_empty()).then(|| value.trim().to_string()))
    };
    let addressing = attachment.addressing.map(|addressing| NicAddressing {
        ip_address: addressing.ip_address.trim().to_string(),
        cidr: addressing.cidr.trim().to_string(),
        gateway: addressing.gateway.trim().to_string(),
    });
    let l2 = attachment.l2.and_then(|l2| {
        NetworkAttachmentL2 {
            vlan_id: l2.vlan_id,
            uplink_iface: normalize_string(l2.uplink_iface),
            l2_segment_id: normalize_string(l2.l2_segment_id),
            mtu: l2.mtu,
            dhcp_mode: normalize_string(l2.dhcp_mode),
            migratable: l2.migratable,
            role: normalize_string(l2.role),
        }
        .normalize()
    });
    let converted = NetworkAttachmentRef {
        attachment_id: attachment.attachment_id.trim().to_string(),
        network_ref: attachment.network_ref.trim().to_string(),
        mac_address: match attachment.mac_address {
            // An empty string preserves the historical "absent" carrier; any
            // non-empty value is validated verbatim (no trimming), matching
            // the control-plane converter exactly.
            Some(mac) if mac.is_empty() => None,
            Some(mac) => Some(canonical_mac_address(&mac, "network.mac_address")?),
            None => None,
        },
        addressing,
        firewall_policy_json: attachment
            .firewall_policy_json
            .and_then(|policy| (!policy.trim().is_empty()).then_some(policy)),
        l2,
    };
    converted.validate()?;
    Ok(converted)
}

/// Parses a legacy desired-state generation string. Shared by the direct
/// mutation adapter and the desired-state dispatch shim so both boundaries
/// enforce one canonical form: a positive decimal integer with no leading
/// zeros, sign, or other non-canonical decoration.
pub(crate) fn parse_generation(raw: &str) -> Result<u64, ChvError> {
    let value = raw.parse::<u64>().map_err(|_| ChvError::InvalidArgument {
        field: "desired_state_version".to_owned(),
        reason: "must be a canonical positive decimal integer".to_owned(),
    })?;
    if value == 0 || value.to_string() != raw {
        return invalid(
            "desired_state_version",
            "must be a canonical positive decimal integer",
        );
    }
    Ok(value)
}

fn reject_force(force: bool, operation: &str) -> Result<(), ChvError> {
    if force {
        return unsupported(&format!("forced {operation}"));
    }
    Ok(())
}

fn require_non_empty(field: &str, value: &str) -> Result<(), ChvError> {
    if value.trim().is_empty() {
        return invalid(field, "must not be empty");
    }
    Ok(())
}

/// Parse and validate additive proto restore options (#1259).
///
/// Unknown enum values and invalid `prefault=true` + `OnDemand` combinations
/// fail closed as InvalidArgument before any journal/runtime side effect.
pub(crate) fn restore_options_from_proto(
    prefault: Option<bool>,
    memory_restore_mode: i32,
) -> Result<chv_common::restore_options::RestoreOptions, ChvError> {
    let memory_restore_mode = match proto::MemoryRestoreMode::try_from(memory_restore_mode) {
        Ok(proto::MemoryRestoreMode::Unspecified) => None,
        Ok(proto::MemoryRestoreMode::Copy) => {
            Some(chv_common::restore_options::MemoryRestoreMode::Copy)
        }
        Ok(proto::MemoryRestoreMode::Ondemand) => {
            Some(chv_common::restore_options::MemoryRestoreMode::OnDemand)
        }
        Err(_) => {
            return invalid(
                "memory_restore_mode",
                &format!("unknown memory_restore_mode enum value {memory_restore_mode}"),
            )
        }
    };
    let options = chv_common::restore_options::RestoreOptions {
        prefault,
        memory_restore_mode,
    };
    options
        .validate()
        .map_err(|error| ChvError::InvalidArgument {
            field: error.field.to_string(),
            reason: error.reason,
        })?;
    Ok(options)
}

fn invalid_config(field: &str, reason: String) -> ChvError {
    ChvError::InvalidArgument {
        field: field.to_owned(),
        reason,
    }
}

fn invalid<T>(field: &str, reason: &str) -> Result<T, ChvError> {
    Err(ChvError::InvalidArgument {
        field: field.to_owned(),
        reason: reason.to_owned(),
    })
}

/// Validate a Core-managed VM snapshot restore path before journaling.
///
/// Mirrors the Core operations/control-plane admission rule: the final
/// filename must be a strict safe ASCII identifier, a relative path must be a
/// single normal component, and an absolute path is structurally admitted only
/// because the runtime confines its canonical parent under the VM snapshot
/// root. Parent traversal, prefixes, dot segments, NUL bytes, trailing slashes,
/// malformed separators, and non-UTF-8 components are refused.
fn validate_restore_snapshot_path(snapshot_path: &str) -> Result<(), ChvError> {
    if snapshot_path.is_empty() {
        return invalid("snapshot_path", "must not be empty");
    }
    if snapshot_path.len() > 4096 {
        return invalid("snapshot_path", "must be at most 4096 bytes");
    }
    if snapshot_path.contains('\0') {
        return invalid("snapshot_path", "must not contain NUL bytes");
    }
    if snapshot_path.contains('\\') {
        return invalid("snapshot_path", "must not contain backslash separators");
    }
    if snapshot_path.ends_with('/') {
        return invalid("snapshot_path", "must not end with a slash");
    }
    let path = Path::new(snapshot_path);
    let absolute = path.is_absolute();
    for (index, segment) in snapshot_path.split('/').enumerate() {
        if absolute && index == 0 && segment.is_empty() {
            continue;
        }
        if segment.is_empty() || segment == "." || segment == ".." {
            return invalid(
                "snapshot_path",
                "must contain only non-empty non-dot path components",
            );
        }
    }
    let mut normal_components = 0usize;
    for component in path.components() {
        match component {
            Component::Prefix(_) => {
                return invalid("snapshot_path", "must not contain a path prefix");
            }
            Component::ParentDir => {
                return invalid("snapshot_path", "must not contain '..'");
            }
            Component::CurDir => {
                return invalid("snapshot_path", "must not contain '.' components");
            }
            Component::RootDir => {
                if !absolute {
                    return invalid("snapshot_path", "root component is inconsistent");
                }
            }
            Component::Normal(part) => {
                let Some(part) = part.to_str() else {
                    return invalid("snapshot_path", "must be valid UTF-8");
                };
                if part.is_empty() || part == "." || part == ".." {
                    return invalid("snapshot_path", "must contain only normal components");
                }
                normal_components += 1;
            }
        }
    }
    if normal_components == 0 {
        return invalid("snapshot_path", "must name a snapshot directory");
    }
    if !absolute && normal_components != 1 {
        return invalid(
            "snapshot_path",
            "relative snapshot_path must be a single directory name",
        );
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| ChvError::InvalidArgument {
            field: "snapshot_path".to_owned(),
            reason: "must end in a snapshot directory name".to_owned(),
        })?;
    if file_name.is_empty() || file_name == "." || file_name == ".." {
        return invalid(
            "snapshot_path",
            "final filename must be a safe ASCII identifier",
        );
    }
    if !chv_common::is_safe_id(file_name) {
        return invalid(
            "snapshot_path",
            "final filename must be a safe ASCII identifier (letters, digits, '.', '_', '-'; no '..')",
        );
    }
    Ok(())
}

/// Normalise a declared image format through the one shared helper (#984).
/// An unknown token is a typed refusal, never a silent fallback to raw.
fn normalize_declared_image_type_field(raw: &str) -> Result<&'static str, ChvError> {
    chv_hypervisor_api::resources::normalize_declared_image_type(raw).map_err(|reason| {
        ChvError::InvalidArgument {
            field: "image_type".to_owned(),
            reason,
        }
    })
}

fn unsupported<T>(feature: &str) -> Result<T, ChvError> {
    Err(ChvError::InvalidArgument {
        field: "legacy_vm_mutation".to_owned(),
        reason: format!("cannot losslessly map unsupported field: {feature}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::NfsVolumeSpec;
    use crate::{DiskSpec, NicSpec};
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use cellhv_core_api::router;
    use cellhv_core_operations::{Acceptance, AuthorityActor, OperationService};
    use cellhv_core_types::{HostId, HostIdentity};
    use http_body_util::BodyExt;
    use std::os::unix::fs::PermissionsExt;
    use tower::ServiceExt;

    fn meta() -> LegacyRequestMeta {
        LegacyRequestMeta {
            operation_id: "op-42".to_owned(),
            requested_by: "controller-a".to_owned(),
            target_node_id: "node-a".to_owned(),
            desired_state_version: "7".to_owned(),
            request_unix_ms: 1_700_000_000_000,
        }
    }

    fn version(value: u64) -> ResourceVersion {
        ResourceVersion::new(value).unwrap()
    }

    fn minimal_spec() -> VmSpec {
        VmSpec {
            name: "guest".to_owned(),
            display_name: None,
            description: None,
            labels: None,
            cpus: 2,
            memory_bytes: 1024,
            topology: None,
            core_scheduling: None,
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            profile: None,
            kernel_path: "/kernel".to_owned(),
            firmware_path: Some("/firmware".to_owned()),
            boot_mode: None,
            boot_set_digest: None,
            cmdline: None,
            firmware_artifact: None,
            disk_seed_path: None,
            disks: vec![],
            nics: vec![],
            media: vec![],
            boot_order: vec![],
            desired_state: "Stopped".to_owned(),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform: None,
            balloon: None,
        }
    }

    #[test]
    fn create_carries_direct_and_the_nfs_export_identity_into_the_core_definition() {
        // E07: the Core definition models the `nfs` export identity and the
        // O_DIRECT intent, so a `direct=true` migratable disk converts
        // instead of being refused, and every field reaches the journal.
        let mut create_meta = meta();
        create_meta.desired_state_version = "1".into();
        let mut spec = minimal_spec();
        spec.disks.push(DiskSpec {
            volume_id: "volume-a".into(),
            read_only: false,
            size_bytes: Some(10_737_418_240),
            backend_class: Some("nfs".into()),
            image_type: None,
            nfs: Some(NfsVolumeSpec {
                mount_path: "/mnt/chv-shared".into(),
                fsid: "0x5f3a1c2b0000000a".into(),
                image_type: "raw".into(),
                migratable: true,
            }),
            direct: Some(true),
            lease_purpose: None,
            attachment_id: None,
            qos: None,
        });
        // A later, non-`nfs` disk keeps the absent-identity/buffered shape.
        spec.disks.push(DiskSpec {
            volume_id: "volume-b".into(),
            read_only: false,
            size_bytes: None,
            backend_class: None,
            image_type: None,
            nfs: None,
            direct: None,
            lease_purpose: None,
            attachment_id: None,
            qos: None,
        });
        let result = adapt_legacy_vm_mutation(
            &create_meta,
            "node-a",
            LegacyVmMutation::Create {
                vm_id: "vm-a".into(),
                spec: Box::new(spec),
            },
            version(1),
        )
        .expect("a direct nfs disk is now carryable by the Core definition");
        let MutationCommand::CreateVm { definition } = result.submission.command else {
            panic!("expected create command")
        };
        let nfs_disk = &definition.storage[0];
        assert_eq!(nfs_disk.backend_class.as_deref(), Some("nfs"));
        assert_eq!(nfs_disk.nfs_mount_path.as_deref(), Some("/mnt/chv-shared"));
        assert_eq!(nfs_disk.nfs_fsid.as_deref(), Some("0x5f3a1c2b0000000a"));
        assert_eq!(nfs_disk.image_type.as_deref(), Some("raw"));
        assert_eq!(nfs_disk.migratable, Some(true));
        assert_eq!(nfs_disk.direct, Some(true));
        // Round-trips through the serde contract (the try_from raw struct).
        let encoded = serde_json::to_string(nfs_disk).unwrap();
        let decoded: StorageAttachmentRef = serde_json::from_str(&encoded).unwrap();
        assert_eq!(&decoded, nfs_disk);

        let plain_disk = &definition.storage[1];
        assert_eq!(plain_disk.nfs_mount_path, None);
        assert_eq!(plain_disk.nfs_fsid, None);
        assert_eq!(plain_disk.image_type, None);
        assert_eq!(plain_disk.migratable, None);
        assert_eq!(plain_disk.direct, None);
    }

    #[test]
    fn lifecycle_mapping_has_deterministic_scope_and_key() {
        let first = adapt_legacy_vm_mutation(
            &meta(),
            "node-a",
            LegacyVmMutation::Start {
                vm_id: "vm-a".into(),
            },
            version(3),
        )
        .unwrap();
        let second = adapt_legacy_vm_mutation(
            &meta(),
            "node-a",
            LegacyVmMutation::Start {
                vm_id: "vm-a".into(),
            },
            version(3),
        )
        .unwrap();
        assert_eq!(first, second);
        assert_eq!(
            first.submission.idempotency_scope,
            "control-plane-node.v1/node/6:node-a/vm/4:vm-a"
        );
        assert_eq!(
            first.submission.idempotency_key.as_str(),
            "operation/5:op-42/generation/1:7"
        );
        assert_eq!(
            first.submission.metadata,
            OperationRequestMetadata {
                requested_by: "controller-a".to_owned(),
                external_operation_id: "op-42".to_owned(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: Some(7),
            }
        );
    }

    #[test]
    fn pause_and_resume_map_to_core_vm_mutations() {
        for (mutation, expected_kind) in [
            (
                LegacyVmMutation::Pause {
                    vm_id: "vm-a".into(),
                },
                cellhv_core_types::OperationKind::PauseVm,
            ),
            (
                LegacyVmMutation::Resume {
                    vm_id: "vm-a".into(),
                },
                cellhv_core_types::OperationKind::ResumeVm,
            ),
        ] {
            let intent = adapt_legacy_vm_mutation(&meta(), "node-a", mutation, version(3)).unwrap();
            assert_eq!(intent.submission.command.kind(), expected_kind);
            assert_eq!(
                intent.submission.command.vm_id(),
                Some(&VmId::new("vm-a").unwrap())
            );
            assert_eq!(intent.submission.expected_vm_version, Some(version(3)));
            assert_eq!(intent.submission.metadata.legacy_generation, Some(7));
        }
    }

    #[test]
    fn inject_nmi_maps_to_journal_only_core_vm_mutation() {
        let intent = adapt_legacy_vm_mutation(
            &meta(),
            "node-a",
            LegacyVmMutation::InjectNmi {
                vm_id: "vm-a".into(),
            },
            version(3),
        )
        .unwrap();
        assert_eq!(
            intent.submission.command,
            MutationCommand::InjectNmiVm {
                vm_id: VmId::new("vm-a").unwrap(),
            }
        );
        assert_eq!(
            intent.submission.command.kind(),
            cellhv_core_types::OperationKind::InjectNmiVm
        );
        assert_eq!(
            intent.submission.command.vm_id(),
            Some(&VmId::new("vm-a").unwrap())
        );
        assert_eq!(intent.submission.expected_vm_version, Some(version(3)));
        assert_eq!(intent.submission.metadata.legacy_generation, Some(7));
        assert_eq!(
            intent.submission.idempotency_scope,
            "control-plane-node.v1/node/6:node-a/vm/4:vm-a"
        );
        assert_eq!(
            intent.submission.idempotency_key.as_str(),
            "operation/5:op-42/generation/1:7"
        );

        let invalid = adapt_legacy_vm_mutation(
            &meta(),
            "node-a",
            LegacyVmMutation::InjectNmi {
                vm_id: "../escape".into(),
            },
            version(3),
        );
        assert!(invalid.is_err(), "unsafe vm id must be rejected");
    }

    #[test]
    fn create_accepts_paused_desired_state() {
        let mut create_meta = meta();
        create_meta.desired_state_version = "1".into();
        let mut spec = minimal_spec();
        spec.desired_state = "Paused".into();
        let intent = adapt_legacy_vm_mutation(
            &create_meta,
            "node-a",
            LegacyVmMutation::Create {
                vm_id: "vm-a".into(),
                spec: Box::new(spec),
            },
            version(1),
        )
        .expect("Paused is a Core-modeled requested power state");
        let MutationCommand::CreateVm { definition } = intent.submission.command else {
            panic!("expected create command")
        };
        assert_eq!(
            definition.requested_power_state,
            RequestedPowerState::Paused
        );
    }

    #[test]
    fn create_maps_the_lossless_subset() {
        let result = adapt_legacy_vm_mutation(
            &meta(),
            "node-a",
            LegacyVmMutation::Create {
                vm_id: "vm-a".into(),
                spec: Box::new(minimal_spec()),
            },
            version(1),
        )
        .unwrap();
        let MutationCommand::CreateVm { definition } = result.submission.command else {
            panic!("expected create command")
        };
        assert_eq!(definition.boot.firmware.as_deref(), Some("/firmware"));
        assert_eq!(
            definition.requested_power_state,
            RequestedPowerState::Stopped
        );
        assert_eq!(definition.observed_power_state, ObservedPowerState::Unknown);
        assert_eq!(definition.resource_version, version(1));
        assert_eq!(result.version.desired_generation, 7);
        assert_eq!(result.requested_by, "controller-a");
        assert_eq!(result.external_operation_id, "op-42");
    }

    #[test]
    fn rejects_non_numeric_generation_and_target_mismatch() {
        let mut invalid_meta = meta();
        invalid_meta.desired_state_version = "latest".into();
        assert!(adapt_legacy_vm_mutation(
            &invalid_meta,
            "node-a",
            LegacyVmMutation::Start {
                vm_id: "vm-a".into()
            },
            version(3)
        )
        .is_err());
        assert!(adapt_legacy_vm_mutation(
            &meta(),
            "node-b",
            LegacyVmMutation::Start {
                vm_id: "vm-a".into()
            },
            version(3)
        )
        .is_err());
    }

    #[test]
    fn rejects_fields_that_core_cannot_preserve() {
        for mutation in [
            LegacyVmMutation::Stop {
                vm_id: "vm-a".into(),
                force: true,
            },
            LegacyVmMutation::Delete {
                vm_id: "vm-a".into(),
                force: true,
            },
        ] {
            assert!(adapt_legacy_vm_mutation(&meta(), "node-a", mutation, version(3)).is_err());
        }
        // Tap configuration is runtime-owned: still rejected explicitly
        // rather than silently dropped.
        let mut create_meta = meta();
        create_meta.desired_state_version = "1".into();
        let mut spec = minimal_spec();
        spec.nics.push(NicSpec {
            network_id: "network-a".into(),
            attachment_id: None,
            mac_address: "02:00:00:00:00:01".into(),
            ip_address: String::new(),
            tap_name: "tap-leftover".into(),
            cidr: String::new(),
            gateway: String::new(),
            firewall_policy_json: None,
            vlan_id: None,
            uplink_iface: None,
            l2_segment_id: None,
            mtu: None,
            dhcp_mode: None,
            migratable: None,
            role: None,
        });
        assert!(adapt_legacy_vm_mutation(
            &create_meta,
            "node-a",
            LegacyVmMutation::Create {
                vm_id: "vm-a".into(),
                spec: Box::new(spec)
            },
            version(1)
        )
        .is_err());
    }

    #[test]
    fn create_translates_the_full_legacy_spec_shape() {
        // The BFF's build_agent_vm_spec always emits disk sizes, control-plane
        // NIC addressing, and merged hypervisor overrides; all of it is
        // modeled in VmDefinition now and must translate losslessly.
        // (#355: the network's firewall policy snapshot rides the same
        // path — verify it below.)
        let mut create_meta = meta();
        create_meta.desired_state_version = "1".into();
        let mut spec = minimal_spec();
        spec.disk_seed_path = Some("/var/lib/chv/images/ubuntu.img".into());
        spec.disks.push(DiskSpec {
            volume_id: "volume-a".into(),
            read_only: false,
            size_bytes: Some(10_737_418_240),
            backend_class: None,
            image_type: None,
            nfs: None,
            direct: None,
            lease_purpose: None,
            attachment_id: None,
            qos: None,
        });
        // #379 PR 2 (A7 producer): a class-carrying disk (the shape the
        // CP's AgentDiskSpec emits once a volume has a storage class)
        // must translate onto the Core definition.
        spec.disks.push(DiskSpec {
            volume_id: "volume-b".into(),
            read_only: true,
            size_bytes: None,
            backend_class: Some("lvm".into()),
            image_type: None,
            nfs: None,
            direct: None,
            lease_purpose: None,
            attachment_id: None,
            qos: None,
        });
        spec.nics.push(NicSpec {
            network_id: "network-a".into(),
            attachment_id: None,
            mac_address: "02:00:00:00:00:01".into(),
            ip_address: "10.200.0.47".into(),
            tap_name: String::new(),
            cidr: "10.200.0.0/24".into(),
            gateway: "10.200.0.1".into(),
            firewall_policy_json: Some(
                r#"[{"direction":"inbound","action":"accept","protocol":"icmp"}]"#.into(),
            ),
            vlan_id: None,
            uplink_iface: None,
            l2_segment_id: None,
            mtu: None,
            dhcp_mode: None,
            migratable: None,
            role: None,
        });
        spec.cloud_init_userdata = Some("#cloud-config".into());
        spec.hypervisor_overrides = Some(chv_common::hypervisor::HypervisorOverrides {
            cpu_nested: Some(true),
            rng_src: Some("/dev/hwrng".into()),
            ..Default::default()
        });
        let result = adapt_legacy_vm_mutation(
            &create_meta,
            "node-a",
            LegacyVmMutation::Create {
                vm_id: "vm-a".into(),
                spec: Box::new(spec),
            },
            version(1),
        )
        .unwrap();
        let MutationCommand::CreateVm { definition } = result.submission.command else {
            panic!("expected create command")
        };
        assert_eq!(
            definition.boot.initial_disk.as_deref(),
            Some("/var/lib/chv/images/ubuntu.img")
        );
        assert_eq!(definition.storage[0].size_bytes, Some(10_737_418_240));
        assert_eq!(
            definition.storage[0].seed_from.as_deref(),
            Some("/var/lib/chv/images/ubuntu.img")
        );
        assert_eq!(
            definition.storage[0].backend_class, None,
            "an absent class must stay absent on the definition (never materialized)"
        );
        assert_eq!(
            definition.storage[1].backend_class.as_deref(),
            Some("lvm"),
            "the disk's backend class must ride the Core definition (#379 PR 2)"
        );
        let addressing = definition.networks[0]
            .addressing
            .as_ref()
            .expect("addressing must be carried");
        assert_eq!(addressing.ip_address, "10.200.0.47");
        assert_eq!(addressing.cidr, "10.200.0.0/24");
        assert_eq!(addressing.gateway, "10.200.0.1");
        assert_eq!(
            definition.networks[0].firewall_policy_json.as_deref(),
            Some(r#"[{"direction":"inbound","action":"accept","protocol":"icmp"}]"#),
            "the firewall policy snapshot must reach the Core definition (#355)"
        );
        assert_eq!(
            definition.cloud_init_userdata.as_deref(),
            Some("#cloud-config")
        );
        let tuning = definition
            .hypervisor_tuning
            .as_ref()
            .expect("tuning must be carried");
        assert_eq!(tuning.cpu_nested, Some(true));
        assert_eq!(tuning.rng_src.as_deref(), Some("/dev/hwrng"));
    }

    #[test]
    fn create_normalizes_an_empty_seed_path_to_absent() {
        // An empty (or whitespace) seed path is semantically absent — the
        // executor treats it that way, and the durable definition must not
        // carry Some("") sentinel values.
        let mut create_meta = meta();
        create_meta.desired_state_version = "1".into();
        let mut spec = minimal_spec();
        spec.disk_seed_path = Some("   ".to_owned());
        spec.disks.push(DiskSpec {
            volume_id: "volume-a".into(),
            read_only: false,
            size_bytes: None,
            backend_class: None,
            image_type: None,
            nfs: None,
            direct: None,
            lease_purpose: None,
            attachment_id: None,
            qos: None,
        });
        let result = adapt_legacy_vm_mutation(
            &create_meta,
            "node-a",
            LegacyVmMutation::Create {
                vm_id: "vm-a".into(),
                spec: Box::new(spec),
            },
            version(1),
        )
        .unwrap();
        let MutationCommand::CreateVm { definition } = result.submission.command else {
            panic!("expected create command")
        };
        assert_eq!(definition.boot.initial_disk, None);
        assert_eq!(definition.storage[0].seed_from, None);
    }

    #[test]
    fn hypervisor_tuning_parity_with_legacy_surface() {
        // Fully populated on BOTH sides so the compiler forces this fixture
        // to grow whenever either struct gains a field. The total check is
        // the JSON-equality assertion below: both structs share field names
        // and 1:1 types, so a faithful translation reproduces the input
        // object exactly — any dropped, added, or swapped field breaks it.
        // The alternating/distinctive values additionally make the first
        // diverging field identifiable in the assertion diff.
        let overrides = chv_common::hypervisor::HypervisorOverrides {
            cpu_nested: Some(true),
            cpu_amx: Some(false),
            cpu_kvm_hyperv: Some(true),
            memory_mergeable: Some(false),
            memory_hugepages: Some(true),
            memory_hugepage_size_bytes: Some(2_097_152),
            memory_shared: Some(false),
            memory_prefault: Some(true),
            iommu: Some(false),
            rng_src: Some("/dev/hwrng".to_string()),
            watchdog: Some(true),
            landlock_enable: Some(false),
            serial_mode: Some("Null".to_string()),
            console_mode: Some("Pty".to_string()),
            pvpanic: Some(true),
            tpm_type: Some("swtpm".to_string()),
            tpm_socket_path: Some("/run/tpm.sock".to_string()),
        };
        let tuning = tuning_from_legacy(overrides.clone());
        assert_eq!(
            serde_json::to_value(&tuning).unwrap(),
            serde_json::to_value(&overrides).unwrap(),
            "tuning_from_legacy must reproduce the legacy object field for field"
        );
        // And the empty surface stays empty.
        assert_eq!(
            tuning_from_legacy(chv_common::hypervisor::HypervisorOverrides::default()),
            HypervisorTuning::default()
        );
        // Spot fields keep their readable failure messages.
        assert_eq!(tuning.cpu_nested, Some(true));
        assert_eq!(tuning.cpu_amx, Some(false));
        assert_eq!(tuning.rng_src.as_deref(), Some("/dev/hwrng"));
        assert_eq!(tuning.serial_mode.as_deref(), Some("Null"));
        assert_eq!(tuning.console_mode.as_deref(), Some("Pty"));
        assert_eq!(tuning.tpm_socket_path.as_deref(), Some("/run/tpm.sock"));
    }

    #[test]
    fn vsock_opt_in_maps_to_the_core_mirror() {
        // G5 parity pin: the legacy spec's opt-in marker reaches the
        // durable Core definition verbatim — Some({enabled: true})
        // carries across, and None (every pre-G5 spec) stays None. The
        // adapter never invents a device and never drops one; the Core
        // validator owns the enabled:false double-negative rejection.
        let mut spec = minimal_spec();
        spec.vsock = Some(crate::spec::VsockSpec { enabled: true });
        let definition = convert_create_spec("vm-vsock", spec).expect("conversion");
        assert_eq!(definition.vsock, Some(VsockDeviceSpec { enabled: true }));

        let definition = convert_create_spec("vm-plain", minimal_spec()).expect("conversion");
        assert_eq!(definition.vsock, None);
    }

    #[test]
    fn platform_identity_maps_to_the_core_mirror_and_is_validated() {
        let uuid = "550e8400-e29b-41d4-a716-446655440000";
        let mut spec = minimal_spec();
        spec.platform = Some(cellhv_core_types::PlatformIdentity::new(uuid));
        let definition = convert_create_spec("vm-platform", spec.clone()).expect("valid platform");
        assert_eq!(
            definition.platform,
            Some(cellhv_core_types::PlatformIdentity::new(uuid))
        );
        assert!(
            serde_json::to_value(&definition).unwrap()["platform"]
                .get("oem_strings")
                .is_none(),
            "empty OEM strings stay omitted"
        );

        let mut with_oem = minimal_spec();
        with_oem.platform = Some(cellhv_core_types::PlatformIdentity {
            uuid: uuid.to_string(),
            oem_strings: vec!["asset-01".to_string()],
        });
        let definition = convert_create_spec("vm-platform-oem", with_oem)
            .expect("valid platform with OEM string");
        assert_eq!(
            definition.platform.unwrap().oem_strings,
            vec!["asset-01".to_string()]
        );

        let mut invalid_uuid = minimal_spec();
        invalid_uuid.platform = Some(cellhv_core_types::PlatformIdentity::new(
            "550E8400-E29B-41D4-A716-446655440000",
        ));
        assert!(matches!(
            convert_create_spec("vm-platform", invalid_uuid),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "platform"
        ));

        let mut invalid_oem = minimal_spec();
        invalid_oem.platform = Some(cellhv_core_types::PlatformIdentity {
            uuid: uuid.to_string(),
            oem_strings: vec!["bad\nvalue".to_string()],
        });
        assert!(matches!(
            convert_create_spec("vm-platform", invalid_oem),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "platform"
        ));

        // The legacy spec boundary refuses the same malformed identity.
        let mut invalid_spec = minimal_spec();
        invalid_spec.platform = Some(cellhv_core_types::PlatformIdentity::new("not-a-uuid"));
        assert!(matches!(
            invalid_spec.validate(),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "platform"
        ));
    }

    #[test]
    fn update_platform_identity_is_one_time_and_immutable() {
        let uuid = "550e8400-e29b-41d4-a716-446655440000";
        let other = "6ba7b810-9dad-41d1-80b4-00c04fd430c8";
        let current = current_definition();
        assert_eq!(current.platform, None);

        let mut assign_spec = minimal_spec();
        assign_spec.platform = Some(cellhv_core_types::PlatformIdentity::new(uuid));
        let assigned = adapt_legacy_vm_update(
            &meta(),
            "node-a",
            "vm-a",
            assign_spec.clone(),
            &current,
            version(1),
        )
        .expect("None -> Some must be accepted");
        let MutationCommand::UpdateVm { definition, .. } = &assigned.submission.command else {
            panic!("expected update command")
        };
        assert_eq!(
            definition.platform,
            Some(cellhv_core_types::PlatformIdentity::new(uuid))
        );

        // Same identity on a later update remains accepted and stable.
        let same = adapt_legacy_vm_update(
            &meta(),
            "node-a",
            "vm-a",
            assign_spec,
            definition,
            version(2),
        )
        .expect("unchanged identity must stay accepted");
        let MutationCommand::UpdateVm {
            definition: same_def,
            ..
        } = &same.submission.command
        else {
            panic!("expected update command")
        };
        assert_eq!(
            same_def.platform,
            Some(cellhv_core_types::PlatformIdentity::new(uuid))
        );

        // Once assigned, removal and drift are rejected.
        let no_platform = adapt_legacy_vm_update(
            &meta(),
            "node-a",
            "vm-a",
            minimal_spec(),
            definition,
            version(2),
        )
        .expect_err("removal must be refused");
        assert!(matches!(
            no_platform,
            ChvError::InvalidArgument { ref field, .. } if field == "platform"
        ));

        let mut drift_spec = minimal_spec();
        drift_spec.platform = Some(cellhv_core_types::PlatformIdentity::new(other));
        let drift = adapt_legacy_vm_update(
            &meta(),
            "node-a",
            "vm-a",
            drift_spec,
            definition,
            version(2),
        )
        .expect_err("drift must be refused");
        assert!(matches!(
            drift,
            ChvError::InvalidArgument { ref field, .. } if field == "platform"
        ));
    }

    #[test]
    fn core_tuning_validation_matches_the_legacy_boundary_rules() {
        // Rule parity: every hypervisor-override value the legacy spec
        // boundary accepts or rejects must get the same verdict from the
        // Core mirror's validation (VmDefinition::validate calls it at every
        // Core boundary — direct submissions, journal replays, migrations).
        // chv-agent-core can see both rule sets; cellhv-core-types cannot
        // (it must stay independent of the legacy surface), so the parity
        // is pinned HERE.
        let cases = [
            // Invalid on both sides.
            chv_common::hypervisor::HypervisorOverrides {
                rng_src: Some(String::new()),
                ..Default::default()
            },
            chv_common::hypervisor::HypervisorOverrides {
                rng_src: Some("relative/path".to_string()),
                ..Default::default()
            },
            chv_common::hypervisor::HypervisorOverrides {
                serial_mode: Some("Hero".to_string()),
                ..Default::default()
            },
            chv_common::hypervisor::HypervisorOverrides {
                console_mode: Some("Hero".to_string()),
                ..Default::default()
            },
            chv_common::hypervisor::HypervisorOverrides {
                tpm_type: Some("tpm2".to_string()),
                ..Default::default()
            },
            chv_common::hypervisor::HypervisorOverrides {
                tpm_socket_path: Some("/run/tpm.sock".to_string()),
                ..Default::default()
            },
            // Valid on both sides.
            chv_common::hypervisor::HypervisorOverrides::default(),
            chv_common::hypervisor::HypervisorOverrides {
                rng_src: Some("/dev/hwrng".to_string()),
                serial_mode: Some("Null".to_string()),
                console_mode: Some("Pty".to_string()),
                tpm_type: Some("swtpm".to_string()),
                tpm_socket_path: Some("/run/tpm.sock".to_string()),
                cpu_nested: Some(true),
                ..Default::default()
            },
        ];
        for (index, case) in cases.into_iter().enumerate() {
            let mut spec = minimal_spec();
            spec.hypervisor_overrides = Some(case.clone());
            let legacy_verdict = spec.validate().is_ok();
            let core_verdict = tuning_from_legacy(case).validate().is_ok();
            assert_eq!(
                legacy_verdict, core_verdict,
                "case {index}: legacy boundary says {legacy_verdict}, Core mirror says {core_verdict}"
            );
        }
    }

    #[test]
    fn volume_snapshot_maps_to_a_volume_subject_core_command() {
        let intent = adapt_legacy_volume_mutation(
            &meta(),
            "node-a",
            LegacyVolumeMutation::Snapshot {
                volume_id: "vol-a".into(),
                snapshot_name: "snap-1".into(),
            },
        )
        .expect("volume snapshot must translate");

        let volume_id = cellhv_core_types::VolumeId::new("vol-a").unwrap();
        let expected = MutationCommand::SnapshotVolume {
            volume_id: volume_id.clone(),
            snapshot_name: "snap-1".into(),
            // The caller's desired generation is the source generation; the
            // single-writer lock is the effective execution fence.
            source_generation: version(7),
        };
        assert_eq!(intent.submission.command, expected);
        assert_eq!(
            intent.submission.command.subject(),
            cellhv_core_types::OperationSubject::Volume(volume_id.clone())
        );
        assert_eq!(
            intent.submission.expected_vm_version, None,
            "volume commands are not VM-version gated"
        );
        assert_eq!(intent.version.expected_core_version, None);
        assert_eq!(
            intent.submission.metadata.external_operation_id,
            "op-42".to_owned()
        );
        assert_eq!(intent.submission.metadata.legacy_generation, Some(7));
        assert!(
            intent
                .submission
                .operation_id
                .as_str()
                .contains("volume:5:vol-a"),
            "operation id must be volume-subject: {}",
            intent.submission.operation_id.as_str()
        );
        assert!(
            intent
                .submission
                .idempotency_scope
                .contains("volume/5:vol-a"),
            "idempotency scope must be volume-subject: {}",
            intent.submission.idempotency_scope
        );
        assert_eq!(
            intent.submission.idempotency_key.as_str(),
            "operation/5:op-42/generation/1:7",
            "the caller id + generation must key the replay"
        );
        // A re-dispatch of the same legacy request must be byte-identical,
        // so the authority resolves it as an idempotent replay.
        let again = adapt_legacy_volume_mutation(
            &meta(),
            "node-a",
            LegacyVolumeMutation::Snapshot {
                volume_id: "vol-a".into(),
                snapshot_name: "snap-1".into(),
            },
        )
        .unwrap();
        assert_eq!(intent, again);
    }

    #[test]
    fn clone_maps_to_the_target_subject_and_carries_the_source() {
        let intent = adapt_legacy_volume_mutation(
            &meta(),
            "node-a",
            LegacyVolumeMutation::Clone {
                source_volume_id: "vol-src".into(),
                target_volume_id: "vol-dst".into(),
                clone_name: "vol-dst".into(),
            },
        )
        .expect("clone must translate");

        let source = cellhv_core_types::VolumeId::new("vol-src").unwrap();
        let target = cellhv_core_types::VolumeId::new("vol-dst").unwrap();
        assert_eq!(
            intent.submission.command,
            MutationCommand::CloneVolume {
                source_volume_id: source.clone(),
                target_volume_id: target.clone(),
                snapshot_name: "vol-dst".into(),
                source_generation: version(7),
            }
        );
        assert_eq!(
            intent.submission.command.subject(),
            cellhv_core_types::OperationSubject::Volume(target.clone()),
            "a clone journals against its target"
        );
        assert_eq!(
            intent.submission.command.lock_subjects(),
            vec![
                cellhv_core_types::OperationSubject::Volume(target),
                cellhv_core_types::OperationSubject::Volume(source),
            ],
            "execution must lock both target and source"
        );
        assert_eq!(intent.submission.expected_vm_version, None);
    }

    #[test]
    fn volume_mutations_reject_the_same_source_and_target_and_zero_generation() {
        assert!(adapt_legacy_volume_mutation(
            &meta(),
            "node-a",
            LegacyVolumeMutation::Clone {
                source_volume_id: "vol-same".into(),
                target_volume_id: "vol-same".into(),
                clone_name: "vol-same".into(),
            },
        )
        .is_err());

        let mut zero = meta();
        zero.desired_state_version = "0".into();
        assert!(adapt_legacy_volume_mutation(
            &zero,
            "node-a",
            LegacyVolumeMutation::Snapshot {
                volume_id: "vol-a".into(),
                snapshot_name: "snap-1".into(),
            },
        )
        .is_err());
    }

    #[test]
    fn delete_local_volume_maps_to_volume_subject_command_and_is_idempotent() {
        let intent = adapt_legacy_volume_mutation(
            &meta(),
            "node-a",
            LegacyVolumeMutation::Delete {
                expected_generation: 7,
                volume_id: "vol-a".into(),
                backend_class: String::new(),
                volume_spec_json: Vec::new(),
                owner_id: "u-operator".into(),
                volume_kind: "data".into(),
                create_reclaim_operation_id: None,
                create_reclaim_vm_id: None,
            },
        )
        .expect("local volume delete must translate");

        let volume_id = cellhv_core_types::VolumeId::new("vol-a").unwrap();
        assert_eq!(
            intent.submission.command,
            MutationCommand::DeleteVolume {
                volume_id: volume_id.clone(),
                source_generation: version(7),
                expected_generation: version(7),
                backend_class: "local".into(),
                nfs_mount_path: None,
                nfs_fsid: None,
                image_type: None,
                migratable: None,
                owner_id: "u-operator".into(),
                volume_kind: "data".into(),
                create_reclaim_operation_id: None,
                create_reclaim_vm_id: None,
            },
            "an empty backend class must normalize to local and carry owner/kind provenance"
        );
        assert_eq!(
            intent.submission.command.subject(),
            cellhv_core_types::OperationSubject::Volume(volume_id.clone())
        );
        assert_eq!(intent.submission.expected_vm_version, None);
        assert_eq!(intent.version.expected_core_version, None);
        assert_eq!(intent.submission.metadata.legacy_generation, Some(7));
        assert_eq!(intent.submission.metadata.external_operation_id, "op-42");
        assert!(
            intent
                .submission
                .operation_id
                .as_str()
                .contains("volume:5:vol-a"),
            "operation id must be volume-subject: {}",
            intent.submission.operation_id.as_str()
        );
        assert!(
            intent
                .submission
                .idempotency_scope
                .contains("volume/5:vol-a"),
            "idempotency scope must be volume-subject: {}",
            intent.submission.idempotency_scope
        );
        assert_eq!(
            intent.submission.idempotency_key.as_str(),
            "operation/5:op-42/generation/1:7"
        );

        let again = adapt_legacy_volume_mutation(
            &meta(),
            "node-a",
            LegacyVolumeMutation::Delete {
                expected_generation: 7,
                volume_id: "vol-a".into(),
                backend_class: String::new(),
                volume_spec_json: Vec::new(),
                owner_id: "u-operator".into(),
                volume_kind: "data".into(),
                create_reclaim_operation_id: None,
                create_reclaim_vm_id: None,
            },
        )
        .unwrap();
        assert_eq!(
            intent, again,
            "re-dispatch must be byte-identical for replay"
        );
    }

    #[test]
    fn delete_snapshot_keeps_observed_generation_distinct_from_dispatch_generation() {
        let mut meta = meta();
        meta.desired_state_version = "11".into();
        let intent = adapt_legacy_volume_mutation(
            &meta,
            "node-a",
            LegacyVolumeMutation::DeleteSnapshot {
                volume_id: "vol-a".into(),
                snapshot_name: "snap-1".into(),
                expected_generation: 7,
                backend_class: "local".into(),
                volume_spec_json: br#"{"image_type":"raw"}"#.to_vec(),
                owner_id: "u-operator".into(),
                volume_kind: "data".into(),
            },
        )
        .expect("core-managed snapshot delete must translate");

        let volume_id = cellhv_core_types::VolumeId::new("vol-a").unwrap();
        assert_eq!(
            intent.submission.command,
            MutationCommand::DeleteVolumeSnapshot {
                volume_id: volume_id.clone(),
                snapshot_name: "snap-1".into(),
                source_generation: version(11),
                expected_generation: version(7),
                backend_class: "local".into(),
                volume_spec_json: br#"{"image_type":"raw"}"#.to_vec(),
                owner_id: "u-operator".into(),
                volume_kind: "data".into(),
            },
            "G must remain the dispatch/journal generation while E remains the destructive precondition"
        );
        assert_eq!(
            intent.submission.command.subject(),
            cellhv_core_types::OperationSubject::Volume(volume_id)
        );
        assert_eq!(
            intent.submission.metadata.legacy_generation,
            Some(11),
            "executor-side dispatch correlation remains bound to G"
        );

        let again = adapt_legacy_volume_mutation(
            &meta,
            "node-a",
            LegacyVolumeMutation::DeleteSnapshot {
                volume_id: "vol-a".into(),
                snapshot_name: "snap-1".into(),
                expected_generation: 7,
                backend_class: "local".into(),
                volume_spec_json: br#"{"image_type":"raw"}"#.to_vec(),
                owner_id: "u-operator".into(),
                volume_kind: "data".into(),
            },
        )
        .unwrap();
        assert_eq!(intent, again, "retry must adapt byte-identically");
    }

    #[test]
    fn delete_snapshot_rejects_nonlocal_or_malformed_durable_identity() {
        let valid = || LegacyVolumeMutation::DeleteSnapshot {
            volume_id: "vol-a".into(),
            snapshot_name: "snap-1".into(),
            expected_generation: 7,
            backend_class: "local".into(),
            volume_spec_json: Vec::new(),
            owner_id: "u-operator".into(),
            volume_kind: "data".into(),
        };
        let nfs_spec = || {
            br#"{"nfs":{"mount_path":"/mnt/shared","fsid":"0x1","image_type":"raw","migratable":false}}"#
                .to_vec()
        };
        let cases: Vec<(&str, LegacyVolumeMutation)> = vec![
            ("zero observed generation", {
                let mut mutation = valid();
                if let LegacyVolumeMutation::DeleteSnapshot {
                    expected_generation,
                    ..
                } = &mut mutation
                {
                    *expected_generation = 0;
                }
                mutation
            }),
            ("empty snapshot name", {
                let mut mutation = valid();
                if let LegacyVolumeMutation::DeleteSnapshot { snapshot_name, .. } = &mut mutation {
                    *snapshot_name = String::new();
                }
                mutation
            }),
            ("prefixed correlation snapshot name", {
                let mut mutation = valid();
                if let LegacyVolumeMutation::DeleteSnapshot { snapshot_name, .. } = &mut mutation {
                    *snapshot_name = "snapshot_name=snap-1".into();
                }
                mutation
            }),
            ("non-local backend", {
                let mut mutation = valid();
                if let LegacyVolumeMutation::DeleteSnapshot {
                    backend_class,
                    volume_spec_json,
                    ..
                } = &mut mutation
                {
                    *backend_class = "nfs".into();
                    *volume_spec_json = nfs_spec();
                }
                mutation
            }),
            ("local carrier with nfs identity", {
                let mut mutation = valid();
                if let LegacyVolumeMutation::DeleteSnapshot {
                    volume_spec_json, ..
                } = &mut mutation
                {
                    *volume_spec_json = nfs_spec();
                }
                mutation
            }),
            ("non-data volume kind", {
                let mut mutation = valid();
                if let LegacyVolumeMutation::DeleteSnapshot { volume_kind, .. } = &mut mutation {
                    *volume_kind = "root".into();
                }
                mutation
            }),
        ];

        for (label, mutation) in cases {
            let error = adapt_legacy_volume_mutation(&meta(), "node-a", mutation).expect_err(label);
            assert!(
                matches!(error, ChvError::InvalidArgument { .. }),
                "{label}: expected InvalidArgument, got {error:?}"
            );
        }
    }

    #[test]
    fn delete_lvm_and_nfs_volume_carries_class_specific_identity() {
        let lvm_intent = adapt_legacy_volume_mutation(
            &meta(),
            "node-a",
            LegacyVolumeMutation::Delete {
                expected_generation: 7,
                volume_id: "vol-lvm".into(),
                backend_class: "lvm".into(),
                volume_spec_json: br#"{"image_type":"qcow2"}"#.to_vec(),
                owner_id: "u-operator".into(),
                volume_kind: "data".into(),
                create_reclaim_operation_id: None,
                create_reclaim_vm_id: None,
            },
        )
        .expect("lvm delete must translate");
        assert_eq!(
            lvm_intent.submission.command,
            MutationCommand::DeleteVolume {
                volume_id: cellhv_core_types::VolumeId::new("vol-lvm").unwrap(),
                source_generation: version(7),
                expected_generation: version(7),
                backend_class: "lvm".into(),
                nfs_mount_path: None,
                nfs_fsid: None,
                image_type: Some("qcow2".into()),
                migratable: None,
                owner_id: "u-operator".into(),
                volume_kind: "data".into(),
                create_reclaim_operation_id: None,
                create_reclaim_vm_id: None,
            }
        );

        let nfs_spec = serde_json::json!({
            "image_type": "raw",
            "nfs": {
                "mount_path": "/mnt/chv-shared",
                "fsid": "0x5f3a1c2b0000000a",
                "image_type": "raw",
                "migratable": true
            }
        });
        let nfs_intent = adapt_legacy_volume_mutation(
            &meta(),
            "node-a",
            LegacyVolumeMutation::Delete {
                expected_generation: 7,
                volume_id: "vol-nfs".into(),
                backend_class: "nfs".into(),
                volume_spec_json: serde_json::to_vec(&nfs_spec).unwrap(),
                owner_id: "u-operator".into(),
                volume_kind: "data".into(),
                create_reclaim_operation_id: None,
                create_reclaim_vm_id: None,
            },
        )
        .expect("nfs delete must translate");
        assert_eq!(
            nfs_intent.submission.command,
            MutationCommand::DeleteVolume {
                volume_id: cellhv_core_types::VolumeId::new("vol-nfs").unwrap(),
                source_generation: version(7),
                expected_generation: version(7),
                backend_class: "nfs".into(),
                nfs_mount_path: Some("/mnt/chv-shared".into()),
                nfs_fsid: Some("0x5f3a1c2b0000000a".into()),
                image_type: Some("raw".into()),
                migratable: Some(true),
                owner_id: "u-operator".into(),
                volume_kind: "data".into(),
                create_reclaim_operation_id: None,
                create_reclaim_vm_id: None,
            }
        );
    }

    #[test]
    fn delete_volume_rejects_unsafe_provenance_and_malformed_class_identity() {
        let cases: Vec<(&str, LegacyVolumeMutation)> = vec![
            (
                "empty owner",
                LegacyVolumeMutation::Delete {
                    expected_generation: 7,
                    volume_id: "vol-a".into(),
                    backend_class: "local".into(),
                    volume_spec_json: Vec::new(),
                    owner_id: String::new(),
                    volume_kind: "data".into(),
                    create_reclaim_operation_id: None,
                    create_reclaim_vm_id: None,
                },
            ),
            (
                "path-like owner",
                LegacyVolumeMutation::Delete {
                    expected_generation: 7,
                    volume_id: "vol-a".into(),
                    backend_class: "local".into(),
                    volume_spec_json: Vec::new(),
                    owner_id: "../u-operator".into(),
                    volume_kind: "data".into(),
                    create_reclaim_operation_id: None,
                    create_reclaim_vm_id: None,
                },
            ),
            (
                "non-data kind",
                LegacyVolumeMutation::Delete {
                    expected_generation: 7,
                    volume_id: "vol-a".into(),
                    backend_class: "local".into(),
                    volume_spec_json: Vec::new(),
                    owner_id: "u-operator".into(),
                    volume_kind: "root".into(),
                    create_reclaim_operation_id: None,
                    create_reclaim_vm_id: None,
                },
            ),
            (
                "traversal volume id",
                LegacyVolumeMutation::Delete {
                    expected_generation: 7,
                    volume_id: "../vol-a".into(),
                    backend_class: "local".into(),
                    volume_spec_json: Vec::new(),
                    owner_id: "u-operator".into(),
                    volume_kind: "data".into(),
                    create_reclaim_operation_id: None,
                    create_reclaim_vm_id: None,
                },
            ),
            (
                "unknown class",
                LegacyVolumeMutation::Delete {
                    expected_generation: 7,
                    volume_id: "vol-a".into(),
                    backend_class: "bogus".into(),
                    volume_spec_json: Vec::new(),
                    owner_id: "u-operator".into(),
                    volume_kind: "data".into(),
                    create_reclaim_operation_id: None,
                    create_reclaim_vm_id: None,
                },
            ),
            (
                "nfs missing export identity",
                LegacyVolumeMutation::Delete {
                    expected_generation: 7,
                    volume_id: "vol-nfs".into(),
                    backend_class: "nfs".into(),
                    volume_spec_json: Vec::new(),
                    owner_id: "u-operator".into(),
                    volume_kind: "data".into(),
                    create_reclaim_operation_id: None,
                    create_reclaim_vm_id: None,
                },
            ),
            (
                "malformed spec json",
                LegacyVolumeMutation::Delete {
                    expected_generation: 7,
                    volume_id: "vol-a".into(),
                    backend_class: "local".into(),
                    volume_spec_json: b"{not json".to_vec(),
                    owner_id: "u-operator".into(),
                    volume_kind: "data".into(),
                    create_reclaim_operation_id: None,
                    create_reclaim_vm_id: None,
                },
            ),
            (
                "nfs relative mount path",
                LegacyVolumeMutation::Delete {
                    expected_generation: 7,
                    volume_id: "vol-nfs".into(),
                    backend_class: "nfs".into(),
                    volume_spec_json: serde_json::to_vec(&serde_json::json!({
                        "nfs": {
                            "mount_path": "relative/path",
                            "fsid": "0x1",
                            "image_type": "raw",
                            "migratable": false
                        }
                    }))
                    .unwrap(),
                    owner_id: "u-operator".into(),
                    volume_kind: "data".into(),
                    create_reclaim_operation_id: None,
                    create_reclaim_vm_id: None,
                },
            ),
            (
                "nfs empty fsid",
                LegacyVolumeMutation::Delete {
                    expected_generation: 7,
                    volume_id: "vol-nfs".into(),
                    backend_class: "nfs".into(),
                    volume_spec_json: serde_json::to_vec(&serde_json::json!({
                        "nfs": {
                            "mount_path": "/mnt/chv-shared",
                            "fsid": " ",
                            "image_type": "raw",
                            "migratable": false
                        }
                    }))
                    .unwrap(),
                    owner_id: "u-operator".into(),
                    volume_kind: "data".into(),
                    create_reclaim_operation_id: None,
                    create_reclaim_vm_id: None,
                },
            ),
            (
                "nfs invalid image type",
                LegacyVolumeMutation::Delete {
                    expected_generation: 7,
                    volume_id: "vol-nfs".into(),
                    backend_class: "nfs".into(),
                    volume_spec_json: serde_json::to_vec(&serde_json::json!({
                        "nfs": {
                            "mount_path": "/mnt/chv-shared",
                            "fsid": "0x1",
                            "image_type": "vmdk",
                            "migratable": false
                        }
                    }))
                    .unwrap(),
                    owner_id: "u-operator".into(),
                    volume_kind: "data".into(),
                    create_reclaim_operation_id: None,
                    create_reclaim_vm_id: None,
                },
            ),
            (
                "non-nfs carrying export identity",
                LegacyVolumeMutation::Delete {
                    expected_generation: 7,
                    volume_id: "vol-a".into(),
                    backend_class: "local".into(),
                    volume_spec_json: serde_json::to_vec(&serde_json::json!({
                        "nfs": {
                            "mount_path": "/mnt/chv-shared",
                            "fsid": "0x1",
                            "image_type": "raw",
                            "migratable": false
                        }
                    }))
                    .unwrap(),
                    owner_id: "u-operator".into(),
                    volume_kind: "data".into(),
                    create_reclaim_operation_id: None,
                    create_reclaim_vm_id: None,
                },
            ),
            (
                "top-level image_type disagrees with nfs block",
                LegacyVolumeMutation::Delete {
                    expected_generation: 7,
                    volume_id: "vol-nfs".into(),
                    backend_class: "nfs".into(),
                    volume_spec_json: serde_json::to_vec(&serde_json::json!({
                        "image_type": "qcow2",
                        "nfs": {
                            "mount_path": "/mnt/chv-shared",
                            "fsid": "0x1",
                            "image_type": "raw",
                            "migratable": false
                        }
                    }))
                    .unwrap(),
                    owner_id: "u-operator".into(),
                    volume_kind: "data".into(),
                    create_reclaim_operation_id: None,
                    create_reclaim_vm_id: None,
                },
            ),
            (
                "non-nfs invalid top-level image_type",
                LegacyVolumeMutation::Delete {
                    expected_generation: 7,
                    volume_id: "vol-a".into(),
                    backend_class: "local".into(),
                    volume_spec_json: br#"{"image_type":"vmdk"}"#.to_vec(),
                    owner_id: "u-operator".into(),
                    volume_kind: "data".into(),
                    create_reclaim_operation_id: None,
                    create_reclaim_vm_id: None,
                },
            ),
        ];
        for (label, mutation) in cases {
            let error = adapt_legacy_volume_mutation(&meta(), "node-a", mutation).expect_err(label);
            assert!(
                matches!(error, ChvError::InvalidArgument { .. }),
                "{label} must fail with InvalidArgument, got {error:?}"
            );
        }

        let mut zero = meta();
        zero.desired_state_version = "0".into();
        assert!(adapt_legacy_volume_mutation(
            &zero,
            "node-a",
            LegacyVolumeMutation::Delete {
                expected_generation: 7,
                volume_id: "vol-a".into(),
                backend_class: "local".into(),
                volume_spec_json: Vec::new(),
                owner_id: "u-operator".into(),
                volume_kind: "data".into(),
                create_reclaim_operation_id: None,
                create_reclaim_vm_id: None,
            },
        )
        .is_err());
    }

    #[test]
    fn delete_boot_create_reclaim_requires_safe_identity_and_fresh_generation() {
        let mut reclaim_meta = meta();
        reclaim_meta.desired_state_version = "8".into();
        let local = || LegacyVolumeMutation::Delete {
            expected_generation: 7,
            volume_id: "vol-boot".into(),
            backend_class: "local".into(),
            volume_spec_json: br#"{"image_type":"raw"}"#.to_vec(),
            owner_id: "u-operator".into(),
            volume_kind: "boot".into(),
            create_reclaim_operation_id: Some("op-create-974".into()),
            create_reclaim_vm_id: Some("vm-974".into()),
        };
        let intent = adapt_legacy_volume_mutation(&reclaim_meta, "node-a", local())
            .expect("marked boot reclaim with safe identity must translate");
        assert_eq!(
            intent.submission.command,
            MutationCommand::DeleteVolume {
                volume_id: cellhv_core_types::VolumeId::new("vol-boot").unwrap(),
                source_generation: version(8),
                expected_generation: version(7),
                backend_class: "local".into(),
                nfs_mount_path: None,
                nfs_fsid: None,
                image_type: Some("raw".into()),
                migratable: None,
                owner_id: "u-operator".into(),
                volume_kind: "boot".into(),
                create_reclaim_operation_id: Some("op-create-974".into()),
                create_reclaim_vm_id: Some("vm-974".into()),
            }
        );

        let nfs = LegacyVolumeMutation::Delete {
            expected_generation: 7,
            volume_id: "vol-boot-nfs".into(),
            backend_class: "nfs".into(),
            volume_spec_json: serde_json::to_vec(&serde_json::json!({
                "image_type": "raw",
                "nfs": {
                    "mount_path": "/mnt/chv-shared",
                    "fsid": "0x1",
                    "image_type": "raw",
                    "migratable": false
                }
            }))
            .unwrap(),
            owner_id: "u-operator".into(),
            volume_kind: "boot".into(),
            create_reclaim_operation_id: Some("op-create-nfs".into()),
            create_reclaim_vm_id: Some("vm-nfs".into()),
        };
        let nfs_intent = adapt_legacy_volume_mutation(&reclaim_meta, "node-a", nfs)
            .expect("NFS boot reclaim locator parity must translate");
        assert!(matches!(
            nfs_intent.submission.command,
            MutationCommand::DeleteVolume {
                backend_class,
                nfs_mount_path: Some(ref mount),
                nfs_fsid: Some(ref fsid),
                image_type: Some(ref image),
                migratable: Some(false),
                volume_kind,
                create_reclaim_operation_id: Some(ref create_operation_id),
                create_reclaim_vm_id: Some(ref vm_id),
                ..
            } if backend_class == "nfs"
                && mount == "/mnt/chv-shared"
                && fsid == "0x1"
                && image == "raw"
                && volume_kind == "boot"
                && create_operation_id == "op-create-nfs"
                && vm_id == "vm-nfs"
        ));

        let mutate = |label: &str, mutation: LegacyVolumeMutation| (label.to_string(), mutation);
        let cases = vec![
            mutate("unmarked boot delete", {
                let mut mutation = local();
                if let LegacyVolumeMutation::Delete {
                    create_reclaim_operation_id,
                    create_reclaim_vm_id,
                    ..
                } = &mut mutation
                {
                    *create_reclaim_operation_id = None;
                    *create_reclaim_vm_id = None;
                }
                mutation
            }),
            mutate("half identity pair", {
                let mut mutation = local();
                if let LegacyVolumeMutation::Delete {
                    create_reclaim_vm_id,
                    ..
                } = &mut mutation
                {
                    *create_reclaim_vm_id = None;
                }
                mutation
            }),
            mutate("unsafe create operation id", {
                let mut mutation = local();
                if let LegacyVolumeMutation::Delete {
                    create_reclaim_operation_id,
                    ..
                } = &mut mutation
                {
                    *create_reclaim_operation_id = Some("../op-create".into());
                }
                mutation
            }),
            mutate("unsafe create vm id", {
                let mut mutation = local();
                if let LegacyVolumeMutation::Delete {
                    create_reclaim_vm_id,
                    ..
                } = &mut mutation
                {
                    *create_reclaim_vm_id = Some("../vm".into());
                }
                mutation
            }),
            mutate("self-referential create operation id", {
                let mut mutation = local();
                if let LegacyVolumeMutation::Delete {
                    create_reclaim_operation_id,
                    ..
                } = &mut mutation
                {
                    *create_reclaim_operation_id = Some("op-42".into());
                }
                mutation
            }),
            mutate("identity on data kind", {
                let mut mutation = local();
                if let LegacyVolumeMutation::Delete { volume_kind, .. } = &mut mutation {
                    *volume_kind = "data".into();
                }
                mutation
            }),
            mutate("unsupported class", {
                let mut mutation = local();
                if let LegacyVolumeMutation::Delete { backend_class, .. } = &mut mutation {
                    *backend_class = "iscsi".into();
                }
                mutation
            }),
            mutate("unsupported owner", {
                let mut mutation = local();
                if let LegacyVolumeMutation::Delete { owner_id, .. } = &mut mutation {
                    *owner_id = "../owner".into();
                }
                mutation
            }),
            mutate("unknown explicit locator field", {
                let mut mutation = local();
                if let LegacyVolumeMutation::Delete {
                    volume_spec_json, ..
                } = &mut mutation
                {
                    *volume_spec_json = br#"{"locator":"/tmp/escape.img"}"#.to_vec();
                }
                mutation
            }),
            mutate("nfs missing export identity", {
                let mut mutation = local();
                if let LegacyVolumeMutation::Delete { backend_class, .. } = &mut mutation {
                    *backend_class = "nfs".into();
                }
                mutation
            }),
            mutate("stale equal generation", {
                let mut mutation = local();
                if let LegacyVolumeMutation::Delete {
                    expected_generation,
                    ..
                } = &mut mutation
                {
                    *expected_generation = 8;
                }
                mutation
            }),
            mutate("older source generation", {
                let mut mutation = local();
                if let LegacyVolumeMutation::Delete {
                    expected_generation,
                    ..
                } = &mut mutation
                {
                    *expected_generation = 9;
                }
                mutation
            }),
        ];
        for (label, mutation) in cases {
            let error =
                adapt_legacy_volume_mutation(&reclaim_meta, "node-a", mutation).expect_err(&label);
            assert!(
                matches!(error, ChvError::InvalidArgument { .. }),
                "{label}: expected InvalidArgument, got {error:?}"
            );
        }
    }

    #[test]
    fn vm_snapshot_carries_the_expected_core_version_and_vm_subject() {
        let intent = adapt_legacy_vm_mutation(
            &meta(),
            "node-a",
            LegacyVmMutation::Snapshot {
                vm_id: "vm-a".into(),
                snapshot_name: "/var/lib/chv/snapshots/vm-a".into(),
            },
            version(4),
        )
        .expect("vm snapshot must translate");

        let vm_id = cellhv_core_types::VmId::new("vm-a").unwrap();
        assert_eq!(
            intent.submission.command,
            MutationCommand::SnapshotVm {
                vm_id: vm_id.clone(),
                snapshot_name: "/var/lib/chv/snapshots/vm-a".into(),
            }
        );
        assert_eq!(
            intent.submission.command.subject(),
            cellhv_core_types::OperationSubject::Vm(vm_id)
        );
        assert_eq!(intent.submission.expected_vm_version, Some(version(4)));
        assert_eq!(intent.version.expected_core_version, Some(version(4)));
    }

    #[test]
    fn network_attachment_from_proto_mac_normalization_matches_control_plane_contract() {
        let base = |mac: Option<&str>| proto::NetworkAttachmentSpec {
            attachment_id: "nic-1".into(),
            network_ref: "net-a".into(),
            mac_address: mac.map(str::to_string),
            addressing: None,
            firewall_policy_json: None,
            l2: None,
        };
        for (input, expected) in [
            (Some("02:00:00:00:00:AA"), Ok(Some("02:00:00:00:00:aa"))),
            (Some(""), Ok(None)),
            (None, Ok(None)),
            (Some(" 02:00:00:00:00:01"), Err(())),
            (Some("02:00:00:00:00:01 "), Err(())),
            (Some("   "), Err(())),
            (Some("not-a-mac"), Err(())),
            (Some("02:00:00:00:00:0g"), Err(())),
            (Some("02:00:00:00:00"), Err(())),
            (Some("02:00:00:00:00:00:01"), Err(())),
            (Some("02-00-00-00-00-01"), Err(())),
            (Some("02:00:00:00:00:01\n"), Err(())),
        ] {
            let result = network_attachment_from_proto(base(input));
            match expected {
                Ok(expected_mac) => {
                    let converted =
                        result.unwrap_or_else(|e| panic!("{input:?} must convert, got {e:?}"));
                    assert_eq!(
                        converted.mac_address.as_deref(),
                        expected_mac,
                        "{input:?}: MAC normalization must match CP/agent contract"
                    );
                    // The converted attachment must flow unchanged through
                    // both attach and replace mutation carriers.
                    let attach = adapt_legacy_vm_mutation(
                        &meta(),
                        "node-a",
                        LegacyVmMutation::AttachNetwork {
                            vm_id: "vm-a".into(),
                            attachment: converted.clone(),
                            online: false,
                        },
                        version(3),
                    )
                    .expect("canonicalized attachment must adapt for attach");
                    let MutationCommand::AttachNetwork { attachment, .. } =
                        attach.submission.command
                    else {
                        panic!("expected attach command")
                    };
                    assert_eq!(attachment.mac_address.as_deref(), expected_mac);

                    let replace = adapt_legacy_vm_mutation(
                        &meta(),
                        "node-a",
                        LegacyVmMutation::ReplaceNetworkAttachment {
                            vm_id: "vm-a".into(),
                            attachment_id: "nic-1".into(),
                            attachment: converted,
                        },
                        version(3),
                    )
                    .expect("canonicalized attachment must adapt for replace");
                    let MutationCommand::ReplaceNetworkAttachment { attachment, .. } =
                        replace.submission.command
                    else {
                        panic!("expected replace command")
                    };
                    assert_eq!(attachment.mac_address.as_deref(), expected_mac);
                }
                Err(()) => {
                    let error = result.expect_err(&format!("{input:?} must fail closed"));
                    assert!(
                        matches!(error, ChvError::InvalidArgument { .. }),
                        "{input:?}: expected InvalidArgument, got {error:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn detach_network_refuses_unsafe_attachment_ids_pre_journal() {
        let too_long = "a".repeat(chv_common::SAFE_ID_MAX_LEN + 1);
        for (index, attachment_id) in [
            "",
            "../escape",
            "a/b",
            "a\\b",
            ".",
            "..",
            "a..b",
            "nic:colon",
            "nic,1",
            "nic 1",
            "nic\t1",
            "nic\n1",
            "nic\u{e9}",
            too_long.as_str(),
        ]
        .into_iter()
        .enumerate()
        {
            let mut request_meta = meta();
            request_meta.operation_id = format!("op-invalid-detach-{index}");
            let error = adapt_legacy_vm_mutation(
                &request_meta,
                "node-a",
                LegacyVmMutation::DetachNetwork {
                    vm_id: "vm-a".into(),
                    attachment_id: attachment_id.into(),
                },
                version(3),
            )
            .expect_err(&format!(
                "detach attachment_id {attachment_id:?} must be refused before journaling"
            ));
            assert!(
                matches!(error, ChvError::InvalidArgument { .. }),
                "detach attachment_id {attachment_id:?} must be InvalidArgument, got {error:?}"
            );
        }
        let max_id = "a".repeat(chv_common::SAFE_ID_MAX_LEN);
        let valid = adapt_legacy_vm_mutation(
            &meta(),
            "node-a",
            LegacyVmMutation::DetachNetwork {
                vm_id: "vm-a".into(),
                attachment_id: max_id.clone(),
            },
            version(3),
        )
        .expect("canonical max-length attachment id must be accepted");
        assert!(matches!(
            valid.submission.command,
            MutationCommand::DetachNetwork { ref attachment_id, .. } if attachment_id == &max_id
        ));
        // RestoreSnapshot vm_id uses the same canonical safe-id contract.
        for bad_vm_id in [
            ".",
            "..",
            "a..b",
            "vm:1",
            "vm,1",
            "vm 1",
            "vm\n1",
            "vm\u{e9}",
            too_long.as_str(),
        ] {
            let mut request_meta = meta();
            request_meta.operation_id = format!("op-invalid-restore-vm-{}", bad_vm_id.len());
            let error = adapt_legacy_vm_mutation(
                &request_meta,
                "node-a",
                LegacyVmMutation::RestoreSnapshot {
                    vm_id: bad_vm_id.into(),
                    snapshot_path: "snap-1".into(),
                    expected_generation: 1,
                    restore_options: Default::default(),
                },
                version(3),
            )
            .expect_err(&format!(
                "unsafe restore vm_id {bad_vm_id:?} must be refused"
            ));
            assert!(
                matches!(error, ChvError::InvalidArgument { .. }),
                "unsafe restore vm_id {bad_vm_id:?}: {error:?}"
            );
        }
    }

    #[test]
    fn vm_snapshot_refuses_invalid_destination_pre_journal() {
        for (index, destination) in [
            "",
            "../escape",
            "a/b",
            ".",
            "..",
            "bad\\name",
            "/var//snap",
            "/var/./snap",
            "/var/snap/",
            "bad name",
            "/tmp/bad name",
        ]
        .into_iter()
        .enumerate()
        {
            let mut request_meta = meta();
            request_meta.operation_id = format!("op-invalid-snap-{index}");
            let error = adapt_legacy_vm_mutation(
                &request_meta,
                "node-a",
                LegacyVmMutation::Snapshot {
                    vm_id: "vm-a".into(),
                    snapshot_name: destination.into(),
                },
                version(3),
            )
            .expect_err(&format!(
                "destination {destination:?} must be refused before journaling"
            ));
            assert!(
                matches!(error, ChvError::InvalidArgument { .. }),
                "destination {destination:?} must be InvalidArgument, got {error:?}"
            );
        }
    }

    #[test]
    fn rejects_noncanonical_generation_and_wrong_create_core_version() {
        let mut leading_zero = meta();
        leading_zero.desired_state_version = "07".into();
        assert!(adapt_legacy_vm_mutation(
            &leading_zero,
            "node-a",
            LegacyVmMutation::Start {
                vm_id: "vm-a".into()
            },
            version(3),
        )
        .is_err());
        assert!(adapt_legacy_vm_mutation(
            &meta(),
            "node-a",
            LegacyVmMutation::Create {
                vm_id: "vm-a".into(),
                spec: Box::new(minimal_spec()),
            },
            version(2),
        )
        .is_err());
    }

    #[test]
    fn create_attachment_ids_equal_nodecache_migration_projection() {
        let mut spec = minimal_spec();
        spec.disks.push(DiskSpec {
            volume_id: "volume-a".into(),
            read_only: true,
            size_bytes: None,
            backend_class: None,
            image_type: None,
            nfs: None,
            direct: None,
            lease_purpose: None,
            attachment_id: None,
            qos: None,
        });
        spec.nics.push(NicSpec {
            network_id: "network-a".into(),
            attachment_id: None,
            mac_address: "02:00:00:00:00:01".into(),
            ip_address: String::new(),
            tap_name: String::new(),
            cidr: String::new(),
            gateway: String::new(),
            firewall_policy_json: None,
            vlan_id: None,
            uplink_iface: None,
            l2_segment_id: None,
            mtu: None,
            dhcp_mode: None,
            migratable: None,
            role: None,
        });
        let intent = adapt_legacy_vm_mutation(
            &meta(),
            "node-a",
            LegacyVmMutation::Create {
                vm_id: "vm-a".into(),
                spec: Box::new(spec),
            },
            version(1),
        )
        .unwrap();
        let MutationCommand::CreateVm { definition } = intent.submission.command else {
            panic!("expected create command")
        };
        assert_eq!(
            definition.storage[0].attachment_id,
            legacy_storage_attachment_id("volume-a")
        );
        assert_eq!(
            definition.networks[0].attachment_id,
            legacy_network_attachment_id("vm-a", "network-a")
        );
    }

    #[tokio::test]
    async fn translated_legacy_mutation_can_enter_shared_unwired_actor() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let service = OperationService::create_new(
            &directory.path().join("core.db"),
            &HostIdentity {
                id: HostId::new("node-a").unwrap(),
                resource_version: version(1),
            },
        )
        .unwrap();
        let (authority, join) = AuthorityActor::spawn(service, 1).unwrap();
        let mut create_meta = meta();
        create_meta.desired_state_version = "1".into();
        let intent = adapt_legacy_vm_mutation(
            &create_meta,
            "node-a",
            LegacyVmMutation::Create {
                vm_id: "vm-a".into(),
                spec: Box::new(minimal_spec()),
            },
            version(1),
        )
        .unwrap();
        // The intent's own audit fields must agree with the submission's
        // durable metadata by construction.
        assert_eq!(
            intent.submission.metadata,
            OperationRequestMetadata {
                requested_by: intent.requested_by.clone(),
                external_operation_id: intent.external_operation_id.clone(),
                request_unix_ms: intent.request_unix_ms,
                legacy_generation: Some(intent.version.desired_generation),
            }
        );

        let expected_metadata = intent.submission.metadata.clone();
        let accepted = authority.submit(intent.submission).await.unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(authority.operations().await.unwrap().len(), 1);
        assert_eq!(authority.vms().await.unwrap().len(), 1);
        let journaled = authority
            .operation(
                OperationId::new(
                    "legacy:control-plane-node.v1:node:6:node-a:vm:4:vm-a:operation:5:op-42",
                )
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(journaled.request_metadata, Some(expected_metadata));
        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn native_and_legacy_adapter_share_one_operation_journal() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let service = OperationService::create_new(
            &directory.path().join("core.db"),
            &HostIdentity {
                id: HostId::new("node-a").unwrap(),
                resource_version: version(1),
            },
        )
        .unwrap();
        let (authority, owner) = AuthorityActor::spawn(service, 16).unwrap();
        let app = router(authority.clone());
        let native_create = serde_json::json!({
            "request_id": "native-create",
            "definition": {
                "id": "vm-a",
                "name": "guest",
                "boot": {"kernel": "/kernel", "firmware": null, "initial_disk": null},
                "compute": {"vcpus": 1, "memory_bytes": 1048576},
                "storage": [],
                "networks": [],
                "requested_power_state": "stopped",
                "observed_power_state": "unknown",
                "resource_version": 1
            }
        });
        let response = app
            .clone()
            .oneshot(
                Request::post("/v1/vms")
                    .header("content-type", "application/json")
                    .header("idempotency-key", "native-create")
                    .body(Body::from(serde_json::to_vec(&native_create).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);

        let mut legacy_meta = meta();
        legacy_meta.operation_id = "legacy-start".to_owned();
        legacy_meta.desired_state_version = "2".to_owned();
        let legacy = adapt_legacy_vm_mutation(
            &legacy_meta,
            "node-a",
            LegacyVmMutation::Start {
                vm_id: "vm-a".to_owned(),
            },
            version(1),
        )
        .unwrap();
        authority.submit(legacy.submission).await.unwrap();

        let response = app
            .clone()
            .oneshot(Request::get("/v1/operations").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let operations: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(operations.as_array().unwrap().len(), 2);
        assert_eq!(operations[0]["operation"]["id"], "native:v1:native-create");
        assert!(operations[1]["operation"]["id"]
            .as_str()
            .unwrap()
            .starts_with(&format!(
                "{LEGACY_OPERATION_ID_PREFIX}control-plane-node.v1:"
            )));

        drop(app);
        authority.shutdown().await.unwrap();
        owner.join().await.unwrap();
    }

    #[test]
    fn attach_spec_converts_the_legacy_carrier_into_a_storage_attachment() {
        let spec_json = serde_json::json!({
            "backend_class": "nfs",
            "read_only": true,
            "locator": "volume-a.img",
            "direct": true,
            "nfs": {
                "mount_path": "/mnt/chv-shared",
                "fsid": "fsid-1",
                "image_type": "raw",
                "migratable": true,
            },
        })
        .to_string();
        let attachment = convert_attach_spec("volume-a", spec_json.as_bytes()).unwrap();
        assert_eq!(attachment.attachment_id, "volume-a");
        assert_eq!(attachment.storage_ref, "volume-a");
        assert!(attachment.read_only);
        assert_eq!(attachment.backend_class.as_deref(), Some("nfs"));
        assert_eq!(attachment.locator.as_deref(), Some("volume-a.img"));
        assert_eq!(attachment.direct, Some(true));
        assert_eq!(
            attachment.nfs_mount_path.as_deref(),
            Some("/mnt/chv-shared")
        );
        assert_eq!(attachment.nfs_fsid.as_deref(), Some("fsid-1"));
        assert_eq!(attachment.image_type.as_deref(), Some("raw"));
        assert_eq!(attachment.migratable, Some(true));

        // Empty payload (the pre-#533 NULL-class carrier) means defaults,
        // not a malformed request.
        let defaults = convert_attach_spec("volume-b", &[]).unwrap();
        assert_eq!(defaults.attachment_id, "volume-b");
        assert!(!defaults.read_only);
        assert_eq!(defaults.backend_class, None);
        assert_eq!(defaults.locator, None);

        // Invalid JSON and a partial NFS identity are refused.
        assert!(convert_attach_spec("volume-c", b"{").is_err());
        let partial = serde_json::json!({"nfs": {"mount_path": "/mnt/chv-shared"}}).to_string();
        assert!(convert_attach_spec("volume-d", partial.as_bytes()).is_err());
    }

    #[test]
    fn offline_raw_attach_derives_consistent_attachment_identity_and_format() {
        let raw = serde_json::to_vec(&serde_json::json!({
            "backend_class": "local",
            "image_type": "raw",
        }))
        .unwrap();
        let attachment = convert_attach_spec("volume-local-raw", &raw).unwrap();
        assert_eq!(attachment.attachment_id, "volume-local-raw");
        assert_eq!(attachment.storage_ref, "volume-local-raw");
        assert_eq!(attachment.backend_class.as_deref(), Some("local"));
        assert_eq!(attachment.image_type.as_deref(), Some("raw"));

        let bare = convert_attach_spec("volume-local-bare", &[]).unwrap();
        assert_eq!(bare.attachment_id, "volume-local-bare");
        assert_eq!(bare.storage_ref, "volume-local-bare");
        assert_eq!(bare.image_type, None);
    }

    /// ADR-053 O2b: online attach conversion requires an explicit safe
    /// attachment id distinct from the volume id and a strict local raw
    /// canonical carrier. Offline conversion keeps the derived id and
    /// permissive carrier unchanged; online never derives an identity or
    /// accepts unknown/non-local/read-only/NFS/direct fields.
    #[test]
    fn online_attach_spec_requires_explicit_local_raw_canonical_carrier() {
        let canonical = serde_json::json!({
            "backend_class": "local",
            "locator": "vol-online.img",
        })
        .to_string();
        let attachment = convert_attach_spec_with_intent(
            "vol-online",
            canonical.as_bytes(),
            "disk-online",
            true,
        )
        .unwrap();
        assert_eq!(attachment.attachment_id, "disk-online");
        assert_eq!(attachment.storage_ref, "vol-online");
        assert!(!attachment.read_only);
        assert_eq!(attachment.backend_class.as_deref(), Some("local"));
        assert_eq!(attachment.image_type, None);
        assert_eq!(attachment.locator.as_deref(), Some("vol-online.img"));
        assert_eq!(attachment.size_bytes, None);
        assert_eq!(attachment.seed_from, None);
        assert_eq!(attachment.nfs_mount_path, None);
        assert_eq!(attachment.nfs_fsid, None);
        assert_eq!(attachment.migratable, None);
        assert_eq!(attachment.direct, None);

        // An explicit raw declaration and read_only=false are also canonical.
        let with_raw = serde_json::json!({
            "backend_class": "local",
            "locator": "vol-online.img",
            "image_type": "raw",
            "read_only": false,
        })
        .to_string();
        let with_raw =
            convert_attach_spec_with_intent("vol-online", with_raw.as_bytes(), "disk-online", true)
                .unwrap();
        assert_eq!(with_raw.image_type.as_deref(), Some("raw"));
        assert!(!with_raw.read_only);

        let rejected: Vec<(&str, &str, &str)> = vec![
            (
                "missing attachment id",
                "vol-online",
                r#"{"backend_class":"local","locator":"vol-online.img"}"#,
            ),
            (
                "derived attachment id",
                "vol-online",
                r#"{"backend_class":"local","locator":"vol-online.img"}"#,
            ),
            (
                "unsafe attachment id",
                "vol-online",
                r#"{"backend_class":"local","locator":"vol-online.img"}"#,
            ),
            (
                "size hint",
                "vol-online",
                r#"{"backend_class":"local","locator":"vol-online.img","size_bytes":4096}"#,
            ),
            (
                "seed hint",
                "vol-online",
                r#"{"backend_class":"local","locator":"vol-online.img","seed_from":"/seed.img"}"#,
            ),
            (
                "nfs block",
                "vol-online",
                r#"{"backend_class":"nfs","locator":"vol-online.img","nfs":{"mount_path":"/mnt/chv-shared","fsid":"fsid-1","image_type":"raw","migratable":false}}"#,
            ),
            (
                "direct hint",
                "vol-online",
                r#"{"backend_class":"local","locator":"vol-online.img","direct":true}"#,
            ),
            (
                "unknown field",
                "vol-online",
                r#"{"backend_class":"local","locator":"vol-online.img","lease_purpose":"data"}"#,
            ),
            (
                "read-only",
                "vol-online",
                r#"{"backend_class":"local","locator":"vol-online.img","read_only":true}"#,
            ),
            (
                "non-local backend",
                "vol-online",
                r#"{"backend_class":"lvm","locator":"vol-online.img"}"#,
            ),
            (
                "qcow2 image",
                "vol-online",
                r#"{"backend_class":"local","locator":"vol-online.img","image_type":"qcow2"}"#,
            ),
            (
                "non-canonical locator",
                "vol-online",
                r#"{"backend_class":"local","locator":"other.img"}"#,
            ),
            (
                "missing locator",
                "vol-online",
                r#"{"backend_class":"local"}"#,
            ),
            ("non-object carrier", "vol-online", r#"[]"#),
        ];
        for (index, (label, volume_id, spec_json)) in rejected.into_iter().enumerate() {
            let attachment_id = match label {
                "missing attachment id" => "",
                "derived attachment id" => volume_id,
                "unsafe attachment id" => "../disk",
                _ => "disk-online",
            };
            let result = convert_attach_spec_with_intent(
                volume_id,
                spec_json.as_bytes(),
                attachment_id,
                true,
            );
            assert!(
                result.is_err(),
                "{index} {label}: must be rejected, got {result:?}"
            );
        }

        // Attachment identity is only valid with online intent on the legacy carrier.
        let offline = convert_attach_spec_with_intent(
            "vol-online",
            canonical.as_bytes(),
            "disk-online",
            false,
        );
        assert!(offline.is_err(), "offline attachment_id must be refused");

        // The adapter carries explicit online intent and the exact identity
        // into the Core command without deriving it from volume_id.
        let intent = adapt_legacy_vm_mutation(
            &meta(),
            "node-a",
            LegacyVmMutation::AttachVolume {
                vm_id: "vm-a".to_owned(),
                volume_id: "vol-online".to_owned(),
                spec_json: canonical.into_bytes(),
                attachment_id: "disk-online".to_owned(),
                online: true,
            },
            version(3),
        )
        .unwrap();
        let MutationCommand::AttachVolume {
            vm_id,
            attachment,
            online,
        } = intent.submission.command
        else {
            panic!("expected AttachVolume command");
        };
        assert_eq!(vm_id.as_str(), "vm-a");
        assert!(online);
        assert_eq!(attachment.attachment_id, "disk-online");
        assert_eq!(attachment.storage_ref, "vol-online");
        assert_eq!(attachment.locator.as_deref(), Some("vol-online.img"));
    }

    /// #984: the generic top-level `image_type` reaches the Core definition
    /// for a non-`nfs` class, from both the attach carrier and the create
    /// definition; an incoherent pair with the `nfs` block is refused.
    #[test]
    fn top_level_image_type_reaches_the_core_definition_for_every_class() {
        let attach = serde_json::json!({
            "backend_class": "local",
            "image_type": "qcow2",
        })
        .to_string();
        let attachment = convert_attach_spec("volume-a", attach.as_bytes()).unwrap();
        assert_eq!(attachment.image_type.as_deref(), Some("qcow2"));
        assert_eq!(attachment.backend_class.as_deref(), Some("local"));

        // An absent declaration stays absent (today's autodetect).
        let bare = convert_attach_spec("volume-b", &[]).unwrap();
        assert_eq!(bare.image_type, None);

        // A declaration that disagrees with the nfs block is refused.
        let mismatch = serde_json::json!({
            "backend_class": "nfs",
            "image_type": "qcow2",
            "nfs": {
                "mount_path": "/mnt/chv-shared",
                "fsid": "fsid-1",
                "image_type": "raw",
                "migratable": true,
            },
        })
        .to_string();
        assert!(convert_attach_spec("volume-c", mismatch.as_bytes()).is_err());

        let mut spec = minimal_spec();
        spec.disks.push(DiskSpec {
            volume_id: "volume-a".into(),
            read_only: false,
            size_bytes: None,
            backend_class: Some("local".into()),
            image_type: Some("qcow2".into()),
            nfs: None,
            direct: None,
            lease_purpose: None,
            attachment_id: None,
            qos: None,
        });
        let definition = convert_create_spec("vm-a", spec).expect("conversion");
        assert_eq!(
            definition.storage[0].image_type.as_deref(),
            Some("qcow2"),
            "the create definition must carry the declared non-nfs image type"
        );
    }
    fn current_definition() -> VmDefinition {
        let create_meta = LegacyRequestMeta {
            desired_state_version: "1".to_owned(),
            ..meta()
        };
        let intent = adapt_legacy_vm_mutation(
            &create_meta,
            "node-a",
            LegacyVmMutation::Create {
                vm_id: "vm-a".into(),
                spec: Box::new(minimal_spec()),
            },
            version(1),
        )
        .unwrap();
        let MutationCommand::CreateVm { definition } = intent.submission.command else {
            panic!("expected create command")
        };
        definition
    }

    #[test]
    fn update_constructs_compute_only_target_with_stable_version() {
        let current = current_definition();
        let mut spec = minimal_spec();
        spec.cpus = 4;
        spec.memory_bytes = 4096;
        let first = adapt_legacy_vm_update(
            &meta(),
            "node-a",
            "vm-a",
            spec.clone(),
            &current,
            version(1),
        )
        .unwrap();
        let MutationCommand::UpdateVm { definition, .. } = &first.submission.command else {
            panic!("expected update command")
        };
        assert_eq!(definition.compute.vcpus, 4);
        assert_eq!(definition.compute.memory_bytes, 4096);
        assert_eq!(definition.resource_version, version(2));
        assert_eq!(
            definition.observed_power_state,
            current.observed_power_state
        );
        assert_eq!(
            definition.requested_power_state,
            current.requested_power_state
        );

        // A replay after acceptance advanced the live row to version 2 still
        // produces the exact same journal command/version/identity.
        let replayed_current = definition.clone();
        let replayed = adapt_legacy_vm_update(
            &meta(),
            "node-a",
            "vm-a",
            spec,
            &replayed_current,
            version(1),
        )
        .unwrap();
        assert_eq!(first, replayed);
    }

    #[test]
    fn update_rejects_immutable_field_changes() {
        let current = current_definition();
        type SpecMutation = Box<dyn Fn(&mut VmSpec)>;
        let cases: Vec<(&str, SpecMutation)> = vec![
            ("name", Box::new(|s| s.name = "changed".into())),
            ("boot", Box::new(|s| s.kernel_path = "/other-kernel".into())),
            (
                "requested_power_state",
                Box::new(|s| s.desired_state = "Running".into()),
            ),
            (
                "cloud_init_userdata",
                Box::new(|s| s.cloud_init_userdata = Some("#cloud-config".into())),
            ),
            (
                "boot.firmware",
                Box::new(|s| s.firmware_path = Some("/other-firmware".into())),
            ),
        ];
        for (label, mutate) in cases {
            let mut spec = minimal_spec();
            mutate(&mut spec);
            let error =
                adapt_legacy_vm_update(&meta(), "node-a", "vm-a", spec, &current, version(1))
                    .expect_err(label);
            assert!(
                matches!(error, ChvError::InvalidArgument { .. }),
                "{label} must be rejected as InvalidArgument, got {error:?}"
            );
        }
    }

    #[test]
    fn direct_resize_uses_current_compute_when_field_absent() {
        let current = current_definition();
        let intent = adapt_legacy_vm_resize(
            &meta(),
            "node-a",
            "vm-a",
            Some(3),
            None,
            None,
            &current,
            version(1),
        )
        .unwrap();
        let MutationCommand::UpdateVm { definition, .. } = intent.submission.command else {
            panic!("expected update command")
        };
        assert_eq!(definition.compute.vcpus, 3);
        assert_eq!(
            definition.compute.memory_bytes,
            current.compute.memory_bytes
        );
        assert_eq!(definition.resource_version, version(2));
    }

    #[test]
    fn create_volume_carrier_adapts_only_qualified_local_data_volumes() {
        let mut create_meta = meta();
        create_meta.desired_state_version = "1".into();
        let spec =
            br#"{"backend_class":"local","size_bytes":4096,"image_type":"raw","migratable":true}"#;
        let result = adapt_legacy_volume_mutation(
            &create_meta,
            "node-a",
            LegacyVolumeMutation::Create {
                volume_id: "vol-core-create".into(),
                volume_spec_json: spec.to_vec(),
                owner_id: "u-operator".into(),
                volume_kind: "data".into(),
            },
        )
        .expect("qualified local core create must adapt");
        assert_eq!(result.submission.expected_vm_version, None);
        assert_eq!(
            result.submission.operation_id,
            legacy_volume_operation_id(
                "node-a",
                &cellhv_core_types::VolumeId::new("vol-core-create").unwrap(),
                "op-42",
            )
            .unwrap()
        );
        let MutationCommand::CreateVolume {
            volume_id,
            source_generation,
            backend_class,
            size_bytes,
            image_type,
            migratable,
            nfs_mount_path,
            nfs_fsid,
            owner_id,
            volume_kind,
        } = result.submission.command
        else {
            panic!("expected CreateVolume");
        };
        assert_eq!(volume_id.as_str(), "vol-core-create");
        assert_eq!(source_generation, version(1));
        assert_eq!(backend_class, "local");
        assert_eq!(size_bytes, 4096);
        assert_eq!(image_type.as_deref(), Some("raw"));
        assert_eq!(migratable, Some(true));
        assert_eq!(nfs_mount_path, None);
        assert_eq!(nfs_fsid, None);
        assert_eq!(owner_id, "u-operator");
        assert_eq!(volume_kind, "data");

        // Absent class defaults to local; absent image/migratable stay unset.
        let bare = adapt_legacy_volume_mutation(
            &create_meta,
            "node-a",
            LegacyVolumeMutation::Create {
                volume_id: "vol-core-bare".into(),
                volume_spec_json: br#"{"size_bytes":2048}"#.to_vec(),
                owner_id: "u-operator".into(),
                volume_kind: "data".into(),
            },
        )
        .expect("absent class defaults to local");
        let MutationCommand::CreateVolume {
            backend_class,
            image_type,
            migratable,
            ..
        } = bare.submission.command
        else {
            panic!("expected CreateVolume");
        };
        assert_eq!(backend_class, "local");
        assert_eq!(image_type, None);
        assert_eq!(migratable, None);
    }

    #[test]
    fn create_volume_carrier_refuses_unqualified_specs_and_provenance_pre_journal() {
        let mut create_meta = meta();
        create_meta.desired_state_version = "1".into();
        let adapt = |volume_id: &str, spec: &[u8], owner_id: &str, kind: &str| {
            adapt_legacy_volume_mutation(
                &create_meta,
                "node-a",
                LegacyVolumeMutation::Create {
                    volume_id: volume_id.into(),
                    volume_spec_json: spec.to_vec(),
                    owner_id: owner_id.into(),
                    volume_kind: kind.into(),
                },
            )
        };
        let max_plus_one = chv_hypervisor_api::resources::MAX_VOLUME_BYTES as u64 + 1;
        let oversized = format!(r#"{{"size_bytes":{max_plus_one}}}"#);
        let cases: Vec<(&str, &str, Vec<u8>, &str, &str)> = vec![
            ("unsafe id", "../vol", br#"{"size_bytes":4096}"#.to_vec(), "u-operator", "data"),
            ("empty owner", "vol-bad", br#"{"size_bytes":4096}"#.to_vec(), "", "data"),
            ("path owner", "vol-bad", br#"{"size_bytes":4096}"#.to_vec(), "../owner", "data"),
            ("non-data kind", "vol-bad", br#"{"size_bytes":4096}"#.to_vec(), "u-operator", "root"),
            ("lvm class", "vol-bad", br#"{"backend_class":"lvm","size_bytes":4096}"#.to_vec(), "u-operator", "data"),
            ("nfs class", "vol-bad", br#"{"backend_class":"nfs","size_bytes":4096}"#.to_vec(), "u-operator", "data"),
            ("unknown class", "vol-bad", br#"{"backend_class":"bogus","size_bytes":4096}"#.to_vec(), "u-operator", "data"),
            (
                "nfs block",
                "vol-bad",
                br#"{"size_bytes":4096,"nfs":{"mount_path":"/mnt/x","fsid":"0x1","image_type":"raw","migratable":true}}"#.to_vec(),
                "u-operator",
                "data",
            ),
            ("nfs key", "vol-bad", br#"{"size_bytes":4096,"nfs_fsid":"0x1"}"#.to_vec(), "u-operator", "data"),
            ("export_ref", "vol-bad", br#"{"size_bytes":4096,"export_ref":"exp-1"}"#.to_vec(), "u-operator", "data"),
            ("mount_path", "vol-bad", br#"{"size_bytes":4096,"mount_path":"/mnt/x"}"#.to_vec(), "u-operator", "data"),
            ("unknown field", "vol-bad", br#"{"size_bytes":4096,"unexpected":true}"#.to_vec(), "u-operator", "data"),
            ("missing size", "vol-bad", br#"{"backend_class":"local"}"#.to_vec(), "u-operator", "data"),
            ("zero size", "vol-bad", br#"{"size_bytes":0}"#.to_vec(), "u-operator", "data"),
            ("oversized", "vol-bad", oversized.into_bytes(), "u-operator", "data"),
            ("non-string image", "vol-bad", br#"{"size_bytes":4096,"image_type":1}"#.to_vec(), "u-operator", "data"),
            ("unknown image", "vol-bad", br#"{"size_bytes":4096,"image_type":"vmdk"}"#.to_vec(), "u-operator", "data"),
            ("migratable non-bool", "vol-bad", br#"{"size_bytes":4096,"migratable":"yes"}"#.to_vec(), "u-operator", "data"),
            ("qcow2 migratable", "vol-bad", br#"{"size_bytes":4096,"image_type":"qcow2","migratable":true}"#.to_vec(), "u-operator", "data"),
            ("qcow2 non-migratable", "vol-bad", br#"{"size_bytes":4096,"image_type":"qcow2","migratable":false}"#.to_vec(), "u-operator", "data"),
            ("qcow2 undeclared migratable", "vol-bad", br#"{"size_bytes":4096,"image_type":"qcow2"}"#.to_vec(), "u-operator", "data"),
            ("invalid json", "vol-bad", b"{".to_vec(), "u-operator", "data"),
        ];
        for (label, volume_id, spec, owner, kind) in cases {
            let error = adapt(volume_id, &spec, owner, kind)
                .expect_err(&format!("{label} must be refused before journaling"));
            assert!(
                matches!(error, ChvError::InvalidArgument { .. }),
                "{label} must be InvalidArgument, got {error:?}"
            );
        }
    }

    fn adapt_restore(
        volume_id: &str,
        snapshot_name: &str,
        expected_generation: u64,
        backend_class: &str,
        spec: &[u8],
        owner: &str,
        kind: &str,
    ) -> Result<LegacyMutationIntent, ChvError> {
        let meta = meta();
        adapt_legacy_volume_mutation(
            &meta,
            "node-a",
            LegacyVolumeMutation::Restore {
                volume_id: volume_id.into(),
                snapshot_name: snapshot_name.into(),
                expected_generation,
                backend_class: backend_class.into(),
                volume_spec_json: spec.to_vec(),
                owner_id: owner.into(),
                volume_kind: kind.into(),
            },
        )
    }

    #[test]
    fn restore_volume_carrier_adapts_only_qualified_local_raw_detached_restore() {
        let result = adapt_restore(
            "vol-core-restore",
            "snap-1",
            4,
            "local",
            br#"{"image_type":"raw","migratable":true}"#,
            "u-operator",
            "data",
        )
        .expect("qualified local raw restore must adapt");
        assert_eq!(result.external_operation_id, "op-42");
        let expected_operation_id = legacy_volume_operation_id(
            "node-a",
            &cellhv_core_types::VolumeId::new("vol-core-restore").unwrap(),
            "op-42",
        )
        .unwrap();
        assert_eq!(result.submission.operation_id, expected_operation_id);
        assert_eq!(result.version.desired_generation, 7);
        let MutationCommand::RestoreVolume {
            volume_id,
            snapshot_name,
            source_generation,
            expected_generation,
            backend_class,
            volume_spec_json,
            owner_id,
            volume_kind,
        } = result.submission.command.clone()
        else {
            panic!("expected RestoreVolume");
        };
        assert_eq!(volume_id.as_str(), "vol-core-restore");
        assert_eq!(snapshot_name, "snap-1");
        assert_eq!(source_generation, version(7));
        assert_eq!(expected_generation, version(4));
        assert_eq!(backend_class, "local");
        assert_eq!(
            volume_spec_json,
            br#"{"image_type":"raw","migratable":true}"#.to_vec()
        );
        assert_eq!(owner_id, "u-operator");
        assert_eq!(volume_kind, "data");

        // Absent class/spec default to local/empty raw; null image and an
        // absent migratable are accepted.
        let bare = adapt_restore(
            "vol-core-bare",
            "snap-bare",
            1,
            "",
            br#"{"image_type":null}"#,
            "u-operator",
            "data",
        )
        .expect("bare local restore spec must adapt");
        let MutationCommand::RestoreVolume {
            backend_class,
            snapshot_name,
            ..
        } = bare.submission.command
        else {
            panic!("expected RestoreVolume");
        };
        assert_eq!(backend_class, "local");
        assert_eq!(snapshot_name, "snap-bare");
        let empty_spec = adapt_restore(
            "vol-core-empty",
            "snap-empty",
            1,
            "local",
            &[],
            "u-operator",
            "data",
        )
        .expect("an absent spec is raw");
        assert!(matches!(
            empty_spec.submission.command,
            MutationCommand::RestoreVolume { .. }
        ));

        let again = adapt_restore(
            "vol-core-restore",
            "snap-1",
            4,
            "local",
            br#"{"image_type":"raw","migratable":true}"#,
            "u-operator",
            "data",
        )
        .unwrap();
        assert_eq!(result, again, "retry must adapt byte-identically");
    }

    #[test]
    fn restore_volume_carrier_refuses_unqualified_requests_pre_journal() {
        type RestoreCase<'a> = (
            &'a str,
            &'a str,
            &'a str,
            u64,
            &'a str,
            Vec<u8>,
            &'a str,
            &'a str,
        );
        let cases: Vec<RestoreCase<'_>> = vec![
            ("unsafe volume id", "../vol", "snap-1", 1, "local", Vec::new(), "u-operator", "data"),
            ("unsafe snapshot path", "vol-bad", "../snap", 1, "local", Vec::new(), "u-operator", "data"),
            ("empty snapshot", "vol-bad", "", 1, "local", Vec::new(), "u-operator", "data"),
            ("whitespace snapshot", "vol-bad", " snap-1 ", 1, "local", Vec::new(), "u-operator", "data"),
            ("prefixed snapshot", "vol-bad", "snapshot_name=snap-1", 1, "local", Vec::new(), "u-operator", "data"),
            ("zero expected generation", "vol-bad", "snap-1", 0, "local", Vec::new(), "u-operator", "data"),
            ("empty owner", "vol-bad", "snap-1", 1, "local", Vec::new(), "", "data"),
            ("path owner", "vol-bad", "snap-1", 1, "local", Vec::new(), "../owner", "data"),
            ("non-data kind", "vol-bad", "snap-1", 1, "local", Vec::new(), "u-operator", "root"),
            ("unknown class", "vol-bad", "snap-1", 1, "bogus", Vec::new(), "u-operator", "data"),
            ("lvm class", "vol-bad", "snap-1", 1, "lvm", Vec::new(), "u-operator", "data"),
            ("ceph class", "vol-bad", "snap-1", 1, "ceph", Vec::new(), "u-operator", "data"),
            ("nfs class", "vol-bad", "snap-1", 1, "nfs", Vec::new(), "u-operator", "data"),
            ("nfs block", "vol-bad", "snap-1", 1, "local", br#"{"nfs":{"mount_path":"/mnt/x","fsid":"0x1","image_type":"raw","migratable":true}}"#.to_vec(), "u-operator", "data"),
            ("nfs key", "vol-bad", "snap-1", 1, "local", br#"{"image_type":"raw","nfs_fsid":"0x1"}"#.to_vec(), "u-operator", "data"),
            ("export_ref", "vol-bad", "snap-1", 1, "local", br#"{"export_ref":"exp-1"}"#.to_vec(), "u-operator", "data"),
            ("mount_path", "vol-bad", "snap-1", 1, "local", br#"{"mount_path":"/mnt/x"}"#.to_vec(), "u-operator", "data"),
            ("unknown field", "vol-bad", "snap-1", 1, "local", br#"{"image_type":"raw","unexpected":true}"#.to_vec(), "u-operator", "data"),
            ("size field", "vol-bad", "snap-1", 1, "local", br#"{"size_bytes":4096}"#.to_vec(), "u-operator", "data"),
            ("qcow2", "vol-bad", "snap-1", 1, "local", br#"{"image_type":"qcow2"}"#.to_vec(), "u-operator", "data"),
            ("qcow2 nullable", "vol-bad", "snap-1", 1, "local", br#"{"image_type":"qcow2","migratable":false}"#.to_vec(), "u-operator", "data"),
            ("unknown image", "vol-bad", "snap-1", 1, "local", br#"{"image_type":"vmdk"}"#.to_vec(), "u-operator", "data"),
            ("non-string image", "vol-bad", "snap-1", 1, "local", br#"{"image_type":1}"#.to_vec(), "u-operator", "data"),
            ("migratable non-bool", "vol-bad", "snap-1", 1, "local", br#"{"migratable":"yes"}"#.to_vec(), "u-operator", "data"),
            ("non-object spec", "vol-bad", "snap-1", 1, "local", b"[]".to_vec(), "u-operator", "data"),
            ("invalid json", "vol-bad", "snap-1", 1, "local", b"{".to_vec(), "u-operator", "data"),
        ];
        for (label, volume_id, snapshot_name, expected_generation, class, spec, owner, kind) in
            cases
        {
            let error = adapt_restore(
                volume_id,
                snapshot_name,
                expected_generation,
                class,
                &spec,
                owner,
                kind,
            )
            .expect_err(&format!("{label} must be refused before journaling"));
            assert!(
                matches!(error, ChvError::InvalidArgument { .. }),
                "{label} must be InvalidArgument, got {error:?}"
            );
        }
    }

    #[allow(clippy::too_many_arguments)] // mirrors the resize carrier fields
    fn adapt_resize(
        volume_id: &str,
        expected_generation: u64,
        backend_class: &str,
        spec: &[u8],
        owner: &str,
        kind: &str,
        current: u64,
        new: u64,
    ) -> Result<LegacyMutationIntent, ChvError> {
        let meta = meta();
        adapt_legacy_volume_mutation(
            &meta,
            "node-a",
            LegacyVolumeMutation::Resize {
                volume_id: volume_id.into(),
                expected_generation,
                backend_class: backend_class.into(),
                volume_spec_json: spec.to_vec(),
                owner_id: owner.into(),
                volume_kind: kind.into(),
                current_size_bytes: current,
                new_size_bytes: new,
                attached_vm_id: String::new(),
                online: false,
                attachment_id: String::new(),
            },
        )
    }

    #[test]
    fn resize_volume_carrier_adapts_only_qualified_local_raw_detached_growth() {
        let result = adapt_resize(
            "vol-core-resize",
            4,
            "local",
            br#"{"image_type":"raw","migratable":true}"#,
            "u-operator",
            "data",
            4096,
            8192,
        )
        .expect("qualified local raw resize must adapt");
        assert_eq!(result.external_operation_id, "op-42");
        assert_eq!(
            result.submission.operation_id,
            legacy_volume_operation_id(
                "node-a",
                &cellhv_core_types::VolumeId::new("vol-core-resize").unwrap(),
                "op-42",
            )
            .unwrap()
        );
        assert_eq!(result.version.desired_generation, 7);
        let MutationCommand::ResizeVolume {
            volume_id,
            source_generation,
            expected_generation,
            backend_class,
            size_bytes,
            current_size_bytes,
            image_type,
            migratable,
            nfs_mount_path,
            nfs_fsid,
            owner_id,
            volume_kind,
            attached_vm_id,
            online,
            attachment_id,
        } = result.submission.command
        else {
            panic!("expected ResizeVolume");
        };
        assert!(attached_vm_id.is_none());
        assert!(!online);
        assert!(attachment_id.is_none());
        assert_eq!(volume_id.as_str(), "vol-core-resize");
        assert_eq!(source_generation, version(7));
        assert_eq!(expected_generation, version(4));
        assert_eq!(backend_class, "local");
        assert_eq!(size_bytes, 8192);
        assert_eq!(current_size_bytes, 4096);
        assert_eq!(image_type.as_deref(), Some("raw"));
        assert_eq!(migratable, Some(true));
        assert!(nfs_mount_path.is_none());
        assert!(nfs_fsid.is_none());
        assert_eq!(owner_id, "u-operator");
        assert_eq!(volume_kind, "data");

        // Absent class/image/migratable default to local/absent; absent spec
        // is accepted as raw.
        let bare = adapt_resize(
            "vol-core-bare",
            1,
            "",
            &[],
            "u-operator",
            "data",
            1024,
            2048,
        )
        .expect("bare local resize spec must adapt");
        let MutationCommand::ResizeVolume {
            backend_class,
            image_type,
            migratable,
            ..
        } = bare.submission.command
        else {
            panic!("expected ResizeVolume");
        };
        assert_eq!(backend_class, "local");
        assert_eq!(image_type, None);
        assert_eq!(migratable, None);
    }

    #[test]
    fn resize_volume_carrier_refuses_unqualified_requests_pre_journal() {
        let max_plus_one = chv_hypervisor_api::resources::MAX_VOLUME_BYTES as u64 + 1;
        let oversized = r#"{"image_type":"raw"}"#.to_string();
        type ResizeCase<'a> = (
            &'a str,
            &'a str,
            u64,
            &'a str,
            Vec<u8>,
            &'a str,
            &'a str,
            u64,
            u64,
        );
        let cases: Vec<ResizeCase<'_>> = vec![
            ("unsafe id", "../vol", 1, "local", oversized.clone().into_bytes(), "u-operator", "data", 4096, 8192),
            ("empty owner", "vol-bad", 1, "local", oversized.clone().into_bytes(), "", "data", 4096, 8192),
            ("path owner", "vol-bad", 1, "local", oversized.clone().into_bytes(), "../owner", "data", 4096, 8192),
            ("non-data kind", "vol-bad", 1, "local", oversized.clone().into_bytes(), "u-operator", "root", 4096, 8192),
            ("unknown class", "vol-bad", 1, "bogus", oversized.clone().into_bytes(), "u-operator", "data", 4096, 8192),
            ("lvm class", "vol-bad", 1, "lvm", oversized.clone().into_bytes(), "u-operator", "data", 4096, 8192),
            ("ceph class", "vol-bad", 1, "ceph", oversized.clone().into_bytes(), "u-operator", "data", 4096, 8192),
            ("nfs class", "vol-bad", 1, "nfs", oversized.clone().into_bytes(), "u-operator", "data", 4096, 8192),
            ("zero expected generation", "vol-bad", 0, "local", oversized.clone().into_bytes(), "u-operator", "data", 4096, 8192),
            ("zero current", "vol-bad", 1, "local", oversized.clone().into_bytes(), "u-operator", "data", 0, 8192),
            ("zero new", "vol-bad", 1, "local", oversized.clone().into_bytes(), "u-operator", "data", 4096, 0),
            ("equal", "vol-bad", 1, "local", oversized.clone().into_bytes(), "u-operator", "data", 4096, 4096),
            ("shrink", "vol-bad", 1, "local", oversized.clone().into_bytes(), "u-operator", "data", 4096, 2048),
            ("oversized current", "vol-bad", 1, "local", oversized.clone().into_bytes(), "u-operator", "data", max_plus_one, max_plus_one + 1),
            ("oversized new", "vol-bad", 1, "local", oversized.clone().into_bytes(), "u-operator", "data", 4096, max_plus_one),
            ("nfs block", "vol-bad", 1, "local", br#"{"nfs":{"mount_path":"/mnt/x","fsid":"0x1","image_type":"raw","migratable":true}}"#.to_vec(), "u-operator", "data", 4096, 8192),
            ("nfs key", "vol-bad", 1, "local", br#"{"image_type":"raw","nfs_fsid":"0x1"}"#.to_vec(), "u-operator", "data", 4096, 8192),
            ("export_ref", "vol-bad", 1, "local", br#"{"export_ref":"exp-1"}"#.to_vec(), "u-operator", "data", 4096, 8192),
            ("mount_path", "vol-bad", 1, "local", br#"{"mount_path":"/mnt/x"}"#.to_vec(), "u-operator", "data", 4096, 8192),
            ("unknown field", "vol-bad", 1, "local", br#"{"image_type":"raw","unexpected":true}"#.to_vec(), "u-operator", "data", 4096, 8192),
            ("qcow2", "vol-bad", 1, "local", br#"{"image_type":"qcow2"}"#.to_vec(), "u-operator", "data", 4096, 8192),
            ("unknown image", "vol-bad", 1, "local", br#"{"image_type":"vmdk"}"#.to_vec(), "u-operator", "data", 4096, 8192),
            ("non-string image", "vol-bad", 1, "local", br#"{"image_type":1}"#.to_vec(), "u-operator", "data", 4096, 8192),
            ("migratable non-bool", "vol-bad", 1, "local", br#"{"migratable":"yes"}"#.to_vec(), "u-operator", "data", 4096, 8192),
            ("invalid json", "vol-bad", 1, "local", b"{".to_vec(), "u-operator", "data", 4096, 8192),
        ];
        for (label, volume_id, expected_generation, class, spec, owner, kind, current, new) in cases
        {
            let error = adapt_resize(
                volume_id,
                expected_generation,
                class,
                &spec,
                owner,
                kind,
                current,
                new,
            )
            .expect_err(&format!("{label} must be refused before journaling"));
            assert!(
                matches!(error, ChvError::InvalidArgument { .. }),
                "{label} must be InvalidArgument, got {error:?}"
            );
        }
    }

    #[test]
    fn restore_snapshot_carrier_adapts_relative_and_absolute_paths() {
        let relative = adapt_legacy_vm_mutation(
            &meta(),
            "node-a",
            LegacyVmMutation::RestoreSnapshot {
                vm_id: "vm-core-restore".into(),
                snapshot_path: "snap-01".into(),
                expected_generation: 7,
                restore_options: Default::default(),
            },
            version(7),
        )
        .expect("relative safe snapshot path must adapt");
        let MutationCommand::RestoreSnapshot {
            vm_id,
            snapshot_path,
            expected_generation,
            restore_options,
        } = relative.submission.command.clone()
        else {
            panic!("expected RestoreSnapshot");
        };
        assert_eq!(vm_id.as_str(), "vm-core-restore");
        assert_eq!(snapshot_path, "snap-01");
        assert_eq!(expected_generation, version(7));
        assert_eq!(
            restore_options,
            chv_common::restore_options::RestoreOptions::default()
        );
        assert_eq!(
            relative.submission.idempotency_scope,
            "control-plane-node.v1/node/6:node-a/vm/15:vm-core-restore"
        );
        assert_eq!(relative.version.desired_generation, 7);
        assert_eq!(relative.submission.metadata.legacy_generation, Some(7));
        assert_eq!(relative.external_operation_id, "op-42");
        assert_eq!(
            relative.submission.operation_id,
            legacy_operation_id("node-a", &VmId::new("vm-core-restore").unwrap(), "op-42").unwrap()
        );

        let absolute_path = "/var/lib/chv/vms/vm-core-restore/snapshots/snap-abs.v1";
        let absolute = adapt_legacy_vm_mutation(
            &meta(),
            "node-a",
            LegacyVmMutation::RestoreSnapshot {
                vm_id: "vm-core-restore".into(),
                snapshot_path: absolute_path.into(),
                expected_generation: 7,
                restore_options: Default::default(),
            },
            version(7),
        )
        .expect("absolute structurally valid snapshot path must adapt");
        assert_eq!(
            absolute.submission.command,
            MutationCommand::RestoreSnapshot {
                vm_id: VmId::new("vm-core-restore").unwrap(),
                snapshot_path: absolute_path.into(),
                expected_generation: version(7),
                restore_options: Default::default(),
            }
        );
        assert_ne!(
            absolute.submission.command,
            MutationCommand::RestoreSnapshot {
                vm_id: VmId::new("vm-core-restore").unwrap(),
                snapshot_path: absolute_path.into(),
                expected_generation: version(8),
                restore_options: Default::default(),
            },
            "a changed expected generation must change the command identity"
        );

        let again = adapt_legacy_vm_mutation(
            &meta(),
            "node-a",
            LegacyVmMutation::RestoreSnapshot {
                vm_id: "vm-core-restore".into(),
                snapshot_path: absolute_path.into(),
                expected_generation: 7,
                restore_options: Default::default(),
            },
            version(7),
        )
        .unwrap();
        assert_eq!(absolute, again, "retry must adapt byte-identically");

        let boundary_path = format!("/{}/b", "a".repeat(4093));
        assert_eq!(boundary_path.len(), 4096);
        adapt_legacy_vm_mutation(
            &meta(),
            "node-a",
            LegacyVmMutation::RestoreSnapshot {
                vm_id: "vm-core-restore".into(),
                snapshot_path: boundary_path,
                expected_generation: 7,
                restore_options: Default::default(),
            },
            version(7),
        )
        .expect("exact 4096-byte snapshot path must adapt");
    }

    #[test]
    fn restore_snapshot_carrier_refuses_unqualified_requests_pre_journal() {
        let long_path = format!("/{}", "a".repeat(4096));
        let over_boundary_path = format!("/{}/b", "a".repeat(4094));
        assert_eq!(over_boundary_path.len(), 4097);
        let cases: Vec<(&str, &str, String, u64)> = vec![
            ("unsafe vm id slash", "../vm", "snap-1".into(), 1),
            ("unsafe vm id traversal", "..", "snap-1".into(), 1),
            ("unsafe vm id whitespace", "vm bad", "snap-1".into(), 1),
            ("unsafe vm id empty", "", "snap-1".into(), 1),
            ("empty path", "vm-a", String::new(), 1),
            ("dot path", "vm-a", ".".into(), 1),
            ("dotdot path", "vm-a", "..".into(), 1),
            ("relative multi component", "vm-a", "a/b".into(), 1),
            ("backslash separator", "vm-a", "a\\b".into(), 1),
            (
                "absolute backslash separator",
                "vm-a",
                "/var\\snap".into(),
                1,
            ),
            ("over boundary", "vm-a", over_boundary_path, 1),
            ("trailing slash", "vm-a", "snap-1/".into(), 1),
            ("double slash", "vm-a", "/var//snap".into(), 1),
            ("dot segment", "vm-a", "/var/./snap".into(), 1),
            ("parent traversal", "vm-a", "/var/../snap".into(), 1),
            ("root only", "vm-a", "/".into(), 1),
            ("root with slash", "vm-a", "//".into(), 1),
            ("nul byte", "vm-a", "snap\0-1".into(), 1),
            ("unsafe final name", "vm-a", "/var/snap name".into(), 1),
            ("traversal final name", "vm-a", "/var/..".into(), 1),
            ("double dot final name", "vm-a", "/var/snap..1".into(), 1),
            ("too long", "vm-a", long_path, 1),
            ("zero expected generation", "vm-a", "snap-1".into(), 0),
            (
                "overflow expected generation",
                "vm-a",
                "snap-1".into(),
                (i64::MAX as u64) + 1,
            ),
            (
                "u64 max expected generation",
                "vm-a",
                "snap-1".into(),
                u64::MAX,
            ),
        ];
        for (label, vm_id, snapshot_path, expected_generation) in cases {
            let error = adapt_legacy_vm_mutation(
                &meta(),
                "node-a",
                LegacyVmMutation::RestoreSnapshot {
                    vm_id: vm_id.into(),
                    snapshot_path,
                    expected_generation,
                    restore_options: Default::default(),
                },
                version(1),
            )
            .expect_err(&format!("{label} must be refused before journaling"));
            assert!(
                matches!(error, ChvError::InvalidArgument { .. }),
                "{label} must be InvalidArgument, got {error:?}"
            );
        }
    }

    #[test]
    fn restore_options_from_proto_maps_valid_and_refuses_invalid_before_side_effects() {
        use chv_common::restore_options::{MemoryRestoreMode, RestoreOptions};

        let default = restore_options_from_proto(None, 0).expect("omitted options");
        assert_eq!(default, RestoreOptions::default());
        assert!(!default.is_some());

        let copy = restore_options_from_proto(Some(true), proto::MemoryRestoreMode::Copy as i32)
            .expect("explicit Copy");
        assert_eq!(
            copy,
            RestoreOptions {
                prefault: Some(true),
                memory_restore_mode: Some(MemoryRestoreMode::Copy),
            }
        );

        let ondemand =
            restore_options_from_proto(Some(false), proto::MemoryRestoreMode::Ondemand as i32)
                .expect("explicit OnDemand");
        assert_eq!(
            ondemand,
            RestoreOptions {
                prefault: Some(false),
                memory_restore_mode: Some(MemoryRestoreMode::OnDemand),
            }
        );

        let conflict =
            restore_options_from_proto(Some(true), proto::MemoryRestoreMode::Ondemand as i32)
                .expect_err("prefault + OnDemand must be refused");
        assert!(
            matches!(&conflict, ChvError::InvalidArgument { field, reason }
                if *field == "memory_restore_mode"
                    && reason.contains("'prefault' cannot be combined with 'memory_restore_mode=ondemand'")),
            "unexpected conflict: {conflict:?}"
        );

        let unknown = restore_options_from_proto(None, 99).expect_err("unknown enum must fail");
        assert!(
            matches!(&unknown, ChvError::InvalidArgument { field, reason }
                if *field == "memory_restore_mode"
                    && reason.contains("unknown memory_restore_mode enum value 99")),
            "unexpected unknown enum error: {unknown:?}"
        );
    }

    #[test]
    fn restore_snapshot_carrier_adapts_explicit_options_and_refuses_conflict() {
        use chv_common::restore_options::{MemoryRestoreMode, RestoreOptions};

        let options = RestoreOptions {
            prefault: Some(false),
            memory_restore_mode: Some(MemoryRestoreMode::OnDemand),
        };
        let adapted = adapt_legacy_vm_mutation(
            &meta(),
            "node-a",
            LegacyVmMutation::RestoreSnapshot {
                vm_id: "vm-core-restore-opt".into(),
                snapshot_path: "snap-01".into(),
                expected_generation: 7,
                restore_options: options,
            },
            version(7),
        )
        .expect("explicit restore options must adapt");
        assert_eq!(
            adapted.submission.command,
            MutationCommand::RestoreSnapshot {
                vm_id: VmId::new("vm-core-restore-opt").unwrap(),
                snapshot_path: "snap-01".into(),
                expected_generation: version(7),
                restore_options: options,
            }
        );
        assert_ne!(
            adapted.submission.command,
            MutationCommand::RestoreSnapshot {
                vm_id: VmId::new("vm-core-restore-opt").unwrap(),
                snapshot_path: "snap-01".into(),
                expected_generation: version(7),
                restore_options: Default::default(),
            },
            "explicit options must change command identity"
        );

        let invalid = adapt_legacy_vm_mutation(
            &meta(),
            "node-a",
            LegacyVmMutation::RestoreSnapshot {
                vm_id: "vm-core-restore-opt".into(),
                snapshot_path: "snap-01".into(),
                expected_generation: 7,
                restore_options: RestoreOptions {
                    prefault: Some(true),
                    memory_restore_mode: Some(MemoryRestoreMode::OnDemand),
                },
            },
            version(7),
        )
        .expect_err("invalid options must refuse before journaling");
        assert!(
            matches!(&invalid, ChvError::InvalidArgument { field, reason }
                if *field == "memory_restore_mode"
                    && reason.contains("'prefault' cannot be combined with 'memory_restore_mode=ondemand'")),
            "unexpected invalid error: {invalid:?}"
        );
    }

    fn migrate_input(role: proto::MigrationRole) -> CoreMigrateVmInput {
        CoreMigrateVmInput {
            migration_id: "mig-1".into(),
            vm_id: "vm-1".into(),
            source_node_id: "node-a".into(),
            destination_node_id: "node-b".into(),
            role: role as i32,
            mode: Some(proto::MigrationMode::SharedStorageMemory as i32),
            pause_first: false,
            volume_authorization_count: 0,
            receiver_url: "tcp://10.0.0.2:49152".into(),
            downtime_ms: None,
            timeout_s: None,
            timeout_strategy: None,
            connections: None,
            stream_security: chv_common::migration_tls::MIGRATION_STREAM_SECURITY_TLS_REQUIRED,
            migration_tls_ca_sha256: "a".repeat(64),
            destination_receiver_url: None,
            expected_placement_generation: 4,
            handoff_epoch: 5,
            expected_vm_version: 2,
            destination_vm_definition_json: Vec::new(),
        }
    }

    fn destination_meta() -> LegacyRequestMeta {
        let mut meta = meta();
        meta.target_node_id = "node-b".into();
        meta
    }

    #[test]
    fn migrate_source_builds_deterministic_core_command_and_replays_identically() {
        let input = migrate_input(proto::MigrationRole::Source);
        let intent = adapt_core_migrate_vm(&meta(), "node-a", input.clone())
            .expect("source migration must adapt");
        let migration_id = MigrationId::new("mig-1").unwrap();
        let vm_id = VmId::new("vm-1").unwrap();
        assert_eq!(
            intent.submission.operation_id,
            migration_operation_id(&migration_id, MigrationRole::Source).unwrap()
        );
        assert_eq!(
            intent.submission.operation_id.as_str(),
            "migration:mig-1:source"
        );
        assert!(!intent
            .submission
            .operation_id
            .as_str()
            .starts_with(LEGACY_OPERATION_ID_PREFIX));
        assert_eq!(
            intent.submission.command,
            MutationCommand::MigrateVm {
                migration_id: migration_id.clone(),
                vm_id: vm_id.clone(),
                role: MigrationRole::Source,
                peer_node_id: HostId::new("node-b").unwrap(),
                mode: MigrationMode::SharedStorageMemory,
                expected_placement_generation: version(4),
                handoff_epoch: version(5),
                receiver_url: "tcp://10.0.0.2:49152".into(),
                destination_vm_definition: None,
                downtime_ms: None,
                timeout_s: None,
                timeout_strategy: None,
                connections: None,
                stream_security: chv_common::migration_tls::MIGRATION_STREAM_SECURITY_TLS_REQUIRED,
                migration_tls_ca_sha256: "a".repeat(64),
            }
        );
        assert_eq!(intent.submission.expected_vm_version, Some(version(2)));
        assert_eq!(intent.submission.metadata.requested_by, "controller-a");
        assert_eq!(intent.submission.metadata.external_operation_id, "op-42");
        assert_eq!(
            intent.submission.metadata.request_unix_ms,
            1_700_000_000_000
        );
        assert_eq!(intent.submission.metadata.legacy_generation, Some(7));
        assert!(intent.submission.idempotency_scope.contains("node-a"));
        assert!(intent.submission.idempotency_scope.contains("vm-1"));
        assert!(intent.submission.idempotency_scope.contains("source"));
        assert_eq!(
            intent.submission.idempotency_key.as_str(),
            "operation/5:op-42/generation/1:7"
        );

        let again =
            adapt_core_migrate_vm(&meta(), "node-a", input).expect("identical retry must adapt");
        assert_eq!(intent, again, "retry must be byte-identical for replay");
    }

    /// Issue #1247: explicit non-default tuning is carried into the Core
    /// command; CHV defaults stay `None` so legacy canonical JSON and
    /// fingerprints remain byte-identical. Raw invalid values fail closed
    /// before journaling.
    #[test]
    fn migrate_source_carries_explicit_tuning_and_defaults_stay_none() {
        use chv_common::migration_tuning::MigrationTimeoutStrategy;

        let mut explicit = migrate_input(proto::MigrationRole::Source);
        explicit.downtime_ms = Some(750);
        explicit.timeout_s = Some(120);
        explicit.timeout_strategy = Some(proto::MigrationTimeoutStrategy::Ignore as i32);
        explicit.connections = Some(4);
        let intent = adapt_core_migrate_vm(&meta(), "node-a", explicit)
            .expect("valid explicit tuning must adapt");
        let MutationCommand::MigrateVm {
            downtime_ms,
            timeout_s,
            timeout_strategy,
            connections,
            ..
        } = intent.submission.command
        else {
            panic!("expected MigrateVm");
        };
        assert_eq!(downtime_ms, Some(750));
        assert_eq!(timeout_s, Some(120));
        assert_eq!(timeout_strategy, Some(MigrationTimeoutStrategy::Ignore));
        assert_eq!(connections, Some(4));

        // Explicit CHV defaults resolve identically to an absent legacy
        // request and are stored as None to preserve canonical fingerprints.
        let mut defaults = migrate_input(proto::MigrationRole::Source);
        defaults.downtime_ms = Some(300);
        defaults.timeout_s = Some(3600);
        defaults.timeout_strategy = Some(proto::MigrationTimeoutStrategy::Cancel as i32);
        defaults.connections = Some(1);
        let intent = adapt_core_migrate_vm(&meta(), "node-a", defaults)
            .expect("explicit CHV defaults must adapt");
        let MutationCommand::MigrateVm {
            downtime_ms,
            timeout_s,
            timeout_strategy,
            connections,
            ..
        } = intent.submission.command
        else {
            panic!("expected MigrateVm");
        };
        assert_eq!(
            (downtime_ms, timeout_s, timeout_strategy, connections),
            (None, None, None, None)
        );

        for (label, mutate) in [
            (
                "zero downtime",
                (|input: &mut CoreMigrateVmInput| input.downtime_ms = Some(0))
                    as fn(&mut CoreMigrateVmInput),
            ),
            ("zero timeout", |input: &mut CoreMigrateVmInput| {
                input.timeout_s = Some(0)
            }),
            ("zero connections", |input: &mut CoreMigrateVmInput| {
                input.connections = Some(0)
            }),
            ("too many connections", |input: &mut CoreMigrateVmInput| {
                input.connections = Some(129)
            }),
            ("unknown strategy", |input: &mut CoreMigrateVmInput| {
                input.timeout_strategy = Some(99)
            }),
        ] {
            let mut input = migrate_input(proto::MigrationRole::Source);
            mutate(&mut input);
            let error = adapt_core_migrate_vm(&meta(), "node-a", input)
                .expect_err(&format!("{label} must be refused"));
            assert!(
                matches!(
                    error,
                    ChvError::InvalidArgument { ref field, .. }
                        if field.starts_with("config.")
                ),
                "{label} must be InvalidArgument naming config tuning, got {error:?}"
            );
        }

        // The Core admission path only permits tcp:// receiver URLs, so a
        // unix URL with multiple connections is refused before journaling
        // (the adapter independently refuses connections > 1 for unix URLs
        // before any HTTP call).
        let mut unix_multi = migrate_input(proto::MigrationRole::Source);
        unix_multi.receiver_url = "unix:/run/chv/mig.sock".into();
        unix_multi.stream_security =
            chv_common::migration_tls::MIGRATION_STREAM_SECURITY_UNSPECIFIED;
        unix_multi.migration_tls_ca_sha256.clear();
        unix_multi.connections = Some(2);
        let error = adapt_core_migrate_vm(&meta(), "node-a", unix_multi)
            .expect_err("unix multi-connect must be refused");
        assert!(
            matches!(
                error,
                ChvError::InvalidArgument { .. } | ChvError::Precondition { .. }
            ),
            "unix multi-connect must be refused fail-closed, got {error:?}"
        );
    }

    #[test]
    fn migration_send_options_from_proto_defaults_and_rejects_invalid() {
        use chv_common::migration_tuning::{MigrationSendOptions, MigrationTimeoutStrategy};

        assert_eq!(
            migration_send_options_from_proto(None).unwrap(),
            MigrationSendOptions::default()
        );
        let absent = proto::MigrationConfig::default();
        assert_eq!(
            migration_send_options_from_proto(Some(&absent)).unwrap(),
            MigrationSendOptions::default()
        );
        let explicit = proto::MigrationConfig {
            downtime_ms: Some(750),
            timeout_s: Some(120),
            timeout_strategy: Some(proto::MigrationTimeoutStrategy::Ignore as i32),
            connections: Some(4),
            ..Default::default()
        };
        assert_eq!(
            migration_send_options_from_proto(Some(&explicit)).unwrap(),
            MigrationSendOptions {
                downtime_ms: 750,
                timeout_s: 120,
                timeout_strategy: MigrationTimeoutStrategy::Ignore,
                connections: 4,
            }
        );
        for (label, config) in [
            (
                "zero downtime",
                proto::MigrationConfig {
                    downtime_ms: Some(0),
                    ..Default::default()
                },
            ),
            (
                "zero timeout",
                proto::MigrationConfig {
                    timeout_s: Some(0),
                    ..Default::default()
                },
            ),
            (
                "zero connections",
                proto::MigrationConfig {
                    connections: Some(0),
                    ..Default::default()
                },
            ),
            (
                "too many connections",
                proto::MigrationConfig {
                    connections: Some(129),
                    ..Default::default()
                },
            ),
            (
                "unknown strategy",
                proto::MigrationConfig {
                    timeout_strategy: Some(99),
                    ..Default::default()
                },
            ),
        ] {
            let error = migration_send_options_from_proto(Some(&config))
                .expect_err(&format!("{label} must be refused"));
            assert!(
                matches!(error, ChvError::InvalidArgument { .. }),
                "{label} must be InvalidArgument, got {error:?}"
            );
        }
    }

    #[test]
    fn migrate_destination_uses_local_receiver_url_and_rejects_caller_url() {
        let mut input = migrate_input(proto::MigrationRole::Destination);
        input.receiver_url.clear();
        input.destination_receiver_url = Some("tcp://10.0.0.9:49200".into());
        let intent = adapt_core_migrate_vm(&destination_meta(), "node-b", input.clone())
            .expect("destination migration must adapt");
        let migration_id = MigrationId::new("mig-1").unwrap();
        let vm_id = VmId::new("vm-1").unwrap();
        assert_eq!(
            intent.submission.operation_id,
            migration_operation_id(&migration_id, MigrationRole::Destination).unwrap()
        );
        assert_eq!(
            intent.submission.operation_id.as_str(),
            "migration:mig-1:destination"
        );
        assert_eq!(
            intent.submission.command,
            MutationCommand::MigrateVm {
                migration_id,
                vm_id,
                role: MigrationRole::Destination,
                peer_node_id: HostId::new("node-a").unwrap(),
                mode: MigrationMode::SharedStorageMemory,
                expected_placement_generation: version(4),
                handoff_epoch: version(5),
                receiver_url: "tcp://10.0.0.9:49200".into(),
                destination_vm_definition: None,
                downtime_ms: None,
                timeout_s: None,
                timeout_strategy: None,
                connections: None,
                stream_security: chv_common::migration_tls::MIGRATION_STREAM_SECURITY_TLS_REQUIRED,
                migration_tls_ca_sha256: "a".repeat(64),
            }
        );

        input.receiver_url = "tcp://10.0.0.99:49152".into();
        let error = adapt_core_migrate_vm(&destination_meta(), "node-b", input)
            .expect_err("destination must refuse a caller-supplied receiver URL");
        assert!(
            matches!(error, ChvError::InvalidArgument { ref field, .. } if field == "config.receiver_url"),
            "{error:?}"
        );
    }

    #[test]
    fn migrate_idempotency_scope_and_key_replay_and_conflict_through_core_service() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut service = OperationService::create_new(
            &directory.path().join("core.db"),
            &HostIdentity {
                id: HostId::new("node-b").unwrap(),
                resource_version: version(1),
            },
        )
        .unwrap();
        let mut create_meta = meta();
        create_meta.target_node_id = "node-b".into();
        create_meta.desired_state_version = "1".into();
        let create = adapt_legacy_vm_mutation(
            &create_meta,
            "node-b",
            LegacyVmMutation::Create {
                vm_id: "vm-1".into(),
                spec: Box::new(minimal_spec()),
            },
            version(1),
        )
        .unwrap();
        service.submit(create.submission).unwrap();

        let mut input = migrate_input(proto::MigrationRole::Destination);
        input.receiver_url.clear();
        input.destination_receiver_url = Some("tcp://10.0.0.9:49200".into());
        input.expected_vm_version = 1;
        let intent = adapt_core_migrate_vm(&destination_meta(), "node-b", input.clone()).unwrap();
        let accepted = service.submit(intent.submission.clone()).unwrap();
        assert_eq!(
            accepted.operation.id.as_str(),
            "migration:mig-1:destination"
        );
        let replay = service.submit(intent.submission).unwrap();
        assert_eq!(
            replay.operation.id.as_str(),
            "migration:mig-1:destination",
            "same operation_id replay must return the same migration operation/migration_id"
        );
        assert_eq!(
            replay.disposition,
            cellhv_core_operations::Acceptance::Replay
        );

        let mut changed = input;
        changed.source_node_id = "node-c".into();
        let changed_intent = adapt_core_migrate_vm(&destination_meta(), "node-b", changed).unwrap();
        let error = service.submit(changed_intent.submission).unwrap_err();
        assert_eq!(
            error.class(),
            cellhv_core_operations::ErrorClass::Conflict,
            "changed source/destination/mode under the same operation_id must CONFLICT: {error:?}"
        );
    }

    #[test]
    fn migrate_refuses_absent_unknown_and_legacy_modes_and_pause_first() {
        for mode in [
            None,
            Some(proto::MigrationMode::Unspecified as i32),
            Some(proto::MigrationMode::LocalPrecopy as i32),
            Some(999),
        ] {
            let mut input = migrate_input(proto::MigrationRole::Source);
            input.mode = mode;
            let error = adapt_core_migrate_vm(&meta(), "node-a", input)
                .expect_err("non-shared mode must fail closed");
            assert!(
                matches!(error, ChvError::InvalidArgument { ref field, .. } if field == "config.mode"),
                "mode {mode:?}: {error:?}"
            );
        }

        let mut paused = migrate_input(proto::MigrationRole::Source);
        paused.pause_first = true;
        let error = adapt_core_migrate_vm(&meta(), "node-a", paused)
            .expect_err("pause_first with shared mode must be refused");
        assert!(
            matches!(
                error,
                ChvError::Precondition { ref code, .. }
                    if code == "MIGRATION_PAUSE_FIRST_UNSUPPORTED"
            ),
            "{error:?}"
        );

        let mut authorized = migrate_input(proto::MigrationRole::Source);
        authorized.volume_authorization_count = 1;
        let error = adapt_core_migrate_vm(&meta(), "node-a", authorized)
            .expect_err("shared storage must not carry volume authorizations");
        assert!(
            matches!(error, ChvError::InvalidArgument { .. }),
            "{error:?}"
        );
    }

    #[test]
    fn migrate_refuses_missing_or_invalid_role_fields_urls_and_fences() {
        for role in [proto::MigrationRole::Unspecified as i32, 99] {
            let mut input = migrate_input(proto::MigrationRole::Source);
            input.role = role;
            let error = adapt_core_migrate_vm(&meta(), "node-a", input)
                .expect_err("UNSPECIFIED/unknown role must fail closed");
            assert!(
                matches!(error, ChvError::InvalidArgument { ref field, .. } if field == "role"),
                "{error:?}"
            );
        }

        let mut same_nodes = migrate_input(proto::MigrationRole::Source);
        same_nodes.destination_node_id = "node-a".into();
        assert!(matches!(
            adapt_core_migrate_vm(&meta(), "node-a", same_nodes),
            Err(ChvError::InvalidArgument { .. })
        ));

        let mut zero_placement = migrate_input(proto::MigrationRole::Source);
        zero_placement.expected_placement_generation = 0;
        assert!(matches!(
            adapt_core_migrate_vm(&meta(), "node-a", zero_placement),
            Err(ChvError::InvalidArgument { .. })
        ));
        let mut zero_epoch = migrate_input(proto::MigrationRole::Source);
        zero_epoch.handoff_epoch = 0;
        assert!(matches!(
            adapt_core_migrate_vm(&meta(), "node-a", zero_epoch),
            Err(ChvError::InvalidArgument { .. })
        ));
        let mut zero_vm_version = migrate_input(proto::MigrationRole::Source);
        zero_vm_version.expected_vm_version = 0;
        assert!(matches!(
            adapt_core_migrate_vm(&meta(), "node-a", zero_vm_version),
            Err(ChvError::InvalidArgument { .. })
        ));
        let mut missing_migration_id = migrate_input(proto::MigrationRole::Source);
        missing_migration_id.migration_id.clear();
        assert!(matches!(
            adapt_core_migrate_vm(&meta(), "node-a", missing_migration_id),
            Err(ChvError::InvalidArgument { .. })
        ));
        let mut missing_vm_id = migrate_input(proto::MigrationRole::Source);
        missing_vm_id.vm_id.clear();
        assert!(matches!(
            adapt_core_migrate_vm(&meta(), "node-a", missing_vm_id),
            Err(ChvError::InvalidArgument { .. })
        ));
        let mut mismatched_role_node = migrate_input(proto::MigrationRole::Source);
        mismatched_role_node.source_node_id = "node-b".into();
        mismatched_role_node.destination_node_id = "node-a".into();
        assert!(matches!(
            adapt_core_migrate_vm(&meta(), "node-a", mismatched_role_node),
            Err(ChvError::InvalidArgument { .. })
        ));

        for bad_url in [
            "",
            "tcp://127.0.0.1:49152",
            "tcp://0.0.0.0:49152",
            "tcp://10.0.0.2:+49152",
            "tcp://10.0.0.2:049152",
            "tcp://10.0.0.2:49151",
            "http://10.0.0.2:49152",
        ] {
            let mut input = migrate_input(proto::MigrationRole::Source);
            input.receiver_url = bad_url.into();
            let error = adapt_core_migrate_vm(&meta(), "node-a", input)
                .expect_err("invalid source receiver URL must be refused");
            assert!(
                matches!(
                    error,
                    ChvError::Precondition { ref code, .. }
                        if code == "MIGRATION_NETWORK_UNISOLATED"
                ),
                "{bad_url}: {error:?}"
            );
        }
    }

    #[test]
    fn cancel_migration_builds_deterministic_ids_and_preserves_original_operation_correlation() {
        let input = CoreCancelMigrationInput {
            migration_id: "mig-1".into(),
            vm_id: "vm-1".into(),
            target_role: proto::MigrationRole::Source as i32,
            original_operation_id: "op-migrate-original".into(),
            expected_placement_generation: 4,
            handoff_epoch: 5,
            expected_vm_version: 2,
        };
        let intent = adapt_core_cancel_migration(&meta(), "node-a", input.clone())
            .expect("cancel migration must adapt");
        let migration_id = MigrationId::new("mig-1").unwrap();
        let target_operation_id =
            migration_operation_id(&migration_id, MigrationRole::Source).unwrap();
        assert_eq!(
            intent.submission.operation_id,
            migration_cancel_operation_id(&migration_id, MigrationRole::Source).unwrap()
        );
        assert_eq!(
            intent.submission.operation_id.as_str(),
            "migration:mig-1:cancel:source"
        );
        assert_eq!(
            intent.submission.command,
            MutationCommand::CancelMigration {
                migration_id,
                vm_id: VmId::new("vm-1").unwrap(),
                target_role: MigrationRole::Source,
                target_operation_id,
                expected_placement_generation: version(4),
                handoff_epoch: version(5),
            }
        );
        assert_eq!(intent.submission.expected_vm_version, Some(version(2)));
        assert_eq!(
            intent.submission.metadata.external_operation_id,
            "op-migrate-original"
        );
        assert!(intent
            .submission
            .idempotency_key
            .as_str()
            .contains("op-migrate-original"));
        assert!(intent.submission.idempotency_scope.ends_with("/cancel"));
        assert_ne!(
            intent.submission.idempotency_scope,
            adapt_core_migrate_vm(
                &meta(),
                "node-a",
                migrate_input(proto::MigrationRole::Source)
            )
            .unwrap()
            .submission
            .idempotency_scope,
            "cancel must not collide with the original migrate idempotency scope"
        );

        let again = adapt_core_cancel_migration(&meta(), "node-a", input)
            .expect("identical cancel retry must adapt");
        assert_eq!(intent, again);

        let mut invalid = CoreCancelMigrationInput {
            migration_id: "mig-1".into(),
            vm_id: "vm-1".into(),
            target_role: proto::MigrationRole::Unspecified as i32,
            original_operation_id: "op-migrate-original".into(),
            expected_placement_generation: 4,
            handoff_epoch: 5,
            expected_vm_version: 2,
        };
        assert!(matches!(
            adapt_core_cancel_migration(&meta(), "node-a", invalid.clone()),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "target_role"
        ));
        invalid.target_role = 77;
        assert!(matches!(
            adapt_core_cancel_migration(&meta(), "node-a", invalid),
            Err(ChvError::InvalidArgument { .. })
        ));
    }

    #[test]
    fn cancel_migration_records_global_generation_separate_from_placement_fence() {
        let input = CoreCancelMigrationInput {
            migration_id: "mig-1".into(),
            vm_id: "vm-1".into(),
            target_role: proto::MigrationRole::Source as i32,
            original_operation_id: "op-migrate-original".into(),
            expected_placement_generation: 7,
            handoff_epoch: 8,
            expected_vm_version: 11,
        };
        let mut meta = meta();
        meta.desired_state_version = "9000".into();
        let intent = adapt_core_cancel_migration(&meta, "node-a", input)
            .expect("cancel migration with global generation must adapt");
        assert_eq!(
            intent.submission.metadata.legacy_generation,
            Some(9000),
            "cancel lifecycle metadata carries migration generation 9000"
        );
        assert_eq!(intent.version.desired_generation, 9000);
        assert_eq!(
            intent.submission.command,
            MutationCommand::CancelMigration {
                migration_id: MigrationId::new("mig-1").unwrap(),
                vm_id: VmId::new("vm-1").unwrap(),
                target_role: MigrationRole::Source,
                target_operation_id: migration_operation_id(
                    &MigrationId::new("mig-1").unwrap(),
                    MigrationRole::Source
                )
                .unwrap(),
                expected_placement_generation: version(7),
                handoff_epoch: version(8),
            },
            "placement generation 7 remains a placement-only fence"
        );
    }

    #[test]
    fn proto_wrappers_extract_fields_and_reject_missing_meta() {
        let request = proto::MigrateVmRequest {
            meta: Some(proto::RequestMeta {
                operation_id: "op-42".into(),
                requested_by: "controller-a".into(),
                target_node_id: "node-a".into(),
                desired_state_version: "7".into(),
                request_unix_ms: 1_700_000_000_000,
            }),
            node_id: "node-a".into(),
            vm_id: "vm-1".into(),
            source_node_id: "node-a".into(),
            destination_node_id: "node-b".into(),
            config: Some(proto::MigrationConfig {
                mode: proto::MigrationMode::SharedStorageMemory as i32,
                receiver_url: "tcp://10.0.0.2:49152".into(),
                stream_security: chv_common::migration_tls::MIGRATION_STREAM_SECURITY_TLS_REQUIRED,
                migration_tls_ca_sha256: "a".repeat(64),
                ..Default::default()
            }),
            migration_id: "mig-1".into(),
            expected_placement_generation: 4,
            handoff_epoch: 5,
            expected_vm_version: 2,
            role: proto::MigrationRole::Source as i32,
            destination_vm_definition_json: Vec::new(),
        };
        let intent = adapt_core_migrate_vm_request(&request, None).unwrap();
        assert_eq!(
            intent.submission.operation_id.as_str(),
            "migration:mig-1:source"
        );

        let mut missing_meta = request.clone();
        missing_meta.meta = None;
        assert!(matches!(
            adapt_core_migrate_vm_request(&missing_meta, None),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "meta"
        ));

        let cancel = proto::CancelMigrationRequest {
            meta: Some(proto::RequestMeta {
                operation_id: "op-cancel".into(),
                requested_by: "controller-a".into(),
                target_node_id: "node-a".into(),
                desired_state_version: "9000".into(),
                request_unix_ms: 1_700_000_000_000,
            }),
            node_id: "node-a".into(),
            operation_id: "op-migrate-original".into(),
            migration_id: "mig-1".into(),
            vm_id: "vm-1".into(),
            target_role: proto::MigrationRole::Destination as i32,
            expected_placement_generation: 4,
            handoff_epoch: 5,
            expected_vm_version: 2,
        };
        let cancel_intent = adapt_core_cancel_migration_request(&cancel).unwrap();
        assert_eq!(
            cancel_intent.submission.operation_id.as_str(),
            "migration:mig-1:cancel:destination"
        );
        assert_eq!(
            cancel_intent.submission.metadata.external_operation_id,
            "op-migrate-original"
        );
        assert_eq!(
            cancel_intent.submission.metadata.legacy_generation,
            Some(9000)
        );
        assert_eq!(cancel_intent.version.desired_generation, 9000);
        assert_eq!(
            cancel_intent.submission.command,
            MutationCommand::CancelMigration {
                migration_id: MigrationId::new("mig-1").unwrap(),
                vm_id: VmId::new("vm-1").unwrap(),
                target_role: MigrationRole::Destination,
                target_operation_id: migration_operation_id(
                    &MigrationId::new("mig-1").unwrap(),
                    MigrationRole::Destination
                )
                .unwrap(),
                expected_placement_generation: version(4),
                handoff_epoch: version(5),
            },
            "placement fence stays separate from the global lifecycle generation"
        );
        let mut missing_generation = cancel.clone();
        missing_generation
            .meta
            .as_mut()
            .unwrap()
            .desired_state_version = String::new();
        assert!(matches!(
            adapt_core_cancel_migration_request(&missing_generation),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "desired_state_version"
        ));
        let mut zero_generation = cancel;
        zero_generation.meta.as_mut().unwrap().desired_state_version = "0".into();
        assert!(matches!(
            adapt_core_cancel_migration_request(&zero_generation),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "desired_state_version"
        ));
    }

    fn valid_migration_destination_definition(vm_id: &str) -> VmDefinition {
        VmDefinition {
            balloon: None,
            id: VmId::new(vm_id).unwrap(),
            display_name: None,
            description: None,
            labels: std::collections::BTreeMap::new(),
            name: format!("{vm_id}-guest"),
            boot: BootSpec::new("/kernel").unwrap(),
            compute: ComputeSpec::new(2, 1024).unwrap(),
            storage: vec![StorageAttachmentRef {
                attachment_id: "vol-0".to_owned(),
                storage_ref: "vol-0".to_owned(),
                read_only: false,
                size_bytes: None,
                seed_from: None,
                backend_class: Some("nfs".to_owned()),
                nfs_mount_path: Some("/mnt/chv-shared".to_owned()),
                nfs_fsid: Some("0x5f3a1c2b0000000a".to_owned()),
                image_type: Some("raw".to_owned()),
                migratable: Some(true),
                direct: Some(true),
                locator: None,
                qos: None,
            }],
            networks: vec![],
            requested_power_state: RequestedPowerState::Stopped,
            observed_power_state: ObservedPowerState::Unknown,
            resource_version: ResourceVersion::ONE,
            cloud_init_userdata: None,
            hypervisor_tuning: Some(HypervisorTuning {
                memory_shared: Some(true),
                ..HypervisorTuning::default()
            }),
            vsock: None,
            platform: None,
            media: Vec::new(),
            boot_order: Vec::new(),
        }
    }

    fn migrate_destination_input_with_definition(definition: &VmDefinition) -> CoreMigrateVmInput {
        let mut input = migrate_input(proto::MigrationRole::Destination);
        input.vm_id = definition.id.as_str().to_owned();
        input.receiver_url.clear();
        input.destination_receiver_url = Some("tcp://10.0.0.9:49200".into());
        input.destination_vm_definition_json = serde_json::to_vec(definition).unwrap();
        input
    }

    #[test]
    fn migrate_destination_validates_and_carries_the_staged_vm_definition() {
        let definition = valid_migration_destination_definition("vm-1");
        let input = migrate_destination_input_with_definition(&definition);
        let intent = adapt_core_migrate_vm(&destination_meta(), "node-b", input)
            .expect("valid destination definition must adapt");
        let MutationCommand::MigrateVm {
            destination_vm_definition,
            ..
        } = intent.submission.command
        else {
            panic!("expected MigrateVm command");
        };
        assert_eq!(destination_vm_definition, Some(definition));

        // Malformed JSON, id mismatch, and VmDefinition::validate failures all
        // refuse at the adapter boundary before journaling.
        let mut malformed = migrate_input(proto::MigrationRole::Destination);
        malformed.receiver_url.clear();
        malformed.destination_receiver_url = Some("tcp://10.0.0.9:49200".into());
        malformed.destination_vm_definition_json = b"not-json".to_vec();
        let error = adapt_core_migrate_vm(&destination_meta(), "node-b", malformed)
            .expect_err("malformed definition JSON must refuse");
        assert!(
            matches!(error, ChvError::InvalidArgument { ref field, .. } if field == "destination_vm_definition_json"),
            "{error:?}"
        );

        let wrong_id = valid_migration_destination_definition("vm-other");
        let mut wrong_id_input = migrate_destination_input_with_definition(&wrong_id);
        wrong_id_input.vm_id = "vm-1".to_owned();
        let error = adapt_core_migrate_vm(&destination_meta(), "node-b", wrong_id_input)
            .expect_err("definition vm id mismatch must refuse");
        assert!(
            matches!(error, ChvError::InvalidArgument { ref field, .. } if field == "destination_vm_definition_json"),
            "{error:?}"
        );

        let mut invalid = valid_migration_destination_definition("vm-1");
        invalid.name = String::new();
        let error = adapt_core_migrate_vm(
            &destination_meta(),
            "node-b",
            migrate_destination_input_with_definition(&invalid),
        )
        .expect_err("invalid VmDefinition must refuse");
        assert!(
            matches!(error, ChvError::InvalidArgument { ref field, ref reason } if field == "destination_vm_definition_json" && reason.contains("vm.name")),
            "{error:?}"
        );
    }

    #[test]
    fn migrate_destination_enforces_every_shared_migration_definition_refusal() {
        type DefinitionMutation = Box<dyn Fn(&mut VmDefinition)>;
        let cases: Vec<(&str, DefinitionMutation)> = vec![
            (
                "local storage",
                Box::new(|definition| {
                    definition.storage[0].backend_class = Some("local".to_owned());
                }),
            ),
            (
                "qcow2 image",
                Box::new(|definition| {
                    definition.storage[0].image_type = Some("qcow2".to_owned());
                }),
            ),
            (
                "read-only volume",
                Box::new(|definition| {
                    definition.storage[0].read_only = true;
                }),
            ),
            (
                "buffered io",
                Box::new(|definition| {
                    definition.storage[0].direct = Some(false);
                }),
            ),
            (
                "export path identity",
                Box::new(|definition| {
                    definition.storage[0].nfs_mount_path = Some("/mnt/chv-shared/".to_owned());
                }),
            ),
            (
                "seed outside export",
                Box::new(|definition| {
                    definition.storage[0].seed_from = Some("/outside/seed.img".to_owned());
                }),
            ),
            (
                "memory not shared",
                Box::new(|definition| {
                    definition.hypervisor_tuning = None;
                }),
            ),
            (
                "unsupported network",
                Box::new(|definition| {
                    definition.networks.push(NetworkAttachmentRef {
                        attachment_id: "nic-0".to_owned(),
                        network_ref: "net-0".to_owned(),
                        mac_address: Some("02:00:00:00:00:11".to_owned()),
                        addressing: None,
                        firewall_policy_json: None,
                        l2: None,
                    });
                }),
            ),
        ];
        for (label, mutate) in cases {
            let mut definition = valid_migration_destination_definition("vm-1");
            mutate(&mut definition);
            let error = adapt_core_migrate_vm(
                &destination_meta(),
                "node-b",
                migrate_destination_input_with_definition(&definition),
            )
            .expect_err(label);
            assert!(
                matches!(error, ChvError::Precondition { ref code, .. } if code.starts_with("MIGRATION_")),
                "{label}: {error:?}"
            );
        }

        // Unsafe storage ids are InvalidArgument, not a semantic precondition.
        let mut unsafe_id = valid_migration_destination_definition("vm-1");
        unsafe_id.storage[0].storage_ref = "../escape".to_owned();
        let error = adapt_core_migrate_vm(
            &destination_meta(),
            "node-b",
            migrate_destination_input_with_definition(&unsafe_id),
        )
        .expect_err("unsafe storage id must refuse");
        assert!(
            matches!(error, ChvError::InvalidArgument { ref field, ref reason } if field == "destination_vm_definition_json" && reason.contains("storage.storage_ref")),
            "{error:?}"
        );
    }

    #[test]
    fn migrate_source_and_unqualified_roles_reject_destination_definition_field() {
        let definition = valid_migration_destination_definition("vm-1");
        let json = serde_json::to_vec(&definition).unwrap();

        let mut source = migrate_input(proto::MigrationRole::Source);
        source.destination_vm_definition_json = json.clone();
        let error = adapt_core_migrate_vm(&meta(), "node-a", source)
            .expect_err("source role must reject destination definition");
        assert!(
            matches!(error, ChvError::InvalidArgument { ref field, .. } if field == "destination_vm_definition_json"),
            "{error:?}"
        );

        let mut unspecified = migrate_input(proto::MigrationRole::Unspecified);
        unspecified.destination_vm_definition_json = json;
        let error = adapt_core_migrate_vm(&meta(), "node-a", unspecified)
            .expect_err("unspecified role must reject destination definition");
        assert!(
            matches!(error, ChvError::InvalidArgument { .. }),
            "{error:?}"
        );
    }

    #[test]
    fn convert_create_spec_v1_boot_identity_uses_digests_only() {
        let digest = format!("sha256:{}", "d".repeat(64));
        let mut direct = minimal_spec();
        direct.boot_mode = Some(cellhv_core_types::BootMode::DirectKernel);
        direct.kernel_path.clear();
        direct.firmware_path = None;
        direct.boot_set_digest = Some(digest.clone());
        direct.cmdline = Some("console=hvc0 root=/dev/vda1 rw".to_string());
        let definition = convert_create_spec("vm-direct", direct).expect("direct conversion");
        assert_eq!(
            definition.boot.v1,
            Some(cellhv_core_types::VmBootSpecV1::DirectKernel {
                boot_set: cellhv_core_types::BootArtifactSetRef {
                    digest: digest.clone()
                },
                cmdline: "console=hvc0 root=/dev/vda1 rw".to_string(),
            })
        );
        assert!(definition.boot.kernel.is_empty());
        assert!(definition.boot.firmware.is_none());

        let firmware = cellhv_core_types::BootArtifactRef {
            digest: format!("sha256:{}", "f".repeat(64)),
            size_bytes: 4194304,
            media_type: cellhv_core_types::BootArtifactMediaType::Firmware,
            architecture: "x86_64".to_string(),
        };
        let mut fw = minimal_spec();
        fw.boot_mode = Some(cellhv_core_types::BootMode::Firmware);
        fw.kernel_path.clear();
        fw.firmware_path = None;
        fw.firmware_artifact = Some(firmware.clone());
        let definition = convert_create_spec("vm-fw", fw).expect("firmware conversion");
        assert_eq!(
            definition.boot.v1,
            Some(cellhv_core_types::VmBootSpecV1::Firmware { firmware })
        );
        assert!(definition.boot.kernel.is_empty());
        assert!(definition.boot.firmware.is_none());

        // Mixed host paths and logical identities are refused, never coerced.
        let mut mixed_direct = minimal_spec();
        mixed_direct.boot_mode = Some(cellhv_core_types::BootMode::DirectKernel);
        mixed_direct.firmware_path = None;
        mixed_direct.boot_set_digest = Some(digest);
        mixed_direct.cmdline = Some("root=/dev/vda1".to_string());
        assert!(matches!(
            convert_create_spec("vm-mixed", mixed_direct),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "kernel_path"
        ));
        let mut mixed_fw = minimal_spec();
        mixed_fw.boot_mode = Some(cellhv_core_types::BootMode::Firmware);
        mixed_fw.kernel_path.clear();
        assert!(matches!(
            convert_create_spec("vm-fw-path", mixed_fw),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "boot_mode"
        ));
        let mut orphan = minimal_spec();
        orphan.boot_set_digest = Some(format!("sha256:{}", "e".repeat(64)));
        assert!(matches!(
            convert_create_spec("vm-orphan", orphan),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "boot_mode"
        ));
    }
    fn placement_topology() -> cellhv_core_types::CpuTopology {
        cellhv_core_types::CpuTopology {
            threads_per_core: 1,
            cores_per_die: 2,
            dies_per_package: 1,
            packages: 1,
        }
    }

    #[test]
    fn cpu_placement_legacy_create_parity_and_profile_boundary() {
        let topology = placement_topology();
        let mut spec = minimal_spec();
        spec.topology = Some(Some(topology));
        spec.core_scheduling = Some(Some(cellhv_core_types::CoreScheduling::Vcpu));
        let definition = convert_create_spec("vm-placement", spec).expect("valid placement");
        assert_eq!(definition.compute.topology, Some(topology));
        assert_eq!(
            definition.compute.core_scheduling,
            Some(cellhv_core_types::CoreScheduling::Vcpu)
        );
        // Core/legacy parity: the resolved compute serializes and reparses
        // through the Core definition boundary without losing or inventing
        // placement fields.
        let core_compute: cellhv_core_types::ComputeSpec = serde_json::from_value(
            serde_json::to_value(&definition.compute).expect("serialize compute"),
        )
        .expect("Core compute parse");
        assert_eq!(core_compute, definition.compute);

        // JSON API boundary: absent placement stays absent and remains
        // byte-shaped like pre-change definitions; explicit fields parse
        // through the tri-state carriers.
        let legacy_json = r#"{
            "name":"legacy",
            "cpus":2,
            "memory_bytes":1024,
            "kernel_path":"/kernel",
            "firmware_path":"/firmware",
            "disks":[],
            "nics":[],
            "topology":{
                "threads_per_core":1,
                "cores_per_die":2,
                "dies_per_package":1,
                "packages":1
            },
            "core_scheduling":"Off"
        }"#;
        let parsed: VmSpec = serde_json::from_str(legacy_json).expect("legacy JSON parse");
        assert_eq!(parsed.topology, Some(Some(topology)));
        assert_eq!(
            parsed.core_scheduling,
            Some(Some(cellhv_core_types::CoreScheduling::Off))
        );
        assert!(parsed.validate().is_ok());

        // Partial topology and non-enum scheduling spellings fail at the
        // JSON boundary rather than reaching journaling or the VMM.
        let partial = r#"{
            "name":"legacy","cpus":2,"memory_bytes":1024,"kernel_path":"/kernel",
            "firmware_path":"/firmware","disks":[],"nics":[],
            "topology":{"threads_per_core":1,"cores_per_die":2,"dies_per_package":1}
        }"#;
        assert!(serde_json::from_str::<VmSpec>(partial).is_err());
        let bad_schedule = r#"{
            "name":"legacy","cpus":2,"memory_bytes":1024,"kernel_path":"/kernel",
            "firmware_path":"/firmware","disks":[],"nics":[],
            "core_scheduling":"off"
        }"#;
        assert!(serde_json::from_str::<VmSpec>(bad_schedule).is_err());

        // `standard` resolves to today's unconfigured placement; the richer
        // profiles are defined by ADR-055 but refused truthfully in slice 1.
        let mut standard = minimal_spec();
        standard.profile = Some(cellhv_core_types::PerformanceProfile::Standard);
        let standard_definition =
            convert_create_spec("vm-standard", standard).expect("standard profile");
        assert_eq!(standard_definition.compute.topology, None);
        assert_eq!(standard_definition.compute.core_scheduling, None);
        for profile in [
            cellhv_core_types::PerformanceProfile::Dedicated,
            cellhv_core_types::PerformanceProfile::NumaAligned,
        ] {
            let mut spec = minimal_spec();
            spec.profile = Some(profile);
            assert!(matches!(
                convert_create_spec("vm-profile-refused", spec),
                Err(ChvError::Unimplemented { .. })
            ));
        }
        let mut conflict = minimal_spec();
        conflict.profile = Some(cellhv_core_types::PerformanceProfile::Standard);
        conflict.core_scheduling = Some(Some(cellhv_core_types::CoreScheduling::Off));
        assert!(matches!(
            convert_create_spec("vm-profile-conflict", conflict),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "profile"
        ));

        // A topology whose product disagrees with vcpus is rejected before
        // conversion/journaling.
        let mut mismatch = minimal_spec();
        mismatch.cpus = 4;
        mismatch.topology = Some(Some(topology));
        assert!(matches!(
            convert_create_spec("vm-topology-mismatch", mismatch),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "compute.topology"
        ));
    }

    #[test]
    fn cpu_placement_update_resize_preserve_replace_clear_and_validate() {
        let topology = placement_topology();
        let mut initial = minimal_spec();
        initial.topology = Some(Some(topology));
        initial.core_scheduling = Some(Some(cellhv_core_types::CoreScheduling::Off));
        let current =
            convert_create_spec("vm-placement-update", initial).expect("initial placement");

        // Omitted placement fields preserve both durable fields.
        let mut omitted = minimal_spec();
        omitted.cpus = 2;
        let intent = adapt_legacy_vm_update(
            &meta(),
            "node-a",
            "vm-placement-update",
            omitted.clone(),
            &current,
            version(1),
        )
        .expect("omitted placement update");
        let MutationCommand::UpdateVm { definition, .. } = intent.submission.command else {
            panic!("expected update command")
        };
        assert_eq!(definition.compute.topology, Some(topology));
        assert_eq!(
            definition.compute.core_scheduling,
            Some(cellhv_core_types::CoreScheduling::Off)
        );

        // Present topology replaces only topology; core_scheduling remains.
        let replacement = cellhv_core_types::CpuTopology {
            threads_per_core: 2,
            cores_per_die: 1,
            dies_per_package: 1,
            packages: 1,
        };
        let mut replace_topology = minimal_spec();
        replace_topology.topology = Some(Some(replacement));
        let intent = adapt_legacy_vm_update(
            &meta(),
            "node-a",
            "vm-placement-update",
            replace_topology,
            &current,
            version(1),
        )
        .expect("topology replacement");
        let MutationCommand::UpdateVm { definition, .. } = intent.submission.command else {
            panic!("expected update command")
        };
        assert_eq!(definition.compute.topology, Some(replacement));
        assert_eq!(
            definition.compute.core_scheduling,
            Some(cellhv_core_types::CoreScheduling::Off)
        );

        // Explicit JSON null clears one field while preserving the other.
        let mut clear_schedule = minimal_spec();
        clear_schedule.core_scheduling = Some(None);
        let intent = adapt_legacy_vm_update(
            &meta(),
            "node-a",
            "vm-placement-update",
            clear_schedule,
            &current,
            version(1),
        )
        .expect("core_scheduling clear");
        let MutationCommand::UpdateVm { definition, .. } = intent.submission.command else {
            panic!("expected update command")
        };
        assert_eq!(definition.compute.topology, Some(topology));
        assert_eq!(definition.compute.core_scheduling, None);

        // `profile: standard` clears both resolved placement knobs.
        let mut standard = minimal_spec();
        standard.profile = Some(cellhv_core_types::PerformanceProfile::Standard);
        let intent = adapt_legacy_vm_update(
            &meta(),
            "node-a",
            "vm-placement-update",
            standard,
            &current,
            version(1),
        )
        .expect("standard clears placement");
        let MutationCommand::UpdateVm { definition, .. } = intent.submission.command else {
            panic!("expected update command")
        };
        assert_eq!(definition.compute.topology, None);
        assert_eq!(definition.compute.core_scheduling, None);

        // Changing vcpus without updating an explicit topology is refused
        // before the update command is accepted.
        let mut changed_vcpus = minimal_spec();
        changed_vcpus.cpus = 4;
        let error = adapt_legacy_vm_update(
            &meta(),
            "node-a",
            "vm-placement-update",
            changed_vcpus,
            &current,
            version(1),
        )
        .expect_err("topology product mismatch must be refused");
        assert!(
            matches!(error, ChvError::InvalidArgument { ref field, .. } if field == "compute.topology"),
            "unexpected error: {error:?}"
        );

        // Resize preserves placement when valid and refuses a mismatched
        // explicit product.
        let intent = adapt_legacy_vm_resize(
            &meta(),
            "node-a",
            "vm-placement-update",
            Some(2),
            Some(2048),
            None,
            &current,
            version(1),
        )
        .expect("memory-only resize preserves placement");
        let MutationCommand::UpdateVm { definition, .. } = intent.submission.command else {
            panic!("expected update command")
        };
        assert_eq!(definition.compute.memory_bytes, 2048);
        assert_eq!(definition.compute.topology, Some(topology));
        assert_eq!(
            definition.compute.core_scheduling,
            Some(cellhv_core_types::CoreScheduling::Off)
        );
        let error = adapt_legacy_vm_resize(
            &meta(),
            "node-a",
            "vm-placement-update",
            Some(4),
            None,
            None,
            &current,
            version(1),
        )
        .expect_err("resize cannot silently redefine explicit topology");
        assert!(
            matches!(error, ChvError::InvalidArgument { ref field, .. } if field == "compute.topology"),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn balloon_create_parity_validation_and_resize_rules() {
        // Absent: no device, and the Core definition omits the carrier.
        let bare = convert_create_spec("vm-bare", minimal_spec()).unwrap();
        assert_eq!(bare.balloon, None);
        let encoded = serde_json::to_value(&bare).unwrap();
        assert!(encoded.get("balloon").is_none());

        // Explicit defaults survive conversion verbatim.
        let mut with_balloon = minimal_spec();
        with_balloon.balloon = Some(chv_common::balloon::BalloonConfig::default());
        let current = convert_create_spec("vm-a", with_balloon.clone()).unwrap();
        assert_eq!(
            current.balloon,
            Some(chv_common::balloon::BalloonConfig::default())
        );

        // Invalid combinations refused before Core accept.
        let mut at_ram = with_balloon.clone();
        at_ram.balloon = Some(chv_common::balloon::BalloonConfig {
            size_bytes: at_ram.memory_bytes,
            ..Default::default()
        });
        assert!(matches!(
            convert_create_spec("vm-a", at_ram),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "balloon"
        ));
        let mut disabled = with_balloon.clone();
        disabled.balloon = Some(chv_common::balloon::BalloonConfig {
            enabled: false,
            ..Default::default()
        });
        assert!(matches!(
            convert_create_spec("vm-a", disabled),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "balloon"
        ));

        // Target change is allowed; presence/feature change is immutable.
        let mut retarget = with_balloon.clone();
        retarget.balloon = Some(chv_common::balloon::BalloonConfig {
            size_bytes: 512,
            ..Default::default()
        });
        let updated =
            adapt_legacy_vm_update(&meta(), "node-a", "vm-a", retarget, &current, version(1))
                .expect("balloon target update adapts");
        let MutationCommand::UpdateVm { definition, .. } = updated.submission.command else {
            panic!("expected update command")
        };
        assert_eq!(definition.balloon.unwrap().size_bytes, 512);

        let mut flip = with_balloon.clone();
        flip.balloon = Some(chv_common::balloon::BalloonConfig {
            deflate_on_oom: false,
            ..Default::default()
        });
        assert!(
            adapt_legacy_vm_update(&meta(), "node-a", "vm-a", flip, &current, version(1)).is_err()
        );
        let mut detach = with_balloon;
        detach.balloon = None;
        assert!(
            adapt_legacy_vm_update(&meta(), "node-a", "vm-a", detach, &current, version(1))
                .is_err()
        );

        // Balloon-only resize keeps compute unchanged; combined/missing/out-of-bounds refused.
        let resized = adapt_legacy_vm_resize(
            &meta(),
            "node-a",
            "vm-a",
            None,
            None,
            Some(768),
            &current,
            version(1),
        )
        .expect("balloon-only resize adapts");
        let MutationCommand::UpdateVm { definition, .. } = resized.submission.command else {
            panic!("expected update command")
        };
        assert_eq!(definition.compute, current.compute);
        assert_eq!(definition.balloon.unwrap().size_bytes, 768);

        assert!(matches!(
            adapt_legacy_vm_resize(
                &meta(),
                "node-a",
                "vm-a",
                Some(3),
                None,
                Some(768),
                &current,
                version(1),
            ),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "balloon"
        ));
        assert!(matches!(
            adapt_legacy_vm_resize(
                &meta(),
                "node-a",
                "vm-a",
                None,
                None,
                Some(current.compute.memory_bytes),
                &current,
                version(1),
            ),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "balloon"
        ));
        assert!(matches!(
            adapt_legacy_vm_resize(
                &meta(),
                "node-a",
                "vm-bare",
                None,
                None,
                Some(0),
                &bare,
                version(1),
            ),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "balloon"
        ));
    }

    #[test]
    fn hugepage_policy_parity_create_validation_and_non_live_update_contract() {
        use chv_common::hypervisor::HypervisorOverrides;

        // Create carries the explicit size 1:1 into Core tuning and preserves
        // the legacy byte-compatible boolean-only form.
        let mut spec = minimal_spec();
        spec.memory_bytes = 16 * 1024 * 1024;
        spec.hypervisor_overrides = Some(HypervisorOverrides {
            memory_hugepages: Some(true),
            memory_hugepage_size_bytes: Some(2_097_152),
            ..Default::default()
        });
        spec.validate().expect("aligned explicit hugepage policy");
        let current = convert_create_spec("vm-huge", spec.clone()).expect("create conversion");
        let tuning = current.hypervisor_tuning.as_ref().expect("tuning carried");
        assert_eq!(tuning.memory_hugepages, Some(true));
        assert_eq!(tuning.memory_hugepage_size_bytes, Some(2_097_152));

        let mut legacy_spec = minimal_spec();
        legacy_spec.memory_bytes = 16 * 1024 * 1024;
        legacy_spec.hypervisor_overrides = Some(HypervisorOverrides {
            memory_hugepages: Some(true),
            memory_hugepage_size_bytes: None,
            ..Default::default()
        });
        legacy_spec
            .validate()
            .expect("legacy boolean-only remains valid");
        let legacy = convert_create_spec("vm-legacy", legacy_spec).expect("legacy conversion");
        assert_eq!(
            legacy
                .hypervisor_tuning
                .as_ref()
                .and_then(|t| t.memory_hugepage_size_bytes),
            None
        );

        // Boundary validation rejects unsupported size, coherence violation,
        // and misalignment typed on the model field before conversion.
        for (overrides, memory_bytes) in [
            (
                HypervisorOverrides {
                    memory_hugepages: Some(true),
                    memory_hugepage_size_bytes: Some(4_194_304),
                    ..Default::default()
                },
                16 * 1024 * 1024,
            ),
            (
                HypervisorOverrides {
                    memory_hugepages: Some(false),
                    memory_hugepage_size_bytes: Some(2_097_152),
                    ..Default::default()
                },
                16 * 1024 * 1024,
            ),
            (
                HypervisorOverrides {
                    memory_hugepages: Some(true),
                    memory_hugepage_size_bytes: Some(2_097_152),
                    ..Default::default()
                },
                3 * 1024 * 1024,
            ),
        ] {
            let mut invalid = minimal_spec();
            invalid.memory_bytes = memory_bytes;
            invalid.hypervisor_overrides = Some(overrides);
            assert!(matches!(
                invalid.validate(),
                Err(ChvError::InvalidArgument { ref field, .. })
                    if field == "memory_hugepage_size_bytes"
            ));
        }

        // Created/Stopped/Failed accept the coherent pair update on a
        // non-live VM.
        for state in [
            ObservedPowerState::Created,
            ObservedPowerState::Stopped,
            ObservedPowerState::Failed,
        ] {
            let mut base = current.clone();
            base.observed_power_state = state;
            let mut next = minimal_spec();
            next.memory_bytes = 16 * 1024 * 1024;
            next.hypervisor_overrides = Some(HypervisorOverrides {
                memory_hugepages: Some(false),
                memory_hugepage_size_bytes: None,
                ..Default::default()
            });
            let intent =
                adapt_legacy_vm_update(&meta(), "node-a", "vm-huge", next, &base, version(1))
                    .expect("non-live coherent pair update");
            let MutationCommand::UpdateVm { definition } = intent.submission.command else {
                panic!("expected update command")
            };
            let tuning = definition.hypervisor_tuning.expect("tuning retained");
            assert_eq!(tuning.memory_hugepages, Some(false));
            assert_eq!(tuning.memory_hugepage_size_bytes, None);
            assert_eq!(definition.observed_power_state, state);
        }

        // Live/unknown observed states refuse typed before producing an
        // update command.
        for state in [
            ObservedPowerState::Running,
            ObservedPowerState::Paused,
            ObservedPowerState::Unknown,
        ] {
            let mut base = current.clone();
            base.observed_power_state = state;
            let mut next = minimal_spec();
            next.memory_bytes = 16 * 1024 * 1024;
            next.hypervisor_overrides = Some(HypervisorOverrides {
                memory_hugepages: Some(false),
                memory_hugepage_size_bytes: None,
                ..Default::default()
            });
            let error =
                adapt_legacy_vm_update(&meta(), "node-a", "vm-huge", next, &base, version(1))
                    .expect_err("live hugepage tuning update refused");
            match error {
                ChvError::Precondition { code, .. } => {
                    assert_eq!(code, "HUGE_PAGE_UPDATE_REQUIRES_STOPPED")
                }
                other => panic!("expected precondition, got {other:?}"),
            }
        }

        // All other tuning fields remain immutable, including when combined
        // with a hugepage pair change.
        let mut base = current.clone();
        base.observed_power_state = ObservedPowerState::Stopped;
        let mut retune = minimal_spec();
        retune.memory_bytes = 16 * 1024 * 1024;
        retune.hypervisor_overrides = Some(HypervisorOverrides {
            memory_hugepages: Some(true),
            memory_hugepage_size_bytes: Some(2_097_152),
            cpu_nested: Some(false),
            ..Default::default()
        });
        assert!(matches!(
            adapt_legacy_vm_update(&meta(), "node-a", "vm-huge", retune, &base, version(1)),
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "hypervisor_tuning"
        ));
    }
    #[test]
    fn compute_reservation_adapter_parity_preserves_create_update_resize_and_rejects_mutation() {
        let mut spec = minimal_spec();
        spec.memory_bytes = 1024;
        spec.max_vcpus = Some(8);
        spec.max_memory_bytes = Some(4096);
        // Omitted method with positive headroom canonicalizes to Acpi at the
        // boundary and never strips the reservation.
        spec.validate().unwrap();

        let mut create_meta = meta();
        create_meta.desired_state_version = "1".into();
        let created = adapt_legacy_vm_mutation(
            &create_meta,
            "node-a",
            LegacyVmMutation::Create {
                vm_id: "vm-reserved".into(),
                spec: Box::new(spec.clone()),
            },
            version(1),
        )
        .expect("reserved create adapts");
        let MutationCommand::CreateVm { definition } = created.submission.command else {
            panic!("expected CreateVm");
        };
        assert_eq!(definition.compute.max_vcpus, Some(8));
        assert_eq!(definition.compute.max_memory_bytes, Some(4096));
        assert_eq!(
            definition.compute.memory_hotplug_method,
            Some(cellhv_core_types::MemoryHotplugMethod::Acpi)
        );
        let current = definition;

        // Update omitting reservation fields preserves the stored reservation
        // while changing compute within the immutable ceiling.
        let mut within = spec.clone();
        within.memory_bytes = 2048;
        let updated = adapt_legacy_vm_update(
            &meta(),
            "node-a",
            "vm-reserved",
            within,
            &current,
            version(1),
        )
        .expect("in-ceiling update preserves reservation");
        let MutationCommand::UpdateVm {
            definition: updated_def,
        } = updated.submission.command
        else {
            panic!("expected UpdateVm");
        };
        assert_eq!(updated_def.compute.memory_bytes, 2048);
        assert_eq!(updated_def.compute.max_vcpus, Some(8));
        assert_eq!(updated_def.compute.max_memory_bytes, Some(4096));
        assert_eq!(
            updated_def.compute.memory_hotplug_method,
            Some(cellhv_core_types::MemoryHotplugMethod::Acpi)
        );

        // Immutable reservation changes are refused before producing an
        // UpdateVm intent.
        for (expected_field, mutate) in [
            ("compute.max_vcpus", {
                let mut next = spec.clone();
                next.max_vcpus = Some(16);
                next
            }),
            ("compute.max_memory_bytes", {
                let mut next = spec.clone();
                next.max_memory_bytes = Some(8192);
                next
            }),
        ] {
            let error = adapt_legacy_vm_update(
                &meta(),
                "node-a",
                "vm-reserved",
                mutate,
                &current,
                version(1),
            )
            .expect_err("reservation change must fail closed");
            assert!(
                matches!(error, ChvError::InvalidArgument { ref field, .. } if field == expected_field),
                "{expected_field}: {error:?}"
            );
        }

        // Legacy resize never strips reservation fields.
        let resized = adapt_legacy_vm_resize(
            &meta(),
            "node-a",
            "vm-reserved",
            Some(4),
            Some(3072),
            None,
            &current,
            version(1),
        )
        .expect("resize preserves reservation");
        let MutationCommand::UpdateVm {
            definition: resized_def,
        } = resized.submission.command
        else {
            panic!("expected UpdateVm");
        };
        assert_eq!(resized_def.compute.vcpus, 4);
        assert_eq!(resized_def.compute.memory_bytes, 3072);
        assert_eq!(resized_def.compute.max_vcpus, Some(8));
        assert_eq!(resized_def.compute.max_memory_bytes, Some(4096));
        assert_eq!(
            resized_def.compute.memory_hotplug_method,
            Some(cellhv_core_types::MemoryHotplugMethod::Acpi)
        );

        // virtio-mem is refused typed unsupported; malformed ceilings are
        // refused before Core acceptance.
        let mut virtio = spec.clone();
        virtio.memory_hotplug_method = Some(cellhv_core_types::MemoryHotplugMethod::VirtioMem);
        let error = adapt_legacy_vm_mutation(
            &create_meta,
            "node-a",
            LegacyVmMutation::Create {
                vm_id: "vm-virtio".into(),
                spec: Box::new(virtio),
            },
            version(1),
        )
        .expect_err("virtio-mem must be refused");
        assert!(
            matches!(
                error,
                ChvError::Precondition { ref code, .. }
                    if code == cellhv_core_types::COMPUTE_MEMORY_HOTPLUG_METHOD_UNSUPPORTED
            ),
            "{error:?}"
        );
        let mut malformed = spec;
        malformed.max_vcpus = Some(2);
        assert!(adapt_legacy_vm_mutation(
            &create_meta,
            "node-a",
            LegacyVmMutation::Create {
                vm_id: "vm-malformed".into(),
                spec: Box::new(malformed),
            },
            version(1),
        )
        .is_err());
    }
}

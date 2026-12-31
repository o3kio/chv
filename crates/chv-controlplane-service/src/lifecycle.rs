use crate::audit_coupling::AdoptedAudit;
use crate::error::ControlPlaneServiceError;
use crate::media_boot::{
    ensure_boot_order_references_exist, ensure_expected_generation_matches,
    ensure_media_attachment_id_unique, ensure_media_not_referenced_by_boot_order,
    ensure_media_registered_for_node, ensure_storage_not_referenced_by_boot_order,
    expected_generation_from_proto, iso_media_attachment_from_proto, media_row_from_attachment,
    replay_correlation_matches, validate_boot_order_ids, MediaBootCorrelation, MediaBootVmState,
    MEDIA_BOOT_STOPPED_MESSAGE,
};
use crate::network_attachment::{
    apply_durable_network_attachment_fields, core_validation_error, decode_correlation,
    encode_correlation, ensure_network_attachment_addressing_unique,
    fill_missing_network_attachment_addressing, load_live_network_attachment_fields,
    network_attachment_from_proto, network_attachment_is_access_mode, nic_row_from_attachment,
    normalize_optional_string, NetworkAttachmentCorrelation, NETWORK_ATTACHMENT_STOPPED_MESSAGE,
};
use crate::node_endpoint::resolve_node_endpoint;
use async_trait::async_trait;
use cellhv_core_types::NetworkAttachmentRef;
use chv_config::AgentTransportConfig;
use chv_controlplane_store::{
    destroy_lease_gate, inject_nmi_key_with_authority, snapshot_name_from_correlation,
    AttachPlacementGuard, AutoOperationCreateInput, AutoOperationKey, BootOrderDesiredRevert,
    DesiredStateRepository, DestroyLeaseClearance, DestroyLeaseRow, EventAppendInput,
    EventRepository, MediaBootRevert, MediaDesiredRevert, NetworkAttachmentRevert,
    NetworkStatusPatchInput, NodeDrainIntentInput, NodeLifecycleRow, NodeRemovalInput,
    NodeRepository, NodeSchedulingPatchInput, NodeStatePatchInput, NodeWorkloadRow,
    OperationCreateInput, OperationRepository, OperationStatusUpdateInput, ReclaimCloneTarget,
    ReclaimCloneTargetOutcome, RestoreSnapshotReplayRecord, RestoreVolumeReplayRecord,
    SnapshotDeleteReplayRecord, SnapshotIntentClear, TerminalStatusGuard, VmDesiredStateInput,
    VmPowerStatePatchInput, VmResourcesPatchInput, VmTeardownOperation, VolumeAttachmentPatchInput,
    VolumeLeaseRepository, VolumePlacementGuard, VolumeResizePatchInput,
    AUTHORITY_MODE_CORE_MANAGED, AUTHORITY_MODE_LEGACY, BOOT_ORDER_ORDERING_CAPABILITY,
    DESIRED_GENERATION_AUTO, INJECT_NMI_AUTHORITY_PREFIX, ISO_MEDIA_ATTACH_CAPABILITY,
    ONLINE_NIC_ATTACH_CAPABILITY, VOLUME_COPY_AUTHORITY_PREFIX,
};
use chv_controlplane_types::domain::{
    EventSeverity, EventType, Generation, NodeId, NodeState, OperationId, OperationStatus,
    ResourceId, ResourceKind,
};
use chv_controlplane_types::fragment::VmSpec;
use chv_errors::ChvError;
use control_plane_node_api::control_plane_node_api as proto;
use std::collections::HashSet;
use std::path::{Component, Path};
use std::str::FromStr;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Raw persisted balloon desired-state row:
/// `(memory_bytes, enabled, size_bytes, deflate_on_oom, free_page_reporting, desired_power_state, observed_power_state)`.
type BalloonDesiredStateRow = (
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<String>,
);

/// Raw persisted compute-resize balloon guard row:
/// `(memory_bytes, enabled, size_bytes, deflate_on_oom, free_page_reporting)`.
type ComputeResizeBalloonRow = (
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
);

/// #1254 review: inspect a caller-keyed balloon resize replay before any
/// power-state/device/bounds gate. Returns the stored operation id for an
/// exact `ResizeVm` replay of the same VM and target, `None` when the caller
/// key was never journaled, and `Conflict` when the key belongs to another
/// operation, resource, or balloon target.
async fn inspect_balloon_resize_replay(
    pool: &chv_controlplane_store::StorePool,
    caller_operation_id: &str,
    vm_id: &str,
    target: u64,
) -> Result<Option<OperationId>, ControlPlaneServiceError> {
    let caller_key = format!("request:{caller_operation_id}");
    let existing: Option<(String, String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT operation_id, operation_type, resource_id, correlation_id FROM operations \
         WHERE idempotency_key = ?",
    )
    .bind(&caller_key)
    .fetch_optional(pool)
    .await
    .map_err(|e| {
        ControlPlaneServiceError::Internal(format!(
            "failed to inspect replayed ResizeVm operation: {e}"
        ))
    })?;
    let Some((stored_operation_id, operation_type, resource_id, correlation_id)) = existing else {
        return Ok(None);
    };
    let expected_correlation = format!("balloon_bytes={target}");
    if operation_type != "ResizeVm"
        || resource_id.as_deref() != Some(vm_id)
        || correlation_id.as_deref() != Some(expected_correlation.as_str())
    {
        return Err(ControlPlaneServiceError::Conflict(format!(
            "operation id {caller_operation_id} was already journaled for {operation_type} {} \
             with correlation {correlation_id:?}, not balloon target {target} on vm {vm_id}",
            resource_id.as_deref().unwrap_or("<none>"),
        )));
    }
    OperationId::new(stored_operation_id)
        .map(Some)
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "stored operation id for replayed ResizeVm is invalid: {e}"
            ))
        })
}

/// Row 4: structural validator for a Core-managed VM snapshot restore path.
/// Mirrors `cellhv_core_operations::validate_restore_snapshot_path` and
/// `require_strict_safe_id` exactly so the control-plane accept boundary and
/// Core journal accept boundary cannot drift.
fn require_strict_safe_restore_id(
    value: &str,
    field: &str,
) -> Result<(), ControlPlaneServiceError> {
    chv_common::validate_safe_id(value).map_err(|reason| {
        ControlPlaneServiceError::InvalidArgument(format!(
            "{field} must be a safe ASCII identifier (letters, digits, '.', '_', '-'; max 128 characters; no '.', '..', or ':'): {reason}"
        ))
    })
}

fn validate_restore_snapshot_path(snapshot_path: &str) -> Result<(), ControlPlaneServiceError> {
    if snapshot_path.is_empty() {
        return Err(ControlPlaneServiceError::InvalidArgument(
            "snapshot_path must not be empty".to_owned(),
        ));
    }
    if snapshot_path.len() > 4096 {
        return Err(ControlPlaneServiceError::InvalidArgument(
            "snapshot_path must be at most 4096 bytes".to_owned(),
        ));
    }
    if snapshot_path.contains('\0') {
        return Err(ControlPlaneServiceError::InvalidArgument(
            "snapshot_path must not contain NUL bytes".to_owned(),
        ));
    }
    if snapshot_path.contains('\\') {
        return Err(ControlPlaneServiceError::InvalidArgument(
            "snapshot_path must not contain backslash separators".to_owned(),
        ));
    }
    if snapshot_path.ends_with('/') {
        return Err(ControlPlaneServiceError::InvalidArgument(
            "snapshot_path must not end with a slash".to_owned(),
        ));
    }
    let path = Path::new(snapshot_path);
    let absolute = path.is_absolute();
    // Reject raw dot segments and malformed separators that `Components`
    // would otherwise normalize away (for example `/a/./b` or `/a//b`).
    for (index, segment) in snapshot_path.split('/').enumerate() {
        if absolute && index == 0 && segment.is_empty() {
            continue;
        }
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "snapshot_path must contain only non-empty non-dot path components".to_owned(),
            ));
        }
    }
    let mut normal_components = 0usize;
    for component in path.components() {
        match component {
            Component::Prefix(_) => {
                return Err(ControlPlaneServiceError::InvalidArgument(
                    "snapshot_path must not contain a path prefix".to_owned(),
                ));
            }
            Component::ParentDir => {
                return Err(ControlPlaneServiceError::InvalidArgument(
                    "snapshot_path must not contain '..'".to_owned(),
                ));
            }
            Component::CurDir => {
                return Err(ControlPlaneServiceError::InvalidArgument(
                    "snapshot_path must not contain '.' components".to_owned(),
                ));
            }
            Component::RootDir => {
                if !absolute {
                    return Err(ControlPlaneServiceError::InvalidArgument(
                        "snapshot_path root component is inconsistent".to_owned(),
                    ));
                }
            }
            Component::Normal(part) => {
                let Some(part) = part.to_str() else {
                    return Err(ControlPlaneServiceError::InvalidArgument(
                        "snapshot_path must be valid UTF-8".to_owned(),
                    ));
                };
                if part.is_empty() || part == "." || part == ".." {
                    return Err(ControlPlaneServiceError::InvalidArgument(
                        "snapshot_path must contain only normal components".to_owned(),
                    ));
                }
                normal_components += 1;
            }
        }
    }
    if normal_components == 0 {
        return Err(ControlPlaneServiceError::InvalidArgument(
            "snapshot_path must name a snapshot file".to_owned(),
        ));
    }
    if !absolute && normal_components != 1 {
        return Err(ControlPlaneServiceError::InvalidArgument(
            "relative snapshot_path must be a single file name".to_owned(),
        ));
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            ControlPlaneServiceError::InvalidArgument(
                "snapshot_path must end in a file name".to_owned(),
            )
        })?;
    if file_name.is_empty() || file_name == "." || file_name == ".." {
        return Err(ControlPlaneServiceError::InvalidArgument(
            "snapshot_path final filename must be a safe ASCII identifier".to_owned(),
        ));
    }
    require_strict_safe_restore_id(file_name, "snapshot_path")
}

/// Map additive proto restore options to the shared validated options type.
/// Unknown enum values and invalid combinations fail closed as InvalidArgument.
pub(crate) fn restore_options_from_proto(
    request: &proto::RestoreSnapshotRequest,
) -> Result<chv_common::restore_options::RestoreOptions, ControlPlaneServiceError> {
    let memory_restore_mode = match proto::MemoryRestoreMode::try_from(request.memory_restore_mode)
    {
        Ok(proto::MemoryRestoreMode::Unspecified) => None,
        Ok(proto::MemoryRestoreMode::Copy) => {
            Some(chv_common::restore_options::MemoryRestoreMode::Copy)
        }
        Ok(proto::MemoryRestoreMode::Ondemand) => {
            Some(chv_common::restore_options::MemoryRestoreMode::OnDemand)
        }
        Err(_) => {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "unknown memory_restore_mode enum value {}",
                request.memory_restore_mode
            )))
        }
    };
    let options = chv_common::restore_options::RestoreOptions {
        prefault: request.prefault,
        memory_restore_mode,
    };
    options
        .validate()
        .map_err(|error| ControlPlaneServiceError::InvalidArgument(error.to_string()))?;
    Ok(options)
}

#[async_trait]
pub trait LifecycleService: Send + Sync {
    async fn create_vm(
        &self,
        request: proto::CreateVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// `audit` is the request's pre-minted audit-outbox row (#706 PR 6).
    /// When present, the power-state intent write and the outbox enqueue
    /// share one transaction, so the evidence commits with the state
    /// change or not at all. The operation row and its `OperationStarted`
    /// event are earlier, separate commits (residual window documented in
    /// `docs/specs/component/audit-log.md`).
    async fn start_vm(
        &self,
        request: proto::StartVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// `audit` follows [`Self::start_vm`].
    async fn stop_vm(
        &self,
        request: proto::StopVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// `audit` follows [`Self::start_vm`].
    async fn reboot_vm(
        &self,
        request: proto::RebootVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// `audit` follows [`Self::start_vm`]. The coupled write is the
    /// `Deleted` power-state intent; the operation row and its
    /// `OperationStarted` event are earlier commits.
    async fn delete_vm(
        &self,
        request: proto::DeleteVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn resize_vm(
        &self,
        request: proto::ResizeVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// `audit` is the request's pre-minted audit-outbox row (#706). When
    /// present, the volume attachment intent write and the outbox enqueue
    /// share one transaction, so the evidence commits with the state
    /// change or not at all. The operation row and its `OperationStarted`
    /// event are earlier, separate commits (residual window documented in
    /// `docs/specs/component/audit-log.md`).
    async fn attach_volume(
        &self,
        request: proto::AttachVolumeRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// `audit` follows [`Self::attach_volume`].
    async fn detach_volume(
        &self,
        request: proto::DetachVolumeRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// `audit` follows [`Self::attach_volume`].
    async fn resize_volume(
        &self,
        request: proto::ResizeVolumeRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// `audit` is the request's pre-minted audit-outbox row (#706). When
    /// present, the volume snapshot intent write and the outbox enqueue
    /// share one transaction, so the evidence commits with the state
    /// change or not at all. The operation row and its `OperationStarted`
    /// event are earlier, separate commits (residual window documented in
    /// `docs/specs/component/audit-log.md`).
    async fn snapshot_volume(
        &self,
        request: proto::SnapshotVolumeRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// `audit` follows [`Self::snapshot_volume`].
    async fn restore_volume(
        &self,
        request: proto::RestoreVolumeRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn delete_volume_snapshot(
        &self,
        request: proto::DeleteVolumeSnapshotRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// `audit` is the request's pre-minted audit-outbox row (#706). When
    /// present, the clone target materialization and the outbox enqueue
    /// share one transaction. A no-op replay writes no state, so it
    /// enqueues nothing and falls back to the direct path.
    async fn clone_volume(
        &self,
        request: proto::CloneVolumeRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// `audit` is the request's pre-minted audit-outbox row (#706). When
    /// present, the node-scheduling intent write and the outbox enqueue
    /// share one transaction, so the evidence commits with the state
    /// change or not at all. The operation row and its `OperationStarted`
    /// event are earlier, separate commits (residual window documented in
    /// `docs/specs/component/audit-log.md`).
    async fn pause_node_scheduling(
        &self,
        request: proto::PauseNodeSchedulingRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// `audit` follows [`Self::pause_node_scheduling`].
    async fn resume_node_scheduling(
        &self,
        request: proto::ResumeNodeSchedulingRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// `audit` follows [`Self::pause_node_scheduling`].
    async fn drain_node(
        &self,
        request: proto::DrainNodeRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// `audit` follows [`Self::pause_node_scheduling`].
    async fn enter_maintenance(
        &self,
        request: proto::EnterMaintenanceRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// `audit` follows [`Self::pause_node_scheduling`].
    async fn exit_maintenance(
        &self,
        request: proto::ExitMaintenanceRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// Durably remove (tombstone) a node.
    ///
    /// Synchronous stop-and-confirm: refuses unsafe removals, journals
    /// graceful `StopVm`, and only tombstones once every assigned workload
    /// is confirmed stopped. Legacy authority escalates to `ForceStopVm`
    /// after the graceful window; Core-managed authority has no
    /// force-stop mutation, so it follows the original StopVm operation to
    /// a terminal executor outcome instead (an observed `Stopped` alone is
    /// insufficient while a `--no-shutdown` VMM may still be alive).
    /// Idempotent for an already-removed node.
    ///
    /// `audit` follows [`Self::pause_node_scheduling`].
    async fn remove_node(
        &self,
        request: proto::RemoveNodeRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// `audit` follows [`Self::start_vm`].
    async fn pause_vm(
        &self,
        request: proto::PauseVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// `audit` follows [`Self::start_vm`].
    async fn resume_vm(
        &self,
        request: proto::ResumeVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn power_button_vm(
        &self,
        request: proto::PowerButtonVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// Journal-only diagnostic NMI injection. Requires strict durable
    /// desired+observed `Running` for a fresh operation; no desired-state
    /// write or generation advance. `audit` follows [`Self::start_vm`].
    async fn inject_nmi_vm(
        &self,
        request: proto::InjectNmiVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn add_disk(
        &self,
        request: proto::AddDiskRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn remove_device(
        &self,
        request: proto::RemoveDeviceRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn add_net(
        &self,
        request: proto::AddNetRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// B1 (#1201): explicit stopped-VM network attachment operations. These
    /// require exact `core-managed` authority and a durably stopped VM.
    async fn attach_network(
        &self,
        request: proto::AttachNetworkRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn detach_network(
        &self,
        request: proto::DetachNetworkRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn replace_network_attachment(
        &self,
        request: proto::ReplaceNetworkAttachmentRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// #1213: stopped-VM ISO media (read-only raw disk) and firmware
    /// boot-order operations. Require exact `core-managed` authority, a
    /// durably stopped VM, and an advertised default-off capability token.
    async fn attach_iso_media(
        &self,
        request: proto::AttachIsoMediaRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn detach_iso_media(
        &self,
        request: proto::DetachIsoMediaRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn update_boot_order(
        &self,
        request: proto::UpdateBootOrderRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn resize_disk(
        &self,
        request: proto::ResizeDiskRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// `audit` is the request's pre-minted audit-outbox row (#706). When
    /// present, the request's operation acceptance and the outbox enqueue
    /// share one transaction. The operation journal INSERT and its
    /// `OperationStarted` event are earlier commits.
    async fn snapshot_vm(
        &self,
        request: proto::SnapshotVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// `audit` follows [`Self::snapshot_vm`].
    async fn restore_snapshot(
        &self,
        request: proto::RestoreSnapshotRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn coredump_vm(
        &self,
        request: proto::CoredumpVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn start_network(
        &self,
        request: proto::StartNetworkRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn stop_network(
        &self,
        request: proto::StopNetworkRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn restart_network(
        &self,
        request: proto::RestartNetworkRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// Fail-closed stop-the-world gate: `pause_first` must be explicit and
    /// true. Both the BFF and this direct control-plane RPC reject the live
    /// path before creating an operation (issue #656).
    /// `audit` is the request's pre-minted audit-outbox row (#706). When
    /// present, the operation acceptance and the outbox enqueue share one
    /// transaction. The `MigrateVm` journal INSERT (with its correlation
    /// discriminator) and its `OperationStarted` event are earlier commits.
    async fn migrate_vm(
        &self,
        request: proto::MigrateVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn update_overlay(
        &self,
        request: proto::UpdateOverlayRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn send_gratuitous_arp(
        &self,
        request: proto::SendGratuitousArpRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// Node-scoped operator action for restart-interrupted
    /// (InspectRequired) core-journal operations. The control plane RELAYS
    /// it to the owning agent's LifecycleService (the agent validates and
    /// terminal-persists against the journal); it never journals on the
    /// node's behalf. Node-local invocation against the agent directly (or
    /// the node's Core API) remains the fallback when the agent socket is
    /// unreachable from the control plane.
    async fn resolve_inspect_required_operation(
        &self,
        request: proto::ResolveInspectRequiredOperationRequest,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// #990: audited operator reclaim of a retained re-dispatched clone
    /// target. The service probes the target's carrier through the owning
    /// agent first; only a successful probe that reports no published
    /// artifact and no in-flight `.part` sibling reaches the store's guarded
    /// delete. A probe transport failure is returned as retryable and
    /// removes nothing.
    async fn reclaim_clone_target(
        &self,
        volume_id: &str,
        requested_by: &str,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<ReclaimCloneTargetReport, ControlPlaneServiceError>;

    /// #1208: relay a bounded streamed image upload to the selected node's
    /// ImageService. Default fails closed so test doubles cannot pretend an
    /// artifact was written.
    async fn upload_image(
        &self,
        _spec: chv_webui_bff::mutations::ImageUploadSpec,
        _chunks: tokio::sync::mpsc::Receiver<
            Result<chv_webui_bff::mutations::ImageUploadChunk, String>,
        >,
    ) -> Result<chv_webui_bff::mutations::ImageUploadResult, ControlPlaneServiceError> {
        Err(ControlPlaneServiceError::Unsupported(
            "streamed image upload is not configured on this control plane".into(),
        ))
    }

    /// #1208: relay an idempotent node-local image artifact delete/reclaim.
    async fn delete_image(
        &self,
        _spec: chv_webui_bff::mutations::ImageDeleteSpec,
    ) -> Result<chv_webui_bff::mutations::ImageDeleteResult, ControlPlaneServiceError> {
        Err(ControlPlaneServiceError::Unsupported(
            "image artifact delete is not configured on this control plane".into(),
        ))
    }
}

/// #990: the facts an operator clone-target reclaim observed and changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReclaimCloneTargetReport {
    pub volume_id: String,
    pub node_id: String,
    pub backend_class: String,
    pub locator: String,
    pub exists: bool,
    pub part_in_flight: bool,
    pub size_bytes: u64,
    /// The audit operation journaled in the same transaction as the delete.
    pub reclaim_operation_id: String,
}

/// #990: read-only artifact facts returned by a probe implementation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ArtifactProbeFacts {
    pub exists: bool,
    pub part_in_flight: bool,
    pub size_bytes: u64,
}

/// Core-managed VMM teardown evidence for one workload.
///
/// Observed guest state is deliberately not part of this type: a
/// `--no-shutdown` VMM reports `Stopped` after guest poweroff while still
/// owning memory/vCPU. Only the executor's terminal StopVm outcome (or an
/// equivalent explicit teardown barrier) can prove the VMM is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CoreVmmTeardownEvidence {
    /// The newest VMM power/lifecycle operation is a terminal-successful
    /// StopVm whose generation is strictly newer than every start/power
    /// intent, so no later or equal-generation intent can create a VMM.
    Proven,
    /// The newest VMM power/lifecycle operation is an in-flight StopVm.
    StopInFlight(OperationId),
    /// No usable proof: either no StopVm exists, it failed, or a later
    /// start/power intent superseded it.
    Missing,
}

/// A proof-capable StopVm followed by one Core-managed removal.
///
/// `journal_sequence` is the StopVm row's insertion sequence. A terminal
/// successful StopVm only proves the current VMM incarnation while it is
/// still the newest lifecycle operation; an old row replayed by an
/// idempotency key never becomes fresh proof for a later StartVm.
///
/// The CP row order is only half of the fence. A StartVm journaled before
/// this StopVm can still be in flight to the agent, and Core accepts equal
/// generations. Removal-scoped stops therefore reserve their generation from
/// the durable sequence at INSERT, making it strictly greater than every
/// already-committed start/power operation. A delayed older StartVm is then
/// rejected by Core's journaled-generation fence even if it reaches the
/// executor after this StopVm has torn the VMM down.
#[derive(Debug, Clone)]
struct CoreStopOperation {
    vm_id: String,
    operation_id: OperationId,
    journal_sequence: i64,
}

/// #990: injectable artifact probe. Production uses the node egress; unit
/// tests substitute a deterministic probe without standing up an agent.
#[async_trait]
pub trait CloneTargetArtifactProbe: Send + Sync {
    async fn probe(
        &self,
        node_id: &str,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        operation_id: &str,
    ) -> Result<ArtifactProbeFacts, ControlPlaneServiceError>;
}

/// Read-only snapshot existence proof used by Core-managed delete accept.
///
/// Production resolves the volume's node through `node_egress`; tests inject a
/// deterministic implementation. `Ok(false)` means the volume carrier was
/// resolved but the named snapshot is absent. Transport, ambiguity, detached
/// fence, and unsupported observations are errors, never absence.
#[async_trait]
pub trait SnapshotExistenceProbe: Send + Sync {
    async fn snapshot_exists(
        &self,
        node_id: &str,
        volume_id: &str,
        snapshot_name: &str,
        operation_id: &str,
    ) -> Result<bool, ControlPlaneServiceError>;
}

/// The durable authority class selected for a snapshot-delete request.
///
/// Exactly `legacy` retains the historical direct-stord path. Exactly
/// `core-managed` journals a Core operation. `core-native`, NULL, missing, and
/// unknown values are refused rather than being collapsed into either path.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SnapshotDeleteAuthority {
    Legacy,
    CoreManaged,
}

/// Durable provenance and caller-observed generation for a Core-managed
/// snapshot delete. Every field is derived from `volumes`/node records; none
/// comes from the caller.
#[derive(Debug, Clone)]
struct CoreSnapshotDeletePlan {
    node_id: NodeId,
    expected_generation: Generation,
    backend_class: String,
    volume_spec_json: Vec<u8>,
    owner_id: String,
    volume_kind: String,
}

/// A previously journaled Core snapshot delete, validated against the replay
/// request before any mutable accept-time probe or marker write.
#[derive(Debug, Clone)]
struct CoreSnapshotDeleteReplay {
    operation_id: OperationId,
    idempotency_key: String,
    status: OperationStatus,
    dispatch_node_id: NodeId,
    expected_generation: Generation,
    /// The dispatch/journal generation reserved by the first accept. A replay
    /// must return and persist this value, never a generation supplied by the
    /// retried request.
    desired_generation: Generation,
    error_code: Option<String>,
}

/// Row 3: durable authority class selected for volume restore.
///
/// Exactly `legacy` retains the historical direct-stord path. Exactly
/// `core-managed` journals a Core operation. Missing/NULL/`core-native`/
/// unknown values are refused rather than collapsed into either path.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RestoreVolumeAuthority {
    Legacy,
    CoreManaged,
}

/// Row 10: durable authority class selected for the SnapshotVolume/CloneVolume
/// copy family. Exactly `legacy` retains the historical direct-stord copy
/// acceptance; exactly `core-managed` journals a marked Core operation.
/// Missing/NULL/`core-native`/unknown values fail closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VolumeCopyAuthority {
    Legacy,
    CoreManaged,
}

/// #1249: authority class resolved at `InjectNmiVm` admission. Core-managed
/// operations are durably marked on their idempotency key; legacy operations
/// keep their historical raw key and never enter Core-journal observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InjectNmiAuthority {
    Legacy,
    CoreManaged,
}

/// Row 10: validated durable replay record for a Core-managed SnapshotVolume
/// or CloneVolume operation.
#[derive(Debug, Clone)]
struct CoreVolumeCopyReplay {
    operation_id: OperationId,
    idempotency_key: String,
    status: OperationStatus,
    operation_type: String,
    resource_id: Option<String>,
    desired_generation: Option<Generation>,
    correlation_id: Option<String>,
    dispatch_node_id: Option<String>,
    error_code: Option<String>,
}

type VolumeCopyReplayRow = (
    String,
    String,
    String,
    String,
    Option<String>,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn volume_copy_replay_from_row(
    row: VolumeCopyReplayRow,
) -> Result<CoreVolumeCopyReplay, ControlPlaneServiceError> {
    let (
        operation_id,
        idempotency_key,
        status,
        operation_type,
        resource_id,
        desired_generation,
        correlation_id,
        dispatch_node_id,
        error_code,
    ) = row;
    let operation_id = OperationId::new(operation_id.clone()).map_err(|e| {
        ControlPlaneServiceError::Internal(format!(
            "invalid operation id {operation_id} in journal: {e}"
        ))
    })?;
    let status = status.parse::<OperationStatus>().map_err(|e| {
        ControlPlaneServiceError::Internal(format!(
            "invalid status in journal for operation {operation_id}: {e}"
        ))
    })?;
    Ok(CoreVolumeCopyReplay {
        operation_id,
        idempotency_key,
        status,
        operation_type,
        resource_id,
        desired_generation: desired_generation
            .filter(|generation| *generation > 0)
            .map(|generation| Generation::new(generation as u64)),
        correlation_id,
        dispatch_node_id,
        error_code,
    })
}

/// Row 3: durable provenance and caller-observed generation for a
/// Core-managed volume restore. Every field except the validated caller
/// observation is derived from durable volume/node records.
#[derive(Debug, Clone)]
struct CoreRestoreVolumePlan {
    node_id: NodeId,
    expected_generation: Generation,
    backend_class: String,
    volume_spec_json: Vec<u8>,
    owner_id: String,
    volume_kind: String,
}

/// Row 3: validated durable replay record for a Core-managed volume restore.
#[derive(Debug, Clone)]
struct CoreRestoreVolumeReplay {
    operation_id: OperationId,
    idempotency_key: String,
    status: OperationStatus,
    dispatch_node_id: NodeId,
    expected_generation: Generation,
    desired_generation: Generation,
    error_code: Option<String>,
}

/// Row 4: durable authority class selected for VM snapshot restore.
///
/// Exactly `legacy` retains the historical request-node admission and
/// direct-CH path (dispatch still resolves the durable VM placement when
/// `dispatch_node_id` is NULL). Exactly `core-managed` journals a Core
/// operation against the durable VM node. Missing/NULL/`core-native`/unknown
/// values are refused.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RestoreSnapshotAuthority {
    Legacy,
    CoreManaged,
}

/// B1 (#1201): durable authority class selected for explicit network
/// attachment operations. Exactly `legacy` is refused for the explicit RPCs
/// with the typed core-managed-mode Unsupported; exactly `core-managed`
/// admits the stopped-VM operation. Missing/NULL/`core-native`/unknown modes
/// fail closed with `FailedPrecondition`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NetworkAttachmentAuthority {
    Legacy,
    CoreManaged,
}

/// Row 4: validated durable plan for a Core-managed VM snapshot restore.
#[derive(Debug, Clone)]
struct CoreRestoreSnapshotPlan {
    node_id: NodeId,
    expected_generation: Generation,
}

/// Row 4: validated durable replay record for a Core-managed VM snapshot
/// restore.
#[derive(Debug, Clone)]
struct CoreRestoreSnapshotReplay {
    operation_id: OperationId,
    idempotency_key: String,
    status: OperationStatus,
    dispatch_node_id: NodeId,
    expected_generation: Generation,
    desired_generation: Generation,
    error_code: Option<String>,
}

#[derive(Clone)]
pub struct LifecycleServiceImplementation {
    node_repo: NodeRepository,
    operation_repo: OperationRepository,
    event_repo: EventRepository,
    desired_state_repo: DesiredStateRepository,
    /// Node egress for operator relays (resolve-inspect-required): the
    /// client pool plus the agent socket pattern used to reach a node.
    /// Absent in unit-test constructions — the relay then fails closed
    /// with `Unsupported` instead of silently mis-relaying.
    node_egress: Option<NodeEgress>,
    /// #990: optional deterministic probe for unit tests. Production leaves
    /// this `None` and uses `node_egress`.
    artifact_probe: Option<Arc<dyn CloneTargetArtifactProbe>>,
    /// Core-managed snapshot-delete accept probe. Production uses
    /// `node_egress`; unit tests inject a deterministic implementation.
    snapshot_probe: Option<Arc<dyn SnapshotExistenceProbe>>,
    /// Bounded synchronous wait for `remove_node` to observe every workload
    /// `Stopped` after journaling the stop intents.
    removal_timeout: Duration,
    removal_poll_interval: Duration,
    /// How long `remove_node` waits for graceful stops before escalating to
    /// `ForceStopVm`. Defaults to half of [`Self::removal_timeout`].
    removal_graceful_timeout: Duration,
    /// E09 §3.3/§5.2: the operator-declared exclusive migration segment, if
    /// any. `migrate_vm` runs the read-only shared-storage preflight
    /// synchronously so a deterministic refusal is a 409 on the request
    /// instead of a journaled operation the caller must poll. Unset means
    /// every shared-storage request is refused (`MIGRATION_NETWORK_UNISOLATED`),
    /// matching the orchestrator's dispatch-time gate.
    migration_network_cidr: Option<chv_config::Ipv4Cidr>,
    /// ADR-056: dedicated migration memory-stream CA policy used by admission
    /// preflight for both shared-storage and local-precopy `tcp:` migrations.
    migration_tls_policy: crate::migration_tls::MigrationTlsPolicy,
    /// P7-5: boot artifacts used when building the canonical Core destination
    /// migration `VmDefinition`. Defaults match the orchestrator's legacy
    /// defaults and are wired from `[hypervisor]` configuration at startup.
    migration_kernel_path: String,
    migration_firmware_path: String,
    /// ADR-053 O2a internal/default-off online-volume-resize gate.
    ///
    /// Production leaves this `false` and advertises no `online-volume-resize`
    /// compatibility token. Hermetic tests may enable it to exercise the
    /// fail-closed admission ordering. When enabled, the control plane proves
    /// durable volume/owner/class/format/attached-VM state and carries the
    /// caller's explicit safe `attachment_id` into the Core carrier (never
    /// deriving it from `volume_id`); the control-plane schema does not
    /// independently prove attachment-id equality, so Core/stord/runtime
    /// enforce the exact durable binding before growth or device resize.
    online_volume_resize_enabled: bool,
    /// ADR-053 O2b internal/default-off online-volume-attach gate.
    ///
    /// Production leaves this `false` and advertises no `online-volume-attach`
    /// compatibility token. Hermetic tests may enable it to exercise the
    /// fail-closed admission ordering. Online attach never falls back to
    /// stopped/next-boot staging or legacy `AddDisk`/`add_disk`.
    online_volume_attach_enabled: bool,
    /// ADR-053 O2c internal/default-off online-nic-attach gate.
    ///
    /// Production leaves this `false` and advertises no `online-nic-attach`
    /// compatibility token. Hermetic tests may enable it to exercise the
    /// fail-closed admission ordering. Online NIC attach never falls back to
    /// the stopped B1 seam or legacy `AddNet`/`add_net`.
    online_nic_attach_enabled: bool,
    /// #1204 B4.1 internal support-fence cache shared with inventory. `None`
    /// keeps every reservation-bearing CP boundary fail-closed.
    compute_reservation_support_cache:
        Option<std::sync::Arc<crate::compute_reservation::NodeComputeReservationSupportCache>>,
    /// #1204 B4.2 internal process-local live-compute support fence cache.
    /// Default absent keeps live-compute intents fail-closed.
    live_compute_update_support_cache:
        Option<std::sync::Arc<crate::compute_reservation::NodeLiveComputeUpdateSupportCache>>,
    /// Default-false internal CP live-compute support gate. Production leaves
    /// this false; hermetic tests opt in through the internal helper seam.
    live_compute_update_support_gate_enabled: bool,
}

/// Process-wide serialization for the five synchronous control-plane-only node
/// controls. Each handler keeps its operation `Pending` through the required
/// state writes and audit commit, then reconciles any stale sibling row. A
/// concurrent handler in this process must not observe and complete another
/// handler's in-flight `Pending` row before those writes are known committed,
/// so the handlers serialize across service clones/instances.
static NODE_CONTROL_SERIAL: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

pub(crate) fn node_control_serial_lock() -> &'static tokio::sync::Mutex<()> {
    NODE_CONTROL_SERIAL.get_or_init(|| tokio::sync::Mutex::new(()))
}

#[cfg(test)]
pub(crate) fn node_control_serial_lock_for_test() -> &'static tokio::sync::Mutex<()> {
    node_control_serial_lock()
}

/// Control-plane → agent egress for operator relays.
#[derive(Clone)]
struct NodeEgress {
    pool: crate::node_client_pool::NodeClientPool,
    node_repo: NodeRepository,
    agent_transport: AgentTransportConfig,
}

/// Error returned by a snapshot-family intent-persist closure.
///
/// The store's atomic name binding refuses a replay whose marker name
/// diverges from the operation's recorded correlation name with
/// [`chv_controlplane_store::StoreError::SnapshotNameMismatch`]. That refusal
/// is a stale/incorrect request, not live-owner contention, so it must not
/// terminalise the shared operation (#993). Every other persist failure keeps
/// the #994 terminalisation behaviour.
#[derive(Debug)]
pub(crate) enum SnapshotIntentPersistError {
    /// The marker name does not match the operation's recorded name; the
    /// payload is the outward `Conflict` message (volume, operation, and both
    /// names).
    NameMismatch(String),
    /// Any other store/service failure, still terminalised by the caller.
    Other(ControlPlaneServiceError),
}

impl From<chv_controlplane_store::StoreError> for SnapshotIntentPersistError {
    fn from(err: chv_controlplane_store::StoreError) -> Self {
        if matches!(
            err,
            chv_controlplane_store::StoreError::SnapshotNameMismatch { .. }
        ) {
            // Reuse the service mapping so the outward message style cannot
            // drift from `From<StoreError> for ControlPlaneServiceError`.
            return match ControlPlaneServiceError::from(err) {
                ControlPlaneServiceError::Conflict(message) => Self::NameMismatch(message),
                other => Self::Other(other),
            };
        }
        Self::Other(err.into())
    }
}

impl From<ControlPlaneServiceError> for SnapshotIntentPersistError {
    fn from(err: ControlPlaneServiceError) -> Self {
        Self::Other(err)
    }
}

/// Row 16: validated durable replay record for a Core-managed resize.
struct CoreResizeReplay {
    operation_id: OperationId,
    idempotency_key: String,
    status: OperationStatus,
    dispatch_node_id: NodeId,
    expected_generation: Generation,
    desired_generation: Generation,
    error_code: Option<String>,
}

/// ADR-053 O2b: validated durable replay record for an online `AttachVolume`.
struct CoreAttachReplay {
    operation_id: OperationId,
    idempotency_key: String,
    status: OperationStatus,
    dispatch_node_id: NodeId,
    desired_generation: Generation,
    error_code: Option<String>,
}

/// ADR-053 O2c: validated durable replay record for an online `AttachNetwork`.
struct CoreOnlineNetworkReplay {
    operation_id: OperationId,
    idempotency_key: String,
    status: OperationStatus,
    dispatch_node_id: NodeId,
    desired_generation: Generation,
    error_code: Option<String>,
}

/// B3: why attached-VM durable state evidence refused an offline attached
/// resize. The helper is shared by BFF, lifecycle admission and orchestrator
/// dispatch so all three fail closed on the same strict desired+observed
/// Stopped evidence without reusing looser compute-resize predicates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ResizeAttachedVmRefusal {
    NotFound,
    Unobserved,
    NotStopped {
        desired_power_state: Option<String>,
        observed_power_state: Option<String>,
    },
}

impl ResizeAttachedVmRefusal {
    pub(crate) fn message(&self, vm_id: &str) -> String {
        match self {
            Self::NotFound => format!(
                "attached VM {vm_id} was not found or has been deleted; offline attached \
                 resize requires a live VM proven Stopped"
            ),
            Self::Unobserved => format!(
                "attached VM {vm_id} is unobserved; offline attached resize requires explicit \
                 desired and observed power state Stopped"
            ),
            Self::NotStopped {
                desired_power_state,
                observed_power_state,
            } => format!(
                "attached VM {vm_id} must be Stopped in both desired and observed state before \
                 offline resize (desired_power_state={desired_power_state:?}, \
                 observed_power_state={observed_power_state:?})"
            ),
        }
    }
}

pub(crate) fn check_resize_attached_vm_state(
    vm_present: bool,
    desired_power_state: Option<&str>,
    observed_power_state: Option<&str>,
) -> Result<(), ResizeAttachedVmRefusal> {
    if !vm_present {
        return Err(ResizeAttachedVmRefusal::NotFound);
    }
    let normalize = |value: Option<&str>| {
        value
            .map(|state| state.trim().to_ascii_lowercase())
            .filter(|state| !state.is_empty())
    };
    let desired = normalize(desired_power_state);
    let observed = normalize(observed_power_state);
    let Some(desired) = desired else {
        return Err(ResizeAttachedVmRefusal::Unobserved);
    };
    if desired != "stopped" {
        return Err(ResizeAttachedVmRefusal::NotStopped {
            desired_power_state: desired_power_state.map(str::to_string),
            observed_power_state: observed_power_state.map(str::to_string),
        });
    }
    let Some(observed) = observed else {
        return Err(ResizeAttachedVmRefusal::Unobserved);
    };
    if observed == "unknown" {
        return Err(ResizeAttachedVmRefusal::Unobserved);
    }
    if observed != "stopped" {
        return Err(ResizeAttachedVmRefusal::NotStopped {
            desired_power_state: desired_power_state.map(str::to_string),
            observed_power_state: observed_power_state.map(str::to_string),
        });
    }
    Ok(())
}

/// ADR-053 O2a: why online attached-VM durable state evidence refused an
/// online resize. Strict desired and observed `Running` is required; no
/// stopped/paused/transitioning/unknown state is accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ResizeOnlineVmRefusal {
    NotFound,
    Unobserved,
    NotRunning {
        desired_power_state: Option<String>,
        observed_power_state: Option<String>,
    },
}

impl ResizeOnlineVmRefusal {
    pub(crate) fn message(&self, vm_id: &str) -> String {
        match self {
            Self::NotFound => format!(
                "attached VM {vm_id} was not found or has been deleted; online resize requires \
                 a live VM proven Running"
            ),
            Self::Unobserved => format!(
                "attached VM {vm_id} is unobserved; online resize requires explicit desired and \
                 observed power state Running"
            ),
            Self::NotRunning {
                desired_power_state,
                observed_power_state,
            } => format!(
                "attached VM {vm_id} must be Running in both desired and observed state for \
                 online resize (desired_power_state={desired_power_state:?}, \
                 observed_power_state={observed_power_state:?})"
            ),
        }
    }
}

pub(crate) fn check_resize_online_vm_state(
    vm_present: bool,
    desired_power_state: Option<&str>,
    observed_power_state: Option<&str>,
) -> Result<(), ResizeOnlineVmRefusal> {
    if !vm_present {
        return Err(ResizeOnlineVmRefusal::NotFound);
    }
    let normalize = |value: Option<&str>| {
        value
            .map(|state| state.trim().to_ascii_lowercase())
            .filter(|state| !state.is_empty())
    };
    let desired = normalize(desired_power_state);
    let observed = normalize(observed_power_state);
    let Some(desired) = desired else {
        return Err(ResizeOnlineVmRefusal::Unobserved);
    };
    if desired != "running" {
        return Err(ResizeOnlineVmRefusal::NotRunning {
            desired_power_state: desired_power_state.map(str::to_string),
            observed_power_state: observed_power_state.map(str::to_string),
        });
    }
    let Some(observed) = observed else {
        return Err(ResizeOnlineVmRefusal::Unobserved);
    };
    if observed == "unknown" {
        return Err(ResizeOnlineVmRefusal::Unobserved);
    }
    if observed != "running" {
        return Err(ResizeOnlineVmRefusal::NotRunning {
            desired_power_state: desired_power_state.map(str::to_string),
            observed_power_state: observed_power_state.map(str::to_string),
        });
    }
    Ok(())
}

/// #1249: why durable VM state evidence refused a fresh NMI injection.
/// NMI is a guest-crashing diagnostic: only a live VM with explicit desired
/// and observed `Running` may receive one. Missing, unknown, stopped, paused,
/// transitioning, or deleted VMs all fail closed before journaling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InjectNmiVmRefusal {
    NotFound,
    Unobserved,
    NotRunning {
        desired_power_state: Option<String>,
        observed_power_state: Option<String>,
    },
}

impl InjectNmiVmRefusal {
    pub(crate) fn status(&self) -> u16 {
        match self {
            Self::NotFound => 404,
            Self::Unobserved | Self::NotRunning { .. } => 409,
        }
    }

    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::NotFound => "INJECT_NMI_VM_NOT_FOUND",
            Self::Unobserved => "INJECT_NMI_VM_STATE_UNOBSERVED",
            Self::NotRunning { .. } => "INJECT_NMI_VM_NOT_RUNNING",
        }
    }

    pub(crate) fn message(&self, vm_id: &str) -> String {
        match self {
            Self::NotFound => format!(
                "vm {vm_id} was not found or has been deleted; NMI injection requires a live \
                 VM proven Running"
            ),
            Self::Unobserved => format!(
                "vm {vm_id} is unobserved; NMI injection requires explicit desired and observed \
                 power state Running"
            ),
            Self::NotRunning {
                desired_power_state,
                observed_power_state,
            } => format!(
                "vm {vm_id} must be Running in both desired and observed state for NMI injection \
                 (desired_power_state={desired_power_state:?}, \
                 observed_power_state={observed_power_state:?})"
            ),
        }
    }

    pub(crate) fn into_error(self, vm_id: &str) -> ControlPlaneServiceError {
        ControlPlaneServiceError::ClusterApi {
            status: self.status(),
            code: self.code().to_string(),
            message: self.message(vm_id),
        }
    }
}

/// #1254: why durable VM state evidence refused a virtio-balloon target
/// mutation. Balloon target convergence is a live-only operation and requires
/// explicit desired and observed `Running`; missing, unknown, stopped,
/// paused, or transitioning VMs fail closed before journaling or persisting
/// the target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BalloonTargetVmRefusal {
    Unobserved,
    NotRunning {
        desired_power_state: Option<String>,
        observed_power_state: Option<String>,
    },
}

impl BalloonTargetVmRefusal {
    pub(crate) fn status(&self) -> u16 {
        409
    }

    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Unobserved => "BALLOON_TARGET_VM_STATE_UNOBSERVED",
            Self::NotRunning { .. } => "BALLOON_TARGET_VM_NOT_RUNNING",
        }
    }

    pub(crate) fn message(&self, vm_id: &str) -> String {
        match self {
            Self::Unobserved => format!(
                "vm {vm_id} is unobserved; balloon target updates require explicit desired and \
                 observed power state Running"
            ),
            Self::NotRunning {
                desired_power_state,
                observed_power_state,
            } => format!(
                "vm {vm_id} must be Running in both desired and observed state for balloon target \
                 updates (desired_power_state={desired_power_state:?}, \
                 observed_power_state={observed_power_state:?})"
            ),
        }
    }

    pub(crate) fn into_error(self, vm_id: &str) -> ControlPlaneServiceError {
        ControlPlaneServiceError::ClusterApi {
            status: self.status(),
            code: self.code().to_string(),
            message: self.message(vm_id),
        }
    }
}

pub(crate) fn check_balloon_target_vm_state(
    desired_power_state: Option<&str>,
    observed_power_state: Option<&str>,
) -> Result<(), BalloonTargetVmRefusal> {
    let normalize = |value: Option<&str>| {
        value
            .map(|state| state.trim().to_ascii_lowercase())
            .filter(|state| !state.is_empty())
    };
    let desired = normalize(desired_power_state);
    let observed = normalize(observed_power_state);
    if desired.is_none()
        || observed.is_none()
        || desired.as_deref() == Some("unknown")
        || observed.as_deref() == Some("unknown")
    {
        return Err(BalloonTargetVmRefusal::Unobserved);
    }
    if desired.as_deref() != Some("running") || observed.as_deref() != Some("running") {
        return Err(BalloonTargetVmRefusal::NotRunning {
            desired_power_state: desired_power_state.map(str::to_string),
            observed_power_state: observed_power_state.map(str::to_string),
        });
    }
    Ok(())
}

pub(crate) fn check_inject_nmi_vm_state(
    vm_present: bool,
    desired_power_state: Option<&str>,
    observed_power_state: Option<&str>,
) -> Result<(), InjectNmiVmRefusal> {
    if !vm_present {
        return Err(InjectNmiVmRefusal::NotFound);
    }
    let normalize = |value: Option<&str>| {
        value
            .map(|state| state.trim().to_ascii_lowercase())
            .filter(|state| !state.is_empty())
    };
    let desired = normalize(desired_power_state);
    let observed = normalize(observed_power_state);
    // #1249 review: missing/unknown evidence is `STATE_UNOBSERVED` even when
    // the other half is a known non-Running state (e.g. desired Stopped with
    // observed Unknown). Only fully-observed non-Running states are
    // `NOT_RUNNING`, matching the Core, runtime, and legacy agent predicates.
    if desired.is_none()
        || observed.is_none()
        || desired.as_deref() == Some("unknown")
        || observed.as_deref() == Some("unknown")
    {
        return Err(InjectNmiVmRefusal::Unobserved);
    }
    if desired.as_deref() != Some("running") || observed.as_deref() != Some("running") {
        return Err(InjectNmiVmRefusal::NotRunning {
            desired_power_state: desired_power_state.map(str::to_string),
            observed_power_state: observed_power_state.map(str::to_string),
        });
    }
    Ok(())
}

/// ADR-053 O2a: strict control-plane online-resize request field validation.
/// Returns the trimmed `(attached_vm_id, attachment_id)` only when online
/// intent and both safe identifiers are present. Offline requests must carry
/// no `attachment_id`; malformed or partial online fields fail closed.
pub(crate) fn validate_resize_online_fields(
    online: bool,
    volume_id: &str,
    attached_vm_id: &str,
    attachment_id: &str,
) -> Result<Option<(String, String)>, ControlPlaneServiceError> {
    if !online {
        if !attachment_id.is_empty() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "attachment_id requires online = true on volume resize".into(),
            ));
        }
        return Ok(None);
    }
    if attached_vm_id.is_empty() || !chv_common::is_safe_id(attached_vm_id) {
        return Err(ControlPlaneServiceError::InvalidArgument(
            "online volume resize requires a non-empty safe attached_vm_id".into(),
        ));
    }
    if attachment_id.is_empty() || !chv_common::is_safe_id(attachment_id) {
        return Err(ControlPlaneServiceError::InvalidArgument(
            "online volume resize requires a non-empty safe attachment_id".into(),
        ));
    }
    if attachment_id == volume_id {
        return Err(ControlPlaneServiceError::InvalidArgument(
            "online volume resize attachment_id must not be derived from volume_id".into(),
        ));
    }
    Ok(Some((
        attached_vm_id.to_string(),
        attachment_id.to_string(),
    )))
}

/// ADR-053 O2b: strict control-plane online-attach request field validation.
/// Online intent requires a complete safe `(vm_id, attachment_id)` pair and an
/// explicit attachment id distinct from `volume_id`. Offline requests must
/// carry no `attachment_id`. Malformed/partial online fields fail closed.
pub(crate) fn validate_attach_online_fields(
    online: bool,
    vm_id: &str,
    volume_id: &str,
    attachment_id: &str,
) -> Result<Option<String>, ControlPlaneServiceError> {
    if !online {
        if !attachment_id.is_empty() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "attachment_id requires online = true on volume attach".into(),
            ));
        }
        return Ok(None);
    }
    if vm_id.is_empty() || !chv_common::is_safe_id(vm_id) {
        return Err(ControlPlaneServiceError::InvalidArgument(
            "online volume attach requires a non-empty safe target vm_id".into(),
        ));
    }
    if volume_id.is_empty() || !chv_common::is_safe_id(volume_id) {
        return Err(ControlPlaneServiceError::InvalidArgument(
            "online volume attach requires a non-empty safe volume_id".into(),
        ));
    }
    if attachment_id.is_empty() || !chv_common::is_safe_id(attachment_id) {
        return Err(ControlPlaneServiceError::InvalidArgument(
            "online volume attach requires a non-empty safe attachment_id".into(),
        ));
    }
    if attachment_id == volume_id {
        return Err(ControlPlaneServiceError::InvalidArgument(
            "online volume attach attachment_id must not be derived from volume_id".into(),
        ));
    }
    Ok(Some(attachment_id.to_string()))
}

/// B3: load durable VM presence plus desired/observed power-state evidence.
/// Observed evidence is the explicit `vm_observed_state.observed_power_state`
/// column; NULL/unknown is never inferred from desired state or runtime_status.
pub(crate) async fn load_resize_attached_vm_state(
    pool: &chv_controlplane_store::StorePool,
    vm_id: &str,
) -> Result<(bool, Option<String>, Option<String>), sqlx::Error> {
    let row: (i64, Option<String>, Option<String>) = sqlx::query_as(
        r#"
        SELECT CASE WHEN lv.vm_id IS NULL THEN 0 ELSE 1 END,
               vds.desired_power_state,
               vos.observed_power_state
        FROM (SELECT ?1 AS vm_id) probe
        LEFT JOIN live_vms lv ON lv.vm_id = probe.vm_id
        LEFT JOIN vm_desired_state vds ON vds.vm_id = probe.vm_id
        LEFT JOIN vm_observed_state vos ON vos.vm_id = probe.vm_id
        "#,
    )
    .bind(vm_id)
    .fetch_one(pool)
    .await?;
    Ok((row.0 != 0, row.1, row.2))
}

/// #1249: load durable VM presence plus desired/observed power-state evidence
/// and the observation timestamp for NMI admission. Unlike resize attachment
/// checks, NMI additionally requires a fresh `vm_observed_state.observed_at`.
pub(crate) async fn load_inject_nmi_vm_state(
    pool: &chv_controlplane_store::StorePool,
    vm_id: &str,
) -> Result<(bool, Option<String>, Option<String>, Option<String>), sqlx::Error> {
    let row: (i64, Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        r#"
        SELECT CASE WHEN lv.vm_id IS NULL THEN 0 ELSE 1 END,
               vds.desired_power_state,
               vos.observed_power_state,
               vos.observed_at
        FROM (SELECT ?1 AS vm_id) probe
        LEFT JOIN live_vms lv ON lv.vm_id = probe.vm_id
        LEFT JOIN vm_desired_state vds ON vds.vm_id = probe.vm_id
        LEFT JOIN vm_observed_state vos ON vos.vm_id = probe.vm_id
        "#,
    )
    .bind(vm_id)
    .fetch_one(pool)
    .await?;
    Ok((row.0 != 0, row.1, row.2, row.3))
}

/// #1249: an NMI admission observation must be no older than the inventory
/// staleness bound. Missing/unparseable timestamps fail closed.
fn inject_nmi_observation_is_fresh(observed_at: Option<&str>, now: time::OffsetDateTime) -> bool {
    observed_at
        .and_then(|value| chv_common::datetime::parse_rfc3339(value).ok())
        .map(|at| {
            // #1249 review: a future timestamp is not a fresh observation. It
            // usually means the reporting agent clock is ahead; reject it
            // before comparing ages so even a sub-second future timestamp
            // cannot truncate to zero and satisfy an upper-bound-only check.
            now >= at
                && now - at
                    <= time::Duration::seconds(
                        chv_controlplane_types::cluster::INVENTORY_STALE_AFTER_SECONDS,
                    )
        })
        .unwrap_or(false)
}

/// Row 16: durable Core resize provenance resolved by `prepare_core_resize`.
struct CoreResizePlan {
    node_id: NodeId,
    expected_generation: Generation,
    backend_class: String,
    owner_id: String,
    volume_kind: String,
    current_size_bytes: u64,
    new_size_bytes: u64,
    attached_vm_id: Option<String>,
}

struct PersistedCoreMigrationReplayRequest<'a> {
    node_id: NodeId,
    vm_id: &'a ResourceId,
    source_node_id: &'a str,
    destination_node_id: &'a str,
    correlation_id: String,
    row: &'a chv_controlplane_store::MigrationRecord,
}

/// Durable result of one P7-5 Core migration admission, reused by the P7-6
/// re-home service to bind a plan entry to the exact persisted fences.
#[derive(Debug, Clone)]
pub(crate) struct RehomeCoreAdmissionOutcome {
    pub operation_id: OperationId,
    pub migration_id: String,
    pub destination_node_id: String,
}

/// #1254: validate an optional CP create/reconcile fragment balloon config
/// strictly against the fragment's declared VM memory. Absent stays absent
/// (no device); present requires positive RAM and a target strictly below it.
pub(crate) fn validated_vm_spec_balloon(
    spec: &VmSpec,
) -> Result<Option<chv_common::balloon::BalloonConfig>, ControlPlaneServiceError> {
    let Some(balloon) = spec.balloon else {
        return Ok(None);
    };
    let memory_bytes = match spec.memory_bytes {
        Some(memory) if memory > 0 => memory as u64,
        _ => {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "balloon requires positive memory_bytes".to_string(),
            ))
        }
    };
    balloon
        .validate_for_memory(memory_bytes)
        .map_err(|reason| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid balloon: {reason}"))
        })?;
    Ok(Some(balloon))
}

impl LifecycleServiceImplementation {
    pub fn new(
        node_repo: NodeRepository,
        operation_repo: OperationRepository,
        event_repo: EventRepository,
        desired_state_repo: DesiredStateRepository,
    ) -> Self {
        Self {
            node_repo,
            operation_repo,
            event_repo,
            desired_state_repo,
            node_egress: None,
            artifact_probe: None,
            snapshot_probe: None,
            removal_timeout: Duration::from_secs(60),
            removal_poll_interval: Duration::from_millis(500),
            removal_graceful_timeout: Duration::from_secs(30),
            migration_network_cidr: None,
            migration_tls_policy: crate::migration_tls::MigrationTlsPolicy::unconfigured(),
            migration_kernel_path: "/var/lib/chv/vmlinux".to_string(),
            migration_firmware_path: "/var/lib/chv/hypervisor-fw".to_string(),
            online_volume_resize_enabled: false,
            online_volume_attach_enabled: false,
            online_nic_attach_enabled: false,
            compute_reservation_support_cache: None,
            live_compute_update_support_cache: None,
            live_compute_update_support_gate_enabled: false,
        }
    }

    /// Wire the shared process-local compute-reservation support cache.
    pub fn with_compute_reservation_support_cache(
        mut self,
        cache: std::sync::Arc<crate::compute_reservation::NodeComputeReservationSupportCache>,
    ) -> Self {
        self.compute_reservation_support_cache = Some(cache);
        self
    }

    /// Wire the shared process-local #1204 B4.2 live-compute support cache.
    pub fn with_live_compute_update_support_cache(
        mut self,
        cache: std::sync::Arc<crate::compute_reservation::NodeLiveComputeUpdateSupportCache>,
    ) -> Self {
        self.live_compute_update_support_cache = Some(cache);
        self
    }

    /// Default-off internal CP live-compute support gate. Production keeps
    /// this false; hermetic tests enable it only to exercise the pre-dispatch
    /// fence helper while the public stopped-only resize gate stays first.
    pub fn with_live_compute_update_support_gate(mut self, enabled: bool) -> Self {
        self.live_compute_update_support_gate_enabled = enabled;
        self
    }

    /// #1204 B4.2 internal pre-journal/pre-dispatch live-compute support
    /// fence helper. `live_compute_intent` must be false for stopped/next-boot
    /// compute resizes and balloon-only resizes so existing compatibility
    /// behavior is unchanged. A live intent requires both the internal
    /// default-false gate and a fresh positive cached support report; absent,
    /// false, stale, restarted, or withdrawn proof refuses typed with no
    /// journaling or agent wire request.
    #[cfg(test)]
    pub(crate) fn ensure_live_compute_pre_dispatch_support(
        &self,
        target_node_id: Option<&str>,
        live_compute_intent: bool,
        boundary: &str,
    ) -> Result<(), ControlPlaneServiceError> {
        if !live_compute_intent {
            return Ok(());
        }
        crate::compute_reservation::ensure_live_compute_update_support(
            target_node_id,
            self.live_compute_update_support_cache.as_ref(),
            self.live_compute_update_support_gate_enabled,
            Self::now_ms(),
            boundary,
        )
    }

    /// ADR-053 O2a hermetic-test hook for the default-off online-resize gate.
    /// Production constructors leave the gate disabled and advertise no token.
    pub fn with_online_volume_resize_enabled(mut self, enabled: bool) -> Self {
        self.online_volume_resize_enabled = enabled;
        self
    }

    /// ADR-053 O2b hermetic-test hook for the default-off online-attach gate.
    /// Production constructors leave the gate disabled and advertise no token.
    pub fn with_online_volume_attach_enabled(mut self, enabled: bool) -> Self {
        self.online_volume_attach_enabled = enabled;
        self
    }

    /// ADR-053 O2c hermetic-test hook for the default-off online NIC attach gate.
    /// Production constructors leave the gate disabled and advertise no token.
    pub fn with_online_nic_attach_enabled(mut self, enabled: bool) -> Self {
        self.online_nic_attach_enabled = enabled;
        self
    }

    /// E09: wires the declared migration segment so `migrate_vm` can run the
    /// shared-storage admission preflight before journaling. The orchestrator
    /// still re-runs the same read-only checks at dispatch (TOCTOU recheck).
    pub fn with_migration_network_cidr(mut self, cidr: Option<chv_config::Ipv4Cidr>) -> Self {
        self.migration_network_cidr = cidr;
        self
    }

    /// ADR-056: wires the startup-validated migration CA policy for migration
    /// admission preflight.
    pub fn with_migration_tls_policy(
        mut self,
        policy: crate::migration_tls::MigrationTlsPolicy,
    ) -> Self {
        self.migration_tls_policy = policy;
        self
    }

    /// P7-5: wires the configured boot artifacts used for canonical Core
    /// destination migration definitions.
    pub fn with_migration_boot_paths(
        mut self,
        kernel_path: impl Into<String>,
        firmware_path: impl Into<String>,
    ) -> Self {
        self.migration_kernel_path = kernel_path.into();
        self.migration_firmware_path = firmware_path.into();
        self
    }

    /// Override the bounded removal wait (tests use a short timeout and poll
    /// interval). The graceful stop window defaults to half the timeout.
    pub fn with_removal_wait(mut self, timeout: Duration, poll_interval: Duration) -> Self {
        self.removal_timeout = timeout;
        self.removal_poll_interval = poll_interval;
        self.removal_graceful_timeout = timeout / 2;
        self
    }

    /// Wires the control-plane → agent egress used to relay operator
    /// actions (resolve-inspect-required) to the owning node's agent.
    pub fn with_node_egress(
        mut self,
        pool: crate::node_client_pool::NodeClientPool,
        agent_transport: impl Into<AgentTransportConfig>,
    ) -> Self {
        self.node_egress = Some(NodeEgress {
            pool,
            node_repo: self.node_repo.clone(),
            agent_transport: agent_transport.into(),
        });
        self
    }

    pub(crate) fn now_ms() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64
    }

    pub(crate) fn rehome_pool(&self) -> chv_controlplane_store::StorePool {
        self.operation_repo.pool().clone()
    }

    pub(crate) fn rehome_node_repo(&self) -> NodeRepository {
        self.node_repo.clone()
    }

    pub(crate) fn rehome_migration_network_cidr(&self) -> Option<chv_config::Ipv4Cidr> {
        self.migration_network_cidr
    }

    pub(crate) fn rehome_migration_tls_policy(&self) -> &crate::migration_tls::MigrationTlsPolicy {
        &self.migration_tls_policy
    }

    /// #990: override the artifact probe (tests).
    pub fn with_artifact_probe(mut self, probe: Arc<dyn CloneTargetArtifactProbe>) -> Self {
        self.artifact_probe = Some(probe);
        self
    }

    /// Override the Core snapshot-delete existence probe (tests).
    pub fn with_snapshot_existence_probe(mut self, probe: Arc<dyn SnapshotExistenceProbe>) -> Self {
        self.snapshot_probe = Some(probe);
        self
    }

    async fn probe_clone_target_artifact(
        &self,
        node_id: &str,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        operation_id: &str,
    ) -> Result<ArtifactProbeFacts, ControlPlaneServiceError> {
        if let Some(probe) = &self.artifact_probe {
            return probe
                .probe(node_id, volume_id, backend_class, locator, operation_id)
                .await;
        }
        let egress = self.node_egress.as_ref().ok_or_else(|| {
            ControlPlaneServiceError::Unsupported(
                "reclaim_clone_target artifact probe is not configured on this control plane"
                    .into(),
            )
        })?;
        let node = Self::parse_node_id(node_id.to_string())?;
        let resolved =
            resolve_node_endpoint(&egress.node_repo, &egress.agent_transport, node.as_str())
                .await
                .map_err(|e| ControlPlaneServiceError::InvalidArgument(e.to_string()))?;
        let mut client = egress
            .pool
            .get_or_connect(node.as_str(), &resolved)
            .await
            .map_err(|e| {
                ControlPlaneServiceError::NodeUnavailable(format!(
                    "cannot reach agent for node {node}: {e}"
                ))
            })?;
        let response = client
            .probe_volume_artifact(
                node.as_str(),
                volume_id,
                backend_class,
                locator,
                operation_id,
            )
            .await
            .map_err(|e| match e {
                ChvError::BackendUnavailable { backend, reason } => {
                    ControlPlaneServiceError::NodeUnavailable(format!(
                        "agent probe_volume_artifact unavailable ({backend}): {reason}"
                    ))
                }
                other => ControlPlaneServiceError::Internal(format!(
                    "agent probe_volume_artifact failed: {other}"
                )),
            })?;
        Ok(ArtifactProbeFacts {
            exists: response.exists,
            part_in_flight: response.part_in_flight,
            size_bytes: response.size_bytes,
        })
    }

    pub(crate) fn meta_from_request(
        &self,
        meta: Option<proto::RequestMeta>,
    ) -> Result<proto::RequestMeta, ControlPlaneServiceError> {
        meta.ok_or_else(|| ControlPlaneServiceError::InvalidArgument("missing meta".into()))
    }

    pub(crate) fn normalize_requested_by(meta: &proto::RequestMeta) -> Option<String> {
        if meta.requested_by.is_empty() {
            None
        } else {
            Some(meta.requested_by.clone())
        }
    }

    pub(crate) fn desired_generation_from_meta(
        meta: &proto::RequestMeta,
    ) -> Result<Generation, ControlPlaneServiceError> {
        if meta.desired_state_version.is_empty() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "desired_state_version is required".into(),
            ));
        }
        Generation::from_str(&meta.desired_state_version).map_err(|_| {
            ControlPlaneServiceError::InvalidArgument("generation must be numeric".into())
        })
    }

    /// Resolve the caller-observed VM generation for a media/boot-order
    /// request and force the operation/dispatch meta to auto allocation.
    ///
    /// New clients send `request.expected_generation > 0` with meta `auto`.
    /// Pre-upgrade/old-wire clients encoded the observed generation in
    /// `meta.desired_state_version` with the additive field absent (0); that
    /// numeric legacy value is promoted to the same expected-generation fence
    /// for CAS, correlation, and replay matching while dispatch generation
    /// remains auto-reserved. Contradictory numeric field/meta values and
    /// malformed legacy meta fail closed as InvalidArgument.
    fn media_boot_expected_generation(
        meta: &mut proto::RequestMeta,
        wire_expected_generation: u64,
    ) -> Result<Option<u64>, ControlPlaneServiceError> {
        let wire = expected_generation_from_proto(wire_expected_generation)?;
        let incoming = meta.desired_state_version.as_str();
        let expected = if incoming == DESIRED_GENERATION_AUTO || incoming.trim().is_empty() {
            // Proto3 absence of both carriers is the legacy/auto shape: no
            // exact-generation fence, while dispatch generation still comes
            // from the durable auto allocator.
            wire
        } else {
            let legacy = Self::desired_generation_from_meta(meta)?.get();
            match wire {
                Some(field) if field != legacy => {
                    return Err(ControlPlaneServiceError::InvalidArgument(format!(
                        "expected_generation {field} conflicts with legacy \
                         meta.desired_state_version {legacy}"
                    )))
                }
                Some(field) => Some(field),
                None => Some(legacy),
            }
        };
        meta.desired_state_version = DESIRED_GENERATION_AUTO.to_string();
        Ok(expected)
    }

    pub(crate) fn ok_ack(operation_id: &OperationId, summary: &str) -> proto::AckResponse {
        proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: operation_id.to_string(),
                status: "OK".into(),
                node_observed_generation: "".into(),
                error_code: "".into(),
                human_summary: summary.into(),
                receiver_url: String::new(),
            }),
        }
    }

    /// Truthful replay acknowledgement for a network operation already
    /// recorded with a terminal non-success status. The `ResultMeta.status`
    /// and `error_code` carry the recorded outcome rather than `"OK"`, and the
    /// summary never claims the mutation was accepted or applied.
    fn recorded_terminal_failure_ack(
        operation_id: &OperationId,
        operation_type: &str,
        status: &str,
        error_code: Option<&str>,
        error_message: Option<&str>,
    ) -> proto::AckResponse {
        let code = error_code.unwrap_or("").trim();
        let reason = error_message.unwrap_or("").trim();
        let mut summary = format!(
            "replayed {operation_type} operation {operation_id} already reached terminal status \
             {status}"
        );
        if !code.is_empty() {
            summary.push_str(&format!(" ({code})"));
        }
        if !reason.is_empty() {
            summary.push_str(&format!(": {reason}"));
        }
        summary.push_str("; desired state was not reapplied");
        proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: operation_id.to_string(),
                status: status.to_string(),
                node_observed_generation: "".into(),
                error_code: code.to_string(),
                human_summary: summary,
                receiver_url: String::new(),
            }),
        }
    }

    /// Operation id for an idempotent no-op acknowledgement that journals no
    /// new operation (already-draining / already-removed).
    pub(crate) fn synthetic_operation_id(
        operation_type: &str,
    ) -> Result<OperationId, ControlPlaneServiceError> {
        OperationId::new(format!(
            "{}-{}",
            operation_type,
            chv_common::gen_resource_id()
        ))
        .map_err(|e| ControlPlaneServiceError::Internal(format!("invalid operation_id: {}", e)))
    }

    pub(crate) fn parse_node_id(s: String) -> Result<NodeId, ControlPlaneServiceError> {
        let node_id = NodeId::new(s).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid node_id: {}", e))
        })?;
        // Request-supplied node ids eventually reach agent-socket pattern
        // substitution (orchestrator dispatch, migration, the resolve relay):
        // reject traversal-shaped ids at this single request boundary.
        // `is_safe_path_component` (not the stricter `is_safe_id`) so ids a
        // deployment legitimately uses keep working — only the traversal
        // vectors (separators, dot components, control characters) fail.
        if !chv_common::is_safe_path_component(node_id.as_str()) {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "invalid node_id {:?}: must be a single path component",
                node_id.as_str()
            )));
        }
        Ok(node_id)
    }

    pub(crate) fn parse_vm_id(s: String) -> Result<ResourceId, ControlPlaneServiceError> {
        ResourceId::new(s)
            .map_err(|e| ControlPlaneServiceError::InvalidArgument(format!("invalid vm_id: {}", e)))
    }

    fn parse_volume_id(s: String) -> Result<ResourceId, ControlPlaneServiceError> {
        ResourceId::new(s).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid volume_id: {}", e))
        })
    }

    fn parse_network_id(s: String) -> Result<ResourceId, ControlPlaneServiceError> {
        ResourceId::new(s).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid network_id: {}", e))
        })
    }

    /// #947 round 3: accept only a snapshot name that survives the dispatch /
    /// terminal-clear canonicalisation unchanged.
    ///
    /// The accept persists the raw request name into both
    /// `operations.correlation_id` (the dispatch payload) and
    /// `volume_desired_state.snapshot_name` (the marker), while dispatch and
    /// the terminal marker clear derive the name with
    /// [`snapshot_name_from_correlation`] (trim + optional `snapshot_name=`
    /// prefix strip). A padded or prefixed request would execute as the
    /// canonical name but never match the raw marker name at terminal clear,
    /// stranding `snapshot_op` and blocking migration preflight. Reject it
    /// before any operation or marker write rather than silently rewriting
    /// the artifact name.
    fn validate_snapshot_name(snapshot_name: &str) -> Result<(), ControlPlaneServiceError> {
        if snapshot_name.is_empty() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "snapshot_name must not be empty".into(),
            ));
        }
        if snapshot_name_from_correlation(Some(snapshot_name)) != Some(snapshot_name) {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "snapshot_name must not have leading or trailing whitespace and must not start \
                 with the reserved 'snapshot_name=' prefix"
                    .into(),
            ));
        }
        Ok(())
    }

    /// Resolve the volume's durable node and authority for snapshot delete.
    ///
    /// The request's node is advisory only: dispatch is driven by
    /// `volumes.node_id`, so the same durable row must decide whether this is
    /// the historical direct-stord path or a Core journal operation. Unlike
    /// the older fail-open mode helper, missing/unknown/`core-native`
    /// authority is a refusal: silently choosing direct stord could bypass the
    /// Core journal on a node whose authority is not explicitly legacy.
    async fn resolve_snapshot_delete_authority(
        &self,
        volume_id: &ResourceId,
    ) -> Result<
        (
            SnapshotDeleteAuthority,
            chv_controlplane_store::VolumeSummaryRow,
            NodeId,
        ),
        ControlPlaneServiceError,
    > {
        let summary = self
            .desired_state_repo
            .get_volume_summary(volume_id)
            .await?
            .ok_or_else(|| {
                ControlPlaneServiceError::InvalidArgument(format!(
                    "volume snapshot deletion requires a durable volume record for {volume_id}"
                ))
            })?;
        let node_id = summary
            .node_id
            .as_deref()
            .filter(|node| !node.trim().is_empty())
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "volume {volume_id} has no owning node; snapshot deletion authority cannot be proven"
                ))
            })
            .and_then(|node| {
                NodeId::new(node).map_err(|_| {
                    ControlPlaneServiceError::FailedPrecondition(format!(
                        "volume {volume_id} has an invalid owning node id '{node}'"
                    ))
                })
            })?;
        let mode = self.node_repo.get_authority_mode(&node_id).await?;
        let authority = match mode.as_deref() {
            Some(AUTHORITY_MODE_LEGACY) => SnapshotDeleteAuthority::Legacy,
            Some(AUTHORITY_MODE_CORE_MANAGED) => SnapshotDeleteAuthority::CoreManaged,
            other => {
                return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                    "volume snapshot deletion on node {node_id} requires an explicit 'legacy' \
                     or 'core-managed' authority, found {}",
                    other.unwrap_or("<missing>")
                )));
            }
        };
        Ok((authority, summary, node_id))
    }

    /// Refuse to let an operation accepted under Core authority fall through
    /// the explicit-legacy accept path after an authority downgrade.
    ///
    /// The legacy path deliberately ignores the caller's generation and
    /// journals `expected_generation = NULL`. That is safe for a genuinely
    /// new legacy operation, but replaying a Core row through it would erase
    /// the durable marker distinguishing the two authorities: the generic
    /// legacy `create_or_get` would find the same idempotency key, then the
    /// accept would append an event and rewrite the snapshot intent before
    /// the orchestrator eventually refused to strip the Core fences.
    ///
    /// Detect both stable replay identities before any journal/event/marker
    /// write: the exact legacy idempotency key (caller operation id, or an
    /// explicit dispatch generation) and, for an auto/no-operation-id retry,
    /// the same `(volume, snapshot, caller-observed generation)` natural
    /// identity the Core path uses. A genuine legacy request carries E = 0
    /// and retains the historical path.
    async fn refuse_core_snapshot_delete_replay_on_legacy(
        &self,
        meta: &proto::RequestMeta,
        request_node_id: &NodeId,
        volume_id: &ResourceId,
        snapshot_name: &str,
        expected_generation: u64,
    ) -> Result<(), ControlPlaneServiceError> {
        let replay_key = if !meta.operation_id.trim().is_empty() {
            Some(format!("request:{}", meta.operation_id.trim()))
        } else if meta.desired_state_version == DESIRED_GENERATION_AUTO {
            None
        } else {
            let dispatch_generation = Self::desired_generation_from_meta(meta)?;
            Some(format!(
                "DeleteVolumeSnapshot:{}:{}:{}:snapshot_name={}",
                request_node_id, volume_id, dispatch_generation, snapshot_name
            ))
        };

        let mut core_record = None;
        if let Some(key) = replay_key {
            if let Some(record) = self
                .operation_repo
                .find_snapshot_delete_replay_by_key(&key)
                .await?
            {
                if record.operation_type == "DeleteVolumeSnapshot"
                    && record.resource_id.as_ref() == Some(volume_id)
                    && record.expected_generation.is_some()
                {
                    core_record = Some(record);
                }
            }
        }

        // Auto requests without a caller operation id derive their key from
        // a generation that cannot be known before allocation. Their stable
        // cross-authority identity is the caller-observed E, exactly as in
        // the Core replay lookup. Any match with a durable E is a Core row;
        // multiple matches are ambiguous and therefore also fail closed.
        if core_record.is_none() && expected_generation > 0 {
            let matches = self
                .operation_repo
                .find_snapshot_delete_replays_by_observation(
                    volume_id,
                    snapshot_name,
                    Generation::new(expected_generation),
                )
                .await?;
            core_record = matches
                .into_iter()
                .find(|record| record.expected_generation.is_some());
        }

        if let Some(record) = core_record {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} was accepted as Core-managed for volume {volume_id} snapshot \
                 '{snapshot_name}' with expected_generation {}, but the volume node is now \
                 'legacy'; refusing to replay or downgrade that operation",
                record.operation_id, expected_generation
            )));
        }
        Ok(())
    }

    /// Resolve an already-journaled Core snapshot delete before mutable accept
    /// probes run.
    ///
    /// There are two replay identities:
    ///
    /// * a caller-supplied `meta.operation_id` (or an explicit dispatch
    ///   generation without one) reconstructs the exact idempotency key;
    /// * auto-generation BFF requests carry neither, so their natural identity
    ///   is `(volume, snapshot_name, expected_generation)`. The observation
    ///   generation is monotonic: after the first accept the volume advances
    ///   to G, so a genuinely new delete of the same name presents a new E and
    ///   cannot collide with the old operation.
    ///
    /// A fixed-key lookup may find a row belonging to another RPC or to the
    /// explicit legacy path; validation turns that into a conflict rather than
    /// replaying or redirecting it. Multiple natural matches are ambiguous and
    /// fail closed.
    async fn lookup_core_snapshot_delete_replay(
        &self,
        meta: &proto::RequestMeta,
        volume_node_id: &NodeId,
        volume_id: &ResourceId,
        snapshot_name: &str,
        expected_generation: u64,
    ) -> Result<Option<CoreSnapshotDeleteReplay>, ControlPlaneServiceError> {
        // Preserve the established Core refusal ordering: zero is rejected by
        // `prepare_core_snapshot_delete` before any snapshot probe.
        if expected_generation == 0 {
            return Ok(None);
        }

        let record = if !meta.operation_id.trim().is_empty() {
            let key = format!("request:{}", meta.operation_id.trim());
            self.operation_repo
                .find_snapshot_delete_replay_by_key(&key)
                .await?
        } else if meta.desired_state_version == DESIRED_GENERATION_AUTO {
            let mut matches = self
                .operation_repo
                .find_snapshot_delete_replays_by_observation(
                    volume_id,
                    snapshot_name,
                    Generation::new(expected_generation),
                )
                .await?;
            if matches.len() > 1 {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "multiple DeleteVolumeSnapshot operations for volume {volume_id} and \
                     snapshot '{snapshot_name}' were journaled with \
                     expected_generation {expected_generation}; refusing an ambiguous replay"
                )));
            }
            matches.pop()
        } else {
            let dispatch_generation = Self::desired_generation_from_meta(meta)?;
            let key = format!(
                "DeleteVolumeSnapshot:{}:{}:{}:snapshot_name={}",
                volume_node_id, volume_id, dispatch_generation, snapshot_name
            );
            self.operation_repo
                .find_snapshot_delete_replay_by_key(&key)
                .await?
        };

        record
            .map(|record| {
                self.validate_core_snapshot_delete_replay(
                    record,
                    meta,
                    volume_id,
                    snapshot_name,
                    expected_generation,
                )
            })
            .transpose()
    }

    /// Validate that the looked-up row is the same destructive request. The
    /// `request:<id>` key is type-agnostic, and a Core row may share a volume
    /// with an explicit-legacy row, so type/resource/name/E must all match. An
    /// explicitly supplied dispatch generation must also equal the journaled
    /// G; it is never taken from the retried request.
    fn validate_core_snapshot_delete_replay(
        &self,
        record: SnapshotDeleteReplayRecord,
        meta: &proto::RequestMeta,
        volume_id: &ResourceId,
        snapshot_name: &str,
        expected_generation: u64,
    ) -> Result<CoreSnapshotDeleteReplay, ControlPlaneServiceError> {
        if record.operation_type != "DeleteVolumeSnapshot"
            || record.resource_id.as_ref() != Some(volume_id)
        {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} already exists for {} on resource {}, not this \
                 DeleteVolumeSnapshot on volume {}",
                record.operation_id,
                record.operation_type,
                record
                    .resource_id
                    .as_ref()
                    .map(ResourceId::as_str)
                    .unwrap_or("<none>"),
                volume_id
            )));
        }
        let recorded_name = snapshot_name_from_correlation(record.correlation_id.as_deref());
        if recorded_name != Some(snapshot_name) {
            return Err(Self::snapshot_replay_name_conflict(
                &record.operation_id,
                "DeleteVolumeSnapshot",
                volume_id,
                recorded_name.unwrap_or("<missing>"),
                snapshot_name,
            ));
        }
        let recorded_expected = record.expected_generation.ok_or_else(|| {
            ControlPlaneServiceError::Conflict(format!(
                "operation {} has no Core expected_generation; it cannot be replayed as a \
                 Core-managed snapshot delete",
                record.operation_id
            ))
        })?;
        if recorded_expected.get() == 0 || recorded_expected.get() != expected_generation {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} was journaled with expected_generation {}, not {}; a replay \
                 must repeat the original observed generation",
                record.operation_id, recorded_expected, expected_generation
            )));
        }
        let recorded_desired = record
            .desired_generation
            .filter(|generation| generation.get() > 0)
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "Core snapshot-delete operation {} has no positive durable \
                     desired_generation; replay authority cannot be proven",
                    record.operation_id
                ))
            })?;
        if meta.desired_state_version != DESIRED_GENERATION_AUTO {
            let requested_desired = Self::desired_generation_from_meta(meta)?;
            if requested_desired != recorded_desired {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "operation {} was journaled with desired_generation {}, not {}; a replay \
                     must repeat the original dispatch generation",
                    record.operation_id, recorded_desired, requested_desired
                )));
            }
        }
        let dispatch_node = record
            .dispatch_node_id
            .as_deref()
            .filter(|node| !node.trim().is_empty())
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "Core snapshot-delete operation {} has no durable dispatch node; replay \
                     authority cannot be proven",
                    record.operation_id
                ))
            })
            .and_then(|node| {
                NodeId::new(node).map_err(|_| {
                    ControlPlaneServiceError::FailedPrecondition(format!(
                        "Core snapshot-delete operation {} has an invalid durable dispatch \
                         node id '{node}'",
                        record.operation_id
                    ))
                })
            })?;

        Ok(CoreSnapshotDeleteReplay {
            operation_id: record.operation_id,
            idempotency_key: record.idempotency_key,
            status: record.status,
            dispatch_node_id: dispatch_node,
            expected_generation: recorded_expected,
            desired_generation: recorded_desired,
            error_code: record.error_code,
        })
    }

    /// Validate all Core-only accept-time fences and capture the durable
    /// provenance the agent must independently re-validate. No operation,
    /// event, audit, or desired-state row is written here.
    async fn prepare_core_snapshot_delete(
        &self,
        volume_id: &ResourceId,
        snapshot_name: &str,
        expected_generation: u64,
        summary: &chv_controlplane_store::VolumeSummaryRow,
        node_id: &NodeId,
        probe_operation_id: &str,
    ) -> Result<CoreSnapshotDeletePlan, ControlPlaneServiceError> {
        if expected_generation == 0 {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "Core-managed snapshot deletion requires a positive expected_generation".into(),
            ));
        }
        if summary.volume_kind.as_deref() != Some("data") {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "Core-managed snapshot deletion requires a standalone volume_kind 'data' \
                 (volume {volume_id} has {:?}); VM snapshots are not deletable through this path",
                summary.volume_kind.as_deref().unwrap_or("unknown")
            )));
        }
        let backend_class = match summary.storage_class.as_deref() {
            None | Some("") | Some("local") | Some("local-file") | Some("localdisk") => {
                chv_hypervisor_api::resources::DEFAULT_BACKEND_CLASS.to_string()
            }
            Some(other) => {
                return Err(ControlPlaneServiceError::InvalidArgument(format!(
                    "Core-managed snapshot deletion supports only local carrier volumes; \
                     volume {volume_id} has backend class '{other}'"
                )));
            }
        };
        if summary
            .export_ref
            .as_deref()
            .is_some_and(|value| !value.is_empty())
        {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "Core-managed local snapshot deletion refuses volume {volume_id} because it \
                 carries durable export provenance '{}'",
                summary.export_ref.as_deref().unwrap_or_default()
            )));
        }
        let owner_id = summary
            .owner_id
            .as_deref()
            .filter(|owner| chv_common::is_safe_id(owner))
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "volume {volume_id} has no safe durable owner provenance"
                ))
            })?
            .to_string();

        // Any durable attachment row is authoritative, even when the VM is
        // stopped: only the absence of an attachment is a detached volume.
        let attached: Option<Option<String>> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = ?",
        )
        .bind(volume_id.as_str())
        .fetch_optional(self.desired_state_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read attachment state for volume {volume_id}: {e}"
            ))
        })?;
        match attached {
            None => {
                return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                    "volume {volume_id} has no volume_desired_state row; detachment cannot be proven"
                )));
            }
            Some(Some(vm_id)) => {
                return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                    "volume {volume_id} is still attached to VM {vm_id}; snapshot deletion requires a detached volume"
                )));
            }
            Some(None) => {}
        }

        // Reuse destroy's exact lease semantics: an expired `held` row may
        // proceed; held/handoff/fenced/suspect rows are retryable refusals.
        let volume_id_for_lease = ResourceId::new(volume_id.as_str()).map_err(|e| {
            ControlPlaneServiceError::Internal(format!("invalid volume id {volume_id}: {e}"))
        })?;
        let lease = VolumeLeaseRepository::new(self.desired_state_repo.pool().clone())
            .get(&volume_id_for_lease)
            .await
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "failed to read durable lease for volume {volume_id}: {e}"
                ))
            })?;
        if let Some(lease) = lease {
            match destroy_lease_gate(
                volume_id.as_str(),
                Some(DestroyLeaseRow::from(&lease)),
                chv_common::now_unix_ms(),
            ) {
                Ok(DestroyLeaseClearance::Expired) => {}
                Ok(_) => {}
                Err(refusal) => {
                    return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                        "volume {volume_id} has a live storage lease: {}",
                        refusal.message
                    )));
                }
            }
        }

        // Refuse a stale observation before the probe and before journaling.
        // The store repeats this check inside BEGIN IMMEDIATE with the insert.
        let current_generation: Option<i64> = sqlx::query_scalar(
            "SELECT desired_generation FROM volume_desired_state WHERE volume_id = ?",
        )
        .bind(volume_id.as_str())
        .fetch_optional(self.desired_state_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read desired generation for volume {volume_id}: {e}"
            ))
        })?;
        if current_generation != i64::try_from(expected_generation).ok() {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "expected_generation {expected_generation} does not match volume {volume_id} \
                 current generation {current_generation:?}"
            )));
        }

        if !self
            .probe_snapshot_exists(
                node_id.as_str(),
                volume_id.as_str(),
                snapshot_name,
                probe_operation_id,
                "snapshot deletion",
            )
            .await?
        {
            return Err(ControlPlaneServiceError::NotFound(format!(
                "snapshot {snapshot_name} does not exist on volume {volume_id}"
            )));
        }

        Ok(CoreSnapshotDeletePlan {
            node_id: node_id.clone(),
            expected_generation: Generation::new(expected_generation),
            backend_class,
            // Local deletion's durable spec is the empty JSON object. The
            // explicit local class and absence of NFS identity are carried in
            // their own fields; the agent parses this as a valid empty spec.
            volume_spec_json: b"{}".to_vec(),
            owner_id,
            volume_kind: "data".to_string(),
        })
    }

    /// Resolve the volume's durable node and authority for snapshot restore.
    ///
    /// The request node is advisory: dispatch is driven by `volumes.node_id`,
    /// so the same durable row decides whether this is the historical
    /// direct-stord path or a Core journal operation. Missing/NULL/
    /// `core-native`/unknown authority is refused (fail closed).
    async fn resolve_restore_volume_authority(
        &self,
        volume_id: &ResourceId,
    ) -> Result<
        (
            RestoreVolumeAuthority,
            chv_controlplane_store::VolumeSummaryRow,
            NodeId,
        ),
        ControlPlaneServiceError,
    > {
        let summary = self
            .desired_state_repo
            .get_volume_summary(volume_id)
            .await?
            .ok_or_else(|| {
                ControlPlaneServiceError::InvalidArgument(format!(
                    "volume restore requires a durable volume record for {volume_id}"
                ))
            })?;
        let node_id = summary
            .node_id
            .as_deref()
            .filter(|node| !node.trim().is_empty())
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "volume {volume_id} has no owning node; restore authority cannot be proven"
                ))
            })
            .and_then(|node| {
                NodeId::new(node).map_err(|_| {
                    ControlPlaneServiceError::FailedPrecondition(format!(
                        "volume {volume_id} has an invalid owning node id '{node}'"
                    ))
                })
            })?;
        let mode = self.node_repo.get_authority_mode(&node_id).await?;
        let authority = match mode.as_deref() {
            Some(AUTHORITY_MODE_LEGACY) => RestoreVolumeAuthority::Legacy,
            Some(AUTHORITY_MODE_CORE_MANAGED) => RestoreVolumeAuthority::CoreManaged,
            other => {
                return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                    "volume restore on node {node_id} requires an explicit 'legacy' or 'core-managed' authority, found {}",
                    other.unwrap_or("<missing>")
                )));
            }
        };
        Ok((authority, summary, node_id))
    }

    async fn refuse_core_restore_replay_on_legacy(
        &self,
        meta: &proto::RequestMeta,
        request_node_id: &NodeId,
        volume_id: &ResourceId,
        snapshot_name: &str,
        expected_generation: u64,
    ) -> Result<(), ControlPlaneServiceError> {
        // Residual caveat: this downgrade refusal can identify a Core row only
        // when the replay carries an explicit operation id or a positive
        // caller-observed generation. An E = 0 request with
        // desired_state_version = "auto" has no Core identity to look up and
        // retains the historical legacy path.
        let replay_key = if !meta.operation_id.trim().is_empty() {
            Some(format!("request:{}", meta.operation_id.trim()))
        } else if meta.desired_state_version == DESIRED_GENERATION_AUTO {
            None
        } else {
            let dispatch_generation = Self::desired_generation_from_meta(meta)?;
            Some(format!(
                "RestoreVolume:{}:{}:{}:snapshot_name={}",
                request_node_id, volume_id, dispatch_generation, snapshot_name
            ))
        };
        let mut core_record = None;
        if let Some(key) = replay_key {
            if let Some(record) = self
                .operation_repo
                .find_restore_volume_replay_by_key(&key)
                .await?
            {
                if record.operation_type == "RestoreVolume"
                    && record.resource_id.as_ref() == Some(volume_id)
                    && record.expected_generation.is_some()
                {
                    core_record = Some(record);
                }
            }
        }
        if core_record.is_none() && expected_generation > 0 {
            let matches = self
                .operation_repo
                .find_restore_volume_replays_by_observation(
                    volume_id,
                    snapshot_name,
                    Generation::new(expected_generation),
                )
                .await?;
            core_record = matches
                .into_iter()
                .find(|record| record.expected_generation.is_some());
        }
        if let Some(record) = core_record {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} was accepted as Core-managed for volume {volume_id} snapshot '{snapshot_name}' with expected_generation {}, but the volume node is now 'legacy'; refusing to replay or downgrade that operation",
                record.operation_id, expected_generation
            )));
        }
        Ok(())
    }

    async fn lookup_core_restore_replay(
        &self,
        meta: &proto::RequestMeta,
        volume_node_id: &NodeId,
        volume_id: &ResourceId,
        snapshot_name: &str,
        expected_generation: u64,
    ) -> Result<Option<CoreRestoreVolumeReplay>, ControlPlaneServiceError> {
        if expected_generation == 0 {
            return Ok(None);
        }
        let record = if !meta.operation_id.trim().is_empty() {
            let key = format!("request:{}", meta.operation_id.trim());
            self.operation_repo
                .find_restore_volume_replay_by_key(&key)
                .await?
        } else if meta.desired_state_version == DESIRED_GENERATION_AUTO {
            let mut matches = self
                .operation_repo
                .find_restore_volume_replays_by_observation(
                    volume_id,
                    snapshot_name,
                    Generation::new(expected_generation),
                )
                .await?;
            if matches.len() > 1 {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "multiple RestoreVolume operations for volume {volume_id} and snapshot '{snapshot_name}' were journaled with expected_generation {expected_generation}; refusing an ambiguous replay"
                )));
            }
            matches.pop()
        } else {
            let dispatch_generation = Self::desired_generation_from_meta(meta)?;
            let key = format!(
                "RestoreVolume:{}:{}:{}:snapshot_name={}",
                volume_node_id, volume_id, dispatch_generation, snapshot_name
            );
            self.operation_repo
                .find_restore_volume_replay_by_key(&key)
                .await?
        };
        record
            .map(|record| {
                self.validate_core_restore_replay(
                    record,
                    meta,
                    volume_id,
                    snapshot_name,
                    expected_generation,
                )
            })
            .transpose()
    }

    fn validate_core_restore_replay(
        &self,
        record: RestoreVolumeReplayRecord,
        meta: &proto::RequestMeta,
        volume_id: &ResourceId,
        snapshot_name: &str,
        expected_generation: u64,
    ) -> Result<CoreRestoreVolumeReplay, ControlPlaneServiceError> {
        if record.operation_type != "RestoreVolume"
            || record.resource_id.as_ref() != Some(volume_id)
        {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} already exists for {} on resource {}, not this RestoreVolume on volume {}",
                record.operation_id,
                record.operation_type,
                record
                    .resource_id
                    .as_ref()
                    .map(ResourceId::as_str)
                    .unwrap_or("<none>"),
                volume_id
            )));
        }
        let recorded_name = snapshot_name_from_correlation(record.correlation_id.as_deref());
        if recorded_name != Some(snapshot_name) {
            return Err(Self::snapshot_replay_name_conflict(
                &record.operation_id,
                "RestoreVolume",
                volume_id,
                recorded_name.unwrap_or("<missing>"),
                snapshot_name,
            ));
        }
        let recorded_expected = record.expected_generation.ok_or_else(|| {
            ControlPlaneServiceError::Conflict(format!(
                "operation {} has no Core expected_generation; it cannot be replayed as a Core-managed volume restore",
                record.operation_id
            ))
        })?;
        if recorded_expected.get() == 0 || recorded_expected.get() != expected_generation {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} was journaled with expected_generation {}, not {}; a replay must repeat the original observed generation",
                record.operation_id, recorded_expected, expected_generation
            )));
        }
        let recorded_desired = record
            .desired_generation
            .filter(|generation| generation.get() > 0)
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "Core restore operation {} has no positive durable desired_generation; replay authority cannot be proven",
                    record.operation_id
                ))
            })?;
        if meta.desired_state_version != DESIRED_GENERATION_AUTO {
            let requested_desired = Self::desired_generation_from_meta(meta)?;
            if requested_desired != recorded_desired {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "operation {} was journaled with desired_generation {}, not {}; a replay must repeat the original dispatch generation",
                    record.operation_id, recorded_desired, requested_desired
                )));
            }
        }
        let dispatch_node = record
            .dispatch_node_id
            .as_deref()
            .filter(|node| !node.trim().is_empty())
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "Core restore operation {} has no durable dispatch node; replay authority cannot be proven",
                    record.operation_id
                ))
            })
            .and_then(|node| {
                NodeId::new(node).map_err(|_| {
                    ControlPlaneServiceError::FailedPrecondition(format!(
                        "Core restore operation {} has an invalid durable dispatch node id '{node}'",
                        record.operation_id
                    ))
                })
            })?;

        Ok(CoreRestoreVolumeReplay {
            operation_id: record.operation_id,
            idempotency_key: record.idempotency_key,
            status: record.status,
            dispatch_node_id: dispatch_node,
            expected_generation: recorded_expected,
            desired_generation: recorded_desired,
            error_code: record.error_code,
        })
    }

    /// Validate all Core-only restore accept fences and capture durable
    /// provenance. No operation, event, audit, or desired-state row is written
    /// here.
    #[allow(clippy::too_many_arguments)]
    async fn prepare_core_restore_volume(
        &self,
        volume_id: &ResourceId,
        snapshot_name: &str,
        request: &proto::RestoreVolumeRequest,
        summary: &chv_controlplane_store::VolumeSummaryRow,
        node_id: &NodeId,
        probe_operation_id: &str,
    ) -> Result<CoreRestoreVolumePlan, ControlPlaneServiceError> {
        use chv_hypervisor_api::resources::{
            normalize_declared_image_type, normalize_storage_class,
        };
        if request.expected_generation == 0 {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "Core-managed volume restore requires a positive expected_generation".into(),
            ));
        }
        if snapshot_name.len() > 255
            || !chv_common::is_safe_id(snapshot_name)
            || snapshot_name == "."
            || snapshot_name == ".."
        {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "Core-managed volume restore requires a canonical safe snapshot_name, got \
                 '{snapshot_name}'"
            )));
        }
        if !chv_common::is_safe_id(volume_id.as_str()) {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "Core-managed volume restore requires a safe volume id, got '{}'",
                volume_id
            )));
        }
        if summary.volume_kind.as_deref() != Some("data") {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "Core-managed volume restore requires a standalone volume_kind 'data' (volume {volume_id} has {:?}); attached/boot volumes remain legacy-only",
                summary.volume_kind.as_deref().unwrap_or("unknown")
            )));
        }
        let backend_class =
            normalize_storage_class(summary.storage_class.as_deref().unwrap_or("local"));
        if backend_class != "local" {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "Core-managed volume restore only qualifies backend class 'local', got '{backend_class}' for volume {volume_id}"
            )));
        }
        if summary
            .export_ref
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
        {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "Core-managed local volume restore refuses volume {volume_id} because it carries durable export provenance '{}'",
                summary.export_ref.as_deref().unwrap_or_default()
            )));
        }
        let image_type =
            normalize_declared_image_type(summary.image_type.trim()).map_err(|reason| {
                ControlPlaneServiceError::InvalidArgument(format!(
                    "volume {volume_id} has invalid durable image_type: {reason}"
                ))
            })?;
        if image_type != "raw" {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "Core-managed local volume restore only qualifies image_type 'raw', got '{image_type}' for volume {volume_id}"
            )));
        }
        let owner_id = summary
            .owner_id
            .as_deref()
            .filter(|owner| chv_common::is_safe_id(owner))
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "volume {volume_id} has no safe durable owner provenance"
                ))
            })?
            .to_string();

        // Caller-supplied provenance is transport only and may be empty, but a
        // non-empty value must not contradict the durable row.
        if !request.backend_class.trim().is_empty()
            && normalize_storage_class(&request.backend_class) != backend_class
        {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "restore request backend_class '{}' does not match durable class '{backend_class}' for volume {volume_id}",
                request.backend_class
            )));
        }
        if !request.owner_id.is_empty() && request.owner_id != owner_id {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "restore request owner_id does not match durable owner provenance for volume {volume_id}"
            )));
        }
        if !request.volume_kind.is_empty() && request.volume_kind != "data" {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "restore request volume_kind '{}' does not match durable 'data' for volume {volume_id}",
                request.volume_kind
            )));
        }
        if !request.volume_spec_json.is_empty() {
            let spec: serde_json::Value = serde_json::from_slice(&request.volume_spec_json)
                .map_err(|error| {
                    ControlPlaneServiceError::InvalidArgument(format!(
                        "restore request volume_spec_json is not valid JSON: {error}"
                    ))
                })?;
            let object = spec.as_object().ok_or_else(|| {
                ControlPlaneServiceError::InvalidArgument(
                    "restore request volume_spec_json must be a JSON object".into(),
                )
            })?;
            for key in object.keys() {
                if key == "nfs"
                    || key.contains("nfs")
                    || matches!(key.as_str(), "mount_path" | "fsid" | "export_ref")
                {
                    return Err(ControlPlaneServiceError::InvalidArgument(format!(
                        "Core-managed local restore refuses NFS/export spec field '{key}' for volume {volume_id}"
                    )));
                }
                if !matches!(key.as_str(), "image_type" | "migratable") {
                    return Err(ControlPlaneServiceError::InvalidArgument(format!(
                        "Core-managed restore does not accept spec field '{key}' for volume {volume_id}"
                    )));
                }
            }
            if let Some(value) = object.get("image_type") {
                if !value.is_null() {
                    let declared = value.as_str().ok_or_else(|| {
                        ControlPlaneServiceError::InvalidArgument(
                            "restore spec image_type must be a string".into(),
                        )
                    })?;
                    let normalized =
                        normalize_declared_image_type(declared.trim()).map_err(|reason| {
                            ControlPlaneServiceError::InvalidArgument(format!(
                                "restore spec image_type {reason}"
                            ))
                        })?;
                    if normalized != image_type {
                        return Err(ControlPlaneServiceError::InvalidArgument(format!(
                            "restore spec image_type '{normalized}' does not match durable image_type '{image_type}' for volume {volume_id}"
                        )));
                    }
                }
            }
            if let Some(value) = object.get("migratable") {
                if !value.is_null() {
                    let declared = value.as_bool().ok_or_else(|| {
                        ControlPlaneServiceError::InvalidArgument(
                            "restore spec migratable must be a boolean".into(),
                        )
                    })?;
                    if declared != summary.migratable {
                        return Err(ControlPlaneServiceError::InvalidArgument(format!(
                            "restore spec migratable {declared} does not match durable {} for volume {volume_id}",
                            summary.migratable
                        )));
                    }
                }
            }
        }

        type RestoreStateRow = (i64, Option<String>, Option<String>, Option<String>);
        let vds: Option<RestoreStateRow> = sqlx::query_as(
            "SELECT desired_generation, attached_vm_id, snapshot_op, snapshot_operation_id FROM volume_desired_state WHERE volume_id = ?",
        )
        .bind(volume_id.as_str())
        .fetch_optional(self.desired_state_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read restore state for volume {volume_id}: {e}"
            ))
        })?;
        let (current_generation, attached_vm_id, snapshot_op, snapshot_operation_id) =
            vds.ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "volume {volume_id} has no volume_desired_state row; restore generation and detachment cannot be proven"
                ))
            })?;
        let expected_i64 = i64::try_from(request.expected_generation).map_err(|_| {
            ControlPlaneServiceError::InvalidArgument(format!(
                "expected_generation {} exceeds the maximum persistable value {}",
                request.expected_generation,
                i64::MAX
            ))
        })?;
        if current_generation <= 0 || current_generation != expected_i64 {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "expected_generation {} does not match volume {volume_id} current generation {current_generation}",
                request.expected_generation
            )));
        }
        if let Some(vm_id) = attached_vm_id {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "Core-managed volume restore requires a detached volume; {volume_id} is attached to VM {vm_id}"
            )));
        }
        if snapshot_op.is_some() || snapshot_operation_id.is_some() {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "volume {volume_id} already has an in-flight snapshot-family operation marker; refusing a second restore owner"
            )));
        }

        let volume_id_for_lease = ResourceId::new(volume_id.as_str()).map_err(|e| {
            ControlPlaneServiceError::Internal(format!("invalid volume id {volume_id}: {e}"))
        })?;
        let lease = VolumeLeaseRepository::new(self.desired_state_repo.pool().clone())
            .get(&volume_id_for_lease)
            .await
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "failed to read durable lease for volume {volume_id}: {e}"
                ))
            })?;
        if let Some(lease) = lease {
            match destroy_lease_gate(
                volume_id.as_str(),
                Some(DestroyLeaseRow::from(&lease)),
                chv_common::now_unix_ms(),
            ) {
                Ok(DestroyLeaseClearance::Expired) => {}
                Ok(_) => {}
                Err(refusal) => {
                    return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                        "volume {volume_id} has a live storage lease: {}",
                        refusal.message
                    )));
                }
            }
        }

        if !self
            .probe_snapshot_exists(
                node_id.as_str(),
                volume_id.as_str(),
                snapshot_name,
                probe_operation_id,
                "volume restore",
            )
            .await?
        {
            return Err(ControlPlaneServiceError::NotFound(format!(
                "snapshot {snapshot_name} does not exist on volume {volume_id}"
            )));
        }

        let volume_spec_json = serde_json::to_vec(&serde_json::json!({
            "image_type": image_type,
            "migratable": summary.migratable,
        }))
        .map_err(|error| {
            ControlPlaneServiceError::Internal(format!(
                "failed to serialize restore provenance for volume {volume_id}: {error}"
            ))
        })?;

        Ok(CoreRestoreVolumePlan {
            node_id: node_id.clone(),
            expected_generation: Generation::new(request.expected_generation),
            backend_class: backend_class.to_string(),
            volume_spec_json,
            owner_id,
            volume_kind: "data".to_string(),
        })
    }

    /// Row 4: resolve the VM's durable node and authority for snapshot
    /// restore. The request node is advisory: the durable VM placement
    /// (`COALESCE(vm_desired_state.target_node_id, vms.node_id)`) decides
    /// authority and the Core dispatch target. Missing/NULL/`core-native`/
    /// unknown authority is refused (fail closed).
    async fn resolve_restore_snapshot_authority(
        &self,
        vm_id: &ResourceId,
    ) -> Result<(RestoreSnapshotAuthority, NodeId), ControlPlaneServiceError> {
        let vm_node: Option<Option<String>> = sqlx::query_scalar(
            r#"
            SELECT COALESCE(vds.target_node_id, v.node_id)
            FROM live_vms v
            LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
            WHERE v.vm_id = ?
            "#,
        )
        .bind(vm_id.as_str())
        .fetch_optional(self.desired_state_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to resolve placement for vm {vm_id}: {e}"
            ))
        })?;
        let Some(vm_node) = vm_node else {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "vm snapshot restore requires a durable vm record for {vm_id}"
            )));
        };
        let node_id = vm_node
            .as_deref()
            .filter(|node| !node.trim().is_empty())
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "vm {vm_id} has no owning node; snapshot restore authority cannot be proven"
                ))
            })
            .and_then(|node| {
                NodeId::new(node).map_err(|_| {
                    ControlPlaneServiceError::FailedPrecondition(format!(
                        "vm {vm_id} has an invalid owning node id '{node}'"
                    ))
                })
            })?;
        let mode = self.node_repo.get_authority_mode(&node_id).await?;
        let authority = match mode.as_deref() {
            Some(AUTHORITY_MODE_LEGACY) => RestoreSnapshotAuthority::Legacy,
            Some(AUTHORITY_MODE_CORE_MANAGED) => RestoreSnapshotAuthority::CoreManaged,
            other => {
                return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                    "vm snapshot restore on node {node_id} requires an explicit 'legacy' or \
                     'core-managed' authority, found {}",
                    other.unwrap_or("<missing>")
                )));
            }
        };
        Ok((authority, node_id))
    }

    /// B1 (#1201): resolve the VM's durable node and authority for explicit
    /// network attachment operations. Mirrors `resolve_restore_snapshot_authority`:
    /// the durable VM placement decides authority and dispatch target.
    /// Missing VM row is `InvalidArgument`; missing/invalid node and
    /// missing/NULL/unknown authority are `FailedPrecondition`.
    async fn resolve_network_attachment_authority(
        &self,
        vm_id: &ResourceId,
    ) -> Result<(NetworkAttachmentAuthority, NodeId), ControlPlaneServiceError> {
        let vm_node: Option<Option<String>> = sqlx::query_scalar(
            r#"
            SELECT COALESCE(vds.target_node_id, v.node_id)
            FROM live_vms v
            LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
            WHERE v.vm_id = ?
            "#,
        )
        .bind(vm_id.as_str())
        .fetch_optional(self.desired_state_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to resolve placement for vm {vm_id}: {e}"
            ))
        })?;
        let Some(vm_node) = vm_node else {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "vm network attachment requires a durable vm record for {vm_id}"
            )));
        };
        let node_id = vm_node
            .as_deref()
            .filter(|node| !node.trim().is_empty())
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "vm {vm_id} has no owning node; network attachment authority cannot be proven"
                ))
            })
            .and_then(|node| {
                NodeId::new(node).map_err(|_| {
                    ControlPlaneServiceError::FailedPrecondition(format!(
                        "vm {vm_id} has an invalid owning node id '{node}'"
                    ))
                })
            })?;
        let mode = self.node_repo.get_authority_mode(&node_id).await?;
        let authority = match mode.as_deref() {
            Some(AUTHORITY_MODE_LEGACY) => NetworkAttachmentAuthority::Legacy,
            Some(AUTHORITY_MODE_CORE_MANAGED) => NetworkAttachmentAuthority::CoreManaged,
            other => {
                return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                    "vm network attachment on node {node_id} requires an explicit 'legacy' or \
                     'core-managed' authority, found {}",
                    other.unwrap_or("<missing>")
                )));
            }
        };
        Ok((authority, node_id))
    }

    /// ADR-053 O2c: resolve strict durable authority for an explicit online
    /// NIC attach. Missing/NULL/legacy/unknown/core-native authority and a
    /// missing owning-node `online-nic-attach` capability report all fail
    /// closed before journaling with no stopped or legacy fallback.
    async fn resolve_online_network_attachment_authority(
        &self,
        vm_id: &ResourceId,
    ) -> Result<NodeId, ControlPlaneServiceError> {
        let vm_node: Option<Option<String>> = sqlx::query_scalar(
            r#"
            SELECT COALESCE(vds.target_node_id, v.node_id)
            FROM live_vms v
            LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
            WHERE v.vm_id = ?
            "#,
        )
        .bind(vm_id.as_str())
        .fetch_optional(self.desired_state_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to resolve placement for vm {vm_id}: {e}"
            ))
        })?;
        let Some(vm_node) = vm_node else {
            return Err(ControlPlaneServiceError::NotFound(format!(
                "vm {vm_id} not found; online NIC attach authority cannot be proven"
            )));
        };
        let node_id = vm_node
            .as_deref()
            .filter(|node| !node.trim().is_empty())
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "vm {vm_id} has no owning node; online NIC attach authority cannot be proven"
                ))
            })
            .and_then(|node| {
                NodeId::new(node).map_err(|_| {
                    ControlPlaneServiceError::FailedPrecondition(format!(
                        "vm {vm_id} has an invalid owning node id '{node}'"
                    ))
                })
            })?;
        let mode = self.node_repo.get_authority_mode(&node_id).await?;
        if mode.as_deref() != Some(AUTHORITY_MODE_CORE_MANAGED) {
            return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                "online NIC attach on node {node_id} requires explicit 'core-managed' authority \
                 with no legacy fallback; found {}",
                match mode.as_deref() {
                    Some(value) => format!("'{value}'"),
                    None => "missing/NULL".to_string(),
                }
            )));
        }
        let advertised = self
            .node_repo
            .has_feature_capability(&node_id, ONLINE_NIC_ATTACH_CAPABILITY)
            .await?;
        if !advertised {
            return Err(ControlPlaneServiceError::ClusterApi {
                status: 501,
                code: "FEATURE_UNAVAILABLE".to_string(),
                message: format!(
                    "online-nic-attach capability is not durably advertised by owning node \
                     {node_id}; refusing online NIC attach before journaling"
                ),
            });
        }
        Ok(node_id)
    }

    /// ADR-053 O2c: validate explicit online attachment identity, MAC and
    /// IPv4 addressing before any durable mutation. The attachment id must be
    /// explicit and must not be derived from VM/network identity.
    fn validate_online_network_attachment_explicit(
        vm_id: &ResourceId,
        attachment: &NetworkAttachmentRef,
    ) -> Result<(), ControlPlaneServiceError> {
        let legacy_id = format!("{}-{}", vm_id.as_str(), attachment.network_ref);
        if attachment.attachment_id == attachment.network_ref
            || attachment.attachment_id == legacy_id
            || attachment.attachment_id == vm_id.as_str()
        {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "online NIC attach requires an explicit attachment_id not derived from \
                 vm/network identity"
                    .into(),
            ));
        }
        if attachment.mac_address.is_none() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "online NIC attach requires an explicit canonical MAC address".into(),
            ));
        }
        let Some(addressing) = attachment.addressing.as_ref() else {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "online NIC attach requires explicit IPv4 addressing".into(),
            ));
        };
        if addressing.cidr.trim().is_empty() || addressing.gateway.trim().is_empty() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "online NIC attach requires complete explicit IPv4 addressing \
                 (ip_address, cidr, gateway)"
                    .into(),
            ));
        }
        Ok(())
    }

    /// ADR-053 O2c: overlay the durable live network's L2/firewall identity
    /// and require the resulting network attachment to be access-mode.
    async fn overlay_online_network_attachment(
        &self,
        vm_id: &ResourceId,
        mut attachment: NetworkAttachmentRef,
    ) -> Result<NetworkAttachmentRef, ControlPlaneServiceError> {
        Self::validate_online_network_attachment_explicit(vm_id, &attachment)?;
        let fields = load_live_network_attachment_fields(
            self.desired_state_repo.pool(),
            &attachment.network_ref,
        )
        .await?;
        apply_durable_network_attachment_fields(&mut attachment, &fields)?;
        if !network_attachment_is_access_mode(&attachment) {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "online NIC attach only qualifies access-mode network attachments".into(),
            ));
        }
        Ok(attachment)
    }

    /// ADR-053 O2c: canonical online-NIC-attach idempotency discriminator.
    /// Offline stopped network operations keep their historical discriminator
    /// bytes untouched; online intent binds online classification, authority,
    /// owning node, VM binding, and exact attachment identity.
    fn online_network_attach_discriminator(
        vm_id: &ResourceId,
        node_id: &NodeId,
        attachment: &NetworkAttachmentRef,
    ) -> String {
        format!(
            "attachment_id={}:network={};online=true;online-authority={}:online-node={node_id};vm={vm_id}",
            attachment.attachment_id, attachment.network_ref, AUTHORITY_MODE_CORE_MANAGED
        )
    }

    /// ADR-053 O2c: durable online NIC attach admission fences before any
    /// journal or desired-state write: unique attachment id, no duplicate
    /// MAC/IP addressing, no active VM operation, and strictly desired+
    /// observed Running VM state.
    async fn validate_online_network_attach_qualification(
        &self,
        vm_id: &ResourceId,
        attachment: &NetworkAttachmentRef,
    ) -> Result<(), ControlPlaneServiceError> {
        let owner: Option<String> =
            sqlx::query_scalar("SELECT vm_id FROM vm_nic_desired_state WHERE nic_id = ?")
                .bind(&attachment.attachment_id)
                .fetch_optional(self.desired_state_repo.pool())
                .await
                .map_err(|e| {
                    ControlPlaneServiceError::Internal(format!(
                        "failed to check durable network attachment ownership for {}: {e}",
                        attachment.attachment_id
                    ))
                })?;
        if let Some(owner) = owner {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "network attachment '{}' already exists on vm {}; online NIC attach requires a \
                 new exact attachment identity or an idempotent replay",
                attachment.attachment_id, owner
            )));
        }
        let siblings = self.desired_state_repo.list_vm_nics(vm_id).await?;
        ensure_network_attachment_addressing_unique(attachment, &siblings)?;
        let active_op: Option<(String, String)> = sqlx::query_as(
            "SELECT operation_id, operation_type FROM operations \
             WHERE resource_kind = 'vm' AND resource_id = ? \
               AND status NOT IN ('Succeeded', 'Failed', 'Rejected', 'Cancelled', 'Stale', \
                                  'Conflict') \
             ORDER BY requested_at ASC, operation_id ASC LIMIT 1",
        )
        .bind(vm_id.as_str())
        .fetch_optional(self.desired_state_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read active operations for vm {vm_id}: {e}"
            ))
        })?;
        if let Some((operation_id, operation_type)) = active_op {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "vm {vm_id} already has an active {operation_type} operation {operation_id}; \
                 refusing online NIC attach conflict"
            )));
        }
        let (present, desired_power_state, observed_power_state) =
            load_resize_attached_vm_state(self.desired_state_repo.pool(), vm_id.as_str())
                .await
                .map_err(|e| {
                    ControlPlaneServiceError::Internal(format!(
                        "failed to read power state for online NIC attach vm {vm_id}: {e}"
                    ))
                })?;
        if let Err(refusal) = check_resize_online_vm_state(
            present,
            desired_power_state.as_deref(),
            observed_power_state.as_deref(),
        ) {
            return Err(match refusal {
                ResizeOnlineVmRefusal::NotFound => ControlPlaneServiceError::NotFound(format!(
                    "vm {vm_id} was not found or has been deleted; online NIC attach requires a \
                     live VM proven Running"
                )),
                ResizeOnlineVmRefusal::Unobserved => {
                    ControlPlaneServiceError::FailedPrecondition(format!(
                        "vm {vm_id} is unobserved; online NIC attach requires explicit desired \
                         and observed power state Running"
                    ))
                }
                ResizeOnlineVmRefusal::NotRunning {
                    desired_power_state,
                    observed_power_state,
                } => ControlPlaneServiceError::FailedPrecondition(format!(
                    "vm {vm_id} must be Running in both desired and observed state for online \
                     NIC attach (desired_power_state={desired_power_state:?}, \
                     observed_power_state={observed_power_state:?})"
                )),
            });
        }
        Ok(())
    }

    fn validate_online_network_replay_correlation(
        recorded: &NetworkAttachmentCorrelation,
        vm_id: &ResourceId,
        node_id: &NodeId,
        attachment: &NetworkAttachmentRef,
        expected: &chv_controlplane_store::VmNicDesiredStateRow,
    ) -> Result<(), ControlPlaneServiceError> {
        if !recorded.online
            || recorded.online_authority.as_deref() != Some(AUTHORITY_MODE_CORE_MANAGED)
            || recorded.online_node_id.as_deref() != Some(node_id.as_str())
        {
            return Err(ControlPlaneServiceError::Conflict(
                "recorded online NIC attach correlation does not bind this Core-managed owning \
                 node"
                    .into(),
            ));
        }
        if recorded.revert.vm_id != vm_id.as_str()
            || recorded.attachment_id != attachment.attachment_id
            || recorded.attachment.as_ref() != Some(attachment)
            || recorded.revert.expected.as_ref() != Some(expected)
        {
            return Err(ControlPlaneServiceError::Conflict(
                "operation already exists with a different online network attachment request"
                    .into(),
            ));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn validate_core_online_network_replay(
        &self,
        record: chv_controlplane_store::NetworkAttachmentReplayRecord,
        meta: &proto::RequestMeta,
        vm_id: &ResourceId,
        node_id: &NodeId,
        attachment: &NetworkAttachmentRef,
        expected: &chv_controlplane_store::VmNicDesiredStateRow,
    ) -> Result<CoreOnlineNetworkReplay, ControlPlaneServiceError> {
        if record.operation_type != "AttachNetwork" || record.resource_id.as_ref() != Some(vm_id) {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} already exists for {} on resource {}, not this AttachNetwork on \
                 vm {vm_id}",
                record.operation_id,
                record.operation_type,
                record
                    .resource_id
                    .as_ref()
                    .map(ResourceId::as_str)
                    .unwrap_or("<none>")
            )));
        }
        let recorded_correlation = record.correlation_id.as_deref().ok_or_else(|| {
            ControlPlaneServiceError::Conflict(format!(
                "operation {} has no recorded network attachment correlation; it cannot be \
                 replayed as an online NIC attach",
                record.operation_id
            ))
        })?;
        let recorded = decode_correlation(Some(recorded_correlation)).map_err(|error| {
            ControlPlaneServiceError::Conflict(format!(
                "operation {} has a malformed network attachment correlation payload: {error}",
                record.operation_id
            ))
        })?;
        Self::validate_online_network_replay_correlation(
            &recorded, vm_id, node_id, attachment, expected,
        )
        .map_err(|error| match error {
            ControlPlaneServiceError::Conflict(message) => ControlPlaneServiceError::Conflict(
                format!("operation {}: {message}", record.operation_id),
            ),
            other => other,
        })?;
        let recorded_desired = record
            .desired_generation
            .filter(|generation| generation.get() > 0)
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "online NIC attach operation {} has no positive durable desired_generation; \
                     replay authority cannot be proven",
                    record.operation_id
                ))
            })?;
        if meta.desired_state_version != DESIRED_GENERATION_AUTO {
            let requested_desired = Self::desired_generation_from_meta(meta)?;
            if requested_desired != recorded_desired {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "operation {} was journaled with desired_generation {}, not {}; a replay \
                     must repeat the original dispatch generation",
                    record.operation_id, recorded_desired, requested_desired
                )));
            }
        }
        let dispatch_node = record
            .dispatch_node_id
            .as_deref()
            .filter(|node| !node.trim().is_empty())
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "online NIC attach operation {} has no durable dispatch node; replay \
                     authority cannot be proven",
                    record.operation_id
                ))
            })
            .and_then(|node| {
                NodeId::new(node).map_err(|_| {
                    ControlPlaneServiceError::FailedPrecondition(format!(
                        "online NIC attach operation {} has an invalid durable dispatch node id \
                         '{node}'",
                        record.operation_id
                    ))
                })
            })?;
        if &dispatch_node != node_id {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "online NIC attach operation {} was dispatched to node {dispatch_node}, not \
                 owning node {node_id}; refusing a changed replay",
                record.operation_id
            )));
        }
        Ok(CoreOnlineNetworkReplay {
            operation_id: record.operation_id,
            idempotency_key: record.idempotency_key,
            status: record.status,
            dispatch_node_id: dispatch_node,
            desired_generation: recorded_desired,
            error_code: record.error_code,
        })
    }

    async fn lookup_core_online_network_attach_replay(
        &self,
        meta: &proto::RequestMeta,
        vm_id: &ResourceId,
        node_id: &NodeId,
        attachment: &NetworkAttachmentRef,
        expected: &chv_controlplane_store::VmNicDesiredStateRow,
    ) -> Result<Option<CoreOnlineNetworkReplay>, ControlPlaneServiceError> {
        let record = if !meta.operation_id.trim().is_empty() {
            let key = format!("request:{}", meta.operation_id.trim());
            self.operation_repo
                .find_network_attachment_replay_by_key(&key)
                .await?
        } else if meta.desired_state_version == DESIRED_GENERATION_AUTO {
            let mut matches = self
                .operation_repo
                .find_online_network_attachment_replays(
                    vm_id,
                    &attachment.attachment_id,
                    AUTHORITY_MODE_CORE_MANAGED,
                    node_id.as_str(),
                )
                .await?;
            if matches.len() > 1 {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "multiple online AttachNetwork operations for vm {vm_id} attachment '{}' \
                     were journaled; refusing an ambiguous replay",
                    attachment.attachment_id
                )));
            }
            matches.pop()
        } else {
            let dispatch_generation = Self::desired_generation_from_meta(meta)?;
            let discriminator =
                Self::online_network_attach_discriminator(vm_id, node_id, attachment);
            let key = format!(
                "AttachNetwork:{}:{}:{}:{}",
                node_id, vm_id, dispatch_generation, discriminator
            );
            self.operation_repo
                .find_network_attachment_replay_by_key(&key)
                .await?
        };
        record
            .map(|record| {
                self.validate_core_online_network_replay(
                    record, meta, vm_id, node_id, attachment, expected,
                )
            })
            .transpose()
    }

    async fn ensure_online_network_operation_replay_matches(
        &self,
        operation_id: &OperationId,
        vm_id: &ResourceId,
        correlation: &NetworkAttachmentCorrelation,
    ) -> Result<(), ControlPlaneServiceError> {
        let row: Option<(String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT operation_type, resource_id, correlation_id \
             FROM operations WHERE operation_id = ?",
        )
        .bind(operation_id.as_str())
        .fetch_optional(self.operation_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read replayed AttachNetwork operation {operation_id}: {e}"
            ))
        })?;
        let Some((recorded_type, recorded_resource, recorded_correlation)) = row else {
            return Err(ControlPlaneServiceError::Internal(format!(
                "replayed AttachNetwork operation {operation_id} disappeared from the journal"
            )));
        };
        if recorded_type != "AttachNetwork" || recorded_resource.as_deref() != Some(vm_id.as_str())
        {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {operation_id} already exists for {recorded_type} on resource {}, \
                 not this AttachNetwork on resource {vm_id}",
                recorded_resource.as_deref().unwrap_or("<none>")
            )));
        }
        let recorded = decode_correlation(recorded_correlation.as_deref()).map_err(|error| {
            ControlPlaneServiceError::Conflict(format!(
                "operation {operation_id} has no valid online network attachment correlation \
                 payload: {error}"
            ))
        })?;
        let attachment = correlation.attachment.as_ref().ok_or_else(|| {
            ControlPlaneServiceError::Internal(
                "online network attachment correlation has no attachment".into(),
            )
        })?;
        let expected = correlation.revert.expected.as_ref().ok_or_else(|| {
            ControlPlaneServiceError::Internal(
                "online network attachment correlation has no expected row".into(),
            )
        })?;
        let node_id = correlation
            .online_node_id
            .as_deref()
            .and_then(|node| NodeId::new(node).ok())
            .ok_or_else(|| {
                ControlPlaneServiceError::Internal(
                    "online network attachment correlation has no valid node id".into(),
                )
            })?;
        Self::validate_online_network_replay_correlation(
            &recorded, vm_id, &node_id, attachment, expected,
        )
    }

    /// ADR-053 O2c: explicit online NIC attach admission. Validates explicit
    /// request fields first, enforces the default-false gate and exact
    /// durable authority/capability, resolves an exact replay before state
    /// qualification, and journals/dispatches only the distinct online path.
    async fn attach_network_online(
        &self,
        meta: &proto::RequestMeta,
        vm_id: &ResourceId,
        proto_attachment: Option<proto::NetworkAttachmentSpec>,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let proto_attachment = proto_attachment.ok_or_else(|| {
            ControlPlaneServiceError::InvalidArgument("missing attachment".into())
        })?;
        let attachment = network_attachment_from_proto(proto_attachment)?;
        Self::validate_online_network_attachment_explicit(vm_id, &attachment)?;
        if !self.online_nic_attach_enabled {
            return Err(ControlPlaneServiceError::ClusterApi {
                status: 501,
                code: "FEATURE_UNAVAILABLE".to_string(),
                message: "online-nic-attach capability is disabled and not advertised on this \
                          control plane; refusing online NIC attach before journaling"
                    .to_string(),
            });
        }
        let vm_node_id = self
            .resolve_online_network_attachment_authority(vm_id)
            .await?;
        self.require_node_admits_operation("AttachNetwork", &vm_node_id)
            .await?;
        if meta.desired_state_version != DESIRED_GENERATION_AUTO {
            Self::desired_generation_from_meta(meta)?;
        }
        let attachment = self
            .overlay_online_network_attachment(vm_id, attachment)
            .await?;
        let expected = nic_row_from_attachment(vm_id.as_str(), &attachment);
        let mut replay_key = None;
        let mut replay_generation = None;
        let mut replay_dispatch_node = None;
        if let Some(replay) = self
            .lookup_core_online_network_attach_replay(
                meta,
                vm_id,
                &vm_node_id,
                &attachment,
                &expected,
            )
            .await?
        {
            match replay.status {
                OperationStatus::Succeeded => {
                    return Ok(Self::ok_ack(
                        &replay.operation_id,
                        "attach network accepted",
                    ));
                }
                OperationStatus::Failed if replay.error_code.as_deref() == Some("NODE_REMOVED") => {
                    return Err(Self::node_removed_during_admission());
                }
                OperationStatus::Pending
                | OperationStatus::Accepted
                | OperationStatus::Running
                | OperationStatus::RetryPending
                | OperationStatus::AwaitingOperatorInput
                | OperationStatus::Failed => {
                    replay_key = Some(replay.idempotency_key.clone());
                    replay_generation = Some(replay.desired_generation);
                    replay_dispatch_node = Some(replay.dispatch_node_id.to_string());
                }
                status => {
                    return Err(ControlPlaneServiceError::Conflict(format!(
                        "operation {} is already terminal with status {}; a new online NIC \
                         attach requires a new operation id and observation",
                        replay.operation_id,
                        status.as_str()
                    )));
                }
            }
        }
        if replay_key.is_none() {
            self.validate_online_network_attach_qualification(vm_id, &attachment)
                .await?;
        }
        let existing = self
            .desired_state_repo
            .get_vm_nic(vm_id, &attachment.attachment_id)
            .await?;
        let revert = NetworkAttachmentRevert {
            vm_id: vm_id.as_str().to_string(),
            nic_id: attachment.attachment_id.clone(),
            prior: existing,
            expected: Some(expected),
        };
        let correlation = NetworkAttachmentCorrelation {
            attachment_id: attachment.attachment_id.clone(),
            attachment: Some(attachment),
            revert,
            online: true,
            online_authority: Some(AUTHORITY_MODE_CORE_MANAGED.to_string()),
            online_node_id: Some(vm_node_id.as_str().to_string()),
        };
        self.accept_core_online_network_attach(
            vm_node_id,
            vm_id,
            meta,
            &correlation,
            audit,
            replay_key,
            replay_generation,
            replay_dispatch_node,
        )
        .await
    }

    /// B1 (#1201): strict stopped-VM admission. Both durable desired state
    /// and a durable observation must exist and prove the VM quiescent.
    /// Admission follows the shared BFF power-state precedence: authority
    /// `runtime_status` trimmed to `Failed`/`Pending` fails closed before any
    /// explicit observed power; otherwise an explicit observed power state
    /// (trimmed; empty or case-insensitive `unknown` is absent) overrides the
    /// legacy `runtime_status`. Desired `Stopped`/`Created` and observed
    /// `Stopped`/`Created`/`Shutdown` are eligible; any missing, Failed/Pending,
    /// running, or unrecognized state fails closed with the exact
    /// operator-facing Unsupported message.
    async fn ensure_vm_stopped_for_network_attachment(
        &self,
        vm_id: &ResourceId,
    ) -> Result<(), ControlPlaneServiceError> {
        type StoppedStateRow = (Option<String>, String, Option<String>);
        let state: Option<StoppedStateRow> = sqlx::query_as(
            r#"
            SELECT vds.desired_power_state, vos.runtime_status, vos.observed_power_state
            FROM live_vms v
            JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
            JOIN vm_observed_state vos ON vos.vm_id = v.vm_id
            WHERE v.vm_id = ?
            "#,
        )
        .bind(vm_id.as_str())
        .fetch_optional(self.desired_state_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read network attachment power state for vm {vm_id}: {e}"
            ))
        })?;
        let Some((desired_power_state, runtime_status, observed_power_state)) = state else {
            tracing::debug!(
                vm_id = %vm_id,
                "network attachment refused: durable desired/observed VM state is missing"
            );
            return Err(ControlPlaneServiceError::Unsupported(
                NETWORK_ATTACHMENT_STOPPED_MESSAGE.to_string(),
            ));
        };
        let runtime = runtime_status.trim();
        if matches!(runtime, "Failed" | "Pending") {
            tracing::debug!(
                vm_id = %vm_id,
                desired_power_state = ?desired_power_state,
                runtime_status = %runtime_status,
                observed_power_state = ?observed_power_state,
                "network attachment refused: authority runtime status is Failed/Pending"
            );
            return Err(ControlPlaneServiceError::Unsupported(
                NETWORK_ATTACHMENT_STOPPED_MESSAGE.to_string(),
            ));
        }
        let explicit_observed = observed_power_state
            .as_deref()
            .map(str::trim)
            .filter(|state| !state.is_empty() && !state.eq_ignore_ascii_case("unknown"));
        let observed = match explicit_observed {
            Some(state) => Some(state),
            None => (!runtime.is_empty()).then_some(runtime),
        };
        let desired_stopped = desired_power_state
            .as_deref()
            .map(str::trim)
            .is_some_and(|state| matches!(state, "Stopped" | "Created"));
        let observed_stopped =
            observed.is_some_and(|state| matches!(state, "Stopped" | "Created" | "Shutdown"));
        if !desired_stopped || !observed_stopped {
            tracing::debug!(
                vm_id = %vm_id,
                desired_power_state = ?desired_power_state,
                runtime_status = %runtime_status,
                observed_power_state = ?observed_power_state,
                "network attachment refused: VM is not durably stopped"
            );
            return Err(ControlPlaneServiceError::Unsupported(
                NETWORK_ATTACHMENT_STOPPED_MESSAGE.to_string(),
            ));
        }
        Ok(())
    }

    /// B1 (#1201): preserve the legacy undispatchable ordering (request-node
    /// admission, then desired-state-version validation) and report whether
    /// the request or durable effective node is exact `core-managed`.
    async fn core_managed_network_route_requested(
        &self,
        operation: &str,
        node_id: &NodeId,
        effective_node_id: Option<&str>,
        meta: &proto::RequestMeta,
    ) -> Result<bool, ControlPlaneServiceError> {
        self.require_node_admits_operation(operation, node_id)
            .await?;
        if meta.desired_state_version != DESIRED_GENERATION_AUTO {
            Self::desired_generation_from_meta(meta)?;
        }
        let mut candidates = vec![node_id.clone()];
        if let Some(effective_node_id) = effective_node_id {
            if effective_node_id != node_id.as_str() {
                let effective = NodeId::new(effective_node_id).map_err(|e| {
                    ControlPlaneServiceError::Internal(format!(
                        "invalid durable dispatch node id '{effective_node_id}': {e}"
                    ))
                })?;
                candidates.push(effective);
            }
        }
        for candidate in candidates {
            if self
                .node_repo
                .get_authority_mode(&candidate)
                .await?
                .as_deref()
                == Some(AUTHORITY_MODE_CORE_MANAGED)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn prepare_attach_network_plan(
        &self,
        vm_id: &ResourceId,
        mut attachment: NetworkAttachmentRef,
    ) -> Result<NetworkAttachmentCorrelation, ControlPlaneServiceError> {
        let fields = load_live_network_attachment_fields(
            self.desired_state_repo.pool(),
            &attachment.network_ref,
        )
        .await?;
        apply_durable_network_attachment_fields(&mut attachment, &fields)?;
        fill_missing_network_attachment_addressing(&mut attachment, &fields, vm_id.as_str())?;
        let expected = nic_row_from_attachment(vm_id.as_str(), &attachment);
        let existing = self
            .desired_state_repo
            .get_vm_nic(vm_id, &expected.nic_id)
            .await?;
        if let Some(existing_row) = existing.as_ref() {
            if *existing_row != expected {
                return Err(ControlPlaneServiceError::InvalidArgument(format!(
                    "network attachment '{}' is already attached to vm {} with a different \
                     configuration",
                    expected.nic_id, vm_id
                )));
            }
        } else {
            let siblings = self.desired_state_repo.list_vm_nics(vm_id).await?;
            ensure_network_attachment_addressing_unique(&attachment, &siblings)?;
        }
        let revert = NetworkAttachmentRevert {
            vm_id: vm_id.as_str().to_string(),
            nic_id: expected.nic_id.clone(),
            prior: existing,
            expected: Some(expected),
        };
        Ok(NetworkAttachmentCorrelation {
            attachment_id: attachment.attachment_id.clone(),
            attachment: Some(attachment),
            revert,
            online: false,
            online_authority: None,
            online_node_id: None,
        })
    }

    async fn prepare_detach_network_plan(
        &self,
        vm_id: &ResourceId,
        attachment_id: &str,
    ) -> Result<NetworkAttachmentCorrelation, ControlPlaneServiceError> {
        let attachment_id = attachment_id.trim().to_string();
        cellhv_core_types::require_safe_network_attachment_id(
            &attachment_id,
            "network.attachment_id",
        )
        .map_err(core_validation_error)?;
        let existing = self
            .desired_state_repo
            .get_vm_nic(vm_id, &attachment_id)
            .await?;
        let revert = NetworkAttachmentRevert {
            vm_id: vm_id.as_str().to_string(),
            nic_id: attachment_id.clone(),
            prior: existing,
            expected: None,
        };
        Ok(NetworkAttachmentCorrelation {
            attachment_id,
            attachment: None,
            revert,
            online: false,
            online_authority: None,
            online_node_id: None,
        })
    }

    async fn prepare_replace_network_attachment_plan(
        &self,
        vm_id: &ResourceId,
        attachment_id: &str,
        mut attachment: NetworkAttachmentRef,
    ) -> Result<NetworkAttachmentCorrelation, ControlPlaneServiceError> {
        let attachment_id = attachment_id.trim().to_string();
        if attachment.attachment_id != attachment_id {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "replacement attachment_id '{}' must equal replaced attachment_id '{}'",
                attachment.attachment_id, attachment_id
            )));
        }
        let fields = load_live_network_attachment_fields(
            self.desired_state_repo.pool(),
            &attachment.network_ref,
        )
        .await?;
        apply_durable_network_attachment_fields(&mut attachment, &fields)?;
        let existing = self
            .desired_state_repo
            .get_vm_nic(vm_id, &attachment_id)
            .await?
            .ok_or_else(|| {
                ControlPlaneServiceError::InvalidArgument(format!(
                    "network attachment {attachment_id} is not attached to vm {vm_id}"
                ))
            })?;
        if attachment.mac_address.is_none() {
            if let Some(existing_mac) = existing
                .mac_address
                .as_deref()
                .map(str::trim)
                .filter(|mac| !mac.is_empty())
            {
                attachment.mac_address = Some(
                    cellhv_core_types::canonical_mac_address(existing_mac, "network.mac_address")
                        .map_err(core_validation_error)?,
                );
            }
        }
        if attachment.addressing.is_none()
            && existing.network_id == attachment.network_ref
            && existing
                .ip_address
                .as_deref()
                .is_some_and(|ip| !ip.trim().is_empty())
        {
            attachment.addressing = Some(cellhv_core_types::NicAddressing {
                ip_address: existing
                    .ip_address
                    .clone()
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
                cidr: fields.cidr.clone(),
                gateway: if fields.gateway.is_empty() {
                    chv_common::default_gateway_for_cidr(&fields.cidr).map_err(|reason| {
                        ControlPlaneServiceError::InvalidArgument(format!(
                            "network '{}' cannot derive a default gateway: {reason}",
                            fields.network_id
                        ))
                    })?
                } else {
                    fields.gateway.clone()
                },
            });
        }
        fill_missing_network_attachment_addressing(&mut attachment, &fields, vm_id.as_str())?;
        let expected = nic_row_from_attachment(vm_id.as_str(), &attachment);
        let siblings = self.desired_state_repo.list_vm_nics(vm_id).await?;
        ensure_network_attachment_addressing_unique(&attachment, &siblings)?;
        let revert = NetworkAttachmentRevert {
            vm_id: vm_id.as_str().to_string(),
            nic_id: attachment_id.clone(),
            prior: Some(existing),
            expected: Some(expected),
        };
        Ok(NetworkAttachmentCorrelation {
            attachment_id,
            attachment: Some(attachment),
            revert,
            online: false,
            online_authority: None,
            online_node_id: None,
        })
    }

    async fn ensure_network_operation_replay_matches(
        &self,
        operation_id: &OperationId,
        operation_type: &str,
        vm_id: &ResourceId,
        correlation: &NetworkAttachmentCorrelation,
    ) -> Result<(), ControlPlaneServiceError> {
        let row: Option<(String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT operation_type, resource_id, correlation_id \
             FROM operations WHERE operation_id = ?",
        )
        .bind(operation_id.as_str())
        .fetch_optional(self.operation_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read replayed {operation_type} operation {operation_id}: {e}"
            ))
        })?;
        let Some((recorded_type, recorded_resource, recorded_correlation)) = row else {
            return Err(ControlPlaneServiceError::Internal(format!(
                "replayed {operation_type} operation {operation_id} disappeared from the journal"
            )));
        };
        if recorded_type != operation_type || recorded_resource.as_deref() != Some(vm_id.as_str()) {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {operation_id} already exists for {recorded_type} on resource {}, \
                 not this {operation_type} on resource {vm_id}",
                recorded_resource.as_deref().unwrap_or("<none>")
            )));
        }
        let recorded = decode_correlation(recorded_correlation.as_deref()).map_err(|error| {
            ControlPlaneServiceError::Conflict(format!(
                "operation {operation_id} has no valid network attachment correlation payload: \
                 {error}"
            ))
        })?;
        // ADR-053 O2c: an offline/stopped replay must bind the complete
        // correlation classification. Otherwise an online-journaled attach
        // could be replayed as an offline mutation (or vice versa), allowing a
        // stopped mutation seam to target a row/authority it was not admitted
        // for. Compare the stable revert binding (vm/nic/expected), not
        // `prior`, because offline replays legitimately recompute `prior`
        // from the current desired row as that state evolves.
        if recorded.online != correlation.online
            || recorded.online_authority != correlation.online_authority
            || recorded.online_node_id != correlation.online_node_id
        {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {operation_id} already exists with a different online network attachment \
                 classification"
            )));
        }
        if recorded.attachment_id != correlation.attachment_id
            || recorded.attachment != correlation.attachment
            || recorded.revert.vm_id != correlation.revert.vm_id
            || recorded.revert.nic_id != correlation.revert.nic_id
            || recorded.revert.expected != correlation.revert.expected
        {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {operation_id} already exists with a different network attachment request"
            )));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn accept_core_network_operation(
        &self,
        operation_type: &str,
        vm_node_id: NodeId,
        vm_id: &ResourceId,
        meta: &proto::RequestMeta,
        correlation: &NetworkAttachmentCorrelation,
        audit: Option<&AdoptedAudit<'_>>,
        success_summary: &str,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let correlation_json = encode_correlation(correlation)?;
        let discriminator = if operation_type == "DetachNetwork" {
            format!("attachment_id={}", correlation.attachment_id)
        } else {
            let network_ref = correlation
                .attachment
                .as_ref()
                .map(|attachment| attachment.network_ref.as_str())
                .unwrap_or("");
            format!(
                "attachment_id={}:network={}",
                correlation.attachment_id, network_ref
            )
        };
        let (operation_id, _, operation_created) = self
            .create_operation_and_emit_with_correlation_and_dispatch(
                operation_type,
                vm_node_id.clone(),
                ResourceKind::Vm,
                Some(vm_id.clone()),
                meta,
                Some(discriminator),
                Some(correlation_json),
                Some(vm_node_id.as_str()),
                None,
                None,
                None,
                None,
                None,
            )
            .await?;
        if !operation_created {
            self.ensure_network_operation_replay_matches(
                &operation_id,
                operation_type,
                vm_id,
                correlation,
            )
            .await?;
            // M4: a replay must not unconditionally rewrite the optimistic NIC
            // desired state. A terminal (or already-accepted) operation has
            // either committed its final state or been reverted by the
            // orchestrator on failure; only an operation still at its original
            // `Pending` state (crash between journal insert and intent write)
            // may safely materialize the intent and accept. Preserve the
            // authoritative node-removal refusal for replays.
            let outcome = self
                .operation_repo
                .operation_outcome_details(&operation_id)
                .await?;
            let Some((status, error_code, error_message)) = outcome else {
                return Err(ControlPlaneServiceError::Internal(format!(
                    "replayed {operation_type} operation {operation_id} disappeared from the journal"
                )));
            };
            if status == "Failed" && error_code.as_deref() == Some("NODE_REMOVED") {
                return Err(Self::node_removed_during_admission());
            }
            if status != "Pending" {
                if matches!(
                    status.as_str(),
                    "Succeeded" | "Accepted" | "Running" | "RetryPending" | "AwaitingOperatorInput"
                ) {
                    return Ok(Self::ok_ack(&operation_id, success_summary));
                }
                // A recorded terminal failure (Failed/Rejected/Cancelled/
                // Stale/Conflict/other) must not be reported as an accepted
                // or successful replay. Propagate the recorded status, code,
                // and reason truthfully without reapplying the intent.
                return Ok(Self::recorded_terminal_failure_ack(
                    &operation_id,
                    operation_type,
                    &status,
                    error_code.as_deref(),
                    error_message.as_deref(),
                ));
            }
        }
        let expected = correlation.revert.expected.clone();
        let attachment_id = correlation.attachment_id.clone();
        let vm_id_for_persist = vm_id.clone();
        self.persist_intent_and_accept_adopted(&operation_id, audit, || async {
            match expected.as_ref() {
                Some(row) => {
                    self.desired_state_repo
                        .upsert_vm_nic(row, audit.map(AdoptedAudit::insert))
                        .await
                }
                None => self
                    .desired_state_repo
                    .delete_vm_nic(
                        &vm_id_for_persist,
                        &attachment_id,
                        audit.map(AdoptedAudit::insert),
                    )
                    .await
                    .map(|_| ()),
            }
        })
        .await?;
        Ok(Self::ok_ack(&operation_id, success_summary))
    }

    /// ADR-053 O2c: accept an explicit online NIC attach. The correlation
    /// envelope binds online classification, Core-managed authority, owning
    /// dispatch node, attachment identity, and VM/network/expected-row
    /// binding. Replays validate the exact recorded online correlation and
    /// never rewrite terminal state or duplicate the live operation.
    #[allow(clippy::too_many_arguments)]
    async fn accept_core_online_network_attach(
        &self,
        vm_node_id: NodeId,
        vm_id: &ResourceId,
        meta: &proto::RequestMeta,
        correlation: &NetworkAttachmentCorrelation,
        audit: Option<&AdoptedAudit<'_>>,
        replay_key: Option<String>,
        replay_generation: Option<Generation>,
        replay_dispatch_node: Option<String>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let correlation_json = encode_correlation(correlation)?;
        let attachment = correlation.attachment.as_ref().ok_or_else(|| {
            ControlPlaneServiceError::Internal(
                "online network attachment correlation has no attachment".into(),
            )
        })?;
        let discriminator =
            Self::online_network_attach_discriminator(vm_id, &vm_node_id, attachment);
        let dispatch_node_id = replay_dispatch_node
            .as_deref()
            .unwrap_or(vm_node_id.as_str());
        let (operation_id, _, operation_created) = self
            .create_operation_and_emit_with_correlation_and_dispatch(
                "AttachNetwork",
                vm_node_id.clone(),
                ResourceKind::Vm,
                Some(vm_id.clone()),
                meta,
                Some(discriminator),
                Some(correlation_json),
                Some(dispatch_node_id),
                None,
                None,
                replay_key,
                replay_generation,
                None,
            )
            .await?;
        if !operation_created {
            self.ensure_online_network_operation_replay_matches(&operation_id, vm_id, correlation)
                .await?;
            let outcome = self
                .operation_repo
                .operation_outcome_details(&operation_id)
                .await?;
            let Some((status, error_code, error_message)) = outcome else {
                return Err(ControlPlaneServiceError::Internal(format!(
                    "replayed AttachNetwork operation {operation_id} disappeared from the journal"
                )));
            };
            if status == "Failed" && error_code.as_deref() == Some("NODE_REMOVED") {
                return Err(Self::node_removed_during_admission());
            }
            if status != "Pending" {
                if matches!(
                    status.as_str(),
                    "Succeeded" | "Accepted" | "Running" | "RetryPending" | "AwaitingOperatorInput"
                ) {
                    return Ok(Self::ok_ack(&operation_id, "attach network accepted"));
                }
                return Ok(Self::recorded_terminal_failure_ack(
                    &operation_id,
                    "AttachNetwork",
                    &status,
                    error_code.as_deref(),
                    error_message.as_deref(),
                ));
            }
        }
        let expected = correlation.revert.expected.clone();
        let attachment_id = correlation.attachment_id.clone();
        let vm_id_for_persist = vm_id.clone();
        self.persist_intent_and_accept_adopted(&operation_id, audit, || async {
            match expected.as_ref() {
                Some(row) => {
                    self.desired_state_repo
                        .upsert_vm_nic(row, audit.map(AdoptedAudit::insert))
                        .await
                }
                None => self
                    .desired_state_repo
                    .delete_vm_nic(
                        &vm_id_for_persist,
                        &attachment_id,
                        audit.map(AdoptedAudit::insert),
                    )
                    .await
                    .map(|_| ()),
            }
        })
        .await?;
        Ok(Self::ok_ack(&operation_id, "attach network accepted"))
    }

    /// Row 4: refuse to let an operation accepted under Core authority fall
    /// through the legacy path after an authority downgrade.
    async fn refuse_core_restore_snapshot_replay_on_legacy(
        &self,
        meta: &proto::RequestMeta,
        vm_node_id: &NodeId,
        vm_id: &ResourceId,
        source: &str,
        expected_generation: u64,
    ) -> Result<(), ControlPlaneServiceError> {
        // Residual caveat (same as Row 3 RestoreVolume): this downgrade
        // refusal can identify a Core row only when the replay carries an
        // explicit operation id or a positive caller-observed generation. An
        // E = 0 request with desired_state_version = "auto" has no Core
        // identity to look up and retains the historical legacy path.
        let replay_key = if !meta.operation_id.trim().is_empty() {
            Some(format!("request:{}", meta.operation_id.trim()))
        } else if meta.desired_state_version == DESIRED_GENERATION_AUTO {
            None
        } else {
            let dispatch_generation = Self::desired_generation_from_meta(meta)?;
            Some(format!(
                "RestoreSnapshot:{}:{}:{}:source={}",
                vm_node_id, vm_id, dispatch_generation, source
            ))
        };
        let mut core_record = None;
        if let Some(key) = replay_key {
            if let Some(record) = self
                .operation_repo
                .find_restore_snapshot_replay_by_key(&key)
                .await?
            {
                if record.operation_type == "RestoreSnapshot"
                    && record.resource_id.as_ref() == Some(vm_id)
                    && record.expected_generation.is_some()
                {
                    core_record = Some(record);
                }
            }
        }
        if core_record.is_none() && expected_generation > 0 {
            let matches = self
                .operation_repo
                .find_restore_snapshot_replays_by_observation(
                    vm_id,
                    source,
                    Generation::new(expected_generation),
                )
                .await?;
            core_record = matches
                .into_iter()
                .find(|record| record.expected_generation.is_some());
        }
        if let Some(record) = core_record {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} was accepted as Core-managed for vm {vm_id} source '{source}' \
                 with expected_generation {}, but the vm node is now 'legacy'; refusing to \
                 replay or downgrade that operation",
                record.operation_id, expected_generation
            )));
        }
        Ok(())
    }

    async fn lookup_core_restore_snapshot_replay(
        &self,
        meta: &proto::RequestMeta,
        vm_node_id: &NodeId,
        vm_id: &ResourceId,
        source: &str,
        restore_options: chv_common::restore_options::RestoreOptions,
        expected_generation: u64,
    ) -> Result<Option<CoreRestoreSnapshotReplay>, ControlPlaneServiceError> {
        if expected_generation == 0 {
            return Ok(None);
        }
        let record = if !meta.operation_id.trim().is_empty() {
            let key = format!("request:{}", meta.operation_id.trim());
            self.operation_repo
                .find_restore_snapshot_replay_by_key(&key)
                .await?
        } else if meta.desired_state_version == DESIRED_GENERATION_AUTO {
            let mut matches = self
                .operation_repo
                .find_restore_snapshot_replays_by_observation(
                    vm_id,
                    source,
                    Generation::new(expected_generation),
                )
                .await?;
            if matches.len() > 1 {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "multiple RestoreSnapshot operations for vm {vm_id} and source '{source}' \
                     were journaled with expected_generation {expected_generation}; refusing \
                     an ambiguous replay"
                )));
            }
            matches.pop()
        } else {
            let dispatch_generation = Self::desired_generation_from_meta(meta)?;
            let discriminator = chv_common::restore_options::restore_correlation_discriminator(
                source,
                restore_options,
            );
            let key = format!(
                "RestoreSnapshot:{}:{}:{}:{}",
                vm_node_id, vm_id, dispatch_generation, discriminator
            );
            let by_key = self
                .operation_repo
                .find_restore_snapshot_replay_by_key(&key)
                .await?;
            if by_key.is_some() {
                by_key
            } else {
                // A changed options override under the same explicit dispatch
                // generation must conflict with the original natural identity,
                // not allocate a second operation.
                let mut matches = self
                    .operation_repo
                    .find_restore_snapshot_replays_by_observation(
                        vm_id,
                        source,
                        Generation::new(expected_generation),
                    )
                    .await?;
                if matches.len() > 1 {
                    return Err(ControlPlaneServiceError::Conflict(format!(
                        "multiple RestoreSnapshot operations for vm {vm_id} and source '{source}' \
                         were journaled with expected_generation {expected_generation}; refusing \
                         an ambiguous replay"
                    )));
                }
                matches.pop()
            }
        };
        record
            .map(|record| {
                self.validate_core_restore_snapshot_replay(
                    record,
                    meta,
                    vm_id,
                    source,
                    restore_options,
                    expected_generation,
                )
            })
            .transpose()
    }

    fn validate_core_restore_snapshot_replay(
        &self,
        record: RestoreSnapshotReplayRecord,
        meta: &proto::RequestMeta,
        vm_id: &ResourceId,
        source: &str,
        restore_options: chv_common::restore_options::RestoreOptions,
        expected_generation: u64,
    ) -> Result<CoreRestoreSnapshotReplay, ControlPlaneServiceError> {
        if record.operation_type != "RestoreSnapshot" || record.resource_id.as_ref() != Some(vm_id)
        {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} already exists for {} on resource {}, not this RestoreSnapshot \
                 on vm {}",
                record.operation_id,
                record.operation_type,
                record
                    .resource_id
                    .as_ref()
                    .map(ResourceId::as_str)
                    .unwrap_or("<none>"),
                vm_id
            )));
        }
        let decoded = chv_common::restore_options::decode_restore_correlation(
            record.correlation_id.as_deref(),
        )
        .map_err(|error| {
            ControlPlaneServiceError::Conflict(format!(
                "operation {} has a malformed RestoreSnapshot correlation payload: {error}",
                record.operation_id
            ))
        })?;
        let Some((recorded_source, recorded_options)) = decoded else {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} already exists for RestoreSnapshot on vm {} with source \
                 '<missing>', not '{}'",
                record.operation_id, vm_id, source
            )));
        };
        if recorded_source != source {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} already exists for RestoreSnapshot on vm {} with source '{}', \
                 not '{}'",
                record.operation_id, vm_id, recorded_source, source
            )));
        }
        if recorded_options != restore_options {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} already exists for RestoreSnapshot on vm {} with restore options \
                 {}, not {}; a replay must repeat the original restore options",
                record.operation_id,
                vm_id,
                recorded_options.canonical_token(),
                restore_options.canonical_token()
            )));
        }
        let recorded_expected = record.expected_generation.ok_or_else(|| {
            ControlPlaneServiceError::Conflict(format!(
                "operation {} has no Core expected_generation; it cannot be replayed as a \
                 Core-managed vm snapshot restore",
                record.operation_id
            ))
        })?;
        if recorded_expected.get() == 0 || recorded_expected.get() != expected_generation {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} was journaled with expected_generation {}, not {}; a replay \
                 must repeat the original observed generation",
                record.operation_id, recorded_expected, expected_generation
            )));
        }
        let recorded_desired = record
            .desired_generation
            .filter(|generation| generation.get() > 0)
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "Core restore snapshot operation {} has no positive durable \
                     desired_generation; replay authority cannot be proven",
                    record.operation_id
                ))
            })?;
        if meta.desired_state_version != DESIRED_GENERATION_AUTO {
            let requested_desired = Self::desired_generation_from_meta(meta)?;
            if requested_desired != recorded_desired {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "operation {} was journaled with desired_generation {}, not {}; a replay \
                     must repeat the original dispatch generation",
                    record.operation_id, recorded_desired, requested_desired
                )));
            }
        }
        let dispatch_node = record
            .dispatch_node_id
            .as_deref()
            .filter(|node| !node.trim().is_empty())
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "Core restore snapshot operation {} has no durable dispatch node; replay \
                     authority cannot be proven",
                    record.operation_id
                ))
            })
            .and_then(|node| {
                NodeId::new(node).map_err(|_| {
                    ControlPlaneServiceError::FailedPrecondition(format!(
                        "Core restore snapshot operation {} has an invalid durable dispatch \
                         node id '{node}'",
                        record.operation_id
                    ))
                })
            })?;

        Ok(CoreRestoreSnapshotReplay {
            operation_id: record.operation_id,
            idempotency_key: record.idempotency_key,
            status: record.status,
            dispatch_node_id: dispatch_node,
            expected_generation: recorded_expected,
            desired_generation: recorded_desired,
            error_code: record.error_code,
        })
    }

    /// Row 4: validate all Core-only VM snapshot restore accept fences. No
    /// operation, event, audit, or desired-state row is written here.
    async fn prepare_core_restore_snapshot(
        &self,
        vm_id: &ResourceId,
        request: &proto::RestoreSnapshotRequest,
        node_id: &NodeId,
    ) -> Result<CoreRestoreSnapshotPlan, ControlPlaneServiceError> {
        if request.expected_generation == 0 {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "Core-managed vm snapshot restore requires a positive expected_generation".into(),
            ));
        }
        validate_restore_snapshot_path(&request.source)?;
        require_strict_safe_restore_id(vm_id.as_str(), "vm_id")?;
        let expected_i64 = i64::try_from(request.expected_generation).map_err(|_| {
            ControlPlaneServiceError::InvalidArgument(format!(
                "expected_generation {} exceeds the maximum persistable value {}",
                request.expected_generation,
                i64::MAX
            ))
        })?;

        type RestoreSnapshotStateRow = (i64, Option<String>, Option<String>);
        let state: Option<RestoreSnapshotStateRow> = sqlx::query_as(
            r#"
            SELECT vds.desired_generation, vds.desired_power_state, vos.runtime_status
            FROM vm_desired_state vds
            LEFT JOIN vm_observed_state vos ON vos.vm_id = vds.vm_id
            WHERE vds.vm_id = ?
            "#,
        )
        .bind(vm_id.as_str())
        .fetch_optional(self.desired_state_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read restore state for vm {vm_id}: {e}"
            ))
        })?;
        let (current_generation, desired_power_state, runtime_status) = state.ok_or_else(|| {
            ControlPlaneServiceError::FailedPrecondition(format!(
                "vm {vm_id} has no vm_desired_state row; restore generation and power \
                     state cannot be proven"
            ))
        })?;
        if current_generation <= 0 || current_generation != expected_i64 {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "expected_generation {} does not match vm {vm_id} current generation {}",
                request.expected_generation, current_generation
            )));
        }
        let desired_stopped = matches!(desired_power_state.as_deref(), Some("Stopped" | "Created"));
        let observed_stopped = matches!(
            runtime_status.as_deref(),
            None | Some("Stopped" | "Created" | "Shutdown")
        );
        if !desired_stopped || !observed_stopped {
            return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                "vm {vm_id} must be stopped before restore snapshot \
                 (desired_power_state={:?}, runtime_status={:?})",
                desired_power_state, runtime_status
            )));
        }

        Ok(CoreRestoreSnapshotPlan {
            node_id: node_id.clone(),
            expected_generation: Generation::new(request.expected_generation),
        })
    }

    /// Production snapshot existence probe through the owning agent. An
    /// unavailable agent is never interpreted as an absent snapshot.
    async fn probe_snapshot_exists(
        &self,
        node_id: &str,
        volume_id: &str,
        snapshot_name: &str,
        operation_id: &str,
        surface: &str,
    ) -> Result<bool, ControlPlaneServiceError> {
        if let Some(probe) = &self.snapshot_probe {
            return probe
                .snapshot_exists(node_id, volume_id, snapshot_name, operation_id)
                .await;
        }
        let egress = self.node_egress.as_ref().ok_or_else(|| {
            ControlPlaneServiceError::Unsupported(format!(
                "Core-managed {surface} requires a configured snapshot existence probe"
            ))
        })?;
        let node = Self::parse_node_id(node_id.to_string())?;
        let resolved =
            resolve_node_endpoint(&egress.node_repo, &egress.agent_transport, node.as_str())
                .await
                .map_err(|e| ControlPlaneServiceError::InvalidArgument(e.to_string()))?;
        let mut client = egress
            .pool
            .get_or_connect(node.as_str(), &resolved)
            .await
            .map_err(|e| {
                ControlPlaneServiceError::NodeUnavailable(format!(
                    "cannot reach agent for node {node}: {e}"
                ))
            })?;
        let response = client
            .stat_volume_snapshot(node.as_str(), volume_id, snapshot_name, operation_id)
            .await
            .map_err(|e| match e {
                ChvError::BackendUnavailable { backend, reason } => {
                    ControlPlaneServiceError::NodeUnavailable(format!(
                        "agent snapshot existence probe unavailable ({backend}): {reason}"
                    ))
                }
                other => ControlPlaneServiceError::FailedPrecondition(format!(
                    "agent snapshot existence probe failed: {other}"
                )),
            })?;
        let result = response.result.ok_or_else(|| {
            ControlPlaneServiceError::NodeUnavailable(
                "agent snapshot existence probe returned no result".into(),
            )
        })?;
        if result
            .status
            .eq_ignore_ascii_case(chv_common::ACK_STATUS_OK)
        {
            Ok(response.exists)
        } else {
            Err(ControlPlaneServiceError::FailedPrecondition(format!(
                "snapshot existence probe refused for {volume_id}/{snapshot_name}: {}",
                if result.human_summary.is_empty() {
                    result.error_code
                } else {
                    result.human_summary
                }
            )))
        }
    }

    /// #379 DP4: accept-time storage-class capability check, on an
    /// already-resolved node. The node's last reported
    /// `NodeInventory.storage_classes` — the REAL stord backend class
    /// since PR 3's inventory change, no longer the pre-#379 directory
    /// probe — must cover the requested class, compared with DP3
    /// normalization (`localdisk`/`local-file` fold to `local`; a NULL
    /// request class is `local`).
    ///
    /// Same discipline as [`Self::ensure_node_not_core_managed`] (#495
    /// shape): UX hardening, not the enforcement boundary — an operator
    /// gets an immediate `InvalidArgument` (HTTP 400 through the BFF's
    /// `map_ack`) instead of a 200-accepted operation that burns dispatch
    /// retries against a node whose stord can never open the volume.
    /// Fails OPEN when the node has never reported classes (empty list:
    /// inventory not landed yet, or a pre-#379 agent still reporting the
    /// empty probe) — the agent's open and stord's own backend
    /// validation remain the backstop. Must be called BEFORE any
    /// journaling: a rejection leaves no operations row and no
    /// desired-state intent.
    async fn ensure_node_offers_storage_class(
        &self,
        node_id: &NodeId,
        requested: Option<&str>,
        surface: &str,
    ) -> Result<(), ControlPlaneServiceError> {
        // The fetch + decide + message composition lives on the store's
        // NodeRepository (`node_storage_class_rejection`) so the BFF's
        // create surface — the production create path, which cannot
        // reach this crate's service — shares this exact decision
        // (#512 second-pass follow-up). This wrapper only maps the
        // rejection to the RPC's `InvalidArgument` (HTTP 400 through
        // the BFF's `map_ack`).
        match self
            .node_repo
            .node_storage_class_rejection(node_id, requested, surface)
            .await?
        {
            Some(reason) => Err(ControlPlaneServiceError::InvalidArgument(reason)),
            None => Ok(()),
        }
    }

    /// E07.2b: the fail-closed `nfs` fact gate at accept time. Unlike the
    /// capability check above, a missing/stale report is a refusal: an
    /// `nfs` volume on a node whose export facts are gone would fall back
    /// to a directory on the root filesystem (ADR-031 §1.1/§2). The store
    /// owns the decision; this wrapper maps it to the documented 503
    /// (`NFS_FACTS_STALE` / `NFS_EXPORT_UNMOUNTED`), never a 400.
    async fn ensure_node_nfs_placement(
        &self,
        node_id: &NodeId,
        surface: &str,
    ) -> Result<(), ControlPlaneServiceError> {
        match self
            .node_repo
            .node_nfs_placement_rejection(node_id, surface)
            .await?
        {
            Some(reason) => {
                let code = reason
                    .split(':')
                    .next()
                    .unwrap_or("NFS_FACTS_STALE")
                    .trim()
                    .to_string();
                let status = if code == "NFS_UID_MISMATCH" { 403 } else { 503 };
                Err(ControlPlaneServiceError::ClusterApi {
                    status,
                    code,
                    message: reason,
                })
            }
            None => Ok(()),
        }
    }

    /// E07: resolve an explicit `export_ref` before accepting a lifecycle
    /// mutation. Placement requires an enabled export; cleanup (detach)
    /// permits a disabled export whose canonical identity still matches, while
    /// unknown/ambiguous identity and stale/unavailable facts stay fail-closed.
    async fn ensure_linked_export_resolution(
        &self,
        export_ref: &str,
        node_id: &NodeId,
        surface: &str,
        mode: chv_controlplane_store::ExportResolveMode,
    ) -> Result<(), ControlPlaneServiceError> {
        let resolved = chv_controlplane_store::StorageExportRepository::new(
            self.operation_repo.pool().clone(),
        )
        .resolve_for_node_in_mode(export_ref, node_id, surface, mode)
        .await;
        match resolved {
            Ok(_) => Ok(()),
            Err(chv_controlplane_store::ExportResolveError::Store(error)) => {
                Err(ControlPlaneServiceError::Internal(format!(
                    "failed to resolve export_ref '{export_ref}' for node {node_id} on {surface}: {error}"
                )))
            }
            Err(error) => {
                let code = error.code().to_string();
                let status = match &error {
                    chv_controlplane_store::ExportResolveError::UnknownExport(_)
                    | chv_controlplane_store::ExportResolveError::DisabledExport(_) => 400,
                    chv_controlplane_store::ExportResolveError::AmbiguousIdentity { .. } => 409,
                    chv_controlplane_store::ExportResolveError::Unavailable {
                        code: unavailable,
                        ..
                    } => {
                        if *unavailable
                            == chv_controlplane_store::ExportUnavailableCode::NfsUidMismatch
                        {
                            403
                        } else {
                            503
                        }
                    }
                    chv_controlplane_store::ExportResolveError::Store(_) => unreachable!(),
                };
                Err(ControlPlaneServiceError::ClusterApi {
                    status,
                    code,
                    message: error.to_string(),
                })
            }
        }
    }

    /// The distinct storage classes a create_vm request's disk specs
    /// name (#379 DP4): `disks[].backend_class` from the raw agent-spec
    /// JSON, `None` for a classless disk (NULL = local). A spec without
    /// disks — the common BFF shape, where volumes attach separately and
    /// the dispatch tier assembles disks from the volume rows — yields
    /// nothing, as does a disks entry of unexpected shape: the typed
    /// `VmSpec` parse at the call site already rejects malformed JSON,
    /// and anything else is left to the dispatch tier's own validation
    /// (fail-open, the #495 discipline).
    fn vm_spec_disk_classes(vm_spec_json: &[u8]) -> Vec<Option<String>> {
        let Ok(spec) = serde_json::from_slice::<serde_json::Value>(vm_spec_json) else {
            return Vec::new();
        };
        let Some(disks) = spec.get("disks").and_then(|d| d.as_array()) else {
            return Vec::new();
        };
        let mut classes: Vec<Option<String>> = Vec::new();
        for disk in disks {
            let class = disk
                .get("backend_class")
                .and_then(|c| c.as_str())
                .map(|s| s.to_string());
            if !classes.contains(&class) {
                classes.push(class);
            }
        }
        classes
    }

    pub(crate) fn resource_id_from_node_id(
        node_id: &NodeId,
    ) -> Result<ResourceId, ControlPlaneServiceError> {
        ResourceId::new(node_id.as_str())
            .map_err(|e| ControlPlaneServiceError::Internal(format!("invalid resource_id: {}", e)))
    }

    /// Operations that may still reference a tombstoned node so a retained
    /// VM can be cleaned up after its host was removed. They are completed
    /// control-plane-only (or are the removal's own stop intents) and never
    /// produce a fresh start on the removed host.
    fn operation_allows_removed_node(operation_type: &str) -> bool {
        matches!(operation_type, "StopVm" | "ForceStopVm" | "DeleteVm")
    }

    async fn require_node_admits_operation(
        &self,
        operation_type: &str,
        node_id: &NodeId,
    ) -> Result<(), ControlPlaneServiceError> {
        let removed_at = sqlx::query_scalar::<_, Option<String>>(
            "SELECT removed_at FROM nodes WHERE node_id = ?",
        )
        .bind(node_id.as_str())
        .fetch_optional(self.node_repo.pool())
        .await
        .map_err(|e| ControlPlaneServiceError::Internal(format!("failed to check node: {}", e)))?;

        match removed_at {
            None => Err(Self::node_not_found(node_id)),
            Some(Some(_)) if !Self::operation_allows_removed_node(operation_type) => {
                Err(Self::node_not_found(node_id))
            }
            Some(_) => Ok(()),
        }
    }

    /// Resolve the durable effective dispatch node for the five
    /// undispatchable lifecycle operations exactly as
    /// `CLAIM_ACCEPTED_OPERATIONS_SQL` does. None of these operation types is
    /// an attach/detach/restore special case, so the claim SQL resolves them
    /// through the full COALESCE chain:
    /// `vm_desired_state.target_node_id` by resource id, then
    /// `volumes.node_id` by resource id, then `networks.node_id` by resource
    /// id. `None` when every source row is missing or all resolved nodes are
    /// NULL.
    async fn resolve_undispatchable_effective_node(
        &self,
        resource_id: &ResourceId,
    ) -> Result<Option<String>, ControlPlaneServiceError> {
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT COALESCE( \
                 (SELECT target_node_id FROM vm_desired_state WHERE vm_id = ?), \
                 (SELECT node_id FROM volumes WHERE volume_id = ?), \
                 (SELECT node_id FROM networks WHERE network_id = ?) \
             )",
        )
        .bind(resource_id.as_str())
        .bind(resource_id.as_str())
        .bind(resource_id.as_str())
        .fetch_one(self.node_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to resolve durable dispatch node: {e}"
            ))
        })
    }

    /// Reject a legacy-only operation that has no Core dispatch arm before it
    /// is journaled or accepted on a `core-managed` node.
    ///
    /// The orchestrator has no dispatch arm for these surfaces, so admitting
    /// one would leave an `Accepted` operation that can never execute. The
    /// refusal is typed `Unsupported` (gRPC `UNIMPLEMENTED`, BFF 501
    /// `NOT_IMPLEMENTED`) and matches the agent's core-managed fail-closed
    /// message. Both the request node and the durable effective dispatch node
    /// resolved by the claim SQL are checked, because the request node is
    /// advisory for dispatch. Following the #378 accept-time contract
    /// (`NodeRepository::get_authority_mode`), only an exact reported
    /// `core-managed` mode refuses; missing/NULL and every other mode stay
    /// fail-open so explicit legacy behavior is preserved.
    async fn reject_core_managed_undispatchable(
        &self,
        operation: &str,
        node_id: &NodeId,
        effective_node_id: Option<&str>,
        meta: &proto::RequestMeta,
    ) -> Result<(), ControlPlaneServiceError> {
        // Preserve the existing missing/removed-node `NODE_NOT_FOUND` contract
        // before consulting inventory (which may still carry the tombstoned
        // node's last authority mode).
        self.require_node_admits_operation(operation, node_id)
            .await?;
        // Preserve desired_state_version validation ahead of the authority
        // refusal: create_operation_and_emit validates explicit generations
        // after its node check. `auto` defers generation allocation to the
        // store INSERT and is not validated here.
        if meta.desired_state_version != DESIRED_GENERATION_AUTO {
            Self::desired_generation_from_meta(meta)?;
        }
        let mut candidates = vec![node_id.clone()];
        if let Some(effective_node_id) = effective_node_id {
            if effective_node_id != node_id.as_str() {
                let effective = NodeId::new(effective_node_id).map_err(|e| {
                    ControlPlaneServiceError::Internal(format!(
                        "invalid durable dispatch node id '{effective_node_id}': {e}"
                    ))
                })?;
                candidates.push(effective);
            }
        }
        for candidate in candidates {
            let core_managed = self
                .node_repo
                .get_authority_mode(&candidate)
                .await?
                .as_deref()
                == Some(AUTHORITY_MODE_CORE_MANAGED);
            if core_managed {
                return Err(ControlPlaneServiceError::Unsupported(format!(
                    "{operation} is unsupported in core-managed mode"
                )));
            }
        }
        Ok(())
    }

    async fn node_is_removed(&self, node_id: &NodeId) -> Result<bool, ControlPlaneServiceError> {
        let removed_at = sqlx::query_scalar::<_, Option<String>>(
            "SELECT removed_at FROM nodes WHERE node_id = ?",
        )
        .bind(node_id.as_str())
        .fetch_optional(self.node_repo.pool())
        .await
        .map_err(|e| ControlPlaneServiceError::Internal(format!("failed to check node: {}", e)))?;
        Ok(matches!(removed_at, Some(Some(_))))
    }

    fn node_not_found(node_id: &NodeId) -> ControlPlaneServiceError {
        ControlPlaneServiceError::ClusterApi {
            status: 404,
            code: "NODE_NOT_FOUND".into(),
            message: format!("node {} not found", node_id),
        }
    }

    fn node_removed_during_admission() -> ControlPlaneServiceError {
        ControlPlaneServiceError::ClusterApi {
            status: 404,
            code: "NODE_NOT_FOUND".into(),
            message: "node was removed while the operation was being admitted".into(),
        }
    }

    pub(crate) fn cluster_refusal(
        status: u16,
        code: &str,
        message: impl Into<String>,
    ) -> ControlPlaneServiceError {
        ControlPlaneServiceError::ClusterApi {
            status,
            code: code.into(),
            message: message.into(),
        }
    }

    /// Load a node that is not tombstoned. A missing or removed row is the
    /// typed `NODE_NOT_FOUND` contract refusal (404).
    pub(crate) async fn require_live_node(
        &self,
        node_id: &NodeId,
    ) -> Result<NodeLifecycleRow, ControlPlaneServiceError> {
        let row = self
            .node_repo
            .get_node_lifecycle(node_id)
            .await
            .map_err(|err| match err {
                chv_controlplane_store::StoreError::NotFound { .. } => {
                    Self::node_not_found(node_id)
                }
                other => other.into(),
            })?;
        if row.is_removed() {
            return Err(Self::node_not_found(node_id));
        }
        Ok(row)
    }

    /// D-CL3 reachability: a fresh observation with a heartbeat `<= 30 s` and
    /// no explicit `Unreachable` overlay. Missing evidence is unreachable
    /// (fail closed).
    fn node_is_reachable(row: &NodeLifecycleRow) -> bool {
        if !row.has_observation {
            return false;
        }
        if row.observed_state.eq_ignore_ascii_case("unreachable") {
            return false;
        }
        matches!(row.heartbeat_age_seconds, Some(age) if age <= 30)
    }

    /// Fail closed: a workload may still run unless both the desired state and
    /// the observed runtime say `Stopped`. Desired-Stopped with a stale
    /// `Running` observation still needs a stop intent, and desired-Running
    /// with a currently `Stopped` runtime must be pinned to Stopped before the
    /// node is removed.
    pub(crate) fn workload_may_run(row: &NodeWorkloadRow) -> bool {
        let desired_stopped = row
            .desired_power_state
            .as_deref()
            .is_some_and(|state| state.eq_ignore_ascii_case("stopped"));
        let observed_stopped = row.has_observation
            && row
                .runtime_status
                .as_deref()
                .is_some_and(|state| state.eq_ignore_ascii_case("stopped"));
        !(desired_stopped && observed_stopped)
    }

    /// Confirmed stop: the runtime observation says `Stopped`. Absence of an
    /// observation is not confirmation.
    fn workload_observed_stopped(row: &NodeWorkloadRow) -> bool {
        row.has_observation
            && row
                .runtime_status
                .as_deref()
                .is_some_and(|state| state.eq_ignore_ascii_case("stopped"))
    }

    /// Read the newest VMM power/lifecycle operation and classify it as
    /// Core teardown evidence. Observed guest state is intentionally absent
    /// from this decision: a guest-powered-off `--no-shutdown` VMM is still
    /// alive.
    ///
    /// A terminal-successful StopVm is only `Proven` when its generation is
    /// strictly newer than every start/power operation for the VM. Core
    /// accepts equal generations, so an equal-generation StartVm journaled
    /// before a direct-API StopVm can still reach the executor after
    /// teardown; that stop is not proof.
    async fn core_vmm_teardown_evidence(
        &self,
        vm_id: &str,
    ) -> Result<(CoreVmmTeardownEvidence, Option<VmTeardownOperation>), ControlPlaneServiceError>
    {
        let latest = self
            .operation_repo
            .latest_vm_teardown_operation(vm_id)
            .await?;
        let evidence = match latest.as_ref() {
            Some(operation) if operation.operation_type == "StopVm" => {
                let status = Self::core_operation_status(operation)?;
                if status == OperationStatus::Succeeded {
                    if self
                        .operation_repo
                        .vm_start_power_fenced_by_stop_generation(
                            vm_id,
                            operation.desired_generation,
                        )
                        .await?
                    {
                        CoreVmmTeardownEvidence::Proven
                    } else {
                        CoreVmmTeardownEvidence::Missing
                    }
                } else if status.is_active() {
                    let operation_id =
                        OperationId::new(operation.operation_id.clone()).map_err(|e| {
                            ControlPlaneServiceError::Internal(format!(
                                "StopVm operation for {vm_id} has invalid id: {e}"
                            ))
                        })?;
                    CoreVmmTeardownEvidence::StopInFlight(operation_id)
                } else {
                    CoreVmmTeardownEvidence::Missing
                }
            }
            _ => CoreVmmTeardownEvidence::Missing,
        };
        Ok((evidence, latest))
    }

    fn core_operation_status(
        operation: &VmTeardownOperation,
    ) -> Result<OperationStatus, ControlPlaneServiceError> {
        OperationStatus::from_str(&operation.status).map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "{} operation {} has invalid status {:?}: {e}",
                operation.operation_type, operation.operation_id, operation.status
            ))
        })
    }

    /// Whether a followed StopVm still describes the current VMM
    /// incarnation.
    ///
    /// The StopVm must still be the newest lifecycle operation. This is
    /// deliberately stricter than comparing against a baseline captured at
    /// re-accept time: replaying an already-terminal StopVm row after a
    /// later StartVm does not execute teardown again and therefore cannot
    /// prove the new incarnation is gone.
    ///
    /// Its generation must also be strictly newer than every start/power
    /// operation. A direct-API StopVm can carry the same generation as an
    /// earlier StartVm; Core accepts equal generations, so that stop cannot
    /// fence the delayed StartVm even though it is the newest row.
    async fn core_stop_proves_current_incarnation(
        &self,
        stop: &CoreStopOperation,
        latest: Option<&VmTeardownOperation>,
    ) -> Result<bool, ControlPlaneServiceError> {
        let Some(operation) = latest else {
            return Ok(false);
        };
        if !(operation.operation_id == stop.operation_id.as_str()
            && operation.journal_sequence == stop.journal_sequence
            && operation.operation_type == "StopVm"
            && operation.status == OperationStatus::Succeeded.as_str())
        {
            return Ok(false);
        }
        let fenced = self
            .operation_repo
            .vm_start_power_fenced_by_stop_generation(&stop.vm_id, operation.desired_generation)
            .await?;
        Ok(fenced)
    }

    /// Journal (or idempotently replay) one workload StopVm and return its
    /// operation id plus insertion sequence.
    ///
    /// Core-managed removal scopes the key to the removal and VM, then adds
    /// the newest start/power intent sequence. A retry of the same removal
    /// while that intent is unchanged reuses the same StopVm (including an
    /// in-flight one); a StartVm journaled after an earlier StopVm changes
    /// the key so a fresh StopVm must execute after it.
    ///
    /// The removal-scoped stop also uses `DESIRED_GENERATION_AUTO` rather
    /// than cloning the removal request's generation. Core accepts equal
    /// generations, so a delayed StartVm carrying the removal's caller-
    /// supplied generation would otherwise remain executable after teardown.
    /// Reserving at INSERT makes the stop strictly newer than every operation
    /// committed before it; a fixed-key replay returns that original reserved
    /// generation instead of allocating another one.
    pub(crate) async fn journal_workload_stop(
        &self,
        node_id: &NodeId,
        vm_id: &str,
        force: bool,
        meta: &proto::RequestMeta,
        removal_scope: Option<&OperationId>,
    ) -> Result<(OperationId, i64), ControlPlaneServiceError> {
        let mut stop_meta = meta.clone();
        if let Some(scope) = removal_scope {
            stop_meta.desired_state_version = DESIRED_GENERATION_AUTO.to_string();
            let mut scoped_operation_id = format!(
                "{}:{}:{}",
                scope,
                vm_id,
                if force { "force-stop" } else { "stop" }
            );
            if !force {
                let power_sequence = self
                    .operation_repo
                    .latest_vm_start_power_operation(vm_id)
                    .await?
                    .map_or(0, |operation| operation.journal_sequence);
                if power_sequence > 0 {
                    scoped_operation_id.push_str(&format!(":power-{power_sequence}"));
                }
            }
            stop_meta.operation_id = scoped_operation_id;
        } else {
            // Legacy callers keep the per-resource idempotency key: the
            // request operation id is empty and the key includes the VM
            // resource + force discriminator.
            stop_meta.operation_id = String::new();
        }
        let ack = self
            .stop_vm(
                proto::StopVmRequest {
                    meta: Some(stop_meta),
                    node_id: node_id.to_string(),
                    vm_id: vm_id.to_string(),
                    force,
                },
                None,
            )
            .await?;
        let result = ack.result.ok_or_else(|| {
            ControlPlaneServiceError::Internal(format!(
                "StopVm for {vm_id} was journaled without a result"
            ))
        })?;
        let operation_id = OperationId::new(result.operation_id).map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "StopVm for {vm_id} returned an invalid operation id: {e}"
            ))
        })?;
        let journal_sequence = self
            .operation_repo
            .operation_journal_sequence(&operation_id)
            .await?
            .ok_or_else(|| {
                ControlPlaneServiceError::Internal(format!(
                    "StopVm operation {operation_id} for {vm_id} disappeared after journaling"
                ))
            })?;
        Ok((operation_id, journal_sequence))
    }

    async fn fail_operation_with_code(
        &self,
        operation_id: &OperationId,
        code: &str,
        message: &str,
    ) -> Result<(), ControlPlaneServiceError> {
        self.operation_repo
            .update_status(&OperationStatusUpdateInput {
                operation_id: operation_id.clone(),
                status: OperationStatus::Failed,
                error_code: Some(code.into()),
                error_message: Some(message.into()),
                observed_generation: None,
                updated_by: None,
                updated_unix_ms: Self::now_ms(),
            })
            .await
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "failed to update operation status: {}",
                    e
                ))
            })?;
        let _ = self
            .event_repo
            .append(&EventAppendInput {
                occurred_unix_ms: Self::now_ms(),
                event_type: EventType::OperationFailed,
                severity: EventSeverity::Error,
                resource_kind: None,
                resource_id: None,
                node_id: None,
                operation_id: Some(operation_id.clone()),
                actor_id: None,
                requested_by: None,
                correlation_id: None,
                message: format!("operation failed ({}): {}", code, message),
                details: None,
            })
            .await;
        Ok(())
    }

    /// Guarded failure transition for a synchronous node-control row. Only an
    /// active row or a legacy retryable failure (anything except
    /// `Failed/NODE_REMOVED`) transitions, and exactly one `OperationFailed`
    /// event is appended for a real transition.
    pub(crate) async fn fail_node_control_operation(
        &self,
        operation_id: &OperationId,
        code: &str,
        message: &str,
    ) -> Result<bool, ControlPlaneServiceError> {
        let changed = self
            .operation_repo
            .fail_node_control_retryable(operation_id, code, message, None, Self::now_ms())
            .await?;
        if changed {
            self.append_node_control_failure_event(operation_id, code, message)
                .await?;
        }
        Ok(changed)
    }

    async fn append_node_control_failure_event(
        &self,
        operation_id: &OperationId,
        code: &str,
        message: &str,
    ) -> Result<(), ControlPlaneServiceError> {
        self.event_repo
            .append(&EventAppendInput {
                occurred_unix_ms: Self::now_ms(),
                event_type: EventType::OperationFailed,
                severity: EventSeverity::Error,
                resource_kind: None,
                resource_id: None,
                node_id: None,
                operation_id: Some(operation_id.clone()),
                actor_id: None,
                requested_by: None,
                correlation_id: None,
                message: format!("operation failed ({}): {}", code, message),
                details: None,
            })
            .await?;
        Ok(())
    }

    /// Create (or, for an auto-generation no-caller-id request, reuse) the
    /// operation row for one of the five synchronous node controls.
    ///
    /// The BFF/WebUI shape sends an empty `meta.operation_id` with
    /// `DESIRED_GENERATION_AUTO`, so the ordinary path mints a fresh key and
    /// row on every retry and leaves a stale `Pending`/legacy `Accepted`/
    /// `Failed` row orphaned. Under the node-control serialization lock this
    /// atomically reuses the newest retryable row for the same node/control
    /// (or inserts a fresh one when only strict terminal history exists).
    pub(crate) async fn create_operation_and_emit_node_control(
        &self,
        operation_type: &str,
        node_id: NodeId,
        resource_kind: ResourceKind,
        resource_id: Option<ResourceId>,
        meta: &proto::RequestMeta,
        idempotency_discriminator: Option<String>,
    ) -> Result<(OperationId, Generation, bool), ControlPlaneServiceError> {
        if meta.desired_state_version != DESIRED_GENERATION_AUTO {
            return self
                .create_operation_and_emit(
                    operation_type,
                    node_id,
                    resource_kind,
                    resource_id,
                    meta,
                    idempotency_discriminator,
                )
                .await;
        }

        self.require_node_admits_operation(operation_type, &node_id)
            .await?;
        let now = Self::now_ms();
        let resource_id_str = resource_id
            .as_ref()
            .map(|r| r.as_str())
            .unwrap_or("")
            .to_string();
        let operation_id = OperationId::new(format!(
            "{}-{}",
            operation_type,
            chv_common::gen_resource_id()
        ))
        .map_err(|e| ControlPlaneServiceError::Internal(format!("invalid operation_id: {}", e)))?;
        let caller_operation_id = meta.operation_id.trim();
        let caller_correlation_id = if caller_operation_id.is_empty() {
            None
        } else {
            Some(caller_operation_id.to_string())
        };
        let key = if caller_operation_id.is_empty() {
            let operation_type_for_key = operation_type.to_string();
            let node_for_key = node_id.to_string();
            let resource_for_key = resource_id_str;
            AutoOperationKey::PerGeneration(Box::new(move |generation| {
                match idempotency_discriminator {
                    Some(discriminator) => format!(
                        "{}:{}:{}:{}:{}",
                        operation_type_for_key,
                        node_for_key,
                        resource_for_key,
                        generation,
                        discriminator
                    ),
                    None => format!(
                        "{}:{}:{}:{}",
                        operation_type_for_key, node_for_key, resource_for_key, generation
                    ),
                }
            }))
        } else {
            AutoOperationKey::Fixed(format!("request:{caller_operation_id}"))
        };
        let input = AutoOperationCreateInput {
            operation_id,
            resource_kind,
            resource_id: resource_id.clone(),
            operation_type: operation_type.into(),
            status: OperationStatus::Pending,
            requested_by: Self::normalize_requested_by(meta),
            updated_by: None,
            observed_generation: None,
            correlation_id: caller_correlation_id.clone(),
            requested_unix_ms: now,
        };
        let (receipt, generation) = self
            .operation_repo
            .create_or_reuse_auto_node_control_operation(&input, key, node_id.as_str())
            .await
            .map_err(|err| match err {
                chv_controlplane_store::StoreError::NotFound { .. } => {
                    Self::node_not_found(&node_id)
                }
                other => other.into(),
            })?;
        if !receipt.created {
            let recorded_resource = receipt.resource_id.as_ref().map(ResourceId::as_str);
            let requested_resource = resource_id.as_ref().map(ResourceId::as_str);
            if receipt.operation_type != operation_type || recorded_resource != requested_resource {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "operation {} already exists for {} on resource {}, not this {} on resource {}",
                    receipt.operation_id,
                    receipt.operation_type,
                    recorded_resource.unwrap_or("<none>"),
                    operation_type,
                    requested_resource.unwrap_or("<none>"),
                )));
            }
        }
        self.event_repo
            .append(&EventAppendInput {
                occurred_unix_ms: now,
                event_type: EventType::OperationStarted,
                severity: EventSeverity::Info,
                resource_kind: Some(resource_kind),
                resource_id,
                node_id: Some(node_id),
                operation_id: Some(receipt.operation_id.clone()),
                actor_id: None,
                requested_by: Self::normalize_requested_by(meta),
                correlation_id: caller_correlation_id,
                message: format!("{} started", operation_type),
                details: None,
            })
            .await?;
        Ok((receipt.operation_id, generation, receipt.created))
    }

    async fn create_operation_and_emit(
        &self,
        operation_type: &str,
        node_id: NodeId,
        resource_kind: ResourceKind,
        resource_id: Option<ResourceId>,
        meta: &proto::RequestMeta,
        idempotency_discriminator: Option<String>,
    ) -> Result<(OperationId, Generation, bool), ControlPlaneServiceError> {
        self.create_operation_and_emit_with_correlation(
            operation_type,
            node_id,
            resource_kind,
            resource_id,
            meta,
            idempotency_discriminator,
            None,
        )
        .await
    }

    /// Same as [`Self::create_operation_and_emit`], but allows the caller to
    /// supply `operations.correlation_id` in the INSERT itself. The snapshot
    /// and clone family use it as their dispatch payload (`snapshot_name` /
    /// `source=`), and `MigrateVm` carries its source/dest/config token here.
    /// Writing it at INSERT time (rather than a post-hoc UPDATE)
    /// removes the failure window where an operation existed as `Pending`
    /// with a NULL correlation id: that state is never claimed or reaped, so
    /// a failed UPDATE could strand it forever.
    #[allow(clippy::too_many_arguments)]
    async fn create_operation_and_emit_with_correlation(
        &self,
        operation_type: &str,
        node_id: NodeId,
        resource_kind: ResourceKind,
        resource_id: Option<ResourceId>,
        meta: &proto::RequestMeta,
        idempotency_discriminator: Option<String>,
        correlation_id_override: Option<String>,
    ) -> Result<(OperationId, Generation, bool), ControlPlaneServiceError> {
        self.create_operation_and_emit_with_correlation_and_dispatch(
            operation_type,
            node_id,
            resource_kind,
            resource_id,
            meta,
            idempotency_discriminator,
            correlation_id_override,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
    }

    /// [`Self::create_operation_and_emit_with_correlation`] plus the durable
    /// dispatch target and atomic placement guard (#1081). Only a cross-node
    /// shareable `AttachVolume`/`DetachVolume` passes a dispatch target; only
    /// an attachment operation whose volume row existed at the accept check
    /// passes a placement snapshot. Every other operation keeps the legacy
    /// claim-time resolution and the statement-only admission path.
    ///
    /// `expected_generation` selects the specialized store insert for the
    /// Core-managed snapshot-delete and resize accept paths: it validates the
    /// caller-observed generation against the durable volume state and
    /// journals it alongside the operation. `replay_generation` is the durable
    /// dispatch/journal generation (`G`) resolved by a pre-validated replay;
    /// it must match the generation on the store receipt and is returned for
    /// the marker write, so a replay never persists a generation recomputed
    /// from its request.
    #[allow(clippy::too_many_arguments)]
    async fn create_operation_and_emit_with_correlation_and_dispatch(
        &self,
        operation_type: &str,
        node_id: NodeId,
        resource_kind: ResourceKind,
        resource_id: Option<ResourceId>,
        meta: &proto::RequestMeta,
        idempotency_discriminator: Option<String>,
        correlation_id_override: Option<String>,
        dispatch_node_id: Option<&str>,
        placement: Option<&VolumePlacementGuard>,
        expected_generation: Option<Generation>,
        idempotency_key_override: Option<String>,
        replay_generation: Option<Generation>,
        idempotency_key_prefix: Option<&str>,
    ) -> Result<(OperationId, Generation, bool), ControlPlaneServiceError> {
        self.create_operation_and_emit_with_correlation_and_dispatch_inner(
            operation_type,
            node_id,
            resource_kind,
            resource_id,
            meta,
            idempotency_discriminator,
            correlation_id_override,
            dispatch_node_id,
            placement,
            expected_generation,
            idempotency_key_override,
            replay_generation,
            idempotency_key_prefix,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn create_operation_and_emit_with_correlation_and_dispatch_inner(
        &self,
        operation_type: &str,
        node_id: NodeId,
        resource_kind: ResourceKind,
        resource_id: Option<ResourceId>,
        meta: &proto::RequestMeta,
        idempotency_discriminator: Option<String>,
        correlation_id_override: Option<String>,
        dispatch_node_id: Option<&str>,
        placement: Option<&VolumePlacementGuard>,
        expected_generation: Option<Generation>,
        idempotency_key_override: Option<String>,
        replay_generation: Option<Generation>,
        idempotency_key_prefix: Option<&str>,
        operation_id_override: Option<OperationId>,
    ) -> Result<(OperationId, Generation, bool), ControlPlaneServiceError> {
        // #1081: a cross-node shareable attach/detach dispatches to the VM's
        // node, so its admission and removed-node guard must be evaluated
        // against that durable target, not the request/volume-home node. A
        // removed or unknown dispatch node cannot accept new work even though
        // the volume's home node is still live. The atomic store-side
        // admission guard below uses the same node.
        let dispatch_node = dispatch_node_id
            .map(|id| {
                NodeId::new(id).map_err(|_| {
                    ControlPlaneServiceError::InvalidArgument(format!(
                        "invalid {operation_type} dispatch node id: {id}"
                    ))
                })
            })
            .transpose()?;
        let admission_node = dispatch_node.as_ref().unwrap_or(&node_id);
        self.require_node_admits_operation(operation_type, admission_node)
            .await?;
        let now = Self::now_ms();
        let resource_id_str = resource_id
            .as_ref()
            .map(|r| r.as_str())
            .unwrap_or("")
            .to_string();

        let operation_id = match operation_id_override {
            Some(operation_id) => operation_id,
            None => OperationId::new(format!(
                "{}-{}",
                operation_type,
                chv_common::gen_resource_id()
            ))
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!("invalid operation_id: {}", e))
            })?,
        };

        let caller_correlation_id = correlation_id_override.or_else(|| {
            if meta.operation_id.trim().is_empty() {
                None
            } else {
                Some(meta.operation_id.trim().to_string())
            }
        });

        // #972: `auto` defers the generation to the store's operation INSERT,
        // which reserves it from the durable sequence in the same
        // `BEGIN IMMEDIATE` transaction. An explicit decimal generation keeps
        // the historical behavior (callers that already hold a number).
        let (receipt, desired_generation) = if meta.desired_state_version == DESIRED_GENERATION_AUTO
        {
            let prefix_owned = idempotency_key_prefix.map(str::to_string);
            let decorate_key = |key: String| match prefix_owned.as_deref() {
                Some(prefix) => format!("{prefix}{key}"),
                None => key,
            };
            let key = if let Some(key) = idempotency_key_override {
                // A pre-resolved replay must re-enter the store through the
                // original key. In particular, an auto request without a
                // caller operation id cannot reconstruct its generation-derived
                // key after the fact. The override already carries any marker.
                AutoOperationKey::Fixed(key)
            } else if meta.operation_id.trim().is_empty() {
                let operation_type = operation_type.to_string();
                let node = node_id.to_string();
                let resource = resource_id_str;
                AutoOperationKey::PerGeneration(Box::new(move |generation| {
                    let key = match idempotency_discriminator {
                        Some(discriminator) => format!(
                            "{}:{}:{}:{}:{}",
                            operation_type, node, resource, generation, discriminator
                        ),
                        None => format!("{}:{}:{}:{}", operation_type, node, resource, generation),
                    };
                    match prefix_owned.as_deref() {
                        Some(prefix) => format!("{prefix}{key}"),
                        None => key,
                    }
                }))
            } else {
                AutoOperationKey::Fixed(decorate_key(format!(
                    "request:{}",
                    meta.operation_id.trim()
                )))
            };
            let input = AutoOperationCreateInput {
                operation_id,
                resource_kind,
                resource_id: resource_id.clone(),
                operation_type: operation_type.into(),
                status: OperationStatus::Pending,
                requested_by: Self::normalize_requested_by(meta),
                updated_by: None,
                observed_generation: None,
                correlation_id: caller_correlation_id.clone(),
                requested_unix_ms: now,
            };
            // Cleanup operations are the one class allowed to reference a
            // tombstoned node (stop/delete of a retained VM). They are
            // completed synchronously by the caller and never dispatched.
            // Every other operation is admitted only while the node is
            // live, atomically with the journal INSERT.
            let result = if matches!(
                operation_type,
                "AttachIsoMedia" | "DetachIsoMedia" | "UpdateBootOrder"
            ) {
                // Every fresh media/boot-order accept goes through the
                // dedicated generation/stopped-state-fenced helper, including
                // the legacy absent/zero expected_generation path, so the
                // durable VM state and stopped gate are revalidated inside
                // the same BEGIN IMMEDIATE transaction as the operation insert.
                let subject_id = resource_id.as_ref().ok_or_else(|| {
                    ControlPlaneServiceError::Internal(
                        "ISO media/boot-order requires a vm subject".into(),
                    )
                })?;
                self.operation_repo
                    .create_or_get_auto_generation_for_media_boot(
                        &input,
                        key,
                        admission_node.as_str(),
                        subject_id,
                        expected_generation,
                    )
                    .await
            } else if let Some(expected_generation) = expected_generation {
                let subject_id = resource_id.as_ref().ok_or_else(|| {
                    let (subject, kind) = match operation_type {
                        "DeleteVolumeSnapshot" => ("snapshot delete", "volume"),
                        "ResizeVolume" => ("volume resize", "volume"),
                        "RestoreVolume" => ("volume restore", "volume"),
                        "RestoreSnapshot" => ("vm snapshot restore", "vm"),
                        _ => ("generation-fenced operation", "subject"),
                    };
                    ControlPlaneServiceError::Internal(format!(
                        "{subject} requires a {kind} subject"
                    ))
                })?;
                match operation_type {
                    "DeleteVolumeSnapshot" => {
                        self.operation_repo
                            .create_or_get_auto_generation_for_delete_volume_snapshot(
                                &input,
                                key,
                                admission_node.as_str(),
                                subject_id,
                                expected_generation,
                            )
                            .await
                    }
                    "ResizeVolume" => {
                        self.operation_repo
                            .create_or_get_auto_generation_for_resize_volume(
                                &input,
                                key,
                                admission_node.as_str(),
                                subject_id,
                                expected_generation,
                            )
                            .await
                    }
                    "RestoreVolume" => {
                        self.operation_repo
                            .create_or_get_auto_generation_for_restore_volume(
                                &input,
                                key,
                                admission_node.as_str(),
                                subject_id,
                                expected_generation,
                            )
                            .await
                    }
                    "RestoreSnapshot" => {
                        self.operation_repo
                            .create_or_get_auto_generation_for_restore_snapshot(
                                &input,
                                key,
                                admission_node.as_str(),
                                subject_id,
                                expected_generation,
                            )
                            .await
                    }
                    other => Err(chv_controlplane_store::StoreError::InvalidConfiguration {
                        reason: format!(
                            "expected_generation supplied for unsupported operation type {other}"
                        ),
                    }),
                }
            } else if Self::operation_allows_removed_node(operation_type) {
                self.operation_repo
                    .create_or_get_auto_generation(&input, key)
                    .await
            } else if let Some(placement) = placement {
                self.operation_repo
                    .create_or_get_auto_generation_for_volume_attachment(
                        &input,
                        key,
                        admission_node.as_str(),
                        dispatch_node_id,
                        placement,
                    )
                    .await
            } else if let Some(dispatch_node) = dispatch_node.as_ref() {
                self.operation_repo
                    .create_or_get_auto_generation_for_node_and_dispatch(
                        &input,
                        key,
                        admission_node.as_str(),
                        dispatch_node.as_str(),
                    )
                    .await
            } else {
                self.operation_repo
                    .create_or_get_auto_generation_for_node(&input, key, admission_node.as_str())
                    .await
            };
            result.map_err(|err| match err {
                chv_controlplane_store::StoreError::NotFound { .. } => {
                    Self::node_not_found(admission_node)
                }
                other => other.into(),
            })?
        } else {
            let desired_generation = Self::desired_generation_from_meta(meta)?;
            let decorate_key = |key: String| match idempotency_key_prefix {
                Some(prefix) => format!("{prefix}{key}"),
                None => key,
            };
            let idempotency_key = if let Some(key) = idempotency_key_override {
                key
            } else if meta.operation_id.trim().is_empty() {
                let generation = desired_generation.to_string();
                decorate_key(match idempotency_discriminator {
                    Some(discriminator) => format!(
                        "{}:{}:{}:{}:{}",
                        operation_type, node_id, resource_id_str, generation, discriminator
                    ),
                    None => format!(
                        "{}:{}:{}:{}",
                        operation_type, node_id, resource_id_str, generation
                    ),
                })
            } else {
                decorate_key(format!("request:{}", meta.operation_id.trim()))
            };
            let create_input = OperationCreateInput {
                operation_id,
                idempotency_key,
                resource_kind,
                resource_id: resource_id.clone(),
                operation_type: operation_type.into(),
                status: OperationStatus::Pending,
                requested_by: Self::normalize_requested_by(meta),
                updated_by: None,
                desired_generation: Some(desired_generation),
                observed_generation: None,
                correlation_id: caller_correlation_id.clone(),
                requested_unix_ms: now,
            };
            let receipt = if let Some(expected_generation) = expected_generation {
                let subject_id = resource_id.as_ref().ok_or_else(|| {
                    let (subject, kind) = match operation_type {
                        "DeleteVolumeSnapshot" => ("snapshot delete", "volume"),
                        "ResizeVolume" => ("volume resize", "volume"),
                        "RestoreVolume" => ("volume restore", "volume"),
                        "RestoreSnapshot" => ("vm snapshot restore", "vm"),
                        _ => ("generation-fenced operation", "subject"),
                    };
                    ControlPlaneServiceError::Internal(format!(
                        "{subject} requires a {kind} subject"
                    ))
                })?;
                match operation_type {
                    "DeleteVolumeSnapshot" => {
                        self.operation_repo
                            .create_or_get_for_delete_volume_snapshot(
                                &create_input,
                                admission_node.as_str(),
                                subject_id,
                                expected_generation,
                            )
                            .await
                    }
                    "ResizeVolume" => {
                        self.operation_repo
                            .create_or_get_for_resize_volume(
                                &create_input,
                                admission_node.as_str(),
                                subject_id,
                                expected_generation,
                            )
                            .await
                    }
                    "RestoreVolume" => {
                        self.operation_repo
                            .create_or_get_for_restore_volume(
                                &create_input,
                                admission_node.as_str(),
                                subject_id,
                                expected_generation,
                            )
                            .await
                    }
                    "RestoreSnapshot" => {
                        self.operation_repo
                            .create_or_get_for_restore_snapshot(
                                &create_input,
                                admission_node.as_str(),
                                subject_id,
                                expected_generation,
                            )
                            .await
                    }
                    other => Err(chv_controlplane_store::StoreError::InvalidConfiguration {
                        reason: format!(
                            "expected_generation supplied for unsupported operation type {other}"
                        ),
                    }),
                }
            } else if Self::operation_allows_removed_node(operation_type) {
                self.operation_repo.create_or_get(&create_input).await
            } else if let Some(placement) = placement {
                self.operation_repo
                    .create_or_get_for_volume_attachment(
                        &create_input,
                        admission_node.as_str(),
                        dispatch_node_id,
                        placement,
                    )
                    .await
            } else if let Some(dispatch_node) = dispatch_node.as_ref() {
                self.operation_repo
                    .create_or_get_for_node_and_dispatch(
                        &create_input,
                        admission_node.as_str(),
                        dispatch_node.as_str(),
                    )
                    .await
            } else {
                self.operation_repo
                    .create_or_get_for_node(&create_input, admission_node.as_str())
                    .await
            }
            .map_err(|err| match err {
                chv_controlplane_store::StoreError::NotFound { .. } => {
                    Self::node_not_found(admission_node)
                }
                other => other.into(),
            })?;
            (receipt, desired_generation)
        };

        // A caller-supplied `meta.operation_id` becomes a type-agnostic
        // `request:<id>` key, so an idempotency-key replay alone does not
        // prove the request is the same RPC on the same resource. Refuse a
        // mismatch here, before any backfill/intent/marker/accept write for
        // this request: otherwise (for example) a `CloneVolume` replaying a
        // live `SnapshotVolume` id would run clone persistence against the
        // snapshot's operation and terminalise it on its own Conflict.
        //
        // The per-RPC guards (snapshot-family name check, MigrateVm config
        // check) remain and add finer checks; this is the type/resource floor
        // for every RPC. The receipt read carries the journaled type/resource,
        // so no second connection is needed.
        if !receipt.created {
            let recorded_resource = receipt.resource_id.as_ref().map(ResourceId::as_str);
            let requested_resource = resource_id.as_ref().map(ResourceId::as_str);
            if receipt.operation_type != operation_type || recorded_resource != requested_resource {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "operation {} already exists for {} on resource {}, not this {} on resource {}",
                    receipt.operation_id,
                    receipt.operation_type,
                    recorded_resource.unwrap_or("<none>"),
                    operation_type,
                    requested_resource.unwrap_or("<none>"),
                )));
            }
        }

        // A recognized replay must return the generation read from the durable
        // journal, not a value recomputed from the retried request. The
        // lifecycle replay lookup and the specialized store entry point reject
        // a mismatched explicit G before this point; this is the final
        // defence for the auto/fixed-key path and makes the return value
        // authoritative for the marker write that follows.
        let desired_generation = match replay_generation {
            Some(recorded) if receipt.created => {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "operation {} replay with durable desired_generation {recorded} attempted \
                     to create a new operation",
                    receipt.operation_id
                )));
            }
            Some(recorded) if recorded != desired_generation => {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "operation {} was journaled with desired_generation {recorded}, not \
                     {desired_generation}; a replay must repeat the original dispatch generation",
                    receipt.operation_id
                )));
            }
            Some(recorded) => recorded,
            None => desired_generation,
        };

        self.event_repo
            .append(&EventAppendInput {
                occurred_unix_ms: now,
                event_type: EventType::OperationStarted,
                severity: EventSeverity::Info,
                resource_kind: Some(resource_kind),
                resource_id,
                node_id: Some(node_id),
                operation_id: Some(receipt.operation_id.clone()),
                actor_id: None,
                requested_by: Self::normalize_requested_by(meta),
                correlation_id: caller_correlation_id,
                message: format!("{} started", operation_type),
                details: None,
            })
            .await?;

        Ok((receipt.operation_id, desired_generation, receipt.created))
    }

    /// Refuse a replay of a caller-supplied operation id when its journaled
    /// request does not match this snapshot-family accept.
    ///
    /// `meta.operation_id` becomes a type-agnostic `request:<id>` idempotency
    /// key, so without this guard a replay could name an operation journaled
    /// by another RPC, volume, or snapshot payload. The same-owner marker
    /// rewrite would then persist a name the terminal clear (derived from the
    /// original `correlation_id`) can never match, stranding the marker.
    ///
    /// A NULL `correlation_id` is the documented pre-E04 legacy row and stays
    /// backfillable, but the caller key does not bind the name: `request:<id>`
    /// carries no `snapshot_name=` discriminator. The volume marker does prove
    /// the name when it is owned by this operation, so a NULL-correlation
    /// replay is backfilled only when the marker records the same name for
    /// this operation id or records no name at all. Otherwise the replay is
    /// refused, because backfilling it would rewrite the same-owner marker to
    /// a name the terminal clear can never match. Status is deliberately not
    /// checked so retryable `Failed` accepts still re-accept.
    async fn ensure_snapshot_replay_matches(
        &self,
        operation_id: &OperationId,
        created: bool,
        expected_operation_type: &str,
        volume_id: &ResourceId,
        snapshot_name: &str,
    ) -> Result<(), ControlPlaneServiceError> {
        if created {
            return Ok(());
        }
        let (operation_type, resource_id, correlation_id): (
            String,
            Option<String>,
            Option<String>,
        ) = sqlx::query_as(
            "SELECT operation_type, resource_id, correlation_id \
             FROM operations WHERE operation_id = ?",
        )
        .bind(operation_id.as_str())
        .fetch_one(self.operation_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read replayed {expected_operation_type} operation {operation_id}: {e}"
            ))
        })?;
        if operation_type != expected_operation_type
            || resource_id.as_deref() != Some(volume_id.as_str())
        {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} already exists for {}{}, not this {} on volume {}",
                operation_id,
                operation_type,
                resource_id
                    .as_deref()
                    .map(|id| format!(" {id}"))
                    .unwrap_or_default(),
                expected_operation_type,
                volume_id
            )));
        }
        if let Some(correlation_id) = correlation_id.as_deref() {
            let recorded = snapshot_name_from_correlation(Some(correlation_id));
            if recorded != Some(snapshot_name) {
                return Err(Self::snapshot_replay_name_conflict(
                    operation_id,
                    expected_operation_type,
                    volume_id,
                    recorded.unwrap_or(correlation_id),
                    snapshot_name,
                ));
            }
            return Ok(());
        }
        // The operation row cannot prove the name, but a marker owned by this
        // operation can. Fail closed when it does; a marker with a NULL name, a
        // different owner, or no marker row keeps the legacy backfill path (the
        // per-volume serialisation and marker-ownership rules still apply).
        let marker: Option<(Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT snapshot_name, snapshot_operation_id \
             FROM volume_desired_state WHERE volume_id = ?",
        )
        .bind(volume_id.as_str())
        .fetch_optional(self.operation_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read the volume marker for replayed {expected_operation_type} \
                 operation {operation_id}: {e}"
            ))
        })?;
        if let Some((Some(recorded_name), Some(owner))) = marker {
            if owner == operation_id.as_str() {
                let recorded = snapshot_name_from_correlation(Some(&recorded_name))
                    .unwrap_or(recorded_name.as_str());
                if recorded != snapshot_name {
                    return Err(Self::snapshot_replay_name_conflict(
                        operation_id,
                        expected_operation_type,
                        volume_id,
                        recorded,
                        snapshot_name,
                    ));
                }
            }
        }
        Ok(())
    }

    fn snapshot_replay_name_conflict(
        operation_id: &OperationId,
        operation_type: &str,
        volume_id: &ResourceId,
        recorded: &str,
        requested: &str,
    ) -> ControlPlaneServiceError {
        ControlPlaneServiceError::Conflict(format!(
            "operation {} already exists for {} on volume {} with snapshot_name '{}', not '{}'",
            operation_id, operation_type, volume_id, recorded, requested
        ))
    }

    /// Backfill a pre-fix dispatch payload onto a replayed operation (#933).
    ///
    /// Before the E04 payload fix the snapshot/clone accepts wrote the name or
    /// source only into the idempotency discriminator, so
    /// `operations.correlation_id` stayed NULL. A retry with the same key then
    /// replayed the row and dispatched the empty value again. The dispatch
    /// payload is a function of the same discriminator, so filling a NULL
    /// column cannot change what this key means.
    ///
    /// Deliberately NULL-only. A non-NULL value is either the correct payload
    /// or a caller-supplied `meta.operation_id` from the pre-fix fallback; in
    /// the latter case a same-key replay can carry a *different* request, so
    /// overwriting would silently redirect the operation. That is the same
    /// hazard `MigrateVm`'s replay guard rejects, and this helper is not used
    /// there. [`Self::ensure_snapshot_replay_matches`] runs first and refuses
    /// a NULL-correlation snapshot replay that a same-owner marker proves
    /// carries a different name, so the backfill can only write the value the
    /// marker already records (or the one for a name-less legacy marker).
    ///
    /// Called before the accept, so a dispatcher that already claimed the row
    /// may still read the NULL value and fail as it did before. That is the
    /// pre-existing behavior, not a new failure mode; the backfill only makes
    /// the next replay dispatchable.
    async fn backfill_dispatch_payload(
        &self,
        operation_id: &OperationId,
        created: bool,
        payload: &str,
    ) -> Result<(), ControlPlaneServiceError> {
        if created {
            return Ok(());
        }
        sqlx::query(
            "UPDATE operations SET correlation_id = ? \
             WHERE operation_id = ? AND correlation_id IS NULL",
        )
        .bind(payload)
        .bind(operation_id.as_str())
        .execute(self.operation_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to backfill correlation_id on operation {}: {}",
                operation_id, e
            ))
        })?;
        Ok(())
    }

    async fn accept_operation(
        &self,
        operation_id: &OperationId,
    ) -> Result<bool, ControlPlaneServiceError> {
        // A tombstone may have failed this operation between INSERT and
        // acceptance. The guarded transition keeps `Failed/NODE_REMOVED`
        // terminal; an already-accepted replay stays accepted.
        self.operation_repo
            .accept_if_pending(operation_id, Self::now_ms())
            .await
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "failed to update operation status: {}",
                    e
                ))
            })
    }

    /// [`Self::accept_operation`] coupled to the request's audit row (#706).
    ///
    /// The guard UPDATE and the enqueue share one transaction. The coupling
    /// is marked only when this call transitioned the row and enqueued the
    /// evidence; a pure accepted replay leaves the ticket uncommitted so the
    /// direct path records that request (and never logs a false "missing
    /// outbox row" error, nor loses the evidence if the outbox check fails).
    async fn accept_operation_adopted(
        &self,
        operation_id: &OperationId,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<bool, ControlPlaneServiceError> {
        let acceptance = self
            .operation_repo
            .accept_if_pending_adopted(
                operation_id,
                Self::now_ms(),
                audit.map(AdoptedAudit::insert),
            )
            .await
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "failed to update operation status: {}",
                    e
                ))
            })?;
        if acceptance.enqueued {
            if let Some(audit) = audit {
                audit.mark_committed();
            }
        }
        Ok(acceptance.accepted)
    }

    async fn operation_failed_with_code(
        &self,
        operation_id: &OperationId,
        code: &str,
    ) -> Result<bool, ControlPlaneServiceError> {
        let outcome = self.operation_repo.operation_outcome(operation_id).await?;
        Ok(matches!(
            outcome,
            Some((ref status, Some(ref error_code)))
                if status == "Failed" && error_code == code
        ))
    }

    async fn operation_succeeded(
        &self,
        operation_id: &OperationId,
    ) -> Result<bool, ControlPlaneServiceError> {
        let outcome = self.operation_repo.operation_outcome(operation_id).await?;
        Ok(matches!(
            outcome,
            Some((ref status, _)) if status == "Succeeded"
        ))
    }

    /// True when a cleanup operation carries a failure that a later
    /// successful persistence/retry can truthfully supersede. Other terminal
    /// outcomes (agent rejection, cancellation) are left untouched.
    async fn cleanup_needs_completion(
        &self,
        operation_id: &OperationId,
    ) -> Result<bool, ControlPlaneServiceError> {
        let outcome = self.operation_repo.operation_outcome(operation_id).await?;
        Ok(matches!(
            outcome,
            Some((ref status, Some(ref code)))
                if status == "Failed"
                    && (code == "NODE_REMOVED" || code == "INTENT_PERSISTENCE_FAILED")
        ))
    }

    /// True when an admission path failed because a node removal committed
    /// while the cleanup operation was being journaled/accepted. Only the
    /// cleanup races synthesize `NODE_NOT_FOUND` after journaling; callers
    /// use this to fall back to control-plane-only completion.
    fn is_removal_race(err: &ControlPlaneServiceError) -> bool {
        matches!(
            err,
            ControlPlaneServiceError::ClusterApi { code, .. } if code == "NODE_NOT_FOUND"
        )
    }

    /// Failure transition for a non-authoritative writer.
    ///
    /// A persist-intent or accept-transition failure never owns the terminal
    /// outcome: node removal may already have committed `Failed/NODE_REMOVED`,
    /// or an earlier persistence attempt may have recorded
    /// `INTENT_PERSISTENCE_FAILED` (which must stay retryable so a later
    /// successful persistence can still complete the cleanup). Never overwrite
    /// either. Only an active row is terminalised; the guarded write and its
    /// snapshot-marker clear commit in one transaction (#988/#994).
    async fn fail_operation_if_active(
        &self,
        operation_id: &OperationId,
        original_error: &ControlPlaneServiceError,
    ) -> Result<(), ControlPlaneServiceError> {
        let input = OperationStatusUpdateInput {
            operation_id: operation_id.clone(),
            status: OperationStatus::Failed,
            error_code: Some("INTENT_PERSISTENCE_FAILED".into()),
            error_message: Some(original_error.to_string()),
            observed_generation: None,
            updated_by: None,
            updated_unix_ms: Self::now_ms(),
        };
        // #988 round 2: the terminal status write and the snapshot-marker
        // clear commit in one transaction. The operation row (created before
        // the intent write) supplies the type, volume, owning operation id and
        // name the CAS needs, so a `Pending`/`Accepted` row can never be left
        // behind holding a live marker that migration preflight refuses on.
        let completion = self
            .operation_repo
            .complete_terminal_and_clear_snapshot_intent_for_operation(
                &input,
                TerminalStatusGuard::ActiveOnly,
            )
            .await?;
        if !completion.status_applied {
            // The recorded terminal outcome (node removal or an earlier
            // cleanup completion) stands; do not append a contradictory
            // failure event.
            return Ok(());
        }
        if completion.snapshot_intent == SnapshotIntentClear::MissingSnapshotName {
            tracing::warn!(
                operation_id = %operation_id.as_str(),
                "terminal volume snapshot operation has no snapshot name; leaving snapshot_op in place (fail-closed)"
            );
        }

        self.event_repo
            .append(&EventAppendInput {
                occurred_unix_ms: Self::now_ms(),
                event_type: EventType::OperationFailed,
                severity: EventSeverity::Error,
                resource_kind: None,
                resource_id: None,
                node_id: None,
                operation_id: Some(operation_id.clone()),
                actor_id: None,
                requested_by: None,
                correlation_id: None,
                message: format!("operation failed: {}", original_error),
                details: None,
            })
            .await?;

        Ok(())
    }

    /// Persist an intent write for an adopted request
    /// (#706): the coupling's committed flag is flipped as soon as the
    /// store call returns `Ok` — i.e. the intent and its outbox row
    /// committed — and *before* the separate `Accepted` status update, so
    /// a later status failure cannot make the adapter re-insert evidence
    /// the outbox already holds.
    ///
    /// `pub(crate)` so the admission tests can drive the failure arms with a
    /// persist closure that simulates a concurrent writer.
    pub(crate) async fn persist_intent_and_accept_adopted<F, Fut, E>(
        &self,
        operation_id: &OperationId,
        audit: Option<&AdoptedAudit<'_>>,
        persist: F,
    ) -> Result<(), ControlPlaneServiceError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<(), E>>,
        E: Into<ControlPlaneServiceError>,
    {
        self.persist_intent_and_accept_adopted_inner(operation_id, audit, false, persist)
            .await
            .map(|_| ())
    }

    /// [`Self::persist_intent_and_accept_adopted`] for a store call that may
    /// legitimately write nothing (an idempotent replay). The closure reports
    /// whether it actually wrote; the ticket is marked committed only in that
    /// case, so a replay that materialized state after an earlier crash stays
    /// coupled while a pure no-op replay falls through to the adapter's
    /// direct audit row.
    ///
    /// `pub(crate)` for the same admission-test reason as
    /// [`Self::persist_intent_and_accept_adopted`].
    pub(crate) async fn persist_intent_and_accept_adopted_when_written<F, Fut>(
        &self,
        operation_id: &OperationId,
        audit: Option<&AdoptedAudit<'_>>,
        persist: F,
    ) -> Result<(), ControlPlaneServiceError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<bool, SnapshotIntentPersistError>>,
    {
        if self
            .operation_failed_with_code(operation_id, "NODE_REMOVED")
            .await?
        {
            return Err(Self::node_removed_during_admission());
        }
        match persist().await {
            Ok(written) => {
                if written {
                    if let Some(audit) = audit {
                        audit.mark_committed();
                    }
                }
                // #988 round 2 (medium 3): an `Accepted` transition error must
                // not leave a Pending row holding the marker the intent write
                // just committed. Route it through the same terminal-failure
                // cleanup, which now writes the status and clears the marker
                // atomically.
                //
                // Round 3: use the ACTIVE-ONLY cleanup. Node removal can
                // commit a terminal `Failed/NODE_REMOVED` between the intent
                // write and this transition; an unconditional failure write
                // would overwrite that authoritative outcome. The original
                // accept error is what the caller sees regardless of whether
                // a concurrent terminal writer already won.
                let accepted = match self.accept_operation(operation_id).await {
                    Ok(accepted) => accepted,
                    Err(e) => {
                        if let Err(cleanup) = self.fail_operation_if_active(operation_id, &e).await
                        {
                            tracing::warn!(
                                operation_id = %operation_id.as_str(),
                                error = %cleanup,
                                "failed to terminalise an operation after its accept transition failed"
                            );
                        }
                        return Err(e);
                    }
                };
                if !accepted
                    && self
                        .operation_failed_with_code(operation_id, "NODE_REMOVED")
                        .await?
                {
                    return Err(Self::node_removed_during_admission());
                }
                Ok(())
            }
            Err(SnapshotIntentPersistError::NameMismatch(message)) => {
                // #993: the atomic store binding refused a replay whose marker
                // name diverges from the operation's recorded correlation name.
                // The shared operation is already accepted and this request is
                // merely a mismatched replay, so it must not be terminalised,
                // must not have its marker cleared, and must not commit (or
                // enqueue) the adopted audit ticket. Return the same outward
                // Conflict the API surfaced before the refusal was split out of
                // `StoreError::Conflict`.
                Err(ControlPlaneServiceError::Conflict(message))
            }
            Err(SnapshotIntentPersistError::Other(err)) => {
                // A persist failure is never the authoritative terminal
                // outcome: node removal may have committed `Failed/NODE_REMOVED`
                // while this write was in flight (#994). Only the active row is
                // terminalised; the marker clear is part of that guarded write.
                self.fail_operation_if_active(operation_id, &err).await?;
                Err(err)
            }
        }
    }

    /// [`Self::persist_intent_and_accept_adopted`] for cleanup-class
    /// operations (`StopVm`/`ForceStopVm`/`DeleteVm`). The requested intent
    /// must be persisted even when removal already terminalized the row:
    /// the control-plane completion that follows is truthful only if the
    /// desired power state actually moved to `Stopped`/`Deleted`.
    /// Returns `true` when the operation was accepted for agent dispatch.
    /// `false` means it was already terminal (an idempotent replay or a
    /// removal/persistence outcome); callers decide whether to complete it in
    /// the control plane.
    pub(crate) async fn persist_cleanup_intent_and_accept_adopted<F, Fut, E>(
        &self,
        operation_id: &OperationId,
        audit: Option<&AdoptedAudit<'_>>,
        persist: F,
    ) -> Result<bool, ControlPlaneServiceError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<(), E>>,
        E: Into<ControlPlaneServiceError>,
    {
        self.persist_intent_and_accept_adopted_inner(operation_id, audit, true, persist)
            .await
    }

    async fn persist_intent_and_accept_adopted_inner<F, Fut, E>(
        &self,
        operation_id: &OperationId,
        audit: Option<&AdoptedAudit<'_>>,
        persist_when_removed: bool,
        persist: F,
    ) -> Result<bool, ControlPlaneServiceError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<(), E>>,
        E: Into<ControlPlaneServiceError>,
    {
        // A retry of a non-cleanup operation that node removal already
        // terminalized must not rewrite the intent before failing. The
        // tombstone is durable and the operation can never dispatch.
        if !persist_when_removed
            && self
                .operation_failed_with_code(operation_id, "NODE_REMOVED")
                .await?
        {
            return Err(Self::node_removed_during_admission());
        }
        match persist().await {
            Ok(()) => {
                if let Some(audit) = audit {
                    audit.mark_committed();
                }
                // #988 round 2 (medium 3): see
                // `persist_intent_and_accept_adopted_when_written`. A guarded
                // `Accepted` failure must still terminalise the row and clear
                // the marker its intent write committed.
                //
                // Round 3: the cleanup is ACTIVE-ONLY so a concurrent node
                // removal (`Failed/NODE_REMOVED`) committed between the intent
                // write and this transition is never overwritten. The accept
                // error returned to the caller is unchanged.
                let accepted = match self.accept_operation(operation_id).await {
                    Ok(accepted) => accepted,
                    Err(e) => {
                        if let Err(cleanup) = self.fail_operation_if_active(operation_id, &e).await
                        {
                            tracing::warn!(
                                operation_id = %operation_id.as_str(),
                                error = %cleanup,
                                "failed to terminalise an operation after its accept transition failed"
                            );
                        }
                        return Err(e);
                    }
                };
                if !accepted
                    && self
                        .operation_failed_with_code(operation_id, "NODE_REMOVED")
                        .await?
                {
                    // A tombstone can terminalize the row between the guarded
                    // INSERT and this transition. Never report success for an
                    // operation the node removal already failed; a replay of
                    // any other recorded terminal state keeps its outcome.
                    return Err(Self::node_removed_during_admission());
                }
                Ok(accepted)
            }
            Err(e) => {
                let err = e.into();
                // #994: a persist failure is never the authoritative terminal
                // outcome, for a cleanup operation or any other class. Node
                // removal can commit `Failed/NODE_REMOVED` while this write is
                // in flight; an unconditional failure would mask that cause and
                // its `completed_at`. Active-only still terminalises a live row
                // (and clears its marker) and keeps a cleanup operation
                // retryable.
                self.fail_operation_if_active(operation_id, &err).await?;
                Err(err)
            }
        }
    }

    /// Persist a cleanup intent for a tombstoned node and complete the
    /// operation in the control plane. There is no agent to dispatch to: the
    /// removal workflow already confirmed the VM stopped before tombstoning.
    async fn persist_intent_and_succeed_adopted<F, Fut, E>(
        &self,
        operation_id: &OperationId,
        audit: Option<&AdoptedAudit<'_>>,
        persist: F,
    ) -> Result<(), ControlPlaneServiceError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<(), E>>,
        E: Into<ControlPlaneServiceError>,
    {
        match persist().await {
            Ok(()) => {
                if let Some(audit) = audit {
                    audit.mark_committed();
                }
                let completed = self
                    .operation_repo
                    .complete_cleanup_succeeded(operation_id, None, Self::now_ms())
                    .await?;
                if !completed && !self.operation_succeeded(operation_id).await? {
                    return Err(ControlPlaneServiceError::Internal(format!(
                        "cleanup could not terminalize operation {operation_id}"
                    )));
                }
                Ok(())
            }
            Err(e) => {
                let err = e.into();
                self.fail_operation_if_active(operation_id, &err).await?;
                Err(err)
            }
        }
    }

    /// Persist the intent of a synchronous control-plane-only node control,
    /// apply its required follow-up state write (the membership projection),
    /// and only then terminalize the operation `Succeeded`.
    ///
    /// No row is accepted for agent dispatch: the operation stays `Pending`
    /// while the state writes run, so a crash cannot leave a claimable
    /// `Accepted` row that the orchestrator would later fail as
    /// `DISPATCH_FAILED`. A persistence or follow-up failure terminalizes an
    /// active row/legacy retryable row truthfully; a legacy retryable `Failed`
    /// row is superseded only after the retried CP mutation and audit commit
    /// succeed. After the required writes and audit commit succeed, every
    /// stale retryable sibling row for the same node/control is reconciled so
    /// fresh-id retries cannot leave an orphaned `Pending`/legacy row behind.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn persist_intent_and_succeed_node_control_adopted<F, Fut, E, G, GFut, GE>(
        &self,
        operation_type: &str,
        node_id: &NodeId,
        operation_id: &OperationId,
        audit: Option<&AdoptedAudit<'_>>,
        persist: F,
        apply_required_state: G,
    ) -> Result<(), ControlPlaneServiceError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<(), E>>,
        E: Into<ControlPlaneServiceError>,
        G: FnOnce() -> GFut,
        GFut: std::future::Future<Output = Result<(), GE>>,
        GE: Into<ControlPlaneServiceError>,
    {
        if self
            .operation_failed_with_code(operation_id, "NODE_REMOVED")
            .await?
        {
            return Err(Self::node_removed_during_admission());
        }
        match persist().await {
            Ok(()) => {
                if let Some(audit) = audit {
                    audit.mark_committed();
                }
                if let Err(e) = apply_required_state().await {
                    let err = e.into();
                    self.fail_node_control_operation(
                        operation_id,
                        "INTENT_PERSISTENCE_FAILED",
                        &err.to_string(),
                    )
                    .await?;
                    if self
                        .operation_failed_with_code(operation_id, "NODE_REMOVED")
                        .await?
                    {
                        return Err(Self::node_removed_during_admission());
                    }
                    return Err(err);
                }
                self.complete_node_control_after_applied_state(
                    operation_type,
                    node_id,
                    operation_id,
                )
                .await?;
                Ok(())
            }
            Err(e) => {
                let err = e.into();
                self.fail_node_control_operation(
                    operation_id,
                    "INTENT_PERSISTENCE_FAILED",
                    &err.to_string(),
                )
                .await?;
                if self
                    .operation_failed_with_code(operation_id, "NODE_REMOVED")
                    .await?
                {
                    return Err(Self::node_removed_during_admission());
                }
                Err(err)
            }
        }
    }

    /// Persist a synchronous node-control intent and its adopted audit row
    /// without completing the operation. P7-6 drain uses this so the new
    /// DrainNode operation is terminalized only after per-VM admission/stop
    /// processing actually succeeds. Persistence failures fail the operation
    /// truthfully with `INTENT_PERSISTENCE_FAILED`.
    pub(crate) async fn persist_node_control_intent_adopted<F, Fut, E>(
        &self,
        operation_id: &OperationId,
        audit: Option<&AdoptedAudit<'_>>,
        persist: F,
    ) -> Result<(), ControlPlaneServiceError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<(), E>>,
        E: Into<ControlPlaneServiceError>,
    {
        if self
            .operation_failed_with_code(operation_id, "NODE_REMOVED")
            .await?
        {
            return Err(Self::node_removed_during_admission());
        }
        match persist().await {
            Ok(()) => {
                if let Some(audit) = audit {
                    audit.mark_committed();
                }
                Ok(())
            }
            Err(e) => {
                let err = e.into();
                self.fail_node_control_operation(
                    operation_id,
                    "INTENT_PERSISTENCE_FAILED",
                    &err.to_string(),
                )
                .await?;
                if self
                    .operation_failed_with_code(operation_id, "NODE_REMOVED")
                    .await?
                {
                    return Err(Self::node_removed_during_admission());
                }
                Err(err)
            }
        }
    }

    pub(crate) async fn complete_rehome_node_control_operation(
        &self,
        operation_type: &str,
        node_id: &NodeId,
        operation_id: &OperationId,
    ) -> Result<(), ControlPlaneServiceError> {
        self.complete_node_control_after_applied_state(operation_type, node_id, operation_id)
            .await
    }

    pub(crate) async fn fail_rehome_node_control_operation(
        &self,
        operation_id: &OperationId,
        code: &str,
        message: &str,
    ) -> Result<(), ControlPlaneServiceError> {
        self.fail_node_control_operation(operation_id, code, message)
            .await?;
        if self
            .operation_failed_with_code(operation_id, "NODE_REMOVED")
            .await?
        {
            return Err(Self::node_removed_during_admission());
        }
        Ok(())
    }

    fn is_node_control_retryable_status(status: &str, error_code: Option<&str>) -> bool {
        matches!(status, "Pending" | "Accepted" | "Running" | "RetryPending")
            || (status == "Failed" && error_code != Some("NODE_REMOVED"))
    }

    fn parse_recorded_node_control_operation_id(
        operation_type: &str,
        id: String,
    ) -> Result<OperationId, ControlPlaneServiceError> {
        OperationId::new(id).map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "invalid recorded {operation_type} operation_id: {e}"
            ))
        })
    }

    /// Complete the current operation only after its required state writes
    /// and audit commit succeeded, then complete any other stale retryable
    /// row for the same node/control. The node-control serialization lock
    /// ensures no other in-process handler has an in-flight `Pending` row.
    async fn complete_node_control_after_applied_state(
        &self,
        operation_type: &str,
        node_id: &NodeId,
        operation_id: &OperationId,
    ) -> Result<(), ControlPlaneServiceError> {
        let completed = self
            .operation_repo
            .complete_node_control_succeeded(operation_id, None, Self::now_ms())
            .await?;
        if !completed
            && !self.operation_succeeded(operation_id).await?
            && self
                .operation_failed_with_code(operation_id, "NODE_REMOVED")
                .await?
        {
            return Err(Self::node_removed_during_admission());
        }
        self.complete_stale_node_control_operations(operation_type, node_id, Some(operation_id))
            .await
    }

    async fn complete_stale_node_control_operations(
        &self,
        operation_type: &str,
        node_id: &NodeId,
        current_operation_id: Option<&OperationId>,
    ) -> Result<(), ControlPlaneServiceError> {
        let ids = self
            .operation_repo
            .completable_node_control_operation_ids(operation_type, "node", node_id.as_str())
            .await?;
        for id in ids {
            let operation_id = Self::parse_recorded_node_control_operation_id(operation_type, id)?;
            if current_operation_id.is_some_and(|current| current == &operation_id) {
                continue;
            }
            // A concurrent node removal may terminalize a sibling strictly
            // between the scan and this guarded write; leave that outcome
            // untouched. The current request's own NODE_REMOVED check lives in
            // `complete_node_control_after_applied_state`.
            let _ = self
                .operation_repo
                .complete_node_control_succeeded(&operation_id, None, Self::now_ms())
                .await?;
        }
        Ok(())
    }

    /// Complete every stale retryable row for an already-applied control and
    /// resolve the ack operation id. The ack prefers the newest recorded row
    /// of any status (including strict terminal rows such as `Rejected` or
    /// `Failed/NODE_REMOVED`, which are never rewritten) over a synthetic id.
    pub(crate) async fn complete_already_applied_node_control_operations(
        &self,
        operation_type: &str,
        node_id: &NodeId,
    ) -> Result<Option<OperationId>, ControlPlaneServiceError> {
        self.complete_stale_node_control_operations(operation_type, node_id, None)
            .await?;
        self.operation_repo
            .latest_recorded_control_plane_operation_id(operation_type, "node", node_id.as_str())
            .await?
            .map(|id| Self::parse_recorded_node_control_operation_id(operation_type, id))
            .transpose()
    }

    async fn resolve_node_control_operation_for_failure(
        &self,
        operation_type: &str,
        node_id: &NodeId,
        meta: &proto::RequestMeta,
    ) -> Result<Option<OperationId>, ControlPlaneServiceError> {
        let requested = meta.operation_id.trim();
        if !requested.is_empty() {
            let key = format!("request:{requested}");
            if let Some(row) = self
                .operation_repo
                .recorded_control_plane_operation_by_key(
                    &key,
                    operation_type,
                    "node",
                    node_id.as_str(),
                )
                .await?
            {
                if Self::is_node_control_retryable_status(&row.status, row.error_code.as_deref()) {
                    return Self::parse_recorded_node_control_operation_id(
                        operation_type,
                        row.operation_id,
                    )
                    .map(Some);
                }
            }
        }
        let ids = self
            .operation_repo
            .completable_node_control_operation_ids(operation_type, "node", node_id.as_str())
            .await?;
        ids.last()
            .cloned()
            .map(|id| Self::parse_recorded_node_control_operation_id(operation_type, id))
            .transpose()
    }

    /// Fail every retryable row for one node control after a Drain StopVm
    /// journal failure under a store-level node-liveness fence. Strict
    /// terminal rows (`Succeeded`, `Rejected`, `Cancelled`, `Stale`,
    /// `Conflict`, `Failed/NODE_REMOVED`) are never rewritten. If the node is
    /// live, each row that actually transitions gets its own guarded failure
    /// update and `OperationFailed` event, leaving zero claimable rows. If
    /// removal is observed — before the scan, for an empty scan, or between
    /// the scan and a row update — NODE_REMOVED wins, retryable rows
    /// (including legacy `Failed` rows) are terminalized `Failed/NODE_REMOVED`
    /// rather than `DRAIN_BLOCKED`, no DRAIN_BLOCKED event is emitted, and the
    /// removed-node refusal (404 `NODE_NOT_FOUND`) is returned.
    pub(crate) async fn fail_all_retryable_node_control_operations(
        &self,
        operation_type: &str,
        node_id: &NodeId,
        code: &str,
        message: &str,
    ) -> Result<(), ControlPlaneServiceError> {
        let outcome = self
            .operation_repo
            .fail_node_control_operations_fenced(
                operation_type,
                node_id.as_str(),
                code,
                message,
                None,
                Self::now_ms(),
            )
            .await?;
        if outcome.node_removed {
            return Err(Self::node_removed_during_admission());
        }
        for id in outcome.failed_operation_ids {
            let operation_id = Self::parse_recorded_node_control_operation_id(operation_type, id)?;
            self.append_node_control_failure_event(&operation_id, code, message)
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn fail_requested_or_recorded_node_control_operation(
        &self,
        operation_type: &str,
        node_id: &NodeId,
        meta: &proto::RequestMeta,
        code: &str,
        message: &str,
    ) -> Result<(), ControlPlaneServiceError> {
        if let Some(operation_id) = self
            .resolve_node_control_operation_for_failure(operation_type, node_id, meta)
            .await?
        {
            self.fail_node_control_operation(&operation_id, code, message)
                .await?;
            if self
                .operation_failed_with_code(&operation_id, "NODE_REMOVED")
                .await?
            {
                return Err(Self::node_removed_during_admission());
            }
        }
        Ok(())
    }

    /// Idempotent removal replay: return the operation that actually
    /// tombstoned the node. A synthetic id would not resolve on the task
    /// surface and would violate the contract's "recorded outcome" rule.
    async fn recorded_removal_ack(
        &self,
        node_id: &NodeId,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let recorded = self
            .operation_repo
            .latest_operation_id("RemoveNode", "node", node_id.as_str(), "Succeeded")
            .await?;
        // A tombstone committed by this service always records its removal
        // operation in the same transaction. A missing row means the durable
        // state is inconsistent; inventing a synthetic id would report a task
        // that can never resolve, so fail closed instead.
        let operation_id = OperationId::new(recorded.ok_or_else(|| {
            ControlPlaneServiceError::Internal(format!(
                "node {node_id} is tombstoned but has no recorded RemoveNode operation"
            ))
        })?)
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!("invalid recorded operation_id: {e}"))
        })?;
        Ok(Self::ok_ack(&operation_id, "node already removed"))
    }

    /// Delete completion for a retained VM on a tombstoned node: persist the
    /// delete intent and run the same terminal transaction the orchestrator
    /// uses (detach volumes, stamp observed `Deleted`) without dispatching to
    /// the removed host.
    async fn persist_delete_and_complete_adopted<F, Fut, E>(
        &self,
        operation_id: &OperationId,
        vm_id: &ResourceId,
        audit: Option<&AdoptedAudit<'_>>,
        persist: F,
    ) -> Result<(), ControlPlaneServiceError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<(), E>>,
        E: Into<ControlPlaneServiceError>,
    {
        match persist().await {
            Ok(()) => {
                if let Some(audit) = audit {
                    audit.mark_committed();
                }
                // The store returns the number of detached volume attachments,
                // not the operation-update count (`0` is the normal case for a
                // VM with no volumes), so verify the terminal status itself.
                self.operation_repo
                    .complete_delete_vm_succeeded(
                        &OperationStatusUpdateInput {
                            operation_id: operation_id.clone(),
                            status: OperationStatus::Succeeded,
                            error_code: None,
                            error_message: None,
                            observed_generation: None,
                            updated_by: None,
                            updated_unix_ms: Self::now_ms(),
                        },
                        vm_id.as_str(),
                    )
                    .await?;
                let status: Option<String> =
                    sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
                        .bind(operation_id.as_str())
                        .fetch_optional(self.operation_repo.pool())
                        .await
                        .map_err(|e| {
                            ControlPlaneServiceError::Internal(format!(
                                "failed to verify delete cleanup status: {e}"
                            ))
                        })?;
                if status.as_deref() != Some(OperationStatus::Succeeded.as_str()) {
                    return Err(ControlPlaneServiceError::Internal(
                        "delete cleanup could not terminalize the operation".into(),
                    ));
                }
                Ok(())
            }
            Err(e) => {
                let err = e.into();
                self.fail_operation_if_active(operation_id, &err).await?;
                Err(err)
            }
        }
    }

    /// Row 7: compute resize is only accepted while the VM is not running.
    /// The check runs before journaling an operation or mutating desired
    /// state. Missing/unrecognized states fail closed with
    /// `FailedPrecondition`.
    async fn ensure_vm_stopped_for_compute_resize(
        &self,
        vm_id: &ResourceId,
    ) -> Result<(), ControlPlaneServiceError> {
        let power_state: Option<(Option<String>, Option<String>)> = sqlx::query_as(
            r#"
            SELECT vds.desired_power_state, vos.runtime_status
            FROM vm_desired_state vds
            LEFT JOIN vm_observed_state vos ON vos.vm_id = vds.vm_id
            WHERE vds.vm_id = ?
            "#,
        )
        .bind(vm_id.as_str())
        .fetch_optional(self.operation_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to check power state for vm {vm_id}: {e}"
            ))
        })?;
        let Some((desired_power_state, observed_runtime_status)) = power_state else {
            return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                "vm {vm_id} has no desired state and cannot be resized"
            )));
        };
        let desired_stopped = matches!(desired_power_state.as_deref(), Some("Stopped" | "Created"));
        let observed_stopped = matches!(
            observed_runtime_status.as_deref(),
            None | Some("Stopped" | "Created" | "Shutdown")
        );
        if !desired_stopped || !observed_stopped {
            return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                "vm {vm_id} must be stopped before resize (desired_power_state={:?}, runtime_status={:?})",
                desired_power_state, observed_runtime_status
            )));
        }
        Ok(())
    }

    /// #1254 / ADR-054: validate the persisted virtio-balloon target against a
    /// requested compute-resize memory size. Absent/disabled balloon state is
    /// allowed; an enabled device must be coherent against current memory and
    /// its target strictly below the requested memory.
    async fn ensure_compute_resize_balloon_bounds(
        &self,
        vm_id: &ResourceId,
        desired_memory_bytes: u64,
    ) -> Result<(), ControlPlaneServiceError> {
        let row: Option<ComputeResizeBalloonRow> = sqlx::query_as(
            "SELECT memory_bytes, balloon_enabled, balloon_size_bytes, \
                    balloon_deflate_on_oom, balloon_free_page_reporting \
             FROM vm_desired_state WHERE vm_id = ?",
        )
        .bind(vm_id.as_str())
        .fetch_optional(self.operation_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read balloon desired state for vm {vm_id}: {e}"
            ))
        })?;
        let Some((current_memory, balloon_enabled, balloon_size_bytes, deflate, free)) = row else {
            return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                "vm {vm_id} has no desired state and cannot be resized"
            )));
        };
        if balloon_enabled != Some(1) {
            return Ok(());
        }
        let Some(current_memory) = current_memory.filter(|memory| *memory > 0) else {
            return Err(ControlPlaneServiceError::Internal(format!(
                "vm {vm_id} has incoherent persisted balloon state: enabled balloon requires positive memory"
            )));
        };
        let (Some(current_size), Some(deflate_on_oom), Some(free_page_reporting)) =
            (balloon_size_bytes, deflate, free)
        else {
            return Err(ControlPlaneServiceError::Internal(format!(
                "vm {vm_id} has incoherent persisted balloon state: enabled device requires size/features"
            )));
        };
        if current_size < 0 {
            return Err(ControlPlaneServiceError::Internal(format!(
                "vm {vm_id} has incoherent persisted balloon state: negative balloon size"
            )));
        }
        let current = chv_common::balloon::BalloonConfig {
            enabled: true,
            size_bytes: current_size as u64,
            deflate_on_oom: deflate_on_oom != 0,
            free_page_reporting: free_page_reporting != 0,
        };
        current
            .validate_for_memory(current_memory as u64)
            .map_err(|reason| {
                ControlPlaneServiceError::Internal(format!(
                    "vm {vm_id} has incoherent persisted balloon state: {reason}"
                ))
            })?;
        current
            .validate_for_memory(desired_memory_bytes)
            .map_err(|reason| {
                ControlPlaneServiceError::InvalidArgument(format!(
                    "cannot resize memory for vm {vm_id}: {reason}"
                ))
            })?;
        Ok(())
    }

    /// Resolve the durable authority for a volume resize. The request's node
    /// is advisory; dispatch and provenance are driven by the volume row and
    /// its owning node's authority. Missing/NULL authority fails OPEN as
    /// legacy (pre-#378 contract); explicit `core-native`/unknown modes fail
    /// closed.
    async fn resolve_volume_resize_authority(
        &self,
        volume_id: &ResourceId,
    ) -> Result<(bool, chv_controlplane_store::VolumeSummaryRow, NodeId), ControlPlaneServiceError>
    {
        let summary = self
            .desired_state_repo
            .get_volume_summary(volume_id)
            .await?
            .ok_or_else(|| {
                ControlPlaneServiceError::NotFound(format!("volume {} not found", volume_id))
            })?;
        let node_id = summary
            .node_id
            .as_deref()
            .filter(|node| !node.trim().is_empty())
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "volume {volume_id} has no owning node; resize authority cannot be proven"
                ))
            })
            .and_then(|node| {
                NodeId::new(node).map_err(|_| {
                    ControlPlaneServiceError::FailedPrecondition(format!(
                        "volume {volume_id} has an invalid owning node id '{node}'"
                    ))
                })
            })?;
        let mode = self.node_repo.get_authority_mode(&node_id).await?;
        let core_managed = match mode.as_deref() {
            None | Some(chv_controlplane_store::AUTHORITY_MODE_LEGACY) => false,
            Some(chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED) => true,
            other => {
                return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                    "volume resize on node {node_id} requires 'legacy' or 'core-managed' \
                     authority (missing/NULL fails open to legacy), found {}",
                    other.unwrap_or("<missing>")
                )));
            }
        };
        Ok((core_managed, summary, node_id))
    }

    /// ADR-053 O2a: resolve authority for an explicit online resize.
    ///
    /// Unlike the legacy/offline resolver, missing/NULL authority does not
    /// fail open to legacy. Online intent requires an explicit, durable
    /// `core-managed` authority and has no fallback to session-first or legacy
    /// `resize_disk` handlers.
    async fn resolve_online_volume_resize_authority(
        &self,
        volume_id: &ResourceId,
    ) -> Result<(chv_controlplane_store::VolumeSummaryRow, NodeId), ControlPlaneServiceError> {
        let summary = self
            .desired_state_repo
            .get_volume_summary(volume_id)
            .await?
            .ok_or_else(|| {
                ControlPlaneServiceError::NotFound(format!("volume {} not found", volume_id))
            })?;
        let node_id = summary
            .node_id
            .as_deref()
            .filter(|node| !node.trim().is_empty())
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "volume {volume_id} has no owning node; online resize authority cannot be \
                     proven"
                ))
            })
            .and_then(|node| {
                NodeId::new(node).map_err(|_| {
                    ControlPlaneServiceError::FailedPrecondition(format!(
                        "volume {volume_id} has an invalid owning node id '{node}'"
                    ))
                })
            })?;
        let mode = self.node_repo.get_authority_mode(&node_id).await?;
        if mode.as_deref() != Some(chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED) {
            return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                "online volume resize on node {node_id} requires explicit 'core-managed' \
                 authority with no legacy fallback; found {}",
                match mode.as_deref() {
                    Some(value) => format!("'{value}'"),
                    None => "missing/NULL".to_string(),
                }
            )));
        }
        // ADR-053 O2a: online resize additionally requires durable, exact
        // capability advertisement from the owning node's last
        // ServiceVersions report. Missing/empty/stale/old-agent reports fail
        // closed before journaling with the typed capability refusal and no
        // legacy fallback.
        let advertised = self
            .node_repo
            .has_feature_capability(
                &node_id,
                chv_controlplane_store::ONLINE_VOLUME_RESIZE_CAPABILITY,
            )
            .await?;
        if !advertised {
            return Err(ControlPlaneServiceError::ClusterApi {
                status: 501,
                code: "FEATURE_UNAVAILABLE".to_string(),
                message: format!(
                    "online-volume-resize capability is not durably advertised by owning node \
                     {node_id}; refusing online resize before journaling"
                ),
            });
        }
        Ok((summary, node_id))
    }

    /// ADR-053 O2b: resolve authority for an explicit online attach.
    ///
    /// Online attach requires an explicit durable `core-managed` authority
    /// (missing/NULL/legacy/unknown/core-native all fail closed) and the
    /// owning node's exact durable `online-volume-attach` capability report.
    /// No fallback to stopped staging or legacy `AddDisk`/`add_disk`.
    async fn resolve_online_volume_attach_authority(
        &self,
        volume_id: &ResourceId,
    ) -> Result<(chv_controlplane_store::VolumeSummaryRow, NodeId), ControlPlaneServiceError> {
        let summary = self
            .desired_state_repo
            .get_volume_summary(volume_id)
            .await?
            .ok_or_else(|| {
                ControlPlaneServiceError::NotFound(format!("volume {} not found", volume_id))
            })?;
        let node_id = summary
            .node_id
            .as_deref()
            .filter(|node| !node.trim().is_empty())
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "volume {volume_id} has no owning node; online attach authority cannot be proven"
                ))
            })
            .and_then(|node| {
                NodeId::new(node).map_err(|_| {
                    ControlPlaneServiceError::FailedPrecondition(format!(
                        "volume {volume_id} has an invalid owning node id '{node}'"
                    ))
                })
            })?;
        let mode = self.node_repo.get_authority_mode(&node_id).await?;
        if mode.as_deref() != Some(chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED) {
            return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                "online volume attach on node {node_id} requires explicit 'core-managed' authority with no legacy fallback; found {}",
                match mode.as_deref() {
                    Some(value) => format!("'{value}'"),
                    None => "missing/NULL".to_string(),
                }
            )));
        }
        let advertised = self
            .node_repo
            .has_feature_capability(
                &node_id,
                chv_controlplane_store::ONLINE_VOLUME_ATTACH_CAPABILITY,
            )
            .await?;
        if !advertised {
            return Err(ControlPlaneServiceError::ClusterApi {
                status: 501,
                code: "FEATURE_UNAVAILABLE".to_string(),
                message: format!(
                    "online-volume-attach capability is not durably advertised by owning node {node_id}; refusing online attach before journaling"
                ),
            });
        }
        Ok((summary, node_id))
    }

    /// Whether a durable resize operation record was journaled under the
    /// Core-managed authority marker (as opposed to a legacy row, which may
    /// still carry `expected_generation` from the shared operation journal).
    fn resize_replay_is_core_authority(
        record: &chv_controlplane_store::ResizeVolumeReplayRecord,
    ) -> bool {
        let core = Some(chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED);
        let correlation_core = record
            .correlation_id
            .as_deref()
            .and_then(crate::dispatch_payload::resize_payload_size_and_authority)
            .is_some_and(|(_, authority)| authority == core);
        let key_core = crate::dispatch_payload::resize_payload_size_and_authority(
            crate::dispatch_payload::idempotency_discriminator(&record.idempotency_key),
        )
        .is_some_and(|(_, authority)| authority == core);
        correlation_core || key_core
    }

    /// Refuse to let an operation accepted under Core-managed authority fall
    /// through the legacy accept path after a node authority downgrade.
    async fn refuse_core_resize_replay_on_legacy(
        &self,
        meta: &proto::RequestMeta,
        request_node_id: &NodeId,
        volume_id: &ResourceId,
        new_size_bytes: u64,
        expected_generation: u64,
    ) -> Result<(), ControlPlaneServiceError> {
        let replay_key = if !meta.operation_id.trim().is_empty() {
            Some(format!("request:{}", meta.operation_id.trim()))
        } else if meta.desired_state_version == DESIRED_GENERATION_AUTO {
            None
        } else {
            let dispatch_generation = Self::desired_generation_from_meta(meta)?;
            let size_discriminator =
                crate::dispatch_payload::resize_size_discriminator(new_size_bytes);
            Some(format!(
                "ResizeVolume:{}:{}:{}:{}",
                request_node_id, volume_id, dispatch_generation, size_discriminator
            ))
        };
        let mut core_record = None;
        if let Some(key) = replay_key {
            if let Some(record) = self
                .operation_repo
                .find_resize_volume_replay_by_key(&key)
                .await?
            {
                if record.operation_type == "ResizeVolume"
                    && record.resource_id.as_ref() == Some(volume_id)
                    && Self::resize_replay_is_core_authority(&record)
                {
                    core_record = Some(record);
                }
            }
        }
        if core_record.is_none() && expected_generation > 0 {
            let matches = self
                .operation_repo
                .find_resize_volume_replays_by_observation(
                    volume_id,
                    new_size_bytes,
                    Generation::new(expected_generation),
                )
                .await?;
            core_record = matches
                .into_iter()
                .find(Self::resize_replay_is_core_authority);
        }
        if let Some(record) = core_record {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} was accepted as Core-managed for volume {volume_id} resize to \
                 {new_size_bytes} bytes with expected_generation {}, but the volume node is \
                 now 'legacy'; refusing to replay or downgrade that operation",
                record.operation_id, expected_generation
            )));
        }
        Ok(())
    }

    /// ADR-053 O2a: canonical Core resize idempotency discriminator. Offline
    /// detached/attached bytes stay identical to the pre-O2a form; online
    /// intent binds `online=true` and the exact safe attachment id.
    fn core_resize_idempotency_discriminator(
        new_size_bytes: u64,
        online: bool,
        attachment_id: Option<&str>,
    ) -> String {
        let size_discriminator = crate::dispatch_payload::resize_size_discriminator(new_size_bytes);
        let mut discriminator = format!(
            "{size_discriminator};{}{}",
            chv_controlplane_store::VOLUME_RESIZE_AUTHORITY_PREFIX,
            chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED
        );
        if online {
            discriminator.push_str(";online=true;attachment_id=");
            discriminator.push_str(attachment_id.unwrap_or_default());
        }
        discriminator
    }

    /// Validate a durable resize replay row against the retried request.
    #[allow(clippy::too_many_arguments)]
    fn validate_core_resize_replay(
        &self,
        record: chv_controlplane_store::ResizeVolumeReplayRecord,
        meta: &proto::RequestMeta,
        volume_id: &ResourceId,
        new_size_bytes: u64,
        expected_generation: u64,
        attached_vm_id: Option<&str>,
        online: bool,
        attachment_id: Option<&str>,
    ) -> Result<CoreResizeReplay, ControlPlaneServiceError> {
        if record.operation_type != "ResizeVolume" || record.resource_id.as_ref() != Some(volume_id)
        {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} already exists for {} on resource {}, not this ResizeVolume on \
                 volume {}",
                record.operation_id,
                record.operation_type,
                record
                    .resource_id
                    .as_ref()
                    .map(ResourceId::as_str)
                    .unwrap_or("<none>"),
                volume_id
            )));
        }
        let recorded_correlation = record.correlation_id.as_deref().ok_or_else(|| {
            ControlPlaneServiceError::Conflict(format!(
                "operation {} has no recorded resize payload; it cannot be replayed as a \
                 Core-managed resize",
                record.operation_id
            ))
        })?;
        let Some(recorded) = crate::dispatch_payload::resize_dispatch_payload(recorded_correlation)
        else {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} has a malformed resize dispatch payload",
                record.operation_id
            )));
        };
        if recorded.size != new_size_bytes {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} was journaled to resize volume {volume_id} to {} \
                 bytes, not {new_size_bytes}; refusing a changed replay",
                record.operation_id, recorded.size
            )));
        }
        let requested_attached = attached_vm_id
            .map(str::trim)
            .filter(|value| !value.is_empty());
        if recorded.attached_vm_id != requested_attached {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} was journaled with attached_vm_id {:?}, not {:?}; a replay must \
                 repeat the original attachment evidence",
                record.operation_id, recorded.attached_vm_id, requested_attached
            )));
        }
        if recorded.online != online {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} was journaled with online={}, not online={online}; a replay must \
                 repeat the original online intent",
                record.operation_id, recorded.online
            )));
        }
        let requested_attachment = attachment_id.filter(|value| !value.is_empty());
        if recorded.attachment_id != requested_attachment {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} was journaled with attachment_id {:?}, not {:?}; a replay must \
                 repeat the original online attachment identity",
                record.operation_id, recorded.attachment_id, requested_attachment
            )));
        }
        if recorded.authority != Some(chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED) {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} does not carry a Core-managed resize authority marker; it \
                 cannot be replayed as a Core-managed resize",
                record.operation_id
            )));
        }
        let recorded_expected = record.expected_generation.ok_or_else(|| {
            ControlPlaneServiceError::Conflict(format!(
                "operation {} has no Core expected_generation; it cannot be replayed as a \
                 Core-managed resize",
                record.operation_id
            ))
        })?;
        if recorded_expected.get() == 0 || recorded_expected.get() != expected_generation {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} was journaled with expected_generation {}, not {}; a replay \
                 must repeat the original observed generation",
                record.operation_id, recorded_expected, expected_generation
            )));
        }
        let recorded_desired = record
            .desired_generation
            .filter(|generation| generation.get() > 0)
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "Core resize operation {} has no positive durable desired_generation; \
                     replay authority cannot be proven",
                    record.operation_id
                ))
            })?;
        if meta.desired_state_version != DESIRED_GENERATION_AUTO {
            let requested_desired = Self::desired_generation_from_meta(meta)?;
            if requested_desired != recorded_desired {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "operation {} was journaled with desired_generation {}, not {}; a replay \
                     must repeat the original dispatch generation",
                    record.operation_id, recorded_desired, requested_desired
                )));
            }
        }
        let dispatch_node = record
            .dispatch_node_id
            .as_deref()
            .filter(|node| !node.trim().is_empty())
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "Core resize operation {} has no durable dispatch node; replay authority \
                     cannot be proven",
                    record.operation_id
                ))
            })
            .and_then(|node| {
                NodeId::new(node).map_err(|_| {
                    ControlPlaneServiceError::FailedPrecondition(format!(
                        "Core resize operation {} has an invalid durable dispatch node id '{node}'",
                        record.operation_id
                    ))
                })
            })?;
        Ok(CoreResizeReplay {
            operation_id: record.operation_id,
            idempotency_key: record.idempotency_key,
            status: record.status,
            dispatch_node_id: dispatch_node,
            expected_generation: recorded_expected,
            desired_generation: recorded_desired,
            error_code: record.error_code,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn lookup_core_resize_replay(
        &self,
        meta: &proto::RequestMeta,
        volume_node_id: &NodeId,
        volume_id: &ResourceId,
        new_size_bytes: u64,
        expected_generation: u64,
        attached_vm_id: Option<&str>,
        online: bool,
        attachment_id: Option<&str>,
    ) -> Result<Option<CoreResizeReplay>, ControlPlaneServiceError> {
        if expected_generation == 0 {
            return Ok(None);
        }
        let record = if !meta.operation_id.trim().is_empty() {
            let key = format!("request:{}", meta.operation_id.trim());
            self.operation_repo
                .find_resize_volume_replay_by_key(&key)
                .await?
        } else if meta.desired_state_version == DESIRED_GENERATION_AUTO {
            let mut matches = self
                .operation_repo
                .find_resize_volume_replays_by_observation(
                    volume_id,
                    new_size_bytes,
                    Generation::new(expected_generation),
                )
                .await?;
            if matches.len() > 1 {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "multiple ResizeVolume operations for volume {volume_id} to \
                     {new_size_bytes} bytes were journaled with expected_generation \
                     {expected_generation}; refusing an ambiguous replay"
                )));
            }
            matches.pop()
        } else {
            let dispatch_generation = Self::desired_generation_from_meta(meta)?;
            let discriminator =
                Self::core_resize_idempotency_discriminator(new_size_bytes, online, attachment_id);
            let key = format!(
                "ResizeVolume:{}:{}:{}:{}",
                volume_node_id, volume_id, dispatch_generation, discriminator
            );
            self.operation_repo
                .find_resize_volume_replay_by_key(&key)
                .await?
        };
        record
            .map(|record| {
                self.validate_core_resize_replay(
                    record,
                    meta,
                    volume_id,
                    new_size_bytes,
                    expected_generation,
                    attached_vm_id,
                    online,
                    attachment_id,
                )
            })
            .transpose()
    }

    /// ADR-053 O2b: canonical online-attach idempotency discriminator. Online
    /// intent binds the target VM and exact safe attachment id plus the
    /// Core-managed authority marker; offline attach keeps its historical
    /// `vm=<id>` discriminator untouched.
    fn core_attach_online_discriminator(vm_id: &str, attachment_id: &str) -> String {
        format!(
            "vm={vm_id};online=true;attachment_id={attachment_id};{}{}",
            chv_controlplane_store::VOLUME_COPY_AUTHORITY_PREFIX,
            chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED
        )
    }

    /// ADR-053 O2b: online-attach correlation payload. The marker occupies its
    /// own `:` segment so the existing `prev=` topology-revert parser keeps
    /// working byte-for-byte; the legacy offline shape is unchanged.
    fn core_attach_online_correlation(
        vm_id: &str,
        attachment_id: &str,
        prior_attached: Option<&str>,
    ) -> String {
        format!(
            "vm={vm_id}:attach-online=true;attachment_id={attachment_id};attach-authority={}:prev={}",
            chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED,
            prior_attached.unwrap_or("")
        )
    }

    /// Validate a durable online-attach replay row against the retried request.
    #[allow(clippy::too_many_arguments)]
    fn validate_core_attach_replay(
        &self,
        record: chv_controlplane_store::AttachVolumeReplayRecord,
        meta: &proto::RequestMeta,
        volume_id: &ResourceId,
        volume_node_id: &NodeId,
        vm_id: &str,
        attachment_id: &str,
    ) -> Result<CoreAttachReplay, ControlPlaneServiceError> {
        if record.operation_type != "AttachVolume" || record.resource_id.as_ref() != Some(volume_id)
        {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} already exists for {} on resource {}, not this AttachVolume on \
                 volume {}",
                record.operation_id,
                record.operation_type,
                record
                    .resource_id
                    .as_ref()
                    .map(ResourceId::as_str)
                    .unwrap_or("<none>"),
                volume_id
            )));
        }
        let recorded_correlation = record.correlation_id.as_deref().ok_or_else(|| {
            ControlPlaneServiceError::Conflict(format!(
                "operation {} has no recorded attach payload; it cannot be replayed as an \
                 online attach",
                record.operation_id
            ))
        })?;
        let recorded = crate::dispatch_payload::attach_dispatch_payload(recorded_correlation)
            .map_err(|_| {
                ControlPlaneServiceError::Conflict(format!(
                    "operation {} has a malformed attach dispatch payload",
                    record.operation_id
                ))
            })?;
        if recorded.vm_id != vm_id {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} was journaled for VM {}, not {vm_id}; a replay must repeat the \
                 original online attach target",
                record.operation_id, recorded.vm_id
            )));
        }
        if !recorded.online || recorded.attachment_id != Some(attachment_id) {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} was journaled with online={} and attachment_id {:?}, not online \
                 attachment_id {attachment_id:?}; refusing a changed replay",
                record.operation_id, recorded.online, recorded.attachment_id
            )));
        }
        if recorded.authority != Some(chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED) {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} does not carry a Core-managed online-attach authority marker; it \
                 cannot be replayed as an online attach",
                record.operation_id
            )));
        }
        if attachment_id == volume_id.as_str() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "online volume attach attachment_id must not be derived from volume_id".into(),
            ));
        }
        let recorded_desired = record
            .desired_generation
            .filter(|generation| generation.get() > 0)
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "online attach operation {} has no positive durable desired_generation; \
                     replay authority cannot be proven",
                    record.operation_id
                ))
            })?;
        if meta.desired_state_version != DESIRED_GENERATION_AUTO {
            let requested_desired = Self::desired_generation_from_meta(meta)?;
            if requested_desired != recorded_desired {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "operation {} was journaled with desired_generation {}, not {}; a replay \
                     must repeat the original dispatch generation",
                    record.operation_id, recorded_desired, requested_desired
                )));
            }
        }
        let dispatch_node = record
            .dispatch_node_id
            .as_deref()
            .filter(|node| !node.trim().is_empty())
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "online attach operation {} has no durable dispatch node; replay authority \
                     cannot be proven",
                    record.operation_id
                ))
            })
            .and_then(|node| {
                NodeId::new(node).map_err(|_| {
                    ControlPlaneServiceError::FailedPrecondition(format!(
                        "online attach operation {} has an invalid durable dispatch node id \
                         '{node}'",
                        record.operation_id
                    ))
                })
            })?;
        if dispatch_node != *volume_node_id {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} was journaled to dispatch to node {dispatch_node}, not the durable \
                 volume node {volume_node_id}; refusing an online-attach replay",
                record.operation_id
            )));
        }
        Ok(CoreAttachReplay {
            operation_id: record.operation_id,
            idempotency_key: record.idempotency_key,
            status: record.status,
            dispatch_node_id: dispatch_node,
            desired_generation: recorded_desired,
            error_code: record.error_code,
        })
    }

    /// #1203: a replayed online `AttachVolume` already recorded terminal
    /// `Failed` must return that recorded outcome without reapplying the
    /// optimistic desired attachment state or durable identity that the
    /// orchestrator already reverted. `NODE_REMOVED` keeps its dedicated
    /// admission refusal.
    async fn replay_failed_online_attach_ack(
        &self,
        operation_id: &OperationId,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let outcome = self
            .operation_repo
            .operation_outcome_details(operation_id)
            .await?;
        let Some((status, error_code, error_message)) = outcome else {
            return Err(ControlPlaneServiceError::Internal(format!(
                "replayed AttachVolume operation {operation_id} disappeared from the journal"
            )));
        };
        if status == "Failed" && error_code.as_deref() == Some("NODE_REMOVED") {
            return Err(Self::node_removed_during_admission());
        }
        if status == "Succeeded" {
            return Ok(Self::ok_ack(operation_id, "attach volume accepted"));
        }
        tracing::debug!(
            operation_id = %operation_id,
            status = %status,
            error_code = ?error_code,
            "replaying recorded terminal online volume-attach failure without reapplying intent"
        );
        Ok(Self::recorded_terminal_failure_ack(
            operation_id,
            "AttachVolume",
            &status,
            error_code.as_deref(),
            error_message.as_deref(),
        ))
    }

    /// ADR-053 O2b: look up a durable online-attach replay row for the retried
    /// request. Returns `None` when no operation was journaled for this
    /// identity; a conflicting/ambiguous row is a typed conflict.
    #[allow(clippy::too_many_arguments)]
    async fn lookup_core_attach_replay(
        &self,
        meta: &proto::RequestMeta,
        volume_node_id: &NodeId,
        volume_id: &ResourceId,
        vm_id: &str,
        attachment_id: &str,
    ) -> Result<Option<CoreAttachReplay>, ControlPlaneServiceError> {
        let record = if !meta.operation_id.trim().is_empty() {
            let key = format!("request:{}", meta.operation_id.trim());
            self.operation_repo
                .find_attach_volume_replay_by_key(&key)
                .await?
        } else if meta.desired_state_version == DESIRED_GENERATION_AUTO {
            let prefix = format!(
                "vm={vm_id}:attach-online=true;attachment_id={attachment_id};attach-authority={}:",
                chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED
            );
            let mut matches = self
                .operation_repo
                .find_attach_volume_replays_by_correlation_prefix(volume_id, &prefix)
                .await?;
            if matches.len() > 1 {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "multiple online AttachVolume operations for volume {volume_id} to VM \
                     {vm_id} with attachment_id {attachment_id} were journaled; refusing an \
                     ambiguous replay"
                )));
            }
            matches.pop()
        } else {
            let dispatch_generation = Self::desired_generation_from_meta(meta)?;
            let discriminator = Self::core_attach_online_discriminator(vm_id, attachment_id);
            let key = format!(
                "AttachVolume:{}:{}:{}:{}",
                volume_node_id, volume_id, dispatch_generation, discriminator
            );
            self.operation_repo
                .find_attach_volume_replay_by_key(&key)
                .await?
        };
        record
            .map(|record| {
                self.validate_core_attach_replay(
                    record,
                    meta,
                    volume_id,
                    volume_node_id,
                    vm_id,
                    attachment_id,
                )
            })
            .transpose()
    }

    /// ADR-053 O2b: prove durable online-attach admission fences before any
    /// journal write. Requires local raw detached `data` ownership, a strictly
    /// Running target VM on the owning node, no active volume operation,
    /// snapshot/copy/lease conflict, and no observed active attachment.
    async fn validate_online_attach_qualification(
        &self,
        volume_id: &ResourceId,
        vm_id: &str,
        volume_node_id: &NodeId,
        summary: &chv_controlplane_store::VolumeSummaryRow,
        attachment_id: &str,
    ) -> Result<(), ControlPlaneServiceError> {
        use chv_hypervisor_api::resources::{
            normalize_declared_image_type, normalize_storage_class,
        };
        if attachment_id == volume_id.as_str() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "online volume attach attachment_id must not be derived from volume_id".into(),
            ));
        }
        if summary.volume_kind.as_deref() != Some("data") {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "online volume attach requires a standalone volume_kind 'data' (volume \
                 {volume_id} has {:?})",
                summary.volume_kind.as_deref().unwrap_or("unknown")
            )));
        }
        let backend_class =
            normalize_storage_class(summary.storage_class.as_deref().unwrap_or("local"));
        if backend_class != "local" {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "online volume attach only qualifies backend class 'local', got \
                 '{backend_class}' for volume {volume_id}"
            )));
        }
        if summary
            .export_ref
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
        {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "online volume attach refuses volume {volume_id} because it carries durable \
                 export provenance"
            )));
        }
        if summary.migratable {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "online volume attach refuses migratable volume {volume_id}; local raw data \
                 volumes must not carry migration/direct-I/O intent"
            )));
        }
        let image_type =
            normalize_declared_image_type(summary.image_type.trim()).map_err(|reason| {
                ControlPlaneServiceError::InvalidArgument(format!(
                    "volume {volume_id} has invalid durable image_type: {reason}"
                ))
            })?;
        if image_type != "raw" {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "online volume attach only qualifies image_type 'raw', got '{image_type}' for \
                 volume {volume_id}"
            )));
        }
        summary
            .owner_id
            .as_deref()
            .filter(|owner| chv_common::is_safe_id(owner))
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "volume {volume_id} has no safe durable owner provenance"
                ))
            })?;

        type AttachStateRow = (
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let vds: Option<AttachStateRow> = sqlx::query_as(
            "SELECT desired_status, attached_vm_id, attachment_operation_id, \
                    snapshot_operation_id, resize_operation_id, clone_source_volume_id, \
                    attachment_id \
             FROM volume_desired_state WHERE volume_id = ?",
        )
        .bind(volume_id.as_str())
        .fetch_optional(self.desired_state_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read attachment state for volume {volume_id}: {e}"
            ))
        })?;
        let Some((
            desired_status,
            attached_vm_id,
            attachment_operation_id,
            snapshot_operation_id,
            resize_operation_id,
            clone_source_volume_id,
            durable_attachment_id,
        )) = vds
        else {
            return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                "volume {volume_id} has no volume_desired_state row; online attach ownership \
                 cannot be proven"
            )));
        };
        fn non_empty(value: Option<&str>) -> Option<&str> {
            value.map(str::trim).filter(|value| !value.is_empty())
        }
        if desired_status.as_deref() == Some("Deleting") {
            return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                "volume {volume_id} is tombstoned for deletion; online attach is refused"
            )));
        }
        if let Some(identity) = durable_attachment_id.as_deref() {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "volume {volume_id} has stale durable attachment_id '{identity}'; online attach \
                 requires an unattached volume without ambiguous attachment identity"
            )));
        }
        if let Some(owner) = non_empty(attached_vm_id.as_deref()) {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "online volume attach refuses volume {volume_id} because it is already durably \
                 attached to VM {owner}"
            )));
        }
        if let Some(owner) = non_empty(attachment_operation_id.as_deref()) {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "volume {volume_id} already has an in-flight attachment operation {owner}"
            )));
        }
        if let Some(owner) = non_empty(snapshot_operation_id.as_deref()) {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "volume {volume_id} already has an in-flight snapshot operation {owner}"
            )));
        }
        if let Some(owner) = non_empty(resize_operation_id.as_deref()) {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "volume {volume_id} already has an in-flight resize operation {owner}"
            )));
        }
        if let Some(owner) = non_empty(clone_source_volume_id.as_deref()) {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "volume {volume_id} has clone provenance '{owner}'; online attach is refused"
            )));
        }
        let observed_attached: Option<String> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_observed_state \
             WHERE volume_id = ? AND attached_vm_id IS NOT NULL AND attached_vm_id <> '' \
             LIMIT 1",
        )
        .bind(volume_id.as_str())
        .fetch_optional(self.desired_state_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read observed attachment for volume {volume_id}: {e}"
            ))
        })?;
        if let Some(owner) = observed_attached {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "online volume attach refuses volume {volume_id} because observed state still \
                 reports attachment to VM {owner}"
            )));
        }
        let observed_source_attached: Option<String> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_attachment_observed_state \
             WHERE volume_id = ? AND attached_vm_id IS NOT NULL AND attached_vm_id <> '' \
             LIMIT 1",
        )
        .bind(volume_id.as_str())
        .fetch_optional(self.desired_state_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read source observed attachment for volume {volume_id}: {e}"
            ))
        })?;
        if let Some(owner) = observed_source_attached {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "online volume attach refuses volume {volume_id} because a node reports \
                 observed attachment to VM {owner}"
            )));
        }
        type ActiveOpRow = (String, String);
        let active_op: Option<ActiveOpRow> = sqlx::query_as(
            "SELECT operation_id, operation_type FROM operations \
             WHERE resource_kind = 'volume' AND resource_id = ? \
               AND status NOT IN ('Succeeded', 'Failed', 'Rejected', 'Cancelled', 'Stale', \
                                  'Conflict') \
             ORDER BY requested_at ASC, operation_id ASC LIMIT 1",
        )
        .bind(volume_id.as_str())
        .fetch_optional(self.desired_state_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read active operations for volume {volume_id}: {e}"
            ))
        })?;
        if let Some((operation_id, operation_type)) = active_op {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "volume {volume_id} already has an active {operation_type} operation \
                 {operation_id}; refusing online attach conflict"
            )));
        }
        let lease = VolumeLeaseRepository::new(self.desired_state_repo.pool().clone())
            .get(volume_id)
            .await
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "failed to read durable lease for volume {volume_id}: {e}"
                ))
            })?;
        if let Some(lease) = lease {
            if let Err(refusal) = destroy_lease_gate(
                volume_id.as_str(),
                Some(DestroyLeaseRow::from(&lease)),
                chv_common::now_unix_ms(),
            ) {
                return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                    "volume {volume_id} has a live storage lease: {}",
                    refusal.message
                )));
            }
        }

        let vm_node_id = crate::attach_placement::resolve_vm_authoritative_node(
            self.desired_state_repo.pool(),
            vm_id,
        )
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to resolve the authoritative node for vm {vm_id}: {e}"
            ))
        })?;
        if vm_node_id.as_deref() != Some(volume_node_id.as_str()) {
            return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                "online local volume attach requires target VM {vm_id} to be durably placed on \
                 owning node {volume_node_id}, found {:?}",
                vm_node_id
            )));
        }
        let (present, desired_power_state, observed_power_state) =
            load_resize_attached_vm_state(self.desired_state_repo.pool(), vm_id)
                .await
                .map_err(|e| {
                    ControlPlaneServiceError::Internal(format!(
                        "failed to read power state for target VM {vm_id}: {e}"
                    ))
                })?;
        if let Err(refusal) = check_resize_online_vm_state(
            present,
            desired_power_state.as_deref(),
            observed_power_state.as_deref(),
        ) {
            return Err(match refusal {
                ResizeOnlineVmRefusal::NotFound => {
                    ControlPlaneServiceError::NotFound(refusal.message(vm_id))
                }
                _ => ControlPlaneServiceError::FailedPrecondition(refusal.message(vm_id)),
            });
        }
        Ok(())
    }

    /// Validate every Core-only accept-time fence from durable rows and return
    /// the durable dispatch/provenance plan. No operation, event, marker, or
    /// desired-state row is written here.
    async fn prepare_core_resize(
        &self,
        volume_id: &ResourceId,
        summary: &chv_controlplane_store::VolumeSummaryRow,
        node_id: &NodeId,
        request: &proto::ResizeVolumeRequest,
    ) -> Result<CoreResizePlan, ControlPlaneServiceError> {
        use chv_hypervisor_api::resources::{
            normalize_declared_image_type, normalize_storage_class,
        };
        if request.expected_generation == 0 {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "Core-managed volume resize requires a positive expected_generation".into(),
            ));
        }
        if !chv_common::is_safe_id(volume_id.as_str()) {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "Core-managed volume resize requires a safe volume id, got '{}'",
                volume_id
            )));
        }
        let request_attached_vm_id = request.attached_vm_id.trim();
        if !request_attached_vm_id.is_empty() && !chv_common::is_safe_id(request_attached_vm_id) {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "resize request attached_vm_id '{request_attached_vm_id}' is not a safe VM id"
            )));
        }
        if summary.volume_kind.as_deref() != Some("data") {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "Core-managed volume resize requires a standalone volume_kind 'data' \
                 (volume {volume_id} has {:?}); attached/boot volumes remain legacy-only",
                summary.volume_kind.as_deref().unwrap_or("unknown")
            )));
        }
        let backend_class =
            normalize_storage_class(summary.storage_class.as_deref().unwrap_or("local"));
        if backend_class != "local" {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "Core-managed volume resize only qualifies backend class 'local', got \
                 '{backend_class}' for volume {volume_id}"
            )));
        }
        if summary
            .export_ref
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
        {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "Core-managed local volume resize refuses volume {volume_id} because it carries \
                 durable export provenance '{}'",
                summary.export_ref.as_deref().unwrap_or_default()
            )));
        }
        let image_type =
            normalize_declared_image_type(summary.image_type.trim()).map_err(|reason| {
                ControlPlaneServiceError::InvalidArgument(format!(
                    "volume {volume_id} has invalid durable image_type: {reason}"
                ))
            })?;
        if image_type != "raw" {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "Core-managed local volume resize only qualifies image_type 'raw', got \
                 '{image_type}' for volume {volume_id}"
            )));
        }
        let owner_id = summary
            .owner_id
            .as_deref()
            .filter(|owner| chv_common::is_safe_id(owner))
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "volume {volume_id} has no safe durable owner provenance"
                ))
            })?
            .to_string();

        let current_size = u64::try_from(summary.capacity_bytes).map_err(|_| {
            ControlPlaneServiceError::InvalidArgument(format!(
                "volume {volume_id} has invalid capacity_bytes {}",
                summary.capacity_bytes
            ))
        })?;
        let max_size = chv_hypervisor_api::resources::MAX_VOLUME_BYTES as u64;
        if current_size == 0 || current_size > max_size || i64::try_from(current_size).is_err() {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "volume {volume_id} current_size_bytes {current_size} must be between 1 and \
                 {max_size} bytes"
            )));
        }
        let new_size = request.new_size_bytes;
        if new_size == 0 || new_size > max_size || i64::try_from(new_size).is_err() {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "resize size {new_size} bytes must be between 1 and {max_size} bytes"
            )));
        }
        if new_size <= current_size {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "Core-managed volume resize is growth-only: new_size_bytes {new_size} must be \
                 greater than current_size_bytes {current_size} for volume {volume_id}"
            )));
        }
        let _ = i64::try_from(new_size).map_err(|_| {
            ControlPlaneServiceError::InvalidArgument(format!(
                "resize size {new_size} bytes exceeds the maximum persistable value {}",
                i64::MAX
            ))
        })?;

        // A caller-supplied provenance field is transport only; it must not
        // contradict the durable row. Empty/zero additive fields remain legal
        // for direct CP callers on the Core path because the durable row is
        // authoritative.
        if !request.backend_class.trim().is_empty()
            && normalize_storage_class(&request.backend_class) != backend_class
        {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "resize request backend_class '{}' does not match durable class '{backend_class}' \
                 for volume {volume_id}",
                request.backend_class
            )));
        }
        if !request.owner_id.is_empty() && request.owner_id != owner_id {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "resize request owner_id does not match durable owner provenance for volume \
                 {volume_id}"
            )));
        }
        if !request.volume_kind.is_empty() && request.volume_kind != "data" {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "resize request volume_kind '{}' does not match durable 'data' for volume \
                 {volume_id}",
                request.volume_kind
            )));
        }
        if request.current_size_bytes != 0 && request.current_size_bytes != current_size {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "resize request current_size_bytes {} does not match durable capacity_bytes \
                 {current_size} for volume {volume_id}",
                request.current_size_bytes
            )));
        }
        if !request.volume_spec_json.is_empty() {
            let spec: serde_json::Value = serde_json::from_slice(&request.volume_spec_json)
                .map_err(|error| {
                    ControlPlaneServiceError::InvalidArgument(format!(
                        "resize request volume_spec_json is not valid JSON: {error}"
                    ))
                })?;
            let object = spec.as_object().ok_or_else(|| {
                ControlPlaneServiceError::InvalidArgument(
                    "resize request volume_spec_json must be a JSON object".into(),
                )
            })?;
            for key in object.keys() {
                if key == "nfs"
                    || key.contains("nfs")
                    || matches!(key.as_str(), "mount_path" | "fsid" | "export_ref")
                {
                    return Err(ControlPlaneServiceError::InvalidArgument(format!(
                        "Core-managed local resize refuses NFS/export spec field '{key}' for \
                         volume {volume_id}"
                    )));
                }
                if !matches!(key.as_str(), "image_type" | "migratable") {
                    return Err(ControlPlaneServiceError::InvalidArgument(format!(
                        "Core-managed resize does not accept spec field '{key}' for volume \
                         {volume_id}"
                    )));
                }
            }
            if let Some(value) = object.get("image_type") {
                if !value.is_null() {
                    let declared = value.as_str().ok_or_else(|| {
                        ControlPlaneServiceError::InvalidArgument(
                            "resize spec image_type must be a string".into(),
                        )
                    })?;
                    let normalized =
                        normalize_declared_image_type(declared.trim()).map_err(|reason| {
                            ControlPlaneServiceError::InvalidArgument(format!(
                                "resize spec image_type {reason}"
                            ))
                        })?;
                    if normalized != image_type {
                        return Err(ControlPlaneServiceError::InvalidArgument(format!(
                            "resize spec image_type '{normalized}' does not match durable \
                             image_type '{image_type}' for volume {volume_id}"
                        )));
                    }
                }
            }
            if let Some(value) = object.get("migratable") {
                if !value.is_null() {
                    let declared = value.as_bool().ok_or_else(|| {
                        ControlPlaneServiceError::InvalidArgument(
                            "resize spec migratable must be a boolean".into(),
                        )
                    })?;
                    if declared != summary.migratable {
                        return Err(ControlPlaneServiceError::InvalidArgument(format!(
                            "resize spec migratable {declared} does not match durable {} for \
                             volume {volume_id}",
                            summary.migratable
                        )));
                    }
                }
            }
        }

        type ResizeStateRow = (
            i64,
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<String>,
            Option<String>,
        );
        let vds: Option<ResizeStateRow> = sqlx::query_as(
            "SELECT desired_generation, attached_vm_id, resize_operation_id, resize_to_bytes, \
                    attachment_id, attachment_operation_id \
             FROM volume_desired_state WHERE volume_id = ?",
        )
        .bind(volume_id.as_str())
        .fetch_optional(self.desired_state_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read resize state for volume {volume_id}: {e}"
            ))
        })?;
        let (
            current_generation,
            attached_vm_id,
            existing_resize_owner,
            existing_resize_bytes,
            vds_attachment_id,
            vds_attachment_operation_id,
        ) = vds.ok_or_else(|| {
            ControlPlaneServiceError::FailedPrecondition(format!(
                "volume {volume_id} has no volume_desired_state row; resize generation and \
                 detachment cannot be proven"
            ))
        })?;
        let durable_attached_vm_id = attached_vm_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let requested_attached =
            (!request_attached_vm_id.is_empty()).then_some(request_attached_vm_id);
        if request.online {
            let Some((requested_vm, attachment_id)) = validate_resize_online_fields(
                true,
                volume_id.as_str(),
                &request.attached_vm_id,
                &request.attachment_id,
            )?
            else {
                return Err(ControlPlaneServiceError::InvalidArgument(
                    "online volume resize requires explicit online intent".into(),
                ));
            };
            let Some(durable_vm) = durable_attached_vm_id else {
                return Err(ControlPlaneServiceError::InvalidArgument(format!(
                    "online volume resize refuses detached volume {volume_id}; durable attachment \
                     ownership is required"
                )));
            };
            if durable_vm != requested_vm {
                return Err(ControlPlaneServiceError::InvalidArgument(format!(
                    "online resize request attached_vm_id '{requested_vm}' does not match durable \
                     attachment owner '{durable_vm}' for volume {volume_id}"
                )));
            }
            if !chv_common::is_safe_id(durable_vm) {
                return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                    "volume {volume_id} durable attachment owner '{durable_vm}' is not a safe VM id"
                )));
            }
            let (present, desired_power_state, observed_power_state) =
                load_resize_attached_vm_state(self.desired_state_repo.pool(), durable_vm)
                    .await
                    .map_err(|e| {
                        ControlPlaneServiceError::Internal(format!(
                            "failed to read power state for attached VM {durable_vm}: {e}"
                        ))
                    })?;
            if let Err(refusal) = check_resize_online_vm_state(
                present,
                desired_power_state.as_deref(),
                observed_power_state.as_deref(),
            ) {
                return Err(match refusal {
                    ResizeOnlineVmRefusal::NotFound => {
                        ControlPlaneServiceError::NotFound(refusal.message(durable_vm))
                    }
                    _ => ControlPlaneServiceError::FailedPrecondition(refusal.message(durable_vm)),
                });
            }
            // #1203: online resize is node-local to the volume's owning node.
            // Require the attached VM's authoritative placement to match it
            // and fail closed when placement is missing or unknown, before
            // any operation or resize marker is journaled.
            let vm_node_id = crate::attach_placement::resolve_vm_authoritative_node(
                self.desired_state_repo.pool(),
                durable_vm,
            )
            .await
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "failed to resolve the authoritative node for attached VM {durable_vm}: {e}"
                ))
            })?;
            if vm_node_id.as_deref() != Some(node_id.as_str()) {
                return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                    "online volume resize requires attached VM {durable_vm} to be durably placed \
                     on volume owning node {node_id}, found {:?}",
                    vm_node_id
                )));
            }
            // #1203: admission proves the durable attachment identity for
            // every operation-backed/durable row. Legacy pointer-only rows
            // (no durable id and no owning attachment operation) keep the
            // historical volume-id fallback because they predate the durable
            // identity column. Malformed or mismatched identities fail closed
            // before any operation or marker is journaled.
            let legacy_pointer_only = vds_attachment_id.is_none()
                && vds_attachment_operation_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .is_none();
            if !legacy_pointer_only {
                let resolved = chv_controlplane_store::resolve_attached_storage_attachment_id(
                    self.desired_state_repo.pool(),
                    durable_vm,
                    volume_id.as_str(),
                )
                .await
                .map_err(|e| match e {
                    chv_controlplane_store::StoreError::InvalidConfiguration { reason } => {
                        ControlPlaneServiceError::FailedPrecondition(format!(
                            "volume {volume_id} durable attachment identity for VM {durable_vm} \
                             is invalid: {reason}"
                        ))
                    }
                    other => ControlPlaneServiceError::from(other),
                })?;
                let Some(resolved) = resolved else {
                    return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                        "online resize could not resolve a durable attachment identity for \
                         volume {volume_id} on VM {durable_vm}"
                    )));
                };
                if resolved != attachment_id {
                    return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                        "online resize attachment_id '{attachment_id}' does not match durable \
                         attachment identity '{resolved}' for volume {volume_id}"
                    )));
                }
            }
        } else {
            match (durable_attached_vm_id, requested_attached) {
                (None, Some(vm_id)) => {
                    return Err(ControlPlaneServiceError::InvalidArgument(format!(
                        "resize request supplied attached_vm_id '{vm_id}' for detached volume \
                         {volume_id}; supplied-without-attachment is refused"
                    )));
                }
                (Some(durable), Some(requested)) if durable != requested => {
                    return Err(ControlPlaneServiceError::InvalidArgument(format!(
                        "resize request attached_vm_id '{requested}' does not match durable \
                         attachment owner '{durable}' for volume {volume_id}"
                    )));
                }
                (Some(durable), None) => {
                    return Err(ControlPlaneServiceError::InvalidArgument(format!(
                        "offline attached resize of volume {volume_id} requires attached_vm_id \
                         '{durable}' from durable attachment evidence"
                    )));
                }
                (None, None) => {}
                (Some(durable), Some(_)) => {
                    if !chv_common::is_safe_id(durable) {
                        return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                            "volume {volume_id} durable attachment owner '{durable}' is not a \
                             safe VM id"
                        )));
                    }
                    let (present, desired_power_state, observed_power_state) =
                        load_resize_attached_vm_state(self.desired_state_repo.pool(), durable)
                            .await
                            .map_err(|e| {
                                ControlPlaneServiceError::Internal(format!(
                                    "failed to read power state for attached VM {durable}: {e}"
                                ))
                            })?;
                    if let Err(refusal) = check_resize_attached_vm_state(
                        present,
                        desired_power_state.as_deref(),
                        observed_power_state.as_deref(),
                    ) {
                        return Err(match refusal {
                            ResizeAttachedVmRefusal::NotFound => {
                                ControlPlaneServiceError::NotFound(refusal.message(durable))
                            }
                            _ => ControlPlaneServiceError::FailedPrecondition(
                                refusal.message(durable),
                            ),
                        });
                    }
                }
            }
        }
        let expected_i64 = i64::try_from(request.expected_generation).map_err(|_| {
            ControlPlaneServiceError::InvalidArgument(format!(
                "expected_generation {} exceeds the maximum persistable value {}",
                request.expected_generation,
                i64::MAX
            ))
        })?;
        if current_generation <= 0 || current_generation != expected_i64 {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "expected_generation {} does not match volume {volume_id} current generation \
                 {current_generation}",
                request.expected_generation
            )));
        }
        if let Some(existing_owner) = existing_resize_owner {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "volume {volume_id} already has an in-flight resize operation {existing_owner}; \
                 refusing a second owner"
            )));
        }
        if existing_resize_bytes.is_some() {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "volume {volume_id} already has a pending resize marker; refusing a second \
                 resize owner"
            )));
        }

        Ok(CoreResizePlan {
            node_id: node_id.clone(),
            expected_generation: Generation::new(request.expected_generation),
            backend_class: backend_class.to_string(),
            owner_id,
            volume_kind: "data".to_string(),
            current_size_bytes: current_size,
            new_size_bytes: new_size,
            attached_vm_id: durable_attached_vm_id.map(str::to_string),
        })
    }

    /// Row 10: resolve copy authority from the durable volume-owning node.
    /// Missing/NULL/`core-native`/unknown authority fails closed.
    async fn resolve_volume_copy_authority(
        &self,
        action: &str,
        volume_id: &ResourceId,
        summary: &chv_controlplane_store::VolumeSummaryRow,
    ) -> Result<(VolumeCopyAuthority, NodeId), ControlPlaneServiceError> {
        let node_id = summary
            .node_id
            .as_deref()
            .filter(|node| !node.trim().is_empty())
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "volume {volume_id} has no owning node; {action} authority cannot be proven"
                ))
            })
            .and_then(|node| {
                NodeId::new(node).map_err(|_| {
                    ControlPlaneServiceError::FailedPrecondition(format!(
                        "volume {volume_id} has an invalid owning node id '{node}'"
                    ))
                })
            })?;
        let mode = self.node_repo.get_authority_mode(&node_id).await?;
        let authority = match mode.as_deref() {
            Some(AUTHORITY_MODE_LEGACY) => VolumeCopyAuthority::Legacy,
            Some(AUTHORITY_MODE_CORE_MANAGED) => VolumeCopyAuthority::CoreManaged,
            other => {
                return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                    "{action} on node {node_id} requires an explicit 'legacy' or \
                     'core-managed' authority, found {}",
                    other.unwrap_or("<missing>")
                )));
            }
        };
        Ok((authority, node_id))
    }

    fn core_volume_copy_key_prefix() -> String {
        format!("{VOLUME_COPY_AUTHORITY_PREFIX}{AUTHORITY_MODE_CORE_MANAGED};")
    }

    fn core_inject_nmi_key_prefix() -> String {
        format!("{INJECT_NMI_AUTHORITY_PREFIX}{AUTHORITY_MODE_CORE_MANAGED};")
    }

    /// SQL equivalent of [`snapshot_name_from_correlation`]: trim, then strip
    /// exactly the lowercase `snapshot_name=` prefix (14 ASCII bytes), then
    /// trim again. Deliberately not `LIKE`: SQLite `LIKE` is case-insensitive
    /// and treats `_` as a wildcard, neither of which matches the Rust
    /// canonicalisation.
    fn canonical_snapshot_name_sql(column: &str) -> String {
        let trimmed = format!("TRIM(COALESCE({column}, ''))");
        format!(
            "CASE WHEN SUBSTR({trimmed}, 1, 14) = 'snapshot_name=' \
             THEN TRIM(SUBSTR({trimmed}, 15)) ELSE {trimmed} END"
        )
    }

    /// Match `operations.correlation_id` against the caller's canonical copy
    /// payload. SnapshotVolume accepts both the bare accepted name and the
    /// documented `snapshot_name=<name>` legacy/hand-crafted form; other copy
    /// types keep their raw payload (for example `source=<volume>`).
    fn copy_correlation_match_sql(operation_type: &str) -> String {
        match operation_type {
            "SnapshotVolume" => format!(
                "{} = ?",
                Self::canonical_snapshot_name_sql("correlation_id")
            ),
            _ => "COALESCE(correlation_id, '') = ?".to_string(),
        }
    }

    const VOLUME_COPY_REPLAY_SELECT: &'static str =
        "SELECT operation_id, idempotency_key, status, operation_type, resource_id, \
                desired_generation, correlation_id, dispatch_node_id, error_code \
         FROM operations";

    async fn find_volume_copy_replay_by_key(
        &self,
        key: &str,
        operation_type: &str,
        volume_id: &ResourceId,
    ) -> Result<Option<CoreVolumeCopyReplay>, ControlPlaneServiceError> {
        let sql = format!(
            "{} WHERE idempotency_key = ?",
            Self::VOLUME_COPY_REPLAY_SELECT
        );
        let row: Option<VolumeCopyReplayRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(key)
            .fetch_optional(self.operation_repo.pool())
            .await
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "failed to read replayed {operation_type} operation: {e}"
                ))
            })?;
        let Some(row) = row else {
            return Ok(None);
        };
        let record = volume_copy_replay_from_row(row)?;
        if record.operation_type != operation_type
            || record.resource_id.as_deref() != Some(volume_id.as_str())
        {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} already exists for {} on resource {}, not this {} on volume {}",
                record.operation_id,
                record.operation_type,
                record.resource_id.as_deref().unwrap_or("<none>"),
                operation_type,
                volume_id
            )));
        }
        Ok(Some(record))
    }

    async fn find_core_volume_copy_replays_by_natural(
        &self,
        operation_type: &str,
        volume_id: &ResourceId,
        correlation_payload: &str,
    ) -> Result<Vec<CoreVolumeCopyReplay>, ControlPlaneServiceError> {
        let correlation_match = Self::copy_correlation_match_sql(operation_type);
        let sql = format!(
            "{} WHERE operation_type = ? AND resource_id = ? \
                AND {correlation_match} AND idempotency_key LIKE ? \
             ORDER BY requested_at ASC, operation_id ASC LIMIT 2",
            Self::VOLUME_COPY_REPLAY_SELECT
        );
        let rows: Vec<VolumeCopyReplayRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(operation_type)
            .bind(volume_id.as_str())
            .bind(correlation_payload)
            .bind(format!("{}%", Self::core_volume_copy_key_prefix()))
            .fetch_all(self.operation_repo.pool())
            .await
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "failed to read natural {operation_type} replay rows for volume {volume_id}: {e}"
                ))
            })?;
        rows.into_iter().map(volume_copy_replay_from_row).collect()
    }

    /// Row 10: natural replay candidates that still describe the current
    /// durable incarnation. Active rows are always returned so an in-flight
    /// retry still converges on its existing operation; every terminal status
    /// (including `Failed`, `Rejected`, `Cancelled`, `Stale`, and `Conflict`,
    /// not only `Succeeded`) is returned only while the artifact it describes
    /// is still the live incarnation:
    ///
    /// * `SnapshotVolume`: the volume is still live (not `Deleting` and not
    ///   removed by a succeeded `DeleteVolume`) and no later snapshot-family
    ///   operation (`SnapshotVolume`/`DeleteVolumeSnapshot`) for the canonical
    ///   snapshot name was accepted at a higher generation. A delete followed
    ///   by a recreate therefore leaves only the newest create eligible;
    ///   unrelated mutations such as attach/resize keep the still-existing
    ///   snapshot replayable.
    /// * `CloneVolume`: the target is still a live volume whose VDS row is
    ///   still owned by this clone operation and is not a `Deleting`
    ///   tombstone. Reclaiming or deleting the target removes or invalidates
    ///   that durable ownership record; unrelated attach/resize preserves it.
    ///
    /// Stale terminal rows are excluded so a dead generation's `NODE_REMOVED`
    /// refusal or retryable failure cannot be revived or create a `LIMIT 2`
    /// ambiguity for a fresh incarnation. The authority-downgrade refusal
    /// continues to use the unfiltered query: even a stale Core row must
    /// prevent a legacy downgrade.
    async fn find_current_core_volume_copy_replays_by_natural(
        &self,
        operation_type: &str,
        volume_id: &ResourceId,
        correlation_payload: &str,
    ) -> Result<Vec<CoreVolumeCopyReplay>, ControlPlaneServiceError> {
        let correlation_match = Self::copy_correlation_match_sql(operation_type);
        let snapshot_name_operations =
            Self::canonical_snapshot_name_sql("operations.correlation_id");
        let snapshot_name_later = Self::canonical_snapshot_name_sql("later.correlation_id");
        let current_incarnation = match operation_type {
            "SnapshotVolume" => format!(
                "EXISTS ( \
                    SELECT 1 FROM live_volumes lv \
                    JOIN volume_desired_state vds ON vds.volume_id = lv.volume_id \
                    WHERE lv.volume_id = operations.resource_id \
                      AND COALESCE(vds.desired_status, '') <> 'Deleting' \
                 ) \
                 AND NOT EXISTS ( \
                    SELECT 1 FROM operations later \
                    WHERE LOWER(later.resource_kind) = 'volume' \
                      AND later.resource_id = operations.resource_id \
                      AND ({snapshot_name_later}) = ({snapshot_name_operations}) \
                      AND later.operation_id <> operations.operation_id \
                      AND later.operation_type IN ('SnapshotVolume', 'DeleteVolumeSnapshot') \
                      AND COALESCE(later.desired_generation, 0) > \
                          COALESCE(operations.desired_generation, 0) \
                 )"
            ),
            "CloneVolume" => "EXISTS ( \
                    SELECT 1 FROM live_volumes lv \
                    JOIN volume_desired_state vds ON vds.volume_id = lv.volume_id \
                    WHERE lv.volume_id = operations.resource_id \
                      AND vds.clone_operation_id = operations.operation_id \
                      AND COALESCE(vds.desired_status, '') <> 'Deleting' \
                 )"
            .to_string(),
            other => {
                return Err(ControlPlaneServiceError::Internal(format!(
                    "natural copy replay lookup does not support operation type {other}"
                )));
            }
        };
        let sql = format!(
            "{} WHERE operation_type = ? AND resource_id = ? \
                AND {correlation_match} AND idempotency_key LIKE ? \
                AND ( \
                    status IN ('Pending', 'Accepted', 'Running', 'RetryPending', \
                               'AwaitingOperatorInput') \
                    OR ({current_incarnation}) \
                ) \
             ORDER BY requested_at ASC, operation_id ASC LIMIT 2",
            Self::VOLUME_COPY_REPLAY_SELECT
        );
        let rows: Vec<VolumeCopyReplayRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(operation_type)
            .bind(volume_id.as_str())
            .bind(correlation_payload)
            .bind(format!("{}%", Self::core_volume_copy_key_prefix()))
            .fetch_all(self.operation_repo.pool())
            .await
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "failed to read current natural {operation_type} replay rows for volume {volume_id}: {e}"
                ))
            })?;
        rows.into_iter().map(volume_copy_replay_from_row).collect()
    }

    fn validate_core_volume_copy_replay(
        &self,
        record: CoreVolumeCopyReplay,
        meta: &proto::RequestMeta,
        operation_type: &str,
        volume_id: &ResourceId,
        correlation_payload: &str,
        node_id: &NodeId,
    ) -> Result<CoreVolumeCopyReplay, ControlPlaneServiceError> {
        if record.operation_type != operation_type
            || record.resource_id.as_deref() != Some(volume_id.as_str())
        {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} already exists for {} on resource {}, not this {} on volume {}",
                record.operation_id,
                record.operation_type,
                record.resource_id.as_deref().unwrap_or("<none>"),
                operation_type,
                volume_id
            )));
        }
        if chv_controlplane_store::volume_copy_authority_from_key(&record.idempotency_key)
            != Some(AUTHORITY_MODE_CORE_MANAGED)
        {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} lacks the durable Core-managed copy authority marker; \
                 refusing to replay it as a Core-managed {operation_type}",
                record.operation_id
            )));
        }
        let correlation_matches = match operation_type {
            "SnapshotVolume" => {
                snapshot_name_from_correlation(record.correlation_id.as_deref())
                    == Some(correlation_payload)
            }
            _ => record.correlation_id.as_deref() == Some(correlation_payload),
        };
        if !correlation_matches {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} was journaled for payload '{}', not '{}'",
                record.operation_id,
                record.correlation_id.as_deref().unwrap_or("<missing>"),
                correlation_payload
            )));
        }
        let desired_generation = record.desired_generation.ok_or_else(|| {
            ControlPlaneServiceError::FailedPrecondition(format!(
                "Core copy operation {} has no positive durable desired_generation; replay authority cannot be proven",
                record.operation_id
            ))
        })?;
        if meta.desired_state_version != DESIRED_GENERATION_AUTO {
            let requested = Self::desired_generation_from_meta(meta)?;
            if requested != desired_generation {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "operation {} was journaled with desired_generation {}, not {}; a replay \
                     must repeat the original dispatch generation",
                    record.operation_id, desired_generation, requested
                )));
            }
        }
        if let Some(dispatch_node) = record.dispatch_node_id.as_deref() {
            if !dispatch_node.trim().is_empty() && dispatch_node != node_id.as_str() {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "operation {} was journaled on node {dispatch_node}, not current volume node {node_id}",
                    record.operation_id
                )));
            }
        }
        Ok(CoreVolumeCopyReplay {
            desired_generation: Some(desired_generation),
            ..record
        })
    }

    async fn lookup_core_volume_copy_replay(
        &self,
        meta: &proto::RequestMeta,
        operation_type: &str,
        node_id: &NodeId,
        volume_id: &ResourceId,
        correlation_payload: &str,
        discriminator: &str,
    ) -> Result<Option<CoreVolumeCopyReplay>, ControlPlaneServiceError> {
        let prefix = Self::core_volume_copy_key_prefix();
        let record = if !meta.operation_id.trim().is_empty() {
            let key = format!("{prefix}request:{}", meta.operation_id.trim());
            self.find_volume_copy_replay_by_key(&key, operation_type, volume_id)
                .await?
        } else if meta.desired_state_version == DESIRED_GENERATION_AUTO {
            let mut matches = self
                .find_current_core_volume_copy_replays_by_natural(
                    operation_type,
                    volume_id,
                    correlation_payload,
                )
                .await?;
            if matches.len() > 1 {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "multiple Core-managed {operation_type} operations for volume {volume_id} \
                     and payload '{correlation_payload}' are journaled; refusing an ambiguous replay"
                )));
            }
            matches.pop()
        } else {
            let generation = Self::desired_generation_from_meta(meta)?;
            let key = format!(
                "{prefix}{operation_type}:{node_id}:{volume_id}:{generation}:{discriminator}"
            );
            self.find_volume_copy_replay_by_key(&key, operation_type, volume_id)
                .await?
        };
        record
            .map(|record| {
                self.validate_core_volume_copy_replay(
                    record,
                    meta,
                    operation_type,
                    volume_id,
                    correlation_payload,
                    node_id,
                )
            })
            .transpose()
    }

    async fn refuse_core_volume_copy_replay_on_legacy(
        &self,
        meta: &proto::RequestMeta,
        operation_type: &str,
        node_id: &NodeId,
        volume_id: &ResourceId,
        correlation_payload: &str,
        discriminator: &str,
    ) -> Result<(), ControlPlaneServiceError> {
        let prefix = Self::core_volume_copy_key_prefix();
        let core_record = if !meta.operation_id.trim().is_empty() {
            let key = format!("{prefix}request:{}", meta.operation_id.trim());
            self.find_volume_copy_replay_by_key(&key, operation_type, volume_id)
                .await?
                .is_some()
        } else if meta.desired_state_version == DESIRED_GENERATION_AUTO {
            !self
                .find_core_volume_copy_replays_by_natural(
                    operation_type,
                    volume_id,
                    correlation_payload,
                )
                .await?
                .is_empty()
        } else {
            let generation = Self::desired_generation_from_meta(meta)?;
            let key = format!(
                "{prefix}{operation_type}:{node_id}:{volume_id}:{generation}:{discriminator}"
            );
            self.find_volume_copy_replay_by_key(&key, operation_type, volume_id)
                .await?
                .is_some()
        };
        if core_record {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation for {operation_type} on volume {volume_id} was accepted as \
                 Core-managed, but the volume node is now 'legacy'; refusing to replay or \
                 downgrade that operation"
            )));
        }
        Ok(())
    }

    async fn refuse_legacy_volume_copy_replay_on_core(
        &self,
        meta: &proto::RequestMeta,
        operation_type: &str,
        node_id: &NodeId,
        volume_id: &ResourceId,
        correlation_payload: &str,
        discriminator: &str,
    ) -> Result<(), ControlPlaneServiceError> {
        let legacy_replay = if !meta.operation_id.trim().is_empty() {
            let key = format!("request:{}", meta.operation_id.trim());
            self.find_volume_copy_replay_by_key(&key, operation_type, volume_id)
                .await?
                .is_some()
        } else if meta.desired_state_version == DESIRED_GENERATION_AUTO {
            let correlation_match = Self::copy_correlation_match_sql(operation_type);
            let sql = format!(
                "{} WHERE operation_type = ? AND resource_id = ? \
                    AND {correlation_match} AND idempotency_key NOT LIKE ? \
                 ORDER BY requested_at ASC, operation_id ASC LIMIT 1",
                Self::VOLUME_COPY_REPLAY_SELECT
            );
            let rows: Vec<VolumeCopyReplayRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(operation_type)
                .bind(volume_id.as_str())
                .bind(correlation_payload)
                .bind(format!("{}%", Self::core_volume_copy_key_prefix()))
                .fetch_all(self.operation_repo.pool())
                .await
                .map_err(|e| {
                    ControlPlaneServiceError::Internal(format!(
                        "failed to read legacy {operation_type} replay rows: {e}"
                    ))
                })?;
            !rows.is_empty()
        } else {
            let generation = Self::desired_generation_from_meta(meta)?;
            let key =
                format!("{operation_type}:{node_id}:{volume_id}:{generation}:{discriminator}");
            self.find_volume_copy_replay_by_key(&key, operation_type, volume_id)
                .await?
                .is_some()
        };
        if legacy_replay {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "legacy {operation_type} operation for volume {volume_id} is already journaled, \
                 but the volume node is now 'core-managed'; refusing to replay or upgrade it"
            )));
        }
        Ok(())
    }

    pub(crate) fn map_core_migration_preflight_error(error: ChvError) -> ControlPlaneServiceError {
        match error {
            ChvError::Precondition { code, reason } => ControlPlaneServiceError::ClusterApi {
                status: 409,
                code,
                message: reason,
            },
            other => ControlPlaneServiceError::ClusterApi {
                status: 409,
                code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                message: other.to_string(),
            },
        }
    }

    pub(crate) async fn observe_core_vm_state_preflight(
        &self,
        node_id: &str,
        vm_id: &str,
        operation_id: &str,
        staging_scope: Option<(&str, &str)>,
    ) -> Result<proto::ObserveVmCoreStateResponse, ControlPlaneServiceError> {
        let egress = self.node_egress.as_ref().ok_or_else(|| {
            Self::map_core_migration_preflight_error(ChvError::Precondition {
                code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                reason: "control plane has no node egress configured for Core VM observation"
                    .to_string(),
            })
        })?;
        let node = Self::parse_node_id(node_id.to_string())?;
        let resolved =
            resolve_node_endpoint(&egress.node_repo, &egress.agent_transport, node.as_str())
                .await
                .map_err(|error| {
                    Self::map_core_migration_preflight_error(ChvError::Precondition {
                        code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                        reason: format!(
                        "cannot resolve node endpoint for Core VM observation on {node_id}: {error}"
                    ),
                    })
                })?;
        let mut client = egress
            .pool
            .get_or_connect(node.as_str(), &resolved)
            .await
            .map_err(|error| {
                Self::map_core_migration_preflight_error(ChvError::Precondition {
                    code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                    reason: format!("cannot reach node {node_id} for Core VM observation: {error}"),
                })
            })?;
        let observation = match staging_scope {
            Some((migration_id, destination_operation_id)) => {
                client
                    .observe_vm_core_state_for_destination_migration(
                        node_id,
                        vm_id,
                        operation_id,
                        Some("control-plane"),
                        migration_id,
                        destination_operation_id,
                    )
                    .await
            }
            None => {
                client
                    .observe_vm_core_state(node_id, vm_id, operation_id, Some("control-plane"))
                    .await
            }
        };
        observation.map_err(|error| {
            Self::map_core_migration_preflight_error(ChvError::Precondition {
                code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                reason: format!("Core VM observation on node {node_id} failed: {error}"),
            })
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn create_and_accept_core_migration(
        &self,
        meta: &proto::RequestMeta,
        node_id: NodeId,
        vm_id: &ResourceId,
        source_node_id: &str,
        destination_node_id: &str,
        operation_id: OperationId,
        correlation_id: String,
        report: &crate::migration_core::CoreMigrationPreflightReport,
        report_json: String,
        operation_ids: &crate::migration_core::CoreOperationIds,
        source_observed_at_ms: i64,
        destination_observed_at_ms: i64,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<(), ControlPlaneServiceError> {
        // The operation row is journaled directly as Accepted in the same
        // transaction as the immutable Core row/fences, its OperationStarted
        // event, and the adopted audit row. No Pending/accept window exists.
        self.require_node_admits_operation("MigrateVm", &node_id)
            .await?;
        let now = Self::now_ms();
        let migration_id = format!("mig-{}", operation_id);
        let caller_operation_id = meta.operation_id.trim();
        let (desired_generation, idempotency_key) =
            if meta.desired_state_version == DESIRED_GENERATION_AUTO {
                let fixed = if caller_operation_id.is_empty() {
                    None
                } else {
                    Some(format!("request:{caller_operation_id}"))
                };
                (None, fixed)
            } else {
                let generation = Self::desired_generation_from_meta(meta)?;
                let fixed = if caller_operation_id.is_empty() {
                    None
                } else {
                    Some(format!("request:{caller_operation_id}"))
                };
                (Some(generation), fixed)
            };
        let requested_by = Self::normalize_requested_by(meta);
        let event = EventAppendInput {
            occurred_unix_ms: now,
            event_type: EventType::OperationStarted,
            severity: EventSeverity::Info,
            resource_kind: Some(ResourceKind::Vm),
            resource_id: Some(vm_id.clone()),
            node_id: Some(node_id.clone()),
            operation_id: Some(operation_id.clone()),
            actor_id: None,
            requested_by: requested_by.clone(),
            correlation_id: Some(correlation_id.clone()),
            message: "MigrateVm started".to_string(),
            details: None,
        };
        let new_core = chv_controlplane_store::NewCoreMigration {
            migration_id: &migration_id,
            operation_id: operation_id.as_str(),
            vm_id: vm_id.as_str(),
            source_node_id,
            destination_node_id,
            source_expected_vm_version: report.source_expected_vm_version,
            destination_expected_vm_version: report.destination_expected_vm_version,
            placement_generation: report.expected_placement_generation,
            handoff_epoch: report.handoff_epoch,
            source_core_operation_id: &operation_ids.source,
            destination_core_operation_id: &operation_ids.destination,
            cancel_source_core_operation_id: &operation_ids.cancel_source,
            cancel_destination_core_operation_id: &operation_ids.cancel_destination,
            source_observed_at_ms,
            destination_observed_at_ms,
            preflight_report_json: Some(report_json.as_str()),
        };
        let admission_input = chv_controlplane_store::CoreMigrationOperationInput {
            operation_id: operation_id.clone(),
            resource_kind: ResourceKind::Vm,
            resource_id: Some(vm_id.clone()),
            operation_type: "MigrateVm".to_string(),
            requested_by,
            updated_by: None,
            correlation_id: Some(correlation_id.clone()),
            requested_unix_ms: now,
            dispatch_node_id: None,
            admission_node_id: node_id.as_str().to_string(),
            desired_generation,
            idempotency_key,
            idempotency_discriminator: Some(correlation_id.clone()),
            event: Some(event),
            accepted_unix_ms: now,
        };
        let acceptance = self
            .operation_repo
            .create_and_accept_core_migration(chv_controlplane_store::CoreMigrationAdmission {
                input: admission_input,
                audit: audit.map(AdoptedAudit::insert),
                core: &new_core,
            })
            .await
            .map_err(|error| match error {
                chv_controlplane_store::StoreError::Conflict { reason, .. } => {
                    ControlPlaneServiceError::Conflict(reason)
                }
                chv_controlplane_store::StoreError::NotFound { .. } => {
                    Self::node_not_found(&node_id)
                }
                other => ControlPlaneServiceError::Internal(format!(
                    "failed to accept Core migration operation: {other}"
                )),
            })?;
        if acceptance.operation_id != operation_id {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {} replay resolved to unexpected operation {}",
                operation_id, acceptance.operation_id
            )));
        }
        if acceptance.enqueued {
            if let Some(audit) = audit {
                audit.mark_committed();
            }
        }
        Ok(())
    }

    /// Shared P7-5 Core fresh-migration admission used by both public
    /// `migrate_vm` and the P7-6 re-home driver. Runs the same preflight,
    /// observation, fence, and atomic acceptance sequence and returns the
    /// exact persisted fences for re-home binding.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn admit_rehome_core_migration(
        &self,
        meta: &proto::RequestMeta,
        node_id: NodeId,
        vm_id: &ResourceId,
        source_node_id: &str,
        destination_node_id: &str,
        operation_id: OperationId,
        correlation_id: String,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<RehomeCoreAdmissionOutcome, ControlPlaneServiceError> {
        let migration_id = format!("mig-{}", operation_id);
        // #1204 B4.1: refuse fresh cross-host migration of reservation-bearing
        // or pending-resize VMs before any observation, report, journal, or
        // destination staging. Persisted replays are handled by the caller's
        // replay path before this admission helper is invoked.
        crate::compute_reservation::refuse_cp_vm_migration_compute_progress(
            self.operation_repo.pool(),
            vm_id.as_str(),
        )
        .await
        .map_err(Self::map_core_migration_preflight_error)?;
        let operation_ids = crate::migration_core::core_operation_ids(&migration_id)
            .map_err(Self::map_core_migration_preflight_error)?;

        let total_timeout_seconds =
            crate::migration::MigrationConfig::from_correlation_id(&correlation_id)
                .map(|(_, _, config)| config.total_timeout_seconds)
                .unwrap_or(0);
        let deadline_unix_ms = self
            .migration_tls_policy
            .transfer_deadline_unix_ms(Self::now_ms(), total_timeout_seconds);
        let plan = crate::migration_shared::shared_preflight_for(
            self.operation_repo.pool(),
            self.migration_network_cidr,
            &self.migration_tls_policy,
            &crate::migration_shared::PreflightTarget {
                vm_id: vm_id.as_str().to_string(),
                source_node_id: source_node_id.to_string(),
                dest_node_id: destination_node_id.to_string(),
            },
            deadline_unix_ms,
        )
        .await
        .map_err(Self::map_core_migration_preflight_error)?;

        let active: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM migrations WHERE vm_id = ? \
             AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention') \
             AND migration_id != ?",
        )
        .bind(vm_id.as_str())
        .bind(&migration_id)
        .fetch_optional(self.operation_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to check active migrations for vm {}: {e}",
                vm_id
            ))
        })?;
        if active.is_some() {
            return Err(Self::map_core_migration_preflight_error(
                ChvError::Precondition {
                    code: "MIGRATION_IN_PROGRESS".to_string(),
                    reason: format!("vm {vm_id} already has a non-terminal migration"),
                },
            ));
        }

        let placement_generation: Option<i64> =
            sqlx::query_scalar("SELECT placement_generation FROM vms WHERE vm_id = ?")
                .bind(vm_id.as_str())
                .fetch_optional(self.operation_repo.pool())
                .await
                .map_err(|e| {
                    ControlPlaneServiceError::Internal(format!(
                        "failed to read placement generation for vm {}: {e}",
                        vm_id
                    ))
                })?;
        let placement_generation =
            placement_generation
                .filter(|value| *value > 0)
                .ok_or_else(|| {
                    Self::map_core_migration_preflight_error(ChvError::Precondition {
                        code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                        reason: format!(
                            "vm {vm_id} has no positive durable placement generation for Core \
                         migration"
                        ),
                    })
                })?;

        let source_observe_id =
            format!("migrate-preflight-source-{}", chv_common::gen_resource_id());
        let destination_observe_id = format!(
            "migrate-preflight-destination-{}",
            chv_common::gen_resource_id()
        );
        let source_observation = self
            .observe_core_vm_state_preflight(
                source_node_id,
                vm_id.as_str(),
                &source_observe_id,
                None,
            )
            .await?;
        let destination_observation = self
            .observe_core_vm_state_preflight(
                destination_node_id,
                vm_id.as_str(),
                &destination_observe_id,
                Some((&migration_id, operation_ids.destination.as_str())),
            )
            .await?;
        let now_ms = Self::now_ms();
        let source_version = crate::migration_core::validate_source_core_observation(
            &source_observation,
            &source_observe_id,
            source_node_id,
            vm_id.as_str(),
            now_ms,
        )
        .map_err(Self::map_core_migration_preflight_error)?;
        let destination_version = crate::migration_core::validate_destination_core_observation(
            &destination_observation,
            &destination_observe_id,
            destination_node_id,
            vm_id.as_str(),
            &migration_id,
            now_ms,
        )
        .map_err(Self::map_core_migration_preflight_error)?;

        let volume_ids: Vec<ResourceId> = plan
            .volumes
            .iter()
            .map(|volume| volume.volume_id.clone())
            .collect();
        let source_node = NodeId::new(source_node_id.to_string()).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid source node id: {e}"))
        })?;
        let destination_node = NodeId::new(destination_node_id.to_string()).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid destination node id: {e}"))
        })?;
        let handoff_epoch = VolumeLeaseRepository::new(self.operation_repo.pool().clone())
            .preflight_uniform_handoff(&volume_ids, &source_node, &destination_node, None)
            .await
            .map_err(|error| {
                Self::map_core_migration_preflight_error(ChvError::Precondition {
                    code: "MIGRATION_LEASE_CONFLICT".to_string(),
                    reason: format!(
                        "cannot establish one uniform positive handoff epoch for every volume: \
                         {error}"
                    ),
                })
            })?;

        let (definition, definition_json) =
            crate::migration_core::build_core_destination_definition(
                self.operation_repo.pool(),
                vm_id.as_str(),
                destination_node_id,
                &self.migration_kernel_path,
                &self.migration_firmware_path,
            )
            .await
            .map_err(Self::map_core_migration_preflight_error)?;
        if definition.id.as_str() != vm_id.as_str() {
            return Err(Self::map_core_migration_preflight_error(
                ChvError::Precondition {
                    code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                    reason: "canonical destination definition VM id mismatch".to_string(),
                },
            ));
        }
        // #1204 B4.1 defense-in-depth: the CP destination definition is derived
        // from existing DB columns only; if it ever carries reservation fields,
        // refuse before report persistence/acceptance/staging.
        if definition.compute.has_reservation()
            || cellhv_core_types::json_bytes_have_compute_reservation_fields(
                definition_json.as_bytes(),
            )
        {
            return Err(Self::map_core_migration_preflight_error(
                ChvError::Precondition {
                    code: cellhv_core_types::COMPUTE_RESERVATION_MIGRATION_UNSUPPORTED
                        .to_string(),
                    reason: format!(
                        "vm {vm_id} canonical destination definition carries create-time compute reservation fields; cross-host migration is refused in B4.1"
                    ),
                },
            ));
        }
        let report = crate::migration_core::CoreMigrationPreflightReport::new(
            definition_json,
            placement_generation as u64,
            source_version.expected_vm_version,
            destination_version.expected_vm_version,
            handoff_epoch,
        );
        let report_json = report
            .to_json()
            .map_err(Self::map_core_migration_preflight_error)?;
        self.create_and_accept_core_migration(
            meta,
            node_id,
            vm_id,
            source_node_id,
            destination_node_id,
            operation_id.clone(),
            correlation_id,
            &report,
            report_json,
            &operation_ids,
            source_version.observed_at_ms,
            destination_version.observed_at_ms,
            audit,
        )
        .await?;
        Ok(RehomeCoreAdmissionOutcome {
            operation_id,
            migration_id,
            destination_node_id: destination_node_id.to_string(),
        })
    }

    async fn accept_persisted_core_migration_replay(
        &self,
        meta: &proto::RequestMeta,
        request: PersistedCoreMigrationReplayRequest<'_>,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<(), ControlPlaneServiceError> {
        let validated = crate::migration_core::validate_persisted_core_migration_row(request.row)
            .map_err(|error| match error {
            ChvError::Precondition { code, reason } if code == "MIGRATION_CORE_LANE_MISMATCH" => {
                ControlPlaneServiceError::Conflict(reason)
            }
            ChvError::Precondition { code, reason }
                if code == "MIGRATION_CORE_FENCE_MISMATCH"
                    || code == "MIGRATION_CORE_ACCEPT_INCOMPLETE" =>
            {
                ControlPlaneServiceError::Conflict(format!("{code}: {reason}"))
            }
            other => Self::map_core_migration_preflight_error(other),
        })?;
        if request.row.vm_id != request.vm_id.as_str()
            || request.row.source_node_id != request.source_node_id
            || request.row.destination_node_id != request.destination_node_id
            || request.row.mode != "shared_storage_memory"
        {
            return Err(ControlPlaneServiceError::Conflict(
                "MIGRATION_CORE_FENCE_MISMATCH: persisted Core migration identity does not match \
                 the replay request"
                    .to_string(),
            ));
        }
        let operation_id = OperationId::new(request.row.operation_id.clone()).map_err(|e| {
            ControlPlaneServiceError::Internal(format!("invalid persisted operation id: {e}"))
        })?;
        self.create_and_accept_core_migration(
            meta,
            request.node_id,
            request.vm_id,
            request.source_node_id,
            request.destination_node_id,
            operation_id,
            request.correlation_id,
            &validated.report,
            validated.report_json,
            &validated.operation_ids,
            validated.source_observed_at_ms,
            validated.destination_observed_at_ms,
            audit,
        )
        .await
    }
    /// #1213: resolve the VM's durable node and require exact `core-managed`
    /// authority for media/boot-order operations. Missing/NULL/legacy/
    /// `core-native`/unknown authority fails closed with no legacy fallback.
    async fn resolve_media_boot_authority(
        &self,
        vm_id: &ResourceId,
    ) -> Result<NodeId, ControlPlaneServiceError> {
        let vm_node: Option<Option<String>> = sqlx::query_scalar(
            r#"
            SELECT COALESCE(vds.target_node_id, v.node_id)
            FROM live_vms v
            LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
            WHERE v.vm_id = ?
            "#,
        )
        .bind(vm_id.as_str())
        .fetch_optional(self.desired_state_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to resolve placement for vm {vm_id}: {e}"
            ))
        })?;
        let Some(vm_node) = vm_node else {
            return Err(ControlPlaneServiceError::NotFound(format!(
                "vm {vm_id} not found; ISO media/boot-order authority cannot be proven"
            )));
        };
        let node_id = vm_node
            .as_deref()
            .filter(|node| !node.trim().is_empty())
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "vm {vm_id} has no owning node; ISO media/boot-order authority cannot be \
                     proven"
                ))
            })
            .and_then(|node| {
                NodeId::new(node).map_err(|_| {
                    ControlPlaneServiceError::FailedPrecondition(format!(
                        "vm {vm_id} has an invalid owning node id '{node}'"
                    ))
                })
            })?;
        let mode = self.node_repo.get_authority_mode(&node_id).await?;
        if mode.as_deref() != Some(AUTHORITY_MODE_CORE_MANAGED) {
            return Err(match mode.as_deref() {
                Some(AUTHORITY_MODE_LEGACY) => ControlPlaneServiceError::Unsupported(
                    "ISO media/boot-order operations require core-managed mode".into(),
                ),
                other => ControlPlaneServiceError::FailedPrecondition(format!(
                    "ISO media/boot-order operations on node {node_id} require explicit \
                     'core-managed' authority with no legacy fallback; found {}",
                    match other {
                        Some(value) => format!("'{value}'"),
                        None => "missing/NULL".to_string(),
                    }
                )),
            });
        }
        Ok(node_id)
    }

    async fn ensure_media_boot_capability(
        &self,
        node_id: &NodeId,
        capability: &str,
        operation: &str,
    ) -> Result<(), ControlPlaneServiceError> {
        let advertised = self
            .node_repo
            .has_feature_capability(node_id, capability)
            .await?;
        if !advertised {
            return Err(ControlPlaneServiceError::ClusterApi {
                status: 501,
                code: "FEATURE_UNAVAILABLE".to_string(),
                message: format!(
                    "{capability} capability is not durably advertised by owning node \
                     {node_id}; refusing {operation} before journaling"
                ),
            });
        }
        Ok(())
    }

    async fn ensure_vm_stopped_for_media_boot(
        &self,
        vm_id: &ResourceId,
    ) -> Result<MediaBootVmState, ControlPlaneServiceError> {
        let state = crate::media_boot::load_media_boot_vm_state(
            self.desired_state_repo.pool(),
            vm_id.as_str(),
        )
        .await?;
        match state {
            Some(state) if state.is_durably_stopped() => Ok(state),
            _ => Err(ControlPlaneServiceError::Unsupported(
                MEDIA_BOOT_STOPPED_MESSAGE.to_string(),
            )),
        }
    }

    async fn media_boot_replay_exists(
        &self,
        meta: &proto::RequestMeta,
        operation_type: &str,
        vm_id: &ResourceId,
    ) -> Result<bool, ControlPlaneServiceError> {
        let caller_operation_id = meta.operation_id.trim();
        if caller_operation_id.is_empty() {
            return Ok(false);
        }
        let key = format!("request:{caller_operation_id}");
        Ok(self
            .operation_repo
            .recorded_control_plane_operation_by_key(&key, operation_type, "vm", vm_id.as_str())
            .await?
            .is_some())
    }

    async fn ensure_media_boot_replay_matches(
        &self,
        operation_id: &OperationId,
        operation_type: &str,
        vm_id: &ResourceId,
        correlation: &MediaBootCorrelation,
    ) -> Result<(), ControlPlaneServiceError> {
        let row: Option<(String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT operation_type, resource_id, correlation_id \
             FROM operations WHERE operation_id = ?",
        )
        .bind(operation_id.as_str())
        .fetch_optional(self.operation_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read replayed {operation_type} operation {operation_id}: {e}"
            ))
        })?;
        let Some((recorded_type, recorded_resource, recorded_correlation)) = row else {
            return Err(ControlPlaneServiceError::Internal(format!(
                "replayed {operation_type} operation {operation_id} disappeared from the journal"
            )));
        };
        if recorded_type != operation_type || recorded_resource.as_deref() != Some(vm_id.as_str()) {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {operation_id} already exists for {recorded_type} on resource {}, \
                 not this {operation_type} on resource {vm_id}",
                recorded_resource.as_deref().unwrap_or("<none>")
            )));
        }
        let recorded = crate::media_boot::decode_correlation(recorded_correlation.as_deref())
            .map_err(|error| {
                ControlPlaneServiceError::Conflict(format!(
                    "operation {operation_id} has no valid ISO media/boot-order correlation \
                     payload: {error}"
                ))
            })?;
        if !replay_correlation_matches(&recorded, correlation) {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "operation {operation_id} already exists with a different ISO media/boot-order \
                 request"
            )));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn accept_core_media_boot_operation(
        &self,
        operation_type: &str,
        vm_node_id: NodeId,
        vm_id: &ResourceId,
        meta: &proto::RequestMeta,
        correlation: &MediaBootCorrelation,
        audit: Option<&AdoptedAudit<'_>>,
        success_summary: &str,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let correlation_json = crate::media_boot::encode_correlation(correlation)?;
        let discriminator = match operation_type {
            "AttachIsoMedia" => {
                let source_path = correlation
                    .attachment
                    .as_ref()
                    .map(|attachment| attachment.source_path.as_str())
                    .unwrap_or("");
                format!(
                    "attachment_id={}:source_path={}",
                    correlation.attachment_id, source_path
                )
            }
            "DetachIsoMedia" => format!("attachment_id={}", correlation.attachment_id),
            "UpdateBootOrder" => format!(
                "ordered_attachment_ids={}",
                correlation
                    .ordered_attachment_ids
                    .as_deref()
                    .unwrap_or(&[])
                    .join(",")
            ),
            _ => {
                return Err(ControlPlaneServiceError::Internal(format!(
                    "unsupported media/boot-order operation type '{operation_type}'"
                )))
            }
        };
        // #1213: the media caller observation fences the VM desired
        // generation, but the operation/dispatch generation is always the
        // durable auto-reserved generation. Never feed the caller's
        // `expected_generation` into `meta.desired_state_version`.
        let expected_generation = correlation.expected_generation.map(Generation::new);
        let (operation_id, _, operation_created) = self
            .create_operation_and_emit_with_correlation_and_dispatch(
                operation_type,
                vm_node_id.clone(),
                ResourceKind::Vm,
                Some(vm_id.clone()),
                meta,
                Some(discriminator),
                Some(correlation_json),
                Some(vm_node_id.as_str()),
                None,
                expected_generation,
                None,
                None,
                None,
            )
            .await?;
        if !operation_created {
            self.ensure_media_boot_replay_matches(
                &operation_id,
                operation_type,
                vm_id,
                correlation,
            )
            .await?;
            let outcome = self
                .operation_repo
                .operation_outcome_details(&operation_id)
                .await?;
            let Some((status, error_code, error_message)) = outcome else {
                return Err(ControlPlaneServiceError::Internal(format!(
                    "replayed {operation_type} operation {operation_id} disappeared from the journal"
                )));
            };
            if status == "Failed" && error_code.as_deref() == Some("NODE_REMOVED") {
                return Err(Self::node_removed_during_admission());
            }
            if status != "Pending" {
                if matches!(
                    status.as_str(),
                    "Succeeded" | "Accepted" | "Running" | "RetryPending" | "AwaitingOperatorInput"
                ) {
                    return Ok(Self::ok_ack(&operation_id, success_summary));
                }
                return Ok(Self::recorded_terminal_failure_ack(
                    &operation_id,
                    operation_type,
                    &status,
                    error_code.as_deref(),
                    error_message.as_deref(),
                ));
            }
        }
        let revert = correlation.revert.clone();
        let attachment_id = correlation.attachment_id.clone();
        let vm_id_for_persist = vm_id.clone();
        let ordered_for_persist = correlation
            .ordered_attachment_ids
            .clone()
            .unwrap_or_default();
        self.persist_intent_and_accept_adopted(&operation_id, audit, || async {
            match operation_type {
                "AttachIsoMedia" => {
                    let expected = revert
                        .media
                        .as_ref()
                        .and_then(|media| media.expected.clone())
                        .ok_or_else(|| {
                            ControlPlaneServiceError::Internal(
                                "ISO media attach correlation has no expected row".into(),
                            )
                        })?;
                    self.desired_state_repo
                        .upsert_vm_media(&expected, audit.map(AdoptedAudit::insert))
                        .await
                        .map_err(ControlPlaneServiceError::from)
                }
                "DetachIsoMedia" => self
                    .desired_state_repo
                    .delete_vm_media(
                        &vm_id_for_persist,
                        &attachment_id,
                        audit.map(AdoptedAudit::insert),
                    )
                    .await
                    .map(|_| ())
                    .map_err(ControlPlaneServiceError::from),
                "UpdateBootOrder" => self
                    .desired_state_repo
                    .set_vm_boot_order(
                        &vm_id_for_persist,
                        &ordered_for_persist,
                        audit.map(AdoptedAudit::insert),
                    )
                    .await
                    .map_err(ControlPlaneServiceError::from),
                other => Err(ControlPlaneServiceError::Internal(format!(
                    "unsupported media/boot-order operation type '{other}'"
                ))),
            }
        })
        .await?;
        Ok(Self::ok_ack(&operation_id, success_summary))
    }
}

/// #1208: map an image relay error to a typed control-plane error preserving
/// the contract HTTP status/code (old node UNIMPLEMENTED -> 501
/// FEATURE_UNAVAILABLE, node unreachable -> 503 NODE_UNAVAILABLE, etc.).
fn map_image_control_error(error: chv_errors::ChvError, surface: &str) -> ControlPlaneServiceError {
    use chv_errors::ChvError;
    match error {
        ChvError::Unimplemented { reason } => ControlPlaneServiceError::ClusterApi {
            status: 501,
            code: "FEATURE_UNAVAILABLE".to_string(),
            message: if reason.trim().is_empty() {
                format!("{surface} is not implemented by this node")
            } else {
                reason
            },
        },
        ChvError::Precondition { code, reason } => {
            let status = match code.as_str() {
                "INVALID_ARGUMENT"
                | "INVALID_IMAGE_FORMAT"
                | "IMAGE_SIZE_MISMATCH"
                | "IMAGE_CHECKSUM_MISMATCH"
                | "IMAGE_LOCAL_BACKEND_REQUIRED" => 422,
                "INSUFFICIENT_STORAGE" | "RESOURCE_EXHAUSTED" => 507,
                "UPLOAD_CANCELLED" => 408,
                "OUTCOME_UNKNOWN" => 502,
                _ => 409,
            };
            ControlPlaneServiceError::ClusterApi {
                status,
                code,
                message: reason,
            }
        }
        ChvError::OutcomeUnknown { operation, reason } => ControlPlaneServiceError::ClusterApi {
            status: 502,
            code: "OUTCOME_UNKNOWN".to_string(),
            message: format!("{operation}: {reason}"),
        },
        ChvError::InvalidArgument { field, reason } => {
            ControlPlaneServiceError::InvalidArgument(format!("{field}: {reason}"))
        }
        ChvError::NotFound { resource, id } => {
            ControlPlaneServiceError::NotFound(format!("{resource} {id} not found"))
        }
        ChvError::AlreadyExists { resource, id } => ControlPlaneServiceError::ClusterApi {
            status: 409,
            code: "ALREADY_EXISTS".to_string(),
            message: format!("{resource} {id} already exists"),
        },
        ChvError::Conflict { resource, id } => {
            ControlPlaneServiceError::Conflict(format!("{resource}: {id}"))
        }
        ChvError::ResourceExhausted { reason } => ControlPlaneServiceError::ClusterApi {
            status: 507,
            code: "RESOURCE_EXHAUSTED".to_string(),
            message: reason,
        },
        ChvError::BackendUnavailable { backend, reason } => {
            ControlPlaneServiceError::NodeUnavailable(format!(
                "{surface} unavailable via {backend}: {reason}"
            ))
        }
        ChvError::Internal { reason } => ControlPlaneServiceError::Internal(reason),
        other => ControlPlaneServiceError::Internal(format!("{surface} failed: {other}")),
    }
}

#[cfg(test)]
mod image_control_error_mapping_tests {
    use super::map_image_control_error;
    use crate::ControlPlaneServiceError;
    use chv_errors::ChvError;

    #[test]
    fn old_node_unimplemented_maps_to_typed_feature_unavailable_501() {
        let mapped = map_image_control_error(
            ChvError::Unimplemented {
                reason: "old node does not implement ImageService".into(),
            },
            "image upload",
        );
        match mapped {
            ControlPlaneServiceError::ClusterApi {
                status,
                code,
                message,
            } => {
                assert_eq!(status, 501);
                assert_eq!(code, "FEATURE_UNAVAILABLE");
                assert!(message.contains("old node"));
            }
            other => panic!("expected 501 FEATURE_UNAVAILABLE, got {other:?}"),
        }
    }

    #[test]
    fn precondition_codes_map_to_truthful_http_statuses() {
        for (code, expected_status) in [
            ("INVALID_IMAGE_FORMAT", 422),
            ("IMAGE_SIZE_MISMATCH", 422),
            ("IMAGE_CHECKSUM_MISMATCH", 422),
            ("IMAGE_LOCAL_BACKEND_REQUIRED", 422),
            ("INSUFFICIENT_STORAGE", 507),
            ("RESOURCE_EXHAUSTED", 507),
            ("UPLOAD_CANCELLED", 408),
            ("OUTCOME_UNKNOWN", 502),
            ("IMAGE_UPLOAD_PENDING", 409),
            ("IMAGE_IN_USE", 409),
        ] {
            let mapped = map_image_control_error(
                ChvError::Precondition {
                    code: code.into(),
                    reason: "detail".into(),
                },
                "image upload",
            );
            match mapped {
                ControlPlaneServiceError::ClusterApi {
                    status,
                    code: got,
                    message,
                } => {
                    assert_eq!(status, expected_status, "code={code}");
                    assert_eq!(got, code);
                    assert_eq!(message, "detail");
                }
                other => panic!("expected ClusterApi for {code}, got {other:?}"),
            }
        }
        let mapped = map_image_control_error(
            ChvError::BackendUnavailable {
                backend: "stord".into(),
                reason: "socket down".into(),
            },
            "image upload",
        );
        assert!(
            matches!(mapped, ControlPlaneServiceError::NodeUnavailable(msg) if msg.contains("socket down"))
        );
        let mapped = map_image_control_error(
            ChvError::InvalidArgument {
                field: "image_id".into(),
                reason: "unsafe".into(),
            },
            "image upload",
        );
        assert!(matches!(
            mapped,
            ControlPlaneServiceError::InvalidArgument(_)
        ));
    }
}

#[async_trait]
impl LifecycleService for LifecycleServiceImplementation {
    async fn create_vm(
        &self,
        request: proto::CreateVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let vm = request
            .vm
            .ok_or_else(|| ControlPlaneServiceError::InvalidArgument("missing vm".into()))?;
        let vm_id = Self::parse_vm_id(vm.vm_id)?;

        // #1204 B4.1: raw reservation keys must be detected before the tolerant
        // `VmSpec` deserializer can silently drop them. The CP has no durable
        // reservation carrier, so refusal happens before journaling or any
        // desired-state/audit write.
        if cellhv_core_types::json_bytes_have_compute_reservation_fields(&vm.vm_spec_json) {
            return Err(
                crate::compute_reservation::refuse_reservation_bearing_cp_spec(
                    Some(node_id.as_str()),
                    self.compute_reservation_support_cache.as_ref(),
                    Self::now_ms(),
                    "vm create",
                ),
            );
        }

        let spec: VmSpec = if vm.vm_spec_json.is_empty() {
            VmSpec {
                cpu_count: None,
                memory_bytes: None,
                image_ref: None,
                boot_mode: None,
                desired_power_state: None,
                balloon: None,
            }
        } else {
            serde_json::from_slice(&vm.vm_spec_json).map_err(|e| {
                ControlPlaneServiceError::InvalidArgument(format!("invalid vm_spec_json: {}", e))
            })?
        };

        let balloon = validated_vm_spec_balloon(&spec)?;

        // #379 DP4: accept-time capability check — every class the
        // request's disk specs name (a classless disk names `local`) must
        // be offered by the node this create journals on, the same node
        // the orchestrator later dispatches to. Before any journaling:
        // a rejection leaves no operations row and no desired-state
        // intent. Fails OPEN on a node that never reported classes.
        for class in Self::vm_spec_disk_classes(&vm.vm_spec_json) {
            self.ensure_node_offers_storage_class(&node_id, class.as_deref(), "vm create")
                .await?;
            // E07.2b: `nfs` additionally requires fresh, eligible, and
            // advertised export facts. Fail closed (503), before any
            // journaling, so the volume can never land on an unmounted
            // path.
            if class.as_deref() == Some("nfs") {
                self.ensure_node_nfs_placement(&node_id, "vm create")
                    .await?;
            }
        }

        // #1256 slice 2: create has no per-request hugepage fields, so its
        // effective policy is the global hypervisor setting. Enforce the
        // target node's durable accounting capability before journaling or
        // desired-state mutation; the node stays schedulable for other work.
        let global_memory_hugepages =
            crate::hugepage::load_global_memory_hugepages(self.operation_repo.pool())
                .await
                .map_err(|error| ControlPlaneServiceError::Internal(error.to_string()))?;
        if global_memory_hugepages {
            let advertised = self
                .node_repo
                .has_feature_capability(
                    &node_id,
                    chv_common::hypervisor::HUGE_PAGE_ACCOUNTING_CAPABILITY,
                )
                .await?;
            if !advertised {
                return Err(ControlPlaneServiceError::ClusterApi {
                    status: 501,
                    code: "FEATURE_UNAVAILABLE".to_string(),
                    message: format!(
                        "node {} does not advertise {}; global memory_hugepages=true requires hugepage policy accounting and the node remains schedulable for other work",
                        node_id.as_str(),
                        chv_common::hypervisor::HUGE_PAGE_ACCOUNTING_CAPABILITY
                    ),
                });
            }
        }

        let (operation_id, desired_generation, _operation_created) = self
            .create_operation_and_emit(
                "CreateVm",
                node_id.clone(),
                ResourceKind::Vm,
                Some(vm_id.clone()),
                &meta,
                Some(String::from_utf8_lossy(&vm.vm_spec_json).into_owned()),
            )
            .await?;

        self.persist_intent_and_accept_adopted(&operation_id, audit, || async {
            self.desired_state_repo
                .upsert_vm(
                    &VmDesiredStateInput {
                        vm_id: vm_id.clone(),
                        node_id: Some(node_id.clone()),
                        display_name: vm_id.as_str().into(),
                        tenant_id: None,
                        placement_policy: None,
                        desired_generation,
                        desired_status: None,
                        requested_by: Self::normalize_requested_by(&meta),
                        updated_by: None,
                        target_node_id: Some(node_id.clone()),
                        cpu_count: spec.cpu_count,
                        memory_bytes: spec.memory_bytes,
                        image_ref: spec.image_ref,
                        boot_mode: spec.boot_mode,
                        desired_power_state: Some("Created".into()),
                        vsock_enabled: None,
                        balloon,
                        platform_uuid: Some(chv_common::platform::generate_platform_uuid()),
                        boot_order: None,
                        requested_unix_ms: Self::now_ms(),
                        boot: None,
                    },
                    audit.map(AdoptedAudit::insert),
                )
                .await
        })
        .await?;

        Ok(Self::ok_ack(&operation_id, "create vm accepted"))
    }

    async fn start_vm(
        &self,
        request: proto::StartVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let vm_id = Self::parse_vm_id(request.vm_id)?;

        // E07: starting a VM is a new placement of its attached linked NFS
        // disks. A disabled/unknown export must refuse synchronously before
        // journaling; unlinked disks keep the legacy path unchanged.
        let linked_exports: Vec<String> = sqlx::query_scalar(
            r#"
            SELECT DISTINCT v.export_ref
            FROM volume_desired_state vds
            JOIN volumes v ON v.volume_id = vds.volume_id
            WHERE vds.attached_vm_id = ?
              AND v.storage_class = 'nfs'
              AND v.export_ref IS NOT NULL
            "#,
        )
        .bind(vm_id.as_str())
        .fetch_all(self.operation_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read linked nfs exports for vm {}: {e}",
                vm_id.as_str()
            ))
        })?;
        for export_ref in linked_exports {
            self.ensure_linked_export_resolution(
                &export_ref,
                &node_id,
                "vm start",
                chv_controlplane_store::ExportResolveMode::Placement,
            )
            .await?;
        }

        // E08 D-E08-6: refuse a VM start synchronously at accept time while
        // any attached volume has a non-terminal offline migration. The
        // dispatch arm repeats this as defense in depth, but an accepted
        // operation the dispatcher will always refuse is a truth gap.
        crate::volume_migration::ensure_vm_volumes_not_migrating(
            self.operation_repo.pool(),
            vm_id.as_str(),
        )
        .await
        .map_err(|error| match error {
            ChvError::Precondition { code, reason } => ControlPlaneServiceError::ClusterApi {
                status: 409,
                code,
                message: reason,
            },
            other => ControlPlaneServiceError::Internal(other.to_string()),
        })?;

        let (operation_id, desired_generation, _operation_created) = self
            .create_operation_and_emit(
                "StartVm",
                node_id.clone(),
                ResourceKind::Vm,
                Some(vm_id.clone()),
                &meta,
                None,
            )
            .await?;

        self.persist_intent_and_accept_adopted(&operation_id, audit, || async {
            self.desired_state_repo
                .set_vm_power_state(
                    &VmPowerStatePatchInput {
                        vm_id: vm_id.clone(),
                        desired_generation,
                        desired_status: None,
                        requested_by: Self::normalize_requested_by(&meta),
                        updated_by: None,
                        target_node_id: Some(node_id.clone()),
                        desired_power_state: Some("Running".into()),
                        requested_unix_ms: Self::now_ms(),
                    },
                    audit.map(AdoptedAudit::insert),
                )
                .await
        })
        .await?;

        Ok(Self::ok_ack(&operation_id, "start vm accepted"))
    }

    async fn stop_vm(
        &self,
        request: proto::StopVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let vm_id = Self::parse_vm_id(request.vm_id)?;

        let operation_type = if request.force {
            "ForceStopVm"
        } else {
            "StopVm"
        };
        let (operation_id, desired_generation, _operation_created) = self
            .create_operation_and_emit(
                operation_type,
                node_id.clone(),
                ResourceKind::Vm,
                Some(vm_id.clone()),
                &meta,
                Some(format!("force={}", request.force)),
            )
            .await?;

        // Read the tombstone *after* journaling: the operation now exists, so
        // a removal that commits from here cannot slip between a stale read
        // and the INSERT. If it already committed, the cleanup completes in
        // the control plane.
        let removed = self.node_is_removed(&node_id).await?;

        let persist = || async {
            self.desired_state_repo
                .set_vm_power_state(
                    &VmPowerStatePatchInput {
                        vm_id: vm_id.clone(),
                        desired_generation,
                        desired_status: None,
                        requested_by: Self::normalize_requested_by(&meta),
                        updated_by: None,
                        target_node_id: Some(node_id.clone()),
                        desired_power_state: Some("Stopped".into()),
                        requested_unix_ms: Self::now_ms(),
                    },
                    audit.map(AdoptedAudit::insert),
                )
                .await
        };
        if removed {
            // Host is gone; there is no agent to stop. Removal already
            // confirmed the VM stopped before tombstoning, so this is a
            // control-plane terminal cleanup.
            self.persist_intent_and_succeed_adopted(&operation_id, audit, persist)
                .await?;
            return Ok(Self::ok_ack(
                &operation_id,
                "stop vm accepted (node removed)",
            ));
        }

        let accepted = match self
            .persist_cleanup_intent_and_accept_adopted(&operation_id, audit, persist)
            .await
        {
            Ok(accepted) => accepted,
            // Removal committed after the tombstone read but before
            // acceptance. The intent has still been persisted.
            Err(err) if Self::is_removal_race(&err) => false,
            Err(err) => return Err(err),
        };
        // Removal can commit between the post-journal read and acceptance.
        // `accept_if_pending` may resurrect a prior business failure, so an
        // accepted row is not enough: re-check the tombstone before trusting
        // agent dispatch.
        let must_complete = (accepted && self.node_is_removed(&node_id).await?)
            || (!accepted && self.cleanup_needs_completion(&operation_id).await?);
        if accepted && !must_complete {
            return Ok(Self::ok_ack(&operation_id, "stop vm accepted"));
        }

        // A replay of an earlier terminal cleanup, a retry after a failed
        // persistence, or a removal race completes in the control plane. Only
        // outcomes this cleanup can truthfully supersede are rewritten.
        if must_complete {
            let completed = self
                .operation_repo
                .complete_cleanup_succeeded(&operation_id, None, Self::now_ms())
                .await?;
            if !completed && !self.operation_succeeded(&operation_id).await? {
                return Err(ControlPlaneServiceError::Internal(format!(
                    "cleanup could not terminalize operation {operation_id}"
                )));
            }
        }
        Ok(Self::ok_ack(
            &operation_id,
            "stop vm accepted (node removed)",
        ))
    }

    async fn reboot_vm(
        &self,
        request: proto::RebootVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let vm_id = Self::parse_vm_id(request.vm_id)?;

        // #935: `force` is the dispatch payload, not only the dedupe key. The
        // orchestrator reads it from `operations.correlation_id`; writing it
        // only into the idempotency discriminator left the column NULL and
        // dispatched `force=false` for every accepted reboot. The payload has
        // the same shape as the discriminator, and the idempotency key still
        // includes it.
        let force_discriminator =
            crate::dispatch_payload::reboot_force_discriminator(request.force);
        let (operation_id, desired_generation, operation_created) = self
            .create_operation_and_emit_with_correlation(
                "RebootVm",
                node_id.clone(),
                ResourceKind::Vm,
                Some(vm_id.clone()),
                &meta,
                Some(force_discriminator.clone()),
                Some(force_discriminator.clone()),
            )
            .await?;
        self.backfill_dispatch_payload(&operation_id, operation_created, &force_discriminator)
            .await?;

        self.persist_intent_and_accept_adopted(&operation_id, audit, || async {
            self.desired_state_repo
                .set_vm_power_state(
                    &VmPowerStatePatchInput {
                        vm_id: vm_id.clone(),
                        desired_generation,
                        desired_status: None,
                        requested_by: Self::normalize_requested_by(&meta),
                        updated_by: None,
                        target_node_id: Some(node_id.clone()),
                        // A reboot is an operation, not a destination: the
                        // desired end-state of a successful reboot is a running
                        // VM. Writing the transient "Rebooting" here stranded
                        // the VM's desired state forever (nothing ever rewrote
                        // it after the operation completed), and because the
                        // BFF renders COALESCE(desired_power_state,
                        // runtime_status), a rebooted VM displayed "Rebooting"
                        // indefinitely — observed in the M2.5 qualification
                        // where the journal showed RebootVm succeeded while the
                        // API kept reporting Rebooting minutes later. The
                        // in-flight reboot remains visible through the
                        // operation/task surfaces; the power state reflects the
                        // desired destination.
                        desired_power_state: Some("Running".into()),
                        requested_unix_ms: Self::now_ms(),
                    },
                    audit.map(AdoptedAudit::insert),
                )
                .await
        })
        .await?;

        Ok(Self::ok_ack(&operation_id, "reboot vm accepted"))
    }

    async fn delete_vm(
        &self,
        request: proto::DeleteVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let vm_id = Self::parse_vm_id(request.vm_id)?;

        let (operation_id, desired_generation, _operation_created) = self
            .create_operation_and_emit(
                "DeleteVm",
                node_id.clone(),
                ResourceKind::Vm,
                Some(vm_id.clone()),
                &meta,
                Some(format!("force={}", request.force)),
            )
            .await?;

        // Read the tombstone after journaling (same reason as `stop_vm`).
        let removed = self.node_is_removed(&node_id).await?;

        let persist = || async {
            self.desired_state_repo
                .set_vm_power_state(
                    &VmPowerStatePatchInput {
                        vm_id: vm_id.clone(),
                        desired_generation,
                        desired_status: None,
                        requested_by: Self::normalize_requested_by(&meta),
                        updated_by: None,
                        target_node_id: Some(node_id.clone()),
                        desired_power_state: Some("Deleted".into()),
                        requested_unix_ms: Self::now_ms(),
                    },
                    audit.map(AdoptedAudit::insert),
                )
                .await
        };
        if removed {
            // Host is gone; finalize the VM record without an agent dispatch
            // and retain the same volume-detach/observed-tombstone semantics
            // as a normal successful delete.
            self.persist_delete_and_complete_adopted(&operation_id, &vm_id, audit, persist)
                .await?;
            return Ok(Self::ok_ack(
                &operation_id,
                "delete vm accepted (node removed)",
            ));
        }

        let accepted = match self
            .persist_cleanup_intent_and_accept_adopted(&operation_id, audit, persist)
            .await
        {
            Ok(accepted) => accepted,
            Err(err) if Self::is_removal_race(&err) => false,
            Err(err) => return Err(err),
        };
        // Re-check the tombstone after acceptance: `accept_if_pending` may
        // resurrect a prior business failure, so only a live node may trust
        // agent dispatch.
        let must_complete = (accepted && self.node_is_removed(&node_id).await?)
            || (!accepted && self.cleanup_needs_completion(&operation_id).await?);
        if accepted && !must_complete {
            return Ok(Self::ok_ack(&operation_id, "delete vm accepted"));
        }

        // Removal won the race, or an earlier persistence attempt failed and
        // this retry wrote the intent. Finish the delete in the control plane
        // so volume detach and the observed tombstone still happen.
        if must_complete {
            self.persist_delete_and_complete_adopted(&operation_id, &vm_id, audit, || async {
                Ok::<(), ControlPlaneServiceError>(())
            })
            .await?;
        }
        Ok(Self::ok_ack(
            &operation_id,
            "delete vm accepted (node removed)",
        ))
    }

    async fn resize_vm(
        &self,
        request: proto::ResizeVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let vm_id = Self::parse_vm_id(request.vm_id)?;

        let balloon_target = request.desired_balloon_bytes;
        let compute_change =
            request.desired_vcpus.is_some() || request.desired_memory_bytes.is_some();
        if let Some(target) = balloon_target {
            if compute_change {
                return Err(ControlPlaneServiceError::InvalidArgument(
                    "balloon target resize cannot be combined with vCPU/memory resize".into(),
                ));
            }
            // #1254 review: exact caller-id replay must be recognized before
            // the power-state/device/bounds gates. A previously accepted
            // balloon retarget remains an idempotent readback even after the
            // VM stops or pauses; a mismatched reuse of the id is a Conflict,
            // and a fresh non-Running request still hits the gates below.
            let caller_operation_id = meta.operation_id.trim();
            if !caller_operation_id.is_empty() {
                if let Some(stored) = inspect_balloon_resize_replay(
                    self.operation_repo.pool(),
                    caller_operation_id,
                    vm_id.as_str(),
                    target,
                )
                .await?
                {
                    return Ok(Self::ok_ack(&stored, "resize vm accepted"));
                }
            }
            let row: Option<BalloonDesiredStateRow> = sqlx::query_as(
                "SELECT vds.memory_bytes, vds.balloon_enabled, vds.balloon_size_bytes, \
                        vds.balloon_deflate_on_oom, vds.balloon_free_page_reporting, \
                        vds.desired_power_state, vos.observed_power_state \
                 FROM vm_desired_state vds \
                 LEFT JOIN vm_observed_state vos ON vos.vm_id = vds.vm_id \
                 WHERE vds.vm_id = ?",
            )
            .bind(vm_id.as_str())
            .fetch_optional(self.operation_repo.pool())
            .await
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "failed to read balloon desired state for vm {vm_id}: {e}"
                ))
            })?;
            let Some((
                memory_bytes,
                balloon_enabled,
                balloon_size_bytes,
                balloon_deflate_on_oom,
                balloon_free_page_reporting,
                desired_power_state,
                observed_power_state,
            )) = row
            else {
                return Err(ControlPlaneServiceError::NotFound(format!(
                    "vm {} not found",
                    vm_id.as_str()
                )));
            };
            if balloon_enabled != Some(1) {
                return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                    "vm {vm_id} has no configured virtio-balloon device; balloon target resize is refused"
                )));
            }
            let Some(memory_bytes) = memory_bytes.filter(|memory| *memory > 0) else {
                return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                    "vm {vm_id} has no positive configured memory; balloon target resize is refused"
                )));
            };
            let (Some(current_size), Some(deflate_on_oom), Some(free_page_reporting)) = (
                balloon_size_bytes,
                balloon_deflate_on_oom,
                balloon_free_page_reporting,
            ) else {
                return Err(ControlPlaneServiceError::Internal(format!(
                    "vm {vm_id} has incoherent persisted balloon state: enabled device requires size/features"
                )));
            };
            if current_size < 0 {
                return Err(ControlPlaneServiceError::Internal(format!(
                    "vm {vm_id} has incoherent persisted balloon state: negative balloon size"
                )));
            }
            let current = chv_common::balloon::BalloonConfig {
                enabled: true,
                size_bytes: current_size as u64,
                deflate_on_oom: deflate_on_oom != 0,
                free_page_reporting: free_page_reporting != 0,
            };
            current
                .validate_for_memory(memory_bytes as u64)
                .map_err(|reason| {
                    ControlPlaneServiceError::Internal(format!(
                        "vm {vm_id} has incoherent persisted balloon state: {reason}"
                    ))
                })?;
            let mut next = current;
            next.size_bytes = target;
            next.validate_for_memory(memory_bytes as u64)
                .map_err(|reason| {
                    ControlPlaneServiceError::InvalidArgument(format!("invalid balloon: {reason}"))
                })?;
            // Balloon target updates are live-only; they require explicit
            // Running evidence and do not require the VM to be stopped.
            // Refuse before journaling/persisting the target. Compute resize
            // keeps the stopped gate below.
            check_balloon_target_vm_state(
                desired_power_state.as_deref(),
                observed_power_state.as_deref(),
            )
            .map_err(|refusal| refusal.into_error(vm_id.as_str()))?;
        } else {
            // #1254 / ADR-054: a compute resize that sets memory must keep the
            // persisted virtio-balloon target strictly below the new memory.
            // Validate before the power-state gate and before journaling the
            // operation; a vCPU-only resize leaves memory untouched and skips
            // this check.
            if let Some(desired_memory_bytes) = request.desired_memory_bytes {
                self.ensure_compute_resize_balloon_bounds(&vm_id, desired_memory_bytes)
                    .await?;
            }
            self.ensure_vm_stopped_for_compute_resize(&vm_id).await?;
        }

        // #1254: a caller-supplied operation id is a strict replay key. The
        // operation discriminator must carry the exact balloon target so the
        // same operation id cannot silently retarget a different size.
        let balloon_correlation = balloon_target.map(|target| format!("balloon_bytes={target}"));
        // Preserve the historical compute-resize discriminator byte-for-byte
        // when balloon is absent; balloon-only requests carry the exact target
        // in both the auto key discriminator and the recorded correlation id.
        let idempotency_discriminator = if balloon_target.is_some() {
            format!(
                "vcpus={:?},memory_bytes={:?},balloon_bytes={:?}",
                request.desired_vcpus, request.desired_memory_bytes, request.desired_balloon_bytes
            )
        } else {
            format!(
                "vcpus={:?},memory_bytes={:?}",
                request.desired_vcpus, request.desired_memory_bytes
            )
        };
        let (operation_id, desired_generation, operation_created) = self
            .create_operation_and_emit_with_correlation(
                "ResizeVm",
                node_id.clone(),
                ResourceKind::Vm,
                Some(vm_id.clone()),
                &meta,
                Some(idempotency_discriminator),
                balloon_correlation,
            )
            .await?;

        // Exact caller-id replay is a pure idempotent readback: do not
        // re-apply the target mutation or adopt the request's audit ticket.
        // A concurrent request may have created the row after the pre-gate
        // inspection, so re-verify the balloon discriminator here too.
        if let Some(target) = balloon_target {
            if !operation_created {
                let caller_operation_id = meta.operation_id.trim();
                if !caller_operation_id.is_empty() {
                    let stored = inspect_balloon_resize_replay(
                        self.operation_repo.pool(),
                        caller_operation_id,
                        vm_id.as_str(),
                        target,
                    )
                    .await?
                    .ok_or_else(|| {
                        ControlPlaneServiceError::Internal(
                            "replayed ResizeVm operation could not be verified".into(),
                        )
                    })?;
                    return Ok(Self::ok_ack(&stored, "resize vm accepted"));
                }
                return Ok(Self::ok_ack(&operation_id, "resize vm accepted"));
            }
        }

        if let Some(target) = balloon_target {
            self.persist_intent_and_accept_adopted(&operation_id, audit, || async {
                self.desired_state_repo
                    .set_vm_balloon_target(
                        &chv_controlplane_store::VmBalloonTargetPatchInput {
                            vm_id: vm_id.clone(),
                            balloon_size_bytes: target,
                            desired_generation,
                            requested_by: Self::normalize_requested_by(&meta),
                            target_node_id: Some(node_id.clone()),
                            requested_unix_ms: Self::now_ms(),
                        },
                        audit.map(AdoptedAudit::insert),
                    )
                    .await
            })
            .await?;
        } else {
            self.persist_intent_and_accept_adopted(&operation_id, audit, || async {
                self.desired_state_repo
                    .set_vm_resources(
                        &VmResourcesPatchInput {
                            vm_id: vm_id.clone(),
                            cpu_count: request.desired_vcpus.map(|v| v as i32),
                            memory_bytes: request.desired_memory_bytes.map(|v| v as i64),
                            desired_generation,
                            requested_by: Self::normalize_requested_by(&meta),
                            target_node_id: Some(node_id.clone()),
                            requested_unix_ms: Self::now_ms(),
                        },
                        audit.map(AdoptedAudit::insert),
                    )
                    .await
            })
            .await?;
        }

        Ok(Self::ok_ack(&operation_id, "resize vm accepted"))
    }

    async fn attach_volume(
        &self,
        request: proto::AttachVolumeRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let volume = request
            .volume
            .ok_or_else(|| ControlPlaneServiceError::InvalidArgument("missing volume".into()))?;
        let volume_id = Self::parse_volume_id(volume.volume_id)?;
        let vm_id = Self::parse_vm_id(volume.vm_id)?;

        // ADR-053 O2b: validate explicit online intent/attachment fields
        // before any durable lookup, gate, or journal write. Offline requests
        // must stay empty/false byte-compatible.
        let online_attachment_id = validate_attach_online_fields(
            request.online,
            vm_id.as_str(),
            volume_id.as_str(),
            &request.attachment_id,
        )?;
        if request.online && !self.online_volume_attach_enabled {
            return Err(ControlPlaneServiceError::ClusterApi {
                status: 501,
                code: "FEATURE_UNAVAILABLE".to_string(),
                message: "online-volume-attach capability is disabled and not advertised on this \
                          control plane; refusing online attach before journaling"
                    .to_string(),
            });
        }

        // #379 DP4: the class checked is the VOLUMES row's storage_class
        // (the A8 dispatch producer's source), not the request's spec_json.
        // The node checked is resolved below, after the #1081 placement
        // decision: a cross-node nfs attach must be offered by the VM's
        // (dispatch) node, while a same-node/unknown-placement attach keeps
        // the volume node check.
        let (volume_summary, online_volume_node) = if request.online {
            let (summary, node) = self
                .resolve_online_volume_attach_authority(&volume_id)
                .await?;
            (Some(summary), Some(node))
        } else {
            (
                self.desired_state_repo
                    .get_volume_summary(&volume_id)
                    .await?,
                None,
            )
        };

        // ADR-053 O2b: recognize an exact durable online replay before any
        // state qualification write or journal change. Online intent is
        // idempotent for the same exact VM/attachment pair; a changed pair is
        // a typed conflict, never a second attach or a stopped fallback.
        let mut replay_idempotency_key = None;
        let mut replay_generation = None;
        let expected_generation = None;
        let mut replay_dispatch_node: Option<String> = None;
        if request.online {
            let volume_node = online_volume_node.as_ref().ok_or_else(|| {
                ControlPlaneServiceError::Internal(
                    "online attach authority resolved without a volume node".into(),
                )
            })?;
            let attachment_id = online_attachment_id.as_deref().unwrap_or_default();
            if let Some(replay) = self
                .lookup_core_attach_replay(
                    &meta,
                    volume_node,
                    &volume_id,
                    vm_id.as_str(),
                    attachment_id,
                )
                .await?
            {
                match replay.status {
                    OperationStatus::Succeeded => {
                        tracing::debug!(
                            operation_id = %replay.operation_id,
                            volume_id = %volume_id,
                            "idempotently replaying a succeeded online volume attach without \
                             qualification writes"
                        );
                        return Ok(Self::ok_ack(&replay.operation_id, "attach volume accepted"));
                    }
                    OperationStatus::Failed => {
                        if replay.error_code.as_deref() == Some("NODE_REMOVED") {
                            return Err(Self::node_removed_during_admission());
                        }
                        return self
                            .replay_failed_online_attach_ack(&replay.operation_id)
                            .await;
                    }
                    OperationStatus::Pending
                    | OperationStatus::Accepted
                    | OperationStatus::Running
                    | OperationStatus::RetryPending
                    | OperationStatus::AwaitingOperatorInput => {
                        tracing::debug!(
                            operation_id = %replay.operation_id,
                            volume_id = %volume_id,
                            status = replay.status.as_str(),
                            "reusing the journaled online volume-attach operation"
                        );
                        replay_idempotency_key = Some(replay.idempotency_key.clone());
                        replay_generation = Some(replay.desired_generation);
                        replay_dispatch_node = Some(replay.dispatch_node_id.to_string());
                    }
                    status => {
                        return Err(ControlPlaneServiceError::Conflict(format!(
                            "operation {} is already terminal with status {}; a new volume \
                             attach requires a new operation id and observation",
                            replay.operation_id,
                            status.as_str()
                        )));
                    }
                }
            }
        }

        // #1081: resolve the VM's authoritative node and the volume's
        // node/class BEFORE any operation or desired-state write. A
        // node-local volume offered across nodes is refused synchronously
        // with the typed 409; a shareable (nfs) cross-node attach records
        // the VM node as its durable dispatch target.
        //
        // Unknown node ids deliberately fail open (the pre-existing #379
        // semantics): a VM with no recorded placement, or a volume whose
        // node was cleared, cannot prove a mismatch. Unknown/missing
        // classes are the opposite case: `is_shareable_storage_class`
        // treats them as node-local, so a proven cross-node attach fails
        // closed.
        // A missing volume row keeps the pre-#1081 accept-then-fail-later
        // shape: there is no node/class evidence to prove a mismatch, and
        // the agent's open remains the enforcement boundary. The BFF
        // already refuses a missing volume at its own lookup; a direct
        // lifecycle caller must not gain a new synchronous NotFound here.
        let (mut dispatch_node_id, capability_node, placement_guard) = match volume_summary.as_ref()
        {
            Some(summary) => {
                let vm_node_id = crate::attach_placement::resolve_vm_authoritative_node(
                    self.operation_repo.pool(),
                    vm_id.as_str(),
                )
                .await
                .map_err(|e| {
                    ControlPlaneServiceError::Internal(format!(
                        "failed to resolve the authoritative node for vm {}: {e}",
                        vm_id.as_str()
                    ))
                })?;
                let dispatch_node_id = crate::attach_placement::resolve_attach_dispatch_node(
                    volume_id.as_str(),
                    vm_id.as_str(),
                    summary.node_id.as_deref(),
                    vm_node_id.as_deref(),
                    summary.storage_class.as_deref(),
                )?;

                // #379 DP4 / #1081: check the class against the node that
                // will actually dispatch. For a cross-node nfs attach that
                // is the VM's node; otherwise it is the volume's node.
                // Fails OPEN for an unknown or unparseable node, exactly as
                // before.
                let capability_node = dispatch_node_id
                    .as_deref()
                    .and_then(|node| NodeId::new(node).ok())
                    .or_else(|| {
                        summary
                            .node_id
                            .as_deref()
                            .and_then(|node| NodeId::new(node).ok())
                    });
                // The exact snapshot the accept decision used. The store
                // re-checks it in the operation-INSERT transaction, so a
                // VM/volume move cannot interleave between the pre-check
                // and the journal write and leave an accepted stale
                // cross-node attach behind.
                let placement_guard = AttachPlacementGuard {
                    volume_id: volume_id.as_str().to_string(),
                    vm_id: vm_id.as_str().to_string(),
                    volume_node_id: summary.node_id.clone(),
                    vm_node_id: vm_node_id.clone(),
                    storage_class: summary.storage_class.clone(),
                };
                (dispatch_node_id, capability_node, Some(placement_guard))
            }
            None => (None, None, None),
        };
        if let Some(node) = capability_node.as_ref() {
            let storage_class = volume_summary
                .as_ref()
                .and_then(|summary| summary.storage_class.as_deref());
            self.ensure_node_offers_storage_class(node, storage_class, "volume attach")
                .await?;
            if let Some(summary) = volume_summary.as_ref() {
                if summary.storage_class.as_deref() == Some("nfs") {
                    if let Some(export_ref) = summary.export_ref.as_deref() {
                        self.ensure_linked_export_resolution(
                            export_ref,
                            node,
                            "volume attach",
                            chv_controlplane_store::ExportResolveMode::Placement,
                        )
                        .await?;
                    }
                }
            }
        }

        // #792 review: never write an attachment onto a VM whose delete
        // succeeded. The physical `vms` row survives as an internal
        // tombstone, so the FK would happily accept it and the volume would
        // be attached to an invisible VM. This runs after the accept-time
        // class check (a class refusal is a more specific BadRequest) but
        // before the operation is journaled. Detach deliberately does NOT
        // enforce this: releasing a tombstoned VM's volume must stay
        // idempotent.
        let live_vm: Option<i64> = sqlx::query_scalar("SELECT 1 FROM live_vms WHERE vm_id = ?")
            .bind(vm_id.as_str())
            .fetch_optional(self.operation_repo.pool())
            .await
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!("failed to check vm liveness: {e}"))
            })?;
        if live_vm.is_none() {
            return Err(ControlPlaneServiceError::NotFound(format!(
                "vm {} not found",
                vm_id.as_str()
            )));
        }

        if request.online && replay_idempotency_key.is_none() {
            let volume_node = online_volume_node.as_ref().ok_or_else(|| {
                ControlPlaneServiceError::Internal(
                    "online attach authority resolved without a volume node".into(),
                )
            })?;
            let summary = volume_summary.as_ref().ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "volume {volume_id} has no durable summary; online attach cannot be proven"
                ))
            })?;
            self.validate_online_attach_qualification(
                &volume_id,
                vm_id.as_str(),
                volume_node,
                summary,
                online_attachment_id.as_deref().unwrap_or_default(),
            )
            .await?;
        }

        // E08 D-E08-6: refuse an attach synchronously at accept time while
        // the volume has a non-terminal offline migration. The dispatch arm
        // repeats this as defense in depth, but an accepted operation the
        // dispatcher will always refuse is a truth gap.
        crate::volume_migration::ensure_no_active(self.operation_repo.pool(), volume_id.as_str())
            .await
            .map_err(|error| match error {
                ChvError::Precondition { code, reason } => ControlPlaneServiceError::ClusterApi {
                    status: 409,
                    code,
                    message: reason,
                },
                other => ControlPlaneServiceError::Internal(other.to_string()),
            })?;

        // Capture the attachment this volume had before the optimistic write
        // so a terminal failure can restore it rather than clearing an
        // existing attachment A when attach-to-B fails (review major 4).
        let prior_attached: Option<String> = sqlx::query_scalar::<_, Option<String>>(
            "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = ?",
        )
        .bind(volume_id.as_str())
        .fetch_optional(self.operation_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read the volume's prior attachment: {e}"
            ))
        })?
        .flatten();
        let correlation_id = if request.online {
            let attachment_id = online_attachment_id.as_deref().unwrap_or_default();
            Self::core_attach_online_correlation(
                vm_id.as_str(),
                attachment_id,
                prior_attached.as_deref(),
            )
        } else {
            format!(
                "vm={}:prev={}",
                vm_id.as_str(),
                prior_attached.as_deref().unwrap_or("")
            )
        };
        let idempotency_discriminator = if request.online {
            Self::core_attach_online_discriminator(
                vm_id.as_str(),
                online_attachment_id.as_deref().unwrap_or_default(),
            )
        } else {
            format!("vm={}", vm_id)
        };
        if let Some(replay_node) = replay_dispatch_node.as_ref() {
            dispatch_node_id = Some(replay_node.clone());
        } else if request.online {
            // Online replay authority is proven from the durable dispatch
            // node, so always journal the owning volume node even for a
            // same-node local attach where legacy attach stores NULL.
            dispatch_node_id = online_volume_node
                .as_ref()
                .map(|node| node.as_str().to_string());
        }

        let pre_create_replay = replay_idempotency_key.is_some();
        let (operation_id, mut desired_generation, operation_created) = self
            .create_operation_and_emit_with_correlation_and_dispatch(
                "AttachVolume",
                node_id.clone(),
                ResourceKind::Volume,
                Some(volume_id.clone()),
                &meta,
                Some(idempotency_discriminator),
                Some(correlation_id.clone()),
                dispatch_node_id.as_deref(),
                placement_guard.as_ref(),
                expected_generation,
                replay_idempotency_key,
                replay_generation,
                None,
            )
            .await?;
        if request.online && !operation_created && !pre_create_replay {
            let volume_node = online_volume_node.as_ref().ok_or_else(|| {
                ControlPlaneServiceError::Internal(
                    "online attach authority resolved without a volume node".into(),
                )
            })?;
            let record = self
                .operation_repo
                .find_attach_volume_replay_by_operation_id(&operation_id)
                .await?
                .ok_or_else(|| {
                    ControlPlaneServiceError::Internal(format!(
                        "store reported replay of online attach operation {operation_id} but \
                         the journal row is missing"
                    ))
                })?;
            let replay = self.validate_core_attach_replay(
                record,
                &meta,
                &volume_id,
                volume_node,
                vm_id.as_str(),
                online_attachment_id.as_deref().unwrap_or_default(),
            )?;
            desired_generation = replay.desired_generation;
            match replay.status {
                OperationStatus::Succeeded => {
                    tracing::debug!(
                        operation_id = %replay.operation_id,
                        volume_id = %volume_id,
                        "idempotently replaying a concurrently journaled succeeded online \
                         volume attach"
                    );
                    return Ok(Self::ok_ack(&replay.operation_id, "attach volume accepted"));
                }
                OperationStatus::Failed => {
                    if replay.error_code.as_deref() == Some("NODE_REMOVED") {
                        return Err(Self::node_removed_during_admission());
                    }
                    return self
                        .replay_failed_online_attach_ack(&replay.operation_id)
                        .await;
                }
                OperationStatus::Pending
                | OperationStatus::Accepted
                | OperationStatus::Running
                | OperationStatus::RetryPending
                | OperationStatus::AwaitingOperatorInput => {}
                status => {
                    return Err(ControlPlaneServiceError::Conflict(format!(
                        "operation {} is already terminal with status {}; a new volume attach \
                         requires a new operation id and observation",
                        replay.operation_id,
                        status.as_str()
                    )));
                }
            }
        }

        let online_attach_write = request.online;
        let online_attachment_write = online_attachment_id.clone();
        self.persist_intent_and_accept_adopted(&operation_id, audit, || async {
            let input = VolumeAttachmentPatchInput {
                volume_id: volume_id.clone(),
                desired_generation,
                desired_status: None,
                requested_by: Self::normalize_requested_by(&meta),
                updated_by: None,
                attached_vm_id: Some(vm_id),
                attachment_operation_id: Some(operation_id.as_str().to_string()),
                requested_unix_ms: Self::now_ms(),
            };
            if online_attach_write {
                self.desired_state_repo
                    .set_volume_attachment_with_identity(
                        &input,
                        online_attachment_write.as_deref().unwrap_or_default(),
                        audit.map(AdoptedAudit::insert),
                    )
                    .await
            } else {
                self.desired_state_repo
                    .set_volume_attachment(&input, audit.map(AdoptedAudit::insert))
                    .await
            }
        })
        .await?;

        Ok(Self::ok_ack(&operation_id, "attach volume accepted"))
    }

    async fn detach_volume(
        &self,
        request: proto::DetachVolumeRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let attached_vm_id = Self::parse_vm_id(request.vm_id)?;
        let volume_id = Self::parse_volume_id(request.volume_id)?;

        // #1213: refuse detaching a storage volume still referenced by the
        // VM's firmware boot order before journaling or clearing attachment.
        ensure_storage_not_referenced_by_boot_order(
            self.desired_state_repo.pool(),
            attached_vm_id.as_str(),
            volume_id.as_str(),
        )
        .await?;

        // #1081: detach must reach the node that actually holds the VM's
        // attachment. The BFF supplies the volume's home node as the request
        // node, which is wrong for a cross-node nfs attachment. Resolve the
        // VM's recorded node (including a delete tombstone, whose volumes
        // still need release) and persist it as the durable dispatch target.
        // Same-node detach keeps the legacy claim-time path; unknown VM
        // placement fails closed rather than risking a detach on the wrong
        // host. The store re-checks this snapshot in the operation INSERT
        // transaction, so placement cannot move between this decision and
        // the journal write.
        let volume_summary = self
            .desired_state_repo
            .get_volume_summary(&volume_id)
            .await?;
        let (dispatch_node_id, placement_guard) = match volume_summary.as_ref() {
            Some(summary) => {
                let vm_node_id = crate::attach_placement::resolve_vm_recorded_node(
                    self.operation_repo.pool(),
                    attached_vm_id.as_str(),
                )
                .await
                .map_err(|e| {
                    ControlPlaneServiceError::Internal(format!(
                        "failed to resolve the recorded node for vm {}: {e}",
                        attached_vm_id.as_str()
                    ))
                })?;
                let dispatch_node_id = crate::attach_placement::resolve_detach_dispatch_node(
                    volume_id.as_str(),
                    attached_vm_id.as_str(),
                    summary.node_id.as_deref(),
                    vm_node_id.as_deref(),
                    summary.storage_class.as_deref(),
                )?;
                let placement_guard = VolumePlacementGuard {
                    volume_id: volume_id.as_str().to_string(),
                    vm_id: attached_vm_id.as_str().to_string(),
                    volume_node_id: summary.node_id.clone(),
                    vm_node_id,
                    storage_class: summary.storage_class.clone(),
                };
                (dispatch_node_id, Some(placement_guard))
            }
            // Preserve the pre-#1081 accept-then-fail-later shape for a
            // missing volume row: there is no placement evidence to guard.
            None => (None, None),
        };

        // E07: detach resolves existing durable linkage in cleanup mode on the
        // node that owns the attachment. A disabled export still detaches when
        // its canonical identity matches; unknown/ambiguous identity and
        // stale/unavailable facts fail closed before journaling.
        if let Some(summary) = volume_summary.as_ref() {
            if summary.storage_class.as_deref() == Some("nfs") {
                if let Some(export_ref) = summary.export_ref.as_deref() {
                    let resolution_node = dispatch_node_id
                        .as_deref()
                        .and_then(|node| NodeId::new(node).ok())
                        .or_else(|| {
                            summary
                                .node_id
                                .as_deref()
                                .and_then(|node| NodeId::new(node).ok())
                        })
                        .unwrap_or_else(|| node_id.clone());
                    self.ensure_linked_export_resolution(
                        export_ref,
                        &resolution_node,
                        "volume detach",
                        chv_controlplane_store::ExportResolveMode::Cleanup,
                    )
                    .await?;
                }
            }
        }

        let (operation_id, desired_generation, _operation_created) = self
            .create_operation_and_emit_with_correlation_and_dispatch(
                "DetachVolume",
                node_id.clone(),
                ResourceKind::Volume,
                Some(volume_id.clone()),
                &meta,
                Some(format!("vm={}:force={}", attached_vm_id, request.force)),
                Some(format!("vm={}:force={}", attached_vm_id, request.force)),
                dispatch_node_id.as_deref(),
                placement_guard.as_ref(),
                None,
                None,
                None,
                None,
            )
            .await?;

        self.persist_intent_and_accept_adopted(&operation_id, audit, || async {
            self.desired_state_repo
                .set_volume_attachment(
                    &VolumeAttachmentPatchInput {
                        volume_id: volume_id.clone(),
                        desired_generation,
                        desired_status: None,
                        requested_by: Self::normalize_requested_by(&meta),
                        updated_by: None,
                        attached_vm_id: None,
                        attachment_operation_id: Some(operation_id.as_str().to_string()),
                        requested_unix_ms: Self::now_ms(),
                    },
                    audit.map(AdoptedAudit::insert),
                )
                .await
        })
        .await?;

        Ok(Self::ok_ack(&operation_id, "detach volume accepted"))
    }

    async fn resize_volume(
        &self,
        request: proto::ResizeVolumeRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta.clone())?;
        let request_node_id = Self::parse_node_id(request.node_id.clone())?;
        let volume_id = Self::parse_volume_id(request.volume_id.clone())?;

        // ADR-053 O2a: validate explicit online intent/attachment fields
        // before any durable lookup, gate, or journal write. Malformed or
        // partial online fields fail closed.
        let online_fields = validate_resize_online_fields(
            request.online,
            volume_id.as_str(),
            &request.attached_vm_id,
            &request.attachment_id,
        )?;
        let online_attached_vm_id = online_fields.as_ref().map(|(vm, _)| vm.as_str());
        let online_attachment_id = online_fields
            .as_ref()
            .map(|(_, attachment)| attachment.as_str());
        if request.online && !self.online_volume_resize_enabled {
            return Err(ControlPlaneServiceError::ClusterApi {
                status: 501,
                code: "FEATURE_UNAVAILABLE".to_string(),
                message: "online-volume-resize capability is disabled and not advertised on this \
                          control plane; refusing online resize before journaling"
                    .to_string(),
            });
        }

        // #935: the requested size is the dispatch payload, not only the
        // dedupe key. Keep the legacy payload byte-identical `size=<bytes>`;
        // Core rows append the authority marker so dispatch can refuse a mode
        // change without breaking the legacy parser.
        let size_discriminator =
            crate::dispatch_payload::resize_size_discriminator(request.new_size_bytes);

        let (core_managed, volume_summary, volume_node_id) = if request.online {
            let (summary, node) = self
                .resolve_online_volume_resize_authority(&volume_id)
                .await?;
            (true, summary, node)
        } else {
            self.resolve_volume_resize_authority(&volume_id).await?
        };
        let mut replay_idempotency_key = None;
        let mut replay_generation = None;
        let mut dispatch_node_id = request_node_id.clone();
        let mut expected_generation = None;
        let correlation_payload;
        let idempotency_discriminator;

        if core_managed {
            let core_discriminator = format!(
                "{size_discriminator};{}{}",
                chv_controlplane_store::VOLUME_RESIZE_AUTHORITY_PREFIX,
                chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED
            );
            let online_suffix = if request.online {
                format!(
                    ";online=true;attachment_id={}",
                    online_attachment_id.unwrap_or_default()
                )
            } else {
                String::new()
            };
            let request_attached_vm_id = if request.online {
                online_attached_vm_id.unwrap_or_default()
            } else {
                request.attached_vm_id.trim()
            };
            correlation_payload = if request_attached_vm_id.is_empty() {
                format!("{core_discriminator}{online_suffix}")
            } else {
                format!(
                    "{core_discriminator};attached_vm_id={request_attached_vm_id}{online_suffix}"
                )
            };
            idempotency_discriminator = format!("{core_discriminator}{online_suffix}");
            let request_attached =
                (!request_attached_vm_id.is_empty()).then_some(request_attached_vm_id);
            let replay = self
                .lookup_core_resize_replay(
                    &meta,
                    &volume_node_id,
                    &volume_id,
                    request.new_size_bytes,
                    request.expected_generation,
                    request_attached,
                    request.online,
                    online_attachment_id,
                )
                .await?;
            if let Some(replay) = replay {
                match replay.status {
                    OperationStatus::Succeeded => {
                        tracing::debug!(
                            operation_id = %replay.operation_id,
                            volume_id = %volume_id,
                            "idempotently replaying a succeeded Core volume resize without \
                             probes or intent writes"
                        );
                        return Ok(Self::ok_ack(&replay.operation_id, "resize volume accepted"));
                    }
                    OperationStatus::Failed
                        if replay.error_code.as_deref() == Some("NODE_REMOVED") =>
                    {
                        return Err(Self::node_removed_during_admission());
                    }
                    OperationStatus::Pending
                    | OperationStatus::Accepted
                    | OperationStatus::Running
                    | OperationStatus::RetryPending
                    | OperationStatus::AwaitingOperatorInput
                    | OperationStatus::Failed => {
                        tracing::debug!(
                            operation_id = %replay.operation_id,
                            volume_id = %volume_id,
                            status = replay.status.as_str(),
                            "reusing the journaled Core volume-resize operation"
                        );
                        replay_idempotency_key = Some(replay.idempotency_key.clone());
                        replay_generation = Some(replay.desired_generation);
                        dispatch_node_id = replay.dispatch_node_id;
                        expected_generation = Some(replay.expected_generation);
                    }
                    status => {
                        return Err(ControlPlaneServiceError::Conflict(format!(
                            "operation {} is already terminal with status {}; a new volume \
                             resize requires a new operation id and observation",
                            replay.operation_id,
                            status.as_str()
                        )));
                    }
                }
            } else {
                let plan = self
                    .prepare_core_resize(&volume_id, &volume_summary, &volume_node_id, &request)
                    .await?;
                tracing::debug!(
                    volume_id = %volume_id,
                    backend_class = %plan.backend_class,
                    owner_id = %plan.owner_id,
                    volume_kind = %plan.volume_kind,
                    current_size_bytes = plan.current_size_bytes,
                    new_size_bytes = plan.new_size_bytes,
                    attached_vm_id = plan.attached_vm_id.as_deref(),
                    "resolved durable Core volume-resize provenance"
                );
                dispatch_node_id = plan.node_id;
                expected_generation = Some(plan.expected_generation);
            }
        } else {
            // Explicit legacy authority preserves the historical direct-stord
            // path byte-for-byte, but must not replay or downgrade an operation
            // accepted under Core authority.
            self.refuse_core_resize_replay_on_legacy(
                &meta,
                &request_node_id,
                &volume_id,
                request.new_size_bytes,
                request.expected_generation,
            )
            .await?;
            correlation_payload = size_discriminator.clone();
            idempotency_discriminator = size_discriminator;
        }

        // `resize_to_bytes` and `volumes.capacity_bytes` are stored as `i64`,
        // while the wire field is `u64`. Reject a size the control plane
        // cannot persist instead of wrapping it at accept or silently skipping
        // the post-dispatch capacity update.
        let new_size_bytes = i64::try_from(request.new_size_bytes).map_err(|_| {
            ControlPlaneServiceError::InvalidArgument(format!(
                "resize size {} bytes exceeds the maximum persistable value {}",
                request.new_size_bytes,
                i64::MAX
            ))
        })?;

        let pre_create_replay = replay_idempotency_key.is_some();
        let journal_node_id = dispatch_node_id.clone();
        let (operation_id, mut desired_generation, operation_created) = self
            .create_operation_and_emit_with_correlation_and_dispatch(
                "ResizeVolume",
                journal_node_id,
                ResourceKind::Volume,
                Some(volume_id.clone()),
                &meta,
                Some(idempotency_discriminator.clone()),
                Some(correlation_payload.clone()),
                None,
                None,
                expected_generation,
                replay_idempotency_key,
                replay_generation,
                None,
            )
            .await?;

        if core_managed && !operation_created && !pre_create_replay {
            let record = self
                .operation_repo
                .find_resize_volume_replay_by_operation_id(&operation_id)
                .await?
                .ok_or_else(|| {
                    ControlPlaneServiceError::Internal(format!(
                        "store reported replay of Core resize operation {operation_id} but the \
                         journal row is missing"
                    ))
                })?;
            let request_attached_vm_id = if request.online {
                online_attached_vm_id.unwrap_or_default()
            } else {
                request.attached_vm_id.trim()
            };
            let replay = self.validate_core_resize_replay(
                record,
                &meta,
                &volume_id,
                request.new_size_bytes,
                request.expected_generation,
                (!request_attached_vm_id.is_empty()).then_some(request_attached_vm_id),
                request.online,
                online_attachment_id,
            )?;
            desired_generation = replay.desired_generation;
            match replay.status {
                OperationStatus::Succeeded => {
                    tracing::debug!(
                        operation_id = %replay.operation_id,
                        volume_id = %volume_id,
                        "idempotently replaying a concurrently journaled succeeded Core \
                         volume resize"
                    );
                    return Ok(Self::ok_ack(&replay.operation_id, "resize volume accepted"));
                }
                OperationStatus::Failed if replay.error_code.as_deref() == Some("NODE_REMOVED") => {
                    return Err(Self::node_removed_during_admission());
                }
                OperationStatus::Pending
                | OperationStatus::Accepted
                | OperationStatus::Running
                | OperationStatus::RetryPending
                | OperationStatus::AwaitingOperatorInput
                | OperationStatus::Failed => {}
                status => {
                    return Err(ControlPlaneServiceError::Conflict(format!(
                        "operation {} is already terminal with status {}; a new volume resize \
                         requires a new operation id and observation",
                        replay.operation_id,
                        status.as_str()
                    )));
                }
            }
        }
        self.backfill_dispatch_payload(&operation_id, operation_created, &correlation_payload)
            .await?;

        let resize_operation_id = core_managed.then(|| operation_id.as_str().to_string());
        self.persist_intent_and_accept_adopted_when_written(&operation_id, audit, || async {
            self.desired_state_repo
                .set_volume_resize(
                    &VolumeResizePatchInput {
                        volume_id: volume_id.clone(),
                        desired_generation,
                        desired_status: None,
                        requested_by: Self::normalize_requested_by(&meta),
                        updated_by: None,
                        resize_to_bytes: Some(new_size_bytes),
                        resize_operation_id: resize_operation_id.clone(),
                        requested_unix_ms: Self::now_ms(),
                    },
                    audit.map(AdoptedAudit::insert),
                )
                .await
                .map_err(SnapshotIntentPersistError::from)
        })
        .await?;

        Ok(Self::ok_ack(&operation_id, "resize volume accepted"))
    }

    async fn snapshot_volume(
        &self,
        request: proto::SnapshotVolumeRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let _request_node_id = Self::parse_node_id(request.node_id)?;
        let volume_id = Self::parse_volume_id(request.volume_id)?;
        Self::validate_snapshot_name(&request.snapshot_name)?;

        let summary = self
            .desired_state_repo
            .get_volume_summary(&volume_id)
            .await?
            .ok_or_else(|| {
                ControlPlaneServiceError::InvalidArgument(format!(
                    "volume snapshot requires a durable volume record for {volume_id}"
                ))
            })?;
        let (authority, volume_node_id) = self
            .resolve_volume_copy_authority("volume snapshot", &volume_id, &summary)
            .await?;
        let core_managed = matches!(authority, VolumeCopyAuthority::CoreManaged);
        let discriminator = format!("snapshot_name={}", request.snapshot_name);
        let correlation_payload = request.snapshot_name.clone();
        let mut replay_idempotency_key = None;
        let mut replay_generation = None;
        match authority {
            VolumeCopyAuthority::Legacy => {
                self.refuse_core_volume_copy_replay_on_legacy(
                    &meta,
                    "SnapshotVolume",
                    &volume_node_id,
                    &volume_id,
                    &correlation_payload,
                    &discriminator,
                )
                .await?;
            }
            VolumeCopyAuthority::CoreManaged => {
                self.refuse_legacy_volume_copy_replay_on_core(
                    &meta,
                    "SnapshotVolume",
                    &volume_node_id,
                    &volume_id,
                    &correlation_payload,
                    &discriminator,
                )
                .await?;
                if let Some(replay) = self
                    .lookup_core_volume_copy_replay(
                        &meta,
                        "SnapshotVolume",
                        &volume_node_id,
                        &volume_id,
                        &correlation_payload,
                        &discriminator,
                    )
                    .await?
                {
                    match replay.status {
                        OperationStatus::Succeeded => {
                            return Ok(Self::ok_ack(
                                &replay.operation_id,
                                "snapshot volume accepted",
                            ));
                        }
                        OperationStatus::Failed
                            if replay.error_code.as_deref() == Some("NODE_REMOVED") =>
                        {
                            return Err(Self::node_removed_during_admission());
                        }
                        OperationStatus::Pending
                        | OperationStatus::Accepted
                        | OperationStatus::Running
                        | OperationStatus::RetryPending
                        | OperationStatus::AwaitingOperatorInput
                        | OperationStatus::Failed => {
                            replay_idempotency_key = Some(replay.idempotency_key.clone());
                            replay_generation = replay.desired_generation;
                        }
                        status => {
                            return Err(ControlPlaneServiceError::Conflict(format!(
                                "operation {} is already terminal with status {}; a new volume \
                                 snapshot requires a new operation id and observation",
                                replay.operation_id,
                                status.as_str()
                            )));
                        }
                    }
                }
            }
        }
        let key_prefix = core_managed.then(Self::core_volume_copy_key_prefix);
        let pre_create_replay = replay_idempotency_key.is_some();
        let (operation_id, desired_generation, operation_created) = self
            .create_operation_and_emit_with_correlation_and_dispatch(
                "SnapshotVolume",
                volume_node_id,
                ResourceKind::Volume,
                Some(volume_id.clone()),
                &meta,
                Some(discriminator),
                Some(correlation_payload.clone()),
                None,
                None,
                None,
                replay_idempotency_key,
                replay_generation,
                key_prefix.as_deref(),
            )
            .await?;
        self.ensure_snapshot_replay_matches(
            &operation_id,
            operation_created,
            "SnapshotVolume",
            &volume_id,
            &correlation_payload,
        )
        .await?;
        self.backfill_dispatch_payload(
            &operation_id,
            operation_created || pre_create_replay,
            &correlation_payload,
        )
        .await?;

        self.persist_intent_and_accept_adopted_when_written(&operation_id, audit, || async {
            self.desired_state_repo
                .set_volume_snapshot(
                    &chv_controlplane_store::VolumeSnapshotPatchInput {
                        volume_id: volume_id.clone(),
                        desired_generation,
                        desired_status: None,
                        requested_by: Self::normalize_requested_by(&meta),
                        updated_by: None,
                        snapshot_op: Some("create".to_string()),
                        snapshot_name: Some(correlation_payload.clone()),
                        snapshot_operation_id: Some(operation_id.to_string()),
                        requested_unix_ms: Self::now_ms(),
                    },
                    audit.map(AdoptedAudit::insert),
                )
                .await
                .map_err(SnapshotIntentPersistError::from)
        })
        .await?;

        Ok(Self::ok_ack(&operation_id, "snapshot volume accepted"))
    }

    async fn restore_volume(
        &self,
        request: proto::RestoreVolumeRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta.clone())?;
        let request_node_id = Self::parse_node_id(request.node_id.clone())?;
        let volume_id = Self::parse_volume_id(request.volume_id.clone())?;
        let snapshot_name = request.snapshot_name.clone();
        Self::validate_snapshot_name(&snapshot_name)?;

        // Row 3: resolve the durable authority explicitly. Direct-stord is
        // authorized only by exact `legacy`; a Core journal only by exact
        // `core-managed`. Missing/NULL/`core-native`/unknown modes fail closed.
        let (authority, volume_summary, volume_node_id) =
            self.resolve_restore_volume_authority(&volume_id).await?;
        let core_managed = matches!(authority, RestoreVolumeAuthority::CoreManaged);
        let mut replay_idempotency_key = None;
        let mut replay_generation = None;
        let (journal_node_id, expected_generation) = match authority {
            RestoreVolumeAuthority::Legacy => {
                // Historical direct-stord acceptance is preserved for genuinely
                // new work, but a Core-accepted row must never downgrade here.
                self.refuse_core_restore_replay_on_legacy(
                    &meta,
                    &request_node_id,
                    &volume_id,
                    &snapshot_name,
                    request.expected_generation,
                )
                .await?;
                (request_node_id, None)
            }
            RestoreVolumeAuthority::CoreManaged => {
                // Replay recognition precedes generation, attachment/lease,
                // marker, and snapshot-existence probes: after a succeeded
                // restore the generation/marker state can no longer describe
                // the original request.
                let replay = self
                    .lookup_core_restore_replay(
                        &meta,
                        &volume_node_id,
                        &volume_id,
                        &snapshot_name,
                        request.expected_generation,
                    )
                    .await?;
                if let Some(replay) = replay {
                    match replay.status {
                        OperationStatus::Succeeded => {
                            tracing::debug!(
                                operation_id = %replay.operation_id,
                                volume_id = %volume_id,
                                snapshot_name = %snapshot_name,
                                "idempotently replaying a succeeded Core volume restore without probes or intent writes"
                            );
                            return Ok(Self::ok_ack(
                                &replay.operation_id,
                                "restore volume accepted",
                            ));
                        }
                        OperationStatus::Failed
                            if replay.error_code.as_deref() == Some("NODE_REMOVED") =>
                        {
                            return Err(Self::node_removed_during_admission());
                        }
                        OperationStatus::Pending
                        | OperationStatus::Accepted
                        | OperationStatus::Running
                        | OperationStatus::RetryPending
                        | OperationStatus::AwaitingOperatorInput
                        | OperationStatus::Failed => {
                            tracing::debug!(
                                operation_id = %replay.operation_id,
                                volume_id = %volume_id,
                                snapshot_name = %snapshot_name,
                                status = replay.status.as_str(),
                                "reusing the journaled Core volume-restore operation"
                            );
                            replay_idempotency_key = Some(replay.idempotency_key.clone());
                            replay_generation = Some(replay.desired_generation);
                            (replay.dispatch_node_id, Some(replay.expected_generation))
                        }
                        status => {
                            return Err(ControlPlaneServiceError::Conflict(format!(
                                "operation {} is already terminal with status {}; a new volume restore requires a new operation id and observation",
                                replay.operation_id,
                                status.as_str()
                            )));
                        }
                    }
                } else {
                    let plan = self
                        .prepare_core_restore_volume(
                            &volume_id,
                            &snapshot_name,
                            &request,
                            &volume_summary,
                            &volume_node_id,
                            if meta.operation_id.trim().is_empty() {
                                "restore-accept-probe"
                            } else {
                                meta.operation_id.trim()
                            },
                        )
                        .await?;
                    debug_assert_eq!(plan.node_id, volume_node_id);
                    debug_assert_eq!(plan.expected_generation.get(), request.expected_generation);
                    tracing::debug!(
                        volume_id = %volume_id,
                        snapshot_name = %snapshot_name,
                        backend_class = %plan.backend_class,
                        volume_spec_bytes = plan.volume_spec_json.len(),
                        owner_id = %plan.owner_id,
                        volume_kind = %plan.volume_kind,
                        "resolved durable Core volume-restore provenance"
                    );
                    (plan.node_id, Some(plan.expected_generation))
                }
            }
        };

        // E04 live-leg fix: `RestoreVolume` dispatches its snapshot name from
        // `operations.correlation_id` (raw name; legacy discriminator prefixed).
        // Core-managed rows pass the caller-observed generation into the
        // specialized store path; explicit legacy passes None (E=NULL).
        let pre_create_replay = replay_idempotency_key.is_some();
        let (operation_id, mut desired_generation, operation_created) = self
            .create_operation_and_emit_with_correlation_and_dispatch(
                "RestoreVolume",
                journal_node_id,
                ResourceKind::Volume,
                Some(volume_id.clone()),
                &meta,
                Some(format!("snapshot_name={}", snapshot_name)),
                Some(snapshot_name.clone()),
                None,
                None,
                expected_generation,
                replay_idempotency_key,
                replay_generation,
                None,
            )
            .await?;

        if core_managed && !operation_created && !pre_create_replay {
            let record = self
                .operation_repo
                .find_restore_volume_replay_by_operation_id(&operation_id)
                .await?
                .ok_or_else(|| {
                    ControlPlaneServiceError::Internal(format!(
                        "store reported replay of Core restore operation {operation_id} but the journal row is missing"
                    ))
                })?;
            let replay = self.validate_core_restore_replay(
                record,
                &meta,
                &volume_id,
                &snapshot_name,
                request.expected_generation,
            )?;
            desired_generation = replay.desired_generation;
            match replay.status {
                OperationStatus::Succeeded => {
                    tracing::debug!(
                        operation_id = %replay.operation_id,
                        volume_id = %volume_id,
                        snapshot_name = %snapshot_name,
                        "idempotently replaying a concurrently journaled succeeded Core volume restore"
                    );
                    return Ok(Self::ok_ack(
                        &replay.operation_id,
                        "restore volume accepted",
                    ));
                }
                OperationStatus::Failed if replay.error_code.as_deref() == Some("NODE_REMOVED") => {
                    return Err(Self::node_removed_during_admission());
                }
                OperationStatus::Pending
                | OperationStatus::Accepted
                | OperationStatus::Running
                | OperationStatus::RetryPending
                | OperationStatus::AwaitingOperatorInput
                | OperationStatus::Failed => {
                    tracing::debug!(
                        operation_id = %replay.operation_id,
                        volume_id = %volume_id,
                        snapshot_name = %snapshot_name,
                        status = replay.status.as_str(),
                        "reusing the concurrently journaled Core volume-restore operation"
                    );
                }
                status => {
                    return Err(ControlPlaneServiceError::Conflict(format!(
                        "operation {} is already terminal with status {}; a new volume restore requires a new operation id and observation",
                        replay.operation_id,
                        status.as_str()
                    )));
                }
            }
        }

        self.ensure_snapshot_replay_matches(
            &operation_id,
            operation_created,
            "RestoreVolume",
            &volume_id,
            &snapshot_name,
        )
        .await?;
        self.backfill_dispatch_payload(&operation_id, operation_created, &snapshot_name)
            .await?;

        self.persist_intent_and_accept_adopted_when_written(&operation_id, audit, || async {
            self.desired_state_repo
                .set_volume_snapshot(
                    &chv_controlplane_store::VolumeSnapshotPatchInput {
                        volume_id: volume_id.clone(),
                        desired_generation,
                        desired_status: None,
                        requested_by: Self::normalize_requested_by(&meta),
                        updated_by: None,
                        snapshot_op: Some("restore".to_string()),
                        snapshot_name: Some(snapshot_name.clone()),
                        snapshot_operation_id: Some(operation_id.to_string()),
                        requested_unix_ms: Self::now_ms(),
                    },
                    audit.map(AdoptedAudit::insert),
                )
                .await
                .map_err(SnapshotIntentPersistError::from)
        })
        .await?;

        Ok(Self::ok_ack(&operation_id, "restore volume accepted"))
    }

    async fn delete_volume_snapshot(
        &self,
        request: proto::DeleteVolumeSnapshotRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let request_node_id = Self::parse_node_id(request.node_id)?;
        let volume_id = Self::parse_volume_id(request.volume_id)?;
        Self::validate_snapshot_name(&request.snapshot_name)?;

        // Resolve the durable authority explicitly. A direct-stord send is
        // authorized only by an exact `legacy` record; a Core journal is
        // authorized only by an exact `core-managed` record. Missing, NULL,
        // `core-native`, and unknown modes must never fall back to the
        // legacy path.
        let (authority, volume_summary, volume_node_id) =
            self.resolve_snapshot_delete_authority(&volume_id).await?;
        let core_managed = matches!(authority, SnapshotDeleteAuthority::CoreManaged);
        let mut replay_idempotency_key = None;
        let mut replay_generation = None;
        let (journal_node_id, expected_generation) = match authority {
            SnapshotDeleteAuthority::Legacy => {
                // Historical direct-stord acceptance remains unchanged for
                // genuinely new work. A row already accepted under Core
                // authority must not fall through this path after a
                // downgrade: doing so would append a fresh event and rewrite
                // the marker before dispatch refuses to strip its Core
                // generation/provenance fences.
                self.refuse_core_snapshot_delete_replay_on_legacy(
                    &meta,
                    &request_node_id,
                    &volume_id,
                    &request.snapshot_name,
                    request.expected_generation,
                )
                .await?;
                // The caller's generation field has never fenced the legacy
                // path and is intentionally ignored (journaled NULL).
                (request_node_id, None)
            }
            SnapshotDeleteAuthority::CoreManaged => {
                // Replay recognition precedes generation, attachment/lease,
                // and snapshot-existence probes. After a successful delete the
                // snapshot is intentionally absent and the marker has advanced
                // the volume generation, so those probes can no longer describe
                // the original request. Re-running them would turn an
                // idempotent retry into a misleading NotFound/Conflict.
                let replay = self
                    .lookup_core_snapshot_delete_replay(
                        &meta,
                        &volume_node_id,
                        &volume_id,
                        &request.snapshot_name,
                        request.expected_generation,
                    )
                    .await?;
                if let Some(replay) = replay {
                    match replay.status {
                        OperationStatus::Succeeded => {
                            tracing::debug!(
                                operation_id = %replay.operation_id,
                                volume_id = %volume_id,
                                snapshot_name = %request.snapshot_name,
                                "idempotently replaying a succeeded Core snapshot delete \
                                 without probes or intent writes"
                            );
                            return Ok(Self::ok_ack(
                                &replay.operation_id,
                                "delete volume snapshot accepted",
                            ));
                        }
                        OperationStatus::Failed
                            if replay.error_code.as_deref() == Some("NODE_REMOVED") =>
                        {
                            return Err(Self::node_removed_during_admission());
                        }
                        OperationStatus::Pending
                        | OperationStatus::Accepted
                        | OperationStatus::Running
                        | OperationStatus::RetryPending
                        | OperationStatus::AwaitingOperatorInput
                        | OperationStatus::Failed => {
                            tracing::debug!(
                                operation_id = %replay.operation_id,
                                volume_id = %volume_id,
                                snapshot_name = %request.snapshot_name,
                                status = replay.status.as_str(),
                                "reusing the journaled Core snapshot-delete operation"
                            );
                            replay_idempotency_key = Some(replay.idempotency_key.clone());
                            replay_generation = Some(replay.desired_generation);
                            (replay.dispatch_node_id, Some(replay.expected_generation))
                        }
                        status => {
                            // A terminal non-success is not a successful
                            // idempotent replay. Refuse it without probing,
                            // appending an event, or rewriting the marker; a
                            // genuinely new delete must present a fresh
                            // operation id and observation.
                            return Err(ControlPlaneServiceError::Conflict(format!(
                                "operation {} is already terminal with status {}; a new \
                                 snapshot delete requires a new operation id and observation",
                                replay.operation_id,
                                status.as_str()
                            )));
                        }
                    }
                } else {
                    let plan = self
                        .prepare_core_snapshot_delete(
                            &volume_id,
                            &request.snapshot_name,
                            request.expected_generation,
                            &volume_summary,
                            &volume_node_id,
                            if meta.operation_id.trim().is_empty() {
                                "snapshot-delete-accept-probe"
                            } else {
                                meta.operation_id.trim()
                            },
                        )
                        .await?;
                    debug_assert_eq!(plan.node_id, volume_node_id);
                    debug_assert_eq!(plan.expected_generation.get(), request.expected_generation);
                    tracing::debug!(
                        volume_id = %volume_id,
                        backend_class = %plan.backend_class,
                        volume_spec_bytes = plan.volume_spec_json.len(),
                        owner_id = %plan.owner_id,
                        volume_kind = %plan.volume_kind,
                        "resolved durable Core snapshot-delete provenance"
                    );
                    (plan.node_id, Some(plan.expected_generation))
                }
            }
        };

        // E04 live-leg fix: `DeleteVolumeSnapshot` dispatches its snapshot
        // name from `operations.correlation_id` (see `snapshot_volume`).
        // Core-managed passes its caller-observed generation into the
        // specialized store path; explicit legacy passes None, preserving the
        // historical E=NULL journal. A replayed auto operation also supplies
        // its original generation-derived idempotency key.
        let pre_create_replay = replay_idempotency_key.is_some();
        let (operation_id, mut desired_generation, operation_created) = self
            .create_operation_and_emit_with_correlation_and_dispatch(
                "DeleteVolumeSnapshot",
                journal_node_id,
                ResourceKind::Volume,
                Some(volume_id.clone()),
                &meta,
                Some(format!("snapshot_name={}", request.snapshot_name)),
                Some(request.snapshot_name.clone()),
                None,
                None,
                expected_generation,
                replay_idempotency_key,
                replay_generation,
                None,
            )
            .await?;

        // A concurrent first accept can journal the same natural identity
        // `(volume, snapshot, E)` after this request's pre-create replay
        // lookup but before its operation INSERT. The specialized store
        // entry point converges on that row and reports `created=false`;
        // apply the same replay-status handling as the pre-create path before
        // touching the marker or acceptance state.
        if core_managed && !operation_created && !pre_create_replay {
            let record = self
                .operation_repo
                .find_snapshot_delete_replay_by_operation_id(&operation_id)
                .await?
                .ok_or_else(|| {
                    ControlPlaneServiceError::Internal(format!(
                        "store reported replay of Core snapshot-delete operation \
                         {operation_id} but the journal row is missing"
                    ))
                })?;
            let replay = self.validate_core_snapshot_delete_replay(
                record,
                &meta,
                &volume_id,
                &request.snapshot_name,
                request.expected_generation,
            )?;
            desired_generation = replay.desired_generation;
            match replay.status {
                OperationStatus::Succeeded => {
                    tracing::debug!(
                        operation_id = %replay.operation_id,
                        volume_id = %volume_id,
                        snapshot_name = %request.snapshot_name,
                        "idempotently replaying a concurrently journaled succeeded Core \
                         snapshot delete"
                    );
                    return Ok(Self::ok_ack(
                        &replay.operation_id,
                        "delete volume snapshot accepted",
                    ));
                }
                OperationStatus::Failed if replay.error_code.as_deref() == Some("NODE_REMOVED") => {
                    return Err(Self::node_removed_during_admission());
                }
                OperationStatus::Pending
                | OperationStatus::Accepted
                | OperationStatus::Running
                | OperationStatus::RetryPending
                | OperationStatus::AwaitingOperatorInput
                | OperationStatus::Failed => {
                    tracing::debug!(
                        operation_id = %replay.operation_id,
                        volume_id = %volume_id,
                        snapshot_name = %request.snapshot_name,
                        status = replay.status.as_str(),
                        "reusing the concurrently journaled Core snapshot-delete operation"
                    );
                }
                status => {
                    return Err(ControlPlaneServiceError::Conflict(format!(
                        "operation {} is already terminal with status {}; a new \
                         snapshot delete requires a new operation id and observation",
                        replay.operation_id,
                        status.as_str()
                    )));
                }
            }
        }

        self.ensure_snapshot_replay_matches(
            &operation_id,
            operation_created,
            "DeleteVolumeSnapshot",
            &volume_id,
            &request.snapshot_name,
        )
        .await?;
        self.backfill_dispatch_payload(&operation_id, operation_created, &request.snapshot_name)
            .await?;

        self.persist_intent_and_accept_adopted_when_written(&operation_id, audit, || async {
            self.desired_state_repo
                .set_volume_snapshot(
                    &chv_controlplane_store::VolumeSnapshotPatchInput {
                        volume_id: volume_id.clone(),
                        desired_generation,
                        desired_status: None,
                        requested_by: Self::normalize_requested_by(&meta),
                        updated_by: None,
                        snapshot_op: Some("delete".to_string()),
                        snapshot_name: Some(request.snapshot_name),
                        snapshot_operation_id: Some(operation_id.to_string()),
                        requested_unix_ms: Self::now_ms(),
                    },
                    audit.map(AdoptedAudit::insert),
                )
                .await
                .map_err(SnapshotIntentPersistError::from)
        })
        .await?;

        Ok(Self::ok_ack(
            &operation_id,
            "delete volume snapshot accepted",
        ))
    }

    async fn clone_volume(
        &self,
        request: proto::CloneVolumeRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let _request_node_id = Self::parse_node_id(request.node_id)?;
        let source_volume_id = Self::parse_volume_id(request.source_volume_id)?;
        let target_volume_id = Self::parse_volume_id(request.target_volume_id)?;

        let source = self
            .desired_state_repo
            .get_volume_summary(&source_volume_id)
            .await?
            .ok_or_else(|| {
                ControlPlaneServiceError::NotFound(format!(
                    "source volume {} not found",
                    source_volume_id
                ))
            })?;
        let (authority, placement_node_id) = self
            .resolve_volume_copy_authority("volume clone", &source_volume_id, &source)
            .await?;
        let core_managed = matches!(authority, VolumeCopyAuthority::CoreManaged);
        let source_discriminator = format!("source={}", source_volume_id);
        let correlation_payload = source_discriminator.clone();
        let mut replay_idempotency_key = None;
        let mut replay_generation = None;
        match authority {
            VolumeCopyAuthority::Legacy => {
                self.refuse_core_volume_copy_replay_on_legacy(
                    &meta,
                    "CloneVolume",
                    &placement_node_id,
                    &target_volume_id,
                    &correlation_payload,
                    &source_discriminator,
                )
                .await?;
            }
            VolumeCopyAuthority::CoreManaged => {
                self.refuse_legacy_volume_copy_replay_on_core(
                    &meta,
                    "CloneVolume",
                    &placement_node_id,
                    &target_volume_id,
                    &correlation_payload,
                    &source_discriminator,
                )
                .await?;
                if let Some(replay) = self
                    .lookup_core_volume_copy_replay(
                        &meta,
                        "CloneVolume",
                        &placement_node_id,
                        &target_volume_id,
                        &correlation_payload,
                        &source_discriminator,
                    )
                    .await?
                {
                    match replay.status {
                        OperationStatus::Succeeded => {
                            return Ok(Self::ok_ack(&replay.operation_id, "clone volume accepted"));
                        }
                        OperationStatus::Failed
                            if replay.error_code.as_deref() == Some("NODE_REMOVED") =>
                        {
                            return Err(Self::node_removed_during_admission());
                        }
                        OperationStatus::Pending
                        | OperationStatus::Accepted
                        | OperationStatus::Running
                        | OperationStatus::RetryPending
                        | OperationStatus::AwaitingOperatorInput
                        | OperationStatus::Failed => {
                            replay_idempotency_key = Some(replay.idempotency_key.clone());
                            replay_generation = replay.desired_generation;
                        }
                        status => {
                            return Err(ControlPlaneServiceError::Conflict(format!(
                                "operation {} is already terminal with status {}; a new volume \
                                 clone requires a new operation id and observation",
                                replay.operation_id,
                                status.as_str()
                            )));
                        }
                    }
                }
            }
        }
        let replay_eligible =
            !meta.operation_id.trim().is_empty() || replay_idempotency_key.is_some();
        if !replay_eligible
            && self
                .desired_state_repo
                .get_volume_summary(&target_volume_id)
                .await?
                .is_some()
        {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "target volume id already exists: {}",
                target_volume_id
            )));
        }

        let key_prefix = core_managed.then(Self::core_volume_copy_key_prefix);
        let pre_create_replay = replay_idempotency_key.is_some();
        let (operation_id, desired_generation, operation_created) = self
            .create_operation_and_emit_with_correlation_and_dispatch(
                "CloneVolume",
                placement_node_id.clone(),
                ResourceKind::Volume,
                Some(target_volume_id.clone()),
                &meta,
                Some(source_discriminator.clone()),
                Some(source_discriminator.clone()),
                None,
                None,
                None,
                replay_idempotency_key,
                replay_generation,
                key_prefix.as_deref(),
            )
            .await?;
        self.backfill_dispatch_payload(
            &operation_id,
            operation_created || pre_create_replay,
            &source_discriminator,
        )
        .await?;

        let requested_by = Self::normalize_requested_by(&meta);
        let spec = chv_controlplane_store::CloneTargetSpec {
            target_volume_id: target_volume_id.clone(),
            operation_id: operation_id.clone(),
            placement_node_id: Some(placement_node_id.clone()),
            display_name: target_volume_id.as_str().to_string(),
            desired_generation,
            requested_by,
            requested_unix_ms: Self::now_ms(),
        };
        if operation_created {
            self.persist_intent_and_accept_adopted(&operation_id, audit, || async {
                self.desired_state_repo
                    .materialize_clone_target(
                        &source_volume_id,
                        &spec,
                        /* own_replay: */ false,
                        audit.map(AdoptedAudit::insert),
                    )
                    .await
                    .map(|_| ())
            })
            .await?;
        } else {
            self.persist_intent_and_accept_adopted_when_written(&operation_id, audit, || async {
                self.desired_state_repo
                    .materialize_clone_target(
                        &source_volume_id,
                        &spec,
                        /* own_replay: */ true,
                        audit.map(AdoptedAudit::insert),
                    )
                    .await
                    .map(|materialization| materialization.created)
                    .map_err(SnapshotIntentPersistError::from)
            })
            .await?;
        }

        Ok(Self::ok_ack(&operation_id, "clone volume accepted"))
    }

    async fn pause_node_scheduling(
        &self,
        request: proto::PauseNodeSchedulingRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let _node_control_guard = node_control_serial_lock().lock().await;
        let lifecycle = self.require_live_node(&node_id).await?;

        let resource_id = Self::resource_id_from_node_id(&node_id)?;
        let (operation_id, desired_generation, _operation_created) = self
            .create_operation_and_emit_node_control(
                "PauseNodeScheduling",
                node_id.clone(),
                ResourceKind::Node,
                Some(resource_id),
                &meta,
                Some("paused=true".into()),
            )
            .await?;

        // Pausing scheduling must not erase a stronger durable lifecycle
        // base: maintenance stays maintenance, and only an ordinary active
        // node becomes cordoned.
        let membership = if lifecycle.desired_state.eq_ignore_ascii_case("maintenance") {
            "maintenance"
        } else {
            "cordoned"
        };
        self.persist_intent_and_succeed_node_control_adopted(
            "PauseNodeScheduling",
            &node_id,
            &operation_id,
            audit,
            || async {
                self.node_repo
                    .set_scheduling_paused(
                        &NodeSchedulingPatchInput {
                            node_id: node_id.clone(),
                            desired_generation,
                            scheduling_paused: true,
                            requested_by: Self::normalize_requested_by(&meta),
                            updated_by: None,
                            requested_unix_ms: Self::now_ms(),
                        },
                        audit.map(AdoptedAudit::insert),
                    )
                    .await
            },
            || async {
                self.node_repo
                    .set_membership_state(&node_id, membership, Self::now_ms())
                    .await
            },
        )
        .await?;

        Ok(Self::ok_ack(
            &operation_id,
            "pause node scheduling accepted",
        ))
    }

    async fn resume_node_scheduling(
        &self,
        request: proto::ResumeNodeSchedulingRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let _node_control_guard = node_control_serial_lock().lock().await;
        let lifecycle = self.require_live_node(&node_id).await?;
        if !lifecycle.desired_state.eq_ignore_ascii_case("TenantReady") {
            return Err(Self::cluster_refusal(
                409,
                "NODE_NOT_SCHEDULABLE",
                format!(
                    "node {} is in desired state {}; only TenantReady can resume scheduling",
                    node_id, lifecycle.desired_state
                ),
            ));
        }

        let resource_id = Self::resource_id_from_node_id(&node_id)?;
        let (operation_id, desired_generation, _operation_created) = self
            .create_operation_and_emit_node_control(
                "ResumeNodeScheduling",
                node_id.clone(),
                ResourceKind::Node,
                Some(resource_id),
                &meta,
                Some("paused=false".into()),
            )
            .await?;

        self.persist_intent_and_succeed_node_control_adopted(
            "ResumeNodeScheduling",
            &node_id,
            &operation_id,
            audit,
            || async {
                self.node_repo
                    .set_scheduling_paused(
                        &NodeSchedulingPatchInput {
                            node_id: node_id.clone(),
                            desired_generation,
                            scheduling_paused: false,
                            requested_by: Self::normalize_requested_by(&meta),
                            updated_by: None,
                            requested_unix_ms: Self::now_ms(),
                        },
                        audit.map(AdoptedAudit::insert),
                    )
                    .await
            },
            || async {
                self.node_repo
                    .set_membership_state(&node_id, "active", Self::now_ms())
                    .await
            },
        )
        .await?;

        Ok(Self::ok_ack(
            &operation_id,
            "resume node scheduling accepted",
        ))
    }

    async fn drain_node(
        &self,
        request: proto::DrainNodeRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let _node_control_guard = node_control_serial_lock().lock().await;
        let lifecycle = self.require_live_node(&node_id).await?;

        if lifecycle.desired_state.eq_ignore_ascii_case("Maintenance") {
            return Err(Self::cluster_refusal(
                409,
                "NODE_NOT_SCHEDULABLE",
                format!("node {} is in maintenance; exit maintenance first", node_id),
            ));
        }

        let authority_mode = self.node_repo.get_authority_mode(&node_id).await?;
        if authority_mode.as_deref() == Some(AUTHORITY_MODE_CORE_MANAGED) {
            return crate::node_rehome::handle_core_managed_drain(
                self,
                &meta,
                &node_id,
                &lifecycle,
                request.allow_workload_stop,
                audit,
            )
            .await;
        }

        // Drain is level-triggered: a retry on an already-Draining node must
        // re-derive progress from current evidence and reconcile missing stop
        // intents instead of returning a no-op success.
        let already_draining = lifecycle.desired_state.eq_ignore_ascii_case("Draining");
        let workloads = self.node_repo.list_node_workloads(&node_id).await?;
        let may_run: Vec<&NodeWorkloadRow> = workloads
            .iter()
            .filter(|row| Self::workload_may_run(row))
            .collect();
        if !may_run.is_empty() && !request.allow_workload_stop {
            return Err(Self::cluster_refusal(
                409,
                "DRAIN_BLOCKED",
                format!(
                    "node {} still has {} workload(s) that may run; retry with allow_workload_stop to stop them",
                    node_id,
                    may_run.len()
                ),
            ));
        }

        if already_draining {
            if request.allow_workload_stop {
                for workload in &may_run {
                    if let Err(err) = self
                        .journal_workload_stop(&node_id, &workload.vm_id, false, &meta, None)
                        .await
                    {
                        let message = format!(
                            "failed to journal StopVm for drain of {}: {}",
                            workload.vm_id, err
                        );
                        self.fail_all_retryable_node_control_operations(
                            "DrainNode",
                            &node_id,
                            "DRAIN_BLOCKED",
                            &message,
                        )
                        .await?;
                        return Err(Self::cluster_refusal(409, "DRAIN_BLOCKED", message));
                    }
                }
            }
            // A legacy accepted or failed-dispatch row from the old
            // accept-for-dispatch model is now truthfully complete: the node
            // is already Draining and the retry reconciled any missing stop
            // intents above. Reconcile every stale retryable sibling row and
            // prefer the newest recorded operation id (including a strict
            // terminal history row) over a synthetic id.
            let operation_id = match self
                .complete_already_applied_node_control_operations("DrainNode", &node_id)
                .await?
            {
                Some(operation_id) => operation_id,
                None => Self::synthetic_operation_id("DrainNode")?,
            };
            return Ok(Self::ok_ack(&operation_id, "drain node already requested"));
        }

        let resource_id = Self::resource_id_from_node_id(&node_id)?;
        let (operation_id, desired_generation, _operation_created) = self
            .create_operation_and_emit_node_control(
                "DrainNode",
                node_id.clone(),
                ResourceKind::Node,
                Some(resource_id),
                &meta,
                Some(format!(
                    "allow_workload_stop={}",
                    request.allow_workload_stop
                )),
            )
            .await?;

        if request.allow_workload_stop {
            for workload in &may_run {
                if let Err(err) = self
                    .journal_workload_stop(&node_id, &workload.vm_id, false, &meta, None)
                    .await
                {
                    let message = format!(
                        "failed to journal StopVm for drain of {}: {}",
                        workload.vm_id, err
                    );
                    self.fail_all_retryable_node_control_operations(
                        "DrainNode",
                        &node_id,
                        "DRAIN_BLOCKED",
                        &message,
                    )
                    .await?;
                    return Err(Self::cluster_refusal(409, "DRAIN_BLOCKED", message));
                }
            }
        }

        self.persist_intent_and_succeed_node_control_adopted(
            "DrainNode",
            &node_id,
            &operation_id,
            audit,
            || async {
                self.node_repo
                    .set_drain_intent(
                        &NodeDrainIntentInput {
                            node_id: node_id.clone(),
                            desired_generation,
                            allow_workload_stop: Some(request.allow_workload_stop),
                            requested_by: Self::normalize_requested_by(&meta),
                            updated_by: None,
                            requested_unix_ms: Self::now_ms(),
                        },
                        audit.map(AdoptedAudit::insert),
                    )
                    .await
            },
            || async { Ok::<(), ControlPlaneServiceError>(()) },
        )
        .await?;

        Ok(Self::ok_ack(&operation_id, "drain node accepted"))
    }

    async fn enter_maintenance(
        &self,
        request: proto::EnterMaintenanceRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let _node_control_guard = node_control_serial_lock().lock().await;
        let lifecycle = self.require_live_node(&node_id).await?;

        let authority_mode = self.node_repo.get_authority_mode(&node_id).await?;
        let core_managed = authority_mode.as_deref() == Some(AUTHORITY_MODE_CORE_MANAGED);
        if core_managed {
            let activity = chv_controlplane_store::NodeRehomeRepository::new(self.rehome_pool())
                .inspect_node_activity(node_id.as_str())
                .await?;
            if activity.blocks_maintenance_entry() {
                let detail = activity
                    .unresolved_plan
                    .as_ref()
                    .map(|plan| format!("unresolved re-home plan {}", plan.plan_id))
                    .or_else(|| {
                        let ids = &activity.non_terminal_migration_ids;
                        (!ids.is_empty())
                            .then(|| format!("non-terminal migration(s) {}", ids.join(", ")))
                    })
                    .unwrap_or_else(|| {
                        "unresolved re-home entry or migration activity".to_string()
                    });
                return Err(Self::cluster_refusal(
                    409,
                    "DRAIN_BLOCKED",
                    format!(
                        "node {} cannot enter maintenance while {detail}; cancel or resolve the re-home plan/migration explicitly",
                        node_id
                    ),
                ));
            }
        }

        if lifecycle.desired_state.eq_ignore_ascii_case("Maintenance") {
            // The node is already in Maintenance, but the required membership
            // projection must still be applied/verified before this retry can
            // terminalize any recorded operation. A write failure fails the
            // active/requested recorded row truthfully instead of completing an
            // orphaned `Pending` or legacy row.
            if let Err(err) = self
                .node_repo
                .set_membership_state(&node_id, "maintenance", Self::now_ms())
                .await
            {
                let err: ControlPlaneServiceError = err.into();
                self.fail_requested_or_recorded_node_control_operation(
                    "EnterMaintenance",
                    &node_id,
                    &meta,
                    "INTENT_PERSISTENCE_FAILED",
                    &err.to_string(),
                )
                .await?;
                return Err(err);
            }
            let operation_id = match self
                .complete_already_applied_node_control_operations("EnterMaintenance", &node_id)
                .await?
            {
                Some(operation_id) => operation_id,
                None => Self::synthetic_operation_id("EnterMaintenance")?,
            };
            return Ok(Self::ok_ack(&operation_id, "node already in maintenance"));
        }

        if request.force && request.reason.trim().is_empty() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "force entering maintenance requires a non-empty reason".into(),
            ));
        }

        let workloads = self.node_repo.list_node_workloads(&node_id).await?;
        let may_run = workloads
            .iter()
            .filter(|row| Self::workload_may_run(row))
            .count();
        if may_run > 0 && !request.force {
            return Err(Self::cluster_refusal(
                409,
                "DRAIN_BLOCKED",
                format!(
                    "node {} still has {} workload(s) that may run; drain or retry with force and a reason",
                    node_id, may_run
                ),
            ));
        }

        let resource_id = Self::resource_id_from_node_id(&node_id)?;
        let (operation_id, desired_generation, _operation_created) = self
            .create_operation_and_emit_node_control(
                "EnterMaintenance",
                node_id.clone(),
                ResourceKind::Node,
                Some(resource_id),
                &meta,
                Some(request.reason.clone()),
            )
            .await?;

        if core_managed {
            // Core-managed maintenance entry records the force flag and reason
            // in service-generated, allowlisted audit metadata atomically with
            // the state mutation. The gRPC request audit row remains the
            // server adapter's direct evidence for this RPC.
            let audit_row = crate::node_rehome::rehome_audit(
                "node_rehome.maintenance_entered",
                node_id.as_str(),
                Some(operation_id.as_str()),
                Some(serde_json::json!({
                    "node_id": node_id.as_str(),
                    "operation_id": operation_id.as_str(),
                    "desired_state": "Maintenance",
                    "force": request.force,
                    "reason": request.reason,
                    "generation": desired_generation.get(),
                })),
                chv_controlplane_store::AUDIT_OUTCOME_SUCCESS,
            );
            let local_committed = std::sync::atomic::AtomicBool::new(false);
            let local_adopted = AdoptedAudit::new(&audit_row, &local_committed);
            self.persist_node_control_intent_adopted(
                &operation_id,
                Some(&local_adopted),
                || async {
                    self.node_repo
                        .set_state_preserving_policy(
                            &NodeStatePatchInput {
                                node_id: node_id.clone(),
                                desired_state: NodeState::Maintenance,
                                desired_generation,
                                requested_by: Self::normalize_requested_by(&meta),
                                updated_by: None,
                                state_reason: Some(request.reason.clone()),
                                requested_unix_ms: Self::now_ms(),
                            },
                            Some(&audit_row),
                        )
                        .await
                },
            )
            .await?;
            if let Err(err) = self
                .node_repo
                .set_membership_state(&node_id, "maintenance", Self::now_ms())
                .await
            {
                let err: ControlPlaneServiceError = err.into();
                self.fail_node_control_operation(
                    &operation_id,
                    "INTENT_PERSISTENCE_FAILED",
                    &err.to_string(),
                )
                .await?;
                return Err(err);
            }
            self.complete_rehome_node_control_operation(
                "EnterMaintenance",
                &node_id,
                &operation_id,
            )
            .await?;
        } else {
            self.persist_intent_and_succeed_node_control_adopted(
                "EnterMaintenance",
                &node_id,
                &operation_id,
                audit,
                || async {
                    self.node_repo
                        .set_state_preserving_policy(
                            &NodeStatePatchInput {
                                node_id: node_id.clone(),
                                desired_state: NodeState::Maintenance,
                                desired_generation,
                                requested_by: Self::normalize_requested_by(&meta),
                                updated_by: None,
                                state_reason: Some(request.reason.clone()),
                                requested_unix_ms: Self::now_ms(),
                            },
                            audit.map(AdoptedAudit::insert),
                        )
                        .await
                },
                || async {
                    self.node_repo
                        .set_membership_state(&node_id, "maintenance", Self::now_ms())
                        .await
                },
            )
            .await?;
        }

        Ok(Self::ok_ack(&operation_id, "enter maintenance accepted"))
    }

    async fn exit_maintenance(
        &self,
        request: proto::ExitMaintenanceRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let _node_control_guard = node_control_serial_lock().lock().await;
        let lifecycle = self.require_live_node(&node_id).await?;

        let heartbeat_fresh = lifecycle.has_observation
            && matches!(lifecycle.heartbeat_age_seconds, Some(age) if age <= 15);
        let inventory_fresh = lifecycle.has_inventory
            && matches!(lifecycle.inventory_age_seconds, Some(age) if age <= 45);
        if !heartbeat_fresh || !inventory_fresh {
            return Err(Self::cluster_refusal(
                409,
                "NODE_NOT_SCHEDULABLE",
                format!(
                    "node {} has no fresh heartbeat/inventory evidence (heartbeat age {:?}s, inventory age {:?}s)",
                    node_id, lifecycle.heartbeat_age_seconds, lifecycle.inventory_age_seconds
                ),
            ));
        }

        let resource_id = Self::resource_id_from_node_id(&node_id)?;
        let (operation_id, desired_generation, _operation_created) = self
            .create_operation_and_emit_node_control(
                "ExitMaintenance",
                node_id.clone(),
                ResourceKind::Node,
                Some(resource_id),
                &meta,
                None,
            )
            .await?;

        let membership = if lifecycle.scheduling_paused {
            "cordoned"
        } else {
            "active"
        };
        self.persist_intent_and_succeed_node_control_adopted(
            "ExitMaintenance",
            &node_id,
            &operation_id,
            audit,
            || async {
                self.node_repo
                    .set_state_preserving_policy(
                        &NodeStatePatchInput {
                            node_id: node_id.clone(),
                            desired_state: NodeState::TenantReady,
                            desired_generation,
                            requested_by: Self::normalize_requested_by(&meta),
                            updated_by: None,
                            state_reason: None,
                            requested_unix_ms: Self::now_ms(),
                        },
                        audit.map(AdoptedAudit::insert),
                    )
                    .await
            },
            || async {
                self.node_repo
                    .set_membership_state(&node_id, membership, Self::now_ms())
                    .await
            },
        )
        .await?;

        Ok(Self::ok_ack(&operation_id, "exit maintenance accepted"))
    }

    async fn remove_node(
        &self,
        request: proto::RemoveNodeRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let reason = request.reason.trim().to_string();
        if reason.is_empty() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "remove requires a non-empty reason".into(),
            ));
        }

        let lifecycle =
            self.node_repo
                .get_node_lifecycle(&node_id)
                .await
                .map_err(|err| match err {
                    chv_controlplane_store::StoreError::NotFound { .. } => {
                        Self::node_not_found(&node_id)
                    }
                    other => other.into(),
                })?;

        if lifecycle.is_removed() {
            return self.recorded_removal_ack(&node_id).await;
        }

        let resource_id = Self::resource_id_from_node_id(&node_id)?;
        let create = self
            .create_operation_and_emit(
                "RemoveNode",
                node_id.clone(),
                ResourceKind::Node,
                Some(resource_id),
                &meta,
                Some(format!(
                    "allow_workload_stop={}",
                    request.allow_workload_stop
                )),
            )
            .await;
        let (operation_id, _desired_generation, _operation_created) = match create {
            Ok(created) => created,
            Err(ControlPlaneServiceError::ClusterApi {
                status: 404, code, ..
            }) if code == "NODE_NOT_FOUND" => {
                // A concurrent removal won between the read above and the
                // guarded INSERT. Replay its recorded outcome instead of
                // reporting the node as unknown.
                if self.node_is_removed(&node_id).await? {
                    return self.recorded_removal_ack(&node_id).await;
                }
                return Err(Self::node_not_found(&node_id));
            }
            Err(err) => return Err(err),
        };

        let workloads = self.node_repo.list_node_workloads(&node_id).await?;
        let reachable = Self::node_is_reachable(&lifecycle);
        let may_run: Vec<NodeWorkloadRow> = workloads
            .iter()
            .filter(|row| Self::workload_may_run(row))
            .cloned()
            .collect();

        if !may_run.is_empty() && !request.allow_workload_stop {
            let message = format!(
                "node {} still has {} workload(s) that may run; retry with allow_workload_stop",
                node_id,
                may_run.len()
            );
            self.fail_operation_with_code(&operation_id, "NODE_REMOVAL_UNSAFE", &message)
                .await?;
            return Err(Self::cluster_refusal(409, "NODE_REMOVAL_UNSAFE", message));
        }

        if !reachable {
            // ADR-030 §7 / D-CL3: an unreachable host has no confirmed stop
            // and no confirmed fence. Even with no currently recorded VM, we
            // cannot prove the machine is off, so removal is refused until
            // E12 supplies BMC/PDU fencing. Certificate revocation is never
            // a data-plane fence.
            let message = format!(
                "node {} is unreachable; removal needs a confirmed hard power-off (E12)",
                node_id
            );
            self.fail_operation_with_code(&operation_id, "NODE_REMOVAL_UNSAFE", &message)
                .await?;
            return Err(Self::cluster_refusal(409, "NODE_REMOVAL_UNSAFE", message));
        }

        // Core-managed nodes have no force-stop mutation. Their stop path is
        // executor-backed and may legitimately outlive the legacy removal
        // window (graceful guest window + vmm.shutdown + kill confirmation),
        // so removal follows the original StopVm operation instead of
        // escalating to a known-unsupported ForceStopVm.
        let core_managed = self
            .node_repo
            .get_authority_mode(&node_id)
            .await?
            .as_deref()
            == Some(chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED);

        // Legacy authority: graceful stop first, then escalate to
        // ForceStopVm for anything still not observed Stopped.
        if !core_managed && request.allow_workload_stop && reachable && !may_run.is_empty() {
            for workload in &may_run {
                if let Err(err) = self
                    .journal_workload_stop(&node_id, &workload.vm_id, false, &meta, None)
                    .await
                {
                    let message = format!(
                        "failed to journal graceful StopVm for {}: {}",
                        workload.vm_id, err
                    );
                    self.fail_operation_with_code(&operation_id, "NODE_REMOVAL_UNSAFE", &message)
                        .await?;
                    return Err(Self::cluster_refusal(409, "NODE_REMOVAL_UNSAFE", message));
                }
            }
        }

        let started = tokio::time::Instant::now();
        let deadline = started + self.removal_timeout;
        let graceful_deadline = (started + self.removal_graceful_timeout).min(deadline);
        // A Core-managed Stop owns a bounded teardown of its own. Give it
        // headroom beyond the legacy removal deadline instead of declaring
        // failure while the original operation is still truthfully in
        // flight. Core mode never force-escalates.
        let core_stop_deadline = started + self.removal_timeout.saturating_mul(3);
        let mut escalated = false;

        // Proof-capable StopVm operations followed by this removal. Barrier
        // -only stops (older than a start/power intent, or ForceStopVm) are
        // read from the ledger separately and are never accepted as proof.
        let mut core_stop_operations: Vec<CoreStopOperation> = Vec::new();
        let mut core_stop_attempted: HashSet<String> = HashSet::new();
        let mut confirmed_core_stops: HashSet<OperationId> = HashSet::new();

        loop {
            let current = self.node_repo.list_node_workloads(&node_id).await?;
            let now = tokio::time::Instant::now();

            if core_managed {
                let active_stop_operations = self
                    .operation_repo
                    .active_vm_stop_operations_for_node(node_id.as_str())
                    .await?;

                // Follow every proof-capable StopVm this removal selected.
                // A terminal failure refuses the removal; it must not be
                // silently retried behind the operator's back and it must
                // never fall through to an unsupported force-stop.
                let mut tracked_stop_active = false;
                for tracked in &core_stop_operations {
                    if confirmed_core_stops.contains(&tracked.operation_id) {
                        continue;
                    }
                    let outcome = self
                        .operation_repo
                        .operation_outcome(&tracked.operation_id)
                        .await?;
                    let Some((status_text, error_code)) = outcome else {
                        return Err(ControlPlaneServiceError::Internal(format!(
                            "StopVm operation {} for {} disappeared while removing node {}",
                            tracked.operation_id, tracked.vm_id, node_id
                        )));
                    };
                    let status = OperationStatus::from_str(&status_text).map_err(|e| {
                        ControlPlaneServiceError::Internal(format!(
                            "StopVm operation {} has invalid status {:?}: {e}",
                            tracked.operation_id, status_text
                        ))
                    })?;
                    if status.is_terminal() {
                        if status == OperationStatus::Succeeded {
                            confirmed_core_stops.insert(tracked.operation_id.clone());
                            continue;
                        }
                        let code = error_code.as_deref().unwrap_or("UNKNOWN");
                        let message = format!(
                            "node {} removal refused: StopVm for {} reached terminal status {} ({}); core-managed nodes cannot escalate to ForceStopVm",
                            node_id, tracked.vm_id, status, code
                        );
                        self.fail_operation_with_code(
                            &operation_id,
                            "NODE_REMOVAL_UNSAFE",
                            &message,
                        )
                        .await?;
                        return Err(Self::cluster_refusal(409, "NODE_REMOVAL_UNSAFE", message));
                    }
                    tracked_stop_active = true;
                }

                let is_confirmed = |operation_id: &str| {
                    confirmed_core_stops
                        .iter()
                        .any(|confirmed| confirmed.as_str() == operation_id)
                };
                let barrier_pending = active_stop_operations
                    .iter()
                    .any(|operation| !is_confirmed(&operation.operation_id));

                // Snapshot the latest lifecycle operation per workload.
                // An in-flight StopVm that is itself the newest lifecycle
                // operation is safe to follow even without
                // allow_workload_stop: it is already the explicit teardown
                // operation and does not need a new mutation.
                let mut evidence_rows = Vec::with_capacity(current.len());
                for workload in &current {
                    let (evidence, latest) =
                        self.core_vmm_teardown_evidence(&workload.vm_id).await?;
                    if let CoreVmmTeardownEvidence::StopInFlight(stop_operation) = &evidence {
                        if !core_stop_operations
                            .iter()
                            .any(|tracked| &tracked.operation_id == stop_operation)
                        {
                            core_stop_operations.push(CoreStopOperation {
                                vm_id: workload.vm_id.clone(),
                                operation_id: stop_operation.clone(),
                                journal_sequence: latest
                                    .as_ref()
                                    .map_or(0, |operation| operation.journal_sequence),
                            });
                            core_stop_attempted.insert(workload.vm_id.clone());
                            tracked_stop_active = true;
                        }
                    }
                    evidence_rows.push((workload, evidence, latest));
                }

                let mut all_proven = !barrier_pending && !tracked_stop_active;
                let mut pending_core_vms: Vec<String> = Vec::new();
                let mut to_journal: Vec<String> = Vec::new();

                for (workload, evidence, latest) in &evidence_rows {
                    let may_run_now = Self::workload_may_run(workload);
                    let mut proven_by_tracked_stop = false;
                    let mut proof_stop_in_flight = false;
                    for tracked in core_stop_operations
                        .iter()
                        .filter(|tracked| tracked.vm_id == workload.vm_id)
                    {
                        if confirmed_core_stops.contains(&tracked.operation_id) {
                            if self
                                .core_stop_proves_current_incarnation(tracked, latest.as_ref())
                                .await?
                            {
                                proven_by_tracked_stop = true;
                            }
                        } else {
                            proof_stop_in_flight = true;
                        }
                    }

                    let historical_stop_proof = matches!(evidence, CoreVmmTeardownEvidence::Proven);
                    // A historical StopVm is only enough for a workload
                    // that is no longer may-run. If desired/observed state
                    // says it may run, a fresh explicit stop must pin it
                    // even when an older StopVm succeeded. `Proven` already
                    // excludes a stop whose generation does not strictly
                    // exceed every start/power operation (Core accepts equal
                    // generations).
                    let proven = proven_by_tracked_stop || (historical_stop_proof && !may_run_now);
                    if proven {
                        continue;
                    }

                    all_proven = false;
                    pending_core_vms.push(workload.vm_id.clone());

                    // An already-running proof-capable stop owns the
                    // teardown. Follow it; never race it with another stop.
                    if proof_stop_in_flight {
                        continue;
                    }

                    if !request.allow_workload_stop {
                        let message = format!(
                            "node {} removal refused: workload {} has no VMM-teardown proof (observed Stopped alone is insufficient for a --no-shutdown VMM); retry with allow_workload_stop",
                            node_id, workload.vm_id
                        );
                        self.fail_operation_with_code(
                            &operation_id,
                            "NODE_REMOVAL_UNSAFE",
                            &message,
                        )
                        .await?;
                        return Err(Self::cluster_refusal(409, "NODE_REMOVAL_UNSAFE", message));
                    }

                    // A barrier that cannot prove teardown (an older stop,
                    // or a force stop) must finish before a fresh explicit
                    // stop is issued. Never run two teardown operations
                    // concurrently against one VM.
                    let barrier_for_vm = active_stop_operations.iter().any(|operation| {
                        operation.vm_id == workload.vm_id && !is_confirmed(&operation.operation_id)
                    });
                    if barrier_for_vm {
                        continue;
                    }

                    if core_stop_attempted.contains(&workload.vm_id) {
                        // The selected stop already reached a terminal
                        // outcome but no longer describes the current
                        // incarnation (for example a concurrent StartVm).
                        // A retry must make a fresh authorization decision.
                        let message = format!(
                            "node {} removal refused: StopVm for {} did not leave current VMM-teardown proof; retry removal to issue a fresh stop",
                            node_id, workload.vm_id
                        );
                        self.fail_operation_with_code(
                            &operation_id,
                            "NODE_REMOVAL_UNSAFE",
                            &message,
                        )
                        .await?;
                        return Err(Self::cluster_refusal(409, "NODE_REMOVAL_UNSAFE", message));
                    }

                    to_journal.push(workload.vm_id.clone());
                }

                if all_proven {
                    break;
                }

                if now >= core_stop_deadline {
                    for operation in &active_stop_operations {
                        if !pending_core_vms
                            .iter()
                            .any(|vm_id| vm_id == &operation.vm_id)
                        {
                            pending_core_vms.push(operation.vm_id.clone());
                        }
                    }
                    let message = format!(
                        "node {} removal timed out waiting for core-managed StopVm VMM teardown; pending: {}",
                        node_id,
                        pending_core_vms.join(", ")
                    );
                    self.fail_operation_with_code(&operation_id, "NODE_REMOVAL_UNSAFE", &message)
                        .await?;
                    return Err(Self::cluster_refusal(409, "NODE_REMOVAL_UNSAFE", message));
                }

                for vm_id in to_journal {
                    match self
                        .journal_workload_stop(&node_id, &vm_id, false, &meta, Some(&operation_id))
                        .await
                    {
                        Ok((stop_operation, journal_sequence)) => {
                            core_stop_operations.push(CoreStopOperation {
                                vm_id: vm_id.clone(),
                                operation_id: stop_operation,
                                journal_sequence,
                            });
                            core_stop_attempted.insert(vm_id);
                        }
                        Err(err) => {
                            let message =
                                format!("failed to journal graceful StopVm for {}: {}", vm_id, err);
                            self.fail_operation_with_code(
                                &operation_id,
                                "NODE_REMOVAL_UNSAFE",
                                &message,
                            )
                            .await?;
                            return Err(Self::cluster_refusal(409, "NODE_REMOVAL_UNSAFE", message));
                        }
                    }
                }

                tokio::time::sleep(self.removal_poll_interval).await;
                continue;
            }

            // Legacy authority: observed Stopped is the confirmation
            // contract, with ForceStopVm escalation after the graceful
            // window.
            if current.iter().all(Self::workload_observed_stopped) {
                break;
            }
            if now >= deadline {
                let pending: Vec<&str> = current
                    .iter()
                    .filter(|row| !Self::workload_observed_stopped(row))
                    .map(|row| row.vm_id.as_str())
                    .collect();
                let message = format!(
                    "node {} removal timed out; workloads not confirmed Stopped: {}",
                    node_id,
                    pending.join(", ")
                );
                self.fail_operation_with_code(&operation_id, "NODE_REMOVAL_UNSAFE", &message)
                    .await?;
                return Err(Self::cluster_refusal(409, "NODE_REMOVAL_UNSAFE", message));
            }
            if !escalated && now >= graceful_deadline {
                for workload in &current {
                    if Self::workload_observed_stopped(workload) {
                        continue;
                    }
                    if let Err(err) = self
                        .journal_workload_stop(&node_id, &workload.vm_id, true, &meta, None)
                        .await
                    {
                        let message = format!(
                            "failed to journal ForceStopVm for {}: {}",
                            workload.vm_id, err
                        );
                        self.fail_operation_with_code(
                            &operation_id,
                            "NODE_REMOVAL_UNSAFE",
                            &message,
                        )
                        .await?;
                        return Err(Self::cluster_refusal(409, "NODE_REMOVAL_UNSAFE", message));
                    }
                }
                escalated = true;
            }

            tokio::time::sleep(self.removal_poll_interval).await;
        }

        let removed_by = Self::normalize_requested_by(&meta);
        let outcome = self
            .node_repo
            .tombstone_node(
                &NodeRemovalInput {
                    node_id: node_id.clone(),
                    operation_id: operation_id.to_string(),
                    reason: reason.clone(),
                    removed_by: removed_by.clone(),
                    removed_unix_ms: Self::now_ms(),
                },
                audit.map(AdoptedAudit::insert),
            )
            .await?;

        if !outcome.in_flight_operations.is_empty() {
            let message = format!(
                "node {} still has in-flight operation(s) that may reach the host: {}",
                node_id,
                outcome.in_flight_operations.join(", ")
            );
            self.fail_operation_with_code(&operation_id, "NODE_REMOVAL_UNSAFE", &message)
                .await?;
            return Err(Self::cluster_refusal(409, "NODE_REMOVAL_UNSAFE", message));
        }

        if outcome.already_removed {
            // A concurrent removal committed first. Its transaction already
            // failed this request's queued operation; return the recorded
            // winner so both callers observe one outcome.
            let recorded = outcome.removal_operation_id.ok_or_else(|| {
                ControlPlaneServiceError::Internal(format!(
                    "node {node_id} is tombstoned but has no recorded RemoveNode operation"
                ))
            })?;
            let operation_id = OperationId::new(recorded).map_err(|e| {
                ControlPlaneServiceError::Internal(format!("invalid recorded operation_id: {e}"))
            })?;
            return Ok(Self::ok_ack(&operation_id, "node already removed"));
        }

        if let Some(audit) = audit {
            audit.mark_committed();
        }
        let _ = self
            .event_repo
            .append(&EventAppendInput {
                occurred_unix_ms: Self::now_ms(),
                event_type: EventType::Maintenance,
                severity: EventSeverity::Warning,
                resource_kind: Some(ResourceKind::Node),
                resource_id: Some(Self::resource_id_from_node_id(&node_id)?),
                node_id: Some(node_id.clone()),
                operation_id: Some(operation_id.clone()),
                actor_id: None,
                requested_by: removed_by,
                correlation_id: None,
                message: format!("node {} removed: {}", node_id, reason),
                details: None,
            })
            .await;

        Ok(Self::ok_ack(&operation_id, "node removed"))
    }

    async fn pause_vm(
        &self,
        request: proto::PauseVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let vm_id = Self::parse_vm_id(request.vm_id)?;

        let (operation_id, desired_generation, _operation_created) = self
            .create_operation_and_emit(
                "PauseVm",
                node_id.clone(),
                ResourceKind::Vm,
                Some(vm_id.clone()),
                &meta,
                None,
            )
            .await?;

        self.persist_intent_and_accept_adopted(&operation_id, audit, || async {
            self.desired_state_repo
                .set_vm_power_state(
                    &VmPowerStatePatchInput {
                        vm_id: vm_id.clone(),
                        desired_generation,
                        desired_status: None,
                        requested_by: Self::normalize_requested_by(&meta),
                        updated_by: None,
                        target_node_id: Some(node_id.clone()),
                        desired_power_state: Some("Paused".into()),
                        requested_unix_ms: Self::now_ms(),
                    },
                    audit.map(AdoptedAudit::insert),
                )
                .await
        })
        .await?;

        Ok(Self::ok_ack(&operation_id, "pause vm accepted"))
    }

    async fn resume_vm(
        &self,
        request: proto::ResumeVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let vm_id = Self::parse_vm_id(request.vm_id)?;

        let (operation_id, desired_generation, _operation_created) = self
            .create_operation_and_emit(
                "ResumeVm",
                node_id.clone(),
                ResourceKind::Vm,
                Some(vm_id.clone()),
                &meta,
                None,
            )
            .await?;

        self.persist_intent_and_accept_adopted(&operation_id, audit, || async {
            self.desired_state_repo
                .set_vm_power_state(
                    &VmPowerStatePatchInput {
                        vm_id: vm_id.clone(),
                        desired_generation,
                        desired_status: None,
                        requested_by: Self::normalize_requested_by(&meta),
                        updated_by: None,
                        target_node_id: Some(node_id.clone()),
                        desired_power_state: Some("Running".into()),
                        requested_unix_ms: Self::now_ms(),
                    },
                    audit.map(AdoptedAudit::insert),
                )
                .await
        })
        .await?;

        Ok(Self::ok_ack(&operation_id, "resume vm accepted"))
    }

    async fn power_button_vm(
        &self,
        request: proto::PowerButtonVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let vm_id = Self::parse_vm_id(request.vm_id)?;

        let (operation_id, desired_generation, _operation_created) = self
            .create_operation_and_emit(
                "PowerButtonVm",
                node_id.clone(),
                ResourceKind::Vm,
                Some(vm_id.clone()),
                &meta,
                None,
            )
            .await?;

        self.persist_intent_and_accept_adopted(&operation_id, audit, || async {
            self.desired_state_repo
                .set_vm_power_state(
                    &VmPowerStatePatchInput {
                        vm_id: vm_id.clone(),
                        desired_generation,
                        desired_status: None,
                        requested_by: Self::normalize_requested_by(&meta),
                        updated_by: None,
                        target_node_id: Some(node_id.clone()),
                        desired_power_state: Some("Stopped".into()),
                        requested_unix_ms: Self::now_ms(),
                    },
                    audit.map(AdoptedAudit::insert),
                )
                .await
        })
        .await?;

        Ok(Self::ok_ack(&operation_id, "power button vm accepted"))
    }

    async fn inject_nmi_vm(
        &self,
        request: proto::InjectNmiVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let vm_id = Self::parse_vm_id(request.vm_id)?;

        // NMI is never a removed-node cleanup control: admission requires a
        // live node (and the store re-checks the same guard atomically).
        self.require_node_admits_operation("InjectNmiVm", &node_id)
            .await?;

        // #1249 review blocker: resolve authority explicitly at admission.
        // Missing/NULL/unknown authority fails closed so a legacy row can
        // never be misclassified as Core-managed (or vice versa). The durable
        // marker on Core-managed rows lets the orchestrator distinguish the
        // Core-journal observation contract from legacy non-retry semantics.
        let authority_mode = self.node_repo.get_authority_mode(&node_id).await?;
        let authority = match authority_mode.as_deref() {
            Some(AUTHORITY_MODE_LEGACY) => InjectNmiAuthority::Legacy,
            Some(AUTHORITY_MODE_CORE_MANAGED) => InjectNmiAuthority::CoreManaged,
            other => {
                return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                    "InjectNmiVm on node {node_id} requires an explicit 'legacy' or \
                     'core-managed' authority, found {}",
                    other.unwrap_or("<missing>")
                )));
            }
        };
        let core_managed = matches!(authority, InjectNmiAuthority::CoreManaged);

        // Recognize an exact caller-operation-id replay BEFORE the power gate
        // and independently of the node's current authority: an NMI may have
        // crashed or stopped the guest, or the node may have flipped between
        // legacy and core-managed since acceptance, so probe both durable key
        // shapes and replay through the original one unchanged. The lookup
        // still filters on operation type/resource kind/resource id in the
        // store. A fresh operation runs the strict power gate and journals
        // nothing when it refuses.
        let caller_operation_id = meta.operation_id.trim().to_string();
        let replay_key = if caller_operation_id.is_empty() {
            None
        } else {
            let raw_key = format!("request:{caller_operation_id}");
            let decorated_key =
                inject_nmi_key_with_authority(raw_key.clone(), AUTHORITY_MODE_CORE_MANAGED);
            let mut matched = None;
            for key in [decorated_key, raw_key] {
                if self
                    .operation_repo
                    .recorded_control_plane_operation_by_key(
                        &key,
                        "InjectNmiVm",
                        "vm",
                        vm_id.as_str(),
                    )
                    .await?
                    .is_some()
                {
                    matched = Some(key);
                    break;
                }
            }
            matched
        };
        if replay_key.is_none() {
            let (present, desired_power_state, observed_power_state, observed_at) =
                load_inject_nmi_vm_state(self.desired_state_repo.pool(), vm_id.as_str())
                    .await
                    .map_err(|e| {
                        ControlPlaneServiceError::Internal(format!(
                            "failed to read power state for NMI vm {vm_id}: {e}"
                        ))
                    })?;
            check_inject_nmi_vm_state(
                present,
                desired_power_state.as_deref(),
                observed_power_state.as_deref(),
            )
            .map_err(|refusal| refusal.into_error(vm_id.as_str()))?;
            if !inject_nmi_observation_is_fresh(
                observed_at.as_deref(),
                time::OffsetDateTime::now_utc(),
            ) {
                return Err(InjectNmiVmRefusal::Unobserved.into_error(vm_id.as_str()));
            }
        }

        let key_prefix = core_managed.then(Self::core_inject_nmi_key_prefix);

        // NMI does not advance desired generation, so two distinct NMIs at the
        // same generation would collide on the per-generation auto key when
        // the caller supplies no operation id. Mint a fresh discriminator for
        // each such request; a caller-supplied id keeps the exact
        // `request:<id>` fixed key so retries replay the same operation.
        let idempotency_discriminator = if caller_operation_id.is_empty() {
            Some(format!("nmi-{}", chv_common::gen_resource_id()))
        } else {
            None
        };

        let (operation_id, _desired_generation, _operation_created) = self
            .create_operation_and_emit_with_correlation_and_dispatch(
                "InjectNmiVm",
                node_id.clone(),
                ResourceKind::Vm,
                Some(vm_id),
                &meta,
                idempotency_discriminator,
                None,
                // #1249 review: NMI dispatch is pinned to the node admitted at
                // acceptance (`dispatch_node_id`), not live VM placement, so a
                // later migration/deletion cannot redirect the reaper's
                // observation or the claim path to another host.
                Some(node_id.as_str()),
                None,
                None,
                replay_key,
                None,
                key_prefix.as_deref(),
            )
            .await?;

        self.accept_operation_adopted(&operation_id, audit).await?;

        Ok(Self::ok_ack(&operation_id, "inject nmi vm accepted"))
    }

    async fn add_disk(
        &self,
        request: proto::AddDiskRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let vm_id = Self::parse_vm_id(request.vm_id)?;
        let effective_node_id = self.resolve_undispatchable_effective_node(&vm_id).await?;
        self.reject_core_managed_undispatchable(
            "add_disk",
            &node_id,
            effective_node_id.as_deref(),
            &meta,
        )
        .await?;

        let (operation_id, _, _) = self
            .create_operation_and_emit(
                "AddDisk",
                node_id.clone(),
                ResourceKind::Vm,
                Some(vm_id.clone()),
                &meta,
                Some(format!("disk_id={}", request.disk_id)),
            )
            .await?;

        self.accept_operation_adopted(&operation_id, audit).await?;

        Ok(Self::ok_ack(&operation_id, "add disk accepted"))
    }

    async fn remove_device(
        &self,
        request: proto::RemoveDeviceRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let vm_id = Self::parse_vm_id(request.vm_id)?;
        let effective_node_id = self.resolve_undispatchable_effective_node(&vm_id).await?;
        let core_managed = self
            .core_managed_network_route_requested(
                "remove_device",
                &node_id,
                effective_node_id.as_deref(),
                &meta,
            )
            .await?;
        if !core_managed {
            let (operation_id, _, _) = self
                .create_operation_and_emit(
                    "RemoveDevice",
                    node_id.clone(),
                    ResourceKind::Vm,
                    Some(vm_id.clone()),
                    &meta,
                    Some(format!("device_id={}", request.device_id)),
                )
                .await?;

            self.accept_operation_adopted(&operation_id, audit).await?;

            return Ok(Self::ok_ack(&operation_id, "remove device accepted"));
        }

        // B1 (#1201): a core-managed node admits the legacy removal carrier
        // only for a durably stopped VM and routes it through the explicit
        // Core DetachNetwork operation (the agent's legacy RemoveDevice stays
        // unimplemented in core-managed mode).
        self.ensure_vm_stopped_for_network_attachment(&vm_id)
            .await?;
        let (authority, vm_node_id) = self.resolve_network_attachment_authority(&vm_id).await?;
        if !matches!(authority, NetworkAttachmentAuthority::CoreManaged) {
            return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                "vm {vm_id} network attachment on node {vm_node_id} requires a 'core-managed' \
                 authority for core-managed dispatch"
            )));
        }
        let correlation = self
            .prepare_detach_network_plan(&vm_id, &request.device_id)
            .await?;
        self.accept_core_network_operation(
            "DetachNetwork",
            vm_node_id,
            &vm_id,
            &meta,
            &correlation,
            audit,
            "remove device accepted",
        )
        .await
    }

    async fn add_net(
        &self,
        request: proto::AddNetRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let vm_id = Self::parse_vm_id(request.vm_id)?;
        let effective_node_id = self.resolve_undispatchable_effective_node(&vm_id).await?;
        let core_managed = self
            .core_managed_network_route_requested(
                "add_net",
                &node_id,
                effective_node_id.as_deref(),
                &meta,
            )
            .await?;
        if !core_managed {
            let (operation_id, _, _) = self
                .create_operation_and_emit(
                    "AddNet",
                    node_id.clone(),
                    ResourceKind::Vm,
                    Some(vm_id.clone()),
                    &meta,
                    Some(format!("net_id={}", request.net_id)),
                )
                .await?;

            self.accept_operation_adopted(&operation_id, audit).await?;

            return Ok(Self::ok_ack(&operation_id, "add net accepted"));
        }

        // B1 (#1201): a core-managed node admits the legacy AddNet carrier
        // only for a durably stopped VM and routes it through the explicit
        // Core AttachNetwork operation (the agent's legacy AddNet stays
        // unimplemented in core-managed mode).
        self.ensure_vm_stopped_for_network_attachment(&vm_id)
            .await?;
        let (authority, vm_node_id) = self.resolve_network_attachment_authority(&vm_id).await?;
        if !matches!(authority, NetworkAttachmentAuthority::CoreManaged) {
            return Err(ControlPlaneServiceError::FailedPrecondition(format!(
                "vm {vm_id} network attachment on node {vm_node_id} requires a 'core-managed' \
                 authority for core-managed dispatch"
            )));
        }
        let net_id = request.net_id.trim().to_string();
        let mac_address = normalize_optional_string(Some(request.mac_address))
            .map(|mac| {
                cellhv_core_types::canonical_mac_address(&mac, "network.mac_address")
                    .map_err(core_validation_error)
            })
            .transpose()?;
        let attachment = NetworkAttachmentRef {
            attachment_id: format!("{}-{}", vm_id.as_str(), net_id),
            network_ref: net_id,
            mac_address,
            addressing: None,
            firewall_policy_json: None,
            l2: None,
        };
        attachment.validate().map_err(core_validation_error)?;
        let correlation = self.prepare_attach_network_plan(&vm_id, attachment).await?;
        self.accept_core_network_operation(
            "AttachNetwork",
            vm_node_id,
            &vm_id,
            &meta,
            &correlation,
            audit,
            "add net accepted",
        )
        .await
    }

    async fn attach_network(
        &self,
        request: proto::AttachNetworkRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let _request_node = Self::parse_node_id(request.node_id)?;
        let vm_id = Self::parse_vm_id(request.vm_id)?;
        if request.online {
            return self
                .attach_network_online(&meta, &vm_id, request.attachment, audit)
                .await;
        }
        let (authority, vm_node_id) = self.resolve_network_attachment_authority(&vm_id).await?;
        if !matches!(authority, NetworkAttachmentAuthority::CoreManaged) {
            return Err(ControlPlaneServiceError::Unsupported(
                "attach_network requires core-managed mode".into(),
            ));
        }
        self.require_node_admits_operation("AttachNetwork", &vm_node_id)
            .await?;
        if meta.desired_state_version != DESIRED_GENERATION_AUTO {
            Self::desired_generation_from_meta(&meta)?;
        }
        let proto_attachment = request.attachment.ok_or_else(|| {
            ControlPlaneServiceError::InvalidArgument("missing attachment".into())
        })?;
        let attachment = network_attachment_from_proto(proto_attachment)?;
        self.ensure_vm_stopped_for_network_attachment(&vm_id)
            .await?;
        let correlation = self.prepare_attach_network_plan(&vm_id, attachment).await?;
        self.accept_core_network_operation(
            "AttachNetwork",
            vm_node_id,
            &vm_id,
            &meta,
            &correlation,
            audit,
            "attach network accepted",
        )
        .await
    }

    async fn detach_network(
        &self,
        request: proto::DetachNetworkRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let _request_node = Self::parse_node_id(request.node_id)?;
        let vm_id = Self::parse_vm_id(request.vm_id)?;
        let (authority, vm_node_id) = self.resolve_network_attachment_authority(&vm_id).await?;
        if !matches!(authority, NetworkAttachmentAuthority::CoreManaged) {
            return Err(ControlPlaneServiceError::Unsupported(
                "detach_network requires core-managed mode".into(),
            ));
        }
        self.require_node_admits_operation("DetachNetwork", &vm_node_id)
            .await?;
        if meta.desired_state_version != DESIRED_GENERATION_AUTO {
            Self::desired_generation_from_meta(&meta)?;
        }
        let attachment_id = request.attachment_id.trim().to_string();
        cellhv_core_types::require_safe_network_attachment_id(
            &attachment_id,
            "network.attachment_id",
        )
        .map_err(core_validation_error)?;
        self.ensure_vm_stopped_for_network_attachment(&vm_id)
            .await?;
        let correlation = self
            .prepare_detach_network_plan(&vm_id, &attachment_id)
            .await?;
        self.accept_core_network_operation(
            "DetachNetwork",
            vm_node_id,
            &vm_id,
            &meta,
            &correlation,
            audit,
            "detach network accepted",
        )
        .await
    }

    async fn replace_network_attachment(
        &self,
        request: proto::ReplaceNetworkAttachmentRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let _request_node = Self::parse_node_id(request.node_id)?;
        let vm_id = Self::parse_vm_id(request.vm_id)?;
        let (authority, vm_node_id) = self.resolve_network_attachment_authority(&vm_id).await?;
        if !matches!(authority, NetworkAttachmentAuthority::CoreManaged) {
            return Err(ControlPlaneServiceError::Unsupported(
                "replace_network_attachment requires core-managed mode".into(),
            ));
        }
        self.require_node_admits_operation("ReplaceNetworkAttachment", &vm_node_id)
            .await?;
        if meta.desired_state_version != DESIRED_GENERATION_AUTO {
            Self::desired_generation_from_meta(&meta)?;
        }
        let proto_attachment = request.attachment.ok_or_else(|| {
            ControlPlaneServiceError::InvalidArgument("missing attachment".into())
        })?;
        let attachment = network_attachment_from_proto(proto_attachment)?;
        let attachment_id = request.attachment_id.trim().to_string();
        if attachment.attachment_id != attachment_id {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "replacement attachment_id '{}' must equal replaced attachment_id '{}'",
                attachment.attachment_id, attachment_id
            )));
        }
        self.ensure_vm_stopped_for_network_attachment(&vm_id)
            .await?;
        let correlation = self
            .prepare_replace_network_attachment_plan(&vm_id, &attachment_id, attachment)
            .await?;
        self.accept_core_network_operation(
            "ReplaceNetworkAttachment",
            vm_node_id,
            &vm_id,
            &meta,
            &correlation,
            audit,
            "replace network attachment accepted",
        )
        .await
    }

    async fn attach_iso_media(
        &self,
        request: proto::AttachIsoMediaRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let operation_type = "AttachIsoMedia";
        let mut meta = self.meta_from_request(request.meta)?;
        let expected_generation =
            Self::media_boot_expected_generation(&mut meta, request.expected_generation)?;
        let _request_node = Self::parse_node_id(request.node_id)?;
        let vm_id = Self::parse_vm_id(request.vm_id)?;
        let vm_node_id = self.resolve_media_boot_authority(&vm_id).await?;
        self.require_node_admits_operation(operation_type, &vm_node_id)
            .await?;
        self.ensure_media_boot_capability(
            &vm_node_id,
            ISO_MEDIA_ATTACH_CAPABILITY,
            "attach ISO media",
        )
        .await?;
        let proto_attachment = request.attachment.ok_or_else(|| {
            ControlPlaneServiceError::InvalidArgument("missing attachment".into())
        })?;
        let attachment = iso_media_attachment_from_proto(proto_attachment)?;
        let replay = self
            .media_boot_replay_exists(&meta, operation_type, &vm_id)
            .await?;
        if !replay {
            let state = self.ensure_vm_stopped_for_media_boot(&vm_id).await?;
            ensure_expected_generation_matches(&state, expected_generation, vm_id.as_str())?;
            ensure_media_registered_for_node(
                self.desired_state_repo.pool(),
                &attachment,
                vm_node_id.as_str(),
            )
            .await?;
            ensure_media_attachment_id_unique(
                self.desired_state_repo.pool(),
                vm_id.as_str(),
                &attachment.attachment_id,
            )
            .await?;
        }
        let existing = self
            .desired_state_repo
            .get_vm_media(&vm_id, &attachment.attachment_id)
            .await?;
        if !replay {
            if let Some(existing_row) = existing.as_ref() {
                if existing_row.source_path != attachment.source_path
                    || existing_row.desired_status != "Attached"
                {
                    return Err(ControlPlaneServiceError::InvalidArgument(format!(
                        "ISO media attachment '{}' is already attached to vm {} with a different \
                         configuration",
                        attachment.attachment_id, vm_id
                    )));
                }
            }
        }
        let expected = media_row_from_attachment(vm_id.as_str(), &attachment);
        let revert = MediaBootRevert {
            media: Some(MediaDesiredRevert {
                vm_id: vm_id.as_str().to_string(),
                attachment_id: attachment.attachment_id.clone(),
                prior: existing,
                expected: Some(expected),
            }),
            boot_order: None,
        };
        let correlation = MediaBootCorrelation {
            attachment_id: attachment.attachment_id.clone(),
            attachment: Some(attachment),
            ordered_attachment_ids: None,
            revert,
            expected_generation,
        };
        self.accept_core_media_boot_operation(
            operation_type,
            vm_node_id,
            &vm_id,
            &meta,
            &correlation,
            audit,
            "attach ISO media accepted",
        )
        .await
    }

    async fn detach_iso_media(
        &self,
        request: proto::DetachIsoMediaRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let operation_type = "DetachIsoMedia";
        let mut meta = self.meta_from_request(request.meta)?;
        let expected_generation =
            Self::media_boot_expected_generation(&mut meta, request.expected_generation)?;
        let _request_node = Self::parse_node_id(request.node_id)?;
        let vm_id = Self::parse_vm_id(request.vm_id)?;
        let vm_node_id = self.resolve_media_boot_authority(&vm_id).await?;
        self.require_node_admits_operation(operation_type, &vm_node_id)
            .await?;
        self.ensure_media_boot_capability(
            &vm_node_id,
            ISO_MEDIA_ATTACH_CAPABILITY,
            "detach ISO media",
        )
        .await?;
        let attachment_id = request.attachment_id.trim().to_string();
        cellhv_core_types::require_safe_network_attachment_id(
            &attachment_id,
            "media.attachment_id",
        )
        .map_err(core_validation_error)?;
        let replay = self
            .media_boot_replay_exists(&meta, operation_type, &vm_id)
            .await?;
        if !replay {
            let state = self.ensure_vm_stopped_for_media_boot(&vm_id).await?;
            ensure_expected_generation_matches(&state, expected_generation, vm_id.as_str())?;
            ensure_media_not_referenced_by_boot_order(
                self.desired_state_repo.pool(),
                vm_id.as_str(),
                &attachment_id,
            )
            .await?;
        }
        let existing = self
            .desired_state_repo
            .get_vm_media(&vm_id, &attachment_id)
            .await?;
        if !replay && existing.is_none() {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "ISO media attachment '{attachment_id}' is not attached to vm {vm_id}"
            )));
        }
        let revert = MediaBootRevert {
            media: Some(MediaDesiredRevert {
                vm_id: vm_id.as_str().to_string(),
                attachment_id: attachment_id.clone(),
                prior: existing,
                expected: None,
            }),
            boot_order: None,
        };
        let correlation = MediaBootCorrelation {
            attachment: None,
            attachment_id,
            ordered_attachment_ids: None,
            revert,
            expected_generation,
        };
        self.accept_core_media_boot_operation(
            operation_type,
            vm_node_id,
            &vm_id,
            &meta,
            &correlation,
            audit,
            "detach ISO media accepted",
        )
        .await
    }

    async fn update_boot_order(
        &self,
        request: proto::UpdateBootOrderRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let operation_type = "UpdateBootOrder";
        let mut meta = self.meta_from_request(request.meta)?;
        let expected_generation =
            Self::media_boot_expected_generation(&mut meta, request.expected_generation)?;
        let _request_node = Self::parse_node_id(request.node_id)?;
        let vm_id = Self::parse_vm_id(request.vm_id)?;
        let vm_node_id = self.resolve_media_boot_authority(&vm_id).await?;
        self.require_node_admits_operation(operation_type, &vm_node_id)
            .await?;
        self.ensure_media_boot_capability(
            &vm_node_id,
            BOOT_ORDER_ORDERING_CAPABILITY,
            "update boot order",
        )
        .await?;
        let ordered_attachment_ids = request.ordered_attachment_ids;
        validate_boot_order_ids(&ordered_attachment_ids)?;
        let replay = self
            .media_boot_replay_exists(&meta, operation_type, &vm_id)
            .await?;
        if !replay {
            let state = self.ensure_vm_stopped_for_media_boot(&vm_id).await?;
            ensure_expected_generation_matches(&state, expected_generation, vm_id.as_str())?;
            if !ordered_attachment_ids.is_empty() && state.is_direct_kernel() {
                return Err(ControlPlaneServiceError::Unsupported(format!(
                    "non-empty boot order is unsupported for direct-kernel boot on vm {vm_id}; \
                     boot order requires firmware boot"
                )));
            }
            ensure_boot_order_references_exist(
                self.desired_state_repo.pool(),
                vm_id.as_str(),
                &ordered_attachment_ids,
            )
            .await?;
        }
        let prior = self.desired_state_repo.get_vm_boot_order(&vm_id).await?;
        let revert = MediaBootRevert {
            media: None,
            boot_order: Some(BootOrderDesiredRevert {
                vm_id: vm_id.as_str().to_string(),
                prior,
                expected: Some(ordered_attachment_ids.clone()),
            }),
        };
        let correlation = MediaBootCorrelation {
            attachment: None,
            attachment_id: String::new(),
            ordered_attachment_ids: Some(ordered_attachment_ids),
            revert,
            expected_generation,
        };
        self.accept_core_media_boot_operation(
            operation_type,
            vm_node_id,
            &vm_id,
            &meta,
            &correlation,
            audit,
            "update boot order accepted",
        )
        .await
    }

    async fn resize_disk(
        &self,
        request: proto::ResizeDiskRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let vm_id = Self::parse_vm_id(request.vm_id)?;
        let effective_node_id = self.resolve_undispatchable_effective_node(&vm_id).await?;
        self.reject_core_managed_undispatchable(
            "resize_disk",
            &node_id,
            effective_node_id.as_deref(),
            &meta,
        )
        .await?;

        let (operation_id, _, _) = self
            .create_operation_and_emit(
                "ResizeDisk",
                node_id.clone(),
                ResourceKind::Vm,
                Some(vm_id.clone()),
                &meta,
                Some(format!(
                    "disk_id={}:size={}",
                    request.disk_id, request.new_size_bytes
                )),
            )
            .await?;

        self.accept_operation_adopted(&operation_id, audit).await?;

        Ok(Self::ok_ack(&operation_id, "resize disk accepted"))
    }

    async fn snapshot_vm(
        &self,
        request: proto::SnapshotVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let vm_id = Self::parse_vm_id(request.vm_id)?;
        validate_restore_snapshot_path(&request.destination)?;

        let (operation_id, _, operation_created) = self
            .create_operation_and_emit_with_correlation(
                "SnapshotVm",
                node_id.clone(),
                ResourceKind::Vm,
                Some(vm_id.clone()),
                &meta,
                Some(format!("destination={}", request.destination)),
                (!request.destination.is_empty()).then(|| request.destination.clone()),
            )
            .await?;
        if !request.destination.is_empty() {
            self.backfill_dispatch_payload(&operation_id, operation_created, &request.destination)
                .await?;
        }

        self.accept_operation_adopted(&operation_id, audit).await?;

        Ok(Self::ok_ack(&operation_id, "snapshot vm accepted"))
    }

    async fn restore_snapshot(
        &self,
        request: proto::RestoreSnapshotRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta.clone())?;
        let request_node_id = Self::parse_node_id(request.node_id.clone())?;
        let vm_id = Self::parse_vm_id(request.vm_id.clone())?;
        let source = request.source.clone();
        let restore_options = restore_options_from_proto(&request)?;
        let correlation_payload =
            chv_common::restore_options::encode_restore_correlation(&source, restore_options);
        let idempotency_discriminator =
            chv_common::restore_options::restore_correlation_discriminator(
                &source,
                restore_options,
            );

        // Row 4: resolve the durable VM authority explicitly. The historical
        // legacy path (request-node admission, dispatch via durable VM
        // placement) is authorized only by exact `legacy`; a Core journal only
        // by exact `core-managed`. Missing/NULL/`core-native`/unknown modes
        // fail closed.
        let (authority, vm_node_id) = self.resolve_restore_snapshot_authority(&vm_id).await?;
        let core_managed = matches!(authority, RestoreSnapshotAuthority::CoreManaged);
        let mut replay_idempotency_key = None;
        let mut replay_generation = None;
        let (journal_node_id, expected_generation) = match authority {
            RestoreSnapshotAuthority::Legacy => {
                // Historical request-node acceptance is preserved for
                // genuinely new work (the NULL dispatch node falls back to VM
                // placement at dispatch), but a Core-accepted row must never
                // downgrade here.
                self.refuse_core_restore_snapshot_replay_on_legacy(
                    &meta,
                    &vm_node_id,
                    &vm_id,
                    &source,
                    request.expected_generation,
                )
                .await?;
                (request_node_id, None)
            }
            RestoreSnapshotAuthority::CoreManaged => {
                // Replay recognition precedes structural validation, power
                // gate, and generation probes: after a succeeded restore the
                // VM may have changed power state or generation again.
                let replay = self
                    .lookup_core_restore_snapshot_replay(
                        &meta,
                        &vm_node_id,
                        &vm_id,
                        &source,
                        restore_options,
                        request.expected_generation,
                    )
                    .await?;
                if let Some(replay) = replay {
                    match replay.status {
                        OperationStatus::Succeeded => {
                            tracing::debug!(
                                operation_id = %replay.operation_id,
                                vm_id = %vm_id,
                                source = %source,
                                "idempotently replaying a succeeded Core snapshot restore without probes or writes"
                            );
                            return Ok(Self::ok_ack(
                                &replay.operation_id,
                                "restore snapshot accepted",
                            ));
                        }
                        OperationStatus::Failed
                            if replay.error_code.as_deref() == Some("NODE_REMOVED") =>
                        {
                            return Err(Self::node_removed_during_admission());
                        }
                        OperationStatus::Pending
                        | OperationStatus::Accepted
                        | OperationStatus::Running
                        | OperationStatus::RetryPending
                        | OperationStatus::AwaitingOperatorInput
                        | OperationStatus::Failed => {
                            tracing::debug!(
                                operation_id = %replay.operation_id,
                                vm_id = %vm_id,
                                source = %source,
                                status = replay.status.as_str(),
                                "reusing the journaled Core snapshot-restore operation"
                            );
                            replay_idempotency_key = Some(replay.idempotency_key.clone());
                            replay_generation = Some(replay.desired_generation);
                            (replay.dispatch_node_id, Some(replay.expected_generation))
                        }
                        status => {
                            return Err(ControlPlaneServiceError::Conflict(format!(
                                "operation {} is already terminal with status {}; a new snapshot \
                                 restore requires a new operation id and observation",
                                replay.operation_id,
                                status.as_str()
                            )));
                        }
                    }
                } else {
                    let plan = self
                        .prepare_core_restore_snapshot(&vm_id, &request, &vm_node_id)
                        .await?;
                    debug_assert_eq!(plan.node_id, vm_node_id);
                    debug_assert_eq!(plan.expected_generation.get(), request.expected_generation);
                    (plan.node_id, Some(plan.expected_generation))
                }
            }
        };

        let pre_create_replay = replay_idempotency_key.is_some();
        let (operation_id, _desired_generation, operation_created) = self
            .create_operation_and_emit_with_correlation_and_dispatch(
                "RestoreSnapshot",
                journal_node_id,
                ResourceKind::Vm,
                Some(vm_id.clone()),
                &meta,
                Some(idempotency_discriminator),
                (!source.is_empty()).then(|| correlation_payload.clone()),
                None,
                None,
                expected_generation,
                replay_idempotency_key,
                replay_generation,
                None,
            )
            .await?;

        if core_managed && !operation_created && !pre_create_replay {
            let record = self
                .operation_repo
                .find_restore_snapshot_replay_by_operation_id(&operation_id)
                .await?
                .ok_or_else(|| {
                    ControlPlaneServiceError::Internal(format!(
                        "store reported replay of Core restore snapshot operation {operation_id} \
                         but the journal row is missing"
                    ))
                })?;
            let replay = self.validate_core_restore_snapshot_replay(
                record,
                &meta,
                &vm_id,
                &source,
                restore_options,
                request.expected_generation,
            )?;
            match replay.status {
                OperationStatus::Succeeded => {
                    tracing::debug!(
                        operation_id = %replay.operation_id,
                        vm_id = %vm_id,
                        source = %source,
                        "idempotently replaying a concurrently journaled succeeded Core snapshot restore"
                    );
                    return Ok(Self::ok_ack(
                        &replay.operation_id,
                        "restore snapshot accepted",
                    ));
                }
                OperationStatus::Failed if replay.error_code.as_deref() == Some("NODE_REMOVED") => {
                    return Err(Self::node_removed_during_admission());
                }
                OperationStatus::Pending
                | OperationStatus::Accepted
                | OperationStatus::Running
                | OperationStatus::RetryPending
                | OperationStatus::AwaitingOperatorInput
                | OperationStatus::Failed => {
                    tracing::debug!(
                        operation_id = %replay.operation_id,
                        vm_id = %vm_id,
                        source = %source,
                        status = replay.status.as_str(),
                        "reusing the concurrently journaled Core snapshot-restore operation"
                    );
                }
                status => {
                    return Err(ControlPlaneServiceError::Conflict(format!(
                        "operation {} is already terminal with status {}; a new snapshot restore \
                         requires a new operation id and observation",
                        replay.operation_id,
                        status.as_str()
                    )));
                }
            }
        }

        if !source.is_empty() {
            self.backfill_dispatch_payload(&operation_id, operation_created, &correlation_payload)
                .await?;
        }

        self.accept_operation_adopted(&operation_id, audit).await?;

        Ok(Self::ok_ack(&operation_id, "restore snapshot accepted"))
    }

    async fn coredump_vm(
        &self,
        request: proto::CoredumpVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let vm_id = Self::parse_vm_id(request.vm_id)?;

        // #935: the destination is the dispatch payload, not only the dedupe
        // key. The orchestrator reads it verbatim from
        // `operations.correlation_id`; writing only the
        // `destination=<path>` discriminator left the column NULL and
        // dispatched an empty destination. The idempotency key keeps the
        // prefixed discriminator; the dispatch payload is the bare path.
        //
        // The agent builds `file://{destination}`, so an empty or relative
        // path is invalid on the wire. Reject it here instead of journaling an
        // operation that can only fail, and never leave the column open to the
        // caller-id fallback (`meta.operation_id` is not a destination).
        if request.destination.is_empty() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "coredump destination must not be empty".into(),
            ));
        }
        if !crate::dispatch_payload::is_absolute_coredump_destination(&request.destination) {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "coredump destination must be an absolute path, got {:?}",
                request.destination
            )));
        }
        // A caller-supplied operation id becomes `request:<id>` and, before
        // this payload override, its id was also the correlation value. If the
        // destination is byte-identical to that id, dispatch cannot tell the
        // legacy caller-id row from a real destination, so refuse to guess.
        let caller_operation_id = meta.operation_id.trim();
        if !caller_operation_id.is_empty() && request.destination.as_str() == caller_operation_id {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "coredump destination must differ from meta.operation_id {:?}: the two values are \
                 ambiguous with a legacy caller-id row",
                caller_operation_id
            )));
        }
        let destination_discriminator =
            crate::dispatch_payload::coredump_destination_discriminator(&request.destination);
        let (operation_id, _, operation_created) = self
            .create_operation_and_emit_with_correlation(
                "CoredumpVm",
                node_id.clone(),
                ResourceKind::Vm,
                Some(vm_id.clone()),
                &meta,
                Some(destination_discriminator),
                Some(request.destination.clone()),
            )
            .await?;
        self.backfill_dispatch_payload(&operation_id, operation_created, &request.destination)
            .await?;

        self.accept_operation_adopted(&operation_id, audit).await?;

        Ok(Self::ok_ack(&operation_id, "coredump vm accepted"))
    }

    async fn start_network(
        &self,
        request: proto::StartNetworkRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let network_id = Self::parse_network_id(request.network_id)?;

        let (operation_id, desired_generation, _operation_created) = self
            .create_operation_and_emit(
                "StartNetwork",
                node_id.clone(),
                ResourceKind::Network,
                Some(network_id.clone()),
                &meta,
                None,
            )
            .await?;

        self.persist_intent_and_accept_adopted(&operation_id, audit, || async {
            self.desired_state_repo
                .set_network_status(
                    &NetworkStatusPatchInput {
                        network_id: network_id.clone(),
                        desired_generation,
                        desired_status: Some("Active".into()),
                        requested_by: Self::normalize_requested_by(&meta),
                        updated_by: None,
                        requested_unix_ms: Self::now_ms(),
                    },
                    audit.map(AdoptedAudit::insert),
                )
                .await
        })
        .await?;

        Ok(Self::ok_ack(&operation_id, "start network accepted"))
    }

    async fn stop_network(
        &self,
        request: proto::StopNetworkRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let network_id = Self::parse_network_id(request.network_id)?;

        let operation_type = if request.force {
            "ForceStopNetwork"
        } else {
            "StopNetwork"
        };
        let (operation_id, desired_generation, _operation_created) = self
            .create_operation_and_emit(
                operation_type,
                node_id.clone(),
                ResourceKind::Network,
                Some(network_id.clone()),
                &meta,
                Some(format!("force={}", request.force)),
            )
            .await?;

        self.persist_intent_and_accept_adopted(&operation_id, audit, || async {
            self.desired_state_repo
                .set_network_status(
                    &NetworkStatusPatchInput {
                        network_id: network_id.clone(),
                        desired_generation,
                        desired_status: Some("Inactive".into()),
                        requested_by: Self::normalize_requested_by(&meta),
                        updated_by: None,
                        requested_unix_ms: Self::now_ms(),
                    },
                    audit.map(AdoptedAudit::insert),
                )
                .await
        })
        .await?;

        Ok(Self::ok_ack(&operation_id, "stop network accepted"))
    }

    async fn restart_network(
        &self,
        request: proto::RestartNetworkRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let network_id = Self::parse_network_id(request.network_id)?;

        let (operation_id, desired_generation, _operation_created) = self
            .create_operation_and_emit(
                "RestartNetwork",
                node_id.clone(),
                ResourceKind::Network,
                Some(network_id.clone()),
                &meta,
                None,
            )
            .await?;

        self.persist_intent_and_accept_adopted(&operation_id, audit, || async {
            self.desired_state_repo
                .set_network_status(
                    &NetworkStatusPatchInput {
                        network_id: network_id.clone(),
                        desired_generation,
                        desired_status: Some("Restarting".into()),
                        requested_by: Self::normalize_requested_by(&meta),
                        updated_by: None,
                        requested_unix_ms: Self::now_ms(),
                    },
                    audit.map(AdoptedAudit::insert),
                )
                .await
        })
        .await?;

        Ok(Self::ok_ack(&operation_id, "restart network accepted"))
    }

    async fn migrate_vm(
        &self,
        request: proto::MigrateVmRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        // Issue #656: this RPC is reachable directly, not only through the
        // BFF/CLI gate. Live/concurrent-write migration stays fail-closed
        // until #394 is proven; reject absent or false `pause_first` before
        // touching state, creating an operation, or dispatching anything.
        // Do NOT coerce false to true: that would claim a stop-the-world
        // pause the caller did not request.
        //
        // E09 (ADR-033 §3): `shared_storage_memory` is admitted without
        // pause-first (no disk copy exists to pause for) but MUST refuse
        // `pause_first=true` with the contract code. An absent/UNSPECIFIED
        // mode keeps the legacy local-precopy gate byte-identically.
        let mode_value = request.config.as_ref().map(|c| c.mode).unwrap_or(0);
        if !crate::migration::MigrationMode::is_valid_proto(mode_value) {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "unknown migration mode {mode_value}: expected \
                 MIGRATION_MODE_LOCAL_PRECOPY or MIGRATION_MODE_SHARED_STORAGE_MEMORY"
            )));
        }
        // Issue #1247: validate explicit CHV v53 migration send tuning (or
        // default it for legacy/old-peer requests) at admission, before any
        // operation is journaled or replayed. Explicit zero/out-of-range
        // values and unknown strategies fail closed.
        let migration_options = match request.config.as_ref() {
            Some(config) => crate::migration::MigrationConfig::tuning_from_proto(config),
            None => Ok(chv_common::migration_tuning::MigrationSendOptions::default()),
        }
        .map_err(|error| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid migration tuning: {error}"))
        })?;
        migration_options.validate().map_err(|error| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid migration tuning: {error}"))
        })?;
        let pause_first = request.config.as_ref().is_some_and(|c| c.pause_first);
        let shared_storage = mode_value == proto::MigrationMode::SharedStorageMemory as i32;
        if shared_storage {
            if pause_first {
                return Err(ControlPlaneServiceError::ClusterApi {
                    // `chv-live-migration-v1` §5.1 lists this code among the
                    // preflight refusals, and the contract maps those to
                    // FAILED_PRECONDITION/409. Keep the code and the status
                    // together here so the two surfaces cannot drift.
                    status: 409,
                    code: chv_errors::ErrorCode::MIGRATION_PAUSE_FIRST_UNSUPPORTED.to_string(),
                    message: "pause_first=true is not supported with \
                              mode=shared_storage_memory; shared-storage migration transfers \
                              memory only, so pause-first has no disk copy to protect. Send \
                              pause_first=true only with mode=local_precopy"
                        .into(),
                });
            }
        } else if !pause_first {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "live/concurrent-write migration is not supported until #394 is proven; \
                 set pause_first=true (stop-the-world)"
                    .into(),
            ));
        }

        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let vm_id = Self::parse_vm_id(request.vm_id)?;
        // Source and destination references bypass parse_node_id but reach
        // the same agent-socket substitution during migration execution:
        // gate them here so a traversal-shaped id fails as a clear
        // InvalidArgument at the RPC instead of mid-migration.
        for node_ref in [&request.source_node_id, &request.destination_node_id] {
            if !chv_common::is_safe_path_component(node_ref) {
                return Err(ControlPlaneServiceError::InvalidArgument(format!(
                    "invalid node reference {node_ref:?}: must be a single path component"
                )));
            }
            // The discriminator is `source=…:dest=…[:pause_first=true]` and
            // the migration state machine splits it on `:`. Node ids are
            // otherwise permitted to contain `:` (tag-style names), so a
            // reference containing one would be truncated into a different
            // node pair at dispatch. Fail closed at the RPC instead.
            if node_ref.contains(':') {
                return Err(ControlPlaneServiceError::InvalidArgument(format!(
                    "invalid node reference {node_ref:?}: ':' is the migration correlation delimiter"
                )));
            }
        }

        // The operation's start event and idempotency key are scoped to
        // `node_id`, while the state machine migrates from
        // `source_node_id`. Keep the two aligned so a direct caller cannot
        // label (and idempotency-key) the operation against a node other
        // than the one the migration actually reads. The BFF already
        // passes the source node as both fields.
        if node_id.as_str() != request.source_node_id {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "node_id {:?} must equal source_node_id {:?} for migration",
                node_id.as_str(),
                request.source_node_id
            )));
        }

        // The BFF rejects a self-migration and resolves the VM's current
        // placement before dispatching. The direct RPC must enforce the same
        // invariants, otherwise a node-authenticated caller can journal an
        // operation that is accepted here but can never be dispatched (or
        // that asks the wrong source node to migrate a VM it does not own).
        if request.destination_node_id == request.source_node_id {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "destination_node_id must differ from source_node_id".into(),
            ));
        }
        // #792: a succeeded-delete tombstone is not migratable.
        let vm_node_id: Option<String> =
            sqlx::query_scalar("SELECT node_id FROM live_vms WHERE vm_id = ?")
                .bind(vm_id.as_str())
                .fetch_optional(self.operation_repo.pool())
                .await
                .map_err(|e| {
                    ControlPlaneServiceError::Internal(format!(
                        "failed to look up placement for vm {}: {}",
                        vm_id, e
                    ))
                })?
                .flatten();
        match vm_node_id {
            Some(node) if node == request.source_node_id => {}
            Some(node) => {
                return Err(ControlPlaneServiceError::InvalidArgument(format!(
                    "vm {} is placed on node {}, not source_node_id {}",
                    vm_id, node, request.source_node_id
                )));
            }
            None => {
                return Err(ControlPlaneServiceError::NotFound(format!(
                    "vm {} not found or has no placement",
                    vm_id
                )));
            }
        }

        // P7-5: the CP caller describes the migration; immutable Core fences
        // and the canonical destination definition are derived by the control
        // plane during synchronous read-only preflight. Reject caller-supplied
        // Core-only payload/fields before any state is touched.
        if !request.destination_vm_definition_json.is_empty() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "destination_vm_definition_json is control-plane computed and must be empty on \
                 a control-plane MigrateVm request"
                    .into(),
            ));
        }
        if !request.migration_id.is_empty()
            || request.expected_placement_generation != 0
            || request.handoff_epoch != 0
            || request.expected_vm_version != 0
            || request.role != proto::MigrationRole::Unspecified as i32
        {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "Core migration identity/fence fields are control-plane computed and must be \
                 untouched on a control-plane MigrateVm request"
                    .into(),
            ));
        }

        let request_receiver_url = request
            .config
            .as_ref()
            .map(|config| config.receiver_url.as_str())
            .unwrap_or("");
        let request_unix_url =
            chv_common::migration_tls::is_unix_migration_url(request_receiver_url);
        let request_tcp_url = chv_common::migration_tls::is_tcp_migration_url(request_receiver_url);
        if !request_receiver_url.is_empty() && !request_unix_url && !request_tcp_url {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "unsupported migration receiver_url scheme: {request_receiver_url:?}"
            )));
        }
        if shared_storage && request_unix_url {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "a unix: receiver_url is supported only with mode=local_precopy".into(),
            ));
        }
        let unix_local = !shared_storage && request_unix_url;
        if unix_local {
            crate::migration::validate_unix_migration_url(request_receiver_url).map_err(
                |reason| {
                    ControlPlaneServiceError::InvalidArgument(format!(
                        "invalid migration receiver_url: {reason}"
                    ))
                },
            )?;
        }

        let mode_suffix = crate::migration::MigrationMode::from_proto(mode_value)
            .map(|mode| format!(":mode={}", mode.as_str()))
            .unwrap_or_default();
        // Persist non-default tuning in the durable correlation_id carrier so
        // retries/replay freeze the admitted values. Default tuning produces
        // an empty suffix and preserves pre-#1247 correlation strings exactly.
        let tuning_suffix = crate::migration::correlation_tuning_suffix(&migration_options);
        // ADR-056: only a legacy local_precopy caller-supplied `unix:` endpoint
        // rides the durable carrier (percent-encoded, no TLS material/path).
        // TCP destination endpoints stay derived at dispatch from preflight.
        let receiver_url_suffix = if unix_local {
            crate::migration::correlation_receiver_url_suffix(request_receiver_url).map_err(
                |reason| {
                    ControlPlaneServiceError::InvalidArgument(format!(
                        "invalid migration receiver_url: {reason}"
                    ))
                },
            )?
        } else {
            String::new()
        };
        let correlation_id = format!(
            "source={}:dest={}{}{}{}{}",
            request.source_node_id,
            request.destination_node_id,
            if pause_first { ":pause_first=true" } else { "" },
            mode_suffix,
            tuning_suffix,
            receiver_url_suffix,
        );
        // Resolve the request's durable idempotency key before any live
        // preflight: caller-supplied tokens use the fixed `request:<token>`
        // key, while a numeric generation without a token uses the same
        // generation+correlation derived key the store admission writes. A
        // replay must reuse the persisted Core row/fences instead of
        // re-observing live versions.
        let replay_lookup_key: Option<String> = if !meta.operation_id.trim().is_empty() {
            Some(format!("request:{}", meta.operation_id.trim()))
        } else if meta.desired_state_version != DESIRED_GENERATION_AUTO {
            match Self::desired_generation_from_meta(&meta) {
                Ok(generation) => Some(format!(
                    "MigrateVm:{}:{}:{}:{}",
                    node_id.as_str(),
                    vm_id.as_str(),
                    generation,
                    correlation_id
                )),
                Err(_) => None,
            }
        } else {
            None
        };
        let existing_operation_id: Option<String> = if let Some(key) = replay_lookup_key.as_deref()
        {
            sqlx::query_scalar::<_, String>(
                r#"SELECT operation_id
                     FROM operations
                    WHERE idempotency_key = ?
                      AND operation_type = 'MigrateVm'
                      AND resource_kind = 'vm'
                      AND resource_id = ?"#,
            )
            .bind(key)
            .bind(vm_id.as_str())
            .fetch_optional(self.operation_repo.pool())
            .await
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "failed to look up the replayed migration operation: {e}"
                ))
            })?
        } else {
            None
        };
        let migration_repo =
            chv_controlplane_store::MigrationRepository::new(self.operation_repo.pool().clone());
        let persisted_migration = if let Some(operation_id) = existing_operation_id.as_deref() {
            migration_repo
                .get(&format!("mig-{operation_id}"))
                .await
                .map_err(|e| {
                    ControlPlaneServiceError::Internal(format!(
                        "failed to look up the persisted migration row: {e}"
                    ))
                })?
        } else {
            None
        };
        let migration_lane = match persisted_migration.as_ref() {
            Some(row) => crate::migration_core::MigrationLane::from_persisted(&row.migration_lane)
                .map_err(Self::map_core_migration_preflight_error)?,
            None => crate::migration_core::select_migration_lane(
                self.operation_repo.pool(),
                &request.source_node_id,
                &request.destination_node_id,
            )
            .await
            .map_err(Self::map_core_migration_preflight_error)?,
        };

        if migration_lane == crate::migration_core::MigrationLane::Core {
            if !shared_storage {
                return Err(Self::map_core_migration_preflight_error(
                    ChvError::Precondition {
                        code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                        reason: "core-managed nodes support shared-storage memory migration \
                                 only; durable local_precopy/pause-first fallback is refused"
                            .to_string(),
                    },
                ));
            }
            if let Some(row) = persisted_migration.as_ref() {
                self.accept_persisted_core_migration_replay(
                    &meta,
                    PersistedCoreMigrationReplayRequest {
                        node_id: node_id.clone(),
                        vm_id: &vm_id,
                        source_node_id: &request.source_node_id,
                        destination_node_id: &request.destination_node_id,
                        correlation_id,
                        row,
                    },
                    audit,
                )
                .await?;
                return Ok(Self::ok_ack(
                    &OperationId::new(row.operation_id.clone()).map_err(|e| {
                        ControlPlaneServiceError::Internal(format!(
                            "invalid persisted operation id: {e}"
                        ))
                    })?,
                    "migrate vm accepted",
                ));
            }
            if let Some(operation_id) = existing_operation_id.as_deref() {
                return Err(Self::map_core_migration_preflight_error(
                    ChvError::Precondition {
                        code: "MIGRATION_CORE_ROW_MISSING".to_string(),
                        reason: format!(
                            "replayed migration operation {operation_id} has no durable Core \
                             migration row; refusing to re-run live preflight or fabricate state"
                        ),
                    },
                ));
            }

            let operation_id = match existing_operation_id.as_deref() {
                Some(existing) => OperationId::new(existing).map_err(|e| {
                    ControlPlaneServiceError::Internal(format!(
                        "invalid replayed operation id: {e}"
                    ))
                })?,
                None => OperationId::new(format!("MigrateVm-{}", chv_common::gen_resource_id()))
                    .map_err(|e| {
                        ControlPlaneServiceError::Internal(format!("invalid operation_id: {e}"))
                    })?,
            };
            self.admit_rehome_core_migration(
                &meta,
                node_id,
                &vm_id,
                &request.source_node_id,
                &request.destination_node_id,
                operation_id.clone(),
                correlation_id,
                audit,
            )
            .await?;
            return Ok(Self::ok_ack(&operation_id, "migrate vm accepted"));
        }

        // `chv-live-migration-v1` §6.1: an idempotent replay must return the
        // operation it already accepted, even if the freshness-sensitive
        // admission checks would now refuse. Heartbeats, inventory and
        // observed state can expire while a caller retries a lost response;
        // running the preflight first would turn a successful accept into an
        // unreplayable 409. Only a genuinely new request runs the preflight.
        // `meta.operation_id` is the caller's idempotency token; the journal
        // stores it as `request:<token>` and assigns its own operation id.
        let replay_of_accepted_request = if meta.operation_id.trim().is_empty() {
            false
        } else {
            sqlx::query_scalar::<_, i64>(
                r#"SELECT 1
                     FROM operations
                    WHERE idempotency_key = ?
                      AND operation_type = 'MigrateVm'
                      AND resource_kind = 'vm'
                      AND resource_id = ?"#,
            )
            .bind(format!("request:{}", meta.operation_id.trim()))
            .bind(vm_id.as_str())
            .fetch_optional(self.operation_repo.pool())
            .await
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "failed to look up the replayed migration operation: {e}"
                ))
            })?
            .is_some()
        };

        // E09 (ADR-033 §4 check 14, contract §3.3/§5.2): every deterministic
        // shared-storage admission check runs here, read-only, before the
        // operation is journaled. A refusal is then `FAILED_PRECONDITION`/409
        // on the request instead of a failed operation the caller has to poll
        // — and the dispatcher must not retry it. The state machine re-runs
        // the same checks at dispatch as the fenced TOCTOU recheck.
        //
        // An idempotent replay of an already-accepted request skips these
        // checks (see `replay_of_accepted_request` above): freshness can
        // expire while the caller retries, and §6.1 requires the replay to
        // return the accepted operation.
        if !replay_of_accepted_request {
            // #1204 B4.1: fresh cross-host migration of a reservation-bearing
            // or pending-resize VM refuses before preflight/journaling; an
            // exact accepted replay above keeps its replay semantics.
            crate::compute_reservation::refuse_cp_vm_migration_compute_progress(
                self.operation_repo.pool(),
                vm_id.as_str(),
            )
            .await
            .map_err(Self::map_core_migration_preflight_error)?;
            let total_timeout_seconds = request
                .config
                .as_ref()
                .map(|config| config.total_timeout_seconds)
                .unwrap_or(0);
            let deadline_unix_ms = self
                .migration_tls_policy
                .transfer_deadline_unix_ms(Self::now_ms(), total_timeout_seconds);
            let preflight = if shared_storage {
                crate::migration_shared::preflight_shared_request(
                    self.operation_repo.pool(),
                    self.migration_network_cidr,
                    &self.migration_tls_policy,
                    vm_id.as_str(),
                    &request.source_node_id,
                    &request.destination_node_id,
                    deadline_unix_ms,
                )
                .await
            } else if unix_local {
                crate::hugepage::refuse_local_precopy_hugepages(
                    self.operation_repo.pool(),
                    vm_id.as_str(),
                )
                .await
            } else {
                crate::migration_shared::preflight_local_precopy_request(
                    self.operation_repo.pool(),
                    self.migration_network_cidr,
                    &self.migration_tls_policy,
                    vm_id.as_str(),
                    &request.source_node_id,
                    &request.destination_node_id,
                    deadline_unix_ms,
                )
                .await
            };
            preflight.map_err(|e| match e {
                chv_errors::ChvError::Precondition { code, reason } => {
                    ControlPlaneServiceError::ClusterApi {
                        status: 409,
                        code,
                        message: reason,
                    }
                }
                other => ControlPlaneServiceError::Internal(format!(
                    "failed to preflight migration: {other}"
                )),
            })?;
        }

        // Issue #394 Option C: the operator's stop-the-world opt-in must
        // ride the migration metadata built below (source/dest plus the
        // optional `pause_first=true` key); the orchestrator rebuilds the
        // config from it via `from_correlation_id`. Dropping the key here
        // would silently downgrade the request to quiescent-assumed.
        // Write the discriminator in the same INSERT as the operation. The
        // migration state machine reads source/dest/config from
        // `operations.correlation_id`; a post-hoc UPDATE could fail after
        // the row existed as `Pending`, a state neither the claim loop nor
        // the reaper revisits. The idempotency discriminator is the same
        // string, so an idempotent replay cannot rewrite it.
        let (operation_id, _, created) = self
            .create_operation_and_emit_with_correlation(
                "MigrateVm",
                node_id.clone(),
                ResourceKind::Vm,
                Some(vm_id.clone()),
                &meta,
                Some(correlation_id.clone()),
                Some(correlation_id.clone()),
            )
            .await?;

        if !created {
            // `create_or_get` matched a caller-supplied operation id. A
            // replay may only re-accept the same migration; a different
            // source/dest/config or a terminal/running operation must not be
            // silently resurrected or redirected.
            let (status, persisted_correlation_id, operation_type, resource_id): (
                String,
                Option<String>,
                String,
                Option<String>,
            ) = sqlx::query_as(
                "SELECT status, correlation_id, operation_type, resource_id \
                 FROM operations WHERE operation_id = ?",
            )
            .bind(operation_id.as_str())
            .fetch_one(self.operation_repo.pool())
            .await
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "failed to read replayed MigrateVm operation {}: {}",
                    operation_id, e
                ))
            })?;
            // A caller-supplied operation id is looked up by an
            // operation-type-agnostic idempotency key. Without these checks a
            // `MigrateVm` replay could name an operation journaled by a
            // different RPC and receive an OK without a migration existing.
            if operation_type != "MigrateVm" || resource_id.as_deref() != Some(vm_id.as_str()) {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "operation {} already exists for {}{}, not this MigrateVm",
                    operation_id,
                    operation_type,
                    resource_id
                        .as_deref()
                        .map(|id| format!(" {id}"))
                        .unwrap_or_default()
                )));
            }
            if persisted_correlation_id.as_deref() != Some(correlation_id.as_str()) {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "operation {} already exists with a different migration configuration",
                    operation_id
                )));
            }
            if status != "Pending" && status != "Accepted" {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "operation {} already exists in terminal/running state {}",
                    operation_id, status
                )));
            }

            // #706: a replay whose operation is still `Pending` performs a
            // real Pending -> Accepted transition. Route it through the same
            // atomic accept-if-pending + outbox transaction as a fresh
            // accept, so a crash after the transition cannot leave an
            // accepted operation without audit evidence. An already-Accepted
            // replay is a pure no-op (accepted=true, enqueued=false):
            // `accept_if_pending_adopted` pre-reads the status inside its
            // transaction and the middleware records that request directly
            // without claiming a second outbox row. A row that changed to a
            // terminal/running state after our validation reports false.
            let accepted = self.accept_operation_adopted(&operation_id, audit).await?;
            if !accepted {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "operation {} changed state while being replayed",
                    operation_id
                )));
            }
        } else {
            // #706: a fresh migration accepts its operation and enqueues the
            // evidence row in one transaction.
            self.accept_operation_adopted(&operation_id, audit).await?;
        }

        Ok(Self::ok_ack(&operation_id, "migrate vm accepted"))
    }

    async fn update_overlay(
        &self,
        request: proto::UpdateOverlayRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;

        let (operation_id, _, _) = self
            .create_operation_and_emit(
                "UpdateOverlay",
                node_id.clone(),
                ResourceKind::Network,
                Some(ResourceId::new(request.network_id.clone()).map_err(|e| {
                    ControlPlaneServiceError::InvalidArgument(format!("invalid network_id: {}", e))
                })?),
                &meta,
                Some(format!("vni={}", request.vni)),
            )
            .await?;

        self.accept_operation_adopted(&operation_id, audit).await?;

        Ok(Self::ok_ack(&operation_id, "update overlay accepted"))
    }

    async fn send_gratuitous_arp(
        &self,
        request: proto::SendGratuitousArpRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = Self::parse_node_id(request.node_id)?;
        let network_id = ResourceId::new(request.network_id.clone()).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid network_id: {}", e))
        })?;
        let effective_node_id = self
            .resolve_undispatchable_effective_node(&network_id)
            .await?;
        self.reject_core_managed_undispatchable(
            "send_gratuitous_arp",
            &node_id,
            effective_node_id.as_deref(),
            &meta,
        )
        .await?;

        let (operation_id, _, _) = self
            .create_operation_and_emit(
                "SendGratuitousArp",
                node_id.clone(),
                ResourceKind::Network,
                Some(network_id),
                &meta,
                Some(format!("vm_ip={}", request.vm_ip)),
            )
            .await?;

        self.accept_operation_adopted(&operation_id, audit).await?;

        Ok(Self::ok_ack(&operation_id, "send gratuitous arp accepted"))
    }

    /// Operator relay: forwards the terminal resolution of a
    /// restart-interrupted (`InspectRequired`) operation to the owning
    /// agent's core journal. The control plane stays a desired-state
    /// authority — it does not journal on the node's behalf; the agent
    /// validates the payload and terminal-persists (see the agent's
    /// `resolve_inspect_required_operation`). The target node is
    /// `meta.target_node_id` (the request has no separate node_id field:
    /// the operation already belongs to exactly one node).
    async fn resolve_inspect_required_operation(
        &self,
        request: proto::ResolveInspectRequiredOperationRequest,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let egress = self.node_egress.as_ref().ok_or_else(|| {
            ControlPlaneServiceError::Unsupported(
                "resolve_inspect_required_operation relay is not configured on this control plane"
                    .into(),
            )
        })?;
        let meta = self.meta_from_request(request.meta.clone())?;
        let node_id = Self::parse_node_id(meta.target_node_id.clone())?;
        if request.operation_id.trim().is_empty() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "operation_id is required".into(),
            ));
        }
        // `vm_id` is informational and volume-subject operations have no VM
        // identity; the agent binds it to the journal subject (and rejects a
        // missing/mismatched id for VM subjects). Do not reject emptiness
        // here, or a volume operation could never be resolved by id.
        // Fail fast on the shapes the agent would reject, so the caller gets
        // a clear InvalidArgument here instead of an opaque relay error: the
        // note must be present and single-line (audit evidence), and the
        // audit identity must be attributable. The agent re-validates at the
        // journal boundary (authoritative, incl. the 8000-byte note bound).
        let note = request.note.trim();
        if note.is_empty() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "note is required (operator inspection evidence)".into(),
            ));
        }
        if note.chars().any(|c| c.is_control()) {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "note must not contain control characters".into(),
            ));
        }
        // Mirrors the agent's journal-boundary bound verbatim so an
        // oversized note fails here as a clear InvalidArgument instead of
        // surfacing the agent's rejection as an opaque internal error.
        if note.len() > 8_000 {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "resolution note must be at most 8000 bytes".into(),
            ));
        }
        let requested_by = meta.requested_by.trim();
        if requested_by.chars().any(|c| c.is_control()) {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "requested_by must not contain control characters".into(),
            ));
        }
        let requested_by = if requested_by.is_empty() {
            "control-plane"
        } else {
            requested_by
        };
        match request.disposition.as_str() {
            "succeeded" | "failed" => {}
            other => {
                return Err(ControlPlaneServiceError::InvalidArgument(format!(
                    "disposition must be \"succeeded\" or \"failed\", got {other:?}"
                )))
            }
        }
        let resolved =
            resolve_node_endpoint(&egress.node_repo, &egress.agent_transport, node_id.as_str())
                .await
                .map_err(|e| ControlPlaneServiceError::InvalidArgument(e.to_string()))?;
        let mut client = egress
            .pool
            .get_or_connect(node_id.as_str(), &resolved)
            .await
            .map_err(|e| {
                ControlPlaneServiceError::NodeUnavailable(format!(
                    "cannot reach agent for node {node_id}: {e}"
                ))
            })?;
        client
            .resolve_inspect_required_operation(
                node_id.as_str(),
                &request.vm_id,
                &request.operation_id,
                &request.disposition,
                &request.note,
                Some(requested_by),
            )
            .await
            .map_err(|e| match e {
                ChvError::BackendUnavailable { backend, reason } => {
                    ControlPlaneServiceError::NodeUnavailable(format!(
                        "agent resolve_inspect_required_operation unavailable ({backend}): {reason}"
                    ))
                }
                other => ControlPlaneServiceError::Internal(format!(
                    "agent resolve_inspect_required_operation failed: {other}"
                )),
            })
    }

    async fn reclaim_clone_target(
        &self,
        volume_id: &str,
        requested_by: &str,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<ReclaimCloneTargetReport, ControlPlaneServiceError> {
        if volume_id.trim().is_empty() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "volume_id is required".into(),
            ));
        }
        let candidate = self
            .operation_repo
            .get_reclaim_clone_target_candidate(volume_id)
            .await?
            .ok_or_else(|| {
                ControlPlaneServiceError::NotFound(format!(
                    "clone target volume {volume_id} not found"
                ))
            })?;
        if candidate.operation_status != "Failed" {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "volume {volume_id} is not a terminally failed clone target (operation {} is {})",
                candidate.clone_operation_id, candidate.operation_status
            )));
        }
        if candidate.dispatch_attempts < 2 {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "volume {volume_id} was not a re-dispatched clone target; the ordinary \
                 first-dispatch refusal path owns it"
            )));
        }
        let node_id = candidate.node_id.ok_or_else(|| {
            ControlPlaneServiceError::Conflict(format!(
                "clone target volume {volume_id} has no recorded node"
            ))
        })?;
        let backend_class = candidate
            .storage_class
            .clone()
            .unwrap_or_else(|| "local".to_string());
        // #990 review: bind the operation's acceptance-time generation, not
        // the mutable VDS row. A later failed resize can advance the VDS
        // generation under the same clone identity; the store must fence the
        // row to the incarnation this clone created.
        let desired_generation = candidate.operation_desired_generation.ok_or_else(|| {
            ControlPlaneServiceError::Conflict(format!(
                "clone target volume {volume_id} has no recorded acceptance generation on \
                 operation {}; cannot prove which incarnation the probe describes",
                candidate.clone_operation_id
            ))
        })?;
        // #990 review: the probe resolves a relative locator under the local
        // backend's runtime dir. A non-local class (for example `nfs`) keeps
        // its carrier on an export path that the retained target row does not
        // record without a session, so probing `{id}.img` would inspect the
        // wrong filesystem and could report a false absence. Freeing the id
        // is never worth an unproven artifact: refuse the classes this
        // action cannot prove.
        if !matches!(
            backend_class.as_str(),
            "" | "local" | "local-file" | "localdisk"
        ) {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "refusing to reclaim clone target {volume_id}: class '{backend_class}' keeps its \
                 carrier outside the local runtime dir, and its export locator is not recorded \
                 on the target row without a session; this repair supports local-carrier clone \
                 targets only"
            )));
        }
        // The local-carrier clone destination is `{target_id}.img`.
        let locator = format!("{volume_id}.img");

        let probe = self
            .probe_clone_target_artifact(
                &node_id,
                volume_id,
                &backend_class,
                &locator,
                &candidate.clone_operation_id,
            )
            .await?;
        if probe.exists || probe.part_in_flight {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "refusing to reclaim clone target {volume_id}: artifact probe reported \
                 exists={} part_in_flight={} size_bytes={} at {locator} on node {node_id}",
                probe.exists, probe.part_in_flight, probe.size_bytes
            )));
        }

        let actor = if requested_by.trim().is_empty() {
            "operator"
        } else {
            requested_by
        };
        // The adapter pre-stamps this operation id on the audit ticket before
        // the outbox insert is built, so the durability journal row and the
        // audit outbox row share one transaction and one join key. Direct
        // service calls without an audit handle still mint their own id.
        let pre_minted_operation_id = audit
            .and_then(|a| a.insert().payload.operation_id.clone())
            .filter(|id| !id.trim().is_empty());
        let outcome = self
            .operation_repo
            .complete_reclaimed_clone_target_with_audit(
                &ReclaimCloneTarget {
                    volume_id,
                    source_volume_id: &candidate.source_volume_id,
                    clone_operation_id: &candidate.clone_operation_id,
                    desired_generation,
                    actor,
                    now_unix_ms: Self::now_ms(),
                    audit_operation_id: pre_minted_operation_id.as_deref(),
                },
                audit.map(|a| a.insert()),
            )
            .await?;
        match outcome {
            ReclaimCloneTargetOutcome::Reclaimed {
                audit_operation_id,
            } => {
                if let Some(audit) = audit {
                    audit.mark_committed();
                }
                Ok(ReclaimCloneTargetReport {
                volume_id: volume_id.to_string(),
                node_id,
                backend_class,
                locator,
                exists: probe.exists,
                part_in_flight: probe.part_in_flight,
                size_bytes: probe.size_bytes,
                reclaim_operation_id: audit_operation_id,
                })
            }
            ReclaimCloneTargetOutcome::Retained(reason) => {
                Err(ControlPlaneServiceError::Conflict(format!(
                    "refusing to reclaim clone target {volume_id}: store guard retained it ({reason:?})"
                )))
            }
        }
    }

    async fn upload_image(
        &self,
        spec: chv_webui_bff::mutations::ImageUploadSpec,
        chunks: tokio::sync::mpsc::Receiver<
            Result<chv_webui_bff::mutations::ImageUploadChunk, String>,
        >,
    ) -> Result<chv_webui_bff::mutations::ImageUploadResult, ControlPlaneServiceError> {
        use chv_webui_bff::mutations::ImageUploadResult;
        let node_id = Self::parse_node_id(spec.node_id.clone())?;
        if spec.image_id.is_empty()
            || !chv_common::is_safe_id(&spec.image_id)
            || spec.image_id.contains('/')
            || spec.image_id.contains('\\')
            || spec.image_id.contains("..")
        {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "image_id must be a single safe path component".into(),
            ));
        }
        if spec.format != "qcow2" {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "only format 'qcow2' is supported for streamed image upload".into(),
            ));
        }
        if spec.expected_size_bytes == 0 || spec.expected_size_bytes > 100 * 1024 * 1024 * 1024 {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "expected_size_bytes must be between 1 and 100 GiB".into(),
            ));
        }
        let egress = self.node_egress.as_ref().ok_or_else(|| {
            ControlPlaneServiceError::Unsupported(
                "streamed image upload is not configured on this control plane".into(),
            )
        })?;
        let resolved =
            resolve_node_endpoint(&egress.node_repo, &egress.agent_transport, node_id.as_str())
                .await
                .map_err(|e| ControlPlaneServiceError::InvalidArgument(e.to_string()))?;
        let mut client = egress
            .pool
            .get_or_connect(node_id.as_str(), &resolved)
            .await
            .map_err(|e| {
                ControlPlaneServiceError::NodeUnavailable(format!(
                    "cannot reach agent for node {node_id}: {e}"
                ))
            })?;
        let start = proto::ImageUploadRequest {
            payload: Some(proto::image_upload_request::Payload::Start(
                proto::ImageUploadStart {
                    meta: Some(proto::RequestMeta {
                        operation_id: spec.operation_id.clone(),
                        requested_by: spec.requested_by.clone(),
                        target_node_id: node_id.to_string(),
                        desired_state_version: String::new(),
                        request_unix_ms: Self::now_ms(),
                    }),
                    node_id: node_id.to_string(),
                    image_id: spec.image_id.clone(),
                    format: spec.format.clone(),
                    expected_size_bytes: spec.expected_size_bytes,
                    expected_sha256: spec.expected_sha256.clone().unwrap_or_default(),
                },
            )),
        };
        let chunk_error: Arc<std::sync::Mutex<Option<String>>> =
            Arc::new(std::sync::Mutex::new(None));
        let chunk_error_task = chunk_error.clone();
        let (tx, rx) = tokio::sync::mpsc::channel::<proto::ImageUploadRequest>(4);
        let relay = tokio::spawn(relay_image_upload_chunks(
            tx,
            start,
            chunks,
            chunk_error_task,
        ));
        let mut rx = rx;
        let stream = futures::stream::poll_fn(move |cx| rx.poll_recv(cx));
        let result = client.import_image(stream, &spec.operation_id).await;
        relay.abort();
        let stream_error = chunk_error.lock().unwrap_or_else(|e| e.into_inner()).take();
        match result {
            Ok(response) => {
                if let Some(message) = stream_error {
                    return Err(ControlPlaneServiceError::InvalidArgument(message));
                }
                if response.image_id != spec.image_id {
                    return Err(ControlPlaneServiceError::Internal(format!(
                        "agent returned image id '{}' for upload '{}'",
                        response.image_id, spec.image_id
                    )));
                }
                if response.absolute_path.is_empty() || response.sha256.is_empty() {
                    return Err(ControlPlaneServiceError::Internal(
                        "agent returned an image upload result without verified path/digest".into(),
                    ));
                }
                Ok(ImageUploadResult {
                    image_id: response.image_id,
                    node_id: node_id.to_string(),
                    format: response.format,
                    size_bytes: response.size_bytes,
                    sha256: response.sha256,
                    absolute_path: response.absolute_path,
                    replayed: response.replayed,
                })
            }
            Err(error) => {
                if let Some(message) = stream_error {
                    if matches!(
                        &error,
                        chv_errors::ChvError::Precondition { code, .. } if code == "UPLOAD_CANCELLED"
                    ) || matches!(&error, chv_errors::ChvError::InvalidArgument { .. })
                    {
                        return Err(ControlPlaneServiceError::InvalidArgument(message));
                    }
                }
                Err(map_image_control_error(error, "image upload"))
            }
        }
    }

    async fn delete_image(
        &self,
        spec: chv_webui_bff::mutations::ImageDeleteSpec,
    ) -> Result<chv_webui_bff::mutations::ImageDeleteResult, ControlPlaneServiceError> {
        use chv_webui_bff::mutations::ImageDeleteResult;
        let node_id = Self::parse_node_id(spec.node_id.clone())?;
        if spec.image_id.is_empty()
            || !chv_common::is_safe_id(&spec.image_id)
            || spec.image_id.contains('/')
            || spec.image_id.contains('\\')
            || spec.image_id.contains("..")
        {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "image_id must be a single safe path component".into(),
            ));
        }
        let egress = self.node_egress.as_ref().ok_or_else(|| {
            ControlPlaneServiceError::Unsupported(
                "image artifact delete is not configured on this control plane".into(),
            )
        })?;
        let resolved =
            resolve_node_endpoint(&egress.node_repo, &egress.agent_transport, node_id.as_str())
                .await
                .map_err(|e| ControlPlaneServiceError::InvalidArgument(e.to_string()))?;
        let mut client = egress
            .pool
            .get_or_connect(node_id.as_str(), &resolved)
            .await
            .map_err(|e| {
                ControlPlaneServiceError::NodeUnavailable(format!(
                    "cannot reach agent for node {node_id}: {e}"
                ))
            })?;
        let response = client
            .delete_image(
                node_id.as_str(),
                &spec.image_id,
                &spec.operation_id,
                Some(&spec.requested_by),
            )
            .await
            .map_err(|e| map_image_control_error(e, "image artifact delete"))?;
        Ok(ImageDeleteResult {
            image_id: response.image_id,
            node_id: node_id.to_string(),
            existed: response.existed,
            deleted: response.deleted,
            replayed: response.replayed,
            absolute_path: response.absolute_path,
        })
    }
}

/// Forward the caller's upload stream to the agent. After Finish, keep
/// polling to end-of-stream so any trailing Data (non-empty or not), duplicate
/// Finish, timeout, or upstream error is observed and recorded instead of
/// being silently dropped; a sentinel duplicate Finish is emitted when the
/// stream fails after Finish so an over-permissive agent cannot publish.
async fn relay_image_upload_chunks(
    tx: tokio::sync::mpsc::Sender<proto::ImageUploadRequest>,
    start: proto::ImageUploadRequest,
    mut chunks: tokio::sync::mpsc::Receiver<
        Result<chv_webui_bff::mutations::ImageUploadChunk, String>,
    >,
    chunk_error_task: Arc<std::sync::Mutex<Option<String>>>,
) {
    use chv_webui_bff::mutations::ImageUploadChunk;
    if tx.send(start).await.is_err() {
        return;
    }
    let mut saw_finish = false;
    let sentinel_finish = || proto::ImageUploadRequest {
        payload: Some(proto::image_upload_request::Payload::Finish(
            proto::ImageUploadFinish {
                total_size_bytes: 0,
            },
        )),
    };
    loop {
        let next = tokio::time::timeout(Duration::from_secs(60), chunks.recv()).await;
        let item = match next {
            Err(_) => {
                *chunk_error_task.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some("image upload idle timeout".to_string());
                if saw_finish {
                    let _ = tx.send(sentinel_finish()).await;
                }
                return;
            }
            Ok(None) => {
                if !saw_finish {
                    *chunk_error_task.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some("image upload stream ended before finish".to_string());
                }
                return;
            }
            Ok(Some(Err(message))) => {
                *chunk_error_task.lock().unwrap_or_else(|e| e.into_inner()) = Some(message);
                if saw_finish {
                    let _ = tx.send(sentinel_finish()).await;
                }
                return;
            }
            Ok(Some(Ok(item))) => item,
        };
        let after_finish = saw_finish;
        let message = match item {
            ImageUploadChunk::Data(data) => {
                if after_finish {
                    *chunk_error_task.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some("trailing image upload data after finish".to_string());
                    if data.len() > 8 * 1024 * 1024 {
                        if tx.send(sentinel_finish()).await.is_err() {
                            return;
                        }
                        continue;
                    }
                } else if data.len() > 8 * 1024 * 1024 {
                    *chunk_error_task.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!(
                        "chunk exceeds bounded max of {} bytes",
                        8 * 1024 * 1024
                    ));
                    return;
                }
                proto::ImageUploadRequest {
                    payload: Some(proto::image_upload_request::Payload::Chunk(data)),
                }
            }
            ImageUploadChunk::Finish { total_size_bytes } => {
                if after_finish {
                    *chunk_error_task.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some("duplicate image upload finish message".to_string());
                } else {
                    saw_finish = true;
                }
                proto::ImageUploadRequest {
                    payload: Some(proto::image_upload_request::Payload::Finish(
                        proto::ImageUploadFinish { total_size_bytes },
                    )),
                }
            }
        };
        if tx.send(message).await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod image_upload_relay_tests {
    use super::{proto, relay_image_upload_chunks};
    use chv_webui_bff::mutations::ImageUploadChunk;
    use std::sync::{Arc, Mutex};

    fn start_message() -> proto::ImageUploadRequest {
        proto::ImageUploadRequest {
            payload: Some(proto::image_upload_request::Payload::Start(
                proto::ImageUploadStart {
                    meta: None,
                    node_id: "node-1".to_string(),
                    image_id: "img-1".to_string(),
                    format: "qcow2".to_string(),
                    expected_size_bytes: 4,
                    expected_sha256: String::new(),
                },
            )),
        }
    }

    fn kind(message: &proto::ImageUploadRequest) -> &'static str {
        match message.payload {
            Some(proto::image_upload_request::Payload::Start(_)) => "start",
            Some(proto::image_upload_request::Payload::Chunk(_)) => "chunk",
            Some(proto::image_upload_request::Payload::Finish(_)) => "finish",
            None => "none",
        }
    }

    async fn run_relay(
        items: Vec<Result<ImageUploadChunk, String>>,
    ) -> (Vec<&'static str>, Option<String>) {
        let (chunk_tx, chunk_rx) = tokio::sync::mpsc::channel(items.len().max(1));
        for item in items {
            chunk_tx.send(item).await.unwrap();
        }
        drop(chunk_tx);
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let error = Arc::new(Mutex::new(None));
        relay_image_upload_chunks(tx, start_message(), chunk_rx, error.clone()).await;
        let mut kinds = Vec::new();
        while let Ok(message) = rx.try_recv() {
            kinds.push(kind(&message));
        }
        let error = error.lock().unwrap_or_else(|e| e.into_inner()).clone();
        (kinds, error)
    }

    #[tokio::test]
    async fn well_formed_stream_forwards_start_chunk_finish_without_error() {
        let (kinds, error) = run_relay(vec![
            Ok(ImageUploadChunk::Data(b"QFI\xfb".to_vec())),
            Ok(ImageUploadChunk::Finish {
                total_size_bytes: 4,
            }),
        ])
        .await;
        assert_eq!(kinds, vec!["start", "chunk", "finish"]);
        assert_eq!(error, None);
    }

    #[tokio::test]
    async fn trailing_chunk_after_finish_is_drained_forwarded_and_recorded() {
        let (kinds, error) = run_relay(vec![
            Ok(ImageUploadChunk::Data(b"QFI\xfb".to_vec())),
            Ok(ImageUploadChunk::Finish {
                total_size_bytes: 4,
            }),
            Ok(ImageUploadChunk::Data(b"late".to_vec())),
        ])
        .await;
        assert_eq!(kinds, vec!["start", "chunk", "finish", "chunk"]);
        assert_eq!(
            error.as_deref(),
            Some("trailing image upload data after finish")
        );
    }

    #[tokio::test]
    async fn duplicate_finish_is_forwarded_and_recorded() {
        let (kinds, error) = run_relay(vec![
            Ok(ImageUploadChunk::Data(b"QFI\xfb".to_vec())),
            Ok(ImageUploadChunk::Finish {
                total_size_bytes: 4,
            }),
            Ok(ImageUploadChunk::Finish {
                total_size_bytes: 4,
            }),
        ])
        .await;
        assert_eq!(kinds, vec!["start", "chunk", "finish", "finish"]);
        assert_eq!(
            error.as_deref(),
            Some("duplicate image upload finish message")
        );
    }

    #[tokio::test]
    async fn upstream_error_after_finish_emits_sentinel_finish_and_records_error() {
        let (kinds, error) = run_relay(vec![
            Ok(ImageUploadChunk::Data(b"QFI\xfb".to_vec())),
            Ok(ImageUploadChunk::Finish {
                total_size_bytes: 4,
            }),
            Err("client disconnect after finish".to_string()),
        ])
        .await;
        assert_eq!(kinds, vec!["start", "chunk", "finish", "finish"]);
        assert_eq!(error.as_deref(), Some("client disconnect after finish"));
    }

    #[tokio::test]
    async fn stream_end_before_finish_records_error() {
        let (kinds, error) = run_relay(vec![Ok(ImageUploadChunk::Data(b"QFI\xfb".to_vec()))]).await;
        assert_eq!(kinds, vec!["start", "chunk"]);
        assert_eq!(
            error.as_deref(),
            Some("image upload stream ended before finish")
        );
    }
}

#[cfg(test)]
mod inject_nmi_state_tests {
    use super::{check_inject_nmi_vm_state, inject_nmi_observation_is_fresh, InjectNmiVmRefusal};

    #[test]
    fn unknown_desired_or_observed_power_state_is_unobserved() {
        for (desired, observed) in [
            (Some("unknown"), Some("running")),
            (Some("Unknown"), Some("Running")),
            (Some("unknown"), Some("stopped")),
            (Some("stopped"), Some("unknown")),
            (Some(""), Some("running")),
            (Some("running"), Some("")),
            (None, Some("running")),
            (Some("running"), None),
        ] {
            assert_eq!(
                check_inject_nmi_vm_state(true, desired, observed),
                Err(InjectNmiVmRefusal::Unobserved),
                "desired={desired:?} observed={observed:?}"
            );
        }
    }

    #[test]
    fn fully_observed_power_states_keep_not_found_and_not_running_classifications() {
        assert_eq!(
            check_inject_nmi_vm_state(false, Some("running"), Some("running")),
            Err(InjectNmiVmRefusal::NotFound)
        );
        assert_eq!(
            check_inject_nmi_vm_state(true, Some("stopped"), Some("running")),
            Err(InjectNmiVmRefusal::NotRunning {
                desired_power_state: Some("stopped".into()),
                observed_power_state: Some("running".into()),
            })
        );
        assert_eq!(
            check_inject_nmi_vm_state(true, Some("Running"), Some("Running")),
            Ok(())
        );
    }

    #[test]
    fn nmi_observation_freshness_gate_fails_closed() {
        let now = chv_common::datetime::parse_rfc3339("2026-12-26T00:00:00Z").unwrap();
        assert!(inject_nmi_observation_is_fresh(
            Some("2026-12-26T00:00:00Z"),
            now
        ));
        assert!(inject_nmi_observation_is_fresh(
            Some("2026-12-25T23:59:15Z"),
            now
        ));
        assert!(!inject_nmi_observation_is_fresh(
            Some("2026-12-25T23:59:14Z"),
            now
        ));
        assert!(!inject_nmi_observation_is_fresh(None, now));
        assert!(!inject_nmi_observation_is_fresh(
            Some("not-a-timestamp"),
            now
        ));
        // A future observation is not fresh; otherwise an agent clock running
        // ahead could keep the NMI gate open indefinitely.
        assert!(!inject_nmi_observation_is_fresh(
            Some("2026-12-26T00:00:00.500Z"),
            now
        ));
        assert!(!inject_nmi_observation_is_fresh(
            Some("2026-12-26T00:00:01Z"),
            now
        ));
        assert!(!inject_nmi_observation_is_fresh(
            Some("2026-12-26T01:00:00Z"),
            now
        ));
    }
}

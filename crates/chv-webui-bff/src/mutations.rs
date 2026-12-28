use async_trait::async_trait;
use chv_webui_bff_api::chv_webui_bff_v1::{
    MutateNetworkResponse, MutateNodeResponse, MutateVmResponse, MutateVolumeResponse,
};

use crate::error::BffError;

/// B1 (#1201): validated request for a stopped-VM network attachment
/// mutation. `attachment_id` is the durable NIC id; `network_id` is required
/// for attach/replace and ignored by detach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmNicAttachmentRequest {
    pub vm_id: String,
    pub attachment_id: String,
    pub network_id: Option<String>,
    pub mac_address: Option<String>,
    /// B1 (#1201): deterministic IPAM addressing synthesized by the BFF
    /// route from the target network's durable CIDR/gateway. Attach/replace
    /// require non-empty IPAM addressing before dispatch; detach ignores it.
    pub addressing: Option<cellhv_core_types::NicAddressing>,
    /// ADR-053 O2c: additive explicit live NIC attach intent. Absent/false
    /// (the default for every pre-existing caller) preserves stopped B1
    /// behavior byte-for-byte; true requires explicit attachment id/MAC/
    /// addressing and the default-off online-nic-attach capability gate.
    pub online: bool,
}

/// #1208: validated metadata for one streamed image upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageUploadSpec {
    pub image_id: String,
    pub operation_id: String,
    pub node_id: String,
    pub format: String,
    pub expected_size_bytes: u64,
    pub expected_sha256: Option<String>,
    pub requested_by: String,
}

/// #1208: one item on the bounded BFF -> CP upload stream. `Data` carries at
/// most the multipart chunk size; `Finish` is sent exactly once after all
/// bytes. A sender that drops without `Finish` cancels the upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageUploadChunk {
    Data(Vec<u8>),
    Finish { total_size_bytes: u64 },
}

/// #1208: verified result returned by the node-local stord import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageUploadResult {
    pub image_id: String,
    pub node_id: String,
    pub format: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub absolute_path: String,
    pub replayed: bool,
}

/// #1208: validated metadata for one node-local image artifact delete/reclaim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageDeleteSpec {
    pub image_id: String,
    pub operation_id: String,
    pub node_id: String,
    pub requested_by: String,
}

/// #1208: truthful result of an idempotent node-local image artifact delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageDeleteResult {
    pub image_id: String,
    pub node_id: String,
    pub existed: bool,
    pub deleted: bool,
    pub replayed: bool,
    pub absolute_path: String,
}

/// #1213: validated request for a stopped-VM ISO media (read-only raw disk)
/// attach. `read_only` is implicit and always true; callers cannot pass false.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmIsoMediaAttachRequest {
    pub vm_id: String,
    pub attachment_id: String,
    pub source_path: String,
    pub expected_generation: Option<u64>,
    pub operation_id: Option<String>,
}

/// #1213: validated request for stopping a VM's next-boot ISO media
/// attachment. Detach never deletes the operator-owned host file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmIsoMediaDetachRequest {
    pub vm_id: String,
    pub attachment_id: String,
    pub expected_generation: Option<u64>,
    pub operation_id: Option<String>,
}

/// #1213: validated firmware boot-order hint update (storage/media attachment
/// ids only; an empty list clears the order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmBootOrderRequest {
    pub vm_id: String,
    pub ordered_attachment_ids: Vec<String>,
    pub expected_generation: Option<u64>,
    pub operation_id: Option<String>,
}

/// #990: result of an audited operator clone-target reclaim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReclaimCloneTargetResponse {
    pub volume_id: String,
    pub node_id: String,
    pub backend_class: String,
    pub locator: String,
    pub exists: bool,
    pub part_in_flight: bool,
    pub size_bytes: u64,
    /// The audit operation journaled with the target-row delete.
    pub reclaim_operation_id: String,
    pub summary: String,
}

// The audited twins add the request's outbox ticket to the existing
// dispatch signatures; `mutate_volume_with_audit` is one over the lint
// limit, and the `async_trait` expansion reports the same count.
#[allow(clippy::too_many_arguments)]
#[async_trait]
pub trait MutationService: Send + Sync {
    /// Start/stop/reboot a VM.
    ///
    /// `audit` is the request's pre-minted audit-outbox ticket (#706).
    /// For `start`/`stop`/`poweroff`/`restart`/`pause`/`resume`/`delete` the
    /// in-process control-plane adapter enqueues that row inside the
    /// power-state intent transaction, so the evidence commits with the state
    /// change or not at all. The `migrate` action is routed through
    /// [`Self::migrate_vm_with_mode_and_audit`], which adopts the same ticket.
    /// `None` (unaudited router, direct test call) behaves exactly like the
    /// pre-adoption path.
    async fn mutate_vm(
        &self,
        vm_id: String,
        action: String,
        force: bool,
        requested_by: String,
        audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError>;

    /// #1249: `mutate_vm` with an optional caller-supplied idempotency key
    /// for the journal-only `"nmi"` diagnostic action.
    ///
    /// The default fails closed when an operation id is supplied, so a test
    /// double or alternate adapter cannot silently drop it; adapters that
    /// support NMI override this to validate/reuse the id and otherwise mint
    /// a fresh `nmi-<resource-id>` key per invocation.
    async fn mutate_vm_with_audit_and_operation_id(
        &self,
        vm_id: String,
        action: String,
        force: bool,
        operation_id: Option<String>,
        requested_by: String,
        audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        if operation_id.is_some() {
            return Err(BffError::BadRequest(
                "operation_id is not supported by this mutation adapter".into(),
            ));
        }
        self.mutate_vm(vm_id, action, force, requested_by, audit)
            .await
    }

    /// #1254: live virtio-balloon target mutation for a VM that already has
    /// a configured balloon device. Defaults to a typed refusal so test
    /// doubles and alternate adapters can never silently drop the target.
    /// `operation_id` is reused only for an exact caller retry.
    async fn set_vm_balloon_target(
        &self,
        _vm_id: String,
        _balloon_size_bytes: u64,
        _operation_id: Option<String>,
        _requested_by: String,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        Err(BffError::BadRequest(
            "balloon target mutation is not supported by this mutation adapter".into(),
        ))
    }

    async fn migrate_vm(
        &self,
        vm_id: String,
        target_node_id: String,
        pause_first: bool,
        requested_by: String,
    ) -> Result<MutateVmResponse, BffError>;

    /// Mode-aware migration entry point (E09, ADR-033 §3).
    ///
    /// `mode` is the wire spelling (`"local_precopy"` /
    /// `"shared_storage_memory"`); an absent/empty value is the legacy
    /// carrier. Adapters that cannot express shared-storage mode must fail
    /// closed: the default implementation admits only the legacy path so a
    /// test or alternate adapter can never silently drop the mode.
    async fn migrate_vm_with_mode(
        &self,
        vm_id: String,
        target_node_id: String,
        pause_first: bool,
        mode: Option<String>,
        requested_by: String,
    ) -> Result<MutateVmResponse, BffError> {
        match mode.as_deref().map(str::trim) {
            None | Some("") | Some("local_precopy") => {
                self.migrate_vm(vm_id, target_node_id, pause_first, requested_by)
                    .await
            }
            Some(other) => Err(BffError::BadRequest(format!(
                "migration mode '{other}' is not supported by this mutation adapter"
            ))),
        }
    }

    /// Mode-aware migration with the request's audit-outbox ticket (#706).
    ///
    /// The default ignores the ticket and delegates, preserving the direct
    /// post-hoc insert for adapters that cannot couple.
    async fn migrate_vm_with_mode_and_audit(
        &self,
        vm_id: String,
        target_node_id: String,
        pause_first: bool,
        mode: Option<String>,
        requested_by: String,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        self.migrate_vm_with_mode(vm_id, target_node_id, pause_first, mode, requested_by)
            .await
    }

    /// Mode-aware migration with the request's audit-outbox ticket and the
    /// optional advanced CHV v53 send tuning (#1247).
    ///
    /// `downtime_ms` and `timeout_s` are additive optional overrides. `None`
    /// preserves the exact pre-#1247 path (the CHV-owned defaults are applied
    /// downstream). The default implementation rejects explicit tuning for
    /// adapters that do not model it, so a test double or alternate adapter
    /// can never silently drop an operator-supplied value.
    #[allow(clippy::too_many_arguments)]
    async fn migrate_vm_with_mode_and_audit_and_tuning(
        &self,
        vm_id: String,
        target_node_id: String,
        pause_first: bool,
        mode: Option<String>,
        downtime_ms: Option<u64>,
        timeout_s: Option<u64>,
        requested_by: String,
        audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        if downtime_ms.is_some() || timeout_s.is_some() {
            return Err(BffError::BadRequest(
                "migration tuning is not supported by this mutation adapter".into(),
            ));
        }
        self.migrate_vm_with_mode_and_audit(
            vm_id,
            target_node_id,
            pause_first,
            mode,
            requested_by,
            audit,
        )
        .await
    }

    async fn snapshot_vm(
        &self,
        vm_id: String,
        destination: String,
        requested_by: String,
    ) -> Result<MutateVmResponse, BffError>;

    /// `snapshot_vm` with the request's audit-outbox ticket (#706).
    ///
    /// The default ignores the ticket and delegates, so test doubles that
    /// do not model adoption keep their existing direct-write behavior. The
    /// control-plane adapter overrides this to commit the outbox row with
    /// the operation acceptance.
    async fn snapshot_vm_with_audit(
        &self,
        vm_id: String,
        destination: String,
        requested_by: String,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        self.snapshot_vm(vm_id, destination, requested_by).await
    }

    async fn restore_snapshot(
        &self,
        vm_id: String,
        source: String,
        expected_generation: Option<u64>,
        requested_by: String,
    ) -> Result<MutateVmResponse, BffError>;

    /// `restore_snapshot` with the request's audit-outbox ticket (#706).
    async fn restore_snapshot_with_audit(
        &self,
        vm_id: String,
        source: String,
        expected_generation: Option<u64>,
        requested_by: String,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        self.restore_snapshot(vm_id, source, expected_generation, requested_by)
            .await
    }

    /// `restore_snapshot` with validated optional CH v53 restore options
    /// (#1259) and the request's audit-outbox ticket.
    ///
    /// Omitted options preserve the legacy path byte-for-byte. The default
    /// fails closed for explicit overrides so an alternate adapter/test double
    /// can never silently drop them.
    async fn restore_snapshot_with_options_and_audit(
        &self,
        vm_id: String,
        source: String,
        expected_generation: Option<u64>,
        restore_options: chv_common::restore_options::RestoreOptions,
        requested_by: String,
        audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        restore_options
            .validate()
            .map_err(|error| BffError::BadRequest(format!("invalid restore options: {error}")))?;
        if restore_options.is_some() {
            return Err(BffError::BadRequest(
                "restore options are not supported by this mutation adapter".into(),
            ));
        }
        self.restore_snapshot_with_audit(vm_id, source, expected_generation, requested_by, audit)
            .await
    }

    async fn mutate_node(
        &self,
        node_id: String,
        action: String,
        requested_by: String,
    ) -> Result<MutateNodeResponse, BffError>;

    /// `mutate_node` with the request's audit-outbox ticket (#706).
    async fn mutate_node_with_audit(
        &self,
        node_id: String,
        action: String,
        requested_by: String,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateNodeResponse, BffError> {
        self.mutate_node(node_id, action, requested_by).await
    }

    /// B1 (#1201): attach a NIC to a stopped core-managed VM.
    ///
    /// Defaults to a typed refusal so test doubles and alternate adapters
    /// keep compiling without pretending the mutation was dispatched.
    async fn attach_vm_nic(
        &self,
        request: VmNicAttachmentRequest,
        _requested_by: String,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        // ADR-053 O2c: adapters that do not override online NIC attach must
        // fail closed instead of silently dropping online intent. Offline
        // requests keep the historical NotImplemented behavior.
        if request.online {
            return Err(BffError::ClusterApi {
                status: 501,
                code: "FEATURE_UNAVAILABLE".to_string(),
                message: "online-nic-attach capability is not available through this adapter; \
                          refusing online NIC attach"
                    .to_string(),
            });
        }
        Err(BffError::NotImplemented(
            "network attachments are not supported by this mutation adapter".into(),
        ))
    }

    /// B1 (#1201): detach a NIC from a stopped core-managed VM.
    async fn detach_vm_nic(
        &self,
        request: VmNicAttachmentRequest,
        _requested_by: String,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        if request.online {
            return Err(BffError::BadRequest(
                "online NIC detach is not supported; detach remains stopped-only".into(),
            ));
        }
        Err(BffError::NotImplemented(
            "network attachments are not supported by this mutation adapter".into(),
        ))
    }

    /// B1 (#1201): replace a NIC's network attachment in one Core operation.
    async fn replace_vm_nic(
        &self,
        request: VmNicAttachmentRequest,
        _requested_by: String,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        if request.online {
            return Err(BffError::BadRequest(
                "online NIC replace is not supported; replace remains stopped-only".into(),
            ));
        }
        Err(BffError::NotImplemented(
            "network attachments are not supported by this mutation adapter".into(),
        ))
    }

    /// #1213: attach admin-registered ISO media as a read-only raw disk on a
    /// stopped firmware-boot VM. Default fails closed with a typed
    /// FEATURE_UNAVAILABLE before any side effect when this adapter does not
    /// advertise/support the default-off `iso-media-attach` token.
    async fn attach_iso_media(
        &self,
        _request: VmIsoMediaAttachRequest,
        _requested_by: String,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        Err(BffError::ClusterApi {
            status: 501,
            code: "FEATURE_UNAVAILABLE".to_string(),
            message: "iso-media-attach capability is not available through this adapter; \
                      refusing ISO media attach before side effects"
                .to_string(),
        })
    }

    /// #1213: detach ISO media from the VM's next-boot configuration. Detach
    /// never deletes the operator-owned source file.
    async fn detach_iso_media(
        &self,
        _request: VmIsoMediaDetachRequest,
        _requested_by: String,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        Err(BffError::ClusterApi {
            status: 501,
            code: "FEATURE_UNAVAILABLE".to_string(),
            message: "iso-media-attach capability is not available through this adapter; \
                      refusing ISO media detach before side effects"
                .to_string(),
        })
    }

    /// #1213: update the firmware boot-order hint (storage/media attachment
    /// ids only). Default fails closed with typed FEATURE_UNAVAILABLE.
    async fn update_boot_order(
        &self,
        _request: VmBootOrderRequest,
        _requested_by: String,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        Err(BffError::ClusterApi {
            status: 501,
            code: "FEATURE_UNAVAILABLE".to_string(),
            message: "boot-order-ordering capability is not available through this adapter; \
                      refusing boot-order update before side effects"
                .to_string(),
        })
    }

    /// Remove a node (destructive lifecycle change). Defaults to the legacy
    /// `mutate_node` action so test doubles keep compiling; the control-plane
    /// adapter overrides it to pass the stop opt-in and reason.
    async fn remove_node(
        &self,
        node_id: String,
        _allow_workload_stop: bool,
        _reason: String,
        requested_by: String,
    ) -> Result<MutateNodeResponse, BffError> {
        self.mutate_node(node_id, "remove".into(), requested_by)
            .await
    }

    /// `remove_node` with the request's audit-outbox ticket (#706).
    async fn remove_node_with_audit(
        &self,
        node_id: String,
        allow_workload_stop: bool,
        reason: String,
        requested_by: String,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateNodeResponse, BffError> {
        self.remove_node(node_id, allow_workload_stop, reason, requested_by)
            .await
    }

    /// Drain a node with the explicit workload-stop opt-in.
    async fn drain_node(
        &self,
        node_id: String,
        _allow_workload_stop: bool,
        requested_by: String,
    ) -> Result<MutateNodeResponse, BffError> {
        self.mutate_node(node_id, "drain".into(), requested_by)
            .await
    }

    /// `drain_node` with the request's audit-outbox ticket (#706).
    async fn drain_node_with_audit(
        &self,
        node_id: String,
        allow_workload_stop: bool,
        requested_by: String,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateNodeResponse, BffError> {
        self.drain_node(node_id, allow_workload_stop, requested_by)
            .await
    }

    /// Enter maintenance with an explicit force/reason.
    async fn enter_maintenance(
        &self,
        node_id: String,
        _reason: String,
        _force: bool,
        requested_by: String,
    ) -> Result<MutateNodeResponse, BffError> {
        self.mutate_node(node_id, "enter_maintenance".into(), requested_by)
            .await
    }

    /// `enter_maintenance` with the request's audit-outbox ticket (#706).
    async fn enter_maintenance_with_audit(
        &self,
        node_id: String,
        reason: String,
        force: bool,
        requested_by: String,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateNodeResponse, BffError> {
        self.enter_maintenance(node_id, reason, force, requested_by)
            .await
    }

    async fn mutate_volume(
        &self,
        volume_id: String,
        action: String,
        force: bool,
        resize_bytes: Option<u64>,
        expected_generation: Option<u64>,
        vm_id: Option<String>,
        requested_by: String,
    ) -> Result<MutateVolumeResponse, BffError>;

    /// `mutate_volume` with the request's audit-outbox ticket (#706).
    async fn mutate_volume_with_audit(
        &self,
        volume_id: String,
        action: String,
        force: bool,
        resize_bytes: Option<u64>,
        expected_generation: Option<u64>,
        vm_id: Option<String>,
        requested_by: String,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateVolumeResponse, BffError> {
        self.mutate_volume(
            volume_id,
            action,
            force,
            resize_bytes,
            expected_generation,
            vm_id,
            requested_by,
        )
        .await
    }

    /// `mutate_volume_with_audit` plus the ADR-053 online-resize carrier.
    ///
    /// `online`/`attachment_id` are additive and default to `false`/`None`
    /// for every existing caller. Adapters that do not model online intent
    /// keep the historical behavior through this default and the control
    /// plane performs the fail-closed capability/admission checks.
    async fn mutate_volume_with_online_and_audit(
        &self,
        volume_id: String,
        action: String,
        force: bool,
        resize_bytes: Option<u64>,
        expected_generation: Option<u64>,
        vm_id: Option<String>,
        online: bool,
        attachment_id: Option<String>,
        requested_by: String,
        audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateVolumeResponse, BffError> {
        // ADR-053 O2a: an adapter that does not override the online carrier
        // must fail closed instead of silently dropping online intent or the
        // attachment binding. Offline requests remain byte-compatible.
        if online || attachment_id.is_some() {
            let capability = if action == "attach" {
                "online-volume-attach"
            } else {
                "online-volume-resize"
            };
            return Err(BffError::ClusterApi {
                status: 501,
                code: "FEATURE_UNAVAILABLE".to_string(),
                message: format!(
                    "{capability} capability is not available through this adapter; refusing \
                     online volume request"
                ),
            });
        }
        self.mutate_volume_with_audit(
            volume_id,
            action,
            force,
            resize_bytes,
            expected_generation,
            vm_id,
            requested_by,
            audit,
        )
        .await
    }

    async fn snapshot_volume(
        &self,
        volume_id: String,
        snapshot_name: String,
        requested_by: String,
    ) -> Result<MutateVolumeResponse, BffError>;

    /// `snapshot_volume` with the request's audit-outbox ticket (#706).
    async fn snapshot_volume_with_audit(
        &self,
        volume_id: String,
        snapshot_name: String,
        requested_by: String,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateVolumeResponse, BffError> {
        self.snapshot_volume(volume_id, snapshot_name, requested_by)
            .await
    }

    async fn restore_volume_snapshot(
        &self,
        volume_id: String,
        snapshot_name: String,
        expected_generation: Option<u64>,
        requested_by: String,
    ) -> Result<MutateVolumeResponse, BffError>;

    /// `restore_volume_snapshot` with the request's audit-outbox ticket (#706).
    async fn restore_volume_snapshot_with_audit(
        &self,
        volume_id: String,
        snapshot_name: String,
        expected_generation: Option<u64>,
        requested_by: String,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateVolumeResponse, BffError> {
        self.restore_volume_snapshot(volume_id, snapshot_name, expected_generation, requested_by)
            .await
    }

    async fn delete_volume_snapshot(
        &self,
        volume_id: String,
        snapshot_name: String,
        expected_generation: u64,
        requested_by: String,
    ) -> Result<MutateVolumeResponse, BffError>;

    /// `delete_volume_snapshot` with the request's audit-outbox ticket (#706).
    async fn delete_volume_snapshot_with_audit(
        &self,
        volume_id: String,
        snapshot_name: String,
        expected_generation: u64,
        requested_by: String,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateVolumeResponse, BffError> {
        self.delete_volume_snapshot(volume_id, snapshot_name, expected_generation, requested_by)
            .await
    }

    async fn clone_volume(
        &self,
        source_volume_id: String,
        target_volume_id: String,
        requested_by: String,
    ) -> Result<MutateVolumeResponse, BffError>;

    /// `clone_volume` with the request's audit-outbox ticket (#706).
    async fn clone_volume_with_audit(
        &self,
        source_volume_id: String,
        target_volume_id: String,
        requested_by: String,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateVolumeResponse, BffError> {
        self.clone_volume(source_volume_id, target_volume_id, requested_by)
            .await
    }

    /// #990: admin-only audited reclaim of a retained re-dispatched clone
    /// target. The default fails closed so an adapter that cannot probe an
    /// artifact never frees a target id speculatively.
    async fn reclaim_clone_target(
        &self,
        _volume_id: String,
        _requested_by: String,
    ) -> Result<ReclaimCloneTargetResponse, BffError> {
        Err(BffError::BadRequest(
            "reclaim-clone-target is not supported by this mutation adapter".into(),
        ))
    }

    /// `reclaim_clone_target` with the request's audit-outbox ticket (#706).
    async fn reclaim_clone_target_with_audit(
        &self,
        volume_id: String,
        requested_by: String,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<ReclaimCloneTargetResponse, BffError> {
        self.reclaim_clone_target(volume_id, requested_by).await
    }

    /// cluster-1.0 E08: start the offline local→nfs copy.
    ///
    /// Defaults to a deterministic refusal so test doubles and alternate
    /// adapters keep compiling without silently pretending the copy started.
    async fn migrate_volume(
        &self,
        _volume_id: String,
        _target_class: String,
        _expected_generation: u64,
        _export_ref: Option<String>,
        _requested_by: String,
    ) -> Result<MutateVolumeResponse, BffError> {
        Err(BffError::NotImplemented(
            "volume migration is not supported by this mutation adapter".into(),
        ))
    }

    /// cluster-1.0 E08: the latest migration row for a volume, or a typed
    /// 404 when the volume has never been migrated.
    async fn volume_migration_status(
        &self,
        _volume_id: String,
        _operation_id: Option<String>,
    ) -> Result<serde_json::Value, BffError> {
        Err(BffError::NotImplemented(
            "volume migration status is not supported by this mutation adapter".into(),
        ))
    }

    async fn mutate_network(
        &self,
        network_id: String,
        action: String,
        force: bool,
        requested_by: String,
    ) -> Result<MutateNetworkResponse, BffError>;

    /// `mutate_network` with the request's audit-outbox ticket (#706).
    async fn mutate_network_with_audit(
        &self,
        network_id: String,
        action: String,
        force: bool,
        requested_by: String,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateNetworkResponse, BffError> {
        self.mutate_network(network_id, action, force, requested_by)
            .await
    }

    /// #1208: stream a validated qcow2 upload through the control plane to the
    /// selected node. Default fails closed with the typed old-node class so
    /// every test double/alternate adapter keeps compiling without pretending
    /// an artifact was written.
    async fn upload_image(
        &self,
        _spec: ImageUploadSpec,
        _chunks: tokio::sync::mpsc::Receiver<Result<ImageUploadChunk, String>>,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<ImageUploadResult, BffError> {
        Err(BffError::ClusterApi {
            status: 501,
            code: "FEATURE_UNAVAILABLE".to_string(),
            message: "streamed image upload is not available through this mutation adapter"
                .to_string(),
        })
    }

    /// #1208: reclaim a node-local uploaded image artifact through the same
    /// control-plane relay. Default fails closed with typed 501.
    async fn delete_image(
        &self,
        _spec: ImageDeleteSpec,
        _audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<ImageDeleteResult, BffError> {
        Err(BffError::ClusterApi {
            status: 501,
            code: "FEATURE_UNAVAILABLE".to_string(),
            message:
                "uploaded image artifact delete is not available through this mutation adapter"
                    .to_string(),
        })
    }

    /// #1208: release the control-plane in-flight byte reservation for a
    /// completed upload only after the BFF metadata/audit commit succeeds or
    /// an artifact cleanup is confirmed absent/deleted. Default is a no-op
    /// for adapters/test doubles that do not account in-flight bytes.
    async fn release_image_upload(&self, _operation_id: &str) -> Result<(), BffError> {
        Ok(())
    }
}

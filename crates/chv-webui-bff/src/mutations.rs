use async_trait::async_trait;
use chv_webui_bff_api::chv_webui_bff_v1::{
    MutateNetworkResponse, MutateNodeResponse, MutateVmResponse, MutateVolumeResponse,
};

use crate::error::BffError;

#[async_trait]
pub trait MutationService: Send + Sync {
    /// Start/stop/reboot a VM.
    ///
    /// `audit` is the request's pre-minted audit-outbox ticket (#706).
    /// For `start`/`stop`/`poweroff`/`restart`/`pause`/`resume`/`delete` the
    /// in-process control-plane adapter enqueues that row inside the
    /// power-state intent transaction, so the evidence commits with the state
    /// change or not at all. `migrate` is not adopted: the handler routes it
    /// before the ticket path and `migrate_vm` has no audit parameter, so it
    /// stays direct-write. `None` (unaudited router, direct test call)
    /// behaves exactly like the pre-adoption path.
    async fn mutate_vm(
        &self,
        vm_id: String,
        action: String,
        force: bool,
        requested_by: String,
        audit: Option<&crate::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError>;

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

    async fn snapshot_vm(
        &self,
        vm_id: String,
        destination: String,
        requested_by: String,
    ) -> Result<MutateVmResponse, BffError>;

    async fn restore_snapshot(
        &self,
        vm_id: String,
        source: String,
        requested_by: String,
    ) -> Result<MutateVmResponse, BffError>;

    async fn mutate_node(
        &self,
        node_id: String,
        action: String,
        requested_by: String,
    ) -> Result<MutateNodeResponse, BffError>;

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

    async fn mutate_volume(
        &self,
        volume_id: String,
        action: String,
        force: bool,
        resize_bytes: Option<u64>,
        vm_id: Option<String>,
        requested_by: String,
    ) -> Result<MutateVolumeResponse, BffError>;

    async fn snapshot_volume(
        &self,
        volume_id: String,
        snapshot_name: String,
        requested_by: String,
    ) -> Result<MutateVolumeResponse, BffError>;

    async fn restore_volume_snapshot(
        &self,
        volume_id: String,
        snapshot_name: String,
        requested_by: String,
    ) -> Result<MutateVolumeResponse, BffError>;

    async fn delete_volume_snapshot(
        &self,
        volume_id: String,
        snapshot_name: String,
        requested_by: String,
    ) -> Result<MutateVolumeResponse, BffError>;

    async fn clone_volume(
        &self,
        source_volume_id: String,
        target_volume_id: String,
        requested_by: String,
    ) -> Result<MutateVolumeResponse, BffError>;

    /// cluster-1.0 E08: start the offline local→nfs copy.
    ///
    /// Defaults to a deterministic refusal so test doubles and alternate
    /// adapters keep compiling without silently pretending the copy started.
    async fn migrate_volume(
        &self,
        _volume_id: String,
        _target_class: String,
        _expected_generation: u64,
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
}

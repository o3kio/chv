//! Production [`HostResourceController`] implementation for the Core runtime.
//!
//! The single-effector Core runtime (M2.2a) performs every stord/nwd side
//! effect through the neutral `chv_hypervisor_api::HostResourceController`
//! trait; this module is the production adapter that speaks to the real
//! `chv-stord` / `chv-nwd` daemons.
//!
//! It also hosts [`NodeCacheAttachmentSource`], the production
//! [`ObservedAttachmentSource`] for the runtime's delete-time side-effect
//! fallback drain (#405).
//!
//! # Client connect model (Decision 3)
//! Each method connects a **fresh** `StordClient`/`NwdClient` over its socket
//! and immediately closes it when the call returns, exactly matching the
//! existing agent convention (`agent_server.rs` and `reconcile.rs` connect per
//! call every time; `Reconciler` holds socket `PathBuf`s, never persistent
//! clients). There are no persistent clients and no lazy caching.
//!
//! Construction never fails fast: a down stord/nwd is only observable at
//! `execute()` time as a failed connect, which the Core runtime maps to
//! `RuntimeFailure::RuntimeUnavailable`. That keeps the agent alive for
//! start/stop (which do not touch stord/nwd); only create/delete are affected
//! by a down provider.

use crate::cache::NodeCache;
use crate::daemon_clients::{NwdClient, StordClient};
use crate::volume_lease_client::{
    Promotion, VolumeLeaseManager, REASON_VM_DELETE, REASON_VOLUME_DELETE,
};
use async_trait::async_trait;
use chv_agent_runtime_ch::core_runtime::{
    ResizeAttachmentEvidence, VolumeGenerationOracle, VolumeInUseOracle,
};
use chv_errors::ChvError;
use chv_hypervisor_api::resources::NetworkL2Spec;
use chv_hypervisor_api::resources::ObservedAttachmentSource;
use chv_hypervisor_api::resources::ObservedVmAttachments;
use chv_hypervisor_api::resources::VmNicAttachmentRef;
use chv_hypervisor_api::resources::{
    HostResourceController, VmNicAttachResult, VolumeResizeRequest,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Production host-resource controller connecting `chv-stord` and `chv-nwd`
/// on demand, per call.
#[derive(Debug, Clone)]
pub struct AgentResourceController {
    stord_socket: PathBuf,
    nwd_socket: PathBuf,
    /// E07.3: class-`nfs` opens acquire a CP grant before stord is contacted
    /// and releases it after the session closes. `None` fails closed for
    /// `nfs` (no grant can be obtained); every other class is unaffected.
    volume_leases: Option<VolumeLeaseManager>,
}

impl AgentResourceController {
    pub fn new(stord_socket: PathBuf, nwd_socket: PathBuf) -> Self {
        Self {
            stord_socket,
            nwd_socket,
            volume_leases: None,
        }
    }

    /// Install the agent's class-`nfs` lease coordinator (E07.3). Builder
    /// shape, mirroring the other optional authorities on this controller.
    pub fn with_volume_leases(mut self, volume_leases: VolumeLeaseManager) -> Self {
        self.volume_leases = Some(volume_leases);
        self
    }

    /// Whether this controller can authorize class-`nfs` opens. Diagnostic
    /// for composition tests: an `nfs` open without it fails closed.
    pub fn has_volume_leases(&self) -> bool {
        self.volume_leases.is_some()
    }

    /// Network ids nwd currently owns in its in-memory topology table.
    ///
    /// The startup replay uses this to leave an already-owned topology alone:
    /// nwd recovers its journal before it starts serving, and re-applying a
    /// live topology from a VM definition (a snapshot taken at create time)
    /// could roll a later network CIDR/gateway change back. A failed query is
    /// not fatal for the caller; it falls back to replaying every network,
    /// which is what the pre-journal upgrade needs.
    pub async fn network_topology_ids(&self) -> Result<Vec<String>, ChvError> {
        let mut client = NwdClient::connect(&self.nwd_socket).await?;
        let response = client.list_namespace_state().await?;
        Ok(response
            .items
            .into_iter()
            .map(|item| item.network_id)
            .collect())
    }
}

#[async_trait]
impl HostResourceController for AgentResourceController {
    async fn provision_volume(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: HashMap<String, String>,
        size_bytes: u64,
        operation_id: Option<&str>,
    ) -> Result<chv_hypervisor_api::resources::ProvisionedVolume, ChvError> {
        validate_provision_volume_request(
            volume_id,
            backend_class,
            locator,
            &options,
            size_bytes,
            operation_id,
        )?;
        let mut client = StordClient::connect(&self.stord_socket).await?;
        client
            .create_volume(
                volume_id,
                backend_class,
                locator,
                options,
                size_bytes,
                operation_id,
            )
            .await
    }

    async fn resize_volume(&self, request: VolumeResizeRequest) -> Result<(), ChvError> {
        validate_resize_volume_request(&request)?;
        let mut client = StordClient::connect(&self.stord_socket).await?;
        client.resize_volume_scoped(&request).await
    }

    async fn open_volume(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        read_only: bool,
        options: HashMap<String, String>,
        operation_id: Option<&str>,
    ) -> Result<(String, String, String), ChvError> {
        let lease = match &self.volume_leases {
            Some(manager) => {
                // The `read_only` intent rides the trait so this seam can
                // refuse a read-only `nfs` disk before the CP is contacted:
                // v1 has no shared-reader authority, and acquiring here
                // would take (and fence) the writer's write lease.
                manager
                    .grant_for_open_with_options(
                        volume_id,
                        backend_class,
                        locator,
                        &options,
                        operation_id.unwrap_or(""),
                        read_only,
                    )
                    .await?
            }
            None if backend_class == "nfs" => {
                return Err(chv_errors::ChvError::ControlPlaneUnavailable {
                    reason:
                        "class nfs open requires a volume lease authority, and none is configured"
                            .to_string(),
                });
            }
            None => None,
        };
        let mut client = match StordClient::connect(&self.stord_socket).await {
            Ok(client) => client,
            Err(error) => {
                if let Some(manager) = &self.volume_leases {
                    let _ = manager.release(volume_id, REASON_VM_DELETE).await;
                }
                return Err(error);
            }
        };
        match client
            .open_volume_with_options(
                volume_id,
                backend_class,
                locator,
                options,
                lease,
                false,
                operation_id,
            )
            .await
        {
            Ok(opened) => Ok(opened),
            Err(error) => {
                // The grant committed but the handle never existed.
                if let Some(manager) = &self.volume_leases {
                    if let Err(release_error) = manager.release(volume_id, REASON_VM_DELETE).await {
                        tracing::warn!(
                            volume_id,
                            error = %release_error,
                            "volume lease release after a failed open also failed"
                        );
                    }
                }
                Err(error)
            }
        }
    }

    async fn open_volume_with_attachment(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        read_only: bool,
        options: HashMap<String, String>,
        operation_id: Option<&str>,
        attachment_id: Option<&str>,
    ) -> Result<(String, String, String), ChvError> {
        let lease = match &self.volume_leases {
            Some(manager) => {
                manager
                    .grant_for_open_with_options(
                        volume_id,
                        backend_class,
                        locator,
                        &options,
                        operation_id.unwrap_or(""),
                        read_only,
                    )
                    .await?
            }
            None if backend_class == "nfs" => {
                return Err(chv_errors::ChvError::ControlPlaneUnavailable {
                    reason:
                        "class nfs open requires a volume lease authority, and none is configured"
                            .to_string(),
                });
            }
            None => None,
        };
        let mut client = match StordClient::connect(&self.stord_socket).await {
            Ok(client) => client,
            Err(error) => {
                if let Some(manager) = &self.volume_leases {
                    let _ = manager.release(volume_id, REASON_VM_DELETE).await;
                }
                return Err(error);
            }
        };
        match client
            .open_volume_with_options_and_attachment(
                volume_id,
                backend_class,
                locator,
                options,
                lease,
                false,
                operation_id,
                attachment_id,
            )
            .await
        {
            Ok(opened) => Ok(opened),
            Err(error) => {
                if let Some(manager) = &self.volume_leases {
                    if let Err(release_error) = manager.release(volume_id, REASON_VM_DELETE).await {
                        tracing::warn!(
                            volume_id,
                            error = %release_error,
                            "volume lease release after a failed open also failed"
                        );
                    }
                }
                Err(error)
            }
        }
    }

    async fn open_volume_standby(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: HashMap<String, String>,
        operation_id: Option<&str>,
    ) -> Result<(String, String, String), ChvError> {
        let operation_id = operation_id
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| ChvError::Precondition {
                code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                reason: format!(
                    "standby open for volume {volume_id} requires a non-empty operation id"
                ),
            })?;
        if backend_class != "nfs" {
            return Err(ChvError::Precondition {
                code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                reason: format!(
                    "standby open for volume {volume_id} requires backend class nfs, got {backend_class:?}"
                ),
            });
        }
        let manager = self
            .volume_leases
            .as_ref()
            .ok_or_else(|| ChvError::Precondition {
                code: "MIGRATION_LEASE_CONFLICT".to_string(),
                reason: format!(
                "standby open for volume {volume_id} requires a configured volume lease authority"
            ),
            })?;
        // Verify/acquire the destination's non-writable handoff ticket and
        // reserve this attempt's local standby-open reference atomically. This
        // returns no write grant; presenting one here would fence the live
        // source at E. The reservation means a failed duplicate open can only
        // release its own reference and can never decrement/release another
        // live standby open's prepared ticket.
        if let Err(error) = manager
            .reserve_handoff_prepare_with_options(
                volume_id,
                backend_class,
                locator,
                &options,
                operation_id,
            )
            .await
        {
            return Err(ChvError::Precondition {
                code: "MIGRATION_LEASE_CONFLICT".to_string(),
                reason: format!(
                    "standby ticket verification failed for volume {volume_id}: {error}"
                ),
            });
        }
        let mut client = match StordClient::connect(&self.stord_socket).await {
            Ok(client) => client,
            Err(error) => {
                // Drop this attempt's reserved reference. If another live
                // standby open exists it remains counted and keeps the ticket.
                if let Err(release_error) = manager.release(volume_id, REASON_VM_DELETE).await {
                    tracing::warn!(
                        volume_id,
                        error = %release_error,
                        "standby ticket release after stord connect failure also failed"
                    );
                }
                return Err(error);
            }
        };
        match client
            .open_volume_with_options(
                volume_id,
                backend_class,
                locator,
                options,
                None,
                true,
                Some(operation_id),
            )
            .await
        {
            Ok(opened) => {
                // The reservation taken at acquisition becomes the live
                // standby open reference; do not count it a second time.
                Ok(opened)
            }
            Err(error) => {
                // No standby handle exists: drop only this attempt's reserved
                // reference. When no other open remains this releases the
                // prepared ticket (and never touches the source's E witness).
                if let Err(release_error) = manager.release(volume_id, REASON_VM_DELETE).await {
                    tracing::warn!(
                        volume_id,
                        error = %release_error,
                        "standby ticket release after failed open also failed"
                    );
                }
                Err(error)
            }
        }
    }

    async fn promote_standby_volume(
        &self,
        volume_id: &str,
        operation_id: Option<&str>,
    ) -> Result<bool, ChvError> {
        let operation_id = operation_id
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| ChvError::Precondition {
                code: "MIGRATION_ACTIVATION_FAILED".to_string(),
                reason: format!(
                    "standby activation observation for volume {volume_id} requires an operation id"
                ),
            })?;
        let manager = self.volume_leases.as_ref().ok_or_else(|| ChvError::Precondition {
            code: "MIGRATION_ACTIVATION_FAILED".to_string(),
            reason: format!(
                "standby activation observation for volume {volume_id} requires a configured volume lease authority"
            ),
        })?;
        match manager
            .promote_or_verify_prepared(volume_id, operation_id)
            .await?
        {
            Promotion::Promoted => Ok(true),
            Promotion::StillPrepared => Ok(false),
        }
    }

    async fn confirm_promoted_standby_volume(
        &self,
        volume_id: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let operation_id = operation_id
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| ChvError::Precondition {
                code: "MIGRATION_ACTIVATION_FAILED".to_string(),
                reason: format!(
                    "promoted standby witness confirmation for volume {volume_id} requires a non-empty operation id"
                ),
            })?;
        let manager = self.volume_leases.as_ref().ok_or_else(|| ChvError::Precondition {
            code: "MIGRATION_ACTIVATION_FAILED".to_string(),
            reason: format!(
                "promoted standby witness confirmation for volume {volume_id} requires a configured volume lease authority"
            ),
        })?;
        let promoted = manager.resolve_promoted_standby_open(volume_id).await?;
        let mut client = StordClient::connect(&self.stord_socket).await?;
        // Normal lease-bearing open presenting the exact promoted grant. The
        // standby session/grant is deliberately NOT closed or released first:
        // stord rewrites the witness E -> E+1 and replays the existing session
        // idempotently for the same epoch/operation. On failure the promoted
        // authority is retained (never rolled back after activation).
        client
            .open_volume_with_options(
                &promoted.volume_id,
                &promoted.backend_class,
                &promoted.locator,
                promoted.options,
                Some(promoted.lease),
                false,
                Some(operation_id),
            )
            .await?;
        Ok(())
    }

    async fn retire_migration_source_volumes(
        &self,
        vm_id: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        const REASON: &str = "migration_source_handoff";
        let operation_id = operation_id
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| ChvError::Precondition {
                code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                reason: format!(
                    "source migration volume retirement for vm {vm_id} requires a non-empty operation id"
                ),
            })?;
        let projection_volumes = match &self.volume_leases {
            Some(manager) => manager.attached_volume_ids(vm_id).await,
            None => Vec::new(),
        };
        let mut candidates = projection_volumes.clone();
        if let Some(manager) = &self.volume_leases {
            // Include any volume ids left pending by a prior incomplete
            // retirement so detached sessions that already lost their source
            // vm_id can still be matched and closed.
            for volume_id in manager.pending_source_retirement_volumes(vm_id).await {
                if !candidates.contains(&volume_id) {
                    candidates.push(volume_id);
                }
            }
        }
        // Mark durable projection hints first so any later failure cannot make
        // renewal/enforcement act on the stale source epoch. Persist the
        // pending retirement record before contacting stord so a failed or
        // interrupted cleanup remains retryable.
        if let Some(manager) = &self.volume_leases {
            if !projection_volumes.is_empty() {
                manager
                    .mark_handed_off_with_volumes(vm_id, &projection_volumes)
                    .await;
            }
            if !candidates.is_empty() {
                manager
                    .record_pending_source_retirement(vm_id, operation_id, &candidates)
                    .await;
            }
        }
        let mut client = match StordClient::connect(&self.stord_socket).await {
            Ok(client) => client,
            Err(error) => {
                if let Some(manager) = &self.volume_leases {
                    manager
                        .forget_handed_off_hints(&projection_volumes, REASON)
                        .await;
                }
                return Err(error);
            }
        };
        let sessions = match client.list_volume_sessions().await {
            Ok(sessions) => sessions,
            Err(error) => {
                if let Some(manager) = &self.volume_leases {
                    manager
                        .forget_handed_off_hints(&projection_volumes, REASON)
                        .await;
                }
                return Err(error);
            }
        };
        for session in &sessions {
            if session.vm_id == vm_id
                && !session.volume_id.is_empty()
                && !candidates.contains(&session.volume_id)
            {
                candidates.push(session.volume_id.clone());
            }
        }
        if let Some(manager) = &self.volume_leases {
            // Persist the complete candidate set (including session-only
            // volumes only discoverable from stord) before any detach/close.
            if !candidates.is_empty() {
                manager
                    .record_pending_source_retirement(vm_id, operation_id, &candidates)
                    .await;
            }
            manager
                .mark_handed_off_with_volumes(vm_id, &candidates)
                .await;
            manager.forget_handed_off_hints(&candidates, REASON).await;
        }
        // Detach and non-releasing-close only this source VM's local stord
        // handles (plus already-detached candidate rows from an interrupted
        // prior attempt). The stord close path never releases CP/witness
        // authority, and the manager is deliberately not called with release.
        let mut first_error: Option<ChvError> = None;
        for session in &sessions {
            if session.attachment_handle.is_empty() {
                continue;
            }
            let attached_to_source = session.vm_id == vm_id;
            let detached_candidate = session.vm_id.is_empty()
                && session.runtime_status.eq_ignore_ascii_case("detached")
                && candidates.iter().any(|id| id == &session.volume_id);
            if !attached_to_source && !detached_candidate {
                continue;
            }
            if attached_to_source {
                if let Err(error) = client
                    .detach_volume_from_vm(&session.volume_id, vm_id, false, Some(operation_id))
                    .await
                {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                    continue;
                }
            }
            if let Err(error) = client
                .close_volume(
                    &session.volume_id,
                    &session.attachment_handle,
                    Some(operation_id),
                )
                .await
            {
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => {
                if let Some(manager) = &self.volume_leases {
                    manager.clear_pending_source_retirement(vm_id).await;
                }
                Ok(())
            }
        }
    }

    async fn attach_volume_to_vm(
        &self,
        volume_id: &str,
        vm_id: &str,
        attachment_handle: &str,
        operation_id: Option<&str>,
    ) -> Result<(String, String), ChvError> {
        let mut client = StordClient::connect(&self.stord_socket).await?;
        let attached = client
            .attach_volume_to_vm(volume_id, vm_id, attachment_handle, operation_id)
            .await?;
        if let Some(manager) = &self.volume_leases {
            manager.mark_attached(volume_id, vm_id);
        }
        Ok(attached)
    }

    async fn detach_volume_from_vm(
        &self,
        volume_id: &str,
        vm_id: &str,
        force: bool,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let mut client = StordClient::connect(&self.stord_socket).await?;
        client
            .detach_volume_from_vm(volume_id, vm_id, force, operation_id)
            .await?;
        if let Some(manager) = &self.volume_leases {
            manager.mark_detached(volume_id, vm_id);
        }
        Ok(())
    }

    async fn close_volume(
        &self,
        volume_id: &str,
        attachment_handle: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let mut client = StordClient::connect(&self.stord_socket).await?;
        client
            .close_volume(volume_id, attachment_handle, operation_id)
            .await?;
        // E07.3: the session is closed, so this node's write authority ends.
        // Release the CP row first and the witness second; a release failure
        // says so but never makes the close fail (the safe direction is a
        // still-leased volume, not a resurrected writer).
        if let Some(manager) = &self.volume_leases {
            if let Err(error) = manager.release(volume_id, REASON_VM_DELETE).await {
                tracing::warn!(
                    volume_id,
                    error = %error,
                    "volume lease release after close failed; the volume may stay leased"
                );
            }
        }
        Ok(())
    }

    async fn close_detached_volume_sessions(
        &self,
        volume_id: &str,
        operation_id: Option<&str>,
    ) -> Result<usize, ChvError> {
        let mut client = StordClient::connect(&self.stord_socket).await?;
        let closed = client
            .close_detached_volume_sessions(volume_id, operation_id)
            .await?;
        // E07.3: the delete path closes detached sessions here instead of
        // the single-handle `close_volume`. Only release when a session was
        // actually closed: zero closed rows can mean a live attachment is
        // still using the volume, whose authority must survive.
        if closed > 0 {
            if let Some(manager) = &self.volume_leases {
                if let Err(error) = manager.release(volume_id, REASON_VM_DELETE).await {
                    tracing::warn!(
                        volume_id,
                        error = %error,
                        "volume lease release after detached-session close failed; the volume may stay leased"
                    );
                }
            }
        }
        Ok(closed)
    }

    async fn destroy_volume(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: HashMap<String, String>,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        validate_destroy_volume_request(volume_id, backend_class, locator, &options)?;
        let mut client = StordClient::connect(&self.stord_socket).await?;
        // Close every unattached session row (both `open` and `detached`) so
        // stord's destroy session guard only sees a genuinely attached or
        // concurrently re-attached session. `close_unattached_volume_sessions`
        // leaves non-empty-vm_id rows untouched; stord then refuses the
        // destroy with VOLUME_IN_USE if any such row (or a concurrent attach)
        // remains.
        let _closed = client
            .close_unattached_volume_sessions(volume_id, operation_id)
            .await?;
        // E07.3 + contract section 4 rule 10: authority must be released and
        // confirmed absent before the backing artifact is unlinked. Release
        // failures stay retryable and never proceed to destroy.
        if let Some(manager) = &self.volume_leases {
            manager.release(volume_id, REASON_VOLUME_DELETE).await?;
            if manager.has_live_open(volume_id) {
                return Err(ChvError::VolumeInUse {
                    volume_id: volume_id.to_string(),
                    reason: "a local live open remains after lease release; refusing to destroy"
                        .to_string(),
                });
            }
            if let Some(epoch) = manager.cached_epoch(volume_id).await {
                return Err(ChvError::VolumeInUse {
                    volume_id: volume_id.to_string(),
                    reason: format!(
                        "cached lease authority for epoch {epoch} remains after release; refusing to destroy"
                    ),
                });
            }
        }
        client
            .destroy_volume(volume_id, backend_class, locator, options, operation_id)
            .await
    }

    async fn prepare_volume_snapshot(
        &self,
        volume_id: &str,
        snapshot_name: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let mut client = StordClient::connect(&self.stord_socket).await?;
        client
            .prepare_snapshot_checked(volume_id, snapshot_name, operation_id)
            .await
    }

    async fn delete_volume_snapshot(
        &self,
        volume_id: &str,
        snapshot_name: &str,
        operation_id: Option<&str>,
        expected_generation: Option<u64>,
    ) -> Result<(), ChvError> {
        if !chv_common::is_safe_id(volume_id) {
            return Err(ChvError::InvalidArgument {
                field: "volume_id".to_string(),
                reason: format!(
                    "'{volume_id}' is not a safe volume id (must be a single path component)"
                ),
            });
        }
        if !chv_common::is_safe_id(snapshot_name) {
            return Err(ChvError::InvalidArgument {
                field: "snapshot_name".to_string(),
                reason: format!(
                    "'{snapshot_name}' is not a safe snapshot name (must be a single path component)"
                ),
            });
        }
        // Snapshot deletion must never probe cleanliness by releasing (or
        // otherwise mutating) the volume lease. Refuse if this process still
        // has a live open or any cached lease authority; the control plane's
        // dispatch fencing covers the durable lease row.
        if let Some(manager) = &self.volume_leases {
            if manager.has_live_open(volume_id) {
                return Err(ChvError::VolumeInUse {
                    volume_id: volume_id.to_string(),
                    reason: "a local live open remains; refusing to delete the snapshot"
                        .to_string(),
                });
            }
            if let Some(epoch) = manager.cached_epoch(volume_id).await {
                return Err(ChvError::VolumeInUse {
                    volume_id: volume_id.to_string(),
                    reason: format!(
                        "cached lease authority for epoch {epoch} remains; refusing to delete the snapshot"
                    ),
                });
            }
        }
        let mut client = StordClient::connect(&self.stord_socket).await?;
        // One Core-only stord call owns the atomic detached check, the
        // operation-scoped idempotency record, and the delete. A separate
        // stat-then-delete sequence would reopen the attach race, and a
        // replay after a lost response must reach stord's tombstone instead
        // of being turned into a misleading terminal NotFound here.
        let operation_id = operation_id.ok_or_else(|| ChvError::InvalidArgument {
            field: "operation_id".to_string(),
            reason: "Core snapshot deletion requires an operation id".to_string(),
        })?;
        let expected_generation = expected_generation
            .filter(|generation| *generation > 0)
            .ok_or_else(|| ChvError::InvalidArgument {
                field: "expected_generation".to_string(),
                reason: "Core snapshot deletion requires a positive expected_generation"
                    .to_string(),
            })?;
        client
            .delete_snapshot_core(volume_id, snapshot_name, operation_id, expected_generation)
            .await
    }

    async fn restore_volume_snapshot(
        &self,
        volume_id: &str,
        snapshot_name: &str,
        operation_id: Option<&str>,
        expected_generation: Option<u64>,
    ) -> Result<(), ChvError> {
        validate_restore_volume_snapshot_request(
            volume_id,
            snapshot_name,
            operation_id,
            expected_generation,
        )?;
        // Restore must never probe cleanliness by releasing (or otherwise
        // mutating) the volume lease. Refuse if this process still has a live
        // open or any cached lease authority; the control plane's dispatch
        // fencing covers the durable lease row.
        if let Some(manager) = &self.volume_leases {
            if manager.has_live_open(volume_id) {
                return Err(ChvError::VolumeInUse {
                    volume_id: volume_id.to_string(),
                    reason: "a local live open remains; refusing to restore the snapshot"
                        .to_string(),
                });
            }
            if let Some(epoch) = manager.cached_epoch(volume_id).await {
                return Err(ChvError::VolumeInUse {
                    volume_id: volume_id.to_string(),
                    reason: format!(
                        "cached lease authority for epoch {epoch} remains; refusing to restore the snapshot"
                    ),
                });
            }
        }
        let mut client = StordClient::connect(&self.stord_socket).await?;
        // One Core-only stord call owns the atomic detached check, the
        // operation-scoped restore claim, snapshot identity verification, and
        // the verified copy. A separate stat-then-restore sequence would
        // reopen the attach/identity race.
        let operation_id = operation_id.ok_or_else(|| ChvError::InvalidArgument {
            field: "operation_id".to_string(),
            reason: "Core snapshot restore requires an operation id".to_string(),
        })?;
        let expected_generation = expected_generation
            .filter(|generation| *generation > 0)
            .ok_or_else(|| ChvError::InvalidArgument {
                field: "expected_generation".to_string(),
                reason: "Core snapshot restore requires a positive expected_generation".to_string(),
            })?;
        client
            .restore_snapshot_core(volume_id, snapshot_name, operation_id, expected_generation)
            .await
    }

    async fn prepare_volume_clone(
        &self,
        source_volume_id: &str,
        clone_name: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let mut client = StordClient::connect(&self.stord_socket).await?;
        client
            .prepare_clone_checked(source_volume_id, clone_name, operation_id)
            .await
    }

    async fn ensure_network_topology(
        &self,
        network_id: &str,
        bridge_name: &str,
        subnet_cidr: &str,
        gateway_ip: &str,
        l2: Option<&NetworkL2Spec>,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let mut client = NwdClient::connect(&self.nwd_socket).await?;
        client
            .ensure_network_topology(
                network_id,
                bridge_name,
                subnet_cidr,
                gateway_ip,
                l2,
                operation_id,
            )
            .await
    }

    async fn set_firewall_policy(
        &self,
        network_id: &str,
        policy_version: &str,
        policy_json: &[u8],
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let mut client = NwdClient::connect(&self.nwd_socket).await?;
        client
            .set_firewall_policy(
                network_id,
                policy_version,
                policy_json.to_vec(),
                operation_id,
            )
            .await
    }

    async fn delete_network_topology(
        &self,
        network_id: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let mut client = NwdClient::connect(&self.nwd_socket).await?;
        client
            .delete_network_topology(network_id, operation_id)
            .await
    }

    async fn attach_vm_nic(
        &self,
        nic_id: &str,
        vm_id: &str,
        network_id: &str,
        mac_address: &str,
        ip_address: &str,
        multi_queue: bool,
        operation_id: Option<&str>,
    ) -> Result<VmNicAttachResult, ChvError> {
        let mut client = NwdClient::connect(&self.nwd_socket).await?;
        client
            .attach_vm_nic(
                nic_id,
                vm_id,
                network_id,
                mac_address,
                ip_address,
                "",
                multi_queue,
                operation_id,
            )
            .await
    }

    async fn attach_vm_nic_replacing(
        &self,
        nic_id: &str,
        vm_id: &str,
        network_id: &str,
        mac_address: &str,
        ip_address: &str,
        replace_mac_address: &str,
        multi_queue: bool,
        operation_id: Option<&str>,
    ) -> Result<VmNicAttachResult, ChvError> {
        let mut client = NwdClient::connect(&self.nwd_socket).await?;
        client
            .attach_vm_nic(
                nic_id,
                vm_id,
                network_id,
                mac_address,
                ip_address,
                replace_mac_address,
                multi_queue,
                operation_id,
            )
            .await
    }

    async fn detach_vm_nic(
        &self,
        nic_id: &str,
        vm_id: &str,
        network_id: &str,
        mac_address: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let mut client = NwdClient::connect(&self.nwd_socket).await?;
        // #792: the guest MAC is threaded so nwd can release exactly this
        // NIC's DHCP reservation. An empty MAC (a source that predates the
        // field) is an explicit no-op in nwd, never a failed detach.
        client
            .detach_vm_nic(nic_id, vm_id, network_id, mac_address, operation_id)
            .await
    }

    async fn rollback_vm_nic_attach(
        &self,
        nic_id: &str,
        vm_id: &str,
        network_id: &str,
        mac_address: &str,
        tap_created: bool,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let mut client = NwdClient::connect(&self.nwd_socket).await?;
        if tap_created {
            client
                .detach_vm_nic(nic_id, vm_id, network_id, mac_address, operation_id)
                .await
        } else {
            client
                .detach_vm_nic_preserving_tap(nic_id, vm_id, network_id, mac_address, operation_id)
                .await
        }
    }
}

/// Production [`ObservedAttachmentSource`] for the Core runtime's
/// delete-time side-effect fallback drain (#405): the NodeCache
/// compatibility projection, shared with the agent server and the
/// `ProjectingCoreRuntime` wrapper.
///
/// Why the cache is a sound fallback source: in core-managed mode its VM
/// axis is a projection of the durable Core store — the startup rebuild
/// (`NodeCache::rebuild_from_core`) re-seeds `vm_fragments` and
/// `vm_attachments` from the authority's VM list BEFORE the executor
/// starts, so a VM created before an agent restart still has its
/// attachments recorded here even though the runtime's in-memory handle
/// map died with the process.
///
/// Derivation mirrors the agent-server legacy delete cleanup
/// (`reconcile.rs::cleanup_vm_resources`) so the two authorities cannot
/// diverge on the same data: the observed `vm_attachments` axis wins; a
/// missing observation falls back to deriving volume ids and
/// `{vm_id}-{network_id}` nic ids from the projected `vm_fragments`
/// spec; stord attachment handles ride `volume_handles` when recorded
/// (legacy-mode RPCs record them; the Core create path does not). When a
/// handle is absent the fallback drain detaches by `(volume, vm)` and then
/// closes every session stord marks `detached` (#711), so the
/// detach-then-close pair runs on the post-restart path too instead of
/// leaking an open session.
///
/// Read-only by contract: nothing is removed here. The delete's own
/// projection (`ProjectingCoreRuntime` → `remove_vm_state`) owns cache
/// mutation, so a FAILED delete can retry the fallback drain
/// idempotently against the same observed state.
pub struct NodeCacheAttachmentSource {
    cache: Arc<tokio::sync::Mutex<NodeCache>>,
    /// Optional runtime root used to resolve the authoritative persisted nwd
    /// port id from `vm-config.json` / `network-attachments.json` before the
    /// delete's adapter removes those artifacts. Without it (unit/mock
    /// compositions with no durable artifacts) the cache's encoded ids are
    /// used directly.
    runtime_dir: Option<PathBuf>,
}

impl NodeCacheAttachmentSource {
    pub fn new(cache: Arc<tokio::sync::Mutex<NodeCache>>) -> Self {
        Self {
            cache,
            runtime_dir: None,
        }
    }

    pub fn with_runtime_dir(mut self, runtime_dir: PathBuf) -> Self {
        self.runtime_dir = Some(runtime_dir);
        self
    }
}

/// Resolve cached observed NICs to the authoritative nwd port id.
///
/// #1252a: create/attach hand nwd the encoded `<attachment_id>::<network_ref>`
/// id while pre-#1252a artifacts may still use a bare or id-less legacy id.
/// When a runtime root is available and durable VM artifacts exist, the
/// persisted payload/sidecar is authoritative and ambiguity fails closed.
/// With no runtime root or no persisted artifacts (mock/unit compositions),
/// the cached id is already the encoded port id for newly projected VMs and
/// is preserved as-is.
pub(crate) fn resolve_observed_nic_identities(
    vm_id: &str,
    runtime_dir: Option<&Path>,
    nics: Vec<VmNicAttachmentRef>,
) -> Result<Vec<VmNicAttachmentRef>, ChvError> {
    let mut resolved = Vec::with_capacity(nics.len());
    for mut nic in nics {
        let attachment_id = match chv_agent_runtime_ch::process::decode_network_port_id(&nic.nic_id)
        {
            Some((attachment_id, encoded_network)) => {
                if encoded_network != nic.network_id {
                    return Err(ChvError::Conflict {
                        resource: "network_attachment".to_string(),
                        id: format!(
                            "{}: cached port id {:?} carries network {:?} but attachment names {:?}",
                            nic.nic_id, nic.nic_id, encoded_network, nic.network_id
                        ),
                    });
                }
                attachment_id.to_string()
            }
            None if nic.nic_id.is_empty() || nic.nic_id.contains(':') => {
                return Err(ChvError::Conflict {
                    resource: "network_attachment".to_string(),
                    id: format!(
                        "{}: cached port id {:?} is empty or colon-ambiguous",
                        nic.nic_id, nic.nic_id
                    ),
                });
            }
            None => nic.nic_id.clone(),
        };
        if let Some(runtime_dir) = runtime_dir {
            let vm_dir = chv_hypervisor_api::resources::vm_runtime_dir(runtime_dir, vm_id);
            let artifacts_present = chv_hypervisor_api::resources::vm_config_file(&vm_dir)
                .is_file()
                || vm_dir
                    .join(chv_agent_runtime_ch::process::VM_NETWORK_METADATA_FILE_NAME)
                    .is_file();
            match chv_agent_runtime_ch::process::resolve_persisted_network_port_identity(
                vm_id,
                &vm_dir,
                &attachment_id,
                &nic.network_id,
                &nic.mac_address,
            )? {
                Some(identity) => nic.nic_id = identity.port_id().to_string(),
                None if artifacts_present => {
                    return Err(ChvError::Conflict {
                        resource: "network_attachment".to_string(),
                        id: format!(
                            "{}: durable vm artifacts exist but contain no identity evidence for attachment {:?} on network {:?}",
                            attachment_id, attachment_id, nic.network_id
                        ),
                    });
                }
                None => {}
            }
        }
        resolved.push(nic);
    }
    Ok(resolved)
}

#[async_trait]
impl ObservedAttachmentSource for NodeCacheAttachmentSource {
    async fn observed_attachments(&self, vm_id: &str) -> Result<ObservedVmAttachments, ChvError> {
        let cache = self.cache.lock().await;
        // Observed attachment axis first; the projected spec fragment is
        // the fallback (same precedence as cleanup_vm_resources).
        let derived_nics = || {
            cache
                .vm_fragments
                .get(vm_id)
                .and_then(|fragment| std::str::from_utf8(&fragment.spec_json).ok())
                .and_then(|raw| crate::spec::VmSpec::from_json(raw).ok())
                .map(|spec| {
                    // Mirror the live projection: explicit Core attachments
                    // carry the same encoded `<attachment_id>::<network_ref>`
                    // port id that create/attach gave nwd. Pre-B1 fragments
                    // without an explicit attachment id keep the legacy bare
                    // `{vm_id}-{network_id}` convention they persisted with.
                    spec.nics
                        .into_iter()
                        .map(|nic| match nic.attachment_id {
                            Some(attachment_id) => VmNicAttachmentRef {
                                nic_id: chv_agent_runtime_ch::process::network_port_id(
                                    &attachment_id,
                                    &nic.network_id,
                                ),
                                network_id: nic.network_id,
                                mac_address: nic.mac_address,
                            },
                            None => VmNicAttachmentRef {
                                nic_id: cellhv_nodecache_migration::legacy_network_attachment_id(
                                    vm_id,
                                    &nic.network_id,
                                ),
                                network_id: nic.network_id,
                                mac_address: nic.mac_address,
                            },
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        let (volume_ids, raw_nics): (Vec<String>, Vec<VmNicAttachmentRef>) =
            match cache.vm_attachment_state(vm_id) {
                Some(state) => {
                    // #792: prefer the MAC the attachment recorded; a cache
                    // written before the field existed backfills from the
                    // projected spec for the same nic id.
                    let derived = derived_nics();
                    let nics = state
                        .nics
                        .iter()
                        .map(|nic| {
                            let mac_address = if nic.mac_address.is_empty() {
                                derived
                                    .iter()
                                    .find(|d| {
                                        d.nic_id == nic.nic_id
                                            || crate::cache::nic_ids_same_attachment(
                                                &d.nic_id,
                                                &nic.nic_id,
                                            )
                                    })
                                    .map(|d| d.mac_address.clone())
                                    .unwrap_or_default()
                            } else {
                                nic.mac_address.clone()
                            };
                            VmNicAttachmentRef {
                                nic_id: nic.nic_id.clone(),
                                network_id: nic.network_id.clone(),
                                mac_address,
                            }
                        })
                        .collect();
                    (state.volume_ids.clone(), nics)
                }
                None => {
                    let volume_ids = cache
                        .vm_fragments
                        .get(vm_id)
                        .and_then(|fragment| std::str::from_utf8(&fragment.spec_json).ok())
                        .and_then(|raw| crate::spec::VmSpec::from_json(raw).ok())
                        .map(|spec| spec.disks.into_iter().map(|disk| disk.volume_id).collect())
                        .unwrap_or_default();
                    (volume_ids, derived_nics())
                }
            };
        let volumes = volume_ids
            .into_iter()
            .map(|volume_id| {
                let handle = cache.volume_handles.get(&volume_id).cloned();
                (volume_id, handle)
            })
            .collect();
        drop(cache);

        let nics = resolve_observed_nic_identities(vm_id, self.runtime_dir.as_deref(), raw_nics)?;
        Ok(ObservedVmAttachments { volumes, nics })
    }
}

/// E04 M2: production [`VolumeInUseOracle`] over the NodeCache projection.
///
/// The cache's VM axis is re-seeded from the Core store before the executor
/// starts and updated by the Succeeded-outcome projection, so "attached to a
/// live VM" is a durable answer rather than in-memory executor state. A VM
/// counts as live when its desired-state fragment says `Running` or `Paused`
/// (a paused VMM still holds its disk open and may resume concurrently; only a
/// stopped/stopping VM is safe to copy). An attachment recorded either in the
/// observed attachment axis or in the projected disk spec counts, so a lagging
/// projection cannot make a live disk look detached.
pub struct NodeCacheVolumeInUse {
    cache: Arc<tokio::sync::Mutex<NodeCache>>,
}

impl NodeCacheVolumeInUse {
    pub fn new(cache: Arc<tokio::sync::Mutex<NodeCache>>) -> Self {
        Self { cache }
    }
}

#[async_trait]
impl VolumeInUseOracle for NodeCacheVolumeInUse {
    async fn running_attachment(&self, volume_id: &str) -> Option<String> {
        let cache = self.cache.lock().await;
        for (vm_id, fragment) in &cache.vm_fragments {
            let Some(spec) = std::str::from_utf8(&fragment.spec_json)
                .ok()
                .and_then(|raw| crate::spec::VmSpec::from_json(raw).ok())
            else {
                // A fragment we cannot parse is not proof the disk is idle;
                // fail closed for the volume rather than copying it.
                if cache
                    .vm_attachment_state(vm_id)
                    .map(|state| state.volume_ids.iter().any(|id| id == volume_id))
                    .unwrap_or(false)
                {
                    return Some(vm_id.clone());
                }
                continue;
            };
            if !spec.desired_state.eq_ignore_ascii_case("running")
                && !spec.desired_state.eq_ignore_ascii_case("paused")
            {
                continue;
            }
            let observed = cache
                .vm_attachment_state(vm_id)
                .map(|state| state.volume_ids.iter().any(|id| id == volume_id))
                .unwrap_or(false);
            let projected = spec.disks.iter().any(|disk| disk.volume_id == volume_id);
            if observed || projected {
                return Some(vm_id.clone());
            }
        }
        None
    }

    async fn any_attachment(&self, volume_id: &str) -> Option<String> {
        let cache = self.cache.lock().await;
        // Observed attachment axis first: any VM referencing the volume —
        // regardless of power state — blocks deletion.
        for (vm_id, state) in &cache.vm_attachments {
            if state.volume_ids.iter().any(|id| id == volume_id) {
                return Some(vm_id.clone());
            }
        }
        // Projected disk specs: an attachment may be recorded only in the
        // VM fragment (a lagging observation). Any desired power state blocks.
        for (vm_id, fragment) in &cache.vm_fragments {
            let Some(spec) = std::str::from_utf8(&fragment.spec_json)
                .ok()
                .and_then(|raw| crate::spec::VmSpec::from_json(raw).ok())
            else {
                // Unparseable fragment: we cannot prove this volume is not a
                // disk in it. Fail closed for deletion.
                return Some(format!("{vm_id}:unparseable-fragment"));
            };
            if spec.disks.iter().any(|disk| disk.volume_id == volume_id) {
                return Some(vm_id.clone());
            }
        }
        // A cached live handle is also evidence of an open session.
        if cache.volume_handles.contains_key(volume_id) {
            return Some("<cached-volume-handle>".to_string());
        }
        None
    }

    async fn resize_attachment(&self, volume_id: &str) -> ResizeAttachmentEvidence {
        let cache = self.cache.lock().await;
        // A cached/resident handle is an active session and always refuses.
        if cache.volume_handles.contains_key(volume_id) {
            return ResizeAttachmentEvidence::ActiveHandle {
                owner: "<cached-volume-handle>".to_string(),
            };
        }
        let mut owners = std::collections::BTreeSet::new();
        for (vm_id, state) in &cache.vm_attachments {
            if state.volume_ids.iter().any(|id| id == volume_id) {
                owners.insert(vm_id.clone());
            }
        }
        for (vm_id, fragment) in &cache.vm_fragments {
            let Some(spec) = std::str::from_utf8(&fragment.spec_json)
                .ok()
                .and_then(|raw| crate::spec::VmSpec::from_json(raw).ok())
            else {
                return ResizeAttachmentEvidence::Ambiguous {
                    reason: format!(
                        "VM fragment {vm_id} could not be parsed; attachment ownership is unverifiable"
                    ),
                };
            };
            if spec.disks.iter().any(|disk| disk.volume_id == volume_id) {
                owners.insert(vm_id.clone());
            }
        }
        if owners.len() > 1 {
            return ResizeAttachmentEvidence::Ambiguous {
                reason: format!(
                    "volume {volume_id} has multiple projected attachment owners: {}",
                    owners.into_iter().collect::<Vec<_>>().join(", ")
                ),
            };
        }
        let Some(vm_id) = owners.into_iter().next() else {
            return ResizeAttachmentEvidence::Detached;
        };
        let evidence = cache.vm_power_state_evidence(&vm_id);
        let spec_desired = cache.vm_fragments.get(&vm_id).and_then(|fragment| {
            std::str::from_utf8(&fragment.spec_json)
                .ok()
                .and_then(|raw| crate::spec::VmSpec::from_json(raw).ok())
                .map(|spec| spec.desired_state)
        });
        let desired_power_state = evidence
            .map(|state| state.desired_power_state.trim().to_ascii_lowercase())
            .filter(|state| !state.is_empty())
            .or_else(|| {
                spec_desired
                    .map(|state| state.trim().to_ascii_lowercase())
                    .filter(|state| !state.is_empty())
            });
        let observed_power_state = evidence
            .map(|state| state.observed_power_state.trim().to_ascii_lowercase())
            .filter(|state| !state.is_empty());
        ResizeAttachmentEvidence::Attached {
            vm_id,
            desired_power_state,
            observed_power_state,
        }
    }

    async fn resize_online_attachment(
        &self,
        volume_id: &str,
        attachment_id: &str,
    ) -> ResizeAttachmentEvidence {
        let cache = self.cache.lock().await;
        if let Some(handle) = cache.volume_handles.get(volume_id) {
            if handle != attachment_id {
                return ResizeAttachmentEvidence::ActiveHandle {
                    owner: format!("cached-volume-handle:{handle}"),
                };
            }
        }
        let mut owners = std::collections::BTreeSet::new();
        for (vm_id, state) in &cache.vm_attachments {
            if state.volume_ids.iter().any(|id| id == volume_id) {
                owners.insert(vm_id.clone());
            }
        }
        let mut matched_projection = false;
        for (vm_id, fragment) in &cache.vm_fragments {
            let Some(spec) = std::str::from_utf8(&fragment.spec_json)
                .ok()
                .and_then(|raw| crate::spec::VmSpec::from_json(raw).ok())
            else {
                return ResizeAttachmentEvidence::Ambiguous {
                    reason: format!(
                        "VM fragment {vm_id} could not be parsed; online attachment ownership is unverifiable"
                    ),
                };
            };
            let matching: Vec<_> = spec
                .disks
                .iter()
                .filter(|disk| disk.volume_id == volume_id)
                .collect();
            if matching.is_empty() {
                continue;
            }
            if matching.len() > 1 {
                return ResizeAttachmentEvidence::Ambiguous {
                    reason: format!(
                        "VM fragment {vm_id} carries multiple disks for volume {volume_id}"
                    ),
                };
            }
            let disk = matching[0];
            match disk.attachment_id.as_deref() {
                Some(id) if id == attachment_id => {
                    matched_projection = true;
                    owners.insert(vm_id.clone());
                }
                Some(other) => {
                    return ResizeAttachmentEvidence::Ambiguous {
                        reason: format!(
                            "volume {volume_id} projected attachment id '{other}' does not match requested '{attachment_id}'"
                        ),
                    };
                }
                None => {
                    return ResizeAttachmentEvidence::Refused {
                        reason: format!(
                            "volume {volume_id} projected disk in VM {vm_id} has no durable attachment_id"
                        ),
                    };
                }
            }
        }
        if owners.len() > 1 {
            return ResizeAttachmentEvidence::Ambiguous {
                reason: format!(
                    "volume {volume_id} has multiple projected attachment owners for online resize: {}",
                    owners.into_iter().collect::<Vec<_>>().join(", ")
                ),
            };
        }
        let Some(vm_id) = owners.into_iter().next() else {
            return ResizeAttachmentEvidence::Detached;
        };
        if !matched_projection {
            return ResizeAttachmentEvidence::Refused {
                reason: format!(
                    "volume {volume_id} has no projected disk binding attachment_id '{attachment_id}'"
                ),
            };
        }
        let evidence = cache.vm_power_state_evidence(&vm_id);
        let spec_desired = cache.vm_fragments.get(&vm_id).and_then(|fragment| {
            std::str::from_utf8(&fragment.spec_json)
                .ok()
                .and_then(|raw| crate::spec::VmSpec::from_json(raw).ok())
                .map(|spec| spec.desired_state)
        });
        let desired_power_state = evidence
            .map(|state| state.desired_power_state.trim().to_ascii_lowercase())
            .filter(|state| !state.is_empty())
            .or_else(|| {
                spec_desired
                    .map(|state| state.trim().to_ascii_lowercase())
                    .filter(|state| !state.is_empty())
            });
        let observed_power_state = evidence
            .map(|state| state.observed_power_state.trim().to_ascii_lowercase())
            .filter(|state| !state.is_empty());
        ResizeAttachmentEvidence::OnlineAttached {
            vm_id,
            attachment_id: attachment_id.to_string(),
            desired_power_state,
            observed_power_state,
        }
    }
}

/// #1080 F1: production [`VolumeGenerationOracle`] over the NodeCache's
/// node-bound authoritative volume observation.
///
/// The cache entry is written only by observed-volume mutation/backfill paths
/// and removed when a volume is forgotten. Entries bound to another node
/// identity or carrying a non-numeric/zero value are treated as unobserved so
/// the Core delete gate fails closed before any destroy side effect.
pub struct NodeCacheVolumeGeneration {
    cache: Arc<tokio::sync::Mutex<NodeCache>>,
}

impl NodeCacheVolumeGeneration {
    pub fn new(cache: Arc<tokio::sync::Mutex<NodeCache>>) -> Self {
        Self { cache }
    }
}

#[async_trait]
impl VolumeGenerationOracle for NodeCacheVolumeGeneration {
    async fn observed_generation(&self, volume_id: &str) -> Option<u64> {
        let cache = self.cache.lock().await;
        cache
            .observed_volume_generation(volume_id)
            .and_then(|generation| generation.parse::<u64>().ok())
            .filter(|generation| *generation > 0)
    }
}

/// Re-validate the row-1 Core standalone create contract at the production
/// controller boundary (defense in depth; the runtime owns the journaled
/// validation). Only canonical `local` is qualified and the locator/options
/// must match the local provisioner contract exactly.
fn validate_provision_volume_request(
    volume_id: &str,
    backend_class: &str,
    locator: &str,
    options: &HashMap<String, String>,
    size_bytes: u64,
    operation_id: Option<&str>,
) -> Result<(), ChvError> {
    use chv_hypervisor_api::resources::MAX_VOLUME_BYTES;
    if !chv_common::is_safe_id(volume_id) {
        return Err(ChvError::InvalidArgument {
            field: "volume_id".to_string(),
            reason: format!(
                "'{volume_id}' is not a safe volume id (must be a single path component)"
            ),
        });
    }
    if backend_class != "local" {
        return Err(ChvError::InvalidArgument {
            field: "backend_class".to_string(),
            reason: format!(
                "core-managed volume create is only qualified for backend class 'local', got '{backend_class}'"
            ),
        });
    }
    let expected_locator = format!("{volume_id}.img");
    if locator != expected_locator {
        return Err(ChvError::InvalidArgument {
            field: "locator".to_string(),
            reason: format!(
                "local volume provision requires the canonical carrier locator '{expected_locator}', got '{locator}'"
            ),
        });
    }
    if size_bytes == 0 || size_bytes > MAX_VOLUME_BYTES as u64 || i64::try_from(size_bytes).is_err()
    {
        return Err(ChvError::InvalidArgument {
            field: "size_bytes".to_string(),
            reason: format!("size_bytes must be between 1 and {MAX_VOLUME_BYTES} bytes"),
        });
    }
    if operation_id.map(str::trim).unwrap_or_default().is_empty() {
        return Err(ChvError::InvalidArgument {
            field: "operation_id".to_string(),
            reason: "core-managed volume provision requires a non-empty operation id".to_string(),
        });
    }
    for key in options.keys() {
        if key.contains("nfs") || key.starts_with("nfs_") {
            return Err(ChvError::InvalidArgument {
                field: key.clone(),
                reason: "local volume provision must not carry NFS export fields".to_string(),
            });
        }
        if !matches!(key.as_str(), "image_type" | "migratable") {
            return Err(ChvError::InvalidArgument {
                field: key.clone(),
                reason: format!(
                    "local volume provision does not accept option '{key}' (only image_type and migratable)"
                ),
            });
        }
    }
    if let Some(image_type) = options.get("image_type") {
        match image_type.as_str() {
            "raw" => {}
            "qcow2" => {
                return Err(ChvError::InvalidArgument {
                    field: "image_type".to_string(),
                    reason: "declared image_type qcow2 cannot be provisioned by the local backend; only raw creates are qualified".to_string(),
                });
            }
            other => {
                return Err(ChvError::InvalidArgument {
                    field: "image_type".to_string(),
                    reason: format!("image_type must be raw or qcow2, got '{other}'"),
                });
            }
        }
    }
    if let Some(migratable) = options.get("migratable") {
        if !matches!(migratable.as_str(), "true" | "false") {
            return Err(ChvError::InvalidArgument {
                field: "migratable".to_string(),
                reason: "migratable must be 'true' or 'false'".to_string(),
            });
        }
    }
    Ok(())
}

/// Re-validate the row-3 detached local raw restore contract at the
/// production controller boundary (defense in depth; the Core runtime owns
/// the journaled validation). Only canonical snapshot names, safe ids, a
/// positive generation, and a non-empty operation id may reach stord.
fn validate_restore_volume_snapshot_request(
    volume_id: &str,
    snapshot_name: &str,
    operation_id: Option<&str>,
    expected_generation: Option<u64>,
) -> Result<(), ChvError> {
    if !chv_common::is_safe_id(volume_id) {
        return Err(ChvError::InvalidArgument {
            field: "volume_id".to_string(),
            reason: format!(
                "'{volume_id}' is not a safe volume id (must be a single path component)"
            ),
        });
    }
    if !chv_common::is_safe_id(snapshot_name) {
        return Err(ChvError::InvalidArgument {
            field: "snapshot_name".to_string(),
            reason: format!(
                "'{snapshot_name}' is not a safe snapshot name (must be a single path component)"
            ),
        });
    }
    if snapshot_name.len() > 255 {
        return Err(ChvError::InvalidArgument {
            field: "snapshot_name".to_string(),
            reason: "snapshot_name must be at most 255 bytes".to_string(),
        });
    }
    if snapshot_name.trim() != snapshot_name || snapshot_name.starts_with("snapshot_name=") {
        return Err(ChvError::InvalidArgument {
            field: "snapshot_name".to_string(),
            reason: "snapshot_name must be canonical (no surrounding whitespace and no 'snapshot_name=' prefix)"
                .to_string(),
        });
    }
    if operation_id.map(str::trim).unwrap_or_default().is_empty() {
        return Err(ChvError::InvalidArgument {
            field: "operation_id".to_string(),
            reason: "Core snapshot restore requires a non-empty operation id".to_string(),
        });
    }
    let Some(generation) = expected_generation else {
        return Err(ChvError::InvalidArgument {
            field: "expected_generation".to_string(),
            reason: "Core snapshot restore requires a positive expected_generation".to_string(),
        });
    };
    if generation == 0 || i64::try_from(generation).is_err() {
        return Err(ChvError::InvalidArgument {
            field: "expected_generation".to_string(),
            reason: format!(
                "Core snapshot restore requires expected_generation in 1..={}",
                i64::MAX
            ),
        });
    }
    Ok(())
}

/// Re-validate the row-16 detached local raw resize contract at the
/// production controller boundary (defense in depth; the Core runtime owns
/// the journaled validation). Only canonical local, raw, detached,
/// growth-only requests with safe provenance and a positive generation may
/// reach stord.
fn validate_resize_volume_request(request: &VolumeResizeRequest) -> Result<(), ChvError> {
    use chv_hypervisor_api::resources::{normalize_declared_image_type, MAX_VOLUME_BYTES};
    if !chv_common::is_safe_id(&request.volume_id) {
        return Err(ChvError::InvalidArgument {
            field: "volume_id".to_string(),
            reason: format!(
                "'{}' is not a safe volume id (must be a single path component)",
                request.volume_id
            ),
        });
    }
    if !chv_common::is_safe_id(&request.owner_id) {
        return Err(ChvError::InvalidArgument {
            field: "owner_id".to_string(),
            reason: format!("'{}' is not a safe owner id", request.owner_id),
        });
    }
    if request.volume_kind != "data" {
        return Err(ChvError::InvalidArgument {
            field: "volume_kind".to_string(),
            reason: format!(
                "volume_kind must be 'data' for core-managed resize, got '{}'",
                request.volume_kind
            ),
        });
    }
    if request.backend_class != "local" {
        return Err(ChvError::InvalidArgument {
            field: "backend_class".to_string(),
            reason: format!(
                "core-managed volume resize is only qualified for backend class 'local', got '{}'",
                request.backend_class
            ),
        });
    }
    let expected_locator = format!("{}.img", request.volume_id);
    if request.locator != expected_locator {
        return Err(ChvError::InvalidArgument {
            field: "locator".to_string(),
            reason: format!(
                "local volume resize requires the canonical carrier locator '{expected_locator}', got '{}'",
                request.locator
            ),
        });
    }
    if request.expected_generation == 0 {
        return Err(ChvError::InvalidArgument {
            field: "expected_generation".to_string(),
            reason: "core-managed volume resize requires a positive expected_generation"
                .to_string(),
        });
    }
    if request.operation_id.trim().is_empty() {
        return Err(ChvError::InvalidArgument {
            field: "operation_id".to_string(),
            reason: "core-managed volume resize requires a non-empty operation id".to_string(),
        });
    }
    if let Some(vm_id) = request.attached_vm_id.as_deref() {
        if !chv_common::is_safe_id(vm_id) {
            return Err(ChvError::InvalidArgument {
                field: "attached_vm_id".to_string(),
                reason: format!(
                    "'{vm_id}' is not a safe attached VM id (must be a single path component)"
                ),
            });
        }
    }
    match (request.online, request.attachment_id.as_deref()) {
        (true, Some(attachment_id)) => {
            if request.attached_vm_id.is_none() {
                return Err(ChvError::InvalidArgument {
                    field: "attached_vm_id".to_string(),
                    reason: "online resize requires a non-empty safe attached_vm_id".to_string(),
                });
            }
            if attachment_id.is_empty() || !chv_common::is_safe_id(attachment_id) {
                return Err(ChvError::InvalidArgument {
                    field: "attachment_id".to_string(),
                    reason: format!(
                        "'{attachment_id}' is not a safe attachment id (must be a single path component)"
                    ),
                });
            }
        }
        (true, None) => {
            return Err(ChvError::InvalidArgument {
                field: "attachment_id".to_string(),
                reason: "online resize requires a non-empty safe attachment_id".to_string(),
            });
        }
        (false, Some(_)) => {
            return Err(ChvError::InvalidArgument {
                field: "attachment_id".to_string(),
                reason: "attachment_id is only valid with explicit online=true resize intent"
                    .to_string(),
            });
        }
        (false, None) => {}
    }
    let max = MAX_VOLUME_BYTES as u64;
    for (field, value) in [
        ("expected_old_size_bytes", request.expected_old_size_bytes),
        ("new_size_bytes", request.new_size_bytes),
    ] {
        if value == 0 || value > max || i64::try_from(value).is_err() {
            return Err(ChvError::InvalidArgument {
                field: field.to_string(),
                reason: format!("{field} must be between 1 and {max} bytes"),
            });
        }
    }
    if request.new_size_bytes <= request.expected_old_size_bytes {
        return Err(ChvError::InvalidArgument {
            field: "new_size_bytes".to_string(),
            reason: "core-managed volume resize is growth-only: new_size_bytes must be greater than expected_old_size_bytes"
                .to_string(),
        });
    }
    for key in request.options.keys() {
        if key.contains("nfs") || key.starts_with("nfs_") {
            return Err(ChvError::InvalidArgument {
                field: key.clone(),
                reason: "local volume resize must not carry NFS export fields".to_string(),
            });
        }
        if !matches!(key.as_str(), "image_type" | "migratable") {
            return Err(ChvError::InvalidArgument {
                field: key.clone(),
                reason: format!(
                    "local volume resize does not accept option '{key}' (only image_type and migratable)"
                ),
            });
        }
    }
    if let Some(image_type) = request.options.get("image_type") {
        let normalized = normalize_declared_image_type(image_type.trim()).map_err(|reason| {
            ChvError::InvalidArgument {
                field: "image_type".to_string(),
                reason,
            }
        })?;
        if normalized != "raw" {
            return Err(ChvError::InvalidArgument {
                field: "image_type".to_string(),
                reason: "core-managed local resize only qualifies raw artifacts".to_string(),
            });
        }
    }
    if let Some(image_type) = request.image_type.as_deref() {
        let normalized = normalize_declared_image_type(image_type.trim()).map_err(|reason| {
            ChvError::InvalidArgument {
                field: "image_type".to_string(),
                reason,
            }
        })?;
        if normalized != "raw" {
            return Err(ChvError::InvalidArgument {
                field: "image_type".to_string(),
                reason: "core-managed local resize only qualifies raw artifacts".to_string(),
            });
        }
    }
    if let Some(migratable) = request.options.get("migratable") {
        if !matches!(migratable.as_str(), "true" | "false") {
            return Err(ChvError::InvalidArgument {
                field: "migratable".to_string(),
                reason: "migratable must be 'true' or 'false'".to_string(),
            });
        }
    }
    Ok(())
}

/// Re-validate the class/locator/options contract for a destroy at the
/// production controller boundary (defense in depth; the Core runtime
/// already validated the journaled request). Never allow a locator outside
/// the class's approved shape.
fn validate_destroy_volume_request(
    volume_id: &str,
    backend_class: &str,
    locator: &str,
    options: &HashMap<String, String>,
) -> Result<(), ChvError> {
    use chv_hypervisor_api::resources::{
        is_known_backend_class, nfs_locator_options, nfs_volume_locator,
        normalize_declared_image_type, NFS_FSID_OPTION, NFS_IMAGE_TYPE_OPTION,
        NFS_MIGRATABLE_OPTION, NFS_MOUNT_PATH_OPTION,
    };
    if !chv_common::is_safe_id(volume_id) {
        return Err(ChvError::InvalidArgument {
            field: "volume_id".to_string(),
            reason: format!(
                "'{volume_id}' is not a safe volume id (must be a single path component)"
            ),
        });
    }
    if !is_known_backend_class(backend_class) {
        return Err(ChvError::InvalidArgument {
            field: "backend_class".to_string(),
            reason: format!("unknown backend class '{backend_class}'"),
        });
    }
    if backend_class == "nfs" {
        let required = [
            NFS_MOUNT_PATH_OPTION,
            NFS_FSID_OPTION,
            NFS_IMAGE_TYPE_OPTION,
            NFS_MIGRATABLE_OPTION,
        ];
        if options.len() != required.len() || !required.iter().all(|k| options.contains_key(*k)) {
            return Err(ChvError::InvalidArgument {
                field: "options".to_string(),
                reason: "class nfs destroy requires exactly nfs_mount_path, nfs_fsid, image_type, and migratable"
                    .to_string(),
            });
        }
        let mount = options
            .get(NFS_MOUNT_PATH_OPTION)
            .map(String::as_str)
            .unwrap_or_default();
        let fsid = options
            .get(NFS_FSID_OPTION)
            .map(String::as_str)
            .unwrap_or_default();
        let image = options
            .get(NFS_IMAGE_TYPE_OPTION)
            .map(String::as_str)
            .unwrap_or_default();
        let migratable = match options.get(NFS_MIGRATABLE_OPTION).map(String::as_str) {
            Some("true") => true,
            Some("false") => false,
            other => {
                return Err(ChvError::InvalidArgument {
                    field: "migratable".to_string(),
                    reason: format!("must be 'true' or 'false', got {other:?}"),
                });
            }
        };
        let expected = nfs_locator_options(mount, fsid, image, migratable).map_err(|reason| {
            ChvError::InvalidArgument {
                field: "options".to_string(),
                reason,
            }
        })?;
        if &expected != options {
            return Err(ChvError::InvalidArgument {
                field: "options".to_string(),
                reason: "nfs locator options do not match the validated export identity"
                    .to_string(),
            });
        }
        let expected_locator =
            nfs_volume_locator(mount, volume_id).map_err(|reason| ChvError::InvalidArgument {
                field: "locator".to_string(),
                reason,
            })?;
        if locator != expected_locator.to_string_lossy() {
            return Err(ChvError::InvalidArgument {
                field: "locator".to_string(),
                reason: format!(
                    "class nfs locator '{locator}' does not match the validated export locator"
                ),
            });
        }
    } else {
        for key in options.keys() {
            if key == NFS_IMAGE_TYPE_OPTION {
                let image = options.get(key).map(String::as_str).unwrap_or_default();
                normalize_declared_image_type(image).map_err(|reason| {
                    ChvError::InvalidArgument {
                        field: "image_type".to_string(),
                        reason,
                    }
                })?;
            } else {
                return Err(ChvError::InvalidArgument {
                    field: "options".to_string(),
                    reason: format!(
                        "non-nfs class '{backend_class}' must not carry locator option '{key}'"
                    ),
                });
            }
        }
        if backend_class == "lvm" {
            let suffix = format!("-{volume_id}");
            if !locator.starts_with("/dev/mapper/")
                || locator.contains("..")
                || !locator.ends_with(&suffix)
                || locator.len() <= "/dev/mapper/".len() + suffix.len()
            {
                return Err(ChvError::InvalidArgument {
                    field: "locator".to_string(),
                    reason: format!(
                        "class lvm destroy locator '{locator}' must be a /dev/mapper/ dm-path for volume '{volume_id}'"
                    ),
                });
            }
        } else {
            let expected = format!("{volume_id}.img");
            if locator != expected {
                return Err(ChvError::InvalidArgument {
                    field: "locator".to_string(),
                    reason: format!(
                        "class {backend_class} destroy locator must be '{expected}', got '{locator}'"
                    ),
                });
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::{DesiredStateFragment, VmNicAttachment};
    use chv_stord_api::chv_stord_api as stord_proto;
    use chv_stord_api::chv_stord_api::storage_service_server::StorageService;
    use std::sync::Mutex as StdMutex;
    use tonic::{Request, Response, Status};

    fn fragment(vm_id: &str, spec_json: &str) -> DesiredStateFragment {
        DesiredStateFragment {
            id: vm_id.to_string(),
            kind: "vm".to_string(),
            generation: "1".to_string(),
            spec_json: spec_json.as_bytes().to_vec(),
            policy_json: Vec::new(),
            updated_at: "2024-01-01T00:00:00Z".to_string(),
            updated_by: "cp".to_string(),
        }
    }

    fn source_with(cache: NodeCache) -> NodeCacheAttachmentSource {
        NodeCacheAttachmentSource::new(Arc::new(tokio::sync::Mutex::new(cache)))
    }

    #[tokio::test]
    async fn observed_attachment_axis_wins_and_carries_handles() {
        // The exact shape `project_vm` (live projection AND the startup
        // rebuild) records for a Core-created VM: vm_attachments with the
        // Core encoded port ids, plus a legacy-mode volume handle.
        let mut cache = NodeCache::new("node-1");
        cache.observe_vm_attachment(
            "vm-1",
            &["vol-0".to_string(), "vol-1".to_string()],
            &[
                VmNicAttachment {
                    nic_id: "attach-0::net-0".to_string(),
                    network_id: "net-0".to_string(),
                    mac_address: String::new(),
                },
                VmNicAttachment {
                    nic_id: "attach-1::net-1".to_string(),
                    network_id: "net-1".to_string(),
                    mac_address: String::new(),
                },
            ],
        );
        cache
            .volume_handles
            .insert("vol-0".to_string(), "handle-vol-0".to_string());
        let attachments = source_with(cache)
            .observed_attachments("vm-1")
            .await
            .expect("observed attachments");
        assert_eq!(
            attachments.volumes,
            vec![
                ("vol-0".to_string(), Some("handle-vol-0".to_string())),
                ("vol-1".to_string(), None),
            ]
        );
        assert_eq!(
            attachments.nics,
            vec![
                VmNicAttachmentRef {
                    nic_id: "attach-0::net-0".to_string(),
                    network_id: "net-0".to_string(),
                    mac_address: String::new(),
                },
                VmNicAttachmentRef {
                    nic_id: "attach-1::net-1".to_string(),
                    network_id: "net-1".to_string(),
                    mac_address: String::new(),
                },
            ]
        );
    }

    #[tokio::test]
    async fn missing_observation_derives_from_the_projected_spec_fragment() {
        // vm_attachments can be absent (a restored legacy cache the
        // startup rebuild refused to overwrite, or a hand-written cache);
        // the projected spec fragment still names the disks and networks,
        // and the derived nic id is the same `{vm}-{network}` function the
        // Core runtime used at create time.
        let mut cache = NodeCache::new("node-1");
        cache.store_fragment(
            "vm",
            "vm-2",
            fragment(
                "vm-2",
                r#"{"name":"vm-2","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null",
                    "disks":[{"volume_id":"vol-a"},{"volume_id":"vol-b"}],
                    "nics":[{"network_id":"net-x","mac_address":"02:00:00:00:00:01","ip_address":"10.0.0.2"}]}"#,
            ),
        );
        let attachments = source_with(cache)
            .observed_attachments("vm-2")
            .await
            .expect("observed attachments");
        assert_eq!(
            attachments.volumes,
            vec![("vol-a".to_string(), None), ("vol-b".to_string(), None),]
        );
        assert_eq!(
            attachments.nics,
            vec![VmNicAttachmentRef {
                nic_id: "vm-2-net-x".to_string(),
                network_id: "net-x".to_string(),
                mac_address: "02:00:00:00:00:01".to_string(),
            }]
        );
    }

    #[tokio::test]
    async fn missing_observation_derives_encoded_ids_for_explicit_attachments() {
        let mut cache = NodeCache::new("node-1");
        cache.store_fragment(
            "vm",
            "vm-encoded",
            fragment(
                "vm-encoded",
                r#"{"name":"vm-encoded","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null",
                    "disks":[],
                    "nics":[{"network_id":"net-x","attachment_id":"nic-7","mac_address":"02:00:00:00:00:02","ip_address":"10.0.0.3"}]}"#,
            ),
        );
        let attachments = source_with(cache)
            .observed_attachments("vm-encoded")
            .await
            .expect("observed attachments");
        assert_eq!(
            attachments.nics,
            vec![VmNicAttachmentRef {
                nic_id: "nic-7::net-x".to_string(),
                network_id: "net-x".to_string(),
                mac_address: "02:00:00:00:00:02".to_string(),
            }]
        );
    }

    #[tokio::test]
    async fn unknown_vm_observes_nothing() {
        // Neither axis knows the VM: the honest empty answer, which the
        // runtime turns into the logged crash residual (never a wrong
        // drain).
        let attachments = source_with(NodeCache::new("node-1"))
            .observed_attachments("vm-unknown")
            .await
            .expect("observed attachments");
        assert!(attachments.is_empty());
    }

    // ---- E04 M2: live-disk copy gate --------------------------------------

    #[tokio::test]
    async fn volume_in_use_oracle_treats_running_attachments_as_live() {
        let mut cache = NodeCache::new("node-1");
        cache.observe_vm_attachment("vm-live", &["vol-live".to_string()], &[]);
        cache.store_fragment(
            "vm",
            "vm-live",
            fragment(
                "vm-live",
                r#"{"name":"vm-live","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null",
                    "disks":[],"nics":[],"desired_state":"Running"}"#,
            ),
        );
        let oracle = NodeCacheVolumeInUse::new(Arc::new(tokio::sync::Mutex::new(cache)));
        assert_eq!(
            oracle.running_attachment("vol-live").await.as_deref(),
            Some("vm-live")
        );
        assert_eq!(oracle.running_attachment("vol-idle").await, None);
    }

    /// Row 9: a paused VM still holds its disk open in the VMM and may resume
    /// while a copy runs, so it must block a volume snapshot/clone like a
    /// running VM (only stopped VMs are idle).
    #[tokio::test]
    async fn volume_in_use_oracle_treats_paused_attachments_as_live() {
        let mut cache = NodeCache::new("node-1");
        cache.observe_vm_attachment("vm-paused", &["vol-paused".to_string()], &[]);
        cache.store_fragment(
            "vm",
            "vm-paused",
            fragment(
                "vm-paused",
                r#"{"name":"vm-paused","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null",
                    "disks":[],"nics":[],"desired_state":"Paused"}"#,
            ),
        );
        let oracle = NodeCacheVolumeInUse::new(Arc::new(tokio::sync::Mutex::new(cache)));
        assert_eq!(
            oracle.running_attachment("vol-paused").await.as_deref(),
            Some("vm-paused"),
            "a paused VM is not safe to copy"
        );
    }

    #[tokio::test]
    async fn volume_in_use_oracle_reads_the_projected_spec_disks() {
        let mut cache = NodeCache::new("node-1");
        cache.store_fragment(
            "vm",
            "vm-projected",
            fragment(
                "vm-projected",
                r#"{"name":"vm-projected","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null",
                    "disks":[{"volume_id":"vol-projected"}],"nics":[],"desired_state":"Running"}"#,
            ),
        );
        let oracle = NodeCacheVolumeInUse::new(Arc::new(tokio::sync::Mutex::new(cache)));
        assert_eq!(
            oracle.running_attachment("vol-projected").await.as_deref(),
            Some("vm-projected")
        );
    }

    #[tokio::test]
    async fn volume_in_use_oracle_ignores_stopped_vms_and_fails_closed_on_bad_specs() {
        let mut cache = NodeCache::new("node-1");
        cache.observe_vm_attachment("vm-stopped", &["vol-stopped".to_string()], &[]);
        cache.store_fragment(
            "vm",
            "vm-stopped",
            fragment(
                "vm-stopped",
                r#"{"name":"vm-stopped","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null",
                    "disks":[],"nics":[],"desired_state":"Stopped"}"#,
            ),
        );
        // An unparseable fragment is not proof the disk is idle. If the
        // observed axis still names the volume, refuse rather than copy.
        cache.observe_vm_attachment("vm-bad", &["vol-bad".to_string()], &[]);
        cache.store_fragment("vm", "vm-bad", fragment("vm-bad", "{not json"));

        let oracle = NodeCacheVolumeInUse::new(Arc::new(tokio::sync::Mutex::new(cache)));
        assert_eq!(
            oracle.running_attachment("vol-stopped").await,
            None,
            "a stopped VM is safe to copy"
        );
        assert_eq!(
            oracle.running_attachment("vol-bad").await.as_deref(),
            Some("vm-bad"),
            "an unparseable spec with an observed attachment fails closed"
        );
    }

    // ---- E07.3 class-`nfs` lease seam ------------------------------------

    #[tokio::test]
    async fn nfs_open_without_a_lease_manager_is_refused_before_any_stord_call() {
        let dir = tempfile::tempdir().unwrap();
        // The socket is deliberately absent: reaching stord would produce a
        // different (I/O) error, so the exact lease refusal proves no call.
        let controller = AgentResourceController::new(
            dir.path().join("missing-stord.sock"),
            dir.path().join("missing-nwd.sock"),
        );

        let error = controller
            .open_volume(
                "vol-1",
                "nfs",
                "/mnt/chv-shared/vol-1.img",
                false,
                HashMap::new(),
                Some("op-open"),
            )
            .await
            .expect_err("an nfs open without a lease manager must fail closed");
        match error {
            ChvError::ControlPlaneUnavailable { reason } => {
                assert!(
                    reason.contains("requires a volume lease authority"),
                    "{reason}"
                );
            }
            other => panic!("expected ControlPlaneUnavailable, got {other:?}"),
        }
    }

    #[derive(Clone, Default)]
    struct RecordingStord {
        leases: Arc<StdMutex<Vec<Option<stord_proto::VolumeLeaseGrant>>>>,
        sessions: Arc<StdMutex<Vec<stord_proto::VolumeSession>>>,
        events: Arc<StdMutex<Vec<String>>>,
        destroy_calls: Arc<StdMutex<Vec<stord_proto::DestroyVolumeRequest>>>,
        destroy_response: Arc<StdMutex<Option<stord_proto::Result>>>,
        delete_snapshot_calls: Arc<StdMutex<Vec<stord_proto::DeleteSnapshotRequest>>>,
        restore_snapshot_calls: Arc<StdMutex<Vec<stord_proto::RestoreSnapshotRequest>>>,
        create_calls: Arc<StdMutex<Vec<stord_proto::CreateVolumeRequest>>>,
        create_response: Arc<StdMutex<Option<stord_proto::CreateVolumeResponse>>>,
        resize_calls: Arc<StdMutex<Vec<stord_proto::ResizeVolumeRequest>>>,
        resize_response: Arc<StdMutex<Option<stord_proto::Result>>>,
        pending_online_resize_claims: Arc<StdMutex<Vec<String>>>,
        close_error: Arc<StdMutex<Option<String>>>,
        open_error: Arc<StdMutex<Option<String>>>,
        open_calls: Arc<StdMutex<Vec<stord_proto::OpenVolumeRequest>>>,
        detach_calls: Arc<StdMutex<Vec<stord_proto::DetachVolumeFromVmRequest>>>,
        release_calls: Arc<StdMutex<Vec<stord_proto::ReleaseVolumeLeaseRequest>>>,
    }

    #[tonic::async_trait]
    impl StorageService for RecordingStord {
        // E08: offline copy is not exercised by this recorder.
        async fn copy_volume(
            &self,
            _req: Request<stord_proto::CopyVolumeRequest>,
        ) -> Result<Response<stord_proto::CopyVolumeResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn get_volume_copy_status(
            &self,
            _req: Request<stord_proto::GetVolumeCopyStatusRequest>,
        ) -> Result<Response<stord_proto::GetVolumeCopyStatusResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn cancel_volume_copy(
            &self,
            _req: Request<stord_proto::CancelVolumeCopyRequest>,
        ) -> Result<Response<stord_proto::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn commit_volume_copy(
            &self,
            _req: Request<stord_proto::CommitVolumeCopyRequest>,
        ) -> Result<Response<stord_proto::CommitVolumeCopyResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn destroy_volume_copy(
            &self,
            _req: Request<stord_proto::DestroyVolumeCopyRequest>,
        ) -> Result<Response<stord_proto::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn import_image(
            &self,
            _req: Request<tonic::Streaming<stord_proto::ImportImageRequest>>,
        ) -> Result<Response<stord_proto::ImportImageResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn delete_image(
            &self,
            _req: Request<stord_proto::DeleteImageRequest>,
        ) -> Result<Response<stord_proto::DeleteImageResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn open_volume(
            &self,
            req: Request<stord_proto::OpenVolumeRequest>,
        ) -> Result<Response<stord_proto::OpenVolumeResponse>, Status> {
            if let Some(message) = self.open_error.lock().unwrap().clone() {
                return Err(Status::unavailable(message));
            }
            let inner = req.into_inner();
            self.leases.lock().unwrap().push(inner.lease.clone());
            self.open_calls.lock().unwrap().push(inner.clone());
            Ok(Response::new(stord_proto::OpenVolumeResponse {
                result: Some(stord_proto::Result {
                    status: "ok".to_string(),
                    error_code: String::new(),
                    human_summary: String::new(),
                }),
                volume_id: inner.volume_id,
                attachment_handle: "handle-1".to_string(),
                export_kind: String::new(),
                export_path: String::new(),
            }))
        }

        async fn list_volume_sessions(
            &self,
            _req: Request<stord_proto::ListVolumeSessionsRequest>,
        ) -> Result<Response<stord_proto::ListVolumeSessionsResponse>, Status> {
            Ok(Response::new(stord_proto::ListVolumeSessionsResponse {
                sessions: self.sessions.lock().unwrap().clone(),
            }))
        }
        async fn create_volume(
            &self,
            req: Request<stord_proto::CreateVolumeRequest>,
        ) -> Result<Response<stord_proto::CreateVolumeResponse>, Status> {
            let inner = req.into_inner();
            self.events
                .lock()
                .unwrap()
                .push(format!("create:{}", inner.volume_id));
            self.create_calls.lock().unwrap().push(inner.clone());
            if let Some(response) = self.create_response.lock().unwrap().clone() {
                return Ok(Response::new(response));
            }
            Ok(Response::new(stord_proto::CreateVolumeResponse {
                result: Some(stord_proto::Result {
                    status: "ok".to_string(),
                    error_code: String::new(),
                    human_summary: String::new(),
                }),
                volume_id: inner.volume_id.clone(),
                export_kind: "raw".to_string(),
                export_path: format!("/run/chv/volumes/{}.img", inner.volume_id),
                size_bytes: inner.size_bytes,
            }))
        }
        async fn close_volume(
            &self,
            req: Request<stord_proto::CloseVolumeRequest>,
        ) -> Result<Response<stord_proto::Result>, Status> {
            let inner = req.into_inner();
            self.events.lock().unwrap().push(format!(
                "close:{}:{}",
                inner.volume_id, inner.attachment_handle
            ));
            if let Some(message) = self.close_error.lock().unwrap().take() {
                return Err(Status::unavailable(message));
            }
            self.sessions.lock().unwrap().retain(|session| {
                !(session.volume_id == inner.volume_id
                    && session.attachment_handle == inner.attachment_handle)
            });
            Ok(Response::new(stord_proto::Result {
                status: "ok".to_string(),
                error_code: String::new(),
                human_summary: String::new(),
            }))
        }
        async fn release_volume_lease(
            &self,
            req: Request<stord_proto::ReleaseVolumeLeaseRequest>,
        ) -> Result<Response<stord_proto::Result>, Status> {
            self.release_calls.lock().unwrap().push(req.into_inner());
            Ok(Response::new(stord_proto::Result {
                status: "ok".to_string(),
                error_code: String::new(),
                human_summary: String::new(),
            }))
        }
        async fn destroy_volume(
            &self,
            req: Request<stord_proto::DestroyVolumeRequest>,
        ) -> Result<Response<stord_proto::Result>, Status> {
            let inner = req.into_inner();
            self.events
                .lock()
                .unwrap()
                .push(format!("destroy:{}", inner.volume_id));
            self.destroy_calls.lock().unwrap().push(inner);
            if let Some(response) = self.destroy_response.lock().unwrap().clone() {
                return Ok(Response::new(response));
            }
            Ok(Response::new(stord_proto::Result {
                status: "ok".to_string(),
                error_code: String::new(),
                human_summary: String::new(),
            }))
        }
        async fn stat_volume(
            &self,
            _req: Request<stord_proto::StatVolumeRequest>,
        ) -> Result<Response<stord_proto::StatVolumeResponse>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn get_volume_health(
            &self,
            _req: Request<stord_proto::VolumeHealthRequest>,
        ) -> Result<Response<stord_proto::VolumeHealthResponse>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn attach_volume_to_vm(
            &self,
            _req: Request<stord_proto::AttachVolumeToVmRequest>,
        ) -> Result<Response<stord_proto::AttachVolumeToVmResponse>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn detach_volume_from_vm(
            &self,
            req: Request<stord_proto::DetachVolumeFromVmRequest>,
        ) -> Result<Response<stord_proto::Result>, Status> {
            let inner = req.into_inner();
            self.events
                .lock()
                .unwrap()
                .push(format!("detach:{}:{}", inner.volume_id, inner.vm_id));
            for session in self.sessions.lock().unwrap().iter_mut() {
                if session.volume_id == inner.volume_id && session.vm_id == inner.vm_id {
                    session.vm_id.clear();
                    session.runtime_status = "detached".to_string();
                }
            }
            self.detach_calls.lock().unwrap().push(inner);
            Ok(Response::new(stord_proto::Result {
                status: "ok".to_string(),
                error_code: String::new(),
                human_summary: String::new(),
            }))
        }
        async fn resize_volume(
            &self,
            req: Request<stord_proto::ResizeVolumeRequest>,
        ) -> Result<Response<stord_proto::Result>, Status> {
            let inner = req.into_inner();
            self.resize_calls.lock().unwrap().push(inner.clone());
            if let Some(response) = self.resize_response.lock().unwrap().clone() {
                if inner.online && response.error_code == chv_errors::ErrorCode::OUTCOME_UNKNOWN {
                    let operation_id = inner
                        .meta
                        .as_ref()
                        .map(|meta| meta.operation_id.clone())
                        .unwrap_or_default();
                    self.pending_online_resize_claims
                        .lock()
                        .unwrap()
                        .push(operation_id);
                }
                return Ok(Response::new(response));
            }
            Err(Status::unimplemented(""))
        }
        async fn prepare_snapshot(
            &self,
            _req: Request<stord_proto::PrepareSnapshotRequest>,
        ) -> Result<Response<stord_proto::Result>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn prepare_clone(
            &self,
            _req: Request<stord_proto::PrepareCloneRequest>,
        ) -> Result<Response<stord_proto::Result>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn restore_snapshot(
            &self,
            req: Request<stord_proto::RestoreSnapshotRequest>,
        ) -> Result<Response<stord_proto::Result>, Status> {
            self.restore_snapshot_calls
                .lock()
                .unwrap()
                .push(req.into_inner());
            Err(Status::unimplemented(""))
        }
        async fn delete_snapshot(
            &self,
            req: Request<stord_proto::DeleteSnapshotRequest>,
        ) -> Result<Response<stord_proto::Result>, Status> {
            self.delete_snapshot_calls
                .lock()
                .unwrap()
                .push(req.into_inner());
            Ok(Response::new(stord_proto::Result {
                status: "ok".to_string(),
                error_code: String::new(),
                human_summary: String::new(),
            }))
        }
        async fn stat_snapshot(
            &self,
            _req: Request<stord_proto::StatSnapshotRequest>,
        ) -> Result<Response<stord_proto::StatSnapshotResponse>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn set_device_policy(
            &self,
            _req: Request<stord_proto::SetDevicePolicyRequest>,
        ) -> Result<Response<stord_proto::Result>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn trigger_disk_migration(
            &self,
            _req: Request<stord_proto::TriggerDiskMigrationRequest>,
        ) -> Result<Response<stord_proto::TriggerDiskMigrationResponse>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn get_disk_migration_status(
            &self,
            _req: Request<stord_proto::GetDiskMigrationStatusRequest>,
        ) -> Result<Response<stord_proto::GetDiskMigrationStatusResponse>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn resume_disk_migration(
            &self,
            _req: Request<stord_proto::ResumeDiskMigrationRequest>,
        ) -> Result<Response<stord_proto::ResumeDiskMigrationResponse>, Status> {
            Err(Status::unimplemented(""))
        }
    }

    struct GrantingAuthority;

    #[tonic::async_trait]
    impl crate::volume_lease_client::VolumeLeaseAuthority for GrantingAuthority {
        async fn acquire(
            &self,
            node_id: &str,
            volume_id: &str,
            operation_id: &str,
            _purpose: control_plane_node_api::control_plane_node_api::VolumeLeasePurpose,
        ) -> Result<control_plane_node_api::control_plane_node_api::VolumeLease, ChvError> {
            Ok(
                control_plane_node_api::control_plane_node_api::VolumeLease {
                    volume_id: volume_id.to_string(),
                    owner_node_id: node_id.to_string(),
                    epoch: 7,
                    state: control_plane_node_api::control_plane_node_api::VolumeLeaseState::Held
                        as i32,
                    operation_id: operation_id.to_string(),
                    purpose:
                        control_plane_node_api::control_plane_node_api::VolumeLeasePurpose::Write
                            as i32,
                    acquired_unix_ms: 1,
                    renewed_unix_ms: 1,
                    expires_unix_ms: 1_700_000_030_000,
                    handoff_destination_node_id: None,
                    handoff_epoch: None,
                    violation_reason: None,
                },
            )
        }

        async fn renew(
            &self,
            node_id: &str,
            volume_id: &str,
            epoch: u64,
        ) -> Result<control_plane_node_api::control_plane_node_api::VolumeLease, ChvError> {
            Err(ChvError::Internal {
                reason: format!("unexpected renew for {volume_id} on {node_id} at {epoch}"),
            })
        }

        async fn release(
            &self,
            _node_id: &str,
            _volume_id: &str,
            _epoch: u64,
            _reason: &str,
        ) -> Result<(), ChvError> {
            Ok(())
        }

        async fn get(
            &self,
            _volume_id: &str,
        ) -> Result<Option<control_plane_node_api::control_plane_node_api::VolumeLease>, ChvError>
        {
            Ok(None)
        }

        async fn report_volume_lease_violation(
            &self,
            _node_id: &str,
            _volume_id: &str,
            _epoch: u64,
            _kind: &str,
            _reason: &str,
        ) -> Result<bool, ChvError> {
            Ok(true)
        }
    }

    /// Authority that counts acquisition attempts and refuses them. A
    /// read-only `nfs` Core open must be refused before this is reached.
    #[derive(Clone, Default)]
    struct CountingAuthority {
        acquires: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[tonic::async_trait]
    impl crate::volume_lease_client::VolumeLeaseAuthority for CountingAuthority {
        async fn acquire(
            &self,
            _node_id: &str,
            volume_id: &str,
            _operation_id: &str,
            _purpose: control_plane_node_api::control_plane_node_api::VolumeLeasePurpose,
        ) -> Result<control_plane_node_api::control_plane_node_api::VolumeLease, ChvError> {
            self.acquires
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(ChvError::Internal {
                reason: format!(
                    "read-only nfs volume {volume_id} must be refused before acquisition"
                ),
            })
        }

        async fn renew(
            &self,
            _node_id: &str,
            _volume_id: &str,
            _epoch: u64,
        ) -> Result<control_plane_node_api::control_plane_node_api::VolumeLease, ChvError> {
            Err(ChvError::Internal {
                reason: "unexpected renew in a read-only refusal test".to_string(),
            })
        }

        async fn release(
            &self,
            _node_id: &str,
            _volume_id: &str,
            _epoch: u64,
            _reason: &str,
        ) -> Result<(), ChvError> {
            Ok(())
        }

        async fn get(
            &self,
            _volume_id: &str,
        ) -> Result<Option<control_plane_node_api::control_plane_node_api::VolumeLease>, ChvError>
        {
            Ok(None)
        }

        async fn report_volume_lease_violation(
            &self,
            _node_id: &str,
            _volume_id: &str,
            _epoch: u64,
            _kind: &str,
            _reason: &str,
        ) -> Result<bool, ChvError> {
            Err(ChvError::Internal {
                reason: "unexpected violation report in a read-only refusal test".to_string(),
            })
        }
    }

    struct NoopWitness;

    /// Witness releaser that counts calls, so a refusal test can assert the
    /// Core seam never reached the export witness either.
    struct CountingWitness {
        releases: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[tonic::async_trait]
    impl crate::volume_lease_client::LeaseWitnessReleaser for CountingWitness {
        async fn release(
            &self,
            _volume_id: &str,
            _backend_class: &str,
            _locator: &str,
            _options: &HashMap<String, String>,
            _holder_node_id: &str,
            _epoch: u64,
            _reason: &str,
        ) -> Result<(), ChvError> {
            self.releases
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }

    #[tonic::async_trait]
    impl crate::volume_lease_client::LeaseWitnessReleaser for NoopWitness {
        async fn release(
            &self,
            _volume_id: &str,
            _backend_class: &str,
            _locator: &str,
            _options: &HashMap<String, String>,
            _holder_node_id: &str,
            _epoch: u64,
            _reason: &str,
        ) -> Result<(), ChvError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn nfs_open_with_an_unreachable_cp_is_refused_before_stord() {
        // CP-unreachable fail-closed: an acquire that errors must stop the
        // open at the lease seam. The stord socket is deliberately absent, so
        // reaching stord would surface a different (I/O) error and the exact
        // CP refusal proves the open never got there.
        struct UnreachableAuthority;
        #[tonic::async_trait]
        impl crate::volume_lease_client::VolumeLeaseAuthority for UnreachableAuthority {
            async fn acquire(
                &self,
                _node_id: &str,
                _volume_id: &str,
                _operation_id: &str,
                _purpose: control_plane_node_api::control_plane_node_api::VolumeLeasePurpose,
            ) -> Result<control_plane_node_api::control_plane_node_api::VolumeLease, ChvError>
            {
                Err(ChvError::ControlPlaneUnavailable {
                    reason: "hermetic test: control plane unreachable".to_string(),
                })
            }

            async fn renew(
                &self,
                _node_id: &str,
                _volume_id: &str,
                _epoch: u64,
            ) -> Result<control_plane_node_api::control_plane_node_api::VolumeLease, ChvError>
            {
                Err(ChvError::ControlPlaneUnavailable {
                    reason: "hermetic test: control plane unreachable".to_string(),
                })
            }

            async fn release(
                &self,
                _node_id: &str,
                _volume_id: &str,
                _epoch: u64,
                _reason: &str,
            ) -> Result<(), ChvError> {
                Err(ChvError::ControlPlaneUnavailable {
                    reason: "hermetic test: control plane unreachable".to_string(),
                })
            }

            async fn get(
                &self,
                _volume_id: &str,
            ) -> Result<Option<control_plane_node_api::control_plane_node_api::VolumeLease>, ChvError>
            {
                Err(ChvError::ControlPlaneUnavailable {
                    reason: "hermetic test: control plane unreachable".to_string(),
                })
            }

            async fn report_volume_lease_violation(
                &self,
                _node_id: &str,
                _volume_id: &str,
                _epoch: u64,
                _kind: &str,
                _reason: &str,
            ) -> Result<bool, ChvError> {
                Err(ChvError::ControlPlaneUnavailable {
                    reason: "hermetic test: control plane unreachable".to_string(),
                })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        let manager = VolumeLeaseManager::new(
            Arc::new(UnreachableAuthority),
            Arc::new(NoopWitness),
            "node-1",
            cache,
            None,
        );
        let controller = AgentResourceController::new(
            dir.path().join("missing-stord.sock"),
            dir.path().join("missing-nwd.sock"),
        )
        .with_volume_leases(manager);

        let error = controller
            .open_volume(
                "vol-1",
                "nfs",
                "/mnt/chv-shared/vol-1.img",
                false,
                HashMap::new(),
                Some("op-open"),
            )
            .await
            .expect_err("an unreachable CP must fail the nfs open closed");
        match error {
            ChvError::ControlPlaneUnavailable { reason } => {
                assert!(reason.contains("unreachable"), "{reason}");
            }
            other => panic!("expected ControlPlaneUnavailable, got {other:?}"),
        }
    }

    #[derive(Clone, Default)]
    struct PromotionAuthority {
        rows: Arc<
            StdMutex<HashMap<String, control_plane_node_api::control_plane_node_api::VolumeLease>>,
        >,
        acquires: Arc<std::sync::atomic::AtomicUsize>,
        acquire_requests: Arc<StdMutex<Vec<(String, String, String)>>>,
    }

    #[tonic::async_trait]
    impl crate::volume_lease_client::VolumeLeaseAuthority for PromotionAuthority {
        async fn acquire(
            &self,
            node_id: &str,
            volume_id: &str,
            operation_id: &str,
            purpose: control_plane_node_api::control_plane_node_api::VolumeLeasePurpose,
        ) -> Result<control_plane_node_api::control_plane_node_api::VolumeLease, ChvError> {
            self.acquires
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.acquire_requests.lock().unwrap().push((
                node_id.to_string(),
                volume_id.to_string(),
                format!("{operation_id}:{:?}", purpose),
            ));
            Err(ChvError::LeaseRefused {
                code: "NFS_LEASE_HELD".to_string(),
                volume_id: volume_id.to_string(),
                message: "source still owns the write lease".to_string(),
            })
        }

        async fn renew(
            &self,
            _node_id: &str,
            _volume_id: &str,
            _epoch: u64,
        ) -> Result<control_plane_node_api::control_plane_node_api::VolumeLease, ChvError> {
            Err(ChvError::Internal {
                reason: "unexpected renew".to_string(),
            })
        }

        async fn release(
            &self,
            _node_id: &str,
            _volume_id: &str,
            _epoch: u64,
            _reason: &str,
        ) -> Result<(), ChvError> {
            Ok(())
        }

        async fn get(
            &self,
            volume_id: &str,
        ) -> Result<Option<control_plane_node_api::control_plane_node_api::VolumeLease>, ChvError>
        {
            Ok(self.rows.lock().unwrap().get(volume_id).cloned())
        }

        async fn report_volume_lease_violation(
            &self,
            _node_id: &str,
            _volume_id: &str,
            _epoch: u64,
            _kind: &str,
            _reason: &str,
        ) -> Result<bool, ChvError> {
            Ok(true)
        }
    }

    fn resource_lease_row(
        volume_id: &str,
        owner: &str,
        epoch: u64,
        state: control_plane_node_api::control_plane_node_api::VolumeLeaseState,
    ) -> control_plane_node_api::control_plane_node_api::VolumeLease {
        control_plane_node_api::control_plane_node_api::VolumeLease {
            volume_id: volume_id.to_string(),
            owner_node_id: owner.to_string(),
            epoch,
            state: state as i32,
            operation_id: "op-prepare".to_string(),
            purpose: control_plane_node_api::control_plane_node_api::VolumeLeasePurpose::Write
                as i32,
            acquired_unix_ms: 1,
            renewed_unix_ms: 1,
            expires_unix_ms: chv_common::now_unix_ms() + crate::volume_lease_renewal::LEASE_TTL_MS,
            handoff_destination_node_id: None,
            handoff_epoch: None,
            violation_reason: None,
        }
    }

    /// E09 activation observation through the resource adapter: the second
    /// observation of an already-promoted write grant must still map to
    /// `Ok(true)` (verified via CP `get`, never acquired again), while an
    /// unactivated prepared row maps to `Ok(false)`.
    #[tokio::test]
    async fn promote_standby_volume_reverifies_promoted_and_defers_prepared_rows() {
        use control_plane_node_api::control_plane_node_api::VolumeLeaseState;

        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        {
            let mut cache = cache.lock().await;
            cache.volume_leases.insert(
                "vol-promoted".to_string(),
                crate::cache::LeaseRecordHint {
                    node_id: "node-1".to_string(),
                    epoch: 8,
                    operation_id: "op-prepare".to_string(),
                    expires_unix_ms: chv_common::now_unix_ms()
                        + crate::volume_lease_renewal::LEASE_TTL_MS,
                    backend_class: "nfs".to_string(),
                    locator: "/mnt/chv-shared/vol-promoted.img".to_string(),
                    options: HashMap::new(),
                    purpose: String::new(),
                    handed_off: false,
                },
            );
            let mut prepared = crate::cache::LeaseRecordHint {
                node_id: "node-1".to_string(),
                epoch: 8,
                operation_id: "op-prepare".to_string(),
                expires_unix_ms: chv_common::now_unix_ms()
                    + crate::volume_lease_renewal::LEASE_TTL_MS,
                backend_class: "nfs".to_string(),
                locator: "/mnt/chv-shared/vol-prepared.img".to_string(),
                options: HashMap::new(),
                purpose: crate::cache::LEASE_HINT_PURPOSE_HANDOFF_PREPARE.to_string(),
                handed_off: false,
            };
            prepared.node_id = "node-1".to_string();
            cache
                .volume_leases
                .insert("vol-prepared".to_string(), prepared);
        }
        let authority = PromotionAuthority::default();
        {
            let mut rows = authority.rows.lock().unwrap();
            rows.insert(
                "vol-promoted".to_string(),
                resource_lease_row("vol-promoted", "node-1", 8, VolumeLeaseState::Held),
            );
            let mut prepared_row = resource_lease_row(
                "vol-prepared",
                "node-source",
                7,
                VolumeLeaseState::HandoffPrepared,
            );
            prepared_row.handoff_destination_node_id = Some("node-1".to_string());
            prepared_row.handoff_epoch = Some(8);
            rows.insert("vol-prepared".to_string(), prepared_row);
        }
        let manager = VolumeLeaseManager::new(
            Arc::new(authority.clone()),
            Arc::new(NoopWitness),
            "node-1",
            cache,
            None,
        );
        let controller = AgentResourceController::new(
            dir.path().join("missing-stord.sock"),
            dir.path().join("missing-nwd.sock"),
        )
        .with_volume_leases(manager);

        assert!(controller
            .promote_standby_volume("vol-promoted", Some("op-activate"))
            .await
            .unwrap());
        assert!(controller
            .promote_standby_volume("vol-promoted", Some("op-activate"))
            .await
            .unwrap());
        assert_eq!(
            authority.acquires.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "re-verification of an already-promoted grant must not acquire"
        );
        assert!(!controller
            .promote_standby_volume("vol-prepared", Some("op-activate"))
            .await
            .unwrap());
        assert_eq!(
            authority.acquires.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "only the still-prepared ticket retries its promotion acquire"
        );
        assert_eq!(
            authority.acquire_requests.lock().unwrap().as_slice(),
            [(
                "node-1".to_string(),
                "vol-prepared".to_string(),
                "op-activate:Write".to_string(),
            )],
            "the caller operation id and write purpose reach the CP acquire request"
        );
    }

    #[derive(Clone, Default)]
    struct StandbyOpenAuthority {
        releases: Arc<StdMutex<Vec<(String, u64, String)>>>,
    }

    #[tonic::async_trait]
    impl crate::volume_lease_client::VolumeLeaseAuthority for StandbyOpenAuthority {
        async fn acquire(
            &self,
            _node_id: &str,
            volume_id: &str,
            _operation_id: &str,
            purpose: control_plane_node_api::control_plane_node_api::VolumeLeasePurpose,
        ) -> Result<control_plane_node_api::control_plane_node_api::VolumeLease, ChvError> {
            assert_eq!(
                purpose,
                control_plane_node_api::control_plane_node_api::VolumeLeasePurpose::HandoffPrepare
            );
            let mut row = resource_lease_row(
                volume_id,
                "node-source",
                7,
                control_plane_node_api::control_plane_node_api::VolumeLeaseState::HandoffPrepared,
            );
            row.purpose =
                control_plane_node_api::control_plane_node_api::VolumeLeasePurpose::HandoffPrepare
                    as i32;
            row.handoff_destination_node_id = Some("node-1".to_string());
            row.handoff_epoch = Some(8);
            Ok(row)
        }

        async fn renew(
            &self,
            _node_id: &str,
            _volume_id: &str,
            _epoch: u64,
        ) -> Result<control_plane_node_api::control_plane_node_api::VolumeLease, ChvError> {
            Err(ChvError::Internal {
                reason: "unexpected renew in standby open test".to_string(),
            })
        }

        async fn release(
            &self,
            _node_id: &str,
            volume_id: &str,
            epoch: u64,
            reason: &str,
        ) -> Result<(), ChvError> {
            self.releases
                .lock()
                .unwrap()
                .push((volume_id.to_string(), epoch, reason.to_string()));
            Ok(())
        }

        async fn get(
            &self,
            _volume_id: &str,
        ) -> Result<Option<control_plane_node_api::control_plane_node_api::VolumeLease>, ChvError>
        {
            Ok(None)
        }

        async fn report_volume_lease_violation(
            &self,
            _node_id: &str,
            _volume_id: &str,
            _epoch: u64,
            _kind: &str,
            _reason: &str,
        ) -> Result<bool, ChvError> {
            Ok(true)
        }
    }

    /// A failed duplicate standby open must only abandon its own reserved
    /// reference. It must not decrement the first live standby open or release
    /// the prepared ticket/cached hint that live open still depends on, for
    /// either a stord connect failure or a stord open failure.
    #[tokio::test]
    async fn failed_duplicate_standby_open_keeps_live_prepared_open_and_ticket() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        let authority = Arc::new(StandbyOpenAuthority::default());
        let manager = VolumeLeaseManager::new(
            authority.clone(),
            Arc::new(NoopWitness),
            "node-1",
            cache.clone(),
            None,
        );
        let opts = HashMap::new();
        let locator = "/mnt/chv-shared/vol-1.img";
        let sink = RecordingStord::default();
        let socket = spawn_recording_stord(&dir, sink).await;
        let controller = AgentResourceController::new(socket, dir.path().join("nwd.sock"))
            .with_volume_leases(manager.clone());
        controller
            .open_volume_standby("vol-1", "nfs", locator, opts.clone(), Some("op-standby-1"))
            .await
            .expect("first standby open establishes the live prepared open");
        assert_eq!(manager.prepared_open_count("vol-1"), 1);
        let live_hint_identity = cache.lock().await.volume_leases.get("vol-1").map(|hint| {
            (
                hint.node_id.clone(),
                hint.epoch,
                hint.is_prepared(),
                hint.locator.clone(),
            )
        });
        assert_eq!(
            live_hint_identity,
            Some(("node-1".to_string(), 8, true, locator.to_string())),
            "the first standby open persisted the prepared ticket"
        );
        assert!(authority.releases.lock().unwrap().is_empty());

        // Duplicate attempt 1: stord connect fails.
        let failing_connect = AgentResourceController::new(
            dir.path().join("missing-stord.sock"),
            dir.path().join("missing-nwd.sock"),
        )
        .with_volume_leases(manager.clone());
        failing_connect
            .open_volume_standby("vol-1", "nfs", locator, opts.clone(), Some("op-standby-2"))
            .await
            .expect_err("duplicate standby open with unreachable stord must fail");
        assert_eq!(manager.prepared_open_count("vol-1"), 1);
        assert!(manager.has_prepared_open("vol-1"));
        assert!(
            authority.releases.lock().unwrap().is_empty(),
            "a failed duplicate connect must not release the live CP ticket"
        );
        assert_eq!(
            cache.lock().await.volume_leases.get("vol-1").map(|hint| (
                hint.node_id.clone(),
                hint.epoch,
                hint.is_prepared(),
                hint.locator.clone(),
            )),
            live_hint_identity,
            "a failed duplicate connect must not clear the live prepared hint"
        );

        // Duplicate attempt 2: stord is reachable but refuses the open.
        let failing_sink = RecordingStord::default();
        *failing_sink.open_error.lock().unwrap() = Some("open refused".to_string());
        let failing_socket = spawn_recording_stord(&dir, failing_sink).await;
        let failing_open =
            AgentResourceController::new(failing_socket, dir.path().join("nwd.sock"))
                .with_volume_leases(manager.clone());
        failing_open
            .open_volume_standby("vol-1", "nfs", locator, opts, Some("op-standby-3"))
            .await
            .expect_err("duplicate standby open with stord refusal must fail");
        assert_eq!(manager.prepared_open_count("vol-1"), 1);
        assert!(manager.has_prepared_open("vol-1"));
        assert!(
            authority.releases.lock().unwrap().is_empty(),
            "a failed duplicate open must not release the live CP ticket"
        );
        assert_eq!(
            cache.lock().await.volume_leases.get("vol-1").map(|hint| (
                hint.node_id.clone(),
                hint.epoch,
                hint.is_prepared(),
                hint.locator.clone(),
            )),
            live_hint_identity,
            "a failed duplicate open must not clear the live prepared hint"
        );

        // The original live open still owns the only reference and releases
        // the ticket exactly once when it closes.
        manager
            .release("vol-1", REASON_VM_DELETE)
            .await
            .expect("closing the live standby open releases its ticket");
        assert_eq!(manager.prepared_open_count("vol-1"), 0);
        assert_eq!(
            authority.releases.lock().unwrap().as_slice(),
            [("vol-1".to_string(), 8, REASON_VM_DELETE.to_string())]
        );
        assert!(cache.lock().await.volume_leases.is_empty());
    }

    #[tokio::test]
    async fn nfs_open_with_a_manager_acquires_and_sends_the_exact_grant() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");
        let sink = RecordingStord::default();
        let recorded = sink.leases.clone();
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(stord_proto::storage_service_server::StorageServiceServer::new(sink))
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .unwrap();
        });

        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        let manager = VolumeLeaseManager::new(
            Arc::new(GrantingAuthority),
            Arc::new(NoopWitness),
            "node-1",
            cache.clone(),
            None,
        );
        let controller = AgentResourceController::new(socket, dir.path().join("nwd.sock"))
            .with_volume_leases(manager);

        let (opened_volume, attachment_handle, export_path) = controller
            .open_volume(
                "vol-1",
                "nfs",
                "/mnt/chv-shared/vol-1.img",
                false,
                HashMap::new(),
                Some("op-open"),
            )
            .await
            .expect("a manager-authorized nfs open succeeds");

        assert_eq!(opened_volume, "vol-1");
        assert_eq!(attachment_handle, "handle-1");
        assert_eq!(export_path, "");
        let (grant_epoch, grant_holder, grant_operation) = {
            let leases = recorded.lock().unwrap();
            let grant = leases[0].as_ref().expect("open carries a lease grant");
            (
                grant.lease_epoch,
                grant.lease_holder_node_id.clone(),
                grant.lease_operation_id.clone(),
            )
        };
        assert_eq!(grant_epoch, 7);
        assert_eq!(grant_holder, "node-1");
        assert_eq!(grant_operation, "op-open");
        assert_eq!(
            cache
                .lock()
                .await
                .volume_leases
                .get("vol-1")
                .map(|hint| hint.epoch),
            Some(7)
        );
    }

    #[tokio::test]
    async fn nfs_read_only_open_through_the_core_seam_is_refused_before_any_grant_or_stord_call() {
        let dir = tempfile::tempdir().unwrap();
        // Both sockets are deliberately absent: reaching the CP or stord
        // would surface a different error, so the exact typed refusal
        // proves neither was contacted.
        let acquires = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let witness_releases = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let authority = CountingAuthority {
            acquires: acquires.clone(),
        };
        let witness = CountingWitness {
            releases: witness_releases.clone(),
        };
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        let manager = VolumeLeaseManager::new(
            Arc::new(authority),
            Arc::new(witness),
            "node-1",
            cache.clone(),
            None,
        );
        let controller = AgentResourceController::new(
            dir.path().join("missing-stord.sock"),
            dir.path().join("missing-nwd.sock"),
        )
        .with_volume_leases(manager);

        let error = controller
            .open_volume(
                "vol-ro",
                "nfs",
                "/mnt/chv-shared/vol-ro.img",
                true,
                HashMap::new(),
                Some("op-ro"),
            )
            .await
            .expect_err("a read-only nfs open has no v1 shared-reader mode");
        match error {
            ChvError::InvalidArgument { field, reason } => {
                assert_eq!(field, "read_only");
                assert!(
                    reason.contains("NFS_READ_ONLY_UNSUPPORTED:"),
                    "the exact refusal code must survive the Core seam: {reason}"
                );
                assert!(reason.contains("vol-ro"), "{reason}");
            }
            other => panic!("expected InvalidArgument, got {other:?}"),
        }
        assert_eq!(
            acquires.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "no CP grant may be acquired for a read-only nfs disk"
        );
        assert_eq!(
            witness_releases.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "no export-witness call may happen for a refused read-only open"
        );
        assert!(
            cache.lock().await.volume_leases.is_empty(),
            "no lease hint may be persisted for a refused read-only open"
        );
    }

    #[derive(Clone, Default)]
    struct RecordingReleaseAuthority {
        releases: Arc<StdMutex<Vec<(String, u64, String)>>>,
        fail_release: bool,
    }

    #[tonic::async_trait]
    impl crate::volume_lease_client::VolumeLeaseAuthority for RecordingReleaseAuthority {
        async fn acquire(
            &self,
            _node_id: &str,
            _volume_id: &str,
            _operation_id: &str,
            _purpose: control_plane_node_api::control_plane_node_api::VolumeLeasePurpose,
        ) -> Result<control_plane_node_api::control_plane_node_api::VolumeLease, ChvError> {
            Err(ChvError::Internal {
                reason: "unexpected acquire in delete test".to_string(),
            })
        }

        async fn renew(
            &self,
            _node_id: &str,
            _volume_id: &str,
            _epoch: u64,
        ) -> Result<control_plane_node_api::control_plane_node_api::VolumeLease, ChvError> {
            Err(ChvError::Internal {
                reason: "unexpected renew in delete test".to_string(),
            })
        }

        async fn release(
            &self,
            _node_id: &str,
            volume_id: &str,
            epoch: u64,
            reason: &str,
        ) -> Result<(), ChvError> {
            if self.fail_release {
                return Err(ChvError::ControlPlaneUnavailable {
                    reason: "hermetic test: release unavailable".to_string(),
                });
            }
            self.releases
                .lock()
                .unwrap()
                .push((volume_id.to_string(), epoch, reason.to_string()));
            Ok(())
        }

        async fn get(
            &self,
            _volume_id: &str,
        ) -> Result<Option<control_plane_node_api::control_plane_node_api::VolumeLease>, ChvError>
        {
            Ok(None)
        }

        async fn report_volume_lease_violation(
            &self,
            _node_id: &str,
            _volume_id: &str,
            _epoch: u64,
            _kind: &str,
            _reason: &str,
        ) -> Result<bool, ChvError> {
            Ok(true)
        }
    }

    async fn seed_lease_hint(
        cache: &Arc<tokio::sync::Mutex<NodeCache>>,
        volume_id: &str,
        owner_node_id: &str,
        backend_class: &str,
        locator: &str,
        options: HashMap<String, String>,
    ) {
        let mut cache = cache.lock().await;
        cache.volume_leases.insert(
            volume_id.to_string(),
            crate::cache::LeaseRecordHint {
                node_id: owner_node_id.to_string(),
                epoch: 7,
                operation_id: "op-seed".to_string(),
                expires_unix_ms: 1_700_000_030_000,
                backend_class: backend_class.to_string(),
                locator: locator.to_string(),
                options,
                purpose: String::new(),
                handed_off: false,
            },
        );
    }

    async fn spawn_recording_stord(dir: &tempfile::TempDir, sink: RecordingStord) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let socket = dir.path().join(format!(
            "stord-{}.sock",
            NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        ));
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(stord_proto::storage_service_server::StorageServiceServer::new(sink))
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .unwrap();
        });
        socket
    }

    #[tokio::test]
    async fn provision_volume_forwards_the_validated_local_request_to_stord() {
        let dir = tempfile::tempdir().unwrap();
        let sink = RecordingStord::default();
        let create_calls = sink.create_calls.clone();
        let socket = spawn_recording_stord(&dir, sink).await;
        let controller = AgentResourceController::new(socket, dir.path().join("nwd.sock"));
        let options = HashMap::from([
            ("image_type".to_string(), "raw".to_string()),
            ("migratable".to_string(), "true".to_string()),
        ]);

        let provisioned = controller
            .provision_volume(
                "vol-create",
                "local",
                "vol-create.img",
                options.clone(),
                4096,
                Some("op-create-1"),
            )
            .await
            .expect("validated provision forwards to stord");
        assert_eq!(provisioned.volume_id, "vol-create");
        assert_eq!(provisioned.export_kind, "raw");
        assert_eq!(provisioned.size_bytes, 4096);
        let calls = create_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].meta.as_ref().map(|m| m.operation_id.as_str()),
            Some("op-create-1")
        );
        assert_eq!(calls[0].volume_id, "vol-create");
        assert_eq!(calls[0].size_bytes, 4096);
        let backend = calls[0].backend.as_ref().expect("backend");
        assert_eq!(backend.backend_class, "local");
        assert_eq!(backend.locator, "vol-create.img");
        assert_eq!(backend.options, options);
    }

    #[tokio::test]
    async fn provision_volume_refuses_invalid_shapes_before_stord() {
        let dir = tempfile::tempdir().unwrap();
        let sink = RecordingStord::default();
        let create_calls = sink.create_calls.clone();
        let socket = spawn_recording_stord(&dir, sink).await;
        let controller = AgentResourceController::new(socket, dir.path().join("nwd.sock"));
        let max_plus_one = chv_hypervisor_api::resources::MAX_VOLUME_BYTES as u64 + 1;
        type ProvisionCase<'a> = (
            &'a str,
            &'a str,
            &'a str,
            &'a str,
            HashMap<String, String>,
            u64,
            Option<&'a str>,
        );
        let cases: Vec<ProvisionCase<'_>> = vec![
            (
                "unsafe volume id",
                "../vol",
                "local",
                "../vol.img",
                HashMap::new(),
                4096,
                Some("op-1"),
            ),
            (
                "unknown class",
                "vol-1",
                "bogus",
                "vol-1.img",
                HashMap::new(),
                4096,
                Some("op-1"),
            ),
            (
                "non-local class",
                "vol-1",
                "lvm",
                "vol-1.img",
                HashMap::new(),
                4096,
                Some("op-1"),
            ),
            (
                "non-canonical locator",
                "vol-1",
                "local",
                "other.img",
                HashMap::new(),
                4096,
                Some("op-1"),
            ),
            (
                "zero size",
                "vol-1",
                "local",
                "vol-1.img",
                HashMap::new(),
                0,
                Some("op-1"),
            ),
            (
                "oversized",
                "vol-1",
                "local",
                "vol-1.img",
                HashMap::new(),
                max_plus_one,
                Some("op-1"),
            ),
            (
                "missing operation id",
                "vol-1",
                "local",
                "vol-1.img",
                HashMap::new(),
                4096,
                None,
            ),
            (
                "blank operation id",
                "vol-1",
                "local",
                "vol-1.img",
                HashMap::new(),
                4096,
                Some("  "),
            ),
            (
                "nfs option",
                "vol-1",
                "local",
                "vol-1.img",
                HashMap::from([("nfs_mount_path".to_string(), "/mnt/x".to_string())]),
                4096,
                Some("op-1"),
            ),
            (
                "unknown option",
                "vol-1",
                "local",
                "vol-1.img",
                HashMap::from([("unexpected".to_string(), "1".to_string())]),
                4096,
                Some("op-1"),
            ),
            (
                "qcow2 image",
                "vol-1",
                "local",
                "vol-1.img",
                HashMap::from([("image_type".to_string(), "qcow2".to_string())]),
                4096,
                Some("op-1"),
            ),
            (
                "unknown image",
                "vol-1",
                "local",
                "vol-1.img",
                HashMap::from([("image_type".to_string(), "vmdk".to_string())]),
                4096,
                Some("op-1"),
            ),
            (
                "invalid migratable",
                "vol-1",
                "local",
                "vol-1.img",
                HashMap::from([("migratable".to_string(), "maybe".to_string())]),
                4096,
                Some("op-1"),
            ),
        ];
        for (label, volume_id, class, locator, options, size, op) in cases {
            let error = controller
                .provision_volume(volume_id, class, locator, options, size, op)
                .await
                .expect_err(label);
            assert!(
                matches!(error, ChvError::InvalidArgument { .. }),
                "{label} must be InvalidArgument, got {error:?}"
            );
        }
        assert!(
            create_calls.lock().unwrap().is_empty(),
            "validation refusals must never reach stord"
        );
    }

    #[derive(Clone, Default)]
    struct ConfirmationAuthority {
        rows: Arc<
            StdMutex<HashMap<String, control_plane_node_api::control_plane_node_api::VolumeLease>>,
        >,
        calls: Arc<StdMutex<Vec<String>>>,
    }

    #[tonic::async_trait]
    impl crate::volume_lease_client::VolumeLeaseAuthority for ConfirmationAuthority {
        async fn acquire(
            &self,
            _node_id: &str,
            volume_id: &str,
            _operation_id: &str,
            _purpose: control_plane_node_api::control_plane_node_api::VolumeLeasePurpose,
        ) -> Result<control_plane_node_api::control_plane_node_api::VolumeLease, ChvError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("acquire:{volume_id}"));
            Err(ChvError::Internal {
                reason: "witness confirmation must not acquire".to_string(),
            })
        }

        async fn renew(
            &self,
            _node_id: &str,
            volume_id: &str,
            _epoch: u64,
        ) -> Result<control_plane_node_api::control_plane_node_api::VolumeLease, ChvError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("renew:{volume_id}"));
            Err(ChvError::Internal {
                reason: "witness confirmation must not renew".to_string(),
            })
        }

        async fn release(
            &self,
            _node_id: &str,
            volume_id: &str,
            _epoch: u64,
            reason: &str,
        ) -> Result<(), ChvError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("release:{volume_id}:{reason}"));
            Ok(())
        }

        async fn get(
            &self,
            volume_id: &str,
        ) -> Result<Option<control_plane_node_api::control_plane_node_api::VolumeLease>, ChvError>
        {
            self.calls.lock().unwrap().push(format!("get:{volume_id}"));
            Ok(self.rows.lock().unwrap().get(volume_id).cloned())
        }

        async fn report_volume_lease_violation(
            &self,
            _node_id: &str,
            volume_id: &str,
            _epoch: u64,
            kind: &str,
            _reason: &str,
        ) -> Result<bool, ChvError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("violation:{volume_id}:{kind}"));
            Ok(true)
        }
    }

    fn promoted_resource_hint(
        volume_id: &str,
        epoch: u64,
        operation_id: &str,
        options: HashMap<String, String>,
    ) -> crate::cache::LeaseRecordHint {
        crate::cache::LeaseRecordHint {
            node_id: "node-1".to_string(),
            epoch,
            operation_id: operation_id.to_string(),
            expires_unix_ms: chv_common::now_unix_ms() + crate::volume_lease_renewal::LEASE_TTL_MS,
            backend_class: "nfs".to_string(),
            locator: format!("/mnt/chv-shared/{volume_id}.img"),
            options,
            purpose: String::new(),
            handed_off: false,
        }
    }

    /// #1395 destination confirmation: after promotion the adapter performs a
    /// normal lease-bearing stord open with the exact promoted write grant
    /// (destination holder, E+1, persisted promoted operation id, CP expiry),
    /// exact locator/options and operation id, WITHOUT closing or releasing
    /// the standby handle/grant first.
    #[tokio::test]
    async fn confirm_promoted_standby_volume_opens_exact_grant_without_release() {
        use control_plane_node_api::control_plane_node_api::VolumeLeaseState;

        let dir = tempfile::tempdir().unwrap();
        let sink = RecordingStord::default();
        let open_calls = sink.open_calls.clone();
        let release_calls = sink.release_calls.clone();
        let events = sink.events.clone();
        let socket = spawn_recording_stord(&dir, sink).await;
        let options = HashMap::from([
            ("image_type".to_string(), "raw".to_string()),
            ("migratable".to_string(), "true".to_string()),
        ]);
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        cache.lock().await.volume_leases.insert(
            "vol-1".to_string(),
            promoted_resource_hint("vol-1", 8, "legacy-source-op", options.clone()),
        );
        let authority = ConfirmationAuthority::default();
        let mut row = resource_lease_row("vol-1", "node-1", 8, VolumeLeaseState::Held);
        row.operation_id = "legacy-source-op".to_string();
        let row_expiry = row.expires_unix_ms;
        authority
            .rows
            .lock()
            .unwrap()
            .insert("vol-1".to_string(), row);
        let witness_releases = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let manager = VolumeLeaseManager::new(
            Arc::new(authority.clone()),
            Arc::new(CountingWitness {
                releases: witness_releases.clone(),
            }),
            "node-1",
            cache.clone(),
            None,
        );
        let controller = AgentResourceController::new(socket, dir.path().join("nwd.sock"))
            .with_volume_leases(manager);

        controller
            .confirm_promoted_standby_volume("vol-1", Some("op-activate"))
            .await
            .expect("promoted confirmation open succeeds");

        {
            let calls = open_calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            let open = &calls[0];
            assert_eq!(open.volume_id, "vol-1");
            assert_eq!(
                open.meta.as_ref().map(|meta| meta.operation_id.as_str()),
                Some("op-activate")
            );
            assert_eq!(open.backend.as_ref().unwrap().backend_class, "nfs");
            assert_eq!(
                open.backend.as_ref().unwrap().locator,
                "/mnt/chv-shared/vol-1.img"
            );
            let mut expected_options = options.clone();
            expected_options.insert("volume_id".to_string(), "vol-1".to_string());
            assert_eq!(open.backend.as_ref().unwrap().options, expected_options);
            assert!(!open.standby, "confirmation is a normal promoted open");
            assert!(open.attachment_id.is_empty());
            let lease = open.lease.as_ref().expect("exact promoted grant");
            assert_eq!(lease.lease_epoch, 8);
            assert_eq!(lease.lease_holder_node_id, "node-1");
            assert_eq!(lease.lease_operation_id, "legacy-source-op");
            assert_eq!(lease.lease_expires_unix_ms, row_expiry);
        }
        assert!(
            events.lock().unwrap().is_empty(),
            "confirmation must not close/detach/release the standby handle first"
        );
        assert!(release_calls.lock().unwrap().is_empty());
        assert_eq!(
            authority.calls.lock().unwrap().as_slice(),
            ["get:vol-1"],
            "confirmation only reads the CP row; it never acquires/releases"
        );
        assert_eq!(
            witness_releases.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        assert_eq!(
            cache.lock().await.volume_leases.get("vol-1").unwrap().epoch,
            8,
            "promoted hint is retained for renewal"
        );
    }

    /// #1395: a failed confirmation open fails closed, retains the promoted
    /// hint/authority, and causes no close/detach/release; both stord refusal
    /// and unreachable stord paths behave the same way.
    #[tokio::test]
    async fn confirm_promoted_standby_volume_failure_retains_authority_without_release() {
        use control_plane_node_api::control_plane_node_api::VolumeLeaseState;

        let dir = tempfile::tempdir().unwrap();
        let options = HashMap::from([("image_type".to_string(), "raw".to_string())]);
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        let hint = promoted_resource_hint("vol-1", 8, "legacy-source-op", options);
        cache
            .lock()
            .await
            .volume_leases
            .insert("vol-1".to_string(), hint.clone());
        let authority = ConfirmationAuthority::default();
        let mut row = resource_lease_row("vol-1", "node-1", 8, VolumeLeaseState::Held);
        row.operation_id = "legacy-source-op".to_string();
        authority
            .rows
            .lock()
            .unwrap()
            .insert("vol-1".to_string(), row);
        let witness_releases = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let manager = VolumeLeaseManager::new(
            Arc::new(authority.clone()),
            Arc::new(CountingWitness {
                releases: witness_releases.clone(),
            }),
            "node-1",
            cache.clone(),
            None,
        );

        let sinking = RecordingStord::default();
        *sinking.open_error.lock().unwrap() = Some("witness unavailable".to_string());
        let release_calls = sinking.release_calls.clone();
        let events = sinking.events.clone();
        let socket = spawn_recording_stord(&dir, sinking).await;
        let controller = AgentResourceController::new(socket, dir.path().join("nwd.sock"))
            .with_volume_leases(manager.clone());
        controller
            .confirm_promoted_standby_volume("vol-1", Some("op-activate"))
            .await
            .expect_err("stord refusal must surface");
        assert!(release_calls.lock().unwrap().is_empty());
        assert!(
            events.lock().unwrap().is_empty(),
            "failed confirmation must not close/release the standby handle"
        );

        let missing = AgentResourceController::new(
            dir.path().join("missing-stord.sock"),
            dir.path().join("missing-nwd.sock"),
        )
        .with_volume_leases(manager.clone());
        missing
            .confirm_promoted_standby_volume("vol-1", Some("op-activate"))
            .await
            .expect_err("unreachable stord must fail confirmation");

        // Missing operation id / missing manager fail closed before any open.
        controller
            .confirm_promoted_standby_volume("vol-1", None)
            .await
            .expect_err("confirmation requires an operation id");
        AgentResourceController::new(dir.path().join("missing.sock"), dir.path().join("nwd.sock"))
            .confirm_promoted_standby_volume("vol-1", Some("op-activate"))
            .await
            .expect_err("confirmation requires a lease manager");

        assert_eq!(
            cache.lock().await.volume_leases.get("vol-1"),
            Some(&hint),
            "failed confirmation retains the promoted hint"
        );
        assert!(
            authority
                .calls
                .lock()
                .unwrap()
                .iter()
                .all(|call| call.starts_with("get:")),
            "confirmation failure never acquires or releases authority: {:?}",
            authority.calls.lock().unwrap()
        );
        assert_eq!(
            witness_releases.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
    }

    /// #1395 / E09 source retirement: remove source epoch-E hints/handles
    /// (including a session discovered only through stord after a restart),
    /// detach and non-releasing-close only this source VM's local sessions,
    /// never contact the CP or release the witness, leave other VMs alone,
    /// and replay idempotently across a restart.
    #[tokio::test]
    async fn retire_migration_source_volumes_cleans_local_state_without_release() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache.json");
        let sink = RecordingStord::default();
        let events = sink.events.clone();
        let release_calls = sink.release_calls.clone();
        let detach_calls = sink.detach_calls.clone();
        *sink.sessions.lock().unwrap() = vec![
            stord_proto::VolumeSession {
                volume_id: "vol-1".to_string(),
                vm_id: "vm-1".to_string(),
                attachment_handle: "h1".to_string(),
                export_kind: "nfs".to_string(),
                export_path: String::new(),
                runtime_status: "attached".to_string(),
            },
            stord_proto::VolumeSession {
                volume_id: "vol-session-only".to_string(),
                vm_id: "vm-1".to_string(),
                attachment_handle: "hs".to_string(),
                export_kind: "nfs".to_string(),
                export_path: String::new(),
                runtime_status: "attached".to_string(),
            },
            stord_proto::VolumeSession {
                volume_id: "vol-unrelated".to_string(),
                vm_id: "vm-other".to_string(),
                attachment_handle: "ho".to_string(),
                export_kind: "nfs".to_string(),
                export_path: String::new(),
                runtime_status: "attached".to_string(),
            },
        ];
        let socket = spawn_recording_stord(&dir, sink).await;
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        {
            let mut cache = cache.lock().await;
            cache.observe_vm_attachment(
                "vm-1",
                &["vol-1".to_string(), "vol-prepared".to_string()],
                &[],
            );
            cache.observe_vm_attachment("vm-other", &["vol-unrelated".to_string()], &[]);
            cache.volume_leases.insert(
                "vol-1".to_string(),
                promoted_resource_hint("vol-1", 7, "op-open-1", HashMap::new()),
            );
            cache.volume_leases.insert(
                "vol-session-only".to_string(),
                promoted_resource_hint("vol-session-only", 7, "op-open-s", HashMap::new()),
            );
            cache.volume_leases.insert(
                "vol-unrelated".to_string(),
                promoted_resource_hint("vol-unrelated", 7, "op-open-o", HashMap::new()),
            );
            let mut prepared =
                promoted_resource_hint("vol-prepared", 8, "op-prepare", HashMap::new());
            prepared.purpose = crate::cache::LEASE_HINT_PURPOSE_HANDOFF_PREPARE.to_string();
            cache
                .volume_leases
                .insert("vol-prepared".to_string(), prepared);
            cache
                .volume_handles
                .insert("vol-1".to_string(), "h1".to_string());
            cache
                .volume_handles
                .insert("vol-session-only".to_string(), "hs".to_string());
            cache
                .volume_handles
                .insert("vol-unrelated".to_string(), "ho".to_string());
            cache.save(&cache_path).await.unwrap();
        }
        let authority = ConfirmationAuthority::default();
        let witness_releases = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let manager = VolumeLeaseManager::new(
            Arc::new(authority.clone()),
            Arc::new(CountingWitness {
                releases: witness_releases.clone(),
            }),
            "node-1",
            cache.clone(),
            Some(cache_path.clone()),
        );
        let controller = AgentResourceController::new(socket.clone(), dir.path().join("nwd.sock"))
            .with_volume_leases(manager);

        controller
            .retire_migration_source_volumes("vm-1", Some("op-send"))
            .await
            .expect("source retirement succeeds");

        {
            let cache = cache.lock().await;
            assert!(!cache.volume_leases.contains_key("vol-1"));
            assert!(
                !cache.volume_leases.contains_key("vol-session-only"),
                "a hint discovered through stord's session table is also retired"
            );
            assert!(!cache.volume_handles.contains_key("vol-1"));
            assert!(!cache.volume_handles.contains_key("vol-session-only"));
            assert_eq!(
                cache
                    .volume_leases
                    .get("vol-unrelated")
                    .map(|hint| hint.epoch),
                Some(7),
                "another VM attached to this node is not retired"
            );
            assert!(cache
                .volume_leases
                .get("vol-prepared")
                .unwrap()
                .is_prepared());
            assert_eq!(
                cache
                    .volume_handles
                    .get("vol-unrelated")
                    .map(String::as_str),
                Some("ho")
            );
        }
        let log = events.lock().unwrap().clone();
        assert_eq!(
            log,
            vec![
                "detach:vol-1:vm-1".to_string(),
                "close:vol-1:h1".to_string(),
                "detach:vol-session-only:vm-1".to_string(),
                "close:vol-session-only:hs".to_string(),
            ],
            "each source session is detached then non-releasing closed; unrelated session untouched"
        );
        {
            let calls = detach_calls.lock().unwrap();
            assert_eq!(calls.len(), 2);
            assert!(calls.iter().all(|call| !call.force));
            assert!(calls.iter().all(|call| call
                .meta
                .as_ref()
                .is_some_and(|meta| meta.operation_id == "op-send")));
        }
        assert!(release_calls.lock().unwrap().is_empty());
        assert!(authority.calls.lock().unwrap().is_empty());
        assert_eq!(
            witness_releases.load(std::sync::atomic::Ordering::SeqCst),
            0
        );

        // Replay on a fresh runtime after restart (no in-memory side effects)
        // is idempotent and makes no CP/witness/release calls.
        let restarted_cache = Arc::new(tokio::sync::Mutex::new(
            NodeCache::load(&cache_path).await.unwrap(),
        ));
        let restarted_manager = VolumeLeaseManager::new(
            Arc::new(authority.clone()),
            Arc::new(CountingWitness {
                releases: witness_releases.clone(),
            }),
            "node-1",
            restarted_cache.clone(),
            Some(cache_path.clone()),
        );
        let restarted = AgentResourceController::new(socket, dir.path().join("nwd.sock"))
            .with_volume_leases(restarted_manager);
        restarted
            .retire_migration_source_volumes("vm-1", Some("op-send"))
            .await
            .expect("replayed retirement is idempotent");
        assert_eq!(
            events.lock().unwrap().len(),
            4,
            "no live source session remains to detach/close"
        );
        assert!(detach_calls.lock().unwrap().len() == 2);
        assert!(release_calls.lock().unwrap().is_empty());
        assert!(authority.calls.lock().unwrap().is_empty());
        assert_eq!(
            witness_releases.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        assert!(!restarted_cache
            .lock()
            .await
            .volume_leases
            .contains_key("vol-1"));
    }

    /// #1395: a session-only source volume whose detach succeeded but whose
    /// close failed once leaves a detached session with no `vm_id`. The
    /// pending-retirement cache record persisted before stord cleanup lets a
    /// restarted replay match and close that detached candidate, clear the
    /// pending record, and never release CP/witness authority.
    #[tokio::test]
    async fn retire_migration_source_volumes_retries_detached_session_only_after_close_failure_without_release(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache.json");
        let sink = RecordingStord::default();
        let events = sink.events.clone();
        let sessions = sink.sessions.clone();
        let release_calls = sink.release_calls.clone();
        let detach_calls = sink.detach_calls.clone();
        *sink.close_error.lock().unwrap() = Some("one-shot close failure".to_string());
        *sink.sessions.lock().unwrap() = vec![stord_proto::VolumeSession {
            volume_id: "vol-session-only".to_string(),
            vm_id: "vm-1".to_string(),
            attachment_handle: "hs".to_string(),
            export_kind: "nfs".to_string(),
            export_path: String::new(),
            runtime_status: "attached".to_string(),
        }];
        let socket = spawn_recording_stord(&dir, sink).await;
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        {
            let mut cache = cache.lock().await;
            // Deliberately absent from the VM attachment projection: the
            // volume is only discoverable from stord's session table plus its
            // stale source hint/handle.
            cache.volume_leases.insert(
                "vol-session-only".to_string(),
                promoted_resource_hint("vol-session-only", 7, "op-open-s", HashMap::new()),
            );
            cache
                .volume_handles
                .insert("vol-session-only".to_string(), "hs".to_string());
            cache.save(&cache_path).await.unwrap();
        }
        let authority = ConfirmationAuthority::default();
        let witness_releases = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let manager = VolumeLeaseManager::new(
            Arc::new(authority.clone()),
            Arc::new(CountingWitness {
                releases: witness_releases.clone(),
            }),
            "node-1",
            cache.clone(),
            Some(cache_path.clone()),
        );
        let controller = AgentResourceController::new(socket.clone(), dir.path().join("nwd.sock"))
            .with_volume_leases(manager);

        controller
            .retire_migration_source_volumes("vm-1", Some("op-send"))
            .await
            .expect_err("one-shot close failure surfaces a retirement error");

        {
            let cache = cache.lock().await;
            assert!(
                !cache.volume_leases.contains_key("vol-session-only"),
                "the handed-off hint is forgotten immediately so renewal stays silent"
            );
            assert!(!cache.volume_handles.contains_key("vol-session-only"));
            let pending = cache
                .pending_source_retirements
                .get("vm-1")
                .expect("pending retirement record survives partial cleanup");
            assert_eq!(pending.operation_id, "op-send");
            assert_eq!(pending.volume_ids, vec!["vol-session-only".to_string()]);
        }
        {
            // The stord session was detached before the failed close, so it
            // no longer carries the source vm_id.
            let live = sessions.lock().unwrap();
            assert_eq!(live.len(), 1);
            assert!(live[0].vm_id.is_empty());
            assert_eq!(live[0].runtime_status, "detached");
            assert_eq!(live[0].attachment_handle, "hs");
        }

        // Replay on a fresh runtime after restart (loading the persisted cache)
        // must find the detached session via the pending volume ids and finish
        // the close.
        let restarted_cache = Arc::new(tokio::sync::Mutex::new(
            NodeCache::load(&cache_path).await.unwrap(),
        ));
        let restarted_manager = VolumeLeaseManager::new(
            Arc::new(authority.clone()),
            Arc::new(CountingWitness {
                releases: witness_releases.clone(),
            }),
            "node-1",
            restarted_cache.clone(),
            Some(cache_path.clone()),
        );
        let restarted = AgentResourceController::new(socket, dir.path().join("nwd.sock"))
            .with_volume_leases(restarted_manager);
        restarted
            .retire_migration_source_volumes("vm-1", Some("op-send"))
            .await
            .expect("replay closes the detached session-only handle");

        assert!(restarted_cache
            .lock()
            .await
            .pending_source_retirements
            .is_empty());
        assert!(
            sessions.lock().unwrap().is_empty(),
            "the detached session-only handle is closed on replay"
        );
        assert_eq!(
            events.lock().unwrap().as_slice(),
            [
                "detach:vol-session-only:vm-1".to_string(),
                "close:vol-session-only:hs".to_string(),
                "close:vol-session-only:hs".to_string(),
            ],
            "fail once after detach, then close the detached session on replay without detaching again"
        );
        assert_eq!(detach_calls.lock().unwrap().len(), 1);
        assert!(release_calls.lock().unwrap().is_empty());
        assert!(authority.calls.lock().unwrap().is_empty());
        assert_eq!(
            witness_releases.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        let reloaded = NodeCache::load(&cache_path).await.unwrap();
        assert!(reloaded.pending_source_retirements.is_empty());
        assert!(reloaded.volume_leases.is_empty());
    }

    /// #1395: even when stord cannot be reached to list/clean sessions, the
    /// source still marks and forgets its handed-off projection hints (so
    /// renewal cannot act on stale E) and never touches CP/witness authority.
    #[tokio::test]
    async fn retire_migration_source_volumes_forgets_handed_off_hints_when_stord_unreachable() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache.json");
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        {
            let mut cache = cache.lock().await;
            cache.observe_vm_attachment("vm-1", &["vol-1".to_string()], &[]);
            cache.volume_leases.insert(
                "vol-1".to_string(),
                promoted_resource_hint("vol-1", 7, "op-open", HashMap::new()),
            );
            cache
                .volume_handles
                .insert("vol-1".to_string(), "h1".to_string());
            cache.save(&cache_path).await.unwrap();
        }
        let authority = ConfirmationAuthority::default();
        let witness_releases = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let manager = VolumeLeaseManager::new(
            Arc::new(authority.clone()),
            Arc::new(CountingWitness {
                releases: witness_releases.clone(),
            }),
            "node-1",
            cache.clone(),
            Some(cache_path.clone()),
        );
        let controller = AgentResourceController::new(
            dir.path().join("missing-stord.sock"),
            dir.path().join("nwd.sock"),
        )
        .with_volume_leases(manager);
        controller
            .retire_migration_source_volumes("vm-1", Some("op-send"))
            .await
            .expect_err("unreachable stord surfaces a retirement error");
        assert!(cache.lock().await.volume_leases.is_empty());
        assert!(!cache.lock().await.volume_handles.contains_key("vol-1"));
        let reloaded = NodeCache::load(&cache_path).await.unwrap();
        assert!(reloaded.volume_leases.is_empty());
        assert!(authority.calls.lock().unwrap().is_empty());
        assert_eq!(
            witness_releases.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
    }

    #[tokio::test]
    async fn destroy_volume_closes_unattached_sessions_then_forwards_validated_request() {
        let dir = tempfile::tempdir().unwrap();
        let sink = RecordingStord::default();
        *sink.sessions.lock().unwrap() = vec![
            stord_proto::VolumeSession {
                volume_id: "vol-del".to_string(),
                vm_id: String::new(),
                attachment_handle: "h-open".to_string(),
                export_kind: "local".to_string(),
                export_path: String::new(),
                runtime_status: "open".to_string(),
            },
            stord_proto::VolumeSession {
                volume_id: "vol-del".to_string(),
                vm_id: "vm-1".to_string(),
                attachment_handle: "h-attached".to_string(),
                export_kind: "local".to_string(),
                export_path: String::new(),
                runtime_status: "attached".to_string(),
            },
            stord_proto::VolumeSession {
                volume_id: "vol-other".to_string(),
                vm_id: String::new(),
                attachment_handle: "h-other".to_string(),
                export_kind: "local".to_string(),
                export_path: String::new(),
                runtime_status: "open".to_string(),
            },
        ];
        let events = sink.events.clone();
        let destroy_calls = sink.destroy_calls.clone();
        let socket = spawn_recording_stord(&dir, sink).await;
        let controller = AgentResourceController::new(socket, dir.path().join("nwd.sock"));

        controller
            .destroy_volume(
                "vol-del",
                "local",
                "vol-del.img",
                HashMap::new(),
                Some("op-del"),
            )
            .await
            .expect("valid detached destroy succeeds");

        assert_eq!(
            events.lock().unwrap().as_slice(),
            ["close:vol-del:h-open", "destroy:vol-del"],
            "only unattached matching sessions close, and close precedes destroy"
        );
        let calls = destroy_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let backend = calls[0].backend.as_ref().expect("backend locator");
        assert_eq!(calls[0].volume_id, "vol-del");
        assert_eq!(backend.backend_class, "local");
        assert_eq!(backend.locator, "vol-del.img");
        assert!(backend.options.is_empty());
    }

    #[tokio::test]
    async fn destroy_volume_surfaces_stord_in_band_refusal_as_typed_volume_in_use() {
        let dir = tempfile::tempdir().unwrap();
        let sink = RecordingStord::default();
        *sink.destroy_response.lock().unwrap() = Some(stord_proto::Result {
            status: "error".to_string(),
            error_code: "VOLUME_IN_USE".to_string(),
            human_summary: "live session still holds volume".to_string(),
        });
        let socket = spawn_recording_stord(&dir, sink).await;
        let controller = AgentResourceController::new(socket, dir.path().join("nwd.sock"));
        let error = controller
            .destroy_volume(
                "vol-busy",
                "local",
                "vol-busy.img",
                HashMap::new(),
                Some("op-busy"),
            )
            .await
            .expect_err("stord refusal must surface");
        assert!(
            matches!(error, ChvError::VolumeInUse { ref volume_id, .. } if volume_id == "vol-busy"),
            "expected VolumeInUse, got {error:?}"
        );
    }

    #[tokio::test]
    async fn destroy_volume_releases_nfs_lease_with_volume_delete_reason_before_destroy() {
        let dir = tempfile::tempdir().unwrap();
        let sink = RecordingStord::default();
        let destroy_calls = sink.destroy_calls.clone();
        let events = sink.events.clone();
        let socket = spawn_recording_stord(&dir, sink).await;

        let options = chv_hypervisor_api::resources::nfs_locator_options(
            "/mnt/chv-shared",
            "0x5f3a1c2b0000000a",
            "raw",
            false,
        )
        .unwrap();
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        {
            let mut guard = cache.lock().await;
            guard.volume_leases.insert(
                "vol-nfs".to_string(),
                crate::cache::LeaseRecordHint {
                    node_id: "node-1".to_string(),
                    epoch: 7,
                    operation_id: "op-seed".to_string(),
                    expires_unix_ms: 1_700_000_030_000,
                    backend_class: "nfs".to_string(),
                    locator: "/mnt/chv-shared/vol-nfs.img".to_string(),
                    options: options.clone(),
                    purpose: String::new(),
                    handed_off: false,
                },
            );
        }
        let authority = RecordingReleaseAuthority::default();
        let releases = authority.releases.clone();
        let manager = VolumeLeaseManager::new(
            Arc::new(authority),
            Arc::new(NoopWitness),
            "node-1",
            cache.clone(),
            None,
        );
        let controller = AgentResourceController::new(socket, dir.path().join("nwd.sock"))
            .with_volume_leases(manager);

        controller
            .destroy_volume(
                "vol-nfs",
                "nfs",
                "/mnt/chv-shared/vol-nfs.img",
                options.clone(),
                Some("op-del-nfs"),
            )
            .await
            .expect("leased nfs destroy succeeds after release");

        assert_eq!(
            releases.lock().unwrap().as_slice(),
            [(
                "vol-nfs".to_string(),
                7,
                crate::volume_lease_client::REASON_VOLUME_DELETE.to_string()
            )]
        );
        assert!(
            !cache.lock().await.volume_leases.contains_key("vol-nfs"),
            "the released lease hint must be cleared"
        );
        assert_eq!(
            events.lock().unwrap().as_slice(),
            ["destroy:vol-nfs"],
            "destroy follows the lease release"
        );
        let calls = destroy_calls.lock().unwrap();
        let backend = calls[0].backend.as_ref().expect("backend");
        assert_eq!(backend.backend_class, "nfs");
        assert_eq!(backend.locator, "/mnt/chv-shared/vol-nfs.img");
        assert_eq!(backend.options, options);
    }

    #[tokio::test]
    async fn destroy_volume_refuses_when_lease_release_fails_or_live_authority_remains() {
        let dir = tempfile::tempdir().unwrap();
        let sink = RecordingStord::default();
        let destroy_calls = sink.destroy_calls.clone();
        let socket = spawn_recording_stord(&dir, sink).await;

        let nfs_opts = chv_hypervisor_api::resources::nfs_locator_options(
            "/mnt/chv-shared",
            "0x5f3a1c2b0000000a",
            "raw",
            false,
        )
        .unwrap();
        // Release failure stops before destroy.
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        seed_lease_hint(
            &cache,
            "vol-fail",
            "node-1",
            "nfs",
            "/mnt/chv-shared/vol-fail.img",
            nfs_opts.clone(),
        )
        .await;
        let authority = RecordingReleaseAuthority {
            fail_release: true,
            ..Default::default()
        };
        let manager = VolumeLeaseManager::new(
            Arc::new(authority),
            Arc::new(NoopWitness),
            "node-1",
            cache.clone(),
            None,
        );
        let controller = AgentResourceController::new(socket.clone(), dir.path().join("nwd.sock"))
            .with_volume_leases(manager);
        let error = controller
            .destroy_volume(
                "vol-fail",
                "nfs",
                "/mnt/chv-shared/vol-fail.img",
                nfs_opts.clone(),
                Some("op-fail"),
            )
            .await
            .expect_err("failed release must block destroy");
        assert!(
            matches!(error, ChvError::ControlPlaneUnavailable { .. }),
            "expected release failure, got {error:?}"
        );
        assert!(destroy_calls.lock().unwrap().is_empty());

        // A cached hint that release refuses to clear (foreign owner) leaves
        // authority behind and blocks destroy.
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        seed_lease_hint(
            &cache,
            "vol-foreign",
            "node-2",
            "nfs",
            "/mnt/chv-shared/vol-foreign.img",
            nfs_opts.clone(),
        )
        .await;
        let manager = VolumeLeaseManager::new(
            Arc::new(RecordingReleaseAuthority::default()),
            Arc::new(NoopWitness),
            "node-1",
            cache.clone(),
            None,
        );
        let controller = AgentResourceController::new(socket.clone(), dir.path().join("nwd.sock"))
            .with_volume_leases(manager);
        let error = controller
            .destroy_volume(
                "vol-foreign",
                "nfs",
                "/mnt/chv-shared/vol-foreign.img",
                nfs_opts.clone(),
                Some("op-foreign"),
            )
            .await
            .expect_err("remaining cached epoch must block destroy");
        assert!(
            matches!(error, ChvError::VolumeInUse { ref volume_id, .. } if volume_id == "vol-foreign"),
            "expected VolumeInUse, got {error:?}"
        );
        assert!(destroy_calls.lock().unwrap().is_empty());

        // A second same-epoch live open remains after one release and blocks
        // destroy before stord sees the request.
        let sink = RecordingStord::default();
        let destroy_calls = sink.destroy_calls.clone();
        let socket2 = spawn_recording_stord(&dir, sink).await;
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        let manager = VolumeLeaseManager::new(
            Arc::new(GrantingAuthority),
            Arc::new(NoopWitness),
            "node-1",
            cache.clone(),
            None,
        );
        let controller = AgentResourceController::new(socket2, dir.path().join("nwd.sock"))
            .with_volume_leases(manager);
        for op in ["op-open-1", "op-open-2"] {
            controller
                .open_volume(
                    "vol-live",
                    "nfs",
                    "/mnt/chv-shared/vol-live.img",
                    false,
                    nfs_opts.clone(),
                    Some(op),
                )
                .await
                .expect("same-epoch re-open succeeds");
        }
        let error = controller
            .destroy_volume(
                "vol-live",
                "nfs",
                "/mnt/chv-shared/vol-live.img",
                nfs_opts,
                Some("op-live-del"),
            )
            .await
            .expect_err("remaining live open must block destroy");
        assert!(
            matches!(error, ChvError::VolumeInUse { ref volume_id, .. } if volume_id == "vol-live"),
            "expected VolumeInUse, got {error:?}"
        );
        assert!(destroy_calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn snapshot_delete_refuses_live_or_cached_lease_authority_without_releasing() {
        let dir = tempfile::tempdir().unwrap();

        // A restored cache hint is authority even without a live open. Use a
        // missing stord socket: the only acceptable error is the lease fence,
        // and the hint must remain untouched (no release side effect).
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        seed_lease_hint(
            &cache,
            "vol-cached-lease",
            "node-1",
            "nfs",
            "/mnt/chv-shared/vol-cached-lease.img",
            HashMap::new(),
        )
        .await;
        let manager = VolumeLeaseManager::new(
            Arc::new(RecordingReleaseAuthority::default()),
            Arc::new(NoopWitness),
            "node-1",
            cache.clone(),
            None,
        );
        let controller = AgentResourceController::new(
            dir.path().join("missing-stord.sock"),
            dir.path().join("missing-nwd.sock"),
        )
        .with_volume_leases(manager);
        let error = controller
            .delete_volume_snapshot(
                "vol-cached-lease",
                "snap-1",
                Some("op-delete-snap"),
                Some(1),
            )
            .await
            .expect_err("cached lease authority must block snapshot deletion");
        assert!(
            matches!(error, ChvError::VolumeInUse { ref volume_id, .. } if volume_id == "vol-cached-lease"),
            "expected VolumeInUse, got {error:?}"
        );
        assert!(
            cache
                .lock()
                .await
                .volume_leases
                .contains_key("vol-cached-lease"),
            "snapshot deletion must never release or clear lease authority"
        );

        // A live open is independently fatal even if no cached hint is needed.
        let sink = RecordingStord::default();
        let delete_snapshot_calls = sink.delete_snapshot_calls.clone();
        let socket = spawn_recording_stord(&dir, sink).await;
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        let manager = VolumeLeaseManager::new(
            Arc::new(GrantingAuthority),
            Arc::new(NoopWitness),
            "node-1",
            cache.clone(),
            None,
        );
        let controller = AgentResourceController::new(socket, dir.path().join("nwd.sock"))
            .with_volume_leases(manager.clone());
        let nfs_opts = chv_hypervisor_api::resources::nfs_locator_options(
            "/mnt/chv-shared",
            "0x5f3a1c2b0000000a",
            "raw",
            false,
        )
        .unwrap();
        controller
            .open_volume(
                "vol-live-lease",
                "nfs",
                "/mnt/chv-shared/vol-live-lease.img",
                false,
                nfs_opts,
                Some("op-open-live"),
            )
            .await
            .expect("lease-authorized open succeeds");
        assert!(manager.has_live_open("vol-live-lease"));

        let error = controller
            .delete_volume_snapshot("vol-live-lease", "snap-1", Some("op-delete-live"), Some(1))
            .await
            .expect_err("a live lease open must block snapshot deletion");
        assert!(
            matches!(error, ChvError::VolumeInUse { ref volume_id, .. } if volume_id == "vol-live-lease"),
            "expected VolumeInUse, got {error:?}"
        );
        assert!(
            delete_snapshot_calls.lock().unwrap().is_empty(),
            "the lease refusal must happen before any stord delete"
        );
        assert!(
            manager.has_live_open("vol-live-lease"),
            "snapshot deletion must not close the live open"
        );
        assert!(
            cache
                .lock()
                .await
                .volume_leases
                .contains_key("vol-live-lease"),
            "snapshot deletion must not release the lease"
        );
    }

    #[tokio::test]
    async fn snapshot_delete_sends_one_core_request_with_detached_and_exists_fences() {
        let dir = tempfile::tempdir().unwrap();
        let sink = RecordingStord::default();
        let delete_snapshot_calls = sink.delete_snapshot_calls.clone();
        let socket = spawn_recording_stord(&dir, sink).await;
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        let manager = VolumeLeaseManager::new(
            Arc::new(RecordingReleaseAuthority::default()),
            Arc::new(NoopWitness),
            "node-1",
            cache.clone(),
            None,
        );
        let controller = AgentResourceController::new(socket, dir.path().join("nwd.sock"))
            .with_volume_leases(manager);

        controller
            .delete_volume_snapshot("vol-clean", "snap-1", Some("op-delete-clean"), Some(7))
            .await
            .expect("lease-clean local snapshot delete reaches stord");

        {
            let calls = delete_snapshot_calls.lock().unwrap();
            assert_eq!(calls.len(), 1, "exactly one stord call is allowed");
            let request = &calls[0];
            assert_eq!(request.volume_id, "vol-clean");
            assert_eq!(request.snapshot_name, "snap-1");
            assert!(request.require_detached);
            assert!(request.require_exists);
            assert_eq!(request.expected_generation, 7);
            assert_eq!(
                request.meta.as_ref().map(|meta| meta.operation_id.as_str()),
                Some("op-delete-clean")
            );
        }
        assert!(
            cache.lock().await.volume_leases.is_empty(),
            "a local snapshot delete must not acquire or release lease state"
        );
    }

    #[test]
    fn destroy_volume_validation_accepts_known_classes_and_rejects_unsafe_shapes() {
        use chv_hypervisor_api::resources::{nfs_locator_options, nfs_volume_locator};

        // Valid shapes pass.
        validate_destroy_volume_request("vol-1", "local", "vol-1.img", &HashMap::new())
            .expect("local");
        validate_destroy_volume_request(
            "vol-1",
            "lvm",
            "/dev/mapper/chv-vg-vol-1",
            &HashMap::new(),
        )
        .expect("lvm");
        let mut normalized = HashMap::new();
        normalized.insert("image_type".to_string(), "raw".to_string());
        validate_destroy_volume_request("vol-1", "iscsi", "vol-1.img", &normalized)
            .expect("non-nfs with normalized image_type");
        let nfs_options =
            nfs_locator_options("/mnt/chv-shared", "0x5f3a1c2b0000000a", "raw", true).unwrap();
        let nfs_locator = nfs_volume_locator("/mnt/chv-shared", "vol-1")
            .unwrap()
            .to_string_lossy()
            .into_owned();
        validate_destroy_volume_request("vol-1", "nfs", &nfs_locator, &nfs_options).expect("nfs");

        // Unsafe/incoherent shapes fail closed.
        type DestroyCase<'a> = (&'a str, String, &'a str, String, HashMap<String, String>);
        let mut cases: Vec<DestroyCase<'_>> = vec![
            (
                "unsafe volume id",
                "../vol-1".to_string(),
                "local",
                "vol-1.img".to_string(),
                HashMap::new(),
            ),
            (
                "unknown class",
                "vol-1".to_string(),
                "bogus",
                "vol-1.img".to_string(),
                HashMap::new(),
            ),
            (
                "local traversal locator",
                "vol-1".to_string(),
                "local",
                "/etc/passwd".to_string(),
                HashMap::new(),
            ),
            (
                "local wrong suffix",
                "vol-1".to_string(),
                "local",
                "vol-2.img".to_string(),
                HashMap::new(),
            ),
            (
                "lvm wrong prefix",
                "vol-1".to_string(),
                "lvm",
                "/dev/vol-1".to_string(),
                HashMap::new(),
            ),
            (
                "lvm traversal",
                "vol-1".to_string(),
                "lvm",
                "/dev/mapper/../vol-1".to_string(),
                HashMap::new(),
            ),
            (
                "local carrying nfs options",
                "vol-1".to_string(),
                "local",
                "vol-1.img".to_string(),
                nfs_options.clone(),
            ),
            (
                "non-nfs invalid image type",
                "vol-1".to_string(),
                "lvm",
                "/dev/mapper/chv-vg-vol-1".to_string(),
                HashMap::from([("image_type".to_string(), "vmdk".to_string())]),
            ),
            (
                "nfs missing options",
                "vol-1".to_string(),
                "nfs",
                nfs_locator.clone(),
                HashMap::new(),
            ),
            (
                "nfs locator mismatch",
                "vol-1".to_string(),
                "nfs",
                "/mnt/chv-shared/other.img".to_string(),
                nfs_options.clone(),
            ),
            (
                "nfs relative mount option",
                "vol-1".to_string(),
                "nfs",
                nfs_locator.clone(),
                HashMap::from([
                    ("nfs_mount_path".to_string(), "relative".to_string()),
                    ("nfs_fsid".to_string(), "0x1".to_string()),
                    ("image_type".to_string(), "raw".to_string()),
                    ("migratable".to_string(), "false".to_string()),
                ]),
            ),
            (
                "nfs bad migratable",
                "vol-1".to_string(),
                "nfs",
                nfs_locator.clone(),
                {
                    let mut options = nfs_options.clone();
                    options.insert("migratable".to_string(), "yes".to_string());
                    options
                },
            ),
        ];
        // Move cases out via drain to keep clippy happy about needless
        // collect; each row is consumed once.
        for (label, volume_id, class, locator, options) in cases.drain(..) {
            let error = validate_destroy_volume_request(&volume_id, class, &locator, &options)
                .expect_err(label);
            assert!(
                matches!(error, ChvError::InvalidArgument { .. }),
                "{label} must be InvalidArgument, got {error:?}"
            );
        }
    }

    #[tokio::test]
    async fn volume_in_use_any_attachment_blocks_stopped_vm_projected_disk_and_handle() {
        let mut cache = NodeCache::new("node-1");
        cache.observe_vm_attachment("vm-stopped", &["vol-stopped".to_string()], &[]);
        cache.store_fragment(
            "vm",
            "vm-stopped",
            fragment(
                "vm-stopped",
                r#"{"name":"vm-stopped","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null",
                    "disks":[],"nics":[],"desired_state":"Stopped"}"#,
            ),
        );
        cache.store_fragment(
            "vm",
            "vm-projected",
            fragment(
                "vm-projected",
                r#"{"name":"vm-projected","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null",
                    "disks":[{"volume_id":"vol-projected"}],"nics":[],"desired_state":"Stopped"}"#,
            ),
        );
        cache
            .volume_handles
            .insert("vol-handle".to_string(), "handle-1".to_string());
        let oracle = NodeCacheVolumeInUse::new(Arc::new(tokio::sync::Mutex::new(cache)));

        assert_eq!(
            oracle.any_attachment("vol-stopped").await.as_deref(),
            Some("vm-stopped"),
            "a stopped VM attachment still blocks delete"
        );
        assert_eq!(
            oracle.any_attachment("vol-projected").await.as_deref(),
            Some("vm-projected"),
            "a projected disk spec blocks delete even at Stopped"
        );
        assert_eq!(
            oracle.any_attachment("vol-handle").await.as_deref(),
            Some("<cached-volume-handle>")
        );
        assert_eq!(
            oracle.any_attachment("vol-free").await,
            None,
            "a clean volume has no attachment evidence"
        );

        let mut unparseable = NodeCache::new("node-1");
        unparseable.observe_vm_attachment("vm-unparseable", &[], &[]);
        unparseable.store_fragment(
            "vm",
            "vm-unparseable",
            fragment("vm-unparseable", "{not json"),
        );
        let oracle = NodeCacheVolumeInUse::new(Arc::new(tokio::sync::Mutex::new(unparseable)));
        assert_eq!(
            oracle.any_attachment("vol-free").await.as_deref(),
            Some("vm-unparseable:unparseable-fragment"),
            "an unparseable fragment must fail closed for deletion"
        );
    }

    #[tokio::test]
    async fn node_cache_volume_generation_oracle_is_node_bound_and_fail_closed() {
        let mut cache = NodeCache::new("node-1");
        cache.record_observed_volume_generation("vol-gen", "7");
        let shared = Arc::new(tokio::sync::Mutex::new(cache));
        let oracle = NodeCacheVolumeGeneration::new(shared.clone());
        assert_eq!(oracle.observed_generation("vol-gen").await, Some(7));
        assert_eq!(oracle.observed_generation("vol-missing").await, None);

        {
            let mut guard = shared.lock().await;
            guard.set_node_id("node-2");
        }
        assert_eq!(
            oracle.observed_generation("vol-gen").await,
            None,
            "a node identity change must invalidate old observations"
        );

        {
            let mut guard = shared.lock().await;
            guard.observed_volume_generations.insert(
                "vol-zero".to_string(),
                crate::cache::ObservedVolumeGeneration {
                    node_id: "node-2".to_string(),
                    generation: "0".to_string(),
                },
            );
            guard.observed_volume_generations.insert(
                "vol-bad".to_string(),
                crate::cache::ObservedVolumeGeneration {
                    node_id: "node-2".to_string(),
                    generation: "not-a-number".to_string(),
                },
            );
        }
        assert_eq!(oracle.observed_generation("vol-zero").await, None);
        assert_eq!(oracle.observed_generation("vol-bad").await, None);
    }

    fn valid_resize_request() -> VolumeResizeRequest {
        VolumeResizeRequest {
            attached_vm_id: None,
            online: false,
            attachment_id: None,
            volume_id: "vol-resize".to_string(),
            backend_class: "local".to_string(),
            locator: "vol-resize.img".to_string(),
            options: HashMap::from([
                ("image_type".to_string(), "raw".to_string()),
                ("migratable".to_string(), "true".to_string()),
            ]),
            expected_old_size_bytes: 4096,
            new_size_bytes: 8192,
            expected_generation: 3,
            owner_id: "u-operator".to_string(),
            volume_kind: "data".to_string(),
            image_type: Some("raw".to_string()),
            operation_id: "op-resize-1".to_string(),
        }
    }

    #[test]
    fn resize_volume_request_validation_accepts_qualified_local_raw_growth_only() {
        validate_resize_volume_request(&valid_resize_request()).expect("valid resize");
        let mut bare = valid_resize_request();
        bare.options.clear();
        bare.image_type = None;
        validate_resize_volume_request(&bare).expect("absent image type defaults raw");
    }

    #[test]
    fn resize_volume_request_validation_refuses_unqualified_shapes_before_stord() {
        let max_plus_one = chv_hypervisor_api::resources::MAX_VOLUME_BYTES as u64 + 1;
        type ResizeMutator = Box<dyn Fn(&mut VolumeResizeRequest)>;
        let cases: Vec<(&str, ResizeMutator)> = vec![
            (
                "unsafe volume id",
                Box::new(|r| r.volume_id = "../vol".into()),
            ),
            ("unsafe owner", Box::new(|r| r.owner_id = "../owner".into())),
            ("non-data kind", Box::new(|r| r.volume_kind = "root".into())),
            (
                "non-local class",
                Box::new(|r| r.backend_class = "lvm".into()),
            ),
            (
                "canonical locator",
                Box::new(|r| r.locator = "other.img".into()),
            ),
            ("zero generation", Box::new(|r| r.expected_generation = 0)),
            (
                "empty operation id",
                Box::new(|r| r.operation_id = "  ".into()),
            ),
            ("zero old size", Box::new(|r| r.expected_old_size_bytes = 0)),
            ("zero new size", Box::new(|r| r.new_size_bytes = 0)),
            ("equal size", Box::new(|r| r.new_size_bytes = 4096)),
            ("shrink", Box::new(|r| r.new_size_bytes = 2048)),
            (
                "oversized old",
                Box::new(move |r| {
                    r.expected_old_size_bytes = max_plus_one;
                    r.new_size_bytes = max_plus_one + 1;
                }),
            ),
            (
                "oversized new",
                Box::new(move |r| r.new_size_bytes = max_plus_one),
            ),
            (
                "nfs option",
                Box::new(|r| {
                    r.options.insert("nfs_mount_path".into(), "/mnt/x".into());
                }),
            ),
            (
                "unknown option",
                Box::new(|r| {
                    r.options.insert("unexpected".into(), "1".into());
                }),
            ),
            (
                "qcow2 option",
                Box::new(|r| {
                    r.options.insert("image_type".into(), "qcow2".into());
                }),
            ),
            (
                "unknown image option",
                Box::new(|r| {
                    r.options.insert("image_type".into(), "vmdk".into());
                }),
            ),
            (
                "qcow2 field",
                Box::new(|r| r.image_type = Some("qcow2".into())),
            ),
            (
                "invalid migratable option",
                Box::new(|r| {
                    r.options.insert("migratable".into(), "yes".into());
                }),
            ),
        ];
        for (label, mutate) in cases {
            let mut request = valid_resize_request();
            mutate(&mut request);
            let error = validate_resize_volume_request(&request)
                .expect_err(&format!("{label} must be refused"));
            assert!(
                matches!(error, ChvError::InvalidArgument { .. }),
                "{label} must be InvalidArgument, got {error:?}"
            );
        }
    }

    #[test]
    fn restore_volume_snapshot_validation_requires_canonical_ids_operation_and_generation() {
        validate_restore_volume_snapshot_request("vol-a", "snap-1", Some("op-1"), Some(3))
            .expect("valid restore request");
        type RestoreCase<'a> = (&'a str, &'a str, &'a str, Option<&'a str>, Option<u64>);
        let long_snapshot = "a".repeat(256);
        let cases: Vec<RestoreCase<'_>> = vec![
            ("unsafe volume", "../vol", "snap-1", Some("op-1"), Some(3)),
            ("unsafe snapshot", "vol-a", "../snap", Some("op-1"), Some(3)),
            ("empty snapshot", "vol-a", "", Some("op-1"), Some(3)),
            (
                "whitespace snapshot",
                "vol-a",
                " snap-1 ",
                Some("op-1"),
                Some(3),
            ),
            (
                "prefixed snapshot",
                "vol-a",
                "snapshot_name=snap-1",
                Some("op-1"),
                Some(3),
            ),
            ("missing operation", "vol-a", "snap-1", None, Some(3)),
            ("empty operation", "vol-a", "snap-1", Some("  "), Some(3)),
            ("missing generation", "vol-a", "snap-1", Some("op-1"), None),
            ("zero generation", "vol-a", "snap-1", Some("op-1"), Some(0)),
            (
                "generation exceeds signed journal bound",
                "vol-a",
                "snap-1",
                Some("op-1"),
                Some(i64::MAX as u64 + 1),
            ),
            (
                "snapshot name exceeds 255 bytes",
                "vol-a",
                &long_snapshot,
                Some("op-1"),
                Some(3),
            ),
        ];
        for (label, volume_id, snapshot_name, operation_id, generation) in cases {
            let error = validate_restore_volume_snapshot_request(
                volume_id,
                snapshot_name,
                operation_id,
                generation,
            )
            .expect_err(label);
            assert!(
                matches!(error, ChvError::InvalidArgument { .. }),
                "{label}: expected InvalidArgument, got {error:?}"
            );
        }
    }

    #[tokio::test]
    async fn restore_volume_snapshot_forwards_detached_exists_and_generation_fences() {
        let dir = tempfile::tempdir().unwrap();
        let sink = RecordingStord::default();
        let restore_calls = sink.restore_snapshot_calls.clone();
        let socket = spawn_recording_stord(&dir, sink).await;
        let controller = AgentResourceController::new(socket, dir.path().join("nwd.sock"));
        let result = controller
            .restore_volume_snapshot("vol-a", "snap-1", Some("op-restore-1"), Some(7))
            .await;
        match result {
            Err(ChvError::BackendUnavailable { backend, reason }) => {
                assert_eq!(backend, "stord");
                assert!(
                    reason.contains("not implemented"),
                    "expected stord unimplemented probe, got {reason}"
                );
            }
            other => panic!("validated restore must reach stord: {other:?}"),
        }
        let calls = restore_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        let request = &calls[0];
        assert_eq!(
            request.meta.as_ref().map(|meta| meta.operation_id.as_str()),
            Some("op-restore-1")
        );
        assert_eq!(request.volume_id, "vol-a");
        assert_eq!(request.snapshot_name, "snap-1");
        assert!(request.require_detached);
        assert!(request.require_exists);
        assert_eq!(request.expected_generation, 7);
    }

    #[tokio::test]
    async fn restore_volume_snapshot_refuses_live_or_cached_lease_before_stord() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        seed_lease_hint(
            &cache,
            "vol-cached",
            "node-1",
            "nfs",
            "/mnt/chv-shared/vol-cached.img",
            HashMap::new(),
        )
        .await;
        let manager = VolumeLeaseManager::new(
            Arc::new(RecordingReleaseAuthority::default()),
            Arc::new(NoopWitness),
            "node-1",
            cache.clone(),
            None,
        );
        let controller = AgentResourceController::new(
            dir.path().join("missing-stord.sock"),
            dir.path().join("missing-nwd.sock"),
        )
        .with_volume_leases(manager.clone());
        let error = controller
            .restore_volume_snapshot("vol-cached", "snap-1", Some("op-restore"), Some(7))
            .await
            .expect_err("cached lease authority must block snapshot restore");
        assert!(
            matches!(error, ChvError::VolumeInUse { ref volume_id, .. } if volume_id == "vol-cached"),
            "expected VolumeInUse, got {error:?}"
        );
        assert!(
            cache.lock().await.volume_leases.contains_key("vol-cached"),
            "snapshot restore must never release or clear lease authority"
        );

        let sink = RecordingStord::default();
        let restore_calls = sink.restore_snapshot_calls.clone();
        let socket = spawn_recording_stord(&dir, sink).await;
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        let manager = VolumeLeaseManager::new(
            Arc::new(GrantingAuthority),
            Arc::new(NoopWitness),
            "node-1",
            cache.clone(),
            None,
        );
        let controller = AgentResourceController::new(socket, dir.path().join("nwd.sock"))
            .with_volume_leases(manager.clone());
        let nfs_opts = chv_hypervisor_api::resources::nfs_locator_options(
            "/mnt/chv-shared",
            "0x5f3a1c2b0000000a",
            "raw",
            false,
        )
        .unwrap();
        controller
            .open_volume(
                "vol-live-lease",
                "nfs",
                "/mnt/chv-shared/vol-live-lease.img",
                false,
                nfs_opts,
                Some("op-open-live"),
            )
            .await
            .expect("lease-authorized open succeeds");
        assert!(manager.has_live_open("vol-live-lease"));
        let error = controller
            .restore_volume_snapshot("vol-live-lease", "snap-1", Some("op-restore-live"), Some(7))
            .await
            .expect_err("a live lease open must block snapshot restore");
        assert!(
            matches!(error, ChvError::VolumeInUse { ref volume_id, .. } if volume_id == "vol-live-lease"),
            "expected VolumeInUse, got {error:?}"
        );
        assert!(
            restore_calls.lock().unwrap().is_empty(),
            "the lease refusal must happen before any stord restore"
        );
        assert!(manager.has_live_open("vol-live-lease"));
    }

    #[tokio::test]
    async fn resize_volume_forwards_validated_local_request_to_stord() {
        let dir = tempfile::tempdir().unwrap();
        let sink = RecordingStord::default();
        let socket = spawn_recording_stord(&dir, sink).await;
        let controller = AgentResourceController::new(socket, dir.path().join("nwd.sock"));
        // RecordingStord answers resize_volume with Unimplemented; the
        // transport error proves the controller's validation passed and
        // forwarded the request to stord.
        let result = controller.resize_volume(valid_resize_request()).await;
        match result {
            Err(ChvError::BackendUnavailable { backend, reason }) => {
                assert_eq!(backend, "stord");
                assert!(
                    reason.contains("not implemented"),
                    "expected stord unimplemented probe, got {reason}"
                );
            }
            other => panic!("validated resize must reach stord: {other:?}"),
        }
    }

    struct OnlineResizeUnknownEvidence;

    #[async_trait::async_trait]
    impl chv_agent_runtime_ch::core_runtime::VolumeInUseOracle for OnlineResizeUnknownEvidence {
        async fn running_attachment(&self, _volume_id: &str) -> Option<String> {
            None
        }

        async fn any_attachment(&self, _volume_id: &str) -> Option<String> {
            Some("<fail-closed-any-attachment>".to_string())
        }

        async fn resize_online_attachment(
            &self,
            volume_id: &str,
            attachment_id: &str,
        ) -> chv_agent_runtime_ch::core_runtime::ResizeAttachmentEvidence {
            if volume_id == "vol-online-outcome-unknown"
                && attachment_id == "disk-online-outcome-unknown"
            {
                chv_agent_runtime_ch::core_runtime::ResizeAttachmentEvidence::OnlineAttached {
                    vm_id: "vm-online-outcome-unknown".to_string(),
                    attachment_id: attachment_id.to_string(),
                    desired_power_state: Some("Running".to_string()),
                    observed_power_state: Some("Running".to_string()),
                }
            } else {
                chv_agent_runtime_ch::core_runtime::ResizeAttachmentEvidence::Refused {
                    reason: "unexpected online resize evidence request".to_string(),
                }
            }
        }
    }

    struct FixedOnlineResizeGeneration;

    #[async_trait::async_trait]
    impl chv_agent_runtime_ch::core_runtime::VolumeGenerationOracle for FixedOnlineResizeGeneration {
        async fn observed_generation(&self, volume_id: &str) -> Option<u64> {
            (volume_id == "vol-online-outcome-unknown").then_some(3)
        }
    }

    fn online_resize_vm_definition(vm_id: &str) -> cellhv_core_types::VmDefinition {
        cellhv_core_types::VmDefinition {
            balloon: None,
            id: cellhv_core_types::VmId::new(vm_id).unwrap(),
            display_name: None,
            description: None,
            labels: std::collections::BTreeMap::new(),
            name: format!("{vm_id}-guest"),
            boot: cellhv_core_types::BootSpec::new("/kernel").unwrap(),
            compute: cellhv_core_types::ComputeSpec::new(2, 1024).unwrap(),
            storage: Vec::new(),
            networks: Vec::new(),
            requested_power_state: cellhv_core_types::RequestedPowerState::Stopped,
            observed_power_state: cellhv_core_types::ObservedPowerState::Unknown,
            resource_version: cellhv_core_types::ResourceVersion::ONE,
            cloud_init_userdata: None,
            hypervisor_tuning: None,
            vsock: None,
            platform: None,
            media: Vec::new(),
            boot_order: Vec::new(),
        }
    }

    /// ADR-053 O2a finding B: stord's proto `OUTCOME_UNKNOWN` for an online
    /// resize post-growth commit failure must survive the real
    /// `AgentResourceController -> StordClient::resize_volume_scoped ->
    /// map_prepare_result` boundary as `ChvError::OutcomeUnknown`, so the Core
    /// runtime returns `RuntimeFailure::Ambiguous` and retains the durable
    /// operation/claim for inspection instead of terminalising as
    /// `INVALID_REQUEST`.
    #[tokio::test]
    async fn online_resize_stord_outcome_unknown_is_ambiguous_and_retains_claim() {
        use cellhv_core_executor::{CoreVmRuntime, RuntimeFailure};
        use cellhv_core_operations::{
            Acceptance, AttemptToken, AuthorityActor, ClaimResult, MutationCommand,
            OperationService, RestartDisposition, SubmitMutation,
        };
        use cellhv_core_types::{
            HostId, HostIdentity, IdempotencyKey, ObservedPowerState, OperationId,
            OperationRequestMetadata, OperationStatus, ResourceVersion, StorageAttachmentRef, VmId,
            VolumeId,
        };
        use chv_agent_runtime_ch::core_runtime::CloudHypervisorCoreRuntime;
        use chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter;
        use std::os::unix::fs::PermissionsExt;

        const VOLUME_ID: &str = "vol-online-outcome-unknown";
        const VM_ID: &str = "vm-online-outcome-unknown";
        const ATTACHMENT_ID: &str = "disk-online-outcome-unknown";
        const OP_ID: &str = "op-online-stord-outcome-unknown";

        let dir = tempfile::tempdir().unwrap();
        let sink = RecordingStord::default();
        let resize_calls = sink.resize_calls.clone();
        let pending_claims = sink.pending_online_resize_claims.clone();
        let stord_events = sink.events.clone();
        let destroy_calls = sink.destroy_calls.clone();
        *sink.resize_response.lock().unwrap() = Some(stord_proto::Result {
            status: "error".to_string(),
            error_code: chv_errors::ErrorCode::OUTCOME_UNKNOWN.to_string(),
            human_summary: format!(
                "outcome unknown for resize volume operation {OP_ID}: storage carrier resize was applied but recording the committed mutation claim failed"
            ),
        });
        let socket = spawn_recording_stord(&dir, sink).await;

        let core_dir = dir.path().join("core");
        std::fs::create_dir_all(&core_dir).unwrap();
        std::fs::set_permissions(&core_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let host = HostIdentity {
            id: HostId::new("node-online-resize-outcome-unknown").unwrap(),
            resource_version: ResourceVersion::ONE,
        };
        let mut service =
            OperationService::create_new(&core_dir.join("core.db"), &host).expect("core service");
        let vm_id = VmId::new(VM_ID).unwrap();
        let submission =
            |command, operation: &str, key: &str, expected_vm_version| SubmitMutation {
                operation_id: OperationId::new(operation).unwrap(),
                idempotency_scope: "online-resize-outcome-unknown-tests".to_string(),
                idempotency_key: IdempotencyKey::new(key).unwrap(),
                expected_vm_version,
                metadata: OperationRequestMetadata {
                    requested_by: "test-requester".to_string(),
                    external_operation_id: format!("external-{operation}"),
                    request_unix_ms: 1_700_000_000_000,
                    legacy_generation: None,
                },
                command,
            };
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: online_resize_vm_definition(VM_ID),
                },
                "seed-create-online-outcome-unknown-vm",
                "seed-create-online-outcome-unknown-vm-key",
                Some(ResourceVersion::ONE),
            ))
            .expect("create VM");
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Stopped)
            .expect("observed stopped");
        let version_now = service.vm(&vm_id).unwrap().resource_version;
        service
            .submit(submission(
                MutationCommand::AttachVolume {
                    vm_id: vm_id.clone(),
                    attachment: StorageAttachmentRef {
                        attachment_id: ATTACHMENT_ID.to_string(),
                        storage_ref: VOLUME_ID.to_string(),
                        read_only: false,
                        size_bytes: None,
                        seed_from: None,
                        backend_class: None,
                        nfs_mount_path: None,
                        nfs_fsid: None,
                        image_type: None,
                        migratable: None,
                        direct: None,
                        locator: None,
                        qos: None,
                    },
                    online: false,
                },
                "seed-attach-online-outcome-unknown-volume",
                "seed-attach-online-outcome-unknown-volume-key",
                Some(version_now),
            ))
            .expect("attach volume");
        let after_attach = service.vm(&vm_id).unwrap().resource_version;
        service
            .submit(submission(
                MutationCommand::StartVm {
                    vm_id: vm_id.clone(),
                },
                "seed-start-online-outcome-unknown-vm",
                "seed-start-online-outcome-unknown-vm-key",
                Some(after_attach),
            ))
            .expect("start VM");
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Running)
            .expect("observed running");
        let (authority, join) = AuthorityActor::spawn(service, 16).expect("authority actor");

        let runtime_dir = dir.path().join("runtime");
        let adapter =
            Arc::new(MockCloudHypervisorAdapter::default().with_runtime_dir(runtime_dir.clone()));
        adapter.seed_vm(VM_ID, "Running");
        let controller: Arc<dyn HostResourceController> = Arc::new(AgentResourceController::new(
            socket,
            dir.path().join("nwd.sock"),
        ));
        let runtime = CloudHypervisorCoreRuntime::new(adapter.clone(), controller, runtime_dir)
            .with_volume_in_use(Arc::new(OnlineResizeUnknownEvidence))
            .with_volume_generation(Arc::new(FixedOnlineResizeGeneration));
        runtime.bind_migration_authority(authority.clone()).await;

        let operation_id = OperationId::new(OP_ID).unwrap();
        let accepted = authority
            .submit(submission(
                MutationCommand::ResizeVolume {
                    volume_id: VolumeId::new(VOLUME_ID).unwrap(),
                    source_generation: ResourceVersion::new(3).unwrap(),
                    expected_generation: ResourceVersion::new(3).unwrap(),
                    backend_class: "local".to_string(),
                    size_bytes: 8192,
                    current_size_bytes: 4096,
                    image_type: Some("raw".to_string()),
                    migratable: Some(true),
                    nfs_mount_path: None,
                    nfs_fsid: None,
                    owner_id: "u-operator".to_string(),
                    volume_kind: "data".to_string(),
                    attached_vm_id: Some(vm_id),
                    online: true,
                    attachment_id: Some(ATTACHMENT_ID.to_string()),
                },
                OP_ID,
                "online-stord-outcome-unknown-key",
                None,
            ))
            .await
            .expect("online resize accepted");
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.operation.id, operation_id);
        let token = AttemptToken::new("attempt-online-stord-outcome-unknown").unwrap();
        let entry = match authority
            .execution_handle()
            .claim_attempt(operation_id.clone(), token)
            .await
            .expect("claim online resize")
        {
            ClaimResult::Acquired(entry) => entry,
            ClaimResult::Replay(_) => panic!("fresh online resize must be acquired, not replayed"),
            ClaimResult::Refused(_) => panic!("fresh online resize must not be claim-refused"),
        };

        let result = runtime.execute(entry).await;
        assert!(
            matches!(result, Err(RuntimeFailure::Ambiguous)),
            "stord OUTCOME_UNKNOWN must surface as ambiguous/InspectRequired, got {result:?}"
        );

        let calls = resize_calls.lock().unwrap().clone();
        assert_eq!(
            calls.len(),
            1,
            "ambiguous storage outcome must call stord exactly once (no blind resend)"
        );
        let stord = &calls[0];
        assert!(stord.online);
        assert_eq!(stord.volume_id, VOLUME_ID);
        assert_eq!(stord.expected_old_size_bytes, 4096);
        assert_eq!(stord.new_size_bytes, 8192);
        assert_eq!(stord.expected_generation, 3);
        assert_eq!(stord.attached_vm_id, VM_ID);
        assert_eq!(stord.attachment_id, ATTACHMENT_ID);
        assert_eq!(
            stord.meta.as_ref().map(|meta| meta.operation_id.as_str()),
            Some(OP_ID)
        );
        assert_eq!(
            *pending_claims.lock().unwrap(),
            vec![OP_ID.to_string()],
            "stord pending claim must remain retained for inspection/recovery"
        );
        assert!(
            adapter.resize_disk_calls.lock().unwrap().is_empty(),
            "device resize must never run when storage outcome is unknown"
        );
        assert!(
            adapter.lifecycle_calls.lock().unwrap().is_empty(),
            "no stop/restart/recreate/rollback of the running VM"
        );
        assert!(adapter.start_calls.lock().unwrap().is_empty());
        assert!(adapter.pause_calls.lock().unwrap().is_empty());
        assert!(adapter.resume_calls.lock().unwrap().is_empty());
        assert_eq!(
            adapter
                .vm_states
                .lock()
                .unwrap()
                .get(VM_ID)
                .map(String::as_str),
            Some("Running")
        );
        assert!(destroy_calls.lock().unwrap().is_empty());
        assert!(
            stord_events
                .lock()
                .unwrap()
                .iter()
                .all(|event| { !event.starts_with("destroy:") && !event.starts_with("close:") }),
            "ambiguous outcome must not truncate, destroy, or close storage: {:?}",
            *stord_events.lock().unwrap()
        );

        // Mirror the executor abandonment path for `RuntimeFailure::Ambiguous`:
        // it records the durable InspectRequired/restart-interruption marker
        // while leaving the operation Running and the attempt claim retained.
        let execution = authority.execution_handle();
        assert!(
            execution
                .mark_operation_abandoned(operation_id.clone(), "RUNTIME_AMBIGUOUS".to_string())
                .await
                .expect("mark ambiguous operation abandoned"),
            "ambiguous online resize must receive the durable InspectRequired marker"
        );
        let durable = authority
            .operation(operation_id.clone())
            .await
            .expect("operation");
        assert_eq!(
            durable.operation.status,
            OperationStatus::Running,
            "durable operation claim must stay non-terminal for inspection, never Failed/INVALID_REQUEST"
        );
        assert!(
            durable.recovery_assessment.is_some(),
            "ambiguous outcome must retain the durable recovery/InspectRequired marker"
        );
        let restarts = execution
            .restart_operations()
            .await
            .expect("restart operations");
        assert!(
            restarts.iter().any(|restart| {
                restart.entry.operation.id == operation_id
                    && restart.disposition == RestartDisposition::InspectRequired
                    && restart.recovery_assessment.is_some()
            }),
            "ambiguous online resize must be classified InspectRequired: {restarts:?}"
        );
        let events = authority
            .list_operation_events(operation_id)
            .await
            .expect("operation events");
        assert!(
            events
                .iter()
                .all(|event| !event.kind.starts_with("resize.")),
            "no storage_grown/partial event may be fabricated from an unknown reply: {:?}",
            events
                .iter()
                .map(|event| event.kind.clone())
                .collect::<Vec<_>>()
        );

        let _ = authority.shutdown().await;
        join.join().await.unwrap();
    }
}

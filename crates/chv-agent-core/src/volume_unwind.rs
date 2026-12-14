//! The one unwind path for volumes a VM-create/recover/recreate prepared.
//!
//! A create path opens (and attaches) volumes before it hands a `VmConfig` to
//! the hypervisor. Any failure after the first open — a later disk, a NIC, the
//! vsock device, or the runtime create itself — must give those resources
//! back. Doing that ad hoc is where authority leaks came from: a session left
//! open blocks `destroy_volume`, and a lease left held fences the volume on
//! every other node.
//!
//! [`PreparedVolumes`] records exactly what the path did, and [`unwind`]
//! reverses it: detach NICs, detach/close each volume, then release the CP
//! lease **only after a confirmed close**. A failed close keeps both the cached
//! handle and the lease hint, because the session may still hold the export and
//! a later cleanup/re-attach must be able to find it. A failed open has no
//! session to close, so its grant is released directly.
//!
//! Callers call [`PreparedVolumes::commit`] once the VM owns the resources
//! (the runtime create succeeded); the guard then does nothing.
//!
//! The guard is also cancellation-safe. A client disconnect or a dropped future
//! is a `Drop` without an explicit unwind branch; if the guard was not
//! committed, `Drop` schedules the same cleanup on the current Tokio runtime
//! using an owned plan (reconnecting stord/nwd from their socket paths and
//! cloning the lease manager/cache). It preserves the same invariants: release
//! only after a confirmed close, keep the hint on a failed close, and let
//! `VolumeLeaseManager`'s refcount prevent one open's cleanup from releasing
//! another open's grant. If no runtime is available (shutdown), it logs at
//! `warn` and leaves the durable hint in place so the next startup/reconcile
//! can retry; it never panics.
//!
//! [`unwind`]: PreparedVolumes::unwind

use crate::cache::NodeCache;
use crate::daemon_clients::{NwdClient, StordClient};
use crate::volume_lease_client::VolumeLeaseManager;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

/// One volume this path opened, in prepare order.
struct PreparedVolume {
    volume_id: String,
    /// The stord session handle this path opened. `None` until the open
    /// returns — and forever when the open failed without returning one.
    handle: Option<String>,
    /// The committed CP epoch the open presents, if any. `None` for a
    /// prepared handoff standby open, which presents no epoch.
    lease_epoch: Option<u64>,
    /// E09: this volume was opened standby under a destination's prepared
    /// handoff ticket. It has no write grant; a confirmed close releases only
    /// the ticket (the client handles that).
    prepared: bool,
    /// The class/locator this open used, kept in the cancellation plan so the
    /// cleanup can identify the resource even though the lease hint also
    /// carries them.
    backend_class: String,
    locator: String,
    /// Whether `attach_volume_to_vm` confirmed the attachment.
    attached: bool,
    /// Whether this path inserted the cache's `volume_handles` entry, so that
    /// unwinding knows it may remove it.
    cache_handle_recorded: bool,
}

/// One NIC this path attached, in prepare order.
struct PreparedNic {
    nic_id: String,
    network_id: String,
    mac_address: String,
}

/// Owned resources a `Drop` cleanup needs. Captured by [`PreparedVolumes::bind`]
/// because the borrowed clients in [`UnwindContext`] do not outlive the guard.
struct OwnedContext {
    cache: Arc<Mutex<NodeCache>>,
    stord_socket: Option<PathBuf>,
    nwd_socket: Option<PathBuf>,
    leases: Option<VolumeLeaseManager>,
    vm_id: String,
    operation_id: String,
    reason: String,
}

/// The owned record of everything to reverse, independent of borrowed clients.
struct CleanupPlan {
    volumes: Vec<PreparedVolume>,
    nics: Vec<PreparedNic>,
    attachment_observed: bool,
    cache: Arc<Mutex<NodeCache>>,
    leases: Option<VolumeLeaseManager>,
    vm_id: String,
    operation_id: String,
    reason: String,
}

/// What a create path has opened so far.
#[derive(Default)]
pub struct PreparedVolumes {
    volumes: Vec<PreparedVolume>,
    nics: Vec<PreparedNic>,
    /// Set when this path wrote the cache's `vm_attachments` record, so
    /// unwinding removes exactly that record and not a prior generation's.
    attachment_observed: bool,
    /// Resources needed by the cancellation `Drop`; `None` until bound.
    context: Option<OwnedContext>,
    /// The VM owns these resources; neither an explicit unwind nor `Drop` runs.
    committed: bool,
    /// An explicit unwind already ran, so `Drop` must not run a second one.
    cleanup_started: bool,
}

/// Everything an unwind needs besides the record itself.
pub struct UnwindContext<'a> {
    pub stord: Option<&'a mut StordClient>,
    pub nwd: Option<&'a mut NwdClient>,
    pub cache: &'a Arc<Mutex<NodeCache>>,
    pub leases: Option<&'a VolumeLeaseManager>,
    pub vm_id: &'a str,
    pub operation_id: &'a str,
    pub reason: &'a str,
}

impl PreparedVolumes {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bind the owned resources the cancellation `Drop` needs. Call it again
    /// after a client connects later in the same path; a `Some` client
    /// replaces the recorded socket while the other bindings are preserved.
    #[allow(clippy::too_many_arguments)]
    pub fn bind(
        &mut self,
        cache: &Arc<Mutex<NodeCache>>,
        stord: Option<&StordClient>,
        nwd: Option<&NwdClient>,
        leases: Option<&VolumeLeaseManager>,
        vm_id: &str,
        operation_id: &str,
        reason: &str,
    ) {
        let context = self.context.get_or_insert_with(|| OwnedContext {
            cache: cache.clone(),
            stord_socket: None,
            nwd_socket: None,
            leases: leases.cloned(),
            vm_id: vm_id.to_string(),
            operation_id: operation_id.to_string(),
            reason: reason.to_string(),
        });
        context.cache = cache.clone();
        context.leases = leases.cloned();
        context.vm_id = vm_id.to_string();
        context.operation_id = operation_id.to_string();
        context.reason = reason.to_string();
        if let Some(stord) = stord {
            context.stord_socket = Some(stord.socket_path().to_path_buf());
        }
        if let Some(nwd) = nwd {
            context.nwd_socket = Some(nwd.socket_path().to_path_buf());
        }
    }

    /// Record the committed grant before the stord open, so a failed open
    /// still has a record whose lease can be released.
    pub fn record_grant(
        &mut self,
        volume_id: &str,
        lease_epoch: Option<u64>,
        backend_class: &str,
        locator: &str,
    ) {
        self.volumes.push(PreparedVolume {
            volume_id: volume_id.to_string(),
            handle: None,
            lease_epoch,
            backend_class: backend_class.to_string(),
            locator: locator.to_string(),
            attached: false,
            cache_handle_recorded: false,
            prepared: false,
        });
    }

    /// Record a standby open acquired under a prepared handoff ticket (E09).
    ///
    /// It deliberately records no `lease_epoch`: a prepared disk has no write
    /// grant, so the failure accounting must never present one. A confirmed
    /// close still releases the ticket via the shared release path.
    pub fn record_prepared(&mut self, volume_id: &str, backend_class: &str, locator: &str) {
        self.volumes.push(PreparedVolume {
            volume_id: volume_id.to_string(),
            handle: None,
            lease_epoch: None,
            backend_class: backend_class.to_string(),
            locator: locator.to_string(),
            attached: false,
            cache_handle_recorded: false,
            prepared: true,
        });
    }

    /// Record the session handle stord returned for the most recent grant of
    /// `volume_id`.
    pub fn record_open(&mut self, volume_id: &str, handle: &str) {
        if let Some(volume) = self
            .volumes
            .iter_mut()
            .rev()
            .find(|volume| volume.volume_id == volume_id)
        {
            volume.handle = Some(handle.to_string());
        }
    }

    /// Record that `attach_volume_to_vm` confirmed the attachment.
    pub fn record_attached(&mut self, volume_id: &str) {
        if let Some(volume) = self
            .volumes
            .iter_mut()
            .rev()
            .find(|volume| volume.volume_id == volume_id)
        {
            volume.attached = true;
        }
    }

    /// Record that this path inserted the cache's handle for `volume_id`.
    pub fn record_cache_handle(&mut self, volume_id: &str) {
        if let Some(volume) = self
            .volumes
            .iter_mut()
            .rev()
            .find(|volume| volume.volume_id == volume_id)
        {
            volume.cache_handle_recorded = true;
        }
    }

    /// Record a NIC whose attach nwd confirmed.
    pub fn record_nic(&mut self, nic_id: &str, network_id: &str, mac_address: &str) {
        self.nics.push(PreparedNic {
            nic_id: nic_id.to_string(),
            network_id: network_id.to_string(),
            mac_address: mac_address.to_string(),
        });
    }

    /// Record that this path wrote the VM's cached attachment row.
    pub fn record_attachment_observed(&mut self) {
        self.attachment_observed = true;
    }

    /// The VM owns these resources; nothing is unwound.
    pub fn commit(mut self) {
        self.committed = true;
    }

    /// Retain these resources for an explicit later cleanup because the VM
    /// may still be alive. Used when a compensating VMM delete could not be
    /// proven: detaching storage from a live guest would be unsafe, so the
    /// prepared ownership and its cancellation guard are kept instead. Like
    /// [`Self::commit`], this suppresses the `Drop` unwind.
    pub fn retain_for_cleanup(mut self) {
        self.committed = true;
    }

    /// Release everything this path opened, in reverse order. Only logs: an
    /// unwind runs on a failure path and must not mask the original error.
    pub async fn unwind(mut self, context: UnwindContext<'_>) {
        self.cleanup_started = true;
        let UnwindContext {
            stord,
            nwd,
            cache,
            leases,
            vm_id,
            operation_id,
            reason,
        } = context;
        let plan = CleanupPlan {
            volumes: std::mem::take(&mut self.volumes),
            nics: std::mem::take(&mut self.nics),
            attachment_observed: self.attachment_observed,
            cache: cache.clone(),
            leases: leases.cloned(),
            vm_id: vm_id.to_string(),
            operation_id: operation_id.to_string(),
            reason: reason.to_string(),
        };
        run_cleanup(plan, stord, nwd).await;
    }
}

impl Drop for PreparedVolumes {
    fn drop(&mut self) {
        if self.committed || self.cleanup_started {
            return;
        }
        if self.volumes.is_empty() && self.nics.is_empty() && !self.attachment_observed {
            return;
        }
        let Some(context) = self.context.take() else {
            // Without a bound context there is nothing we can safely reconnect
            // to; callers always bind before recording resources.
            tracing::warn!(
                volumes = self.volumes.len(),
                nics = self.nics.len(),
                "prepared-volume guard dropped without bound cleanup resources; leaving the durable lease hint"
            );
            return;
        };
        let plan = CleanupPlan {
            volumes: std::mem::take(&mut self.volumes),
            nics: std::mem::take(&mut self.nics),
            attachment_observed: self.attachment_observed,
            cache: context.cache,
            leases: context.leases,
            vm_id: context.vm_id,
            operation_id: context.operation_id,
            reason: context.reason,
        };
        let stord_socket = context.stord_socket;
        let nwd_socket = context.nwd_socket;

        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            tracing::warn!(
                vm_id = %plan.vm_id,
                volumes = plan.volumes.len(),
                nics = plan.nics.len(),
                "cannot schedule prepared-volume cleanup at cancellation: no Tokio runtime; leaving the durable lease hint for the next startup/reconcile"
            );
            return;
        };
        // A runtime can still be shutting down even when `try_current`
        // succeeds; contain the spawn failure instead of panicking from Drop.
        let scheduled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handle.spawn(async move {
                let mut stord = match &stord_socket {
                    Some(socket) => match StordClient::connect(socket).await {
                        Ok(client) => Some(client),
                        Err(error) => {
                            tracing::warn!(
                                vm_id = %plan.vm_id,
                                socket = %socket.display(),
                                error = %error,
                                "cancellation cleanup could not reconnect to stord; leaving the durable lease hint"
                            );
                            None
                        }
                    },
                    None => None,
                };
                let mut nwd = match &nwd_socket {
                    Some(socket) => match NwdClient::connect(socket).await {
                        Ok(client) => Some(client),
                        Err(error) => {
                            tracing::warn!(
                                vm_id = %plan.vm_id,
                                socket = %socket.display(),
                                error = %error,
                                "cancellation cleanup could not reconnect to nwd; leaving NIC cleanup to a later reconcile"
                            );
                            None
                        }
                    },
                    None => None,
                };
                run_cleanup(plan, stord.as_mut(), nwd.as_mut()).await;
            });
        }));
        if scheduled.is_err() {
            tracing::warn!(
                "cannot schedule prepared-volume cleanup at cancellation: the Tokio runtime is shutting down; leaving the durable lease hint for the next startup/reconcile"
            );
        }
    }
}

/// Reverse a prepared create's resources. Shared by the explicit `unwind`
/// branch and the cancellation `Drop`; only logs.
async fn run_cleanup(
    plan: CleanupPlan,
    stord: Option<&mut StordClient>,
    nwd: Option<&mut NwdClient>,
) {
    let CleanupPlan {
        volumes,
        nics,
        attachment_observed,
        cache,
        leases,
        vm_id,
        operation_id,
        reason,
    } = plan;
    // A missing client means the corresponding detach never ran; do not clear
    // the cached attachment row for resources that may still be attached.
    let volumes_unwound = stord.is_some();
    let nics_unwound = nwd.is_some();
    match nwd {
        Some(nwd) => {
            for nic in nics.iter().rev() {
                if let Err(error) = nwd
                    .detach_vm_nic(
                        &nic.nic_id,
                        &vm_id,
                        &nic.network_id,
                        &nic.mac_address,
                        Some(&operation_id),
                    )
                    .await
                {
                    tracing::warn!(
                        vm_id = %vm_id,
                        nic_id = %nic.nic_id,
                        network_id = %nic.network_id,
                        error = %error,
                        "failed to detach NIC while unwinding a prepared VM"
                    );
                }
            }
        }
        None if !nics.is_empty() => {
            tracing::warn!(
                vm_id = %vm_id,
                nics = nics.len(),
                "cannot detach prepared NICs without an nwd client"
            );
        }
        None => {}
    }

    match stord {
        Some(stord) => {
            for volume in volumes.iter().rev() {
                if volume.attached {
                    match stord
                        .detach_volume_from_vm(
                            &volume.volume_id,
                            &vm_id,
                            false,
                            Some(&operation_id),
                        )
                        .await
                    {
                        Ok(()) => {
                            // Confirmed detach: this process may no longer
                            // claim the pair is attached.
                            if let Some(manager) = &leases {
                                manager.mark_detached(&volume.volume_id, &vm_id);
                            }
                        }
                        Err(error) => {
                            tracing::warn!(
                                vm_id = %vm_id,
                                volume_id = %volume.volume_id,
                                error = %error,
                                "failed to detach volume while unwinding a prepared VM"
                            );
                        }
                    }
                }
                let closed = match &volume.handle {
                    Some(handle) => {
                        match stord
                            .close_volume(&volume.volume_id, handle, Some(&operation_id))
                            .await
                        {
                            Ok(()) => true,
                            Err(error) => {
                                tracing::warn!(
                                    vm_id = %vm_id,
                                    volume_id = %volume.volume_id,
                                    backend_class = %volume.backend_class,
                                    locator = %volume.locator,
                                    error = %error,
                                    "failed to close volume while unwinding a prepared VM; \
                                     keeping its handle and lease so a later cleanup can retry"
                                );
                                false
                            }
                        }
                    }
                    // The open never returned a session, so there is no
                    // export this path holds: nothing to close, and the
                    // committed grant is released below.
                    None => true,
                };
                if !closed {
                    continue;
                }
                // A confirmed close ends any attachment this process proved.
                if let Some(manager) = &leases {
                    manager.mark_detached(&volume.volume_id, &vm_id);
                }
                if volume.cache_handle_recorded {
                    let mut cache = cache.lock().await;
                    if cache.volume_handles.get(&volume.volume_id) == volume.handle.as_ref() {
                        cache.volume_handles.remove(&volume.volume_id);
                    }
                }
                if volume.lease_epoch.is_some() || volume.prepared {
                    if let Some(manager) = &leases {
                        if let Err(error) = manager.release(&volume.volume_id, &reason).await {
                            tracing::warn!(
                                vm_id = %vm_id,
                                volume_id = %volume.volume_id,
                                prepared = volume.prepared,
                                error = %error,
                                "volume lease release while unwinding a prepared VM failed"
                            );
                        }
                    }
                }
            }
        }
        None if !volumes.is_empty() => {
            tracing::warn!(
                vm_id = %vm_id,
                volumes = volumes.len(),
                "cannot unwind prepared volumes without a stord client"
            );
        }
        None => {}
    }

    if attachment_observed {
        let volume_ids: Vec<String> = if volumes_unwound {
            volumes
                .iter()
                .map(|volume| volume.volume_id.clone())
                .collect()
        } else {
            Vec::new()
        };
        let nic_ids: Vec<String> = if nics_unwound {
            nics.iter().map(|nic| nic.nic_id.clone()).collect()
        } else {
            Vec::new()
        };
        if !volume_ids.is_empty() || !nic_ids.is_empty() {
            let mut cache = cache.lock().await;
            cache.observe_vm_detachment(&vm_id, &volume_ids, &nic_ids);
        }
    }
}

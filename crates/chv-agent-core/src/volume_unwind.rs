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
//! [`unwind`]: PreparedVolumes::unwind

use crate::cache::NodeCache;
use crate::daemon_clients::{NwdClient, StordClient};
use crate::volume_lease_client::VolumeLeaseManager;
use std::sync::Arc;
use tokio::sync::Mutex;

/// One volume this path opened, in prepare order.
struct PreparedVolume {
    volume_id: String,
    /// The stord session handle this path opened. `None` until the open
    /// returns — and forever when the open failed without returning one.
    handle: Option<String>,
    /// The committed CP epoch the open presents, if any.
    lease_epoch: Option<u64>,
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

/// What a create path has opened so far.
#[derive(Default)]
pub struct PreparedVolumes {
    volumes: Vec<PreparedVolume>,
    nics: Vec<PreparedNic>,
    /// Set when this path wrote the cache's `vm_attachments` record, so
    /// unwinding removes exactly that record and not a prior generation's.
    attachment_observed: bool,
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

    /// Record the committed grant before the stord open, so a failed open
    /// still has a record whose lease can be released.
    pub fn record_grant(&mut self, volume_id: &str, lease_epoch: Option<u64>) {
        self.volumes.push(PreparedVolume {
            volume_id: volume_id.to_string(),
            handle: None,
            lease_epoch,
            attached: false,
            cache_handle_recorded: false,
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
    pub fn commit(self) {}

    /// Release everything this path opened, in reverse order. Only logs: an
    /// unwind runs on a failure path and must not mask the original error.
    pub async fn unwind(self, context: UnwindContext<'_>) {
        let UnwindContext {
            stord,
            nwd,
            cache,
            leases,
            vm_id,
            operation_id,
            reason,
        } = context;
        match nwd {
            Some(nwd) => {
                for nic in self.nics.iter().rev() {
                    if let Err(error) = nwd
                        .detach_vm_nic(
                            &nic.nic_id,
                            vm_id,
                            &nic.network_id,
                            &nic.mac_address,
                            Some(operation_id),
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
            None if !self.nics.is_empty() => {
                tracing::warn!(
                    vm_id = %vm_id,
                    nics = self.nics.len(),
                    "cannot detach prepared NICs without an nwd client"
                );
            }
            None => {}
        }

        match stord {
            Some(stord) => {
                for volume in self.volumes.iter().rev() {
                    if volume.attached {
                        if let Err(error) = stord
                            .detach_volume_from_vm(
                                &volume.volume_id,
                                vm_id,
                                false,
                                Some(operation_id),
                            )
                            .await
                        {
                            tracing::warn!(
                                vm_id = %vm_id,
                                volume_id = %volume.volume_id,
                                error = %error,
                                "failed to detach volume while unwinding a prepared VM"
                            );
                        }
                    }
                    let closed = match &volume.handle {
                        Some(handle) => {
                            match stord
                                .close_volume(&volume.volume_id, handle, Some(operation_id))
                                .await
                            {
                                Ok(()) => true,
                                Err(error) => {
                                    tracing::warn!(
                                        vm_id = %vm_id,
                                        volume_id = %volume.volume_id,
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
                    if volume.cache_handle_recorded {
                        let mut cache = cache.lock().await;
                        if cache.volume_handles.get(&volume.volume_id) == volume.handle.as_ref() {
                            cache.volume_handles.remove(&volume.volume_id);
                        }
                    }
                    if volume.lease_epoch.is_some() {
                        if let Some(manager) = leases {
                            if let Err(error) = manager.release(&volume.volume_id, reason).await {
                                tracing::warn!(
                                    vm_id = %vm_id,
                                    volume_id = %volume.volume_id,
                                    error = %error,
                                    "volume lease release while unwinding a prepared VM failed"
                                );
                            }
                        }
                    }
                }
            }
            None if !self.volumes.is_empty() => {
                tracing::warn!(
                    vm_id = %vm_id,
                    volumes = self.volumes.len(),
                    "cannot unwind prepared volumes without a stord client"
                );
            }
            None => {}
        }

        if self.attachment_observed {
            let volume_ids: Vec<String> = self
                .volumes
                .iter()
                .map(|volume| volume.volume_id.clone())
                .collect();
            let nic_ids: Vec<String> = self.nics.iter().map(|nic| nic.nic_id.clone()).collect();
            let mut cache = cache.lock().await;
            cache.observe_vm_detachment(vm_id, &volume_ids, &nic_ids);
        }
    }
}

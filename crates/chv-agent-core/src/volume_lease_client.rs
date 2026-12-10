//! Agent-side class-`nfs` volume-lease acquisition and release (E07.3).
//!
//! D-CL1 makes the control plane's `volume_lease` row the only arbiter of write
//! authority. This module is the agent's client for that authority:
//!
//! * **Acquire before open.** [`VolumeLeaseManager::grant_for_open`] asks the CP
//!   for a `write` grant and only then returns the [`VolumeLeaseGrant`] the
//!   caller presents on `OpenVolume`. stord writes/compares the export witness
//!   after the CP commit. A refused or unreachable CP returns an error, so no
//!   open (and no volume create) happens. There is deliberately no
//!   "no lease" fallback.
//! * **Persist the epoch.** The granted `(node, epoch, operation, expiry)` is
//!   cached in [`NodeCache::volume_leases`](crate::cache::NodeCache) so a
//!   release after an agent restart presents the committed epoch instead of
//!   inventing one. The record also keeps the class + locator so the stord
//!   witness can be released from paths that no longer hold the disk spec.
//! * **Release after close.** The CP row is released first (it is the arbiter),
//!   then the stord witness. A witness failure after a successful CP release is
//!   logged but never resurrects authority. A stale/fenced CP release keeps the
//!   cached hint and logs at `warn`; authority loss must not block a stop or
//!   delete.
//! * **Per-volume serialization.** One async lock per volume is held across a
//!   grant or release transition (CP call + hint mutation), so an older
//!   release can never clear a newer grant. Hint removal is also
//!   epoch-conditional as a second guard. A second open while one is active is
//!   accepted only at the same committed epoch — stord serves one session per
//!   volume+path, so that is the same open (re-attach/recovery) — and otherwise
//!   refused `NFS_LEASE_CONCURRENT_OPEN`.
//! * **Same-epoch ownership accounting.** Every authorized open increments a
//!   per-`(volume, epoch)` refcount, and only the release of the last
//!   confirmed close decrements it to zero and releases the CP row (then the
//!   witness). A same-epoch re-entry does **not** create new authority, so an
//!   older open's release can never tear down a newer open's grant. A
//!   re-entry whose hint cannot be persisted restores the previous hint and
//!   fails only that open; it never releases the live CP row.
//!
//! Renewal is served here as the CP-facing [`VolumeLeaseAuthority::renew`]
//! call plus [`VolumeLeaseManager::renew`]; the supervised cadence and the
//! local self-pause enforcement live in
//! [`crate::volume_lease_renewal`].

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use chv_errors::ChvError;
use chv_stord_api::chv_stord_api as stord_proto;
use control_plane_node_api::control_plane_node_api as proto;
use tokio::sync::Mutex;

use crate::cache::{LeaseRecordHint, NodeCache};
use crate::control_plane::ControlPlaneClient;
use crate::daemon_clients::StordClient;

/// Release reasons recorded on the CP row. These are the authority-ending
/// events this slice wires; other callers may pass their own reason text.
pub const REASON_VM_STOP: &str = "vm_stop";
pub const REASON_VM_DELETE: &str = "vm_delete";
pub const REASON_VOLUME_DELETE: &str = "volume_delete";

/// The CP-facing lease authority operations the agent needs. A trait keeps
/// agent-core tests free of a live CP socket (and lets a future renewal slice
/// reuse the same seam).
#[async_trait]
pub trait VolumeLeaseAuthority: Send + Sync {
    async fn acquire(
        &self,
        node_id: &str,
        volume_id: &str,
        operation_id: &str,
        purpose: proto::VolumeLeasePurpose,
    ) -> Result<proto::VolumeLease, ChvError>;

    async fn renew(
        &self,
        node_id: &str,
        volume_id: &str,
        epoch: u64,
    ) -> Result<proto::VolumeLease, ChvError>;

    async fn release(
        &self,
        node_id: &str,
        volume_id: &str,
        epoch: u64,
        reason: &str,
    ) -> Result<(), ChvError>;

    async fn get(&self, volume_id: &str) -> Result<Option<proto::VolumeLease>, ChvError>;
}

/// stord-side witness release. Kept separate from the CP authority so a test
/// can observe the order (CP first, then witness) without a daemon.
#[async_trait]
pub trait LeaseWitnessReleaser: Send + Sync {
    async fn release(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        holder_node_id: &str,
        epoch: u64,
        reason: &str,
    ) -> Result<(), ChvError>;
}

/// Real CP authority built on the agent's existing mTLS `ControlPlaneClient`.
///
/// The control plane is often unreachable at agent boot, so the production
/// constructor ([`Self::reconnecting`]) keeps only the persisted address and
/// TLS material and connects lazily on each lease RPC. A transport failure
/// drops the channel so the next call reconnects; a *lease* refusal keeps the
/// channel (the CP answered and its `NFS_LEASE_*` code is the real result).
pub struct ControlPlaneVolumeLease {
    client: Mutex<Option<ControlPlaneClient>>,
    connection: Option<LeaseConnection>,
}

struct LeaseConnection {
    endpoint: String,
    tls_cert_path: Option<PathBuf>,
    tls_key_path: Option<PathBuf>,
    ca_cert_path: Option<PathBuf>,
}

impl ControlPlaneVolumeLease {
    /// Use an already-connected client (tests, or a caller that connected for
    /// another purpose).
    pub fn new(client: ControlPlaneClient) -> Self {
        Self {
            client: Mutex::new(Some(client)),
            connection: None,
        }
    }

    /// Connect on demand from the persisted CP address + mTLS paths.
    pub fn reconnecting(
        endpoint: impl Into<String>,
        tls_cert_path: Option<PathBuf>,
        tls_key_path: Option<PathBuf>,
        ca_cert_path: Option<PathBuf>,
    ) -> Self {
        Self {
            client: Mutex::new(None),
            connection: Some(LeaseConnection {
                endpoint: endpoint.into(),
                tls_cert_path,
                tls_key_path,
                ca_cert_path,
            }),
        }
    }

    async fn ensure_connected(
        client: &mut Option<ControlPlaneClient>,
        connection: &Option<LeaseConnection>,
    ) -> Result<(), ChvError> {
        if client.is_some() {
            return Ok(());
        }
        let Some(connection) = connection else {
            return Err(ChvError::Internal {
                reason: "volume lease client has no control-plane connection".to_string(),
            });
        };
        let connected = ControlPlaneClient::new(
            &connection.endpoint,
            connection.tls_cert_path.as_deref(),
            connection.tls_key_path.as_deref(),
            connection.ca_cert_path.as_deref(),
        )
        .await?;
        *client = Some(connected);
        Ok(())
    }

    fn drop_transport(&self, client: &mut Option<ControlPlaneClient>, error: &ChvError) {
        if matches!(error, ChvError::ControlPlaneUnavailable { .. }) {
            *client = None;
        }
    }
}

fn request_meta(operation_id: &str) -> Option<proto::RequestMeta> {
    Some(proto::RequestMeta {
        operation_id: operation_id.to_string(),
        requested_by: "agent".to_string(),
        target_node_id: String::new(),
        desired_state_version: String::new(),
        request_unix_ms: chv_common::now_unix_ms(),
    })
}

#[async_trait]
impl VolumeLeaseAuthority for ControlPlaneVolumeLease {
    async fn acquire(
        &self,
        node_id: &str,
        volume_id: &str,
        operation_id: &str,
        purpose: proto::VolumeLeasePurpose,
    ) -> Result<proto::VolumeLease, ChvError> {
        let request = proto::AcquireVolumeLeaseRequest {
            meta: request_meta(operation_id),
            node_id: node_id.to_string(),
            volume_id: volume_id.to_string(),
            operation_id: operation_id.to_string(),
            purpose: purpose as i32,
        };
        let mut guard = self.client.lock().await;
        Self::ensure_connected(&mut guard, &self.connection).await?;
        let client = guard.as_mut().ok_or_else(|| ChvError::Internal {
            reason: "volume lease client lost its control-plane connection".to_string(),
        })?;
        match client.acquire_volume_lease(request).await {
            Ok(response) => response.lease.ok_or_else(|| ChvError::Internal {
                reason: format!(
                    "control plane returned no lease for volume {volume_id} after a successful acquire"
                ),
            }),
            Err(error) => {
                self.drop_transport(&mut guard, &error);
                Err(error)
            }
        }
    }

    async fn renew(
        &self,
        node_id: &str,
        volume_id: &str,
        epoch: u64,
    ) -> Result<proto::VolumeLease, ChvError> {
        let request = proto::RenewVolumeLeaseRequest {
            meta: request_meta(""),
            node_id: node_id.to_string(),
            volume_id: volume_id.to_string(),
            epoch,
        };
        let mut guard = self.client.lock().await;
        Self::ensure_connected(&mut guard, &self.connection).await?;
        let client = guard.as_mut().ok_or_else(|| ChvError::Internal {
            reason: "volume lease client lost its control-plane connection".to_string(),
        })?;
        match client.renew_volume_lease(request).await {
            Ok(response) => response.lease.ok_or_else(|| ChvError::Internal {
                reason: format!(
                    "control plane returned no lease for volume {volume_id} after a successful renew"
                ),
            }),
            Err(error) => {
                self.drop_transport(&mut guard, &error);
                Err(error)
            }
        }
    }

    async fn release(
        &self,
        node_id: &str,
        volume_id: &str,
        epoch: u64,
        reason: &str,
    ) -> Result<(), ChvError> {
        let request = proto::ReleaseVolumeLeaseRequest {
            meta: request_meta(""),
            node_id: node_id.to_string(),
            volume_id: volume_id.to_string(),
            epoch,
            reason: reason.to_string(),
        };
        let mut guard = self.client.lock().await;
        Self::ensure_connected(&mut guard, &self.connection).await?;
        let client = guard.as_mut().ok_or_else(|| ChvError::Internal {
            reason: "volume lease client lost its control-plane connection".to_string(),
        })?;
        match client.release_volume_lease(request).await {
            Ok(_) => Ok(()),
            Err(error) => {
                self.drop_transport(&mut guard, &error);
                Err(error)
            }
        }
    }

    async fn get(&self, volume_id: &str) -> Result<Option<proto::VolumeLease>, ChvError> {
        let request = proto::GetVolumeLeaseRequest {
            meta: request_meta(""),
            volume_id: volume_id.to_string(),
        };
        let mut guard = self.client.lock().await;
        Self::ensure_connected(&mut guard, &self.connection).await?;
        let client = guard.as_mut().ok_or_else(|| ChvError::Internal {
            reason: "volume lease client lost its control-plane connection".to_string(),
        })?;
        match client.get_volume_lease(request).await {
            Ok(response) => Ok(response.lease),
            Err(error) => {
                self.drop_transport(&mut guard, &error);
                Err(error)
            }
        }
    }
}

/// Real stord witness release over the local Unix socket.
pub struct StordLeaseWitness {
    socket: PathBuf,
}

impl StordLeaseWitness {
    pub fn new(socket: PathBuf) -> Self {
        Self { socket }
    }
}

#[async_trait]
impl LeaseWitnessReleaser for StordLeaseWitness {
    async fn release(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        holder_node_id: &str,
        epoch: u64,
        reason: &str,
    ) -> Result<(), ChvError> {
        let mut client = StordClient::connect(&self.socket).await?;
        client
            .release_volume_lease(
                volume_id,
                backend_class,
                locator,
                holder_node_id,
                epoch,
                reason,
                None,
            )
            .await
    }
}

/// Per-agent coordinator: CP authority + witness releaser + the local cache
/// that remembers this node's committed epochs.
#[derive(Clone)]
pub struct VolumeLeaseManager {
    authority: Arc<dyn VolumeLeaseAuthority>,
    witness: Arc<dyn LeaseWitnessReleaser>,
    node_id: String,
    cache: Arc<Mutex<NodeCache>>,
    cache_path: Option<PathBuf>,
    /// One async lock per volume, held across the whole lease transition
    /// (CP call + cache mutation + witness release). It serializes a grant
    /// against a concurrent release of the same volume; it is never held
    /// across renewal-tick bookkeeping or another volume's transition.
    volume_locks: Arc<std::sync::Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    /// Active opens per volume, keyed by the committed epoch and carrying a
    /// refcount. Re-entry at the same epoch increments the count without
    /// creating authority; a different epoch while an open is active is
    /// refused `NFS_LEASE_CONCURRENT_OPEN`. Only the last confirmed close
    /// (count reaching zero) may release the CP row and witness.
    open_epochs: Arc<std::sync::Mutex<HashMap<String, OpenGrant>>>,
}

/// Refcounted local ownership of one committed epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OpenGrant {
    epoch: u64,
    count: usize,
}

fn lock_unpoisoned<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl std::fmt::Debug for VolumeLeaseManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VolumeLeaseManager")
            .field("node_id", &self.node_id)
            .field("cache_path", &self.cache_path)
            .finish_non_exhaustive()
    }
}

impl VolumeLeaseManager {
    pub fn new(
        authority: Arc<dyn VolumeLeaseAuthority>,
        witness: Arc<dyn LeaseWitnessReleaser>,
        node_id: impl Into<String>,
        cache: Arc<Mutex<NodeCache>>,
        cache_path: Option<PathBuf>,
    ) -> Self {
        Self {
            authority,
            witness,
            node_id: node_id.into(),
            cache,
            cache_path,
            volume_locks: Arc::new(std::sync::Mutex::new(HashMap::new())),
            open_epochs: Arc::new(std::sync::Mutex::new(HashMap::new())),
        }
    }

    /// The per-volume transition lock. The map guard is only held long enough
    /// to clone the entry; the returned lock is what serializes the CP call
    /// and the cache mutation.
    fn volume_lock(&self, volume_id: &str) -> Arc<Mutex<()>> {
        let mut locks = lock_unpoisoned(&self.volume_locks);
        locks
            .entry(volume_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// Acquire a write grant for an open of `backend_class`.
    ///
    /// Non-`nfs` classes return `None` and never contact the CP, which keeps
    /// every local/lvm/ceph/iscsi open byte-identical to the pre-E07 path. An
    /// `nfs` open either returns a grant or an error; there is no third state.
    ///
    /// A read-only `nfs` disk is refused before the CP is contacted: v1 has
    /// no shared-reader authority, so acquiring here would take the writer's
    /// write lease (and fence it) or pretend a reader is a writer. The CP
    /// refuses the same pair at dispatch; this is defence in depth.
    pub async fn grant_for_open(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        operation_id: &str,
        read_only: bool,
    ) -> Result<Option<stord_proto::VolumeLeaseGrant>, ChvError> {
        if read_only && backend_class == "nfs" {
            return Err(ChvError::InvalidArgument {
                field: "read_only".to_string(),
                reason: format!(
                    "NFS_READ_ONLY_UNSUPPORTED: volume {volume_id} is read_only and class nfs; \
                     v1 does not support shared read-only nfs disks"
                ),
            });
        }
        if backend_class != "nfs" {
            return Ok(None);
        }
        if self.node_id.trim().is_empty() {
            return Err(ChvError::ControlPlaneUnavailable {
                reason:
                    "class nfs open requires this node's id before a volume lease can be acquired"
                        .to_string(),
            });
        }
        // Serialize the whole transition (CP acquire + hint mutation + save)
        // against a concurrent release of the same volume. The lock is
        // per-volume and held only for this transition.
        let transition_lock = self.volume_lock(volume_id);
        let _transition = transition_lock.lock_owned().await;
        let lease = self
            .authority
            .acquire(
                &self.node_id,
                volume_id,
                operation_id,
                proto::VolumeLeasePurpose::Write,
            )
            .await?;
        if lease.owner_node_id != self.node_id {
            return Err(ChvError::Internal {
                reason: format!(
                    "control plane granted volume {volume_id} to node {:?}, not to this node {:?}",
                    lease.owner_node_id, self.node_id
                ),
            });
        }
        if lease.epoch == 0 {
            return Err(ChvError::Internal {
                reason: format!(
                    "control plane returned epoch 0 for volume {volume_id}; refusing to invent authority"
                ),
            });
        }
        // Policy: a second open of a volume already open in this process is
        // only accepted at the same committed epoch — that is the idempotent
        // re-attach/recovery path onto stord's one session per volume+path. A
        // different epoch while an open is still active is a second writer
        // generation and is refused deterministically instead of silently
        // collapsing both opens onto one handle.
        let active = {
            let open_epochs = lock_unpoisoned(&self.open_epochs);
            open_epochs.get(volume_id).copied()
        };
        let reentry = match active {
            Some(open) if open.epoch != lease.epoch => {
                let rollback = self
                    .authority
                    .release(
                        &self.node_id,
                        volume_id,
                        lease.epoch,
                        "concurrent_open_refused",
                    )
                    .await;
                if let Err(error) = rollback {
                    tracing::warn!(
                        volume_id,
                        epoch = lease.epoch,
                        active_epoch = open.epoch,
                        error = %error,
                        "failed to roll back the CP grant refused for a concurrent open"
                    );
                }
                return Err(ChvError::LeaseRefused {
                    code: "NFS_LEASE_CONCURRENT_OPEN".to_string(),
                    volume_id: volume_id.to_string(),
                    message: format!(
                        "volume is already open at epoch {}; refusing a concurrent open at epoch {}",
                        open.epoch, lease.epoch
                    ),
                });
            }
            Some(open) => Some(open),
            None => None,
        };
        let grant_operation_id = if lease.operation_id.trim().is_empty() {
            operation_id.to_string()
        } else {
            lease.operation_id.clone()
        };
        let hint = LeaseRecordHint {
            node_id: self.node_id.clone(),
            epoch: lease.epoch,
            operation_id: grant_operation_id.clone(),
            expires_unix_ms: lease.expires_unix_ms,
            backend_class: backend_class.to_string(),
            locator: locator.to_string(),
        };
        if let Some(open) = reentry {
            // Same-epoch re-entry: the previous open owns the authority and
            // its persisted hint is authoritative. Keep the CP row and the
            // existing hint; only refresh the hint when it actually changed
            // (typically the CP renewed `expires_unix_ms`). A failed save
            // restores the previous in-memory hint, does not increment the
            // refcount, and fails only this re-open.
            let previous = {
                let cache = self.cache.lock().await;
                cache.volume_leases.get(volume_id).cloned()
            };
            let persist_error = if previous.as_ref() == Some(&hint) {
                None
            } else {
                let mut cache = self.cache.lock().await;
                cache
                    .volume_leases
                    .insert(volume_id.to_string(), hint.clone());
                match &self.cache_path {
                    Some(path) => cache.save(path).await.err(),
                    None => None,
                }
            };
            if let Some(error) = persist_error {
                let mut cache = self.cache.lock().await;
                match previous {
                    Some(previous) => {
                        cache.volume_leases.insert(volume_id.to_string(), previous);
                    }
                    None => {
                        cache.volume_leases.remove(volume_id);
                    }
                }
                tracing::warn!(
                    volume_id,
                    epoch = lease.epoch,
                    error = %error,
                    "failed to persist a same-epoch re-entry lease hint; keeping the previous hint and refusing only this re-open"
                );
                return Err(ChvError::InvalidArgument {
                    field: "node_cache_lease_hint".to_string(),
                    reason: format!(
                        "NFS_LEASE_HINT_UNPERSISTED: volume {volume_id} refused its class nfs re-open because the committed lease hint could not be persisted: {error}"
                    ),
                });
            }
            {
                let mut open_epochs = lock_unpoisoned(&self.open_epochs);
                if let Some(current) = open_epochs.get_mut(volume_id) {
                    if current.epoch == open.epoch {
                        current.count += 1;
                    }
                }
            }
            tracing::info!(
                volume_id,
                epoch = lease.epoch,
                node = %self.node_id,
                operation_id = %grant_operation_id,
                active_opens = open.count + 1,
                "class nfs volume lease re-entered at the same epoch"
            );
            return Ok(Some(stord_proto::VolumeLeaseGrant {
                lease_epoch: lease.epoch,
                lease_holder_node_id: self.node_id.clone(),
                lease_operation_id: grant_operation_id,
                lease_expires_unix_ms: lease.expires_unix_ms,
            }));
        }
        // Insert before saving so a failed save still leaves the committed
        // epoch in memory: that in-memory hint is the retry record a later
        // release uses to end the CP row.
        let persist_error = {
            let mut cache = self.cache.lock().await;
            cache
                .volume_leases
                .insert(volume_id.to_string(), hint.clone());
            match &self.cache_path {
                Some(path) => cache.save(path).await.err(),
                None => None,
            }
        };
        if let Some(error) = persist_error {
            // A committed grant that cannot be recovered after a restart is
            // worse than a refused open: release after a restart would find
            // no hint and leave the `volume_lease` row held forever. Roll the
            // CP grant back and never hand it to the stord open. A failed
            // rollback keeps the in-memory hint above as the cleanup record.
            let rollback = self
                .authority
                .release(
                    &self.node_id,
                    volume_id,
                    lease.epoch,
                    "lease_hint_persist_failed",
                )
                .await;
            match rollback {
                Ok(()) => {
                    tracing::warn!(
                        volume_id,
                        epoch = lease.epoch,
                        error = %error,
                        "failed to persist the volume lease hint; rolled the committed CP grant back and refused the open"
                    );
                    let mut cache = self.cache.lock().await;
                    cache.volume_leases.remove(volume_id);
                    if let Some(path) = &self.cache_path {
                        if let Err(remove_error) = cache.save(path).await {
                            tracing::warn!(
                                volume_id,
                                epoch = lease.epoch,
                                error = %remove_error,
                                "failed to persist the rolled-back lease hint removal"
                            );
                        }
                    }
                }
                Err(rollback_error) => {
                    tracing::error!(
                        volume_id,
                        epoch = lease.epoch,
                        error = %error,
                        rollback_error = %rollback_error,
                        "failed to persist the volume lease hint and failed to roll the CP grant back; keeping the in-memory hint for a later release"
                    );
                }
            }
            return Err(ChvError::InvalidArgument {
                field: "node_cache_lease_hint".to_string(),
                reason: format!(
                    "NFS_LEASE_HINT_UNPERSISTED: volume {volume_id} refused its class nfs open because the committed lease hint could not be persisted: {error}"
                ),
            });
        }
        lock_unpoisoned(&self.open_epochs).insert(
            volume_id.to_string(),
            OpenGrant {
                epoch: lease.epoch,
                count: 1,
            },
        );
        tracing::info!(
            volume_id,
            epoch = lease.epoch,
            node = %self.node_id,
            operation_id = %grant_operation_id,
            "class nfs volume lease acquired"
        );
        Ok(Some(stord_proto::VolumeLeaseGrant {
            lease_epoch: lease.epoch,
            lease_holder_node_id: self.node_id.clone(),
            lease_operation_id: grant_operation_id,
            lease_expires_unix_ms: lease.expires_unix_ms,
        }))
    }

    /// Release authority for `volume_id` after the VMM/stord handle has closed.
    ///
    /// Only a lease this node acquired (the cached hint) is released. That is
    /// deliberate: a local/non-`nfs` cleanup must never query — much less
    /// release — a CP claim it does not own, and a missing hint simply means
    /// there is nothing of ours to release (success).
    ///
    /// Same-epoch ownership accounting: a release only counts when the caller
    /// confirmed the close. If the refcount for the live epoch is greater than
    /// one, another local open still uses the grant, so this release decrements
    /// the count and releases nothing. The CP row is released only when the
    /// last open's close has been confirmed, and the stord witness only after
    /// the CP accepted that release.
    ///
    /// On `NFS_LEASE_STALE`/`FENCED`/`SUSPECT` or an unreachable CP the cached
    /// hint is kept and the error returned (callers log it and continue — a
    /// stop/delete must not be blocked by authority loss).
    pub async fn release(&self, volume_id: &str, reason: &str) -> Result<(), ChvError> {
        // Serialize against a concurrent grant/acquire of the same volume:
        // the cached epoch read, the refcount decision, the CP release and
        // the hint mutation are one transition. Another volume is unaffected.
        let transition_lock = self.volume_lock(volume_id);
        let outcome = {
            // Own the guard's clone so the local `Arc` can be dropped before
            // the reclamation check below.
            let _transition = transition_lock.clone().lock_owned().await;
            self.release_under_lock(volume_id, reason).await
        };
        drop(transition_lock);
        self.reclaim_volume_lock(volume_id).await;
        outcome
    }

    async fn release_under_lock(&self, volume_id: &str, reason: &str) -> Result<(), ChvError> {
        let cached = {
            let cache = self.cache.lock().await;
            cache.volume_leases.get(volume_id).cloned()
        };
        let hint = match cached {
            Some(hint) => {
                if hint.node_id != self.node_id {
                    tracing::warn!(
                        volume_id,
                        cached_node = %hint.node_id,
                        node = %self.node_id,
                        "cached volume lease belongs to another node; refusing to release it"
                    );
                    return Ok(());
                }
                hint
            }
            None => {
                tracing::debug!(volume_id, reason, "no cached volume lease to release");
                return Ok(());
            }
        };

        // Decrement the local ownership count under the same lock as the
        // grant/hint mutation. A re-entry that arrived before this release
        // raised the count, so an older close can no longer tear down the
        // newer open's authority. Only the last confirmed close proceeds.
        // Keep the count until the CP accepts the release: if the release
        // fails, a later same-epoch re-entry must still add a reference so a
        // retried release cannot tear down the newer open either.
        let mut last_open = false;
        {
            let mut open_epochs = lock_unpoisoned(&self.open_epochs);
            if let Some(open) = open_epochs.get(volume_id) {
                if open.epoch == hint.epoch {
                    if open.count > 1 {
                        let remaining = open.count - 1;
                        if let Some(open) = open_epochs.get_mut(volume_id) {
                            open.count = remaining;
                        }
                        tracing::debug!(
                            volume_id,
                            epoch = hint.epoch,
                            remaining,
                            reason,
                            "closed one of several same-epoch opens; keeping the CP grant and witness"
                        );
                        return Ok(());
                    }
                    last_open = true;
                } else {
                    tracing::warn!(
                        volume_id,
                        released_epoch = hint.epoch,
                        open_epoch = open.epoch,
                        "open accounting epoch differs from the cached hint; not decrementing it"
                    );
                }
            }
        }

        let release = self
            .authority
            .release(&self.node_id, volume_id, hint.epoch, reason)
            .await;
        match release {
            Ok(()) => {
                if last_open {
                    lock_unpoisoned(&self.open_epochs).remove(volume_id);
                }
                tracing::info!(
                    volume_id,
                    epoch = hint.epoch,
                    node = %self.node_id,
                    reason,
                    "volume lease released"
                );
            }
            Err(error) => {
                if is_missing_lease(&error) {
                    if last_open {
                        lock_unpoisoned(&self.open_epochs).remove(volume_id);
                    }
                    tracing::info!(
                        volume_id,
                        epoch = hint.epoch,
                        reason,
                        "control-plane volume lease already absent"
                    );
                } else {
                    // Keep the hint: a later retry needs the same epoch, and
                    // clearing it would silently forget authority we may still
                    // hold. Never blocks the caller's stop/delete.
                    tracing::warn!(
                        volume_id,
                        epoch = hint.epoch,
                        node = %self.node_id,
                        error = %error,
                        "volume lease release failed; keeping the cached epoch"
                    );
                    return Err(error);
                }
            }
        }

        let released_this_epoch = {
            let mut cache = self.cache.lock().await;
            // Epoch-conditional removal: a newer grant must never be cleared
            // by an older release. (The per-volume lock already serializes
            // them; this is the second, explicit guard.)
            let still_the_released_epoch = cache
                .volume_leases
                .get(volume_id)
                .is_some_and(|current| current.epoch == hint.epoch);
            if still_the_released_epoch {
                cache.volume_leases.remove(volume_id);
                if let Some(path) = &self.cache_path {
                    if let Err(error) = cache.save(path).await {
                        tracing::warn!(
                            volume_id,
                            epoch = hint.epoch,
                            error = %error,
                            "failed to persist volume lease hint removal"
                        );
                    }
                }
            } else {
                tracing::warn!(
                    volume_id,
                    released_epoch = hint.epoch,
                    cached_epoch = cache
                        .volume_leases
                        .get(volume_id)
                        .map(|current| current.epoch),
                    "a newer lease hint replaced the released epoch; keeping it and skipping stale witness cleanup"
                );
            }
            still_the_released_epoch
        };

        if released_this_epoch && hint.backend_class == "nfs" && !hint.locator.is_empty() {
            if let Err(error) = self
                .witness
                .release(
                    volume_id,
                    &hint.backend_class,
                    &hint.locator,
                    &self.node_id,
                    hint.epoch,
                    reason,
                )
                .await
            {
                // The CP row is already released, so the witness is forensic
                // only now. A failure must not resurrect authority and must not
                // fail the caller's stop/delete.
                tracing::warn!(
                    volume_id,
                    epoch = hint.epoch,
                    error = %error,
                    "export witness release failed after the CP release; authority is already gone"
                );
            }
        }
        Ok(())
    }

    /// Drop the per-volume lock entry once nothing references it and no lease
    /// bookkeeping needs it. The check must run after both the waiter's local
    /// `Arc` and the transition guard are dropped; otherwise the map and local
    /// reference keep `strong_count` above one forever (the historical leak).
    async fn reclaim_volume_lock(&self, volume_id: &str) {
        {
            let open_epochs = lock_unpoisoned(&self.open_epochs);
            if open_epochs.contains_key(volume_id) {
                return;
            }
        }
        {
            let cache = self.cache.lock().await;
            if cache.volume_leases.contains_key(volume_id) {
                return;
            }
        }
        let mut locks = lock_unpoisoned(&self.volume_locks);
        if locks
            .get(volume_id)
            .is_some_and(|lock| Arc::strong_count(lock) == 1)
        {
            locks.remove(volume_id);
        }
    }

    /// Renew the cached grant for `volume_id` at `epoch` and persist the
    /// refreshed expiry on success (E07.3 renewal loop).
    ///
    /// The CP returns the same epoch on renewal (a renewal never reallocates);
    /// a different owner/epoch is treated as an internal inconsistency instead
    /// of silently accepting authority this node does not hold. Refusals keep
    /// their exact `NFS_LEASE_*` code so the caller can distinguish an
    /// unknown transport failure (retry) from definitive loss.
    pub async fn renew(&self, volume_id: &str, epoch: u64) -> Result<proto::VolumeLease, ChvError> {
        let lease = self
            .authority
            .renew(&self.node_id, volume_id, epoch)
            .await?;
        if lease.owner_node_id != self.node_id || lease.epoch != epoch {
            return Err(ChvError::Internal {
                reason: format!(
                    "control plane returned {:?} at epoch {} for renewal of volume {volume_id}; \
                     expected this node {:?} at epoch {epoch}",
                    lease.owner_node_id, lease.epoch, self.node_id
                ),
            });
        }
        {
            let mut cache = self.cache.lock().await;
            if let Some(hint) = cache.volume_leases.get_mut(volume_id) {
                if hint.epoch == epoch {
                    hint.expires_unix_ms = lease.expires_unix_ms;
                    if let Some(path) = &self.cache_path {
                        if let Err(error) = cache.save(path).await {
                            tracing::warn!(
                                volume_id,
                                epoch,
                                error = %error,
                                "failed to persist the renewed volume lease expiry"
                            );
                        }
                    }
                }
            }
        }
        Ok(lease)
    }

    /// Snapshot of the cached lease hints, used by the renewal loop so no
    /// cache lock is held across a CP RPC.
    pub async fn cached_leases(&self) -> Vec<(String, LeaseRecordHint)> {
        let cache = self.cache.lock().await;
        cache
            .volume_leases
            .iter()
            .map(|(volume_id, hint)| (volume_id.clone(), hint.clone()))
            .collect()
    }

    /// VM ids the cache currently records as attached to `volume_id`.
    pub async fn attached_vms(&self, volume_id: &str) -> Vec<String> {
        self.cache.lock().await.vms_attached_to_volume(volume_id)
    }

    /// This node's id, as recorded at construction (never a request value).
    pub fn node_id(&self) -> &str {
        &self.node_id
    }
}

/// Definitive authority loss during renewal (D-CL1). `NFS_LEASE_STALE`,
/// `NFS_LEASE_FENCED`, and `NFS_LEASE_SUSPECT` mean the CP no longer accepts
/// this node as the writer; every other failure (transport, CP unavailable,
/// malformed reply) is *unknown* and keeps retrying until `t_self_pause`.
pub fn is_definitive_lease_loss(error: &ChvError) -> bool {
    matches!(
        error,
        ChvError::LeaseRefused { code, .. }
            if matches!(
                code.as_str(),
                "NFS_LEASE_STALE" | "NFS_LEASE_FENCED" | "NFS_LEASE_SUSPECT"
            )
    )
}

fn is_missing_lease(error: &ChvError) -> bool {
    matches!(error, ChvError::NotFound { .. })
}

/// Map a `tonic::Status` from the CP lease RPC to a structured error, keeping
/// the contract code from the message. Never invents a code: a status without
/// an `NFS_LEASE_*` marker maps by gRPC code only.
pub fn status_to_chv_error(status: tonic::Status, volume_id: &str) -> ChvError {
    const CODES: &[&str] = &[
        "NFS_LEASE_HELD",
        "NFS_LEASE_STALE",
        "NFS_LEASE_FENCED",
        "NFS_LEASE_SUSPECT",
        "NFS_LEASE_INVALID",
        "NFS_LEASE_NOT_PREPARED",
        "NFS_LEASE_NOT_DESTINATION",
        "NFS_LEASE_SOURCE_RUNNING",
        "NFS_LEASE_UNAVAILABLE",
        "NFS_LEASE_UNFENCED",
        // Agent-local: the same volume is already open at a different
        // committed epoch in this process (see `VolumeLeaseManager`).
        "NFS_LEASE_CONCURRENT_OPEN",
    ];
    let message = status.message().to_string();
    if let Some(code) = CODES.iter().find(|code| message.contains(**code)) {
        return ChvError::LeaseRefused {
            code: (*code).to_string(),
            volume_id: volume_id.to_string(),
            message,
        };
    }
    match status.code() {
        tonic::Code::Unavailable | tonic::Code::DeadlineExceeded => {
            ChvError::ControlPlaneUnavailable { reason: message }
        }
        tonic::Code::Unauthenticated | tonic::Code::PermissionDenied => {
            ChvError::Unauthorized { reason: message }
        }
        tonic::Code::NotFound => ChvError::NotFound {
            resource: "volume_lease".to_string(),
            id: volume_id.to_string(),
        },
        tonic::Code::InvalidArgument => ChvError::InvalidArgument {
            field: "volume_lease".to_string(),
            reason: message,
        },
        _ => ChvError::Internal {
            reason: format!("control-plane volume lease RPC failed: {message}"),
        },
    }
}

/// Build a `VolumeLeaseGrant` for tests/diagnostics without touching the CP.
/// Production always goes through [`VolumeLeaseManager::grant_for_open`].
#[cfg(test)]
fn grant_for(
    holder: &str,
    operation_id: &str,
    epoch: u64,
    expires_unix_ms: i64,
) -> stord_proto::VolumeLeaseGrant {
    stord_proto::VolumeLeaseGrant {
        lease_epoch: epoch,
        lease_holder_node_id: holder.to_string(),
        lease_operation_id: operation_id.to_string(),
        lease_expires_unix_ms: expires_unix_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::Mutex as StdMutex;

    use crate::cache::NodeCache;

    #[derive(Default)]
    struct MockAuthority {
        acquire_result: StdMutex<Option<Result<proto::VolumeLease, ChvError>>>,
        get_result: StdMutex<Option<Option<proto::VolumeLease>>>,
        releases: StdMutex<Vec<(String, u64, String)>>,
        acquire_calls: AtomicUsize,
        release_error: StdMutex<Option<ChvError>>,
        next_epoch: AtomicU64,
        trace: Arc<StdMutex<Vec<&'static str>>>,
        /// `(node_id, volume_id, operation_id, purpose)` the manager sent.
        requests: StdMutex<Vec<(String, String, String, i32)>>,
        /// Set by the release/acquire race tests: the CP release parks at
        /// `reached` (inside the per-volume transition) and resumes at `go`.
        release_gates: StdMutex<Option<(Arc<tokio::sync::Barrier>, Arc<tokio::sync::Barrier>)>>,
        /// Set by the same-epoch interleaving test: the CP acquire parks at
        /// `reached` (inside the per-volume transition) and resumes at `go`.
        acquire_gates: StdMutex<Option<(Arc<tokio::sync::Barrier>, Arc<tokio::sync::Barrier>)>>,
    }

    impl MockAuthority {
        fn granting(epoch: u64) -> Self {
            let authority = Self::default();
            authority.next_epoch.store(epoch, Ordering::SeqCst);
            authority
        }
    }

    fn lease(volume_id: &str, node: &str, epoch: u64) -> proto::VolumeLease {
        proto::VolumeLease {
            volume_id: volume_id.to_string(),
            owner_node_id: node.to_string(),
            epoch,
            state: proto::VolumeLeaseState::Held as i32,
            operation_id: "op-grant".to_string(),
            purpose: proto::VolumeLeasePurpose::Write as i32,
            acquired_unix_ms: 1,
            renewed_unix_ms: 1,
            expires_unix_ms: 1_700_000_030_000,
            handoff_destination_node_id: None,
            handoff_epoch: None,
        }
    }

    #[async_trait]
    impl VolumeLeaseAuthority for MockAuthority {
        async fn acquire(
            &self,
            node_id: &str,
            volume_id: &str,
            operation_id: &str,
            purpose: proto::VolumeLeasePurpose,
        ) -> Result<proto::VolumeLease, ChvError> {
            self.acquire_calls.fetch_add(1, Ordering::SeqCst);
            self.requests.lock().unwrap().push((
                node_id.to_string(),
                volume_id.to_string(),
                operation_id.to_string(),
                purpose as i32,
            ));
            if let Some(result) = self.acquire_result.lock().unwrap().take() {
                return result;
            }
            let gates = self.acquire_gates.lock().unwrap().take();
            if let Some((reached, go)) = gates {
                // The caller already holds the per-volume transition lock.
                // Signal that the CP call is in flight, then wait to be let
                // through so an older release is forced to queue behind it.
                reached.wait().await;
                go.wait().await;
            }
            let epoch = self.next_epoch.load(Ordering::SeqCst);
            Ok(lease(volume_id, node_id, epoch))
        }

        async fn renew(
            &self,
            node_id: &str,
            volume_id: &str,
            epoch: u64,
        ) -> Result<proto::VolumeLease, ChvError> {
            Ok(lease(volume_id, node_id, epoch))
        }

        async fn release(
            &self,
            node_id: &str,
            volume_id: &str,
            epoch: u64,
            reason: &str,
        ) -> Result<(), ChvError> {
            self.releases
                .lock()
                .unwrap()
                .push((volume_id.to_string(), epoch, reason.to_string()));
            self.trace.lock().unwrap().push("cp");
            let gates = self.release_gates.lock().unwrap().take();
            if let Some((reached, go)) = gates {
                // The caller already holds the per-volume transition lock.
                // Signal that the CP call is in flight, then wait to be let
                // through so a concurrent grant is forced to queue.
                reached.wait().await;
                go.wait().await;
            }
            match self.release_error.lock().unwrap().take() {
                Some(error) => Err(error),
                None => {
                    let _ = node_id;
                    Ok(())
                }
            }
        }

        async fn get(&self, _volume_id: &str) -> Result<Option<proto::VolumeLease>, ChvError> {
            Ok(self.get_result.lock().unwrap().take().flatten())
        }
    }

    /// `(volume_id, holder_node, locator, epoch, reason)`.
    type WitnessRelease = (String, String, String, u64, String);

    #[derive(Default)]
    struct MockWitness {
        releases: StdMutex<Vec<WitnessRelease>>,
        fail: StdMutex<Option<ChvError>>,
        trace: Arc<StdMutex<Vec<&'static str>>>,
    }

    #[async_trait]
    impl LeaseWitnessReleaser for MockWitness {
        async fn release(
            &self,
            volume_id: &str,
            backend_class: &str,
            locator: &str,
            holder_node_id: &str,
            epoch: u64,
            reason: &str,
        ) -> Result<(), ChvError> {
            self.releases.lock().unwrap().push((
                volume_id.to_string(),
                holder_node_id.to_string(),
                locator.to_string(),
                epoch,
                reason.to_string(),
            ));
            self.trace.lock().unwrap().push("witness");
            let _ = backend_class;
            match self.fail.lock().unwrap().take() {
                Some(error) => Err(error),
                None => Ok(()),
            }
        }
    }

    fn manager_with(
        authority: Arc<dyn VolumeLeaseAuthority>,
        witness: Arc<dyn LeaseWitnessReleaser>,
        cache: Arc<Mutex<NodeCache>>,
        cache_path: Option<PathBuf>,
    ) -> VolumeLeaseManager {
        VolumeLeaseManager::new(authority, witness, "node-1", cache, cache_path)
    }

    fn nfs_locator() -> &'static str {
        "/mnt/chv-shared/vol-1.img"
    }

    #[tokio::test]
    async fn acquire_success_returns_the_exact_committed_grant_and_persists_it() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache.json");
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let authority = Arc::new(MockAuthority::granting(7));
        let witness = Arc::new(MockWitness::default());
        let manager = manager_with(
            authority.clone(),
            witness,
            cache.clone(),
            Some(cache_path.clone()),
        );

        let grant = manager
            .grant_for_open("vol-1", "nfs", nfs_locator(), "op-open", false)
            .await
            .expect("acquire")
            .expect("nfs grant");
        assert_eq!(
            authority.requests.lock().unwrap().as_slice(),
            [(
                "node-1".to_string(),
                "vol-1".to_string(),
                "op-open".to_string(),
                proto::VolumeLeasePurpose::Write as i32,
            )],
            "the acquire request carries this node, volume, operation, and write purpose"
        );

        assert_eq!(
            grant,
            stord_proto::VolumeLeaseGrant {
                lease_epoch: 7,
                lease_holder_node_id: "node-1".to_string(),
                lease_operation_id: "op-grant".to_string(),
                lease_expires_unix_ms: 1_700_000_030_000,
            }
        );
        let cached = cache.lock().await.volume_leases.get("vol-1").cloned();
        assert_eq!(
            cached,
            Some(LeaseRecordHint {
                node_id: "node-1".to_string(),
                epoch: 7,
                operation_id: "op-grant".to_string(),
                expires_unix_ms: 1_700_000_030_000,
                backend_class: "nfs".to_string(),
                locator: nfs_locator().to_string(),
            })
        );
        let reloaded = NodeCache::load(&cache_path).await.expect("reload cache");
        assert_eq!(reloaded.volume_leases.get("vol-1").unwrap().epoch, 7);
    }

    #[tokio::test]
    async fn non_nfs_open_never_contacts_the_cp_and_carries_no_lease() {
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let authority = Arc::new(MockAuthority::granting(1));
        let witness = Arc::new(MockWitness::default());
        let manager = manager_with(authority.clone(), witness, cache.clone(), None);

        let grant = manager
            .grant_for_open("vol-local", "local", "vol-local.img", "op-open", false)
            .await
            .expect("no CP needed");
        assert!(grant.is_none());
        assert_eq!(authority.acquire_calls.load(Ordering::SeqCst), 0);
        assert!(cache.lock().await.volume_leases.is_empty());
    }

    #[tokio::test]
    async fn read_only_nfs_open_is_refused_without_acquiring() {
        // v1 has no shared read-only `nfs` authority. Acquiring here would
        // take the writer's write lease (or fence it), so the agent refuses
        // the pair before the CP is contacted. A read-only non-`nfs` disk is
        // untouched (it never needed a lease).
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let authority = Arc::new(MockAuthority::granting(7));
        let witness = Arc::new(MockWitness::default());
        let manager = manager_with(authority.clone(), witness.clone(), cache.clone(), None);

        let error = manager
            .grant_for_open("vol-ro", "nfs", nfs_locator(), "op-open", true)
            .await
            .expect_err("a read-only nfs open must be refused");
        match &error {
            ChvError::InvalidArgument { field, reason } => {
                assert_eq!(field, "read_only");
                assert!(reason.contains("NFS_READ_ONLY_UNSUPPORTED:"), "{reason}");
                assert!(reason.contains("vol-ro"), "{reason}");
            }
            other => panic!("expected InvalidArgument, got {other:?}"),
        }
        assert_eq!(authority.acquire_calls.load(Ordering::SeqCst), 0);
        assert!(cache.lock().await.volume_leases.is_empty());
        assert!(witness.releases.lock().unwrap().is_empty());

        assert_eq!(
            manager
                .grant_for_open("vol-local", "local", "vol-local.img", "op-open", true)
                .await
                .expect("a read-only local open needs no lease"),
            None
        );
        assert_eq!(authority.acquire_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn acquire_refusal_preserves_the_cp_code_and_persists_nothing() {
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let authority = Arc::new(MockAuthority::granting(1));
        *authority.acquire_result.lock().unwrap() = Some(Err(ChvError::LeaseRefused {
            code: "NFS_LEASE_HELD".to_string(),
            volume_id: "vol-1".to_string(),
            message: "held by node-b at epoch 3".to_string(),
        }));
        let manager = manager_with(
            authority,
            Arc::new(MockWitness::default()),
            cache.clone(),
            None,
        );

        let error = manager
            .grant_for_open("vol-1", "nfs", nfs_locator(), "op-open", false)
            .await
            .expect_err("refused");
        assert!(error.to_string().contains("NFS_LEASE_HELD"), "{error}");
        assert!(cache.lock().await.volume_leases.is_empty());
    }

    #[tokio::test]
    async fn unreachable_cp_refuses_the_nfs_grant() {
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let authority = Arc::new(MockAuthority::granting(1));
        *authority.acquire_result.lock().unwrap() = Some(Err(ChvError::ControlPlaneUnavailable {
            reason: "connection refused".to_string(),
        }));
        let manager = manager_with(
            authority,
            Arc::new(MockWitness::default()),
            cache.clone(),
            None,
        );
        let error = manager
            .grant_for_open("vol-1", "nfs", nfs_locator(), "op-open", false)
            .await
            .expect_err("must fail closed");
        assert!(matches!(error, ChvError::ControlPlaneUnavailable { .. }));
        assert!(cache.lock().await.volume_leases.is_empty());
    }

    #[tokio::test]
    async fn release_uses_the_cached_epoch_then_releases_the_witness() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache.json");
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let trace = Arc::new(StdMutex::new(Vec::new()));
        let authority = Arc::new(MockAuthority {
            trace: trace.clone(),
            ..MockAuthority::granting(11)
        });
        let witness = Arc::new(MockWitness {
            trace: trace.clone(),
            ..MockWitness::default()
        });
        let manager = manager_with(
            authority.clone(),
            witness.clone(),
            cache.clone(),
            Some(cache_path),
        );
        manager
            .grant_for_open("vol-1", "nfs", nfs_locator(), "op-open", false)
            .await
            .unwrap();

        manager.release("vol-1", REASON_VM_DELETE).await.unwrap();

        assert_eq!(
            authority.releases.lock().unwrap().as_slice(),
            [("vol-1".to_string(), 11, REASON_VM_DELETE.to_string())]
        );
        assert_eq!(
            witness.releases.lock().unwrap().as_slice(),
            [(
                "vol-1".to_string(),
                "node-1".to_string(),
                nfs_locator().to_string(),
                11,
                REASON_VM_DELETE.to_string(),
            )]
        );
        assert_eq!(
            trace.lock().unwrap().as_slice(),
            ["cp", "witness"],
            "the CP row must be released before the forensic witness"
        );
        assert!(cache.lock().await.volume_leases.is_empty());
    }

    #[tokio::test]
    async fn release_without_a_live_cp_lease_is_success() {
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let authority = Arc::new(MockAuthority::default());
        let witness = Arc::new(MockWitness::default());
        let manager = manager_with(authority.clone(), witness.clone(), cache, None);

        manager.release("vol-1", REASON_VM_STOP).await.unwrap();
        assert!(authority.releases.lock().unwrap().is_empty());
        assert!(witness.releases.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn release_when_the_cp_row_is_already_gone_is_success() {
        // The CP release is idempotent, but a `NotFound` must still be
        // treated as "nothing of mine is live": drop the hint and release
        // the witness instead of retrying forever.
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let authority = Arc::new(MockAuthority::granting(11));
        let witness = Arc::new(MockWitness::default());
        let manager = manager_with(authority.clone(), witness.clone(), cache.clone(), None);
        manager
            .grant_for_open("vol-1", "nfs", nfs_locator(), "op-open", false)
            .await
            .unwrap();
        *authority.release_error.lock().unwrap() = Some(ChvError::NotFound {
            resource: "volume_lease".to_string(),
            id: "vol-1".to_string(),
        });

        manager.release("vol-1", REASON_VM_DELETE).await.unwrap();

        assert!(cache.lock().await.volume_leases.is_empty());
        assert_eq!(witness.releases.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn stale_release_keeps_the_hint_and_does_not_touch_the_witness() {
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let authority = Arc::new(MockAuthority::granting(11));
        let witness = Arc::new(MockWitness::default());
        let manager = manager_with(authority.clone(), witness.clone(), cache.clone(), None);
        manager
            .grant_for_open("vol-1", "nfs", nfs_locator(), "op-open", false)
            .await
            .unwrap();
        *authority.release_error.lock().unwrap() = Some(ChvError::LeaseRefused {
            code: "NFS_LEASE_STALE".to_string(),
            volume_id: "vol-1".to_string(),
            message: "epoch 11 is behind current 12".to_string(),
        });

        let error = manager
            .release("vol-1", REASON_VM_DELETE)
            .await
            .expect_err("stale release surfaces for logging");
        assert!(error.to_string().contains("NFS_LEASE_STALE"), "{error}");
        assert_eq!(
            cache
                .lock()
                .await
                .volume_leases
                .get("vol-1")
                .map(|hint| hint.epoch),
            Some(11),
            "a failed release must keep the epoch for the next retry"
        );
        assert!(
            witness.releases.lock().unwrap().is_empty(),
            "the witness is only released after the CP accepts the release"
        );
    }

    #[tokio::test]
    async fn failed_release_keeps_accounting_so_a_retry_cannot_tear_down_a_new_open() {
        // A confirmed close whose CP release fails keeps the hint. If the
        // volume is then re-opened at the same epoch, the unresolved release
        // must still count so its retry cannot release the new open's grant.
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let authority = Arc::new(MockAuthority::granting(11));
        let witness = Arc::new(MockWitness::default());
        let manager = manager_with(authority.clone(), witness.clone(), cache.clone(), None);
        manager
            .grant_for_open("vol-1", "nfs", nfs_locator(), "op-open-1", false)
            .await
            .unwrap();
        *authority.release_error.lock().unwrap() = Some(ChvError::LeaseRefused {
            code: "NFS_LEASE_STALE".to_string(),
            volume_id: "vol-1".to_string(),
            message: "epoch 11 is behind current 12".to_string(),
        });
        manager
            .release("vol-1", REASON_VM_DELETE)
            .await
            .expect_err("stale release surfaces for logging");
        assert_eq!(
            manager
                .open_epochs
                .lock()
                .unwrap()
                .get("vol-1")
                .map(|open| (open.epoch, open.count)),
            Some((11, 1)),
            "a failed release must keep its open accounting for the retry"
        );

        // Same-epoch re-entry while the release is unresolved adds a
        // reference (and keeps the shared hint/grant).
        manager
            .grant_for_open("vol-1", "nfs", nfs_locator(), "op-open-2", false)
            .await
            .expect("same-epoch re-open")
            .expect("nfs grant");
        assert_eq!(
            manager
                .open_epochs
                .lock()
                .unwrap()
                .get("vol-1")
                .map(|open| (open.epoch, open.count)),
            Some((11, 2))
        );

        // The old release retries: it only decrements to one, so no CP call
        // and no authority loss for the new open.
        *authority.release_error.lock().unwrap() = None;
        let releases_before = authority.releases.lock().unwrap().len();
        manager.release("vol-1", REASON_VM_DELETE).await.unwrap();
        assert_eq!(
            authority.releases.lock().unwrap().len(),
            releases_before,
            "the retried older release must not contact the CP while another open exists"
        );
        assert_eq!(
            cache
                .lock()
                .await
                .volume_leases
                .get("vol-1")
                .map(|hint| hint.epoch),
            Some(11),
            "the shared hint stays live for the new open"
        );

        // The new open's close is the last reference and releases normally.
        manager.release("vol-1", REASON_VM_STOP).await.unwrap();
        assert_eq!(
            authority.releases.lock().unwrap().len(),
            releases_before + 1
        );
        assert!(cache.lock().await.volume_leases.is_empty());
        assert_eq!(witness.releases.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn witness_failure_after_cp_release_does_not_restore_authority() {
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let authority = Arc::new(MockAuthority::granting(11));
        let witness = Arc::new(MockWitness::default());
        *witness.fail.lock().unwrap() = Some(ChvError::BackendUnavailable {
            backend: "stord".to_string(),
            reason: "NFS_LEASE_UNAVAILABLE".to_string(),
        });
        let manager = manager_with(authority.clone(), witness, cache.clone(), None);
        manager
            .grant_for_open("vol-1", "nfs", nfs_locator(), "op-open", false)
            .await
            .unwrap();

        manager.release("vol-1", REASON_VM_DELETE).await.unwrap();
        assert_eq!(authority.releases.lock().unwrap().len(), 1);
        assert!(cache.lock().await.volume_leases.is_empty());
    }

    #[tokio::test]
    async fn second_open_at_a_new_epoch_is_refused_and_the_new_grant_rolled_back() {
        // Policy (documented in the spec/evidence): stord serves one session
        // per volume+path, so re-entry at the committed epoch is the same
        // open (re-attach/recovery). A different epoch while one is active is
        // a second writer generation and is refused deterministically rather
        // than collapsing both onto one handle.
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let authority = Arc::new(MockAuthority::granting(7));
        let witness = Arc::new(MockWitness::default());
        let manager = manager_with(authority.clone(), witness.clone(), cache.clone(), None);

        let first = manager
            .grant_for_open("vol-1", "nfs", nfs_locator(), "op-open-1", false)
            .await
            .expect("first open")
            .expect("nfs grant");
        assert_eq!(first.lease_epoch, 7);

        authority.next_epoch.store(8, Ordering::SeqCst);
        let error = manager
            .grant_for_open("vol-1", "nfs", nfs_locator(), "op-open-2", false)
            .await
            .expect_err("a concurrent open at a new epoch must be refused");
        match &error {
            ChvError::LeaseRefused { code, .. } => {
                assert_eq!(code, "NFS_LEASE_CONCURRENT_OPEN");
            }
            other => panic!("expected LeaseRefused, got {other:?}"),
        }
        assert_eq!(
            cache
                .lock()
                .await
                .volume_leases
                .get("vol-1")
                .map(|hint| hint.epoch),
            Some(7),
            "the active open keeps its committed epoch"
        );
        assert_eq!(
            authority.releases.lock().unwrap().as_slice(),
            [(
                "vol-1".to_string(),
                8,
                "concurrent_open_refused".to_string()
            )],
            "the refused grant is rolled back, not leaked"
        );
        assert!(
            witness.releases.lock().unwrap().is_empty(),
            "the refused open never wrote a witness"
        );
    }

    #[tokio::test]
    async fn reentry_at_the_same_epoch_is_the_same_open() {
        // The reconcile re-attach and the in-process recovery re-open call
        // grant_for_open again for a volume whose session never closed. The
        // CP returns the same epoch (same-owner acquire is idempotent), which
        // is the same stord session, so it must stay allowed.
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let authority = Arc::new(MockAuthority::granting(7));
        let manager = manager_with(
            authority.clone(),
            Arc::new(MockWitness::default()),
            cache.clone(),
            None,
        );
        let first = manager
            .grant_for_open("vol-1", "nfs", nfs_locator(), "op-open-1", false)
            .await
            .unwrap()
            .unwrap();
        let second = manager
            .grant_for_open("vol-1", "nfs", nfs_locator(), "op-attach-2", false)
            .await
            .expect("same-epoch re-entry is the same open")
            .unwrap();
        assert_eq!(first.lease_epoch, second.lease_epoch);
        assert!(authority.releases.lock().unwrap().is_empty());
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
    async fn release_of_an_older_epoch_cannot_remove_the_newer_grant() {
        // Race shape: release(E) is inside its CP call when acquire(E+1)
        // starts. Per-volume serialization makes the acquire queue, so the
        // release clears E, the acquire then installs E+1, and the older
        // release never sees or clears the newer hint and never issues
        // witness cleanup at the newer epoch.
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let authority = Arc::new(MockAuthority::granting(11));
        let witness = Arc::new(MockWitness::default());
        let manager = manager_with(authority.clone(), witness.clone(), cache.clone(), None);
        manager
            .grant_for_open("vol-1", "nfs", nfs_locator(), "op-open-1", false)
            .await
            .unwrap();

        let reached = Arc::new(tokio::sync::Barrier::new(2));
        let go = Arc::new(tokio::sync::Barrier::new(2));
        *authority.release_gates.lock().unwrap() = Some((reached.clone(), go.clone()));

        let releaser = {
            let manager = manager.clone();
            tokio::spawn(async move { manager.release("vol-1", REASON_VM_DELETE).await })
        };
        // The release now holds the per-volume transition lock and is parked
        // in the CP call.
        reached.wait().await;

        authority.next_epoch.store(12, Ordering::SeqCst);
        let acquirer = {
            let manager = manager.clone();
            tokio::spawn(async move {
                manager
                    .grant_for_open("vol-1", "nfs", nfs_locator(), "op-open-2", false)
                    .await
            })
        };
        // Let the release finish; the queued acquire installs the newer hint.
        go.wait().await;

        releaser.await.unwrap().unwrap();
        let newer = acquirer.await.unwrap().expect("newer grant").unwrap();
        assert_eq!(newer.lease_epoch, 12);
        assert_eq!(
            cache
                .lock()
                .await
                .volume_leases
                .get("vol-1")
                .map(|hint| hint.epoch),
            Some(12),
            "the newer grant survives the older release"
        );
        assert_eq!(
            authority.releases.lock().unwrap().as_slice(),
            [("vol-1".to_string(), 11, REASON_VM_DELETE.to_string())],
            "only the older epoch was released"
        );
        assert_eq!(
            witness.releases.lock().unwrap().as_slice(),
            [(
                "vol-1".to_string(),
                "node-1".to_string(),
                nfs_locator().to_string(),
                11,
                REASON_VM_DELETE.to_string(),
            )],
            "the witness cleanup is for the released epoch only"
        );

        // The newer epoch is still releasable.
        manager.release("vol-1", REASON_VM_STOP).await.unwrap();
        assert_eq!(
            authority.releases.lock().unwrap().last(),
            Some(&("vol-1".to_string(), 12, REASON_VM_STOP.to_string()))
        );
        assert!(cache.lock().await.volume_leases.is_empty());
    }

    #[tokio::test]
    async fn same_epoch_reentry_keeps_authority_until_the_second_close() {
        // Exact interleaving: open at E → close → same-epoch re-open → the
        // older close's release runs. The re-open raises the refcount while
        // the older release waits on the per-volume lock, so that release
        // decrements to one and releases nothing. The CP row and witness stay
        // live until the second open also closes.
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let authority = Arc::new(MockAuthority::granting(11));
        let witness = Arc::new(MockWitness::default());
        let manager = manager_with(authority.clone(), witness.clone(), cache.clone(), None);
        manager
            .grant_for_open("vol-1", "nfs", nfs_locator(), "op-open-1", false)
            .await
            .unwrap();

        let reached = Arc::new(tokio::sync::Barrier::new(2));
        let go = Arc::new(tokio::sync::Barrier::new(2));
        *authority.acquire_gates.lock().unwrap() = Some((reached.clone(), go.clone()));

        let reopener = {
            let manager = manager.clone();
            tokio::spawn(async move {
                manager
                    .grant_for_open("vol-1", "nfs", nfs_locator(), "op-open-2", false)
                    .await
            })
        };
        // The re-open holds the transition lock and is parked in the CP
        // acquire; the older close's release then queues behind it.
        reached.wait().await;
        let older_release = {
            let manager = manager.clone();
            tokio::spawn(async move { manager.release("vol-1", REASON_VM_DELETE).await })
        };
        go.wait().await;

        let reopened = reopener
            .await
            .unwrap()
            .expect("same-epoch re-open")
            .unwrap();
        assert_eq!(reopened.lease_epoch, 11);
        older_release.await.unwrap().unwrap();

        assert!(
            authority.releases.lock().unwrap().is_empty(),
            "the older close must not release the CP row the second open relies on"
        );
        assert!(
            witness.releases.lock().unwrap().is_empty(),
            "the older close must not release the witness either"
        );
        assert_eq!(
            cache
                .lock()
                .await
                .volume_leases
                .get("vol-1")
                .map(|hint| hint.epoch),
            Some(11),
            "the shared hint stays live while the second open exists"
        );

        // The second close is the last confirmed close: now authority ends.
        manager.release("vol-1", REASON_VM_STOP).await.unwrap();
        assert_eq!(
            authority.releases.lock().unwrap().as_slice(),
            [("vol-1".to_string(), 11, REASON_VM_STOP.to_string())]
        );
        assert_eq!(witness.releases.lock().unwrap().len(), 1);
        assert!(cache.lock().await.volume_leases.is_empty());
    }

    #[tokio::test]
    async fn same_epoch_reentry_hint_persist_failure_keeps_the_first_open() {
        // Finding B: a same-epoch re-entry whose hint cannot be persisted must
        // restore the previous hint and fail only the re-open. It must never
        // release the shared CP row or remove the first open's hint/accounting.
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache.json");
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let authority = Arc::new(MockAuthority::granting(7));
        let witness = Arc::new(MockWitness::default());
        let manager = manager_with(
            authority.clone(),
            witness.clone(),
            cache.clone(),
            Some(cache_path.clone()),
        );
        manager
            .grant_for_open("vol-1", "nfs", nfs_locator(), "op-open-1", false)
            .await
            .expect("first open")
            .expect("nfs grant");

        // Make the re-entry's hint differ (a renewal refreshed its expiry),
        // then replace the cache file with a directory so the save must fail.
        {
            let mut cache = cache.lock().await;
            cache
                .volume_leases
                .get_mut("vol-1")
                .expect("first hint")
                .expires_unix_ms += 1;
        }
        std::fs::remove_file(&cache_path).unwrap();
        std::fs::create_dir(&cache_path).unwrap();

        let error = manager
            .grant_for_open("vol-1", "nfs", nfs_locator(), "op-attach-2", false)
            .await
            .expect_err("an unpersistable re-entry hint must fail only this open");
        assert!(
            error.to_string().contains("NFS_LEASE_HINT_UNPERSISTED:"),
            "{error}"
        );

        assert!(
            authority.releases.lock().unwrap().is_empty(),
            "a re-entry failure must never release the first open's CP row"
        );
        assert!(
            witness.releases.lock().unwrap().is_empty(),
            "a re-entry failure must not touch the witness"
        );
        let hint = cache
            .lock()
            .await
            .volume_leases
            .get("vol-1")
            .cloned()
            .expect("the first open's hint must survive");
        assert_eq!(hint.epoch, 7);
        assert_eq!(
            hint.expires_unix_ms, 1_700_000_030_001,
            "the previous in-memory hint is restored exactly"
        );
        {
            let open_epochs = manager.open_epochs.lock().unwrap();
            assert_eq!(
                open_epochs
                    .get("vol-1")
                    .map(|open| (open.epoch, open.count)),
                Some((7, 1)),
                "the failed re-entry must not raise or drop the first open's count"
            );
        }

        // The first open can still close and release normally.
        manager.release("vol-1", REASON_VM_DELETE).await.unwrap();
        assert_eq!(
            authority.releases.lock().unwrap().as_slice(),
            [("vol-1".to_string(), 7, REASON_VM_DELETE.to_string())]
        );
        assert_eq!(witness.releases.lock().unwrap().len(), 1);
        assert!(cache.lock().await.volume_leases.is_empty());
    }

    #[tokio::test]
    async fn per_volume_lock_entries_are_reclaimed_after_the_last_release() {
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let authority = Arc::new(MockAuthority::granting(3));
        let manager = manager_with(
            authority.clone(),
            Arc::new(MockWitness::default()),
            cache.clone(),
            None,
        );
        manager
            .grant_for_open("vol-1", "nfs", nfs_locator(), "op-open", false)
            .await
            .unwrap();
        manager.release("vol-1", REASON_VM_DELETE).await.unwrap();

        assert!(
            manager.volume_locks.lock().unwrap().is_empty(),
            "the per-volume lock entry must be reclaimed after the last release"
        );
    }

    #[tokio::test]
    async fn a_per_volume_lock_with_a_waiter_is_not_reclaimed() {
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let authority = Arc::new(MockAuthority::granting(4));
        let manager = manager_with(
            authority.clone(),
            Arc::new(MockWitness::default()),
            cache.clone(),
            None,
        );

        // Hold a waiter/extra strong reference on purpose.
        let waiter = manager.volume_lock("vol-1");
        manager
            .grant_for_open("vol-1", "nfs", nfs_locator(), "op-open", false)
            .await
            .unwrap();
        manager.release("vol-1", REASON_VM_DELETE).await.unwrap();

        assert!(
            manager.volume_locks.lock().unwrap().contains_key("vol-1"),
            "a lock another task still references must not be removed"
        );
        drop(waiter);
        // A later no-hint release reclaims it now that nothing references it.
        manager.release("vol-1", REASON_VM_DELETE).await.unwrap();
        assert!(
            manager.volume_locks.lock().unwrap().is_empty(),
            "the entry is reclaimed once the waiter drops"
        );
    }

    #[tokio::test]
    async fn hint_persist_failure_rolls_back_the_grant_and_refuses_the_open() {
        // A committed grant whose hint cannot survive a restart would let the
        // CP row stay held forever (release finds no hint). The manager must
        // roll the grant back and refuse the open instead of handing the grant
        // to stord.
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocked");
        std::fs::write(&blocker, b"not a directory").unwrap();
        let cache_path = blocker.join("cache.json");
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let authority = Arc::new(MockAuthority::granting(7));
        let witness = Arc::new(MockWitness::default());
        let manager = manager_with(
            authority.clone(),
            witness.clone(),
            cache.clone(),
            Some(cache_path),
        );

        let error = manager
            .grant_for_open("vol-1", "nfs", nfs_locator(), "op-open", false)
            .await
            .expect_err("a grant whose hint cannot be persisted must not be handed on");

        assert!(
            matches!(
                error,
                ChvError::InvalidArgument { ref field, .. } if field == "node_cache_lease_hint"
            ),
            "{error:?}"
        );
        assert!(
            error.to_string().contains("NFS_LEASE_HINT_UNPERSISTED:"),
            "{error}"
        );
        assert!(error.to_string().contains("vol-1"), "{error}");
        assert_eq!(
            authority.releases.lock().unwrap().as_slice(),
            [(
                "vol-1".to_string(),
                7,
                "lease_hint_persist_failed".to_string()
            )],
            "the committed CP grant is rolled back before the open is refused"
        );
        assert!(
            cache.lock().await.volume_leases.is_empty(),
            "a successful rollback also drops the in-memory hint"
        );
        assert!(
            witness.releases.lock().unwrap().is_empty(),
            "no witness was written, so there is nothing to release"
        );
    }

    #[tokio::test]
    async fn hint_persist_failure_with_a_failed_rollback_keeps_the_cleanup_hint() {
        // If the rollback also fails, the in-memory hint is the retryable
        // cleanup record: the next release presents the committed epoch. The
        // open is still refused.
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocked");
        std::fs::write(&blocker, b"not a directory").unwrap();
        let cache_path = blocker.join("cache.json");
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let authority = Arc::new(MockAuthority::granting(9));
        *authority.release_error.lock().unwrap() = Some(ChvError::ControlPlaneUnavailable {
            reason: "cp down".to_string(),
        });
        let manager = manager_with(
            authority.clone(),
            Arc::new(MockWitness::default()),
            cache.clone(),
            Some(cache_path),
        );

        let error = manager
            .grant_for_open("vol-2", "nfs", nfs_locator(), "op-open", false)
            .await
            .expect_err("the open is refused even when the rollback fails");
        assert!(
            error.to_string().contains("NFS_LEASE_HINT_UNPERSISTED:"),
            "{error}"
        );
        assert_eq!(
            cache
                .lock()
                .await
                .volume_leases
                .get("vol-2")
                .map(|hint| hint.epoch),
            Some(9),
            "the committed epoch stays as the retryable cleanup record"
        );
    }

    #[test]
    fn status_mapping_keeps_the_cp_code_and_never_invents_one() {
        let held = status_to_chv_error(
            tonic::Status::already_exists("NFS_LEASE_HELD on vol-1: held by node-b"),
            "vol-1",
        );
        assert!(matches!(
            held,
            ChvError::LeaseRefused { ref code, .. } if code == "NFS_LEASE_HELD"
        ));

        let unavailable = status_to_chv_error(tonic::Status::unavailable("offline"), "vol-1");
        assert!(matches!(
            unavailable,
            ChvError::ControlPlaneUnavailable { .. }
        ));
    }

    #[test]
    fn grant_helper_is_available_to_tests() {
        let grant = grant_for("node-1", "op", 3, 9);
        assert_eq!(grant.lease_epoch, 3);
        assert_eq!(grant.lease_holder_node_id, "node-1");
        assert_eq!(grant.lease_operation_id, "op");
        assert_eq!(grant.lease_expires_unix_ms, 9);
    }
}

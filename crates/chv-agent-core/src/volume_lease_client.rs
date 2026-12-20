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
//! * **Live opens vs pending release.** Every authorized open increments a
//!   per-`(volume, epoch)` `live_opens` count; only a confirmed close
//!   decrements it. When it reaches zero the CP row is released (then the
//!   witness), and only then is the hint removed epoch-conditionally. A CP
//!   release failure leaves `live_opens = 0` and sets `release_pending`, keeping
//!   the hint; the next last close, a different-epoch grant, or the renewal
//!   worker retries it. A failed release is never counted as a live open, so a
//!   same-epoch re-entry raises real live ownership and its close cannot stop
//!   at a phantom reference. A re-entry whose hint cannot be persisted restores
//!   the previous hint and fails only that open; it never releases the live CP
//!   row or clears `release_pending`.
//! * **Attachment confirmation is per `(volume, vm)`.** A live open proves a
//!   stord session exists, not that it is attached to a particular VM. Every
//!   successful `attach_volume_to_vm` records the VM in
//!   [`VolumeLeaseManager::mark_attached`]; a confirmed detach/close clears it
//!   through [`VolumeLeaseManager::mark_detached`]. Legacy reconcile uses the
//!   pair to repair an attachment whose failed attach could not be unwound,
//!   instead of skipping the volume forever because `live_opens > 0`.
//!
//! Renewal is served here as the CP-facing [`VolumeLeaseAuthority::renew`]
//! call plus [`VolumeLeaseManager::renew`]; the supervised cadence and the
//! local self-pause enforcement live in
//! [`crate::volume_lease_renewal`].

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chv_errors::ChvError;
use chv_stord_api::chv_stord_api as stord_proto;
use control_plane_node_api::control_plane_node_api as proto;
use tokio::sync::Mutex;

use crate::cache::{LeaseRecordHint, NodeCache, LEASE_HINT_PURPOSE_HANDOFF_PREPARE};
use crate::control_plane::ControlPlaneClient;
use crate::daemon_clients::StordClient;

/// Release reasons recorded on the CP row. These are the authority-ending
/// events this slice wires; other callers may pass their own reason text.
pub const REASON_VM_STOP: &str = "vm_stop";
pub const REASON_VM_DELETE: &str = "vm_delete";
pub const REASON_VOLUME_DELETE: &str = "volume_delete";
/// Retry of a confirmed close whose earlier CP release failed.
pub const REASON_PENDING_RELEASE_RETRY: &str = "pending_release_retry";
/// Reconcile repaired an attachment by closing a cached stord session that
/// answered `NOT_FOUND`, then released the authority it no longer held.
pub const REASON_RECONCILE_REPAIR: &str = "reconcile_repair";
/// A create retry repaired the previous attempt's leftover provisioning
/// session (closed it, then released the authority that attempt held).
pub const REASON_CREATE_PROVISIONING_REPAIR: &str = "create_provisioning_repair";
/// A standalone create finished provisioning and closed its session. The
/// authority ends because the volume is now idle, not because it is deleted;
/// using `volume_delete` here made the CP audit trail claim a destroy.
pub const REASON_CREATE_PROVISIONING_COMPLETE: &str = "create_provisioning_complete";
/// A standalone create failed after the CP grant, before a usable volume
/// existed (stord unreachable or the open refused).
pub const REASON_CREATE_PROVISIONING_FAILED: &str = "create_provisioning_failed";
/// A strictly newer CP grant superseded an unresolved pending release.
pub const REASON_PENDING_RELEASE_SUPERSEDED: &str = "pending_release_superseded";

/// D-CL1 rule 3 violation kind: the holder could neither pause nor stop the
/// VMs writing the volume. The control plane closes the volume as `suspect`.
pub const VIOLATION_WRITE_UNFENCED: &str = "write_unfenced";

/// Agent-side mirror of the control plane's bound on a violation `reason`.
///
/// `VolumeLeaseServiceImplementation::report_volume_lease_violation` refuses a
/// reason longer than this with `INVALID_ARGUMENT`
/// (`crates/chv-controlplane-service/src/volume_lease.rs`,
/// `VIOLATION_REASON_MAX_BYTES`). A refused report leaves the volume's
/// fail-closed signal unrecorded, so **no** agent path may ever send a reason
/// above this limit.
pub const VIOLATION_REASON_MAX_BYTES: usize = 512;

/// Suffix appended to a truncated reason so operators can see it was cut.
const VIOLATION_REASON_TRUNCATION_MARKER: &str = "…(truncated)";

/// Truncate `reason` to at most `max_bytes` UTF-8 bytes **on a character
/// boundary**, appending `…(truncated)` when anything was cut.
///
/// The returned string never exceeds `max_bytes`. Callers use this to keep a
/// runtime error out of the control-plane limit without losing the marker that
/// says which enforcement stage failed.
pub fn bound_violation_reason(reason: &str, max_bytes: usize) -> String {
    if reason.len() <= max_bytes {
        return reason.to_string();
    }
    let marker = if VIOLATION_REASON_TRUNCATION_MARKER.len() <= max_bytes {
        VIOLATION_REASON_TRUNCATION_MARKER
    } else {
        // Degenerate budget (production callers use 180/512): keep the marker
        // itself inside the budget on a character boundary.
        let mut end = max_bytes;
        while end > 0 && !VIOLATION_REASON_TRUNCATION_MARKER.is_char_boundary(end) {
            end -= 1;
        }
        &VIOLATION_REASON_TRUNCATION_MARKER[..end]
    };
    let budget = max_bytes - marker.len();
    let mut end = budget.min(reason.len());
    while end > 0 && !reason.is_char_boundary(end) {
        end -= 1;
    }
    let mut bounded = String::with_capacity(end + marker.len());
    bounded.push_str(&reason[..end]);
    bounded.push_str(marker);
    bounded
}

/// Per-call deadline for the agent's volume-lease RPCs (acquire/renew/release/
/// get/report_violation), including the lazy reconnect that precedes them.
///
/// The renewal supervisor aborts a whole tick at 5 s, so a 4 s lease call
/// leaves headroom for the local pause path. A blackholed connection or a hung
/// RPC is therefore converted into a typed, retryable
/// [`ChvError::ControlPlaneUnavailable`] naming the operation and volume
/// instead of consuming the tick budget and losing the failure episode.
const LEASE_RPC_TIMEOUT: Duration = Duration::from_secs(4);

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

    /// Report a fail-closed violation (D-CL1 rule 3). Returns `true` when the
    /// control plane durably closed the volume and `false` on an idempotent
    /// replay of the same violation.
    async fn report_volume_lease_violation(
        &self,
        node_id: &str,
        volume_id: &str,
        epoch: u64,
        kind: &str,
        reason: &str,
    ) -> Result<bool, ChvError>;
}

/// stord-side witness release. Kept separate from the CP authority so a test
/// can observe the order (CP first, then witness) without a daemon.
#[async_trait]
pub trait LeaseWitnessReleaser: Send + Sync {
    // The release is addressed by the same locator contract the open used
    // (volume, class, locator, options) plus holder/epoch/reason; bundling it
    // into a struct would only move the argument list one level down.
    #[allow(clippy::too_many_arguments)]
    async fn release(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: &HashMap<String, String>,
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

    /// Clone the connected client out of the lock so independent volume-lease
    /// RPCs can run concurrently on the same multiplexed channel.
    ///
    /// The lock is held only for the lazy connect and the clone, never across
    /// an RPC. Holding it across the RPC would serialize renewals, and the
    /// supervisor's whole-tick deadline would then starve every volume queued
    /// behind a blackholed one (E07 review F2: D-CL1 rule 3 must be reached for
    /// every volume, not only the first in `BTreeMap` order).
    async fn connected_client(&self) -> Result<ControlPlaneClient, ChvError> {
        let mut guard = self.client.lock().await;
        if guard.is_none() {
            let Some(connection) = self.connection.as_ref() else {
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
            *guard = Some(connected);
        }
        guard.clone().ok_or_else(|| ChvError::Internal {
            reason: "volume lease client lost its control-plane connection".to_string(),
        })
    }

    /// Drop the shared channel after a transport-level failure so the next
    /// call reconnects. A concurrent successful call may have re-established
    /// it; clearing anyway only costs one reconnect.
    async fn drop_transport(&self, error: &ChvError) {
        if matches!(error, ChvError::ControlPlaneUnavailable { .. }) {
            *self.client.lock().await = None;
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

/// Bound one volume-lease control-plane call by [`LEASE_RPC_TIMEOUT`].
///
/// The deadline also covers waiting for the (brief) client lock and the lazy
/// reconnect, so a wedged shared connection cannot consume several volumes'
/// budgets. Elapsing cancels the future; the transport is discarded only after
/// the timeout resolves, never while the guard is held. A timeout is an
/// *unknown* result (the CP may still have acted), which is exactly what
/// `ControlPlaneUnavailable` means to the renewal worker.
async fn run_lease_rpc<F, T>(
    operation: &'static str,
    volume_id: &str,
    future: F,
) -> Result<T, ChvError>
where
    F: std::future::Future<Output = Result<T, ChvError>>,
{
    match tokio::time::timeout(LEASE_RPC_TIMEOUT, future).await {
        Ok(result) => result,
        Err(_) => {
            tracing::warn!(
                operation,
                volume_id,
                timeout_ms = LEASE_RPC_TIMEOUT.as_millis() as u64,
                "volume lease control-plane RPC timed out"
            );
            Err(ChvError::ControlPlaneUnavailable {
                reason: format!(
                    "volume lease {operation} for volume {volume_id} timed out after {} ms",
                    LEASE_RPC_TIMEOUT.as_millis()
                ),
            })
        }
    }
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
        let result = run_lease_rpc("acquire", volume_id, async {
            let mut client = self.connected_client().await?;
            client.acquire_volume_lease(request).await
        })
        .await;
        match result {
            Ok(response) => response.lease.ok_or_else(|| ChvError::Internal {
                reason: format!(
                    "control plane returned no lease for volume {volume_id} after a successful acquire"
                ),
            }),
            Err(error) => {
                self.drop_transport(&error).await;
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
        let result = run_lease_rpc("renew", volume_id, async {
            let mut client = self.connected_client().await?;
            client.renew_volume_lease(request).await
        })
        .await;
        match result {
            Ok(response) => response.lease.ok_or_else(|| ChvError::Internal {
                reason: format!(
                    "control plane returned no lease for volume {volume_id} after a successful renew"
                ),
            }),
            Err(error) => {
                self.drop_transport(&error).await;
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
        let result = run_lease_rpc("release", volume_id, async {
            let mut client = self.connected_client().await?;
            client.release_volume_lease(request).await
        })
        .await;
        match result {
            Ok(_) => Ok(()),
            Err(error) => {
                self.drop_transport(&error).await;
                Err(error)
            }
        }
    }

    async fn get(&self, volume_id: &str) -> Result<Option<proto::VolumeLease>, ChvError> {
        let request = proto::GetVolumeLeaseRequest {
            meta: request_meta(""),
            volume_id: volume_id.to_string(),
        };
        let result = run_lease_rpc("get", volume_id, async {
            let mut client = self.connected_client().await?;
            client.get_volume_lease(request).await
        })
        .await;
        match result {
            Ok(response) => Ok(response.lease),
            Err(error) => {
                self.drop_transport(&error).await;
                Err(error)
            }
        }
    }

    async fn report_volume_lease_violation(
        &self,
        node_id: &str,
        volume_id: &str,
        epoch: u64,
        kind: &str,
        reason: &str,
    ) -> Result<bool, ChvError> {
        // Defensive boundary: never send a reason the control plane will refuse
        // (D-CL1 rule 3 must stay fail-closed). The enforcement ladder already
        // bounds each stage, so this only guards a future caller.
        let reason = bound_violation_reason(reason, VIOLATION_REASON_MAX_BYTES);
        let request = proto::ReportVolumeLeaseViolationRequest {
            meta: request_meta(""),
            node_id: node_id.to_string(),
            volume_id: volume_id.to_string(),
            epoch,
            kind: kind.to_string(),
            reason,
        };
        let result = run_lease_rpc("report_violation", volume_id, async {
            let mut client = self.connected_client().await?;
            client.report_volume_lease_violation(request).await
        })
        .await;
        match result {
            Ok(response) => Ok(response.recorded),
            Err(error) => {
                self.drop_transport(&error).await;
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
        options: &HashMap<String, String>,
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
                options.clone(),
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
    /// Per-volume open/release accounting, keyed by the committed epoch.
    /// Re-entry at the same epoch increments `live_opens` without creating
    /// authority; a different epoch while an open is active is refused
    /// `NFS_LEASE_CONCURRENT_OPEN`. Only the last confirmed close (or the
    /// renewal supervisor for an orphaned pending release) may release the CP
    /// row and witness.
    open_epochs: Arc<std::sync::Mutex<HashMap<String, OpenGrant>>>,
    /// E09: number of local standby opens performed under a destination's
    /// prepared handoff ticket, per volume. A prepared hint grants no write
    /// authority, so it has no [`OpenGrant`]; this count is what becomes
    /// `live_opens` when the ticket is promoted to a write grant after the
    /// control plane activates the destination. Incremented by the open site
    /// after stord returns a handle, decremented (and dropped to zero) by the
    /// prepared release.
    prepared_opens: Arc<std::sync::Mutex<HashMap<String, usize>>>,
}

/// The outcome of one `AcquireVolumeLease(purpose=write)` promotion attempt
/// for a prepared handoff ticket (E09, live-migration spec §5.6 item 3).
///
/// `StillPrepared` is not an error: before the control plane activates the
/// destination the source still owns `E`, so the ticket is expected to stay
/// prepared and the hint must be left exactly as it is. Nothing here ever
/// reports a violation or fences a VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Promotion {
    /// The row is now a write grant owned by this node at the prepared
    /// epoch; the cached hint is an ordinary write hint and an `OpenGrant`
    /// tracks the local standby opens.
    Promoted,
    /// Activation has not happened yet (the source still owns the row), or
    /// the ticket has become unusable and was dropped. The caller must not
    /// enforce anything over the hint.
    StillPrepared,
}

/// Local accounting for one committed epoch.
///
/// `live_opens` and `release_pending` are deliberately separate. A failed
/// release is not a live open: keeping it in the live count would let a
/// same-epoch re-open add a reference and then have its confirmed close only
/// decrement the phantom reference, never contacting the CP. Instead the last
/// live close drops `live_opens` to zero immediately and records the
/// unresolved authority in `release_pending`; a re-entry raises `live_opens`
/// again but leaves `release_pending` set, so the next last close retries the
/// release.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OpenGrant {
    epoch: u64,
    /// Confirmed, still-open local opens that rely on this authority.
    live_opens: usize,
    /// A confirmed last close attempted the CP release and it failed. The
    /// cached hint is retained so the next close, re-open or the renewal
    /// worker can retry instead of silently forgetting authority.
    release_pending: bool,
    /// Last release failure, kept only so retry logs carry the reason.
    last_release_error: Option<String>,
    /// VMs this process confirmed `attach_volume_to_vm` for on this epoch
    /// (E07 reconcile repair). A live open proves the stord session exists;
    /// it does not prove the session is attached to a VM. Kept separate so a
    /// failed attach whose unwind could not close the session is repaired
    /// in place instead of being skipped forever.
    attached_vms: HashSet<String>,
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
            prepared_opens: Arc::new(std::sync::Mutex::new(HashMap::new())),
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
        self.grant_for_open_with_options(
            volume_id,
            backend_class,
            locator,
            &HashMap::new(),
            operation_id,
            read_only,
        )
        .await
    }

    /// [`Self::grant_for_open`] for paths that hold the backend locator
    /// options. The options are persisted on the lease hint so the later
    /// witness release can present the export identity the stord witness
    /// location is derived from (E07 review D1). A production open must use
    /// this form whenever it has the options map.
    pub async fn grant_for_open_with_options(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: &HashMap<String, String>,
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
        // per-volume and held only for this transition. Reclaim the map entry
        // on every exit: a refused/failed grant must not leak it.
        let transition_lock = self.volume_lock(volume_id);
        let outcome = {
            let _transition = transition_lock.clone().lock_owned().await;
            self.grant_for_open_under_lock(volume_id, backend_class, locator, options, operation_id)
                .await
        };
        drop(transition_lock);
        self.reclaim_volume_lock(volume_id).await;
        outcome
    }

    async fn grant_for_open_under_lock(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: &HashMap<String, String>,
        operation_id: &str,
    ) -> Result<Option<stord_proto::VolumeLeaseGrant>, ChvError> {
        // Acquire first: only the CP can distinguish an idempotent
        // same-epoch re-entry from a strictly newer grant. When the local
        // accounting says the last live close could not release (live_opens
        // == 0, release_pending == true), a same-epoch answer is a re-entry
        // into the still-live row and must *not* release that row first.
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
            options: options.clone(),
            purpose: String::new(),
            handed_off: false,
        };

        let previous_open = {
            let open_epochs = lock_unpoisoned(&self.open_epochs);
            open_epochs.get(volume_id).cloned()
        };
        if let Some(open) = previous_open {
            // Policy: a second open of a volume already open in this process
            // is only accepted at the same committed epoch — that is the
            // idempotent re-attach/recovery path onto stord's one session per
            // volume+path. A different epoch while an open is still active is
            // a second writer generation and is refused deterministically
            // instead of silently collapsing both opens onto one handle.
            if open.epoch == lease.epoch && (open.live_opens > 0 || open.release_pending) {
                // Same-epoch re-entry: the previous open owns the authority
                // and its persisted hint is authoritative. Keep the CP row and
                // the existing hint; only refresh the hint when it actually
                // changed (typically the CP renewed `expires_unix_ms`). A
                // failed save restores the previous in-memory hint, does not
                // increment `live_opens`, and fails only this re-open.
                // `release_pending` is deliberately left untouched: a re-open
                // never proves the unresolved release succeeded.
                let previous_hint = {
                    let cache = self.cache.lock().await;
                    cache.volume_leases.get(volume_id).cloned()
                };
                let persist_error = if previous_hint.as_ref() == Some(&hint) {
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
                    self.restore_hint(volume_id, previous_hint).await;
                    tracing::warn!(
                        volume_id,
                        epoch = lease.epoch,
                        error = %error,
                        release_pending = open.release_pending,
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
                            current.live_opens += 1;
                        }
                    }
                }
                tracing::info!(
                    volume_id,
                    epoch = lease.epoch,
                    node = %self.node_id,
                    operation_id = %grant_operation_id,
                    active_opens = open.live_opens + 1,
                    release_pending = open.release_pending,
                    "class nfs volume lease re-entered at the same epoch"
                );
                return Ok(Some(stord_proto::VolumeLeaseGrant {
                    lease_epoch: lease.epoch,
                    lease_holder_node_id: self.node_id.clone(),
                    lease_operation_id: grant_operation_id,
                    lease_expires_unix_ms: lease.expires_unix_ms,
                }));
            }
            if open.live_opens > 0 {
                // A different epoch while a confirmed open is still live is a
                // second writer generation. Never hand it out: roll the new
                // CP grant back and refuse deterministically.
                self.rollback_grant(volume_id, lease.epoch, "concurrent_open_refused")
                    .await;
                return Err(ChvError::LeaseRefused {
                    code: "NFS_LEASE_CONCURRENT_OPEN".to_string(),
                    volume_id: volume_id.to_string(),
                    message: format!(
                        "volume is already open at epoch {}; refusing a concurrent open at epoch {}",
                        open.epoch, lease.epoch
                    ),
                });
            }
            if open.release_pending {
                // No live open, but the old epoch's release is unresolved and
                // the CP still allocated a strictly newer epoch. Retry the
                // release best-effort; a failure must not block the new grant
                // (the CP has already superseded the old row), but it must be
                // logged and the old witness cleaned up.
                tracing::warn!(
                    volume_id,
                    old_epoch = open.epoch,
                    new_epoch = lease.epoch,
                    last_error = open.last_release_error.as_deref().unwrap_or(""),
                    "a newer volume lease grant superseded an unresolved pending release"
                );
                if let Err(error) = self
                    .release_under_lock(volume_id, REASON_PENDING_RELEASE_SUPERSEDED)
                    .await
                {
                    tracing::warn!(
                        volume_id,
                        old_epoch = open.epoch,
                        new_epoch = lease.epoch,
                        error = %error,
                        "pending volume lease release was superseded by a newer grant; continuing with the new epoch"
                    );
                    self.release_superseded_witness(volume_id, open.epoch).await;
                }
            }
        }

        // New grant (first open, or a strictly newer epoch). Insert before
        // saving so a failed save still leaves the committed epoch in memory:
        // that in-memory hint is the retry record a later release uses.
        let previous_hint = {
            let cache = self.cache.lock().await;
            cache.volume_leases.get(volume_id).cloned()
        };
        let previous_state = {
            let open_epochs = lock_unpoisoned(&self.open_epochs);
            open_epochs.get(volume_id).cloned()
        };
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
                    self.restore_hint(volume_id, previous_hint).await;
                    let mut open_epochs = lock_unpoisoned(&self.open_epochs);
                    match previous_state {
                        Some(open) => {
                            open_epochs.insert(volume_id.to_string(), open);
                        }
                        None => {
                            open_epochs.remove(volume_id);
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
                    // The new grant is unreleased authority with no live open.
                    // Record it as pending so the renewal worker retries the
                    // release instead of renewing it forever.
                    lock_unpoisoned(&self.open_epochs).insert(
                        volume_id.to_string(),
                        OpenGrant {
                            epoch: lease.epoch,
                            live_opens: 0,
                            release_pending: true,
                            last_release_error: Some(rollback_error.to_string()),
                            attached_vms: HashSet::new(),
                        },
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
                live_opens: 1,
                release_pending: false,
                last_release_error: None,
                attached_vms: HashSet::new(),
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

    /// E09: acquire a migration destination's non-writable `handoff_prepare`
    /// ticket (contract §4 rule 3, live-migration spec §5.6 item 1).
    ///
    /// Unlike [`Self::grant_for_open`] this returns no `VolumeLeaseGrant` and
    /// records no [`OpenGrant`]: a standby create presents **no epoch** to
    /// stord, so there is no write authority to fence with (presenting
    /// `E+1` here would fence the still-live source). The returned hint
    /// records the ticket epoch (`handoff_epoch`) and is persisted so a
    /// restart can release it. [`Self::note_prepared_open`] records a standby
    /// open once stord returns a handle.
    ///
    /// This convenience form carries no export identity; production open
    /// sites use [`Self::acquire_handoff_prepare_with_options`] so the hint
    /// has the class/locator/options a later (post-promotion) witness release
    /// needs.
    pub async fn acquire_handoff_prepare(
        &self,
        volume_id: &str,
        operation_id: &str,
    ) -> Result<LeaseRecordHint, ChvError> {
        self.acquire_handoff_prepare_with_options(
            volume_id,
            "nfs",
            "",
            &HashMap::new(),
            operation_id,
        )
        .await
    }

    /// [`Self::acquire_handoff_prepare`] for open sites that hold the backend
    /// class and locator options. The options are persisted on the hint so a
    /// promotion can later release the export witness with the real identity.
    pub async fn acquire_handoff_prepare_with_options(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: &HashMap<String, String>,
        operation_id: &str,
    ) -> Result<LeaseRecordHint, ChvError> {
        if backend_class != "nfs" {
            return Err(ChvError::InvalidArgument {
                field: "lease_purpose".to_string(),
                reason: format!(
                    "NFS_LEASE_INVALID: lease_purpose handoff_prepare requires backend class nfs, \
                     got {backend_class:?} for volume {volume_id}"
                ),
            });
        }
        if self.node_id.trim().is_empty() {
            return Err(ChvError::ControlPlaneUnavailable {
                reason: "class nfs standby open requires this node's id before a handoff ticket \
                         can be acquired"
                    .to_string(),
            });
        }
        let transition_lock = self.volume_lock(volume_id);
        let outcome = {
            let _transition = transition_lock.clone().lock_owned().await;
            self.acquire_handoff_prepare_under_lock(
                volume_id,
                backend_class,
                locator,
                options,
                operation_id,
            )
            .await
        };
        drop(transition_lock);
        self.reclaim_volume_lock(volume_id).await;
        outcome
    }

    async fn acquire_handoff_prepare_under_lock(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: &HashMap<String, String>,
        operation_id: &str,
    ) -> Result<LeaseRecordHint, ChvError> {
        let lease = self
            .authority
            .acquire(
                &self.node_id,
                volume_id,
                operation_id,
                proto::VolumeLeasePurpose::HandoffPrepare,
            )
            .await?;
        let handoff_epoch = self.validate_prepared_lease(&lease, volume_id)?;
        let hint = LeaseRecordHint {
            node_id: self.node_id.clone(),
            // The ticket epoch (E+1), not the source's E: this is what the
            // destination releases and later promotes.
            epoch: handoff_epoch,
            operation_id: if lease.operation_id.trim().is_empty() {
                operation_id.to_string()
            } else {
                lease.operation_id.clone()
            },
            expires_unix_ms: lease.expires_unix_ms,
            backend_class: backend_class.to_string(),
            locator: locator.to_string(),
            options: options.clone(),
            purpose: LEASE_HINT_PURPOSE_HANDOFF_PREPARE.to_string(),
            handed_off: false,
        };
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
            // A ticket that cannot be recovered after a restart would stay
            // prepared in the CP forever. Release only the ticket and fail
            // the standby open.
            if let Err(release_error) = self
                .authority
                .release(
                    &self.node_id,
                    volume_id,
                    handoff_epoch,
                    "lease_hint_persist_failed",
                )
                .await
            {
                tracing::warn!(
                    volume_id,
                    epoch = handoff_epoch,
                    error = %release_error,
                    "failed to roll back a prepared handoff ticket after a hint persist failure"
                );
            }
            return Err(ChvError::InvalidArgument {
                field: "node_cache_lease_hint".to_string(),
                reason: format!(
                    "NFS_LEASE_HINT_UNPERSISTED: volume {volume_id} refused its standby open \
                     because the prepared handoff hint could not be persisted: {error}"
                ),
            });
        }
        tracing::info!(
            volume_id,
            epoch = handoff_epoch,
            node = %self.node_id,
            operation_id = %hint.operation_id,
            "prepared handoff ticket acquired (no write authority)"
        );
        Ok(hint)
    }

    /// Validate the row an `AcquireVolumeLease(handoff_prepare)` returned and
    /// return the ticket epoch it names.
    ///
    /// A standby open is only legal for the destination named by the ticket;
    /// anything else is refused rather than guessed at, because an open under
    /// the wrong row is exactly the accident that fences a live source.
    fn validate_prepared_lease(
        &self,
        lease: &proto::VolumeLease,
        volume_id: &str,
    ) -> Result<u64, ChvError> {
        let invalid = |reason: String| ChvError::LeaseRefused {
            code: "NFS_LEASE_INVALID".to_string(),
            volume_id: volume_id.to_string(),
            message: reason,
        };
        if lease.state != proto::VolumeLeaseState::HandoffPrepared as i32 {
            let state = proto::VolumeLeaseState::try_from(lease.state)
                .map(|state| state.as_str_name().to_string())
                .unwrap_or_else(|_| format!("UNKNOWN({})", lease.state));
            return Err(ChvError::LeaseRefused {
                code: "NFS_LEASE_NOT_PREPARED".to_string(),
                volume_id: volume_id.to_string(),
                message: format!(
                    "volume {volume_id} is not handoff_prepared (state {state}); a standby open \
                     requires a prepared ticket"
                ),
            });
        }
        if lease.handoff_destination_node_id.as_deref() != Some(self.node_id.as_str()) {
            return Err(invalid(format!(
                "the prepared ticket names destination {:?}, not this node {:?}",
                lease.handoff_destination_node_id, self.node_id
            )));
        }
        let handoff_epoch = lease.handoff_epoch.unwrap_or(0);
        if handoff_epoch == 0 {
            return Err(invalid(format!(
                "the prepared ticket for volume {volume_id} carries no handoff epoch"
            )));
        }
        if lease.owner_node_id == self.node_id {
            return Err(invalid(format!(
                "the prepared ticket for volume {volume_id} names this node as the write owner; \
                 a standby open must not present write authority"
            )));
        }
        Ok(handoff_epoch)
    }

    /// Record one local standby open performed under a prepared ticket.
    ///
    /// Called by the open site after stord returns a handle. The count is the
    /// `live_opens` a later [`Self::promote_prepared`] installs; a prepared
    /// hint itself never gets an [`OpenGrant`].
    pub fn note_prepared_open(&self, volume_id: &str) {
        let mut opens = lock_unpoisoned(&self.prepared_opens);
        *opens.entry(volume_id.to_string()).or_insert(0) += 1;
    }

    /// Local standby opens currently recorded for `volume_id` (E09).
    pub fn prepared_open_count(&self, volume_id: &str) -> usize {
        lock_unpoisoned(&self.prepared_opens)
            .get(volume_id)
            .copied()
            .unwrap_or(0)
    }

    /// Whether this process has a local standby open for `volume_id`.
    pub fn has_prepared_open(&self, volume_id: &str) -> bool {
        self.prepared_open_count(volume_id) > 0
    }

    /// E09 (live-migration spec §5.6 item 3): discover control-plane
    /// activation by retrying `AcquireVolumeLease(purpose=write)`, then turn
    /// the prepared hint into an ordinary write hint.
    ///
    /// Before activation the source still owns `E`, so the CP refuses with
    /// `NFS_LEASE_HELD` and this returns [`Promotion::StillPrepared`] without
    /// touching the hint. After the CP's internal `activate(destination,
    /// E+1)` the same owner sees an idempotent grant at `E+1`; the hint is
    /// rewritten (`purpose = ""`, `handed_off = false`), persisted, and the
    /// local standby opens become the [`OpenGrant::live_opens`] of a normal
    /// write grant. This path never reports a violation and never fences a
    /// VM: a prepared hint is inert until the CP says otherwise.
    pub async fn promote_prepared(&self, volume_id: &str) -> Result<Promotion, ChvError> {
        let transition_lock = self.volume_lock(volume_id);
        let outcome = {
            let _transition = transition_lock.clone().lock_owned().await;
            self.promote_prepared_under_lock(volume_id).await
        };
        drop(transition_lock);
        self.reclaim_volume_lock(volume_id).await;
        outcome
    }

    async fn promote_prepared_under_lock(&self, volume_id: &str) -> Result<Promotion, ChvError> {
        let hint = {
            let cache = self.cache.lock().await;
            cache.volume_leases.get(volume_id).cloned()
        };
        let Some(hint) = hint else {
            return Ok(Promotion::StillPrepared);
        };
        if !hint.is_prepared() || hint.node_id != self.node_id {
            return Ok(Promotion::StillPrepared);
        }
        let promotion = self
            .authority
            .acquire(
                &self.node_id,
                volume_id,
                "migration-promote",
                proto::VolumeLeasePurpose::Write,
            )
            .await;
        match promotion {
            Ok(lease) => {
                if lease.owner_node_id != self.node_id || lease.epoch != hint.epoch {
                    tracing::warn!(
                        volume_id,
                        prepared_epoch = hint.epoch,
                        returned_owner = %lease.owner_node_id,
                        returned_epoch = lease.epoch,
                        node = %self.node_id,
                        "promotion returned an unexpected grant; keeping the prepared ticket untouched"
                    );
                    return Ok(Promotion::StillPrepared);
                }
                self.finish_promotion(volume_id, &hint, &lease).await;
                Ok(Promotion::Promoted)
            }
            Err(error) if is_lease_held(&error) => {
                // Expected before the CP activates the destination: the
                // source still owns E. Not a failure, not an enforcement
                // episode.
                tracing::debug!(
                    volume_id,
                    epoch = hint.epoch,
                    "prepared handoff ticket not yet activated (source still holds the write lease)"
                );
                Ok(Promotion::StillPrepared)
            }
            Err(error) if is_definitive_lease_loss(&error) => {
                // The CP refused the ticket definitively. Keep it only while
                // the row still shows this node as the prepared destination
                // and someone else as the write owner; otherwise the ticket
                // is gone/fenced/suspect/ours and the hint is dropped with a
                // warning (spec §5.6 item 4). Never report or fence.
                match self.authority.get(volume_id).await {
                    Ok(Some(row))
                        if row.owner_node_id != self.node_id
                            && row.state == proto::VolumeLeaseState::HandoffPrepared as i32 =>
                    {
                        tracing::debug!(
                            volume_id,
                            epoch = hint.epoch,
                            error = %error,
                            owner = %row.owner_node_id,
                            "prepared handoff ticket still owned by the source; deferring promotion"
                        );
                        Ok(Promotion::StillPrepared)
                    }
                    Ok(row) => {
                        tracing::warn!(
                            volume_id,
                            epoch = hint.epoch,
                            error = %error,
                            row_state = ?row.as_ref().map(|row| row.state),
                            "dropping a prepared handoff hint whose ticket is no longer usable"
                        );
                        self.drop_prepared_hint(volume_id, &hint).await;
                        Ok(Promotion::StillPrepared)
                    }
                    Err(get_error) => {
                        tracing::warn!(
                            volume_id,
                            epoch = hint.epoch,
                            error = %error,
                            get_error = %get_error,
                            "could not determine whether the prepared handoff ticket is still valid; retrying next tick"
                        );
                        Err(get_error)
                    }
                }
            }
            Err(error) => Err(error),
        }
    }

    async fn finish_promotion(
        &self,
        volume_id: &str,
        hint: &LeaseRecordHint,
        lease: &proto::VolumeLease,
    ) {
        let mut promoted = hint.clone();
        promoted.epoch = hint.epoch;
        promoted.purpose = String::new();
        promoted.handed_off = false;
        promoted.expires_unix_ms = lease.expires_unix_ms;
        if !lease.operation_id.trim().is_empty() {
            promoted.operation_id = lease.operation_id.clone();
        }
        let attached_vms: HashSet<String> = {
            let mut cache = self.cache.lock().await;
            cache.volume_leases.insert(volume_id.to_string(), promoted);
            if let Some(path) = &self.cache_path {
                if let Err(error) = cache.save(path).await {
                    // The authority is real and the in-memory hint is already
                    // a write hint; the next successful renewal persists it.
                    tracing::warn!(
                        volume_id,
                        epoch = hint.epoch,
                        error = %error,
                        "failed to persist the promoted handoff hint; keeping the in-memory write hint"
                    );
                }
            }
            cache
                .vms_attached_to_volume(volume_id)
                .into_iter()
                .collect()
        };
        let live_opens = lock_unpoisoned(&self.prepared_opens)
            .remove(volume_id)
            .unwrap_or(0);
        lock_unpoisoned(&self.open_epochs).insert(
            volume_id.to_string(),
            OpenGrant {
                epoch: hint.epoch,
                live_opens,
                release_pending: false,
                last_release_error: None,
                attached_vms,
            },
        );
        tracing::info!(
            volume_id,
            epoch = hint.epoch,
            node = %self.node_id,
            live_opens,
            "prepared handoff ticket promoted to a write grant after activation"
        );
    }

    /// Drop a prepared hint whose ticket is no longer usable. It grants
    /// nothing, so this touches neither the CP row (already refused) nor the
    /// export witness (the destination never wrote one).
    async fn drop_prepared_hint(&self, volume_id: &str, hint: &LeaseRecordHint) {
        {
            let mut cache = self.cache.lock().await;
            let still_prepared = cache
                .volume_leases
                .get(volume_id)
                .is_some_and(|current| current.epoch == hint.epoch && current.is_prepared());
            if still_prepared {
                cache.volume_leases.remove(volume_id);
                if let Some(path) = &self.cache_path {
                    if let Err(error) = cache.save(path).await {
                        tracing::warn!(
                            volume_id,
                            epoch = hint.epoch,
                            error = %error,
                            "failed to persist removal of an unusable prepared handoff hint"
                        );
                    }
                }
            }
        }
        lock_unpoisoned(&self.prepared_opens).remove(volume_id);
        lock_unpoisoned(&self.open_epochs).remove(volume_id);
    }

    /// Best-effort rollback of a CP grant this node will not hand out.
    async fn rollback_grant(&self, volume_id: &str, epoch: u64, reason: &str) {
        if let Err(error) = self
            .authority
            .release(&self.node_id, volume_id, epoch, reason)
            .await
        {
            tracing::warn!(
                volume_id,
                epoch,
                error = %error,
                "failed to roll back a CP volume lease grant"
            );
        }
    }

    /// Restore exactly the previous cached hint after a failed persist, or
    /// remove the entry when there was none. Keeps a pending release's cleanup
    /// record intact instead of dropping it on an unrelated re-open failure.
    async fn restore_hint(&self, volume_id: &str, previous: Option<LeaseRecordHint>) {
        let mut cache = self.cache.lock().await;
        match previous {
            Some(hint) => {
                cache.volume_leases.insert(volume_id.to_string(), hint);
            }
            None => {
                cache.volume_leases.remove(volume_id);
            }
        }
        if let Some(path) = &self.cache_path {
            if let Err(error) = cache.save(path).await {
                tracing::warn!(
                    volume_id,
                    error = %error,
                    "failed to persist the restored volume lease hint"
                );
            }
        }
    }

    /// Release the old epoch's forensic witness after a strictly newer grant
    /// superseded an unresolved pending release. The CP row is already past
    /// this epoch, so a failure is logged and never resurrects authority.
    async fn release_superseded_witness(&self, volume_id: &str, epoch: u64) {
        let old_hint = {
            let cache = self.cache.lock().await;
            cache.volume_leases.get(volume_id).cloned()
        };
        let Some(hint) = old_hint else {
            return;
        };
        if hint.epoch != epoch || hint.backend_class != "nfs" || hint.locator.is_empty() {
            return;
        }
        if let Err(error) = self
            .witness
            .release(
                volume_id,
                &hint.backend_class,
                &hint.locator,
                &hint.options,
                &self.node_id,
                hint.epoch,
                REASON_PENDING_RELEASE_SUPERSEDED,
            )
            .await
        {
            tracing::warn!(
                volume_id,
                epoch,
                error = %error,
                "witness release for a superseded epoch failed; a newer grant already owns authority"
            );
        }
    }

    /// Release authority for `volume_id` after the VMM/stord handle has closed.
    ///
    /// Only a lease this node acquired (the cached hint) is released. That is
    /// deliberate: a local/non-`nfs` cleanup must never query — much less
    /// release — a CP claim it does not own, and a missing hint simply means
    /// there is nothing of ours to release (success).
    ///
    /// Live opens and unresolved release authority are separate. A confirmed
    /// close decrements `live_opens`; while any live open remains, nothing is
    /// released. When the count reaches zero the CP release is attempted, then
    /// the witness, then epoch-conditional hint removal. If the CP refuses,
    /// `live_opens` stays zero and `release_pending` is set with the hint
    /// retained, so a later close, a re-open, or the renewal worker retries
    /// instead of silently forgetting authority. A same-epoch re-open raises
    /// `live_opens` again but never clears `release_pending`.
    ///
    /// On `NFS_LEASE_STALE`/`FENCED`/`SUSPECT` or an unreachable CP the cached
    /// hint is kept and the error returned (callers log it and continue — a
    /// stop/delete must not be blocked by authority loss).
    pub async fn release(&self, volume_id: &str, reason: &str) -> Result<(), ChvError> {
        // Serialize against a concurrent grant/acquire of the same volume:
        // the cached epoch read, the live-open decision, the CP release and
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

        // E09: the source sent the memory stream and the CP is about to
        // activate the destination at E+1. The cached row is now the
        // destination's; releasing E is stale and the witness belongs to the
        // destination. Remove only the local hint (no CP call, no witness
        // release) so the source cleanup cannot rewrite either.
        if hint.handed_off {
            return self.forget_handed_off_hint(volume_id, &hint, reason).await;
        }
        // E09: a prepared handoff ticket is not write authority. Release only
        // the ticket, and only once no local standby open still uses it. The
        // destination never wrote the witness: releasing E+1 over a
        // `held@E` witness is refused as stale, so the witness releaser is
        // deliberately not called.
        if hint.is_prepared() {
            return self
                .release_prepared_under_lock(volume_id, &hint, reason)
                .await;
        }

        // Decrement only accounting for this exact epoch. A re-entry that
        // arrived before this release raised `live_opens`, so an older close
        // can no longer tear down the newer open's authority. When the last
        // live open closes we immediately drop `live_opens` to zero and then
        // attempt the release; a failure records `release_pending` rather than
        // leaving a phantom live reference behind.
        {
            let mut open_epochs = lock_unpoisoned(&self.open_epochs);
            match open_epochs.get_mut(volume_id) {
                Some(open) if open.epoch == hint.epoch => {
                    if open.live_opens > 0 {
                        open.live_opens -= 1;
                    }
                    if open.live_opens > 0 {
                        let remaining = open.live_opens;
                        tracing::debug!(
                            volume_id,
                            epoch = hint.epoch,
                            remaining,
                            reason,
                            "closed one of several same-epoch opens; keeping the CP grant and witness"
                        );
                        return Ok(());
                    }
                    // Last live close (or a retry of a pending release):
                    // attempt the release below. No live session remains at
                    // this epoch, so no attachment proof survives it.
                    open.attached_vms.clear();
                }
                Some(open) => {
                    if open.live_opens > 0 {
                        // The cached hint is not the epoch a live open relies
                        // on. Never release authority a live open may still
                        // use; the per-volume lock makes this unreachable in
                        // normal flows, so log loudly and leave both intact.
                        tracing::warn!(
                            volume_id,
                            released_epoch = hint.epoch,
                            open_epoch = open.epoch,
                            live_opens = open.live_opens,
                            "cached hint epoch differs from an active open; refusing to release it"
                        );
                        return Ok(());
                    }
                    tracing::warn!(
                        volume_id,
                        released_epoch = hint.epoch,
                        pending_epoch = open.epoch,
                        "cached hint epoch differs from the pending release state; attempting the hint epoch"
                    );
                }
                None => {
                    // A hint restored from disk has no in-process accounting.
                    // Only a caller that confirmed a close invokes release, so
                    // this is still allowed; the hint is the durable record.
                }
            }
        }

        let release = self
            .authority
            .release(&self.node_id, volume_id, hint.epoch, reason)
            .await;
        match release {
            Ok(()) => {
                self.finish_release_under_lock(volume_id, &hint, reason)
                    .await;
                Ok(())
            }
            Err(error) if is_missing_lease(&error) => {
                tracing::info!(
                    volume_id,
                    epoch = hint.epoch,
                    reason,
                    "control-plane volume lease already absent"
                );
                self.finish_release_under_lock(volume_id, &hint, reason)
                    .await;
                Ok(())
            }
            Err(error) => {
                // Keep the hint and record the unresolved authority as
                // *pending*, not as a live open: a same-epoch re-entry must
                // add a real live open, and the next last close must retry the
                // CP release with this same epoch.
                {
                    let mut open_epochs = lock_unpoisoned(&self.open_epochs);
                    match open_epochs.get_mut(volume_id) {
                        Some(open) if open.epoch == hint.epoch => {
                            open.live_opens = 0;
                            open.release_pending = true;
                            open.last_release_error = Some(error.to_string());
                            // No live session remains, so nothing is attached
                            // to a VM under this epoch: a later reconcile
                            // repair must not treat this accounting as a
                            // confirmed attachment.
                            open.attached_vms.clear();
                        }
                        Some(open) if open.live_opens > 0 => {
                            // Defensive: never overwrite a different epoch's
                            // live accounting with this hint's pending state.
                            tracing::warn!(
                                volume_id,
                                released_epoch = hint.epoch,
                                open_epoch = open.epoch,
                                live_opens = open.live_opens,
                                "release failed for a non-active epoch; not overwriting the live open accounting"
                            );
                        }
                        _ => {
                            open_epochs.insert(
                                volume_id.to_string(),
                                OpenGrant {
                                    epoch: hint.epoch,
                                    live_opens: 0,
                                    release_pending: true,
                                    last_release_error: Some(error.to_string()),
                                    attached_vms: HashSet::new(),
                                },
                            );
                        }
                    }
                }
                // Never blocks a stop or a VM delete (their callers treat a
                // failed release as best-effort). The volume-destroy caller
                // does treat this error as fatal: contract §4 rule 10 forbids
                // unlinking the backing store until authority is released.
                tracing::warn!(
                    volume_id,
                    epoch = hint.epoch,
                    node = %self.node_id,
                    release_pending = true,
                    error = %error,
                    "volume lease release failed; keeping the cached epoch for a later retry"
                );
                Err(error)
            }
        }
    }

    /// Release a destination's prepared handoff ticket (E09).
    ///
    /// The CP row is the ticket (`handoff_prepared`, epoch E+1); releasing it
    /// ends only the standby claim. The source's `held@E` row and export
    /// witness are untouched, and this never calls the witness releaser: the
    /// destination never wrote a witness, and a release attempt against the
    /// source's `held@E` record would be refused as stale.
    ///
    /// One standby open may be closed while another remains; the ticket is
    /// released only when the last local standby open closes.
    async fn release_prepared_under_lock(
        &self,
        volume_id: &str,
        hint: &LeaseRecordHint,
        reason: &str,
    ) -> Result<(), ChvError> {
        let remaining = {
            let mut opens = lock_unpoisoned(&self.prepared_opens);
            let current = opens.get(volume_id).copied().unwrap_or(0);
            let remaining = current.saturating_sub(1);
            if remaining == 0 {
                opens.remove(volume_id);
            } else {
                opens.insert(volume_id.to_string(), remaining);
            }
            remaining
        };
        if remaining > 0 {
            tracing::debug!(
                volume_id,
                epoch = hint.epoch,
                remaining,
                reason,
                "closed one of several standby opens; keeping the prepared handoff ticket"
            );
            return Ok(());
        }
        match self
            .authority
            .release(&self.node_id, volume_id, hint.epoch, reason)
            .await
        {
            Ok(()) => {
                self.finish_prepared_release(volume_id, hint, reason).await;
                Ok(())
            }
            Err(error) if is_missing_lease(&error) => {
                tracing::info!(
                    volume_id,
                    epoch = hint.epoch,
                    reason,
                    "prepared handoff ticket already absent"
                );
                self.finish_prepared_release(volume_id, hint, reason).await;
                Ok(())
            }
            Err(error) => {
                // Keep the hint so a later close/retry presents the same
                // ticket epoch. No witness state was touched.
                tracing::warn!(
                    volume_id,
                    epoch = hint.epoch,
                    node = %self.node_id,
                    error = %error,
                    "prepared handoff ticket release failed; keeping the cached ticket for a later retry"
                );
                Err(error)
            }
        }
    }

    async fn finish_prepared_release(&self, volume_id: &str, hint: &LeaseRecordHint, reason: &str) {
        {
            let mut cache = self.cache.lock().await;
            let still_the_ticket = cache
                .volume_leases
                .get(volume_id)
                .is_some_and(|current| current.epoch == hint.epoch && current.is_prepared());
            if still_the_ticket {
                cache.volume_leases.remove(volume_id);
                if let Some(path) = &self.cache_path {
                    if let Err(error) = cache.save(path).await {
                        tracing::warn!(
                            volume_id,
                            epoch = hint.epoch,
                            error = %error,
                            "failed to persist removal of a released prepared handoff hint"
                        );
                    }
                }
            } else {
                tracing::warn!(
                    volume_id,
                    released_epoch = hint.epoch,
                    "a newer lease hint replaced the prepared ticket; keeping it"
                );
            }
        }
        lock_unpoisoned(&self.prepared_opens).remove(volume_id);
        lock_unpoisoned(&self.open_epochs).remove(volume_id);
        tracing::info!(
            volume_id,
            epoch = hint.epoch,
            node = %self.node_id,
            reason,
            "prepared handoff ticket released (ticket only; source row and witness untouched)"
        );
    }

    /// Remove a source's handed-off hint without contacting the CP or stord
    /// (E09).
    ///
    /// After a successful `send_migration` the CP activates the destination
    /// at `E+1`; the cached `E` row is now stale and the export witness
    /// belongs to the destination. Releasing either would be a stale write
    /// over the new holder, so cleanup only forgets the local hint.
    async fn forget_handed_off_hint(
        &self,
        volume_id: &str,
        hint: &LeaseRecordHint,
        reason: &str,
    ) -> Result<(), ChvError> {
        {
            let mut cache = self.cache.lock().await;
            let still_handed_off = cache
                .volume_leases
                .get(volume_id)
                .is_some_and(|current| current.epoch == hint.epoch && current.handed_off);
            if still_handed_off {
                cache.volume_leases.remove(volume_id);
                if let Some(path) = &self.cache_path {
                    if let Err(error) = cache.save(path).await {
                        tracing::warn!(
                            volume_id,
                            epoch = hint.epoch,
                            error = %error,
                            "failed to persist removal of a handed-off volume lease hint"
                        );
                    }
                }
            }
        }
        lock_unpoisoned(&self.open_epochs).remove(volume_id);
        lock_unpoisoned(&self.prepared_opens).remove(volume_id);
        tracing::info!(
            volume_id,
            epoch = hint.epoch,
            node = %self.node_id,
            reason,
            "removed a handed-off volume lease hint without a CP or witness release"
        );
        Ok(())
    }

    /// Finish a CP-accepted release: remove the hint epoch-conditionally, then
    /// drop matching zero-live-open accounting, then release the witness.
    async fn finish_release_under_lock(
        &self,
        volume_id: &str,
        hint: &LeaseRecordHint,
        reason: &str,
    ) {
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

        if !released_this_epoch {
            return;
        }
        {
            let mut open_epochs = lock_unpoisoned(&self.open_epochs);
            if open_epochs
                .get(volume_id)
                .is_some_and(|open| open.epoch == hint.epoch && open.live_opens == 0)
            {
                open_epochs.remove(volume_id);
            }
        }
        tracing::info!(
            volume_id,
            epoch = hint.epoch,
            node = %self.node_id,
            reason,
            "volume lease released"
        );

        if hint.backend_class == "nfs" && !hint.locator.is_empty() {
            if let Err(error) = self
                .witness
                .release(
                    volume_id,
                    &hint.backend_class,
                    &hint.locator,
                    &hint.options,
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
    }

    /// Release a cached grant whose last confirmed close left a pending
    /// release, or report that a live open still needs it.
    ///
    /// The renewal worker uses this instead of renewing an orphaned grant:
    /// renewing a `live_opens == 0` hint would keep a dead lease alive.
    /// Returns `Ok(true)` when the release was attempted (accepted or already
    /// absent), `Ok(false)` when a live open still references the grant, and
    /// `Err` when the release failed (retry next tick; do not renew). A hint
    /// with no local accounting at all is not treated as orphaned: no
    /// confirmed close exists in this process, so renewal remains the safe
    /// direction until reconcile re-attaches or releases it.
    pub async fn release_if_orphaned(
        &self,
        volume_id: &str,
        reason: &str,
    ) -> Result<bool, ChvError> {
        let transition_lock = self.volume_lock(volume_id);
        let outcome = {
            let _transition = transition_lock.clone().lock_owned().await;
            let orphaned = {
                let open_epochs = lock_unpoisoned(&self.open_epochs);
                open_epochs
                    .get(volume_id)
                    .is_some_and(|open| open.live_opens == 0)
            };
            if orphaned {
                self.release_under_lock(volume_id, reason)
                    .await
                    .map(|()| true)
            } else {
                Ok(false)
            }
        };
        drop(transition_lock);
        self.reclaim_volume_lock(volume_id).await;
        outcome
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

    /// D-CL1 rule 3: report that this node could neither pause nor stop the
    /// VMs writing `volume_id` at `epoch`.
    ///
    /// The control plane closes the volume as `suspect`, which refuses every
    /// new grant/renew/release until an operator reconciles it. This method
    /// deliberately swallows a delivery failure after logging at `warn`: the
    /// caller's local pause/stop path must never be blocked, retried, or
    /// panicked by an unreachable CP. It returns `true` only when the CP (or
    /// an idempotent replay) confirmed the report is durable.
    pub async fn report_write_unfenced(&self, volume_id: &str, epoch: u64, reason: &str) -> bool {
        if self.node_id.trim().is_empty() {
            tracing::warn!(
                marker = "NFS_WRITE_UNFENCED",
                volume_id,
                epoch,
                "cannot report write_unfenced: this node has no id"
            );
            return false;
        }
        // Fail-closed boundary: an over-limit reason is refused by the control
        // plane with `INVALID_ARGUMENT`, which would leave the volume's durable
        // `suspect` signal unrecorded. The enforcement ladder already bounds
        // each stage; this also guards any future caller.
        let bounded_reason = bound_violation_reason(reason, VIOLATION_REASON_MAX_BYTES);
        if bounded_reason.len() != reason.len() {
            tracing::error!(
                marker = "NFS_WRITE_UNFENCED",
                volume_id,
                epoch,
                node_id = %self.node_id,
                original_bytes = reason.len(),
                limit_bytes = VIOLATION_REASON_MAX_BYTES,
                "write_unfenced reason exceeded the control-plane bound; truncating it so the fail-closed report is still recorded"
            );
        }
        match self
            .authority
            .report_volume_lease_violation(
                &self.node_id,
                volume_id,
                epoch,
                VIOLATION_WRITE_UNFENCED,
                &bounded_reason,
            )
            .await
        {
            Ok(recorded) => {
                if recorded {
                    tracing::info!(
                        marker = "NFS_WRITE_UNFENCED",
                        volume_id,
                        epoch,
                        node_id = %self.node_id,
                        "reported write_unfenced; the control plane closed the volume as suspect"
                    );
                } else {
                    tracing::debug!(
                        volume_id,
                        epoch,
                        "write_unfenced replay: volume was already closed for this violation"
                    );
                }
                true
            }
            Err(error) => {
                tracing::warn!(
                    marker = "NFS_WRITE_UNFENCED",
                    volume_id,
                    epoch,
                    node_id = %self.node_id,
                    error = %error,
                    "failed to report write_unfenced; local pause/stop enforcement must continue"
                );
                false
            }
        }
    }

    /// Mark every write hint for the volumes attached to `vm_id` as handed
    /// off (E09).
    ///
    /// Called exactly once by the source after `send_migration` succeeds: the
    /// CP is now activating the destination at `E+1`, so this node's `E` row
    /// is about to become stale by design. The marker grants nothing; it only
    /// tells the renewal tick not to treat the expected `NFS_LEASE_STALE` as
    /// an authority loss and run the pause → stop → `write_unfenced` ladder.
    ///
    /// Returns the number of hints that were newly marked.
    pub async fn mark_handed_off(&self, vm_id: &str) -> usize {
        let volume_ids = {
            let cache = self.cache.lock().await;
            cache
                .vm_attachment_state(vm_id)
                .map(|state| state.volume_ids.clone())
                .unwrap_or_default()
        };
        if volume_ids.is_empty() {
            tracing::debug!(vm_id, "no attached volumes to mark handed off");
            return 0;
        }
        let mut marked = 0usize;
        let mut cache = self.cache.lock().await;
        for volume_id in &volume_ids {
            let Some(hint) = cache.volume_leases.get_mut(volume_id) else {
                continue;
            };
            // A prepared ticket is a destination concept; only a write hint
            // can be the source's authority at E.
            if hint.is_prepared() || hint.handed_off {
                continue;
            }
            hint.handed_off = true;
            marked += 1;
        }
        if marked > 0 {
            if let Some(path) = &self.cache_path {
                if let Err(error) = cache.save(path).await {
                    tracing::warn!(
                        vm_id,
                        error = %error,
                        "failed to persist the handed-off marker; renewal may still see a stale lease"
                    );
                }
            }
        }
        tracing::info!(
            vm_id,
            volumes = marked,
            attached = volume_ids.len(),
            "marked attached volume lease hints as handed off after a successful send"
        );
        marked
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

    /// Verify that an explicit `StartVm`/`RebootVm` for `vm_id` may boot its
    /// guest under the **current** epoch held by this node (D-CL1 rule 8).
    ///
    /// The CP `volume_lease` row is the sole arbiter. For every attached
    /// volume whose class is `nfs` — known from the cached hint, or from the
    /// VM fragment's disk spec when the hint is missing — and for the volume
    /// named by the VM's durable fence (which proves the volume was `nfs` even
    /// if the attachment projection was lost), this requires:
    ///
    /// * a local hint owned by this node (a missing hint is a refusal: the
    ///   epoch cannot be proven),
    /// * a live CP row owned by this node at exactly the hint's epoch,
    /// * state `Held`, and
    /// * an unexpired row.
    ///
    /// Any CP error propagates (fail closed). Non-`nfs` volumes are ignored,
    /// there is exactly one `get` per `nfs` volume, and this method never
    /// acquires, renews, or releases authority — it only reads.
    pub async fn verify_start_authority(&self, vm_id: &str) -> Result<(), ChvError> {
        let (mut volume_ids, hints, disk_specs, fenced_volume) = {
            let cache = self.cache.lock().await;
            let volume_ids = cache
                .vm_attachment_state(vm_id)
                .map(|state| state.volume_ids.clone())
                .unwrap_or_default();
            let hints = cache.volume_leases.clone();
            let disk_specs = cache.vm_volume_disk_specs();
            let fenced_volume = cache
                .lease_fence(vm_id)
                .map(|fence| fence.volume_id.clone());
            (volume_ids, hints, disk_specs, fenced_volume)
        };
        // Enforcement only fences `nfs` volumes, so the fenced volume must be
        // checked even when the attachment projection no longer names it.
        // Otherwise losing the projection would turn a fenced boot into an
        // unchecked one.
        if let Some(volume_id) = &fenced_volume {
            if !volume_ids.contains(volume_id) {
                volume_ids.push(volume_id.clone());
            }
        }
        let now_unix_ms = chv_common::now_unix_ms();
        for volume_id in volume_ids {
            let hint = hints.get(&volume_id);
            let fenced = fenced_volume.as_deref() == Some(volume_id.as_str());
            // A missing hint cannot say its class; the VM's disk spec can.
            // When neither exists the volume is not provably `nfs`, so it is
            // ignored (local/LVM/iSCSI have no epoch to verify) — unless the
            // fence itself names it.
            let backend_class = if fenced {
                "nfs"
            } else {
                hint.map(|hint| hint.backend_class.as_str())
                    .filter(|class| !class.is_empty())
                    .or_else(|| {
                        disk_specs
                            .get(&(vm_id.to_string(), volume_id.clone()))
                            .and_then(|disk| disk.backend_class.as_deref())
                    })
                    .unwrap_or("")
            };
            if backend_class != "nfs" {
                continue;
            }
            let refuse = |reason: String| {
                tracing::warn!(
                    marker = "NFS_LEASE_FENCED",
                    vm_id,
                    volume_id = %volume_id,
                    node_id = %self.node_id,
                    reason = %reason,
                    "refusing an explicit start/reboot: no current write authority"
                );
                ChvError::LeaseRefused {
                    code: "NFS_LEASE_FENCED".to_string(),
                    volume_id: volume_id.clone(),
                    message: format!(
                        "vm {vm_id} boot refused: {reason}; the current epoch is not held by this node"
                    ),
                }
            };
            let Some(hint) = hint else {
                return Err(refuse(
                    "no cached lease hint for an attached nfs volume, so the epoch cannot be proven"
                        .to_string(),
                ));
            };
            if hint.node_id != self.node_id {
                return Err(refuse(format!(
                    "cached lease hint is owned by another node ({})",
                    hint.node_id
                )));
            }
            let Some(row) = self.authority.get(&volume_id).await? else {
                return Err(refuse(
                    "the control plane has no live lease row".to_string(),
                ));
            };
            if row.owner_node_id != self.node_id {
                return Err(refuse(format!(
                    "the live lease is owned by another node ({})",
                    row.owner_node_id
                )));
            }
            if row.epoch != hint.epoch {
                return Err(refuse(format!(
                    "the epoch moved: the live lease is at {} but this node's hint is at {}",
                    row.epoch, hint.epoch
                )));
            }
            if row.state != proto::VolumeLeaseState::Held as i32 {
                let state = proto::VolumeLeaseState::try_from(row.state)
                    .map(|state| state.as_str_name().to_string())
                    .unwrap_or_else(|_| format!("UNKNOWN({})", row.state));
                return Err(refuse(format!("the live lease state is {state}")));
            }
            if row.expires_unix_ms <= now_unix_ms {
                return Err(refuse(format!(
                    "the live lease expired at {} (now {now_unix_ms})",
                    row.expires_unix_ms
                )));
            }
        }
        Ok(())
    }

    /// Reconstruct process-local live-open authority from the durable lease
    /// hints and the rebuilt VM/attachment projection after an agent restart.
    ///
    /// After a restart a still-running VM has no `grant_for_open` call in this
    /// process, so only the cached hint and the projection seeded from the
    /// authority remain. Without this reconstruction the renewal worker keeps
    /// renewing the hint while the enforcement ladder compares against a
    /// `current_open_epoch` that can never exist, silently discarding every
    /// pause/stop/report job (D-CL1 rule 3). Reconstructing the authority makes
    /// the surviving open enforceable again; it grants nothing and performs no
    /// I/O.
    ///
    /// Only class-`nfs` hints owned by this node with at least one attached VM
    /// are reconstructed. An existing `OpenGrant` is never replaced: the
    /// legacy reconcile re-attaches through `grant_for_open`, which owns its
    /// own accounting. Every composition calls this (or
    /// [`Self::restore_open_authority_for`]) before starting the renewal
    /// worker: without a reconstructed live open the enforcement ladder
    /// discards every job because `current_open_epoch` can never match.
    ///
    /// This no-filter variant delegates with every VM the projection records
    /// as attached, so its behavior for the core-managed and core-native
    /// compositions is unchanged.
    ///
    /// Returns the number of volumes whose authority was reconstructed.
    pub async fn restore_open_authority(&self) -> usize {
        let live_vm_ids: HashSet<String> = {
            let cache = self.cache.lock().await;
            cache.vm_attachments.keys().cloned().collect()
        };
        self.restore_open_authority_for(&live_vm_ids).await
    }

    /// Reconstruct live-open authority only for volumes whose every attached
    /// VM is in `live_vm_ids` (the VMs the runtime actually knows about).
    ///
    /// The legacy composition has no rebuilt Core projection: its cache can
    /// still name an attachment to a VM that no longer exists locally. Such a
    /// volume is deliberately left to reconcile's create/open path, which
    /// acquires authority through `grant_for_open` exactly once; restoring it
    /// here as well would double-count `live_opens` and could keep a stale
    /// lease alive. A volume with no attached VM is likewise not restored.
    ///
    /// An existing `OpenGrant` is never replaced.
    ///
    /// Returns the number of volumes whose authority was reconstructed.
    pub async fn restore_open_authority_for(&self, live_vm_ids: &HashSet<String>) -> usize {
        let hints = {
            let cache = self.cache.lock().await;
            cache.volume_leases.clone()
        };
        let mut restored = 0;
        for (volume_id, hint) in hints {
            if hint.node_id != self.node_id || hint.backend_class != "nfs" {
                continue;
            }
            // E09: a prepared handoff ticket and a handed-off source hint
            // grant no write authority; reconstructing a live open for either
            // would make the enforcement ladder act over a non-writable row.
            if hint.is_prepared() || hint.handed_off {
                continue;
            }
            if lock_unpoisoned(&self.open_epochs).contains_key(&volume_id) {
                continue;
            }
            let attached = self.attached_vms(&volume_id).await;
            if attached.is_empty() || !attached.iter().all(|vm_id| live_vm_ids.contains(vm_id)) {
                continue;
            }
            let mut open_epochs = lock_unpoisoned(&self.open_epochs);
            if open_epochs.contains_key(&volume_id) {
                continue;
            }
            open_epochs.insert(
                volume_id.clone(),
                OpenGrant {
                    epoch: hint.epoch,
                    // One reference per attached VM: each surviving guest can
                    // still write through this node's stord session. The exact
                    // count only matters for last-close accounting; the
                    // enforcement path only needs a non-zero live open.
                    live_opens: attached.len(),
                    release_pending: false,
                    last_release_error: None,
                    // Deliberately empty: `attached_vms` is a per-process
                    // proof that a real `attach_volume_to_vm` returned OK.
                    // After a restart no such proof exists, so legacy
                    // reconcile re-confirms the attachment (exactly once)
                    // instead of trusting a rebuilt projection for it.
                    attached_vms: HashSet::new(),
                },
            );
            restored += 1;
            tracing::info!(
                volume_id = %volume_id,
                epoch = hint.epoch,
                attached_vms = attached.len(),
                node = %self.node_id,
                "restored class nfs volume lease open authority after restart"
            );
        }
        restored
    }

    /// Whether this process currently holds a confirmed live open for
    /// `volume_id` at any epoch. Synchronous on purpose: reconcile uses it to
    /// avoid a duplicate same-epoch re-entry on every `TenantReady` pass.
    pub fn has_live_open(&self, volume_id: &str) -> bool {
        lock_unpoisoned(&self.open_epochs)
            .get(volume_id)
            .is_some_and(|open| open.live_opens > 0)
    }

    /// Record that `attach_volume_to_vm` confirmed `vm_id` is attached to
    /// `volume_id` in this process (E07 reconcile repair).
    ///
    /// A no-op when there is no in-process open accounting for the volume: a
    /// non-`nfs` class never has one, and a hint restored from disk has not
    /// been re-attached yet.
    pub fn mark_attached(&self, volume_id: &str, vm_id: &str) {
        let mut open_epochs = lock_unpoisoned(&self.open_epochs);
        if let Some(open) = open_epochs.get_mut(volume_id) {
            open.attached_vms.insert(vm_id.to_string());
        }
    }

    /// Whether this process confirmed `vm_id` is attached to `volume_id` at
    /// the current live epoch. Only `attach_volume_to_vm` success sets this;
    /// a confirmed detach or close clears it.
    pub fn is_attached(&self, volume_id: &str, vm_id: &str) -> bool {
        lock_unpoisoned(&self.open_epochs)
            .get(volume_id)
            .is_some_and(|open| open.attached_vms.contains(vm_id))
    }

    /// Whether this process confirmed **any** VM attachment for `volume_id`
    /// at the current live epoch.
    ///
    /// A standalone volume create opens a provisioning session that is never
    /// attached to a VM. A live open with no attachment proof is therefore the
    /// leftover of a create whose provisioning close failed, not a VM's disk
    /// handle; the create retry repairs it instead of opening a second
    /// session.
    pub fn is_attached_to_any(&self, volume_id: &str) -> bool {
        lock_unpoisoned(&self.open_epochs)
            .get(volume_id)
            .is_some_and(|open| !open.attached_vms.is_empty())
    }

    /// Clear the attachment confirmation for `(volume_id, vm_id)`.
    ///
    /// Called on a confirmed detach or close: the session no longer serves
    /// that VM, so a later reconcile pass must repair the attachment instead
    /// of skipping it. Only this per-VM marker changes; `live_opens` and the
    /// lease are never touched here (a close's `release` owns that).
    pub fn mark_detached(&self, volume_id: &str, vm_id: &str) {
        let mut open_epochs = lock_unpoisoned(&self.open_epochs);
        if let Some(open) = open_epochs.get_mut(volume_id) {
            open.attached_vms.remove(vm_id);
        }
    }

    /// Durably record the lease fence for every VM one enforcement batch
    /// confirmed (or found unfenceable), then persist the cache **once**.
    ///
    /// The fence is what stops legacy `reconcile_vms` from starting a VM that
    /// enforcement paused or stopped (D-CL1 rule 3, "no auto-resume"). It is
    /// written after the ladder, never inside it, and only an explicit
    /// successful operator `StartVm`/`RebootVm` or a delete clears it. A
    /// persistence failure leaves the in-memory fence (which still blocks
    /// this process's reconcile) and is logged; it never fails enforcement.
    pub async fn record_lease_fences(
        &self,
        volume_id: &str,
        epoch: u64,
        vms: &[(String, crate::cache::LeaseFenceAction)],
    ) {
        if vms.is_empty() {
            return;
        }
        let at_unix_ms = chv_common::now_unix_ms();
        let mut cache = self.cache.lock().await;
        for (vm_id, action) in vms {
            cache.record_lease_fence(
                vm_id,
                crate::cache::LeaseFence {
                    volume_id: volume_id.to_string(),
                    epoch,
                    action: *action,
                    at_unix_ms,
                    authorized_operation_id: None,
                    resume_authorized_operation_id: None,
                },
            );
        }
        let mut persisted = true;
        if let Some(path) = &self.cache_path {
            if let Err(error) = cache.save(path).await {
                persisted = false;
                tracing::warn!(
                    volume_id,
                    epoch,
                    vms = vms.len(),
                    error = %error,
                    "failed to persist the lease-fence entries; the in-memory fence still blocks reconcile in this process"
                );
            }
        }
        tracing::warn!(
            volume_id,
            epoch,
            vms = vms.len(),
            persisted,
            "recorded durable lease fences for enforced vms"
        );
    }

    /// Epoch of this process's confirmed live open for `volume_id`, if any.
    /// A pending release (`live_opens == 0`) has no live epoch.
    pub fn current_open_epoch(&self, volume_id: &str) -> Option<u64> {
        lock_unpoisoned(&self.open_epochs)
            .get(volume_id)
            .filter(|open| open.live_opens > 0)
            .map(|open| open.epoch)
    }

    /// Epoch of the cached lease hint for `volume_id` (the committed grant
    /// this process last recorded), or `None` when the hint is gone. The
    /// renewal worker uses it to discard a result for an epoch that was
    /// superseded while its RPC was in flight.
    pub async fn cached_epoch(&self, volume_id: &str) -> Option<u64> {
        self.cache
            .lock()
            .await
            .volume_leases
            .get(volume_id)
            .map(|hint| hint.epoch)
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

/// The CP reports that the current write owner (the migration source) still
/// holds the row. For a prepared ticket this is the expected pre-activation
/// answer, not an authority loss (E09).
fn is_lease_held(error: &ChvError) -> bool {
    matches!(
        error,
        ChvError::LeaseRefused { code, .. } if code == "NFS_LEASE_HELD"
    )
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
        // Defensive/legacy label only: the implemented CP path never emits a
        // wire `NFS_LEASE_UNFENCED` refusal. A holder that reports
        // `write_unfenced` closes the row as `suspect`, and later lease calls
        // refuse `NFS_LEASE_SUSPECT`.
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

    #[tokio::test(start_paused = true)]
    async fn lease_rpc_timeout_returns_control_plane_unavailable_with_operation_and_volume() {
        let error = run_lease_rpc::<_, ()>(
            "renew",
            "vol-hung",
            std::future::pending::<Result<(), ChvError>>(),
        )
        .await
        .expect_err("a never-completing lease RPC must time out");
        match error {
            ChvError::ControlPlaneUnavailable { reason } => {
                assert!(reason.contains("renew"), "{reason}");
                assert!(reason.contains("vol-hung"), "{reason}");
                assert!(reason.contains("timed out"), "{reason}");
            }
            other => panic!("expected ControlPlaneUnavailable, got {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn timed_out_lease_rpc_releases_its_client_lock_and_is_retryable() {
        // The timed future owns/borrows the client mutex guard; cancelling it
        // on elapse must drop that guard so the next tick can retry instead of
        // waiting forever on a wedged connection.
        let client = Arc::new(Mutex::new(()));
        let held = client.clone();
        let error = run_lease_rpc::<_, ()>("release", "vol-locked", async move {
            let _guard = held.lock().await;
            std::future::pending::<Result<(), ChvError>>().await
        })
        .await
        .expect_err("the hung call must time out");
        assert!(matches!(error, ChvError::ControlPlaneUnavailable { .. }));

        let _guard = tokio::time::timeout(Duration::from_millis(1), client.lock())
            .await
            .expect("the timed-out RPC must release the client mutex");
    }

    #[tokio::test(start_paused = true)]
    async fn report_violation_rpc_is_bounded_and_names_the_volume_and_operation() {
        let error = run_lease_rpc::<_, bool>(
            "report_violation",
            "vol-unfenced",
            std::future::pending::<Result<bool, ChvError>>(),
        )
        .await
        .expect_err("a never-completing violation report must time out");
        match error {
            ChvError::ControlPlaneUnavailable { reason } => {
                assert!(reason.contains("report_violation"), "{reason}");
                assert!(reason.contains("vol-unfenced"), "{reason}");
                assert!(reason.contains("timed out"), "{reason}");
            }
            other => panic!("expected ControlPlaneUnavailable, got {other:?}"),
        }
    }

    /// `(node_id, volume_id, epoch, kind, reason)` observed by the mock.
    type ReportedViolation = (String, String, u64, String, String);

    #[derive(Default)]
    struct MockAuthority {
        acquire_result: StdMutex<Option<Result<proto::VolumeLease, ChvError>>>,
        get_result: StdMutex<Option<Option<proto::VolumeLease>>>,
        /// Fail-closed CP error surface for `verify_start_authority`.
        get_error: StdMutex<Option<ChvError>>,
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
        /// `(node_id, volume_id, epoch, kind, reason)` sent by
        /// `report_write_unfenced`.
        report_calls: StdMutex<Vec<ReportedViolation>>,
        /// Overrides the report result (defaults to `Ok(true)`).
        report_result: StdMutex<Option<Result<bool, ChvError>>>,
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
            violation_reason: None,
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
            if let Some(error) = self.get_error.lock().unwrap().take() {
                return Err(error);
            }
            Ok(self.get_result.lock().unwrap().take().flatten())
        }

        async fn report_volume_lease_violation(
            &self,
            node_id: &str,
            volume_id: &str,
            epoch: u64,
            kind: &str,
            reason: &str,
        ) -> Result<bool, ChvError> {
            self.report_calls.lock().unwrap().push((
                node_id.to_string(),
                volume_id.to_string(),
                epoch,
                kind.to_string(),
                reason.to_string(),
            ));
            match self.report_result.lock().unwrap().take() {
                Some(result) => result,
                None => Ok(true),
            }
        }
    }

    /// `(volume_id, holder_node, locator, epoch, reason)`.
    type WitnessRelease = (String, String, String, u64, String);

    #[derive(Default)]
    struct MockWitness {
        releases: StdMutex<Vec<WitnessRelease>>,
        options: StdMutex<Vec<HashMap<String, String>>>,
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
            options: &HashMap<String, String>,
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
            self.options.lock().unwrap().push(options.clone());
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
    async fn report_write_unfenced_sends_the_kind_and_swallows_a_delivery_failure() {
        let authority = Arc::new(MockAuthority::default());
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let manager = manager_with(
            authority.clone(),
            Arc::new(MockWitness::default()),
            cache,
            None,
        );

        assert!(
            manager
                .report_write_unfenced("vol-unfenced", 3, "pause and stop both unconfirmed",)
                .await,
            "a delivered report returns true"
        );
        {
            let calls = authority.report_calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(
                calls[0],
                (
                    "node-1".to_string(),
                    "vol-unfenced".to_string(),
                    3,
                    VIOLATION_WRITE_UNFENCED.to_string(),
                    "pause and stop both unconfirmed".to_string(),
                )
            );
        }

        // An unreachable CP must not block or panic the local pause/stop
        // path; the report is lost and reported as such.
        *authority.report_result.lock().unwrap() = Some(Err(ChvError::ControlPlaneUnavailable {
            reason: "cp down".to_string(),
        }));
        assert!(
            !manager
                .report_write_unfenced("vol-unfenced", 3, "stop also failed")
                .await,
            "a failed delivery returns false after logging"
        );
        assert_eq!(authority.report_calls.lock().unwrap().len(), 2);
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
                options: Default::default(),
                purpose: String::new(),
                handed_off: false,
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

    /// E07 lab D1: the witness release was sent with an empty locator options
    /// map, so stord refused every class-`nfs` release with
    /// `invalid argument: nfs_mount_path` and left a stale `held` witness on
    /// the export. The identity must be persisted with the grant and presented
    /// on release.
    #[tokio::test]
    async fn witness_release_carries_the_export_identity_persisted_with_the_grant() {
        let authority = Arc::new(MockAuthority::granting(11));
        let witness = Arc::new(MockWitness::default());
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let manager = manager_with(authority, witness.clone(), cache, None);
        let mut options = HashMap::new();
        options.insert("nfs_mount_path".to_string(), "/mnt/chv-shared".to_string());
        options.insert("nfs_fsid".to_string(), "00000000000000ab".to_string());
        options.insert("image_type".to_string(), "raw".to_string());
        options.insert("migratable".to_string(), "true".to_string());

        manager
            .grant_for_open_with_options("vol-1", "nfs", nfs_locator(), &options, "op-open", false)
            .await
            .expect("acquire")
            .expect("nfs grant");
        manager
            .release("vol-1", REASON_VOLUME_DELETE)
            .await
            .unwrap();

        assert_eq!(
            witness.options.lock().unwrap().as_slice(),
            [options],
            "the witness release must present the export identity stord needs to find the witness file"
        );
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
    async fn failed_release_then_same_epoch_reopen_releases_on_the_new_close() {
        // A confirmed close whose CP release fails records pending authority,
        // not a phantom live open. A same-epoch re-open then adds a real live
        // open; only its close retries (and succeeds) the release. No manual
        // old-release retry is injected between the re-open and the close.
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
        {
            let open = manager
                .open_epochs
                .lock()
                .unwrap()
                .get("vol-1")
                .cloned()
                .expect("failed release keeps pending accounting");
            assert_eq!(open.epoch, 11);
            assert_eq!(open.live_opens, 0, "a failed release is not a live open");
            assert!(open.release_pending);
        }
        assert_eq!(authority.releases.lock().unwrap().len(), 1);

        // Same-epoch re-entry reuses the still-live row and keeps pending.
        manager
            .grant_for_open("vol-1", "nfs", nfs_locator(), "op-open-2", false)
            .await
            .expect("same-epoch re-open")
            .expect("nfs grant");
        {
            let open = manager
                .open_epochs
                .lock()
                .unwrap()
                .get("vol-1")
                .cloned()
                .unwrap();
            assert_eq!(open.live_opens, 1);
            assert!(
                open.release_pending,
                "a re-entry must not clear the unresolved release"
            );
        }
        assert_eq!(
            authority.releases.lock().unwrap().len(),
            1,
            "the re-open must not retry the release before the new open closes"
        );

        // The new open's close is the last live close: exactly one new CP
        // release, then hint removal and witness release.
        let releases_before = authority.releases.lock().unwrap().len();
        manager.release("vol-1", REASON_VM_STOP).await.unwrap();
        assert_eq!(
            authority.releases.lock().unwrap().len(),
            releases_before + 1,
            "the last live close attempts the CP release exactly once"
        );
        assert_eq!(
            authority.releases.lock().unwrap().last(),
            Some(&("vol-1".to_string(), 11, REASON_VM_STOP.to_string()))
        );
        assert!(cache.lock().await.volume_leases.is_empty());
        assert_eq!(witness.releases.lock().unwrap().len(), 1);
        assert!(!manager.open_epochs.lock().unwrap().contains_key("vol-1"));
    }

    #[tokio::test]
    async fn same_epoch_reentry_during_a_pending_release_keeps_the_pending_release() {
        // Re-entry while authority is unreleased raises the live-open count
        // but never clears `release_pending`. Intermediate closes only
        // decrement; the final close retries and clears the release.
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
            .expect_err("failed release leaves authority pending");

        for op in ["op-open-2", "op-open-3"] {
            manager
                .grant_for_open("vol-1", "nfs", nfs_locator(), op, false)
                .await
                .expect("same-epoch re-entry")
                .expect("nfs grant");
        }
        {
            let open = manager
                .open_epochs
                .lock()
                .unwrap()
                .get("vol-1")
                .cloned()
                .unwrap();
            assert_eq!(open.live_opens, 2);
            assert!(open.release_pending);
        }
        assert_eq!(
            authority.releases.lock().unwrap().len(),
            1,
            "re-entries never retry or release authority"
        );

        manager.release("vol-1", REASON_VM_DELETE).await.unwrap();
        {
            let open = manager
                .open_epochs
                .lock()
                .unwrap()
                .get("vol-1")
                .cloned()
                .unwrap();
            assert_eq!(open.live_opens, 1);
            assert!(
                open.release_pending,
                "one of two closes must not forget the pending release"
            );
        }
        assert_eq!(
            authority.releases.lock().unwrap().len(),
            1,
            "an intermediate close releases nothing"
        );
        assert_eq!(
            cache
                .lock()
                .await
                .volume_leases
                .get("vol-1")
                .map(|hint| hint.epoch),
            Some(11)
        );
        assert!(witness.releases.lock().unwrap().is_empty());

        manager.release("vol-1", REASON_VM_STOP).await.unwrap();
        assert_eq!(authority.releases.lock().unwrap().len(), 2);
        assert_eq!(
            authority.releases.lock().unwrap().last(),
            Some(&("vol-1".to_string(), 11, REASON_VM_STOP.to_string()))
        );
        assert!(cache.lock().await.volume_leases.is_empty());
        assert_eq!(witness.releases.lock().unwrap().len(), 1);
        assert!(!manager.open_epochs.lock().unwrap().contains_key("vol-1"));
    }

    #[tokio::test]
    async fn pending_release_then_a_different_epoch_grant_transitions_to_the_new_epoch() {
        // A pending release must not block a strictly newer CP grant, and it
        // must not be silently forgotten: it is retried once for the old
        // epoch and the old witness is cleaned up before the new epoch is
        // installed.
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
            .expect_err("failed release leaves authority pending");

        // Keep the pending release failing; the newer grant must still win.
        *authority.release_error.lock().unwrap() = Some(ChvError::ControlPlaneUnavailable {
            reason: "cp down for the old release".to_string(),
        });
        authority.next_epoch.store(12, Ordering::SeqCst);
        let newer = manager
            .grant_for_open("vol-1", "nfs", nfs_locator(), "op-open-2", false)
            .await
            .expect("a newer epoch supersedes the pending release")
            .expect("nfs grant");
        assert_eq!(newer.lease_epoch, 12);
        assert_eq!(
            authority.releases.lock().unwrap().as_slice(),
            [
                ("vol-1".to_string(), 11, REASON_VM_DELETE.to_string()),
                (
                    "vol-1".to_string(),
                    11,
                    REASON_PENDING_RELEASE_SUPERSEDED.to_string()
                ),
            ],
            "the pending release is retried once before the new epoch is installed"
        );
        assert_eq!(
            witness.releases.lock().unwrap().as_slice(),
            [(
                "vol-1".to_string(),
                "node-1".to_string(),
                nfs_locator().to_string(),
                11,
                REASON_PENDING_RELEASE_SUPERSEDED.to_string(),
            )],
            "the superseded epoch's witness is cleaned up best-effort"
        );
        {
            let open = manager
                .open_epochs
                .lock()
                .unwrap()
                .get("vol-1")
                .cloned()
                .unwrap();
            assert_eq!(open.epoch, 12);
            assert_eq!(open.live_opens, 1);
            assert!(!open.release_pending);
        }
        assert_eq!(
            cache
                .lock()
                .await
                .volume_leases
                .get("vol-1")
                .map(|hint| hint.epoch),
            Some(12)
        );

        *authority.release_error.lock().unwrap() = None;
        manager.release("vol-1", REASON_VM_STOP).await.unwrap();
        assert_eq!(
            authority.releases.lock().unwrap().last(),
            Some(&("vol-1".to_string(), 12, REASON_VM_STOP.to_string()))
        );
        assert!(cache.lock().await.volume_leases.is_empty());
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
        // older close's release runs. The re-open raises the live-open count
        // while the older release waits on the per-volume lock, so that release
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
                    .map(|open| (open.epoch, open.live_opens)),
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
    async fn failed_acquire_for_a_fresh_volume_reclaims_the_transition_lock() {
        // `grant_for_open` creates the per-volume lock before contacting the
        // CP. Every exit must reclaim it; a refused fresh grant previously
        // left one empty entry per failed volume.
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let authority = Arc::new(MockAuthority::granting(1));
        *authority.acquire_result.lock().unwrap() = Some(Err(ChvError::LeaseRefused {
            code: "NFS_LEASE_HELD".to_string(),
            volume_id: "vol-fresh".to_string(),
            message: "held by node-b".to_string(),
        }));
        let manager = manager_with(
            authority.clone(),
            Arc::new(MockWitness::default()),
            cache.clone(),
            None,
        );

        manager
            .grant_for_open("vol-fresh", "nfs", nfs_locator(), "op-open", false)
            .await
            .expect_err("the CP refuses the fresh grant");

        assert!(
            manager.volume_locks.lock().unwrap().is_empty(),
            "a failed grant must reclaim its per-volume transition lock"
        );
        assert!(cache.lock().await.volume_leases.is_empty());
        assert!(manager.open_epochs.lock().unwrap().is_empty());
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

    fn attach_volume(cache: &mut NodeCache, vm_id: &str, volume_id: &str) {
        cache.observe_vm_attachment(vm_id, &[volume_id.to_string()], &[]);
    }

    fn insert_nfs_hint(cache: &mut NodeCache, volume_id: &str, node_id: &str, epoch: u64) {
        cache.volume_leases.insert(
            volume_id.to_string(),
            LeaseRecordHint {
                node_id: node_id.to_string(),
                epoch,
                operation_id: "op-open".to_string(),
                expires_unix_ms: chv_common::now_unix_ms()
                    + crate::volume_lease_renewal::LEASE_TTL_MS,
                backend_class: "nfs".to_string(),
                locator: format!("/mnt/chv-shared/{volume_id}.img"),
                options: Default::default(),
                purpose: String::new(),
                handed_off: false,
            },
        );
    }

    fn current_lease(volume_id: &str, node_id: &str, epoch: u64) -> proto::VolumeLease {
        proto::VolumeLease {
            expires_unix_ms: chv_common::now_unix_ms() + crate::volume_lease_renewal::LEASE_TTL_MS,
            ..lease(volume_id, node_id, epoch)
        }
    }

    fn authority_with_live_lease(row: Option<proto::VolumeLease>) -> Arc<MockAuthority> {
        let authority = Arc::new(MockAuthority::default());
        *authority.get_result.lock().unwrap() = Some(row);
        authority
    }

    async fn start_authority_refusal(authority: Arc<MockAuthority>) -> Result<(), ChvError> {
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        {
            let mut cache = cache.lock().await;
            attach_volume(&mut cache, "vm-1", "vol-1");
            insert_nfs_hint(&mut cache, "vol-1", "node-1", 7);
        }
        manager_with(authority, Arc::new(MockWitness::default()), cache, None)
            .verify_start_authority("vm-1")
            .await
    }

    fn assert_fenced(error: ChvError, needle: &str) {
        match error {
            ChvError::LeaseRefused {
                code,
                volume_id,
                message,
            } => {
                assert_eq!(code, "NFS_LEASE_FENCED");
                assert_eq!(volume_id, "vol-1");
                assert!(
                    message.contains(needle),
                    "refusal must name {needle:?}: {message}"
                );
            }
            other => panic!("expected LeaseRefused, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn verify_start_authority_accepts_the_current_held_epoch() {
        let authority = authority_with_live_lease(Some(current_lease("vol-1", "node-1", 7)));
        start_authority_refusal(authority)
            .await
            .expect("the current epoch held by this node is accepted");
    }

    #[tokio::test]
    async fn verify_start_authority_refuses_authority_owned_by_another_node() {
        let authority = authority_with_live_lease(Some(current_lease("vol-1", "node-2", 7)));
        assert_fenced(
            start_authority_refusal(authority).await.unwrap_err(),
            "another node",
        );
    }

    #[tokio::test]
    async fn verify_start_authority_refuses_a_newer_epoch() {
        let authority = authority_with_live_lease(Some(current_lease("vol-1", "node-1", 8)));
        assert_fenced(
            start_authority_refusal(authority).await.unwrap_err(),
            "epoch moved",
        );
    }

    #[tokio::test]
    async fn verify_start_authority_refuses_handoff_prepared() {
        let mut row = current_lease("vol-1", "node-1", 7);
        row.state = proto::VolumeLeaseState::HandoffPrepared as i32;
        let authority = authority_with_live_lease(Some(row));
        assert_fenced(
            start_authority_refusal(authority).await.unwrap_err(),
            "HANDOFF_PREPARED",
        );
    }

    #[tokio::test]
    async fn verify_start_authority_refuses_an_expired_lease() {
        let mut row = current_lease("vol-1", "node-1", 7);
        row.expires_unix_ms = chv_common::now_unix_ms() - 1;
        let authority = authority_with_live_lease(Some(row));
        assert_fenced(
            start_authority_refusal(authority).await.unwrap_err(),
            "expired",
        );
    }

    #[tokio::test]
    async fn verify_start_authority_refuses_a_missing_live_row() {
        let authority = authority_with_live_lease(None);
        assert_fenced(
            start_authority_refusal(authority).await.unwrap_err(),
            "no live lease row",
        );
    }

    #[tokio::test]
    async fn verify_start_authority_fails_closed_when_the_cp_is_unavailable() {
        let authority = Arc::new(MockAuthority::default());
        *authority.get_error.lock().unwrap() = Some(ChvError::ControlPlaneUnavailable {
            reason: "dial tcp: connection refused".to_string(),
        });
        let error = start_authority_refusal(authority).await.unwrap_err();
        assert!(
            matches!(error, ChvError::ControlPlaneUnavailable { .. }),
            "a CP failure must propagate (fail closed), got {error:?}"
        );
    }

    #[tokio::test]
    async fn verify_start_authority_refuses_a_missing_hint_for_an_nfs_volume() {
        let authority = authority_with_live_lease(Some(current_lease("vol-1", "node-1", 7)));
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        {
            let mut cache = cache.lock().await;
            attach_volume(&mut cache, "vm-1", "vol-1");
            // No lease hint, but the desired-state disk spec proves class nfs.
            let spec_json = br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-1","backend_class":"nfs"}],"nics":[]}"#.to_vec();
            cache.store_fragment(
                "vm",
                "vm-1",
                crate::cache::DesiredStateFragment {
                    id: "vm-1".to_string(),
                    kind: "vm".to_string(),
                    generation: "1".to_string(),
                    spec_json,
                    policy_json: vec![],
                    updated_at: String::new(),
                    updated_by: String::new(),
                },
            );
        }
        let error = manager_with(authority, Arc::new(MockWitness::default()), cache, None)
            .verify_start_authority("vm-1")
            .await
            .unwrap_err();
        assert_fenced(error, "no cached lease hint");
    }

    #[tokio::test]
    async fn verify_start_authority_ignores_non_nfs_volumes() {
        // No hint, no disk spec: nothing proves class nfs, so no CP read is
        // attempted and a local/LVM VM's explicit start is unaffected.
        let authority = Arc::new(MockAuthority::default());
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        {
            let mut cache = cache.lock().await;
            attach_volume(&mut cache, "vm-1", "vol-local");
        }
        manager_with(authority, Arc::new(MockWitness::default()), cache, None)
            .verify_start_authority("vm-1")
            .await
            .expect("a non-nfs attachment needs no authority check");
    }

    #[tokio::test]
    async fn verify_start_authority_checks_the_fenced_volume_without_attachment_state() {
        // Enforcement only fences `nfs` volumes. A lost attachment projection
        // must not turn a fenced boot into an unchecked one.
        let authority = authority_with_live_lease(Some(current_lease("vol-1", "node-2", 7)));
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        {
            let mut cache = cache.lock().await;
            insert_nfs_hint(&mut cache, "vol-1", "node-1", 7);
            cache.record_lease_fence(
                "vm-1",
                crate::cache::LeaseFence {
                    volume_id: "vol-1".to_string(),
                    epoch: 7,
                    action: crate::cache::LeaseFenceAction::Stopped,
                    at_unix_ms: 1_700_000_000_000,
                    authorized_operation_id: None,
                    resume_authorized_operation_id: None,
                },
            );
        }
        let error = manager_with(authority, Arc::new(MockWitness::default()), cache, None)
            .verify_start_authority("vm-1")
            .await
            .unwrap_err();
        assert_fenced(error, "another node");
    }

    #[test]
    fn grant_helper_is_available_to_tests() {
        let grant = grant_for("node-1", "op", 3, 9);
        assert_eq!(grant.lease_epoch, 3);
        assert_eq!(grant.lease_holder_node_id, "node-1");
        assert_eq!(grant.lease_operation_id, "op");
        assert_eq!(grant.lease_expires_unix_ms, 9);
    }

    fn hint(volume_id: &str, epoch: u64, backend_class: &str) -> LeaseRecordHint {
        LeaseRecordHint {
            node_id: "node-1".to_string(),
            epoch,
            operation_id: "op-open".to_string(),
            expires_unix_ms: chv_common::now_unix_ms() + crate::volume_lease_renewal::LEASE_TTL_MS,
            backend_class: backend_class.to_string(),
            locator: format!("/mnt/chv-shared/{volume_id}.img"),
            options: Default::default(),
            purpose: String::new(),
            handed_off: false,
        }
    }

    fn prepared_lease(
        volume_id: &str,
        destination_node_id: &str,
        handoff_epoch: u64,
    ) -> proto::VolumeLease {
        proto::VolumeLease {
            volume_id: volume_id.to_string(),
            owner_node_id: "node-source".to_string(),
            epoch: handoff_epoch.saturating_sub(1),
            state: proto::VolumeLeaseState::HandoffPrepared as i32,
            operation_id: "op-prepare".to_string(),
            purpose: proto::VolumeLeasePurpose::HandoffPrepare as i32,
            acquired_unix_ms: 1,
            renewed_unix_ms: 1,
            expires_unix_ms: 1_700_000_030_000,
            handoff_destination_node_id: Some(destination_node_id.to_string()),
            handoff_epoch: Some(handoff_epoch),
            violation_reason: None,
        }
    }

    /// E09 (§5.6 item 1): a standby open acquires only the destination ticket.
    /// The hinted epoch is the ticket epoch (E+1), the hint is marked prepared,
    /// and no write authority (no `OpenGrant`) is created. A row that is not
    /// `handoff_prepared` is refused rather than guessed at.
    #[tokio::test]
    async fn acquire_handoff_prepare_persists_a_prepared_hint_without_write_authority() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache.json");
        let authority = Arc::new(MockAuthority::default());
        *authority.acquire_result.lock().unwrap() = Some(Ok(prepared_lease("vol-1", "node-1", 8)));
        let witness = Arc::new(MockWitness::default());
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let manager = manager_with(
            authority.clone(),
            witness.clone(),
            cache.clone(),
            Some(cache_path.clone()),
        );

        let hint = manager
            .acquire_handoff_prepare("vol-1", "op-prepare")
            .await
            .expect("prepared ticket");
        assert_eq!(
            authority.requests.lock().unwrap().as_slice(),
            [(
                "node-1".to_string(),
                "vol-1".to_string(),
                "op-prepare".to_string(),
                proto::VolumeLeasePurpose::HandoffPrepare as i32,
            )],
            "the acquire must carry the handoff_prepare purpose"
        );
        assert_eq!(hint.node_id, "node-1");
        assert_eq!(
            hint.epoch, 8,
            "the hint records the ticket epoch (E+1), not the source's E"
        );
        assert_eq!(hint.purpose, LEASE_HINT_PURPOSE_HANDOFF_PREPARE);
        assert!(hint.is_prepared());
        assert!(!hint.handed_off);
        assert_eq!(
            manager.current_open_epoch("vol-1"),
            None,
            "a prepared ticket must never become write authority"
        );
        assert!(!manager.has_prepared_open("vol-1"));
        assert!(
            witness.releases.lock().unwrap().is_empty(),
            "acquiring a ticket never touches the export witness"
        );
        assert_eq!(
            NodeCache::load(&cache_path)
                .await
                .unwrap()
                .volume_leases
                .get("vol-1")
                .cloned(),
            Some(hint.clone()),
            "the ticket must be durable so a restart can release it"
        );

        // A row that is not a prepared ticket is refused with the stable
        // marker instead of opening standby under write authority.
        let not_prepared = Arc::new(MockAuthority::granting(8));
        *not_prepared.acquire_result.lock().unwrap() = Some(Ok(lease("vol-2", "node-1", 8)));
        let error = manager_with(
            not_prepared,
            Arc::new(MockWitness::default()),
            Arc::new(Mutex::new(NodeCache::new("node-1"))),
            None,
        )
        .acquire_handoff_prepare("vol-2", "op-prepare")
        .await
        .expect_err("a held row is not a prepared ticket");
        match error {
            ChvError::LeaseRefused { code, .. } => assert_eq!(code, "NFS_LEASE_NOT_PREPARED"),
            other => panic!("expected NFS_LEASE_NOT_PREPARED, got {other:?}"),
        }
    }

    /// E09 (§5.6 item 3): promotion retries `AcquireVolumeLease(write)`.
    /// Until the CP activates the destination the source still owns E and the
    /// answer is `NFS_LEASE_HELD`; the hint must be untouched and nothing may
    /// be reported. After activation the same call returns this node at E+1
    /// and the ticket becomes an ordinary write hint whose live opens are the
    /// standby opens the agent had already performed.
    #[tokio::test]
    async fn promote_prepared_turns_the_ticket_into_a_write_hint_after_activation() {
        let authority = Arc::new(MockAuthority::granting(8));
        *authority.acquire_result.lock().unwrap() = Some(Ok(prepared_lease("vol-1", "node-1", 8)));
        let witness = Arc::new(MockWitness::default());
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let manager = manager_with(authority.clone(), witness.clone(), cache.clone(), None);
        manager
            .acquire_handoff_prepare_with_options(
                "vol-1",
                "nfs",
                nfs_locator(),
                &HashMap::new(),
                "op-prepare",
            )
            .await
            .expect("prepared ticket");
        manager.note_prepared_open("vol-1");
        manager.note_prepared_open("vol-1");

        // Pre-activation: the source still owns E.
        *authority.acquire_result.lock().unwrap() = Some(Err(ChvError::LeaseRefused {
            code: "NFS_LEASE_HELD".to_string(),
            volume_id: "vol-1".to_string(),
            message: "volume is held by node-source at epoch 7".to_string(),
        }));
        assert_eq!(
            manager.promote_prepared("vol-1").await.unwrap(),
            Promotion::StillPrepared
        );
        let still = cache.lock().await.volume_leases.get("vol-1").cloned();
        assert!(
            still.as_ref().is_some_and(LeaseRecordHint::is_prepared),
            "a deferred promotion must leave the prepared hint exactly as it was"
        );
        assert_eq!(still.unwrap().epoch, 8);
        assert!(
            authority.report_calls.lock().unwrap().is_empty(),
            "a deferred promotion is never an authority violation"
        );
        assert!(witness.releases.lock().unwrap().is_empty());

        // Post-activation: the default mock grants this node at epoch 8.
        assert_eq!(
            manager.promote_prepared("vol-1").await.unwrap(),
            Promotion::Promoted
        );
        let promoted = cache.lock().await.volume_leases.get("vol-1").cloned();
        let promoted = promoted.expect("promoted hint");
        assert_eq!(
            promoted.purpose, "",
            "the hint is now an ordinary write hint"
        );
        assert!(!promoted.is_prepared());
        assert!(!promoted.handed_off);
        assert_eq!(promoted.epoch, 8);
        assert_eq!(
            manager.current_open_epoch("vol-1"),
            Some(8),
            "the standby opens become the write grant's live opens"
        );
        assert_eq!(
            manager.prepared_open_count("vol-1"),
            0,
            "the prepared count is handed over to the write grant"
        );
        let requests = authority.requests.lock().unwrap();
        assert_eq!(requests.len(), 3, "prepare, deferred attempt, promotion");
        assert_eq!(requests[2].2, "migration-promote");
        assert_eq!(
            requests[2].3,
            proto::VolumeLeasePurpose::Write as i32,
            "promotion is a write acquire"
        );
    }

    /// E09 (§5.6 item 2): releasing a prepared ticket touches only the CP
    /// ticket. The destination never wrote the source's export witness, and a
    /// release over `held@E` would be stale, so the witness releaser is never
    /// called. The last local standby close is what releases the ticket.
    #[tokio::test]
    async fn release_of_a_prepared_hint_releases_only_the_ticket_and_spares_the_witness() {
        let authority = Arc::new(MockAuthority::default());
        *authority.acquire_result.lock().unwrap() = Some(Ok(prepared_lease("vol-1", "node-1", 8)));
        let witness = Arc::new(MockWitness::default());
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let manager = manager_with(authority.clone(), witness.clone(), cache.clone(), None);
        manager
            .acquire_handoff_prepare("vol-1", "op-prepare")
            .await
            .unwrap();
        manager.note_prepared_open("vol-1");
        manager.note_prepared_open("vol-1");

        manager.release("vol-1", REASON_VM_DELETE).await.unwrap();
        assert!(
            authority.releases.lock().unwrap().is_empty(),
            "one standby open still holds the ticket"
        );
        assert!(cache.lock().await.volume_leases.contains_key("vol-1"));

        manager.release("vol-1", REASON_VM_DELETE).await.unwrap();
        assert_eq!(
            authority.releases.lock().unwrap().as_slice(),
            [("vol-1".to_string(), 8, REASON_VM_DELETE.to_string())],
            "the ticket is released at its own epoch (E+1)"
        );
        assert!(
            witness.releases.lock().unwrap().is_empty(),
            "a prepared release must never touch the source's export witness"
        );
        assert!(cache.lock().await.volume_leases.is_empty());
    }

    /// E09: restart must not resurrect write authority for a prepared ticket
    /// or for a source hint that has already been handed off. Ordinary write
    /// hints still restore exactly as before.
    #[tokio::test]
    async fn restore_open_authority_ignores_prepared_hints() {
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        {
            let mut cache = cache.lock().await;
            cache.observe_vm_attachment(
                "vm-1",
                &[
                    "vol-prepared".to_string(),
                    "vol-handed-off".to_string(),
                    "vol-write".to_string(),
                ],
                &[],
            );
            let mut prepared = hint("vol-prepared", 8, "nfs");
            prepared.purpose = LEASE_HINT_PURPOSE_HANDOFF_PREPARE.to_string();
            cache
                .volume_leases
                .insert("vol-prepared".to_string(), prepared);
            let mut handed_off = hint("vol-handed-off", 7, "nfs");
            handed_off.handed_off = true;
            cache
                .volume_leases
                .insert("vol-handed-off".to_string(), handed_off);
            cache
                .volume_leases
                .insert("vol-write".to_string(), hint("vol-write", 7, "nfs"));
        }
        let manager = manager_with(
            Arc::new(MockAuthority::default()),
            Arc::new(MockWitness::default()),
            cache,
            None,
        );
        let live: HashSet<String> = ["vm-1".to_string()].into_iter().collect();
        assert_eq!(
            manager.restore_open_authority_for(&live).await,
            1,
            "only the ordinary write hint is restored"
        );
        assert_eq!(
            manager.current_open_epoch("vol-write"),
            Some(7),
            "the write path is unchanged"
        );
        assert_eq!(manager.current_open_epoch("vol-prepared"), None);
        assert_eq!(manager.current_open_epoch("vol-handed-off"), None);
    }

    /// E09: after a successful send the source's E row becomes stale by
    /// design. `mark_handed_off` marks exactly the attached write hints; the
    /// later cleanup removes the local hint without a CP or witness call.
    #[tokio::test]
    async fn handed_off_hint_removal_spares_the_cp_row_and_witness() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache.json");
        let authority = Arc::new(MockAuthority::default());
        let witness = Arc::new(MockWitness::default());
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        {
            let mut cache = cache.lock().await;
            cache.observe_vm_attachment(
                "vm-1",
                &["vol-write".to_string(), "vol-prepared".to_string()],
                &[],
            );
            cache
                .volume_leases
                .insert("vol-write".to_string(), hint("vol-write", 7, "nfs"));
            let mut prepared = hint("vol-prepared", 8, "nfs");
            prepared.purpose = LEASE_HINT_PURPOSE_HANDOFF_PREPARE.to_string();
            cache
                .volume_leases
                .insert("vol-prepared".to_string(), prepared);
        }
        let manager = manager_with(
            authority.clone(),
            witness.clone(),
            cache.clone(),
            Some(cache_path.clone()),
        );

        assert_eq!(manager.mark_handed_off("vm-1").await, 1);
        {
            let cache = cache.lock().await;
            assert!(cache.volume_leases.get("vol-write").unwrap().handed_off);
            assert!(
                cache
                    .volume_leases
                    .get("vol-prepared")
                    .unwrap()
                    .is_prepared(),
                "a destination ticket is not the source's row to hand off"
            );
        }
        assert!(
            NodeCache::load(&cache_path)
                .await
                .unwrap()
                .volume_leases
                .get("vol-write")
                .unwrap()
                .handed_off,
            "the marker is durable across a restart"
        );

        manager.release("vol-write", REASON_VM_STOP).await.unwrap();
        assert!(
            authority.releases.lock().unwrap().is_empty(),
            "a handed-off source hint must not send a stale CP release"
        );
        assert!(
            witness.releases.lock().unwrap().is_empty(),
            "the export witness now belongs to the destination"
        );
        assert!(
            !cache.lock().await.volume_leases.contains_key("vol-write"),
            "only the local hint is forgotten"
        );
    }
}

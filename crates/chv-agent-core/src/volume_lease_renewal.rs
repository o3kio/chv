//! Agent-side class-`nfs` volume-lease renewal and local self-pause (E07.3).
//!
//! D-CL1 makes the control plane's `volume_lease` row the arbiter. The agent
//! acquires a write grant before open and releases it after the handle closes
//! ([`crate::volume_lease_client`]); this module is the in-between:
//!
//! * **Renew at TTL/3.** A supervised task renews every cached
//!   [`LeaseRecordHint`] every [`LEASE_RENEW_INTERVAL`] (10 s for the 30 s
//!   TTL). Success refreshes the cached expiry and persists it.
//! * **Unknown failures keep retrying.** A CP `UNAVAILABLE`/transport error
//!   does not prove authority was lost, so the worker records the first
//!   failure instant and keeps renewing.
//! * **Orphaned pending releases are released, not renewed.** A hint whose
//!   live opens reached zero is authority a confirmed close could not release.
//!   Renewing it would keep a dead lease alive and block another node, so the
//!   worker retries the epoch-checked release instead. A hint restored after a
//!   restart starts with no local accounting; **every** composition (legacy,
//!   core-managed, and core-native) reconstructs live opens from the durable
//!   hint plus the attachment projection before this worker starts (see
//!   [`VolumeLeaseManager::restore_open_authority`] and
//!   [`VolumeLeaseManager::restore_open_authority_for`]), so a surviving VM
//!   stays enforceable. The legacy composition passes the VMs its runtime
//!   actually lists; a volume attached to an absent VM is left to reconcile's
//!   create/open path.
//! * **Self-pause, never release.** When renewal definitively loses authority
//!   (`NFS_LEASE_STALE`/`FENCED`/`SUSPECT`) or has not succeeded for longer
//!   than [`LEASE_TTL_MS`] (`t_self_pause`), every VM the cache records as
//!   attached to that volume is enforced through the local Cloud Hypervisor
//!   API: pause, then a hard stop after [`LEASE_PAUSE_CONFIRM_TIMEOUT`], then a
//!   `write_unfenced` report after [`LEASE_STOP_CONFIRM_TIMEOUT`] (D-CL1 rule
//!   3). The lease is deliberately **not** released: this node may still have
//!   the disk open, so handing authority away would be the unsafe direction. A
//!   definitively lost lease is never retried.
//! * **Expiry alone never transfers authority.** The worker only pauses/stops
//!   local writers; it never grants, steals, or releases on another holder's
//!   behalf.
//! * **The fence is durable and stops the legacy reconcile from restarting the
//!   VM.** After the ladder, one batch of [`crate::cache::LeaseFence`] entries
//!   is written to [`NodeCache::lease_fenced_vms`](crate::cache::NodeCache)
//!   (and persisted once): `paused`/`stopped` for a confirmed action (or an
//!   already-paused/stopped VM), `unfenced` when neither was confirmed. Legacy
//!   `reconcile_vms` refuses to start or re-create a fenced VM on **both** its
//!   normal start branch and its Failed-state recovery branch, logging the
//!   stable [`NFS_LEASE_FENCED_VM_MARKER`]. Only an explicit, successful
//!   operator `StartVm`/`RebootVm` (or a delete) clears the entry: renewal,
//!   recovery, attach, and reconcile never resume a lease-fenced VM.
//!
//! Enforcement is per VM and per episode. A VM confirmed paused/stopped in the
//! current episode is not touched again; a VM attached after the episode began
//! is enforced. A successful renewal ends the episode (clearing the confirmed
//! and unfenced sets) unless an enforcement job is still in flight, so recovery
//! followed by a new failure can pause again. Epoch changes reset the episode.
//!
//! Every enforcement action logs at `warn` with the stable
//! [`NFS_LEASE_SELF_PAUSED_MARKER`] marker. The final pause+stop failure also
//! logs the stable `NFS_WRITE_UNFENCED:` marker and calls
//! [`VolumeLeaseManager::report_write_unfenced`], which closes the CP row as
//! `suspect`. The reported reason bounds each stage's error text
//! ([`LEASE_ENFORCEMENT_ERROR_MAX_BYTES`]) so it fits the control plane's
//! 512-byte contract; the full, untruncated runtime errors are logged locally
//! at `error`. The renewal tick never waits for the 10 s + 10 s ladder: it hands
//! a job to a dedicated supervised enforcement worker.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use async_trait::async_trait;
use chv_errors::ChvError;
use chv_hypervisor_api::HypervisorAdapter;
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinSet;

use crate::cache::LeaseRecordHint;
use crate::vm_runtime::VmRuntime;
use crate::volume_lease_client::{
    bound_violation_reason, is_definitive_lease_loss, VolumeLeaseManager,
    REASON_PENDING_RELEASE_RETRY, VIOLATION_REASON_MAX_BYTES,
};

/// Lease TTL from D-CL1 §"Expiry, renewal, and runtime enforcement".
pub const LEASE_TTL_MS: i64 = 30_000;

/// Renewal cadence: TTL/3, i.e. every 10 s for the 30 s TTL.
pub const LEASE_RENEW_INTERVAL: Duration = Duration::from_secs(10);

/// D-CL1 rule 3: a pause must be confirmed within this window before the agent
/// falls back to a hard stop.
pub const LEASE_PAUSE_CONFIRM_TIMEOUT: Duration = Duration::from_secs(10);

/// D-CL1 rule 3: a stop must be confirmed within this window before the agent
/// reports `write_unfenced`. The ladder (10 s pause + 10 s stop) runs in the
/// dedicated enforcement worker, never inside the renewal tick budget.
pub const LEASE_STOP_CONFIRM_TIMEOUT: Duration = Duration::from_secs(10);

/// Stable, greppable marker for every local self-pause enforcement action.
pub const NFS_LEASE_SELF_PAUSED_MARKER: &str = "NFS_LEASE_SELF_PAUSED:";

/// Stable marker for the final "neither pause nor stop was confirmed" report.
pub const NFS_WRITE_UNFENCED_MARKER: &str = "NFS_WRITE_UNFENCED:";

/// Stable marker logged by legacy `reconcile_vms` when it refuses to start or
/// re-create a VM that lease-loss enforcement fenced.
pub const NFS_LEASE_FENCED_VM_MARKER: &str = "NFS_LEASE_FENCED_VM:";

/// Byte budget for one enforcement stage's error text in the `write_unfenced`
/// reason reported to the control plane.
///
/// Runtime errors are unbounded: the Cloud Hypervisor adapter embeds a whole
/// `vm.info` response body (accepted up to 8 MiB) in its parse error, which
/// alone dwarfs [`VIOLATION_REASON_MAX_BYTES`]. Two stages of 180 bytes plus
/// the fixed `pause failed: ` / `; stop failed: ` markers always fit that
/// bound, so a long pause error can never crowd out the `stop failed` marker.
pub const LEASE_ENFORCEMENT_ERROR_MAX_BYTES: usize = 180;

/// Compile-time guard: both bounded stages and their markers fit the
/// control-plane limit the report must satisfy.
const _: () = assert!(
    LEASE_ENFORCEMENT_ERROR_MAX_BYTES * 2 + "pause failed: ".len() + "; stop failed: ".len()
        <= VIOLATION_REASON_MAX_BYTES
);

/// Bound one enforcement stage's error text, truncating on a UTF-8 character
/// boundary and marking the cut.
fn bounded_enforcement_error(error: &ChvError) -> String {
    bound_violation_reason(&error.to_string(), LEASE_ENFORCEMENT_ERROR_MAX_BYTES)
}

/// Compose the `write_unfenced` reason reported after a pause failed and the
/// D-CL1 hard-stop fallback also failed.
///
/// Each stage is bounded to [`LEASE_ENFORCEMENT_ERROR_MAX_BYTES`] individually,
/// so the composed reason always carries **both** `pause failed` and
/// `stop failed` markers and always fits [`VIOLATION_REASON_MAX_BYTES`]; the
/// control plane therefore records the durable `suspect` signal instead of
/// refusing an over-limit reason.
pub fn write_unfenced_reason(pause_detail: &str, stop_detail: &str) -> String {
    format!(
        "{}; stop failed: {}",
        bound_violation_reason(pause_detail, LEASE_ENFORCEMENT_ERROR_MAX_BYTES),
        bound_violation_reason(stop_detail, LEASE_ENFORCEMENT_ERROR_MAX_BYTES),
    )
}

/// A single renewal tick must finish well inside the cadence. Volumes are
/// renewed concurrently and each step has its own [`LEASE_VOLUME_STEP_TIMEOUT`],
/// so this whole-batch deadline is a hang guard: it must exceed one step so a
/// slow volume still commits its failure episode before the batch is abandoned.
const LEASE_TICK_TIMEOUT: Duration = Duration::from_secs(8);

/// Per-volume deadline for one renewal step (an orphan-release retry or one
/// renewal RPC). Each step performs at most one CP RPC, itself bounded by the
/// client's 4 s `LEASE_RPC_TIMEOUT`; this leaves room for cache persistence and
/// scheduling. A step that somehow exceeds it still commits a failure episode
/// instead of losing the volume's `t_self_pause` accounting (E07 review F2).
const LEASE_VOLUME_STEP_TIMEOUT: Duration = Duration::from_secs(6);

/// Result of pausing one VM for lease enforcement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeasePauseOutcome {
    /// The VM was running and is now paused.
    Paused,
    /// The VM was already paused; nothing was executing and nothing changed.
    AlreadyPaused,
    /// The VM was already stopped/created or absent.
    AlreadyStopped,
}

/// Local VM pause/stop surface used by the renewal worker.
///
/// A trait keeps agent-core tests free of a live Cloud Hypervisor and makes
/// the "already paused is a no-op" rule explicit.
#[async_trait]
pub trait LeaseVmPauser: Send + Sync {
    async fn pause_for_lease_loss(&self, vm_id: &str) -> Result<LeasePauseOutcome, ChvError>;

    /// D-CL1 hard-stop fallback after an unconfirmed pause. This is **not** a
    /// user/delete stop: it is invoked only by lease-loss enforcement, must
    /// never release the lease, and must never call the user stop/delete path.
    async fn stop_for_lease_loss(&self, vm_id: &str) -> Result<(), ChvError>;
}

#[async_trait]
impl LeaseVmPauser for VmRuntime {
    async fn pause_for_lease_loss(&self, vm_id: &str) -> Result<LeasePauseOutcome, ChvError> {
        match self.vm_info(vm_id).await {
            // Only a running guest is executing and therefore needs a pause.
            Ok(info) if info.state == "Running" => {
                self.pause_vm(vm_id, None).await?;
                Ok(LeasePauseOutcome::Paused)
            }
            // Paused/Stopped/Created/absent: nothing is executing. Pausing is
            // idempotent here rather than an error; the observed state is kept
            // so the durable fence records how the VM was left.
            Ok(info) if info.state == "Paused" => Ok(LeasePauseOutcome::AlreadyPaused),
            Ok(_) => Ok(LeasePauseOutcome::AlreadyStopped),
            Err(ChvError::NotFound { .. }) => Ok(LeasePauseOutcome::AlreadyStopped),
            Err(error) => Err(error),
        }
    }

    async fn stop_for_lease_loss(&self, vm_id: &str) -> Result<(), ChvError> {
        // D-CL1 rule 3 hard-stop fallback, not a user stop: force-stop the
        // local VMM under the distinct `lease-unfenced` operation id. It does
        // not detach/close/release the lease; an absent VM is already stopped
        // and counts as success.
        match self.stop_vm(vm_id, true, Some("lease-unfenced")).await {
            Ok(()) => Ok(()),
            Err(ChvError::NotFound { .. }) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

/// #1249: legacy [`LeaseVmPauser`] that serializes lease-loss pause/stop with
/// the shared per-VM lifecycle lock and records the observed power evidence in
/// `NodeCache` so the legacy NMI gate cannot keep seeing stale `Running`
/// evidence after a guest was paused or stopped for lease loss.
pub struct LegacyLeaseVmPauser {
    vm_runtime: VmRuntime,
    cache: Arc<Mutex<crate::cache::NodeCache>>,
    cache_path: Option<std::path::PathBuf>,
    vm_lifecycle_locks: crate::lifecycle_locks::VmLifecycleLocks,
}

impl LegacyLeaseVmPauser {
    pub fn new(
        vm_runtime: VmRuntime,
        cache: Arc<Mutex<crate::cache::NodeCache>>,
        cache_path: Option<std::path::PathBuf>,
        vm_lifecycle_locks: crate::lifecycle_locks::VmLifecycleLocks,
    ) -> Self {
        Self {
            vm_runtime,
            cache,
            cache_path,
            vm_lifecycle_locks,
        }
    }

    async fn record_observed(&self, vm_id: &str, observed_state: &str) {
        let mut cache = self.cache.lock().await;
        cache.update_vm_observed_power_state(vm_id, observed_state);
        if let Some(path) = self.cache_path.as_ref() {
            if let Err(error) = cache.save(path).await {
                tracing::warn!(
                    vm_id = %vm_id,
                    error = %error,
                    "failed to persist lease-loss power evidence"
                );
            }
        }
    }
}

fn observed_state_for_ch_state(ch_state: &str) -> &'static str {
    match ch_state {
        "Running" => "running",
        "Paused" => "paused",
        "Shutdown" => "stopped",
        _ => "created",
    }
}

#[async_trait]
impl LeaseVmPauser for LegacyLeaseVmPauser {
    async fn pause_for_lease_loss(&self, vm_id: &str) -> Result<LeasePauseOutcome, ChvError> {
        // Lock order: per-VM lifecycle lock, then cache (inside record_observed).
        let _lifecycle_guard = self.vm_lifecycle_locks.lock(vm_id).await;
        match self.vm_runtime.vm_info(vm_id).await {
            Ok(info) if info.state == "Running" => {
                if let Err(error) = self.vm_runtime.pause_vm(vm_id, None).await {
                    self.record_observed(vm_id, "failed").await;
                    return Err(error);
                }
                self.record_observed(vm_id, "paused").await;
                Ok(LeasePauseOutcome::Paused)
            }
            Ok(info) if info.state == "Paused" => {
                self.record_observed(vm_id, "paused").await;
                Ok(LeasePauseOutcome::AlreadyPaused)
            }
            Ok(info) => {
                self.record_observed(vm_id, observed_state_for_ch_state(&info.state))
                    .await;
                Ok(LeasePauseOutcome::AlreadyStopped)
            }
            Err(ChvError::NotFound { .. }) => {
                // #1249 review: an absent runtime VM is already stopped; clear
                // any cached Running evidence so NMI cannot authorize against it.
                self.record_observed(vm_id, "stopped").await;
                Ok(LeasePauseOutcome::AlreadyStopped)
            }
            Err(error) => {
                self.record_observed(vm_id, "failed").await;
                Err(error)
            }
        }
    }

    async fn stop_for_lease_loss(&self, vm_id: &str) -> Result<(), ChvError> {
        let _lifecycle_guard = self.vm_lifecycle_locks.lock(vm_id).await;
        match self
            .vm_runtime
            .stop_vm(vm_id, true, Some("lease-unfenced"))
            .await
        {
            Ok(()) => {
                self.record_observed(vm_id, "stopped").await;
                Ok(())
            }
            Err(ChvError::NotFound { .. }) => {
                // #1249 review: record the absent VM as stopped rather than
                // leaving stale cached Running evidence for the NMI gate.
                self.record_observed(vm_id, "stopped").await;
                Ok(())
            }
            Err(error) => {
                self.record_observed(vm_id, "failed").await;
                Err(error)
            }
        }
    }
}

/// [`LeaseVmPauser`] for compositions that hold the raw hypervisor adapter
/// instead of a [`VmRuntime`] (core-native).
///
/// The adapter's `vm_info` is the only state source: only a `Running` guest
/// executes and needs a pause. A paused/stopped/created VM, or a VM that is
/// absent (`NotFound`), is already not running and is a no-op.
pub struct AdapterLeasePauser {
    adapter: Arc<dyn HypervisorAdapter>,
}

impl AdapterLeasePauser {
    pub fn new(adapter: Arc<dyn HypervisorAdapter>) -> Self {
        Self { adapter }
    }
}

#[async_trait]
impl LeaseVmPauser for AdapterLeasePauser {
    async fn pause_for_lease_loss(&self, vm_id: &str) -> Result<LeasePauseOutcome, ChvError> {
        match self.adapter.vm_info(vm_id).await {
            Ok(info) if info.state == "Running" => {
                self.adapter.pause_vm(vm_id, None).await?;
                Ok(LeasePauseOutcome::Paused)
            }
            Ok(info) if info.state == "Paused" => Ok(LeasePauseOutcome::AlreadyPaused),
            Ok(_) => Ok(LeasePauseOutcome::AlreadyStopped),
            Err(ChvError::NotFound { .. }) => Ok(LeasePauseOutcome::AlreadyStopped),
            Err(error) => Err(error),
        }
    }

    async fn stop_for_lease_loss(&self, vm_id: &str) -> Result<(), ChvError> {
        // D-CL1 rule 3 hard-stop fallback, not a user stop: force-stop the
        // local VMM under the distinct `lease-unfenced` operation id. It does
        // not detach/close/release the lease; an absent VM is already stopped
        // and counts as success.
        match self
            .adapter
            .stop_vm(vm_id, true, Some("lease-unfenced"))
            .await
        {
            Ok(()) => Ok(()),
            Err(ChvError::NotFound { .. }) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

/// Per-volume renewal bookkeeping. The map is keyed by volume id. Enforcement
/// progress lives in [`EnforcementBook`] so the async worker can update it
/// without racing the tick's renewal-state write-back.
#[derive(Debug, Default, Clone)]
struct VolumeRenewalState {
    /// Epoch this state belongs to. A new grant/epoch resets the episode so a
    /// lost old lease never suppresses renewal of newly acquired authority.
    lease_epoch: u64,
    /// First failed renewal since the last success; drives `t_self_pause`.
    first_failure_unix_ms: Option<i64>,
    /// Definitive loss observed: stop renewing this volume, keep the hint.
    /// Enforcement is still retried for unattested/unfenced VMs.
    lost: bool,
}

/// What one deterministic tick did. Tests drive [`VolumeLeaseRenewer::tick`]
/// with an explicit `now`; production passes [`chv_common::now_unix_ms`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RenewalTickReport {
    /// Volumes renewed successfully.
    pub renewed: usize,
    /// Volumes whose renewal failed but may still be retried.
    pub failed: usize,
    /// Volumes that lost authority definitively.
    pub lost: Vec<String>,
    /// Volumes skipped because a definitive loss was already recorded.
    pub skipped_lost: usize,
    /// Orphaned cached leases (no live open) released instead of renewed.
    pub released_orphaned: usize,
    /// Orphaned cached leases whose release failed; retried next tick.
    pub release_failed: usize,
    /// Volumes for which this tick handed an enforcement job to the worker.
    /// The pause/stop/report ladder itself runs asynchronously.
    pub enforcement_dispatched: Vec<String>,
    /// Renewal results discarded because the cached epoch changed while the
    /// RPC was in flight (a release + new grant superseded this result).
    pub stale_discarded: usize,
    /// E09: prepared handoff tickets promoted to write grants this tick.
    pub promoted: usize,
    /// E09: prepared handoff tickets that stayed prepared (not activated yet,
    /// or a retryable transport error). Never an enforcement episode.
    pub promotion_deferred: usize,
}

impl RenewalTickReport {
    /// Fold one volume's independent result into the tick aggregate.
    fn merge(&mut self, other: RenewalTickReport) {
        self.renewed += other.renewed;
        self.failed += other.failed;
        self.lost.extend(other.lost);
        self.skipped_lost += other.skipped_lost;
        self.released_orphaned += other.released_orphaned;
        self.release_failed += other.release_failed;
        self.enforcement_dispatched
            .extend(other.enforcement_dispatched);
        self.stale_discarded += other.stale_discarded;
        self.promoted += other.promoted;
        self.promotion_deferred += other.promotion_deferred;
    }
}

/// One enforcement request. The worker re-validates the epoch before touching
/// any VM, so a job queued behind another volume's ladder cannot act under a
/// stale grant.
#[derive(Debug, Clone)]
struct EnforcementJob {
    volume_id: String,
    epoch: u64,
    reason: &'static str,
    token: u64,
}

/// Per-volume enforcement progress for the current epoch.
///
/// `in_flight` serializes jobs for one volume: a new epoch never runs a second
/// job while the old epoch's ladder is still unwinding. `clear_when_idle` lets
/// a successful renewal clear the episode only after that job finishes, so the
/// job is never clobbered mid-flight.
#[derive(Debug, Default)]
struct VolumeEnforcement {
    epoch: u64,
    /// VMs confirmed paused/stopped in this episode.
    confirmed_vms: HashSet<String>,
    /// VMs where neither pause nor stop was confirmed; retried next tick.
    unfenced_vms: HashSet<String>,
    /// Token of the job currently running for this volume, if any.
    in_flight: Option<u64>,
    /// A renewal succeeded while a job was in flight; clear the per-VM sets
    /// when that job finishes.
    clear_when_idle: bool,
    next_token: u64,
}

#[derive(Debug, Default)]
struct EnforcementBook {
    volumes: HashMap<String, VolumeEnforcement>,
}

impl EnforcementBook {
    /// Return the state for `(volume, epoch)`, resetting the per-VM sets on an
    /// epoch change. The in-flight token is preserved: the old epoch's job may
    /// still be unwinding, and a second job must never pause/stop a VM
    /// concurrently.
    fn state_for(&mut self, volume_id: &str, epoch: u64) -> &mut VolumeEnforcement {
        let state = self.volumes.entry(volume_id.to_string()).or_default();
        if state.epoch != epoch {
            let next_token = state.next_token;
            let in_flight = state.in_flight;
            *state = VolumeEnforcement {
                epoch,
                in_flight,
                next_token,
                ..VolumeEnforcement::default()
            };
        }
        state
    }

    fn confirmed(&self, volume_id: &str, epoch: u64, vm_id: &str) -> bool {
        self.volumes
            .get(volume_id)
            .is_some_and(|state| state.epoch == epoch && state.confirmed_vms.contains(vm_id))
    }

    fn mark_confirmed(&mut self, volume_id: &str, epoch: u64, vm_id: &str) {
        let Some(state) = self.volumes.get_mut(volume_id) else {
            return;
        };
        if state.epoch != epoch {
            return;
        }
        state.unfenced_vms.remove(vm_id);
        state.confirmed_vms.insert(vm_id.to_string());
    }

    fn mark_unfenced(&mut self, volume_id: &str, epoch: u64, vm_id: &str) {
        let Some(state) = self.volumes.get_mut(volume_id) else {
            return;
        };
        if state.epoch != epoch {
            return;
        }
        state.unfenced_vms.insert(vm_id.to_string());
    }

    fn episode_succeeded(&mut self, volume_id: &str, epoch: u64) {
        let Some(state) = self.volumes.get_mut(volume_id) else {
            return;
        };
        if state.epoch != epoch {
            return;
        }
        if state.in_flight.is_some() {
            state.clear_when_idle = true;
        } else {
            state.confirmed_vms.clear();
            state.unfenced_vms.clear();
        }
    }

    fn finish_job(&mut self, volume_id: &str, token: u64) {
        let Some(state) = self.volumes.get_mut(volume_id) else {
            return;
        };
        if state.in_flight != Some(token) {
            return;
        }
        state.in_flight = None;
        if state.clear_when_idle {
            state.confirmed_vms.clear();
            state.unfenced_vms.clear();
            state.clear_when_idle = false;
        }
    }
}

fn lock_book(book: &StdMutex<EnforcementBook>) -> std::sync::MutexGuard<'_, EnforcementBook> {
    book.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Dispatches enforcement jobs to the dedicated worker. Dropping the renewer
/// aborts the worker (and, through its `JoinSet`, any in-flight job).
struct LeaseEnforcer {
    sender: mpsc::UnboundedSender<EnforcementJob>,
    book: Arc<StdMutex<EnforcementBook>>,
    worker: tokio::task::JoinHandle<()>,
}

impl LeaseEnforcer {
    fn new(manager: VolumeLeaseManager, pauser: Arc<dyn LeaseVmPauser>) -> Self {
        let book = Arc::new(StdMutex::new(EnforcementBook::default()));
        let (sender, worker) = spawn_enforcement_worker(manager, pauser, book.clone());
        Self {
            sender,
            book,
            worker,
        }
    }

    /// Hand one enforcement job to the worker if this volume has no job in
    /// flight. Returns whether a job was dispatched.
    fn dispatch(&self, volume_id: &str, epoch: u64, reason: &'static str) -> bool {
        let token = {
            let mut book = lock_book(&self.book);
            let state = book.state_for(volume_id, epoch);
            if state.in_flight.is_some() {
                return false;
            }
            state.next_token += 1;
            let token = state.next_token;
            state.in_flight = Some(token);
            token
        };
        if self
            .sender
            .send(EnforcementJob {
                volume_id: volume_id.to_string(),
                epoch,
                reason,
                token,
            })
            .is_err()
        {
            lock_book(&self.book).finish_job(volume_id, token);
            tracing::error!(
                volume_id,
                epoch,
                "volume lease enforcement worker is gone; could not dispatch"
            );
            return false;
        }
        true
    }

    fn episode_succeeded(&self, volume_id: &str, epoch: u64) {
        lock_book(&self.book).episode_succeeded(volume_id, epoch);
    }
}

impl Drop for LeaseEnforcer {
    fn drop(&mut self) {
        // Ties the enforcement worker's lifetime to the renewal supervisor's
        // renewer. A dropped supervisor cannot leave the worker running.
        self.worker.abort();
    }
}

/// Aborts the enforcement worker when the renewal supervisor task is dropped
/// or aborted. A tick child spawned by the supervisor holds a clone of the
/// renewer `Arc`, so the renewer's own `Drop` may run only after that child
/// finishes; this guard lives in the supervisor task itself, so an external
/// abort stops enforcement immediately even mid-tick.
struct EnforcementWorkerAbort(tokio::task::AbortHandle);

impl Drop for EnforcementWorkerAbort {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct EnforcementJobGuard {
    book: Arc<StdMutex<EnforcementBook>>,
    volume_id: String,
    token: u64,
}

impl Drop for EnforcementJobGuard {
    fn drop(&mut self) {
        // Runs on normal completion, panic unwind, and task abort, so a
        // panicked/aborted job can never leave a volume permanently in flight.
        lock_book(&self.book).finish_job(&self.volume_id, self.token);
    }
}

/// Spawn the supervised enforcement worker. The worker owns a `JoinSet` so one
/// volume's 10 s + 10 s ladder never blocks another volume's job, and a panic
/// is observed without ending the supervisor.
fn spawn_enforcement_worker(
    manager: VolumeLeaseManager,
    pauser: Arc<dyn LeaseVmPauser>,
    book: Arc<StdMutex<EnforcementBook>>,
) -> (
    mpsc::UnboundedSender<EnforcementJob>,
    tokio::task::JoinHandle<()>,
) {
    let (sender, mut receiver) = mpsc::unbounded_channel::<EnforcementJob>();
    let worker = tokio::spawn(async move {
        let mut jobs = JoinSet::new();
        loop {
            tokio::select! {
                maybe_job = receiver.recv() => match maybe_job {
                    Some(job) => {
                        jobs.spawn(run_enforcement_job(
                            manager.clone(),
                            pauser.clone(),
                            book.clone(),
                            job,
                        ));
                    }
                    None => break,
                },
                joined = jobs.join_next(), if !jobs.is_empty() => {
                    if let Some(Err(error)) = joined {
                        if error.is_panic() {
                            tracing::error!(
                                error = %error,
                                "volume lease enforcement job panicked; supervisor continues"
                            );
                        } else {
                            tracing::warn!(
                                error = %error,
                                "volume lease enforcement job was cancelled; supervisor continues"
                            );
                        }
                    }
                }
            }
        }
        jobs.shutdown().await;
    });
    (sender, worker)
}

/// A job only acts while the cached hint still names its epoch as writable
/// authority and this process still has a confirmed live open at that epoch.
/// A release followed by a newer grant, a handed-off source hint, or a
/// prepared destination ticket during the await invalidates the job instead
/// of pausing a VM under authority this node no longer holds.
async fn enforcement_epoch_is_current(manager: &VolumeLeaseManager, job: &EnforcementJob) -> bool {
    manager.cached_write_epoch(&job.volume_id).await == Some(job.epoch)
        && manager.current_open_epoch(&job.volume_id) == Some(job.epoch)
}

async fn run_enforcement_job(
    manager: VolumeLeaseManager,
    pauser: Arc<dyn LeaseVmPauser>,
    book: Arc<StdMutex<EnforcementBook>>,
    job: EnforcementJob,
) {
    let _guard = EnforcementJobGuard {
        book: book.clone(),
        volume_id: job.volume_id.clone(),
        token: job.token,
    };
    if !enforcement_epoch_is_current(&manager, &job).await {
        tracing::debug!(
            volume_id = %job.volume_id,
            epoch = job.epoch,
            reason = job.reason,
            "discarding enforcement job: the volume epoch changed before it started"
        );
        return;
    }
    let vms = manager.attached_vms(&job.volume_id).await;
    // Collect every fence this batch produced and persist them in one cache
    // save after the loop, never per VM.
    let mut fences: Vec<(String, crate::cache::LeaseFenceAction)> = Vec::new();
    for vm_id in vms {
        if lock_book(&book).confirmed(&job.volume_id, job.epoch, &vm_id) {
            continue;
        }
        // Re-check immediately before touching each VM: the epoch can change
        // while this job waits behind another VM's pause/stop ladder.
        if !enforcement_epoch_is_current(&manager, &job).await {
            tracing::debug!(
                volume_id = %job.volume_id,
                epoch = job.epoch,
                vm = %vm_id,
                "discarding enforcement action: the volume epoch changed while the job was running"
            );
            break;
        }
        if let Some(action) = enforce_one_vm(&manager, &pauser, &book, &job, &vm_id).await {
            fences.push((vm_id, action));
        }
    }
    manager
        .record_lease_fences(&job.volume_id, job.epoch, &fences)
        .await;
}

/// Enforce one VM and report what the durable fence must record, or `None`
/// when the epoch changed and the action must not be recorded.
async fn enforce_one_vm(
    manager: &VolumeLeaseManager,
    pauser: &Arc<dyn LeaseVmPauser>,
    book: &Arc<StdMutex<EnforcementBook>>,
    job: &EnforcementJob,
    vm_id: &str,
) -> Option<crate::cache::LeaseFenceAction> {
    let pause = tokio::time::timeout(
        LEASE_PAUSE_CONFIRM_TIMEOUT,
        pauser.pause_for_lease_loss(vm_id),
    )
    .await;
    match pause {
        Ok(Ok(LeasePauseOutcome::Paused)) => {
            lock_book(book).mark_confirmed(&job.volume_id, job.epoch, vm_id);
            tracing::warn!(
                volume_id = %job.volume_id,
                epoch = job.epoch,
                vm = %vm_id,
                reason = job.reason,
                "{} paused vm {vm_id} on volume {} at epoch {} after lease enforcement ({})",
                NFS_LEASE_SELF_PAUSED_MARKER,
                job.volume_id,
                job.epoch,
                job.reason
            );
            Some(crate::cache::LeaseFenceAction::Paused)
        }
        Ok(Ok(LeasePauseOutcome::AlreadyPaused)) => {
            lock_book(book).mark_confirmed(&job.volume_id, job.epoch, vm_id);
            tracing::warn!(
                volume_id = %job.volume_id,
                epoch = job.epoch,
                vm = %vm_id,
                reason = job.reason,
                "{} vm {vm_id} on volume {} at epoch {} was already paused ({}); no action",
                NFS_LEASE_SELF_PAUSED_MARKER,
                job.volume_id,
                job.epoch,
                job.reason
            );
            Some(crate::cache::LeaseFenceAction::Paused)
        }
        Ok(Ok(LeasePauseOutcome::AlreadyStopped)) => {
            lock_book(book).mark_confirmed(&job.volume_id, job.epoch, vm_id);
            tracing::warn!(
                volume_id = %job.volume_id,
                epoch = job.epoch,
                vm = %vm_id,
                reason = job.reason,
                "{} vm {vm_id} on volume {} at epoch {} was already stopped/absent ({}); no action",
                NFS_LEASE_SELF_PAUSED_MARKER,
                job.volume_id,
                job.epoch,
                job.reason
            );
            Some(crate::cache::LeaseFenceAction::Stopped)
        }
        Ok(Err(error)) => {
            // Operators keep the full runtime error; only the reason sent to
            // the control plane is bounded (D-CL1 rule 3 must stay fail-closed).
            tracing::error!(
                volume_id = %job.volume_id,
                epoch = job.epoch,
                vm = %vm_id,
                reason = job.reason,
                error = %error,
                "failed to pause vm {vm_id} on volume {} at epoch {}; full error preserved here, the write_unfenced reason will be bounded; trying the D-CL1 hard stop fallback",
                job.volume_id,
                job.epoch
            );
            let pause_detail = format!("pause failed: {}", bounded_enforcement_error(&error));
            stop_after_unconfirmed_pause(manager, pauser, book, job, vm_id, &pause_detail).await
        }
        Err(_) => {
            tracing::warn!(
                volume_id = %job.volume_id,
                epoch = job.epoch,
                vm = %vm_id,
                reason = job.reason,
                timeout_ms = LEASE_PAUSE_CONFIRM_TIMEOUT.as_millis() as u64,
                "pause of vm {vm_id} on volume {} at epoch {} was not confirmed; trying the D-CL1 hard stop fallback",
                job.volume_id,
                job.epoch
            );
            stop_after_unconfirmed_pause(
                manager,
                pauser,
                book,
                job,
                vm_id,
                "pause was not confirmed within 10 s",
            )
            .await
        }
    }
}

async fn stop_after_unconfirmed_pause(
    manager: &VolumeLeaseManager,
    pauser: &Arc<dyn LeaseVmPauser>,
    book: &Arc<StdMutex<EnforcementBook>>,
    job: &EnforcementJob,
    vm_id: &str,
    pause_detail: &str,
) -> Option<crate::cache::LeaseFenceAction> {
    if !enforcement_epoch_is_current(manager, job).await {
        return None;
    }
    let stop = tokio::time::timeout(
        LEASE_STOP_CONFIRM_TIMEOUT,
        pauser.stop_for_lease_loss(vm_id),
    )
    .await;
    match stop {
        Ok(Ok(())) => {
            lock_book(book).mark_confirmed(&job.volume_id, job.epoch, vm_id);
            tracing::warn!(
                volume_id = %job.volume_id,
                epoch = job.epoch,
                vm = %vm_id,
                reason = job.reason,
                detail = pause_detail,
                "{} stopped vm {vm_id} on volume {} at epoch {} after pause was not confirmed (D-CL1 hard-stop fallback, not a user stop)",
                NFS_LEASE_SELF_PAUSED_MARKER,
                job.volume_id,
                job.epoch
            );
            Some(crate::cache::LeaseFenceAction::Stopped)
        }
        Ok(Err(error)) => {
            // Full stop error at error level: the reported reason is bounded,
            // but operators must not lose the detail.
            tracing::error!(
                volume_id = %job.volume_id,
                epoch = job.epoch,
                vm = %vm_id,
                reason = job.reason,
                pause_detail,
                error = %error,
                "failed to stop vm {vm_id} on volume {} at epoch {} after an unconfirmed pause; full error preserved here, the write_unfenced reason will be bounded",
                job.volume_id,
                job.epoch
            );
            let detail = write_unfenced_reason(pause_detail, &error.to_string());
            report_unfenced(manager, book, job, vm_id, &detail).await
        }
        Err(_) => {
            report_unfenced(
                manager,
                book,
                job,
                vm_id,
                &format!(
                    "{pause_detail}; stop was not confirmed within {} s",
                    LEASE_STOP_CONFIRM_TIMEOUT.as_secs()
                ),
            )
            .await
        }
    }
}

async fn report_unfenced(
    manager: &VolumeLeaseManager,
    book: &Arc<StdMutex<EnforcementBook>>,
    job: &EnforcementJob,
    vm_id: &str,
    detail: &str,
) -> Option<crate::cache::LeaseFenceAction> {
    // The epoch may have changed while the stop was awaited. The new epoch
    // owns its own state; reporting the old one would be stale.
    if !enforcement_epoch_is_current(manager, job).await {
        return None;
    }
    // Final local guard: the composed detail is already bounded per stage, but
    // the report must never exceed the control-plane limit.
    let detail = bound_violation_reason(detail, VIOLATION_REASON_MAX_BYTES);
    lock_book(book).mark_unfenced(&job.volume_id, job.epoch, vm_id);
    tracing::warn!(
        volume_id = %job.volume_id,
        epoch = job.epoch,
        vm = %vm_id,
        reason = job.reason,
        detail,
        marker = NFS_WRITE_UNFENCED_MARKER,
        "{} vm {vm_id} on volume {} at epoch {} could neither be paused nor stopped ({detail}); reporting write_unfenced",
        NFS_WRITE_UNFENCED_MARKER,
        job.volume_id,
        job.epoch
    );
    let reported = manager
        .report_write_unfenced(&job.volume_id, job.epoch, &detail)
        .await;
    if !reported {
        // The CP is unreachable. Keep the VM in `unfenced_vms`: the next tick
        // retries the ladder and the idempotent report.
        tracing::warn!(
            volume_id = %job.volume_id,
            epoch = job.epoch,
            vm = %vm_id,
            marker = NFS_WRITE_UNFENCED_MARKER,
            "{} write_unfenced report delivery failed; vm {vm_id} stays unfenced and is retried on the next tick",
            NFS_WRITE_UNFENCED_MARKER
        );
    }
    Some(crate::cache::LeaseFenceAction::Unfenced)
}

/// The renewal worker's state: the lease manager plus a local pause surface.
pub struct VolumeLeaseRenewer {
    manager: VolumeLeaseManager,
    state: HashMap<String, VolumeRenewalState>,
    enforcer: LeaseEnforcer,
}

impl VolumeLeaseRenewer {
    pub fn new(manager: VolumeLeaseManager, pauser: Arc<dyn LeaseVmPauser>) -> Self {
        let enforcer = LeaseEnforcer::new(manager.clone(), pauser);
        Self {
            manager,
            state: HashMap::new(),
            enforcer,
        }
    }

    /// Renew every cached `nfs` lease once. `now_unix_ms` is passed in so tests
    /// can advance time without sleeping.
    ///
    /// Volumes renew concurrently and each one has its own deadline. A single
    /// blackholed RPC therefore cannot consume the whole batch budget and
    /// starve the volumes that follow it in cache order (E07 review F2): every
    /// volume reaches its state writeback and its `t_self_pause` decision in
    /// the same tick. Enforcement is still handed to the dedicated worker and
    /// never awaited here.
    pub async fn tick(&mut self, now_unix_ms: i64) -> RenewalTickReport {
        let mut prepared = Vec::new();
        let mut prepared_tickets = Vec::new();
        let mut pending_prepared_releases = Vec::new();
        for (volume_id, hint) in self.manager.cached_leases().await {
            // Only class `nfs` opens ever acquire a hint. Guard anyway so a
            // corrupted/hand-written cache can never make this loop touch a
            // local/lvm/ceph/iscsi volume.
            if hint.backend_class != "nfs" {
                continue;
            }
            // E09 (spec §5.6 item 4): a prepared handoff ticket is inert. It
            // never renews and never counts as a failure episode, so it can
            // never reach the pause → stop → write_unfenced ladder. It is
            // promoted instead, and only while a local standby open exists.
            if hint.is_prepared() {
                if self.manager.has_prepared_open(&volume_id) {
                    prepared_tickets.push((volume_id, hint.epoch));
                } else if self
                    .manager
                    .has_pending_prepared_release(&volume_id, hint.epoch)
                {
                    pending_prepared_releases.push((volume_id, hint.epoch));
                }
                continue;
            }
            // E09: the source has successfully handed the volume off. Its
            // cached row at E is expected to be stale now; renewing it would
            // fail and enforcement must not act on a transfer that is
            // proceeding correctly. The hint is removed by the cleanup path.
            if hint.handed_off {
                tracing::debug!(
                    volume_id,
                    epoch = hint.epoch,
                    "skipping renewal and enforcement for a handed-off volume lease hint"
                );
                continue;
            }
            // Snapshot the state. A different grant (release then re-acquire)
            // is a new enforcement episode; never carry "lost" across epochs.
            let mut state = self.state.get(&volume_id).cloned().unwrap_or_default();
            if state.lease_epoch != hint.epoch {
                state = VolumeRenewalState {
                    lease_epoch: hint.epoch,
                    ..VolumeRenewalState::default()
                };
            }
            prepared.push((volume_id, hint, state));
        }

        let manager = &self.manager;
        let enforcer = &self.enforcer;
        let mut report = RenewalTickReport::default();

        // E09 promotion pass: retry `AcquireVolumeLease(write)` for every
        // prepared ticket with a local standby open. The CP answers
        // `NFS_LEASE_HELD` until it activates the destination, so this is
        // expected and never an enforcement input. It runs with the same
        // per-volume deadline as renewal and never blocks the other volumes.
        let promotions = futures_util::future::join_all(prepared_tickets.into_iter().map(
            |(volume_id, epoch)| async move {
                let mut delta = RenewalTickReport::default();
                let attempt = manager.promote_prepared(&volume_id);
                match tokio::time::timeout(LEASE_VOLUME_STEP_TIMEOUT, attempt).await {
                    Ok(Ok(crate::volume_lease_client::Promotion::Promoted)) => {
                        delta.promoted += 1;
                        tracing::info!(
                            volume_id,
                            epoch,
                            "prepared handoff ticket promoted to a write grant"
                        );
                    }
                    Ok(Ok(crate::volume_lease_client::Promotion::StillPrepared)) => {
                        delta.promotion_deferred += 1;
                        tracing::debug!(
                            volume_id,
                            epoch,
                            "prepared handoff ticket not activated yet; deferring promotion"
                        );
                    }
                    Ok(Err(error)) => {
                        delta.promotion_deferred += 1;
                        tracing::warn!(
                            volume_id,
                            epoch,
                            error = %error,
                            "prepared handoff promotion attempt failed; retrying next tick (never enforcing)"
                        );
                    }
                    Err(_) => {
                        delta.promotion_deferred += 1;
                        tracing::warn!(
                            volume_id,
                            epoch,
                            timeout_ms = LEASE_VOLUME_STEP_TIMEOUT.as_millis() as u64,
                            "prepared handoff promotion exceeded its deadline; retrying next tick (never enforcing)"
                        );
                    }
                }
                delta
            },
        ))
        .await;
        for delta in promotions {
            report.merge(delta);
        }

        // Retry releasing prepared tickets left behind by a failed hint
        // persist whose immediate rollback release also failed. This never
        // touches a ticket with a live standby open and never renews/promotes
        // it; only the orphaned ticket is released.
        let prepared_release_results = futures_util::future::join_all(
            pending_prepared_releases.into_iter().map(|(volume_id, epoch)| async move {
                let mut delta = RenewalTickReport::default();
                let attempt = manager.release_pending_prepared_ticket(
                    &volume_id,
                    epoch,
                    REASON_PENDING_RELEASE_RETRY,
                );
                match tokio::time::timeout(LEASE_VOLUME_STEP_TIMEOUT, attempt).await {
                    Ok(Ok(true)) => {
                        delta.released_orphaned += 1;
                        tracing::info!(
                            volume_id,
                            epoch,
                            "released a prepared handoff ticket left by a failed hint persist"
                        );
                    }
                    Ok(Ok(false)) => {}
                    Ok(Err(error)) => {
                        delta.release_failed += 1;
                        tracing::warn!(
                            volume_id,
                            epoch,
                            error = %error,
                            "failed to release a prepared handoff ticket left by a failed hint persist; retrying next tick"
                        );
                    }
                    Err(_) => {
                        delta.release_failed += 1;
                        tracing::warn!(
                            volume_id,
                            epoch,
                            timeout_ms = LEASE_VOLUME_STEP_TIMEOUT.as_millis() as u64,
                            "releasing a prepared handoff ticket exceeded its deadline; retrying next tick"
                        );
                    }
                }
                delta
            }),
        )
        .await;
        for delta in prepared_release_results {
            report.merge(delta);
        }

        let results = futures_util::future::join_all(prepared.into_iter().map(
            |(volume_id, hint, state)| async move {
                // Cloned so the timeout arm still owns the episode snapshot.
                let timeout_state = state.clone();
                let step =
                    renew_one_volume(manager, enforcer, &volume_id, &hint, state, now_unix_ms);
                match tokio::time::timeout(LEASE_VOLUME_STEP_TIMEOUT, step).await {
                    Ok(outcome) => outcome,
                    Err(_) => {
                        // The step's own RPC deadline is shorter than this, so
                        // this is a genuine wedge. Commit the failure episode
                        // instead of dropping it: the next tick must still see
                        // the volume and run the D-CL1 rule 3 ladder.
                        let current_epoch = manager.cached_write_epoch(&volume_id).await;
                        if current_epoch != Some(hint.epoch) {
                            let mut report = RenewalTickReport::default();
                            report.stale_discarded += 1;
                            return (volume_id, None, report);
                        }
                        let mut state = timeout_state;
                        let first = *state.first_failure_unix_ms.get_or_insert(now_unix_ms);
                        let mut report = RenewalTickReport::default();
                        report.failed += 1;
                        tracing::warn!(
                            volume_id,
                            epoch = hint.epoch,
                            first_failure_unix_ms = first,
                            timeout_ms = LEASE_VOLUME_STEP_TIMEOUT.as_millis() as u64,
                            "volume lease renewal step exceeded its deadline; recording the failure episode and continuing with the other volumes"
                        );
                        if now_unix_ms.saturating_sub(first) >= LEASE_TTL_MS {
                            dispatch_enforcement(
                                enforcer,
                                &volume_id,
                                hint.epoch,
                                "renewal_failed",
                                &mut report,
                            );
                        }
                        (volume_id, Some(state), report)
                    }
                }
            },
        ))
        .await;

        for (volume_id, state, delta) in results {
            report.merge(delta);
            match state {
                Some(state) => {
                    self.state.insert(volume_id, state);
                }
                None => {
                    self.state.remove(&volume_id);
                }
            }
        }
        report.lost.sort();
        report.enforcement_dispatched.sort();
        report
    }
}

/// Renew one volume and return its updated state plus this volume's share of
/// the tick report. Runs as an independent future so a slow volume cannot delay
/// another volume's state writeback.
async fn renew_one_volume(
    manager: &VolumeLeaseManager,
    enforcer: &LeaseEnforcer,
    volume_id: &str,
    hint: &LeaseRecordHint,
    mut state: VolumeRenewalState,
    now_unix_ms: i64,
) -> (String, Option<VolumeRenewalState>, RenewalTickReport) {
    let mut report = RenewalTickReport::default();

    // A cached hint whose live opens reached zero is unresolved authority left
    // by a confirmed close whose CP release failed. Renewing it would keep a
    // dead lease alive and block another node, so retry the release instead.
    // This is idempotent and epoch-checked; a failure is retried on the next
    // tick and never falls back to renewal.
    match manager
        .release_if_orphaned(volume_id, REASON_PENDING_RELEASE_RETRY)
        .await
    {
        Ok(false) => {}
        Ok(true) => {
            report.released_orphaned += 1;
            tracing::info!(
                volume_id,
                epoch = hint.epoch,
                "released a class nfs volume lease with no live open instead of renewing it"
            );
            return (volume_id.to_string(), None, report);
        }
        Err(error) => {
            report.release_failed += 1;
            tracing::warn!(
                volume_id,
                epoch = hint.epoch,
                error = %error,
                "class nfs volume lease has no live open and its release failed; not renewing it"
            );
            return (volume_id.to_string(), None, report);
        }
    }

    if state.lost {
        report.skipped_lost += 1;
        // Do not renew a definitively lost lease, but keep retrying enforcement
        // for VMs that are not confirmed fenced (for example a failed
        // write_unfenced report). Confirmed VMs are skipped by the worker.
        dispatch_enforcement(
            enforcer,
            volume_id,
            hint.epoch,
            "authority_lost",
            &mut report,
        );
        return (volume_id.to_string(), Some(state), report);
    }

    let renewal = manager.renew(volume_id, hint.epoch).await;
    // Finding 5: the grant may have been released and a new epoch granted
    // while the RPC was in flight. Never write lost/episode state or pause
    // under the old epoch; the new epoch owns it.
    let current_epoch = manager.cached_write_epoch(volume_id).await;
    if current_epoch != Some(hint.epoch) {
        report.stale_discarded += 1;
        tracing::info!(
            volume_id,
            epoch = hint.epoch,
            current_epoch = ?current_epoch,
            "discarded a stale volume lease renewal result; the volume epoch changed during the RPC"
        );
        return (volume_id.to_string(), None, report);
    }
    match renewal {
        Ok(lease) => {
            state.first_failure_unix_ms = None;
            enforcer.episode_succeeded(volume_id, hint.epoch);
            report.renewed += 1;
            tracing::debug!(
                volume_id,
                epoch = hint.epoch,
                expires_unix_ms = lease.expires_unix_ms,
                "class nfs volume lease renewed"
            );
        }
        Err(error) if is_definitive_lease_loss(&error) => {
            state.first_failure_unix_ms = None;
            state.lost = true;
            report.lost.push(volume_id.to_string());
            tracing::warn!(
                volume_id,
                epoch = hint.epoch,
                error = %error,
                "volume lease authority lost; not renewing or releasing it"
            );
            dispatch_enforcement(
                enforcer,
                volume_id,
                hint.epoch,
                "authority_lost",
                &mut report,
            );
        }
        Err(error) => {
            let first = *state.first_failure_unix_ms.get_or_insert(now_unix_ms);
            report.failed += 1;
            tracing::debug!(
                volume_id,
                epoch = hint.epoch,
                first_failure_unix_ms = first,
                error = %error,
                "volume lease renewal failed; retrying (authority not proven lost)"
            );
            if now_unix_ms.saturating_sub(first) >= LEASE_TTL_MS {
                dispatch_enforcement(
                    enforcer,
                    volume_id,
                    hint.epoch,
                    "renewal_failed",
                    &mut report,
                );
            }
        }
    }
    (volume_id.to_string(), Some(state), report)
}

fn dispatch_enforcement(
    enforcer: &LeaseEnforcer,
    volume_id: &str,
    epoch: u64,
    reason: &'static str,
    report: &mut RenewalTickReport,
) {
    if enforcer.dispatch(volume_id, epoch, reason) {
        report.enforcement_dispatched.push(volume_id.to_string());
    }
}

/// Spawn the supervised renewal worker. Gated by the caller on the lease
/// surface being configured.
///
/// Each tick runs in a child task so a panic is observed and logged without
/// ending the supervisor; a hung tick is aborted after [`LEASE_TICK_TIMEOUT`].
/// Neither a per-volume failure nor a worker panic can take the agent down.
pub fn spawn_volume_lease_renewal(
    manager: VolumeLeaseManager,
    pauser: Arc<dyn LeaseVmPauser>,
) -> tokio::task::JoinHandle<()> {
    spawn_volume_lease_renewal_with_clock(manager, pauser, chv_common::now_unix_ms)
}

/// Clock-injected form of [`spawn_volume_lease_renewal`]; production passes
/// [`chv_common::now_unix_ms`]. Tests use a paused Tokio clock plus a
/// controllable wall clock so the `t_self_pause` threshold can be crossed
/// without waiting real seconds.
fn spawn_volume_lease_renewal_with_clock<F>(
    manager: VolumeLeaseManager,
    pauser: Arc<dyn LeaseVmPauser>,
    now_unix_ms: F,
) -> tokio::task::JoinHandle<()>
where
    F: Fn() -> i64 + Send + 'static,
{
    let renewer = VolumeLeaseRenewer::new(manager, pauser);
    let enforcement_abort = renewer.enforcer.worker.abort_handle();
    let renewer = Arc::new(Mutex::new(renewer));
    tokio::spawn(async move {
        let _enforcement_worker = EnforcementWorkerAbort(enforcement_abort);
        let mut interval = tokio::time::interval(LEASE_RENEW_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tracing::info!(
            ttl_ms = LEASE_TTL_MS,
            interval_ms = LEASE_RENEW_INTERVAL.as_millis() as u64,
            "class nfs volume lease renewal worker started"
        );
        loop {
            interval.tick().await;
            let now = now_unix_ms();
            let renewer = renewer.clone();
            let mut tick = tokio::spawn(async move { renewer.lock().await.tick(now).await });
            match tokio::time::timeout(LEASE_TICK_TIMEOUT, &mut tick).await {
                Ok(Ok(_report)) => {}
                Ok(Err(join_error)) => {
                    if join_error.is_panic() {
                        tracing::error!(
                            error = %join_error,
                            "volume lease renewal tick panicked; supervisor continues"
                        );
                    } else {
                        tracing::warn!(
                            error = %join_error,
                            "volume lease renewal tick was cancelled; supervisor continues"
                        );
                    }
                }
                Err(_) => {
                    tick.abort();
                    let _ = tick.await;
                    tracing::error!(
                        timeout_ms = LEASE_TICK_TIMEOUT.as_millis() as u64,
                        "volume lease renewal tick hung and was aborted; supervisor continues"
                    );
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashSet, VecDeque};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex as StdMutex;

    use control_plane_node_api::control_plane_node_api as proto;

    use crate::cache::{LeaseFenceAction, LeaseRecordHint, NodeCache};
    use crate::volume_lease_client::{LeaseWitnessReleaser, Promotion, VolumeLeaseAuthority};

    #[derive(Clone, Debug)]
    enum RenewOutcome {
        Ok(i64),
        Unavailable,
        Code(&'static str),
        /// Never completes; used to model a hung RPC/tick that the supervisor
        /// aborts after `LEASE_TICK_TIMEOUT`.
        Hang,
        /// Blocks on the authority's gate, then applies the inner outcome.
        /// Used to hold a renewal for epoch E in flight while E is released
        /// and E+1 is granted.
        AwaitThen(Box<RenewOutcome>),
    }

    struct MockAuthority {
        outcomes: StdMutex<HashMap<String, VecDeque<RenewOutcome>>>,
        calls: StdMutex<Vec<(String, u64)>>,
        acquire_epoch: AtomicU64,
        releases: StdMutex<Vec<(String, u64, String)>>,
        release_error: StdMutex<Option<ChvError>>,
        reports: StdMutex<Vec<(String, u64, String, String)>>,
        renew_gate: StdMutex<Option<Arc<tokio::sync::Notify>>>,
        get_row: StdMutex<Option<proto::VolumeLease>>,
        get_error: StdMutex<Option<ChvError>>,
    }

    impl MockAuthority {
        fn new() -> Self {
            Self {
                outcomes: StdMutex::new(HashMap::new()),
                calls: StdMutex::new(Vec::new()),
                acquire_epoch: AtomicU64::new(7),
                releases: StdMutex::new(Vec::new()),
                release_error: StdMutex::new(None),
                reports: StdMutex::new(Vec::new()),
                renew_gate: StdMutex::new(None),
                get_row: StdMutex::new(None),
                get_error: StdMutex::new(None),
            }
        }

        fn install_gate(&self) -> Arc<tokio::sync::Notify> {
            let gate = Arc::new(tokio::sync::Notify::new());
            *self.renew_gate.lock().unwrap() = Some(gate.clone());
            gate
        }

        fn reports(&self) -> Vec<(String, u64, String, String)> {
            self.reports.lock().unwrap().clone()
        }

        fn push(&self, volume_id: &str, outcome: RenewOutcome) {
            self.outcomes
                .lock()
                .unwrap()
                .entry(volume_id.to_string())
                .or_default()
                .push_back(outcome);
        }

        fn call_count(&self) -> usize {
            self.calls.lock().unwrap().len()
        }

        fn volumes(&self) -> Vec<String> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .map(|(volume, _)| volume.clone())
                .collect()
        }
    }

    #[async_trait]
    impl VolumeLeaseAuthority for MockAuthority {
        async fn acquire(
            &self,
            node_id: &str,
            volume_id: &str,
            _operation_id: &str,
            purpose: proto::VolumeLeasePurpose,
        ) -> Result<proto::VolumeLease, ChvError> {
            let epoch = self.acquire_epoch.load(Ordering::SeqCst);
            if purpose == proto::VolumeLeasePurpose::HandoffPrepare {
                return Ok(proto::VolumeLease {
                    volume_id: volume_id.to_string(),
                    owner_node_id: "node-source".to_string(),
                    epoch: epoch.saturating_sub(1),
                    state: proto::VolumeLeaseState::HandoffPrepared as i32,
                    operation_id: "op-prepare".to_string(),
                    purpose: proto::VolumeLeasePurpose::HandoffPrepare as i32,
                    acquired_unix_ms: 1,
                    renewed_unix_ms: 1,
                    expires_unix_ms: chv_common::now_unix_ms()
                        + crate::volume_lease_renewal::LEASE_TTL_MS,
                    handoff_destination_node_id: Some(node_id.to_string()),
                    handoff_epoch: Some(epoch),
                    violation_reason: None,
                });
            }
            Ok(lease(volume_id, node_id, epoch, 1_700_000_030_000))
        }

        async fn renew(
            &self,
            node_id: &str,
            volume_id: &str,
            epoch: u64,
        ) -> Result<proto::VolumeLease, ChvError> {
            self.calls
                .lock()
                .unwrap()
                .push((volume_id.to_string(), epoch));
            let outcome = self
                .outcomes
                .lock()
                .unwrap()
                .get_mut(volume_id)
                .and_then(|queue| queue.pop_front())
                .unwrap_or(RenewOutcome::Ok(1_700_000_030_000));
            let outcome = match outcome {
                RenewOutcome::AwaitThen(inner) => {
                    let gate = self.renew_gate.lock().unwrap().clone();
                    if let Some(gate) = gate {
                        gate.notified().await;
                    }
                    *inner
                }
                other => other,
            };
            match outcome {
                RenewOutcome::Ok(expires_unix_ms) => {
                    Ok(lease(volume_id, node_id, epoch, expires_unix_ms))
                }
                RenewOutcome::Unavailable => Err(ChvError::ControlPlaneUnavailable {
                    reason: "connection refused".to_string(),
                }),
                RenewOutcome::Code(code) => Err(ChvError::LeaseRefused {
                    code: code.to_string(),
                    volume_id: volume_id.to_string(),
                    message: format!("refused {code}"),
                }),
                RenewOutcome::Hang => {
                    std::future::pending::<Result<proto::VolumeLease, ChvError>>().await
                }
                RenewOutcome::AwaitThen(_) => unreachable!("nested renewal gate"),
            }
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
            match self.release_error.lock().unwrap().take() {
                Some(error) => Err(error),
                None => Ok(()),
            }
        }

        async fn get(&self, volume_id: &str) -> Result<Option<proto::VolumeLease>, ChvError> {
            if let Some(error) = self.get_error.lock().unwrap().take() {
                return Err(error);
            }
            if let Some(row) = self.get_row.lock().unwrap().clone() {
                return Ok(Some(row));
            }
            Ok(Some(lease(
                volume_id,
                "node-1",
                self.acquire_epoch.load(Ordering::SeqCst),
                chv_common::now_unix_ms() + crate::volume_lease_renewal::LEASE_TTL_MS,
            )))
        }

        async fn report_volume_lease_violation(
            &self,
            _node_id: &str,
            volume_id: &str,
            epoch: u64,
            kind: &str,
            reason: &str,
        ) -> Result<bool, ChvError> {
            self.reports.lock().unwrap().push((
                volume_id.to_string(),
                epoch,
                kind.to_string(),
                reason.to_string(),
            ));
            Ok(true)
        }
    }

    #[derive(Default)]
    struct MockWitness {
        releases: StdMutex<Vec<(String, u64, String)>>,
        promote_attachment_ids: StdMutex<Vec<Option<String>>>,
    }

    #[async_trait]
    impl LeaseWitnessReleaser for MockWitness {
        async fn release(
            &self,
            volume_id: &str,
            _backend_class: &str,
            _locator: &str,
            _options: &HashMap<String, String>,
            _holder_node_id: &str,
            epoch: u64,
            reason: &str,
        ) -> Result<(), ChvError> {
            self.releases
                .lock()
                .unwrap()
                .push((volume_id.to_string(), epoch, reason.to_string()));
            Ok(())
        }

        async fn promote(
            &self,
            volume_id: &str,
            backend_class: &str,
            locator: &str,
            options: &HashMap<String, String>,
            holder_node_id: &str,
            operation_id: &str,
            epoch: u64,
            expires_unix_ms: i64,
        ) -> Result<(), ChvError> {
            self.promote_with_attachment(
                volume_id,
                backend_class,
                locator,
                options,
                holder_node_id,
                operation_id,
                epoch,
                expires_unix_ms,
                None,
            )
            .await
        }

        async fn promote_with_attachment(
            &self,
            _volume_id: &str,
            _backend_class: &str,
            _locator: &str,
            _options: &HashMap<String, String>,
            _holder_node_id: &str,
            _operation_id: &str,
            _epoch: u64,
            _expires_unix_ms: i64,
            attachment_id: Option<&str>,
        ) -> Result<(), ChvError> {
            self.promote_attachment_ids
                .lock()
                .unwrap()
                .push(attachment_id.map(str::to_string));
            Ok(())
        }
    }

    struct MockPauser {
        outcomes: StdMutex<HashMap<String, LeasePauseOutcome>>,
        calls: StdMutex<Vec<String>>,
        fail: StdMutex<Option<ChvError>>,
        hang: StdMutex<bool>,
        stop_calls: StdMutex<Vec<String>>,
        stop_fail: StdMutex<Option<ChvError>>,
        stop_hang: StdMutex<bool>,
        hang_dropped: StdMutex<Vec<String>>,
    }

    impl MockPauser {
        fn new() -> Self {
            Self {
                outcomes: StdMutex::new(HashMap::new()),
                calls: StdMutex::new(Vec::new()),
                fail: StdMutex::new(None),
                hang: StdMutex::new(false),
                stop_calls: StdMutex::new(Vec::new()),
                stop_fail: StdMutex::new(None),
                stop_hang: StdMutex::new(false),
                hang_dropped: StdMutex::new(Vec::new()),
            }
        }

        fn set_hang(&self, hang: bool) {
            *self.hang.lock().unwrap() = hang;
        }

        fn set_stop_hang(&self, hang: bool) {
            *self.stop_hang.lock().unwrap() = hang;
        }

        fn set_stop_fail(&self, error: ChvError) {
            *self.stop_fail.lock().unwrap() = Some(error);
        }

        fn set_fail(&self, error: ChvError) {
            *self.fail.lock().unwrap() = Some(error);
        }

        fn set(&self, vm_id: &str, outcome: LeasePauseOutcome) {
            self.outcomes
                .lock()
                .unwrap()
                .insert(vm_id.to_string(), outcome);
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }

        fn stop_calls(&self) -> Vec<String> {
            self.stop_calls.lock().unwrap().clone()
        }

        fn hang_dropped(&self) -> Vec<String> {
            self.hang_dropped.lock().unwrap().clone()
        }
    }

    /// A never-ready pause future that records when it is dropped, so a test
    /// can observe that aborting the supervisor tore down the in-flight job.
    struct DroppingHang<'a> {
        dropped: &'a StdMutex<Vec<String>>,
        vm_id: String,
    }

    impl std::future::Future for DroppingHang<'_> {
        type Output = Result<LeasePauseOutcome, ChvError>;

        fn poll(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Self::Output> {
            std::task::Poll::Pending
        }
    }

    impl Drop for DroppingHang<'_> {
        fn drop(&mut self) {
            self.dropped.lock().unwrap().push(self.vm_id.clone());
        }
    }

    #[async_trait]
    impl LeaseVmPauser for MockPauser {
        async fn pause_for_lease_loss(&self, vm_id: &str) -> Result<LeasePauseOutcome, ChvError> {
            self.calls.lock().unwrap().push(vm_id.to_string());
            if *self.hang.lock().unwrap() {
                return DroppingHang {
                    dropped: &self.hang_dropped,
                    vm_id: vm_id.to_string(),
                }
                .await;
            }
            if let Some(error) = self.fail.lock().unwrap().take() {
                return Err(error);
            }
            Ok(self
                .outcomes
                .lock()
                .unwrap()
                .get(vm_id)
                .copied()
                .unwrap_or(LeasePauseOutcome::Paused))
        }

        async fn stop_for_lease_loss(&self, vm_id: &str) -> Result<(), ChvError> {
            self.stop_calls.lock().unwrap().push(vm_id.to_string());
            if *self.stop_hang.lock().unwrap() {
                return std::future::pending::<Result<(), ChvError>>().await;
            }
            if let Some(error) = self.stop_fail.lock().unwrap().take() {
                return Err(error);
            }
            Ok(())
        }
    }

    /// Warning collector (same shape as the supervisor tests) so the stable
    /// `NFS_LEASE_SELF_PAUSED:` marker is asserted from the real log path.
    mod warn_capture {
        use std::sync::{Arc, Mutex as StdMutex};
        use tracing::field::Visit;
        use tracing::span::{Attributes, Id};
        use tracing::{Event, Metadata, Subscriber};

        #[derive(Clone, Debug)]
        pub struct CapturedWarn {
            pub level: tracing::Level,
            pub fields: Vec<(String, String)>,
        }

        impl CapturedWarn {
            pub fn field(&self, name: &str) -> Option<&str> {
                self.fields
                    .iter()
                    .find(|(n, _)| n == name)
                    .map(|(_, v)| v.as_str())
            }

            pub fn message(&self) -> &str {
                self.field("message").unwrap_or("")
            }
        }

        #[derive(Clone, Default)]
        pub struct WarnCollector {
            events: Arc<StdMutex<Vec<CapturedWarn>>>,
        }

        impl WarnCollector {
            pub fn warnings(&self) -> Vec<CapturedWarn> {
                self.at_level(tracing::Level::WARN)
            }

            /// Error-level events only. The enforcement ladder logs the full
            /// runtime error at `error` before reporting a bounded reason.
            pub fn errors(&self) -> Vec<CapturedWarn> {
                self.at_level(tracing::Level::ERROR)
            }

            fn at_level(&self, level: tracing::Level) -> Vec<CapturedWarn> {
                self.events
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|event| event.level == level)
                    .cloned()
                    .collect()
            }
        }

        struct FieldVisitor(Vec<(String, String)>);

        impl Visit for FieldVisitor {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0
                    .push((field.name().to_string(), format!("{:?}", value)));
            }

            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0.push((field.name().to_string(), value.to_string()));
            }
        }

        impl Subscriber for WarnCollector {
            fn enabled(&self, metadata: &Metadata<'_>) -> bool {
                matches!(
                    *metadata.level(),
                    tracing::Level::WARN | tracing::Level::ERROR
                )
            }

            fn new_span(&self, _span: &Attributes<'_>) -> Id {
                Id::from_u64(1)
            }

            fn record(&self, _span: &Id, _record: &tracing::span::Record<'_>) {}

            fn record_follows_from(&self, _span: &Id, _follows_from: &Id) {}

            fn event(&self, event: &Event<'_>) {
                let mut visitor = FieldVisitor(Vec::new());
                event.record(&mut visitor);
                self.events.lock().unwrap().push(CapturedWarn {
                    level: *event.metadata().level(),
                    fields: visitor.0,
                });
            }

            fn enter(&self, _span: &Id) {}

            fn exit(&self, _span: &Id) {}
        }
    }

    fn lease(volume_id: &str, node_id: &str, epoch: u64, expires: i64) -> proto::VolumeLease {
        proto::VolumeLease {
            volume_id: volume_id.to_string(),
            owner_node_id: node_id.to_string(),
            epoch,
            state: proto::VolumeLeaseState::Held as i32,
            operation_id: "op-open".to_string(),
            purpose: proto::VolumeLeasePurpose::Write as i32,
            acquired_unix_ms: 1,
            renewed_unix_ms: 1,
            expires_unix_ms: expires,
            handoff_destination_node_id: None,
            handoff_epoch: None,
            violation_reason: None,
        }
    }

    fn hint(volume_id: &str, epoch: u64, backend_class: &str) -> LeaseRecordHint {
        LeaseRecordHint {
            node_id: "node-1".to_string(),
            epoch,
            operation_id: "op-open".to_string(),
            expires_unix_ms: 1_700_000_000_000,
            backend_class: backend_class.to_string(),
            locator: format!("/mnt/chv-shared/{volume_id}.img"),
            options: Default::default(),
            purpose: String::new(),
            handed_off: false,
            attachment_id: None,
        }
    }

    async fn fixture(
        cache_path: Option<PathBuf>,
    ) -> (
        Arc<MockAuthority>,
        Arc<MockPauser>,
        Arc<Mutex<NodeCache>>,
        VolumeLeaseRenewer,
    ) {
        let authority = Arc::new(MockAuthority::new());
        let pauser = Arc::new(MockPauser::new());
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let manager = VolumeLeaseManager::new(
            authority.clone(),
            Arc::new(MockWitness::default()),
            "node-1",
            cache.clone(),
            cache_path,
        );
        let renewer = VolumeLeaseRenewer::new(manager, pauser.clone());
        (authority, pauser, cache, renewer)
    }

    async fn put_hint(cache: &Arc<Mutex<NodeCache>>, volume_id: &str, hint: LeaseRecordHint) {
        cache
            .lock()
            .await
            .volume_leases
            .insert(volume_id.to_string(), hint);
    }

    async fn attach(cache: &Arc<Mutex<NodeCache>>, vm_id: &str, volume_id: &str) {
        cache
            .lock()
            .await
            .observe_vm_attachment(vm_id, &[volume_id.to_string()], &[]);
    }

    /// Create the local confirmed live open the enforcement path requires.
    /// Tests that only need a cached hint still use `put_hint`.
    async fn grant_live(renewer: &VolumeLeaseRenewer, volume_id: &str) -> u64 {
        renewer
            .manager
            .grant_for_open(
                volume_id,
                "nfs",
                &format!("/mnt/chv-shared/{volume_id}.img"),
                "op-open",
                false,
            )
            .await
            .expect("acquire")
            .expect("nfs grant")
            .lease_epoch
    }

    fn enforcement_in_flight(renewer: &VolumeLeaseRenewer, volume_id: &str) -> bool {
        lock_book(&renewer.enforcer.book)
            .volumes
            .get(volume_id)
            .is_some_and(|state| state.in_flight.is_some())
    }

    fn enforcement_confirmed(renewer: &VolumeLeaseRenewer, volume_id: &str, vm_id: &str) -> bool {
        lock_book(&renewer.enforcer.book)
            .volumes
            .get(volume_id)
            .is_some_and(|state| state.confirmed_vms.contains(vm_id))
    }

    fn enforcement_unfenced(renewer: &VolumeLeaseRenewer, volume_id: &str, vm_id: &str) -> bool {
        lock_book(&renewer.enforcer.book)
            .volumes
            .get(volume_id)
            .is_some_and(|state| state.unfenced_vms.contains(vm_id))
    }

    async fn wait_enforcement_idle(renewer: &VolumeLeaseRenewer, volume_id: &str) {
        yield_until(|| !enforcement_in_flight(renewer, volume_id)).await;
    }

    #[tokio::test]
    async fn successful_renewal_extends_expiry_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache.json");
        let (authority, pauser, cache, mut renewer) = fixture(Some(cache_path.clone())).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        authority.push("vol-1", RenewOutcome::Ok(1_700_000_099_000));

        let report = renewer.tick(1_000).await;

        assert_eq!(report.renewed, 1);
        assert_eq!(report.failed, 0);
        assert_eq!(report.lost, Vec::<String>::new());
        assert_eq!(
            authority.calls.lock().unwrap().as_slice(),
            [("vol-1".to_string(), 7)]
        );
        assert!(pauser.calls().is_empty());
        let cached = cache.lock().await.volume_leases.get("vol-1").cloned();
        assert_eq!(cached.unwrap().expires_unix_ms, 1_700_000_099_000);
        let reloaded = NodeCache::load(&cache_path).await.expect("reload cache");
        assert_eq!(
            reloaded.volume_leases.get("vol-1").unwrap().expires_unix_ms,
            1_700_000_099_000
        );
    }

    #[tokio::test]
    async fn transport_failure_keeps_retrying_without_pausing_before_the_ttl() {
        let (authority, pauser, cache, mut renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        authority.push("vol-1", RenewOutcome::Unavailable);
        authority.push("vol-1", RenewOutcome::Unavailable);

        let first = renewer.tick(123_000).await;
        assert_eq!(first.failed, 1);
        assert_eq!(first.lost, Vec::<String>::new());
        let second = renewer.tick(123_000 + LEASE_TTL_MS - 1).await;
        assert_eq!(second.failed, 1);
        assert_eq!(authority.call_count(), 2, "unknown failures keep retrying");
        assert!(
            pauser.calls().is_empty(),
            "must not pause before t_self_pause"
        );
        assert!(cache.lock().await.volume_leases.contains_key("vol-1"));
    }

    /// Review B1: after an agent restart only the durable hint and the rebuilt
    /// attachment projection exist. Without a reconstructed live open the
    /// renewal worker renews the hint forever while every enforcement job is
    /// discarded as epoch-stale. The full pause -> stop -> write_unfenced
    /// ladder must run with no `grant_for_open` in this process.
    #[tokio::test(start_paused = true)]
    async fn restored_hint_with_attachment_enforces_without_a_local_grant() {
        let (authority, pauser, cache, mut renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;

        assert_eq!(renewer.manager.restore_open_authority().await, 1);
        assert_eq!(renewer.manager.current_open_epoch("vol-1"), Some(7));

        pauser.set_hang(true);
        pauser.set_stop_fail(ChvError::Internal {
            reason: "vmm gone".to_string(),
        });
        authority.push("vol-1", RenewOutcome::Unavailable);
        authority.push("vol-1", RenewOutcome::Unavailable);
        authority.push("vol-1", RenewOutcome::Unavailable);

        let start = 500_000;
        assert_eq!(renewer.tick(start).await.failed, 1);
        assert!(pauser.calls().is_empty(), "must not pause before the TTL");

        let report = renewer.tick(start + LEASE_TTL_MS + 1).await;
        assert_eq!(
            report.enforcement_dispatched,
            vec!["vol-1".to_string()],
            "a restored open must not be discarded as epoch-stale"
        );
        yield_until(|| pauser.calls().len() == 1).await;
        tokio::time::advance(LEASE_PAUSE_CONFIRM_TIMEOUT).await;
        yield_until(|| pauser.stop_calls().len() == 1).await;
        wait_enforcement_idle(&renewer, "vol-1").await;

        assert_eq!(pauser.calls(), vec!["vm-1".to_string()]);
        assert_eq!(pauser.stop_calls(), vec!["vm-1".to_string()]);
        assert!(enforcement_unfenced(&renewer, "vol-1", "vm-1"));
        let reports = authority.reports();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].0, "vol-1");
        assert_eq!(reports[0].1, 7);
        assert_eq!(
            reports[0].2,
            crate::volume_lease_client::VIOLATION_WRITE_UNFENCED
        );
    }

    /// B1 scope: reconstruction requires an attachment owned by this node.
    #[tokio::test]
    async fn restore_open_authority_skips_foreign_or_unattached_hints() {
        let (_authority, _pauser, cache, renewer) = fixture(None).await;
        let mut foreign = hint("vol-foreign", 3, "nfs");
        foreign.node_id = "node-2".to_string();
        put_hint(&cache, "vol-foreign", foreign).await;
        attach(&cache, "vm-foreign", "vol-foreign").await;
        put_hint(&cache, "vol-unattached", hint("vol-unattached", 4, "nfs")).await;
        put_hint(&cache, "vol-local", hint("vol-local", 5, "nfs")).await;
        attach(&cache, "vm-1", "vol-local").await;
        put_hint(&cache, "vol-iscsi", hint("vol-iscsi", 6, "iscsi")).await;
        attach(&cache, "vm-2", "vol-iscsi").await;

        assert_eq!(renewer.manager.restore_open_authority().await, 1);
        assert_eq!(renewer.manager.current_open_epoch("vol-foreign"), None);
        assert_eq!(renewer.manager.current_open_epoch("vol-unattached"), None);
        assert_eq!(renewer.manager.current_open_epoch("vol-local"), Some(5));
        assert_eq!(renewer.manager.current_open_epoch("vol-iscsi"), None);
    }

    /// Round-4 (D-CL1 rule 3): the legacy composition has no rebuilt Core
    /// projection, so it restores authority only for volumes whose attached
    /// VMs the runtime actually lists. An attachment to an absent VM is left
    /// to reconcile's create/open path (which acquires through
    /// `grant_for_open`) so `live_opens` is not double-counted. A restored
    /// live volume must be enforceable; a volume attached only to an absent
    /// VM must not be.
    #[tokio::test(start_paused = true)]
    async fn restore_open_authority_for_restores_live_vms_and_leaves_absent_ones() {
        let (authority, pauser, cache, mut renewer) = fixture(None).await;
        put_hint(&cache, "vol-live", hint("vol-live", 7, "nfs")).await;
        attach(&cache, "vm-live", "vol-live").await;
        put_hint(&cache, "vol-absent", hint("vol-absent", 4, "nfs")).await;
        attach(&cache, "vm-absent", "vol-absent").await;

        let live_vm_ids: HashSet<String> = ["vm-live".to_string()].into_iter().collect();
        assert_eq!(
            renewer
                .manager
                .restore_open_authority_for(&live_vm_ids)
                .await,
            1
        );
        assert_eq!(renewer.manager.current_open_epoch("vol-live"), Some(7));
        assert_eq!(renewer.manager.current_open_epoch("vol-absent"), None);

        for _ in 0..3 {
            authority.push("vol-live", RenewOutcome::Unavailable);
            authority.push("vol-absent", RenewOutcome::Unavailable);
        }
        let start = 500_000;
        assert_eq!(renewer.tick(start).await.failed, 2);

        let report = renewer.tick(start + LEASE_TTL_MS + 1).await;
        assert!(report
            .enforcement_dispatched
            .contains(&"vol-live".to_string()));
        assert!(report
            .enforcement_dispatched
            .contains(&"vol-absent".to_string()));

        yield_until(|| pauser.calls().len() == 1).await;
        wait_enforcement_idle(&renewer, "vol-live").await;
        wait_enforcement_idle(&renewer, "vol-absent").await;

        assert_eq!(
            pauser.calls(),
            vec!["vm-live".to_string()],
            "only the restored live attachment is enforceable; the absent VM's \
             job is discarded as epoch-stale"
        );
        assert!(enforcement_confirmed(&renewer, "vol-live", "vm-live"));
        assert!(!enforcement_confirmed(&renewer, "vol-absent", "vm-absent"));
    }

    /// A restore must never replace authority that a `grant_for_open` already
    /// established: the open owns its own `live_opens` accounting.
    #[tokio::test]
    async fn restore_open_authority_for_never_replaces_an_existing_grant() {
        let (_authority, _pauser, cache, renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        let granted = grant_live(&renewer, "vol-1").await;
        assert_eq!(renewer.manager.current_open_epoch("vol-1"), Some(granted));

        // The durable hint moved on, but the process still holds the grant it
        // opened; restore must leave it untouched.
        put_hint(&cache, "vol-1", hint("vol-1", 9, "nfs")).await;
        let live_vm_ids: HashSet<String> = ["vm-1".to_string()].into_iter().collect();
        assert_eq!(
            renewer
                .manager
                .restore_open_authority_for(&live_vm_ids)
                .await,
            0
        );
        assert_eq!(
            renewer.manager.current_open_epoch("vol-1"),
            Some(granted),
            "an existing OpenGrant is never replaced"
        );
        assert_eq!(
            cache
                .lock()
                .await
                .volume_leases
                .get("vol-1")
                .map(|hint| hint.epoch),
            Some(9),
            "restore does not rewrite the durable hint either"
        );
    }

    #[tokio::test]
    async fn failure_past_the_ttl_pauses_attached_vm_once_logs_marker_and_keeps_the_lease() {
        let logs = warn_capture::WarnCollector::default();
        let _subscriber = tracing::subscriber::set_default(logs.clone());
        let (authority, pauser, cache, mut renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        grant_live(&renewer, "vol-1").await;
        authority.push("vol-1", RenewOutcome::Unavailable);
        authority.push("vol-1", RenewOutcome::Unavailable);
        authority.push("vol-1", RenewOutcome::Unavailable);

        let start = 500_000;
        let first = renewer.tick(start).await;
        assert_eq!(first.failed, 1);
        assert!(pauser.calls().is_empty());

        let second = renewer.tick(start + LEASE_TTL_MS + 1).await;
        assert_eq!(second.enforcement_dispatched, vec!["vol-1".to_string()]);
        yield_until(|| pauser.calls().len() == 1).await;
        wait_enforcement_idle(&renewer, "vol-1").await;
        assert!(enforcement_confirmed(&renewer, "vol-1", "vm-1"));
        assert_eq!(pauser.calls(), vec!["vm-1".to_string()]);
        assert!(
            cache.lock().await.volume_leases.contains_key("vol-1"),
            "self-pause must never release the lease"
        );
        let marker = logs
            .warnings()
            .into_iter()
            .find(|warning| warning.message().contains(NFS_LEASE_SELF_PAUSED_MARKER))
            .expect("self-pause must log the stable marker");
        assert_eq!(marker.field("volume_id"), Some("vol-1"));
        assert_eq!(marker.field("vm"), Some("vm-1"));
        assert_eq!(marker.field("reason"), Some("renewal_failed"));

        // The enforcement episode is recorded once; a later tick does not
        // pause the same VM again (the worker skips a confirmed VM).
        let third = renewer.tick(start + LEASE_TTL_MS + 2).await;
        assert_eq!(third.enforcement_dispatched, vec!["vol-1".to_string()]);
        wait_enforcement_idle(&renewer, "vol-1").await;
        assert_eq!(pauser.calls(), vec!["vm-1".to_string()]);
        assert_eq!(
            authority.call_count(),
            3,
            "the failed volume keeps retrying"
        );
    }

    /// P5-C1 active-I/O expiry ladder: a local confirmed live open whose
    /// renewal repeatedly fails past the TTL must run the complete pause ->
    /// stop -> `write_unfenced` path when the VMM is unresponsive, keep the
    /// local grant/hint, and retry the unfenced VM on the next tick.
    #[tokio::test(start_paused = true)]
    async fn active_grant_past_ttl_with_unconfirmed_pause_and_stop_reports_write_unfenced() {
        let (authority, pauser, cache, mut renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        grant_live(&renewer, "vol-1").await;
        pauser.set_hang(true);
        pauser.set_stop_fail(ChvError::Internal {
            reason: "vmm gone".to_string(),
        });
        authority.push("vol-1", RenewOutcome::Unavailable);
        authority.push("vol-1", RenewOutcome::Unavailable);
        authority.push("vol-1", RenewOutcome::Unavailable);

        let start = 500_000;
        let first = renewer.tick(start).await;
        assert_eq!(first.failed, 1);
        assert!(pauser.calls().is_empty(), "must not pause before the TTL");

        let second = renewer.tick(start + LEASE_TTL_MS + 1).await;
        assert_eq!(second.enforcement_dispatched, vec!["vol-1".to_string()]);
        yield_until(|| pauser.calls().len() == 1).await;
        tokio::time::advance(LEASE_PAUSE_CONFIRM_TIMEOUT).await;
        yield_until(|| pauser.stop_calls().len() == 1).await;
        wait_enforcement_idle(&renewer, "vol-1").await;

        assert_eq!(pauser.calls(), vec!["vm-1".to_string()]);
        assert_eq!(pauser.stop_calls(), vec!["vm-1".to_string()]);
        assert!(enforcement_unfenced(&renewer, "vol-1", "vm-1"));
        assert!(!enforcement_confirmed(&renewer, "vol-1", "vm-1"));
        let reports = authority.reports();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].0, "vol-1");
        assert_eq!(reports[0].1, 7);
        assert_eq!(
            reports[0].2,
            crate::volume_lease_client::VIOLATION_WRITE_UNFENCED
        );
        assert!(reports[0].3.contains("stop failed"), "{}", reports[0].3);
        assert_eq!(renewer.manager.current_open_epoch("vol-1"), Some(7));
        assert!(
            cache.lock().await.volume_leases.contains_key("vol-1"),
            "a failed enforcement episode must not release the local lease/hint"
        );

        // The next tick still fails renewal and retries the unfenced VM; this
        // time the stop hangs too, covering the stop-timeout branch.
        pauser.set_stop_hang(true);
        let retry = renewer.tick(start + LEASE_TTL_MS + 2).await;
        assert_eq!(retry.enforcement_dispatched, vec!["vol-1".to_string()]);
        yield_until(|| pauser.calls().len() == 2).await;
        tokio::time::advance(LEASE_PAUSE_CONFIRM_TIMEOUT).await;
        yield_until(|| pauser.stop_calls().len() == 2).await;
        tokio::time::advance(LEASE_STOP_CONFIRM_TIMEOUT).await;
        wait_enforcement_idle(&renewer, "vol-1").await;
        assert_eq!(
            pauser.stop_calls(),
            vec!["vm-1".to_string(), "vm-1".to_string()],
            "the unfenced VM is retried on the next tick"
        );
        assert_eq!(authority.reports().len(), 2);
    }

    #[tokio::test]
    async fn definitive_stale_pauses_immediately_and_stops_renewing_that_volume() {
        let (authority, pauser, cache, mut renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        grant_live(&renewer, "vol-1").await;
        authority.push("vol-1", RenewOutcome::Code("NFS_LEASE_STALE"));

        let report = renewer.tick(10_000).await;
        assert_eq!(report.lost, vec!["vol-1".to_string()]);
        assert_eq!(report.enforcement_dispatched, vec!["vol-1".to_string()]);
        yield_until(|| pauser.calls().len() == 1).await;
        wait_enforcement_idle(&renewer, "vol-1").await;
        assert_eq!(pauser.calls(), vec!["vm-1".to_string()]);
        assert_eq!(authority.call_count(), 1);

        let later = renewer.tick(10_001).await;
        assert_eq!(later.skipped_lost, 1);
        wait_enforcement_idle(&renewer, "vol-1").await;
        assert_eq!(
            authority.call_count(),
            1,
            "a definitively lost lease is not retried"
        );
        assert_eq!(pauser.calls(), vec!["vm-1".to_string()]);
        assert!(cache.lock().await.volume_leases.contains_key("vol-1"));
    }

    #[tokio::test]
    async fn already_paused_vm_is_not_paused_twice_and_surfaces_no_error() {
        let logs = warn_capture::WarnCollector::default();
        let _subscriber = tracing::subscriber::set_default(logs.clone());
        let (authority, pauser, cache, mut renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        grant_live(&renewer, "vol-1").await;
        pauser.set("vm-1", LeasePauseOutcome::AlreadyPaused);
        authority.push("vol-1", RenewOutcome::Code("NFS_LEASE_SUSPECT"));

        let first = renewer.tick(2).await;
        assert_eq!(first.lost, vec!["vol-1".to_string()]);
        yield_until(|| pauser.calls().len() == 1).await;
        wait_enforcement_idle(&renewer, "vol-1").await;
        assert_eq!(pauser.calls(), vec!["vm-1".to_string()]);
        assert!(
            logs.warnings()
                .iter()
                .any(|warning| warning.message().contains(NFS_LEASE_SELF_PAUSED_MARKER)),
            "an already-paused VM still records the enforcement marker"
        );

        let second = renewer.tick(3).await;
        assert_eq!(second.skipped_lost, 1);
        wait_enforcement_idle(&renewer, "vol-1").await;
        assert_eq!(
            pauser.calls(),
            vec!["vm-1".to_string()],
            "the paused VM is not paused again"
        );
    }

    #[tokio::test]
    async fn volume_without_an_attached_vm_pauses_nothing() {
        let (authority, pauser, cache, mut renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        grant_live(&renewer, "vol-1").await;
        authority.push("vol-1", RenewOutcome::Code("NFS_LEASE_FENCED"));

        let report = renewer.tick(1).await;
        assert_eq!(report.lost, vec!["vol-1".to_string()]);
        assert_eq!(report.enforcement_dispatched, vec!["vol-1".to_string()]);
        wait_enforcement_idle(&renewer, "vol-1").await;
        assert!(pauser.calls().is_empty());
        assert!(cache.lock().await.volume_leases.contains_key("vol-1"));
    }

    #[tokio::test]
    async fn non_nfs_volumes_are_never_renewed() {
        let (authority, pauser, cache, mut renewer) = fixture(None).await;
        put_hint(&cache, "vol-local", hint("vol-local", 7, "local")).await;
        put_hint(&cache, "vol-lvm", hint("vol-lvm", 9, "lvm")).await;

        let report = renewer.tick(1).await;
        assert_eq!(report, RenewalTickReport::default());
        assert_eq!(authority.call_count(), 0);
        assert!(pauser.calls().is_empty());
    }

    #[tokio::test]
    async fn adapter_pauser_pauses_a_running_vm_once() {
        let adapter = Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        adapter.seed_vm("vm-1", "Running");
        let pauser = AdapterLeasePauser::new(adapter.clone());

        assert_eq!(
            pauser.pause_for_lease_loss("vm-1").await.unwrap(),
            LeasePauseOutcome::Paused
        );
        assert_eq!(adapter.pause_calls.lock().unwrap().as_slice(), ["vm-1"]);
    }

    #[tokio::test]
    async fn adapter_pauser_treats_paused_stopped_and_absent_vms_as_no_ops() {
        let adapter = Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        adapter.seed_vm("vm-paused", "Paused");
        adapter.seed_vm("vm-stopped", "Stopped");
        let pauser = AdapterLeasePauser::new(adapter.clone());

        for (vm_id, expected) in [
            ("vm-paused", LeasePauseOutcome::AlreadyPaused),
            ("vm-stopped", LeasePauseOutcome::AlreadyStopped),
            ("vm-absent", LeasePauseOutcome::AlreadyStopped),
        ] {
            assert_eq!(
                pauser.pause_for_lease_loss(vm_id).await.unwrap(),
                expected,
                "{vm_id}"
            );
        }
        assert!(
            adapter.pause_calls.lock().unwrap().is_empty(),
            "a non-running or absent VM must never be paused"
        );
    }

    #[tokio::test]
    async fn adapter_pauser_stops_a_vm_for_lease_loss() {
        // The D-CL1 hard-stop fallback must use the adapter's stop path, not
        // the user stop/delete path, and an absent VM is already stopped.
        let adapter = Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        adapter.seed_vm("vm-1", "Running");
        let pauser = AdapterLeasePauser::new(adapter.clone());

        pauser.stop_for_lease_loss("vm-1").await.unwrap();
        assert_eq!(
            adapter.vm_info("vm-1").await.unwrap().state,
            "Stopped",
            "the lease hard stop stops the local VMM"
        );
        pauser
            .stop_for_lease_loss("vm-absent")
            .await
            .expect("an absent VM is already stopped");
    }

    async fn legacy_pauser_fixture() -> (
        LegacyLeaseVmPauser,
        Arc<chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter>,
        Arc<Mutex<NodeCache>>,
    ) {
        let adapter = Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let runtime = VmRuntime::new(adapter.clone());
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        {
            let mut cache = cache.lock().await;
            cache.store_fragment(
                "vm",
                "vm-absent",
                crate::cache::DesiredStateFragment {
                    id: "vm-absent".to_string(),
                    kind: "vm".to_string(),
                    generation: "1".to_string(),
                    spec_json: Vec::new(),
                    policy_json: Vec::new(),
                    updated_at: "1".to_string(),
                    updated_by: "test".to_string(),
                },
            );
            cache.vm_power_states.insert(
                "vm-absent".to_string(),
                crate::cache::VmPowerStateEvidence {
                    desired_power_state: "running".to_string(),
                    observed_power_state: "running".to_string(),
                },
            );
        }
        let pauser = LegacyLeaseVmPauser::new(
            runtime,
            cache.clone(),
            None,
            crate::lifecycle_locks::VmLifecycleLocks::new(),
        );
        (pauser, adapter, cache)
    }

    #[tokio::test]
    async fn legacy_lease_pauser_not_found_records_stopped_evidence() {
        let (pauser, _adapter, cache) = legacy_pauser_fixture().await;
        assert_eq!(
            pauser.pause_for_lease_loss("vm-absent").await.unwrap(),
            LeasePauseOutcome::AlreadyStopped
        );
        {
            let cache = cache.lock().await;
            let evidence = cache
                .vm_power_state_evidence("vm-absent")
                .expect("evidence");
            assert_eq!(
                evidence.observed_power_state, "stopped",
                "pause NotFound must clear stale Running evidence"
            );
            assert_eq!(
                evidence.desired_power_state, "running",
                "observed update preserves desired state"
            );
        }

        let (pauser, adapter, cache) = legacy_pauser_fixture().await;
        adapter.fail_next_stop_with(ChvError::NotFound {
            resource: "vm".to_string(),
            id: "vm-absent".to_string(),
        });
        pauser
            .stop_for_lease_loss("vm-absent")
            .await
            .expect("an absent VM is already stopped");
        let cache = cache.lock().await;
        let evidence = cache
            .vm_power_state_evidence("vm-absent")
            .expect("evidence");
        assert_eq!(
            evidence.observed_power_state, "stopped",
            "stop NotFound must clear stale Running evidence"
        );
        assert_eq!(
            evidence.desired_power_state, "running",
            "observed update preserves desired state"
        );
    }

    #[tokio::test]
    async fn one_volumes_failure_does_not_stop_the_others() {
        let (authority, pauser, cache, mut renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        put_hint(&cache, "vol-2", hint("vol-2", 8, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        grant_live(&renewer, "vol-1").await;
        authority.push("vol-1", RenewOutcome::Code("NFS_LEASE_STALE"));
        authority.push("vol-2", RenewOutcome::Ok(1_700_000_123_000));

        let report = renewer.tick(10).await;
        assert_eq!(report.lost, vec!["vol-1".to_string()]);
        assert_eq!(report.renewed, 1);
        let mut volumes = authority.volumes();
        volumes.sort();
        assert_eq!(
            volumes,
            vec!["vol-1".to_string(), "vol-2".to_string()],
            "both volumes are renewed; concurrent order is not part of the contract"
        );
        yield_until(|| pauser.calls().len() == 1).await;
        wait_enforcement_idle(&renewer, "vol-1").await;
        assert_eq!(pauser.calls(), vec!["vm-1".to_string()]);
        assert_eq!(
            cache
                .lock()
                .await
                .volume_leases
                .get("vol-2")
                .unwrap()
                .expires_unix_ms,
            1_700_000_123_000,
            "the second volume still renews after the first is lost"
        );
    }

    /// E07 review F2 (High): renewals were sequential and the supervisor
    /// aborted the whole tick after 5 s. With two blackholed renewals the
    /// second volume never reached its state writeback, so its VM was never
    /// paused, stopped, or reported while the first volume's VM was. Every
    /// volume must reach its own failure episode and enforcement decision.
    #[tokio::test(start_paused = true)]
    async fn a_hung_renewal_does_not_starve_a_later_volume_of_its_failure_episode() {
        let (authority, pauser, cache, renewer) = fixture(None).await;
        for (volume_id, vm_id) in [("vol-a", "vm-a"), ("vol-b", "vm-b")] {
            put_hint(&cache, volume_id, hint(volume_id, 7, "nfs")).await;
            attach(&cache, vm_id, volume_id).await;
            grant_live(&renewer, volume_id).await;
        }
        authority.push("vol-a", RenewOutcome::Hang);
        authority.push("vol-b", RenewOutcome::Hang);

        let renewer = Arc::new(Mutex::new(renewer));
        let start = 1_000;
        let tick = {
            let renewer = renewer.clone();
            tokio::spawn(async move {
                tokio::time::timeout(LEASE_TICK_TIMEOUT, async {
                    renewer.lock().await.tick(start).await
                })
                .await
            })
        };
        yield_until(|| authority.call_count() == 2).await;

        // Let each volume's independent deadline fire; a sequential tick would
        // still be pending here (only the first volume was renewed).
        tokio::time::advance(LEASE_VOLUME_STEP_TIMEOUT).await;
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
        assert!(
            tick.is_finished(),
            "a hung volume must not keep the whole batch pending"
        );
        let report = tick
            .await
            .expect("tick task")
            .expect("every volume step must commit inside the batch budget");
        assert_eq!(report.failed, 2, "both volumes record the failed renewal");
        assert!(pauser.calls().is_empty(), "the TTL has not elapsed");

        // The next tick crosses t_self_pause. Both volumes must dispatch the
        // enforcement ladder for their own VM.
        authority.push("vol-a", RenewOutcome::Unavailable);
        authority.push("vol-b", RenewOutcome::Unavailable);
        let report = renewer.lock().await.tick(start + LEASE_TTL_MS + 1).await;
        assert_eq!(
            report.enforcement_dispatched,
            vec!["vol-a".to_string(), "vol-b".to_string()],
            "no volume may be starved of its enforcement dispatch"
        );
        yield_until(|| pauser.calls().len() == 2).await;
        {
            let renewer = renewer.lock().await;
            wait_enforcement_idle(&renewer, "vol-a").await;
            wait_enforcement_idle(&renewer, "vol-b").await;
        }
        let mut paused = pauser.calls();
        paused.sort();
        assert_eq!(paused, vec!["vm-a".to_string(), "vm-b".to_string()]);
    }

    #[tokio::test]
    async fn renewal_releases_an_orphaned_pending_release_instead_of_renewing() {
        // A confirmed close whose CP release failed leaves `live_opens == 0`
        // and `release_pending == true`. With no further open/close, the
        // renewal worker must retry that release, not renew a dead lease.
        let authority = Arc::new(MockAuthority::new());
        let witness = Arc::new(MockWitness::default());
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let manager = VolumeLeaseManager::new(
            authority.clone(),
            witness.clone(),
            "node-1",
            cache.clone(),
            None,
        );
        manager
            .grant_for_open(
                "vol-1",
                "nfs",
                "/mnt/chv-shared/vol-1.img",
                "op-open",
                false,
            )
            .await
            .expect("acquire")
            .expect("nfs grant");
        *authority.release_error.lock().unwrap() = Some(ChvError::ControlPlaneUnavailable {
            reason: "cp down".to_string(),
        });
        manager
            .release("vol-1", "vm_delete")
            .await
            .expect_err("the CP release fails and leaves a pending release");
        assert!(cache.lock().await.volume_leases.contains_key("vol-1"));

        let pauser = Arc::new(MockPauser::new());
        let mut renewer = VolumeLeaseRenewer::new(manager, pauser);
        let report = renewer.tick(10).await;

        assert_eq!(report.renewed, 0, "an orphaned release must not be renewed");
        assert_eq!(report.released_orphaned, 1);
        assert_eq!(report.release_failed, 0);
        assert_eq!(
            authority.call_count(),
            0,
            "the renewal CP call is replaced by the release retry"
        );
        assert_eq!(
            authority.releases.lock().unwrap().as_slice(),
            [
                ("vol-1".to_string(), 7, "vm_delete".to_string()),
                (
                    "vol-1".to_string(),
                    7,
                    REASON_PENDING_RELEASE_RETRY.to_string()
                ),
            ]
        );
        assert_eq!(witness.releases.lock().unwrap().len(), 1);
        assert!(cache.lock().await.volume_leases.is_empty());

        let later = renewer.tick(11).await;
        assert_eq!(later, RenewalTickReport::default());
    }

    /// Run ready tasks until `condition` holds. The supervisor tests drive a
    /// paused Tokio clock, so a Tokio sleep would advance virtual time instead
    /// of waiting. Yielding lets the worker and mock authority run.
    ///
    /// Some conditions (`enforcement_idle`) also depend on a `spawn_blocking`
    /// cache write. Those run on the blocking pool and are not visible to a
    /// pure yield loop, so this helper also gives them a small real-time slice
    /// and a real deadline. A pure yield loop made the coverage lane flaky.
    async fn yield_until(mut condition: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut spins = 0u32;
        loop {
            if condition() {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "condition was not reached within 10s"
            );
            tokio::task::yield_now().await;
            spins += 1;
            if spins.is_multiple_of(64) {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }

    #[tokio::test]
    async fn aborted_renewal_tick_keeps_the_first_failure_episode() {
        // Defect: the old tick removed the per-volume state before awaiting
        // renewal, so aborting it lost `first_failure_unix_ms` and every later
        // tick started a fresh episode. The snapshot-and-write-back form keeps
        // the stored episode exactly as it was before the aborted tick.
        let (authority, _pauser, cache, renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        authority.push("vol-1", RenewOutcome::Unavailable);
        authority.push("vol-1", RenewOutcome::Hang);

        let renewer = Arc::new(Mutex::new(renewer));
        let first = renewer.lock().await.tick(1_000).await;
        assert_eq!(first.failed, 1);
        {
            let guard = renewer.lock().await;
            let state = guard.state.get("vol-1").expect("first failure is recorded");
            assert_eq!(state.first_failure_unix_ms, Some(1_000));
        }

        let tick = {
            let renewer = renewer.clone();
            tokio::spawn(async move { renewer.lock().await.tick(2_000).await })
        };
        yield_until(|| authority.call_count() == 2).await;
        tick.abort();
        let _ = tick.await;

        let guard = renewer.lock().await;
        let state = guard
            .state
            .get("vol-1")
            .expect("an aborted tick must not remove the stored episode");
        assert_eq!(
            state.first_failure_unix_ms,
            Some(1_000),
            "the aborted tick must preserve the original failure instant"
        );
        assert!(!state.lost);
        assert_eq!(state.lease_epoch, 7);
    }

    #[tokio::test(start_paused = true)]
    async fn in_flight_enforcement_is_not_clobbered_by_a_successful_renewal() {
        // A successful renewal ends the episode, but it must not clear the
        // per-VM sets out from under a running job. The job keeps its ladder;
        // the deferred clear runs when the job finishes.
        let (authority, pauser, cache, mut renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        grant_live(&renewer, "vol-1").await;
        authority.push("vol-1", RenewOutcome::Unavailable);
        authority.push("vol-1", RenewOutcome::Unavailable);
        authority.push("vol-1", RenewOutcome::Ok(1_700_000_030_000));

        assert_eq!(renewer.tick(1_000).await.failed, 1);
        pauser.set_hang(true);
        let threshold = 1_000 + LEASE_TTL_MS + 1;
        let dispatched = renewer.tick(threshold).await;
        assert_eq!(dispatched.enforcement_dispatched, vec!["vol-1".to_string()]);
        yield_until(|| pauser.calls().len() == 1).await;
        assert!(enforcement_in_flight(&renewer, "vol-1"));

        // Recovery while the pause is still hanging.
        let success = renewer.tick(threshold + 1).await;
        assert_eq!(success.renewed, 1);
        assert!(
            enforcement_in_flight(&renewer, "vol-1"),
            "a successful renewal must not finish the in-flight job early"
        );
        assert!(!enforcement_confirmed(&renewer, "vol-1", "vm-1"));

        // The hung pause now times out; the stop fallback succeeds and the
        // completed job applies the deferred episode clear.
        tokio::time::advance(LEASE_PAUSE_CONFIRM_TIMEOUT).await;
        yield_until(|| pauser.stop_calls().len() == 1).await;
        wait_enforcement_idle(&renewer, "vol-1").await;
        assert_eq!(pauser.stop_calls(), vec!["vm-1".to_string()]);
        assert!(
            !enforcement_confirmed(&renewer, "vol-1", "vm-1"),
            "the successful renewal cleared the episode once the job finished"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn supervisor_commits_a_hung_volume_step_then_pauses_on_a_later_tick() {
        // Tick 1 fails and records the episode. Tick 2 hangs inside renewal and
        // is cut by the per-volume step deadline; that deadline must commit the
        // failure episode (not lose it with the discarded future). The next
        // completed tick after 30 s pauses once, and a later tick does not
        // repeat it. The wall clock is injected because `now_unix_ms` is not
        // driven by Tokio's paused clock.
        let authority = Arc::new(MockAuthority::new());
        let pauser = Arc::new(MockPauser::new());
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let manager = VolumeLeaseManager::new(
            authority.clone(),
            Arc::new(MockWitness::default()),
            "node-1",
            cache.clone(),
            None,
        );
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        manager
            .grant_for_open(
                "vol-1",
                "nfs",
                "/mnt/chv-shared/vol-1.img",
                "op-open",
                false,
            )
            .await
            .expect("acquire")
            .expect("nfs grant");
        for outcome in [
            RenewOutcome::Unavailable,
            RenewOutcome::Hang,
            RenewOutcome::Unavailable,
            RenewOutcome::Unavailable,
        ] {
            authority.push("vol-1", outcome);
        }

        let clock = Arc::new(std::sync::atomic::AtomicI64::new(1_000));
        let worker_clock = clock.clone();
        let handle = spawn_volume_lease_renewal_with_clock(manager, pauser.clone(), move || {
            worker_clock.load(Ordering::SeqCst)
        });

        // Tick 1 runs immediately on the first interval.
        yield_until(|| authority.call_count() == 1).await;
        assert!(pauser.calls().is_empty());

        // Tick 2 at t=10 s hangs in renewal.
        clock.store(11_000, Ordering::SeqCst);
        tokio::time::advance(LEASE_RENEW_INTERVAL).await;
        yield_until(|| authority.call_count() == 2).await;

        // The per-volume deadline commits the failure episode and the tick
        // completes; the wall clock is still inside the TTL, so no pause.
        tokio::time::advance(LEASE_VOLUME_STEP_TIMEOUT).await;
        for _ in 0..32 {
            tokio::task::yield_now().await;
        }
        assert!(
            pauser.calls().is_empty(),
            "a hung step must not pause before t_self_pause"
        );

        // The next tick starts 10 s after the completed one (interval Delay),
        // with a wall clock 30 s after the first failure; it must pause once.
        clock.store(31_000, Ordering::SeqCst);
        tokio::time::advance(LEASE_RENEW_INTERVAL).await;
        yield_until(|| pauser.calls().len() == 1).await;
        assert_eq!(authority.call_count(), 3);

        // A later tick keeps failing but does not repeat the pause.
        clock.store(41_000, Ordering::SeqCst);
        tokio::time::advance(LEASE_RENEW_INTERVAL).await;
        yield_until(|| authority.call_count() == 4).await;
        assert_eq!(
            pauser.calls(),
            vec!["vm-1".to_string()],
            "the self-pause is recorded once"
        );
        handle.abort();
    }

    /// Review finding 4 / supervision: aborting the renewal supervisor must
    /// abort the enforcement worker even though the supervisor's hanging tick
    /// child still holds a renewer `Arc`. Without the supervisor-owned abort
    /// guard the worker would outlive the supervisor and later run the stop
    /// ladder.
    #[tokio::test(start_paused = true)]
    async fn aborting_the_supervisor_aborts_the_enforcement_worker_mid_job() {
        let (authority, pauser, cache, renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        let manager = renewer.manager.clone();
        grant_live(&renewer, "vol-1").await;
        drop(renewer);

        // Tick 1 records an unknown failure at wall t=1000. Tick 2's renewal
        // is held until wall t=31 s and then dispatches enforcement at paused
        // t=13 s, so its pause deadline is t=23 s. Tick 3 at t=20 s hangs in
        // renewal and keeps the renewer `Arc` alive; aborting the supervisor
        // then must stop the worker before its t=23 s deadline.
        authority.push("vol-1", RenewOutcome::Unavailable);
        authority.push(
            "vol-1",
            RenewOutcome::AwaitThen(Box::new(RenewOutcome::Unavailable)),
        );
        authority.push("vol-1", RenewOutcome::Hang);
        let gate = authority.install_gate();
        pauser.set_hang(true);

        let clock = Arc::new(std::sync::atomic::AtomicI64::new(1_000));
        let worker_clock = clock.clone();
        let handle = spawn_volume_lease_renewal_with_clock(manager, pauser.clone(), move || {
            worker_clock.load(Ordering::SeqCst)
        });

        // Tick 1.
        yield_until(|| authority.call_count() == 1).await;

        // Tick 2 starts at t=10 s; hold its renewal until t=13 s (inside the
        // supervisor's 5 s tick budget).
        clock.store(31_000, Ordering::SeqCst);
        tokio::time::advance(LEASE_RENEW_INTERVAL).await;
        yield_until(|| authority.call_count() == 2).await;
        tokio::time::advance(std::time::Duration::from_secs(3)).await;
        gate.notify_one();
        yield_until(|| pauser.calls().len() == 1).await;

        // Tick 3 starts at t=20 s and hangs inside renewal, holding the Arc.
        tokio::time::advance(std::time::Duration::from_secs(7)).await;
        yield_until(|| authority.call_count() == 3).await;

        handle.abort();
        yield_until(|| pauser.hang_dropped().contains(&"vm-1".to_string())).await;

        // A stopped worker cannot later run the stop fallback for the dropped
        // job, even though paused time advances past the pause deadline.
        tokio::time::advance(LEASE_PAUSE_CONFIRM_TIMEOUT).await;
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
        assert!(
            pauser.stop_calls().is_empty(),
            "an aborted supervisor must not leave the enforcement worker running"
        );
    }

    /// Review finding 5: a renewal result for epoch E must be discarded when
    /// E was released and E+1 granted while the RPC was in flight. Acting on
    /// the stale error would record a loss (or pause a VM) under authority the
    /// process no longer holds.
    #[tokio::test]
    async fn renewal_result_is_discarded_when_the_epoch_changes_in_flight() {
        let (authority, pauser, cache, renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        let manager = renewer.manager.clone();
        assert_eq!(grant_live(&renewer, "vol-1").await, 7);

        let gate = authority.install_gate();
        authority.push(
            "vol-1",
            RenewOutcome::AwaitThen(Box::new(RenewOutcome::Code("NFS_LEASE_STALE"))),
        );

        let renewer = Arc::new(Mutex::new(renewer));
        let tick = {
            let renewer = renewer.clone();
            tokio::spawn(async move { renewer.lock().await.tick(1_000).await })
        };
        yield_until(|| authority.call_count() == 1).await;

        // Release epoch 7 and acquire 8 while the renewal for 7 is blocked.
        manager
            .release("vol-1", "vm_delete")
            .await
            .expect("confirmed close releases epoch 7");
        authority.acquire_epoch.store(8, Ordering::SeqCst);
        let new_epoch = manager
            .grant_for_open(
                "vol-1",
                "nfs",
                "/mnt/chv-shared/vol-1.img",
                "op-open",
                false,
            )
            .await
            .expect("acquire")
            .expect("nfs grant")
            .lease_epoch;
        assert_eq!(new_epoch, 8);
        gate.notify_one();

        let report = tick.await.expect("tick completes");
        assert_eq!(
            report.stale_discarded, 1,
            "the epoch-7 renewal result must be discarded"
        );
        assert_eq!(
            report.lost,
            Vec::<String>::new(),
            "a stale definitive loss must not be recorded"
        );
        assert_eq!(report.failed, 0);
        assert!(
            report.enforcement_dispatched.is_empty(),
            "no enforcement may be dispatched for the superseded epoch"
        );
        {
            let guard = renewer.lock().await;
            assert!(
                !guard.state.contains_key("vol-1"),
                "stale episode state must not be written for the old epoch"
            );
        }
        assert_eq!(manager.cached_epoch("vol-1").await, Some(8));
        assert_eq!(manager.current_open_epoch("vol-1"), Some(8));
        assert!(
            pauser.calls().is_empty(),
            "the VM is healthy under the new epoch and must not be paused"
        );
    }

    /// Review finding 3: a successful renewal ends the enforcement episode, so
    /// a later failure must pause again. The old single `self_paused` flag
    /// suppressed every later episode for the lifetime of the grant.
    #[tokio::test]
    async fn a_successful_renewal_ends_the_episode_so_a_new_failure_pauses_again() {
        let (authority, pauser, cache, mut renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        grant_live(&renewer, "vol-1").await;

        let start = 10_000;
        for outcome in [
            RenewOutcome::Unavailable,
            RenewOutcome::Unavailable,
            RenewOutcome::Ok(1_700_000_030_000),
            RenewOutcome::Unavailable,
            RenewOutcome::Unavailable,
        ] {
            authority.push("vol-1", outcome);
        }

        assert_eq!(renewer.tick(start).await.failed, 1);
        let first_threshold = start + LEASE_TTL_MS + 1;
        assert_eq!(
            renewer.tick(first_threshold).await.enforcement_dispatched,
            vec!["vol-1".to_string()]
        );
        yield_until(|| pauser.calls().len() == 1).await;
        wait_enforcement_idle(&renewer, "vol-1").await;
        assert!(enforcement_confirmed(&renewer, "vol-1", "vm-1"));

        // Recovery clears the episode.
        let recovered = renewer.tick(first_threshold + 1).await;
        assert_eq!(recovered.renewed, 1);
        assert!(
            !enforcement_confirmed(&renewer, "vol-1", "vm-1"),
            "a successful renewal ends the paused episode"
        );

        // A fresh failure must start a new episode and pause again.
        assert_eq!(renewer.tick(first_threshold + 2).await.failed, 1);
        let second_threshold = first_threshold + 2 + LEASE_TTL_MS + 1;
        assert_eq!(
            renewer.tick(second_threshold).await.enforcement_dispatched,
            vec!["vol-1".to_string()]
        );
        yield_until(|| pauser.calls().len() == 2).await;
        wait_enforcement_idle(&renewer, "vol-1").await;
        assert!(enforcement_confirmed(&renewer, "vol-1", "vm-1"));
        assert_eq!(
            pauser.calls(),
            vec!["vm-1".to_string(), "vm-1".to_string()],
            "the second episode pauses the VM again"
        );
    }

    /// Review finding 4 (agent half): an unconfirmed pause falls back to the
    /// D-CL1 hard stop. A confirmed stop counts as fenced.
    #[tokio::test(start_paused = true)]
    async fn unconfirmed_pause_falls_back_to_a_stop() {
        let (authority, pauser, cache, mut renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        grant_live(&renewer, "vol-1").await;
        pauser.set_hang(true);
        authority.push("vol-1", RenewOutcome::Code("NFS_LEASE_STALE"));

        let report = renewer.tick(1).await;
        assert_eq!(report.enforcement_dispatched, vec!["vol-1".to_string()]);
        yield_until(|| pauser.calls().len() == 1).await;

        tokio::time::advance(LEASE_PAUSE_CONFIRM_TIMEOUT).await;
        yield_until(|| pauser.stop_calls().len() == 1).await;
        wait_enforcement_idle(&renewer, "vol-1").await;

        assert_eq!(pauser.stop_calls(), vec!["vm-1".to_string()]);
        assert!(enforcement_confirmed(&renewer, "vol-1", "vm-1"));
        assert!(
            !enforcement_unfenced(&renewer, "vol-1", "vm-1"),
            "a confirmed stop is fenced, not unfenced"
        );
        assert!(authority.reports().is_empty());
    }

    /// Review finding 4 (agent half): when neither pause nor stop is
    /// confirmed the worker reports `write_unfenced` and keeps the VM in the
    /// retry set. The next tick retries the ladder and the idempotent report.
    #[tokio::test(start_paused = true)]
    async fn unconfirmed_pause_and_stop_reports_write_unfenced_and_retries() {
        let (authority, pauser, cache, mut renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        grant_live(&renewer, "vol-1").await;
        pauser.set_hang(true);
        pauser.set_stop_fail(ChvError::Internal {
            reason: "vmm gone".to_string(),
        });
        authority.push("vol-1", RenewOutcome::Code("NFS_LEASE_STALE"));

        let report = renewer.tick(1).await;
        assert_eq!(report.enforcement_dispatched, vec!["vol-1".to_string()]);
        yield_until(|| pauser.calls().len() == 1).await;
        tokio::time::advance(LEASE_PAUSE_CONFIRM_TIMEOUT).await;
        yield_until(|| pauser.stop_calls().len() == 1).await;
        wait_enforcement_idle(&renewer, "vol-1").await;

        assert!(
            enforcement_unfenced(&renewer, "vol-1", "vm-1"),
            "a failed stop leaves the VM unfenced and retryable"
        );
        assert!(!enforcement_confirmed(&renewer, "vol-1", "vm-1"));
        let reports = authority.reports();
        assert_eq!(reports.len(), 1, "write_unfenced is reported once");
        assert_eq!(reports[0].0, "vol-1");
        assert_eq!(reports[0].1, 7);
        assert_eq!(
            reports[0].2,
            crate::volume_lease_client::VIOLATION_WRITE_UNFENCED
        );
        assert!(reports[0].3.contains("stop failed"), "{}", reports[0].3);

        // The next tick (the lease is definitively lost) retries the ladder
        // and the report rather than forgetting the unfenced VM. This time the
        // stop hangs too, covering the stop-timeout branch.
        pauser.set_stop_hang(true);
        let retry = renewer.tick(2).await;
        assert_eq!(retry.skipped_lost, 1);
        assert_eq!(retry.enforcement_dispatched, vec!["vol-1".to_string()]);
        yield_until(|| pauser.calls().len() == 2).await;
        tokio::time::advance(LEASE_PAUSE_CONFIRM_TIMEOUT).await;
        yield_until(|| pauser.stop_calls().len() == 2).await;
        tokio::time::advance(LEASE_STOP_CONFIRM_TIMEOUT).await;
        wait_enforcement_idle(&renewer, "vol-1").await;
        assert_eq!(
            pauser.stop_calls(),
            vec!["vm-1".to_string(), "vm-1".to_string()],
            "the unfenced VM is retried on the next tick"
        );
        assert_eq!(authority.reports().len(), 2);
    }

    /// D-CL1 rule 3 data-safety regression: runtime errors are unbounded (the
    /// Cloud Hypervisor adapter embeds a whole `vm.info` response body, up to
    /// 8 MiB, in its parse error) while the control plane refuses a
    /// `write_unfenced` reason over 512 bytes. When pause **and** stop both
    /// fail, the agent must still report a reason the CP accepts, carrying both
    /// stage markers, without losing the full error locally.
    #[tokio::test(start_paused = true)]
    async fn oversized_pause_and_stop_errors_report_a_bounded_reason_with_both_markers() {
        fn oversized_vm_info_error() -> ChvError {
            // Same shape as the adapter's `vm.info` parse error, which embeds
            // the response body verbatim. 8 KiB is a realistic malformed body;
            // the API transport accepts up to 8 MiB. The multibyte payload
            // forces the truncation to land on a UTF-8 character boundary.
            let body = format!("{{\"state\":\"Runn{}END-OF-BODY", "é".repeat(4 * 1024));
            ChvError::Internal {
                reason: format!("failed to parse vm.info response: EOF while parsing: {body}"),
            }
        }

        let logs = warn_capture::WarnCollector::default();
        let _subscriber = tracing::subscriber::set_default(logs.clone());
        let (authority, pauser, cache, mut renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        grant_live(&renewer, "vol-1").await;
        let pause_error = oversized_vm_info_error();
        let stop_error = oversized_vm_info_error();
        let pause_text = pause_error.to_string();
        let stop_text = stop_error.to_string();
        pauser.set_fail(pause_error);
        pauser.set_stop_fail(stop_error);
        authority.push("vol-1", RenewOutcome::Code("NFS_LEASE_STALE"));

        let report = renewer.tick(1).await;
        assert_eq!(report.enforcement_dispatched, vec!["vol-1".to_string()]);
        yield_until(|| pauser.stop_calls().len() == 1).await;
        wait_enforcement_idle(&renewer, "vol-1").await;

        let reports = authority.reports();
        assert_eq!(reports.len(), 1, "the fail-closed report must be sent");
        let reason = &reports[0].3;
        assert!(
            reason.len() <= VIOLATION_REASON_MAX_BYTES,
            "reason is {} bytes, the control plane accepts at most {VIOLATION_REASON_MAX_BYTES}: {reason}",
            reason.len()
        );
        assert!(
            reason.contains("pause failed"),
            "a long pause error must not hide the pause marker: {reason}"
        );
        assert!(
            reason.contains("stop failed"),
            "a long pause error must not crowd out the stop marker: {reason}"
        );
        assert!(
            reason.contains("(truncated)"),
            "the bounded reason must show that it was truncated: {reason}"
        );

        // The full, untruncated errors stay in the local error log.
        let errors = logs.errors();
        for full in [pause_text, stop_text] {
            assert!(
                full.len() > 8 * 1024,
                "the fixture must exceed the control-plane limit"
            );
            assert!(
                errors
                    .iter()
                    .any(|event| event.field("error") == Some(full.as_str())),
                "the full runtime error must be logged at error level"
            );
        }
    }

    /// E07 D-CL1 rule 3: a confirmed pause must leave a **durable** fence so
    /// legacy reconcile cannot start the VM again. The fence names the volume,
    /// the epoch the ladder acted under, and the action; it is written once
    /// after the batch and survives a cache reload.
    #[tokio::test(start_paused = true)]
    async fn confirmed_pause_records_and_persists_a_paused_fence() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache.json");
        let (authority, pauser, cache, mut renewer) = fixture(Some(cache_path.clone())).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        grant_live(&renewer, "vol-1").await;
        authority.push("vol-1", RenewOutcome::Code("NFS_LEASE_STALE"));

        let report = renewer.tick(10_000).await;
        assert_eq!(report.enforcement_dispatched, vec!["vol-1".to_string()]);
        yield_until(|| pauser.calls().len() == 1).await;
        wait_enforcement_idle(&renewer, "vol-1").await;

        let fence = cache
            .lock()
            .await
            .lease_fence("vm-1")
            .cloned()
            .expect("a confirmed pause records a fence");
        assert_eq!(fence.volume_id, "vol-1");
        assert_eq!(fence.epoch, 7);
        assert_eq!(fence.action, LeaseFenceAction::Paused);
        assert_eq!(fence.action.as_str(), "paused");
        assert!(
            fence.at_unix_ms > 0,
            "the fence records when enforcement ran"
        );

        let reloaded = NodeCache::load(&cache_path).await.expect("reload cache");
        assert_eq!(
            reloaded.lease_fence("vm-1").map(|f| f.action),
            Some(LeaseFenceAction::Paused),
            "the fence must survive a restart, not just this process"
        );
    }

    /// Same contract for the D-CL1 hard-stop fallback: an unconfirmed pause
    /// followed by a confirmed stop records a `stopped` fence (not `paused`).
    #[tokio::test(start_paused = true)]
    async fn confirmed_stop_after_unconfirmed_pause_records_a_stopped_fence() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache.json");
        let (authority, pauser, cache, mut renewer) = fixture(Some(cache_path.clone())).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        grant_live(&renewer, "vol-1").await;
        pauser.set_hang(true);
        authority.push("vol-1", RenewOutcome::Code("NFS_LEASE_STALE"));

        let report = renewer.tick(1).await;
        assert_eq!(report.enforcement_dispatched, vec!["vol-1".to_string()]);
        yield_until(|| pauser.calls().len() == 1).await;
        tokio::time::advance(LEASE_PAUSE_CONFIRM_TIMEOUT).await;
        yield_until(|| pauser.stop_calls().len() == 1).await;
        wait_enforcement_idle(&renewer, "vol-1").await;

        let fence = cache
            .lock()
            .await
            .lease_fence("vm-1")
            .cloned()
            .expect("a confirmed stop records a fence");
        assert_eq!(fence.action, LeaseFenceAction::Stopped);
        assert!(
            authority.reports().is_empty(),
            "a confirmed stop is a fence, not a write_unfenced report"
        );
        let reloaded = NodeCache::load(&cache_path).await.expect("reload cache");
        assert_eq!(
            reloaded.lease_fence("vm-1").map(|f| f.action),
            Some(LeaseFenceAction::Stopped)
        );
    }

    /// When neither pause nor stop is confirmed the fence must still be
    /// durable and must say `unfenced`, so reconcile refuses to start the VM
    /// even though enforcement could not make it stop executing.
    #[tokio::test(start_paused = true)]
    async fn unconfirmed_pause_and_stop_records_an_unfenced_fence() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache.json");
        let (authority, pauser, cache, mut renewer) = fixture(Some(cache_path.clone())).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        grant_live(&renewer, "vol-1").await;
        pauser.set_hang(true);
        pauser.set_stop_fail(ChvError::Internal {
            reason: "vmm gone".to_string(),
        });
        authority.push("vol-1", RenewOutcome::Code("NFS_LEASE_STALE"));

        let report = renewer.tick(1).await;
        assert_eq!(report.enforcement_dispatched, vec!["vol-1".to_string()]);
        yield_until(|| pauser.calls().len() == 1).await;
        tokio::time::advance(LEASE_PAUSE_CONFIRM_TIMEOUT).await;
        yield_until(|| pauser.stop_calls().len() == 1).await;
        wait_enforcement_idle(&renewer, "vol-1").await;

        let fence = cache
            .lock()
            .await
            .lease_fence("vm-1")
            .cloned()
            .expect("an unfenced VM still records a fence");
        assert_eq!(fence.action, LeaseFenceAction::Unfenced);
        assert_eq!(
            authority.reports().len(),
            1,
            "the write_unfenced report still runs alongside the fence"
        );
        let reloaded = NodeCache::load(&cache_path).await.expect("reload cache");
        assert_eq!(
            reloaded.lease_fence("vm-1").map(|f| f.action),
            Some(LeaseFenceAction::Unfenced)
        );
    }

    /// E09 (spec §5.6 item 4): a destination's prepared ticket grants no
    /// write authority, so the tick must not renew it, count a failure for
    /// it, or hand it to the pause → stop → write_unfenced ladder. Without a
    /// local standby open it is not even a promotion candidate. A definitive
    /// loss outcome queued for it must never be consumed.
    #[tokio::test]
    async fn prepared_hint_is_never_renewed_or_enforced() {
        let (authority, pauser, cache, mut renewer) = fixture(None).await;
        attach(&cache, "vm-1", "vol-prepared").await;
        let mut prepared = hint("vol-prepared", 8, "nfs");
        prepared.purpose = crate::cache::LEASE_HINT_PURPOSE_HANDOFF_PREPARE.to_string();
        put_hint(&cache, "vol-prepared", prepared.clone()).await;
        // If the tick ever renewed this hint it would see a definitive loss
        // and dispatch enforcement.
        authority.push("vol-prepared", RenewOutcome::Code("NFS_LEASE_STALE"));

        let report = renewer.tick(200_000).await;

        assert_eq!(report.renewed, 0);
        assert_eq!(report.failed, 0);
        assert_eq!(report.lost, Vec::<String>::new());
        assert_eq!(report.promoted, 0);
        assert_eq!(report.promotion_deferred, 0);
        assert_eq!(
            report.enforcement_dispatched,
            Vec::<String>::new(),
            "a prepared ticket is never an enforcement input"
        );
        assert!(
            authority.calls.lock().unwrap().is_empty(),
            "a prepared ticket is never renewed"
        );
        assert!(
            authority.releases.lock().unwrap().is_empty(),
            "the tick has no reason to release a prepared ticket"
        );
        assert!(pauser.calls().is_empty());
        assert!(authority.reports().is_empty());
        assert_eq!(
            cache
                .lock()
                .await
                .volume_leases
                .get("vol-prepared")
                .cloned(),
            Some(prepared),
            "the hint is left exactly as it was"
        );
    }

    /// E09 restart replay: a persisted promoted write hint plus the rebuilt
    /// destination attachment projection must verify through CP `get` and
    /// reconstruct a live open, so the renewal tick does not mistake the
    /// active destination grant for an orphan and release it.
    #[tokio::test]
    async fn promoted_write_replay_after_restart_is_not_orphan_released() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache.json");
        {
            let mut cache = NodeCache::new("node-1");
            cache.observe_vm_attachment("vm-1", &["vol-1".to_string()], &[]);
            cache
                .volume_leases
                .insert("vol-1".to_string(), hint("vol-1", 8, "nfs"));
            cache.save(&cache_path).await.unwrap();
        }
        let cache = Arc::new(Mutex::new(NodeCache::load(&cache_path).await.unwrap()));
        let authority = Arc::new(MockAuthority::new());
        authority.acquire_epoch.store(8, Ordering::SeqCst);
        *authority.get_row.lock().unwrap() = Some(lease(
            "vol-1",
            "node-1",
            8,
            chv_common::now_unix_ms() + crate::volume_lease_renewal::LEASE_TTL_MS,
        ));
        let manager = VolumeLeaseManager::new(
            authority.clone(),
            Arc::new(MockWitness::default()),
            "node-1",
            cache.clone(),
            Some(cache_path),
        );
        let mut renewer = VolumeLeaseRenewer::new(manager, Arc::new(MockPauser::new()));
        assert_eq!(
            renewer.manager.promote_prepared("vol-1").await.unwrap(),
            Promotion::Promoted
        );
        assert_eq!(renewer.manager.current_open_epoch("vol-1"), Some(8));

        let report = renewer.tick(200_000).await;
        assert_eq!(report.released_orphaned, 0);
        assert_eq!(report.renewed, 1);
        assert!(
            authority.releases.lock().unwrap().is_empty(),
            "an active destination grant must not be orphan-released"
        );
        assert!(cache.lock().await.volume_leases.contains_key("vol-1"));
    }

    /// E09 restart promotion: a still-prepared durable ticket has no
    /// in-process standby open after reload, but the attachment projection is
    /// real proof of a destination open. The first promotion must establish a
    /// non-zero live open so renewal renews rather than releasing the grant.
    #[tokio::test]
    async fn reloaded_prepared_hint_promotion_restores_live_authority_for_renewal() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache.json");
        {
            let mut cache = NodeCache::new("node-1");
            cache.observe_vm_attachment("vm-1", &["vol-1".to_string()], &[]);
            let mut prepared = hint("vol-1", 8, "nfs");
            prepared.purpose = crate::cache::LEASE_HINT_PURPOSE_HANDOFF_PREPARE.to_string();
            cache.volume_leases.insert("vol-1".to_string(), prepared);
            cache.save(&cache_path).await.unwrap();
        }
        let cache = Arc::new(Mutex::new(NodeCache::load(&cache_path).await.unwrap()));
        let authority = Arc::new(MockAuthority::new());
        authority.acquire_epoch.store(8, Ordering::SeqCst);
        let manager = VolumeLeaseManager::new(
            authority.clone(),
            Arc::new(MockWitness::default()),
            "node-1",
            cache.clone(),
            Some(cache_path),
        );
        let mut renewer = VolumeLeaseRenewer::new(manager, Arc::new(MockPauser::new()));
        assert_eq!(
            renewer.manager.promote_prepared("vol-1").await.unwrap(),
            Promotion::Promoted
        );
        assert_eq!(renewer.manager.current_open_epoch("vol-1"), Some(8));
        assert!(renewer.manager.has_live_open("vol-1"));

        let report = renewer.tick(200_000).await;
        assert_eq!(report.released_orphaned, 0);
        assert_eq!(report.renewed, 1);
        assert!(authority.releases.lock().unwrap().is_empty());
        assert_eq!(
            cache
                .lock()
                .await
                .volume_leases
                .get("vol-1")
                .map(|hint| hint.is_prepared()),
            Some(false)
        );
    }

    /// E09 restart promotion with no attachment/open evidence: promotion must
    /// not fabricate a zero-live grant, renewal must not orphan-release it, and
    /// a later confirmed attach establishes live-open accounting so subsequent
    /// verification/renewal continue without releasing the grant.
    #[tokio::test]
    async fn reloaded_prepared_promotion_without_evidence_renews_after_confirmed_attach() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache.json");
        {
            let mut cache = NodeCache::new("node-1");
            let mut prepared = hint("vol-1", 8, "nfs");
            prepared.purpose = crate::cache::LEASE_HINT_PURPOSE_HANDOFF_PREPARE.to_string();
            cache.volume_leases.insert("vol-1".to_string(), prepared);
            cache.save(&cache_path).await.unwrap();
        }
        let cache = Arc::new(Mutex::new(NodeCache::load(&cache_path).await.unwrap()));
        let authority = Arc::new(MockAuthority::new());
        authority.acquire_epoch.store(8, Ordering::SeqCst);
        let manager = VolumeLeaseManager::new(
            authority.clone(),
            Arc::new(MockWitness::default()),
            "node-1",
            cache.clone(),
            Some(cache_path),
        );
        let mut renewer = VolumeLeaseRenewer::new(manager, Arc::new(MockPauser::new()));
        assert_eq!(
            renewer.manager.promote_prepared("vol-1").await.unwrap(),
            Promotion::Promoted
        );
        assert_eq!(renewer.manager.current_open_epoch("vol-1"), None);
        assert!(!renewer.manager.has_live_open("vol-1"));

        let report = renewer.tick(200_000).await;
        assert_eq!(report.released_orphaned, 0);
        assert_eq!(report.renewed, 1);
        assert!(authority.releases.lock().unwrap().is_empty());
        assert!(cache.lock().await.volume_leases.contains_key("vol-1"));

        renewer.manager.mark_attached("vol-1", "vm-1");
        assert_eq!(renewer.manager.current_open_epoch("vol-1"), Some(8));
        assert!(renewer.manager.has_live_open("vol-1"));
        assert!(renewer.manager.is_attached("vol-1", "vm-1"));
        let acquires_before = authority.calls.lock().unwrap().len();
        *authority.get_row.lock().unwrap() = Some(lease(
            "vol-1",
            "node-1",
            8,
            chv_common::now_unix_ms() + crate::volume_lease_renewal::LEASE_TTL_MS,
        ));
        assert_eq!(
            renewer
                .manager
                .promote_or_verify_prepared("vol-1", "op-activate")
                .await
                .unwrap(),
            Promotion::Promoted
        );
        assert_eq!(
            authority.calls.lock().unwrap().len(),
            acquires_before,
            "verification never renews or acquires"
        );
        let next = renewer.tick(400_000).await;
        assert_eq!(next.released_orphaned, 0);
        assert_eq!(next.renewed, 1);
        assert!(authority.releases.lock().unwrap().is_empty());
        assert!(cache.lock().await.volume_leases.contains_key("vol-1"));
    }

    /// A prepared ticket left behind when both the hint persist and its
    /// immediate rollback release failed must be retried by the renewal
    /// worker without a local standby open and without renewing/fencing it.
    #[tokio::test]
    async fn renewal_retries_releasing_orphaned_prepared_ticket() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocked");
        std::fs::write(&blocker, b"not a directory").unwrap();
        let cache_path = blocker.join("cache.json");
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let authority = Arc::new(MockAuthority::new());
        authority.acquire_epoch.store(7, Ordering::SeqCst);
        *authority.release_error.lock().unwrap() = Some(ChvError::ControlPlaneUnavailable {
            reason: "cp down".to_string(),
        });
        let manager = VolumeLeaseManager::new(
            authority.clone(),
            Arc::new(MockWitness::default()),
            "node-1",
            cache.clone(),
            Some(cache_path),
        );
        manager
            .acquire_handoff_prepare("vol-1", "op-prepare")
            .await
            .expect_err("persist failure");
        assert!(!manager.has_prepared_open("vol-1"));
        assert!(manager.has_pending_prepared_release("vol-1", 7));
        assert_eq!(
            cache
                .lock()
                .await
                .volume_leases
                .get("vol-1")
                .map(|hint| (hint.epoch, hint.is_prepared())),
            Some((7, true))
        );

        let mut renewer = VolumeLeaseRenewer::new(manager, Arc::new(MockPauser::new()));
        let report = renewer.tick(200_000).await;
        assert_eq!(report.released_orphaned, 1);
        assert_eq!(report.renewed, 0);
        assert_eq!(report.failed, 0);
        assert!(report.enforcement_dispatched.is_empty());
        assert_eq!(
            authority.releases.lock().unwrap().as_slice(),
            [
                (
                    "vol-1".to_string(),
                    7,
                    "lease_hint_persist_failed".to_string()
                ),
                (
                    "vol-1".to_string(),
                    7,
                    REASON_PENDING_RELEASE_RETRY.to_string()
                )
            ]
        );
        assert!(!cache.lock().await.volume_leases.contains_key("vol-1"));
        assert!(!renewer.manager.has_pending_prepared_release("vol-1", 7));
    }

    /// E09 renewal-worker race: the renewal pass promotes a prepared ticket
    /// first; the activation observation that follows sees an already-promoted
    /// write hint and must still re-verify as `Promoted` without a second
    /// acquire or an orphan release on the next tick.
    #[tokio::test]
    async fn renewal_promotion_race_reverifies_and_renews_without_orphan_release() {
        let (authority, _pauser, cache, mut renewer) = fixture(None).await;
        authority.acquire_epoch.store(8, Ordering::SeqCst);
        attach(&cache, "vm-1", "vol-1").await;
        let mut prepared = hint("vol-1", 8, "nfs");
        prepared.purpose = crate::cache::LEASE_HINT_PURPOSE_HANDOFF_PREPARE.to_string();
        put_hint(&cache, "vol-1", prepared).await;
        renewer.manager.note_prepared_open("vol-1");
        *authority.get_row.lock().unwrap() = Some(lease(
            "vol-1",
            "node-1",
            8,
            chv_common::now_unix_ms() + crate::volume_lease_renewal::LEASE_TTL_MS,
        ));

        let promoted = renewer.tick(1_000).await;
        assert_eq!(promoted.promoted, 1);
        assert_eq!(
            renewer.manager.promote_prepared("vol-1").await.unwrap(),
            Promotion::Promoted
        );
        assert_eq!(renewer.manager.current_open_epoch("vol-1"), Some(8));

        let next = renewer.tick(2_000).await;
        assert_eq!(next.released_orphaned, 0);
        assert_eq!(next.renewed, 1);
        assert!(authority.releases.lock().unwrap().is_empty());
        assert!(cache.lock().await.volume_leases.contains_key("vol-1"));
    }

    /// #1396: the renewal worker is a second promotion path. A prepared hint
    /// carrying the destination definition's explicit attachment id must drive
    /// witness promotion with that exact id even though the tick calls
    /// `promote_prepared` without a caller identity, and the promoted hint
    /// must retain it for later verification.
    #[tokio::test]
    async fn renewal_promotes_prepared_ticket_with_explicit_attachment_id() {
        let authority = Arc::new(MockAuthority::new());
        authority.acquire_epoch.store(8, Ordering::SeqCst);
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let witness = Arc::new(MockWitness::default());
        let manager = VolumeLeaseManager::new(
            authority.clone(),
            witness.clone(),
            "node-1",
            cache.clone(),
            None,
        );
        let explicit_attachment_id = "disk-shared-7";
        let prepared = manager
            .reserve_handoff_prepare_with_options_and_attachment(
                "vol-1",
                "nfs",
                "/mnt/chv-shared/vol-1.img",
                &HashMap::new(),
                "op-prepare",
                Some(explicit_attachment_id),
            )
            .await
            .expect("prepared ticket");
        assert_eq!(
            prepared.attachment_id.as_deref(),
            Some(explicit_attachment_id)
        );
        assert!(prepared.is_prepared());
        assert_eq!(
            cache
                .lock()
                .await
                .volume_leases
                .get("vol-1")
                .and_then(|hint| hint.attachment_id.as_deref()),
            Some(explicit_attachment_id)
        );
        assert_eq!(manager.prepared_open_count("vol-1"), 1);

        let mut renewer = VolumeLeaseRenewer::new(manager.clone(), Arc::new(MockPauser::new()));
        let report = renewer.tick(1_000).await;
        assert_eq!(report.promoted, 1);
        assert_eq!(report.promotion_deferred, 0);
        assert_eq!(
            witness.promote_attachment_ids.lock().unwrap().as_slice(),
            &[Some(explicit_attachment_id.to_string())],
            "the renewal promotion path must replay the hint's explicit attachment id"
        );
        assert!(witness.releases.lock().unwrap().is_empty());
        let promoted = cache
            .lock()
            .await
            .volume_leases
            .get("vol-1")
            .cloned()
            .expect("promoted hint");
        assert!(!promoted.is_prepared());
        assert_eq!(
            promoted.attachment_id.as_deref(),
            Some(explicit_attachment_id)
        );
        assert_eq!(promoted.epoch, 8);
        assert_eq!(manager.current_open_epoch("vol-1"), Some(8));

        assert_eq!(
            manager.promote_prepared("vol-1").await.unwrap(),
            Promotion::Promoted
        );
        assert_eq!(
            witness.promote_attachment_ids.lock().unwrap().as_slice(),
            &[
                Some(explicit_attachment_id.to_string()),
                Some(explicit_attachment_id.to_string()),
            ],
            "verification after renewal promotion must keep the same explicit attachment id"
        );
    }

    /// E09: once the source has handed the volume off its cached E row is
    /// stale by design. The marker stops renewal and the enforcement ladder
    /// immediately, without releasing the CP row or the witness (both now
    /// belong to the destination).
    #[tokio::test]
    async fn mark_handed_off_stops_renewal_and_enforcement_without_releasing_authority() {
        let (authority, pauser, cache, mut renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        // If renewal still ran, this refusal would dispatch the ladder.
        authority.push("vol-1", RenewOutcome::Code("NFS_LEASE_STALE"));

        assert_eq!(renewer.manager.mark_handed_off("vm-1").await, 1);
        assert!(
            cache
                .lock()
                .await
                .volume_leases
                .get("vol-1")
                .unwrap()
                .handed_off
        );

        let report = renewer.tick(200_000).await;

        assert_eq!(report.renewed, 0);
        assert_eq!(report.failed, 0);
        assert_eq!(report.enforcement_dispatched, Vec::<String>::new());
        assert!(
            authority.calls.lock().unwrap().is_empty(),
            "a handed-off hint is never renewed"
        );
        assert!(
            authority.releases.lock().unwrap().is_empty(),
            "the renewal tick must not send a stale E release"
        );
        assert!(pauser.calls().is_empty());
        assert!(authority.reports().is_empty());
        assert!(
            cache.lock().await.volume_leases.contains_key("vol-1"),
            "the marker only suppresses the tick; cleanup removes the hint"
        );
    }

    /// Issue #1395 HIGH: a stale historical association/reminder on an
    /// unrelated VM must not retire the live owner's write hint or prevent
    /// its renewal worker from renewing it.
    #[tokio::test]
    async fn stale_association_does_not_stop_live_owner_renewal() {
        let (authority, pauser, cache, mut renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-new", "vol-1").await;
        {
            let mut guard = cache.lock().await;
            let stale = std::collections::BTreeSet::from(["vol-1".to_string()]);
            guard
                .vm_volume_associations
                .insert("vm-old".to_string(), stale.clone());
            guard
                .source_migration_volume_reminders
                .insert("vm-old".to_string(), stale);
        }
        assert_eq!(
            renewer.manager.mark_handed_off("vm-old").await,
            0,
            "the stale owner cannot retire the new owner's hint"
        );
        authority.push("vol-1", RenewOutcome::Ok(1_700_000_099_000));

        let report = renewer.tick(1_000).await;

        assert_eq!(report.renewed, 1);
        assert_eq!(report.failed, 0);
        assert!(report.enforcement_dispatched.is_empty());
        assert!(pauser.calls().is_empty());
        let guard = cache.lock().await;
        let hint = guard.volume_leases.get("vol-1").expect("hint retained");
        assert!(!hint.handed_off, "the live owner's hint stays writable");
        assert_eq!(hint.expires_unix_ms, 1_700_000_099_000);
        assert_eq!(guard.vm_has_handed_off_hint("vm-new"), None);
    }

    /// Issue #1395 review: a renewal RPC already in flight when the source is
    /// marked handed off must be discarded after the RPC returns. A definitive
    /// loss from that stale epoch must not record loss state or dispatch
    /// enforcement over a VM whose authority was handed to the destination.
    #[tokio::test]
    async fn in_flight_renewal_crossing_handed_off_is_discarded_without_enforcement() {
        let (authority, pauser, cache, renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        let manager = renewer.manager.clone();
        assert_eq!(grant_live(&renewer, "vol-1").await, 7);

        let gate = authority.install_gate();
        authority.push(
            "vol-1",
            RenewOutcome::AwaitThen(Box::new(RenewOutcome::Code("NFS_LEASE_STALE"))),
        );
        let renewer = Arc::new(Mutex::new(renewer));
        let tick = {
            let renewer = renewer.clone();
            tokio::spawn(async move { renewer.lock().await.tick(1_000).await })
        };
        yield_until(|| authority.call_count() == 1).await;

        assert_eq!(manager.mark_handed_off("vm-1").await, 1);
        gate.notify_one();

        let report = tick.await.expect("tick completes");
        assert_eq!(
            report.stale_discarded, 1,
            "the retired epoch's renewal result must be discarded"
        );
        assert_eq!(report.renewed, 0);
        assert_eq!(report.lost, Vec::<String>::new());
        assert_eq!(report.failed, 0);
        assert!(
            report.enforcement_dispatched.is_empty(),
            "a handed-off hint must not dispatch enforcement"
        );
        assert!(pauser.calls().is_empty());
        assert!(authority.reports().is_empty());
        {
            let guard = renewer.lock().await;
            assert!(
                !guard.state.contains_key("vol-1"),
                "no failure episode state may be written for the retired hint"
            );
        }
        let cache = cache.lock().await;
        let hint = cache.volume_leases.get("vol-1").expect("hint retained");
        assert!(hint.handed_off);
    }

    /// A successful renewal result that crosses retirement must also be
    /// discarded and must not mutate the handed-off hint's cached expiry.
    #[tokio::test]
    async fn in_flight_successful_renewal_crossing_handed_off_is_discarded() {
        let (authority, _pauser, cache, renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        let manager = renewer.manager.clone();
        assert_eq!(grant_live(&renewer, "vol-1").await, 7);
        let before_expiry = cache
            .lock()
            .await
            .volume_leases
            .get("vol-1")
            .expect("hint")
            .expires_unix_ms;

        let gate = authority.install_gate();
        authority.push(
            "vol-1",
            RenewOutcome::AwaitThen(Box::new(RenewOutcome::Ok(before_expiry + 999_999))),
        );
        let renewer = Arc::new(Mutex::new(renewer));
        let tick = {
            let renewer = renewer.clone();
            tokio::spawn(async move { renewer.lock().await.tick(1_000).await })
        };
        yield_until(|| authority.call_count() == 1).await;

        assert_eq!(manager.mark_handed_off("vm-1").await, 1);
        gate.notify_one();

        let report = tick.await.expect("tick completes");
        assert_eq!(report.stale_discarded, 1);
        assert_eq!(report.renewed, 0);
        assert_eq!(report.failed, 0);
        let cache = cache.lock().await;
        let hint = cache.volume_leases.get("vol-1").expect("hint retained");
        assert!(hint.handed_off);
        assert_eq!(
            hint.expires_unix_ms, before_expiry,
            "the retired hint must not be mutated by the in-flight success"
        );
    }

    /// Enforcement re-validates the hint before every VM action. A handed-off
    /// source hint or a prepared destination ticket invalidates the episode
    /// even though both still carry the old/unpromoted epoch.
    #[tokio::test]
    async fn enforcement_epoch_is_not_current_for_handed_off_or_prepared_hint() {
        let (_authority, _pauser, cache, renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        assert_eq!(grant_live(&renewer, "vol-1").await, 7);
        let job = EnforcementJob {
            volume_id: "vol-1".to_string(),
            epoch: 7,
            reason: "test",
            token: 1,
        };
        assert!(enforcement_epoch_is_current(&renewer.manager, &job).await);

        assert_eq!(renewer.manager.mark_handed_off("vm-1").await, 1);
        assert!(
            !enforcement_epoch_is_current(&renewer.manager, &job).await,
            "a handed-off hint must not be enforceable"
        );

        let mut prepared = hint("vol-1", 7, "nfs");
        prepared.purpose = crate::cache::LEASE_HINT_PURPOSE_HANDOFF_PREPARE.to_string();
        cache
            .lock()
            .await
            .volume_leases
            .insert("vol-1".to_string(), prepared);
        assert!(
            !enforcement_epoch_is_current(&renewer.manager, &job).await,
            "a prepared ticket must not be enforceable"
        );
    }
}

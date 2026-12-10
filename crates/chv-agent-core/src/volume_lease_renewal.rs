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
//!   worker retries the epoch-checked release instead. Without a confirmed
//!   close (for example a hint restored after a restart) it keeps renewing the
//!   safe direction until reconcile acts.
//! * **Self-pause, never release.** When renewal definitively loses authority
//!   (`NFS_LEASE_STALE`/`FENCED`/`SUSPECT`) or has not succeeded for longer
//!   than [`LEASE_TTL_MS`] (`t_self_pause`), every VM the cache records as
//!   attached to that volume is paused through the local Cloud Hypervisor
//!   API. The lease is deliberately **not** released: this node may still
//!   have the disk open, so handing authority away would be the unsafe
//!   direction. A definitively lost lease is never retried.
//! * **Expiry alone never transfers authority.** The worker only pauses local
//!   writers; it never grants, steals, or releases on another holder's behalf.
//!
//! Pause is idempotent: a VM that is already paused/stopped is a no-op, not an
//! error, and this path never stops or deletes a VM. Every enforcement action
//! logs at `warn` with the stable [`NFS_LEASE_SELF_PAUSED_MARKER`] marker so
//! operators can alert on it.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chv_errors::ChvError;
use chv_hypervisor_api::HypervisorAdapter;
use tokio::sync::Mutex;

use crate::cache::LeaseRecordHint;
use crate::vm_runtime::VmRuntime;
use crate::volume_lease_client::{
    is_definitive_lease_loss, VolumeLeaseManager, REASON_PENDING_RELEASE_RETRY,
};

/// Lease TTL from D-CL1 §"Expiry, renewal, and runtime enforcement".
pub const LEASE_TTL_MS: i64 = 30_000;

/// Renewal cadence: TTL/3, i.e. every 10 s for the 30 s TTL.
pub const LEASE_RENEW_INTERVAL: Duration = Duration::from_secs(10);

/// Stable, greppable marker for every local self-pause enforcement action.
pub const NFS_LEASE_SELF_PAUSED_MARKER: &str = "NFS_LEASE_SELF_PAUSED:";

/// A single renewal tick must finish well inside the cadence; a hung CP RPC or
/// pauser is abandoned so the supervisor can keep ticking.
const LEASE_TICK_TIMEOUT: Duration = Duration::from_secs(5);

/// Result of pausing one VM for lease enforcement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeasePauseOutcome {
    /// The VM was running and is now paused.
    Paused,
    /// The VM was already paused/stopped/absent; no action was needed.
    AlreadyNotRunning,
}

/// Local VM pause surface used by the renewal worker.
///
/// A trait keeps agent-core tests free of a live Cloud Hypervisor and makes
/// the "already paused is a no-op" rule explicit.
#[async_trait]
pub trait LeaseVmPauser: Send + Sync {
    async fn pause_for_lease_loss(&self, vm_id: &str) -> Result<LeasePauseOutcome, ChvError>;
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
            // idempotent here rather than an error.
            Ok(_) => Ok(LeasePauseOutcome::AlreadyNotRunning),
            Err(ChvError::NotFound { .. }) => Ok(LeasePauseOutcome::AlreadyNotRunning),
            Err(error) => Err(error),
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
            Ok(_) => Ok(LeasePauseOutcome::AlreadyNotRunning),
            Err(ChvError::NotFound { .. }) => Ok(LeasePauseOutcome::AlreadyNotRunning),
            Err(error) => Err(error),
        }
    }
}

/// Per-volume renewal bookkeeping. The map is keyed by volume id.
#[derive(Debug, Default, Clone)]
struct VolumeRenewalState {
    /// Epoch this state belongs to. A new grant/epoch resets the episode so a
    /// lost old lease never suppresses renewal of newly acquired authority.
    lease_epoch: u64,
    /// First failed renewal since the last success; drives `t_self_pause`.
    first_failure_unix_ms: Option<i64>,
    /// Definitive loss observed: stop renewing this volume, keep the hint.
    lost: bool,
    /// Self-pause already triggered, so an enforcement tick logs/pauses once.
    self_paused: bool,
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
    /// VM ids paused (or found already not running) by this tick.
    pub self_paused: Vec<String>,
    /// Volumes skipped because a definitive loss was already recorded.
    pub skipped_lost: usize,
    /// Orphaned cached leases (no live open) released instead of renewed.
    pub released_orphaned: usize,
    /// Orphaned cached leases whose release failed; retried next tick.
    pub release_failed: usize,
}

/// The renewal worker's state: the lease manager plus a local pause surface.
pub struct VolumeLeaseRenewer {
    manager: VolumeLeaseManager,
    pauser: Arc<dyn LeaseVmPauser>,
    state: HashMap<String, VolumeRenewalState>,
}

impl VolumeLeaseRenewer {
    pub fn new(manager: VolumeLeaseManager, pauser: Arc<dyn LeaseVmPauser>) -> Self {
        Self {
            manager,
            pauser,
            state: HashMap::new(),
        }
    }

    /// Renew every cached `nfs` lease once. `now_unix_ms` is passed in so tests
    /// can advance time without sleeping.
    pub async fn tick(&mut self, now_unix_ms: i64) -> RenewalTickReport {
        let mut report = RenewalTickReport::default();
        for (volume_id, hint) in self.manager.cached_leases().await {
            // Only class `nfs` opens ever acquire a hint. Guard anyway so a
            // corrupted/hand-written cache can never make this loop touch a
            // local/lvm/ceph/iscsi volume.
            if hint.backend_class != "nfs" {
                continue;
            }

            // A cached hint whose live opens reached zero is unresolved
            // authority left by a confirmed close whose CP release failed.
            // Renewing it would keep a dead lease alive and block another
            // node, so retry the release instead. This is idempotent and
            // epoch-checked; a failure is retried on the next tick and never
            // falls back to renewal.
            match self
                .manager
                .release_if_orphaned(&volume_id, REASON_PENDING_RELEASE_RETRY)
                .await
            {
                Ok(false) => {}
                Ok(true) => {
                    report.released_orphaned += 1;
                    self.state.remove(&volume_id);
                    tracing::info!(
                        volume_id,
                        epoch = hint.epoch,
                        "released a class nfs volume lease with no live open instead of renewing it"
                    );
                    continue;
                }
                Err(error) => {
                    report.release_failed += 1;
                    tracing::warn!(
                        volume_id,
                        epoch = hint.epoch,
                        error = %error,
                        "class nfs volume lease has no live open and its release failed; not renewing it"
                    );
                    continue;
                }
            }

            // Snapshot the state instead of removing it. The supervisor aborts
            // a tick that exceeds `LEASE_TICK_TIMEOUT`; if this future is
            // dropped mid-await, the stored state must be exactly what it was
            // before the tick, so an interrupted failure episode keeps its
            // `first_failure_unix_ms` and an interrupted self-pause stays
            // unhandled (and is retried next tick). The updated snapshot is
            // written back only after this volume's tick finishes.
            let mut state = self.state.get(&volume_id).cloned().unwrap_or_default();
            if state.lease_epoch != hint.epoch {
                // A different grant (release then re-acquire) is a new
                // enforcement episode; never carry "lost"/"paused" across
                // epochs.
                state = VolumeRenewalState {
                    lease_epoch: hint.epoch,
                    ..VolumeRenewalState::default()
                };
            }
            if state.lost {
                report.skipped_lost += 1;
                self.state.insert(volume_id, state);
                continue;
            }

            match self.manager.renew(&volume_id, hint.epoch).await {
                Ok(lease) => {
                    state.first_failure_unix_ms = None;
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
                    report.lost.push(volume_id.clone());
                    tracing::warn!(
                        volume_id,
                        epoch = hint.epoch,
                        error = %error,
                        "volume lease authority lost; not renewing or releasing it"
                    );
                    self.self_pause(
                        &volume_id,
                        &hint,
                        "authority_lost",
                        &error,
                        &mut state,
                        &mut report,
                    )
                    .await;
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
                        self.self_pause(
                            &volume_id,
                            &hint,
                            "renewal_failed",
                            &error,
                            &mut state,
                            &mut report,
                        )
                        .await;
                    }
                }
            }
            self.state.insert(volume_id, state);
        }
        report
    }

    /// Pause every VM the cache records as attached to `volume_id`. Idempotent
    /// per volume: a later tick does not repeat the action. Never releases the
    /// lease, never stops/deletes the VM.
    async fn self_pause(
        &self,
        volume_id: &str,
        hint: &LeaseRecordHint,
        reason: &str,
        error: &ChvError,
        state: &mut VolumeRenewalState,
        report: &mut RenewalTickReport,
    ) {
        if state.self_paused {
            return;
        }
        let vms = self.manager.attached_vms(volume_id).await;
        if vms.is_empty() {
            tracing::debug!(
                volume_id,
                epoch = hint.epoch,
                reason,
                error = %error,
                "volume lease enforcement triggered but no VM is attached; keeping the lease"
            );
            state.self_paused = true;
            return;
        }
        let mut all_confirmed = true;
        for vm_id in vms {
            match self.pauser.pause_for_lease_loss(&vm_id).await {
                Ok(LeasePauseOutcome::Paused) => {
                    report.self_paused.push(vm_id.clone());
                    tracing::warn!(
                        volume_id,
                        epoch = hint.epoch,
                        vm = %vm_id,
                        reason,
                        error = %error,
                        "{} paused vm {vm_id} on volume {volume_id} at epoch {} after failed renewal ({reason})",
                        NFS_LEASE_SELF_PAUSED_MARKER,
                        hint.epoch
                    );
                }
                Ok(LeasePauseOutcome::AlreadyNotRunning) => {
                    report.self_paused.push(vm_id.clone());
                    tracing::warn!(
                        volume_id,
                        epoch = hint.epoch,
                        vm = %vm_id,
                        reason,
                        error = %error,
                        "{} vm {vm_id} on volume {volume_id} at epoch {} was already paused/stopped ({reason}); no action",
                        NFS_LEASE_SELF_PAUSED_MARKER,
                        hint.epoch
                    );
                }
                Err(pause_error) => {
                    // D-CL1 would stop the VM if pause cannot be confirmed.
                    // This slice deliberately does not stop/delete; it logs
                    // loudly, leaves the VM for the stop/ascertain slice, and
                    // retries the pause on the next tick.
                    all_confirmed = false;
                    tracing::warn!(
                        volume_id,
                        epoch = hint.epoch,
                        vm = %vm_id,
                        reason,
                        error = %pause_error,
                        "{} failed to pause vm {vm_id} on volume {volume_id} at epoch {} after failed renewal ({reason}); lease kept, vm not stopped",
                        NFS_LEASE_SELF_PAUSED_MARKER,
                        hint.epoch
                    );
                }
            }
        }
        // A volume with no attached VM counts as handled for this enforcement
        // episode. A pause error leaves the episode open so the next tick
        // retries; the lease hint is retained in either case.
        state.self_paused = all_confirmed;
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
    let renewer = Arc::new(Mutex::new(VolumeLeaseRenewer::new(manager, pauser)));
    tokio::spawn(async move {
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
    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex as StdMutex;

    use control_plane_node_api::control_plane_node_api as proto;

    use crate::cache::NodeCache;
    use crate::volume_lease_client::{LeaseWitnessReleaser, VolumeLeaseAuthority};

    #[derive(Clone, Debug)]
    enum RenewOutcome {
        Ok(i64),
        Unavailable,
        Code(&'static str),
        /// Never completes; used to model a hung RPC/tick that the supervisor
        /// aborts after `LEASE_TICK_TIMEOUT`.
        Hang,
    }

    struct MockAuthority {
        outcomes: StdMutex<HashMap<String, VecDeque<RenewOutcome>>>,
        calls: StdMutex<Vec<(String, u64)>>,
        acquire_epoch: AtomicU64,
        releases: StdMutex<Vec<(String, u64, String)>>,
        release_error: StdMutex<Option<ChvError>>,
    }

    impl MockAuthority {
        fn new() -> Self {
            Self {
                outcomes: StdMutex::new(HashMap::new()),
                calls: StdMutex::new(Vec::new()),
                acquire_epoch: AtomicU64::new(7),
                releases: StdMutex::new(Vec::new()),
                release_error: StdMutex::new(None),
            }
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
            _purpose: proto::VolumeLeasePurpose,
        ) -> Result<proto::VolumeLease, ChvError> {
            let epoch = self.acquire_epoch.load(Ordering::SeqCst);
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

        async fn get(&self, _volume_id: &str) -> Result<Option<proto::VolumeLease>, ChvError> {
            unreachable!("renewal tests never get")
        }

        async fn report_volume_lease_violation(
            &self,
            _node_id: &str,
            _volume_id: &str,
            _epoch: u64,
            _kind: &str,
            _reason: &str,
        ) -> Result<bool, ChvError> {
            unreachable!("renewal tests never report a violation")
        }
    }

    #[derive(Default)]
    struct MockWitness {
        releases: StdMutex<Vec<(String, u64, String)>>,
    }

    #[async_trait]
    impl LeaseWitnessReleaser for MockWitness {
        async fn release(
            &self,
            volume_id: &str,
            _backend_class: &str,
            _locator: &str,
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
    }

    struct MockPauser {
        outcomes: StdMutex<HashMap<String, LeasePauseOutcome>>,
        calls: StdMutex<Vec<String>>,
        fail: StdMutex<Option<ChvError>>,
        hang: StdMutex<bool>,
    }

    impl MockPauser {
        fn new() -> Self {
            Self {
                outcomes: StdMutex::new(HashMap::new()),
                calls: StdMutex::new(Vec::new()),
                fail: StdMutex::new(None),
                hang: StdMutex::new(false),
            }
        }

        fn set_hang(&self, hang: bool) {
            *self.hang.lock().unwrap() = hang;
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
    }

    #[async_trait]
    impl LeaseVmPauser for MockPauser {
        async fn pause_for_lease_loss(&self, vm_id: &str) -> Result<LeasePauseOutcome, ChvError> {
            self.calls.lock().unwrap().push(vm_id.to_string());
            if *self.hang.lock().unwrap() {
                return std::future::pending::<Result<LeasePauseOutcome, ChvError>>().await;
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
            warnings: Arc<StdMutex<Vec<CapturedWarn>>>,
        }

        impl WarnCollector {
            pub fn warnings(&self) -> Vec<CapturedWarn> {
                self.warnings.lock().unwrap().clone()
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
                *metadata.level() == tracing::Level::WARN
            }

            fn new_span(&self, _span: &Attributes<'_>) -> Id {
                Id::from_u64(1)
            }

            fn record(&self, _span: &Id, _record: &tracing::span::Record<'_>) {}

            fn record_follows_from(&self, _span: &Id, _follows_from: &Id) {}

            fn event(&self, event: &Event<'_>) {
                let mut visitor = FieldVisitor(Vec::new());
                event.record(&mut visitor);
                self.warnings
                    .lock()
                    .unwrap()
                    .push(CapturedWarn { fields: visitor.0 });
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

    #[tokio::test]
    async fn failure_past_the_ttl_pauses_attached_vm_once_logs_marker_and_keeps_the_lease() {
        let logs = warn_capture::WarnCollector::default();
        let _subscriber = tracing::subscriber::set_default(logs.clone());
        let (authority, pauser, cache, mut renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        authority.push("vol-1", RenewOutcome::Unavailable);
        authority.push("vol-1", RenewOutcome::Unavailable);
        authority.push("vol-1", RenewOutcome::Unavailable);

        let start = 500_000;
        let first = renewer.tick(start).await;
        assert_eq!(first.failed, 1);
        assert!(pauser.calls().is_empty());

        let second = renewer.tick(start + LEASE_TTL_MS + 1).await;
        assert_eq!(second.self_paused, vec!["vm-1".to_string()]);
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
        // pause the same VM again.
        let third = renewer.tick(start + LEASE_TTL_MS + 2).await;
        assert!(third.self_paused.is_empty());
        assert_eq!(pauser.calls(), vec!["vm-1".to_string()]);
        assert_eq!(
            authority.call_count(),
            3,
            "the failed volume keeps retrying"
        );
    }

    #[tokio::test]
    async fn definitive_stale_pauses_immediately_and_stops_renewing_that_volume() {
        let (authority, pauser, cache, mut renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        authority.push("vol-1", RenewOutcome::Code("NFS_LEASE_STALE"));

        let report = renewer.tick(10_000).await;
        assert_eq!(report.lost, vec!["vol-1".to_string()]);
        assert_eq!(report.self_paused, vec!["vm-1".to_string()]);
        assert_eq!(pauser.calls(), vec!["vm-1".to_string()]);
        assert_eq!(authority.call_count(), 1);

        let later = renewer.tick(10_001).await;
        assert_eq!(later.skipped_lost, 1);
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
        pauser.set("vm-1", LeasePauseOutcome::AlreadyNotRunning);
        authority.push("vol-1", RenewOutcome::Code("NFS_LEASE_SUSPECT"));

        let first = renewer.tick(2).await;
        assert_eq!(first.lost, vec!["vol-1".to_string()]);
        assert_eq!(first.self_paused, vec!["vm-1".to_string()]);
        assert_eq!(pauser.calls(), vec!["vm-1".to_string()]);
        assert!(
            logs.warnings()
                .iter()
                .any(|warning| warning.message().contains(NFS_LEASE_SELF_PAUSED_MARKER)),
            "an already-paused VM still records the enforcement marker"
        );

        let second = renewer.tick(3).await;
        assert_eq!(second.skipped_lost, 1);
        assert!(second.self_paused.is_empty());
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
        authority.push("vol-1", RenewOutcome::Code("NFS_LEASE_FENCED"));

        let report = renewer.tick(1).await;
        assert_eq!(report.lost, vec!["vol-1".to_string()]);
        assert!(report.self_paused.is_empty());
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

        for vm_id in ["vm-paused", "vm-stopped", "vm-absent"] {
            assert_eq!(
                pauser.pause_for_lease_loss(vm_id).await.unwrap(),
                LeasePauseOutcome::AlreadyNotRunning,
                "{vm_id}"
            );
        }
        assert!(
            adapter.pause_calls.lock().unwrap().is_empty(),
            "a non-running or absent VM must never be paused"
        );
    }

    #[tokio::test]
    async fn one_volumes_failure_does_not_stop_the_others() {
        let (authority, pauser, cache, mut renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        put_hint(&cache, "vol-2", hint("vol-2", 8, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        authority.push("vol-1", RenewOutcome::Code("NFS_LEASE_STALE"));
        authority.push("vol-2", RenewOutcome::Ok(1_700_000_123_000));

        let report = renewer.tick(10).await;
        assert_eq!(report.lost, vec!["vol-1".to_string()]);
        assert_eq!(report.renewed, 1);
        assert_eq!(
            authority.volumes(),
            vec!["vol-1".to_string(), "vol-2".to_string()]
        );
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
    /// paused Tokio clock, so sleeping would not make progress; yielding lets
    /// the worker and mock authority run.
    async fn yield_until(mut condition: impl FnMut() -> bool) {
        for _ in 0..10_000 {
            if condition() {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("condition was not reached");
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
        assert!(!state.self_paused);
        assert_eq!(state.lease_epoch, 7);
    }

    #[tokio::test]
    async fn aborted_self_pause_stays_unhandled_and_is_retried() {
        // A pause interrupted mid-way must not be recorded as handled: the next
        // tick retries it. A completed pause *is* recorded and is not repeated.
        let (authority, pauser, cache, renewer) = fixture(None).await;
        put_hint(&cache, "vol-1", hint("vol-1", 7, "nfs")).await;
        attach(&cache, "vm-1", "vol-1").await;
        for _ in 0..4 {
            authority.push("vol-1", RenewOutcome::Unavailable);
        }

        let renewer = Arc::new(Mutex::new(renewer));
        let first = renewer.lock().await.tick(1_000).await;
        assert_eq!(first.failed, 1);
        pauser.set_hang(true);

        let threshold = 1_000 + LEASE_TTL_MS + 1;
        let tick = {
            let renewer = renewer.clone();
            tokio::spawn(async move { renewer.lock().await.tick(threshold).await })
        };
        yield_until(|| pauser.calls().len() == 1).await;
        tick.abort();
        let _ = tick.await;

        {
            let guard = renewer.lock().await;
            let state = guard.state.get("vol-1").expect("episode state survives");
            assert_eq!(
                state.first_failure_unix_ms,
                Some(1_000),
                "an aborted pause must not reset the episode"
            );
            assert!(
                !state.self_paused,
                "an interrupted self-pause must remain unhandled"
            );
        }

        pauser.set_hang(false);
        let retry = renewer.lock().await.tick(1_000 + LEASE_TTL_MS + 2).await;
        assert_eq!(retry.self_paused, vec!["vm-1".to_string()]);
        assert_eq!(
            pauser.calls(),
            vec!["vm-1".to_string(), "vm-1".to_string()],
            "the next tick retries the interrupted pause"
        );
        {
            let guard = renewer.lock().await;
            let state = guard.state.get("vol-1").expect("episode state");
            assert!(state.self_paused, "a completed pause is marked handled");
        }

        let later = renewer.lock().await.tick(1_000 + LEASE_TTL_MS + 3).await;
        assert!(later.self_paused.is_empty());
        assert_eq!(
            pauser.calls().len(),
            2,
            "a handled pause is not repeated on the next tick"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn supervisor_pauses_once_at_the_threshold_across_an_aborted_tick() {
        // Tick 1 fails and records the episode. Tick 2 hangs and is aborted by
        // the supervisor; the stored first-failure instant must survive. The
        // next completed tick after 30 s pauses once, and a later tick does not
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

        // The supervisor's 5 s tick deadline aborts it at t=15 s.
        tokio::time::advance(LEASE_TICK_TIMEOUT).await;
        for _ in 0..32 {
            tokio::task::yield_now().await;
        }
        assert!(
            pauser.calls().is_empty(),
            "an aborted tick must not record or perform a pause"
        );

        // The next completed tick is at t=20 s with a wall clock 30 s after the
        // first failure; it must pause once.
        clock.store(31_000, Ordering::SeqCst);
        tokio::time::advance(std::time::Duration::from_secs(5)).await;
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
}

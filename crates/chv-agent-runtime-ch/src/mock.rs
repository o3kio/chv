#![allow(
    clippy::unwrap_used,
    reason = "public test double; lock poisoning means the test already failed"
)]

use async_trait::async_trait;
use chv_errors::ChvError;
use chv_hypervisor_api::resources::{
    vm_runtime_dir, HostResourceController, VmNicAttachResult, VolumeResizeRequest,
};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::adapter::{
    AddDiskParams, AddNetParams, BootObservation, CloudHypervisorAdapter, ComputeUpdateOutcome,
    LiveComputeProgressSink, LiveComputeUpdateOutcome, LiveVmNetworkAttachMutation,
    LiveVmNetworkAttachMutationError, StoppedVmNetworkMutation, StoppedVmNetworkMutationError,
    VmConfig, VmCounters, VmInfo,
};
use crate::core_runtime::is_safe_resource_id;
use crate::process::LIVE_NETWORK_ATTACH_LIFECYCLE_VM;
use crate::restore_marker::{self, RestoreMarker, RestorePhase};

/// Options passed to one `open_volume` call: the volume id, the backend
/// class the runtime threaded into the open, and the option map.
pub type RecordedOpenOptions = (String, String, HashMap<String, String>);

/// Arguments passed to one `destroy_volume` call: the volume id, backend
/// class, validated locator, and class option map.
pub type RecordedDestroyOptions = (String, String, String, HashMap<String, String>);

/// Arguments passed to one `provision_volume` call: volume id, backend class,
/// validated locator, class option map, requested size, and operation id.
pub type RecordedProvisionOptions = (
    String,
    String,
    String,
    HashMap<String, String>,
    u64,
    Option<String>,
);

/// Arguments passed to one `restore_volume_snapshot` call: volume id,
/// snapshot name, optional operation id, and optional expected generation.
pub type RecordedRestoreSnapshotFence = (String, String, Option<String>, Option<u64>);

/// One live stord session the mock controller knows about, used by the
/// post-restart detached-session sweep (#711).
#[derive(Debug, Clone)]
pub struct MockVolumeSession {
    pub volume_id: String,
    pub vm_id: String,
    pub attachment_handle: String,
    /// Mirrors stord's `runtime_status`: `attached` while owned by a VM,
    /// `open` for an opened-but-attach-pending volume, and `detached` after
    /// a detach cleared `vm_id` (#711 review).
    pub runtime_status: String,
}

/// Deterministic host-resource controller for tests.
///
/// Records every controller call as a canonical log line (for example
/// `open:<volume_id>`, `attach:<volume_id>`, `ensure:<network_id>`,
/// `attach_nic:<nic_id>`, `detach:<volume_id>`, `close:<volume_id>`,
/// `detach_nic:<nic_id>`) and can inject a single failure at a named step
/// via [`MockHostResourceController::fail_next`], keyed as `"<step>:<ordinal>"`
/// — `"open:2"` fails when opening the 2nd volume, `"attach_nic:1"` fails
/// the 1st NIC attach, and so on (the delete-drain steps `detach`, `close`
/// and `detach_nic` are injectable too, for fail-open drain tests). This
/// supports asserting exact side-effect sequencing (create open/attach/
/// ensure ordering, create-unwind close/detach pairing, delete drain
/// ordering) without real daemons.
///
/// Exported `pub` (not `cfg(test)`) so OTHER crates' integration tests can
/// drive the Core runtime, mirroring `MockCloudHypervisorAdapter`.
/// Recorded destination standby open call:
/// `(volume_id, backend_class, locator, operation_id)`.
pub type StandbyOpenCall = (String, String, String, Option<String>);
/// Recorded destination standby open attachment identity:
/// `(volume_id, attachment_id)`.
pub type StandbyOpenAttachment = (String, Option<String>);
/// Recorded destination standby promotion call: `(volume_id, operation_id)`.
pub type StandbyPromoteCall = (String, Option<String>);
/// Recorded destination standby promotion attachment identity:
/// `(volume_id, attachment_id)`.
pub type StandbyPromoteAttachment = (String, Option<String>);

/// Cached standby lease-hint state modeled by the mock controller.
///
/// Mirrors the production [`AgentResourceController`] preparation/promotion
/// validation closely enough for runtime tests to exercise prepared,
/// foreign, missing, and already-promoted hint outcomes without a real
/// control-plane lease authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockStandbyHintState {
    /// No cached hint for this volume; production promotion returns
    /// `StillPrepared` (`Ok(false)`).
    Missing,
    /// This node's own unactivated `handoff_prepare` ticket. Promotion is
    /// `Ok(false)` until CP activation is observable, then idempotently
    /// promotes to an active grant (`Ok(true)`).
    Prepared,
    /// Another node owns the cached prepared handoff ticket; fail closed
    /// with `NFS_LEASE_FENCED`.
    ForeignPrepared,
    /// This node's prepared ticket, but CP `NFS_LEASE_HELD`/definitive-loss
    /// refusal cannot validate the pending handoff row; fail closed with
    /// `NFS_LEASE_FENCED`.
    PreparedRefusalMismatch,
    /// This node's prepared ticket, but the CP promotion returns a grant
    /// with a mismatched owner/epoch once activation is observable; fail
    /// closed with `NFS_LEASE_FENCED` (before activation it remains a
    /// `StillPrepared` deferral).
    PreparedGrantMismatch,
    /// This node's active promoted write grant; repeated promotion re-verifies
    /// it idempotently (`Ok(true)`).
    Active,
    /// Another node owns the active write grant; fail closed with
    /// `NFS_LEASE_FENCED`.
    ForeignActive,
    /// The source handed the hint off; it is inert here and maps to
    /// `StillPrepared` (`Ok(false)`).
    HandedOff,
}

/// One recorded `(nic_id, vm_id, network_id, mac, ip, replace_mac)` attach call.
pub type NicAttachRequestRecord = (String, String, String, String, String, String);

/// One recorded `(network_id, mtu)` topology-ensure request.
pub type NetworkL2MtuRecord = (String, Option<u32>);

/// One recorded `(nic_id, vm_id, network_id, mac, operation_id)` detach call.
pub type NicDetachRequestRecord = (String, String, String, String, Option<String>);

#[derive(Debug)]
pub struct MockHostResourceController {
    /// Canonical log of controller invocations in call order.
    pub calls: Arc<Mutex<Vec<String>>>,
    /// `Some("step:ordinal")` fails exactly one upcoming step then clears.
    pub fail_next: Arc<Mutex<Option<String>>>,
    /// Additional one-shot `step:ordinal` failures (consumed from the set), so
    /// a test can inject a primary failure and a cleanup failure together.
    pub fail_steps: Arc<Mutex<HashSet<String>>>,
    /// One-shot handle override returned by an explicit-attachment open
    /// (`open_volume_with_attachment` or
    /// `open_volume_standby_with_attachment`) so tests can model stord
    /// returning a different handle than requested.
    pub next_open_attachment_handle: Arc<Mutex<Option<String>>>,
    /// Options passed to each `open_volume` call, in call order, so tests
    /// can assert provisioning hints (size/seed) and the threaded backend
    /// class reached the storage layer.
    pub open_options: Arc<Mutex<Vec<RecordedOpenOptions>>>,
    /// Locator argument of each `open_volume` call as `(volume_id,
    /// locator)`, in call order, so tests can pin the #379 DP5
    /// class-dependent locator shaping (the LVM dm-path token vs the
    /// historical `{volume_id}.img` under the VM dir).
    pub open_locators: Arc<Mutex<Vec<(String, String)>>>,
    /// `read_only` argument of each `open_volume` call as `(volume_id,
    /// read_only)`, in call order, so tests can pin that the Core
    /// definition's read-only intent reached the resource seam (E07).
    pub open_read_only: Arc<Mutex<Vec<(String, bool)>>>,
    /// `(volume_id, attachment_id)` passed to `open_volume_with_attachment`
    /// with an explicit durable attachment identity, in call order.
    pub open_attachment_ids: Arc<Mutex<Vec<(String, String)>>>,
    /// Live stord sessions the controller can resolve (#711). Empty by
    /// default; tests add sessions explicitly to model a restart where the
    /// cache handle died but stord's durable session row survived.
    pub volume_sessions: Arc<Mutex<Vec<MockVolumeSession>>>,
    /// `(volume_id, snapshot_name)` passed to `prepare_volume_snapshot`
    /// (E04), in call order.
    pub snapshot_calls: Arc<Mutex<Vec<(String, String)>>>,
    /// `(source_volume_id, clone_name)` passed to `prepare_volume_clone`
    /// (E04), in call order.
    pub clone_calls: Arc<Mutex<Vec<(String, String)>>>,
    /// `(volume_id, backend_class, locator, options)` passed to
    /// `destroy_volume` (#1080), in call order.
    pub destroy_calls: Arc<Mutex<Vec<RecordedDestroyOptions>>>,
    /// `(volume_id, snapshot_name)` passed to `delete_volume_snapshot`, in
    /// call order.
    pub delete_snapshot_calls: Arc<Mutex<Vec<(String, String)>>>,
    /// `(volume_id, snapshot_name)` passed to `restore_volume_snapshot`, in
    /// call order.
    pub restore_snapshot_calls: Arc<Mutex<Vec<(String, String)>>>,
    /// `(volume_id, snapshot_name, operation_id, expected_generation)`
    /// passed to `restore_volume_snapshot` (row 3), in call order, so tests
    /// can pin that the runtime forwards both durable fences to stord.
    pub restore_snapshot_fences: Arc<Mutex<Vec<RecordedRestoreSnapshotFence>>>,
    /// `(volume_id, backend_class, locator, options, size_bytes, operation_id)`
    /// passed to `provision_volume` (row 1), in call order.
    pub provision_calls: Arc<Mutex<Vec<RecordedProvisionOptions>>>,
    /// Validated requests passed to `resize_volume` (row 16), in call order.
    pub resize_calls: Arc<Mutex<Vec<VolumeResizeRequest>>>,
    /// ADR-053 O2a: one-shot typed online/offline resize failure returned after
    /// the request is recorded and validated, modelling a lost/ambiguous
    /// stord reply after the storage step may have reached the backend.
    pub next_resize_error: Arc<Mutex<Option<ChvError>>>,
    /// `(volume_id, backend_class, locator, operation_id)` passed to
    /// `open_volume_standby` / `open_volume_standby_with_attachment`, in call
    /// order.
    pub standby_open_calls: Arc<Mutex<Vec<StandbyOpenCall>>>,
    /// `(volume_id, attachment_id)` passed to standby opens (including
    /// explicit identities from `open_volume_standby_with_attachment` and
    /// `None` from legacy `open_volume_standby`), in call order.
    pub standby_open_attachment_ids: Arc<Mutex<Vec<StandbyOpenAttachment>>>,
    /// `(volume_id, attachment_handle)` passed to `attach_volume_to_vm`, in
    /// call order, so tests can pin that attach uses the handle returned by
    /// the open (including explicit standby attachment ids).
    pub attach_volume_handles: Arc<Mutex<Vec<(String, String)>>>,
    /// `(volume_id, operation_id)` passed to `promote_standby_volume`, in
    /// call order.
    pub standby_promote_calls: Arc<Mutex<Vec<StandbyPromoteCall>>>,
    /// `(volume_id, attachment_id)` passed to promotion calls (including
    /// explicit identities from `promote_standby_volume_with_attachment` and
    /// `None` from legacy `promote_standby_volume`), in call order.
    pub standby_promote_attachment_ids: Arc<Mutex<Vec<StandbyPromoteAttachment>>>,
    /// Whether the CP has "activated" the destination; `promote_standby_volume`
    /// returns `Ok(true)` only once this is set. Defaults false so activation
    /// is never observable before a test models the CP commit.
    pub migration_activation: Arc<Mutex<bool>>,
    /// One-shot typed `open_volume_standby` failure.
    pub next_standby_open_error: Arc<Mutex<Option<ChvError>>>,
    /// Whether the mock models a configured volume lease authority. Defaults
    /// true for compatibility; `false` makes standby open/activation fail
    /// with the production configured-authority precondition errors.
    pub volume_lease_authority_configured: Arc<Mutex<bool>>,
    /// Per-volume cached standby lease hints. Opening a standby volume seeds
    /// a `Prepared` hint; tests may override any state explicitly.
    pub standby_hints: Arc<Mutex<HashMap<String, MockStandbyHintState>>>,
    /// One-shot authority-acquire failure for `open_volume_standby`, wrapped
    /// as `MIGRATION_LEASE_CONFLICT` like production stord/ticket preflight.
    pub next_standby_open_authority_error: Arc<Mutex<Option<ChvError>>>,
    /// One-shot raw authority error for `promote_standby_volume`, propagated
    /// untouched like production promotion authority errors.
    pub next_standby_promote_error: Arc<Mutex<Option<ChvError>>>,
    /// Number of prepared-hint promotions that actually performed the mock
    /// authority acquire. Re-verifying an already-active grant never increments
    /// this counter.
    pub standby_promote_acquires: Arc<Mutex<usize>>,
    /// VM ids passed to `mark_migration_source_volume_leases_handed_off`,
    /// in call order, so tests can pin that only durable source completion
    /// retires the source's cached lease hints.
    pub source_handoff_calls: Arc<Mutex<Vec<String>>>,
    /// One-shot typed failure for
    /// `mark_migration_source_volume_leases_handed_off`; the runtime must log
    /// and keep the already-committed source completion.
    pub next_source_handoff_error: Arc<Mutex<Option<ChvError>>>,
    /// Full address arguments passed to each NIC attach/replace call:
    /// `(nic_id, vm_id, network_id, mac, ip, replace_mac)`. Lets tests prove
    /// rollback/replace never forwards empty addressing.
    pub nic_attach_requests: Arc<Mutex<Vec<NicAttachRequestRecord>>>,
    /// Full address/identity arguments passed to each NIC detach call:
    /// `(nic_id, vm_id, network_id, mac, operation_id)`. Lets tests prove the
    /// drain releases the same nwd port and DHCP reservation as create/attach.
    pub nic_detach_requests: Arc<Mutex<Vec<NicDetachRequestRecord>>>,
    /// `multi_queue` tap-creation instruction passed to each NIC attach/replace
    /// call, in the same call order as `nic_attach_requests`.
    pub nic_attach_multi_queue: Arc<Mutex<Vec<bool>>>,
    /// NIC ids whose tap already exists before attach (replace/replay reuse).
    /// Attaches for these ids report `tap_created = false`.
    pub existing_tap_nic_ids: Arc<Mutex<HashSet<String>>>,
    /// `step:ordinal` attach failures that leave a created TAP behind,
    /// modelling nwd's TAP creation succeeding before compensation itself
    /// fails (e.g. `ip tuntap del` or eBPF/policy rollback failure).
    pub fail_attach_leaves_tap_steps: Arc<Mutex<HashSet<String>>>,
    /// `step:ordinal` detach failures that happen AFTER the TAP deletion,
    /// modelling nwd deleting the TAP and then failing the RPC (e.g. DHCP
    /// reservation cleanup error or an OutcomeUnknown/timeout after delete).
    pub fail_detach_after_delete_steps: Arc<Mutex<HashSet<String>>>,
    /// Optional `step:ordinal` pause points for cancellation tests.
    pub pause_steps: Arc<Mutex<HashSet<String>>>,
    pub pause_step_reached: Arc<tokio::sync::Notify>,
    pub pause_step_release: Arc<tokio::sync::Notify>,
    /// `tap_created` reported by each successful NIC attach/replace call, in
    /// the same order as `nic_attach_multi_queue`.
    pub nic_attach_tap_created: Arc<Mutex<Vec<bool>>>,
    /// Network id and propagated L2 MTU passed to each
    /// `ensure_network_topology` call, in call order.
    pub network_l2_mtus: Arc<Mutex<Vec<NetworkL2MtuRecord>>>,
}

impl Default for MockHostResourceController {
    fn default() -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            fail_next: Arc::new(Mutex::new(None)),
            fail_steps: Arc::new(Mutex::new(HashSet::new())),
            next_open_attachment_handle: Arc::new(Mutex::new(None)),
            open_options: Arc::new(Mutex::new(Vec::new())),
            open_locators: Arc::new(Mutex::new(Vec::new())),
            open_read_only: Arc::new(Mutex::new(Vec::new())),
            open_attachment_ids: Arc::new(Mutex::new(Vec::new())),
            volume_sessions: Arc::new(Mutex::new(Vec::new())),
            snapshot_calls: Arc::new(Mutex::new(Vec::new())),
            clone_calls: Arc::new(Mutex::new(Vec::new())),
            destroy_calls: Arc::new(Mutex::new(Vec::new())),
            delete_snapshot_calls: Arc::new(Mutex::new(Vec::new())),
            restore_snapshot_calls: Arc::new(Mutex::new(Vec::new())),
            restore_snapshot_fences: Arc::new(Mutex::new(Vec::new())),
            provision_calls: Arc::new(Mutex::new(Vec::new())),
            resize_calls: Arc::new(Mutex::new(Vec::new())),
            next_resize_error: Arc::new(Mutex::new(None)),
            standby_open_calls: Arc::new(Mutex::new(Vec::new())),
            standby_open_attachment_ids: Arc::new(Mutex::new(Vec::new())),
            attach_volume_handles: Arc::new(Mutex::new(Vec::new())),
            standby_promote_calls: Arc::new(Mutex::new(Vec::new())),
            standby_promote_attachment_ids: Arc::new(Mutex::new(Vec::new())),
            migration_activation: Arc::new(Mutex::new(false)),
            next_standby_open_error: Arc::new(Mutex::new(None)),
            volume_lease_authority_configured: Arc::new(Mutex::new(true)),
            standby_hints: Arc::new(Mutex::new(HashMap::new())),
            next_standby_open_authority_error: Arc::new(Mutex::new(None)),
            next_standby_promote_error: Arc::new(Mutex::new(None)),
            standby_promote_acquires: Arc::new(Mutex::new(0)),
            source_handoff_calls: Arc::new(Mutex::new(Vec::new())),
            next_source_handoff_error: Arc::new(Mutex::new(None)),
            nic_attach_requests: Arc::new(Mutex::new(Vec::new())),
            nic_detach_requests: Arc::new(Mutex::new(Vec::new())),
            nic_attach_multi_queue: Arc::new(Mutex::new(Vec::new())),
            existing_tap_nic_ids: Arc::new(Mutex::new(HashSet::new())),
            fail_attach_leaves_tap_steps: Arc::new(Mutex::new(HashSet::new())),
            fail_detach_after_delete_steps: Arc::new(Mutex::new(HashSet::new())),
            pause_steps: Arc::new(Mutex::new(HashSet::new())),
            pause_step_reached: Arc::new(tokio::sync::Notify::new()),
            pause_step_release: Arc::new(tokio::sync::Notify::new()),
            nic_attach_tap_created: Arc::new(Mutex::new(Vec::new())),
            network_l2_mtus: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl MockHostResourceController {
    pub fn new() -> Self {
        Self::default()
    }

    /// Mark a NIC id as reusing a pre-existing tap on attach/replace.
    pub fn mark_existing_tap_nic(&self, nic_id: &str) {
        self.existing_tap_nic_ids
            .lock()
            .unwrap()
            .insert(nic_id.to_string());
    }

    /// Inject a failure at the named step (e.g. `"open:2"`).
    pub fn new_with_fail(fail_on: &str) -> Self {
        let controller = Self::default();
        *controller.fail_next.lock().unwrap() = Some(fail_on.to_string());
        controller
    }

    /// Inject an additional one-shot failure at a named step, combinable with
    /// another injected failure (e.g. `attach:1` plus cleanup `close:1`).
    pub fn fail_step_once(&self, fail_on: &str) {
        self.fail_steps.lock().unwrap().insert(fail_on.to_string());
    }

    /// Inject a one-shot NIC attach failure that leaves a created TAP behind
    /// for `nic_id` (models nwd compensation failing after TAP creation).
    pub fn fail_attach_step_once_leaving_tap(&self, fail_on: &str) {
        self.fail_attach_leaves_tap_steps
            .lock()
            .unwrap()
            .insert(fail_on.to_string());
    }

    /// Inject a one-shot NIC detach failure that occurs AFTER the TAP has
    /// been deleted (models nwd DHCP/metadata cleanup failure or a lost reply
    /// after TAP removal).
    pub fn fail_detach_step_once_after_delete(&self, fail_on: &str) {
        self.fail_detach_after_delete_steps
            .lock()
            .unwrap()
            .insert(fail_on.to_string());
    }

    /// Pause once at the named successful-step key (e.g. `detach_nic:2`) so a
    /// test can cancel the caller mid-side-effect. Call `pause_step_release`
    /// notify to resume.
    pub fn pause_step_once(&self, step: &str) {
        self.pause_steps.lock().unwrap().insert(step.to_string());
    }

    /// Make the next explicit-attachment open return this handle instead of
    /// the requested attachment id (models a stord handle mismatch).
    pub fn return_next_open_attachment_handle(&self, handle: &str) {
        *self.next_open_attachment_handle.lock().unwrap() = Some(handle.to_string());
    }

    /// Model the control plane having committed destination activation.
    pub fn activate_migration(&self) {
        *self.migration_activation.lock().unwrap() = true;
    }

    /// Model whether a volume lease authority is configured for class-`nfs`
    /// standby open/activation.
    pub fn set_volume_lease_authority_configured(&self, configured: bool) {
        *self.volume_lease_authority_configured.lock().unwrap() = configured;
    }

    /// Override the cached standby lease hint state for `volume_id`.
    pub fn set_standby_hint(&self, volume_id: &str, state: MockStandbyHintState) {
        let mut hints = self.standby_hints.lock().unwrap();
        if state == MockStandbyHintState::Missing {
            hints.remove(volume_id);
        } else {
            hints.insert(volume_id.to_string(), state);
        }
    }

    /// Arm a one-shot typed standby-open failure.
    pub fn fail_next_standby_open_with(&self, error: ChvError) {
        *self.next_standby_open_error.lock().unwrap() = Some(error);
    }

    /// Arm a one-shot standby-open authority failure. The mock wraps it as the
    /// production `MIGRATION_LEASE_CONFLICT` precondition after validation.
    pub fn fail_next_standby_open_authority_with(&self, error: ChvError) {
        *self.next_standby_open_authority_error.lock().unwrap() = Some(error);
    }

    /// Arm a one-shot standby-promotion authority failure propagated raw by
    /// the mock, matching production's unprefixed authority-error path.
    pub fn fail_next_standby_promote_with(&self, error: ChvError) {
        *self.next_standby_promote_error.lock().unwrap() = Some(error);
    }

    /// Arm a one-shot source-handoff retirement failure.
    pub fn fail_next_source_handoff_with(&self, error: ChvError) {
        *self.next_source_handoff_error.lock().unwrap() = Some(error);
    }

    /// Register a live stord session for `(volume_id, vm_id)`, so a
    /// handle-less fallback drain can resolve it exactly like stord's
    /// durable session table does after an agent restart (#711). A
    /// session is consumed by the mock detach (stord clears `vm_id`), so
    /// a retry after a successful detach resolves nothing.
    /// Seed a session that a crash left between detach and close: `vm_id`
    /// empty, `runtime_status = "detached"`, handle still present (#711).
    pub fn add_detached_session(&self, volume_id: &str, attachment_handle: &str) {
        self.volume_sessions
            .lock()
            .unwrap()
            .push(MockVolumeSession {
                volume_id: volume_id.to_string(),
                vm_id: String::new(),
                attachment_handle: attachment_handle.to_string(),
                runtime_status: "detached".to_string(),
            });
    }

    /// ADC-053 O2a: arm a one-shot typed resize failure after validation.
    pub fn fail_next_resize_with(&self, error: ChvError) {
        *self.next_resize_error.lock().unwrap() = Some(error);
    }

    pub fn add_volume_session(&self, volume_id: &str, vm_id: &str, attachment_handle: &str) {
        self.volume_sessions
            .lock()
            .unwrap()
            .push(MockVolumeSession {
                volume_id: volume_id.to_string(),
                vm_id: vm_id.to_string(),
                attachment_handle: attachment_handle.to_string(),
                runtime_status: if vm_id.is_empty() {
                    "open".to_string()
                } else {
                    "attached".to_string()
                },
            });
    }

    fn attach_result(&self, nic_id: &str) -> VmNicAttachResult {
        let tap_created = !self.existing_tap_nic_ids.lock().unwrap().contains(nic_id);
        VmNicAttachResult {
            namespace_handle: format!("ns-{nic_id}"),
            tap_handle: format!("tap-{nic_id}"),
            tap_created,
        }
    }

    fn next_step_key(&self, name: &str) -> String {
        let prefix = format!("{name}:");
        let ordinal = {
            let calls = self.calls.lock().unwrap();
            calls.iter().filter(|c| c.starts_with(&prefix)).count() + 1
        };
        format!("{name}:{ordinal}")
    }

    fn injected_step_failure(key: &str) -> ChvError {
        ChvError::Internal {
            reason: format!("mock injected failure at {key}"),
        }
    }

    fn take_step_failure(&self, key: &str) -> bool {
        {
            let mut fail = self.fail_next.lock().unwrap();
            if fail.as_deref() == Some(key) {
                *fail = None;
                return true;
            }
        }
        self.fail_steps.lock().unwrap().remove(key)
    }

    /// Count successes already recorded for `name` and check the fail hook.
    fn begin_step(&self, name: &str) -> Result<(), ChvError> {
        let key = self.next_step_key(name);
        if self.take_step_failure(&key) {
            return Err(Self::injected_step_failure(&key));
        }
        Ok(())
    }

    async fn pause_if_step(&self, key: &str) {
        let should_pause = self.pause_steps.lock().unwrap().remove(key);
        if should_pause {
            self.pause_step_reached.notify_one();
            self.pause_step_release.notified().await;
        }
    }

    /// Record one successful step.
    fn record(&self, name: &str, detail: &str) {
        self.calls.lock().unwrap().push(format!("{name}:{detail}"));
    }

    fn standby_lease_refused(volume_id: &str, reason: &str) -> ChvError {
        ChvError::LeaseRefused {
            code: "NFS_LEASE_FENCED".to_string(),
            volume_id: volume_id.to_string(),
            message: format!(
                "volume {volume_id} promoted write grant is not valid for this node: {reason}"
            ),
        }
    }

    async fn open_volume_standby_inner(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        _options: HashMap<String, String>,
        operation_id: Option<&str>,
        attachment_id: Option<&str>,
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
        if !*self.volume_lease_authority_configured.lock().unwrap() {
            return Err(ChvError::Precondition {
                code: "MIGRATION_LEASE_CONFLICT".to_string(),
                reason: format!(
                    "standby open for volume {volume_id} requires a configured volume lease authority"
                ),
            });
        }
        if let Some(error) = self
            .next_standby_open_authority_error
            .lock()
            .unwrap()
            .take()
        {
            return Err(ChvError::Precondition {
                code: "MIGRATION_LEASE_CONFLICT".to_string(),
                reason: format!(
                    "standby ticket verification failed for volume {volume_id}: {error}"
                ),
            });
        }
        let existing = self.standby_hints.lock().unwrap().get(volume_id).copied();
        if matches!(
            existing,
            Some(
                MockStandbyHintState::ForeignPrepared
                    | MockStandbyHintState::ForeignActive
                    | MockStandbyHintState::PreparedRefusalMismatch
                    | MockStandbyHintState::PreparedGrantMismatch
            )
        ) {
            return Err(ChvError::Precondition {
                code: "MIGRATION_LEASE_CONFLICT".to_string(),
                reason: format!(
                    "standby ticket verification failed for volume {volume_id}: cached handoff ticket is not valid for this node"
                ),
            });
        }
        if let Some(error) = self.next_standby_open_error.lock().unwrap().take() {
            return Err(error);
        }
        self.begin_step("standby_open")?;
        let pause_key = self.next_step_key("standby_open");
        self.record("standby_open", volume_id);
        self.standby_open_calls.lock().unwrap().push((
            volume_id.to_string(),
            backend_class.to_string(),
            locator.to_string(),
            Some(operation_id.to_string()),
        ));
        self.standby_open_attachment_ids
            .lock()
            .unwrap()
            .push((volume_id.to_string(), attachment_id.map(str::to_string)));
        self.standby_hints
            .lock()
            .unwrap()
            .insert(volume_id.to_string(), MockStandbyHintState::Prepared);
        self.pause_if_step(&pause_key).await;
        let handle = match attachment_id {
            Some(id) => self
                .next_open_attachment_handle
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| id.to_string()),
            None => format!("standby-handle-{volume_id}"),
        };
        Ok((
            volume_id.to_string(),
            handle,
            format!("/dev/mock/{volume_id}"),
        ))
    }
}

#[async_trait]
impl HostResourceController for MockHostResourceController {
    async fn provision_volume(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: HashMap<String, String>,
        size_bytes: u64,
        operation_id: Option<&str>,
    ) -> Result<chv_hypervisor_api::resources::ProvisionedVolume, ChvError> {
        self.begin_step("provision")?;
        self.record("provision", volume_id);
        self.provision_calls.lock().unwrap().push((
            volume_id.to_string(),
            backend_class.to_string(),
            locator.to_string(),
            options,
            size_bytes,
            operation_id.map(str::to_string),
        ));
        Ok(chv_hypervisor_api::resources::ProvisionedVolume {
            volume_id: volume_id.to_string(),
            export_kind: "raw".to_string(),
            export_path: format!("/var/lib/chv/volumes/{locator}"),
            size_bytes,
        })
    }

    async fn resize_volume(&self, request: VolumeResizeRequest) -> Result<(), ChvError> {
        self.begin_step("resize")?;
        self.record("resize", &request.volume_id);
        self.resize_calls.lock().unwrap().push(request.clone());
        let sessions: Vec<_> = self
            .volume_sessions
            .lock()
            .unwrap()
            .iter()
            .filter(|session| session.volume_id == request.volume_id)
            .cloned()
            .collect();
        if request.online {
            let Some(attachment_id) = request.attachment_id.as_deref() else {
                return Err(ChvError::Conflict {
                    resource: "volume resize operation".to_string(),
                    id: "online resize requires an attachment_id".to_string(),
                });
            };
            let Some(vm_id) = request.attached_vm_id.as_deref() else {
                return Err(ChvError::Conflict {
                    resource: "volume resize operation".to_string(),
                    id: "online resize requires an attached_vm_id".to_string(),
                });
            };
            let exact = sessions.len() == 1
                && sessions[0].attachment_handle == attachment_id
                && sessions[0].vm_id == vm_id
                && matches!(sessions[0].runtime_status.as_str(), "open" | "attached");
            if !exact {
                return Err(ChvError::VolumeInUse {
                    volume_id: request.volume_id,
                    reason: format!(
                        "online resize requires exactly one active session bound to ({}, {}), found {} session(s)",
                        vm_id,
                        attachment_id,
                        sessions.len()
                    ),
                });
            }
        } else if !sessions.is_empty() {
            return Err(ChvError::VolumeInUse {
                volume_id: request.volume_id,
                reason: "a live session still exists for the volume".to_string(),
            });
        }
        if let Some(error) = self.next_resize_error.lock().unwrap().take() {
            return Err(error);
        }
        Ok(())
    }

    async fn open_volume(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        read_only: bool,
        options: HashMap<String, String>,
        _operation_id: Option<&str>,
    ) -> Result<(String, String, String), ChvError> {
        self.begin_step("open")?;
        self.record("open", volume_id);
        self.open_options.lock().unwrap().push((
            volume_id.to_string(),
            backend_class.to_string(),
            options,
        ));
        self.open_locators
            .lock()
            .unwrap()
            .push((volume_id.to_string(), locator.to_string()));
        self.open_read_only
            .lock()
            .unwrap()
            .push((volume_id.to_string(), read_only));
        Ok((
            volume_id.to_string(),
            format!("handle-{volume_id}"),
            format!("/dev/mock/{volume_id}"),
        ))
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
        if let Some(handle) = attachment_id {
            self.begin_step("open")?;
            self.record("open", volume_id);
            self.open_options.lock().unwrap().push((
                volume_id.to_string(),
                backend_class.to_string(),
                options,
            ));
            self.open_locators
                .lock()
                .unwrap()
                .push((volume_id.to_string(), locator.to_string()));
            self.open_read_only
                .lock()
                .unwrap()
                .push((volume_id.to_string(), read_only));
            self.open_attachment_ids
                .lock()
                .unwrap()
                .push((volume_id.to_string(), handle.to_string()));
            let returned_handle = self
                .next_open_attachment_handle
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| handle.to_string());
            return Ok((
                volume_id.to_string(),
                returned_handle,
                format!("/dev/mock/{volume_id}"),
            ));
        }
        self.open_volume(
            volume_id,
            backend_class,
            locator,
            read_only,
            options,
            operation_id,
        )
        .await
    }

    async fn open_volume_standby(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: HashMap<String, String>,
        operation_id: Option<&str>,
    ) -> Result<(String, String, String), ChvError> {
        self.open_volume_standby_inner(
            volume_id,
            backend_class,
            locator,
            options,
            operation_id,
            None,
        )
        .await
    }

    async fn open_volume_standby_with_attachment(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: HashMap<String, String>,
        operation_id: Option<&str>,
        attachment_id: Option<&str>,
    ) -> Result<(String, String, String), ChvError> {
        self.open_volume_standby_inner(
            volume_id,
            backend_class,
            locator,
            options,
            operation_id,
            attachment_id,
        )
        .await
    }

    async fn promote_standby_volume(
        &self,
        volume_id: &str,
        operation_id: Option<&str>,
    ) -> Result<bool, ChvError> {
        self.promote_standby_volume_with_attachment(volume_id, operation_id, None)
            .await
    }

    async fn promote_standby_volume_with_attachment(
        &self,
        volume_id: &str,
        operation_id: Option<&str>,
        attachment_id: Option<&str>,
    ) -> Result<bool, ChvError> {
        let operation_id = operation_id
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| ChvError::Precondition {
                code: "MIGRATION_ACTIVATION_FAILED".to_string(),
                reason: format!(
                    "standby activation observation for volume {volume_id} requires an operation id"
                ),
            })?;
        if !*self.volume_lease_authority_configured.lock().unwrap() {
            return Err(ChvError::Precondition {
                code: "MIGRATION_ACTIVATION_FAILED".to_string(),
                reason: format!(
                    "standby activation observation for volume {volume_id} requires a configured volume lease authority"
                ),
            });
        }
        self.begin_step("promote_standby")?;
        self.record("promote_standby", volume_id);
        self.standby_promote_calls
            .lock()
            .unwrap()
            .push((volume_id.to_string(), Some(operation_id.to_string())));
        self.standby_promote_attachment_ids
            .lock()
            .unwrap()
            .push((volume_id.to_string(), attachment_id.map(str::to_string)));
        let hint = self
            .standby_hints
            .lock()
            .unwrap()
            .get(volume_id)
            .copied()
            .unwrap_or(MockStandbyHintState::Missing);
        let activated = *self.migration_activation.lock().unwrap();
        match hint {
            // Production returns StillPrepared(false) without contacting the
            // CP when there is no cached hint or the hint was handed off.
            MockStandbyHintState::Missing | MockStandbyHintState::HandedOff => Ok(false),
            MockStandbyHintState::ForeignPrepared | MockStandbyHintState::ForeignActive => {
                Err(Self::standby_lease_refused(
                    volume_id,
                    "cached standby hint is owned by another node",
                ))
            }
            MockStandbyHintState::Prepared
            | MockStandbyHintState::PreparedRefusalMismatch
            | MockStandbyHintState::PreparedGrantMismatch
            | MockStandbyHintState::Active => {
                if let Some(error) = self.next_standby_promote_error.lock().unwrap().take() {
                    return Err(error);
                }
                match hint {
                    MockStandbyHintState::Prepared => {
                        if activated {
                            *self.standby_promote_acquires.lock().unwrap() += 1;
                            self.standby_hints
                                .lock()
                                .unwrap()
                                .insert(volume_id.to_string(), MockStandbyHintState::Active);
                            Ok(true)
                        } else {
                            // Pre-activation authority refusal with a valid
                            // pending handoff row is the benign
                            // StillPrepared(false) deferral.
                            Ok(false)
                        }
                    }
                    MockStandbyHintState::PreparedRefusalMismatch => {
                        // The CP refused the prepared ticket as held/definitive
                        // loss and the pending handoff row did not validate for
                        // this node's ticket: always fail closed.
                        Err(Self::standby_lease_refused(
                            volume_id,
                            "authority refused the prepared ticket as held but the pending handoff row mismatched this node's ticket",
                        ))
                    }
                    MockStandbyHintState::PreparedGrantMismatch => {
                        if activated {
                            Err(Self::standby_lease_refused(
                                volume_id,
                                "promotion returned a grant with a mismatched owner/epoch",
                            ))
                        } else {
                            Ok(false)
                        }
                    }
                    MockStandbyHintState::Active => {
                        // Already-promoted active grant: re-verify
                        // idempotently without performing another authority
                        // acquire.
                        Ok(true)
                    }
                    MockStandbyHintState::Missing
                    | MockStandbyHintState::HandedOff
                    | MockStandbyHintState::ForeignPrepared
                    | MockStandbyHintState::ForeignActive => unreachable!(),
                }
            }
        }
    }

    async fn mark_migration_source_volume_leases_handed_off(
        &self,
        vm_id: &str,
    ) -> Result<usize, ChvError> {
        self.begin_step("source_handoff")?;
        self.record("source_handoff", vm_id);
        self.source_handoff_calls
            .lock()
            .unwrap()
            .push(vm_id.to_string());
        if let Some(error) = self.next_source_handoff_error.lock().unwrap().take() {
            return Err(error);
        }
        Ok(1)
    }

    async fn attach_volume_to_vm(
        &self,
        volume_id: &str,
        _vm_id: &str,
        attachment_handle: &str,
        _operation_id: Option<&str>,
    ) -> Result<(String, String), ChvError> {
        self.begin_step("attach")?;
        self.record("attach", volume_id);
        self.attach_volume_handles
            .lock()
            .unwrap()
            .push((volume_id.to_string(), attachment_handle.to_string()));
        Ok(("block".to_string(), format!("/dev/mock/{volume_id}")))
    }

    async fn detach_volume_from_vm(
        &self,
        volume_id: &str,
        vm_id: &str,
        _force: bool,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.begin_step("detach")?;
        self.record("detach", volume_id);
        // stord clears the session's vm_id on detach and marks it detached;
        // mirror that so the sweep can close it without matching a live open.
        for session in self.volume_sessions.lock().unwrap().iter_mut() {
            if session.volume_id == volume_id && session.vm_id == vm_id {
                session.vm_id.clear();
                session.runtime_status = "detached".to_string();
            }
        }
        Ok(())
    }

    async fn close_volume(
        &self,
        volume_id: &str,
        attachment_handle: &str,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.begin_step("close")?;
        self.record("close", volume_id);
        self.volume_sessions
            .lock()
            .unwrap()
            .retain(|s| !(s.volume_id == volume_id && s.attachment_handle == attachment_handle));
        Ok(())
    }

    async fn close_detached_volume_sessions(
        &self,
        volume_id: &str,
        _operation_id: Option<&str>,
    ) -> Result<usize, ChvError> {
        self.begin_step("close_detached")?;
        let mut sessions = self.volume_sessions.lock().unwrap();
        let count = sessions
            .iter()
            .filter(|s| {
                s.volume_id == volume_id
                    && s.vm_id.is_empty()
                    && s.runtime_status.eq_ignore_ascii_case("detached")
            })
            .count();
        sessions.retain(|s| {
            !(s.volume_id == volume_id
                && s.vm_id.is_empty()
                && s.runtime_status.eq_ignore_ascii_case("detached"))
        });
        drop(sessions);
        for _ in 0..count {
            self.record("close", volume_id);
        }
        Ok(count)
    }

    async fn destroy_volume(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: HashMap<String, String>,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.begin_step("destroy")?;
        self.record("destroy", volume_id);
        self.destroy_calls.lock().unwrap().push((
            volume_id.to_string(),
            backend_class.to_string(),
            locator.to_string(),
            options,
        ));
        // Mirror stord's session guard: any surviving session (an attached
        // one, since the delete path closed unattached sessions first) blocks
        // the destroy with the typed VOLUME_IN_USE refusal.
        if self
            .volume_sessions
            .lock()
            .unwrap()
            .iter()
            .any(|session| session.volume_id == volume_id)
        {
            return Err(ChvError::VolumeInUse {
                volume_id: volume_id.to_string(),
                reason: "a live session still exists for the volume".to_string(),
            });
        }
        Ok(())
    }

    async fn prepare_volume_snapshot(
        &self,
        volume_id: &str,
        snapshot_name: &str,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.begin_step("snapshot")?;
        self.record("snapshot", &format!("{volume_id}:{snapshot_name}"));
        self.snapshot_calls
            .lock()
            .unwrap()
            .push((volume_id.to_string(), snapshot_name.to_string()));
        Ok(())
    }

    async fn delete_volume_snapshot(
        &self,
        volume_id: &str,
        snapshot_name: &str,
        _operation_id: Option<&str>,
        _expected_generation: Option<u64>,
    ) -> Result<(), ChvError> {
        self.begin_step("delete_snapshot")?;
        self.record("delete_snapshot", &format!("{volume_id}:{snapshot_name}"));
        self.delete_snapshot_calls
            .lock()
            .unwrap()
            .push((volume_id.to_string(), snapshot_name.to_string()));
        Ok(())
    }

    async fn restore_volume_snapshot(
        &self,
        volume_id: &str,
        snapshot_name: &str,
        operation_id: Option<&str>,
        expected_generation: Option<u64>,
    ) -> Result<(), ChvError> {
        self.begin_step("restore_snapshot")?;
        self.record("restore_snapshot", &format!("{volume_id}:{snapshot_name}"));
        self.restore_snapshot_calls
            .lock()
            .unwrap()
            .push((volume_id.to_string(), snapshot_name.to_string()));
        self.restore_snapshot_fences.lock().unwrap().push((
            volume_id.to_string(),
            snapshot_name.to_string(),
            operation_id.map(str::to_string),
            expected_generation,
        ));
        if self
            .volume_sessions
            .lock()
            .unwrap()
            .iter()
            .any(|session| session.volume_id == volume_id)
        {
            return Err(ChvError::VolumeInUse {
                volume_id: volume_id.to_string(),
                reason: "a live session still exists for the volume".to_string(),
            });
        }
        Ok(())
    }

    async fn prepare_volume_clone(
        &self,
        source_volume_id: &str,
        clone_name: &str,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.begin_step("clone")?;
        self.record("clone", &format!("{source_volume_id}:{clone_name}"));
        self.clone_calls
            .lock()
            .unwrap()
            .push((source_volume_id.to_string(), clone_name.to_string()));
        Ok(())
    }

    async fn ensure_network_topology(
        &self,
        network_id: &str,
        _bridge_name: &str,
        _subnet_cidr: &str,
        _gateway_ip: &str,
        l2: Option<&chv_hypervisor_api::resources::NetworkL2Spec>,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.begin_step("ensure")?;
        self.record("ensure", network_id);
        self.network_l2_mtus
            .lock()
            .unwrap()
            .push((network_id.to_string(), l2.and_then(|l2| l2.mtu)));
        Ok(())
    }

    async fn set_firewall_policy(
        &self,
        network_id: &str,
        policy_version: &str,
        policy_json: &[u8],
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.begin_step("policy")?;
        self.record(
            "policy",
            &format!(
                "{}:{}:{}",
                network_id,
                policy_version,
                String::from_utf8_lossy(policy_json)
            ),
        );
        Ok(())
    }

    async fn delete_network_topology(
        &self,
        network_id: &str,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.begin_step("net_teardown")?;
        self.record("net_teardown", network_id);
        Ok(())
    }

    async fn attach_vm_nic(
        &self,
        nic_id: &str,
        vm_id: &str,
        network_id: &str,
        mac_address: &str,
        ip_address: &str,
        multi_queue: bool,
        _operation_id: Option<&str>,
    ) -> Result<VmNicAttachResult, ChvError> {
        let key = self.next_step_key("attach_nic");
        if self
            .fail_attach_leaves_tap_steps
            .lock()
            .unwrap()
            .remove(&key)
        {
            self.existing_tap_nic_ids
                .lock()
                .unwrap()
                .insert(nic_id.to_string());
            return Err(Self::injected_step_failure(&key));
        }
        if self.take_step_failure(&key) {
            return Err(Self::injected_step_failure(&key));
        }
        self.pause_if_step(&key).await;
        self.record("attach_nic", nic_id);
        self.nic_attach_requests.lock().unwrap().push((
            nic_id.to_string(),
            vm_id.to_string(),
            network_id.to_string(),
            mac_address.to_string(),
            ip_address.to_string(),
            String::new(),
        ));
        self.nic_attach_multi_queue
            .lock()
            .unwrap()
            .push(multi_queue);
        let result = self.attach_result(nic_id);
        self.nic_attach_tap_created
            .lock()
            .unwrap()
            .push(result.tap_created);
        Ok(result)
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
        _operation_id: Option<&str>,
    ) -> Result<VmNicAttachResult, ChvError> {
        let key = self.next_step_key("attach_nic");
        if self
            .fail_attach_leaves_tap_steps
            .lock()
            .unwrap()
            .remove(&key)
        {
            self.existing_tap_nic_ids
                .lock()
                .unwrap()
                .insert(nic_id.to_string());
            return Err(Self::injected_step_failure(&key));
        }
        if self.take_step_failure(&key) {
            return Err(Self::injected_step_failure(&key));
        }
        self.pause_if_step(&key).await;
        self.record("attach_nic", nic_id);
        if !replace_mac_address.trim().is_empty() {
            self.record(
                "replace_nic_dhcp",
                &format!("{nic_id}:{replace_mac_address}->{mac_address}"),
            );
        }
        self.nic_attach_requests.lock().unwrap().push((
            nic_id.to_string(),
            vm_id.to_string(),
            network_id.to_string(),
            mac_address.to_string(),
            ip_address.to_string(),
            replace_mac_address.to_string(),
        ));
        self.nic_attach_multi_queue
            .lock()
            .unwrap()
            .push(multi_queue);
        let result = self.attach_result(nic_id);
        self.nic_attach_tap_created
            .lock()
            .unwrap()
            .push(result.tap_created);
        Ok(result)
    }

    async fn detach_vm_nic(
        &self,
        nic_id: &str,
        vm_id: &str,
        network_id: &str,
        mac_address: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let key = self.next_step_key("detach_nic");
        if self
            .fail_detach_after_delete_steps
            .lock()
            .unwrap()
            .remove(&key)
        {
            self.existing_tap_nic_ids.lock().unwrap().remove(nic_id);
            return Err(Self::injected_step_failure(&key));
        }
        if self.take_step_failure(&key) {
            return Err(Self::injected_step_failure(&key));
        }
        self.pause_if_step(&key).await;
        self.record("detach_nic", nic_id);
        self.nic_detach_requests.lock().unwrap().push((
            nic_id.to_string(),
            vm_id.to_string(),
            network_id.to_string(),
            mac_address.to_string(),
            operation_id.map(str::to_string),
        ));
        // Deleting the TAP means a subsequent attach for the same port id must
        // report tap_created=true instead of reusing the pre-existing TAP.
        self.existing_tap_nic_ids.lock().unwrap().remove(nic_id);
        Ok(())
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
        if tap_created {
            return self
                .detach_vm_nic(nic_id, vm_id, network_id, mac_address, operation_id)
                .await;
        }
        self.begin_step("rollback_nic_preserve_tap")?;
        self.record("rollback_nic_preserve_tap", nic_id);
        Ok(())
    }
}

/// `(vm_id, snapshot_dir, operation_id)` recorded for a fresh restore call.
pub type RestoreSnapshotFreshCall = (String, String, Option<String>);
pub type ResizeDiskCall = (String, String, u64, Option<String>);

/// Broadcast wakeup used by mock migration receive controls to model the
/// standby VMM deletion interrupting an in-flight receive/readiness wait.
/// Receivers subscribe before waiting, so an abort signal cannot be lost to a
/// scheduling gap; the counter is incremented on every `fire()`.
#[derive(Debug, Clone)]
pub struct MigrationAbortSignal {
    generation: tokio::sync::watch::Sender<u64>,
}

impl Default for MigrationAbortSignal {
    fn default() -> Self {
        Self {
            generation: tokio::sync::watch::channel(0).0,
        }
    }
}

impl MigrationAbortSignal {
    fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.generation.subscribe()
    }

    fn fire(&self) {
        self.generation.send_modify(|generation| {
            *generation = generation.wrapping_add(1);
        });
    }
}

async fn wait_for_abort(receiver: &mut tokio::sync::watch::Receiver<u64>, mut seen: u64) -> bool {
    loop {
        let current = *receiver.borrow_and_update();
        if current != seen {
            return true;
        }
        seen = current;
        if receiver.changed().await.is_err() {
            return false;
        }
    }
}

/// #1254: recorded live balloon target resize call tuple
/// `(vm_id, desired_balloon_bytes, operation_id)`.
pub type BalloonTargetUpdate = (String, u64, Option<String>);

pub type LiveComputeUpdateCall = (String, u32, u64, u32);
pub type LiveComputeDimensionUpdateCall =
    (String, cellhv_core_types::LiveComputeDimension, u64, u32);

#[derive(Debug, Clone, Default)]
pub struct MockCloudHypervisorAdapter {
    pub vms: Arc<Mutex<HashMap<String, VmConfig>>>,
    /// When true, `delete_vm` fails deterministically (as a generic
    /// `Internal` effect failure) without removing the VM, letting a test
    /// pin the drain-always behavior on a failed delete. Per-instance
    /// state; never a shared static. (`NotFound` is reserved for the real
    /// adapter's no-runtime-entry semantics — see `delete_vm`.)
    pub fail_delete: Arc<Mutex<bool>>,
    /// When true, `start_vm`/`reboot_vm` fail deterministically (a generic
    /// `Internal` effect failure) without changing the recorded state. Lets a
    /// test pin that a failed explicit operator start does not clear a durable
    /// lease fence. Per-instance state; never a shared static.
    pub fail_start: Arc<Mutex<bool>>,
    /// When true, `resume_vm` fails without changing the recorded state. Used
    /// to prove that a post-send source recovery retains its durable migration
    /// intent when the agent cannot confirm the source is running again.
    pub fail_resume: Arc<Mutex<bool>>,
    /// When true, `start_vm` returns the typed
    /// `ChvError::BootDidNotExecute` (as the real adapter's console-liveness
    /// timeout does) without changing the recorded state. The VMM is
    /// deliberately left present/running, modelling a boot that may still
    /// complete. Per-instance state; never a shared static.
    pub boot_did_not_execute: Arc<Mutex<bool>>,
    /// #1032: what a successful `start_vm` reports observing. Defaults to
    /// [`BootObservation::Observed`] (the real adapter's console-proven path);
    /// tests set [`BootObservation::Unobservable`] to model serial `Off`/`Null`.
    pub start_outcome: Arc<Mutex<BootObservation>>,
    /// When true, `start_vm` fails with the retryable
    /// `ChvError::BackendUnavailable` the real adapter uses for a console
    /// generation barrier that could not be acknowledged. The boot was never
    /// issued; the VMM/storage stay materialised. Per-instance state.
    pub start_backend_unavailable: Arc<Mutex<bool>>,
    /// One-shot `start_vm` failure with `ChvError::NotFound`, modelling a
    /// dead VMM process whose runtime state was lost. The reconciler treats
    /// the "not found" text as a re-create trigger; consumed on use.
    pub start_not_found: Arc<Mutex<bool>>,
    /// When true, the next `create_vm` parks forever WITHOUT creating the
    /// VM: a deterministic mid-effect crash window for the create lifecycle
    /// (the controller has already opened+attached volumes; the
    /// cloud-hypervisor create never happens). Consumed on use — one park
    /// per set. Per-instance state; never a shared static.
    pub park_create: Arc<Mutex<bool>>,
    /// Fires when a `create_vm` call parks (the stored permit makes
    /// `notified()` deterministic regardless of await ordering).
    pub create_parked: Arc<tokio::sync::Notify>,
    /// One-shot deterministic pause after `create_vm` has recorded the VM but
    /// before it returns; lets a test inject an authority failure between the
    /// standby VMM creation and a subsequent cancellation poll.
    pub create_vm_return_pause: Arc<Mutex<bool>>,
    pub create_vm_return_pause_started: Arc<tokio::sync::Notify>,
    pub create_vm_return_pause_release: Arc<tokio::sync::Notify>,
    /// When true, `create_vm` fails deterministically (a generic `Internal`
    /// effect failure) WITHOUT recording the VM. Used to pin that a create
    /// path unwinds the volumes it already opened+attached when the runtime
    /// never takes ownership. Per-instance state; never a shared static.
    pub fail_create: Arc<Mutex<bool>>,
    /// A typed one-shot `create_vm` failure. Used to pin that a deterministic
    /// adapter refusal (for example the firmware-boot ESP preflight) keeps its
    /// stable code through the runtime and unwinds already-prepared
    /// resources. Consumed on use.
    pub next_create_error: Arc<Mutex<Option<ChvError>>>,
    /// Injected `vm_counters` return value (PR-2 sample-path tests):
    /// `None` ⇒ the all-default counters (nothing measured, no epoch —
    /// the honest "VM just started / identity unknown" shape).
    pub counters_result: Arc<Mutex<Option<VmCounters>>>,
    /// When true, `send_migration`/`receive_migration` return
    /// `ChvError::Timeout` without touching the VM, modelling the agent's
    /// bounded wait expiring while the VMM transfer may still run. Used to
    /// pin the transfer-window seal (fail-closed cancellation) end to end.
    pub migration_timeout: Arc<Mutex<bool>>,
    /// When true, `send_migration` returns the definite Cancel-timeout
    /// `ChvError::MigrationTimeoutCanceled` while leaving the source VM
    /// Running. Used to pin the terminal typed-failure source-availability
    /// outcome (#1247).
    pub migration_timeout_canceled: Arc<Mutex<bool>>,
    /// Resolved CHV send options recorded by `send_migration` in call order.
    pub migration_send_options: Arc<Mutex<Vec<chv_common::migration_tuning::MigrationSendOptions>>>,
    /// When true, `send_migration`/`receive_migration` return
    /// `ChvError::OutcomeUnknown` without touching the VM, modelling a VMM
    /// reply lost after the request was delivered. Must seal exactly like a
    /// timeout (the transfer may still run).
    pub migration_outcome_unknown: Arc<Mutex<bool>>,
    /// When true, `send_migration` returns the definitive
    /// `ChvError::MigrationSourceResumed` signal (Cloud Hypervisor stopped the
    /// worker and resumed the source) and `receive_migration` returns a
    /// definitive `ChvError::Internal`. Used to pin the non-sealing branch:
    /// the transfer window must end and a paused source must be resumed.
    pub migration_definitive_failure: Arc<Mutex<bool>>,
    /// When true, `send_migration` returns a transient `ChvError::Io` after
    /// the send was invoked, modelling a transport-level API failure (for
    /// example a connection reset) that does not prove the VMM stopped the
    /// transfer. The source agent must leave the VM paused and keep the
    /// durable migration intent. Send-only: destination semantics are
    /// unchanged.
    pub migration_transient_failure: Arc<Mutex<bool>>,
    /// When true, `send_migration` returns `ChvError::BackendUnavailable`,
    /// modelling a transport/backend failure after send invocation that does
    /// not prove the sender stopped. Send-only: destination semantics are
    /// unchanged.
    pub migration_backend_unavailable: Arc<Mutex<bool>>,
    /// When true, `send_migration` returns the ADR-056 typed source
    /// `MIGRATION_TLS_HANDSHAKE_FAILED` precondition (observed source-running
    /// proof) while leaving the source VM Running.
    pub migration_source_handshake_failure: Arc<Mutex<bool>>,
    /// When true, `receive_migration` returns the destination-only
    /// `ChvError::MigrationTlsHandshakeFailed` classification (not the
    /// source-proof precondition) without starting/altering the standby VM.
    pub migration_destination_handshake_failure: Arc<Mutex<bool>>,
    /// When true, `receive_migration` returns the typed ADR-056
    /// config-validation `MIGRATION_TLS_MATERIAL_INVALID` precondition before
    /// binding/starting the receiver listener.
    pub migration_destination_tls_material_invalid: Arc<Mutex<bool>>,
    /// Migration TLS `tls_dir` arguments in call order:
    /// `send:<vm>:<tls_dir-or->`, `receive:<vm>:<tls_dir-or->`.
    pub migration_tls_dirs: Arc<Mutex<Vec<String>>>,
    /// Migration adapter invocations in call order:
    /// `send:<vm>:<url>:<op>`, `receive:<vm>:<url>:<op>`,
    /// `ready:<url>`. Allows tests to prove a refusal/cancel never reached
    /// the hypervisor or that the standby existed before receive.
    pub migration_calls: Arc<Mutex<Vec<String>>>,
    /// When true, `receive_migration_ready` fails with `Timeout`.
    pub migration_receive_ready_failure: Arc<Mutex<bool>>,
    /// One-shot deterministic park inside `receive_migration` after the call
    /// is recorded and `migration_receive_started` fires; the call waits for
    /// `migration_receive_release` or the standby VMM being deleted
    /// (`migration_receive_aborted`). Lets tests cancel while the receiver
    /// task is awaiting the incoming transfer without force-dropping it.
    pub migration_receive_park: Arc<Mutex<bool>>,
    pub migration_receive_started: Arc<tokio::sync::Notify>,
    pub migration_receive_release: Arc<tokio::sync::Notify>,
    /// One-shot deterministic park inside `receive_migration_ready` after the
    /// ready call is recorded and `migration_receive_ready_started` fires; the
    /// wait ends on `migration_receive_ready_release` or standby deletion.
    /// Lets tests cancel while the runtime is awaiting receiver readiness.
    pub migration_receive_ready_park: Arc<Mutex<bool>>,
    pub migration_receive_ready_started: Arc<tokio::sync::Notify>,
    pub migration_receive_ready_release: Arc<tokio::sync::Notify>,
    /// Incremented whenever `delete_vm` succeeds, modelling the real adapter
    /// closing the standby VMM API socket so an in-flight receive fails.
    pub migration_receive_aborted: Arc<MigrationAbortSignal>,
    /// Fires once a parked `receive_migration` exits (release or abort).
    pub migration_receive_finished: Arc<tokio::sync::Notify>,
    /// One-shot deterministic hold inside `receive_migration` after standby
    /// deletion aborts the parked call and before the receive task returns.
    /// Proves the runtime never deletes the destination TLS snapshot while
    /// the CH receive call is still in flight.
    pub migration_receive_hold_after_abort: Arc<Mutex<bool>>,
    pub migration_receive_abort_held: Arc<tokio::sync::Notify>,
    pub migration_receive_abort_release: Arc<tokio::sync::Notify>,
    /// One-shot deterministic park inside `send_migration` after the call is
    /// recorded and before it returns: `migration_send_started` fires and the
    /// call waits for `migration_send_release`. Lets tests inspect durable
    /// source intent/send markers while `send_migration` is actually in flight.
    pub migration_send_park: Arc<Mutex<bool>>,
    pub migration_send_started: Arc<tokio::sync::Notify>,
    pub migration_send_release: Arc<tokio::sync::Notify>,
    /// Optional state recorded by `create_vm`; absent keeps the historical
    /// `Running` default. Destination standby tests set `Created` so the
    /// runtime must not observe a running guest before receive/activation.
    pub create_vm_state: Arc<Mutex<Option<String>>>,
    /// Per-VM state returned by `vm_info`; a VM absent from this map reports
    /// `Running` (the historical mock behaviour). `pause_vm`/`start_vm`/
    /// `stop_vm`/`resume_vm` update it so state-transition tests can assert
    /// the adapter's observed state.
    pub vm_states: Arc<Mutex<HashMap<String, String>>>,
    /// Per-VM lifecycle locks mirroring the process adapter's `vm_op_lock`.
    /// Held across stopped-state proof, pre-callback teardown of a tracked
    /// non-running VMM, and the network mutation callback.
    pub vm_op_locks: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    /// VM ids passed to `start_vm`, in call order. Records the attempt even
    /// when an injected `fail_start`/`start_not_found` failure follows, so a
    /// test can pin that a create with requested `Running` actually issued the
    /// boot (#1036).
    pub start_calls: Arc<Mutex<Vec<String>>>,
    /// When true, `snapshot_vm` fails deterministically (generic `Internal`)
    /// without recording the artifact. Lets E04 tests pin that a failed
    /// running-VM snapshot still resumes the guest.
    pub fail_snapshot: Arc<Mutex<bool>>,
    /// Typed one-shot `snapshot_vm` failure. Consumed on use, without
    /// recording the snapshot call/artifact.
    pub next_snapshot_error: Arc<Mutex<Option<ChvError>>>,
    /// When true, the next `snapshot_vm` failure first writes a partial
    /// `memory-ranges` artifact into the destination leaf, modelling a
    /// Cloud Hypervisor failure after starting the snapshot write. Core must
    /// preserve that non-empty leaf rather than cleaning it up. Consumed on
    /// use.
    pub snapshot_partial_artifact_on_failure: Arc<Mutex<bool>>,
    /// VM ids passed to `pause_vm`, in call order.
    pub pause_calls: Arc<Mutex<Vec<String>>>,
    /// VM ids passed to `inject_nmi`, in call order. NMI never changes VM
    /// state (the mock leaves `vm_states` untouched success or failure).
    pub nmi_calls: Arc<Mutex<Vec<String>>>,
    /// Typed one-shot `inject_nmi` failure. Consumed after recording the call;
    /// the VM state is left unchanged.
    pub next_nmi_error: Arc<Mutex<Option<ChvError>>>,
    /// One-shot deterministic park inside `inject_nmi` after the call is
    /// recorded and before it returns: `nmi_started` fires and the call waits
    /// for `nmi_release`.
    pub nmi_park: Arc<Mutex<bool>>,
    pub nmi_started: Arc<tokio::sync::Notify>,
    pub nmi_release: Arc<tokio::sync::Notify>,
    /// Typed one-shot `pause_vm` failure. The pause attempt is still recorded
    /// in `pause_calls`/`lifecycle_calls`; the VM state is left unchanged.
    pub next_pause_error: Arc<Mutex<Option<ChvError>>>,
    /// Typed one-shot `stop_vm` failure. The VM state is left unchanged.
    pub next_stop_error: Arc<Mutex<Option<ChvError>>>,
    /// One-shot deterministic park inside `pause_vm` after the call is
    /// recorded and before the required VM state changes.
    pub pause_park: Arc<Mutex<bool>>,
    pub pause_started: Arc<tokio::sync::Notify>,
    pub pause_release: Arc<tokio::sync::Notify>,
    /// One-shot deterministic park inside `stop_vm` before the required VM
    /// state changes.
    pub stop_park: Arc<Mutex<bool>>,
    pub stop_started: Arc<tokio::sync::Notify>,
    pub stop_release: Arc<tokio::sync::Notify>,
    /// E07: hot-plugged disks in call order: `(vm_id, path, read_only)`.
    pub added_disks: Arc<Mutex<Vec<(String, std::path::PathBuf, bool)>>>,
    /// m4: the full hot-plug params in call order, so a test can assert the
    /// O_DIRECT intent (`AddDiskParams.direct`) survived to the adapter seam
    /// rather than only the path/read-only projection in `added_disks`.
    pub added_disk_params: Arc<Mutex<Vec<AddDiskParams>>>,
    /// When true, the next `add_disk` fails deterministically (generic
    /// `Internal`) without recording the disk, so the attach unwind path can
    /// be exercised. Consumed on use; per-instance state.
    pub fail_add_disk: Arc<Mutex<bool>>,
    /// A typed one-shot `add_disk` failure. Lets a test pin the Core cleanup
    /// classification for an already-live (buffered/unresolved) or
    /// indeterminate add-disk failure versus a proven-not-applied one.
    pub next_add_disk_error: Arc<Mutex<Option<ChvError>>>,
    /// ADR-053 O2b: overrides the post-add live observation. `None` reports
    /// `Present` only when the requested disk was actually recorded as added;
    /// `Some(observation)` lets tests model RPC acceptance without an applied
    /// device or an uninspectable VMM.
    pub next_add_disk_observation: Arc<Mutex<Option<chv_hypervisor_api::AddedDiskObservation>>>,
    /// One-shot typed error from `observe_added_disk`.
    pub next_observe_added_disk_error: Arc<Mutex<Option<ChvError>>>,
    /// ADR-053 O2c: every live `add_net` call `(vm_id, params)` in call order,
    /// including idempotent replays.
    pub add_net_calls: Arc<Mutex<Vec<(String, AddNetParams)>>>,
    /// ADR-053 O2c: applied live NICs `(vm_id, params)`. Exact replays do not
    /// append a duplicate entry.
    pub added_nets: Arc<Mutex<Vec<(String, AddNetParams)>>>,
    /// ADR-053 O2c: applied live NIC parameters in first-add order. Exact
    /// replays do not append a duplicate entry.
    pub added_net_params: Arc<Mutex<Vec<AddNetParams>>>,
    /// When true, the next `add_net` fails deterministically (generic
    /// `Internal`) without recording the NIC.
    pub fail_add_net: Arc<Mutex<bool>>,
    /// A typed one-shot `add_net` failure.
    pub next_add_net_error: Arc<Mutex<Option<ChvError>>>,
    /// ADR-053 O2c: overrides the post-add live observation.
    pub next_add_net_observation: Arc<Mutex<Option<chv_hypervisor_api::AddedNetObservation>>>,
    /// One-shot typed error from `observe_added_net`.
    pub next_observe_added_net_error: Arc<Mutex<Option<ChvError>>>,
    /// E07: hot-removed device ids in call order: `(vm_id, device_id)`.
    pub removed_devices: Arc<Mutex<Vec<(String, String)>>>,
    /// A typed one-shot `remove_device` failure. Lets the detach path's
    /// "failed call must prove absence" arm be exercised without a live VMM.
    pub next_remove_device_error: Arc<Mutex<Option<ChvError>>>,
    /// When true, the next `get_vm_state` fails with a non-`NotFound`
    /// `Internal` error, exercising the attach path's indeterminate-probe
    /// fail-closed arm. Consumed on use; per-instance state.
    pub fail_get_vm_state: Arc<Mutex<bool>>,
    /// A typed one-shot `vm_info` failure. Consumed on use; lets tests model
    /// an adapter introspection error (for example `Io` or `NotFound`) while
    /// the runtime dir itself has a provably dead or live VMM.
    pub next_vm_info_error: Arc<Mutex<Option<ChvError>>>,
    /// VM ids passed to `resume_vm`, in call order (E04 pause window).
    pub resume_calls: Arc<Mutex<Vec<String>>>,
    /// `(vm_id, destination)` passed to `snapshot_vm`, in call order (E04).
    pub snapshot_calls: Arc<Mutex<Vec<(String, String)>>>,
    /// Relative ordering of the VM snapshot lifecycle: `pause:<vm>`,
    /// `snapshot:<vm>:<destination>`, `resume:<vm>`. Lets E04 tests pin the
    /// pause → consistent snapshot → resume window exactly.
    pub lifecycle_calls: Arc<Mutex<Vec<String>>>,
    /// Compute-update calls `(vm_id, cpus, memory_bytes)` in call order, so a
    /// test can assert the runtime reached the adapter seam even when the
    /// adapter refuses the update before any state change.
    pub update_calls: Arc<Mutex<Vec<(String, u32, u64)>>>,
    /// Platform-identity convergence calls `(vm_id, identity)` in call order
    /// (#1250 metadata-only update).
    pub update_platform_calls: Arc<Mutex<Vec<(String, chv_common::platform::PlatformIdentity)>>>,
    /// A typed one-shot `update_vm_platform_identity` failure. Consumed on
    /// use; lets a test pin error propagation from the identity convergence
    /// seam.
    pub next_update_platform_error: Arc<Mutex<Option<ChvError>>>,
    /// VM ids passed to `vm_info`, in call order. Lets metadata-only update
    /// tests prove the runtime never probes the VMM.
    pub vm_info_calls: Arc<Mutex<Vec<String>>>,
    /// Overrides the live `platform` object returned by `vm_info`. When
    /// `None`, `vm_info` derives the canonical platform JSON from the stored
    /// `VmConfig.platform_identity` (if any). Tests use this to model a live
    /// VMM whose SMBIOS identity drifted from persisted/authoritative state.
    pub vm_info_platform_override: Arc<Mutex<Option<serde_json::Value>>>,
    /// A typed one-shot `update_vm_compute` failure. Consumed on use; lets a
    /// test inject a post-side-effect ambiguous outcome or a deterministic
    /// refusal while keeping its stable public failure class.
    pub next_update_compute_error: Arc<Mutex<Option<ChvError>>>,
    /// #1204 B4.2 default-false granularity proof for the gated live seam.
    pub live_compute_granularity_proven: Arc<Mutex<bool>>,
    /// #1204 B4.2 recorded gated live-compute calls
    /// `(vm_id, cpus, memory_bytes, attempt)` in call order.
    pub live_update_calls: Arc<Mutex<Vec<LiveComputeUpdateCall>>>,
    /// #1204 B4.2 recorded per-dimension live apply operations
    /// `(vm_id, dimension, target, attempt)` in call order.
    pub live_update_dimension_calls: Arc<Mutex<Vec<LiveComputeDimensionUpdateCall>>>,
    /// One-shot deterministic pre-send refusal for the live seam (no progress
    /// event, no VMM/config side effect).
    pub next_live_update_error: Arc<Mutex<Option<ChvError>>>,
    /// One-shot partial-success hook: refuse the memory dimension before its
    /// durable `send` after a confirmed CPU dimension.
    pub live_compute_refuse_memory_before_send: Arc<Mutex<bool>>,
    /// One-shot post-send dimension ambiguity hook: apply the dimension, then
    /// record a dimension `ambiguous` progress event and return `Ambiguous`
    /// with that dimension (models lost reply after effect).
    pub live_compute_ambiguous_dimension_after_send:
        Arc<Mutex<Option<cellhv_core_types::LiveComputeDimension>>>,
    /// One-shot post-send operation-level config ambiguity hook: apply the
    /// dimension and return `Ambiguous { dimension: None, .. }` without
    /// recording verified progress (models persisted-config readback failure).
    pub live_compute_ambiguous_result_after_send:
        Arc<Mutex<Option<cellhv_core_types::LiveComputeDimension>>>,
    /// A typed one-shot legacy `resize_vm` failure. Consumed on use; lets a
    /// test pin that a post-send ambiguous resize keeps its typed outcome
    /// through the legacy RPC surface.
    pub next_resize_error: Arc<Mutex<Option<ChvError>>>,
    /// #1254: recorded live `update_vm_balloon_target` calls
    /// `(vm_id, desired_balloon_bytes, operation_id)` in call order.
    pub balloon_target_updates: Arc<Mutex<Vec<BalloonTargetUpdate>>>,
    /// A typed one-shot `update_vm_balloon_target` failure.
    pub next_balloon_target_error: Arc<Mutex<Option<ChvError>>>,
    /// ADR-053 O2a: recorded live device resize calls
    /// `(vm_id, disk_id, desired_size_bytes, operation_id)` in call order.
    pub resize_disk_calls: Arc<Mutex<Vec<ResizeDiskCall>>>,
    /// One-shot typed `resize_disk` failure (proven-not-applied refusal or
    /// ambiguous/lost-reply `OutcomeUnknown`). Consumed on use.
    pub next_resize_disk_error: Arc<Mutex<Option<ChvError>>>,
    /// `(vm_id, snapshot_dir, operation_id)` passed to
    /// `restore_snapshot_fresh`, in call order (Row 4 Core-managed restore).
    pub restore_snapshot_fresh_calls: Arc<Mutex<Vec<RestoreSnapshotFreshCall>>>,
    /// Validated restore options passed to `restore_snapshot_fresh_with_options`,
    /// in call order.
    pub restore_snapshot_fresh_options:
        Arc<Mutex<Vec<chv_common::restore_options::RestoreOptions>>>,
    /// Validated restore options passed to the legacy `restore_snapshot_with_options`
    /// path, in call order (#1259).
    pub restore_snapshot_options: Arc<Mutex<Vec<chv_common::restore_options::RestoreOptions>>>,
    /// When true, `restore_snapshot_fresh` fails deterministically with a
    /// generic `Internal` error without recording the call or changing state.
    pub fail_restore_snapshot_fresh: Arc<Mutex<bool>>,
    /// Typed one-shot `restore_snapshot_fresh` failure. Consumed on use.
    pub next_restore_snapshot_fresh_error: Arc<Mutex<Option<ChvError>>>,
    /// Runtime root used by the mock to write the durable `restored_paused`
    /// marker after a fresh restore, mirroring the real adapter's contract.
    /// When `None`, the mock keeps its legacy behavior of not touching disk.
    pub restore_runtime_dir: Arc<Mutex<Option<std::path::PathBuf>>>,
    /// One-shot marker-write failure during `restore_snapshot_fresh`; consumed
    /// on use. Models the real adapter's post-restore marker write failing and
    /// tearing the restored VM down without registering state.
    pub fail_restore_snapshot_fresh_marker: Arc<Mutex<bool>>,
    /// One-shot marker-write skip during `restore_snapshot_fresh`; consumed
    /// on use. Models a misbehaving adapter that reports success without
    /// recording the durable `restored_paused` marker contract.
    pub skip_restore_snapshot_fresh_marker: Arc<Mutex<bool>>,
    /// One-shot pre-callback VMM teardown failure for stopped-VM network
    /// mutations. Consumed on use; the removed VMM/state are restored before
    /// the typed failure is returned and the mutation callback never runs.
    pub next_vmm_teardown_error: Arc<Mutex<Option<ChvError>>>,
}

impl MockCloudHypervisorAdapter {
    /// Return the per-VM lifecycle mutex (same keying contract as the real
    /// process adapter).
    pub fn vm_op_lock(&self, vm_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self
            .vm_op_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        locks
            .entry(vm_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Arm a one-shot `add_disk` failure (generic `Internal`). Consumed by the
    /// next hot-plug so the attach error-unwind path can be pinned.
    pub fn fail_next_add_disk(&self) {
        *self.fail_add_disk.lock().unwrap() = true;
    }

    /// Arm a one-shot typed `add_disk` failure, preserving the live-state
    /// classification the real adapter produces.
    pub fn fail_next_add_disk_with(&self, error: ChvError) {
        *self.next_add_disk_error.lock().unwrap() = Some(error);
    }

    /// ADR-053 O2b: model `add_disk` accepting the RPC without a live device
    /// (or an uninspectable VMM) on the next post-add observation.
    pub fn set_next_add_disk_observation(
        &self,
        observation: chv_hypervisor_api::AddedDiskObservation,
    ) {
        *self.next_add_disk_observation.lock().unwrap() = Some(observation);
    }

    /// ADR-053 O2b: arm a one-shot typed error from post-add observation.
    pub fn fail_next_observe_added_disk_with(&self, error: ChvError) {
        *self.next_observe_added_disk_error.lock().unwrap() = Some(error);
    }

    /// ADR-053 O2c: arm a one-shot generic `add_net` failure.
    pub fn fail_next_add_net(&self) {
        *self.fail_add_net.lock().unwrap() = true;
    }

    /// ADR-053 O2c: arm a one-shot typed `add_net` failure.
    pub fn fail_next_add_net_with(&self, error: ChvError) {
        *self.next_add_net_error.lock().unwrap() = Some(error);
    }

    /// ADR-053 O2c: model `add_net` accepting the RPC without a live NIC (or
    /// an uninspectable VMM) on the next post-add observation.
    pub fn set_next_add_net_observation(
        &self,
        observation: chv_hypervisor_api::AddedNetObservation,
    ) {
        *self.next_add_net_observation.lock().unwrap() = Some(observation);
    }

    /// ADR-053 O2c: arm a one-shot typed error from post-add observation.
    pub fn fail_next_observe_added_net_with(&self, error: ChvError) {
        *self.next_observe_added_net_error.lock().unwrap() = Some(error);
    }

    /// Arm a one-shot typed `create_vm` failure, so a deterministic adapter
    /// refusal (for example the ESP preflight) keeps its code and unwinds the
    /// already-prepared resources.
    pub fn fail_next_create_with(&self, error: ChvError) {
        *self.next_create_error.lock().unwrap() = Some(error);
    }

    /// Arm a one-shot typed `remove_device` failure, so the detach path can
    /// prove that a failed removal still fails closed without a live VMM.
    pub fn fail_next_remove_device_with(&self, error: ChvError) {
        *self.next_remove_device_error.lock().unwrap() = Some(error);
    }

    /// Arm a one-shot `get_vm_state` failure that is *not* `NotFound`, so the
    /// attach path's "cannot determine liveness → fail closed" arm is pinned.
    pub fn fail_next_get_vm_state(&self) {
        *self.fail_get_vm_state.lock().unwrap() = true;
    }

    /// Arm a one-shot typed `vm_info` failure.
    pub fn fail_next_vm_info_with(&self, error: ChvError) {
        *self.next_vm_info_error.lock().unwrap() = Some(error);
    }

    /// Override the live `platform` object reported by `vm_info`. Passing
    /// `None` restores derivation from the stored config identity.
    pub fn set_vm_info_platform(&self, platform: impl Into<Option<serde_json::Value>>) {
        *self.vm_info_platform_override.lock().unwrap() = platform.into();
    }

    /// Arm a one-shot typed `inject_nmi` failure. The attempt is still
    /// recorded in `nmi_calls`; the VM state is left unchanged.
    pub fn fail_next_nmi_with(&self, error: ChvError) {
        *self.next_nmi_error.lock().unwrap() = Some(error);
    }

    /// Park the next `inject_nmi` call after it records the call and fires
    /// `nmi_started`/awaits `nmi_release`. One-shot.
    pub fn park_next_nmi(&self) {
        *self.nmi_park.lock().unwrap() = true;
    }

    /// Arm a one-shot typed `pause_vm` failure.
    pub fn fail_next_pause_with(&self, error: ChvError) {
        *self.next_pause_error.lock().unwrap() = Some(error);
    }

    /// Arm a one-shot typed `stop_vm` failure.
    pub fn fail_next_stop_with(&self, error: ChvError) {
        *self.next_stop_error.lock().unwrap() = Some(error);
    }

    /// Park the next `pause_vm` call after it records the call and fires
    /// `pause_started`/awaits `pause_release`. One-shot.
    pub fn park_next_pause(&self) {
        *self.pause_park.lock().unwrap() = true;
    }

    /// Park the next `stop_vm` call after it fires `stop_started`/awaits
    /// `stop_release`. One-shot.
    pub fn park_next_stop(&self) {
        *self.stop_park.lock().unwrap() = true;
    }

    /// Arm a one-shot typed `snapshot_vm` failure.
    pub fn fail_next_snapshot_with(&self, error: ChvError) {
        *self.next_snapshot_error.lock().unwrap() = Some(error);
    }

    /// Arm a one-shot `snapshot_vm` failure that first writes a partial
    /// `memory-ranges` artifact into the destination leaf.
    pub fn fail_next_snapshot_leaving_partial_artifact(&self, error: ChvError) {
        *self.next_snapshot_error.lock().unwrap() = Some(error);
        *self.snapshot_partial_artifact_on_failure.lock().unwrap() = true;
    }

    /// Arm a one-shot typed `update_vm_compute` failure.
    pub fn fail_next_update_compute_with(&self, error: ChvError) {
        *self.next_update_compute_error.lock().unwrap() = Some(error);
    }

    /// #1204 B4.2: opt this mock into the live-compute granularity proof for
    /// hermetic tests. Default false fails closed with
    /// `LIVE_COMPUTE_UPDATE_GRANULARITY_UNPROVEN`.
    pub fn with_live_compute_granularity_proof(self, proven: bool) -> Self {
        *self.live_compute_granularity_proven.lock().unwrap() = proven;
        self
    }

    /// Arm a one-shot deterministic pre-send live-compute refusal.
    pub fn fail_next_live_update_with(&self, error: ChvError) {
        *self.next_live_update_error.lock().unwrap() = Some(error);
    }

    /// Arm the one-shot partial-success hook refusing memory before send.
    pub fn refuse_live_compute_memory_before_send(&self) {
        *self.live_compute_refuse_memory_before_send.lock().unwrap() = true;
    }

    /// Arm a one-shot dimension-specific post-send ambiguity for `dimension`.
    pub fn make_next_live_update_ambiguous(
        &self,
        dimension: cellhv_core_types::LiveComputeDimension,
    ) {
        *self
            .live_compute_ambiguous_dimension_after_send
            .lock()
            .unwrap() = Some(dimension);
    }

    /// Arm a one-shot operation-level config/readback ambiguity after applying
    /// `dimension`.
    pub fn make_next_live_update_config_ambiguous(
        &self,
        dimension: cellhv_core_types::LiveComputeDimension,
    ) {
        *self
            .live_compute_ambiguous_result_after_send
            .lock()
            .unwrap() = Some(dimension);
    }

    /// Arm a one-shot typed `update_vm_platform_identity` failure.
    pub fn fail_next_update_platform_with(&self, error: ChvError) {
        *self.next_update_platform_error.lock().unwrap() = Some(error);
    }

    /// Arm a one-shot typed legacy `resize_vm` failure.
    pub fn fail_next_resize_with(&self, error: ChvError) {
        *self.next_resize_error.lock().unwrap() = Some(error);
    }

    /// #1254: arm a one-shot typed balloon-target update failure.
    pub fn fail_next_balloon_target_with(&self, error: ChvError) {
        *self.next_balloon_target_error.lock().unwrap() = Some(error);
    }

    /// ADR-053 O2a: arm a one-shot typed live `resize_disk` failure. The call
    /// is still recorded in `resize_disk_calls` so tests can prove ordering
    /// and exact disk id/size even when the device outcome is partial or
    /// ambiguous.
    pub fn fail_next_resize_disk_with(&self, error: ChvError) {
        *self.next_resize_disk_error.lock().unwrap() = Some(error);
    }

    /// Configure the runtime root used for durable restore-marker writes.
    pub fn with_runtime_dir(self, runtime_dir: std::path::PathBuf) -> Self {
        *self.restore_runtime_dir.lock().unwrap() = Some(runtime_dir);
        self
    }

    /// Arm a one-shot restore-marker write failure in
    /// `restore_snapshot_fresh`. Consumed on use.
    pub fn fail_next_restore_marker_write(&self) {
        *self.fail_restore_snapshot_fresh_marker.lock().unwrap() = true;
    }

    /// Arm a one-shot restore-marker write skip in
    /// `restore_snapshot_fresh`. Consumed on use.
    pub fn skip_next_restore_marker_write(&self) {
        *self.skip_restore_snapshot_fresh_marker.lock().unwrap() = true;
    }

    /// Arm a one-shot pre-callback VMM teardown failure in
    /// `apply_stopped_vm_network_mutation`. The mock removes then restores the
    /// VMM/state and returns typed `Failed` without invoking the callback.
    pub fn fail_next_vmm_teardown_with(&self, error: ChvError) {
        *self.next_vmm_teardown_error.lock().unwrap() = Some(error);
    }

    /// Park the next `send_migration` call after it records the call and fires
    /// `migration_send_started`/awaits `migration_send_release`. One-shot.
    pub fn park_next_migration_send(&self) {
        *self.migration_send_park.lock().unwrap() = true;
    }

    /// Park the next `receive_migration` call after it records the call and
    /// fires `migration_receive_started`; it waits for release or standby
    /// deletion. One-shot.
    pub fn park_next_migration_receive(&self) {
        *self.migration_receive_park.lock().unwrap() = true;
    }

    /// Park the next `receive_migration_ready` call after it records the call
    /// and fires `migration_receive_ready_started`; it waits for release or
    /// standby deletion. One-shot.
    pub fn park_next_migration_receive_ready(&self) {
        *self.migration_receive_ready_park.lock().unwrap() = true;
    }

    /// Hold the next aborted parked `receive_migration` call after abort is
    /// observed and before it returns. One-shot; the caller resumes it with
    /// `migration_receive_abort_release`.
    pub fn hold_next_migration_receive_after_abort(&self) {
        *self.migration_receive_hold_after_abort.lock().unwrap() = true;
    }

    /// Pause the next `create_vm` after the standby VM is recorded and before
    /// the call returns. One-shot; resume with `create_vm_return_pause_release`.
    pub fn pause_next_create_vm_return(&self) {
        *self.create_vm_return_pause.lock().unwrap() = true;
    }

    /// Seed a VM with an explicit `vm_info` state. Used by lease-enforcement
    /// tests to distinguish a running guest from an already paused/stopped
    /// one without driving a full create.
    pub fn seed_vm(&self, vm_id: &str, state: &str) {
        self.vms
            .lock()
            .unwrap()
            .entry(vm_id.to_string())
            .or_insert_with(|| VmConfig {
                max_vcpus: None,
                max_memory_bytes: None,
                memory_hotplug_method: None,
                balloon: None,
                vm_id: vm_id.to_string(),
                cpus: 1,
                memory_bytes: 1024,
                topology: None,
                core_scheduling: None,
                kernel_path: std::path::PathBuf::from("/dev/null"),
                firmware_path: None,
                disks: Vec::new(),
                nics: Vec::new(),
                api_socket_path: std::path::PathBuf::from("/dev/null"),
                cloud_init_userdata: None,
                hypervisor_overrides: None,
                vsock: None,
                platform_identity: None,

                boot_mode: None,
                initramfs_path: None,
                cmdline: None,
                boot_identity: None,
            });
        self.vm_states
            .lock()
            .unwrap()
            .insert(vm_id.to_string(), state.to_string());
    }

    /// NMI side effect without acquiring the per-VM lifecycle lock. Callers
    /// MUST hold `vm_op_lock(vm_id)` (or call through a trait method that
    /// does). Mirrors the process adapter's low-level NMI path.
    async fn inject_nmi_locked(&self, vm_id: &str) -> Result<(), ChvError> {
        self.nmi_calls.lock().unwrap().push(vm_id.to_string());
        if let Some(error) = self.next_nmi_error.lock().unwrap().take() {
            return Err(error);
        }
        if std::mem::take(&mut *self.nmi_park.lock().unwrap()) {
            self.nmi_started.notify_one();
            self.nmi_release.notified().await;
        }
        // Diagnostic side effect only: never mutate recorded VM state.
        Ok(())
    }
}

#[async_trait]
impl CloudHypervisorAdapter for MockCloudHypervisorAdapter {
    async fn create_vm(
        &self,
        config: &VmConfig,
        _operation_id: Option<&str>,
    ) -> Result<String, ChvError> {
        let _lifecycle = self.vm_op_lock(&config.vm_id).lock_owned().await;
        if std::mem::take(&mut *self.park_create.lock().unwrap()) {
            self.create_parked.notify_one();
            std::future::pending::<()>().await;
        }
        if let Some(error) = self.next_create_error.lock().unwrap().take() {
            return Err(error);
        }
        if *self.fail_create.lock().unwrap() {
            return Err(ChvError::Internal {
                reason: "forced create failure (fail_create knob)".to_string(),
            });
        }
        let runtime_dir = self.restore_runtime_dir.lock().unwrap().clone();
        if let Some(runtime_dir) = runtime_dir {
            let vm_dir = chv_hypervisor_api::resources::vm_runtime_dir(&runtime_dir, &config.vm_id);
            tokio::fs::create_dir_all(&vm_dir)
                .await
                .map_err(|error| ChvError::Io {
                    path: vm_dir.to_string_lossy().to_string(),
                    source: error,
                })?;
            crate::process::persist_create_vm_artifacts(config, &vm_dir, None)?;
        }
        self.vms
            .lock()
            .unwrap()
            .insert(config.vm_id.clone(), config.clone());
        let state = self
            .create_vm_state
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| "Running".to_string());
        self.vm_states
            .lock()
            .unwrap()
            .insert(config.vm_id.clone(), state);
        if std::mem::take(&mut *self.create_vm_return_pause.lock().unwrap()) {
            self.create_vm_return_pause_started.notify_one();
            self.create_vm_return_pause_release.notified().await;
        }
        Ok(config.vm_id.clone())
    }

    async fn start_vm(
        &self,
        vm_id: &str,
        _operation_id: Option<&str>,
    ) -> Result<BootObservation, ChvError> {
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        self.start_calls.lock().unwrap().push(vm_id.to_string());
        if std::mem::take(&mut *self.start_not_found.lock().unwrap()) {
            return Err(ChvError::NotFound {
                resource: "vm".to_string(),
                id: vm_id.to_string(),
            });
        }
        if *self.start_backend_unavailable.lock().unwrap() {
            return Err(ChvError::BackendUnavailable {
                backend: "console-log".to_string(),
                reason: "forced console generation barrier failure (mock)".to_string(),
            });
        }
        if *self.fail_start.lock().unwrap() {
            return Err(ChvError::Internal {
                reason: "forced start failure (fail_start knob)".to_string(),
            });
        }
        if *self.boot_did_not_execute.lock().unwrap() {
            return Err(ChvError::BootDidNotExecute {
                vm_id: vm_id.to_string(),
                detail: "forced boot-liveness timeout (boot_did_not_execute knob)".to_string(),
            });
        }
        if self.vms.lock().unwrap().contains_key(vm_id) {
            self.vm_states
                .lock()
                .unwrap()
                .insert(vm_id.to_string(), "Running".to_string());
        }
        Ok(*self.start_outcome.lock().unwrap())
    }

    async fn stop_vm(
        &self,
        vm_id: &str,
        _force: bool,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        if std::mem::take(&mut *self.stop_park.lock().unwrap()) {
            self.stop_started.notify_one();
            self.stop_release.notified().await;
        }
        if let Some(error) = self.next_stop_error.lock().unwrap().take() {
            return Err(error);
        }
        if self.vms.lock().unwrap().contains_key(vm_id) {
            self.vm_states
                .lock()
                .unwrap()
                .insert(vm_id.to_string(), "Stopped".to_string());
        }
        Ok(())
    }

    async fn delete_vm(&self, vm_id: &str, _operation_id: Option<&str>) -> Result<(), ChvError> {
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        if *self.fail_delete.lock().unwrap() {
            return Err(ChvError::Internal {
                reason: "forced delete failure (fail_delete knob)".to_string(),
            });
        }
        // Model the real process adapter: a delete for a VM with no runtime
        // entry (force-stopped, or already deleted) is NotFound. The
        // idempotency policy for that case belongs to the Core runtime's
        // delete arm, which owns the runtime-dir layout.
        if self.vms.lock().unwrap().remove(vm_id).is_none() {
            return Err(ChvError::NotFound {
                resource: "vm".to_string(),
                id: vm_id.to_string(),
            });
        }
        self.vm_states.lock().unwrap().remove(vm_id);
        if let Some(runtime_dir) = self.restore_runtime_dir.lock().unwrap().clone() {
            let vm_dir = chv_hypervisor_api::resources::vm_runtime_dir(&runtime_dir, vm_id);
            crate::process::remove_confined_regular_file_best_effort(
                &vm_dir,
                crate::process::VM_CONFIG_FILE_NAME,
                vm_id,
                "mock deleted vm config",
            );
            crate::process::remove_confined_regular_file_best_effort(
                &vm_dir,
                crate::process::VM_NETWORK_METADATA_FILE_NAME,
                vm_id,
                "mock deleted vm network attachment metadata",
            );
            crate::process::remove_confined_regular_file_best_effort(
                &vm_dir,
                crate::vm_boot_identity::VM_BOOT_IDENTITY_FILE_NAME,
                vm_id,
                "mock deleted vm boot identity sidecar",
            );
        }
        self.migration_receive_aborted.fire();
        Ok(())
    }

    async fn reboot_vm(
        &self,
        vm_id: &str,
        _operation_id: Option<&str>,
    ) -> Result<BootObservation, ChvError> {
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        if *self.fail_start.lock().unwrap() {
            return Err(ChvError::Internal {
                reason: "forced reboot failure (fail_start knob)".to_string(),
            });
        }
        if *self.boot_did_not_execute.lock().unwrap() {
            return Err(ChvError::BootDidNotExecute {
                vm_id: vm_id.to_string(),
                detail: "forced reboot-liveness timeout (boot_did_not_execute knob)".to_string(),
            });
        }
        Ok(BootObservation::Observed)
    }

    async fn pause_vm(&self, vm_id: &str, _operation_id: Option<&str>) -> Result<(), ChvError> {
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        self.pause_calls.lock().unwrap().push(vm_id.to_string());
        self.lifecycle_calls
            .lock()
            .unwrap()
            .push(format!("pause:{vm_id}"));
        if let Some(error) = self.next_pause_error.lock().unwrap().take() {
            return Err(error);
        }
        if std::mem::take(&mut *self.pause_park.lock().unwrap()) {
            self.pause_started.notify_one();
            self.pause_release.notified().await;
        }
        if self.vms.lock().unwrap().contains_key(vm_id) {
            self.vm_states
                .lock()
                .unwrap()
                .insert(vm_id.to_string(), "Paused".to_string());
        }
        Ok(())
    }

    async fn resume_vm(&self, vm_id: &str, _operation_id: Option<&str>) -> Result<(), ChvError> {
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        self.resume_calls.lock().unwrap().push(vm_id.to_string());
        self.lifecycle_calls
            .lock()
            .unwrap()
            .push(format!("resume:{vm_id}"));
        if *self.fail_resume.lock().unwrap() {
            return Err(ChvError::Internal {
                reason: "forced resume failure (fail_resume knob)".to_string(),
            });
        }
        if self.vms.lock().unwrap().contains_key(vm_id) {
            self.vm_states
                .lock()
                .unwrap()
                .insert(vm_id.to_string(), "Running".to_string());
        }
        Ok(())
    }

    async fn power_button(&self, vm_id: &str, _operation_id: Option<&str>) -> Result<(), ChvError> {
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        Ok(())
    }

    async fn inject_nmi(&self, vm_id: &str, _operation_id: Option<&str>) -> Result<(), ChvError> {
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        self.inject_nmi_locked(vm_id).await
    }

    /// #1249 review: mirror the process adapter's atomic Running proof + NMI
    /// send under the same per-VM lifecycle lock used by pause/stop.
    async fn inject_nmi_if_running(
        &self,
        vm_id: &str,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        let info = match self.vm_info(vm_id).await {
            Ok(info) => info,
            Err(error @ ChvError::NotFound { .. }) => return Err(error),
            Err(error) => {
                return Err(ChvError::Precondition {
                    code: "INJECT_NMI_VM_STATE_UNOBSERVED".to_string(),
                    reason: format!("vm {vm_id} live state could not be read before NMI: {error}"),
                });
            }
        };
        if !info.state.eq_ignore_ascii_case("Running") {
            return Err(ChvError::Precondition {
                code: "INJECT_NMI_VM_NOT_RUNNING".to_string(),
                reason: format!(
                    "vm {vm_id} is in state {:?}, not Running; refusing NMI",
                    info.state
                ),
            });
        }
        self.inject_nmi_locked(vm_id).await
    }

    async fn resize_vm(
        &self,
        vm_id: &str,
        cpus: Option<u32>,
        memory_bytes: Option<u64>,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        if let Some(error) = self.next_resize_error.lock().unwrap().take() {
            return Err(error);
        }
        let mut map = self.vms.lock().unwrap();
        let config = map.get_mut(vm_id).ok_or_else(|| ChvError::NotFound {
            resource: "vm".to_string(),
            id: vm_id.to_string(),
        })?;
        if let Some(c) = cpus {
            config.cpus = c;
        }
        if let Some(m) = memory_bytes {
            config.memory_bytes = m;
        }
        Ok(())
    }

    async fn update_vm_balloon_target(
        &self,
        vm_id: &str,
        desired_balloon_bytes: u64,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        self.balloon_target_updates.lock().unwrap().push((
            vm_id.to_string(),
            desired_balloon_bytes,
            operation_id.map(str::to_string),
        ));
        if let Some(error) = self.next_balloon_target_error.lock().unwrap().take() {
            return Err(error);
        }
        let state = self
            .vm_states
            .lock()
            .unwrap()
            .get(vm_id)
            .cloned()
            .unwrap_or_else(|| "Running".to_string());
        if !state.eq_ignore_ascii_case("running") {
            return Err(ChvError::Precondition {
                code: "BALLOON_UPDATE_NOT_RUNNING".to_string(),
                reason: format!("vm {vm_id} is in state {state:?}, not Running"),
            });
        }
        let mut map = self.vms.lock().unwrap();
        let config = map.get_mut(vm_id).ok_or_else(|| ChvError::NotFound {
            resource: "vm".to_string(),
            id: vm_id.to_string(),
        })?;
        let Some(balloon) = config.balloon.as_mut() else {
            return Err(ChvError::Precondition {
                code: "BALLOON_NOT_CONFIGURED".to_string(),
                reason: format!("vm {vm_id} has no virtio-balloon device configured"),
            });
        };
        balloon.size_bytes = desired_balloon_bytes;
        balloon
            .validate_for_memory(config.memory_bytes)
            .map_err(|reason| ChvError::InvalidArgument {
                field: "balloon.size_bytes".to_string(),
                reason,
            })?;
        Ok(())
    }

    async fn apply_stopped_vm_network_mutation(
        &self,
        vm_id: &str,
        _operation_id: Option<&str>,
        mutation: &dyn StoppedVmNetworkMutation,
    ) -> Result<(), StoppedVmNetworkMutationError> {
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        let state = match self.get_vm_state(vm_id).await {
            Ok(state) => state,
            Err(ChvError::NotFound { .. }) => {
                // Absent VMM is the authoritative stopped state.
                LIVE_NETWORK_ATTACH_LIFECYCLE_VM
                    .scope(vm_id.to_string(), mutation.apply())
                    .await
                    .map_err(StoppedVmNetworkMutationError::Failed)?;
                return Ok(());
            }
            Err(error) => {
                return Err(StoppedVmNetworkMutationError::RequiresStoppedVm {
                    reason: format!(
                        "cannot prove vm {vm_id} is stopped before network attachment: {error}"
                    ),
                });
            }
        };
        match state.to_ascii_lowercase().as_str() {
            "stopped" | "created" | "shutdown" => {
                // Mirror the process adapter: every tracked VMM reporting the
                // stopped vocabulary holds its old loaded config and is
                // retired BEFORE the callback runs. A teardown failure
                // restores the VMM/state and fails without side effects; a
                // callback failure leaves the VMM truthfully retired so a
                // retry converges through the absent-VMM path.
                let removed_vm = self.vms.lock().unwrap().remove(vm_id);
                let removed_state = self.vm_states.lock().unwrap().remove(vm_id);
                if let Some(error) = self.next_vmm_teardown_error.lock().unwrap().take() {
                    if let Some(vm) = removed_vm {
                        self.vms.lock().unwrap().insert(vm_id.to_string(), vm);
                    }
                    if let Some(previous_state) = removed_state {
                        self.vm_states
                            .lock()
                            .unwrap()
                            .insert(vm_id.to_string(), previous_state);
                    }
                    return Err(StoppedVmNetworkMutationError::Failed(error));
                }
                LIVE_NETWORK_ATTACH_LIFECYCLE_VM
                    .scope(vm_id.to_string(), mutation.apply())
                    .await
                    .map_err(StoppedVmNetworkMutationError::Failed)?;
                Ok(())
            }
            _ => Err(StoppedVmNetworkMutationError::RequiresStoppedVm {
                reason: format!("vm {vm_id} is in state {state:?}, not a proven stopped state"),
            }),
        }
    }

    async fn apply_live_vm_network_attach(
        &self,
        vm_id: &str,
        _operation_id: Option<&str>,
        mutation: &dyn LiveVmNetworkAttachMutation,
    ) -> Result<(), LiveVmNetworkAttachMutationError> {
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        match self.vm_info(vm_id).await {
            Ok(info) if info.state.eq_ignore_ascii_case("Running") => {}
            Ok(info) => {
                return Err(LiveVmNetworkAttachMutationError::RequiresRunningVm {
                    reason: format!(
                        "vm {vm_id} is in state {:?}, not Running; refusing live NIC attach",
                        info.state
                    ),
                });
            }
            Err(error) => return Err(LiveVmNetworkAttachMutationError::Failed(error)),
        }
        // Mirror the process adapter: the lifecycle lock is already held on
        // this task, so mark task-local ownership for helpers such as
        // `observe_added_net` that must not self-deadlock.
        LIVE_NETWORK_ATTACH_LIFECYCLE_VM
            .scope(vm_id.to_string(), mutation.apply())
            .await
            .map_err(LiveVmNetworkAttachMutationError::Failed)
    }

    async fn update_vm_platform_identity(
        &self,
        vm_id: &str,
        platform: &chv_common::platform::PlatformIdentity,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        self.update_platform_calls
            .lock()
            .unwrap()
            .push((vm_id.to_string(), platform.clone()));
        if let Some(error) = self.next_update_platform_error.lock().unwrap().take() {
            return Err(error);
        }
        let mut map = self.vms.lock().unwrap();
        let config = map.get_mut(vm_id).ok_or_else(|| ChvError::NotFound {
            resource: "vm".to_string(),
            id: vm_id.to_string(),
        })?;
        // The mock has no separate persisted config, so record convergence on
        // the stored next-boot config without changing the live state.
        config.platform_identity = Some(platform.clone());
        Ok(())
    }

    async fn update_vm_compute_spec(
        &self,
        vm_id: &str,
        compute: &cellhv_core_types::ComputeSpec,
        platform: Option<&chv_common::platform::PlatformIdentity>,
        _operation_id: Option<&str>,
    ) -> Result<ComputeUpdateOutcome, ChvError> {
        compute.validate()?;
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        if let Some(identity) = platform {
            identity
                .validate_with_vm_id(vm_id)
                .map_err(|reason| ChvError::InvalidArgument {
                    field: "platform_identity".to_string(),
                    reason,
                })?;
        }
        if let Some(error) = self.next_update_compute_error.lock().unwrap().take() {
            return Err(error);
        }
        let mut map = self.vms.lock().unwrap();
        let config = map.get_mut(vm_id).ok_or_else(|| ChvError::NotFound {
            resource: "vm".to_string(),
            id: vm_id.to_string(),
        })?;
        // Reservation fields are immutable after create; absent fields on both
        // sides stay unreserved and preserve historical updates that grow the
        // current allocation.
        if compute.max_vcpus != config.max_vcpus
            || compute.max_memory_bytes != config.max_memory_bytes
            || compute.memory_hotplug_method != config.memory_hotplug_method
        {
            return Err(ChvError::InvalidArgument {
                field: "compute.max_vcpus".to_string(),
                reason: "compute reservation fields are immutable after create".to_string(),
            });
        }
        if config
            .max_vcpus
            .is_some_and(|ceiling| compute.vcpus > ceiling)
            || config
                .max_memory_bytes
                .is_some_and(|ceiling| compute.memory_bytes > ceiling)
        {
            return Err(ChvError::InvalidArgument {
                field: "compute.max_memory_bytes".to_string(),
                reason: "compute update exceeds the immutable reservation ceiling".to_string(),
            });
        }
        self.update_calls.lock().unwrap().push((
            vm_id.to_string(),
            compute.vcpus,
            compute.memory_bytes,
        ));
        let state = self
            .vm_states
            .lock()
            .unwrap()
            .get(vm_id)
            .cloned()
            .unwrap_or_else(|| "Running".to_string());
        match state.as_str() {
            "Running" | "Paused" | "BreakPoint" => {
                if config.cpus == compute.vcpus && config.memory_bytes == compute.memory_bytes {
                    if config.topology != compute.topology
                        || config.core_scheduling != compute.core_scheduling
                    {
                        return Err(ChvError::Unimplemented {
                            reason: format!(
                                "live cpu topology/core_scheduling update for running vm {vm_id} is unsupported by the mock adapter; stop the VM and retry for next-boot application"
                            ),
                        });
                    }
                    if let Some(identity) = platform {
                        config.platform_identity = Some(identity.clone());
                    }
                    Ok(ComputeUpdateOutcome::AlreadyConverged)
                } else {
                    Err(ChvError::Unimplemented {
                        reason: format!(
                            "live compute update for running vm {vm_id} is unsupported by the mock adapter"
                        ),
                    })
                }
            }
            "Stopped" | "Created" | "Shutdown" => {
                config.cpus = compute.vcpus;
                config.memory_bytes = compute.memory_bytes;
                config.topology = compute.topology;
                config.core_scheduling = compute.core_scheduling;
                if let Some(identity) = platform {
                    config.platform_identity = Some(identity.clone());
                }
                Ok(ComputeUpdateOutcome::PersistedForNextBoot)
            }
            other => Err(ChvError::Internal {
                reason: format!("cannot update vm {vm_id} in unknown state {other}"),
            }),
        }
    }

    async fn live_update_vm_compute_spec(
        &self,
        vm_id: &str,
        compute: &cellhv_core_types::ComputeSpec,
        platform: Option<&chv_common::platform::PlatformIdentity>,
        _operation_id: Option<&str>,
        attempt: u32,
        progress: &dyn LiveComputeProgressSink,
    ) -> Result<LiveComputeUpdateOutcome, ChvError> {
        use cellhv_core_types::{LiveComputeDimension, LiveComputeProgressPhase};
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        if !is_safe_resource_id(vm_id) {
            return Err(ChvError::NotFound {
                resource: "vm".to_string(),
                id: vm_id.to_string(),
            });
        }
        compute.validate()?;
        if let Some(identity) = platform {
            identity
                .validate_with_vm_id(vm_id)
                .map_err(|reason| ChvError::InvalidArgument {
                    field: "platform_identity".to_string(),
                    reason,
                })?;
        }
        self.live_update_calls.lock().unwrap().push((
            vm_id.to_string(),
            compute.vcpus,
            compute.memory_bytes,
            attempt,
        ));
        if let Some(error) = self.next_live_update_error.lock().unwrap().take() {
            return Err(error);
        }
        if !*self.live_compute_granularity_proven.lock().unwrap() {
            return Err(ChvError::Precondition {
                code: cellhv_core_types::LIVE_COMPUTE_UPDATE_GRANULARITY_UNPROVEN.to_string(),
                reason: "live compute growth granularity is unproven; refusing to invent or round an alignment before B4.3 pins it"
                    .to_string(),
            });
        }
        let state = self
            .vm_states
            .lock()
            .unwrap()
            .get(vm_id)
            .cloned()
            .unwrap_or_else(|| "Running".to_string());
        if state != "Running" {
            return Err(ChvError::Precondition {
                code: cellhv_core_types::LIVE_COMPUTE_UPDATE_STATE_UNSUPPORTED.to_string(),
                reason: format!(
                    "live compute update requires a running VM; vm {vm_id} reports state {state}"
                ),
            });
        }
        let (observed_cpus, observed_memory, reservation_matches) = {
            let map = self.vms.lock().unwrap();
            let config = map.get(vm_id).ok_or_else(|| ChvError::NotFound {
                resource: "vm".to_string(),
                id: vm_id.to_string(),
            })?;
            (
                config.cpus,
                config.memory_bytes,
                config.max_vcpus == compute.max_vcpus
                    && config.max_memory_bytes == compute.max_memory_bytes
                    && config.memory_hotplug_method == compute.memory_hotplug_method,
            )
        };
        if !reservation_matches {
            return Err(ChvError::Precondition {
                code: cellhv_core_types::LIVE_COMPUTE_UPDATE_RESERVATION_MISMATCH.to_string(),
                reason: format!(
                    "mock live vm.info reservation does not match the immutable compute reservation for vm {vm_id}"
                ),
            });
        }
        let current_spec = cellhv_core_types::ComputeSpec {
            vcpus: observed_cpus,
            memory_bytes: observed_memory,
            topology: compute.topology,
            core_scheduling: compute.core_scheduling,
            max_vcpus: compute.max_vcpus,
            max_memory_bytes: compute.max_memory_bytes,
            memory_hotplug_method: compute.memory_hotplug_method,
        };
        cellhv_core_types::validate_live_compute_transition(&current_spec, compute)?;

        let target_cpu = compute.vcpus;
        let target_memory = compute.memory_bytes;
        let mut current_cpus = observed_cpus;
        let mut current_memory = observed_memory;
        let cpu_at_target = current_cpus == target_cpu;
        let memory_at_target = current_memory == target_memory;
        let mut applied_any = false;

        // Inspect durable progress before any side effect; never blindly
        // resend unresolved dimensions or conflict with live state.
        for (dimension, at_target, target, observed) in [
            (
                LiveComputeDimension::Cpu,
                cpu_at_target,
                u64::from(target_cpu),
                u64::from(current_cpus),
            ),
            (
                LiveComputeDimension::Memory,
                memory_at_target,
                target_memory,
                current_memory,
            ),
        ] {
            let Some((phase, prior_target)) = progress.latest_progress(dimension) else {
                continue;
            };
            let resolved =
                at_target && prior_target == target && phase == LiveComputeProgressPhase::Verified;
            let inspection_resolvable = at_target
                && prior_target == target
                && matches!(
                    phase,
                    LiveComputeProgressPhase::Send | LiveComputeProgressPhase::Ambiguous
                );
            if resolved {
                continue;
            }
            if inspection_resolvable {
                progress
                    .record_progress(
                        dimension,
                        LiveComputeProgressPhase::Verified,
                        target,
                        target,
                        attempt,
                        None,
                        None,
                    )
                    .await
                    .map_err(|_| ChvError::OutcomeUnknown {
                        operation: "live compute progress".to_string(),
                        reason: "verified live compute progress could not be recorded".to_string(),
                    })?;
                continue;
            }
            let (code, detail) = if matches!(phase, LiveComputeProgressPhase::Verified) {
                (
                    "LIVE_COMPUTE_PROGRESS_CONFLICT",
                    "durable verified live compute progress conflicts with live vm.info; inspect before retrying",
                )
            } else {
                (
                    "LIVE_COMPUTE_UNRESOLVED_PROGRESS",
                    "durable live compute progress is unresolved; inspect the VM before retrying",
                )
            };
            progress
                .record_progress(
                    dimension,
                    LiveComputeProgressPhase::Ambiguous,
                    target,
                    observed,
                    attempt,
                    Some(code),
                    Some(detail),
                )
                .await
                .map_err(|_| ChvError::OutcomeUnknown {
                    operation: "live compute progress".to_string(),
                    reason: "durable live compute ambiguity could not be recorded".to_string(),
                })?;
            return Ok(LiveComputeUpdateOutcome::Ambiguous {
                dimension: Some(dimension),
                error_code: code.to_string(),
                reason: detail.to_string(),
            });
        }

        for (dimension, at_target, target) in [
            (
                LiveComputeDimension::Cpu,
                cpu_at_target,
                u64::from(target_cpu),
            ),
            (
                LiveComputeDimension::Memory,
                memory_at_target,
                target_memory,
            ),
        ] {
            if at_target {
                continue;
            }
            #[cfg(test)]
            {}
            if dimension == LiveComputeDimension::Memory
                && std::mem::take(&mut *self.live_compute_refuse_memory_before_send.lock().unwrap())
            {
                let confirmed_cpu = u64::from(current_cpus) == u64::from(target_cpu);
                let confirmed_memory = current_memory == target_memory;
                if confirmed_cpu || confirmed_memory {
                    return Ok(LiveComputeUpdateOutcome::Partial {
                        confirmed_cpu_target: confirmed_cpu.then_some(u64::from(target_cpu)),
                        confirmed_memory_target: confirmed_memory.then_some(target_memory),
                        observed_cpus: current_cpus,
                        observed_memory_bytes: current_memory,
                    });
                }
                return Err(ChvError::Precondition {
                    code: cellhv_core_types::LIVE_COMPUTE_UPDATE_STATE_UNSUPPORTED.to_string(),
                    reason: "live compute memory dimension was refused before send".to_string(),
                });
            }
            let observed = match dimension {
                LiveComputeDimension::Cpu => u64::from(current_cpus),
                LiveComputeDimension::Memory => current_memory,
            };
            progress
                .record_progress(
                    dimension,
                    LiveComputeProgressPhase::Send,
                    target,
                    observed,
                    attempt,
                    None,
                    None,
                )
                .await
                .map_err(|_| ChvError::Internal {
                    reason: "durable live compute send progress could not be recorded".to_string(),
                })?;
            // Apply the dimension to the mock's live/persisted config.
            {
                let mut map = self.vms.lock().unwrap();
                let config = map.get_mut(vm_id).ok_or_else(|| ChvError::NotFound {
                    resource: "vm".to_string(),
                    id: vm_id.to_string(),
                })?;
                match dimension {
                    LiveComputeDimension::Cpu => config.cpus = target_cpu,
                    LiveComputeDimension::Memory => config.memory_bytes = target_memory,
                }
            }
            self.live_update_dimension_calls.lock().unwrap().push((
                vm_id.to_string(),
                dimension,
                target,
                attempt,
            ));
            match dimension {
                LiveComputeDimension::Cpu => current_cpus = target_cpu,
                LiveComputeDimension::Memory => current_memory = target_memory,
            }
            applied_any = true;
            let ambiguous_dimension = {
                let mut slot = self
                    .live_compute_ambiguous_dimension_after_send
                    .lock()
                    .unwrap();
                if *slot == Some(dimension) {
                    slot.take()
                } else {
                    None
                }
            };
            if ambiguous_dimension.is_some() {
                progress
                    .record_progress(
                        dimension,
                        LiveComputeProgressPhase::Ambiguous,
                        target,
                        observed,
                        attempt,
                        Some("VMM_RESIZE_OUTCOME_UNKNOWN"),
                        Some("VMM resize reply was lost or timed out after delivery; inspect before retrying"),
                    )
                    .await
                    .map_err(|_| ChvError::OutcomeUnknown {
                        operation: "live compute progress".to_string(),
                        reason: "durable dimension ambiguity could not be recorded".to_string(),
                    })?;
                return Ok(LiveComputeUpdateOutcome::Ambiguous {
                    dimension: Some(dimension),
                    error_code: "VMM_RESIZE_OUTCOME_UNKNOWN".to_string(),
                    reason: "VMM resize reply was lost or timed out after delivery; inspect before retrying"
                        .to_string(),
                });
            }
            let ambiguous_result = {
                let mut slot = self
                    .live_compute_ambiguous_result_after_send
                    .lock()
                    .unwrap();
                if *slot == Some(dimension) {
                    slot.take()
                } else {
                    None
                }
            };
            if ambiguous_result.is_some() {
                return Ok(LiveComputeUpdateOutcome::Ambiguous {
                    dimension: None,
                    error_code: "LIVE_COMPUTE_CONFIG_AMBIGUOUS".to_string(),
                    reason:
                        "post-VMM persisted config rewrite/readback failed; inspect before retrying"
                            .to_string(),
                });
            }
            progress
                .record_progress(
                    dimension,
                    LiveComputeProgressPhase::Verified,
                    target,
                    target,
                    attempt,
                    None,
                    None,
                )
                .await
                .map_err(|_| ChvError::OutcomeUnknown {
                    operation: "live compute progress".to_string(),
                    reason: "verified live compute progress could not be recorded".to_string(),
                })?;
        }
        if let Some(identity) = platform {
            if let Some(config) = self.vms.lock().unwrap().get_mut(vm_id) {
                config.platform_identity = Some(identity.clone());
            }
        }
        if applied_any {
            Ok(LiveComputeUpdateOutcome::Converged {
                observed_cpus: current_cpus,
                observed_memory_bytes: current_memory,
            })
        } else {
            Ok(LiveComputeUpdateOutcome::AlreadyConverged {
                observed_cpus: current_cpus,
                observed_memory_bytes: current_memory,
            })
        }
    }

    async fn update_vm_compute(
        &self,
        vm_id: &str,
        cpus: u32,
        memory_bytes: u64,
        platform: Option<&chv_common::platform::PlatformIdentity>,
        _operation_id: Option<&str>,
    ) -> Result<ComputeUpdateOutcome, ChvError> {
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        if let Some(identity) = platform {
            identity
                .validate_with_vm_id(vm_id)
                .map_err(|reason| ChvError::InvalidArgument {
                    field: "platform_identity".to_string(),
                    reason,
                })?;
        }
        self.update_calls
            .lock()
            .unwrap()
            .push((vm_id.to_string(), cpus, memory_bytes));
        if let Some(error) = self.next_update_compute_error.lock().unwrap().take() {
            return Err(error);
        }
        let mut map = self.vms.lock().unwrap();
        let config = map.get_mut(vm_id).ok_or_else(|| ChvError::NotFound {
            resource: "vm".to_string(),
            id: vm_id.to_string(),
        })?;
        let state = self
            .vm_states
            .lock()
            .unwrap()
            .get(vm_id)
            .cloned()
            .unwrap_or_else(|| "Running".to_string());
        match state.as_str() {
            "Running" | "Paused" | "BreakPoint" => {
                if config.cpus == cpus && config.memory_bytes == memory_bytes {
                    if let Some(identity) = platform {
                        config.platform_identity = Some(identity.clone());
                    }
                    Ok(ComputeUpdateOutcome::AlreadyConverged)
                } else {
                    Err(ChvError::Unimplemented {
                        reason: format!(
                            "live compute update for running vm {vm_id} is unsupported by the mock adapter"
                        ),
                    })
                }
            }
            "Stopped" | "Created" | "Shutdown" => {
                config.cpus = cpus;
                config.memory_bytes = memory_bytes;
                if let Some(identity) = platform {
                    config.platform_identity = Some(identity.clone());
                }
                Ok(ComputeUpdateOutcome::PersistedForNextBoot)
            }
            other => Err(ChvError::Internal {
                reason: format!("cannot update vm {vm_id} in unknown state {other}"),
            }),
        }
    }

    async fn add_disk(
        &self,
        vm_id: &str,
        params: &AddDiskParams,
        _operation_id: Option<&str>,
    ) -> Result<String, ChvError> {
        if let Some(error) = self.next_add_disk_error.lock().unwrap().take() {
            return Err(error);
        }
        if std::mem::take(&mut *self.fail_add_disk.lock().unwrap()) {
            return Err(ChvError::Internal {
                reason: "forced add_disk failure (fail_add_disk knob)".to_string(),
            });
        }
        self.added_disks.lock().unwrap().push((
            vm_id.to_string(),
            params.path.clone(),
            params.read_only,
        ));
        self.added_disk_params.lock().unwrap().push(params.clone());
        Ok("mock-disk-id".to_string())
    }

    async fn observe_added_disk(
        &self,
        vm_id: &str,
        params: &AddDiskParams,
        _operation_id: Option<&str>,
    ) -> Result<chv_hypervisor_api::AddedDiskObservation, ChvError> {
        let _lifecycle = if crate::process::task_holds_vm_lifecycle_lock(vm_id) {
            None
        } else {
            Some(self.vm_op_lock(vm_id).lock_owned().await)
        };
        if let Some(error) = self.next_observe_added_disk_error.lock().unwrap().take() {
            return Err(error);
        }
        if let Some(observation) = self.next_add_disk_observation.lock().unwrap().take() {
            return Ok(observation);
        }
        let present =
            self.added_disks
                .lock()
                .unwrap()
                .iter()
                .any(|(recorded_vm, path, read_only)| {
                    recorded_vm == vm_id && path == &params.path && *read_only == params.read_only
                });
        Ok(if present {
            chv_hypervisor_api::AddedDiskObservation::Present
        } else {
            chv_hypervisor_api::AddedDiskObservation::Absent
        })
    }

    async fn remove_device(
        &self,
        vm_id: &str,
        device_id: &str,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        if let Some(error) = self.next_remove_device_error.lock().unwrap().take() {
            return Err(error);
        }
        self.removed_devices
            .lock()
            .unwrap()
            .push((vm_id.to_string(), device_id.to_string()));
        Ok(())
    }

    async fn add_net(
        &self,
        vm_id: &str,
        params: &AddNetParams,
        _operation_id: Option<&str>,
    ) -> Result<String, ChvError> {
        self.add_net_calls
            .lock()
            .unwrap()
            .push((vm_id.to_string(), params.clone()));
        if let Some(error) = self.next_add_net_error.lock().unwrap().take() {
            return Err(error);
        }
        if std::mem::take(&mut *self.fail_add_net.lock().unwrap()) {
            return Err(ChvError::Internal {
                reason: "forced add_net failure (fail_add_net knob)".to_string(),
            });
        }
        let exact = |existing: &AddNetParams| {
            params.id.is_some()
                && existing.id == params.id
                && existing.tap_name == params.tap_name
                && existing
                    .mac_address
                    .eq_ignore_ascii_case(&params.mac_address)
        };
        let mut nets = self.added_nets.lock().unwrap();
        let vm_entries: Vec<&AddNetParams> = nets
            .iter()
            .filter(|(recorded_vm, _)| recorded_vm == vm_id)
            .map(|(_, recorded)| recorded)
            .collect();
        if vm_entries
            .iter()
            .any(|existing| params.id.is_some() && existing.id == params.id && !exact(existing))
        {
            return Err(ChvError::AttachNetLiveSpecUnresolved {
                attachment_id: params.id.clone().unwrap_or_else(|| params.tap_name.clone()),
                reason: "mock live NIC id conflicts with a different tap/MAC".to_string(),
            });
        }
        if vm_entries.iter().any(|existing| exact(existing)) {
            return Ok("already-present".to_string());
        }
        nets.push((vm_id.to_string(), params.clone()));
        self.added_net_params.lock().unwrap().push(params.clone());
        Ok("mock-net-id".to_string())
    }

    async fn observe_added_net(
        &self,
        vm_id: &str,
        params: &AddNetParams,
        _operation_id: Option<&str>,
    ) -> Result<chv_hypervisor_api::AddedNetObservation, ChvError> {
        let _lifecycle = if crate::process::task_holds_vm_lifecycle_lock(vm_id) {
            None
        } else {
            Some(self.vm_op_lock(vm_id).lock_owned().await)
        };
        if let Some(error) = self.next_observe_added_net_error.lock().unwrap().take() {
            return Err(error);
        }
        if let Some(observation) = self.next_add_net_observation.lock().unwrap().take() {
            return Ok(observation);
        }
        let Some(want_id) = params.id.as_deref() else {
            return Ok(chv_hypervisor_api::AddedNetObservation::Uninspectable);
        };
        let nets = self.added_nets.lock().unwrap();
        let matching: Vec<_> = nets
            .iter()
            .filter(|(recorded_vm, recorded)| {
                recorded_vm == vm_id && recorded.id.as_deref() == Some(want_id)
            })
            .map(|(_, recorded)| recorded)
            .collect();
        if matching.is_empty() {
            return Ok(chv_hypervisor_api::AddedNetObservation::Absent);
        }
        if matching.len() == 1
            && matching[0].tap_name == params.tap_name
            && matching[0]
                .mac_address
                .eq_ignore_ascii_case(&params.mac_address)
        {
            return Ok(chv_hypervisor_api::AddedNetObservation::Present);
        }
        Ok(chv_hypervisor_api::AddedNetObservation::Uninspectable)
    }

    async fn resize_disk(
        &self,
        vm_id: &str,
        disk_id: &str,
        new_size_bytes: u64,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        self.resize_disk_calls.lock().unwrap().push((
            vm_id.to_string(),
            disk_id.to_string(),
            new_size_bytes,
            operation_id.map(str::to_string),
        ));
        if let Some(error) = self.next_resize_disk_error.lock().unwrap().take() {
            return Err(error);
        }
        Ok(())
    }

    async fn snapshot_vm(
        &self,
        vm_id: &str,
        destination: &str,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        let partial =
            std::mem::take(&mut *self.snapshot_partial_artifact_on_failure.lock().unwrap());
        let next_error = self.next_snapshot_error.lock().unwrap().take();
        let forced_failure = std::mem::take(&mut *self.fail_snapshot.lock().unwrap());
        if partial && (next_error.is_some() || forced_failure) {
            let destination = std::path::Path::new(destination);
            let _ = std::fs::create_dir_all(destination);
            let _ = std::fs::write(destination.join("memory-ranges"), b"partial-snapshot");
        }
        if let Some(error) = next_error {
            return Err(error);
        }
        if forced_failure {
            return Err(ChvError::Internal {
                reason: "forced snapshot failure (fail_snapshot knob)".to_string(),
            });
        }
        self.snapshot_calls
            .lock()
            .unwrap()
            .push((vm_id.to_string(), destination.to_string()));
        self.lifecycle_calls
            .lock()
            .unwrap()
            .push(format!("snapshot:{vm_id}:{destination}"));
        Ok(())
    }

    async fn restore_snapshot(
        &self,
        vm_id: &str,
        _source: &str,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        Ok(())
    }

    async fn restore_snapshot_with_options(
        &self,
        vm_id: &str,
        source: &str,
        restore_options: &chv_common::restore_options::RestoreOptions,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        restore_options
            .validate()
            .map_err(|error| ChvError::InvalidArgument {
                field: error.field.to_string(),
                reason: error.reason,
            })?;
        self.restore_snapshot_options
            .lock()
            .unwrap()
            .push(*restore_options);
        self.restore_snapshot(vm_id, source, operation_id).await
    }

    async fn restore_snapshot_fresh(
        &self,
        vm_id: &str,
        snapshot_dir: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.restore_snapshot_fresh_with_options(
            vm_id,
            snapshot_dir,
            &chv_common::restore_options::RestoreOptions::default(),
            operation_id,
        )
        .await
    }

    async fn restore_snapshot_fresh_with_options(
        &self,
        vm_id: &str,
        snapshot_dir: &str,
        restore_options: &chv_common::restore_options::RestoreOptions,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        restore_options
            .validate()
            .map_err(|error| ChvError::InvalidArgument {
                field: error.field.to_string(),
                reason: error.reason,
            })?;
        self.restore_snapshot_fresh_options
            .lock()
            .unwrap()
            .push(*restore_options);
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        if let Some(error) = self
            .next_restore_snapshot_fresh_error
            .lock()
            .unwrap()
            .take()
        {
            return Err(error);
        }
        if *self.fail_restore_snapshot_fresh.lock().unwrap() {
            return Err(ChvError::Internal {
                reason: "forced fresh restore failure (fail_restore_snapshot_fresh knob)"
                    .to_string(),
            });
        }
        self.restore_snapshot_fresh_calls.lock().unwrap().push((
            vm_id.to_string(),
            snapshot_dir.to_string(),
            operation_id.map(str::to_string),
        ));
        self.lifecycle_calls
            .lock()
            .unwrap()
            .push(format!("restore-fresh:{vm_id}:{snapshot_dir}"));
        if let Some(runtime_dir) = self.restore_runtime_dir.lock().unwrap().clone() {
            if std::mem::take(&mut *self.fail_restore_snapshot_fresh_marker.lock().unwrap()) {
                return Err(ChvError::Precondition {
                    code: "RESTORE_MARKER_INVALID".to_string(),
                    reason: "forced restore marker write failure (mock knob)".to_string(),
                });
            }
            if !std::mem::take(&mut *self.skip_restore_snapshot_fresh_marker.lock().unwrap()) {
                let vm_dir = vm_runtime_dir(&runtime_dir, vm_id);
                let marker = RestoreMarker {
                    phase: RestorePhase::RestoredPaused,
                    snapshot_path: snapshot_dir.to_string(),
                    restore_options: *restore_options,
                };
                restore_marker::write_marker(&vm_dir, &marker).map_err(|error| match error {
                    restore_marker::MarkerReadError::Invalid(reason) => ChvError::Precondition {
                        code: "RESTORE_MARKER_INVALID".to_string(),
                        reason,
                    },
                    restore_marker::MarkerReadError::Io(io) => ChvError::Internal {
                        reason: format!("restore marker I/O error: {io}"),
                    },
                })?;
            }
        }
        self.vms
            .lock()
            .unwrap()
            .entry(vm_id.to_string())
            .or_insert_with(|| VmConfig {
                max_vcpus: None,
                max_memory_bytes: None,
                memory_hotplug_method: None,
                balloon: None,
                vm_id: vm_id.to_string(),
                cpus: 1,
                memory_bytes: 1024,
                topology: None,
                core_scheduling: None,
                kernel_path: std::path::PathBuf::from("/dev/null"),
                firmware_path: None,
                disks: Vec::new(),
                nics: Vec::new(),
                api_socket_path: std::path::PathBuf::from("/dev/null"),
                cloud_init_userdata: None,
                hypervisor_overrides: None,
                vsock: None,
                platform_identity: None,

                boot_mode: None,
                initramfs_path: None,
                cmdline: None,
                boot_identity: None,
            });
        self.vm_states
            .lock()
            .unwrap()
            .insert(vm_id.to_string(), "Paused".to_string());
        Ok(())
    }

    async fn vm_info(&self, vm_id: &str) -> Result<VmInfo, ChvError> {
        self.vm_info_calls.lock().unwrap().push(vm_id.to_string());
        if let Some(error) = self.next_vm_info_error.lock().unwrap().take() {
            return Err(error);
        }
        let map = self.vms.lock().unwrap();
        let config = map.get(vm_id).ok_or_else(|| ChvError::NotFound {
            resource: "vm".to_string(),
            id: vm_id.to_string(),
        })?;
        let state = self
            .vm_states
            .lock()
            .unwrap()
            .get(vm_id)
            .cloned()
            .unwrap_or_else(|| "Running".to_string());
        let platform = self
            .vm_info_platform_override
            .lock()
            .unwrap()
            .clone()
            .or_else(|| {
                config.platform_identity.as_ref().map(|identity| {
                    let mut platform = serde_json::Map::new();
                    platform.insert(
                        "system_uuid".to_string(),
                        serde_json::Value::String(identity.uuid.clone()),
                    );
                    platform.insert(
                        "system_serial_number".to_string(),
                        serde_json::Value::String(vm_id.to_string()),
                    );
                    if !identity.oem_strings.is_empty() {
                        platform.insert(
                            "oem_strings".to_string(),
                            serde_json::json!(identity.oem_strings),
                        );
                    }
                    serde_json::Value::Object(platform)
                })
            })
            .filter(|platform| !platform.is_null());
        Ok(VmInfo {
            memory_actual_size: None,
            state,
            cpus: config.cpus,
            memory_bytes: config.memory_bytes,
            max_cpus: config.max_vcpus.unwrap_or(config.cpus),
            memory_hotplug_method: config
                .memory_hotplug_method
                .map(|method| method.cloud_hypervisor_spelling().to_string()),
            memory_hotplug_size: config
                .max_memory_bytes
                .and_then(|ceiling| ceiling.checked_sub(config.memory_bytes))
                .unwrap_or(0),
            platform,
            balloon_size_bytes: config.balloon.map(|balloon| balloon.size_bytes),
        })
    }

    async fn vm_counters(&self, _vm_id: &str) -> Result<VmCounters, ChvError> {
        Ok(self
            .counters_result
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_default())
    }

    async fn ping(&self, _vm_id: &str) -> Result<bool, ChvError> {
        Ok(true)
    }

    async fn send_migration(
        &self,
        vm_id: &str,
        destination_url: &str,
        options: &chv_common::migration_tuning::MigrationSendOptions,
        tls_dir: Option<&str>,
        operation_id: Option<&str>,
        _migration_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.migration_calls.lock().unwrap().push(format!(
            "send:{vm_id}:{destination_url}:{}",
            operation_id.unwrap_or("-")
        ));
        self.migration_tls_dirs
            .lock()
            .unwrap()
            .push(format!("send:{vm_id}:{}", tls_dir.unwrap_or("-")));
        self.migration_send_options.lock().unwrap().push(*options);
        if std::mem::take(&mut *self.migration_send_park.lock().unwrap()) {
            self.migration_send_started.notify_one();
            self.migration_send_release.notified().await;
        }
        if *self.migration_timeout_canceled.lock().unwrap() {
            return Err(ChvError::MigrationTimeoutCanceled {
                vm_id: vm_id.to_string(),
                timeout_s: options.timeout_s,
            });
        }
        if *self.migration_timeout.lock().unwrap() {
            return Err(ChvError::Timeout {
                operation: "send-migration (mock)".to_string(),
                secs: 7200,
            });
        }
        if *self.migration_outcome_unknown.lock().unwrap() {
            return Err(ChvError::OutcomeUnknown {
                operation: "send-migration (mock)".to_string(),
                reason: "reply lost after delivery".to_string(),
            });
        }
        if *self.migration_transient_failure.lock().unwrap() {
            return Err(ChvError::Io {
                path: "vm.send-migration (mock)".to_string(),
                source: std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "connection reset after send invocation",
                ),
            });
        }
        if *self.migration_backend_unavailable.lock().unwrap() {
            return Err(ChvError::BackendUnavailable {
                backend: "vmm".to_string(),
                reason: "migration backend unavailable after send invocation".to_string(),
            });
        }
        if *self.migration_definitive_failure.lock().unwrap() {
            return Err(ChvError::MigrationSourceResumed {
                vm_id: vm_id.to_string(),
            });
        }
        if *self.migration_source_handshake_failure.lock().unwrap() {
            return Err(ChvError::Precondition {
                code: chv_common::migration_tls::MIGRATION_TLS_HANDSHAKE_FAILED.to_string(),
                reason: format!(
                    "role=source stage=tls_handshake peer={destination_url} migration_id={} operation_id={} classification=unknown_ca observed_source_running=true",
                    _migration_id.unwrap_or("-"),
                    operation_id.unwrap_or("-")
                ),
            });
        }
        if self.vms.lock().unwrap().contains_key(vm_id) {
            self.vm_states
                .lock()
                .unwrap()
                .insert(vm_id.to_string(), "Stopped".to_string());
        }
        Ok(())
    }

    async fn receive_migration(
        &self,
        vm_id: &str,
        receiver_url: &str,
        tls_dir: Option<&str>,
        operation_id: Option<&str>,
        _migration_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.migration_calls.lock().unwrap().push(format!(
            "receive:{vm_id}:{receiver_url}:{}",
            operation_id.unwrap_or("-")
        ));
        self.migration_tls_dirs
            .lock()
            .unwrap()
            .push(format!("receive:{vm_id}:{}", tls_dir.unwrap_or("-")));
        if *self
            .migration_destination_tls_material_invalid
            .lock()
            .unwrap()
        {
            return Err(ChvError::Precondition {
                code: chv_common::migration_tls::MIGRATION_TLS_MATERIAL_INVALID.to_string(),
                reason: format!(
                    "vm.receive-migration rejected tls_dir at config-validation stage (malformed_material): mock destination {vm_id}"
                ),
            });
        }
        let mut abort = self.migration_receive_aborted.subscribe();
        let abort_seen = *abort.borrow();
        if std::mem::take(&mut *self.migration_receive_park.lock().unwrap()) {
            self.migration_receive_started.notify_one();
            tokio::select! {
                _ = self.migration_receive_release.notified() => {}
                _ = wait_for_abort(&mut abort, abort_seen) => {
                    if std::mem::take(&mut *self.migration_receive_hold_after_abort.lock().unwrap()) {
                        self.migration_receive_abort_held.notify_one();
                        self.migration_receive_abort_release.notified().await;
                    }
                    self.migration_receive_finished.notify_one();
                    return Err(ChvError::NotFound {
                        resource: "vm".to_string(),
                        id: vm_id.to_string(),
                    });
                }
            }
            self.migration_receive_finished.notify_one();
        }
        if *self.migration_timeout.lock().unwrap() {
            return Err(ChvError::Timeout {
                operation: "receive-migration (mock)".to_string(),
                secs: 7200,
            });
        }
        if *self.migration_outcome_unknown.lock().unwrap() {
            return Err(ChvError::OutcomeUnknown {
                operation: "receive-migration (mock)".to_string(),
                reason: "reply lost after delivery".to_string(),
            });
        }
        if *self.migration_definitive_failure.lock().unwrap() {
            return Err(ChvError::Internal {
                reason: "receive-migration failed (mock)".to_string(),
            });
        }
        if *self.migration_destination_handshake_failure.lock().unwrap() {
            return Err(ChvError::MigrationTlsHandshakeFailed {
                vm_id: vm_id.to_string(),
                classification: "unknown_ca".to_string(),
                reason: format!(
                    "role=destination stage=tls_handshake peer={receiver_url} migration_id={} operation_id={} classification=unknown_ca",
                    _migration_id.unwrap_or("-"),
                    operation_id.unwrap_or("-")
                ),
            });
        }
        if self.vms.lock().unwrap().contains_key(vm_id) {
            self.vm_states
                .lock()
                .unwrap()
                .insert(vm_id.to_string(), "Running".to_string());
        }
        Ok(())
    }

    async fn receive_migration_ready(
        &self,
        receiver_url: &str,
        timeout: std::time::Duration,
    ) -> Result<(), ChvError> {
        self.migration_calls
            .lock()
            .unwrap()
            .push(format!("ready:{receiver_url}"));
        let mut abort = self.migration_receive_aborted.subscribe();
        let abort_seen = *abort.borrow();
        if std::mem::take(&mut *self.migration_receive_ready_park.lock().unwrap()) {
            self.migration_receive_ready_started.notify_one();
            tokio::select! {
                _ = self.migration_receive_ready_release.notified() => {}
                _ = wait_for_abort(&mut abort, abort_seen) => {
                    return Err(ChvError::Internal {
                        reason: "standby VMM deleted while awaiting receiver readiness".to_string(),
                    });
                }
            }
        }
        if *self.migration_receive_ready_failure.lock().unwrap() {
            return Err(ChvError::Timeout {
                operation: format!("waiting for the migration receiver on {receiver_url}"),
                secs: timeout.as_secs(),
            });
        }
        Ok(())
    }

    async fn get_vm_state(&self, vm_id: &str) -> Result<String, ChvError> {
        if std::mem::take(&mut *self.fail_get_vm_state.lock().unwrap()) {
            return Err(ChvError::Internal {
                reason: "forced get_vm_state failure (fail_get_vm_state knob)".to_string(),
            });
        }
        let present = self.vms.lock().unwrap().contains_key(vm_id);
        if present {
            // Report the recorded power state (a stopped/paused mock VM is
            // not "Running"), so callers that branch on liveness — e.g. the
            // E07 stopped-VM attach path — are exercised faithfully.
            Ok(self
                .vm_states
                .lock()
                .unwrap()
                .get(vm_id)
                .cloned()
                .unwrap_or_else(|| "Running".to_string()))
        } else {
            Err(ChvError::NotFound {
                resource: "vm".to_string(),
                id: vm_id.to_string(),
            })
        }
    }

    async fn coredump(
        &self,
        _vm_id: &str,
        _destination: &str,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chv_hypervisor_api::resources::HostResourceController;

    fn precondition_code(error: ChvError) -> (String, String) {
        match error {
            ChvError::Precondition { code, reason } => (code, reason),
            other => panic!("expected precondition, got {other:?}"),
        }
    }

    fn lease_refused_code(error: ChvError) -> (String, String) {
        match error {
            ChvError::LeaseRefused { code, message, .. } => (code, message),
            other => panic!("expected lease refusal, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn inject_nmi_records_calls_and_scripted_failure_without_changing_state() {
        let adapter = MockCloudHypervisorAdapter::default();
        adapter.seed_vm("vm-nmi", "Running");
        adapter
            .inject_nmi("vm-nmi", Some("op-nmi-1"))
            .await
            .expect("default inject_nmi succeeds");
        assert_eq!(
            adapter.nmi_calls.lock().unwrap().as_slice(),
            ["vm-nmi".to_string()]
        );
        assert_eq!(
            adapter
                .vm_states
                .lock()
                .unwrap()
                .get("vm-nmi")
                .map(String::as_str),
            Some("Running")
        );

        adapter.fail_next_nmi_with(ChvError::Precondition {
            code: "INJECT_NMI_VM_NOT_RUNNING".to_string(),
            reason: "scripted NMI refusal".to_string(),
        });
        let error = adapter
            .inject_nmi("vm-nmi", Some("op-nmi-2"))
            .await
            .expect_err("scripted failure must surface");
        assert!(
            matches!(
                error,
                ChvError::Precondition { ref code, .. } if code == "INJECT_NMI_VM_NOT_RUNNING"
            ),
            "unexpected scripted error: {error:?}"
        );
        assert_eq!(
            adapter.nmi_calls.lock().unwrap().as_slice(),
            ["vm-nmi".to_string(), "vm-nmi".to_string()]
        );
        assert_eq!(
            adapter
                .vm_states
                .lock()
                .unwrap()
                .get("vm-nmi")
                .map(String::as_str),
            Some("Running"),
            "successful and failed NMI calls leave VM state untouched"
        );

        // The scripted failure is one-shot.
        adapter
            .inject_nmi("vm-nmi", Some("op-nmi-3"))
            .await
            .expect("one-shot failure is consumed");
        assert_eq!(adapter.nmi_calls.lock().unwrap().len(), 3);
    }

    /// #1249 Low 2 review: every lifecycle/snapshot adapter method waits on
    /// the same per-VM lock as NMI, so a direct adapter call cannot interleave
    /// with NMI admission or another lifecycle transition.
    #[tokio::test]
    async fn lifecycle_and_snapshot_methods_wait_for_per_vm_lock() {
        for op in [
            "start",
            "reboot",
            "power_button",
            "snapshot",
            "restore",
            "restore_fresh",
        ] {
            let adapter = Arc::new(MockCloudHypervisorAdapter::default());
            let vm_id = "vm-locked-lifecycle";
            adapter.seed_vm(vm_id, "Running");
            let held = adapter.vm_op_lock(vm_id).lock_owned().await;
            let task = tokio::spawn({
                let adapter = adapter.clone();
                let vm_id = vm_id.to_string();
                async move {
                    match op {
                        "start" => adapter.start_vm(&vm_id, Some("op-start")).await.map(|_| ()),
                        "reboot" => adapter
                            .reboot_vm(&vm_id, Some("op-reboot"))
                            .await
                            .map(|_| ()),
                        "power_button" => adapter.power_button(&vm_id, Some("op-power")).await,
                        "snapshot" => {
                            adapter
                                .snapshot_vm(&vm_id, "/snapshots/snap-1", Some("op-snapshot"))
                                .await
                        }
                        "restore" => {
                            adapter
                                .restore_snapshot(&vm_id, "/snapshots/snap-1", Some("op-restore"))
                                .await
                        }
                        "restore_fresh" => {
                            adapter
                                .restore_snapshot_fresh(
                                    &vm_id,
                                    "/snapshots/snap-1",
                                    Some("op-restore-fresh"),
                                )
                                .await
                        }
                        other => panic!("unknown operation {other}"),
                    }
                }
            });
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            assert!(
                !task.is_finished(),
                "{op} must wait for the per-VM lifecycle lock"
            );
            drop(held);
            tokio::time::timeout(std::time::Duration::from_secs(2), task)
                .await
                .unwrap_or_else(|_| panic!("{op} did not finish after lock release"))
                .unwrap_or_else(|error| panic!("{op} task panicked: {error}"))
                .unwrap_or_else(|error| panic!("{op} failed after lock release: {error:?}"));
        }
    }

    #[tokio::test]
    async fn standby_open_models_production_validation_and_wraps_authority_errors() {
        let controller = MockHostResourceController::new();
        let options = HashMap::new();

        let (code, reason) = precondition_code(
            controller
                .open_volume_standby("vol-0", "nfs", "/mnt/vol-0.img", options.clone(), None)
                .await
                .unwrap_err(),
        );
        assert_eq!(code, "MIGRATION_PRECONDITION_FAILED");
        assert!(reason.contains("operation id"), "{reason}");
        let (code, _) = precondition_code(
            controller
                .open_volume_standby(
                    "vol-0",
                    "nfs",
                    "/mnt/vol-0.img",
                    options.clone(),
                    Some("   "),
                )
                .await
                .unwrap_err(),
        );
        assert_eq!(code, "MIGRATION_PRECONDITION_FAILED");

        let (code, reason) = precondition_code(
            controller
                .open_volume_standby(
                    "vol-0",
                    "local",
                    "/mnt/vol-0.img",
                    options.clone(),
                    Some("op-open"),
                )
                .await
                .unwrap_err(),
        );
        assert_eq!(code, "MIGRATION_PRECONDITION_FAILED");
        assert!(reason.contains("backend class nfs"), "{reason}");
        assert!(controller.standby_open_calls.lock().unwrap().is_empty());

        controller.set_volume_lease_authority_configured(false);
        let (code, reason) = precondition_code(
            controller
                .open_volume_standby(
                    "vol-0",
                    "nfs",
                    "/mnt/vol-0.img",
                    options.clone(),
                    Some("op-open"),
                )
                .await
                .unwrap_err(),
        );
        assert_eq!(code, "MIGRATION_LEASE_CONFLICT");
        assert!(
            reason.contains("configured volume lease authority"),
            "{reason}"
        );
        let (code, reason) = precondition_code(
            controller
                .promote_standby_volume("vol-0", Some("op-open"))
                .await
                .unwrap_err(),
        );
        assert_eq!(code, "MIGRATION_ACTIVATION_FAILED");
        assert!(
            reason.contains("configured volume lease authority"),
            "{reason}"
        );
        controller.set_volume_lease_authority_configured(true);

        controller.fail_next_standby_open_authority_with(ChvError::ControlPlaneUnavailable {
            reason: "lease cp unavailable".to_string(),
        });
        let (code, reason) = precondition_code(
            controller
                .open_volume_standby(
                    "vol-0",
                    "nfs",
                    "/mnt/vol-0.img",
                    options.clone(),
                    Some("op-open"),
                )
                .await
                .unwrap_err(),
        );
        assert_eq!(code, "MIGRATION_LEASE_CONFLICT");
        assert!(reason.contains("lease cp unavailable"), "{reason}");
        assert!(controller.standby_open_calls.lock().unwrap().is_empty());

        controller.set_standby_hint("vol-0", MockStandbyHintState::ForeignPrepared);
        let (code, reason) = precondition_code(
            controller
                .open_volume_standby(
                    "vol-0",
                    "nfs",
                    "/mnt/vol-0.img",
                    options.clone(),
                    Some("op-open"),
                )
                .await
                .unwrap_err(),
        );
        assert_eq!(code, "MIGRATION_LEASE_CONFLICT");
        assert!(reason.contains("cached handoff ticket"), "{reason}");
        controller.set_standby_hint("vol-0", MockStandbyHintState::Missing);

        assert!(controller
            .open_volume_standby("vol-0", "nfs", "/mnt/vol-0.img", options, Some("op-open"),)
            .await
            .is_ok());
        assert_eq!(
            controller.standby_open_calls.lock().unwrap().clone(),
            vec![(
                "vol-0".to_string(),
                "nfs".to_string(),
                "/mnt/vol-0.img".to_string(),
                Some("op-open".to_string()),
            )]
        );
        assert_eq!(
            *controller
                .standby_hints
                .lock()
                .unwrap()
                .get("vol-0")
                .unwrap(),
            MockStandbyHintState::Prepared
        );
        assert_eq!(
            controller
                .standby_open_attachment_ids
                .lock()
                .unwrap()
                .clone(),
            vec![("vol-0".to_string(), None)]
        );
    }

    #[tokio::test]
    async fn standby_open_with_attachment_records_explicit_identity_and_returns_it() {
        let controller = MockHostResourceController::new();
        let options = HashMap::new();

        let (_, handle, _) = controller
            .open_volume_standby_with_attachment(
                "vol-0",
                "nfs",
                "/mnt/chv-shared/vol-0.img",
                options.clone(),
                Some("op-open"),
                Some("disk-shared-7"),
            )
            .await
            .expect("explicit-id standby open succeeds");
        assert_eq!(
            handle, "disk-shared-7",
            "explicit standby open must return the explicit protocol handle"
        );
        assert_eq!(
            controller
                .standby_open_attachment_ids
                .lock()
                .unwrap()
                .clone(),
            vec![("vol-0".to_string(), Some("disk-shared-7".to_string()))]
        );
        assert_eq!(
            controller.standby_open_calls.lock().unwrap().clone(),
            vec![(
                "vol-0".to_string(),
                "nfs".to_string(),
                "/mnt/chv-shared/vol-0.img".to_string(),
                Some("op-open".to_string()),
            )]
        );

        controller.set_standby_hint("vol-0", MockStandbyHintState::Missing);
        controller.return_next_open_attachment_handle("standby-returned-handle");
        let (_, returned, _) = controller
            .open_volume_standby_with_attachment(
                "vol-0",
                "nfs",
                "/mnt/chv-shared/vol-0.img",
                options,
                Some("op-open-2"),
                Some("disk-shared-7"),
            )
            .await
            .expect("explicit-id standby open with handle override succeeds");
        assert_eq!(returned, "standby-returned-handle");
        assert_eq!(
            controller
                .standby_open_attachment_ids
                .lock()
                .unwrap()
                .clone(),
            vec![
                ("vol-0".to_string(), Some("disk-shared-7".to_string())),
                ("vol-0".to_string(), Some("disk-shared-7".to_string())),
            ]
        );
    }

    #[tokio::test]
    async fn standby_promotion_models_prepared_active_and_authority_errors() {
        let controller = MockHostResourceController::new();

        let (code, reason) = precondition_code(
            controller
                .promote_standby_volume("vol-0", None)
                .await
                .unwrap_err(),
        );
        assert_eq!(code, "MIGRATION_ACTIVATION_FAILED");
        assert!(reason.contains("operation id"), "{reason}");
        let (code, _) = precondition_code(
            controller
                .promote_standby_volume("vol-0", Some("  "))
                .await
                .unwrap_err(),
        );
        assert_eq!(code, "MIGRATION_ACTIVATION_FAILED");
        assert!(controller.standby_promote_calls.lock().unwrap().is_empty());

        controller.set_standby_hint("vol-0", MockStandbyHintState::Prepared);
        assert!(!controller
            .promote_standby_volume("vol-0", Some("op-promote"))
            .await
            .unwrap());
        assert_eq!(*controller.standby_promote_acquires.lock().unwrap(), 0);

        controller.fail_next_standby_promote_with(ChvError::ControlPlaneUnavailable {
            reason: "promotion authority unavailable".to_string(),
        });
        let propagated = controller
            .promote_standby_volume("vol-0", Some("op-promote"))
            .await
            .unwrap_err();
        match propagated {
            ChvError::ControlPlaneUnavailable { reason } => {
                assert!(
                    reason.contains("promotion authority unavailable"),
                    "{reason}"
                );
            }
            other => panic!("expected raw control-plane error, got {other:?}"),
        }
        assert_eq!(*controller.standby_promote_acquires.lock().unwrap(), 0);

        controller.activate_migration();
        assert!(controller
            .promote_standby_volume("vol-0", Some("op-promote"))
            .await
            .unwrap());
        assert_eq!(*controller.standby_promote_acquires.lock().unwrap(), 1);
        assert_eq!(
            *controller
                .standby_hints
                .lock()
                .unwrap()
                .get("vol-0")
                .unwrap(),
            MockStandbyHintState::Active
        );

        // Re-verifying an already-promoted active grant is idempotent and
        // never performs another authority acquire.
        assert!(controller
            .promote_standby_volume("vol-0", Some("op-promote"))
            .await
            .unwrap());
        assert!(controller
            .promote_standby_volume("vol-0", Some("op-promote"))
            .await
            .unwrap());
        assert_eq!(*controller.standby_promote_acquires.lock().unwrap(), 1);
        let promotes = controller.standby_promote_calls.lock().unwrap().clone();
        assert_eq!(promotes.len(), 5);
        assert!(promotes
            .iter()
            .all(|(vol, op)| vol == "vol-0" && op.as_deref() == Some("op-promote")));
        assert_eq!(
            controller
                .standby_promote_attachment_ids
                .lock()
                .unwrap()
                .clone(),
            vec![("vol-0".to_string(), None); 5],
            "legacy promotion must record no explicit attachment identity"
        );

        assert!(controller
            .promote_standby_volume_with_attachment(
                "vol-0",
                Some("op-promote"),
                Some("disk-shared-7"),
            )
            .await
            .unwrap());
        assert_eq!(
            controller
                .standby_promote_attachment_ids
                .lock()
                .unwrap()
                .last()
                .cloned(),
            Some(("vol-0".to_string(), Some("disk-shared-7".to_string()))),
            "explicit-id promotion must record the forwarded attachment identity"
        );
    }

    #[tokio::test]
    async fn standby_promotion_models_hint_state_mismatches() {
        let controller = MockHostResourceController::new();

        controller.set_standby_hint("missing", MockStandbyHintState::Missing);
        assert!(!controller
            .promote_standby_volume("missing", Some("op"))
            .await
            .unwrap());
        controller.set_standby_hint("handed", MockStandbyHintState::HandedOff);
        assert!(!controller
            .promote_standby_volume("handed", Some("op"))
            .await
            .unwrap());

        for volume in ["foreign-prepared", "foreign-active"] {
            controller.set_standby_hint(
                volume,
                if volume == "foreign-prepared" {
                    MockStandbyHintState::ForeignPrepared
                } else {
                    MockStandbyHintState::ForeignActive
                },
            );
            let (code, reason) = lease_refused_code(
                controller
                    .promote_standby_volume(volume, Some("op"))
                    .await
                    .unwrap_err(),
            );
            assert_eq!(code, "NFS_LEASE_FENCED");
            assert!(reason.contains("another node"), "{reason}");
        }

        controller.set_standby_hint(
            "refusal-mismatch",
            MockStandbyHintState::PreparedRefusalMismatch,
        );
        let (code, _) = lease_refused_code(
            controller
                .promote_standby_volume("refusal-mismatch", Some("op"))
                .await
                .unwrap_err(),
        );
        assert_eq!(code, "NFS_LEASE_FENCED");
        controller.activate_migration();
        let (code, _) = lease_refused_code(
            controller
                .promote_standby_volume("refusal-mismatch", Some("op"))
                .await
                .unwrap_err(),
        );
        assert_eq!(code, "NFS_LEASE_FENCED");

        controller.set_standby_hint(
            "grant-mismatch",
            MockStandbyHintState::PreparedGrantMismatch,
        );
        // Before activation CP still reports the source-owned prepared row,
        // so the promotion is deferred rather than failed.
        let controller_unactivated = MockHostResourceController::new();
        controller_unactivated.set_standby_hint(
            "grant-mismatch",
            MockStandbyHintState::PreparedGrantMismatch,
        );
        assert!(!controller_unactivated
            .promote_standby_volume("grant-mismatch", Some("op"))
            .await
            .unwrap());
        let (code, reason) = lease_refused_code(
            controller
                .promote_standby_volume("grant-mismatch", Some("op"))
                .await
                .unwrap_err(),
        );
        assert_eq!(code, "NFS_LEASE_FENCED");
        assert!(reason.contains("mismatched owner/epoch"), "{reason}");

        controller.set_standby_hint("active", MockStandbyHintState::Active);
        assert!(controller
            .promote_standby_volume("active", Some("op"))
            .await
            .unwrap());
        assert_eq!(*controller.standby_promote_acquires.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn delete_vm_removes_runtime_artifacts_including_boot_identity_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let runtime_dir = dir.path().join("runtime");
        let vm_id = "vm-mock-delete-sidecar";
        let vm_dir = chv_hypervisor_api::resources::vm_runtime_dir(&runtime_dir, vm_id);
        std::fs::create_dir_all(&vm_dir).unwrap();
        let config_path = vm_dir.join(crate::process::VM_CONFIG_FILE_NAME);
        let metadata_path = vm_dir.join(crate::process::VM_NETWORK_METADATA_FILE_NAME);
        let identity_path = vm_dir.join(crate::vm_boot_identity::VM_BOOT_IDENTITY_FILE_NAME);
        std::fs::write(&config_path, "{}").unwrap();
        std::fs::write(&metadata_path, "{}").unwrap();
        std::fs::write(&identity_path, "{}").unwrap();

        let adapter = MockCloudHypervisorAdapter::default().with_runtime_dir(runtime_dir);
        adapter.seed_vm(vm_id, "Stopped");
        adapter
            .delete_vm(vm_id, Some("op-mock-delete-sidecar"))
            .await
            .expect("mock delete must succeed");

        assert!(!config_path.exists(), "config must be removed");
        assert!(!metadata_path.exists(), "network metadata must be removed");
        assert!(
            !identity_path.exists(),
            "boot identity sidecar must be removed"
        );
    }
}

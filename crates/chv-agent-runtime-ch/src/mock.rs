#![allow(
    clippy::unwrap_used,
    reason = "public test double; lock poisoning means the test already failed"
)]

use async_trait::async_trait;
use chv_errors::ChvError;
use chv_hypervisor_api::resources::{vm_runtime_dir, HostResourceController, VolumeResizeRequest};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::adapter::{
    AddDiskParams, AddNetParams, BootObservation, CloudHypervisorAdapter, ComputeUpdateOutcome,
    VmConfig, VmCounters, VmInfo,
};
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
/// Recorded destination standby promotion call: `(volume_id, operation_id)`.
pub type StandbyPromoteCall = (String, Option<String>);

#[derive(Debug, Default)]
pub struct MockHostResourceController {
    /// Canonical log of controller invocations in call order.
    pub calls: Arc<Mutex<Vec<String>>>,
    /// `Some("step:ordinal")` fails exactly one upcoming step then clears.
    pub fail_next: Arc<Mutex<Option<String>>>,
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
    /// `(volume_id, backend_class, locator, operation_id)` passed to
    /// `open_volume_standby`, in call order.
    pub standby_open_calls: Arc<Mutex<Vec<StandbyOpenCall>>>,
    /// `(volume_id, operation_id)` passed to `promote_standby_volume`, in
    /// call order.
    pub standby_promote_calls: Arc<Mutex<Vec<StandbyPromoteCall>>>,
    /// Whether the CP has "activated" the destination; `promote_standby_volume`
    /// returns `Ok(true)` only once this is set. Defaults false so activation
    /// is never observable before a test models the CP commit.
    pub migration_activation: Arc<Mutex<bool>>,
    /// One-shot typed `open_volume_standby` failure.
    pub next_standby_open_error: Arc<Mutex<Option<ChvError>>>,
}

impl MockHostResourceController {
    pub fn new() -> Self {
        Self::default()
    }

    /// Inject a failure at the named step (e.g. `"open:2"`).
    pub fn new_with_fail(fail_on: &str) -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            fail_next: Arc::new(Mutex::new(Some(fail_on.to_string()))),
            open_options: Arc::new(Mutex::new(Vec::new())),
            open_locators: Arc::new(Mutex::new(Vec::new())),
            open_read_only: Arc::new(Mutex::new(Vec::new())),
            volume_sessions: Arc::new(Mutex::new(Vec::new())),
            snapshot_calls: Arc::new(Mutex::new(Vec::new())),
            clone_calls: Arc::new(Mutex::new(Vec::new())),
            destroy_calls: Arc::new(Mutex::new(Vec::new())),
            delete_snapshot_calls: Arc::new(Mutex::new(Vec::new())),
            restore_snapshot_calls: Arc::new(Mutex::new(Vec::new())),
            restore_snapshot_fences: Arc::new(Mutex::new(Vec::new())),
            provision_calls: Arc::new(Mutex::new(Vec::new())),
            resize_calls: Arc::new(Mutex::new(Vec::new())),
            standby_open_calls: Arc::new(Mutex::new(Vec::new())),
            standby_promote_calls: Arc::new(Mutex::new(Vec::new())),
            migration_activation: Arc::new(Mutex::new(false)),
            next_standby_open_error: Arc::new(Mutex::new(None)),
        }
    }

    /// Model the control plane having committed destination activation.
    pub fn activate_migration(&self) {
        *self.migration_activation.lock().unwrap() = true;
    }

    /// Arm a one-shot typed standby-open failure.
    pub fn fail_next_standby_open_with(&self, error: ChvError) {
        *self.next_standby_open_error.lock().unwrap() = Some(error);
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

    /// Count successes already recorded for `name` and check the fail hook.
    fn begin_step(&self, name: &str) -> Result<(), ChvError> {
        let prefix = format!("{name}:");
        let ordinal = {
            let calls = self.calls.lock().unwrap();
            calls.iter().filter(|c| c.starts_with(&prefix)).count() + 1
        };
        let mut fail = self.fail_next.lock().unwrap();
        if fail.as_deref() == Some(&format!("{name}:{ordinal}")) {
            *fail = None;
            return Err(ChvError::Internal {
                reason: format!("mock injected failure at {name}:{ordinal}"),
            });
        }
        Ok(())
    }

    /// Record one successful step.
    fn record(&self, name: &str, detail: &str) {
        self.calls.lock().unwrap().push(format!("{name}:{detail}"));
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
        if self
            .volume_sessions
            .lock()
            .unwrap()
            .iter()
            .any(|session| session.volume_id == request.volume_id)
        {
            return Err(ChvError::VolumeInUse {
                volume_id: request.volume_id,
                reason: "a live session still exists for the volume".to_string(),
            });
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

    async fn open_volume_standby(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        _options: HashMap<String, String>,
        operation_id: Option<&str>,
    ) -> Result<(String, String, String), ChvError> {
        if let Some(error) = self.next_standby_open_error.lock().unwrap().take() {
            return Err(error);
        }
        self.begin_step("standby_open")?;
        self.record("standby_open", volume_id);
        self.standby_open_calls.lock().unwrap().push((
            volume_id.to_string(),
            backend_class.to_string(),
            locator.to_string(),
            operation_id.map(str::to_string),
        ));
        Ok((
            volume_id.to_string(),
            format!("standby-handle-{volume_id}"),
            format!("/dev/mock/{volume_id}"),
        ))
    }

    async fn promote_standby_volume(
        &self,
        volume_id: &str,
        operation_id: Option<&str>,
    ) -> Result<bool, ChvError> {
        self.begin_step("promote_standby")?;
        self.record("promote_standby", volume_id);
        self.standby_promote_calls
            .lock()
            .unwrap()
            .push((volume_id.to_string(), operation_id.map(str::to_string)));
        Ok(*self.migration_activation.lock().unwrap())
    }

    async fn attach_volume_to_vm(
        &self,
        volume_id: &str,
        _vm_id: &str,
        _attachment_handle: &str,
        _operation_id: Option<&str>,
    ) -> Result<(String, String), ChvError> {
        self.begin_step("attach")?;
        self.record("attach", volume_id);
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
        _l2: Option<&chv_hypervisor_api::resources::NetworkL2Spec>,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.begin_step("ensure")?;
        self.record("ensure", network_id);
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
        _vm_id: &str,
        _network_id: &str,
        _mac_address: &str,
        _ip_address: &str,
        _operation_id: Option<&str>,
    ) -> Result<(String, String), ChvError> {
        self.begin_step("attach_nic")?;
        self.record("attach_nic", nic_id);
        Ok((format!("ns-{nic_id}"), format!("tap-{nic_id}")))
    }

    async fn detach_vm_nic(
        &self,
        nic_id: &str,
        _vm_id: &str,
        _network_id: &str,
        _mac_address: &str,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.begin_step("detach_nic")?;
        self.record("detach_nic", nic_id);
        Ok(())
    }
}

/// `(vm_id, snapshot_dir, operation_id)` recorded for a fresh restore call.
pub type RestoreSnapshotFreshCall = (String, String, Option<String>);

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
    /// VM ids passed to `pause_vm`, in call order.
    pub pause_calls: Arc<Mutex<Vec<String>>>,
    /// Typed one-shot `pause_vm` failure. The pause attempt is still recorded
    /// in `pause_calls`/`lifecycle_calls`; the VM state is left unchanged.
    pub next_pause_error: Arc<Mutex<Option<ChvError>>>,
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
    /// A typed one-shot `update_vm_compute` failure. Consumed on use; lets a
    /// test inject a post-side-effect ambiguous outcome or a deterministic
    /// refusal while keeping its stable public failure class.
    pub next_update_compute_error: Arc<Mutex<Option<ChvError>>>,
    /// A typed one-shot legacy `resize_vm` failure. Consumed on use; lets a
    /// test pin that a post-send ambiguous resize keeps its typed outcome
    /// through the legacy RPC surface.
    pub next_resize_error: Arc<Mutex<Option<ChvError>>>,
    /// `(vm_id, snapshot_dir, operation_id)` passed to
    /// `restore_snapshot_fresh`, in call order (Row 4 Core-managed restore).
    pub restore_snapshot_fresh_calls: Arc<Mutex<Vec<RestoreSnapshotFreshCall>>>,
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
}

impl MockCloudHypervisorAdapter {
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

    /// Arm a one-shot typed `pause_vm` failure.
    pub fn fail_next_pause_with(&self, error: ChvError) {
        *self.next_pause_error.lock().unwrap() = Some(error);
    }

    /// Arm a one-shot typed `snapshot_vm` failure.
    pub fn fail_next_snapshot_with(&self, error: ChvError) {
        *self.next_snapshot_error.lock().unwrap() = Some(error);
    }

    /// Arm a one-shot typed `update_vm_compute` failure.
    pub fn fail_next_update_compute_with(&self, error: ChvError) {
        *self.next_update_compute_error.lock().unwrap() = Some(error);
    }

    /// Arm a one-shot typed legacy `resize_vm` failure.
    pub fn fail_next_resize_with(&self, error: ChvError) {
        *self.next_resize_error.lock().unwrap() = Some(error);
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

    /// Seed a VM with an explicit `vm_info` state. Used by lease-enforcement
    /// tests to distinguish a running guest from an already paused/stopped
    /// one without driving a full create.
    pub fn seed_vm(&self, vm_id: &str, state: &str) {
        self.vms
            .lock()
            .unwrap()
            .entry(vm_id.to_string())
            .or_insert_with(|| VmConfig {
                vm_id: vm_id.to_string(),
                cpus: 1,
                memory_bytes: 1024,
                kernel_path: std::path::PathBuf::from("/dev/null"),
                firmware_path: None,
                disks: Vec::new(),
                nics: Vec::new(),
                api_socket_path: std::path::PathBuf::from("/dev/null"),
                cloud_init_userdata: None,
                hypervisor_overrides: None,
                vsock: None,
            });
        self.vm_states
            .lock()
            .unwrap()
            .insert(vm_id.to_string(), state.to_string());
    }
}

#[async_trait]
impl CloudHypervisorAdapter for MockCloudHypervisorAdapter {
    async fn create_vm(
        &self,
        config: &VmConfig,
        _operation_id: Option<&str>,
    ) -> Result<String, ChvError> {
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
        Ok(config.vm_id.clone())
    }

    async fn start_vm(
        &self,
        vm_id: &str,
        _operation_id: Option<&str>,
    ) -> Result<BootObservation, ChvError> {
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
        if self.vms.lock().unwrap().contains_key(vm_id) {
            self.vm_states
                .lock()
                .unwrap()
                .insert(vm_id.to_string(), "Stopped".to_string());
        }
        Ok(())
    }

    async fn delete_vm(&self, vm_id: &str, _operation_id: Option<&str>) -> Result<(), ChvError> {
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
        self.migration_receive_aborted.fire();
        Ok(())
    }

    async fn reboot_vm(
        &self,
        vm_id: &str,
        _operation_id: Option<&str>,
    ) -> Result<BootObservation, ChvError> {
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
        self.pause_calls.lock().unwrap().push(vm_id.to_string());
        self.lifecycle_calls
            .lock()
            .unwrap()
            .push(format!("pause:{vm_id}"));
        if let Some(error) = self.next_pause_error.lock().unwrap().take() {
            return Err(error);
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

    async fn power_button(
        &self,
        _vm_id: &str,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        Ok(())
    }

    async fn resize_vm(
        &self,
        vm_id: &str,
        cpus: Option<u32>,
        memory_bytes: Option<u64>,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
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

    async fn update_vm_compute(
        &self,
        vm_id: &str,
        cpus: u32,
        memory_bytes: u64,
        _operation_id: Option<&str>,
    ) -> Result<ComputeUpdateOutcome, ChvError> {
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
        _vm_id: &str,
        _params: &AddNetParams,
        _operation_id: Option<&str>,
    ) -> Result<String, ChvError> {
        Ok("mock-net-id".to_string())
    }

    async fn resize_disk(
        &self,
        _vm_id: &str,
        _disk_id: &str,
        _new_size_bytes: u64,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        Ok(())
    }

    async fn snapshot_vm(
        &self,
        vm_id: &str,
        destination: &str,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        if let Some(error) = self.next_snapshot_error.lock().unwrap().take() {
            return Err(error);
        }
        if std::mem::take(&mut *self.fail_snapshot.lock().unwrap()) {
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
        _vm_id: &str,
        _source: &str,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        Ok(())
    }

    async fn restore_snapshot_fresh(
        &self,
        vm_id: &str,
        snapshot_dir: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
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
                vm_id: vm_id.to_string(),
                cpus: 1,
                memory_bytes: 1024,
                kernel_path: std::path::PathBuf::from("/dev/null"),
                firmware_path: None,
                disks: Vec::new(),
                nics: Vec::new(),
                api_socket_path: std::path::PathBuf::from("/dev/null"),
                cloud_init_userdata: None,
                hypervisor_overrides: None,
                vsock: None,
            });
        self.vm_states
            .lock()
            .unwrap()
            .insert(vm_id.to_string(), "Paused".to_string());
        Ok(())
    }

    async fn vm_info(&self, vm_id: &str) -> Result<VmInfo, ChvError> {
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
        Ok(VmInfo {
            state,
            cpus: config.cpus,
            memory_bytes: config.memory_bytes,
            max_cpus: config.cpus,
            memory_hotplug_method: None,
            memory_hotplug_size: 0,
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
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.migration_calls.lock().unwrap().push(format!(
            "send:{vm_id}:{destination_url}:{}",
            operation_id.unwrap_or("-")
        ));
        if std::mem::take(&mut *self.migration_send_park.lock().unwrap()) {
            self.migration_send_started.notify_one();
            self.migration_send_release.notified().await;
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
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.migration_calls.lock().unwrap().push(format!(
            "receive:{vm_id}:{receiver_url}:{}",
            operation_id.unwrap_or("-")
        ));
        let mut abort = self.migration_receive_aborted.subscribe();
        let abort_seen = *abort.borrow();
        if std::mem::take(&mut *self.migration_receive_park.lock().unwrap()) {
            self.migration_receive_started.notify_one();
            tokio::select! {
                _ = self.migration_receive_release.notified() => {}
                _ = wait_for_abort(&mut abort, abort_seen) => {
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

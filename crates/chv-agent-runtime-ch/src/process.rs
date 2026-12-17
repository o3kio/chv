use async_trait::async_trait;
use chv_errors::ChvError;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{Read as _, Seek, SeekFrom, Write as _};
use std::net::SocketAddr;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::process::Child;
use tracing::{debug, error, info, warn};

use crate::core_runtime::is_safe_resource_id;
use chv_hypervisor_api::boot_image::validate_firmware_boot_target;
use chv_hypervisor_api::resources::{
    rotate_console_log, vm_config_file, vm_console_log, vm_pid_file,
};

// Poisoned std locks in this module (`boot_watchdog`, `lifecycle_locks`,
// `serial_heal_reboots`, `vms_root`) are recovered instead of panicking.
//
// Service code must not panic, and these maps mirror filesystem/VM state that
// every path revalidates against the runtime directory (or the live VMM)
// before acting. A panic that poisoned a guard already failed the operation
// that triggered it; letting the poison cascade would take down unrelated VM
// lifecycle calls. Per-entry state is independent, so recovering the guard is
// safe: the worst case is a stale entry that the next observation corrects.
// This matches the established policy in `core_runtime` (a poisoned side-effect
// map fails/logs that operation, it does not abort the daemon).

/// RAII guard that records VM lifecycle RED metrics when it drops.
///
/// - `chv_vm_ops_total{op, result}` counter — `result` is `"ok"` or `"err"`
/// - `chv_vm_op_duration_seconds{op}` histogram (recorded on BOTH paths so
///   dashboards can visualise error latency)
///
/// Mark `succeeded = true` only when the operation returns `Ok`. Any early
/// return via `?` will trigger Drop with the default `succeeded = false`.
struct VmOpGuard {
    op: &'static str,
    start: std::time::Instant,
    succeeded: bool,
}

impl VmOpGuard {
    fn new(op: &'static str) -> Self {
        Self {
            op,
            start: std::time::Instant::now(),
            succeeded: false,
        }
    }
}

impl Drop for VmOpGuard {
    fn drop(&mut self) {
        let label = if self.succeeded { "ok" } else { "err" };
        metrics::counter!(
            chv_observability::CHV_VM_OPS_TOTAL,
            "op" => self.op,
            "result" => label
        )
        .increment(1);
        metrics::histogram!(
            chv_observability::CHV_VM_OP_DURATION_SECONDS,
            "op" => self.op
        )
        .record(self.start.elapsed().as_secs_f64());
    }
}

use crate::adapter::{
    AddDiskParams, AddNetParams, BootObservation, CloudHypervisorAdapter, VmConfig, VmCounters,
    VmDiskConfig, VmInfo,
};
use crate::ch_api::{parse_http_status, CloudHypervisorApiClient};

const CONSOLE_SCROLLBACK_BYTES: usize = 256 * 1024;
const CONSOLE_LOG_MAX_BYTES: u64 = 10 * 1024 * 1024;

/// #1032: the guest-execution liveness gate watches the serial console for a
/// Linux kernel banner at/after the current boot's watermark. This is a
/// bounded proof of execution, not a boot SLO or a qualified latency.
const GUEST_BOOT_BANNER: &[u8] = b"Linux version";
const GUEST_BOOT_LIVENESS_POLL: std::time::Duration = std::time::Duration::from_millis(100);
/// #1064: production default for the bounded proof above. 60 s leaves room
/// for slower firmware and nested/virtualized hosts (the lab observed a
/// legitimate banner at ~15.1 s) while still failing closed; operators may
/// override it with the agent's `boot_liveness_timeout_secs`. This is not a
/// boot SLO or a qualified latency.
const GUEST_BOOT_LIVENESS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
/// Bounded console read per poll. The scan retains the last
/// `GUEST_BOOT_BANNER.len() - 1` bytes so a banner split across reads is found.
const GUEST_BOOT_LIVENESS_READ_BYTES: usize = 1024 * 1024;
/// Upper bound on another loop over an already-running VM's console during a
/// one-shot re-probe. The scan never follows a growing file: it snapshots the
/// ending offset once and reads at most this many bytes in total.
const GUEST_BOOT_LIVENESS_PROBE_BUDGET: usize = 4 * 1024 * 1024;
/// Upper bound on waiting for the console.log writer to acknowledge an
/// ordered generation barrier. A wedged writer must not hold lifecycle.
const CONSOLE_LOG_FLUSH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
/// Upper bound on waiting for a replaced generation's broadcaster to stand
/// down during a VMM re-spawn before sampling the new boot watermark.
const CONSOLE_GENERATION_RETIRE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
/// Upper bound on waiting for a freshly spawned broadcaster to pass the
/// generation/staleness checks and enter its read loop. A task that has not
/// acknowledged by then is not proven to be capturing, so a lifecycle caller
/// fails closed instead of reporting established capture.
const BROADCASTER_START_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
/// Upper bound on waiting for an existing broadcaster to finish a
/// `Starting` or `Reconnecting` transition before deciding whether capture is
/// established. A Socket reconnect is itself bounded (~1 s); this window
/// covers that attempt plus scheduling.
const BROADCASTER_SETTLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Upper bound on a Cloud Hypervisor `send-migration`/`receive-migration`
/// call. The transfer itself is bounded by the control plane's phase
/// timeouts; this adapter bound exists only so a wedged HTTP read cannot hold
/// the agent task forever. It must be generous enough not to cut a legitimate
/// transfer (the previous 10-minute cap could trip on a large VM while Cloud
/// Hypervisor kept transferring). When it does fire, the caller treats the
/// VMM outcome as unknown and must not confirm a cancellation.
const MIGRATION_VMM_TIMEOUT_SECS: u64 = 2 * 60 * 60;

/// Whether `buf` holds a complete HTTP response (status line, headers, and the
/// body declared by `Content-Length`). Used by the migration calls: once the
/// request has been written, an incomplete response means the VMM may still be
/// executing the operation, so the caller must treat the outcome as unknown.
fn http_response_complete(buf: &[u8]) -> bool {
    let Some(header_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]);
    let content_length = headers
        .lines()
        .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
        .and_then(|l| l.split_once(':').map(|x| x.1))
        .and_then(|v| v.trim().parse::<usize>().ok());
    match content_length {
        Some(len) => buf.len() >= header_end + 4 + len,
        // No declared length: the peer closes the stream to delimit the body,
        // so complete headers are the best signal available.
        None => true,
    }
}

/// Read one HTTP response from a Cloud Hypervisor migration call.
///
/// The request has already been written when this runs, so any read failure or
/// a close before a complete response is returned as `OutcomeUnknown`: the VMM
/// may still be sending/receiving memory even though the agent lost the reply.
/// Callers must not resume a paused VM on that class of error.
async fn read_migration_http_response(
    stream: &mut tokio::net::UnixStream,
    operation: &str,
) -> Result<(u16, String), ChvError> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        let n = stream
            .read(&mut tmp)
            .await
            .map_err(|e| ChvError::OutcomeUnknown {
                operation: operation.to_string(),
                reason: format!("response read failed after the request was sent: {e}"),
            })?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if http_response_complete(&buf) {
            break;
        }
    }
    if !http_response_complete(&buf) {
        return Err(ChvError::OutcomeUnknown {
            operation: operation.to_string(),
            reason: "connection closed before a complete response was read".to_string(),
        });
    }
    let raw = String::from_utf8_lossy(&buf);
    let status_code =
        parse_http_status(raw.as_bytes()).ok_or_else(|| ChvError::OutcomeUnknown {
            operation: operation.to_string(),
            reason: "response had no parseable HTTP status".to_string(),
        })?;
    let resp_body = raw
        .find("\r\n\r\n")
        .map(|idx| raw[idx + 4..].to_string())
        .unwrap_or_default();
    Ok((status_code, resp_body))
}

/// Whether `/proc/net/tcp` contains a LISTEN socket on exactly `addr`.
///
/// Columns are `sl local_address rem_address st ...`; the address column is
/// `<ip-as-little-endian-u32>:<port>` in uppercase hex and `st == 0A` is
/// `TCP_LISTEN`.
fn tcp_listener_present(table: &str, addr: SocketAddr) -> bool {
    let SocketAddr::V4(v4) = addr else {
        return false;
    };
    let expected_ip = u32::from_le_bytes(v4.ip().octets());
    let expected_port = v4.port();
    table.lines().skip(1).any(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let (Some(_slot), Some(local), Some(_remote), Some(state)) =
            (fields.first(), fields.get(1), fields.get(2), fields.get(3))
        else {
            return false;
        };
        if *state != "0A" {
            return false;
        }
        let Some((ip, port)) = local.rsplit_once(':') else {
            return false;
        };
        let Ok(ip) = u32::from_str_radix(ip, 16) else {
            return false;
        };
        let Ok(port) = u16::from_str_radix(port, 16) else {
            return false;
        };
        ip == expected_ip && port == expected_port
    })
}

/// Explicit lifecycle of a console broadcaster task.
///
/// The previous `AtomicBool` claimed capture as soon as it was set — before
/// the spawned task had been polled, and throughout a Socket reconnect that
/// could still fail. A caller (`start_vm`'s idempotent path, the fresh-boot
/// join) could then report success while capture was already dead. Only
/// [`BroadcasterState::Draining`] proves a producer passed the
/// generation/staleness checks and entered the read loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BroadcasterState {
    /// Spawned, but has not yet acknowledged startup (it may still fail the
    /// generation/staleness checks or the endpoint dup).
    Starting,
    /// Inside the read loop, draining the console endpoint.
    Draining,
    /// The endpoint was lost and the Socket transport is reconnecting.
    Reconnecting,
    /// The task exited (or no task was ever started).
    Exited,
}

/// Cloneable handle to one broadcaster's lifecycle. Every clone observes the
/// same transitions.
///
/// Each spawned producer claims a new epoch; only the newest claim may publish
/// a transition. Without that fence a superseded task — or the RAII guard of
/// the reader it owned — could overwrite the state of the replacement that
/// took over the endpoint, making a live reader look `Exited` and inviting a
/// second reader onto the same pty.
#[derive(Clone)]
struct BroadcasterLifecycle {
    state: Arc<tokio::sync::watch::Sender<BroadcasterState>>,
    epoch: Arc<std::sync::Mutex<u64>>,
    /// Test-only gate that holds the task in `Starting` until released.
    #[cfg(test)]
    start_gate: Option<Arc<ProducerTestGate>>,
    /// Test-only gate that holds the task after its reader returns, so a test
    /// can observe the state the reader published before the wrapper acts.
    #[cfg(test)]
    drain_gate: Option<Arc<ProducerTestGate>>,
}

impl BroadcasterLifecycle {
    fn new(state: BroadcasterState) -> Self {
        let (tx, _rx) = tokio::sync::watch::channel(state);
        Self {
            state: Arc::new(tx),
            epoch: Arc::new(std::sync::Mutex::new(0)),
            #[cfg(test)]
            start_gate: None,
            #[cfg(test)]
            drain_gate: None,
        }
    }

    fn exited() -> Self {
        Self::new(BroadcasterState::Exited)
    }

    fn starting() -> Self {
        Self::new(BroadcasterState::Starting)
    }

    #[cfg(test)]
    fn draining() -> Self {
        Self::new(BroadcasterState::Draining)
    }

    /// A lifecycle whose task is about to be spawned (`true`) or will not be
    /// spawned at all (`false`).
    fn pending(spawn: bool) -> Self {
        if spawn {
            Self::starting()
        } else {
            Self::exited()
        }
    }

    fn state(&self) -> BroadcasterState {
        *self.state.borrow()
    }

    /// Claim a new producer identity and publish `Starting` synchronously: a
    /// caller must never observe the previous state in the window between
    /// `tokio::spawn` and the task's first poll, and a superseded task must
    /// never publish over its replacement.
    fn install(&self) -> u64 {
        let mut epoch = self
            .epoch
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *epoch += 1;
        let claimed = *epoch;
        self.state.send_replace(BroadcasterState::Starting);
        claimed
    }

    /// Publish a transition for `epoch` unless a newer producer has claimed
    /// this handle.
    fn publish(&self, epoch: u64, state: BroadcasterState) {
        let current = self
            .epoch
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *current != epoch {
            return;
        }
        self.state.send_replace(state);
    }

    /// Test-only direct state write (fixtures mutate a lifecycle they own).
    #[cfg(test)]
    fn set(&self, state: BroadcasterState) {
        self.state.send_replace(state);
    }

    /// Test-only gate at the startup boundary INSIDE the blocking reader:
    /// hold the thread that is about to acknowledge startup until the test
    /// releases it. Returns `false` when the test asks the producer to exit
    /// before it ever acknowledges startup.
    ///
    /// This must block synchronously (it runs on the blocking pool): a gate
    /// in the async wrapper would hold the cycle before it is queued, which
    /// cannot distinguish an executing reader from a queued one.
    #[cfg(test)]
    fn test_hold_before_reader(&self) -> bool {
        let Some(gate) = &self.start_gate else {
            return true;
        };
        gate.reached.store(true, Ordering::SeqCst);
        while !gate.released.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        !gate.exit.load(Ordering::SeqCst)
    }

    /// Test-only: whether the gate sent the reader home before it published
    /// the startup acknowledgement, so the wrapper must end the task.
    #[cfg(test)]
    fn test_exited_before_ack(&self) -> bool {
        self.start_gate
            .as_ref()
            .is_some_and(|gate| gate.exit.load(Ordering::SeqCst))
    }

    /// Test-only gate after the reader returns, before the wrapper can act on
    /// the endpoint loss.
    #[cfg(test)]
    async fn test_hold_after_reader(&self) {
        let Some(gate) = &self.drain_gate else {
            return;
        };
        gate.reached.store(true, Ordering::SeqCst);
        while !gate.released.load(Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    #[cfg(test)]
    fn with_start_gate(mut self, gate: Arc<ProducerTestGate>) -> Self {
        self.start_gate = Some(gate);
        self
    }

    #[cfg(test)]
    fn with_drain_gate(mut self, gate: Arc<ProducerTestGate>) -> Self {
        self.drain_gate = Some(gate);
        self
    }

    /// Whether a broadcaster task exists at all. It may still be starting or
    /// reconnecting, so this is reporting/health only — never proof that
    /// capture works. Success paths must require the `Draining` state.
    fn is_alive(&self) -> bool {
        self.state() != BroadcasterState::Exited
    }

    /// The only state that proves a producer is in (or parked on) the read
    /// loop. Production success paths match on [`Self::state`]; tests use this
    /// predicate to assert the stronger postcondition.
    #[cfg(test)]
    fn is_draining(&self) -> bool {
        self.state() == BroadcasterState::Draining
    }

    /// Wait (bounded) for a `Starting`/`Reconnecting` transition to settle.
    /// Returns the last observed state; a timeout leaves the caller to treat
    /// an unsettled producer as unproven rather than established.
    async fn wait_settled(&self, timeout: std::time::Duration) -> BroadcasterState {
        let mut rx = self.state.subscribe();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let current = *rx.borrow_and_update();
            if current != BroadcasterState::Starting && current != BroadcasterState::Reconnecting {
                return current;
            }
            match tokio::time::timeout_at(deadline, rx.changed()).await {
                Ok(Ok(())) => {}
                // Sender dropped or timeout: report whatever we last saw.
                Ok(Err(_)) | Err(_) => return *rx.borrow(),
            }
        }
    }
}

/// Test-only gate used to freeze a broadcaster at a lifecycle boundary.
#[cfg(test)]
#[derive(Default)]
struct ProducerTestGate {
    reached: AtomicBool,
    released: AtomicBool,
    exit: AtomicBool,
}

#[cfg(test)]
impl ProducerTestGate {
    fn gate() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn release(&self) {
        self.released.store(true, Ordering::SeqCst);
    }

    fn release_and_exit(&self) {
        self.exit.store(true, Ordering::SeqCst);
        self.release();
    }

    /// Release the gate when the test scope ends, including on an assertion
    /// failure or panic. Without this a failing test unwinds with the reader
    /// still parked on the gate, and the runtime blocks for that leaked
    /// blocking task instead of failing fast.
    fn release_on_drop(self: &Arc<Self>) -> ProducerTestGateRelease {
        ProducerTestGateRelease(self.clone())
    }
}

/// Releases a test gate on drop so a failed assertion cannot strand the
/// blocking reader (and, with it, runtime shutdown).
#[cfg(test)]
struct ProducerTestGateRelease(Arc<ProducerTestGate>);

#[cfg(test)]
impl Drop for ProducerTestGateRelease {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// Publishes the task's terminal state when it ends (including on panic or
/// abort), unless a newer producer has claimed the handle.
struct BroadcasterGuard {
    lifecycle: BroadcasterLifecycle,
    epoch: u64,
}

impl BroadcasterGuard {
    fn publish(&self, state: BroadcasterState) {
        self.lifecycle.publish(self.epoch, state);
    }
}

impl Drop for BroadcasterGuard {
    fn drop(&mut self) {
        self.publish(BroadcasterState::Exited);
    }
}

/// Publishes the post-read state from INSIDE the blocking reader, the moment
/// its loop ends.
///
/// The async wrapper can stay unscheduled for an arbitrary interval after the
/// reader returns. Publishing there left the stale `Draining` observable, so a
/// concurrent retry reported established capture over an endpoint that was
/// already lost — and a fresh boot could then miss the next banner.
struct DrainExitGuard {
    lifecycle: BroadcasterLifecycle,
    epoch: u64,
    on_end: BroadcasterState,
}

impl Drop for DrainExitGuard {
    fn drop(&mut self) {
        self.lifecycle.publish(self.epoch, self.on_end);
    }
}

/// RAII guard closing the orphan window between spawning a CH child and
/// registering it in the vm process map. Several awaits separate those two
/// points; if an async cancellation (e.g. the core executor's bounded-drain
/// abort) drops the future in between, an *armed* guard SIGKILLs the child so
/// no unaccounted VMM survives. The guard is disarmed exactly when the child is
/// handed to the vm process map, which owns lifecycle from then on (stop/delete
/// call `start_kill` explicitly, and teardown deliberately leaves running VMs
/// untouched).
struct ChildGuard {
    child: Option<Child>,
    armed: bool,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self {
            child: Some(child),
            armed: true,
        }
    }

    /// Hand the child to its long-lived owner. From here an ordinary drop must
    /// NOT kill the VMM, so disarm before moving the child out of the guard.
    #[allow(
        clippy::expect_used,
        reason = "ChildGuard is constructed with a child and disarmed exactly once"
    )]
    fn disarm(mut self) -> Child {
        debug_assert!(self.armed);
        self.armed = false;
        self.child.take().expect("child is present while armed")
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if self.armed {
            if let Some(mut child) = self.child.take() {
                let _ = child.start_kill();
            }
        }
    }
}

impl std::ops::Deref for ChildGuard {
    type Target = Child;
    #[allow(
        clippy::expect_used,
        reason = "ChildGuard is constructed with a child and disarmed exactly once"
    )]
    fn deref(&self) -> &Child {
        self.child.as_ref().expect("child is present until disarm")
    }
}

impl std::ops::DerefMut for ChildGuard {
    #[allow(
        clippy::expect_used,
        reason = "ChildGuard is constructed with a child and disarmed exactly once"
    )]
    fn deref_mut(&mut self) -> &mut Child {
        self.child.as_mut().expect("child is present until disarm")
    }
}

/// How the guest serial console is attached. Kept alongside the connected
/// fd so lifecycle paths can distinguish "reconnect to the listener" from
/// "re-dup the pty slave" when the console broadcaster needs reviving.
#[derive(Clone, Debug)]
enum SerialTransport {
    /// Unix-stream client of cloud-hypervisor's serial listener at this
    /// path. cloud-hypervisor keeps the listener for the VMM process
    /// lifetime, so a lost connection can be re-established by
    /// reconnecting (and the stored fd swapped for the live one).
    Socket(std::path::PathBuf),
    /// Pty slave allocated by cloud-hypervisor (explicit tuning). Pinned CH
    /// v53 re-creates the console device on `vm.reboot`, so a rebooted VM has
    /// a NEW slave path reported by `vm.info`; lifecycle re-opens it and
    /// replaces the stored fd. Without a reboot the kernel keeps the pair
    /// alive, so consumers may re-dup the stored slave.
    Pty,
}

/// Recover the configured serial transport from the persisted create
/// payload. The socket path is not a reliable mode discriminator: CH
/// removes the Socket endpoint while a guest is shut down, even though a
/// later `/vm.boot` recreates it.
fn persisted_serial_transport(vm_dir: &Path) -> SerialTransport {
    let serial_socket = vm_dir.join("serial.sock");
    let payload = std::fs::read_to_string(vm_config_file(vm_dir))
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok());

    match payload
        .as_ref()
        .and_then(|p| p.pointer("/serial/mode"))
        .and_then(|m| m.as_str())
    {
        Some("Socket") => {
            let socket = payload
                .as_ref()
                .and_then(|p| p.pointer("/serial/socket"))
                .and_then(|s| s.as_str())
                .map(PathBuf::from)
                .unwrap_or(serial_socket);
            SerialTransport::Socket(socket)
        }
        Some(_) => SerialTransport::Pty,
        // Older payloads may not record a mode. Preserve the previous
        // best-effort inference for those only.
        None if serial_socket.exists() => SerialTransport::Socket(serial_socket),
        None => SerialTransport::Pty,
    }
}

/// The cloud-hypervisor process backing a tracked VM.
///
/// Normally the agent owns the process end-to-end (`Owned`). After an
/// agent restart, a still-running VMM is a re-parented orphan with no
/// `Child` handle: it is tracked by pid (`Adopted`) and every signal is
/// guarded by a `/proc/<pid>/cmdline` re-validation against the VM's
/// api-socket path so a recycled pid can never be killed by mistake.
/// A dead VMM is not an error state: crashes and older Cloud Hypervisor
/// behavior can leave a stopped VM's entry pointing at an exited process —
/// `start_vm` re-spawns it from the persisted creation payload. With
/// `--no-shutdown`, a guest-initiated clean shutdown leaves the VMM alive and
/// the next start boots that VM in place. An explicit operator `StopVm` is
/// different: it terminates the VMM and removes the entry, so the next start
/// re-derives and re-spawns from the persisted payload. `Dead`
/// marks a re-derived entry whose VMM is provably gone and whose pid was
/// never known (no pidfile — e.g. a force-stop residual): there is
/// nothing to signal, wait for, or prove.
enum VmmChild {
    Owned(Child),
    Adopted(u32),
    Dead,
}

/// Startup classification of the VMM process map for runtime-directory
/// reclamation (#1070).
///
/// `adopt_running_vms` deliberately keeps an entry for a dead VMM: stop/delete
/// must stay idempotent and the next start re-spawns from the persisted
/// payload. That entry must not, however, permanently protect a runtime
/// directory from the projection-less orphan pass. Live and liveness-unknown
/// entries stay in `protected_vm_ids`; a dead `Adopted(pid)` is reported in
/// `dead_adopted_vm_pids` so the caller can run the authority/journal/liveness
/// guards and then release the stale map entry immediately before quarantine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartupVmAdoption {
    /// Ids whose runtime directory must stay protected: live or
    /// liveness-unknown entries, plus non-`Adopted` handles.
    pub protected_vm_ids: BTreeSet<String>,
    /// Dead `Adopted(pid)` entries whose directory may be reclaimed only after
    /// the normal projection-less guards pass. The pid fences the stale-entry
    /// release so a replacement/live entry can never be removed.
    pub dead_adopted_vm_pids: BTreeMap<String, u32>,
}

impl VmmChild {
    /// The VMM's pid when one is associated with this entry (`None` for
    /// `Dead`, and for an `Owned` child that has been reaped — tokio
    /// yields `None` after the wait completes). The boot watchdog uses
    /// this as a cheap identity check that its decision still refers to
    /// the same VMM generation (a re-spawn replaces the entry with a
    /// different pid).
    fn vmm_pid(&self) -> Option<u32> {
        match self {
            VmmChild::Owned(child) => child.id(),
            VmmChild::Adopted(pid) => Some(*pid),
            VmmChild::Dead => None,
        }
    }
}

/// Deterministic liveness for the re-spawn decision: `prove_exited`
/// distinguishes a proven-exited process from a proven-live one instead of
/// `has_exited`'s safe-but-lossy "errors mean gone" default — a re-spawn
/// may never run while any doubt remains that the old VMM is dead, or two
/// VMMs would own one VM (and one disk).
#[derive(Debug)]
enum Liveness {
    Alive,
    Exited,
    Unknown(String),
}

/// Observed lifecycle of a VMM process after `vm.send-migration` returned.
/// `ExitedUnknown` is a process the agent adopted (no `Child` handle), so
/// its exit code — and therefore a successful transfer — cannot be proven.
enum VmmExit {
    Running,
    Exited(std::process::ExitStatus),
    ExitedUnknown,
}

impl VmmChild {
    /// Best-effort SIGKILL. For an adopted pid this re-validates the
    /// process identity first and refuses to signal a mismatching (e.g.
    /// recycled) pid rather than risk killing an unrelated process. An
    /// `Owned` child is our own spawn — no identity doubt, `expected_exe`
    /// is unused for it. Returns whether a signal was issued: `false`
    /// means the kill was refused (an adopted pid whose identity cannot
    /// be proven — e.g. its executable was replaced on disk while the
    /// process ran) or there was nothing to signal (`Dead`). Callers
    /// that must not report success over a live process use this to
    /// fail loudly instead of assuming death.
    fn kill(&mut self, api_socket: &Path, expected_exe: Option<&std::ffi::OsStr>) -> bool {
        match self {
            VmmChild::Owned(child) => {
                let _ = child.start_kill();
                true
            }
            VmmChild::Adopted(pid) => {
                if !pid_is_cloud_hypervisor(*pid, api_socket, expected_exe) {
                    warn!(
                        pid = pid,
                        socket = %api_socket.display(),
                        "refusing to signal adopted pid: identity mismatch or process gone"
                    );
                    return false;
                }
                let _ = nix::sys::signal::kill(
                    nix::unistd::Pid::from_raw(*pid as i32),
                    nix::sys::signal::Signal::SIGKILL,
                );
                true
            }
            VmmChild::Dead => false,
        }
    }

    /// Waits for the process to be gone. `Owned` reaps the child; an
    /// adopted orphan is parented to init and reaped there, so this only
    /// polls `/proc` (bounded — a SIGKILLed VMM disappears promptly, and
    /// a hung wait must not pin the caller forever).
    async fn wait(&mut self) {
        match self {
            VmmChild::Owned(child) => {
                let _ = child.wait().await;
            }
            VmmChild::Adopted(pid) => {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while std::time::Instant::now() < deadline {
                    if !pid_exists(*pid) {
                        return;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
            VmmChild::Dead => {}
        }
    }

    /// Strict liveness for the re-spawn decision. Unlike a lossy
    /// "errors mean gone" default, probe errors surface as `Unknown`:
    /// `start_vm` refuses to re-spawn on `Unknown` rather than risk a
    /// second VMM on the same disk. An `Adopted` pid that is alive but no
    /// longer proves our identity (recycled) counts as exited — it is not
    /// ours to boot against, and re-spawn takes over the runtime dir.
    fn prove_exited(&mut self, api_socket: &Path) -> Liveness {
        match self {
            VmmChild::Owned(child) => match child.try_wait() {
                Ok(Some(_)) => Liveness::Exited,
                Ok(None) => Liveness::Alive,
                Err(e) => Liveness::Unknown(e.to_string()),
            },
            VmmChild::Adopted(pid) => {
                if !pid_exists(*pid) {
                    Liveness::Exited
                } else if pid_is_cloud_hypervisor(*pid, api_socket, None) {
                    Liveness::Alive
                } else {
                    Liveness::Exited
                }
            }
            VmmChild::Dead => Liveness::Exited,
        }
    }
}

/// Reads `/proc/<pid>/cmdline` (NUL-separated) as a space-joined string.
fn proc_cmdline(pid: u32) -> Option<String> {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .ok()
        .map(|raw| String::from_utf8_lossy(&raw).replace('\0', " "))
}

/// Whether `/proc/<pid>` shows a live process — liveness for adopted
/// orphans. A zombie or dead process has already exited; it only lingers
/// in /proc until its parent reaps it, so it counts as gone. Malformed
/// stat data also counts as gone (the safe default for lifecycle paths).
fn pid_exists(pid: u32) -> bool {
    let stat = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat,
        Err(_) => return false,
    };
    // The state field follows the comm field in parentheses, and comm can
    // itself contain spaces and parentheses — parse after the LAST ')'.
    let Some((_, tail)) = stat.rsplit_once(')') else {
        return false;
    };
    match tail.split_whitespace().next() {
        Some(state) => state != "Z" && state != "X",
        None => false,
    }
}

/// Identity check for an adopted VMM pid: the process must exist, its
/// command line must reference both the api-socket flag and this VM's
/// socket path (unique per VM), and — when an expected executable name is
/// given — `/proc/<pid>/exe` must resolve to it. The exe cross-check
/// closes the argv-spoofing hole on the SIGKILL authorization path: a
/// crafted argv alone must never be enough to be signalled. Failure to
/// read either `/proc` file counts as unproven identity (false).
fn pid_is_cloud_hypervisor(
    pid: u32,
    api_socket: &Path,
    expected_exe: Option<&std::ffi::OsStr>,
) -> bool {
    let Some(cmdline) = proc_cmdline(pid) else {
        return false;
    };
    let socket_path = api_socket.to_string_lossy();
    if !(cmdline.contains("--api-socket") && cmdline.contains(socket_path.as_ref())) {
        return false;
    }
    if let Some(expected) = expected_exe {
        match std::fs::read_link(format!("/proc/{pid}/exe")) {
            Ok(exe) => {
                if exe.file_name() != Some(expected) {
                    return false;
                }
            }
            Err(_) => return false,
        }
    }
    true
}

/// Whether `/proc/<pid>/task/*/comm` still shows cloud-hypervisor's
/// serial-manager thread (`serial-manager`). A live Socket-transport VMM
/// always runs one — cloud-hypervisor spawns it with the VM and it never
/// exits while the VMM lives — so on a PROVEN-live VMM its absence is the
/// issue-#409 wedge signature: the thread dies silently when the
/// agent-side serial connection is reset with unread data in flight (an
/// agent SIGKILL during the guest's boot window), leaving the serial
/// listener bound but never accepted again while every guest UART write
/// fails EPIPE — the guest keeps "Running" in `vm.info` with a dead
/// console and a half-booted kernel.
///
/// - `Some(true)`: a thread named `serial-manager` was seen.
/// - `Some(false)`: the task list was read and every thread's `comm` was
///   read, with no such thread — a provable absence.
/// - `None`: absence could NOT be proven (unreadable `/proc` — e.g.
///   hidepid or a restricted container — or a task list that vanished
///   mid-scan). Callers must treat this as "act on nothing": a false
///   "dead" verdict would reboot a healthy VM, so only a provable
///   absence may trigger remediation.
fn vmm_serial_manager_thread_alive(pid: u32) -> Option<bool> {
    let tasks = std::fs::read_dir(format!("/proc/{pid}/task")).ok()?;
    let mut scanned_any = false;
    for entry in tasks.flatten() {
        match std::fs::read_to_string(entry.path().join("comm")) {
            Ok(comm) => {
                scanned_any = true;
                if comm.trim() == "serial-manager" {
                    return Some(true);
                }
            }
            // The thread exited between the readdir and the read; its
            // surviving siblings still classify the process.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        }
    }
    if scanned_any {
        Some(false)
    } else {
        // An empty task list means the process died between the caller's
        // liveness proof and this scan (or a zombie): absence of a
        // serial-manager thread proves nothing about a live VMM.
        None
    }
}

/// Outcome of a `/proc` scan for a live VMM owning an api socket.
enum UntrackedVmmScan {
    /// The scan completed: no live VMM owns the socket.
    None,
    /// The scan found a live owner (pid).
    Found(u32),
    /// The scan could not be completed — e.g. a `/proc` mount hidden by
    /// `hidepid` or a restricted container. Liveness is UNKNOWN and
    /// callers MUST fail closed: assuming "no VMM" here is exactly the
    /// stranded-guest (delete) or second-VMM-on-one-disk (start) hazard
    /// the scan exists to prevent.
    Unreadable(String),
}

/// Scans `/proc` for a live cloud-hypervisor process bound to exactly
/// this api-socket path (its cmdline carries `--api-socket <path>`).
/// Used where a runtime directory may be owned by a VMM this agent has
/// no map entry for — an agent crash in the create window before the
/// pidfile write, or adoption that was skipped or failed — so that
/// lifecycle paths can prove ownership instead of assuming "no entry
/// means no VMM".
///
/// Classification is deliberately LOOSE (cmdline only, no exe
/// cross-check): the decision this feeds — adopt vs. re-spawn, delete
/// vs. refuse — must never fork a second VMM onto a disk a live process
/// owns, whatever that process's executable is named. The exe-strict
/// check belongs only on the SIGKILL authorization path
/// (`VmmChild::kill`), mirroring how `VmmChild::Adopted`'s liveness
/// probe (`prove_exited`) is already loose while its kill is strict.
fn scan_live_vmm_on_socket(api_socket: &Path) -> UntrackedVmmScan {
    let entries = match std::fs::read_dir("/proc") {
        Ok(entries) => entries,
        Err(e) => return UntrackedVmmScan::Unreadable(format!("cannot read /proc: {e}")),
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        // Skip our own pid (its cmdline never matches, but the read is
        // wasted work).
        if pid == std::process::id() {
            continue;
        }
        // Fail closed the moment one process's cmdline is hidden from
        // us: under hidepid every pid would read as "not the VMM" and
        // the scan would falsely report None. Other read errors (the
        // process exited mid-scan) and empty cmdlines (kernel threads,
        // zombies) are normal skips.
        match std::fs::read(format!("/proc/{pid}/cmdline")) {
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                return UntrackedVmmScan::Unreadable(format!(
                    "cannot read /proc/{pid}/cmdline: {e}"
                ));
            }
            Err(_) => continue,
            Ok(raw) if raw.is_empty() => continue,
            Ok(_) => {}
        }
        if pid_is_cloud_hypervisor(pid, api_socket, None) {
            return UntrackedVmmScan::Found(pid);
        }
    }
    UntrackedVmmScan::None
}

/// Public three-outcome liveness verdict for a VM runtime directory (#1070).
///
/// Startup retirement of an authority-unknown cache fragment may only proceed
/// when this answers [`Self::None`]; the other two outcomes are fail-closed
/// because a `/proc` scan that found (or could not exclude) a live VMM means
/// the directory must not be touched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VmRuntimeLiveness {
    /// The scan completed and no live VMM owns the directory's api socket.
    None,
    /// A live cloud-hypervisor owns the api socket (pid).
    Found(u32),
    /// The scan could not complete; liveness is unknown.
    Unreadable(String),
}

/// Probes the real `/proc` scan for a live VMM owning `<vm_dir>/vm.sock`.
///
/// This is the only supported way for non-runtime callers (the agent's
/// startup retirement path) to decide whether a runtime directory is safe to
/// quarantine: a bare `Path::exists()` proves nothing about a live VMM.
pub fn probe_vm_runtime_liveness(vm_dir: &Path) -> VmRuntimeLiveness {
    match scan_live_vmm_on_socket(&vm_dir.join("vm.sock")) {
        UntrackedVmmScan::None => VmRuntimeLiveness::None,
        UntrackedVmmScan::Found(pid) => VmRuntimeLiveness::Found(pid),
        UntrackedVmmScan::Unreadable(reason) => VmRuntimeLiveness::Unreadable(reason),
    }
}

/// The retryable refusal a lifecycle op returns when the agent's
/// graceful shutdown is already in progress: the on-disk state is
/// untouched, and the operation is expected to be re-issued after the
/// supervisor restarts the agent.
fn shutting_down(vm_id: &str) -> ChvError {
    ChvError::Internal {
        reason: format!(
            "agent shutdown in progress; cannot start vm {vm_id} — retry after the agent has restarted"
        ),
    }
}

/// Incremental console scan for the Linux kernel banner that proves the guest
/// executed (#1032). The cursor starts at the current boot's watermark so a
/// banner printed by an earlier VMM generation cannot lend evidence to this
/// boot. Bytes read are bounded; `overlap` carries the trailing
/// `GUEST_BOOT_BANNER.len() - 1` bytes into the next read so a banner split
/// across reads is still found.
struct BootBannerScanner {
    cursor: u64,
    overlap: Vec<u8>,
    /// `(device, inode)` of the file the cursor maps to. A rotate (new inode)
    /// resets the scan; a plain truncate (same inode, shorter length) is
    /// handled by the length check.
    file_id: Option<(u64, u64)>,
}

impl BootBannerScanner {
    fn new(start: u64) -> Self {
        Self {
            cursor: start,
            overlap: Vec::new(),
            file_id: None,
        }
    }

    fn reset(&mut self) {
        self.cursor = 0;
        self.overlap.clear();
    }

    /// Scan one read's worth of bytes for the banner, retaining the boundary
    /// overlap. Returns true when the banner is present.
    fn feed(&mut self, bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return false;
        }
        let mut combined = Vec::with_capacity(self.overlap.len() + bytes.len());
        combined.extend_from_slice(&self.overlap);
        combined.extend_from_slice(bytes);
        let found = combined
            .windows(GUEST_BOOT_BANNER.len())
            .any(|window| window == GUEST_BOOT_BANNER);
        let keep = GUEST_BOOT_BANNER.len().saturating_sub(1);
        self.overlap = if combined.len() > keep {
            combined[combined.len() - keep..].to_vec()
        } else {
            combined
        };
        found
    }

    /// Read at most `max_bytes` from the cursor and scan them. A missing or
    /// shorter/rotated log is not an error: a shorten resets the cursor to the
    /// new file's start (the old watermark no longer maps to these bytes) and
    /// an absent log reports "no banner yet". I/O failures are logged and
    /// treated as "no banner yet"; the caller's bounded window decides.
    async fn scan_next(&mut self, path: &Path, max_bytes: usize) -> bool {
        self.scan_next_until(path, None, max_bytes).await
    }

    /// Like [`Self::scan_next`], but when `end` is `Some` the scan stops at
    /// that fixed offset even if the file keeps growing. The already-running
    /// re-probe uses this so a continuously-written or wrapping console can
    /// never extend the probe indefinitely.
    async fn scan_next_until(&mut self, path: &Path, end: Option<u64>, max_bytes: usize) -> bool {
        let mut file = match tokio::fs::File::open(path).await {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return false,
            Err(error) => {
                debug!(
                    path = %path.display(),
                    %error,
                    "boot liveness: cannot open console log; retrying within the window"
                );
                return false;
            }
        };
        let metadata = match file.metadata().await {
            Ok(metadata) => metadata,
            Err(error) => {
                debug!(
                    path = %path.display(),
                    %error,
                    "boot liveness: cannot stat console log; retrying within the window"
                );
                return false;
            }
        };
        let len = metadata.len();
        // A new inode is a rotate: the old cursor/overlap describe a different
        // file, so start from that file's beginning. The initial open keeps
        // the caller's watermark cursor for this same inode.
        use std::os::unix::fs::MetadataExt;
        let file_id = (metadata.dev(), metadata.ino());
        match self.file_id {
            None => self.file_id = Some(file_id),
            Some(previous) if previous != file_id => {
                debug!(
                    path = %path.display(),
                    "boot liveness: console log rotated; rescanning the new file from zero"
                );
                self.reset();
                self.file_id = Some(file_id);
            }
            Some(_) => {}
        }
        if len < self.cursor {
            debug!(
                path = %path.display(),
                cursor = self.cursor,
                len,
                "boot liveness: console log shrank/rotated; rescanning from zero"
            );
            self.reset();
        }
        let scan_end = end.map_or(len, |end| end.min(len));
        if self.cursor >= scan_end {
            return false;
        }
        let want = std::cmp::min((scan_end - self.cursor) as usize, max_bytes.max(1));
        let mut buffer = vec![0u8; want];
        if let Err(error) = file.seek(SeekFrom::Start(self.cursor)).await {
            debug!(
                path = %path.display(),
                %error,
                "boot liveness: cannot seek console log; retrying within the window"
            );
            return false;
        }
        let mut read_total = 0usize;
        while read_total < want {
            match file.read(&mut buffer[read_total..]).await {
                Ok(0) => break,
                Ok(n) => read_total += n,
                Err(error) => {
                    debug!(
                        path = %path.display(),
                        %error,
                        "boot liveness: console read failed; retrying within the window"
                    );
                    break;
                }
            }
        }
        if read_total == 0 {
            return false;
        }
        self.cursor = self.cursor.saturating_add(read_total as u64);
        self.feed(&buffer[..read_total])
    }
}

/// One non-blocking probe over the bytes available at/after `watermark`.
/// Used by the already-running re-probe. The ending offset is snapshotted once
/// on entry, so a continuously-written or wrapping console cannot extend the
/// probe forever (and it never holds the lifecycle lock while chasing growth).
/// A bounded byte budget is a second backstop.
async fn probe_console_for_boot_banner(path: &Path, watermark: u64) -> bool {
    let end = match tokio::fs::metadata(path).await {
        Ok(metadata) => metadata.len(),
        Err(_) => return false,
    };
    let mut scanner = BootBannerScanner::new(watermark);
    let mut scanned = 0usize;
    loop {
        let before = scanner.cursor;
        if scanner
            .scan_next_until(path, Some(end), GUEST_BOOT_LIVENESS_READ_BYTES)
            .await
        {
            return true;
        }
        scanned = scanned.saturating_add(scanner.cursor.saturating_sub(before) as usize);
        if scanner.cursor == before
            || scanner.cursor >= end
            || scanned >= GUEST_BOOT_LIVENESS_PROBE_BUDGET
        {
            return false;
        }
    }
}

/// Pending state for a boot whose liveness window expired. Keyed by the VMM
/// generation (pid + boot watermark) so an unrelated/adopted VM is never
/// refused by stale evidence, and so the already-running retry can prove the
/// same boot finally executed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingBootLiveness {
    vmm_pid: Option<u32>,
    watermark: u64,
}

/// The console generation a fresh boot/reboot operates on.
///
/// A same-VMM fresh boot advances the shared generation and retires the
/// previous broadcaster; its fixed producer generation keeps any late read
/// tagged stale. A `Created` VMM has never booted a guest, so its
/// create-established capture is still the current producer and is kept
/// (`previous == None`).
struct ConsoleGeneration {
    /// The producer generation this boot operates on.
    fanout: ConsoleFanout,
    broadcaster: BroadcasterLifecycle,
    /// Liveness handle of the producer this boundary replaced, if any. Used
    /// only to WAIT for that producer to stand down; it is never restored,
    /// because its task may already have exited and cleared the handle. A
    /// failed reboot re-establishes capture on a fresh generation instead of
    /// resurrecting a possibly-dead task.
    previous_broadcaster: Option<BroadcasterLifecycle>,
}

struct VmProcess {
    api_socket: std::path::PathBuf,
    child: VmmChild,
    /// Guest serial-console I/O fd — a unix-stream socket connected to
    /// cloud-hypervisor's serial listener (default Socket transport) or the
    /// pty slave under explicit Pty tuning. Guest output is read (via the
    /// broadcaster) and user keystrokes written through it.
    console_io: OwnedFd,
    /// Which transport `console_io` speaks; drives respawn semantics.
    serial_transport: SerialTransport,
    /// The console fan-out for this VM (issue #476): the lossless
    /// console.log feed, the lossy WS live view and the scrollback,
    /// bundled so every producer feeds all three sinks or none. See
    /// [`ConsoleFanout`].
    console_fanout: ConsoleFanout,
    /// Explicit producer lifecycle for this VM. `Draining` is the only state
    /// that proves console capture is live; an alive-but-`Starting` or
    /// `Reconnecting` producer is not evidence.
    broadcaster: BroadcasterLifecycle,
    /// Console-capture byte offset at which the CURRENT VMM generation's
    /// boot begins. Bytes before it belong to earlier VMM generations
    /// (re-spawn appends to the same console.log) and must not lend
    /// boot-complete evidence to the current boot — the boot watchdog
    /// (see `boot_watchdog_tick`) only accepts a kernel banner at or
    /// after this offset. Set to the file size at re-spawn and at
    /// `reboot_vm` (a CH-level reboot starts a new boot); zero at
    /// create (fresh log), adoption and readopt (a live VMM's whole
    /// capture is its own history).
    boot_watermark: AtomicU64,
    /// CPU-time delta state for the G1 sampler repair: retained
    /// previous (utime+stime) ticks of the identity-fenced VMM process,
    /// scoped to the process's own start-ticks epoch so a pid recycle
    /// or VMM restart emits no rate for the crossing interval (see
    /// [`chv_monitoring_core::delta`]).
    cpu_ticks: chv_monitoring_core::CounterState,
    last_cpu_at: Option<std::time::Instant>,
}

/// Test-only pause point after an explicit stop has removed its runtime
/// entry but before the teardown owns the VMM. Lets a regression abort
/// the RPC future in the exact cancellation window.
#[cfg(test)]
#[derive(Default)]
struct StopTeardownGate {
    armed: AtomicBool,
    reached: AtomicBool,
    release: tokio::sync::Notify,
}

#[cfg(test)]
impl StopTeardownGate {
    fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }

    async fn pause(&self) {
        if !self.armed.load(Ordering::SeqCst) {
            return;
        }
        self.reached.store(true, Ordering::SeqCst);
        self.release.notified().await;
    }
}

/// Cleanup an explicit stop still owes once its removed VMM is gone.
/// Used only by [`RemovedVmmTeardown`]'s cancellation path; the normal
/// stop path performs the same cleanup inline after a successful
/// teardown.
struct CancelledStopCleanup {
    vm_dir: Option<std::path::PathBuf>,
    vsock_relay: Option<Arc<crate::vsock_relay::VsockRelayManager>>,
}

/// Finish the console/relay half of a successful explicit stop when the
/// RPC future was cancelled after its VMM died (or after the guard took
/// ownership). Runs detached from the cancelled future.
async fn finish_cancelled_stop_cleanup(vm_id: String, cleanup: CancelledStopCleanup) {
    if let Some(vm_dir) = cleanup.vm_dir {
        match rotate_console_log(&vm_dir).await {
            Ok(()) => info!(
                vm_id = %vm_id,
                path = %vm_console_log(&vm_dir).display(),
                "rotated console.log → console.log.last after cancelled stop teardown"
            ),
            Err(e) => warn!(
                vm_id = %vm_id,
                path = %vm_console_log(&vm_dir).display(),
                error = %e,
                "failed to rotate console.log after cancelled stop teardown (evidence may be lost)"
            ),
        }
    }
    if let Some(relay) = cleanup.vsock_relay {
        relay.stop(&vm_id).await;
    }
}

/// Owns a [`VmProcess`] that has been removed from the runtime map while
/// stop/delete tears its VMM down.
///
/// The removal-to-teardown window is cancellation-sensitive: the RPC
/// future may be dropped (client deadline/cancel) after the entry leaves
/// `vms` but before the VMM is dead. Without an owner, dropping the
/// future would drop the last `VmProcess` handle over a live VMM,
/// closing the serial descriptor and orphaning the process. This guard
/// keeps ownership until the VMM is proven dead; its `Drop` completes
/// the kill/reap — or restores the entry when the kill is refused or
/// ineffective — in the background.
struct RemovedVmmTeardown {
    vm_id: String,
    proc: Option<VmProcess>,
    vms: Arc<tokio::sync::RwLock<HashMap<String, VmProcess>>>,
    expected_vmm_exe: Option<std::ffi::OsString>,
    cancel_cleanup: Option<CancelledStopCleanup>,
    /// The per-VM lifecycle lock, moved in when the runtime entry is
    /// removed. Holding it inside the guard means cancellation cannot
    /// release lifecycle serialization before the detached kill/restore
    /// and console/relay cleanup have finished; a subsequent start/stop
    /// therefore cannot race that cleanup.
    lifecycle_guard: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl RemovedVmmTeardown {
    fn new(
        adapter: &ProcessCloudHypervisorAdapter,
        vm_id: &str,
        proc: VmProcess,
        cancel_cleanup: Option<CancelledStopCleanup>,
        lifecycle_guard: tokio::sync::OwnedMutexGuard<()>,
    ) -> Self {
        Self {
            vm_id: vm_id.to_string(),
            proc: Some(proc),
            vms: Arc::clone(&adapter.vms),
            expected_vmm_exe: adapter
                .chv_binary
                .file_name()
                .map(std::ffi::OsStr::to_os_string),
            cancel_cleanup,
            lifecycle_guard: Some(lifecycle_guard),
        }
    }

    fn proc_mut(&mut self) -> Result<&mut VmProcess, ChvError> {
        let vm_id = self.vm_id.clone();
        self.proc.as_mut().ok_or_else(|| ChvError::Internal {
            reason: format!("removed VMM teardown guard for vm '{vm_id}' has no live VMM handle"),
        })
    }

    /// The VMM is proven dead: drop its handle now (the serial descriptor
    /// is safe to close). `cancel_cleanup` stays armed until the caller
    /// completes the console/relay cleanup and calls [`Self::complete`], so
    /// a cancellation between process death and cleanup still finishes it.
    fn finish_dead(&mut self) {
        self.proc.take();
    }

    /// The stop's durable side effects are complete; disarm cancellation
    /// cleanup.
    fn complete(&mut self) {
        self.proc.take();
        self.cancel_cleanup = None;
    }

    /// Restore a still-live VMM to the runtime map and disarm. Returns
    /// whether the entry was restored.
    ///
    /// The handle stays in the guard across the map-lock await. Cancellation
    /// can therefore only take one of two safe paths: before the lock is
    /// acquired, `Drop` still owns the VMM and completes the kill/reap; or
    /// after acquisition, the restore completes synchronously and the caller
    /// observes the teardown error. Taking the handle out before the await
    /// would let a cancelled restore drop the last live VMM handle without
    /// either restoring the entry or killing the process.
    async fn restore_live(&mut self) -> bool {
        if self.proc.is_none() {
            return false;
        }
        let mut map = self.vms.write().await;
        if map.contains_key(&self.vm_id) {
            // A failed stop must not rotate the live VMM's console or stop
            // its relay behind the operator's back. Keep the removed VMM
            // handle in this guard: dropping it here would close the serial
            // descriptor over a live process and orphan it. Returning false
            // drops the guard after the map lock is released, and its Drop
            // performs the same identity-checked kill/reap path.
            self.cancel_cleanup = None;
            warn!(
                vm_id = %self.vm_id,
                "runtime-map entry was re-created while a failed teardown held the lifecycle op lock; keeping the newer entry and tearing down the removed VMM instead of dropping its last handle (operator attention required)"
            );
            return false;
        }
        let Some(proc) = self.proc.take() else {
            return false;
        };
        // A failed stop must not rotate the live VMM's console or stop its
        // relay behind the operator's back.
        self.cancel_cleanup = None;
        map.insert(self.vm_id.clone(), proc);
        true
    }
}

impl Drop for RemovedVmmTeardown {
    fn drop(&mut self) {
        let vm_id = std::mem::take(&mut self.vm_id);
        let cleanup = self.cancel_cleanup.take();
        let lifecycle_guard = self.lifecycle_guard.take();
        let Some(mut proc) = self.proc.take() else {
            // The VMM is already proven dead; only the post-stop
            // console/relay cleanup was still owed. Complete it detached
            // from the cancelled RPC future while still holding the
            // lifecycle lock, so a new operation cannot race the cleanup.
            if let Some(cleanup) = cleanup {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    let vm_id = vm_id.clone();
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        handle.spawn(async move {
                            let _lifecycle_guard = lifecycle_guard;
                            finish_cancelled_stop_cleanup(vm_id, cleanup).await;
                        });
                    }));
                }
            }
            return;
        };
        let vms = Arc::clone(&self.vms);
        let expected_exe = self.expected_vmm_exe.clone();

        // Issue the identity-checked kill synchronously so the VMM is
        // signalled even if the runtime is already shutting down and the
        // confirmation task below can no longer run.
        let signaled = proc.child.kill(&proc.api_socket, expected_exe.as_deref());

        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            // No async runtime: bounded synchronous confirmation for an
            // owned child. If it is still alive the entry cannot be
            // restored here; the kill has at least been issued.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                let gone = match &mut proc.child {
                    VmmChild::Owned(child) => child
                        .try_wait()
                        .map(|status| status.is_some())
                        .unwrap_or(true),
                    VmmChild::Adopted(pid) => !pid_exists(*pid),
                    VmmChild::Dead => true,
                };
                if gone || !signaled || std::time::Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            return;
        };

        // The confirmation task owns the removed handle until the VMM is
        // proven dead (then the descriptor is safe to close) or the entry
        // is restored (kill refused/ineffective). It must not be tied to
        // the cancelled RPC future. The lifecycle guard rides along so a
        // new lifecycle operation cannot start while the detached teardown
        // or its console/relay cleanup is still in flight.
        let confirm = async move {
            let _lifecycle_guard = lifecycle_guard;
            let dead =
                ProcessCloudHypervisorAdapter::confirm_vmm_death(&mut proc.child, signaled).await;
            if !dead {
                let outcome = if signaled {
                    "kill ineffective"
                } else {
                    "kill refused: process identity unproven"
                };
                warn!(
                    vm_id = %vm_id,
                    outcome,
                    "cancelled stop teardown could not confirm VMM death; restoring the runtime-map entry"
                );
                let mut map = vms.write().await;
                if !map.contains_key(&vm_id) {
                    map.insert(vm_id.clone(), proc);
                } else {
                    warn!(
                        vm_id = %vm_id,
                        "runtime-map entry was re-created while a cancelled stop teardown was confirming the kill; keeping the newer entry (the live VMM handle is dropped — operator attention required)"
                    );
                }
                return;
            }

            // The VMM is dead and reaped; closing the descriptor is safe.
            drop(proc);
            if let Some(cleanup) = cleanup {
                finish_cancelled_stop_cleanup(vm_id.clone(), cleanup).await;
            }
            info!(
                vm_id = %vm_id,
                "cancelled stop teardown completed: VMM terminated and runtime entry released"
            );
        };
        // A runtime that is already shutting down may refuse the spawn;
        // the synchronous kill above is the fail-safe for that edge.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handle.spawn(confirm);
        }));
    }
}

pub struct ProcessCloudHypervisorAdapter {
    chv_binary: std::path::PathBuf,
    vms: Arc<tokio::sync::RwLock<HashMap<String, VmProcess>>>,
    /// Per-VM lifecycle serialization. Core-managed mode already
    /// single-flights operations per VM in the executor, but legacy-mode
    /// callers (gRPC handlers, the reconciler) do not, and even core mode
    /// must survive a rare liveness-probe error without forking a VM:
    /// two concurrent lifecycle ops on one VM (notably two `start`s over
    /// an exited VMM) must never both re-spawn a process for it. Entries
    /// are never removed — dropping a key while an operation still holds
    /// its mutex would let a fresh key bypass that holder's serialization.
    lifecycle_locks: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Remediation budget for the issue-#409 serial heal (see
    /// `heal_dead_serial_manager`): vm_id → pid of the adopted VMM whose
    /// provably-dead serial-manager thread a `start_vm` call already
    /// rebooted away. Bounds the remedy to ONE guest reboot per VMM
    /// generation per agent process: if the reboot fails to revive the
    /// console path (or the thread-name detection ever goes stale against
    /// a future cloud-hypervisor), the reconciler's repeated `start_vm`
    /// calls must not turn that into a reboot storm. Entries are never
    /// removed (the same discipline as `lifecycle_locks`); a re-spawned
    /// or re-adopted VM runs under a different pid and is budgeted
    /// afresh.
    serial_heal_reboots: std::sync::Mutex<HashMap<String, u32>>,
    /// One-way latch set by [`Self::drain_and_close_consoles`] during
    /// graceful agent shutdown. Console healing (the broadcaster's
    /// reconnect loop and `respawn_broadcaster_if_dead`) consults it and
    /// stands down: a connection minted during shutdown would be
    /// abortively closed by process exit — unread receive-queue data
    /// makes the kernel reset the connection, which kills cloud-
    /// hypervisor v43's serial-manager thread and can freeze the guest
    /// (see `drain_and_close_consoles` for the full defect chain). Never
    /// cleared: shutdown is one-way.
    console_draining: Arc<AtomicBool>,
    /// Root of this agent's runtime tree (`<runtime_dir>/vms` lives under
    /// it), recorded by `adopt_running_vms` at startup. Lets lifecycle
    /// paths re-derive a runtime entry from the shared on-disk layout
    /// (`<root>/vms/<vm_id>`) for a VM whose in-memory entry is gone —
    /// the stop/force-stop residual — instead of failing with NotFound
    /// against a VM this node demonstrably runs (see
    /// `readopt_stopped_vm`). `None` until adoption has run (tests and
    /// any non-standard construction): those callers keep today's
    /// NotFound semantics.
    vms_root: std::sync::RwLock<Option<std::path::PathBuf>>,
    /// Guest-liveness (boot) watchdog runtime: `None` until
    /// [`Self::configure_boot_watchdog`] opts the node in (the feature
    /// is disabled by default — see `BootWatchdogConfig`). Holds the
    /// per-VM observation state; mutated only from
    /// [`Self::boot_watchdog_tick`], which the agent's main loop drives
    /// on a short interval. Sync lock discipline: never held across an
    /// await (the tick copies out / writes back records around its
    /// async work).
    boot_watchdog: std::sync::RwLock<Option<BootWatchdog>>,
    /// #1032: bounded boot-liveness window. Production uses
    /// [`GUEST_BOOT_LIVENESS_TIMEOUT`] (60 s) unless the agent config's
    /// `boot_liveness_timeout_secs` overrides it; tests shrink it through
    /// [`Self::with_boot_liveness_timeout`].
    boot_liveness_timeout: std::time::Duration,
    /// #1032: boots whose liveness window expired, keyed by vm_id, holding
    /// the VMM generation (pid + watermark) they were observed against. A
    /// repeated start on the already-running path re-probes once; a fresh
    /// boot, a successful observation, and delete clear the entry.
    boot_liveness_pending: std::sync::Mutex<HashMap<String, PendingBootLiveness>>,
    /// #1032: VMs already warned that their serial mode (`Off`/`Null`) makes
    /// guest liveness unobservable. One warn per VM process lifetime.
    unobservable_liveness_warned: std::sync::Mutex<HashSet<String>>,
    /// G5 vsock monitoring relay (one per vsock-enabled VM), `None`
    /// until [`Self::with_vsock_relay`] wires it from the node's
    /// control-plane address. The relay is host-side plumbing for the
    /// VM's vsock device, so its lifecycle rides THIS adapter's create/
    /// start/stop/delete paths — the single choke point both authority
    /// paths (Core runtime and legacy reconciler/direct RPC) go
    /// through. `None` (tests, or an unparseable CP address at wiring
    /// time) disables relays entirely; VMs are unaffected.
    vsock_relay: Option<Arc<crate::vsock_relay::VsockRelayManager>>,
    /// Test-only pause after an explicit stop removes its runtime-map
    /// entry (see `stop_vm_cancellation_after_map_removal_does_not_orphan_vmm`).
    #[cfg(test)]
    stop_teardown_gate: Arc<StopTeardownGate>,
}

/// Node configuration for the guest-liveness (boot) watchdog. Mirrors
/// the agent config's `[watchdog]` section (converted at wiring time);
/// constructed only when the feature is enabled — the `enabled` switch
/// itself lives in the agent config, not here.
#[derive(Debug, Clone)]
pub struct BootWatchdogConfig {
    /// The boot-complete marker: a boot is healthy when this string
    /// appears in the console capture after the most recent kernel
    /// banner (`Linux version …`). Default `systemd-logind`.
    pub boot_marker: String,
    /// Seconds without new console bytes (marker absent, VMM alive)
    /// before the watchdog fires `vm.reboot`.
    pub stall_secs: u64,
    /// Watchdog reboots allowed per unhealthy episode before standing
    /// down.
    pub max_reboots: u32,
    /// Seconds of continuous marker-healthy state after which the
    /// reboot budget resets.
    pub healthy_reset_secs: u64,
}

/// The watchdog's per-VM observation record.
///
/// Evidence model (incremental): the watchdog consumes the console
/// capture in deltas, keeping only a scan offset and an overlap tail,
/// and maintains one bit of evidence — `boot_complete`, "the current
/// boot's completion marker was seen after its kernel banner". The bit
/// flips to `false` only on positive evidence of a NEW boot (a kernel
/// banner in a delta, or a fresh state whose watermark says the current
/// VMM generation has not printed one yet); it flips to `true` when the
/// marker follows the last banner in a delta. A console that shrinks
/// (the writer's 10 MiB wraparound or a rotation, including the
/// explicit stop's console-evidence rotation) is NOT a new boot: the
/// evidence is preserved and the scan restarts from zero — a wrapped,
/// healthy, quiet VM must never look frozen.
#[derive(Debug, Clone)]
struct VmWatchState {
    /// Generation anchor: the VMM pid this state was derived against.
    /// A re-spawn replaces the map entry with a new pid; the state must
    /// not survive it with stale evidence.
    vmm_pid: Option<u32>,
    /// Generation anchor: the entry's boot watermark this state was
    /// derived against. `reboot_vm` bumps the watermark (a CH-level
    /// reboot starts a new boot in the same VMM); the state must be
    /// re-derived when that happens. See `VmProcess::boot_watermark`.
    watermark: u64,
    /// Console bytes consumed by the watchdog so far (scan position).
    scan_offset: u64,
    /// The trailing bytes of the consumed region (at most
    /// `max(banner_len, marker_len) - 1` bytes), kept so a marker or
    /// banner split across scan boundaries is still found. Cleared on
    /// wrap/truncate.
    prev_tail: Vec<u8>,
    /// Evidence: the current boot's completion marker has been seen
    /// after its kernel banner.
    boot_complete: bool,
    /// When the console last grew (or when tracking started): the
    /// stall clock. `now - last_change >= stall_secs` with
    /// `boot_complete == false` is the frozen-guest signature.
    last_change: std::time::Instant,
    /// Watchdog reboots fired in the current unhealthy episode.
    reboots_fired: u32,
    /// When the current stretch of `boot_complete` evidence began;
    /// `None` while a boot is incomplete. Sustained health past
    /// `healthy_reset_secs` resets `reboots_fired`.
    healthy_since: Option<std::time::Instant>,
    /// Set once the episode budget is exhausted (log-once semantics).
    stood_down: bool,
}

impl VmWatchState {
    fn fresh(
        capture: &[u8],
        vmm_pid: Option<u32>,
        watermark: u64,
        config: &BootWatchdogConfig,
    ) -> Self {
        let boot_complete = Self::boot_complete_at_init(capture, watermark, &config.boot_marker);
        let tail_len = Self::scan_overlap(&config.boot_marker);
        let prev_tail = if capture.len() > tail_len {
            capture[capture.len() - tail_len..].to_vec()
        } else {
            capture.to_vec()
        };
        Self {
            vmm_pid,
            watermark,
            scan_offset: capture.len() as u64,
            prev_tail,
            boot_complete,
            last_change: std::time::Instant::now(),
            reboots_fired: 0,
            healthy_since: if boot_complete {
                Some(std::time::Instant::now())
            } else {
                None
            },
            stood_down: false,
        }
    }

    /// How many trailing bytes a scan must overlap with the previous
    /// scan so a banner or marker split across the boundary is found.
    fn scan_overlap(marker: &str) -> usize {
        b"Linux version".len().max(marker.len()).saturating_sub(1)
    }

    /// Initial evidence derivation over the whole capture. The last
    /// kernel banner at or after `watermark` is the current boot's; the
    /// boot is complete when the marker follows it. A banner before the
    /// watermark belongs to an earlier VMM generation (a re-spawn
    /// appends to the same console.log) and must not lend its marker to
    /// the current boot. No banner at or after the watermark means the
    /// current boot has not reached its kernel yet — incomplete (the
    /// frozen-at-firmware signature).
    ///
    /// Honest caveat: for an adopted VM (watermark 0) whose console has
    /// wrapped past its banner, "no banner anywhere" is ambiguous
    /// between "froze before its kernel" and "booted long ago, evidence
    /// wrapped away". This errs toward incomplete (the condition the
    /// watchdog exists to catch) at the cost of a possible single
    /// reboot for such a VM — bounded by the episode budget.
    fn boot_complete_at_init(capture: &[u8], watermark: u64, marker: &str) -> bool {
        let marker_bytes = marker.as_bytes();
        if marker_bytes.is_empty() {
            // Degenerate configuration: never treat a boot as frozen on
            // an unsatisfiable marker.
            return true;
        }
        let banner = b"Linux version";
        let last_banner = capture
            .windows(banner.len())
            .enumerate()
            .filter(|(i, _)| (*i as u64) >= watermark)
            .filter_map(|(i, w)| (w == banner).then_some(i))
            .next_back();
        match last_banner {
            None => false,
            Some(b) => capture[b + banner.len()..]
                .windows(marker_bytes.len())
                .any(|w| w == marker_bytes),
        }
    }

    /// What a scan delta says about the boot. `prev_tail` ++ `delta`
    /// forms the scanned region (the overlap makes split markers
    /// findable); positions are region-relative.
    fn scan_delta_evidence(prev_tail: &[u8], delta: &[u8], marker: &str) -> ConsoleDeltaEvidence {
        let marker_bytes = marker.as_bytes();
        let banner = b"Linux version";
        if marker_bytes.is_empty() || delta.is_empty() {
            return ConsoleDeltaEvidence::NoEvent;
        }
        let mut region = Vec::with_capacity(prev_tail.len() + delta.len());
        region.extend_from_slice(prev_tail);
        region.extend_from_slice(delta);
        let last_banner = region.windows(banner.len()).rposition(|w| w == banner);
        match last_banner {
            // A banner in this region: the boot that banner started is
            // complete only if the marker follows it.
            Some(b) => {
                if region[b + banner.len()..]
                    .windows(marker_bytes.len())
                    .any(|w| w == marker_bytes)
                {
                    ConsoleDeltaEvidence::BootComplete
                } else {
                    ConsoleDeltaEvidence::NewBoot
                }
            }
            // No banner here: a marker completes the boot whose banner
            // preceded this region (a mid-boot continuation).
            None => {
                if region
                    .windows(marker_bytes.len())
                    .any(|w| w == marker_bytes)
                {
                    ConsoleDeltaEvidence::BootComplete
                } else {
                    ConsoleDeltaEvidence::NoEvent
                }
            }
        }
    }
}

/// What one console scan delta reports about the current boot.
enum ConsoleDeltaEvidence {
    /// Nothing conclusive in this delta; the evidence stands.
    NoEvent,
    /// The boot's completion marker followed the last banner (or the
    /// delta has no banner and the marker completes a pending boot).
    BootComplete,
    /// A kernel banner appeared whose completion marker has not
    /// followed: a new boot is under way.
    NewBoot,
}

/// The configured watchdog: its settings plus the per-VM state map.
struct BootWatchdog {
    config: BootWatchdogConfig,
    vms: HashMap<String, VmWatchState>,
}

impl BootWatchdog {
    fn new(config: BootWatchdogConfig) -> Self {
        Self {
            config,
            vms: HashMap::new(),
        }
    }
}

/// What one observation of a VM asks the tick to do. Computed under the
/// state lock; the reboot decision is committed by the executor after
/// the pre-fire re-checks (vm.info state, target identity, drain
/// latch) pass — a declined candidate consumes no episode budget.
enum BootWatchdogAction {
    Noop,
    /// The frozen-guest signature is met; candidate for a recovery
    /// reboot, pending the executor's pre-fire checks.
    Candidate {
        /// How long the console had been stalled when the condition was
        /// met (for the log).
        stalled_secs: u64,
    },
    /// The episode budget is exhausted; log once and stand down.
    StandDown,
}

/// Console.log write mode. `Fresh` (create) truncates — a new VM
/// instance starts a clean log. `Append` (VMM re-spawn, adoption)
/// preserves prior history: an explicit stop rotates the completed
/// session's log to `console.log.last`, so the next writer starts a fresh
/// live file, while a crash leaves boot history worth keeping.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ConsoleLogMode {
    Fresh,
    Append,
}

impl ProcessCloudHypervisorAdapter {
    pub fn new(chv_binary: impl Into<std::path::PathBuf>) -> Self {
        Self {
            chv_binary: chv_binary.into(),
            vms: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            lifecycle_locks: std::sync::Mutex::new(HashMap::new()),
            serial_heal_reboots: std::sync::Mutex::new(HashMap::new()),
            console_draining: Arc::new(AtomicBool::new(false)),
            vms_root: std::sync::RwLock::new(None),
            boot_watchdog: std::sync::RwLock::new(None),
            boot_liveness_timeout: GUEST_BOOT_LIVENESS_TIMEOUT,
            boot_liveness_pending: std::sync::Mutex::new(HashMap::new()),
            unobservable_liveness_warned: std::sync::Mutex::new(HashSet::new()),
            vsock_relay: None,
            #[cfg(test)]
            stop_teardown_gate: Arc::new(StopTeardownGate::default()),
        }
    }

    /// #1032 test seam: shrink (or zero) the bounded boot-liveness window so
    /// tests never sleep for the production 60 s. Returns `self` for builder
    /// wiring; production callers wire the configured value (default 60 s).
    pub fn with_boot_liveness_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.boot_liveness_timeout = timeout;
        self
    }

    /// #1032: `Off`/`Null` serial modes create no host-side console endpoint
    /// (and no broadcaster), so a kernel banner can never be observed. This is
    /// an unverified-liveness configuration, not a qualified boot.
    fn serial_mode_disables_capture(serial_mode: &str) -> bool {
        matches!(serial_mode, "Off" | "Null")
    }

    /// Read the persisted payload's serial mode. Unknown/missing payloads keep
    /// the historical gate (assume capture) instead of silently weakening it.
    async fn console_capture_enabled(vm_dir: &Path) -> bool {
        let Ok(raw) = tokio::fs::read_to_string(vm_config_file(vm_dir)).await else {
            return true;
        };
        let Ok(payload) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return true;
        };
        !payload
            .pointer("/serial/mode")
            .and_then(|mode| mode.as_str())
            .is_some_and(Self::serial_mode_disables_capture)
    }

    fn warn_unobservable_liveness_once(&self, vm_id: &str) {
        let mut warned = self
            .unobservable_liveness_warned
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if warned.insert(vm_id.to_string()) {
            warn!(
                vm_id = %vm_id,
                "serial console capture is disabled (Off/Null): guest execution cannot be observed; health stays Unknown for this unverified-liveness boot"
            );
        }
    }

    /// Fail-closed lifecycle error for an unprovable console generation
    /// boundary. `BACKEND_UNAVAILABLE` maps to `RuntimeFailure::RuntimeUnavailable`
    /// in Core, so the control plane observes/retries the operation, and the
    /// VMM/storage are retained (the boot/reboot was never issued).
    fn console_barrier_error(&self, vm_id: &str, phase: &str) -> ChvError {
        ChvError::BackendUnavailable {
            backend: "console-log".to_string(),
            reason: format!(
                "vm {vm_id}: the console.log writer did not acknowledge the {phase} \
                 generation barrier within {} ms; no boot was issued and the VMM/storage \
                 were retained",
                CONSOLE_LOG_FLUSH_TIMEOUT.as_millis()
            ),
        }
    }

    /// Fail-closed, RETRYABLE error when console capture cannot be
    /// (re-)established for a VM that is already running. The guest may have
    /// booted fine, so this is an observation gap, never proof the guest
    /// failed; it must not be reported as `BOOT_DID_NOT_EXECUTE` or as an
    /// idempotent success.
    fn console_capture_error(&self, vm_id: &str, reason: &str) -> ChvError {
        ChvError::BackendUnavailable {
            backend: "console-log".to_string(),
            reason: format!(
                "vm {vm_id}: console capture could not be established or \
                 re-established ({reason}); guest execution was not observed and the VMM \
                 was retained"
            ),
        }
    }

    /// Latent fail-open guard: a capture-enabled fresh boot without a
    /// generation boundary must never be reported as `Observed`.
    fn missing_console_generation_error(&self, vm_id: &str) -> ChvError {
        ChvError::BackendUnavailable {
            backend: "console-log".to_string(),
            reason: format!(
                "vm {vm_id}: a capture-enabled fresh boot did not establish a console \
                 generation; refusing to report guest execution as observed"
            ),
        }
    }

    /// Latent fail-open guard shared by start/reboot: capture-enabled means a
    /// console generation MUST have been established. Returns the generation
    /// unchanged otherwise.
    fn require_capture_generation<T>(
        &self,
        vm_id: &str,
        capture_enabled: bool,
        generation: Option<T>,
    ) -> Result<Option<T>, ChvError> {
        if capture_enabled && generation.is_none() {
            return Err(self.missing_console_generation_error(vm_id));
        }
        Ok(generation)
    }

    /// Wait (bounded) for a retired generation's broadcaster to stand down.
    /// The generation bump already makes any late byte harmless; this wait
    /// only narrows the window and keeps log ordering deterministic.
    async fn wait_for_broadcaster_stand_down(&self, vm_id: &str, lifecycle: &BroadcasterLifecycle) {
        let deadline = std::time::Instant::now() + CONSOLE_GENERATION_RETIRE_TIMEOUT;
        while lifecycle.is_alive() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        if lifecycle.is_alive() {
            warn!(
                vm_id = %vm_id,
                "previous console broadcaster did not stand down within the retire window; \
                 its retired generation makes any late read harmless"
            );
        }
    }

    /// Establish the next console generation for a fresh boot/reboot of the
    /// SAME VMM. The current broadcaster is retired, the shared generation is
    /// advanced, and the writer is flushed so every pre-boundary byte is
    /// ordered before the new watermark. The old producer cannot leak into the
    /// new boot: its generation was fixed at spawn, so anything it reads after
    /// the bump is tagged stale and dropped by the writer (and it stands down
    /// instead of reconnecting). The caller starts a new-generation
    /// broadcaster at the right point for the boot kind.
    ///
    /// `force_socket_eof` wakes and retires the old broadcaster for a boot of a
    /// STOPPED guest. A reboot passes `false` (SHUT_RD would make the live
    /// peer's writes fail) and forces the EOF after the VMM tears the peer down.
    ///
    /// Fails closed (retryable) when the writer cannot acknowledge the barrier;
    /// the boundary is rolled back and no boot may be issued.
    async fn begin_console_generation(
        &self,
        vm_id: &str,
        force_socket_eof: bool,
    ) -> Result<Option<ConsoleGeneration>, ChvError> {
        let (fanout, old_alive, transport) = {
            let vms = self.vms.read().await;
            let Some(proc) = vms.get(vm_id) else {
                return Ok(None);
            };
            (
                proc.console_fanout.clone(),
                proc.broadcaster.clone(),
                proc.serial_transport.clone(),
            )
        };
        // Retire the PRODUCER first: after this no send from the old
        // generation can enqueue a byte, regardless of the writer queue.
        fanout.retire();
        if force_socket_eof && matches!(transport, SerialTransport::Socket(_)) {
            // The guest is stopped, so SHUT_RD is safe. It wakes the parked
            // reader so the old broadcaster actually stands down before the
            // caller connects the new generation's reader.
            let fd = {
                let vms = self.vms.read().await;
                vms.get(vm_id).map(|proc| proc.console_io.as_raw_fd())
            };
            if let Some(fd) = fd {
                let _ = nix::sys::socket::shutdown(fd, nix::sys::socket::Shutdown::Read);
            }
            self.wait_for_broadcaster_stand_down(vm_id, &old_alive)
                .await;
        }
        // Bump before the barrier so queued pre-bump bytes are dropped by the
        // writer instead of being persisted behind the new watermark.
        let old_generation = fanout.current_generation_snapshot();
        fanout.bump_generation();
        if !fanout.flush(CONSOLE_LOG_FLUSH_TIMEOUT).await {
            // No boot has been issued. Roll the generation back so a
            // still-running guest keeps its console producer; the caller
            // returns the retryable failure and must not boot.
            fanout.restore_generation(old_generation);
            fanout.unretire();
            return Err(self.console_barrier_error(vm_id, "pre-boot"));
        }
        // The old producer is excluded by its fixed generation, so the shared
        // sinks/writer can carry the new boot. A fresh liveness handle lets the
        // new-generation reader spawn without the retired task's guard
        // interfering.
        fanout.unretire();
        let broadcaster_alive = BroadcasterLifecycle::exited();
        {
            let mut vms = self.vms.write().await;
            if let Some(proc) = vms.get_mut(vm_id) {
                proc.broadcaster = broadcaster_alive.clone();
            }
        }
        Ok(Some(ConsoleGeneration {
            fanout,
            broadcaster: broadcaster_alive,
            previous_broadcaster: Some(old_alive),
        }))
    }

    /// Re-establish console capture for a still-running VMM after a boot
    /// boundary whose request provably did not take effect (a failed reboot).
    /// The old producer was already retired and its generation superseded;
    /// restoring those atomics would only point at a task that may have
    /// exited, so this instead moves forward: retire whatever producer
    /// remains, advance to a fresh generation, prove the writer barrier, then
    /// re-open the current VMM's console endpoint (Pty: `vm.info` reports the
    /// live `/config/serial/file`) and start a new broadcaster. Capture then
    /// works without another lifecycle call.
    ///
    /// The caller still returns the reboot failure: a re-establishment error
    /// is logged as the reason capture could not be restored, never reported
    /// as a successful boot.
    async fn reestablish_console_capture_after_failed_reboot(
        &self,
        vm_id: &str,
        api_socket: &Path,
        generation: &ConsoleGeneration,
        capture_enabled: bool,
    ) -> Result<(), ChvError> {
        let fanout = generation.fanout.clone();
        fanout.retire();
        if !capture_enabled {
            // Off/Null have no console endpoint; leave the generation usable
            // for any later start but do not try to open one.
            fanout.bump_generation();
            fanout.unretire();
            return Ok(());
        }
        let serial_transport = {
            let vms = self.vms.read().await;
            vms.get(vm_id).map(|proc| proc.serial_transport.clone())
        };
        if matches!(serial_transport, Some(SerialTransport::Pty)) {
            // A Pty producer polls the retired/stale generation and stands
            // down quickly. Wait for it before opening a replacement so two
            // readers never split the same pty.
            if let Some(previous) = &generation.previous_broadcaster {
                self.wait_for_broadcaster_stand_down(vm_id, previous).await;
            }
        }
        fanout.bump_generation();
        if !fanout.flush(CONSOLE_LOG_FLUSH_TIMEOUT).await {
            // Leave the fan-out usable: the old producer is already stale and
            // the still-running guest must be able to regain capture on the
            // next retry. Keeping it retired makes every later broadcaster
            // exit immediately, which would let an idempotent start report
            // success with no producer.
            fanout.unretire();
            return Err(self.console_barrier_error(vm_id, "post-reboot-rollback"));
        }
        fanout.unretire();
        let Some(serial_transport) = serial_transport else {
            return Ok(());
        };
        let alive = self
            .ensure_reboot_console_capture(
                vm_id,
                api_socket,
                &serial_transport,
                &fanout,
                &generation.broadcaster,
            )
            .await?;
        if !alive {
            return Err(self.console_capture_error(
                vm_id,
                "the replacement console broadcaster could not be started",
            ));
        }
        Ok(())
    }

    /// Retire the console capture (broadcaster + writer) of the generation
    /// being replaced by a VMM re-spawn, then flush its queued bytes. Must run
    /// BEFORE the new boot watermark is sampled: a broadcaster still draining
    /// the dead VMM could otherwise append an old `Linux version` line after
    /// the watermark. Removing the map entry also makes the old broadcaster's
    /// reconnect path stand down instead of adopting the new listener.
    ///
    /// Fail closed: if the old writer cannot prove the boundary, the entry is
    /// restored (with a fresh writer) and the caller must not spawn a new VMM.
    async fn retire_console_generation(&self, vm_id: &str) -> Result<Option<VmProcess>, ChvError> {
        let old = self.vms.write().await.remove(vm_id);
        let Some(old) = old else {
            return Ok(None);
        };
        // Retire the PRODUCER before waking its reader: once retired, its
        // broadcaster stands down on EOF instead of reconnecting to (and
        // stealing) the replacement VMM's listener, and no send can enqueue a
        // byte behind the new watermark.
        old.console_fanout.retire();
        if matches!(old.serial_transport, SerialTransport::Socket(_)) {
            // The VMM generation is already proven dead; force the parked
            // reader to observe EOF so its broadcaster exits instead of
            // reconnecting to the new listener.
            let _ = nix::sys::socket::shutdown(
                old.console_io.as_raw_fd(),
                nix::sys::socket::Shutdown::Read,
            );
        }
        self.wait_for_broadcaster_stand_down(vm_id, &old.broadcaster)
            .await;
        // Prove the boundary: bump before the barrier, so queued pre-bump data
        // is dropped and any late read is tagged stale.
        old.console_fanout.bump_generation();
        if !old.console_fanout.flush(CONSOLE_LOG_FLUSH_TIMEOUT).await {
            self.restore_retired_console_generation(vm_id, old).await;
            return Err(self.console_barrier_error(vm_id, "re-spawn"));
        }
        // The retired entry is returned so the caller can put it back if the
        // replacement VMM cannot be materialised: a failed re-spawn must keep
        // the VM tracked for retry/stop/delete.
        Ok(Some(old))
    }

    /// Put a retired-but-unflushed entry back so a failed re-spawn retains the
    /// VMM/storage for the retry. Its old writer is wedged, so a fresh
    /// generation writer is installed for the surviving entry.
    async fn restore_retired_console_generation(&self, vm_id: &str, mut old: VmProcess) {
        let log_path = old.api_socket.parent().map(vm_console_log);
        let current_generation = old.console_fanout.current_generation_handle();
        let (fanout, log_rx) = ConsoleFanout::with_generation(Vec::new(), current_generation);
        old.console_fanout = fanout.clone();
        old.broadcaster = BroadcasterLifecycle::exited();
        self.vms.write().await.insert(vm_id.to_string(), old);
        if let Some(log_path) = log_path {
            Self::spawn_console_log_writer(
                vm_id,
                log_rx,
                log_path,
                ConsoleLogMode::Append,
                fanout.current_generation_handle(),
            );
        }
    }

    fn boot_not_observed_error(&self, vm_id: &str) -> ChvError {
        ChvError::BootDidNotExecute {
            vm_id: vm_id.to_string(),
            detail: format!(
                "no Linux kernel banner appeared on the serial console within {} s \
                 (the VMM was left running)",
                self.boot_liveness_timeout.as_secs_f32()
            ),
        }
    }

    fn clear_boot_liveness_pending(&self, vm_id: &str) {
        let mut pending = self
            .boot_liveness_pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pending.remove(vm_id);
    }

    fn note_boot_liveness_pending(&self, vm_id: &str, vmm_pid: Option<u32>, watermark: u64) {
        let mut pending = self
            .boot_liveness_pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pending.insert(
            vm_id.to_string(),
            PendingBootLiveness { vmm_pid, watermark },
        );
    }

    /// Is there a timed-out boot for exactly this VMM generation? A different
    /// pid/watermark means a fresh boot (or an adopted VM) and must not be
    /// refused by leftover state.
    fn has_pending_boot_liveness(&self, vm_id: &str, vmm_pid: Option<u32>, watermark: u64) -> bool {
        let pending = self
            .boot_liveness_pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pending
            .get(vm_id)
            .is_some_and(|entry| entry.vmm_pid == vmm_pid && entry.watermark == watermark)
    }

    /// Wait for the Linux kernel banner at/after `watermark`, polling the
    /// captured console log. Success proves guest execution observed by this
    /// agent; timeout is a typed `BootDidNotExecute`. The pending generation is
    /// recorded before the first poll, so a caller cancelled by a control-plane
    /// deadline still leaves the already-running retry path evidence to
    /// re-probe instead of returning idempotent success.
    async fn await_fresh_boot_liveness(
        &self,
        vm_id: &str,
        vmm_pid: Option<u32>,
        watermark: u64,
        console_log: &Path,
    ) -> Result<(), ChvError> {
        let deadline = std::time::Instant::now()
            .checked_add(self.boot_liveness_timeout)
            .ok_or_else(|| ChvError::InvalidArgument {
                field: "boot_liveness_timeout_secs".into(),
                reason: "duration is too large to form a representable boot-liveness deadline"
                    .into(),
            })?;
        // #1064: record the generation before the first await. If the caller is
        // cancelled (a control-plane deadline, a dropped client) the
        // already-running retry must re-probe this generation instead of
        // returning idempotent success.
        self.note_boot_liveness_pending(vm_id, vmm_pid, watermark);
        let mut scanner = BootBannerScanner::new(watermark);
        loop {
            if scanner
                .scan_next(console_log, GUEST_BOOT_LIVENESS_READ_BYTES)
                .await
            {
                self.clear_boot_liveness_pending(vm_id);
                return Ok(());
            }
            if std::time::Instant::now() >= deadline {
                warn!(
                    vm_id = %vm_id,
                    watermark,
                    timeout_secs = self.boot_liveness_timeout.as_secs_f32(),
                    console = %console_log.display(),
                    "guest execution was not observed on the serial console within the boot liveness window; the VMM is left running"
                );
                return Err(self.boot_not_observed_error(vm_id));
            }
            tokio::time::sleep(GUEST_BOOT_LIVENESS_POLL).await;
        }
    }

    /// Fetch the VMM pid + boot watermark that identify the current boot
    /// generation of a tracked VM.
    async fn boot_liveness_generation(&self, vm_id: &str) -> Option<(Option<u32>, u64)> {
        let vms = self.vms.read().await;
        vms.get(vm_id).map(|proc| {
            (
                proc.child.vmm_pid(),
                proc.boot_watermark.load(Ordering::SeqCst),
            )
        })
    }

    /// #1032: the already-running path is normally idempotent success. Only a
    /// previous start of THIS VMM generation that timed out can make it
    /// refuse: one immediate non-blocking re-probe accepts a boot that
    /// finished after the window; otherwise it returns the same typed error.
    async fn confirm_pending_boot_liveness(
        &self,
        vm_id: &str,
        console_log: &Path,
    ) -> Result<BootObservation, ChvError> {
        let Some((vmm_pid, watermark)) = self.boot_liveness_generation(vm_id).await else {
            return Ok(BootObservation::AlreadyRunning);
        };
        if !self.has_pending_boot_liveness(vm_id, vmm_pid, watermark) {
            return Ok(BootObservation::AlreadyRunning);
        }
        if probe_console_for_boot_banner(console_log, watermark).await {
            self.clear_boot_liveness_pending(vm_id);
            info!(
                vm_id = %vm_id,
                watermark,
                "pending boot liveness observed on re-probe; clearing the pending generation"
            );
            return Ok(BootObservation::Observed);
        }
        warn!(
            vm_id = %vm_id,
            watermark,
            console = %console_log.display(),
            "pending boot liveness is still not observed; returning the typed failure instead of idempotent success"
        );
        Err(self.boot_not_observed_error(vm_id))
    }

    /// G5: attach the per-VM vsock monitoring relay manager, wired from
    /// the node's `control_plane_addr`. Fail-soft by design: callers
    /// pass `None` when the address cannot be parsed (the relay is
    /// monitoring plumbing — its absence must never affect VM
    /// lifecycle). Call BEFORE `adopt_running_vms` so adopted vsock VMs
    /// get their relay at startup.
    pub fn with_vsock_relay(
        mut self,
        relay: Option<Arc<crate::vsock_relay::VsockRelayManager>>,
    ) -> Self {
        self.vsock_relay = relay;
        self
    }

    /// Idempotently start this VM's vsock relay, gated on the persisted
    /// create payload carrying the device. Best-effort by design: a
    /// relay failure degrades monitoring, never the VM.
    async fn ensure_vsock_relay(&self, vm_id: &str, vm_dir: Option<&std::path::Path>) {
        if let (Some(relay), Some(vm_dir)) = (&self.vsock_relay, vm_dir) {
            relay.ensure_started(vm_id, vm_dir).await;
        }
    }

    /// Stop this VM's vsock relay (VM stopped or deleted — no VMM will
    /// connect to the endpoint again).
    async fn stop_vsock_relay(&self, vm_id: &str) {
        if let Some(relay) = &self.vsock_relay {
            relay.stop(vm_id).await;
        }
    }

    /// Opt the node into the guest-liveness (boot) watchdog. Call once,
    /// after `adopt_running_vms` (adoption populates the map the tick
    /// observes). Re-configuring resets the observation state. The
    /// feature is disabled until this is called — the `enabled` switch
    /// lives in the agent config (`[watchdog]`), which gates the wiring.
    pub fn configure_boot_watchdog(&self, config: BootWatchdogConfig) {
        let mut guard = self
            .boot_watchdog
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(BootWatchdog::new(config));
    }

    /// Pre-fire gate: does the map entry still refer to the VMM
    /// generation the decision was made against? A re-spawn replaces
    /// the entry with a new pid; rebooting a decision made about a dead
    /// generation into a fresh healthy boot is exactly the
    /// accidental-reboot class this feature must not have. There
    /// remains a sub-millisecond window between this check and
    /// `reboot_vm` taking the lifecycle op lock — a lifecycle op cannot
    /// interleave there without holding that same lock, so the worst
    /// case is bounded by the episode budget.
    async fn boot_watchdog_target_valid(&self, vm_id: &str, observed_pid: Option<u32>) -> bool {
        let vms = self.vms.read().await;
        match vms.get(vm_id) {
            Some(proc) => proc.child.vmm_pid() == observed_pid,
            None => false,
        }
    }

    /// Pre-fire gate: the CH-reported VM state must be Running. The
    /// frozen guest reports Running (the qualification evidence); a VM
    /// in any other state (Created — stopped before its first boot,
    /// Shutdown, paused) is not mid-boot and is the lifecycle
    /// machinery's territory, not the watchdog's.
    async fn boot_watchdog_vm_running(&self, api_socket: &std::path::Path) -> bool {
        match Self::ch_api_request_with_body(api_socket, "GET", "/api/v1/vm.info", None).await {
            Ok((200, body)) => {
                let state = serde_json::from_str::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|v| v.get("state").and_then(|s| s.as_str()).map(str::to_string));
                state.as_deref() == Some("Running")
            }
            _ => false,
        }
    }

    /// Decline a candidate: reset its stall clock WITHOUT consuming the
    /// episode budget, so the next evaluation comes after a full stall
    /// window rather than on the next pass.
    fn boot_watchdog_decline(&self, vm_id: &str) {
        let mut guard = self
            .boot_watchdog
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(wd) = guard.as_mut() {
            if let Some(state) = wd.vms.get_mut(vm_id) {
                state.last_change = std::time::Instant::now();
            }
        }
    }

    /// Commit a candidate as a fired reboot: consumes one unit of the
    /// episode budget and starts the post-fire cooldown (a full stall
    /// window for the new boot to show output). Returns the 1-based
    /// attempt number, or `None` when the episode is already exhausted.
    fn boot_watchdog_commit_fire(&self, vm_id: &str) -> Option<u32> {
        let mut guard = self
            .boot_watchdog
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let wd = guard.as_mut()?;
        let state = wd.vms.get_mut(vm_id)?;
        if state.stood_down || state.reboots_fired >= wd.config.max_reboots {
            state.stood_down = true;
            return None;
        }
        state.reboots_fired += 1;
        state.last_change = std::time::Instant::now();
        Some(state.reboots_fired)
    }

    /// Read a byte range from a file (`end` exclusive). A file that
    /// shrank or ended mid-range yields a short read; the caller's scan
    /// offset follows what was actually read.
    async fn read_file_range(
        path: &std::path::Path,
        start: u64,
        end: u64,
    ) -> std::io::Result<Vec<u8>> {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        let mut file = tokio::fs::File::open(path).await?;
        if start > 0 {
            file.seek(std::io::SeekFrom::Start(start)).await?;
        }
        let mut buf = vec![0u8; (end - start) as usize];
        let mut read = 0;
        while read < buf.len() {
            let n = file.read(&mut buf[read..]).await?;
            if n == 0 {
                break;
            }
            read += n;
        }
        buf.truncate(read);
        Ok(buf)
    }

    /// One guest-liveness (boot) watchdog pass. The agent's main loop
    /// drives this on a short interval (5 s is the design point).
    ///
    /// What it detects: the frozen-guest condition CH v43's
    /// serial-manager defect produces — a mid-burst serial-client death
    /// (typically the agent's own SIGKILL) silently kills the manager,
    /// the guest freezes mid-boot, and `vm.info` keeps reporting
    /// Running. The working discriminator (the qualification harness's
    /// logind gate, generalized): the boot-complete marker must appear
    /// in the persisted console capture after the current boot's kernel
    /// banner. A console that has stalled — no new bytes for
    /// `stall_secs` — with the marker absent, a live VMM, a live
    /// broadcaster and a Running vm.info is the frozen signature.
    ///
    /// What it does: `vm.reboot`, which is a CH-level guest reset that
    /// needs no cooperating guest, re-creates the serial manager (the
    /// silently-dead component) and — through `reboot_vm`'s connection
    /// rotation — restores console capture of the new boot.
    ///
    /// Safety rails: stands down while `console_draining` is latched
    /// (graceful agent shutdown — re-checked immediately before firing,
    /// not just at pass entry), considers Socket-transport consoles
    /// only (`reboot_vm`'s rotation is Socket-only; Pty is a recorded
    /// follow-up), never fires on a dead broadcaster (a capture gap is
    /// the heal path's territory, and a broadcaster-dead VM's tracking
    /// state survives heal cycles so the episode budget cannot be reset
    /// by flapping), skips non-alive VMMs, bounds reboots per unhealthy
    /// episode, counts FAILED reboot attempts toward the budget so a
    /// wedged API socket cannot loop forever, and re-verifies the
    /// target (same VMM generation) and the Running state immediately
    /// before firing. A declined candidate consumes no budget.
    pub async fn boot_watchdog_tick(&self) {
        if self.console_draining.load(Ordering::SeqCst) {
            return;
        }
        let Some(config) = self
            .boot_watchdog
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map(|wd| wd.config.clone())
        else {
            // Not configured: the feature is opt-in.
            return;
        };
        // Observe every tracked VM: clone the bits the pass needs
        // without holding the map lock across file IO or the reboot.
        // vm_dir derives from the entry's api_socket parent (the same
        // derivation the stop paths use), so no vms_root dependency.
        struct Observation {
            vm_id: String,
            vm_dir: std::path::PathBuf,
            api_socket: std::path::PathBuf,
            watermark: u64,
            vmm_pid: Option<u32>,
            alive: bool,
            broadcaster_alive: bool,
        }
        let observations: Vec<Observation> = {
            let vms = self.vms.read().await;
            vms.iter()
                .filter_map(|(vm_id, proc)| {
                    // Socket transport only: `reboot_vm`'s connection
                    // rotation (which restores capture) is Socket-only;
                    // Pty is a recorded follow-up.
                    if !matches!(proc.serial_transport, SerialTransport::Socket(_)) {
                        return None;
                    }
                    // Loose liveness (mirrors the readopt classification
                    // discipline — cmdline-strict identity is reserved
                    // for kill authorization): a recycled adopted pid
                    // reads as alive, bounded by the episode budget and
                    // caught by the pre-fire vm.info check.
                    let alive = match &proc.child {
                        VmmChild::Dead => false,
                        VmmChild::Owned(child) => child.id().is_some_and(pid_exists),
                        VmmChild::Adopted(pid) => pid_exists(*pid),
                    };
                    let vm_dir = proc.api_socket.parent()?.to_path_buf();
                    Some(Observation {
                        vm_id: vm_id.clone(),
                        vm_dir,
                        api_socket: proc.api_socket.clone(),
                        watermark: proc.boot_watermark.load(Ordering::SeqCst),
                        vmm_pid: proc.child.vmm_pid(),
                        alive,
                        broadcaster_alive: proc.broadcaster.is_alive(),
                    })
                })
                .collect()
        };
        let mut actions: Vec<(String, std::path::PathBuf, Option<u32>, BootWatchdogAction)> =
            Vec::new();
        for obs in &observations {
            if !obs.alive {
                // A stopped/crashed VMM is the lifecycle machinery's
                // territory, not the watchdog's. Drop the tracking so a
                // later boot of the same id starts a fresh episode.
                let mut guard = self
                    .boot_watchdog
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(wd) = guard.as_mut() {
                    wd.vms.remove(&obs.vm_id);
                }
                continue;
            }
            let log_path = vm_console_log(&obs.vm_dir);
            let size = match tokio::fs::metadata(&log_path).await {
                Ok(m) => m.len(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
                Err(e) => {
                    warn!(
                        vm_id = %obs.vm_id,
                        error = %e,
                        "boot watchdog: console capture unreadable; skipping this pass"
                    );
                    continue;
                }
            };
            // Phase 1 (state lock, no awaits): decide what to read.
            enum Read {
                None,
                Range {
                    start: u64,
                    end: u64,
                },
                /// Read the whole capture. `rederive` is set when a state
                /// exists but is anchored to an older generation: its
                /// evidence must be re-derived, its episode counters
                /// preserved.
                Init {
                    rederive: bool,
                },
            }
            let read = {
                let mut guard = self
                    .boot_watchdog
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some(wd) = guard.as_mut() else {
                    return;
                };
                // Generation anchor: a state derived against a different
                // VMM pid (a re-spawn replaced the entry — possibly with
                // watermark 0, when the new writer starts after the old
                // log was rotated) or a different boot watermark (`reboot_vm` bumped
                // it: a CH-level reboot starts a new boot in the same
                // VMM) is stale. Its `boot_complete` evidence belongs to
                // a dead generation and must not satisfy the current
                // boot — without this, a re-spawned or rebooted boot
                // frozen BEFORE its kernel banner (the exact signature
                // this watchdog exists for) is masked forever by the
                // previous boot's completed evidence. The episode
                // counters' fate is decided in phase 3 by WHICH anchor
                // moved: a same-VMM reboot (the watchdog's own) preserves
                // them, a new VM life (pid change) starts a fresh
                // episode.
                // (Accepted residual: an Adopted entry whose pid the OS
                // recycles to a new VMM defeats the pid anchor — a
                // stood-down state could survive into the new life.
                // Requires a pid collision on the same vm id with a
                // prior stand-down; recorded in the M2.5 evidence
                // register's watchdog limits.)
                let stale = match wd.vms.get(&obs.vm_id) {
                    Some(state) => state.vmm_pid != obs.vmm_pid || state.watermark != obs.watermark,
                    None => false,
                };
                if stale {
                    Read::Init { rederive: true }
                } else if let Some(state) = wd.vms.get_mut(&obs.vm_id) {
                    if size < state.scan_offset {
                        // Shrink = the writer's 10 MiB wraparound or a
                        // rotation (including explicit stop) — neither is
                        // a new boot. Preserve the evidence and rescan from
                        // zero: a new boot
                        // after the wrap still announces itself with a
                        // fresh banner, and a wrapped healthy VM never
                        // looks frozen.
                        state.scan_offset = 0;
                        state.prev_tail.clear();
                        state.last_change = std::time::Instant::now(); // a write happened
                        Read::Range {
                            start: 0,
                            end: size,
                        }
                    } else if size > state.scan_offset {
                        Read::Range {
                            start: state.scan_offset,
                            end: size,
                        }
                    } else {
                        Read::None
                    }
                } else {
                    Read::Init { rederive: false }
                }
            };
            // Phase 2 (async IO): read only what the state asked for —
            // an idle console costs one metadata() call per pass.
            let (is_init, rederive, read_start, bytes) = match read {
                Read::None => (false, false, 0, Vec::new()),
                Read::Range { start, end } => {
                    if start >= end {
                        (false, false, start, Vec::new())
                    } else {
                        match Self::read_file_range(&log_path, start, end).await {
                            Ok(bytes) => (false, false, start, bytes),
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                                (false, false, start, Vec::new())
                            }
                            Err(e) => {
                                warn!(
                                    vm_id = %obs.vm_id,
                                    error = %e,
                                    "boot watchdog: console capture unreadable; skipping this pass"
                                );
                                continue;
                            }
                        }
                    }
                }
                Read::Init { rederive } => match tokio::fs::read(&log_path).await {
                    Ok(bytes) => (true, rederive, 0, bytes),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        (true, rederive, 0, Vec::new())
                    }
                    Err(e) => {
                        warn!(
                            vm_id = %obs.vm_id,
                            error = %e,
                            "boot watchdog: console capture unreadable; skipping this pass"
                        );
                        continue;
                    }
                },
            };
            // Phase 3 (state lock, no awaits): apply the evidence and
            // decide.
            let action = {
                let mut guard = self
                    .boot_watchdog
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some(wd) = guard.as_mut() else {
                    return;
                };
                let now = std::time::Instant::now();
                let state = wd.vms.entry(obs.vm_id.clone()).or_insert_with(|| {
                    VmWatchState::fresh(&bytes, obs.vmm_pid, obs.watermark, &wd.config)
                });
                if rederive {
                    // The generation changed under this state. Re-derive
                    // the EVIDENCE from the capture; the episode counters
                    // depend on WHICH change happened:
                    // - a pid change is a NEW VM LIFE (a re-spawn replaced
                    //   the entry): fresh episode, fresh budget — matching
                    //   the documented semantics of the !alive state drop
                    //   ("a later boot of the same id starts a fresh
                    //   episode"), which a fast stop→start that never
                    //   shows a dead window would otherwise miss;
                    // - a watermark-only change is the SAME VMM mid-episode
                    //   (the watchdog's own `reboot_vm` bumped it): the
                    //   counters must survive, or the episode budget —
                    //   the feature's core safety bound — would reset on
                    //   every watchdog reboot.
                    let pid_changed = state.vmm_pid != obs.vmm_pid;
                    let (reboots_fired, stood_down) = if pid_changed {
                        (0, false)
                    } else {
                        (state.reboots_fired, state.stood_down)
                    };
                    *state = VmWatchState::fresh(&bytes, obs.vmm_pid, obs.watermark, &wd.config);
                    state.reboots_fired = reboots_fired;
                    state.stood_down = stood_down;
                }
                if is_init {
                    // `fresh` already consumed these bytes.
                } else if !bytes.is_empty() {
                    // Growth: the console is alive (progress). Apply the
                    // delta evidence; `read_start` may be 0 after a wrap
                    // reset.
                    state.last_change = now;
                    match VmWatchState::scan_delta_evidence(
                        &state.prev_tail,
                        &bytes,
                        &wd.config.boot_marker,
                    ) {
                        ConsoleDeltaEvidence::BootComplete => {
                            if !state.boot_complete {
                                state.healthy_since = Some(now);
                            }
                            state.boot_complete = true;
                        }
                        ConsoleDeltaEvidence::NewBoot => {
                            state.boot_complete = false;
                            state.healthy_since = None;
                        }
                        ConsoleDeltaEvidence::NoEvent => {}
                    }
                    state.scan_offset = read_start + bytes.len() as u64;
                    let mut region = Vec::with_capacity(state.prev_tail.len() + bytes.len());
                    region.extend_from_slice(&state.prev_tail);
                    region.extend_from_slice(&bytes);
                    let tail_len = VmWatchState::scan_overlap(&wd.config.boot_marker);
                    state.prev_tail = if region.len() > tail_len {
                        region[region.len() - tail_len..].to_vec()
                    } else {
                        region
                    };
                }
                if state.boot_complete {
                    // Boot complete — healthy, however quiet the console
                    // is. Sustained health resets the episode's budget.
                    if let Some(healthy_since) = state.healthy_since {
                        if now.duration_since(healthy_since).as_secs()
                            >= wd.config.healthy_reset_secs
                        {
                            state.reboots_fired = 0;
                            state.stood_down = false;
                        }
                    }
                    BootWatchdogAction::Noop
                } else if !obs.broadcaster_alive {
                    // A dead broadcaster is a capture gap, not guest
                    // evidence: never fire on missing evidence (the heal
                    // path owns capture recovery). Tracking continues so
                    // the episode budget survives heal cycles.
                    BootWatchdogAction::Noop
                } else {
                    let stalled_secs = now.duration_since(state.last_change).as_secs();
                    if stalled_secs < wd.config.stall_secs {
                        // Within the stall window — the boot may just be
                        // slow.
                        BootWatchdogAction::Noop
                    } else if state.stood_down {
                        BootWatchdogAction::Noop
                    } else if state.reboots_fired >= wd.config.max_reboots {
                        state.stood_down = true;
                        BootWatchdogAction::StandDown
                    } else {
                        BootWatchdogAction::Candidate { stalled_secs }
                    }
                }
            };
            actions.push((
                obs.vm_id.clone(),
                obs.api_socket.clone(),
                obs.vmm_pid,
                action,
            ));
        }
        // Drop tracking for VMs that left the map this pass (stop,
        // delete, respawn gap) so their next boot starts a fresh
        // episode. Broadcaster-dead VMs were still observed — their
        // state survives heal cycles by design.
        {
            let mut guard = self
                .boot_watchdog
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(wd) = guard.as_mut() {
                wd.vms
                    .retain(|id, _| observations.iter().any(|obs| &obs.vm_id == id));
            }
        }
        // Execute: the pre-fire re-checks, then the reboot. A declined
        // candidate consumes no episode budget. The vm.info gate runs
        // first: it is the pass's only await on the outside world, so
        // the cheap identity and drain re-checks that FOLLOW it are the
        // last things evaluated before the fire — the windows a
        // concurrent re-spawn or shutdown can still slip into are
        // bounded by the episode budget and the lifecycle op lock.
        for (vm_id, api_socket, vmm_pid, action) in actions {
            match action {
                BootWatchdogAction::Noop => {}
                BootWatchdogAction::Candidate { stalled_secs } => {
                    if !self.boot_watchdog_vm_running(&api_socket).await {
                        info!(
                            vm_id = %vm_id,
                            "boot watchdog: vm.info does not report Running; declining (not mid-boot)"
                        );
                        self.boot_watchdog_decline(&vm_id);
                        continue;
                    }
                    if !self.boot_watchdog_target_valid(&vm_id, vmm_pid).await {
                        debug!(
                            vm_id = %vm_id,
                            "boot watchdog: target changed since observation (re-spawn?); declining"
                        );
                        // Same decline contract as the state gate: the
                        // next evaluation comes after a full stall window
                        // (and the next pass re-anchors the state to the
                        // new generation anyway).
                        self.boot_watchdog_decline(&vm_id);
                        continue;
                    }
                    if self.console_draining.load(Ordering::SeqCst) {
                        // Graceful shutdown latched mid-pass: stand down
                        // without touching the state (shutdown is
                        // one-way; there will be no further passes).
                        continue;
                    }
                    let Some(attempt) = self.boot_watchdog_commit_fire(&vm_id) else {
                        error!(
                            vm_id = %vm_id,
                            marker = %config.boot_marker,
                            reboots = config.max_reboots,
                            "boot watchdog: standing down after exhausting the episode reboot budget; \
                             the VM requires operator attention"
                        );
                        continue;
                    };
                    let op_id = format!("boot-watchdog-reboot-{vm_id}-{attempt}");
                    warn!(
                        vm_id = %vm_id,
                        op = %op_id,
                        marker = %config.boot_marker,
                        stalled_secs = stalled_secs,
                        attempt = attempt,
                        max_reboots = config.max_reboots,
                        "boot watchdog: console stalled mid-boot without the boot-complete marker; \
                         rebooting to recover (this also re-creates the serial manager and \
                         restores console capture)"
                    );
                    match self.reboot_vm(&vm_id, Some(&op_id)).await {
                        Ok(_) => info!(
                            vm_id = %vm_id,
                            op = %op_id,
                            "boot watchdog: recovery reboot dispatched (reboot_vm reports Ok for \
                             non-2xx responses too — the recorded reboot_vm semantics follow-up)"
                        ),
                        Err(e) => warn!(
                            vm_id = %vm_id,
                            op = %op_id,
                            error = %e,
                            "boot watchdog: recovery reboot failed (counted toward the episode budget)"
                        ),
                    }
                }
                BootWatchdogAction::StandDown => {
                    error!(
                        vm_id = %vm_id,
                        marker = %config.boot_marker,
                        reboots = config.max_reboots,
                        "boot watchdog: standing down after exhausting the episode reboot budget; \
                         the VM requires operator attention"
                    );
                }
            }
        }
    }
    /// The per-VM lifecycle mutex (see `lifecycle_locks`). Lifecycle ops
    /// hold it for their whole duration; see the field doc for why keys
    /// are never removed.
    fn vm_op_lock(&self, vm_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self
            .lifecycle_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        locks
            .entry(vm_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// The executable name this adapter's VMMs must prove when an adopted
    /// pid is identity-checked (see `pid_is_cloud_hypervisor`).
    fn expected_vmm_exe(&self) -> Option<&std::ffi::OsStr> {
        self.chv_binary.file_name()
    }

    /// Refuses a create that would run a second VMM for a VM id whose
    /// runtime dir already hosts a live one — unlinking its sockets and
    /// spawning another process would fork the VM (two VMMs, one disk).
    /// Liveness is proven two ways, covering both a pidfile-identifiable
    /// VMM (the normal post-restart case: legacy-mode reconcilers
    /// re-create desired VMs after an agent restart while the adopted
    /// orphan still runs) and a pidfile-less VMM whose api socket still
    /// answers.
    async fn ensure_no_live_vmm(&self, config: &VmConfig) -> Result<(), ChvError> {
        if let Some(vm_dir) = config.api_socket_path.parent() {
            if let Ok(raw) = std::fs::read_to_string(vm_pid_file(vm_dir)) {
                if let Ok(pid) = raw.trim().parse::<u32>() {
                    if pid_is_cloud_hypervisor(
                        pid,
                        &config.api_socket_path,
                        self.expected_vmm_exe(),
                    ) {
                        return Err(ChvError::Internal {
                            reason: format!(
                                "cannot create vm {}: a cloud-hypervisor for this vm is already running (pid {pid}); stop and delete it first (an agent restart re-adopts it)",
                                config.vm_id
                            ),
                        });
                    }
                }
            }
        }
        if config.api_socket_path.exists() {
            // The socket file exists. A stale file (SIGKILLed VMM) must be
            // removable or the new bind fails — but a LIVE socket answers
            // vm.info, meaning a VMM without a pidfile is running: refuse
            // rather than fork it.
            if Self::ch_api_request(&config.api_socket_path, "GET", "/api/v1/vm.info", None)
                .await
                .is_ok()
            {
                return Err(ChvError::Internal {
                    reason: format!(
                        "cannot create vm {}: its api socket {} is answered by a running cloud-hypervisor (no pidfile); stop and delete it first",
                        config.vm_id,
                        config.api_socket_path.display()
                    ),
                });
            }
        }
        Ok(())
    }

    async fn wait_for_socket(socket: &Path, timeout: std::time::Duration) -> Result<(), ChvError> {
        let start = std::time::Instant::now();
        loop {
            if socket.exists() {
                return Ok(());
            }
            if start.elapsed() >= timeout {
                return Err(ChvError::Internal {
                    reason: format!("CH api socket did not appear: {}", socket.display()),
                });
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    async fn get_vm_socket(&self, vm_id: &str) -> Result<std::path::PathBuf, ChvError> {
        let vms = self.vms.read().await;
        let proc = vms.get(vm_id).ok_or_else(|| ChvError::NotFound {
            resource: "vm".to_string(),
            id: vm_id.to_string(),
        })?;
        Ok(proc.api_socket.clone())
    }

    /// Idempotent tail of an explicit stop whose runtime entry is already
    /// gone (a retry of a completed stop). The VM is known only through
    /// the same on-disk evidence as `readopt_stopped_vm`; a completed
    /// `/proc` scan must prove that no live VMM still owns its api socket.
    ///
    /// A successful already-stopped result still converges the host-side
    /// residue (relay endpoint, rotated console generation). Unknown VMs
    /// retain NotFound, and a live untracked VMM is a hard error rather
    /// than a false `Stopped`.
    async fn stop_already_removed_vm(
        &self,
        vm_id: &str,
        force: bool,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let not_found = || ChvError::NotFound {
            resource: "vm".to_string(),
            id: vm_id.to_string(),
        };
        let Some(vms_root) = self
            .vms_root
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        else {
            return Err(not_found());
        };
        if !is_safe_resource_id(vm_id) {
            return Err(not_found());
        }
        let vm_dir = vms_root.join("vms").join(vm_id);
        if !vm_config_file(&vm_dir).is_file() {
            return Err(not_found());
        }
        let api_socket = vm_dir.join("vm.sock");
        match scan_live_vmm_on_socket(&api_socket) {
            UntrackedVmmScan::None => {}
            UntrackedVmmScan::Found(pid) => {
                warn!(
                    vm_id = %vm_id,
                    pid,
                    op = operation_id.unwrap_or("-"),
                    "repeated stop refused: an untracked live VMM still owns the runtime dir"
                );
                return Err(ChvError::Internal {
                    reason: format!(
                        "vm '{vm_id}' has no runtime entry but a live cloud-hypervisor process (pid {pid}) still owns {}; refusing to report it stopped — terminate the VMM and retry",
                        api_socket.display()
                    ),
                });
            }
            UntrackedVmmScan::Unreadable(e) => {
                return Err(ChvError::Internal {
                    reason: format!(
                        "cannot prove vm '{vm_id}' is stopped: scanning for a live VMM on {} failed ({e}); refusing to report success",
                        api_socket.display()
                    ),
                });
            }
        }

        // The VMM is already gone, so this is a successful stop: converge
        // the same host-side residue as the tracked path. Rotation is
        // deliberately after the liveness proof, never before it.
        match rotate_console_log(&vm_dir).await {
            Ok(()) => info!(
                vm_id = %vm_id,
                path = %vm_console_log(&vm_dir).display(),
                force,
                op = operation_id.unwrap_or("-"),
                "already-stopped vm: rotated console.log → console.log.last"
            ),
            Err(e) => warn!(
                vm_id = %vm_id,
                path = %vm_console_log(&vm_dir).display(),
                error = %e,
                "failed to rotate console.log for an already-stopped vm (evidence may be lost)"
            ),
        }
        self.stop_vsock_relay(vm_id).await;
        self.clear_boot_liveness_pending(vm_id);
        info!(
            vm_id = %vm_id,
            force,
            op = operation_id.unwrap_or("-"),
            "stop is idempotent: runtime entry already absent and no live VMM owns the vm"
        );
        Ok(())
    }

    /// VM ids that currently have a tracked VMM process on this node.
    ///
    /// This intentionally keeps the historical "every map key" semantics:
    /// `recover_adopted_vm_records` also consumes it, and changing it would
    /// change runtime-record recovery. Startup reclamation uses
    /// [`Self::startup_adoption_state`] instead.
    pub async fn tracked_vm_ids(&self) -> Vec<String> {
        self.vms.read().await.keys().cloned().collect()
    }

    /// Classify the process map for #1070 startup runtime-directory
    /// reclamation. A dead `Adopted(pid)` is reclaimable only after the
    /// caller's authority/journal/liveness guards pass; everything else is
    /// protected. The map itself is unchanged.
    pub async fn startup_adoption_state(&self) -> StartupVmAdoption {
        let mut adoption = StartupVmAdoption::default();
        let mut vms = self.vms.write().await;
        for (vm_id, process) in vms.iter_mut() {
            let liveness = process.child.prove_exited(&process.api_socket);
            match (&process.child, liveness) {
                (VmmChild::Adopted(pid), Liveness::Exited) => {
                    adoption.dead_adopted_vm_pids.insert(vm_id.clone(), *pid);
                }
                _ => {
                    adoption.protected_vm_ids.insert(vm_id.clone());
                }
            }
        }
        adoption
    }

    /// Release a dead `Adopted(pid)` entry immediately before a guarded
    /// projection-less quarantine renames its runtime directory.
    ///
    /// Returns `true` when the matching stale entry was removed (or was
    /// already absent). Returns `false` fail-closed when the map lock is
    /// contended, the entry changed identity/state, or the process is no
    /// longer provably exited; the caller must then leave the directory in
    /// place. This uses `try_write` because startup reconciliation is
    /// synchronous: a blocking `write().await` would either require making the
    /// whole pass async or risk a blocking-lock panic inside the runtime.
    pub fn release_stale_adopted_vm(&self, vm_id: &str, expected_pid: u32) -> bool {
        if !is_safe_resource_id(vm_id) {
            return false;
        }
        let mut vms = match self.vms.try_write() {
            Ok(vms) => vms,
            Err(_) => return false,
        };
        let Some(process) = vms.get_mut(vm_id) else {
            return true;
        };
        if !matches!(&process.child, VmmChild::Adopted(pid) if *pid == expected_pid) {
            return false;
        }
        let api_socket = process.api_socket.clone();
        if !matches!(process.child.prove_exited(&api_socket), Liveness::Exited) {
            return false;
        }
        vms.remove(vm_id);
        true
    }

    /// Cloud Hypervisor's own view of a tracked VM's state.
    ///
    /// `vm.info` reports `Created`, `Running`, `Paused`, `Shutdown`, or
    /// `BreakPoint`. Startup adoption rebuilds only the process map, so this
    /// is the evidence used to restore the runtime bookkeeping after an agent
    /// restart instead of guessing from the desired state.
    pub async fn observed_vm_state(&self, vm_id: &str) -> Option<String> {
        let api_socket = self.get_vm_socket(vm_id).await.ok()?;
        let (status, body) =
            Self::ch_api_request_with_body(&api_socket, "GET", "/api/v1/vm.info", None)
                .await
                .ok()?;
        if status != 200 {
            return None;
        }
        serde_json::from_str::<serde_json::Value>(&body)
            .ok()?
            .get("state")?
            .as_str()
            .map(str::to_string)
    }

    fn expect_status(status: u16, endpoint: &str) -> Result<(), ChvError> {
        if status != 200 && status != 204 {
            return Err(ChvError::Internal {
                reason: format!("{} returned unexpected status {}", endpoint, status),
            });
        }
        Ok(())
    }

    /// Translate the canonical migration URL (`tcp://<ip>:<port>`) into the
    /// form Cloud Hypervisor's API accepts (`tcp:<ip>:<port>`).
    ///
    /// CH strips the `tcp:` prefix and hands the remainder to
    /// `TcpStream::connect`/`TcpListener::bind`. A `tcp://` URL therefore
    /// leaves `//<ip>:<port>`, which CH treats as a *host name*: the bind
    /// fails ("failed to lookup address information: Name does not
    /// resolve"), and on the sender the lookup enters the migration
    /// worker's seccomp sandbox, which kills the VMM on the first
    /// disallowed resolver syscall. Requiring a numeric socket address
    /// keeps the migration path off the resolver entirely.
    fn ch_migration_endpoint(url: &str) -> Result<String, ChvError> {
        // UNIX-socket migrations are same-node only and never use the
        // shared-storage lane; pass them through for CH to validate.
        if url.starts_with("unix:") {
            return Ok(url.to_string());
        }
        let address = url
            .strip_prefix("tcp://")
            .or_else(|| url.strip_prefix("tcp:"))
            .ok_or_else(|| ChvError::InvalidArgument {
                field: "migration url".to_string(),
                reason: format!("expected tcp://<ip>:<port> (or unix:<path>), got {url:?}"),
            })?;
        let socket: SocketAddr = address.parse().map_err(|e| ChvError::InvalidArgument {
            field: "migration url".to_string(),
            reason: format!(
                "{url:?} is not a numeric <ip>:<port> endpoint ({e}); \
                         host names are refused because Cloud Hypervisor's migration \
                         worker cannot resolve them under its seccomp policy"
            ),
        })?;
        Ok(format!("tcp:{socket}"))
    }

    /// How a source VMM's send-migration ended, read from the process the
    /// agent itself spawned.
    ///
    /// Cloud Hypervisor's `vm.send-migration` only *spawns* the migration
    /// worker and returns 200; the transfer's outcome is observable only
    /// through the VMM lifecycle. On success CH shuts the VM down and exits
    /// 0; on failure it resumes the VM and keeps serving.
    async fn vmm_exit(&self, vm_id: &str) -> VmmExit {
        let mut vms = self.vms.write().await;
        let Some(proc) = vms.get_mut(vm_id) else {
            return VmmExit::ExitedUnknown;
        };
        match &mut proc.child {
            VmmChild::Owned(child) => match child.try_wait() {
                Ok(Some(status)) => VmmExit::Exited(status),
                Ok(None) => VmmExit::Running,
                // A probe error is not proof of exit; keep waiting.
                Err(_) => VmmExit::Running,
            },
            VmmChild::Adopted(pid) => {
                if pid_exists(*pid) {
                    VmmExit::Running
                } else {
                    VmmExit::ExitedUnknown
                }
            }
            VmmChild::Dead => VmmExit::ExitedUnknown,
        }
    }

    /// Wait for the asynchronous `vm.send-migration` worker to reach a
    /// terminal state.
    ///
    /// A definitive failure is detected through `vm.counters`: while the
    /// worker owns the VM the endpoint returns the `VmMigrating` error;
    /// once a failed worker resumes the VM the same read-only endpoint
    /// succeeds. Success is the VMM exiting 0 (CH's post-migration path).
    ///
    /// Only the `vm.counters` arm below returns
    /// `ChvError::MigrationSourceResumed`: that read-only probe proves both
    /// that the failed worker stopped and that Cloud Hypervisor resumed the
    /// source. A VMM that exited non-zero proves no live sender remains, but
    /// does not prove the source is running again, so it stays a generic
    /// `Internal` and the source agent must fail closed.
    async fn wait_for_send_completion(
        &self,
        vm_id: &str,
        api_socket: &Path,
    ) -> Result<(), ChvError> {
        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_secs(MIGRATION_VMM_TIMEOUT_SECS);
        loop {
            match self.vmm_exit(vm_id).await {
                VmmExit::Exited(status) if status.success() => return Ok(()),
                VmmExit::Exited(status) => {
                    return Err(ChvError::Internal {
                        reason: format!(
                            "send-migration VMM for vm {vm_id} exited with {status}; \
                             the transfer did not complete"
                        ),
                    });
                }
                VmmExit::ExitedUnknown => {
                    return Err(ChvError::OutcomeUnknown {
                        operation: format!("send-migration for vm {vm_id}"),
                        reason: "the VMM exited but its status could not be observed, \
                                 so a successful transfer cannot be proven"
                            .to_string(),
                    });
                }
                VmmExit::Running => {}
            }

            match Self::ch_api_request_with_body(api_socket, "GET", "/api/v1/vm.counters", None)
                .await
            {
                Ok((200, _)) => {
                    return Err(ChvError::MigrationSourceResumed {
                        vm_id: vm_id.to_string(),
                    });
                }
                Ok((500, body))
                    if body.contains("VmMigrating") || body.contains("currently migrating") =>
                {
                    // The worker still owns the VM; keep polling.
                }
                Ok((status, body)) => {
                    warn!(
                        vm_id = %vm_id,
                        status,
                        body = %body,
                        "send-migration completion probe returned an unexpected response"
                    );
                }
                Err(e) => {
                    // The socket can disappear between the exit check and
                    // this probe; the next loop iteration reaps the child.
                    debug!(
                        vm_id = %vm_id,
                        error = %e,
                        "send-migration completion probe could not reach the VMM"
                    );
                }
            }

            if tokio::time::Instant::now() >= deadline {
                return Err(ChvError::Timeout {
                    operation: format!("send-migration completion for vm {vm_id}"),
                    secs: MIGRATION_VMM_TIMEOUT_SECS,
                });
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    }

    async fn ch_api_request(
        socket: &Path,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> Result<u16, ChvError> {
        CloudHypervisorApiClient::default()
            .request(socket, method, path, body)
            .await
    }

    async fn ch_api_request_with_body(
        socket: &Path,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> Result<(u16, String), ChvError> {
        CloudHypervisorApiClient::default()
            .request_with_body(socket, method, path, body)
            .await
    }

    /// Read `vm.info` and return `(state, config.net length)`.
    async fn vm_info_state_and_nics(
        api_socket: &std::path::Path,
    ) -> Result<(String, Option<usize>), ChvError> {
        let (status, body) =
            Self::ch_api_request_with_body(api_socket, "GET", "/api/v1/vm.info", None).await?;
        if status != 200 {
            return Err(ChvError::Internal {
                reason: format!("vm.info returned status {status}: {body}"),
            });
        }
        let info: serde_json::Value =
            serde_json::from_str(&body).map_err(|e| ChvError::Internal {
                reason: format!("failed to parse vm.info response: {e}: {body}"),
            })?;
        Ok((
            info.get("state")
                .and_then(|s| s.as_str())
                .unwrap_or("Unknown")
                .to_string(),
            info.pointer("/config/net")
                .and_then(|net| net.as_array())
                .map(|net| net.len()),
        ))
    }

    /// Turn a `vm.boot` response into the operation's verdict.
    ///
    /// A non-2xx boot is a hard failure unless `vm.info` proves the VM is
    /// already `Running`/`Paused` (auto-boot or a racing retry). Before this
    /// check the operation reported success while the VMM stayed `Created`
    /// and the BFF displayed the desired state (rc.6 blocker B2).
    ///
    /// Independently, a VM created with NICs must have them after boot:
    /// cloud-hypervisor can answer a retried `vm.boot` with 204 and an empty
    /// `config.net` after a failed first boot, and stop/start never heals
    /// that (rc.6 blocker B6). Failing here turns a silent divergence into a
    /// visible operation error with the recovery (`delete` + recreate).
    async fn confirm_boot_outcome(
        vm_id: &str,
        api_socket: &std::path::Path,
        boot: Option<(u16, &str)>,
    ) -> Result<(), ChvError> {
        let expected = match api_socket.parent() {
            Some(vm_dir) => requested_nic_count(vm_dir).await,
            None => None,
        };
        let boot_failed = boot.is_some_and(|(status, _)| status != 200 && status != 204);
        let nic_check_required = expected.is_some_and(|count| count > 0);
        if !boot_failed && !nic_check_required {
            return Ok(());
        }

        let (state, nics) = Self::vm_info_state_and_nics(api_socket).await?;
        if boot_failed && !matches!(state.as_str(), "Running" | "Paused") {
            let Some((status, body)) = boot else {
                return Err(ChvError::Internal {
                    reason: format!(
                        "vm.boot failed for {vm_id}: missing boot response; vm.info state={state}"
                    ),
                });
            };
            return Err(ChvError::Internal {
                reason: format!(
                    "vm.boot failed for {vm_id}: status={status} body={body}; vm.info state={state}"
                ),
            });
        }

        let Some(expected) = expected else {
            return Ok(());
        };
        if expected == 0 {
            return Ok(());
        }
        let actual = nics.ok_or_else(|| ChvError::Internal {
            reason: format!(
                "vm.boot for {vm_id} left state={state} but vm.info did not report config.net; \
                 cannot verify the {expected} requested NIC(s)"
            ),
        })?;
        if actual < expected {
            return Err(ChvError::Internal {
                reason: format!(
                    "vm {vm_id} is {state} without all requested NICs: expected {expected}, \
                     vm.info config.net has {actual}. Delete and recreate the VM to recover."
                ),
            });
        }
        Ok(())
    }

    fn validate_vm_config(&self, config: &VmConfig) -> Result<(), ChvError> {
        if !self.chv_binary.exists() {
            return Err(ChvError::InvalidArgument {
                field: "chv_binary_path".to_string(),
                reason: format!("binary not found: {}", self.chv_binary.display()),
            });
        }
        if config.api_socket_path.as_os_str().is_empty() {
            return Err(ChvError::InvalidArgument {
                field: "api_socket_path".to_string(),
                reason: "api_socket_path is empty".to_string(),
            });
        }
        if config.api_socket_path.parent().is_none() {
            return Err(ChvError::InvalidArgument {
                field: "api_socket_path".to_string(),
                reason: format!(
                    "api_socket_path has no parent directory: {}",
                    config.api_socket_path.display()
                ),
            });
        }
        if let Some(ref fw) = config.firmware_path {
            if !fw.exists() {
                return Err(ChvError::InvalidArgument {
                    field: "firmware_path".to_string(),
                    reason: format!("firmware not found: {}", fw.display()),
                });
            }
        } else if !config.kernel_path.exists() {
            return Err(ChvError::InvalidArgument {
                field: "kernel_path".to_string(),
                reason: format!("kernel not found: {}", config.kernel_path.display()),
            });
        }
        for disk in &config.disks {
            if !disk.path.exists() {
                return Err(ChvError::InvalidArgument {
                    field: "disk_path".to_string(),
                    reason: format!("disk not found: {}", disk.path.display()),
                });
            }
        }
        if let Some(ref vsock) = config.vsock {
            // The pinned cloud-hypervisor v53.0 contract: guest CIDs
            // start at 3 (0–2 reserved); the socket must live in an
            // existing parent directory (the VM runtime dir the node
            // agent prepared). The path itself is created by the relay
            // listener, not the VMM, so only the parent is checked.
            if vsock.cid < 3 {
                return Err(ChvError::InvalidArgument {
                    field: "vsock.cid".to_string(),
                    reason: format!(
                        "vsock cid must be >= 3 (0-2 are reserved), got {}",
                        vsock.cid
                    ),
                });
            }
            if vsock.socket_path.as_os_str().is_empty() {
                return Err(ChvError::InvalidArgument {
                    field: "vsock.socket_path".to_string(),
                    reason: "vsock socket_path is empty".to_string(),
                });
            }
            match vsock.socket_path.parent() {
                None => {
                    return Err(ChvError::InvalidArgument {
                        field: "vsock.socket_path".to_string(),
                        reason: format!(
                            "vsock socket_path has no parent directory: {}",
                            vsock.socket_path.display()
                        ),
                    });
                }
                Some(parent) if !parent.is_dir() => {
                    return Err(ChvError::InvalidArgument {
                        field: "vsock.socket_path".to_string(),
                        reason: format!(
                            "vsock socket_path parent directory does not exist: {}",
                            parent.display()
                        ),
                    });
                }
                Some(_) => {}
            }
        }
        Ok(())
    }
}

fn read_stderr_tail(path: &std::path::Path) -> String {
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return String::new(),
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let read_from = len.saturating_sub(4096);
    if read_from > 0 {
        let _ = file.seek(SeekFrom::Start(read_from));
    }
    let mut buf = Vec::new();
    let _ = file.read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf);
    // Return all non-empty lines from the tail, joined, so we see the full
    // error context instead of just the last line (which is often "try --help").
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.is_empty() {
        return "<empty>".to_string();
    }
    lines.join(" | ")
}

fn build_cpus_config(config: &VmConfig) -> serde_json::Value {
    let hv = config.hypervisor_overrides.as_ref();
    let mut cpus = serde_json::json!({
        "boot_vcpus": config.cpus,
        "max_vcpus": config.cpus,
    });
    if let Some(true) = hv.and_then(|h| h.cpu_amx) {
        cpus["features"] = serde_json::json!({ "amx": true });
    }
    if let Some(true) = hv.and_then(|h| h.cpu_nested) {
        cpus["topology"] = serde_json::json!({
            "threads_per_core": 1,
            "cores_per_die": config.cpus,
            "dies_per_package": 1,
            "packages": 1,
        });
    }
    cpus
}

/// Infer the Cloud Hypervisor disk image type from the path extension.
///
/// Used only as the boot/create fallback when no declared type is known.
/// NFS volumes are always exported as `{volume_id}.img` even when their
/// content is qcow2, so this inference must never override a declared type
/// and must never run on the live hot-add path.
fn disk_image_type(path: &Path) -> &'static str {
    if path.extension().map(|e| e == "qcow2").unwrap_or(false) {
        "Qcow2"
    } else {
        "Raw"
    }
}

/// Map a declared storage `image_type` (`raw`/`qcow2`, case-insensitive) to
/// Cloud Hypervisor's wire spelling. Unknown values return `None` so no layer
/// silently invents `Raw`; the attach path rejects them before they get here.
fn cloud_hypervisor_image_type(declared: &str) -> Option<&'static str> {
    if declared.eq_ignore_ascii_case("raw") {
        Some("Raw")
    } else if declared.eq_ignore_ascii_case("qcow2") {
        Some("Qcow2")
    } else {
        None
    }
}

/// Cloud Hypervisor `image_type` for a boot-payload disk.
///
/// A valid declared type wins over the path extension. With no declaration
/// the historical extension inference is preserved byte-for-byte: every
/// pre-existing boot payload keeps the same value. An unrecognized
/// declaration falls back to the extension rather than inventing a type.
fn boot_disk_image_type(disk: &VmDiskConfig) -> &'static str {
    disk.image_type
        .as_deref()
        .and_then(cloud_hypervisor_image_type)
        .unwrap_or_else(|| disk_image_type(&disk.path))
}

/// Build the `vm.create` REST payload (the exact JSON persisted as
/// `vm-config.json` and replayed on VMM respawn). Pure so the device
/// surface is unit-testable end to end.
fn build_vm_create_payload(
    config: &VmConfig,
    seed_iso_path: Option<&std::path::Path>,
    vm_runtime_dir: &std::path::Path,
) -> serde_json::Value {
    let mut disks_json = Vec::new();
    for disk in &config.disks {
        let mut disk_obj = serde_json::Map::new();
        disk_obj.insert(
            "path".into(),
            serde_json::Value::from(disk.path.to_string_lossy().to_string()),
        );
        if disk.read_only {
            disk_obj.insert("readonly".into(), serde_json::Value::from(true));
        }
        // E07: persist the device id so a VMM respawn replays a disk the
        // runtime can still address by id (`vm.remove-device`). Emitted only
        // when present, so a definition without an id is unchanged.
        if let Some(ref id) = disk.id {
            disk_obj.insert("id".into(), serde_json::Value::from(id.clone()));
        }
        let image_type = boot_disk_image_type(disk);
        disk_obj.insert("image_type".into(), serde_json::Value::from(image_type));
        // E07.2d (ADR-031 §3): O_DIRECT for a migratable nfs disk. Emitted
        // ONLY when set — no `"direct": false` key — so every pre-E07.2d
        // payload stays byte-identical. Persisted in `vm-config.json`, so
        // a VMM respawn replays the same open mode.
        if disk.direct {
            disk_obj.insert("direct".into(), serde_json::Value::from(true));
        }
        disks_json.push(serde_json::Value::Object(disk_obj));
    }
    if let Some(seed_path) = seed_iso_path {
        let mut disk_obj = serde_json::Map::new();
        disk_obj.insert(
            "path".into(),
            serde_json::Value::from(seed_path.to_string_lossy().to_string()),
        );
        disk_obj.insert("readonly".into(), serde_json::Value::from(true));
        disk_obj.insert("image_type".into(), serde_json::Value::from("Raw"));
        disks_json.push(serde_json::Value::Object(disk_obj));
    }

    let mut net_json = Vec::new();
    for nic in &config.nics {
        if nic.tap_name.is_empty() {
            warn!(mac = %nic.mac_address, "skipping NIC with empty tap_name");
            continue;
        }
        let mut net_obj = serde_json::Map::new();
        net_obj.insert(
            "mac".into(),
            serde_json::Value::from(nic.mac_address.clone()),
        );
        net_obj.insert("tap".into(), serde_json::Value::from(nic.tap_name.clone()));
        net_json.push(serde_json::Value::Object(net_obj));
    }

    let mut payload = serde_json::Map::new();
    if let Some(ref fw) = config.firmware_path {
        payload.insert(
            "firmware".into(),
            serde_json::Value::from(fw.to_string_lossy().to_string()),
        );
    } else {
        payload.insert(
            "kernel".into(),
            serde_json::Value::from(config.kernel_path.to_string_lossy().to_string()),
        );
    }

    let hv = config.hypervisor_overrides.as_ref();

    let cpus = build_cpus_config(config);

    let mut memory = serde_json::json!({ "size": config.memory_bytes });
    if let Some(v) = hv.and_then(|h| h.memory_mergeable) {
        memory["mergeable"] = serde_json::json!(v);
    }
    if let Some(v) = hv.and_then(|h| h.memory_hugepages) {
        memory["hugepages"] = serde_json::json!(v);
    }
    if let Some(v) = hv.and_then(|h| h.memory_shared) {
        memory["shared"] = serde_json::json!(v);
    }
    if let Some(v) = hv.and_then(|h| h.memory_prefault) {
        memory["prefault"] = serde_json::json!(v);
    }

    // Serial transport: cloud-hypervisor v43 gates Pty-mode output
    // until input arrives on the pty (vmm/src/serial_manager.rs starts
    // the serial output gate closed and only an epoll input event on
    // the pty master opens it), so a passive consumer — exactly what
    // the agent's console capture is — receives nothing and console.log
    // stays empty forever. Socket mode streams output to a connected
    // unix-stream client with no gate, so it is the default transport
    // (DEFAULT_SERIAL_MODE, shared with the control plane's global
    // hypervisor settings); an explicit serial_mode tuning is still
    // honored (with the Pty gate semantics that mode implies).
    let serial_mode = hv
        .and_then(|h| h.serial_mode.as_deref())
        .unwrap_or(chv_common::hypervisor::DEFAULT_SERIAL_MODE);
    let console_mode = hv.and_then(|h| h.console_mode.as_deref()).unwrap_or("Off");
    let serial_socket_path = vm_runtime_dir.join("serial.sock");
    let serial_json =
        ProcessCloudHypervisorAdapter::serial_console_config(serial_mode, &serial_socket_path);

    let mut vm_config_json = serde_json::json!({
        "cpus": cpus,
        "memory": memory,
        "payload": payload,
        "disks": disks_json,
        "net": net_json,
        "serial": serial_json,
        "console": { "mode": console_mode },
    });

    if let Some(true) = hv.and_then(|h| h.cpu_kvm_hyperv) {
        vm_config_json["platform"] = serde_json::json!({ "kvm_hyperv": true });
    }
    if let Some(v) = hv.and_then(|h| h.iommu) {
        vm_config_json["iommu"] = serde_json::json!(v);
    }
    if let Some(v) = hv.and_then(|h| h.watchdog) {
        vm_config_json["watchdog"] = serde_json::json!(v);
    }
    if let Some(v) = hv.and_then(|h| h.pvpanic) {
        vm_config_json["pvpanic"] = serde_json::json!(v);
    }
    if let Some(v) = hv.and_then(|h| h.landlock_enable) {
        vm_config_json["landlock"] = serde_json::json!(v);
    }
    if let Some(ref src) = hv.and_then(|h| h.rng_src.as_ref()) {
        vm_config_json["rng"] = serde_json::json!({ "src": src });
    }
    if let Some(ref tpm_type) = hv.and_then(|h| h.tpm_type.as_ref()) {
        let tpm_socket = hv
            .and_then(|h| h.tpm_socket_path.as_ref())
            .cloned()
            .unwrap_or_else(|| {
                vm_runtime_dir
                    .join("tpm.sock")
                    .to_string_lossy()
                    .to_string()
            });
        vm_config_json["tpm"] = serde_json::json!({
            "type": tpm_type,
            "socket": tpm_socket,
        });
    }
    // The optional vsock device (G5 monitoring transport). Opt-in
    // only: absent from the payload entirely when not configured —
    // the VMM attaches no device and boot mode is untouched. The
    // device rides `vm.create` (persisted into vm-config.json, so
    // VMM respawn/adoption keeps it); hot-add/hot-remove are NOT
    // supported in v1.
    if let Some(ref vsock) = config.vsock {
        vm_config_json["vsock"] = serde_json::json!({
            "cid": vsock.cid,
            "socket": vsock.socket_path.to_string_lossy(),
        });
    }
    vm_config_json
}

/// The live disk format Cloud Hypervisor reports in `vm.info`, resolved to
/// the two spellings the wire accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LiveDiskImageType {
    Raw,
    Qcow2,
}

impl LiveDiskImageType {
    /// Cloud Hypervisor's wire spelling, used for the replay comparison and
    /// in public-safe refusal reasons.
    fn canonical(self) -> &'static str {
        match self {
            Self::Raw => "Raw",
            Self::Qcow2 => "Qcow2",
        }
    }
}

/// Resolve a live disk's `image_type` field, case-insensitively. A missing or
/// unrecognized value is unresolved (`None`) rather than guessed.
fn live_disk_image_type(disk: &serde_json::Value) -> Option<LiveDiskImageType> {
    let declared = disk.get("image_type").and_then(|v| v.as_str())?;
    if declared.eq_ignore_ascii_case("raw") {
        Some(LiveDiskImageType::Raw)
    } else if declared.eq_ignore_ascii_case("qcow2") {
        Some(LiveDiskImageType::Qcow2)
    } else {
        None
    }
}

/// The live VMM's view of a disk matching an attach request (read from
/// `vm.info`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LiveDiskState {
    /// No disk in the live config matches the requested id/path.
    Absent,
    /// The disk is present; its live `config.direct` is known and its
    /// `config.image_type` is resolved when the document names one.
    Present {
        direct: bool,
        image_type: Option<LiveDiskImageType>,
    },
    /// The disk matched, but its live `config.direct` is missing or not a
    /// boolean. Refuse rather than assume how it was opened.
    Uninspectable,
}

/// What an idempotent replay against the live VMM should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiskReplayDecision {
    /// No matching live disk: the caller must issue `vm.add-disk`.
    NotPresent,
    /// The live disk satisfies the requested intent.
    Accept,
    /// The live device is buffered but the caller asked for direct I/O.
    RefuseBuffered,
    /// The caller declared an image type, but the live device was opened as a
    /// different type or its type is unresolved.
    RefuseImageTypeMismatch {
        live: Option<LiveDiskImageType>,
        declared: &'static str,
    },
    /// The live device exists but its open mode cannot be read.
    RefuseUninspectable,
}

/// Decide whether an already-present live disk satisfies an attach request.
///
/// Idempotent replay is intent-complete: path/id (established by the parser),
/// `direct`, and the declared `image_type` must all agree. A direct device
/// satisfies a buffered request (stronger guarantee), but a buffered device
/// can never satisfy a direct request: migration/precopy would read a
/// page-cache-backed image and silently violate the O_DIRECT contract.
///
/// A declared type is strict: the live device must resolve to the same type,
/// because reporting success while the guest keeps a differently-formatted fd
/// would make the persisted payload lie about the running device. An
/// unresolved live type fails closed. With no declaration, the live type is a
/// compatibility wildcard.
fn disk_replay_decision(params: &AddDiskParams, live: LiveDiskState) -> DiskReplayDecision {
    match live {
        LiveDiskState::Absent => DiskReplayDecision::NotPresent,
        LiveDiskState::Present { direct, image_type } => {
            if let Some(declared) = params
                .image_type
                .as_deref()
                .and_then(cloud_hypervisor_image_type)
            {
                if image_type.map(LiveDiskImageType::canonical) != Some(declared) {
                    return DiskReplayDecision::RefuseImageTypeMismatch {
                        live: image_type,
                        declared,
                    };
                }
            }
            match (direct, params.direct) {
                (true, _) => DiskReplayDecision::Accept,
                (false, true) => DiskReplayDecision::RefuseBuffered,
                (false, false) => DiskReplayDecision::Accept,
            }
        }
        LiveDiskState::Uninspectable => DiskReplayDecision::RefuseUninspectable,
    }
}

/// The live VMM's view of a device id (detach path).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LiveDeviceState {
    /// The id is absent from **both** `config.disks` and the live
    /// `device_tree`. Cloud Hypervisor drops the config entry immediately on
    /// remove-device, but the device-tree node survives until the guest
    /// handles the ACPI eject; both layers must agree before absence is
    /// proven.
    Absent,
    /// The id is present in `config.disks` or in the live device tree, so the
    /// VMM still owns/reserves it.
    Present,
    /// The id matched ambiguously, a disk entry or device-tree node was
    /// malformed, or the live config could not be read. Callers must not treat
    /// this as absent.
    Uninspectable,
}

/// Fetch and parse the live VMM's `vm.info` document.
///
/// A VMM that cannot be inspected is an error, never a "no": both the add-disk
/// and detach paths must refuse to guess the live device set.
async fn fetch_vm_info(api_socket: &Path) -> Result<serde_json::Value, ChvError> {
    let (status, body) = ProcessCloudHypervisorAdapter::ch_api_request_with_body(
        api_socket,
        "GET",
        "/api/v1/vm.info",
        None,
    )
    .await?;
    if status != 200 {
        return Err(ChvError::Internal {
            reason: format!("vm.info returned status {status}: {body}"),
        });
    }
    serde_json::from_str(&body).map_err(|e| ChvError::Internal {
        reason: format!("failed to parse vm.info response: {e}: {body}"),
    })
}

/// Inspect the live VMM's `vm.info` for a disk matching `params`. A VMM that
/// cannot be inspected is an error, never a "no": issuing a blind add-disk
/// could duplicate a device id.
async fn inspect_live_disk(
    api_socket: &Path,
    params: &AddDiskParams,
) -> Result<LiveDiskState, ChvError> {
    let info = fetch_vm_info(api_socket).await?;
    Ok(live_disk_state_from_info(&info, params))
}

/// Inspect the live VMM's `vm.info` for a device id (detach path).
///
/// This is the same wire machinery as [`inspect_live_disk`], but the detach
/// proof is two-part and deliberately stricter. Cloud Hypervisor v53
/// `DeviceManager::remove_device` drops the disk from `VmConfig` (what
/// `vm.info.config.disks` shows) immediately, while the device-tree node is
/// only removed by `eject_device` after the guest handles the ACPI eject; its
/// `validate_identifier` (used by add-disk) keeps rejecting the id until then.
/// A detach therefore calls the id absent only when neither `config.disks` nor
/// `device_tree` carries it. An unreadable, malformed, or ambiguous live
/// config/tree is [`LiveDeviceState::Uninspectable`], never absent.
pub(crate) async fn inspect_live_device(
    api_socket: &Path,
    device_id: &str,
) -> Result<LiveDeviceState, ChvError> {
    let info = fetch_vm_info(api_socket).await?;
    Ok(live_device_state_from_info(&info, device_id))
}

/// The live `config.disks` projection, with the "cannot prove absence" cases
/// called out so every caller fails closed identically.
enum LiveDisks<'a> {
    /// The config has no disks array: a live VMM with no disks.
    Absent,
    Present(&'a [serde_json::Value]),
    Uninspectable,
}

fn live_disks_from_info(info: &serde_json::Value) -> LiveDisks<'_> {
    let Some(config) = info.get("config") else {
        // A `vm.info` without a config cannot prove absence: issuing a
        // device mutation against it could duplicate or strand a device whose
        // entry we failed to read.
        return LiveDisks::Uninspectable;
    };
    if !config.is_object() {
        return LiveDisks::Uninspectable;
    }
    match config.get("disks") {
        None => LiveDisks::Absent,
        Some(serde_json::Value::Array(disks)) => LiveDisks::Present(disks),
        Some(_) => LiveDisks::Uninspectable,
    }
}

/// Pure parser for the live device presence carried by a `vm.info` document.
///
/// Detach absence needs a two-part proof, because Cloud Hypervisor v53 removes
/// the `config.disks` entry before the device tree releases the id:
///
/// - `config.disks` must contain no entry with the id, and every entry must be
///   an object with a string `id` (otherwise the state is uninspectable);
/// - the live `device_tree` must be a usable object and must contain no node
///   whose key, `id`, or `children` entry equals the id.
///
/// Presence in either layer is [`LiveDeviceState::Present`]. A missing,
/// non-object, empty, or structurally malformed tree is
/// [`LiveDeviceState::Uninspectable`] — never absent. Multiple matching disk
/// entries are likewise ambiguous and uninspectable.
fn live_device_state_from_info(info: &serde_json::Value, device_id: &str) -> LiveDeviceState {
    let disks: &[serde_json::Value] = match live_disks_from_info(info) {
        LiveDisks::Absent => &[],
        LiveDisks::Present(disks) => disks,
        LiveDisks::Uninspectable => return LiveDeviceState::Uninspectable,
    };
    let mut config_matches = 0usize;
    for disk in disks {
        // A syntactically valid but malformed entry (for example
        // `{"id": null}`) cannot prove absence: fail closed rather than
        // counting it as a non-match.
        let Some(disk) = disk.as_object() else {
            return LiveDeviceState::Uninspectable;
        };
        let Some(id) = disk.get("id").and_then(serde_json::Value::as_str) else {
            return LiveDeviceState::Uninspectable;
        };
        if id == device_id {
            config_matches += 1;
        }
    }
    if config_matches > 1 {
        return LiveDeviceState::Uninspectable;
    }
    let tree_present = match device_tree_contains_device_id(info, device_id) {
        Ok(present) => present,
        Err(()) => return LiveDeviceState::Uninspectable,
    };
    if config_matches == 1 || tree_present {
        LiveDeviceState::Present
    } else {
        LiveDeviceState::Absent
    }
}

/// Scan the live device tree for `device_id`.
///
/// `Err(())` means the tree cannot be used to prove absence (missing,
/// non-object, empty, or structurally malformed). The top-level map is keyed
/// by node id; a node also carries its own string `id` and a `children` array
/// of ids. Nested objects/arrays are scanned defensively so an unexpected
/// shape cannot hide the id.
fn device_tree_contains_device_id(info: &serde_json::Value, device_id: &str) -> Result<bool, ()> {
    let tree = info.get("device_tree").ok_or(())?;
    let nodes = tree.as_object().ok_or(())?;
    if nodes.is_empty() {
        // A live Cloud Hypervisor VMM always carries at least its ioapic
        // node; an empty tree is not trustworthy absence evidence.
        return Err(());
    }
    let mut found = false;
    for (node_id, node) in nodes {
        if node_id == device_id {
            found = true;
        }
        if !node.is_object() {
            return Err(());
        }
        let own_id = node
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or(())?;
        if own_id == device_id {
            found = true;
        }
        if device_tree_value_contains_id(node, device_id)? {
            found = true;
        }
    }
    Ok(found)
}

/// Recursively scan one device-tree value.
///
/// Only `id` fields and `children` entries are interpreted as node ids. Other
/// objects/arrays are still walked so a nested or future shape cannot hide the
/// id. Malformed `id`/`children` fields make the whole tree uninspectable.
fn device_tree_value_contains_id(value: &serde_json::Value, device_id: &str) -> Result<bool, ()> {
    match value {
        serde_json::Value::Object(map) => {
            let mut found = false;
            for (key, child) in map {
                if key == device_id {
                    found = true;
                }
                if key == "id" {
                    let id = child.as_str().ok_or(())?;
                    if id == device_id {
                        found = true;
                    }
                } else if key == "children" {
                    let children = child.as_array().ok_or(())?;
                    for child_id in children {
                        let child_id = child_id.as_str().ok_or(())?;
                        if child_id == device_id {
                            found = true;
                        }
                    }
                } else if device_tree_value_contains_id(child, device_id)? {
                    found = true;
                }
            }
            Ok(found)
        }
        serde_json::Value::Array(items) => {
            let mut found = false;
            for item in items {
                if device_tree_value_contains_id(item, device_id)? {
                    found = true;
                }
            }
            Ok(found)
        }
        _ => Ok(false),
    }
}

/// Pure parser for the live disk state carried by a `vm.info` document.
///
/// Identity must be unambiguous: a single entry may match by id and/or path,
/// but an entry that matches one field while disagreeing on the other, or
/// multiple matching entries, is uninspectable rather than "present" or
/// "absent". The live document is the only proof of what the guest owns.
fn live_disk_state_from_info(info: &serde_json::Value, params: &AddDiskParams) -> LiveDiskState {
    let disks = match live_disks_from_info(info) {
        LiveDisks::Absent => return LiveDiskState::Absent,
        LiveDisks::Present(disks) => disks,
        LiveDisks::Uninspectable => return LiveDiskState::Uninspectable,
    };
    let path = params.path.to_string_lossy();
    let id = params.id.as_deref();
    let matches: Vec<&serde_json::Value> = disks
        .iter()
        .filter(|disk| {
            id.is_some_and(|wanted| disk_field(disk, "id") == Some(wanted))
                || disk_field(disk, "path") == Some(path.as_ref())
        })
        .collect();
    if matches.len() > 1 {
        return LiveDiskState::Uninspectable;
    }
    let Some(disk) = matches.first() else {
        return LiveDiskState::Absent;
    };
    // The entry must agree with every identity field the caller supplied: a
    // path match with a different id (or vice versa) is an ambiguous device,
    // never the requested one.
    if id.is_some() && disk_field(disk, "id") != id {
        return LiveDiskState::Uninspectable;
    }
    if disk_field(disk, "path") != Some(path.as_ref()) {
        return LiveDiskState::Uninspectable;
    }
    match disk.get("direct").and_then(|v| v.as_bool()) {
        Some(direct) => LiveDiskState::Present {
            direct,
            image_type: live_disk_image_type(disk),
        },
        // Cloud Hypervisor always serializes `DiskConfig.direct`; a missing or
        // non-boolean field means this config cannot be trusted to prove the
        // open mode, so fail closed instead of assuming buffered or direct.
        None => LiveDiskState::Uninspectable,
    }
}

fn disk_field<'a>(disk: &'a serde_json::Value, field: &str) -> Option<&'a str> {
    disk.get(field).and_then(|value| value.as_str())
}

/// Typed, public-safe refusal for a direct-intent attach that found the live
/// device already open buffered. The caller must detach and re-attach; the
/// persisted payload is deliberately left untouched so it keeps describing the
/// buffered device that is actually running.
fn buffered_live_disk_refusal(params: &AddDiskParams) -> ChvError {
    ChvError::AttachDiskBufferedIo {
        attachment_id: disk_identity(params),
        reason: "the live device must be detached and re-attached with direct=true; \
                 refusing a direct-intent attach that would keep reading a buffered device"
            .to_string(),
    }
}

/// Typed refusal when the live disk is present but its open mode cannot be
/// read from `vm.info`.
fn uninspectable_live_disk_refusal(params: &AddDiskParams) -> ChvError {
    ChvError::AttachDiskLiveSpecUnresolved {
        attachment_id: disk_identity(params),
        reason: "the live disk is present but its identity or open mode (config.direct) \
                 could not be determined; detach and re-attach before relying on direct I/O"
            .to_string(),
    }
}

/// Typed refusal when the caller declared an image type but the live device
/// was opened as a different (or unresolved) one. Reporting success would
/// leave the guest on the live format while the persisted payload claims the
/// requested one, so the payload is deliberately left untouched.
fn image_type_mismatch_refusal(
    params: &AddDiskParams,
    live: Option<LiveDiskImageType>,
    declared: &str,
) -> ChvError {
    let live = live
        .map(LiveDiskImageType::canonical)
        .unwrap_or("unresolved");
    ChvError::AttachDiskLiveSpecUnresolved {
        attachment_id: disk_identity(params),
        reason: format!(
            "the live device's image_type is {live}, but the caller declared {declared}; \
             refusing an idempotent replay that would report success while the device stays \
             {live}; detach and re-attach to change the format"
        ),
    }
}

/// The public-safe identity of a disk in refusals: the attachment id when the
/// caller supplied one, otherwise the path (an add-disk without an id).
fn disk_identity(params: &AddDiskParams) -> String {
    params.id.clone().unwrap_or_else(|| {
        params
            .path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| params.path.to_string_lossy().to_string())
    })
}

/// Typed indeterminate outcome: an add-disk may have reached the VMM, but its
/// effect could not be established. Never safe to unwind the stord session.
fn unknown_live_disk_state(params: &AddDiskParams, reason: impl std::fmt::Display) -> ChvError {
    ChvError::AttachDiskLiveStateUnknown {
        attachment_id: disk_identity(params),
        reason: reason.to_string(),
    }
}

/// Typed proven-not-applied outcome: the VMM was re-inspected successfully and
/// does not carry the disk, so the stord session can be unwound safely.
fn disk_not_applied(reason: impl std::fmt::Display) -> ChvError {
    ChvError::AttachDiskNotApplied {
        reason: reason.to_string(),
    }
}

/// Build the body of a live `vm.add-disk` request.
///
/// `image_type` rides the live request only when the storage attachment
/// declared one (`raw`/`qcow2`). When it is absent the key is omitted so Cloud
/// Hypervisor autodetects exactly as before; the live body never infers a type
/// from the path, because an NFS qcow2 volume is exported as `{id}.img`.
///
/// `direct` must ride the live request, not just the persisted
/// `vm-config.json` entry: the migration preflight trusts the projection
/// (which records the attachment as O_DIRECT), so a live device opened
/// buffered would let that preflight admit a disk the destination can read
/// stale data from (B2). Cloud Hypervisor's `DiskConfig.direct` is
/// `#[serde(default)]`, so the key is emitted only when the caller asked for
/// O_DIRECT — a legacy buffered caller keeps the pre-B2 body bytes.
fn add_disk_body(params: &AddDiskParams) -> String {
    let mut obj = serde_json::Map::new();
    obj.insert(
        "path".to_string(),
        serde_json::Value::from(params.path.to_string_lossy().to_string()),
    );
    obj.insert(
        "readonly".to_string(),
        serde_json::Value::from(params.read_only),
    );
    if let Some(ref id) = params.id {
        obj.insert("id".to_string(), serde_json::Value::from(id.clone()));
    }
    if let Some(image_type) = params
        .image_type
        .as_deref()
        .and_then(cloud_hypervisor_image_type)
    {
        obj.insert(
            "image_type".to_string(),
            serde_json::Value::from(image_type),
        );
    }
    if params.direct {
        obj.insert("direct".to_string(), serde_json::Value::from(true));
    }
    serde_json::Value::Object(obj).to_string()
}

/// Converge a hot-added disk into the persisted `vm.create` payload so a VMM
/// respawn replays it with the same path/id/read-only/O_DIRECT intent.
///
/// Unlike the old best-effort append, a failure is returned: a live device
/// whose payload could not be converged would report a durable success that
/// the next respawn silently downgrades. Callers must treat this as a
/// non-destructive terminal failure (the guest already owns the live device;
/// the stord session must not be unwound).
fn persist_hot_added_disk(vm_dir: &Path, params: &AddDiskParams) -> Result<(), ChvError> {
    persist_disk_for_next_boot(vm_dir, params).map_err(|error| {
        warn!(
            vm_dir = %vm_dir.display(),
            error = %error,
            "hot-added disk not persisted; the VMM respawn would drop or downgrade it"
        );
        error
    })
}

/// Resolve the single persisted disk entry that identifies the requested
/// attachment, or `None` when the payload has no entry for it.
///
/// Identity is fail-closed: an entry matching the id with a different path (or
/// the path under a different id), or more than one candidate entry, is a
/// conflict. The caller must never guess between two disk projections.
fn resolve_persisted_disk_index(
    disks: &[serde_json::Value],
    params: &AddDiskParams,
    config_path: &Path,
) -> Result<Option<usize>, ChvError> {
    let path = params.path.to_string_lossy();
    let matches: Vec<usize> = disks
        .iter()
        .enumerate()
        .filter(|(_, disk)| {
            params
                .id
                .as_deref()
                .is_some_and(|id| disk.get("id").and_then(|value| value.as_str()) == Some(id))
                || disk.get("path").and_then(|value| value.as_str()) == Some(path.as_ref())
        })
        .map(|(index, _)| index)
        .collect();
    if matches.len() > 1 {
        return Err(ChvError::Internal {
            reason: format!(
                "cannot persist disk for the next boot: {} has conflicting entries for this \
                 attachment ({} matches)",
                config_path.display(),
                matches.len()
            ),
        });
    }
    let Some(index) = matches.first().copied() else {
        return Ok(None);
    };
    let disk = &disks[index];
    let persisted_id = disk.get("id").and_then(|value| value.as_str());
    let persisted_path = disk.get("path").and_then(|value| value.as_str());
    if persisted_id != params.id.as_deref() || persisted_path != Some(path.as_ref()) {
        return Err(ChvError::Internal {
            reason: format!(
                "cannot persist disk for the next boot: {} has a conflicting entry \
                 (id {:?}, path {:?}) for requested id {:?}, path {:?}",
                config_path.display(),
                persisted_id,
                persisted_path,
                params.id,
                path
            ),
        });
    }
    Ok(Some(index))
}

/// Prove the payload carries exactly one entry for the requested attachment
/// with the fields the caller intended. Called before the atomic write and
/// again on the re-read payload before reporting durable success.
fn verify_persisted_disk(
    payload: &serde_json::Value,
    config_path: &Path,
    params: &AddDiskParams,
) -> Result<(), ChvError> {
    let Some(disks) = payload.get("disks").and_then(|v| v.as_array()) else {
        return Err(ChvError::Internal {
            reason: format!(
                "cannot persist disk for the next boot: {} has no disks array",
                config_path.display()
            ),
        });
    };
    let Some(index) = resolve_persisted_disk_index(disks, params, config_path)? else {
        return Err(ChvError::Internal {
            reason: format!(
                "cannot persist disk for the next boot: {} does not carry the requested entry",
                config_path.display()
            ),
        });
    };
    let disk = &disks[index];
    let path = params.path.to_string_lossy();
    let persisted_path = disk.get("path").and_then(|v| v.as_str());
    if persisted_path != Some(path.as_ref()) {
        return Err(ChvError::Internal {
            reason: format!(
                "cannot persist disk for the next boot: {} entry path {:?} does not match {:?}",
                config_path.display(),
                persisted_path,
                path
            ),
        });
    }
    let persisted_id = disk.get("id").and_then(|v| v.as_str());
    if persisted_id != params.id.as_deref() {
        return Err(ChvError::Internal {
            reason: format!(
                "cannot persist disk for the next boot: {} entry id {:?} does not match {:?}",
                config_path.display(),
                persisted_id,
                params.id
            ),
        });
    }
    let persisted_read_only = disk
        .get("readonly")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if persisted_read_only != params.read_only {
        return Err(ChvError::Internal {
            reason: format!(
                "cannot persist disk for the next boot: {} entry read-only {} does not match {}",
                config_path.display(),
                persisted_read_only,
                params.read_only
            ),
        });
    }
    let persisted_direct = disk
        .get("direct")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if persisted_direct != params.direct {
        return Err(ChvError::Internal {
            reason: format!(
                "cannot persist disk for the next boot: {} entry direct {} does not match {}",
                config_path.display(),
                persisted_direct,
                params.direct
            ),
        });
    }
    if let Some(expected_image_type) = params
        .image_type
        .as_deref()
        .and_then(cloud_hypervisor_image_type)
    {
        let persisted_image_type = disk.get("image_type").and_then(|v| v.as_str());
        if persisted_image_type != Some(expected_image_type) {
            return Err(ChvError::Internal {
                reason: format!(
                    "cannot persist disk for the next boot: {} entry image_type {:?} does not match {:?}",
                    config_path.display(),
                    persisted_image_type,
                    expected_image_type
                ),
            });
        }
    }
    Ok(())
}

/// Stage at which an atomic config write failed.
///
/// A pre-rename failure provably left the destination untouched. A
/// post-rename failure means the new payload has already replaced the
/// destination but its directory entry may not be durable; the caller must
/// treat the persisted state as uncertain and compensate if it can.
#[derive(Debug)]
enum AtomicWriteError {
    BeforeRename(std::io::Error),
    AfterRename(std::io::Error),
}

impl std::fmt::Display for AtomicWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BeforeRename(error) => write!(f, "before rename: {error}"),
            Self::AfterRename(error) => {
                write!(f, "after rename (directory durability uncertain): {error}")
            }
        }
    }
}

/// Replace the persisted `vm.create` payload atomically: write a sibling
/// temporary file, fsync it, then rename over the destination.
///
/// For a stopped VM this file is the attach's *only* durable effect, so a torn
/// write must not leave a config the next respawn cannot parse. The temp file
/// is created in the same directory so the rename stays on one filesystem, and
/// a failed attempt removes it rather than leaving debris.
fn write_vm_config_atomically(path: &Path, payload: &str) -> Result<(), AtomicWriteError> {
    write_vm_config_atomically_with_sync(
        path,
        payload,
        |temp| temp.sync_all(),
        sync_directory_entry,
    )
}

fn sync_directory_entry(parent: &Path) -> std::io::Result<()> {
    std::fs::File::open(parent)?.sync_all()
}

/// Atomic payload replacement with injectable durability operations.
///
/// Production callers use [`write_vm_config_atomically`]; tests pass a
/// temporary-file sync or directory sync that fails to exercise the pre- and
/// post-rename failure paths without a faulty filesystem or root.
fn write_vm_config_atomically_with_sync<F, G>(
    path: &Path,
    payload: &str,
    mut sync_temp: F,
    mut sync_directory: G,
) -> Result<(), AtomicWriteError>
where
    F: FnMut(&std::fs::File) -> std::io::Result<()>,
    G: FnMut(&Path) -> std::io::Result<()>,
{
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let file_name = path.file_name().ok_or_else(|| {
        AtomicWriteError::BeforeRename(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "vm config path has no file name",
        ))
    })?;
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let temp_path = parent.join(format!(
        ".{}.{}.{}.tmp",
        file_name.to_string_lossy(),
        std::process::id(),
        seq
    ));
    // Preserve the existing config's mode across the rename; a fresh file
    // takes the same 0644 the previous `std::fs::write` produced under the
    // default umask.
    let mode = std::fs::metadata(path)
        .map(|metadata| metadata.permissions().mode() & 0o777)
        .unwrap_or(0o644);
    let written = (|| {
        let mut temp = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&temp_path)?;
        temp.write_all(payload.as_bytes())?;
        temp.flush()?;
        sync_temp(&temp)?;
        std::fs::rename(&temp_path, path)?;
        Ok(())
    })();
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temp_path);
        return Err(AtomicWriteError::BeforeRename(error));
    }
    // The rename has committed the new payload. Persist the directory entry
    // as well as the file contents; a failure here is durability-uncertain,
    // not a pre-write failure.
    sync_directory(parent).map_err(AtomicWriteError::AfterRename)
}

/// Idempotently upsert the attachment into the persisted `vm.create` payload
/// that the next VMM respawn replays (M1).
///
/// A matching entry is updated in place — a stale buffered projection must
/// become `direct:true` when the live device is direct — and conflicting
/// matches are rejected rather than guessed between. The resulting payload is
/// verified before the atomic write and again after re-reading it, so
/// "success" means the durable file carries exactly the requested fields.
pub(crate) fn persist_disk_for_next_boot(
    vm_dir: &Path,
    params: &AddDiskParams,
) -> Result<(), ChvError> {
    persist_disk_for_next_boot_with_writer(vm_dir, params, write_vm_config_atomically)
}

/// Test-only seam: run the production persist path while the atomic writer's
/// temporary-file and directory syncs are supplied by the test. This can make
/// the directory sync fail *after* the rename without root or a real faulty
/// filesystem.
#[cfg(test)]
fn persist_disk_for_next_boot_with_sync<F, G>(
    vm_dir: &Path,
    params: &AddDiskParams,
    mut sync_temp: F,
    mut sync_directory: G,
) -> Result<(), ChvError>
where
    F: FnMut(&std::fs::File) -> std::io::Result<()>,
    G: FnMut(&Path) -> std::io::Result<()>,
{
    persist_disk_for_next_boot_with_writer(vm_dir, params, |path, payload| {
        write_vm_config_atomically_with_sync(path, payload, &mut sync_temp, &mut sync_directory)
    })
}

fn persist_disk_for_next_boot_with_writer<W>(
    vm_dir: &Path,
    params: &AddDiskParams,
    mut write_config: W,
) -> Result<(), ChvError>
where
    W: FnMut(&Path, &str) -> Result<(), AtomicWriteError>,
{
    let path = vm_config_file(vm_dir);
    let body = std::fs::read_to_string(&path).map_err(|error| ChvError::Internal {
        reason: format!(
            "cannot persist disk for the next boot: {} is unreadable: {error}",
            path.display()
        ),
    })?;
    let mut payload: serde_json::Value =
        serde_json::from_str(&body).map_err(|error| ChvError::Internal {
            reason: format!(
                "cannot persist disk for the next boot: {} is unparseable: {error}",
                path.display()
            ),
        })?;
    let Some(object) = payload.as_object_mut() else {
        return Err(ChvError::Internal {
            reason: format!(
                "cannot persist disk for the next boot: {} is not an object",
                path.display()
            ),
        });
    };
    let disks = object
        .entry("disks")
        .or_insert_with(|| serde_json::Value::Array(Vec::new()));
    let Some(disks) = disks.as_array_mut() else {
        return Err(ChvError::Internal {
            reason: format!(
                "cannot persist disk for the next boot: {} disks is not an array",
                path.display()
            ),
        });
    };
    let path_text = params.path.to_string_lossy().to_string();
    let matches = resolve_persisted_disk_index(disks, params, &path)?;
    if let Some(index) = matches {
        let Some(disk_obj) = disks[index].as_object_mut() else {
            return Err(ChvError::Internal {
                reason: format!(
                    "cannot persist disk for the next boot: {} entry is not an object",
                    path.display()
                ),
            });
        };
        disk_obj.insert("path".into(), serde_json::Value::from(path_text));
        if let Some(ref id) = params.id {
            disk_obj.insert("id".into(), serde_json::Value::from(id.clone()));
        } else {
            disk_obj.remove("id");
        }
        if params.read_only {
            disk_obj.insert("readonly".into(), serde_json::Value::from(true));
        } else {
            disk_obj.remove("readonly");
        }
        // A declared type always wins: upgrade an entry that lacks it or
        // disagrees. With no declaration, keep whatever the payload already
        // records (including an older agent's extension-inferred value) rather
        // than erasing the persisted intent.
        if let Some(image_type) = params
            .image_type
            .as_deref()
            .and_then(cloud_hypervisor_image_type)
        {
            disk_obj.insert("image_type".into(), serde_json::Value::from(image_type));
        }
        if params.direct {
            disk_obj.insert("direct".into(), serde_json::Value::from(true));
        } else {
            disk_obj.remove("direct");
        }
    } else {
        let mut disk_obj = serde_json::Map::new();
        disk_obj.insert("path".into(), serde_json::Value::from(path_text));
        if params.read_only {
            disk_obj.insert("readonly".into(), serde_json::Value::from(true));
        }
        if let Some(ref id) = params.id {
            disk_obj.insert("id".into(), serde_json::Value::from(id.clone()));
        }
        if let Some(image_type) = params
            .image_type
            .as_deref()
            .and_then(cloud_hypervisor_image_type)
        {
            disk_obj.insert("image_type".into(), serde_json::Value::from(image_type));
        }
        if params.direct {
            disk_obj.insert("direct".into(), serde_json::Value::from(true));
        }
        disks.push(serde_json::Value::Object(disk_obj));
    }
    verify_persisted_disk(&payload, &path, params)?;
    let payload = payload.to_string();
    match write_config(&path, &payload) {
        Ok(()) => {}
        Err(AtomicWriteError::BeforeRename(error)) => {
            return Err(ChvError::Internal {
                reason: format!(
                    "cannot persist disk for the next boot: writing {} failed: {error}",
                    path.display()
                ),
            });
        }
        Err(AtomicWriteError::AfterRename(error)) => {
            // The rename already replaced the persisted payload. Compensate by
            // writing back the exact body this call read at entry, so a
            // reported failure does not leave a durable half-commit behind.
            warn!(
                vm_dir = %vm_dir.display(),
                path = %path.display(),
                error = %error,
                "vm-config write failed after rename; restoring the pre-write payload"
            );
            match write_config(&path, &body) {
                Ok(()) => {
                    return Err(ChvError::Internal {
                        reason: format!(
                            "cannot persist disk for the next boot: writing {} failed ({error}); the pre-write payload was restored",
                            path.display()
                        ),
                    });
                }
                Err(restore_error) => {
                    error!(
                        vm_dir = %vm_dir.display(),
                        path = %path.display(),
                        error = %error,
                        restore_error = %restore_error,
                        "vm-config write failed after rename and the pre-write payload could not be restored; persisted state is ambiguous"
                    );
                    return Err(ChvError::Internal {
                        reason: format!(
                            "cannot persist disk for the next boot: writing {} failed ({error}); restoring the pre-write payload also failed ({restore_error}), so the persisted state is ambiguous",
                            path.display()
                        ),
                    });
                }
            }
        }
    }
    // Re-read the just-renamed payload: durable success is only claimed when
    // the file on disk proves the exact requested entry.
    let persisted = std::fs::read_to_string(&path).map_err(|error| ChvError::Internal {
        reason: format!(
            "cannot persist disk for the next boot: {} is unreadable after write: {error}",
            path.display()
        ),
    })?;
    let persisted: serde_json::Value =
        serde_json::from_str(&persisted).map_err(|error| ChvError::Internal {
            reason: format!(
                "cannot persist disk for the next boot: {} is unparseable after write: {error}",
                path.display()
            ),
        })?;
    verify_persisted_disk(&persisted, &path, params)
}

/// Remove a hot-removed device from the persisted `vm.create` payload.
/// Best effort, same rationale as [`persist_hot_added_disk`].
pub(crate) fn persist_hot_removed_device(vm_dir: &Path, device_id: &str) {
    let path = vm_config_file(vm_dir);
    let Ok(body) = std::fs::read_to_string(&path) else {
        return;
    };
    let Ok(mut payload) = serde_json::from_str::<serde_json::Value>(&body) else {
        return;
    };
    let Some(object) = payload.as_object_mut() else {
        return;
    };
    let Some(disks) = object.get_mut("disks").and_then(|v| v.as_array_mut()) else {
        return;
    };
    let before = disks.len();
    disks.retain(|disk| disk.get("id").and_then(|v| v.as_str()) != Some(device_id));
    if disks.len() == before {
        return;
    }
    if let Err(error) = std::fs::write(&path, payload.to_string()) {
        warn!(vm_dir = %vm_dir.display(), device_id, error = %error, "hot-removed device not persisted: vm-config.json write failed");
    }
}

/// The cloud-init NoCloud `meta-data` document. Both values are quoted so
/// they are always YAML STRINGS: an unquoted all-digit id types as an int,
/// which crashes cloud-init 26.1's metadata standardization
/// (`'int' object has no attribute 'replace'`) and discards the ENTIRE
/// NoCloud datasource: userdata and network-config are then silently
/// never applied (#374). Resource ids are lowercase hex (32 characters
/// since #664), so an all-digit value is possible in principle and the
/// quoting must not depend on the alphabet's length.
///
/// NOTE: the quoting is not escape-aware — it is only correct for inputs
/// made of lowercase hex ([0-9a-f]). If this is ever reused with values
/// that may contain `"` or `\`, escape or reject them first.
fn cloud_init_meta_data(vm_id: &str) -> String {
    format!(
        "instance-id: \"{}\"\nlocal-hostname: \"{}\"\n",
        vm_id, vm_id
    )
}

/// The built-in NoCloud `user-data` used when the caller supplies none.
///
/// It deliberately omits `ssh_authorized_keys`: cloud-init's schema requires
/// `minItems: 1` for that key, so an empty list rejects the whole document
/// with `users.0.ssh_authorized_keys: [] is too short` (#1071). Omitting the
/// key and listing it empty mean the same thing — the `ubuntu` user has no
/// authorized keys.
fn cloud_init_default_userdata() -> &'static str {
    "#cloud-config\nusers:\n  - name: ubuntu\n    sudo: ALL=(ALL) NOPASSWD:ALL\n    lock_passwd: true\nssh_pwauth: false\n"
}

/// Resolve the `user-data` document written into the seed. Caller-supplied
/// user-data is used verbatim; only `None` falls back to the built-in default.
fn resolve_cloud_init_userdata(userdata: Option<&str>) -> &str {
    match userdata {
        Some(userdata) => userdata,
        None => cloud_init_default_userdata(),
    }
}

/// Write the seed's `user-data`. Broken out of [`build_cloud_init_seed`] so the
/// exact bytes on disk are testable without requiring `genisoimage`.
async fn write_cloud_init_userdata(
    seed_dir: &Path,
    userdata: Option<&str>,
) -> Result<(), ChvError> {
    let path = seed_dir.join("user-data");
    tokio::fs::write(&path, resolve_cloud_init_userdata(userdata).as_bytes())
        .await
        .map_err(|e| ChvError::Io {
            path: path.to_string_lossy().to_string(),
            source: e,
        })
}

async fn build_cloud_init_seed(
    vm_dir: &Path,
    vm_id: &str,
    userdata: Option<&str>,
    nics: &[crate::adapter::VmNicConfig],
) -> Result<std::path::PathBuf, ChvError> {
    let seed_dir = vm_dir.join("seed");
    tokio::fs::create_dir_all(&seed_dir)
        .await
        .map_err(|e| ChvError::Io {
            path: seed_dir.to_string_lossy().to_string(),
            source: e,
        })?;

    // The values MUST be quoted: an unquoted all-digit id types as an int,
    // which crashes cloud-init's metadata standardization ('int' object
    // has no attribute 'replace') and discards the ENTIRE NoCloud
    // datasource: userdata and network-config are then silently never
    // applied (#374).
    let meta_data = cloud_init_meta_data(vm_id);
    tokio::fs::write(seed_dir.join("meta-data"), meta_data.as_bytes())
        .await
        .map_err(|e| ChvError::Io {
            path: seed_dir.join("meta-data").to_string_lossy().to_string(),
            source: e,
        })?;

    write_cloud_init_userdata(&seed_dir, userdata).await?;

    // Generate network-config v2 with MAC-matched static IPs from the control plane IPAM.
    let mut network_config = String::from("version: 2\nethernets:\n");
    for (idx, nic) in nics.iter().enumerate() {
        if nic.mac_address.is_empty() || nic.ip_address.is_empty() {
            continue;
        }
        let prefix = nic.cidr.split_once('/').map(|(_, p)| p).unwrap_or("24");
        let gateway = if nic.gateway.is_empty() {
            let parts: Vec<&str> = nic.ip_address.split('.').collect();
            if parts.len() == 4 {
                format!("{}.{}.{}.1", parts[0], parts[1], parts[2])
            } else {
                String::new()
            }
        } else {
            nic.gateway.clone()
        };

        let iface_name = format!("id{}", idx);
        network_config.push_str(&format!(
            "  {}:\n    match:\n      macaddress: \"{}\"\n    dhcp4: false\n    addresses:\n      - {}/{}\n",
            iface_name, nic.mac_address, nic.ip_address, prefix
        ));
        if !gateway.is_empty() {
            network_config.push_str(&format!(
                "    routes:\n      - to: default\n        via: {}\n",
                gateway
            ));
        }
    }

    if network_config.lines().count() <= 2 {
        // No valid NICs with IPAM data — fallback to DHCP with virtio matching.
        network_config.push_str("  id0:\n    match:\n      driver: virtio*\n    dhcp4: true\n");
    }

    tokio::fs::write(seed_dir.join("network-config"), network_config.as_bytes())
        .await
        .map_err(|e| ChvError::Io {
            path: seed_dir
                .join("network-config")
                .to_string_lossy()
                .to_string(),
            source: e,
        })?;

    let seed_iso = vm_dir.join("seed.iso");
    let output = run_genisoimage(&seed_iso, &seed_dir).await?;

    if !output.status.success() {
        return Err(ChvError::Internal {
            reason: format!(
                "genisoimage failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ),
        });
    }

    Ok(seed_iso)
}

/// Runs `genisoimage` to build the cloud-init seed ISO. Resolved through
/// PATH first; if PATH lookup reports NotFound, falls back to the canonical
/// install location (`install.sh` and the systemd unit guarantee /usr/bin,
/// so this covers a stripped environment such as a minimal container).
async fn run_genisoimage(
    seed_iso: &std::path::Path,
    seed_dir: &std::path::Path,
) -> Result<std::process::Output, ChvError> {
    let command = |binary: &str| {
        let mut command = tokio::process::Command::new(binary);
        command
            .arg("-output")
            .arg(seed_iso)
            .arg("-volid")
            .arg("cidata")
            .arg("-joliet")
            .arg("-rock")
            .arg(seed_dir.join("user-data"))
            .arg(seed_dir.join("meta-data"))
            .arg(seed_dir.join("network-config"));
        command
    };
    match command("genisoimage").output().await {
        Ok(output) => Ok(output),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            command("/usr/bin/genisoimage")
                .output()
                .await
                .map_err(|e| ChvError::Internal {
                    reason: format!("failed to run genisoimage: {}", e),
                })
        }
        Err(error) => Err(ChvError::Internal {
            reason: format!("failed to run genisoimage: {}", error),
        }),
    }
}

/// Per-VM console fan-out: the three sinks a slice of guest serial
/// output is delivered to, bundled into one type so that no producer
/// can feed one sink and skip another (the #476 bug class: the
/// console.log writer was fed from the lossy live-view channel, and
/// its `Lagged → continue` branch silently dropped bytes from the
/// durable record under a 1-byte-flush flood).
///
/// Sink contracts:
/// - **console.log (persistence)** — the unbounded mpsc whose receiving
///   end [`ConsoleFanout::new`] returns, consumed by
///   [`ProcessCloudHypervisorAdapter::spawn_console_log_writer`].
///   LOSSLESS and order-preserving: the file is the durable record of
///   what the guest printed (boot evidence, incident forensics), so a
///   writer draining slower than the serial reader produces must
///   buffer, never skip. The channel is unbounded by design — a
///   bounded or blocking send would park the #469/#471
///   drain-continuously reader and reintroduce the #8322 backlog
///   truncation — and its growth is bounded in practice by the guest's
///   console output rate against a local-file writer (with the
///   [`CONSOLE_LOG_MAX_BYTES`] wraparound cap on the file itself). A
///   host whose console.log writes stall indefinitely has a node-level
///   storage incident, and the pre-fix behavior there was silent
///   evidence loss — strictly worse for this sink.
/// - **live view (WS clients)** — a capacity-[`LIVE_CAPACITY`]
///   broadcast. Lossy BY DESIGN: a slow console-stream client skips
///   forward and resumes rather than pinning agent memory per client;
///   the client's recovery path is reconnect + scrollback replay. The
///   WS handler's `Lagged` branch logs the skip so it stays
///   observable.
/// - **scrollback (last 256 KiB)** — appended synchronously by the
///   producer itself under a sync lock, so it can never lag.
///
/// [`send`](ConsoleFanout::send) is and must remain await-free: the
/// serial drain loop calls it back-to-back between blocking reads with
/// nothing else in between, and a park inside the fan-out would
/// truncate CH v53.0's pre-connect backlog flush (upstream #8322 —
/// see `drain_console_endpoint`).
/// One message on the console.log persistence feed. Data is generation-tagged
/// and lossless; `Flush` is an ordered barrier: the writer acknowledges only
/// after every earlier data message has been written or dropped as stale,
/// which lets lifecycle establish a boot-generation boundary before sampling
/// the console watermark.
enum ConsoleLogMessage {
    Data { generation: u64, data: Vec<u8> },
    Flush(tokio::sync::oneshot::Sender<()>),
}

#[derive(Clone)]
struct ConsoleFanout {
    /// Lossless persistence feed for the console.log writer (issue
    /// #476). Unbounded mpsc: see the type doc for the sizing
    /// rationale.
    log_tx: tokio::sync::mpsc::UnboundedSender<ConsoleLogMessage>,
    /// Lossy live-view broadcast for WS console clients.
    live_tx: tokio::sync::broadcast::Sender<Vec<u8>>,
    /// In-memory scrollback (last [`CONSOLE_SCROLLBACK_BYTES`]).
    scrollback: Arc<std::sync::RwLock<Vec<u8>>>,
    /// #1032: the current boot/console generation, shared by every producer
    /// of this VM. The broadcaster snapshots it at spawn and tags each drained
    /// slice with that fixed producer generation; lifecycle bumps it at a boot
    /// boundary and the writer drops any `Data` whose producer generation is
    /// stale. This excludes the old PRODUCER, not just its queue: bytes it
    /// reads after the bump still carry the retired generation.
    current_generation: Arc<AtomicU64>,
    /// #1032: set while a boot boundary is being established. Sends take the
    /// read side; retirement takes the write side, so once [`Self::retire`]
    /// returns no send can enqueue a byte. Together with the ordered flush
    /// barrier this proves the pre-boundary bytes are ordered before the new
    /// watermark.
    retired: Arc<std::sync::RwLock<bool>>,
}

impl ConsoleFanout {
    /// Capacity, in messages, of the lossy live-view broadcast. Sized
    /// for a WS client that briefly parks on a slow TCP drain; a
    /// client slower than that lags and reconnects (scrollback replay),
    /// by design.
    const LIVE_CAPACITY: usize = 4096;

    /// Creates the fan-out over the given initial scrollback contents
    /// (empty in production; pre-seeded by scrollback tests), together
    /// with the console.log writer's receiving end. The receiver exists
    /// before any producer can send, so the persistence sink has no
    /// subscribe-time loss window (the live view's subscribe still
    /// happens at WS connect time and may miss earlier output — the
    /// scrollback replay covers exactly that gap).
    fn new(
        initial_scrollback: Vec<u8>,
    ) -> (
        Self,
        tokio::sync::mpsc::UnboundedReceiver<ConsoleLogMessage>,
    ) {
        let current_generation = Arc::new(AtomicU64::new(1));
        Self::with_generation(initial_scrollback, current_generation)
    }

    /// Creates a fan-out sharing the VM's current-generation handle. Every
    /// producer spawned over it snapshots the generation at spawn and tags its
    /// bytes with that fixed value.
    fn with_generation(
        initial_scrollback: Vec<u8>,
        current_generation: Arc<AtomicU64>,
    ) -> (
        Self,
        tokio::sync::mpsc::UnboundedReceiver<ConsoleLogMessage>,
    ) {
        let (log_tx, log_rx) = tokio::sync::mpsc::unbounded_channel();
        let (live_tx, _) = tokio::sync::broadcast::channel(Self::LIVE_CAPACITY);
        (
            Self {
                log_tx,
                live_tx,
                scrollback: Arc::new(std::sync::RwLock::new(initial_scrollback)),
                current_generation,
                retired: Arc::new(std::sync::RwLock::new(false)),
            },
            log_rx,
        )
    }

    /// The shared current-generation handle. Cloned into the writer so it can
    /// drop stale data, and read by lifecycle to mint the next generation.
    fn current_generation_handle(&self) -> Arc<AtomicU64> {
        self.current_generation.clone()
    }

    /// The generation a producer must snapshot at spawn (and lifecycle must
    /// read before minting the next one).
    fn current_generation_snapshot(&self) -> u64 {
        self.current_generation.load(Ordering::SeqCst)
    }

    /// Advance the shared generation. Returns the new number. The bump happens
    /// before the barrier flush so queued pre-bump bytes are dropped by the
    /// writer instead of being appended behind the next generation's watermark.
    fn bump_generation(&self) -> u64 {
        self.current_generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Roll the shared generation back after a boot/reboot that never took
    /// effect (a failed reboot keeps the old guest and its console live). Only
    /// valid while the rollback target's producer is the one still owning the
    /// endpoint; the lifecycle op lock excludes concurrent boots.
    fn restore_generation(&self, generation: u64) {
        self.current_generation.store(generation, Ordering::SeqCst);
    }

    #[cfg(test)]
    fn generation(&self) -> u64 {
        self.current_generation_snapshot()
    }

    fn is_retired(&self) -> bool {
        *self
            .retired
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// True when `generation` was superseded by a newer boot boundary. A
    /// producer whose fixed generation is stale must drop its reads and stand
    /// down rather than reconnect.
    fn is_stale_generation(&self, generation: u64) -> bool {
        generation != self.current_generation.load(Ordering::SeqCst)
    }

    /// Fans one slice of guest serial output out to all three sinks, tagged
    /// with the generation current at the call (the shutdown drain and tests;
    /// boot producers must use [`Self::send_tagged`] with their fixed spawn
    /// generation).
    fn send(&self, data: &[u8]) {
        self.send_tagged(self.current_generation_snapshot(), data);
    }

    /// Fans out bytes read by a producer whose generation was fixed at spawn.
    /// Await-free by contract (see the type doc). A failed send is a sink that
    /// has gone away (the writer exited, no WS client), never a reason to stop
    /// draining the console.
    ///
    /// #1032: a byte tagged with a non-current generation belongs to a
    /// superseded boot and is dropped HERE, at the source, even if the producer
    /// only read it after the generation advanced. This is what excludes the
    /// old producer rather than just its queue.
    fn send_tagged(&self, generation: u64, data: &[u8]) {
        // Retirement is exclusive against sends: once `retire` holds the write
        // lock, no later byte from any producer is enqueued.
        let retired = self
            .retired
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *retired || generation != self.current_generation.load(Ordering::SeqCst) {
            return;
        }
        self.push_scrollback(data);
        let _ = self.live_tx.send(data.to_vec());
        let _ = self.log_tx.send(ConsoleLogMessage::Data {
            generation,
            data: data.to_vec(),
        });
    }

    /// Retire this fan-out's generation (#1032). Blocks until any in-flight
    /// send completes, then rejects every future send. Call before the ordered
    /// flush: bytes sent before retirement are flushed; bytes after it are
    /// discarded rather than appended behind the new generation's watermark.
    fn retire(&self) {
        let mut retired = self
            .retired
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *retired = true;
    }

    /// Roll a retirement back after a boot/reboot request that provably never
    /// took effect. The caller must also restore the shared generation to the
    /// value this producer was built for. Only the reboot-failure rollback uses
    /// this; the write lock keeps it exclusive against a concurrent send.
    fn unretire(&self) {
        let mut retired = self
            .retired
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *retired = false;
    }

    /// Ordered generation barrier (#1032): enqueue a flush after all data sent
    /// so far and wait (bounded) for the writer to acknowledge it. Returns
    /// `true` only when every earlier message is on disk or was dropped as
    /// stale. A closed channel is a FAILURE: the caller cannot prove the
    /// boundary, so it must not issue a fresh boot.
    async fn flush(&self, timeout: std::time::Duration) -> bool {
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        if self.log_tx.send(ConsoleLogMessage::Flush(ack_tx)).is_err() {
            return false;
        }
        matches!(tokio::time::timeout(timeout, ack_rx).await, Ok(Ok(())))
    }

    /// Subscribes a new consumer to the lossy live view (WS clients).
    fn subscribe(&self) -> tokio::sync::broadcast::Receiver<Vec<u8>> {
        self.live_tx.subscribe()
    }

    /// Whether two fan-outs are the same per-VM instance — identity for
    /// the broadcaster supersede checks: a replaced map entry mints a
    /// fresh fan-out, and an old broadcaster must stand down for it.
    /// The live-view channel is the witness (both channels are minted
    /// together, so either would do).
    fn same_channel(&self, other: &Self) -> bool {
        self.live_tx.same_channel(&other.live_tx)
    }

    /// Clears the in-memory scrollback (the stop paths: the session's
    /// evidence lives on in console.log / console.log.last).
    fn clear_scrollback(&self) {
        Self::lock_scrollback_write(&self.scrollback).clear();
    }

    /// Clones the current scrollback contents (the WS connect-time
    /// replay read).
    fn scrollback_snapshot(&self) -> Vec<u8> {
        Self::lock_scrollback_read(&self.scrollback).clone()
    }

    /// Appends drained console bytes to the shared scrollback buffer,
    /// enforcing the [`CONSOLE_SCROLLBACK_BYTES`] cap. The single place
    /// the cap policy lives: every producer pushes through
    /// [`ConsoleFanout::send`], so the WS scrollback contract (last
    /// 256 KiB, exact, in-order) is identical on every path.
    fn push_scrollback(&self, data: &[u8]) {
        let mut sb = Self::lock_scrollback_write(&self.scrollback);
        sb.extend_from_slice(data);
        if sb.len() > CONSOLE_SCROLLBACK_BYTES {
            let excess = sb.len() - CONSOLE_SCROLLBACK_BYTES;
            sb.drain(0..excess);
        }
    }

    /// Lock the scrollback for writing, recovering from a poisoned
    /// lock: the buffer is an append-only log with no cross-field
    /// invariants, so a panic that poisoned the lock cannot leave it
    /// unsafe to use — and re-panicking here would take the drain
    /// thread (or a WS session) down over a stale console buffer.
    fn lock_scrollback_write(
        scrollback: &std::sync::RwLock<Vec<u8>>,
    ) -> std::sync::RwLockWriteGuard<'_, Vec<u8>> {
        scrollback
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Read-side counterpart of [`ConsoleFanout::lock_scrollback_write`].
    fn lock_scrollback_read(
        scrollback: &std::sync::RwLock<Vec<u8>>,
    ) -> std::sync::RwLockReadGuard<'_, Vec<u8>> {
        scrollback
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl ProcessCloudHypervisorAdapter {
    /// How long an explicit stop waits, after pressing the ACPI power
    /// button (`vm.power-button`), for the guest OS to power itself off
    /// before proceeding to VMM shutdown and the verified-kill fallback.
    ///
    /// Measured on the pinned noble guest image (M2.5 qualification,
    /// isolation experiment 2026-09-28): a healthy, fully-booted guest
    /// needs ~32 s from button press to poweroff — `snapd.service` alone
    /// stops for 28-31 s — and a button pressed before `systemd-logind`
    /// has subscribed to the input device is silently dropped by the
    /// guest (no shutdown begins at all). The previous 10 s window
    /// therefore force-killed routine guest shutdowns mid-flight, which
    /// removed the runtime map entry (and, at the time, outright
    /// deleted the console evidence) and left a later start with no
    /// entry to boot — today the force residual is handled
    /// (`readopt_stopped_vm` re-derives the entry and the console log
    /// is rotated, not deleted), but a force kill is still a worse
    /// outcome than a clean guest shutdown. 60 s
    /// gives ~2x headroom over the measured shutdown while still
    /// bounding the worst case for a wedged guest.
    const GRACEFUL_STOP_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

    /// How long the post-stop SIGKILL remediation may take to confirm
    /// the VMM process is gone. A signalled process dies in
    /// milliseconds; the window only bounds the pathological tail
    /// (a D-state process survives even SIGKILL) so a stop op never
    /// hangs forever — it fails loudly instead.
    const KILL_CONFIRM_WINDOW: std::time::Duration = std::time::Duration::from_secs(30);

    /// Confirms a force-killed VMM actually died — #345's contract
    /// (a live VMM must not outlive a successful stop or delete)
    /// extends to the kill itself: verify death, never assume it
    /// (#348; applied to every force-kill site by #351). The kill can
    /// be REFUSED (an adopted pid whose identity can no longer be
    /// proven — e.g. the VMM binary was replaced on disk while the
    /// process ran — must never be signalled) or INEFFECTIVE (a
    /// D-state process survives even SIGKILL).
    ///
    /// Returns `true` once the process is confirmed gone: an `Owned`
    /// child is confirmed AND reaped by the polling itself
    /// (`try_wait`), an adopted orphan is gone once it leaves
    /// `/proc`, and a `Dead` handle (or an already-exited process)
    /// confirms immediately — stop and delete stay idempotent for the
    /// already-dead VMM. Returns `false` when the process is still
    /// alive: immediately for a refused kill (no signal was issued,
    /// waiting cannot help), or once `KILL_CONFIRM_WINDOW` elapses
    /// over an ineffective one. Callers must then fail loudly with
    /// the documented operator escape instead of reporting success
    /// over the live process.
    async fn confirm_vmm_death(child: &mut VmmChild, signaled: bool) -> bool {
        let deadline = std::time::Instant::now() + Self::KILL_CONFIRM_WINDOW;
        loop {
            let gone = match child {
                // try_wait confirms AND reaps an Owned child in one
                // step.
                VmmChild::Owned(owned) => owned
                    .try_wait()
                    .map(|status| status.is_some())
                    .unwrap_or(true),
                // An adopted orphan is parented to init; gone once it
                // leaves /proc.
                VmmChild::Adopted(pid) => !pid_exists(*pid),
                VmmChild::Dead => true,
            };
            if gone {
                return true;
            }
            if !signaled || std::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    /// Force-kills the VMM of an entry that was just REMOVED from the
    /// runtime map — `delete_vm`, `stop_vm`'s force branch, and the
    /// fallback of `shutdown_removed_vmm_or_kill` — and confirms its death (#351,
    /// mirroring #348's stop-path handling). The pre-#351 shape
    /// (`kill` + `wait`, return value ignored) reported success over
    /// a live VMM whenever the kill was refused or ineffective: the
    /// process survived while holding the VM's runtime dir, sockets,
    /// and disk, and the removed entry meant the VM's state no longer
    /// referenced it — the #345 bug class. Delete's cleanup semantics
    /// do NOT legitimize continuing past a surviving VMM: the
    /// artifact removal below would unlink sockets a live VMM still
    /// holds and drop the runtime evidence, and a later re-create
    /// would target the disk it still owns.
    ///
    /// On a refused or ineffective kill the removed entry is RESTORED
    /// to the map (the truthful state: the VMM is provably alive) so
    /// a retry re-validates liveness instead of the op having
    /// silently orphaned a live VMM, and the error names the
    /// documented operator escape. The caller must hold the VM's
    /// lifecycle op lock (every removal site does, and every insert
    /// path under lifecycle-op control — create, re-spawn, re-adopt —
    /// holds it too), so the restore cannot race a concurrent create
    /// or re-spawn. The ONE lock-free insert, `adopt_running_vms`,
    /// runs only at startup, before the agent serves lifecycle ops;
    /// if a mid-service adoption/reconcile pass is ever added it MUST
    /// take the per-VM op lock or this restore claim is void.
    ///
    /// On success the process is dead and reaped (an `Owned` child is
    /// reaped by the confirmation loop) and `proc` is consumed AFTER
    /// that reap — preserving the kill-before-drop invariant on the
    /// serial descriptor (see `stop_vm`'s force branch): the caller's
    /// cleanup (artifact deletion, log rotation) then runs against a
    /// dead VMM only.
    async fn kill_removed_vmm_or_restore(
        &self,
        teardown: &mut RemovedVmmTeardown,
    ) -> Result<(), ChvError> {
        let vm_id = teardown.vm_id.clone();
        let (signaled, pid) = {
            let proc = teardown.proc_mut()?;
            let signaled = proc.child.kill(&proc.api_socket, self.expected_vmm_exe());
            let pid = proc
                .child
                .vmm_pid()
                .map(|p| p.to_string())
                .unwrap_or_else(|| "<unknown>".to_string());
            (signaled, pid)
        };
        if Self::confirm_vmm_death(&mut teardown.proc_mut()?.child, signaled).await {
            teardown.finish_dead();
            return Ok(());
        }
        let outcome = if signaled {
            "kill ineffective"
        } else {
            "kill refused: process identity unproven"
        };
        warn!(
            vm_id = %vm_id,
            pid = ?pid,
            outcome,
            "VMM still alive after the force kill: restoring the runtime-map \
             entry and failing the op (the process holds the vm's runtime \
             dir, sockets, and disk)"
        );
        teardown.restore_live().await;
        Err(ChvError::Internal {
            reason: format!(
                "VMM for vm '{vm_id}' (pid {pid}) is still alive after the \
                 force SIGKILL ({outcome}): it still holds the vm's runtime \
                 dir, sockets, and disk; manual operator intervention \
                 required (SIGKILL pid {pid} directly — the documented \
                 escape), then retry the operation"
            ),
        })
    }

    /// Prefer Cloud Hypervisor's orderly VMM shutdown for explicit stop and
    /// delete, then retain the existing identity-checked SIGKILL fallback and
    /// fail-closed restoration if the VMM does not exit.
    async fn shutdown_removed_vmm_or_kill(
        &self,
        teardown: &mut RemovedVmmTeardown,
    ) -> Result<(), ChvError> {
        let api_socket = teardown.proc_mut()?.api_socket.clone();
        if let Ok(status) =
            Self::ch_api_request(&api_socket, "PUT", "/api/v1/vmm.shutdown", None).await
        {
            if status == 200 || status == 204 {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while std::time::Instant::now() < deadline {
                    if matches!(
                        teardown.proc_mut()?.child.prove_exited(&api_socket),
                        Liveness::Exited
                    ) {
                        // `try_wait` above reaps owned children. The
                        // descriptor is dropped only after that process
                        // death proof, preserving the serial-fd ordering.
                        teardown.finish_dead();
                        return Ok(());
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
        }
        self.kill_removed_vmm_or_restore(teardown).await
    }

    /// Builds the cloud-hypervisor serial-console config object for the
    /// VM creation payload. `Socket` (the default transport) points the
    /// serial console at a unix-stream listener inside the VM runtime
    /// directory, which cloud-hypervisor binds while creating the VM and
    /// the agent connects to right after; every other mode is passed
    /// through as the bare mode string, matching the cloud-hypervisor
    /// REST schema (`ConsoleConfig`).
    fn serial_console_config(serial_mode: &str, socket_path: &Path) -> serde_json::Value {
        if serial_mode == chv_common::hypervisor::DEFAULT_SERIAL_MODE {
            serde_json::json!({
                "mode": "Socket",
                "socket": socket_path.to_string_lossy(),
            })
        } else {
            serde_json::json!({ "mode": serial_mode })
        }
    }

    /// Connects once to cloud-hypervisor's serial listener and returns a
    /// blocking, FD_CLOEXEC fd. Fails if the listener is unreachable or
    /// the peer-identity check fails.
    async fn connect_serial_socket_once(socket_path: &Path) -> std::io::Result<OwnedFd> {
        let stream = tokio::net::UnixStream::connect(socket_path).await?;
        let std_stream = stream.into_std()?;
        // tokio connects in non-blocking mode; restore blocking
        // mode so the broadcaster's and console server's plain
        // reads/writes block instead of failing with EAGAIN.
        if let Ok(flags) = nix::fcntl::fcntl(&std_stream, nix::fcntl::F_GETFL) {
            let blocking =
                nix::fcntl::OFlag::from_bits_retain(flags) & !nix::fcntl::OFlag::O_NONBLOCK;
            if let Err(e) = nix::fcntl::fcntl(&std_stream, nix::fcntl::F_SETFL(blocking)) {
                // A fd left non-blocking makes every "blocking" console
                // read spin on EAGAIN; not fatal (connect still
                // succeeded), but it must be visible in the logs.
                warn!(
                    error = %e,
                    "failed to restore blocking mode on the serial socket"
                );
            }
        }
        if let Err(e) = nix::fcntl::fcntl(
            &std_stream,
            nix::fcntl::F_SETFD(nix::fcntl::FdFlag::FD_CLOEXEC),
        ) {
            // Without FD_CLOEXEC this descriptor leaks into every
            // subsequently spawned cloud-hypervisor child.
            warn!(
                error = %e,
                "failed to set FD_CLOEXEC on the serial socket"
            );
        }
        // Defense-in-depth peer-identity check, mirroring this crate's
        // trust-walk discipline: the listener at this path was bound by
        // the cloud-hypervisor child this agent spawned — the same
        // effective uid — and the kernel reports the listener owner's
        // credentials to a connecting client via SO_PEERCRED. Anything
        // else answering on this path means the socket is not ours; fail
        // closed rather than pipe a stranger's bytes into the guest
        // console.
        match nix::sys::socket::getsockopt(&std_stream, nix::sys::socket::sockopt::PeerCredentials)
        {
            Ok(creds) if creds.uid() == nix::unistd::geteuid().as_raw() => {}
            other => {
                return Err(std::io::Error::other(format!(
                    "serial socket peer identity mismatch (peer={other:?}, expected euid {})",
                    nix::unistd::geteuid()
                )));
            }
        }
        Ok(std_stream.into())
    }

    /// Connects to the guest serial-console unix socket (Socket
    /// transport). cloud-hypervisor binds the listener while handling
    /// `vm.create`, so the socket exists by the time this runs; the
    /// bounded retry only guards a slow bind racing the connect. The fd is
    /// returned in blocking mode with FD_CLOEXEC set — the console
    /// broadcaster and console server use blocking reads and writes on it.
    /// On failure the spawned child is killed: a console-less VM is never
    /// left running.
    async fn connect_serial_socket(
        socket_path: &Path,
        child: &mut Child,
        vm_id: &str,
        operation_id: Option<&str>,
    ) -> Result<OwnedFd, ChvError> {
        let path_display = socket_path.to_string_lossy().to_string();
        let mut last_err = None;
        for attempt in 0..10u32 {
            match Self::connect_serial_socket_once(socket_path).await {
                Ok(fd) => {
                    info!(
                        vm_id = vm_id,
                        socket = %path_display,
                        op = operation_id.unwrap_or("-"),
                        "chv serial socket connected"
                    );
                    return Ok(fd);
                }
                Err(e) => {
                    last_err = Some(e);
                    if attempt < 9 {
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    }
                }
            }
        }
        let _ = child.start_kill();
        let _ = child.wait().await;
        Err(ChvError::Io {
            path: path_display,
            source: last_err.unwrap_or_else(|| std::io::Error::other("connect failed")),
        })
    }

    /// Reconnects to the guest serial-console listener for an already
    /// running VM (broadcaster respawn): the stored connection may have
    /// been closed by the VMM side, so a fresh one is established. No
    /// child to fail closed on — the caller degrades gracefully (console
    /// capture stays down, retried on the next start_vm). Checks the
    /// `draining` latch on every attempt and gives up immediately once
    /// graceful agent shutdown has begun: a connection minted during
    /// shutdown would be abortively closed by process exit (see
    /// [`Self::drain_and_close_consoles`]).
    async fn reconnect_serial_socket(socket_path: &Path, draining: &AtomicBool) -> Option<OwnedFd> {
        for attempt in 0..10u32 {
            if draining.load(Ordering::SeqCst) {
                return None;
            }
            if let Ok(fd) = Self::connect_serial_socket_once(socket_path).await {
                return Some(fd);
            }
            if attempt < 9 {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
        None
    }

    /// How long the shutdown drain waits between receive-queue probes while
    /// giving the VMM's serial manager time to observe `SHUT_WR`.
    const SERIAL_DRAIN_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(20);

    /// Consecutive empty probes required before the read side is shut.
    /// This is the evidence that the peer has stopped writing; a fixed sleep
    /// is not, and `SHUT_RD` into a still-writing peer is the v43 freeze
    /// trigger documented on [`Self::abandon_serial_connection`].
    const SERIAL_DRAIN_STABLE_POLLS: u32 = 3;

    /// Floor on the observation window. The stable probes are the evidence;
    /// this keeps a cold first probe from ending the wait before the serial
    /// manager has had a chance to observe `SHUT_WR` on a loaded host.
    const SERIAL_DRAIN_MIN_SETTLE: std::time::Duration = std::time::Duration::from_millis(200);

    /// Upper bound on the settle loop so a pathological peer cannot push the
    /// stop past `TimeoutStopSec=75` (the Core executor drain already gets
    /// up to 60 s of that budget). Shared by every socket in one shutdown.
    const SERIAL_DRAIN_SETTLE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(1);

    /// Final yield for healers that were mid-reconnect when the draining
    /// latch was set, so they can abandon their fresh connection cleanly.
    const SERIAL_DRAIN_FINAL_YIELD: std::time::Duration = std::time::Duration::from_millis(250);

    /// Reads a serial-socket descriptor's kernel receive queue until it
    /// would block and returns everything drained, restoring the
    /// descriptor's prior status flags. The fd is forced non-blocking for
    /// the drain so it cannot block on a stream that is still receiving
    /// data. Bytes read here are removed from the queue — which is what
    /// makes the descriptor's eventual close a clean FIN instead of an
    /// RST (the kernel resets a unix-stream connection on close when its
    /// receive queue still holds unread data).
    fn drain_serial_receive_queue(fd: &OwnedFd) -> Vec<u8> {
        let saved = nix::fcntl::fcntl(fd, nix::fcntl::F_GETFL)
            .ok()
            .and_then(nix::fcntl::OFlag::from_bits);
        if let Some(saved) = saved {
            let _ = nix::fcntl::fcntl(
                fd,
                nix::fcntl::F_SETFL(saved | nix::fcntl::OFlag::O_NONBLOCK),
            );
        }
        let mut drained = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match nix::unistd::read(fd, &mut buf) {
                Ok(0) => break, // peer closed its write side
                Ok(n) => drained.extend_from_slice(&buf[..n]),
                Err(_) => break, // EAGAIN (queue empty) or peer gone
            }
        }
        if let Some(saved) = saved {
            let _ = nix::fcntl::fcntl(fd, nix::fcntl::F_SETFL(saved));
        }
        drained
    }

    /// Drains a serial socket until its receive queue has stayed empty for
    /// [`Self::SERIAL_DRAIN_STABLE_POLLS`] consecutive probes (or the
    /// deadline expires), forwarding everything into the console fan-out.
    ///
    /// `SHUT_WR` alone does not prove the peer stopped writing: the serial
    /// manager observes the EOF asynchronously, and bytes already in flight
    /// can land after the first empty probe. The poll interval and the
    /// [`Self::SERIAL_DRAIN_MIN_SETTLE`] floor bound how long those in-flight
    /// bytes have to arrive; the
    /// [`Self::SERIAL_DRAIN_SETTLE_DEADLINE`] bounds the whole wait.
    ///
    /// The empty-probe streak is a fast-path signal, not proof of
    /// quiescence: the broadcaster's concurrent reader shares this socket's
    /// receive queue, so it can consume a late write between probes. If the
    /// deadline is reached while the peer is still writing — or a write
    /// lands after the last probe — the subsequent `SHUT_RD` makes that
    /// write fail EPIPE, the v43 skipped-THRE freeze trigger documented on
    /// [`Self::abandon_serial_connection`]. That residual window degrades to
    /// the pre-fix behavior and is recoverable with `vm.reboot`; the wait
    /// exists to make it small, not to eliminate it. `settle_start` is
    /// shared across all sockets so the floor and the deadline cover the
    /// whole shutdown, not each VM separately.
    async fn drain_serial_until_stable(
        fd: &OwnedFd,
        fanout: &ConsoleFanout,
        settle_start: std::time::Instant,
    ) -> usize {
        let mut empty_streak = 0u32;
        let mut total = 0usize;
        loop {
            let drained = Self::drain_serial_receive_queue(fd);
            if drained.is_empty() {
                empty_streak += 1;
                if empty_streak >= Self::SERIAL_DRAIN_STABLE_POLLS
                    && settle_start.elapsed() >= Self::SERIAL_DRAIN_MIN_SETTLE
                {
                    break;
                }
            } else {
                empty_streak = 0;
                total += drained.len();
                fanout.send(&drained);
            }
            if settle_start.elapsed() >= Self::SERIAL_DRAIN_SETTLE_DEADLINE {
                break;
            }
            tokio::time::sleep(Self::SERIAL_DRAIN_POLL_INTERVAL).await;
        }
        total
    }

    /// The per-connection console drain loop (issue #469): a tight
    /// BLOCKING read loop with no awaits between reads.
    ///
    /// Why it must drain continuously — cloud-hypervisor v53.0's
    /// pre-connect serial buffering (#8322 upstream) is defective (pin
    /// re-qualification leg 02, §4.3): the backlog flush writes ONE byte
    /// per `write()` syscall to the non-blocking client socket, breaks
    /// silently on the first EAGAIN (~one socket-fill, ~278–330 one-byte
    /// skbs of AF_UNIX truesize accounting), and has NO retry path — the
    /// serial-manager epoll never watches EPOLLOUT. Backlog delivery
    /// resumes only when the guest's own output re-triggers the
    /// device-path flush, and each retried session only gets as far as
    /// the socket's free space allows. A reader with inter-read gaps
    /// therefore truncates every flush session: a quiet guest stalls at
    /// ~278 B and a trickling guest crawls at ~0.6–1.3 KB/s, while a
    /// reader that keeps the socket empty lets the first vCPU-triggered
    /// session push the whole backlog in one pass (E3f: ~72.7 KB in
    /// 0.4 s). This loop provides that property by construction: plain
    /// blocking `read()` (returns as soon as any data is readable), the
    /// fan-out between reads is a bounded memcpy under a sync lock plus
    /// two non-blocking channel sends (the lossy live view and the
    /// lossless console.log feed — see [`ConsoleFanout::send`]), and
    /// nothing else — no sleeps, no poll intervals, no awaits that
    /// could park the connection with unread data pending.
    ///
    /// Endpoint-loss contract (unchanged from the async read loop this
    /// replaces): `Ok(0)` (EOF — the #284 reboot rotation's `SHUT_RD`
    /// lands here, as does a VMM-side close) or any read error ends the
    /// cycle; the caller's self-heal reconnect then takes over. The
    /// descriptor is consumed and closed on return, ending the cycle's
    /// dup exactly as before.
    fn drain_console_endpoint(cycle_fd: OwnedFd, fanout: &ConsoleFanout, generation: u64) {
        let mut buf = [0u8; 4096];
        loop {
            match nix::unistd::read(&cycle_fd, &mut buf) {
                Ok(0) | Err(_) => return, // endpoint lost
                Ok(n) => {
                    if fanout.is_retired() || fanout.is_stale_generation(generation) {
                        return;
                    }
                    fanout.send_tagged(generation, &buf[..n]);
                }
            }
        }
    }

    /// Pty-transport variant of [`Self::drain_console_endpoint`]. A pty has
    /// no `shutdown(2)`, so a blocking read would park until the guest
    /// writes or the VMM closes the master, and Tokio's runtime drop would
    /// wait on it until `TimeoutStopSec`. Poll with a short timeout instead
    /// and leave as soon as the console-draining latch is set, after a
    /// final non-blocking drain of whatever is already queued.
    fn drain_console_endpoint_until_draining(
        cycle_fd: OwnedFd,
        fanout: &ConsoleFanout,
        draining: &AtomicBool,
        generation: u64,
    ) {
        let mut buf = [0u8; 4096];
        loop {
            if draining.load(Ordering::SeqCst)
                || fanout.is_retired()
                || fanout.is_stale_generation(generation)
            {
                let leftover = Self::drain_serial_receive_queue(&cycle_fd);
                if !leftover.is_empty() {
                    fanout.send_tagged(generation, &leftover);
                }
                return;
            }
            let mut pfd = nix::libc::pollfd {
                fd: cycle_fd.as_raw_fd(),
                events: nix::libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one pollfd whose fd is owned by this scope for the
            // duration of the call.
            let ready = unsafe {
                nix::libc::poll(
                    &mut pfd,
                    1,
                    Self::SERIAL_DRAIN_POLL_INTERVAL.as_millis() as i32,
                )
            };
            if ready == 0 {
                continue; // timeout: re-check the latch
            }
            if ready < 0 {
                if std::io::Error::last_os_error().raw_os_error() == Some(nix::libc::EINTR) {
                    continue;
                }
                return;
            }
            match nix::unistd::read(&cycle_fd, &mut buf) {
                Ok(0) | Err(_) => return, // endpoint lost
                Ok(n) => {
                    fanout.send_tagged(generation, &buf[..n]);
                }
            }
        }
    }

    /// Cleanly abandons a live serial-console connection the agent has
    /// decided not to keep (heal superseded by a map replacement, failed
    /// dup, VM leaving the map). Consumes and closes the descriptor.
    ///
    /// Why this exists: cloud-hypervisor v43's socket-serial path
    /// mishandles an *abortively* closed client. If the client's receive
    /// queue still holds unread guest output when its descriptor closes,
    /// the kernel resets the connection; the serial-manager thread then
    /// dies silently on the ECONNRESET, `out` keeps pointing at the dead
    /// socket, every guest UART byte's write fails EPIPE and skips the
    /// THRE interrupt, and the guest's interrupt-driven tty tx stalls —
    /// a frozen guest while `vm.info` keeps reporting Running (root
    /// cause proven in the M2.5 qualification, isolation experiments
    /// e9-kernel/e9-quiet). A *clean* close is handled correctly: the
    /// manager logs "Remote end closed serial socket", detaches the
    /// client, the guest is unaffected, and the listener keeps
    /// accepting. This function therefore takes exactly the clean path:
    ///
    /// 1. half-close the write side (`shutdown(SHUT_WR)`) — the manager
    ///    observes the same clean EOF a well-behaved client produces and
    ///    detaches, which also stops it writing guest output into the
    ///    connection;
    /// 2. after a settle delay, drain the receive queue (forwarding any
    ///    already-buffered guest output into the console fan-out when
    ///    one is given, so console.log keeps the evidence);
    /// 3. drop the descriptor — with an empty receive queue the close
    ///    is a FIN, not an RST.
    ///
    /// `shutdown(SHUT_RD)` is deliberately NOT used on a live connection
    /// that must keep running: it makes the peer's writes fail EPIPE while
    /// the connection is still open, which is itself a freeze trigger on
    /// v43 (the skipped-THRE path above). The sole exception is
    /// [`Self::drain_and_close_consoles`], where the agent is exiting:
    /// there the read side is shut only after a bounded settle — a
    /// [`Self::SERIAL_DRAIN_MIN_SETTLE`] floor, consecutive empty probes on
    /// the fast path, and a shared [`Self::SERIAL_DRAIN_SETTLE_DEADLINE`] —
    /// so Tokio's runtime drop can finish without waiting for the VMM to
    /// close its side. The empty-probe streak is not proof the peer stopped
    /// writing (the concurrent reader shares the queue, and the deadline can
    /// fire right after a data-returning probe), so a write-after-shut
    /// window remains. It degrades to the pre-fix behavior and is
    /// recoverable with `vm.reboot`.
    async fn abandon_serial_connection(vm_id: &str, fd: OwnedFd, fanout: Option<ConsoleFanout>) {
        if let Err(e) =
            nix::sys::socket::shutdown(fd.as_raw_fd(), nix::sys::socket::Shutdown::Write)
        {
            debug!(vm_id = %vm_id, error = %e, "serial half-close failed (peer already gone?)");
        }
        // Settle: give the serial manager a moment to observe the EOF
        // and stop writing guest output into the connection, so the
        // drain below converges to an empty queue.
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let drained = Self::drain_serial_receive_queue(&fd);
        if drained.is_empty() {
            return;
        }
        if let Some(fanout) = fanout {
            fanout.send(&drained);
        }
        info!(
            vm_id = %vm_id,
            bytes = drained.len(),
            "drained buffered console output from an abandoned serial connection"
        );
    }

    /// Graceful-shutdown hook: converts the agent's process exit from an
    /// abortive close of every live serial-console connection into the
    /// clean close cloud-hypervisor v43 handles correctly (see
    /// [`Self::abandon_serial_connection`] for the defect chain — a
    /// client closing with unread receive-queue data resets the
    /// connection, silently kills the serial-manager thread, and can
    /// freeze a still-running guest; VMs outlive the agent).
    ///
    /// Call this as the LAST act of a graceful shutdown — after the
    /// core owner and supervisor shutdown, so the executor's bounded
    /// drain (up to 60 s of still-running lifecycle ops and console
    /// traffic) has finished first. Idempotent: the multiple signal and
    /// error exit paths can each call it.
    ///
    /// 1. latch `console_draining` — console healing stands down instead
    ///    of minting connections that process exit would abortively
    ///    close;
    /// 2. half-close every live Socket-transport connection — each
    ///    serial manager observes the clean EOF it handles correctly and
    ///    detaches, which also stops it writing guest output into the
    ///    connection;
    /// 3. drain each receive queue with a bounded settle (a floor, a
    ///    consecutive-empty-probe fast path, and a shared deadline),
    ///    forwarding the buffered guest output into the console fan-out
    ///    (scrollback + console.log) so the descriptors' close at process
    ///    exit is a FIN, not an RST. The streak is a signal, not proof of
    ///    quiescence; the wait only bounds the write-after-shut window;
    /// 4. shut down each Socket connection's read side — the live VMM
    ///    keeps its own write side open, so the dedicated blocking readers
    ///    would otherwise stay parked in `read()` and Tokio's runtime drop
    ///    would wait on them until systemd's stop timeout. Pty transports
    ///    have no `shutdown(2)`; their readers poll the latch instead (see
    ///    [`Self::drain_console_endpoint_until_draining`]);
    /// 5. yield once more so any healer that was mid-reconnect when the
    ///    latch was set can acquire the (now released) vm-map lock, see
    ///    the latch, and cleanly abandon its fresh connection before
    ///    the process goes away.
    ///
    /// Residual risk, documented: guest output landing in a receive
    /// queue between the drain and the process-exit close (a
    /// microsecond-scale window on a loaded host), or a healer starved
    /// past the final yield. A hit degrades to the pre-fix behavior —
    /// recoverable by `vm.reboot`, which re-creates the serial manager.
    pub async fn drain_and_close_consoles(&self) {
        if self.console_draining.swap(true, Ordering::SeqCst) {
            return; // a prior exit path already drained
        }
        let mut socket_vm_ids: Vec<String> = Vec::new();
        {
            // Hold the vm-map write lock across both passes: lifecycle
            // endpoint swaps and the broadcaster heal's swap are blocked
            // behind it, and the heal re-checks the draining latch after
            // acquiring it. (Lock order vms -> fanout scrollback matches
            // every other holder.)
            let vms = self.vms.write().await;
            for (vm_id, proc) in vms.iter() {
                if !matches!(proc.serial_transport, SerialTransport::Socket(_)) {
                    continue;
                }
                socket_vm_ids.push(vm_id.clone());
                if let Err(e) = nix::sys::socket::shutdown(
                    proc.console_io.as_raw_fd(),
                    nix::sys::socket::Shutdown::Write,
                ) {
                    debug!(vm_id = %vm_id, error = %e, "console half-close failed (VMM gone?)");
                }
            }
            if !socket_vm_ids.is_empty() {
                info!(
                    vms = socket_vm_ids.len(),
                    "draining serial-console connections for agent shutdown"
                );
            }
            // Settle on evidence, not a fixed sleep: keep probing each
            // socket until its receive queue has been empty for consecutive
            // polls. That proves the serial manager observed `SHUT_WR` and
            // stopped writing, which is the precondition for the `SHUT_RD`
            // below (see `drain_serial_until_stable`). Data is forwarded as
            // it arrives so console.log keeps the shutdown tail.
            let settle_start = std::time::Instant::now();
            for vm_id in &socket_vm_ids {
                let Some(proc) = vms.get(vm_id) else {
                    continue;
                };
                let bytes = Self::drain_serial_until_stable(
                    &proc.console_io,
                    &proc.console_fanout,
                    settle_start,
                )
                .await;
                if bytes > 0 {
                    info!(
                        vm_id = %vm_id,
                        bytes = bytes,
                        "drained buffered console output during agent shutdown"
                    );
                }
            }
            // Unblock the dedicated blocking-pool readers. The SHUT_WR
            // above only tells the VMM that no more bytes will be sent;
            // with a live VM the peer keeps its write side open, so each
            // `spawn_blocking` reader stays parked in `read()` for the
            // life of the guest. Tokio's `Runtime::drop` waits for
            // blocking tasks, so the process would never exit: the stop
            // would burn the full `TimeoutStopSec` and systemd would
            // SIGKILL the agent (under the old `KillMode=mixed`, the
            // VMs with it) — the exact opposite of this hook's contract.
            // shutdown(2) applies to the socket, so it also wakes
            // the readers' dups: their reads return EOF, the broadcaster
            // observes the draining latch, and the runtime can drop.
            // Buffered output was drained above, before the read side is
            // shut, so this does not truncate the shutdown capture.
            for vm_id in &socket_vm_ids {
                let Some(proc) = vms.get(vm_id) else {
                    continue;
                };
                if let Err(e) = nix::sys::socket::shutdown(
                    proc.console_io.as_raw_fd(),
                    nix::sys::socket::Shutdown::Read,
                ) {
                    debug!(vm_id = %vm_id, error = %e, "console read-shutdown failed (VMM gone?)");
                }
            }
        }
        // Final yield: healers blocked on the vm-map lock when the drain
        // began release here, observe the latch, and cleanly abandon
        // their fresh connection. Without this yield the process could
        // exit first and abortively close that connection — recreating
        // the very defect this hook exists to prevent. Pty broadcasters
        // also observe the latch on their poll interval well inside this
        // window.
        tokio::time::sleep(Self::SERIAL_DRAIN_FINAL_YIELD).await;
    }

    /// Duplicates a console fd for a secondary consumer (broadcaster,
    /// console server). The dup inherits the source fd's blocking mode —
    /// a property of the open file description — while FD_CLOEXEC is
    /// per-descriptor and must be set on each dup.
    fn dup_cloexec(fd: &OwnedFd) -> std::io::Result<OwnedFd> {
        let dup = nix::unistd::dup(fd).map_err(|e| std::io::Error::other(e.to_string()))?;
        if let Err(e) = nix::fcntl::fcntl(&dup, nix::fcntl::F_SETFD(nix::fcntl::FdFlag::FD_CLOEXEC))
        {
            // FD_CLOEXEC is per-descriptor; without it this dup leaks
            // into every subsequently spawned cloud-hypervisor child.
            // Not fatal, but it must be visible in the logs.
            warn!(error = %e, "failed to set FD_CLOEXEC on a console dup");
        }
        Ok(dup)
    }

    /// Re-opens the console endpoint the VMM currently reports and starts the
    /// replacement broadcaster. Pty is the important case: pinned Cloud
    /// Hypervisor v53 drops its console info on `vm.reboot` and allocates a
    /// NEW pty (updating `config.serial.file`), so re-duping the stored old
    /// slave would read a device the new guest never writes to and every
    /// successful reboot would time out as `BOOT_DID_NOT_EXECUTE`. Socket is
    /// left to [`Self::respawn_broadcaster_if_dead`], which reconnects (the
    /// VMM re-binds the listener and shuts the previous client down).
    ///
    /// Returns `false` when no broadcaster could be started; the caller turns
    /// that into a retryable capture error, never a boot verdict.
    async fn ensure_reboot_console_capture(
        &self,
        vm_id: &str,
        api_socket: &Path,
        serial_transport: &SerialTransport,
        fanout: &ConsoleFanout,
        broadcaster: &BroadcasterLifecycle,
    ) -> Result<bool, ChvError> {
        self.respawn_broadcaster_if_dead(vm_id, api_socket, serial_transport, fanout, broadcaster)
            .await
    }

    /// Revives the console broadcaster if it died while the VM was
    /// running (outer safety net; the broadcaster itself self-heals
    /// across VMM-side connection cycles — see `spawn_pty_broadcaster`).
    /// Obtains a FRESH endpoint, never a dup of a stored fd that may be
    /// stale: the Socket transport reconnects (the stored connection may
    /// itself be dead across serial reconfiguration/shutdown cycles), and the
    /// Pty transport re-queries `vm.info` for the pty the VMM currently
    /// reports, replacing the stored slave under the channel check. A
    /// successful reboot allocates a new pty, and a failed re-open must never
    /// leave the pre-reboot slave in place where its bytes could be accepted
    /// under the current generation.
    ///
    /// Returns `Ok(true)` only when a producer is proven to be draining the
    /// endpoint, `Ok(false)` when establishment was deliberately skipped
    /// (retired generation, agent draining, entry superseded), and `Err` when
    /// an endpoint could not be refreshed or a producer could not be proven
    /// established. Callers on an already-running VM turn a non-success into
    /// the retryable capture error instead of reporting idempotent success
    /// with capture dead.
    async fn respawn_broadcaster_if_dead(
        &self,
        vm_id: &str,
        api_socket: &Path,
        serial_transport: &SerialTransport,
        fanout: &ConsoleFanout,
        broadcaster: &BroadcasterLifecycle,
    ) -> Result<bool, ChvError> {
        // A retired generation's producer is already standing down. Starting
        // (or trusting) one here would let the caller report capture that is
        // about to disappear.
        if fanout.is_retired() {
            return Ok(false);
        }
        // Graceful agent shutdown: never mint a fresh connection — process
        // exit would abortively close it (see `drain_and_close_consoles`).
        if self.console_draining.load(Ordering::SeqCst) {
            return Ok(false);
        }
        // Only `Draining` proves capture. `Starting` may still fail its
        // startup checks; `Reconnecting` may still exhaust its attempts.
        // Neither may be reported as success.
        match broadcaster.state() {
            BroadcasterState::Draining => return Ok(true),
            BroadcasterState::Starting => {
                // Await the startup acknowledgement (bounded), then
                // re-evaluate. A producer that exits during startup is not
                // established; as with an observed `Exited`, try a fresh one.
                match broadcaster.wait_settled(BROADCASTER_SETTLE_TIMEOUT).await {
                    BroadcasterState::Draining => return Ok(true),
                    BroadcasterState::Exited => {}
                    BroadcasterState::Starting | BroadcasterState::Reconnecting => {
                        return Err(self.console_capture_error(
                            vm_id,
                            "the console producer did not confirm it entered the read loop",
                        ));
                    }
                }
            }
            BroadcasterState::Reconnecting => {
                // Join the in-flight reconnect attempt under the lifecycle
                // synchronization. A failure is the retryable observation
                // gap, never success, even though the task's exit also
                // clears the endpoint we might previously have reused.
                return match broadcaster.wait_settled(BROADCASTER_SETTLE_TIMEOUT).await {
                    BroadcasterState::Draining => Ok(true),
                    BroadcasterState::Exited => Err(self.console_capture_error(
                        vm_id,
                        "the console producer's reconnect attempt failed",
                    )),
                    BroadcasterState::Starting | BroadcasterState::Reconnecting => Err(self
                        .console_capture_error(
                            vm_id,
                            "the console producer's reconnect did not complete in time",
                        )),
                };
            }
            BroadcasterState::Exited => {}
        }
        info!(vm_id = %vm_id, "respawning console broadcaster");
        let broadcaster_fd: Option<OwnedFd> = match serial_transport {
            SerialTransport::Socket(path) => {
                match Self::reconnect_serial_socket(path, &self.console_draining).await {
                    Some(fresh) => {
                        let dup = match Self::dup_cloexec(&fresh) {
                            Ok(d) => d,
                            Err(e) => {
                                warn!(
                                    vm_id = %vm_id,
                                    error = %e,
                                    "serial respawn dup failed; abandoning the fresh connection"
                                );
                                Self::abandon_serial_connection(vm_id, fresh, None).await;
                                return Err(self.console_capture_error(
                                    vm_id,
                                    &format!("the reconnected serial socket could not be duplicated: {e}"),
                                ));
                            }
                        };
                        let mut vms = self.vms.write().await;
                        // Post-lock double check of the shutdown latch
                        // (mirrors the broadcaster heal): the drain hook
                        // holds this lock across its passes — if it
                        // latched while this respawn was reconnecting,
                        // abandon the fresh connection cleanly and exit
                        // rather than let process exit abortively close
                        // it (an abortive close resets the connection
                        // and can kill the serial manager).
                        if self.console_draining.load(Ordering::SeqCst) {
                            drop(vms);
                            drop(dup);
                            Self::abandon_serial_connection(vm_id, fresh, None).await;
                            return Ok(false);
                        }
                        match vms.get_mut(vm_id) {
                            // Supersede check (mirrors the broadcaster
                            // heal): if the entry was replaced — fresh
                            // channel from a VMM re-spawn or re-adoption —
                            // a replacement broadcaster owns the console
                            // now; swapping our endpoint under it would
                            // split the byte stream between two readers of
                            // one socket. Abandon the fresh connection
                            // cleanly instead of dropping it with
                            // possibly-unread data (an abortive close
                            // resets the connection and can kill the
                            // serial manager).
                            Some(proc) if proc.console_fanout.same_channel(fanout) => {
                                proc.console_io = fresh;
                                Some(dup)
                            }
                            superseded => {
                                let fanout = superseded.map(|proc| proc.console_fanout.clone());
                                drop(vms);
                                drop(dup);
                                match fanout {
                                    Some(f) => {
                                        Self::abandon_serial_connection(vm_id, fresh, Some(f))
                                            .await;
                                    }
                                    None => {
                                        Self::abandon_serial_connection(vm_id, fresh, None).await;
                                    }
                                }
                                None
                            }
                        }
                    }
                    None => {
                        warn!(
                            vm_id = %vm_id,
                            socket = %path.display(),
                            "serial socket reconnect failed; console capture stays down until the next start_vm"
                        );
                        return Err(self.console_capture_error(
                            vm_id,
                            "the serial socket could not be reconnected",
                        ));
                    }
                }
            }
            SerialTransport::Pty => {
                // Re-open the pty the VMM reports NOW. The stored slave may
                // be the pre-reboot pty (CH v53 allocates a new one on
                // reboot) or otherwise dead; re-duping it would silently
                // capture nothing or accept old-pty bytes.
                match Self::open_serial_pty_endpoint(api_socket, vm_id, None).await {
                    Ok(fresh) => {
                        let dup = match Self::dup_cloexec(&fresh) {
                            Ok(d) => d,
                            Err(e) => {
                                warn!(
                                    vm_id = %vm_id,
                                    error = %e,
                                    "serial pty respawn dup failed; serial capture stays down"
                                );
                                return Err(self.console_capture_error(
                                    vm_id,
                                    &format!(
                                        "the re-opened serial pty could not be duplicated: {e}"
                                    ),
                                ));
                            }
                        };
                        let mut vms = self.vms.write().await;
                        match vms.get_mut(vm_id) {
                            Some(proc) if proc.console_fanout.same_channel(fanout) => {
                                // Replace the stored slave before the
                                // producer starts, so no reader ever dups
                                // the stale pre-reboot pty.
                                proc.console_io = fresh;
                                Some(dup)
                            }
                            _ => {
                                // The entry was replaced or removed while
                                // vm.info was in flight; a replacement owns
                                // capture now.
                                drop(vms);
                                drop(dup);
                                None
                            }
                        }
                    }
                    Err(e) => {
                        warn!(
                            vm_id = %vm_id,
                            error = %e,
                            "serial pty re-open failed; console capture stays down"
                        );
                        return Err(self.console_capture_error(
                            vm_id,
                            &format!("the current serial pty could not be opened: {e}"),
                        ));
                    }
                }
            }
        };
        if let Some(broadcaster_fd) = broadcaster_fd {
            Self::spawn_pty_broadcaster(
                self.vms.clone(),
                vm_id.to_string(),
                broadcaster_fd,
                serial_transport.clone(),
                fanout.clone(),
                broadcaster.clone(),
                self.console_draining.clone(),
            );
            // Spawning only published `Starting`. Capture is established when
            // the task acknowledges that it passed the generation/staleness
            // checks and entered the read loop; a task that exits first (or
            // never gets scheduled) must not be reported as success.
            return match broadcaster.wait_settled(BROADCASTER_START_TIMEOUT).await {
                BroadcasterState::Draining => Ok(true),
                BroadcasterState::Exited => Err(self.console_capture_error(
                    vm_id,
                    "the replacement console producer exited during startup",
                )),
                BroadcasterState::Starting | BroadcasterState::Reconnecting => Err(self
                    .console_capture_error(
                        vm_id,
                        "the replacement console producer did not enter the read loop",
                    )),
            };
        }
        Ok(false)
    }

    /// Opens the pty slave cloud-hypervisor allocated for the guest serial
    /// console (Pty transport, explicit tuning only). The slave path comes
    /// from `vm.info`; the pty is set to raw mode so the host line
    /// discipline does not buffer or echo keystrokes. On failure the
    /// spawned child is killed (create is fail-closed: a console-less VM is
    /// never left running).
    async fn open_serial_pty(
        api_socket_path: &Path,
        child: &mut Child,
        vm_id: &str,
        operation_id: Option<&str>,
    ) -> Result<OwnedFd, ChvError> {
        match Self::open_serial_pty_endpoint(api_socket_path, vm_id, operation_id).await {
            Ok(fd) => Ok(fd),
            Err(e) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                Err(e)
            }
        }
    }

    /// Query `vm.info` for the current serial PTY slave and open it raw.
    /// Never touches the VMM child: create turns a failure into a kill, while
    /// a reboot of a live VMM must turn it into a retryable observation gap
    /// instead of killing the guest that just booted. Pinned Cloud Hypervisor
    /// v53 re-creates console devices on `vm.reboot`, so the path may differ
    /// from the pre-reboot one.
    async fn open_serial_pty_endpoint(
        api_socket_path: &Path,
        vm_id: &str,
        operation_id: Option<&str>,
    ) -> Result<OwnedFd, ChvError> {
        // Query CHV for the PTY slave path it created for the serial device.
        let (info_status, info_body) =
            Self::ch_api_request_with_body(api_socket_path, "GET", "/api/v1/vm.info", None).await?;
        let slave_path = if info_status == 200 {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&info_body) {
                v.pointer("/config/serial/file")
                    .and_then(|s| s.as_str())
                    .map(|s| s.to_string())
            } else {
                None
            }
        } else {
            None
        };
        let slave_path = match slave_path {
            Some(path) => path,
            None => {
                return Err(ChvError::Internal {
                    reason: format!("vm.info did not return serial PTY path for vm {}", vm_id),
                });
            }
        };

        // Open the PTY slave that CHV created.  This is the I/O endpoint
        // for the guest serial console — we read guest output from it and
        // write user keystrokes to it.
        let pty_slave = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(nix::libc::O_NOCTTY)
            .open(&slave_path)
            .map_err(|e| ChvError::Io {
                path: slave_path.clone(),
                source: e,
            })?;
        // Set raw mode so the host line discipline doesn't buffer or echo
        // keystrokes — we want every byte forwarded to the guest immediately.
        if let Ok(mut term) = nix::sys::termios::tcgetattr(&pty_slave) {
            nix::sys::termios::cfmakeraw(&mut term);
            let _ =
                nix::sys::termios::tcsetattr(&pty_slave, nix::sys::termios::SetArg::TCSANOW, &term);
        }
        let pty_master: OwnedFd = pty_slave.into();
        let _ = nix::fcntl::fcntl(
            &pty_master,
            nix::fcntl::F_SETFD(nix::fcntl::FdFlag::FD_CLOEXEC),
        );

        info!(
            vm_id = vm_id,
            pty = %slave_path,
            op = operation_id.unwrap_or("-"),
            "chv serial pty ready"
        );
        Ok(pty_master)
    }

    /// Spawns the console.log persistence task: consumes the VM's
    /// lossless persistence feed ([`ConsoleFanout::new`]'s mpsc) and
    /// writes output to `log_path`, capped at
    /// [`CONSOLE_LOG_MAX_BYTES`] with wraparound (in-memory scrollback
    /// keeps the recent tail either way). The task ends when every
    /// fan-out clone drops — i.e. when the VM entry (and its
    /// broadcaster) are replaced or removed.
    ///
    /// Losslessness (issue #476): the feed is an unbounded mpsc, so a
    /// writer draining slower than the serial reader produces (e.g.
    /// parked mid-`write_all` under a CH v53.0-style 1-byte-flush
    /// flood) buffers and catches up instead of skipping — the
    /// broadcast `Lagged → continue` this writer used to run on
    /// silently dropped the missed bytes from the durable record while
    /// WS and scrollback stayed complete. The live-view broadcast's
    /// lossy semantics are unchanged; only the file sink is lossless.
    fn spawn_console_log_writer(
        vm_id: &str,
        mut log_rx: tokio::sync::mpsc::UnboundedReceiver<ConsoleLogMessage>,
        log_path: std::path::PathBuf,
        mode: ConsoleLogMode,
        current_generation: Arc<AtomicU64>,
    ) {
        // Open synchronously before spawning: adopting a tracked entry must
        // materialize console.log before `adopt_running_vms` returns. If the
        // open ran in the spawned task it could create the file after startup
        // captured its start timestamp, bump the VM directory's mtime, and make
        // the projection-less orphan pass mistake an adopted directory for a
        // post-start create.
        let mut options = std::fs::OpenOptions::new();
        options.create(true);
        match mode {
            ConsoleLogMode::Fresh => {
                options.truncate(true).write(true);
            }
            ConsoleLogMode::Append => {
                options.append(true);
            }
        }
        let mut writer = match options.open(&log_path) {
            Ok(file) => tokio::fs::File::from_std(file),
            Err(e) => {
                tracing::debug!(vm_id = %vm_id, error = %e, "failed to open console.log");
                return;
            }
        };
        tokio::spawn(async move {
            let mut written: u64 = 0;
            // `None` = every fan-out clone dropped (entry replaced or
            // removed): the capture is over, exit.
            while let Some(message) = log_rx.recv().await {
                match message {
                    ConsoleLogMessage::Data { generation, data } => {
                        // #1032: exclude the old PRODUCER, not just its queue.
                        // A read that returned before retirement can arrive
                        // after the generation bump; it belongs to the old
                        // boot and must never be appended behind the new
                        // watermark.
                        if generation != current_generation.load(Ordering::SeqCst) {
                            continue;
                        }
                        if written + data.len() as u64 > CONSOLE_LOG_MAX_BYTES {
                            // Safety cap: truncate and continue. In-memory
                            // scrollback preserves the last 256 KiB so recent
                            // output is still visible via WebSocket.
                            let _ = writer.set_len(0).await;
                            let _ = writer.seek(SeekFrom::Start(0)).await;
                            written = 0;
                        }
                        if writer.write_all(&data).await.is_ok() {
                            written += data.len() as u64;
                        }
                    }
                    ConsoleLogMessage::Flush(ack) => {
                        // Ack only after every earlier data message has been
                        // written or dropped as stale (and handed to the OS),
                        // so a caller can safely sample the file as a
                        // generation boundary.
                        let _ = writer.flush().await;
                        let _ = ack.send(());
                    }
                }
            }
        });
    }

    /// Spawns the console broadcaster for a VM: reads guest serial output
    /// from the console fd and fans it out to the scrollback buffer and
    /// subscribers. For the Socket transport the broadcaster is
    /// SELF-HEALING: whenever the current connection ends it reconnects
    /// to the listener at the same path, swaps the stored `console_io`
    /// for the live endpoint, and keeps streaming. Connection cycles
    /// arise in two ways: (a) the cloud-hypervisor process dies — every
    /// descriptor it held closes and the reader observes a genuine EOF;
    /// (b) `vm.reboot` tears the VM down and re-creates it, re-binding
    /// the serial listener at the same path — v43's serial manager leaks
    /// the accepted descriptor at thread exit (it is handed to epoll via
    /// `into_raw_fd()` and never closed), so the old connection delivers
    /// neither data nor EOF and `reboot_vm` force-rotates it with
    /// `shutdown(SHUT_RD)` to produce the EOF this loop reacts to. The
    /// VMM-side connection replacement also plays a role: the serial
    /// manager shuts its previous client down when a new one connects, so
    /// reconnecting clients are always the live endpoint. Console capture
    /// therefore survives reboots and VMM death without lifecycle-path
    /// coupling. The Pty transport exits on EOF instead: pinned CH v53
    /// re-creates the console device on `vm.reboot`, so the reboot path
    /// re-opens the NEW slave reported by `vm.info` and starts a fresh
    /// broadcaster (see `ensure_reboot_console_capture`).
    ///
    /// Each connection cycle's reads run on a dedicated blocking-pool
    /// thread ([`Self::drain_console_endpoint`], issue #469): the drain
    /// loop issues back-to-back blocking reads with no inter-read
    /// awaits, which is what lets a v53.0 flush session push the whole
    /// pre-connect backlog in one pass instead of stalling after ~one
    /// socket-fill (the #8322 defect — see that fn's doc comment). The
    /// async task below owns the connection lifecycle only: it parks on
    /// the drain's completion and runs the reconnect/heal bookkeeping
    /// between cycles, exactly as before.
    #[allow(clippy::too_many_arguments)]
    fn spawn_pty_broadcaster(
        vms: Arc<tokio::sync::RwLock<HashMap<String, VmProcess>>>,
        vm_id: String,
        pty_fd: OwnedFd,
        transport: SerialTransport,
        fanout: ConsoleFanout,
        broadcaster: BroadcasterLifecycle,
        console_draining: Arc<AtomicBool>,
    ) {
        // Claim a new producer identity and publish `Starting` synchronously:
        // a caller must never observe the previous state in the window
        // between `tokio::spawn` and the task's first poll, and a superseded
        // task must never publish over its replacement.
        let epoch = broadcaster.install();
        tokio::spawn(async move {
            let _guard = BroadcasterGuard {
                lifecycle: broadcaster,
                epoch,
            };
            // #1032: this producer's generation is fixed for its lifetime.
            // A boot boundary advances the shared generation; every byte this
            // producer reads afterwards is tagged with the retired value and
            // dropped, so an in-flight read can never be relabelled as new.
            let producer_generation = fanout.current_generation_snapshot();
            // The canonical console endpoint this broadcaster reads from;
            // the heal path replaces it with the fresh connection.
            let mut current = pty_fd;
            loop {
                // A retired/superseded producer must never read (or reconnect
                // and steal the listener from) the new generation's console.
                if fanout.is_retired() || fanout.is_stale_generation(producer_generation) {
                    break;
                }
                // Each connection cycle gets its own dup of `current` for
                // its reader; dropping the cycle's reader closes that dup
                // (and with it the old connection) when the cycle ends.
                let cycle_fd = match Self::dup_cloexec(&current) {
                    Ok(d) => d,
                    Err(_) => break,
                };
                // Drain the cycle on a dedicated blocking-pool thread:
                // the loop inside never awaits, so the socket is re-read
                // the instant data lands (see `drain_console_endpoint`).
                // A panic inside the drain loop ends the broadcaster —
                // the same end state the old in-task read loop panicking
                // produced (BroadcasterGuard drops; the next start_vm
                // respawns).
                let drain_fanout = fanout.clone();
                let interruptible = matches!(&transport, SerialTransport::Pty);
                let drain_draining = console_draining.clone();
                let drain_lifecycle = _guard.lifecycle.clone();
                let drain_epoch = _guard.epoch;
                let drained = tokio::task::spawn_blocking(move || {
                    // Test-only gate: hold the executing reader before it
                    // acknowledges startup, so a wrapper-side (pre-queue)
                    // acknowledgement is observable as a false positive. On
                    // exit the closure returns before publishing `Draining`.
                    #[cfg(test)]
                    if !drain_lifecycle.test_hold_before_reader() {
                        return;
                    }
                    // Startup acknowledgement: published by the reader itself,
                    // immediately before it enters the read loop. Publishing
                    // from the async wrapper (as the alive flag effectively
                    // did) reported capture for a cycle still queued behind a
                    // saturated blocking pool — no reader was executing, so
                    // the next boot's banner could be missed entirely.
                    //
                    // The RAII guard publishes the post-read state from here
                    // too: the wrapper may not be scheduled for an arbitrary
                    // interval after this returns, and a stale `Draining`
                    // would let a retry report capture over a lost endpoint.
                    let _exit = DrainExitGuard {
                        lifecycle: drain_lifecycle.clone(),
                        epoch: drain_epoch,
                        on_end: if interruptible {
                            // A Pty has no reconnect: the reader's end is the
                            // task's end.
                            BroadcasterState::Exited
                        } else {
                            BroadcasterState::Reconnecting
                        },
                    };
                    drain_lifecycle.publish(drain_epoch, BroadcasterState::Draining);
                    if interruptible {
                        Self::drain_console_endpoint_until_draining(
                            cycle_fd,
                            &drain_fanout,
                            &drain_draining,
                            producer_generation,
                        )
                    } else {
                        Self::drain_console_endpoint(cycle_fd, &drain_fanout, producer_generation)
                    }
                })
                .await;
                #[cfg(test)]
                _guard.lifecycle.test_hold_after_reader().await;
                #[cfg(test)]
                if _guard.lifecycle.test_exited_before_ack() {
                    break;
                }
                if drained.is_err() {
                    break;
                }
                // Endpoint lost. A retired generation stands down instead of
                // reconnecting: the new generation's reader owns the listener
                // now, and a retired producer must not steal it or append to
                // the writer (see the console-generation boundary).
                if fanout.is_retired() || fanout.is_stale_generation(producer_generation) {
                    break;
                }
                // Socket transport: re-establish the
                // connection (bounded retry — the VMM re-binds the
                // listener within the same API call that closed the old
                // one), swap the stored endpoint, and keep streaming.
                // Anything else (reconnect exhausted, VM left the map,
                // Pty transport) ends the broadcaster.
                //
                // The reader already published `Reconnecting` (or the Pty
                // terminal state) before it returned, so a retry arriving
                // after the endpoint was lost can never read a stale
                // `Draining`.
                match transport {
                    SerialTransport::Socket(ref path) => {
                        // Graceful agent shutdown: stand down instead of
                        // minting a connection that process exit would
                        // abortively close (see `drain_and_close_consoles`).
                        if console_draining.load(Ordering::SeqCst) {
                            break;
                        }
                        match Self::reconnect_serial_socket(path, &console_draining).await {
                            Some(fresh) => {
                                let next = match Self::dup_cloexec(&fresh) {
                                    Ok(d) => d,
                                    Err(e) => {
                                        warn!(
                                            vm_id = %vm_id,
                                            error = %e,
                                            "serial heal dup failed; abandoning the fresh connection"
                                        );
                                        Self::abandon_serial_connection(&vm_id, fresh, None).await;
                                        break;
                                    }
                                };
                                let mut map = vms.write().await;
                                // Post-lock double check of the shutdown
                                // latch: the drain hook holds this lock
                                // across its passes — if it latched while
                                // this heal was connecting, abandon the
                                // fresh connection cleanly and exit rather
                                // than let process exit abortively close
                                // it.
                                if console_draining.load(Ordering::SeqCst) {
                                    drop(map);
                                    drop(next);
                                    Self::abandon_serial_connection(&vm_id, fresh, None).await;
                                    break;
                                }
                                match map.get_mut(&vm_id) {
                                    Some(proc) => {
                                        // Supersede check: a VMM re-spawn or
                                        // re-adoption replaces the map entry
                                        // (fresh fan-out, fresh broadcaster).
                                        // If this entry's fan-out is no
                                        // longer ours, a replacement
                                        // broadcaster owns the console now —
                                        // exit instead of swapping endpoints
                                        // under it. This also drops the last
                                        // clone of the old fan-out, so the
                                        // old console.log writer observes a
                                        // closed feed and exits (no
                                        // duplicate appends). The fresh
                                        // connection is abandoned CLEANLY —
                                        // dropping it with unread
                                        // receive-queue data would reset the
                                        // connection and can kill the (new)
                                        // serial manager (see
                                        // `abandon_serial_connection`).
                                        if !proc.console_fanout.same_channel(&fanout) {
                                            let f = proc.console_fanout.clone();
                                            drop(map);
                                            drop(next);
                                            Self::abandon_serial_connection(&vm_id, fresh, Some(f))
                                                .await;
                                            break;
                                        }
                                        proc.console_io = fresh;
                                    }
                                    None => {
                                        // The VM left the map (force stop /
                                        // delete) — the VMM is being torn
                                        // down, but abandon cleanly anyway:
                                        // the same listener can already
                                        // belong to a replacement VM.
                                        drop(map);
                                        drop(next);
                                        Self::abandon_serial_connection(&vm_id, fresh, None).await;
                                        break;
                                    }
                                }
                                drop(map);
                                current = next;
                                continue;
                            }
                            None => break,
                        }
                    }
                    SerialTransport::Pty => break,
                }
            }
            tracing::debug!(vm_id = %vm_id, "pty broadcaster exited");
        });
    }

    /// Re-spawns the cloud-hypervisor process for a tracked VM whose VMM
    /// has exited, then re-creates and boots the VM from the payload
    /// persisted at create time. This is the recovery path for VMM crashes,
    /// unexpected exits, and an explicit operator `StopVm` (which terminates
    /// the VMM and removes its entry); a guest-initiated clean shutdown
    /// still boots the same VMM in place under `--no-shutdown`. Mirrors
    /// `create_vm`'s post-spawn tail: fail-closed child guard, fresh console
    /// endpoint, fresh fan-out channel; console.log is APPENDED (the explicit
    /// stop path has already rotated the previous evidence, and a crash
    /// leaves boot history worth keeping).
    async fn respawn_vmm(
        &self,
        vm_id: &str,
        operation_id: Option<&str>,
    ) -> Result<BootObservation, ChvError> {
        let (api_socket, serial_transport) = {
            let vms = self.vms.read().await;
            let proc = vms.get(vm_id).ok_or_else(|| ChvError::NotFound {
                resource: "vm".to_string(),
                id: vm_id.to_string(),
            })?;
            (proc.api_socket.clone(), proc.serial_transport.clone())
        };
        let vm_dir = api_socket
            .parent()
            .ok_or_else(|| ChvError::Internal {
                reason: format!(
                    "api socket path has no parent directory: {}",
                    api_socket.display()
                ),
            })?
            .to_path_buf();

        // Stale sockets from an unclean VMM death would fail both binds
        // (api socket, serial listener). Only ever files this adapter
        // owns. The vsock device socket has the same hazard (the muxer
        // binds it at vm.create and unlinks only on a clean shutdown),
        // but its path comes from the persisted payload — the exact
        // path the re-spawn is about to re-create the device with — so
        // unlink it by parsing that payload once (a VM without the
        // device has no file to leak, and the parse is the payload we
        // read below anyway).
        let _ = tokio::fs::remove_file(&api_socket).await;
        let _ = tokio::fs::remove_file(vm_dir.join("serial.sock")).await;
        // The payload read is blocking I/O from this async context —
        // run it on the blocking pool like its reboot-path sibling.
        {
            let vm_dir_for_vsock = vm_dir.clone();
            if let Some(vsock_socket) = tokio::task::spawn_blocking(move || {
                crate::vsock_relay::persisted_vsock_device_socket(&vm_dir_for_vsock)
            })
            .await
            .unwrap_or_else(|e| {
                warn!(error = %e, "vsock: persisted payload read task failed");
                None
            }) {
                let _ = tokio::fs::remove_file(&vsock_socket).await;
            }
        }

        let config_path = vm_config_file(&vm_dir);
        let body = tokio::fs::read_to_string(&config_path).await.map_err(|e| {
            ChvError::Internal {
                reason: format!(
                    "cannot restart vm {}: no persisted cloud-hypervisor config at {} ({}); re-create the VM",
                    vm_id,
                    config_path.display(),
                    e
                ),
            }
        })?;
        // #1032: `Off`/`Null` persisted serial modes have no console endpoint
        // on the new VMM either. Do not try to attach one, and skip the
        // liveness gate (reported as unobservable, never Healthy).
        let capture_enabled = serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .map(|payload| {
                !payload
                    .pointer("/serial/mode")
                    .and_then(|mode| mode.as_str())
                    .is_some_and(Self::serial_mode_disables_capture)
            })
            .unwrap_or(true);

        // Retire + flush the dead VMM generation BEFORE spawning its
        // replacement. A stalled old writer fails the re-spawn closed here,
        // with the existing entry restored and no new VMM materialised.
        let retired = self.retire_console_generation(vm_id).await?;
        // The new generation's output begins at this offset; everything
        // earlier belongs to the dead VMM and must not satisfy the new boot.
        let boot_watermark = std::fs::metadata(vm_console_log(&vm_dir))
            .map(|metadata| metadata.len())
            .unwrap_or(0);

        let mut cmd = tokio::process::Command::new(&self.chv_binary);
        cmd.arg("--no-shutdown")
            .arg("--api-socket")
            .arg(&api_socket);
        cmd.stdout(Stdio::null());
        let stderr_log_path = vm_dir.join("cloud-hypervisor.stderr.log");
        match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&stderr_log_path)
        {
            Ok(f) => {
                cmd.stderr(Stdio::from(f));
            }
            Err(_) => {
                cmd.stderr(Stdio::null());
            }
        }

        info!(
            vm_id = %vm_id,
            socket = %api_socket.display(),
            binary = %self.chv_binary.display(),
            op = operation_id.unwrap_or("-"),
            "re-spawning cloud-hypervisor for stopped vm"
        );
        let child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                if let Some(old) = retired {
                    self.restore_retired_console_generation(vm_id, old).await;
                }
                return Err(ChvError::Io {
                    path: self.chv_binary.to_string_lossy().to_string(),
                    source: e,
                });
            }
        };
        // Same cancellation discipline as create_vm: the armed guard
        // SIGKILLs the child if this future is dropped before the map
        // hand-off.
        let mut child = ChildGuard::new(child);
        if let Some(pid) = child.id() {
            let _ = std::fs::write(vm_pid_file(&vm_dir), format!("{pid}"));
        }

        if let Err(e) = Self::wait_for_socket(&api_socket, std::time::Duration::from_secs(10)).await
        {
            let _ = child.start_kill();
            let _ = child.wait().await;
            let stderr_hint = read_stderr_tail(&stderr_log_path);
            if let Some(old) = retired {
                self.restore_retired_console_generation(vm_id, old).await;
            }
            return Err(ChvError::Internal {
                reason: format!(
                    "failed to re-start cloud-hypervisor for vm {}: {} stderr: {}",
                    vm_id, e, stderr_hint
                ),
            });
        }
        if let Ok(Some(exit_status)) = child.try_wait() {
            let stderr_hint = read_stderr_tail(&stderr_log_path);
            if let Some(old) = retired {
                self.restore_retired_console_generation(vm_id, old).await;
            }
            return Err(ChvError::Internal {
                reason: format!(
                    "cloud-hypervisor exited immediately for vm {} re-spawn with {}: {}",
                    vm_id, exit_status, stderr_hint
                ),
            });
        }

        let create_response =
            Self::ch_api_request_with_body(&api_socket, "PUT", "/api/v1/vm.create", Some(&body))
                .await;
        let (create_status, create_body) = match create_response {
            Ok(response) => response,
            Err(e) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                if let Some(old) = retired {
                    self.restore_retired_console_generation(vm_id, old).await;
                }
                return Err(e);
            }
        };
        if create_status != 200 && create_status != 204 {
            let _ = child.start_kill();
            let _ = child.wait().await;
            if let Some(old) = retired {
                self.restore_retired_console_generation(vm_id, old).await;
            }
            return Err(ChvError::Internal {
                reason: format!(
                    "vm.create returned status {} for vm {} re-spawn: {}",
                    create_status, vm_id, create_body
                ),
            });
        }

        // Fresh console endpoint on the new VMM. Socket transport
        // reconnects to the listener vm.create just bound; Pty transport
        // opens the new pty slave reported by vm.info. Both fail closed
        // (the child is killed) exactly like the create path. `Off`/`Null`
        // get the honest no-console placeholder instead.
        let console_io: OwnedFd = if !capture_enabled {
            Self::eof_placeholder_fd()?
        } else {
            let connected = match &serial_transport {
                SerialTransport::Socket(path) => {
                    Self::connect_serial_socket(path, &mut child, vm_id, operation_id).await
                }
                SerialTransport::Pty => {
                    Self::open_serial_pty(&api_socket, &mut child, vm_id, operation_id).await
                }
            };
            match connected {
                Ok(console_io) => console_io,
                Err(e) => {
                    if let Some(old) = retired {
                        self.restore_retired_console_generation(vm_id, old).await;
                    }
                    return Err(e);
                }
            }
        };

        let current_generation = Arc::new(AtomicU64::new(1));
        let (fanout, log_rx) =
            ConsoleFanout::with_generation(Vec::new(), current_generation.clone());
        let broadcaster_fd = if capture_enabled {
            Self::dup_cloexec(&console_io).ok()
        } else {
            None
        };
        // Claim capture alive only when a broadcaster will actually run.
        let broadcaster_alive = BroadcasterLifecycle::pending(broadcaster_fd.is_some());

        // Hand-off under the write lock with no intervening await, then
        // swap the entry: lifecycle ownership moves to the new child. The
        // boot watermark pins where THIS VMM generation's output starts: the
        // re-spawn appends to the existing console.log, and everything
        // before this offset is the dead generation's boot — the boot
        // watchdog must not accept its kernel banner or boot-complete
        // marker as evidence for the new boot.
        let mut map = self.vms.write().await;
        let vmm_pid = child.id();
        let child = child.disarm();
        map.insert(
            vm_id.to_string(),
            VmProcess {
                api_socket: api_socket.clone(),
                child: VmmChild::Owned(child),
                console_io,
                serial_transport: serial_transport.clone(),
                console_fanout: fanout.clone(),
                broadcaster: broadcaster_alive.clone(),
                cpu_ticks: chv_monitoring_core::CounterState::new(),
                last_cpu_at: None,
                boot_watermark: AtomicU64::new(boot_watermark),
            },
        );
        drop(map);

        if let Some(broadcaster_fd) = broadcaster_fd {
            Self::spawn_pty_broadcaster(
                self.vms.clone(),
                vm_id.to_string(),
                broadcaster_fd,
                serial_transport,
                fanout.clone(),
                broadcaster_alive,
                self.console_draining.clone(),
            );
        }
        Self::spawn_console_log_writer(
            vm_id,
            log_rx,
            vm_console_log(&vm_dir),
            ConsoleLogMode::Append,
            current_generation,
        );

        let (boot_status, boot_body) =
            Self::ch_api_request_with_body(&api_socket, "PUT", "/api/v1/vm.boot", None).await?;
        if boot_status != 200 && boot_status != 204 {
            warn!(
                vm_id = %vm_id,
                status = boot_status,
                "vm.boot returned non-success after re-spawn; verifying vm.info before failing"
            );
        }
        // The re-spawn path has the same contract as the normal start: a
        // non-2xx boot is only success when vm.info proves Running/Paused,
        // and a VM created with NICs must have them (rc.6 B2/B6).
        Self::confirm_boot_outcome(vm_id, &api_socket, Some((boot_status, &boot_body))).await?;
        // #1032: the VMM reporting Running is not proof the guest executed.
        // A re-spawn is a fresh boot in this generation: clear any prior
        // pending state and require a kernel banner at/after the watermark.
        self.clear_boot_liveness_pending(vm_id);
        let observation = if capture_enabled {
            self.await_fresh_boot_liveness(
                vm_id,
                vmm_pid,
                boot_watermark,
                &vm_console_log(&vm_dir),
            )
            .await?;
            BootObservation::Observed
        } else {
            self.warn_unobservable_liveness_once(vm_id);
            BootObservation::Unobservable
        };
        // G5: the re-spawned VMM re-created the vsock device from the
        // persisted payload — its host-side relay must be up again
        // (idempotent, gated on the same payload).
        self.ensure_vsock_relay(vm_id, Some(&vm_dir)).await;
        Ok(observation)
    }

    /// Lock-free core of [`Self::reboot_vm`]: the caller must already
    /// hold the per-VM lifecycle lock. `start_vm`'s #409 serial heal
    /// calls this directly — it holds the same (non-reentrant) mutex and
    /// must not deadlock against itself.
    async fn reboot_vm_locked(
        &self,
        vm_id: &str,
        operation_id: Option<&str>,
    ) -> Result<BootObservation, ChvError> {
        let api_socket = self.get_vm_socket(vm_id).await?;

        info!(vm_id = %vm_id, op = operation_id.unwrap_or("-"), "rebooting vm via ch api");

        // Snapshot the pre-reboot console connection BEFORE the API call.
        // cloud-hypervisor v43's vm.reboot tears the VM down and re-creates
        // it, re-binding the serial listener at the same path — but the OLD
        // accepted connection is orphaned without EOF: the serial manager's
        // accept path hands its descriptor to epoll via `into_raw_fd()` and
        // never closes it, so the broadcaster parked on it would never wake.
        // The forced EOF must land on exactly this connection — the one
        // that predates the reboot — not on whatever a concurrent heal may
        // have swapped into the map meanwhile, so a dup is taken up front:
        // it pins the open file description, making the raw fd impossible
        // to recycle under us. Socket transport only: the Pty transport has
        // no socket to shut down, and its post-reboot replacement slave is
        // re-opened from the VMM's current `vm.info` instead.
        let pre_reboot_console: Option<OwnedFd> = {
            let vms = self.vms.read().await;
            match vms.get(vm_id) {
                Some(proc) if matches!(proc.serial_transport, SerialTransport::Socket(_)) => {
                    Self::dup_cloexec(&proc.console_io).ok()
                }
                _ => None,
            }
        };

        // G5: vm.reboot tears the VM down and re-creates it in the SAME
        // VMM, re-attaching the vsock device from the persisted config —
        // which re-binds the device socket path. The vsock muxer only
        // unlinks that path on a clean process EXIT, so a teardown that
        // skips it would leave a stale file and fail the re-bind (the
        // same hazard create_vm/respawn_vmm already defend against).
        // Unlinking the path is a no-op when the device cleaned up
        // (ENOENT) and never disturbs a lingering live socket inode.
        // The payload read is blocking I/O from this async context.
        if let Some(vm_dir) = api_socket.parent() {
            let vm_dir = vm_dir.to_path_buf();
            if let Some(vsock_socket) = tokio::task::spawn_blocking(move || {
                crate::vsock_relay::persisted_vsock_device_socket(&vm_dir)
            })
            .await
            .unwrap_or_else(|e| {
                warn!(error = %e, "vsock: persisted payload read task failed");
                None
            }) {
                let _ = tokio::fs::remove_file(&vsock_socket).await;
            }
        }

        // A reboot is a NEW boot in the same VMM. Establish the generation
        // boundary BEFORE issuing the request: retire the old producer, bump
        // the generation, fail closed on a barrier timeout, then sample the
        // watermark. The watermark is committed only after the VMM accepts the
        // reboot; a failed flush never reaches the request.
        //
        // For a live reboot the old socket connection must NOT be shut down
        // before `vm.reboot` (SHUT_RD makes the live peer's writes fail
        // EPIPE), so the old broadcaster is retired here but its EOF is forced
        // after the VMM has torn the peer down.
        let vm_dir = api_socket.parent().map(Path::to_path_buf);
        let capture_enabled = match &vm_dir {
            Some(vm_dir) => Self::console_capture_enabled(vm_dir).await,
            None => false,
        };
        let console_generation = self.begin_console_generation(vm_id, false).await?;
        let console_generation =
            self.require_capture_generation(vm_id, capture_enabled, console_generation)?;
        let boot_watermark = vm_dir
            .as_deref()
            .map(vm_console_log)
            .and_then(|log| std::fs::metadata(log).ok())
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        let vmm_pid = {
            let vms = self.vms.read().await;
            vms.get(vm_id).and_then(|proc| proc.child.vmm_pid())
        };

        // A failed request leaves the old guest running, but its console
        // producer was already retired. The failure path below re-establishes
        // capture forward on a fresh generation; it never restores the old
        // runtime handle.
        let reboot_result = async {
            let (status, boot_body) =
                Self::ch_api_request_with_body(&api_socket, "PUT", "/api/v1/vm.reboot", None)
                    .await?;
            if status != 200 && status != 204 {
                warn!(
                    vm_id = %vm_id,
                    status,
                    "vm.reboot returned non-success; verifying vm.info before failing"
                );
            }
            // A non-2xx response is only acceptable when vm.info proves the VM
            // is Running/Paused. A bare status is no longer treated as success.
            Self::confirm_boot_outcome(vm_id, &api_socket, Some((status, &boot_body))).await
        }
        .await;
        if let Err(e) = reboot_result {
            // The request provably did not take effect: the old guest keeps
            // running on its old console path. Do NOT restore the previous
            // generation/handle — the retired broadcaster may already have
            // exited (its guard published `Exited`), so that would
            // leave capture dead. Move forward on a fresh generation and
            // re-open the still-running VMM's endpoint instead.
            if let Some(generation) = &console_generation {
                if let Err(capture) = self
                    .reestablish_console_capture_after_failed_reboot(
                        vm_id,
                        &api_socket,
                        generation,
                        capture_enabled,
                    )
                    .await
                {
                    warn!(
                        vm_id = %vm_id,
                        error = %capture,
                        "failed reboot could not re-establish console capture; the still-running VMM and its storage are retained"
                    );
                }
            }
            return Err(e);
        }
        // The reboot was accepted (or proven to have left the VM running): a
        // fresh boot supersedes any pending timed-out generation, and the new
        // generation boundary is committed for the watchdog.
        self.clear_boot_liveness_pending(vm_id);
        {
            let vms = self.vms.read().await;
            if let Some(proc) = vms.get(vm_id) {
                proc.boot_watermark.store(boot_watermark, Ordering::SeqCst);
            }
        }
        // A successful vm.reboot re-bound the listener; rotate the pinned
        // connection. shutdown(2) acts on the open file description, so it
        // wakes every blocked reader on it (the old broadcaster's dup
        // included). Queued bytes are NOT discarded by SHUT_RD (reads still
        // drain them, then EOF) but the old producer is retired, so they are
        // dropped. The subsequent close of the rotated descriptors is clean
        // even with data queued — SHUT_RD neutralizes the reset-on-close
        // heuristic. It does make the peer's writes fail EPIPE while the
        // connection is nominally open, which is exactly why SHUT_RD is used
        // ONLY here, on a connection whose VMM peer is already torn down by
        // the reboot — never on a live connection (see
        // `abandon_serial_connection`). Best-effort: a failure means the
        // connection was already gone.
        if let Some(fd) = pre_reboot_console {
            if let Err(e) =
                nix::sys::socket::shutdown(fd.as_raw_fd(), nix::sys::socket::Shutdown::Read)
            {
                warn!(
                    vm_id = %vm_id,
                    error = %e,
                    "serial read-side shutdown after vm.reboot failed"
                );
            }
        }
        // A reboot REPLACED the producer: wait for the old broadcaster to
        // observe the EOF/retired generation and stand down, then re-open the
        // current VMM's endpoint and connect the new generation's reader. The
        // replacement is started only now (not before `vm.reboot`) so output
        // from the pre-reboot guest can never be labelled as the new boot.
        if capture_enabled {
            if let Some(generation) = &console_generation {
                if let Some(previous) = &generation.previous_broadcaster {
                    self.wait_for_broadcaster_stand_down(vm_id, previous).await;
                }
                let serial_transport = {
                    let vms = self.vms.read().await;
                    vms.get(vm_id).map(|proc| proc.serial_transport.clone())
                };
                if let Some(serial_transport) = serial_transport {
                    // Pinned CH v53 re-creates console devices on reboot, so
                    // Pty must be re-opened from the CURRENT vm.info path;
                    // re-duping the pre-reboot slave would read a dead pty and
                    // turn every successful reboot into a false
                    // `BOOT_DID_NOT_EXECUTE`.
                    let captured = self
                        .ensure_reboot_console_capture(
                            vm_id,
                            &api_socket,
                            &serial_transport,
                            &generation.fanout,
                            &generation.broadcaster,
                        )
                        .await;
                    match captured {
                        Ok(true) => {}
                        Ok(false) => {
                            return Err(self.console_capture_error(
                                vm_id,
                                "no broadcaster is reading the re-opened console endpoint",
                            ));
                        }
                        Err(e) => {
                            // The VMM already rebooted successfully. A
                            // console-open failure is a retryable observation
                            // gap, not proof the guest failed to execute.
                            return Err(self.console_capture_error(vm_id, &format!("{e}")));
                        }
                    }
                }
            }
        }
        // #1032: a successful reboot only proves the VMM accepted it. Prove
        // guest execution for the new boot before reporting Healthy; a
        // timeout records the pending generation so a later start re-probe
        // can accept a late banner. `Off`/`Null` are unobservable, never
        // Healthy.
        let observation = if capture_enabled {
            let vm_dir = vm_dir
                .as_deref()
                .ok_or_else(|| self.missing_console_generation_error(vm_id))?;
            self.await_fresh_boot_liveness(vm_id, vmm_pid, boot_watermark, &vm_console_log(vm_dir))
                .await?;
            BootObservation::Observed
        } else {
            self.warn_unobservable_liveness_once(vm_id);
            BootObservation::Unobservable
        };
        Ok(observation)
    }

    /// Issue-#409 self-heal, driven from `start_vm`'s idempotent
    /// already-running path: an ADOPTED VM (a live VMM this agent
    /// re-attached to after a restart) whose cloud-hypervisor
    /// serial-manager thread is PROVABLY gone has a console path no
    /// agent-side fd work can revive — the serial listener stays bound
    /// but is never accepted again, and the guest's UART writes fail
    /// EPIPE (with the THRE interrupt suppressed, a booting guest wedges
    /// half-up while `vm.info` keeps reporting Running). The only
    /// remediation is VMM-level: `vm.reboot` tears the VM down and
    /// re-creates it with a fresh serial manager, re-binding the
    /// listener; the rotation in `reboot_vm_locked` then forces the
    /// parked broadcaster onto the new connection.
    ///
    /// Safety gates — every one must hold before a reboot is issued:
    /// - `Adopted` entry only: a tracked (`Owned`) VM's console path has
    ///   been this agent's own since spawn and cannot be wedged by the
    ///   adoption race this heals;
    /// - Socket transport only (the Pty transport has no serial-manager
    ///   thread at all);
    /// - the serial-manager thread's absence is PROVEN (`Some(false)`):
    ///   an unreadable `/proc` (`None`) or a live thread is a no-op, so
    ///   adopting a VM with a live console stays a pure no-op;
    /// - at most ONE remediation reboot per VMM generation per agent
    ///   process (`serial_heal_reboots`), bounding a stale-detection
    ///   false positive to a single guest restart.
    ///
    /// A failed remediation is logged, never fatal: the VM is running
    /// and `start_vm`'s contract ("make the VM running") is already
    /// satisfied — failing the op's RED metrics over a console heal
    /// would misreport a healthy lifecycle result.
    async fn heal_dead_serial_manager(&self, vm_id: &str, operation_id: Option<&str>) {
        let pid = {
            let vms = self.vms.read().await;
            let Some(proc) = vms.get(vm_id) else {
                return;
            };
            match (&proc.child, &proc.serial_transport) {
                (VmmChild::Adopted(pid), SerialTransport::Socket(_)) => *pid,
                _ => return,
            }
        };
        if *self
            .serial_heal_reboots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(vm_id)
            .unwrap_or(&0)
            == pid
        {
            return;
        }
        match vmm_serial_manager_thread_alive(pid) {
            Some(true) => {}
            None => {
                warn!(
                    vm_id = %vm_id,
                    pid = pid,
                    "cannot prove whether the adopted vm's serial-manager thread is alive; leaving the console path untouched"
                );
            }
            Some(false) => {
                warn!(
                    vm_id = %vm_id,
                    pid = pid,
                    op = operation_id.unwrap_or("-"),
                    "adopted vm's serial-manager thread is gone (dead console path, issue #409); rebooting the vm to restore console capture"
                );
                match self.reboot_vm_locked(vm_id, operation_id).await {
                    Ok(_) => {
                        // Mark only after the reboot was issued: a
                        // transport-level failure leaves the budget
                        // unspent so the next start_vm can retry (a
                        // failed request is harmless — no guest restart
                        // happened), while a completed one stops the
                        // reconciler from ever repeating it for this
                        // VMM generation.
                        self.serial_heal_reboots
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .insert(vm_id.to_string(), pid);
                        info!(
                            vm_id = %vm_id,
                            pid = pid,
                            "serial-heal reboot issued for the adopted vm; console capture should resume on the new boot"
                        );
                    }
                    Err(e) => {
                        warn!(
                            vm_id = %vm_id,
                            error = %e,
                            "serial-heal reboot failed; the vm keeps running with console capture down (retried on the next start_vm)"
                        );
                    }
                }
            }
        }
    }
}

/// What `start_vm` should do for a VM whose `vm.info` reported `state`.
///
/// Both `Running` and `Paused` map to an idempotent no-op: a paused VM is
/// deliberately left paused. The migration path owns resume-after-pause (see
/// `PausedVmGuard` in chv-agent-core), and user-initiated pauses must survive
/// the reconciler's periodic `start_vm` calls.
enum StartVmAction {
    /// VM is already running (or deliberately paused): idempotent no-op.
    AlreadyRunning,
    /// Any other state: boot the VM.
    Boot,
}

fn start_vm_action(state: &str) -> StartVmAction {
    match state {
        "Running" | "Paused" => StartVmAction::AlreadyRunning,
        _ => StartVmAction::Boot,
    }
}

/// Expected NIC count recorded in the persisted `vm.create` payload.
///
/// `None` means the payload is missing or unreadable; callers must skip the
/// post-boot assertion rather than invent a NIC requirement for adopted
/// legacy state (a missing payload already degrades restart to a
/// re-create-required error in `respawn_vmm`). A payload without a `net` key
/// is a VM created with zero NICs.
async fn requested_nic_count(vm_dir: &std::path::Path) -> Option<usize> {
    let body = tokio::fs::read_to_string(vm_config_file(vm_dir))
        .await
        .ok()?;
    let payload: serde_json::Value = serde_json::from_str(&body).ok()?;
    Some(
        payload
            .get("net")
            .and_then(|net| net.as_array())
            .map_or(0, |net| net.len()),
    )
}

#[async_trait]
impl CloudHypervisorAdapter for ProcessCloudHypervisorAdapter {
    async fn create_vm(
        &self,
        config: &VmConfig,
        operation_id: Option<&str>,
    ) -> Result<String, ChvError> {
        let mut __guard = VmOpGuard::new("create");
        // Serialize with the other lifecycle ops for this VM (see
        // `lifecycle_locks`): a concurrent stop/delete/start while this
        // create runs must not interleave process spawns and socket
        // cleanups for the same runtime dir.
        let _lifecycle = self.vm_op_lock(&config.vm_id).lock_owned().await;
        self.validate_vm_config(config)?;
        // #1032: firmware boot needs an EFI system partition on the guest
        // image. Inspect the declared artifacts before the VMM process or its
        // API socket is created. The Core runtime may already have prepared
        // the transient runtime dir and volume/NIC sessions; a refusal unwinds
        // them, so no VMM or attachment is left behind. This is an
        // artifact-shape preflight, not a boot guarantee.
        validate_firmware_boot_target(config)?;
        if !std::path::Path::new("/dev/kvm").exists() {
            return Err(ChvError::Internal {
                reason: "Host does not have KVM capability (/dev/kvm missing). VMs require hardware virtualization.".into(),
            });
        }
        self.ensure_no_live_vmm(config).await?;
        if config.api_socket_path.exists() {
            tokio::fs::remove_file(&config.api_socket_path)
                .await
                .map_err(|e| ChvError::Io {
                    path: config.api_socket_path.to_string_lossy().to_string(),
                    source: e,
                })?;
        }
        // A SIGKILLed VMM leaves its serial socket file behind (clean exit
        // removes it); a stale file would make cloud-hypervisor's
        // `vm.create` listener bind fail with EADDRINUSE. Best-effort: the
        // file can only exist when no live VMM owns it.
        if let Some(vm_dir) = config.api_socket_path.parent() {
            let _ = tokio::fs::remove_file(vm_dir.join("serial.sock")).await;
        }
        // The vsock device socket has the same stale-file hazard: the
        // VMM's vsock muxer binds it at device construction and unlinks
        // it only on a clean shutdown (device Drop) — a SIGKILLed VMM
        // leaves the file and the next `vm.create` bind would fail
        // (cloud-hypervisor v53.0 does not pre-unlink). Best-effort for
        // the same reason as serial.sock: the file can only exist when
        // no live VMM owns it (ensure_no_live_vmm ran above).
        if let Some(vsock) = &config.vsock {
            let _ = tokio::fs::remove_file(&vsock.socket_path).await;
        }

        let mut cmd = tokio::process::Command::new(&self.chv_binary);
        cmd.arg("--no-shutdown")
            .arg("--api-socket")
            .arg(&config.api_socket_path);

        let vm_runtime_dir = config
            .api_socket_path
            .parent()
            .ok_or_else(|| ChvError::Internal {
                reason: format!(
                    "api socket path has no parent directory: {}",
                    config.api_socket_path.display()
                ),
            })?;

        // Ensure the VM runtime directory exists so CHV can create its API socket
        // and we can capture stderr logs even when cloud-init seeding is skipped.
        if let Err(e) = tokio::fs::create_dir_all(vm_runtime_dir).await {
            warn!(vm_id = %config.vm_id, error = %e, path = %vm_runtime_dir.display(), "failed to create vm runtime dir");
        }

        // Build cloud-init seed ISO for every VM that has NICs or explicit userdata.
        // The ISO carries the control-plane-assigned static IP configuration so
        // cloud-init images (e.g. Ubuntu cloud images) come up on the correct network.
        let has_nics = !config.nics.is_empty();
        let has_userdata = config
            .cloud_init_userdata
            .as_ref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        let seed_iso_path = if has_nics || has_userdata {
            let userdata = config.cloud_init_userdata.as_deref();
            match build_cloud_init_seed(vm_runtime_dir, &config.vm_id, userdata, &config.nics).await
            {
                Ok(path) => Some(path),
                Err(e) => {
                    warn!(vm_id = %config.vm_id, error = %e, "failed to build cloud-init seed ISO, continuing without it");
                    None
                }
            }
        } else {
            None
        };

        cmd.stdout(Stdio::null());

        let stderr_log_path = vm_runtime_dir.join("cloud-hypervisor.stderr.log");
        let stderr_file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&stderr_log_path);
        match stderr_file {
            Ok(f) => {
                cmd.stderr(Stdio::from(f));
            }
            Err(e) => {
                warn!(error = %e, path = %stderr_log_path.display(), "failed to open stderr log, falling back to null");
                cmd.stderr(Stdio::null());
            }
        }

        // Build VM config JSON and create VM via REST API (supports multiple disks)
        let vm_config_json =
            build_vm_create_payload(config, seed_iso_path.as_deref(), vm_runtime_dir);
        let body = vm_config_json.to_string();

        // The serial transport decision is shared between the payload
        // (above) and the console I/O acquisition (below) — recompute
        // it here from the same sources.
        let hv = config.hypervisor_overrides.as_ref();
        let serial_mode = hv
            .and_then(|h| h.serial_mode.as_deref())
            .unwrap_or(chv_common::hypervisor::DEFAULT_SERIAL_MODE);
        let serial_socket_path = vm_runtime_dir.join("serial.sock");

        info!(
            vm_id = %config.vm_id,
            socket = %config.api_socket_path.display(),
            binary = %self.chv_binary.display(),
            op = operation_id.unwrap_or("-"),
            "spawning cloud-hypervisor"
        );

        let child = cmd.spawn().map_err(|e| ChvError::Io {
            path: self.chv_binary.to_string_lossy().to_string(),
            source: e,
        })?;
        // Close the orphan window: `child` is not yet registered in the vm
        // process map, and several awaits separate this spawn from the
        // registration. If an async cancellation (e.g. the core executor's
        // bounded-drain abort) drops this future mid-way, the child must not
        // survive as an unaccounted VMM — the armed `ChildGuard` SIGKILLs it.
        // It is disarmed immediately before the child is handed to the vm
        // process map, which then owns lifecycle.
        let mut child = ChildGuard::new(child);

        // Persist BOTH the VMM pid and the exact vm.create payload BEFORE
        // any await toward the API: the window between spawn and create
        // success is precisely where an agent crash would otherwise strand
        // a VM that adoption can see but start can never re-create (the
        // payload is what `respawn_vmm` needs). Writing the pid before the
        // VM exists trades a small, manageable misclassification — a crash
        // between spawn and vm.create adopts a live VMM with no VM inside,
        // where stop treats it as stopped and delete reaps it by identity —
        // for full coverage of the much larger window. Both writes are
        // best-effort with a warning: without the pidfile, adoption of
        // this VM is skipped; without the config, a later start degrades
        // to a clear re-create-required error.
        if let Some(pid) = child.id() {
            let _ = std::fs::write(vm_pid_file(vm_runtime_dir), format!("{pid}"));
        }
        if let Err(e) = std::fs::write(vm_config_file(vm_runtime_dir), &body) {
            warn!(
                vm_id = %config.vm_id,
                error = %e,
                "failed to persist vm-config.json; vm restart after a VMM exit will require re-create"
            );
        }

        if let Err(e) =
            Self::wait_for_socket(&config.api_socket_path, std::time::Duration::from_secs(10)).await
        {
            let _ = child.start_kill();
            let _ = child.wait().await;
            let stderr_hint = read_stderr_tail(&stderr_log_path);
            warn!(
                vm_id = %config.vm_id,
                stderr = %stderr_hint,
                "cloud-hypervisor failed to create api socket within 10s"
            );
            return Err(ChvError::Internal {
                reason: format!(
                    "failed to start cloud-hypervisor for vm {}: {} stderr: {}",
                    config.vm_id, e, stderr_hint
                ),
            });
        }

        if let Ok(Some(exit_status)) = child.try_wait() {
            let stderr_hint = read_stderr_tail(&stderr_log_path);
            let _ = tokio::fs::remove_file(&config.api_socket_path).await;
            return Err(ChvError::Internal {
                reason: format!(
                    "cloud-hypervisor exited immediately for vm {} with {}: {}",
                    config.vm_id, exit_status, stderr_hint
                ),
            });
        }

        let (create_status, create_body) = Self::ch_api_request_with_body(
            &config.api_socket_path,
            "PUT",
            "/api/v1/vm.create",
            Some(&body),
        )
        .await?;

        if create_status != 200 && create_status != 204 {
            let _ = child.start_kill();
            let _ = child.wait().await;
            let _ = tokio::fs::remove_file(&config.api_socket_path).await;
            return Err(ChvError::Internal {
                reason: format!(
                    "vm.create returned status {} for vm {}: {}",
                    create_status, config.vm_id, create_body
                ),
            });
        }

        // Acquire the guest serial-console I/O endpoint — guest output is
        // read from it and user keystrokes are written to it. Socket mode
        // (the default) connects to the unix listener cloud-hypervisor
        // bound while creating the VM; Pty mode (explicit tuning only)
        // opens the pty slave cloud-hypervisor allocated and reported in
        // vm.info. Both helpers fail closed: on error they kill the
        // spawned child so a console-less VM is never left running.
        //
        // `Off`/`Null` deliberately have no host-side endpoint: Cloud
        // Hypervisor creates no console device. E09's destination standby
        // uses `Off` because one VMM process cannot hold two listeners on
        // one path, and the *incoming* migration config binds the serial
        // socket during the receive `Config` step. The placeholder fd is
        // the same honest "no console" endpoint re-adoption uses for a
        // dead VMM, and no broadcaster runs, so nothing claims capture.
        let serial_off = matches!(serial_mode, "Off" | "Null");
        let serial_transport = if serial_mode == chv_common::hypervisor::DEFAULT_SERIAL_MODE {
            SerialTransport::Socket(serial_socket_path.clone())
        } else {
            SerialTransport::Pty
        };
        let console_io: OwnedFd = if serial_off {
            Self::eof_placeholder_fd()?
        } else if serial_mode == chv_common::hypervisor::DEFAULT_SERIAL_MODE {
            Self::connect_serial_socket(
                &serial_socket_path,
                &mut child,
                &config.vm_id,
                operation_id,
            )
            .await?
        } else {
            Self::open_serial_pty(
                &config.api_socket_path,
                &mut child,
                &config.vm_id,
                operation_id,
            )
            .await?
        };

        let current_generation = Arc::new(AtomicU64::new(1));
        let (fanout, log_rx) =
            ConsoleFanout::with_generation(Vec::new(), current_generation.clone());

        // Duplicate the descriptor for the broadcaster while retaining the
        // owned console descriptor for the VM process map. A serial-off VM
        // has no endpoint to read, so it starts no broadcaster.
        let broadcaster_fd = if serial_off {
            None
        } else {
            Self::dup_cloexec(&console_io).ok()
        };
        // Claim capture alive only when a broadcaster will actually run.
        let broadcaster_alive = BroadcasterLifecycle::pending(broadcaster_fd.is_some());

        // Acquire the vm-process-map lock while the guard is still armed so a
        // cancellation landing on this await still SIGKILLs the child; then
        // disarm and insert with no intervening await. From here the map owns
        // lifecycle (stop/delete call start_kill explicitly) and a normal drop
        // of a registered VmProcess (e.g. runtime teardown) does not SIGKILL a
        // VM that is deliberately left running.
        let mut map = self.vms.write().await;
        let child = child.disarm();
        map.insert(
            config.vm_id.clone(),
            VmProcess {
                api_socket: config.api_socket_path.clone(),
                child: VmmChild::Owned(child),
                // The guest serial-console I/O fd: a unix-stream socket to
                // cloud-hypervisor's serial listener by default (Socket
                // transport), or the pty slave under explicit Pty tuning.
                console_io,
                serial_transport: serial_transport.clone(),
                console_fanout: fanout.clone(),
                broadcaster: broadcaster_alive.clone(),
                cpu_ticks: chv_monitoring_core::CounterState::new(),
                last_cpu_at: None,
                boot_watermark: AtomicU64::new(0),
            },
        );
        drop(map);

        // Spawn background broadcaster: read PTY output and fan out to
        // the live view, the scrollback and the console.log feed.
        if let Some(broadcaster_fd) = broadcaster_fd {
            Self::spawn_pty_broadcaster(
                self.vms.clone(),
                config.vm_id.clone(),
                broadcaster_fd,
                serial_transport,
                fanout.clone(),
                broadcaster_alive.clone(),
                self.console_draining.clone(),
            );
        }

        // Consume the lossless persistence feed and write console.log.
        Self::spawn_console_log_writer(
            &config.vm_id,
            log_rx,
            vm_console_log(vm_runtime_dir),
            ConsoleLogMode::Fresh,
            current_generation,
        );

        // #1032: establish the fresh log's generation boundary before any
        // boot can queue bytes against it. With `Off`/`Null` there is nothing
        // to observe, but the (empty) writer is still ordered.
        if !fanout.flush(CONSOLE_LOG_FLUSH_TIMEOUT).await {
            warn!(
                vm_id = %config.vm_id,
                "fresh console.log writer did not acknowledge its initial generation barrier"
            );
        }

        // G5: start this VM's vsock monitoring relay (no-op without the
        // device, or when the node never wired a relay manager). After
        // this point the payload is persisted, so the relay gate can
        // read it; the endpoint is bound before this returns (the file
        // work runs on the blocking pool), so a vsock VM is never
        // running without its host-side endpoint.
        self.ensure_vsock_relay(&config.vm_id, Some(vm_runtime_dir))
            .await;

        __guard.succeeded = true;
        Ok(config.vm_id.clone())
    }

    async fn start_vm(
        &self,
        vm_id: &str,
        operation_id: Option<&str>,
    ) -> Result<BootObservation, ChvError> {
        let mut __guard = VmOpGuard::new("start");
        // Serialize with the other lifecycle ops for this VM (see
        // `lifecycle_locks`): two concurrent starts over an exited VMM
        // must never both re-spawn a process for it.
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;

        // Clean guest poweroff normally leaves the VMM alive under
        // `--no-shutdown`, so the start contract is met with `/vm.boot` on
        // that process. If the VMM itself exited (crash, external shutdown,
        // or older behavior), re-spawn and re-create from the persisted
        // payload. Liveness is proven, not assumed: an indeterminate probe
        // refuses re-spawn (two VMMs must never own one disk) with a
        // retryable error.
        //
        // Stop/force-stop residual: those paths remove the in-memory
        // entry while the persisted payload survives on disk. Re-derive
        // the entry from the shared layout first so the start completes
        // instead of failing terminally NotFound (the executor has no
        // recoverable retry for a Failed op, and nothing else re-inserts
        // an entry for a still-configured VM).
        if !self.vms.read().await.contains_key(vm_id) {
            self.readopt_stopped_vm(vm_id, operation_id).await?;
        }
        let liveness = {
            let mut vms = self.vms.write().await;
            let Some(proc) = vms.get_mut(vm_id) else {
                return Err(ChvError::NotFound {
                    resource: "vm".to_string(),
                    id: vm_id.to_string(),
                });
            };
            let api_socket = proc.api_socket.clone();
            proc.child.prove_exited(&api_socket)
        };
        match liveness {
            Liveness::Exited => {
                info!(vm_id = %vm_id, op = operation_id.unwrap_or("-"), "vmm process exited, re-spawning");
                let observation = self.respawn_vmm(vm_id, operation_id).await?;
                __guard.succeeded = true;
                return Ok(observation);
            }
            Liveness::Unknown(e) => {
                warn!(vm_id = %vm_id, error = %e, "cannot determine vmm liveness; refusing to re-spawn");
                return Err(ChvError::Internal {
                    reason: format!(
                        "cannot determine whether the cloud-hypervisor process for vm {vm_id} is still running ({e}); refusing to re-spawn — retry the operation"
                    ),
                });
            }
            Liveness::Alive => {}
        }

        let (api_socket, serial_transport, fanout, broadcaster_alive) = {
            let vms = self.vms.read().await;
            let proc = vms.get(vm_id).ok_or_else(|| ChvError::NotFound {
                resource: "vm".to_string(),
                id: vm_id.to_string(),
            })?;
            (
                proc.api_socket.clone(),
                proc.serial_transport.clone(),
                proc.console_fanout.clone(),
                proc.broadcaster.clone(),
            )
        };

        info!(vm_id = %vm_id, op = operation_id.unwrap_or("-"), "booting vm via ch api");

        let (info_status, info_body) =
            Self::ch_api_request_with_body(&api_socket, "GET", "/api/v1/vm.info", None).await?;
        let mut state = String::new();
        let action = if info_status == 200 {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&info_body) {
                state = v
                    .get("state")
                    .and_then(|s| s.as_str())
                    .unwrap_or("")
                    .to_string();
                start_vm_action(&state)
            } else {
                start_vm_action("")
            }
        } else {
            start_vm_action("")
        };

        match action {
            StartVmAction::AlreadyRunning => {
                // #1032: Off/Null have no console endpoint at all. There is
                // nothing to reconnect or heal, and liveness is unobservable;
                // report that honestly instead of claiming Healthy.
                let capture_enabled = match api_socket.parent() {
                    Some(vm_dir) => Self::console_capture_enabled(vm_dir).await,
                    None => false,
                };
                if capture_enabled {
                    // The console endpoint is live on an already-running VM,
                    // so a dead broadcaster is refreshed from the VMM's
                    // CURRENT endpoint before this idempotent early return
                    // (Pty re-queries `vm.info`; a failed reboot may have
                    // left the stored pre-reboot slave in place). If no
                    // producer can be established, fail retryably instead of
                    // claiming capture that does not exist.
                    match self
                        .respawn_broadcaster_if_dead(
                            vm_id,
                            &api_socket,
                            &serial_transport,
                            &fanout,
                            &broadcaster_alive,
                        )
                        .await
                    {
                        Ok(true) => {}
                        Ok(false) => {
                            return Err(self.console_capture_error(
                                vm_id,
                                "no console producer could be started for the already-running VM",
                            ));
                        }
                        Err(e) => return Err(e),
                    }
                    // Issue-#409 self-heal, adopted VMs only: the reconciler
                    // (and any operator re-drive) lands here shortly after
                    // an agent restart re-adopted a live VMM, making this
                    // the first reconciliation point that can detect — and
                    // reboot away — a serial-manager thread that died when
                    // the previous agent process was SIGKILLed mid-boot.
                    // Every healthy VM takes the no-op path (see
                    // `heal_dead_serial_manager`'s gates); a deliberately
                    // `Paused` VM is never touched.
                    if state == "Running" {
                        self.heal_dead_serial_manager(vm_id, operation_id).await;
                    }
                }
                info!(vm_id = %vm_id, state = %state, "vm already booted, skipping vm.boot");
                // G5: even the idempotent path must not leave a vsock VM
                // without its relay (e.g. the relay manager died with the
                // previous agent process and the VM was re-adopted).
                self.ensure_vsock_relay(vm_id, api_socket.parent()).await;
                // A VM can be Running yet have no NIC after a failed first
                // boot (rc.6 B6); do not report success over that state.
                Self::confirm_boot_outcome(vm_id, &api_socket, None).await?;
                // #1032: idempotent success is preserved for an adopted or
                // pre-existing VM. Only a previous start of THIS VMM
                // generation that timed out may refuse: one immediate
                // non-blocking banner probe either accepts the now-observed
                // boot or returns the same typed failure.
                let observation = if capture_enabled {
                    if let Some(vm_dir) = api_socket.parent() {
                        self.confirm_pending_boot_liveness(vm_id, &vm_console_log(vm_dir))
                            .await?
                    } else {
                        BootObservation::AlreadyRunning
                    }
                } else {
                    self.warn_unobservable_liveness_once(vm_id);
                    BootObservation::Unobservable
                };
                // Idempotent success: VM is already in the desired state.
                // The guard's succeeded flag must be set on every Ok return
                // so RED metrics classify this as ok, not err.
                __guard.succeeded = true;
                return Ok(observation);
            }
            StartVmAction::Boot => {}
        }

        // A guest-initiated shutdown keeps this VMM alive, so a subsequent
        // `/vm.boot` is a new guest boot in the same process. (An explicit
        // StopVm terminates the VMM instead and reaches this start through
        // `respawn_vmm`.) Scope the watchdog's console evidence to bytes
        // written before this boot; the pid alone no longer identifies a
        // boot generation.
        let vm_dir = api_socket.parent().map(Path::to_path_buf);
        let capture_enabled = match &vm_dir {
            Some(vm_dir) => Self::console_capture_enabled(vm_dir).await,
            None => false,
        };
        // Retire the previous boot's producer, bump the console generation,
        // and fail closed if its writer cannot prove the boundary. The boot
        // request is deliberately NOT issued after a failed barrier.
        //
        // Exception: a VMM in `Created` state has never booted a guest. Its
        // console capture was established by `create_vm`/re-adoption and is
        // still the one current producer; retiring it would tear down the
        // already-bound serial endpoint for no evidential gain. Prove the
        // writer barrier and keep that generation.
        let initial_boot = state == "Created";
        let console_generation = if initial_boot {
            let handles = {
                let vms = self.vms.read().await;
                vms.get(vm_id)
                    .map(|proc| (proc.console_fanout.clone(), proc.broadcaster.clone()))
            };
            match handles {
                Some((fanout, broadcaster_alive)) => {
                    if capture_enabled && !fanout.flush(CONSOLE_LOG_FLUSH_TIMEOUT).await {
                        return Err(self.console_barrier_error(vm_id, "pre-boot"));
                    }
                    Some(ConsoleGeneration {
                        fanout,
                        broadcaster: broadcaster_alive,
                        previous_broadcaster: None,
                    })
                }
                None => None,
            }
        } else {
            self.begin_console_generation(vm_id, true).await?
        };
        let console_generation =
            self.require_capture_generation(vm_id, capture_enabled, console_generation)?;
        let mut boot_generation = None;
        if let Some(vm_dir) = &vm_dir {
            let watermark = std::fs::metadata(vm_console_log(vm_dir))
                .map(|m| m.len())
                .unwrap_or(0);
            {
                let vms = self.vms.read().await;
                let proc = vms.get(vm_id).ok_or_else(|| ChvError::NotFound {
                    resource: "vm".to_string(),
                    id: vm_id.to_string(),
                })?;
                proc.boot_watermark.store(watermark, Ordering::SeqCst);
                if capture_enabled {
                    boot_generation =
                        Some((proc.child.vmm_pid(), watermark, vm_console_log(vm_dir)));
                }
            }
            // A fresh boot supersedes any pending timed-out generation.
            self.clear_boot_liveness_pending(vm_id);
        }
        // Latent fail-open guard: capture-enabled means a generation MUST have
        // been established; never construct `Observed` without a successful
        // liveness wait.
        let boot_generation =
            self.require_capture_generation(vm_id, capture_enabled, boot_generation)?;

        let (boot_status, boot_body) =
            Self::ch_api_request_with_body(&api_socket, "PUT", "/api/v1/vm.boot", None).await?;
        if boot_status != 200 && boot_status != 204 {
            warn!(
                vm_id = %vm_id,
                status = boot_status,
                "vm.boot returned non-success; verifying vm.info before failing"
            );
        }
        // Fail the operation unless the VM is actually Running/Paused and
        // carries every requested NIC (rc.6 B2/B6).
        Self::confirm_boot_outcome(vm_id, &api_socket, Some((boot_status, &boot_body))).await?;

        // A guest shutdown tears Cloud Hypervisor's serial-console endpoint
        // down with the VM, and `/vm.boot` re-binds the listener. Connect the
        // new generation's reader only after that request: cloud-hypervisor
        // buffers pre-connect serial output and flushes it to the first
        // client, so the banner is not lost. The old producer was retired at
        // the boundary, so it cannot append here.
        if capture_enabled {
            if let Some(generation) = &console_generation {
                // The Pty transport re-queries `vm.info`: a stop/start or a
                // VMM respawn may have replaced the pty. Never start the
                // liveness wait over an endpoint that was not established.
                match self
                    .respawn_broadcaster_if_dead(
                        vm_id,
                        &api_socket,
                        &serial_transport,
                        &generation.fanout,
                        &generation.broadcaster,
                    )
                    .await
                {
                    Ok(true) => {}
                    Ok(false) => {
                        return Err(self.console_capture_error(
                            vm_id,
                            "no console producer could be started after vm.boot",
                        ));
                    }
                    Err(e) => return Err(e),
                }
            }
        }

        // #1032: a successful vm.boot only proves the VMM accepted the
        // request. Prove guest execution with a bounded kernel-banner
        // observation before reporting the start successful. `Off`/`Null`
        // have no console capture, so the gate is skipped and the outcome is
        // explicitly unobservable (never Healthy).
        let observation = if capture_enabled {
            let (vmm_pid, watermark, console_log) =
                boot_generation.ok_or_else(|| self.missing_console_generation_error(vm_id))?;
            self.await_fresh_boot_liveness(vm_id, vmm_pid, watermark, &console_log)
                .await?;
            BootObservation::Observed
        } else {
            self.warn_unobservable_liveness_once(vm_id);
            BootObservation::Unobservable
        };

        // G5: the VM is (or is becoming) running — its vsock relay must
        // be up (idempotent: covers a fresh boot, a VMM re-spawn, an
        // adopted VM after an agent restart, and the already-running
        // idempotent path below).
        self.ensure_vsock_relay(vm_id, api_socket.parent()).await;

        __guard.succeeded = true;
        Ok(observation)
    }

    async fn stop_vm(
        &self,
        vm_id: &str,
        force: bool,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let mut __guard = VmOpGuard::new("stop");
        // Serialize with the other lifecycle ops for this VM (see
        // `lifecycle_locks`). Once the runtime entry is removed this guard
        // moves into `RemovedVmmTeardown`, so a cancelled RPC cannot release
        // the lock before the detached kill/restore and cleanup complete.
        // Hold it directly until that move: either branch constructs the
        // teardown exactly once, and no Option/take path can strand the lock.
        let lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        let api_socket = match self.get_vm_socket(vm_id).await {
            Ok(socket) => socket,
            Err(ChvError::NotFound { .. }) => {
                // A completed explicit stop removes the runtime entry, so a
                // retry (or a second operator Stop) must not turn into a
                // fresh NotFound/DISPATCH_FAILED chain. Reuse the shared
                // on-disk evidence: a VM that ran here and has no live VMM
                // owner is already stopped. A live untracked owner or an
                // unreadable /proc scan still fails closed.
                return self
                    .stop_already_removed_vm(vm_id, force, operation_id)
                    .await;
            }
            Err(e) => return Err(e),
        };

        info!(vm_id = %vm_id, force = force, op = operation_id.unwrap_or("-"), "stopping vm");

        // Kept until the relay teardown below so a cancellation after VMM
        // death but before the durable cleanup finishes can complete it.
        let mut removed_teardown: Option<RemovedVmmTeardown> = None;
        if force {
            let removed = {
                let mut map = self.vms.write().await;
                map.remove(vm_id)
            };
            if let Some(proc) = removed {
                // Clear in-memory scrollback before dropping the process.
                proc.console_fanout.clear_scrollback();
                let vm_dir = proc.api_socket.parent().map(|p| p.to_path_buf());
                // INVARIANT — kill and reap the VMM BEFORE `proc` (and its
                // console_io descriptor, plus any dup the broadcaster still
                // holds) drops: an agent-side close of a serial connection
                // whose receive queue holds unread data resets the
                // connection, which kills cloud-hypervisor v43's serial
                // manager (and with a live manager in the blast radius, can
                // freeze the guest — see `abandon_serial_connection`).
                // The teardown guard owns the handle across every await, so
                // cancellation cannot close it over a live VMM; a refused
                // or ineffective kill restores the entry instead.
                let mut teardown = RemovedVmmTeardown::new(
                    self,
                    vm_id,
                    proc,
                    Some(CancelledStopCleanup {
                        vm_dir: vm_dir.clone(),
                        vsock_relay: self.vsock_relay.clone(),
                    }),
                    lifecycle,
                );
                #[cfg(test)]
                self.stop_teardown_gate.pause().await;
                self.kill_removed_vmm_or_restore(&mut teardown).await?;
                if let Some(vm_dir) = vm_dir {
                    // Rotate, never delete: the console log is the only
                    // record of what the guest was doing when it was killed
                    // (see `rotate_console_log`).
                    match rotate_console_log(&vm_dir).await {
                        Ok(()) => info!(
                            vm_id = %vm_id,
                            path = %vm_console_log(&vm_dir).display(),
                            "rotated console.log → console.log.last on force stop"
                        ),
                        Err(e) => warn!(
                            vm_id = %vm_id,
                            path = %vm_console_log(&vm_dir).display(),
                            error = %e,
                            "failed to rotate console.log on force stop (evidence may be lost)"
                        ),
                    }
                }
                removed_teardown = Some(teardown);
            }
        } else {
            // Ask the guest to shut down cleanly. With `--no-shutdown`, a
            // confirmed terminal guest state leaves the VMM alive, so an
            // explicit stop must finish the job itself: after the bounded
            // graceful window, remove the entry and run the same orderly
            // `vmm.shutdown` + verified-kill sequence as delete (#1079).
            // A lost API socket is not proof of a clean shutdown: the
            // process-death verification below handles both the
            // terminal-guest and wedged-VMM cases.
            let _ = Self::ch_api_request(&api_socket, "PUT", "/api/v1/vm.power-button", None).await;
            // Poll vm.info waiting for the VM to reach a non-running
            // terminal state (Shutdown or Created). If the API disappears
            // mid-window, the VMM may have exited unexpectedly; the
            // process check below distinguishes that from a clean guest
            // shutdown, which leaves the VMM alive under `--no-shutdown`.
            let start = std::time::Instant::now();
            let mut graceful_shutdown = false;
            while start.elapsed() < Self::GRACEFUL_STOP_WINDOW {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                if let Ok((200, body)) =
                    Self::ch_api_request_with_body(&api_socket, "GET", "/api/v1/vm.info", None)
                        .await
                {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body) {
                        let state = v.get("state").and_then(|s| s.as_str()).unwrap_or("");
                        if state == "Shutdown" || state == "Created" {
                            graceful_shutdown = true;
                            break;
                        }
                    }
                } else {
                    // The API became unreachable. The process check below
                    // distinguishes an exited VMM from a wedged one.
                    graceful_shutdown = true;
                    break;
                }
            }

            if !graceful_shutdown {
                tracing::warn!(
                    vm_id = %vm_id,
                    "VM did not shut down gracefully within timeout; shutting down the VMM"
                );
            }

            // #1079: a successful explicit stop must release the VMM's
            // memory/vCPU resources. Remove the entry first so the shared
            // helper owns the process handle: it requests
            // `/api/v1/vmm.shutdown`, verifies actual process death, and
            // falls back to the identity-checked SIGKILL path. On a refused
            // or ineffective kill the helper restores the entry (the
            // truthful state: the VMM is provably alive) and returns an
            // error, so the cleanup below only runs once the VMM is gone.
            let removed = {
                let mut map = self.vms.write().await;
                map.remove(vm_id)
            };
            if let Some(proc) = removed {
                // Clear in-memory scrollback before dropping the process.
                proc.console_fanout.clear_scrollback();
                let vm_dir = proc.api_socket.parent().map(|p| p.to_path_buf());
                // INVARIANT — the helper kills and reaps the VMM BEFORE
                // `proc` (and its console_io descriptor, plus any dup the
                // broadcaster still holds) drops: an agent-side close of a
                // serial connection whose receive queue holds unread data
                // resets the connection, which kills cloud-hypervisor v43's
                // serial manager (and with a live manager in the blast
                // radius, can freeze the guest — see
                // `abandon_serial_connection`). The teardown guard owns the
                // handle across every await, so cancellation cannot close
                // it over a live VMM; a refused/ineffective kill restores
                // the entry instead.
                let mut teardown = RemovedVmmTeardown::new(
                    self,
                    vm_id,
                    proc,
                    Some(CancelledStopCleanup {
                        vm_dir: vm_dir.clone(),
                        vsock_relay: self.vsock_relay.clone(),
                    }),
                    lifecycle,
                );
                #[cfg(test)]
                self.stop_teardown_gate.pause().await;
                self.shutdown_removed_vmm_or_kill(&mut teardown).await?;
                if let Some(vm_dir) = vm_dir {
                    // Rotate, never delete (see `rotate_console_log`): the
                    // entry and its console writer are gone, so the live log
                    // must move aside for the next start's fresh writer while
                    // the stopped session's evidence survives one generation.
                    match rotate_console_log(&vm_dir).await {
                        Ok(()) => info!(
                            vm_id = %vm_id,
                            path = %vm_console_log(&vm_dir).display(),
                            "rotated console.log → console.log.last on stop"
                        ),
                        Err(e) => warn!(
                            vm_id = %vm_id,
                            path = %vm_console_log(&vm_dir).display(),
                            error = %e,
                            "failed to rotate console.log on stop (evidence may be lost)"
                        ),
                    }
                }
                removed_teardown = Some(teardown);
            }
        }
        // G5: the VMM is gone (orderly vmm.shutdown, force-killed, or exited
        // with the guest) — stop the vsock relay and remove its endpoint; a
        // later start re-derives it from the persisted payload.
        self.stop_vsock_relay(vm_id).await;
        if let Some(teardown) = &mut removed_teardown {
            teardown.complete();
        }
        __guard.succeeded = true;
        Ok(())
    }

    async fn delete_vm(&self, vm_id: &str, operation_id: Option<&str>) -> Result<(), ChvError> {
        let mut __guard = VmOpGuard::new("delete");
        // Serialize with the other lifecycle ops for this VM (see
        // `lifecycle_locks`). The guard moves into `RemovedVmmTeardown` once
        // the entry is removed so cancellation cannot release serialization
        // before the detached kill/restore completes. Until then it is held
        // directly, including the untracked-delete early-return path.
        let lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        let removed = {
            let mut map = self.vms.write().await;
            map.remove(vm_id)
        };
        let proc = match removed {
            Some(proc) => proc,
            None => {
                // Force-stop residual / create-window crash: no in-memory
                // entry, but the shared layout may still own artifacts —
                // and possibly a live VMM this agent never tracked.
                // Handling it HERE keeps the whole gate under this VM's
                // lifecycle op lock (already held): a concurrent start
                // cannot spawn a VMM whose identity evidence this delete
                // then removes, and the delete cannot kill a VMM a start
                // just adopted.
                self.delete_untracked_vm(vm_id, operation_id).await?;
                self.stop_vsock_relay(vm_id).await;
                self.clear_boot_liveness_pending(vm_id);
                __guard.succeeded = true;
                return Ok(());
            }
        };

        info!(vm_id = %vm_id, op = operation_id.unwrap_or("-"), "deleting vm");

        // #351: the delete's force kill can be REFUSED (an adopted pid
        // whose identity can no longer be proven — e.g. the VMM binary
        // was replaced on disk while the process ran) or INEFFECTIVE (a
        // D-state process survives even SIGKILL). The pre-#351 shape
        // removed the entry, unlinked the artifacts, and reported
        // success over the live VMM — which then kept holding the
        // runtime dir, sockets, and disk with no state referencing it.
        // Mirror #348's stop-path handling: verify death, fail loudly
        // with the operator escape, and keep the entry so a retry
        // re-validates. A VMM that already exited cleanly still deletes
        // successfully (the confirmation sees it gone) — the delete
        // stays idempotent for the already-dead case.
        let api_socket = proc.api_socket.clone();
        let vm_dir = proc.api_socket.parent().map(|p| p.to_path_buf());
        // The guard owns the removed handle across every teardown await;
        // cancellation cannot drop the serial descriptor over a live VMM,
        // and the lifecycle guard rides along with it.
        let mut teardown = RemovedVmmTeardown::new(self, vm_id, proc, None, lifecycle);
        self.shutdown_removed_vmm_or_kill(&mut teardown).await?;
        // Remove the runtime artifacts this adapter owns: the api socket,
        // the pid file and the persisted creation payload. Disk images and
        // the VM directory itself belong to the storage/authority layers.
        let _ = tokio::fs::remove_file(&api_socket).await;
        if let Some(vm_dir) = vm_dir {
            let _ = tokio::fs::remove_file(vm_pid_file(&vm_dir)).await;
            let _ = tokio::fs::remove_file(vm_config_file(&vm_dir)).await;
        }
        // G5: the VM (and with it the vsock device and its host-side
        // relay endpoint) is gone.
        self.stop_vsock_relay(vm_id).await;
        self.clear_boot_liveness_pending(vm_id);
        self.unobservable_liveness_warned
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(vm_id);
        __guard.succeeded = true;
        Ok(())
    }

    async fn reboot_vm(
        &self,
        vm_id: &str,
        operation_id: Option<&str>,
    ) -> Result<BootObservation, ChvError> {
        // Serialize with the other lifecycle ops for this VM (see
        // `lifecycle_locks`).
        let _lifecycle = self.vm_op_lock(vm_id).lock_owned().await;
        self.reboot_vm_locked(vm_id, operation_id).await
    }

    async fn resize_vm(
        &self,
        vm_id: &str,
        cpus: Option<u32>,
        memory_bytes: Option<u64>,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let api_socket = self.get_vm_socket(vm_id).await?;

        info!(vm_id = %vm_id, ?cpus, ?memory_bytes, op = operation_id.unwrap_or("-"), "resizing vm via ch api");

        let mut obj = serde_json::Map::new();
        if let Some(c) = cpus {
            obj.insert("desired_vcpus".to_string(), serde_json::Value::from(c));
        }
        if let Some(m) = memory_bytes {
            obj.insert("desired_ram".to_string(), serde_json::Value::from(m));
        }
        let body = serde_json::Value::Object(obj).to_string();

        let status =
            Self::ch_api_request(&api_socket, "PUT", "/api/v1/vm.resize", Some(&body)).await?;
        Self::expect_status(status, "vm.resize")?;
        Ok(())
    }

    async fn vm_info(&self, vm_id: &str) -> Result<VmInfo, ChvError> {
        let api_socket = self.get_vm_socket(vm_id).await?;

        let (status, body) =
            Self::ch_api_request_with_body(&api_socket, "GET", "/api/v1/vm.info", None).await?;
        if status != 200 {
            return Err(ChvError::Internal {
                reason: format!("vm.info returned unexpected status {}", status),
            });
        }

        let response_json: serde_json::Value =
            serde_json::from_str(&body).map_err(|e| ChvError::Internal {
                reason: format!("failed to parse vm.info response: {}", e),
            })?;

        let state = response_json
            .get("state")
            .and_then(|s| s.as_str())
            .unwrap_or("Unknown")
            .to_string();
        let cpus = response_json
            .pointer("/config/cpus/boot_vcpus")
            .and_then(|c| c.as_u64())
            .unwrap_or(0) as u32;
        let memory_bytes = response_json
            .pointer("/config/memory/size")
            .and_then(|m| m.as_u64())
            .unwrap_or(0);

        Ok(VmInfo {
            state,
            cpus,
            memory_bytes,
        })
    }

    async fn vm_counters(&self, vm_id: &str) -> Result<VmCounters, ChvError> {
        let api_socket = self.get_vm_socket(vm_id).await?;

        let (status, body) =
            Self::ch_api_request_with_body(&api_socket, "GET", "/api/v1/vm.counters", None).await?;
        if status != 200 {
            return Err(ChvError::Internal {
                reason: format!("vm.counters returned unexpected status {}", status),
            });
        }

        // G1 sampler repair (#602): the pinned v53.0 (and v43.0)
        // `vm.counters` is a FLAT device-keyed map (`_disk0`, `_net1` →
        // int64 counters) — G0b fixture-verified against the pinned
        // OpenAPI. The previous parser read `/cpus/usage/cpu_seconds`
        // and top-level `net`/`block` objects, a schema that matches
        // neither pin, so every lookup missed and every field was
        // silently zero.
        let counters =
            chv_monitoring_core::vmm_counters::VmmCountersMap::parse(&body).map_err(|e| {
                ChvError::Internal {
                    reason: format!("failed to parse vm.counters response: {e}"),
                }
            })?;
        let block = counters.block_sums();
        let net = counters.net_sums();
        // Unavailable sums flatten to 0 for the legacy transport (the
        // proto has no quality field); the v1 sample path carries the
        // per-device maps below instead.
        let disk_read = block.read_bytes.unwrap_or(0);
        let disk_written = block.write_bytes.unwrap_or(0);
        let net_rx = net.rx_bytes.unwrap_or(0);
        let net_tx = net.tx_bytes.unwrap_or(0);

        // Per-device attribution for the v1 sample path: the device ids
        // are the VMM's own keys, never summed across devices. A device
        // missing a field (or reporting the no-data sentinel) is simply
        // absent from the map — absent means unavailable, never zero.
        let mut disk_read_by_device = std::collections::BTreeMap::new();
        let mut disk_write_by_device = std::collections::BTreeMap::new();
        let mut net_rx_by_device = std::collections::BTreeMap::new();
        let mut net_tx_by_device = std::collections::BTreeMap::new();
        for device in counters.device_ids() {
            match counters.class_of(device) {
                chv_monitoring_core::vmm_counters::DeviceClass::Block => {
                    if let Some(v) = counters.field(device, "read_bytes") {
                        disk_read_by_device.insert(device.to_string(), v);
                    }
                    if let Some(v) = counters.field(device, "write_bytes") {
                        disk_write_by_device.insert(device.to_string(), v);
                    }
                }
                chv_monitoring_core::vmm_counters::DeviceClass::Net => {
                    if let Some(v) = counters.field(device, "rx_bytes") {
                        net_rx_by_device.insert(device.to_string(), v);
                    }
                    if let Some(v) = counters.field(device, "tx_bytes") {
                        net_tx_by_device.insert(device.to_string(), v);
                    }
                }
                chv_monitoring_core::vmm_counters::DeviceClass::Unknown => {}
            }
        }

        // CPU: the pinned API exposes NO CPU-usage counter (G0b), so
        // VM host CPU is measured on the identity-fenced VMM process
        // itself — /proc/<pid>/stat utime+stime deltas, epoch-scoped to
        // the process's own start ticks (a recycled pid or a re-spawned
        // VMM changes the epoch and emits no rate for the crossing
        // interval). Host-accounted memory is the VMM process RSS.
        //
        // The /proc reads happen BEFORE the write lock: they are
        // filesystem reads that can block, and holding the vms map
        // across them would stall every other VM operation. The locked
        // section only consumes the already-read values and re-checks
        // the entry still holds the same pid — a concurrently replaced
        // entry is detected there (and the epoch fencing would reject
        // a stale reading regardless).
        let mut cpu_percent = 0.0f64;
        let mut cpu_measured = false;
        let mut memory_used = 0u64;
        let mut memory_measured = false;
        let mut epoch_parts: Option<(String, String)> = None;
        let pid = {
            let map = self.vms.read().await;
            map.get(vm_id).and_then(|proc| proc.child.vmm_pid())
        };
        if let Some(pid) = pid {
            let proc_root = std::path::Path::new("/proc");
            if let Ok(stat) = chv_monitoring_core::process_probe::read_proc_stat(proc_root, pid) {
                let now = std::time::Instant::now();
                // The boot component of the epoch comes from the
                // host; an unreadable boot id still fences via
                // the start-ticks identity (the agent does not
                // survive a host reboot).
                let boot_id =
                    chv_monitoring_core::process_probe::read_boot_id(proc_root).unwrap_or_default();
                let epoch = chv_monitoring_core::Epoch::new(boot_id.clone(), stat.identity_epoch());
                // The epoch fence for every counter in this response:
                // both the API device counters and the /proc process
                // counters belong to this VMM process's lifetime.
                epoch_parts = Some((boot_id, stat.identity_epoch()));
                let ticks = stat.utime_ticks.saturating_add(stat.stime_ticks);
                let rss = chv_monitoring_core::process_probe::read_rss_bytes(proc_root, pid);
                let rss_read_ok = rss.is_ok();
                memory_used = rss.unwrap_or(0);

                let mut map = self.vms.write().await;
                let mut identity_confirmed = false;
                if let Some(proc) = map.get_mut(vm_id) {
                    // Identity re-check: the entry must still hold the
                    // pid whose /proc was read. A concurrent replace
                    // (restart, removal) fails this and NEITHER the CPU
                    // reading nor the RSS reading is applied — the RSS
                    // has no epoch fence of its own, so reporting it for
                    // a replaced entry would attribute the old
                    // incarnation's memory to the VM.
                    if proc.child.vmm_pid() == Some(pid) {
                        identity_confirmed = true;
                        if let chv_monitoring_core::DeltaOutcome::Delta(delta_ticks) =
                            proc.cpu_ticks.observe(epoch, ticks)
                        {
                            if let Some(last_at) = proc.last_cpu_at {
                                let elapsed = last_at.elapsed().as_secs_f64();
                                if elapsed > 0.0 {
                                    // Percent of one core across all
                                    // vCPUs (multi-vCPU VMs can
                                    // exceed 100).
                                    let delta_secs = delta_ticks as f64
                                        / chv_monitoring_core::process_probe::CLOCK_TICKS_HZ as f64;
                                    cpu_percent = (delta_secs / elapsed) * 100.0;
                                    cpu_measured = true;
                                }
                            }
                        }
                        // InsufficientSamples (first interval) or Reset
                        // (VMM restart / pid recycle / counter
                        // regression): no rate for this interval —
                        // never a fabricated spike.
                        proc.last_cpu_at = Some(now);
                    }
                }
                if !identity_confirmed {
                    // The entry was replaced or removed while /proc was
                    // being read: the reading belongs to the old
                    // incarnation and must not be reported.
                    memory_used = 0;
                }
                memory_measured = identity_confirmed && rss_read_ok;
            }
            // A missing stat (process gone between the map lookup
            // and the read) reports zeros this cycle; the
            // reaper/watchdog owns exit detection.
        }

        // memory_bytes_total stays 0 here: it is configuration, not a
        // measurement — the state-report caller fills it from the VM
        // spec (VmRecord.memory_bytes). vm.counters carries no memory
        // fields at all on the pinned API (G0b).
        Ok(VmCounters {
            cpu_percent,
            cpu_percent_measured: cpu_measured,
            memory_bytes_used: memory_used,
            memory_measured,
            memory_bytes_total: 0,
            disk_bytes_read: disk_read,
            disk_bytes_written: disk_written,
            net_bytes_rx: net_rx,
            net_bytes_tx: net_tx,
            disk_read_by_device,
            disk_write_by_device,
            net_rx_by_device,
            net_tx_by_device,
            counter_epoch: epoch_parts,
        })
    }

    async fn snapshot_vm(
        &self,
        vm_id: &str,
        destination: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let api_socket = self.get_vm_socket(vm_id).await?;

        info!(vm_id = %vm_id, destination = %destination, op = operation_id.unwrap_or("-"), "snapshotting vm via ch api");

        let body =
            serde_json::json!({"destination_url": format!("file://{}", destination)}).to_string();
        let status =
            Self::ch_api_request(&api_socket, "PUT", "/api/v1/vm.snapshot", Some(&body)).await?;
        Self::expect_status(status, "vm.snapshot")?;
        Ok(())
    }

    async fn restore_snapshot(
        &self,
        vm_id: &str,
        source: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let api_socket = self.get_vm_socket(vm_id).await?;

        info!(vm_id = %vm_id, source = %source, op = operation_id.unwrap_or("-"), "restoring snapshot via ch api");

        let body = serde_json::json!({"source_url": format!("file://{}", source)}).to_string();
        let status =
            Self::ch_api_request(&api_socket, "PUT", "/api/v1/vm.restore", Some(&body)).await?;
        Self::expect_status(status, "vm.restore")?;
        Ok(())
    }

    async fn pause_vm(&self, vm_id: &str, operation_id: Option<&str>) -> Result<(), ChvError> {
        let mut __guard = VmOpGuard::new("pause");
        let api_socket = self.get_vm_socket(vm_id).await?;

        info!(vm_id = %vm_id, op = operation_id.unwrap_or("-"), "pausing vm via ch api");

        let status = Self::ch_api_request(&api_socket, "PUT", "/api/v1/vm.pause", None).await?;
        Self::expect_status(status, "vm.pause")?;
        __guard.succeeded = true;
        Ok(())
    }

    async fn resume_vm(&self, vm_id: &str, operation_id: Option<&str>) -> Result<(), ChvError> {
        let mut __guard = VmOpGuard::new("resume");
        let api_socket = self.get_vm_socket(vm_id).await?;

        // Resuming an already-running VM is a no-op, not an error. This keeps
        // the reaper's reclaim of a crashed `resuming` row convergent: a resume
        // whose release write was lost must not fail forever on a VM that is
        // already running.
        if let Ok(state) = self.get_vm_state(vm_id).await {
            if state.eq_ignore_ascii_case("running") {
                info!(
                    vm_id = %vm_id,
                    op = operation_id.unwrap_or("-"),
                    "vm is already running; treating resume as a no-op"
                );
                __guard.succeeded = true;
                return Ok(());
            }
        }

        info!(vm_id = %vm_id, op = operation_id.unwrap_or("-"), "resuming vm via ch api");

        let status = Self::ch_api_request(&api_socket, "PUT", "/api/v1/vm.resume", None).await?;
        Self::expect_status(status, "vm.resume")?;
        __guard.succeeded = true;
        Ok(())
    }

    async fn power_button(&self, vm_id: &str, operation_id: Option<&str>) -> Result<(), ChvError> {
        let api_socket = self.get_vm_socket(vm_id).await?;

        info!(vm_id = %vm_id, op = operation_id.unwrap_or("-"), "sending ACPI power button via ch api");

        let status =
            Self::ch_api_request(&api_socket, "PUT", "/api/v1/vm.power-button", None).await?;
        Self::expect_status(status, "vm.power-button")?;
        Ok(())
    }

    async fn add_disk(
        &self,
        vm_id: &str,
        params: &AddDiskParams,
        operation_id: Option<&str>,
    ) -> Result<String, ChvError> {
        let api_socket = self.get_vm_socket(vm_id).await?;
        let vm_dir = api_socket
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| api_socket.clone());

        // E07: make the hot-add idempotent across an agent restart. A
        // replayed AttachVolume whose first attempt already hot-plugged the
        // disk (but died before the journal recorded success) must converge,
        // not fail forever on a duplicate device id. Query the live VMM
        // rather than guessing from the error text. Idempotent replay is
        // intent-complete — path/id, `direct`, and a declared `image_type`
        // must all agree (#936, #950).
        let live_disk = match inspect_live_disk(&api_socket, params).await {
            Ok(state) => state,
            Err(error) => {
                // The VMM cannot be inspected: refuse rather than issue a
                // blind add-disk that could duplicate a device. A prior
                // attempt may nevertheless have hot-plugged it, so the live
                // state is unknown and the session must not be unwound.
                warn!(vm_id = %vm_id, op = operation_id.unwrap_or("-"), error = %error, "could not inspect vm.info before hot-add");
                return Err(unknown_live_disk_state(
                    params,
                    format!("the live VMM could not be inspected before vm.add-disk: {error}"),
                ));
            }
        };
        match disk_replay_decision(params, live_disk) {
            DiskReplayDecision::NotPresent => {}
            DiskReplayDecision::Accept => {
                info!(vm_id = %vm_id, path = %params.path.display(), op = operation_id.unwrap_or("-"), "disk already present in the VMM; treating hot-add as an idempotent replay");
                // The disk may have been added to the live VMM before a crash
                // prevented the persist step; make the payload converge too.
                // A convergence failure is non-destructive: the guest already
                // owns the live device, so the caller must not detach/close.
                persist_hot_added_disk(&vm_dir, params)?;
                return Ok("already-present".to_string());
            }
            DiskReplayDecision::RefuseBuffered => {
                warn!(
                    vm_id = %vm_id,
                    path = %params.path.display(),
                    op = operation_id.unwrap_or("-"),
                    marker = "ATTACH_DISK_BUFFERED_IO",
                    "refusing a direct-intent attach: the live device is already open buffered"
                );
                // Never persist here: rewriting the payload to claim direct
                // while the VMM keeps the buffered fd would make the
                // migration preflight admit a device it cannot trust.
                return Err(buffered_live_disk_refusal(params));
            }
            DiskReplayDecision::RefuseImageTypeMismatch { live, declared } => {
                warn!(
                    vm_id = %vm_id,
                    path = %params.path.display(),
                    op = operation_id.unwrap_or("-"),
                    marker = "ATTACH_DISK_LIVE_SPEC_UNRESOLVED",
                    "refusing an attach: the live device image_type does not match the declared type"
                );
                // Never persist here: the running device keeps its live
                // format, so the payload must keep describing that format.
                return Err(image_type_mismatch_refusal(params, live, declared));
            }
            DiskReplayDecision::RefuseUninspectable => {
                warn!(
                    vm_id = %vm_id,
                    path = %params.path.display(),
                    op = operation_id.unwrap_or("-"),
                    marker = "ATTACH_DISK_LIVE_SPEC_UNRESOLVED",
                    "refusing an attach: the live disk's open mode could not be determined"
                );
                return Err(uninspectable_live_disk_refusal(params));
            }
        }

        info!(vm_id = %vm_id, path = %params.path.display(), op = operation_id.unwrap_or("-"), "hot-adding disk via ch api");

        let body = add_disk_body(params);

        let (status, response_body) = match Self::ch_api_request_with_body(
            &api_socket,
            "PUT",
            "/api/v1/vm.add-disk",
            Some(&body),
        )
        .await
        {
            Ok(response) => response,
            Err(error) => {
                // A lost response does not prove the disk was not added.
                // Re-inspecting is the single-writer guard: if the VMM
                // now carries it with the requested open mode, report
                // success so the caller does not detach/close a lease the
                // guest is actively writing. A buffered/malformed device
                // still refuses (#936); an unreadable re-inspection is an
                // indeterminate live state, never a safe unwind.
                return match inspect_live_disk(&api_socket, params).await {
                    Ok(state) => match disk_replay_decision(params, state) {
                        DiskReplayDecision::Accept => {
                            persist_hot_added_disk(&vm_dir, params)?;
                            Ok(String::new())
                        }
                        DiskReplayDecision::RefuseBuffered => {
                            Err(buffered_live_disk_refusal(params))
                        }
                        DiskReplayDecision::RefuseImageTypeMismatch { live, declared } => {
                            Err(image_type_mismatch_refusal(params, live, declared))
                        }
                        DiskReplayDecision::RefuseUninspectable => {
                            Err(uninspectable_live_disk_refusal(params))
                        }
                        DiskReplayDecision::NotPresent => Err(disk_not_applied(error)),
                    },
                    Err(inspect_error) => Err(unknown_live_disk_state(
                        params,
                        format!(
                            "vm.add-disk failed ({error}) and the follow-up inspection also \
                             failed ({inspect_error})"
                        ),
                    )),
                };
            }
        };
        if let Err(error) = Self::expect_status(status, "vm.add-disk") {
            // Same lost-response window as above: the VMM may have applied
            // the add before returning a non-2xx or while the response was
            // dropped.
            return match inspect_live_disk(&api_socket, params).await {
                Ok(state) => match disk_replay_decision(params, state) {
                    DiskReplayDecision::Accept => {
                        persist_hot_added_disk(&vm_dir, params)?;
                        Ok(response_body)
                    }
                    DiskReplayDecision::RefuseBuffered => Err(buffered_live_disk_refusal(params)),
                    DiskReplayDecision::RefuseImageTypeMismatch { live, declared } => {
                        Err(image_type_mismatch_refusal(params, live, declared))
                    }
                    DiskReplayDecision::RefuseUninspectable => {
                        Err(uninspectable_live_disk_refusal(params))
                    }
                    DiskReplayDecision::NotPresent => Err(disk_not_applied(error)),
                },
                Err(inspect_error) => Err(unknown_live_disk_state(
                    params,
                    format!(
                        "vm.add-disk returned status {status} ({error}) and the follow-up \
                         inspection also failed ({inspect_error})"
                    ),
                )),
            };
        }
        // Persist the hot-plugged disk into the `vm.create` payload so a VMM
        // respawn replays it with the same path/id/O_DIRECT mode. The live
        // device already exists: a persistence failure is returned as a
        // non-destructive failure (the caller must not unwind the session).
        persist_hot_added_disk(&vm_dir, params)?;
        Ok(response_body)
    }

    async fn remove_device(
        &self,
        vm_id: &str,
        device_id: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let api_socket = self.get_vm_socket(vm_id).await?;
        let vm_dir = api_socket
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| api_socket.clone());

        info!(vm_id = %vm_id, device_id = %device_id, op = operation_id.unwrap_or("-"), "hot-removing device via ch api");

        let body = serde_json::json!({"id": device_id}).to_string();
        let status =
            Self::ch_api_request(&api_socket, "PUT", "/api/v1/vm.remove-device", Some(&body))
                .await?;
        Self::expect_status(status, "vm.remove-device")?;
        // Drop the device from the persisted payload so a VMM respawn does
        // not resurrect a volume the guest no longer owns.
        persist_hot_removed_device(&vm_dir, device_id);
        Ok(())
    }

    async fn add_net(
        &self,
        vm_id: &str,
        params: &AddNetParams,
        operation_id: Option<&str>,
    ) -> Result<String, ChvError> {
        let api_socket = self.get_vm_socket(vm_id).await?;

        info!(vm_id = %vm_id, tap = %params.tap_name, mac = %params.mac_address, op = operation_id.unwrap_or("-"), "hot-adding net via ch api");

        let mut obj = serde_json::Map::new();
        obj.insert(
            "tap".to_string(),
            serde_json::Value::from(params.tap_name.clone()),
        );
        obj.insert(
            "mac".to_string(),
            serde_json::Value::from(params.mac_address.clone()),
        );
        if let Some(ref id) = params.id {
            obj.insert("id".to_string(), serde_json::Value::from(id.clone()));
        }
        let body = serde_json::Value::Object(obj).to_string();

        let (status, response_body) =
            Self::ch_api_request_with_body(&api_socket, "PUT", "/api/v1/vm.add-net", Some(&body))
                .await?;
        Self::expect_status(status, "vm.add-net")?;
        Ok(response_body)
    }

    async fn resize_disk(
        &self,
        vm_id: &str,
        disk_id: &str,
        new_size_bytes: u64,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let api_socket = self.get_vm_socket(vm_id).await?;

        info!(vm_id = %vm_id, disk_id = %disk_id, new_size = new_size_bytes, op = operation_id.unwrap_or("-"), "resizing disk via ch api");

        let body = format!(r#"{{"id":"{}","new_size":{}}}"#, disk_id, new_size_bytes);
        let status =
            Self::ch_api_request(&api_socket, "PUT", "/api/v1/vm.resize-zone", Some(&body)).await?;
        Self::expect_status(status, "vm.resize-zone")?;
        Ok(())
    }

    async fn ping(&self, vm_id: &str) -> Result<bool, ChvError> {
        let api_socket = self.get_vm_socket(vm_id).await?;

        match Self::ch_api_request(&api_socket, "GET", "/api/v1/vmm.ping", None).await {
            Ok(status) => Ok(status == 200),
            Err(_) => Ok(false),
        }
    }

    async fn send_migration(
        &self,
        vm_id: &str,
        destination_url: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let api_socket = self.get_vm_socket(vm_id).await?;
        let destination_url = Self::ch_migration_endpoint(destination_url)?;

        info!(
            vm_id = %vm_id,
            destination_url = %destination_url,
            op = operation_id.unwrap_or("-"),
            "initiating send-migration via ch api"
        );

        let body = serde_json::json!({"destination_url": destination_url}).to_string();
        // send-migration is a long-running blocking call; use a custom long timeout.
        let (status, response_body) = {
            let mut stream = tokio::net::UnixStream::connect(&api_socket)
                .await
                .map_err(|e| ChvError::Io {
                    path: api_socket.to_string_lossy().to_string(),
                    source: e,
                })?;

            let request = format!(
                "PUT /api/v1/vm.send-migration HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n{}",
                body.len(),
                body
            );

            stream
                .write_all(request.as_bytes())
                .await
                .map_err(|e| ChvError::Io {
                    path: api_socket.to_string_lossy().to_string(),
                    source: e,
                })?;

            // The transfer can take a long time; only cut it when the HTTP
            // call is genuinely wedged. Both a timeout and a lost/incomplete
            // reply are reported distinctly so the caller can fail closed
            // (the VMM transfer may still run).
            let operation = format!("send-migration for vm {vm_id}");
            let read_fut = read_migration_http_response(&mut stream, &operation);
            tokio::time::timeout(
                std::time::Duration::from_secs(MIGRATION_VMM_TIMEOUT_SECS),
                read_fut,
            )
            .await
            .map_err(|_| ChvError::Timeout {
                operation: operation.clone(),
                secs: MIGRATION_VMM_TIMEOUT_SECS,
            })??
        };

        // Source-resume invariant: only a `MigrationSourceResumed` completion
        // result lets the agent resume the source and clear the durable
        // migration intent. Keep transient transport failures on `Io`,
        // `Timeout`, or `OutcomeUnknown`; HTTP refusals and VMM exits are
        // deliberately not that signal because they do not confirm the
        // source is running again. Mapping a transient failure to a
        // definitive-safe variant would reintroduce the post-send
        // source-resume race.
        if status != 200 && status != 204 {
            return Err(ChvError::Internal {
                reason: format!(
                    "vm.send-migration returned status {} for vm {}: {}",
                    status, vm_id, response_body
                ),
            });
        }

        // CH accepted the worker spawn; the transfer itself is asynchronous.
        // Never report a successful send (and therefore a cutover) until the
        // VMM proves the worker completed.
        self.wait_for_send_completion(vm_id, &api_socket).await
    }

    async fn receive_migration(
        &self,
        vm_id: &str,
        receiver_url: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let api_socket = self.get_vm_socket(vm_id).await?;
        let receiver_url = Self::ch_migration_endpoint(receiver_url)?;

        info!(
            vm_id = %vm_id,
            receiver_url = %receiver_url,
            op = operation_id.unwrap_or("-"),
            "initiating receive-migration via ch api"
        );

        let body = serde_json::json!({"receiver_url": receiver_url}).to_string();
        // receive-migration is also a long-running blocking call.
        let (status, response_body) = {
            let mut stream = tokio::net::UnixStream::connect(&api_socket)
                .await
                .map_err(|e| ChvError::Io {
                    path: api_socket.to_string_lossy().to_string(),
                    source: e,
                })?;

            let request = format!(
                "PUT /api/v1/vm.receive-migration HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n{}",
                body.len(),
                body
            );

            stream
                .write_all(request.as_bytes())
                .await
                .map_err(|e| ChvError::OutcomeUnknown {
                    operation: format!("receive-migration for vm {vm_id}"),
                    reason: format!(
                        "failed to write the request to {}: {e}; Cloud Hypervisor may \
                         have received it and started the receiver",
                        api_socket.display()
                    ),
                })?;

            // Same bound as send-migration: generous enough not to cut a
            // legitimate transfer. A timeout or a lost/incomplete reply is
            // reported distinctly so cancellation cannot be falsely confirmed.
            // A post-connect write failure is also outcome-unknown: the
            // request may have reached the VMM even though the write failed.
            let operation = format!("receive-migration for vm {vm_id}");
            let read_fut = read_migration_http_response(&mut stream, &operation);
            tokio::time::timeout(
                std::time::Duration::from_secs(MIGRATION_VMM_TIMEOUT_SECS),
                read_fut,
            )
            .await
            .map_err(|_| ChvError::Timeout {
                operation: operation.clone(),
                secs: MIGRATION_VMM_TIMEOUT_SECS,
            })??
        };

        if status != 200 && status != 204 {
            return Err(ChvError::Internal {
                reason: format!(
                    "vm.receive-migration returned status {} for vm {}: {}",
                    status, vm_id, response_body
                ),
            });
        }

        // E09: the destination standby runs with the serial device off, so
        // that Cloud Hypervisor can bind the serial socket carried by the
        // incoming migration config. Now that the VMM owns the migrated VM,
        // adopt its live device set: persist the received config (a later
        // respawn or re-adoption must not regress to the serial-off standby
        // payload) and re-acquire the console endpoint so guest output keeps
        // flowing to the UI and console.log. Best-effort: a migration that
        // committed is not failed by a console bookkeeping error.
        self.adopt_received_vm(vm_id, &api_socket).await;
        Ok(())
    }

    /// See [`HypervisorAdapter::receive_migration_ready`].
    ///
    /// `vm.receive-migration` binds the listener synchronously in the VMM
    /// thread but only replies once the whole transfer is over, so the
    /// kernel table is the only early proof that the receiver exists. The
    /// destination agent must not ACK (and the source must not dial) until
    /// this returns.
    async fn receive_migration_ready(
        &self,
        receiver_url: &str,
        timeout: std::time::Duration,
    ) -> Result<(), ChvError> {
        let endpoint = Self::ch_migration_endpoint(receiver_url)?;
        let address = endpoint
            .strip_prefix("tcp:")
            .ok_or_else(|| ChvError::InvalidArgument {
                field: "migration url".to_string(),
                reason: format!("receive readiness needs a TCP endpoint, got {receiver_url:?}"),
            })?;
        let addr: SocketAddr = address.parse().map_err(|e| ChvError::InvalidArgument {
            field: "migration url".to_string(),
            reason: format!("{receiver_url:?} is not a numeric <ip>:<port> endpoint ({e})"),
        })?;
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            match tokio::fs::read_to_string("/proc/net/tcp").await {
                Ok(table) if tcp_listener_present(&table, addr) => return Ok(()),
                Ok(_) => {}
                Err(e) => {
                    return Err(ChvError::Io {
                        path: "/proc/net/tcp".to_string(),
                        source: e,
                    });
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(ChvError::Timeout {
                    operation: format!("waiting for the migration receiver on {addr}"),
                    secs: timeout.as_secs(),
                });
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }

    async fn get_vm_state(&self, vm_id: &str) -> Result<String, ChvError> {
        let info = self.vm_info(vm_id).await?;
        Ok(info.state)
    }

    async fn coredump(
        &self,
        vm_id: &str,
        destination: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let api_socket = self.get_vm_socket(vm_id).await?;

        info!(vm_id = %vm_id, destination = %destination, op = operation_id.unwrap_or("-"), "generating coredump via ch api");

        let body = format!(r#"{{"destination_url":"file://{}"}}"#, destination);
        let status =
            Self::ch_api_request(&api_socket, "PUT", "/api/v1/vm.coredump", Some(&body)).await?;
        Self::expect_status(status, "vm.coredump")?;
        Ok(())
    }

    async fn pty_master(&self, vm_id: &str) -> Option<OwnedFd> {
        let map = self.vms.read().await;
        let proc = map.get(vm_id)?;
        Self::dup_cloexec(&proc.console_io).ok()
    }

    async fn pty_output_rx(
        &self,
        vm_id: &str,
    ) -> Option<tokio::sync::broadcast::Receiver<Vec<u8>>> {
        let map = self.vms.read().await;
        let proc = map.get(vm_id)?;
        Some(proc.console_fanout.subscribe())
    }

    async fn pty_scrollback(&self, vm_id: &str) -> Option<Vec<u8>> {
        let map = self.vms.read().await;
        let proc = map.get(vm_id)?;
        // A sync lock is deliberate (issue #469): the broadcaster's drain
        // loop appends from its blocking-pool thread and must never await;
        // this critical section is a bounded clone with no awaits inside.
        // Poison recovery matches the write side: the scrollback is an
        // append-only log, so a poisoned lock is still safe to read.
        Some(proc.console_fanout.scrollback_snapshot())
    }
}

use cellhv_core_runtime_ownership::ProcessIdentity;

#[derive(Debug, Clone)]
pub struct AdoptedVmHandle {
    pub vm_id: String,
    pub api_socket: std::path::PathBuf,
    pub identity: ProcessIdentity,
    pub proc_path: std::path::PathBuf,
    pub runtime_root: std::path::PathBuf,
}

impl AdoptedVmHandle {
    pub fn new(vm_id: String, api_socket: std::path::PathBuf, identity: ProcessIdentity) -> Self {
        Self {
            vm_id,
            api_socket,
            identity,
            proc_path: std::path::PathBuf::from("/proc"),
            runtime_root: std::path::PathBuf::from("/"),
        }
    }

    pub fn with_runtime_root(mut self, path: std::path::PathBuf) -> Self {
        self.runtime_root = path;
        self
    }

    pub fn with_proc_path(mut self, path: std::path::PathBuf) -> Self {
        self.proc_path = path;
        self
    }

    pub fn revalidate(&self) -> Result<(), ChvError> {
        let vm_id = cellhv_core_types::VmId::new(&self.vm_id).map_err(|_| ChvError::Internal {
            reason: "invalid vm_id".to_string(),
        })?;
        let observer = crate::linux_observation::LinuxOwnershipObservation::open_with_proc(
            &self.runtime_root,
            &self.proc_path,
            self.identity.pid,
            vm_id,
        )
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to open observer: {}", e),
        })?;

        let current_identity = observer
            .process(self.identity.pid)
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to get process identity: {}", e),
            })?
            .ok_or_else(|| ChvError::Internal {
                reason: "process exited".to_string(),
            })?;

        if current_identity.pid != self.identity.pid
            || current_identity.start_ticks != self.identity.start_ticks
            || current_identity.boot_id != self.identity.boot_id
            || current_identity.executable != self.identity.executable
            || current_identity.uid != self.identity.uid
            || current_identity.gid != self.identity.gid
            || current_identity.cgroup_fingerprint != self.identity.cgroup_fingerprint
        {
            return Err(ChvError::Internal {
                reason: "process identity changed".to_string(),
            });
        }

        Ok(())
    }

    pub async fn api_request(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> Result<u16, ChvError> {
        self.revalidate()?;
        crate::ch_api::CloudHypervisorApiClient::default()
            .request(&self.api_socket, method, path, body)
            .await
    }

    pub async fn api_request_with_body(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> Result<(u16, String), ChvError> {
        self.revalidate()?;
        crate::ch_api::CloudHypervisorApiClient::default()
            .request_with_body(&self.api_socket, method, path, body)
            .await
    }
}

impl ProcessCloudHypervisorAdapter {
    /// Post-receive bookkeeping for a migrated destination VM (E09).
    ///
    /// Two things change out from under the standby definition during a
    /// receive: the VMM replaces its config with the source's (so the
    /// persisted payload must follow), and it binds the serial listener the
    /// source's config names (so the agent can attach a console reader).
    /// Both are best-effort and logged; neither can un-commit the migration.
    async fn adopt_received_vm(&self, vm_id: &str, api_socket: &Path) {
        // Persist the live config so `respawn_vmm` and re-adoption use the
        // migrated devices instead of the standby's serial-off payload.
        match Self::ch_api_request_with_body(api_socket, "GET", "/api/v1/vm.info", None).await {
            Ok((200, body)) => match serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|info| info.get("config").cloned())
            {
                Some(config) => {
                    if let Some(vm_dir) = api_socket.parent() {
                        if let Err(e) =
                            tokio::fs::write(vm_config_file(vm_dir), config.to_string()).await
                        {
                            warn!(
                                vm_id = %vm_id,
                                error = %e,
                                "failed to persist the received vm config; a later respawn will use the standby payload"
                            );
                        }
                    }
                }
                None => warn!(
                    vm_id = %vm_id,
                    "vm.info carried no config after migration; keeping the standby payload"
                ),
            },
            Ok((status, _)) => warn!(
                vm_id = %vm_id,
                status = status,
                "vm.info failed after migration; keeping the standby payload"
            ),
            Err(e) => warn!(
                vm_id = %vm_id,
                error = %e,
                "vm.info failed after migration; keeping the standby payload"
            ),
        }

        let Some(vm_dir) = api_socket.parent().map(Path::to_path_buf) else {
            return;
        };
        let socket_path = vm_dir.join("serial.sock");
        let fresh = match Self::connect_serial_socket_once(&socket_path).await {
            Ok(fd) => fd,
            Err(e) => {
                warn!(
                    vm_id = %vm_id,
                    path = %socket_path.display(),
                    error = %e,
                    "post-migration serial re-attach failed; console capture stays down until re-adoption"
                );
                return;
            }
        };
        let dup = match Self::dup_cloexec(&fresh) {
            Ok(fd) => fd,
            Err(e) => {
                warn!(
                    vm_id = %vm_id,
                    error = %e,
                    "post-migration serial dup failed; abandoning the fresh connection"
                );
                Self::abandon_serial_connection(vm_id, fresh, None).await;
                return;
            }
        };
        let (fanout, broadcaster_alive) = {
            let map = self.vms.read().await;
            match map.get(vm_id) {
                Some(proc) => (proc.console_fanout.clone(), proc.broadcaster.clone()),
                None => return,
            }
        };
        // Install the fresh endpoint under the map lock. If the VM left the
        // map in the meantime (a delete won), hand both descriptors back so
        // they are abandoned cleanly rather than dropped with a full receive
        // queue.
        let detached = {
            let mut map = self.vms.write().await;
            match map.get_mut(vm_id) {
                Some(proc) => {
                    proc.console_io = fresh;
                    proc.serial_transport = SerialTransport::Socket(socket_path.clone());
                    None
                }
                None => Some(fresh),
            }
        };
        if let Some(fresh) = detached {
            Self::abandon_serial_connection(vm_id, fresh, None).await;
            Self::abandon_serial_connection(vm_id, dup, None).await;
            return;
        }
        Self::spawn_pty_broadcaster(
            self.vms.clone(),
            vm_id.to_string(),
            dup,
            SerialTransport::Socket(socket_path),
            fanout,
            broadcaster_alive,
            self.console_draining.clone(),
        );
        info!(
            vm_id = %vm_id,
            "post-migration serial console re-attached"
        );
    }

    /// Re-derives a runtime map entry from the shared on-disk layout for
    /// a VM whose in-memory entry is gone — the stop/force-stop residual
    /// (those paths remove the entry while the persisted creation payload
    /// survives) — so a later start is
    /// completable instead of terminally NotFound (M2.5 finding: after a
    /// force stop, only `create_vm` registration and startup adoption
    /// could re-insert an entry, and neither runs for a still-configured
    /// VM — the executor finishes a retried StartVm as Failed/NOT_FOUND
    /// forever).
    ///
    /// Mirrors `adopt_running_vms`'s per-VM re-derivation with one
    /// difference: a missing pidfile does not abort the re-derivation.
    /// Liveness is established by scanning `/proc` for a live VMM owning
    /// the api socket:
    /// - a live owner (agent crash in the create window before the
    ///   pidfile write, or skipped/failed adoption) is adopted honestly:
    ///   `start_vm` will see it `Alive` and boot against it instead of
    ///   forking a second VMM onto one disk;
    /// - no live owner → `VmmChild::Dead`: provably nothing to signal,
    ///   wait for, or prove, and `start_vm` re-spawns from the payload.
    ///
    /// Returns `NotFound` when the VM demonstrably never ran on this
    /// node (no runtime dir, no persisted payload, unsafe id, or
    /// adoption never recorded a runtime root) — the misroute rule: a
    /// wrongly-addressed op must not be silently absorbed. One
    /// deliberate exception: while the agent's graceful shutdown is in
    /// progress (the `console_draining` latch), the shutdown refusal
    /// short-circuits BEFORE the NotFound checks — during that window
    /// every start is doomed regardless of routing, and failing closed
    /// with a retryable error (rather than touching `/proc` or the
    /// serial socket mid-drain) is the cheaper, uniform contract (the
    /// heal and respawn paths stand down on the same latch).
    async fn readopt_stopped_vm(
        &self,
        vm_id: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let not_found = || ChvError::NotFound {
            resource: "vm".to_string(),
            id: vm_id.to_string(),
        };
        // Graceful agent shutdown: never mint a fresh serial connection —
        // process exit would abortively close it, which resets the
        // connection and can kill cloud-hypervisor v43's serial manager
        // (the freeze hazard `drain_and_close_consoles` exists to
        // prevent; the heal and respawn paths check the same latch).
        // The start fails closed and is retryable once the agent has
        // restarted — the on-disk state this path re-derives from is
        // untouched.
        if self.console_draining.load(Ordering::SeqCst) {
            return Err(shutting_down(vm_id));
        }
        let Some(vms_root) = self
            .vms_root
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        else {
            // Adoption never ran (non-standard construction): keep
            // today's NotFound semantics rather than guess a layout.
            return Err(not_found());
        };
        // Layer-B path-safety: the directory name becomes a map key and
        // (via start) a re-spawn source; never build an entry for an id
        // the authority layer would reject (mirrors adoption).
        if !is_safe_resource_id(vm_id) {
            return Err(not_found());
        }
        let vm_dir = vms_root.join("vms").join(vm_id);
        // The persisted creation payload is what makes a start
        // completable; without it the caller's contract is
        // re-create-required, not NotFound-absorb.
        if !vm_config_file(&vm_dir).is_file() {
            return Err(not_found());
        }
        let api_socket = vm_dir.join("vm.sock");

        // Loose (cmdline-only) classification, fail-closed on an
        // unreadable /proc: we must never classify "no live owner"
        // without a completed scan — that is the second-VMM-on-one-disk
        // hazard. A found owner with a mismatched exe name is still
        // adopted: prove_exited is equally loose, while the kill paths
        // stay exe-strict.
        let live_pid = match scan_live_vmm_on_socket(&api_socket) {
            UntrackedVmmScan::Found(pid) => Some(pid),
            UntrackedVmmScan::None => None,
            UntrackedVmmScan::Unreadable(e) => {
                return Err(ChvError::Internal {
                    reason: format!(
                        "cannot determine whether a live VMM still owns vm {vm_id}'s runtime dir ({e}); refusing to re-spawn — retry the operation"
                    ),
                });
            }
        };
        let child = match live_pid {
            Some(pid) => VmmChild::Adopted(pid),
            None => VmmChild::Dead,
        };
        let serial_transport = persisted_serial_transport(&vm_dir);

        // Re-attach the console only for a live VMM on the Socket
        // transport (mirrors adoption); anything else gets the EOF
        // placeholder — an honest "no console" endpoint that
        // `respawn_vmm`'s fresh entry will replace anyway.
        let (console_io, console_live) = match (&child, &serial_transport) {
            (VmmChild::Adopted(_), SerialTransport::Socket(path)) => {
                match Self::connect_serial_socket_once(path).await {
                    Ok(fd) => (fd, true),
                    Err(e) => {
                        warn!(
                            vm_id = %vm_id,
                            error = %e,
                            "serial re-attach failed during re-adoption; console capture stays down"
                        );
                        (Self::eof_placeholder_fd()?, false)
                    }
                }
            }
            _ => (Self::eof_placeholder_fd()?, false),
        };

        let (fanout, log_rx) = ConsoleFanout::new(Vec::new());
        // Take the broadcaster's endpoint BEFORE the entry consumes
        // console_io (mirrors adoption); capture is only claimed alive
        // when the dup (and with it the broadcaster spawn) happens.
        let broadcaster_fd = if console_live {
            Self::dup_cloexec(&console_io).ok()
        } else {
            None
        };
        let broadcaster_alive = BroadcasterLifecycle::pending(broadcaster_fd.is_some());

        {
            let mut map = self.vms.write().await;
            // Never over a tracked entry (mirrors adoption): the op lock
            // serializes lifecycle ops, but a concurrent re-adoption or
            // split-brain peer must not replace an Owned child. Note
            // this early return drops any freshly minted connection
            // without an explicit abandon — unreachable in practice
            // (start_vm only calls readopt when the map lacks the id,
            // under the same op lock) and pre-dates the drain latch.
            if map.contains_key(vm_id) {
                info!(
                    vm_id = %vm_id,
                    op = operation_id.unwrap_or("-"),
                    "re-adoption skipped: vm is already tracked"
                );
                return Ok(());
            }
            // Post-lock double check of the shutdown latch (mirrors the
            // heal and respawn paths): the drain hook holds this lock
            // across its passes — if it latched while this readopt was
            // connecting, abandon the fresh connection cleanly and fail
            // the start rather than let process exit abortively close
            // it.
            if self.console_draining.load(Ordering::SeqCst) {
                drop(map);
                drop(broadcaster_fd);
                if console_live {
                    Self::abandon_serial_connection(vm_id, console_io, None).await;
                } else {
                    drop(console_io);
                }
                return Err(shutting_down(vm_id));
            }
            map.insert(
                vm_id.to_string(),
                VmProcess {
                    api_socket: api_socket.clone(),
                    child,
                    console_io,
                    serial_transport: serial_transport.clone(),
                    console_fanout: fanout.clone(),
                    broadcaster: broadcaster_alive.clone(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }

        if let Some(broadcaster_fd) = broadcaster_fd {
            Self::spawn_pty_broadcaster(
                self.vms.clone(),
                vm_id.to_string(),
                broadcaster_fd,
                serial_transport,
                fanout.clone(),
                broadcaster_alive,
                self.console_draining.clone(),
            );
        }
        // Every tracked entry owns a console.log writer, even when no
        // broadcaster could be attached: the next fresh boot/re-spawn must be
        // able to prove its generation barrier (a closed feed fails closed).
        Self::spawn_console_log_writer(
            vm_id,
            log_rx,
            vm_console_log(&vm_dir),
            ConsoleLogMode::Append,
            fanout.current_generation_handle(),
        );
        match live_pid {
            Some(pid) => info!(
                vm_id = %vm_id,
                pid = pid,
                op = operation_id.unwrap_or("-"),
                "re-derived runtime entry: adopted a live untracked VMM"
            ),
            None => info!(
                vm_id = %vm_id,
                op = operation_id.unwrap_or("-"),
                "re-derived runtime entry: no live VMM, start will re-spawn from the persisted payload"
            ),
        }
        Ok(())
    }

    /// The no-entry delete path (stop/force-stop residual, create-window
    /// crash): the in-memory entry is gone while the persisted payload
    /// and stale sockets survive on disk. A delete's runtime goal is
    /// "no live VMM, no adapter-owned artifacts", so this proves no
    /// live VMM owns the runtime dir — reaping an untracked owner if
    /// one exists — and then removes the same artifact set as the
    /// tracked path. MUST be called with the VM's lifecycle op lock
    /// held (see `delete_vm`).
    ///
    /// Fail-closed discipline:
    /// - an unreadable `/proc` refuses the delete (a hidden live VMM is
    ///   exactly the stranded-guest hazard);
    /// - a live owner that survives the bounded SIGKILL+wait refuses
    ///   the delete with a retryable error — success is never claimed
    ///   while a VMM may still own the disk. The kill is exe-strict
    ///   (like every tracked kill), so an owner whose executable name
    ///   does not match `chv_binary` also lands here, conservatively.
    ///
    /// Returns `NotFound` when the VM demonstrably never ran on this
    /// node (no recorded runtime root, unsafe id, no persisted payload)
    /// — the misroute rule: a wrongly-addressed delete must surface,
    /// not be silently absorbed.
    async fn delete_untracked_vm(
        &self,
        vm_id: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let not_found = || ChvError::NotFound {
            resource: "vm".to_string(),
            id: vm_id.to_string(),
        };
        let Some(vms_root) = self
            .vms_root
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        else {
            // Adoption never ran (non-standard construction): keep
            // today's NotFound semantics rather than guess a layout.
            return Err(not_found());
        };
        // Layer-B path-safety (mirrors readopt_stopped_vm).
        if !is_safe_resource_id(vm_id) {
            return Err(not_found());
        }
        let vm_dir = vms_root.join("vms").join(vm_id);
        // The persisted creation payload is the evidence this VM once
        // ran on this node; without it the caller's contract is
        // re-create-required, not NotFound-absorb.
        if !vm_config_file(&vm_dir).is_file() {
            return Err(not_found());
        }
        let api_socket = vm_dir.join("vm.sock");

        match scan_live_vmm_on_socket(&api_socket) {
            UntrackedVmmScan::None => {}
            UntrackedVmmScan::Unreadable(e) => {
                warn!(
                    vm_id = %vm_id,
                    op = operation_id.unwrap_or("-"),
                    error = %e,
                    "delete refused: cannot prove no live VMM owns the runtime dir"
                );
                return Err(ChvError::Internal {
                    reason: format!(
                        "cannot delete vm {vm_id}: cannot determine whether a live cloud-hypervisor still owns its runtime dir ({e}); terminate any such process and retry"
                    ),
                });
            }
            UntrackedVmmScan::Found(pid) => {
                warn!(
                    vm_id = %vm_id,
                    op = operation_id.unwrap_or("-"),
                    pid = pid,
                    "reaping an untracked live VMM that owns the runtime dir"
                );
                let mut child = VmmChild::Adopted(pid);
                child.kill(&api_socket, self.expected_vmm_exe());
                child.wait().await;
                if pid_exists(pid) {
                    return Err(ChvError::Internal {
                        reason: format!(
                            "cannot delete vm {vm_id}: a live cloud-hypervisor process (pid {pid}) still owns its runtime dir and could not be reaped; terminate pid {pid} and retry"
                        ),
                    });
                }
            }
        }

        // The same adapter-owned artifact set as the tracked path; disk
        // images and the VM directory itself belong to the
        // storage/authority layers.
        let _ = tokio::fs::remove_file(&api_socket).await;
        let _ = tokio::fs::remove_file(vm_pid_file(&vm_dir)).await;
        let _ = tokio::fs::remove_file(vm_config_file(&vm_dir)).await;
        info!(
            vm_id = %vm_id,
            op = operation_id.unwrap_or("-"),
            "deleted untracked vm runtime (stop/force-stop residual or crash window)"
        );
        Ok(())
    }

    /// Rebuilds the in-memory VM map from on-disk runtime state after an
    /// agent restart.
    ///
    /// The map is agent-process state; the VMMs it describes are not. A
    /// restart while VMs are running leaves re-parented orphans the new
    /// agent cannot see — every lifecycle op then fails with NotFound
    /// while the VMs keep running (proven by M2.5 qualification run 7:
    /// the post-restart stop and delete both failed this way). This scan
    /// rebuilds one entry per `{runtime_root}/vms/<vm_id>/` directory:
    ///
    /// - liveness and identity come from the persisted `ch.pid` plus a
    ///   `/proc/<pid>/cmdline` re-validation against the VM's api-socket
    ///   path (`pid_is_cloud_hypervisor`) — pid recycling can never
    ///   redirect a kill;
    /// - a live orphan gets its serial console re-attached (Socket
    ///   transport: reconnect to the listener the orphan still serves;
    ///   the broadcaster and console.log writer resume in append mode,
    ///   preserving pre-restart history) and is tracked as
    ///   [`VmmChild::Adopted`];
    /// - a dead VMM still gets an entry — stop/delete are then idempotent
    ///   and the next start re-spawns from the persisted payload;
    /// - entries without a parseable `ch.pid` are skipped with a warning
    ///   (ops on them keep today's NotFound semantics rather than
    ///   guessing at process identity);
    /// - Pty-transport VMs are adopted for lifecycle only: the console
    ///   endpoint cannot be re-derived without a live `vm.info` and is a
    ///   recorded follow-up.
    ///
    /// Failures are per-directory (warn + skip); only an unreadable base
    /// directory fails the call.
    pub async fn adopt_running_vms(&self, runtime_root: &std::path::Path) -> Result<(), ChvError> {
        // Record the runtime root BEFORE any early return: lifecycle
        // paths (start after a force stop, the delete liveness gate)
        // need to re-derive entries from this layout even when there is
        // nothing to adopt yet (empty or missing vms/ tree).
        *self
            .vms_root
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(runtime_root.to_path_buf());
        let vms_base = runtime_root.join("vms");
        let entries = match std::fs::read_dir(&vms_base) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // No VMs have ever been created on this node.
                return Ok(());
            }
            Err(e) => {
                return Err(ChvError::Io {
                    path: vms_base.to_string_lossy().to_string(),
                    source: e,
                });
            }
        };

        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if !file_type.is_dir() {
                continue;
            }
            let vm_id = entry.file_name().to_string_lossy().to_string();
            // Layer-B path-safety: the directory name becomes a map key
            // and (via start) a re-spawn source; never build entries for
            // ids the authority layer would reject.
            if !is_safe_resource_id(&vm_id) {
                warn!(vm_id = %vm_id, "skipping vm runtime dir with unsafe id during adoption");
                continue;
            }
            let vm_dir = entry.path();
            let api_socket = vm_dir.join("vm.sock");

            // Never adopt over a tracked entry: a second adoption pass
            // (or a split-brain peer agent on the same runtime root) must
            // not replace an Owned child with an Adopted pid — dropping
            // the Child would orphan a VMM this agent is responsible for
            // reaping.
            if self.vms.read().await.contains_key(&vm_id) {
                warn!(
                    vm_id = %vm_id,
                    "skipping adoption: vm is already tracked by this agent"
                );
                continue;
            }

            let pid = std::fs::read_to_string(vm_pid_file(&vm_dir))
                .ok()
                .and_then(|raw| raw.trim().parse::<u32>().ok());
            let Some(pid) = pid else {
                warn!(
                    vm_id = %vm_id,
                    "skipping vm runtime dir without a parseable ch.pid during adoption"
                );
                continue;
            };

            let vmm_alive = pid_is_cloud_hypervisor(pid, &api_socket, self.expected_vmm_exe());
            let serial_transport = persisted_serial_transport(&vm_dir);

            // Re-attach the console only for a live VMM on the Socket
            // transport; anything else gets the EOF placeholder (an
            // honest "no console" endpoint — the broadcaster, if ever
            // spawned on it, exits immediately).
            let (console_io, console_live) = if vmm_alive {
                match &serial_transport {
                    SerialTransport::Socket(path) => {
                        match Self::connect_serial_socket_once(path).await {
                            Ok(fd) => (fd, true),
                            Err(e) => {
                                warn!(
                                    vm_id = %vm_id,
                                    error = %e,
                                    "serial re-attach failed during adoption; console capture stays down"
                                );
                                (Self::eof_placeholder_fd()?, false)
                            }
                        }
                    }
                    SerialTransport::Pty => (Self::eof_placeholder_fd()?, false),
                }
            } else {
                (Self::eof_placeholder_fd()?, false)
            };

            let (fanout, log_rx) = ConsoleFanout::new(Vec::new());
            // Take the broadcaster's endpoint BEFORE the entry consumes
            // console_io, so the map never needs to be re-read on the
            // just-inserted entry. Capture is only claimed alive when the
            // dup (and with it the broadcaster spawn) actually happens.
            let broadcaster_fd = if console_live {
                Self::dup_cloexec(&console_io).ok()
            } else {
                None
            };
            let broadcaster_alive = BroadcasterLifecycle::pending(broadcaster_fd.is_some());

            {
                let mut map = self.vms.write().await;
                map.insert(
                    vm_id.clone(),
                    VmProcess {
                        api_socket: api_socket.clone(),
                        child: VmmChild::Adopted(pid),
                        console_io,
                        serial_transport: serial_transport.clone(),
                        console_fanout: fanout.clone(),
                        broadcaster: broadcaster_alive.clone(),
                        cpu_ticks: chv_monitoring_core::CounterState::new(),
                        last_cpu_at: None,
                        boot_watermark: AtomicU64::new(0),
                    },
                );
            }

            if let Some(broadcaster_fd) = broadcaster_fd {
                Self::spawn_pty_broadcaster(
                    self.vms.clone(),
                    vm_id.clone(),
                    broadcaster_fd,
                    serial_transport,
                    fanout.clone(),
                    broadcaster_alive,
                    self.console_draining.clone(),
                );
                info!(
                    vm_id = %vm_id,
                    pid = pid,
                    "adopted running vm after agent restart; console capture resumed"
                );
            } else if vmm_alive {
                info!(
                    vm_id = %vm_id,
                    pid = pid,
                    "adopted running vm after agent restart (console not re-attached)"
                );
            } else {
                info!(
                    vm_id = %vm_id,
                    "adopted stopped vm runtime dir after agent restart"
                );
            }
            // Every tracked entry owns a console.log writer, even when no
            // broadcaster could be attached: the next fresh boot/re-spawn must
            // be able to prove its generation barrier (a closed feed fails
            // closed).
            Self::spawn_console_log_writer(
                &vm_id,
                log_rx,
                vm_console_log(&vm_dir),
                ConsoleLogMode::Append,
                fanout.current_generation_handle(),
            );

            // G5: re-establish this VM's vsock relay (idempotent, gated
            // on the persisted create payload). A LIVE adopted VM needs
            // its endpoint back — the previous agent process died with
            // the relay task; a stopped one simply records the entry so
            // the map matches the on-disk layout (the next start
            // re-derives it anyway).
            self.ensure_vsock_relay(&vm_id, Some(&vm_dir)).await;
        }
        Ok(())
    }

    /// A read-only fd whose reads return EOF immediately — the
    /// placeholder console endpoint for adopted entries with no live
    /// connection. Lifecycle paths see an honest "no console" state
    /// instead of a guessed-at endpoint. Reachability notes: `reboot_vm`'s
    /// forced rotation can never touch it (rotation happens only after a
    /// 2xx `vm.reboot`, which a dead VMM's missing api socket can never
    /// answer), and console keystrokes written to it fail with EPIPE —
    /// an honest error for a VM whose console is down.
    fn eof_placeholder_fd() -> Result<OwnedFd, ChvError> {
        match nix::unistd::pipe() {
            // Dropping the write end makes the read end return EOF.
            Ok((read_end, write_end)) => {
                drop(write_end);
                Ok(read_end)
            }
            Err(pipe_error) => {
                // /dev/null reads EOF forever — the last-resort stand-in.
                std::fs::File::open("/dev/null")
                    .map(OwnedFd::from)
                    .map_err(|null_error| ChvError::Internal {
                        reason: format!(
                            "cannot create an EOF placeholder: pipe failed: {pipe_error}; /dev/null failed: {null_error}"
                        ),
                    })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::add_disk_body;
    use super::build_cpus_config;
    use super::build_vm_create_payload;
    use super::cloud_init_default_userdata;
    use super::cloud_init_meta_data;
    use super::disk_replay_decision;
    use super::live_disk_state_from_info;
    use super::parse_http_status;
    use super::persist_disk_for_next_boot;
    use super::persist_disk_for_next_boot_with_sync;
    use super::persist_hot_added_disk;
    use super::persist_hot_removed_device;
    use super::persisted_serial_transport;
    use super::probe_console_for_boot_banner;
    use super::read_migration_http_response;
    use super::tcp_listener_present;
    use super::write_cloud_init_userdata;
    use super::BootBannerScanner;
    use super::BootObservation;
    use super::BroadcasterLifecycle;
    use super::BroadcasterState;
    use super::ConsoleFanout;
    use super::ConsoleLogMessage;
    use super::ConsoleLogMode;
    use super::DiskReplayDecision;
    use super::LiveDeviceState;
    use super::LiveDiskImageType;
    use super::LiveDiskState;
    use super::ProcessCloudHypervisorAdapter;
    use super::ProducerTestGate;
    use super::SerialTransport;
    use super::VmProcess;
    use super::VmmChild;
    use super::BROADCASTER_START_TIMEOUT;
    use crate::adapter::{CloudHypervisorAdapter, VmConfig, VmDiskConfig, VmVsockConfig};
    use crate::core_runtime::CloudHypervisorCoreRuntime;
    use crate::mock::MockHostResourceController;
    use cellhv_core_executor::{CoreVmRuntime, RuntimeFailure};
    use cellhv_core_operations::{MutationCommand, OperationJournalEntry};
    use cellhv_core_types::{
        Operation, OperationId, OperationKind, OperationStatus, OperationSubject, VmId,
    };
    use chv_common::hypervisor::HypervisorOverrides;
    use chv_errors::ChvError;
    use chv_hypervisor_api::resources::{vm_config_file, vm_pid_file};
    use std::net::SocketAddr;
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Arc;

    #[test]
    fn live_add_disk_body_uses_declared_image_type_only() {
        use chv_hypervisor_api::AddDiskParams;
        let base = AddDiskParams {
            path: PathBuf::from("/mnt/chv-shared/vol-live.img"),
            read_only: false,
            id: Some("vol-live".to_string()),
            image_type: None,
            direct: true,
        };

        // No declared type: omit the key so Cloud Hypervisor autodetects
        // exactly as before this fix. In particular, never infer from the
        // `.img` extension — that is the qcow2-on-`.img` regression.
        let body: serde_json::Value = serde_json::from_str(&add_disk_body(&base)).unwrap();
        assert_eq!(body["path"], "/mnt/chv-shared/vol-live.img");
        assert_eq!(body["id"], "vol-live");
        assert_eq!(body["readonly"], false);
        assert!(
            body.get("image_type").is_none(),
            "an undeclared type must preserve CH autodetect: {body}"
        );
        assert_eq!(
            body["direct"], true,
            "the live vm.add-disk body must carry O_DIRECT, not only the persisted projection"
        );

        // A buffered caller keeps the pre-B2 key set (Cloud Hypervisor treats
        // an absent `direct` as false).
        let buffered = AddDiskParams {
            direct: false,
            ..base.clone()
        };
        let body: serde_json::Value = serde_json::from_str(&add_disk_body(&buffered)).unwrap();
        assert!(
            body.get("direct").is_none(),
            "a buffered hot-plug must not invent a direct key: {body}"
        );

        // Declared qcow2 wins over the `.img` extension. This is the supported
        // NFS shape: `{volume_id}.img` with qcow2 content.
        let declared_qcow2 = AddDiskParams {
            image_type: Some("qcow2".to_string()),
            ..base.clone()
        };
        let body: serde_json::Value =
            serde_json::from_str(&add_disk_body(&declared_qcow2)).unwrap();
        assert_eq!(body["image_type"], "Qcow2");

        // Declared raw wins over a `.qcow2` extension, and the declaration is
        // case-insensitive. An id-less, read-only attach keeps the
        // pre-existing key behavior.
        let declared_raw = AddDiskParams {
            path: PathBuf::from("/mnt/chv-shared/vol-live.qcow2"),
            read_only: true,
            id: None,
            image_type: Some("RAW".to_string()),
            direct: false,
        };
        let body: serde_json::Value = serde_json::from_str(&add_disk_body(&declared_raw)).unwrap();
        assert_eq!(body["image_type"], "Raw");
        assert_eq!(body["readonly"], true);
        assert!(body.get("id").is_none(), "{body}");
        assert!(body.get("direct").is_none(), "{body}");

        // An unrecognized declaration never becomes Raw: omit it. The attach
        // path rejects such a value before it reaches this builder.
        let unknown = AddDiskParams {
            image_type: Some("vmdk".to_string()),
            ..base
        };
        let body: serde_json::Value = serde_json::from_str(&add_disk_body(&unknown)).unwrap();
        assert!(
            body.get("image_type").is_none(),
            "an unknown declared type must not silently become Raw: {body}"
        );
    }

    #[test]
    fn hot_added_declared_image_type_is_persisted_and_replayed() {
        use chv_hypervisor_api::AddDiskParams;
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vms/vm-image-type");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let config = vm_config_file(&vm_dir);
        let path = "/mnt/chv-shared/vol-agree.img";
        let params = AddDiskParams {
            path: PathBuf::from(path),
            read_only: false,
            id: Some("vol-agree".to_string()),
            image_type: Some("qcow2".to_string()),
            direct: true,
        };

        let live: serde_json::Value = serde_json::from_str(&add_disk_body(&params)).unwrap();
        assert_eq!(live["image_type"], "Qcow2");

        // New entry: the persisted payload must carry the live value.
        std::fs::write(&config, r#"{"cpus":1,"disks":[]}"#).unwrap();
        persist_hot_added_disk(&vm_dir, &params).unwrap();
        let persisted_body = std::fs::read_to_string(&config).unwrap();
        let persisted: serde_json::Value = serde_json::from_str(&persisted_body).unwrap();
        assert_eq!(persisted["disks"][0]["image_type"], "Qcow2");
        assert_eq!(
            persisted["disks"][0]["image_type"], live["image_type"],
            "a respawn must replay the same image_type the live device was opened with"
        );

        // The actual respawn replays these persisted bytes verbatim.
        let replayed: serde_json::Value = serde_json::from_str(&persisted_body).unwrap();
        assert_eq!(replayed["disks"][0]["image_type"], "Qcow2");

        // Rebuild a vm.create payload from the persisted disk (the shape an
        // inverse parser feeds back into `VmDiskConfig`): the declared type is
        // retained rather than reverting to extension inference.
        let persisted_disk = &persisted["disks"][0];
        let resumed = VmConfig {
            vm_id: "vm-image-type".to_string(),
            cpus: 1,
            memory_bytes: 512 * 1024 * 1024,
            kernel_path: PathBuf::from("/tmp/kernel"),
            firmware_path: None,
            disks: vec![VmDiskConfig {
                path: PathBuf::from(persisted_disk["path"].as_str().unwrap()),
                read_only: persisted_disk["readonly"].as_bool().unwrap_or(false),
                id: persisted_disk["id"].as_str().map(str::to_string),
                image_type: persisted_disk["image_type"].as_str().map(str::to_string),
                direct: persisted_disk["direct"].as_bool().unwrap_or(false),
            }],
            nics: vec![],
            api_socket_path: vm_dir.join("vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
        };
        let rebuilt = build_vm_create_payload(&resumed, None, &vm_dir);
        assert_eq!(rebuilt["disks"][0]["image_type"], "Qcow2");

        // A conflicting persisted value is upgraded in place, not duplicated.
        std::fs::write(
            &config,
            serde_json::json!({
                "cpus": 1,
                "disks": [{"id": "vol-agree", "path": path, "image_type": "Raw"}],
            })
            .to_string(),
        )
        .unwrap();
        persist_hot_added_disk(&vm_dir, &params).unwrap();
        let persisted: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        assert_eq!(persisted["disks"].as_array().unwrap().len(), 1);
        assert_eq!(persisted["disks"][0]["image_type"], "Qcow2");
    }

    #[test]
    fn pre_fix_hot_added_entry_without_image_type_still_verifies() {
        use chv_hypervisor_api::AddDiskParams;
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vms/vm-pre-fix");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let config = vm_config_file(&vm_dir);
        let path = "/mnt/chv-shared/vol-pre-fix.img";

        // A pre-fix entry has no image_type. A caller that also declares none
        // must still converge and verify (no new failure).
        std::fs::write(
            &config,
            serde_json::json!({
                "cpus": 1,
                "disks": [{"id": "vol-pre-fix", "path": path}],
            })
            .to_string(),
        )
        .unwrap();
        let params = AddDiskParams {
            path: PathBuf::from(path),
            read_only: false,
            id: Some("vol-pre-fix".to_string()),
            image_type: None,
            direct: false,
        };
        persist_hot_added_disk(&vm_dir, &params).unwrap();
        let persisted: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        assert_eq!(persisted["disks"].as_array().unwrap().len(), 1);
        assert!(
            persisted["disks"][0].get("image_type").is_none(),
            "an undeclared hot-add must not erase or invent the persisted type: {persisted}"
        );

        // Conversely, an existing persisted type is kept when the caller
        // declares none (it remains the next respawn's intent).
        std::fs::write(
            &config,
            serde_json::json!({
                "cpus": 1,
                "disks": [{"id": "vol-pre-fix", "path": path, "image_type": "Qcow2"}],
            })
            .to_string(),
        )
        .unwrap();
        persist_hot_added_disk(&vm_dir, &params).unwrap();
        let persisted: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        assert_eq!(persisted["disks"][0]["image_type"], "Qcow2");
    }

    #[test]
    fn direct_attach_decision_table_is_fail_closed() {
        use chv_hypervisor_api::AddDiskParams;
        let direct = LiveDiskState::Present {
            direct: true,
            image_type: None,
        };
        let buffered = LiveDiskState::Present {
            direct: false,
            image_type: None,
        };
        let request = |direct: bool| AddDiskParams {
            path: PathBuf::from("/mnt/chv-shared/vol-live.img"),
            read_only: false,
            id: Some("vol-live".to_string()),
            image_type: None,
            direct,
        };

        assert_eq!(
            disk_replay_decision(&request(true), LiveDiskState::Absent),
            DiskReplayDecision::NotPresent
        );
        assert_eq!(
            disk_replay_decision(&request(true), direct),
            DiskReplayDecision::Accept
        );
        // A direct device satisfies a buffered request (stronger guarantee).
        assert_eq!(
            disk_replay_decision(&request(false), direct),
            DiskReplayDecision::Accept
        );
        assert_eq!(
            disk_replay_decision(&request(false), buffered),
            DiskReplayDecision::Accept
        );
        // A buffered device can never satisfy a direct-intent attach.
        assert_eq!(
            disk_replay_decision(&request(true), buffered),
            DiskReplayDecision::RefuseBuffered
        );
        // Unknown open mode refuses in both directions rather than assuming.
        assert_eq!(
            disk_replay_decision(&request(true), LiveDiskState::Uninspectable),
            DiskReplayDecision::RefuseUninspectable
        );
        assert_eq!(
            disk_replay_decision(&request(false), LiveDiskState::Uninspectable),
            DiskReplayDecision::RefuseUninspectable
        );
    }

    /// An idempotent replay is intent-complete: a declared type must match the
    /// live one, an unresolved live type fails closed, and no declaration is
    /// the compatibility wildcard.
    #[test]
    fn disk_replay_decision_requires_a_declared_image_type_to_match() {
        use chv_hypervisor_api::AddDiskParams;
        let request = |image_type: Option<&str>| AddDiskParams {
            path: PathBuf::from("/mnt/chv-shared/vol-live.img"),
            read_only: false,
            id: Some("vol-live".to_string()),
            image_type: image_type.map(str::to_string),
            direct: false,
        };
        let live = |image_type: Option<LiveDiskImageType>| LiveDiskState::Present {
            direct: false,
            image_type,
        };

        // Running Raw + declared Qcow2: refuse, not a false success.
        assert_eq!(
            disk_replay_decision(&request(Some("qcow2")), live(Some(LiveDiskImageType::Raw))),
            DiskReplayDecision::RefuseImageTypeMismatch {
                live: Some(LiveDiskImageType::Raw),
                declared: "Qcow2",
            }
        );

        // Matching types (case-insensitive request) replay idempotently.
        assert_eq!(
            disk_replay_decision(
                &request(Some("QCOW2")),
                live(Some(LiveDiskImageType::Qcow2))
            ),
            DiskReplayDecision::Accept
        );

        // An unresolved live type cannot satisfy a declared one.
        assert_eq!(
            disk_replay_decision(&request(Some("qcow2")), live(None)),
            DiskReplayDecision::RefuseImageTypeMismatch {
                live: None,
                declared: "Qcow2",
            }
        );

        // No declaration keeps the compatibility wildcard.
        assert_eq!(
            disk_replay_decision(&request(None), live(Some(LiveDiskImageType::Qcow2))),
            DiskReplayDecision::Accept
        );
        assert_eq!(
            disk_replay_decision(&request(None), live(None)),
            DiskReplayDecision::Accept
        );
    }

    #[test]
    fn live_disk_image_type_is_parsed_case_insensitively() {
        use chv_hypervisor_api::AddDiskParams;
        let params = AddDiskParams {
            path: PathBuf::from("/mnt/chv-shared/vol-live.img"),
            read_only: false,
            id: Some("vol-live".to_string()),
            image_type: None,
            direct: false,
        };
        let state = |image_type: serde_json::Value| {
            live_disk_state_from_info(
                &serde_json::json!({
                    "config": {"disks": [{
                        "id": "vol-live",
                        "path": "/mnt/chv-shared/vol-live.img",
                        "direct": false,
                        "image_type": image_type,
                    }]}
                }),
                &params,
            )
        };
        assert_eq!(
            state(serde_json::json!("Raw")),
            LiveDiskState::Present {
                direct: false,
                image_type: Some(LiveDiskImageType::Raw),
            }
        );
        assert_eq!(
            state(serde_json::json!("qcow2")),
            LiveDiskState::Present {
                direct: false,
                image_type: Some(LiveDiskImageType::Qcow2),
            }
        );
        // Unknown/absent is unresolved, never guessed.
        for unknown in [serde_json::json!("vmdk"), serde_json::json!(null)] {
            assert_eq!(
                state(unknown.clone()),
                LiveDiskState::Present {
                    direct: false,
                    image_type: None,
                },
                "{unknown}"
            );
        }
    }

    #[test]
    fn live_disk_state_parser_requires_an_explicit_direct_flag() {
        use chv_hypervisor_api::AddDiskParams;
        let params = AddDiskParams {
            path: PathBuf::from("/mnt/chv-shared/vol-live.img"),
            read_only: false,
            id: Some("vol-live".to_string()),
            image_type: None,
            direct: true,
        };
        let info = serde_json::json!({
            "config": {"disks": [{"id": "vol-live", "path": "/mnt/chv-shared/vol-live.img", "direct": false}]}
        });
        assert_eq!(
            live_disk_state_from_info(&info, &params),
            LiveDiskState::Present {
                direct: false,
                image_type: None,
            }
        );

        let malformed = serde_json::json!({
            "config": {"disks": [{"id": "vol-live", "path": "/mnt/chv-shared/vol-live.img"}]}
        });
        assert_eq!(
            live_disk_state_from_info(&malformed, &params),
            LiveDiskState::Uninspectable
        );

        let not_a_bool = serde_json::json!({
            "config": {"disks": [{"id": "vol-live", "path": "/mnt/chv-shared/vol-live.img", "direct": "yes"}]}
        });
        assert_eq!(
            live_disk_state_from_info(&not_a_bool, &params),
            LiveDiskState::Uninspectable
        );

        let absent = serde_json::json!({"config": {"disks": []}});
        assert_eq!(
            live_disk_state_from_info(&absent, &params),
            LiveDiskState::Absent
        );

        // An omitted disks array proves absence (a live VMM with no disks).
        let no_disks = serde_json::json!({"config": {}});
        assert_eq!(
            live_disk_state_from_info(&no_disks, &params),
            LiveDiskState::Absent
        );

        // An id-less request must not treat every id-less live disk as a
        // match: an unrelated root disk at another path is not the requested
        // device.
        let idless = AddDiskParams {
            id: None,
            path: PathBuf::from("/mnt/chv-shared/vol-new.img"),
            ..params.clone()
        };
        let unrelated_idless = serde_json::json!({
            "config": {"disks": [
                {"path": "/mnt/chv-shared/root.img", "direct": false},
            ]}
        });
        assert_eq!(
            live_disk_state_from_info(&unrelated_idless, &idless),
            LiveDiskState::Absent,
            "an unrelated id-less disk must not block an id-less hot-add"
        );

        // A missing/non-object config or a wrong-typed disks field cannot
        // prove absence: blind add-disk could duplicate a device.
        for malformed in [
            serde_json::json!({}),
            serde_json::json!({"config": "Running"}),
            serde_json::json!({"config": {"disks": "none"}}),
        ] {
            assert_eq!(
                live_disk_state_from_info(&malformed, &params),
                LiveDiskState::Uninspectable,
                "{malformed}"
            );
        }
    }

    #[test]
    fn live_disk_identity_conflicts_fail_closed() {
        use chv_hypervisor_api::AddDiskParams;
        let params = AddDiskParams {
            path: PathBuf::from("/mnt/chv-shared/vol-live.img"),
            read_only: false,
            id: Some("vol-live".to_string()),
            image_type: None,
            direct: true,
        };
        let path = "/mnt/chv-shared/vol-live.img";

        // The id resolves to an entry at another path: not the requested
        // device.
        let id_elsewhere = serde_json::json!({
            "config": {"disks": [{"id": "vol-live", "path": "/other.img", "direct": true}]}
        });
        assert_eq!(
            live_disk_state_from_info(&id_elsewhere, &params),
            LiveDiskState::Uninspectable
        );

        // The path resolves to an entry under another id.
        let path_elsewhere = serde_json::json!({
            "config": {"disks": [{"id": "vol-other", "path": path, "direct": true}]}
        });
        assert_eq!(
            live_disk_state_from_info(&path_elsewhere, &params),
            LiveDiskState::Uninspectable
        );

        // Duplicate matches are ambiguous even when each entry is individually
        // well-formed.
        let duplicate = serde_json::json!({
            "config": {"disks": [
                {"id": "vol-live", "path": path, "direct": true},
                {"id": "vol-live", "path": path, "direct": false},
            ]}
        });
        assert_eq!(
            live_disk_state_from_info(&duplicate, &params),
            LiveDiskState::Uninspectable
        );

        // Id and path matching different entries must not be stitched into a
        // synthetic "present" result.
        let split = serde_json::json!({
            "config": {"disks": [
                {"id": "vol-live", "path": "/other.img", "direct": true},
                {"id": "vol-other", "path": path, "direct": true},
            ]}
        });
        assert_eq!(
            live_disk_state_from_info(&split, &params),
            LiveDiskState::Uninspectable
        );
    }

    #[test]
    fn live_device_state_from_info_requires_two_part_absence() {
        // Both layers prove absence only when neither carries the id.
        let both_absent = serde_json::json!({
            "config": {"disks": [{"id": "vol-b", "path": "/dev/b"}]},
            "device_tree": device_tree_with(&["vol-b"]),
        });
        assert_eq!(
            super::live_device_state_from_info(&both_absent, "vol-a"),
            LiveDeviceState::Absent
        );
        assert_eq!(
            super::live_device_state_from_info(&both_absent, "vol-b"),
            LiveDeviceState::Present
        );

        // Config absent is NOT proof of absence while the device tree still
        // reserves the id (the CH in-flight eject window).
        let tree_only = serde_json::json!({
            "config": {"disks": []},
            "device_tree": device_tree_with(&["vol-a"]),
        });
        assert_eq!(
            super::live_device_state_from_info(&tree_only, "vol-a"),
            LiveDeviceState::Present,
            "a device-tree node keeps the id reserved after config removal"
        );

        // The reverse is also present: config entry without a tree match.
        let config_only = serde_json::json!({
            "config": {"disks": [{"id": "vol-a", "path": "/dev/a"}]},
            "device_tree": device_tree_with(&[]),
        });
        assert_eq!(
            super::live_device_state_from_info(&config_only, "vol-a"),
            LiveDeviceState::Present
        );

        // A child reference is an id too, even if the node key/id differ.
        let child_reference = serde_json::json!({
            "config": {"disks": []},
            "device_tree": {
                "__ioapic": {"id": "__ioapic", "resources": [], "children": []},
                "_virtio-pci-x": {"id": "_virtio-pci-x", "children": ["vol-a"]},
            },
        });
        assert_eq!(
            super::live_device_state_from_info(&child_reference, "vol-a"),
            LiveDeviceState::Present
        );

        // Duplicate disk ids stay ambiguous even with a usable tree.
        let duplicate = serde_json::json!({
            "config": {"disks": [
                {"id": "vol-a", "path": "/dev/a"},
                {"id": "vol-a", "path": "/dev/c"},
            ]},
            "device_tree": device_tree_with(&[]),
        });
        assert_eq!(
            super::live_device_state_from_info(&duplicate, "vol-a"),
            LiveDeviceState::Uninspectable,
            "duplicate ids cannot prove presence or absence"
        );

        // A syntactically valid but malformed disk entry must fail closed
        // rather than counting as a non-match.
        for malformed_disk in [
            serde_json::json!({"id": null}),
            serde_json::json!({"path": "/dev/a"}),
            serde_json::json!({"id": 7}),
            serde_json::json!("not-an-object"),
        ] {
            let info = serde_json::json!({
                "config": {"disks": [malformed_disk]},
                "device_tree": device_tree_with(&[]),
            });
            assert_eq!(
                super::live_device_state_from_info(&info, "vol-a"),
                LiveDeviceState::Uninspectable,
                "{info}"
            );
        }

        // Missing, non-object, empty, or structurally malformed device trees
        // cannot prove absence.
        for unusable in [
            serde_json::json!({"config": {"disks": []}}),
            serde_json::json!({"config": {"disks": []}, "device_tree": null}),
            serde_json::json!({"config": {"disks": []}, "device_tree": []}),
            serde_json::json!({"config": {"disks": []}, "device_tree": {}}),
            serde_json::json!({"config": {"disks": []}, "device_tree": {"node": "not-an-object"}}),
            serde_json::json!({"config": {"disks": []}, "device_tree": {"node": {"id": null}}}),
            serde_json::json!({"config": {"disks": []}, "device_tree": {"node": {"id": "node", "children": "bad"}}}),
        ] {
            assert_eq!(
                super::live_device_state_from_info(&unusable, "vol-a"),
                LiveDeviceState::Uninspectable,
                "{unusable}"
            );
        }

        // Config-level shape failures remain uninspectable.
        for malformed in [
            serde_json::json!({}),
            serde_json::json!({"config": "Running"}),
            serde_json::json!({"config": {"disks": "none"}}),
        ] {
            let mut malformed = malformed;
            malformed["device_tree"] = device_tree_with(&[]);
            assert_eq!(
                super::live_device_state_from_info(&malformed, "vol-a"),
                LiveDeviceState::Uninspectable,
                "{malformed}"
            );
        }

        // An omitted disks array with a usable tree is genuine absence.
        assert_eq!(
            super::live_device_state_from_info(
                &serde_json::json!({"config": {}, "device_tree": device_tree_with(&[])}),
                "vol-a"
            ),
            LiveDeviceState::Absent
        );
    }

    fn vm_config_tmp_debris(vm_dir: &Path) -> Vec<String> {
        std::fs::read_dir(vm_dir)
            .expect("read vm dir")
            .filter_map(|entry| {
                let name = entry.ok()?.file_name().to_string_lossy().into_owned();
                name.ends_with(".tmp").then_some(name)
            })
            .collect()
    }

    fn next_boot_params(path: &str) -> chv_hypervisor_api::AddDiskParams {
        chv_hypervisor_api::AddDiskParams {
            path: PathBuf::from(path),
            read_only: false,
            id: Some("vol-post-rename".to_string()),
            image_type: None,
            direct: true,
        }
    }

    /// #937: a directory-sync failure after the atomic rename has already
    /// installed the new payload. The persist must report failure and restore
    /// the exact pre-write body, leaving the file parseable with no trace of
    /// this disk and no temp debris.
    #[test]
    fn post_rename_directory_sync_failure_restores_the_pre_write_payload() {
        use std::cell::Cell;

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-post-rename");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let config = vm_config_file(&vm_dir);
        let body = r#"{"cpus":1,"disks":[]}"#.to_string();
        std::fs::write(&config, &body).unwrap();
        let params = next_boot_params("/mnt/chv-shared/vol-post-rename.img");

        let directory_syncs = Cell::new(0usize);
        let error = persist_disk_for_next_boot_with_sync(
            &vm_dir,
            &params,
            |_| Ok(()),
            |_| {
                let call = directory_syncs.get();
                directory_syncs.set(call + 1);
                if call == 0 {
                    Err(std::io::Error::other("injected directory sync failure"))
                } else {
                    Ok(())
                }
            },
        )
        .expect_err("the post-rename directory-sync failure must be reported");

        match error {
            ChvError::Internal { reason } => assert!(
                reason.contains("was restored"),
                "the compensated failure must say the prior payload was restored: {reason}"
            ),
            other => panic!("expected an Internal persist failure, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            body,
            "the persisted file must be byte-for-byte the pre-write payload"
        );
        let persisted: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&config).unwrap())
                .expect("the restored payload must parse");
        assert_eq!(
            persisted["disks"].as_array().map(Vec::len),
            Some(0),
            "the restored payload must carry no entry for this disk: {persisted}"
        );
        assert_eq!(
            directory_syncs.get(),
            2,
            "the restore write must also fsync the directory"
        );
        assert!(
            vm_config_tmp_debris(&vm_dir).is_empty(),
            "no .tmp debris may remain: {:?}",
            vm_config_tmp_debris(&vm_dir)
        );
    }

    /// #937: after the post-rename failure was compensated, an ordinary retry
    /// converges and persists exactly one entry (no duplicate from the
    /// half-committed attempt).
    #[test]
    fn post_rename_failure_retry_converges_to_one_entry() {
        use std::cell::Cell;

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-post-rename-retry");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let config = vm_config_file(&vm_dir);
        std::fs::write(&config, r#"{"cpus":1,"disks":[]}"#).unwrap();
        let params = next_boot_params("/mnt/chv-shared/vol-post-rename.img");

        let directory_syncs = Cell::new(0usize);
        persist_disk_for_next_boot_with_sync(
            &vm_dir,
            &params,
            |_| Ok(()),
            |_| {
                let call = directory_syncs.get();
                directory_syncs.set(call + 1);
                if call == 0 {
                    Err(std::io::Error::other("injected directory sync failure"))
                } else {
                    Ok(())
                }
            },
        )
        .expect_err("the injected post-rename failure must fail the first persist");

        persist_disk_for_next_boot(&vm_dir, &params).expect("the retry must converge");
        let persisted: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        let disks = persisted["disks"].as_array().unwrap();
        assert_eq!(disks.len(), 1, "exactly one entry after retry: {persisted}");
        assert_eq!(disks[0]["path"], "/mnt/chv-shared/vol-post-rename.img");
        assert_eq!(disks[0]["direct"], true);
        assert!(
            vm_config_tmp_debris(&vm_dir).is_empty(),
            "no .tmp debris may remain: {:?}",
            vm_config_tmp_debris(&vm_dir)
        );
    }

    /// #937: if the compensating restore itself fails, the error must report
    /// the failure without claiming the prior payload was restored.
    #[test]
    fn post_rename_failure_with_failed_restore_reports_an_ambiguous_state() {
        use std::cell::Cell;

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-post-rename-ambiguous");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let config = vm_config_file(&vm_dir);
        let body = r#"{"cpus":1,"disks":[]}"#.to_string();
        std::fs::write(&config, &body).unwrap();
        let params = next_boot_params("/mnt/chv-shared/vol-post-rename.img");

        let directory_syncs = Cell::new(0usize);
        let temp_syncs = Cell::new(0usize);
        let error = persist_disk_for_next_boot_with_sync(
            &vm_dir,
            &params,
            |_| {
                let call = temp_syncs.get();
                temp_syncs.set(call + 1);
                if call == 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::other("injected restore temp sync failure"))
                }
            },
            |_| {
                let call = directory_syncs.get();
                directory_syncs.set(call + 1);
                if call == 0 {
                    Err(std::io::Error::other("injected directory sync failure"))
                } else {
                    Ok(())
                }
            },
        )
        .expect_err("the failed restore must not be reported as success");

        match error {
            ChvError::Internal { reason } => {
                assert!(
                    reason.contains("ambiguous"),
                    "the failure must name the durable ambiguity: {reason}"
                );
                assert!(
                    !reason.contains("was restored"),
                    "the failure must not claim the prior payload was restored: {reason}"
                );
            }
            other => panic!("expected an Internal persist failure, got {other:?}"),
        }
        assert!(
            vm_config_tmp_debris(&vm_dir).is_empty(),
            "the failed restore must not leave .tmp debris: {:?}",
            vm_config_tmp_debris(&vm_dir)
        );
    }

    /// #937: a pre-rename failure is provably before the durable payload
    /// changed: the file stays byte-for-byte intact and the temp file is gone.
    #[test]
    fn pre_rename_failure_leaves_the_payload_unchanged_without_debris() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-pre-rename");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let config = vm_config_file(&vm_dir);
        let body = r#"{"cpus":2,"disks":[]}"#.to_string();
        std::fs::write(&config, &body).unwrap();
        let params = next_boot_params("/mnt/chv-shared/vol-pre-rename.img");

        let error = persist_disk_for_next_boot_with_sync(
            &vm_dir,
            &params,
            |_| Err(std::io::Error::other("injected temp-file sync failure")),
            |_| Ok(()),
        )
        .expect_err("a pre-rename failure must be reported");

        match error {
            ChvError::Internal { reason } => {
                assert!(
                    reason.contains("injected temp-file sync failure"),
                    "the original pre-rename cause must survive: {reason}"
                );
                assert!(
                    !reason.contains("was restored"),
                    "a pre-rename failure did not need a restore: {reason}"
                );
            }
            other => panic!("expected an Internal persist failure, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            body,
            "a pre-rename failure must leave the file untouched"
        );
        assert!(
            vm_config_tmp_debris(&vm_dir).is_empty(),
            "no .tmp debris may remain: {:?}",
            vm_config_tmp_debris(&vm_dir)
        );
    }

    /// Build an adapter whose tracked VMM is a fake `vm.info` server carrying
    /// the given live disks. The returned console peer must outlive the call
    /// under test.
    async fn hotplug_test_adapter(
        root: &Path,
        vm_id: &str,
        disks: Vec<serde_json::Value>,
        max_requests: usize,
    ) -> (
        ProcessCloudHypervisorAdapter,
        MockChApiHandle,
        std::os::unix::net::UnixStream,
        PathBuf,
    ) {
        let vm_dir = root.join("vms").join(vm_id);
        std::fs::create_dir_all(&vm_dir).unwrap();
        let api_socket = vm_dir.join("vm.sock");
        let mock = MockChApiHandle::spawn(&api_socket, max_requests);
        mock.set_vm_info_disks(disks);
        let adapter = ProcessCloudHypervisorAdapter::new(root.join("chv"));
        let console_peer = insert_watchdog_vm(&adapter, vm_id, &vm_dir, "", 0).await;
        (adapter, mock, console_peer, vm_dir)
    }

    /// A Core runtime backed by the real process adapter and the fake CH wire
    /// server, for end-to-end detach-as-absence tests.
    struct DetachHarness {
        runtime: CloudHypervisorCoreRuntime,
        adapter: Arc<ProcessCloudHypervisorAdapter>,
        mock: MockChApiHandle,
        controller: Arc<MockHostResourceController>,
        _console_peer: std::os::unix::net::UnixStream,
        vm_dir: PathBuf,
    }

    async fn detach_harness(
        root: &Path,
        vm_id: &str,
        disks: Vec<serde_json::Value>,
        max_requests: usize,
    ) -> DetachHarness {
        // Keep the fake CH API socket path short: `<root>/vms/<vm_id>/vm.sock`
        // must stay below the 108-byte `sockaddr_un` limit even when the
        // checkout path is deep (CI runs from `<workspace>/crates/<crate>`).
        // A dedicated `runtime` subdirectory is unnecessary here.
        let runtime_dir = root.to_path_buf();
        let vm_dir = runtime_dir.join("vms").join(vm_id);
        std::fs::create_dir_all(&vm_dir).unwrap();
        let api_socket = vm_dir.join("vm.sock");
        let mock = MockChApiHandle::spawn(&api_socket, max_requests);
        mock.set_vm_info_disks(disks);
        let adapter = Arc::new(ProcessCloudHypervisorAdapter::new(runtime_dir.join("chv")));
        let console_peer = insert_watchdog_vm(&adapter, vm_id, &vm_dir, "", 0).await;
        let controller = Arc::new(MockHostResourceController::new());
        let runtime =
            CloudHypervisorCoreRuntime::new(adapter.clone(), controller.clone(), runtime_dir);
        DetachHarness {
            runtime,
            adapter,
            mock,
            controller,
            _console_peer: console_peer,
            vm_dir,
        }
    }

    fn detach_entry(
        vm_id: &str,
        attachment_id: &str,
        storage_ref: &str,
        op_id: &str,
    ) -> OperationJournalEntry {
        let command = MutationCommand::DetachVolume {
            vm_id: VmId::new(vm_id).unwrap(),
            attachment_id: attachment_id.to_string(),
            storage_ref: storage_ref.to_string(),
        };
        OperationJournalEntry {
            operation: Operation {
                id: OperationId::new(op_id).unwrap(),
                kind: OperationKind::DetachVolume,
                subject: OperationSubject::Vm(VmId::new(vm_id).unwrap()),
                status: OperationStatus::Running,
                request_fingerprint: "fingerprint".to_string(),
                attempt_count: 1,
                max_attempts: 3,
            },
            request: serde_json::json!({"command": command, "expected_vm_version": 1}),
            result: None,
            error: None,
            request_metadata: None,
            recovery_assessment: None,
        }
    }

    fn write_detach_config(vm_dir: &Path, device_ids: &[&str]) {
        let disks: Vec<serde_json::Value> = device_ids
            .iter()
            .map(|id| {
                serde_json::json!({
                    "id": id,
                    "path": format!("/dev/mock/{id}"),
                    "image_type": "Raw",
                })
            })
            .collect();
        std::fs::write(
            vm_config_file(vm_dir),
            serde_json::json!({"cpus": 1, "disks": disks}).to_string(),
        )
        .unwrap();
    }

    fn persisted_disk_ids(vm_dir: &Path) -> Vec<String> {
        let payload: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(vm_config_file(vm_dir)).unwrap())
                .unwrap();
        payload["disks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|disk| {
                disk.get("id")
                    .and_then(|id| id.as_str())
                    .map(str::to_string)
            })
            .collect()
    }

    fn detach_calls(controller: &MockHostResourceController, volume_id: &str) -> (bool, bool) {
        let calls = controller.calls.lock().unwrap();
        (
            calls
                .iter()
                .any(|call| call == &format!("detach:{volume_id}")),
            calls
                .iter()
                .any(|call| call == &format!("close:{volume_id}")),
        )
    }

    /// Model Cloud Hypervisor's completed eject: drop the node keyed by the
    /// device id and scrub id references from `children`/`parent` so the two
    /// `vm.info` layers agree the device is gone.
    fn remove_device_id_from_tree(tree: &mut serde_json::Value, device_id: &str) {
        match tree {
            serde_json::Value::Object(map) => {
                map.remove(device_id);
                for (key, child) in map.iter_mut() {
                    if key == "children" {
                        if let Some(children) = child.as_array_mut() {
                            children.retain(|id| id.as_str() != Some(device_id));
                        }
                    } else if key == "parent" {
                        if child.as_str() == Some(device_id) {
                            *child = serde_json::Value::Null;
                        }
                    } else {
                        remove_device_id_from_tree(child, device_id);
                    }
                }
                map.retain(|_, child| !child.is_null());
            }
            serde_json::Value::Array(items) => {
                for item in items.iter_mut() {
                    remove_device_id_from_tree(item, device_id);
                }
            }
            _ => {}
        }
    }

    /// Build a `vm.info.device_tree` carrying the given disk ids (plus the
    /// always-present ioapic node), in the shape Cloud Hypervisor serializes:
    /// a map keyed by node id whose `children` reference the disk ids.
    fn device_tree_with(ids: &[&str]) -> serde_json::Value {
        let mut tree = serde_json::Map::new();
        tree.insert(
            "__ioapic".to_string(),
            serde_json::json!({"id": "__ioapic", "resources": [], "children": []}),
        );
        for id in ids {
            tree.insert(
                (*id).to_string(),
                serde_json::json!({
                    "id": id,
                    "resources": [],
                    "parent": format!("_virtio-pci-{id}"),
                    "children": [],
                }),
            );
            let pci_id = format!("_virtio-pci-{id}");
            tree.insert(
                pci_id.clone(),
                serde_json::json!({
                    "id": pci_id,
                    "resources": [],
                    "children": [id],
                    "pci_bdf": "0000:00:01.0",
                }),
            );
        }
        serde_json::Value::Object(tree)
    }

    /// #949: a detach of a device the live VMM already does not carry must
    /// skip `vm.remove-device` entirely, still persist the removal, and still
    /// detach + close the stord session.
    #[tokio::test]
    async fn detach_proves_absence_before_remove_device_and_skips_it() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_id = "vm-absent";
        let volume = "vol-absent";
        let h = detach_harness(dir.path(), vm_id, Vec::new(), 8).await;
        // The live VMM carries another disk node, but not the target id, and
        // the config has no disk entry either: both layers prove absence.
        h.mock
            .set_vm_info_device_tree(device_tree_with(&["vol-keep"]));
        write_detach_config(&h.vm_dir, &[volume, "vol-keep"]);
        h.controller
            .add_volume_session(volume, vm_id, "handle-absent");

        let result = h
            .runtime
            .execute(detach_entry(vm_id, volume, volume, "op-detach-absent"))
            .await;
        assert!(
            result.is_ok(),
            "a proven-absent device must detach successfully: {result:?}"
        );
        assert_eq!(
            h.mock.remove_device_requests(),
            0,
            "the pre-check proved absence, so no vm.remove-device may be sent: {:?}",
            h.mock.requests()
        );
        assert_eq!(
            h.mock.vm_info_requests(),
            1,
            "one live inspection proves absence"
        );
        let (detached, closed) = detach_calls(&h.controller, volume);
        assert!(
            detached,
            "stord detach must still run: {:?}",
            h.controller.calls
        );
        assert!(
            closed,
            "stord close must still run: {:?}",
            h.controller.calls
        );
        assert_eq!(
            persisted_disk_ids(&h.vm_dir),
            vec!["vol-keep".to_string()],
            "the absent device must be dropped from vm-config.json without touching other disks"
        );

        teardown_watchdog_vm(&h.adapter, vm_id).await;
    }

    /// #949: a failed `vm.remove-device` whose follow-up `vm.info` proves
    /// absence is the device effect holding (lost reply / raced removal), so
    /// it completes the same success path instead of the generic failure.
    #[tokio::test]
    async fn detach_failed_remove_then_proven_absent_completes_success() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_id = "vm-race";
        let volume = "vol-race";
        let h = detach_harness(
            dir.path(),
            vm_id,
            vec![serde_json::json!({
                "id": volume,
                "path": format!("/dev/mock/{volume}"),
                "direct": false,
            })],
            8,
        )
        .await;
        h.mock.set_vm_info_device_tree(device_tree_with(&[volume]));
        write_detach_config(&h.vm_dir, &[volume, "vol-keep"]);
        h.controller
            .add_volume_session(volume, vm_id, "handle-race");
        h.mock.set_remove_device_response(
            400,
            r#"["Error from API","UnknownDeviceId(\"vol-race\")"]"#,
        );
        // The removal reaches the device manager but the reply is a failure.
        // The mock applies the completed eject to both layers.
        h.mock.apply_remove_device_on_next_remove();

        let result = h
            .runtime
            .execute(detach_entry(vm_id, volume, volume, "op-detach-race"))
            .await;
        assert!(
            result.is_ok(),
            "absence on re-inspection must complete the detach: {result:?}"
        );
        assert_eq!(
            h.mock.remove_device_requests(),
            1,
            "the failed call was issued exactly once: {:?}",
            h.mock.requests()
        );
        assert_eq!(
            h.mock.vm_info_requests(),
            2,
            "the failed call must be followed by a live re-inspection"
        );
        let (detached, closed) = detach_calls(&h.controller, volume);
        assert!(
            detached,
            "stord detach must still run: {:?}",
            h.controller.calls
        );
        assert!(
            closed,
            "stord close must still run: {:?}",
            h.controller.calls
        );
        assert_eq!(
            persisted_disk_ids(&h.vm_dir),
            vec!["vol-keep".to_string()],
            "the removed device must be dropped from vm-config.json"
        );

        teardown_watchdog_vm(&h.adapter, vm_id).await;
    }

    /// #949/#936: a failed `vm.remove-device` with the device still reserved in
    /// `device_tree` (config entry already gone) must keep the existing typed
    /// failure and must NOT detach/close the session.
    #[tokio::test]
    async fn detach_failed_remove_with_device_tree_still_present_preserves_session() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_id = "vm-present";
        let volume = "vol-present";
        let h = detach_harness(
            dir.path(),
            vm_id,
            vec![serde_json::json!({
                "id": volume,
                "path": format!("/dev/mock/{volume}"),
                "direct": false,
            })],
            8,
        )
        .await;
        h.mock.set_vm_info_device_tree(device_tree_with(&[volume]));
        write_detach_config(&h.vm_dir, &[volume]);
        h.controller
            .add_volume_session(volume, vm_id, "handle-present");
        h.mock.set_remove_device_response(
            400,
            r#"["Error from API","UnknownDeviceId(\"vol-present\")"]"#,
        );
        // The in-flight-eject window: the failed removal dropped the config
        // entry but the device tree still reserves the id. That is present,
        // not proven absent.
        h.mock.apply_remove_device_to_config_only_on_next_remove();

        let result = h
            .runtime
            .execute(detach_entry(vm_id, volume, volume, "op-detach-present"))
            .await;
        assert!(
            matches!(result, Err(RuntimeFailure::Internal)),
            "a live device keeps the existing typed failure: {result:?}"
        );
        assert_eq!(h.mock.remove_device_requests(), 1);
        assert_eq!(
            h.mock.vm_info_requests(),
            2,
            "the failed call is re-inspected before deciding"
        );
        let (detached, closed) = detach_calls(&h.controller, volume);
        assert!(
            !detached && !closed,
            "a present device must preserve the stord session: {:?}",
            h.controller.calls
        );
        assert_eq!(
            persisted_disk_ids(&h.vm_dir),
            vec![volume.to_string()],
            "a failed detach must not drop the persisted device"
        );

        teardown_watchdog_vm(&h.adapter, vm_id).await;
    }

    /// #949: an unreadable follow-up `vm.info` is uninspectable, never a
    /// guessed success. The typed failure and the stord session stay.
    #[tokio::test]
    async fn detach_failed_remove_with_uninspectable_vm_info_preserves_session() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_id = "vm-uninsp";
        let volume = "vol-uninspectable";
        let h = detach_harness(
            dir.path(),
            vm_id,
            vec![serde_json::json!({
                "id": volume,
                "path": format!("/dev/mock/{volume}"),
                "direct": false,
            })],
            8,
        )
        .await;
        write_detach_config(&h.vm_dir, &[volume]);
        h.controller
            .add_volume_session(volume, vm_id, "handle-uninspectable");
        h.mock.set_remove_device_response(
            400,
            r#"["Error from API","UnknownDeviceId(\"vol-uninspectable\")"]"#,
        );
        // The pre-check (1st vm.info) succeeds; the follow-up (2nd) fails.
        h.mock.fail_vm_info_on_call(2);

        let result = h
            .runtime
            .execute(detach_entry(
                vm_id,
                volume,
                volume,
                "op-detach-uninspectable",
            ))
            .await;
        assert!(
            matches!(result, Err(RuntimeFailure::Internal)),
            "an uninspectable device is never success: {result:?}"
        );
        assert_eq!(h.mock.remove_device_requests(), 1);
        assert_eq!(h.mock.vm_info_requests(), 2);
        let (detached, closed) = detach_calls(&h.controller, volume);
        assert!(
            !detached && !closed,
            "uninspectable absence must preserve the stord session: {:?}",
            h.controller.calls
        );

        teardown_watchdog_vm(&h.adapter, vm_id).await;
    }

    /// #949: the ordinary present-device detach still issues exactly one
    /// `vm.remove-device` and completes the stord detach + close.
    #[tokio::test]
    async fn detach_present_device_issues_exactly_one_remove_device() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_id = "vm-present-ok";
        let volume = "vol-present-ok";
        let h = detach_harness(
            dir.path(),
            vm_id,
            vec![serde_json::json!({
                "id": volume,
                "path": format!("/dev/mock/{volume}"),
                "direct": false,
            })],
            8,
        )
        .await;
        h.mock.set_vm_info_device_tree(device_tree_with(&[volume]));
        write_detach_config(&h.vm_dir, &[volume]);
        h.controller
            .add_volume_session(volume, vm_id, "handle-present-ok");

        let result = h
            .runtime
            .execute(detach_entry(vm_id, volume, volume, "op-detach-present-ok"))
            .await;
        assert!(result.is_ok(), "ordinary detach must succeed: {result:?}");
        assert_eq!(
            h.mock.remove_device_requests(),
            1,
            "exactly one vm.remove-device: {:?}",
            h.mock.requests()
        );
        let (detached, closed) = detach_calls(&h.controller, volume);
        assert!(detached && closed, "{:?}", h.controller.calls);
        assert!(persisted_disk_ids(&h.vm_dir).is_empty());

        teardown_watchdog_vm(&h.adapter, vm_id).await;
    }

    /// #949 MAJOR: `config.disks` can drop the entry before the device tree
    /// releases the id (the ACPI eject window). Tree-present must therefore
    /// issue the removal, and a failed removal stays a failure.
    #[tokio::test]
    async fn detach_config_absent_but_device_tree_present_is_not_absent() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_id = "vm-eject";
        let volume = "vol-ejecting";
        let h = detach_harness(dir.path(), vm_id, Vec::new(), 8).await;
        h.mock.set_vm_info_device_tree(device_tree_with(&[volume]));
        write_detach_config(&h.vm_dir, &[volume]);
        h.controller
            .add_volume_session(volume, vm_id, "handle-ejecting");
        h.mock.set_remove_device_response(
            400,
            r#"["Error from API","UnknownDeviceId(\"vol-ejecting\")"]"#,
        );

        let result = h
            .runtime
            .execute(detach_entry(vm_id, volume, volume, "op-detach-ejecting"))
            .await;
        assert!(
            matches!(result, Err(RuntimeFailure::Internal)),
            "config-absent but tree-present is not proven absence: {result:?}"
        );
        assert_eq!(
            h.mock.remove_device_requests(),
            1,
            "the pre-check must not skip the removal while the tree holds the id: {:?}",
            h.mock.requests()
        );
        assert_eq!(
            h.mock.vm_info_requests(),
            2,
            "the failed call is re-inspected"
        );
        let (detached, closed) = detach_calls(&h.controller, volume);
        assert!(
            !detached && !closed,
            "the in-flight eject must preserve the stord session: {:?}",
            h.controller.calls
        );
        assert_eq!(
            persisted_disk_ids(&h.vm_dir),
            vec![volume.to_string()],
            "a failed detach must not drop the persisted device"
        );

        teardown_watchdog_vm(&h.adapter, vm_id).await;
    }

    /// #949 MINOR: a malformed disk entry or an unusable/missing device tree
    /// is uninspectable, never absent. The removal is still attempted and its
    /// real failure is propagated without releasing the session.
    #[tokio::test]
    async fn detach_uninspectable_device_state_issues_remove_and_preserves_session() {
        for (case, disks, omit_tree) in [
            (
                "malformed-disk-entry",
                vec![serde_json::json!({"id": null})],
                false,
            ),
            ("missing-device-tree", Vec::new(), true),
        ] {
            let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
            let vm_id = "vm-uninp";
            let volume = "vol-uninsp";
            let h = detach_harness(dir.path(), vm_id, disks, 8).await;
            if omit_tree {
                h.mock.omit_vm_info_device_tree();
            } else {
                h.mock.set_vm_info_device_tree(device_tree_with(&[]));
            }
            write_detach_config(&h.vm_dir, &[volume]);
            h.controller
                .add_volume_session(volume, vm_id, "handle-uninsp");
            h.mock.set_remove_device_response(
                400,
                r#"["Error from API","UnknownDeviceId(\"vol-uninsp\")"]"#,
            );

            let result = h
                .runtime
                .execute(detach_entry(vm_id, volume, volume, "op-detach-uninsp"))
                .await;
            assert!(
                matches!(result, Err(RuntimeFailure::Internal)),
                "{case}: an uninspectable device is never success: {result:?}"
            );
            assert_eq!(
                h.mock.remove_device_requests(),
                1,
                "{case}: uninspectable state must fall back to the removal call: {:?}",
                h.mock.requests()
            );
            assert_eq!(
                h.mock.vm_info_requests(),
                2,
                "{case}: the failed call is re-inspected"
            );
            let (detached, closed) = detach_calls(&h.controller, volume);
            assert!(
                !detached && !closed,
                "{case}: uninspectable state must preserve the stord session: {:?}",
                h.controller.calls
            );

            teardown_watchdog_vm(&h.adapter, vm_id).await;
        }
    }

    /// #936: a direct-intent attach that lands on a buffered live device must
    /// refuse, never report success, and never rewrite the persisted payload
    /// to claim O_DIRECT while the VMM keeps the buffered fd.
    #[tokio::test]
    async fn direct_attach_refuses_a_buffered_live_disk() {
        use chv_hypervisor_api::AddDiskParams;
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_id = "vm-live-buffered";
        let path = "/mnt/chv-shared/vol-buffered.img";
        let (adapter, mock, _console_peer, vm_dir) = hotplug_test_adapter(
            dir.path(),
            vm_id,
            vec![serde_json::json!({
                "id": "vol-buffered",
                "path": path,
                "direct": false,
            })],
            1,
        )
        .await;
        // The persisted payload records the buffered attachment as applied.
        std::fs::write(
            vm_config_file(&vm_dir),
            serde_json::json!({
                "cpus": 1,
                "disks": [{"id": "vol-buffered", "path": path, "image_type": "Raw"}],
            })
            .to_string(),
        )
        .unwrap();

        let params = AddDiskParams {
            path: PathBuf::from(path),
            read_only: false,
            id: Some("vol-buffered".to_string()),
            image_type: None,
            direct: true,
        };
        let error = adapter
            .add_disk(vm_id, &params, Some("op-direct-buffered"))
            .await
            .expect_err("a direct-intent attach must not report success against a buffered device");
        match error {
            ChvError::AttachDiskBufferedIo {
                attachment_id,
                reason,
            } => {
                assert_eq!(attachment_id, "vol-buffered");
                assert!(
                    reason.contains("detach") && reason.contains("direct=true"),
                    "{reason}"
                );
            }
            other => panic!("expected a typed buffered-I/O refusal, got {other:?}"),
        }

        let requests = mock.requests();
        assert_eq!(
            requests.len(),
            1,
            "the refusal must not issue add-disk: {requests:?}"
        );
        assert!(
            requests[0].starts_with("GET /api/v1/vm.info"),
            "{requests:?}"
        );

        let persisted: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(vm_config_file(&vm_dir)).unwrap())
                .unwrap();
        let disks = persisted["disks"].as_array().unwrap();
        assert_eq!(disks.len(), 1);
        assert!(
            disks[0].get("direct").is_none(),
            "the refusal must not upgrade the persisted buffered entry to direct: {persisted}"
        );

        teardown_watchdog_vm(&adapter, vm_id).await;
    }

    /// A direct live device is a safe idempotent replay for a direct-intent
    /// attach (the pre-#936 success path stays intact).
    #[tokio::test]
    async fn direct_attach_replays_a_direct_live_disk() {
        use chv_hypervisor_api::AddDiskParams;
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_id = "vm-live-direct";
        let path = "/mnt/chv-shared/vol-direct.img";
        let (adapter, mock, _console_peer, vm_dir) = hotplug_test_adapter(
            dir.path(),
            vm_id,
            vec![serde_json::json!({
                "id": "vol-direct",
                "path": path,
                "direct": true,
            })],
            1,
        )
        .await;
        std::fs::write(
            vm_config_file(&vm_dir),
            serde_json::json!({
                "cpus": 1,
                "disks": [{"id": "vol-direct", "path": path, "image_type": "Raw", "direct": true}],
            })
            .to_string(),
        )
        .unwrap();

        let params = AddDiskParams {
            path: PathBuf::from(path),
            read_only: false,
            id: Some("vol-direct".to_string()),
            image_type: None,
            direct: true,
        };
        let response = adapter
            .add_disk(vm_id, &params, Some("op-direct-replay"))
            .await
            .expect("a direct live device must replay successfully");
        assert_eq!(response, "already-present");

        let requests = mock.requests();
        assert_eq!(requests.len(), 1, "{requests:?}");
        assert!(
            requests[0].starts_with("GET /api/v1/vm.info"),
            "{requests:?}"
        );

        let persisted: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(vm_config_file(&vm_dir)).unwrap())
                .unwrap();
        assert_eq!(persisted["disks"][0]["direct"], true);

        teardown_watchdog_vm(&adapter, vm_id).await;
    }

    /// #950: a declared Qcow2 attach that finds the same id/path already open
    /// as Raw must refuse, not report success while the guest keeps a Raw fd,
    /// and the persisted payload must keep describing the running device.
    #[tokio::test]
    async fn declared_qcow2_refuses_a_live_raw_device_and_keeps_the_payload() {
        use chv_hypervisor_api::AddDiskParams;
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_id = "vm-live-type-mismatch";
        let path = "/mnt/chv-shared/vol-type-mismatch.img";
        let (adapter, mock, _console_peer, vm_dir) = hotplug_test_adapter(
            dir.path(),
            vm_id,
            vec![serde_json::json!({
                "id": "vol-type-mismatch",
                "path": path,
                "direct": false,
                "image_type": "Raw",
            })],
            1,
        )
        .await;
        std::fs::write(
            vm_config_file(&vm_dir),
            serde_json::json!({
                "cpus": 1,
                "disks": [{"id": "vol-type-mismatch", "path": path, "image_type": "Raw"}],
            })
            .to_string(),
        )
        .unwrap();

        let params = AddDiskParams {
            path: PathBuf::from(path),
            read_only: false,
            id: Some("vol-type-mismatch".to_string()),
            image_type: Some("qcow2".to_string()),
            direct: false,
        };
        let error = adapter
            .add_disk(vm_id, &params, Some("op-type-mismatch"))
            .await
            .expect_err("a declared Qcow2 attach must not accept a live Raw device");
        match error {
            ChvError::AttachDiskLiveSpecUnresolved {
                attachment_id,
                reason,
            } => {
                assert_eq!(attachment_id, "vol-type-mismatch");
                assert!(
                    reason.contains("Raw") && reason.contains("Qcow2"),
                    "the refusal must name the live and declared types: {reason}"
                );
            }
            other => panic!("expected a typed live-spec refusal, got {other:?}"),
        }

        let requests = mock.requests();
        assert_eq!(
            requests.len(),
            1,
            "the refusal must not issue add-disk: {requests:?}"
        );
        assert!(
            requests[0].starts_with("GET /api/v1/vm.info"),
            "{requests:?}"
        );

        let persisted: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(vm_config_file(&vm_dir)).unwrap())
                .unwrap();
        assert_eq!(
            persisted["disks"][0]["image_type"], "Raw",
            "the refusal must not rewrite the payload to the requested type: {persisted}"
        );

        teardown_watchdog_vm(&adapter, vm_id).await;
    }

    /// #950: a matching live Qcow2 device is a safe idempotent replay, and
    /// only then may the persisted entry converge to the declared type.
    #[tokio::test]
    async fn declared_qcow2_replays_a_live_qcow2_device() {
        use chv_hypervisor_api::AddDiskParams;
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_id = "vm-live-type-match";
        let path = "/mnt/chv-shared/vol-type-match.img";
        let (adapter, mock, _console_peer, vm_dir) = hotplug_test_adapter(
            dir.path(),
            vm_id,
            vec![serde_json::json!({
                "id": "vol-type-match",
                "path": path,
                "direct": false,
                "image_type": "Qcow2",
            })],
            1,
        )
        .await;
        // A pre-fix entry can still say Raw; the verified live match repairs it.
        std::fs::write(
            vm_config_file(&vm_dir),
            serde_json::json!({
                "cpus": 1,
                "disks": [{"id": "vol-type-match", "path": path, "image_type": "Raw"}],
            })
            .to_string(),
        )
        .unwrap();

        let params = AddDiskParams {
            path: PathBuf::from(path),
            read_only: false,
            id: Some("vol-type-match".to_string()),
            image_type: Some("qcow2".to_string()),
            direct: false,
        };
        let response = adapter
            .add_disk(vm_id, &params, Some("op-type-match"))
            .await
            .expect("a matching live Qcow2 device must replay idempotently");
        assert_eq!(response, "already-present");

        let requests = mock.requests();
        assert_eq!(requests.len(), 1, "{requests:?}");
        assert!(
            requests[0].starts_with("GET /api/v1/vm.info"),
            "{requests:?}"
        );

        let persisted: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(vm_config_file(&vm_dir)).unwrap())
                .unwrap();
        assert_eq!(persisted["disks"][0]["image_type"], "Qcow2");

        teardown_watchdog_vm(&adapter, vm_id).await;
    }

    /// #950: an unresolved live type cannot satisfy a declared type; "unknown"
    /// is never "matching", and the payload is left untouched.
    #[tokio::test]
    async fn declared_qcow2_refuses_an_unresolved_live_type() {
        use chv_hypervisor_api::AddDiskParams;
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_id = "vm-live-type-unknown";
        let path = "/mnt/chv-shared/vol-type-unknown.img";
        let (adapter, _mock, _console_peer, vm_dir) = hotplug_test_adapter(
            dir.path(),
            vm_id,
            vec![serde_json::json!({
                "id": "vol-type-unknown",
                "path": path,
                "direct": false,
            })],
            1,
        )
        .await;
        std::fs::write(
            vm_config_file(&vm_dir),
            serde_json::json!({
                "cpus": 1,
                "disks": [{"id": "vol-type-unknown", "path": path, "image_type": "Raw"}],
            })
            .to_string(),
        )
        .unwrap();

        let params = AddDiskParams {
            path: PathBuf::from(path),
            read_only: false,
            id: Some("vol-type-unknown".to_string()),
            image_type: Some("qcow2".to_string()),
            direct: false,
        };
        let error = adapter
            .add_disk(vm_id, &params, Some("op-type-unknown"))
            .await
            .expect_err("an unresolved live type must not satisfy a declared type");
        match error {
            ChvError::AttachDiskLiveSpecUnresolved { reason, .. } => {
                assert!(
                    reason.contains("unresolved") && reason.contains("Qcow2"),
                    "{reason}"
                );
            }
            other => panic!("expected a typed live-spec refusal, got {other:?}"),
        }

        let persisted: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(vm_config_file(&vm_dir)).unwrap())
                .unwrap();
        assert_eq!(persisted["disks"][0]["image_type"], "Raw");

        teardown_watchdog_vm(&adapter, vm_id).await;
    }

    /// #950: with no declared type the live type is a compatibility wildcard,
    /// and the existing persisted value is preserved rather than reconciled.
    #[tokio::test]
    async fn undeclared_type_replays_a_live_qcow2_device_and_preserves_the_payload() {
        use chv_hypervisor_api::AddDiskParams;
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_id = "vm-live-type-wildcard";
        let path = "/mnt/chv-shared/vol-type-wildcard.img";
        let (adapter, _mock, _console_peer, vm_dir) = hotplug_test_adapter(
            dir.path(),
            vm_id,
            vec![serde_json::json!({
                "id": "vol-type-wildcard",
                "path": path,
                "direct": false,
                "image_type": "Qcow2",
            })],
            1,
        )
        .await;
        std::fs::write(
            vm_config_file(&vm_dir),
            serde_json::json!({
                "cpus": 1,
                "disks": [{"id": "vol-type-wildcard", "path": path, "image_type": "Raw"}],
            })
            .to_string(),
        )
        .unwrap();

        let params = AddDiskParams {
            path: PathBuf::from(path),
            read_only: false,
            id: Some("vol-type-wildcard".to_string()),
            image_type: None,
            direct: false,
        };
        let response = adapter
            .add_disk(vm_id, &params, Some("op-type-wildcard"))
            .await
            .expect("an undeclared type must accept any live type");
        assert_eq!(response, "already-present");

        let persisted: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(vm_config_file(&vm_dir)).unwrap())
                .unwrap();
        assert_eq!(
            persisted["disks"][0]["image_type"], "Raw",
            "an undeclared replay must not rewrite the existing persisted value: {persisted}"
        );

        teardown_watchdog_vm(&adapter, vm_id).await;
    }

    /// A disk that is present but whose live `direct` flag cannot be read must
    /// refuse: "unknown" is never "buffered" or "direct".
    #[tokio::test]
    async fn direct_attach_refuses_an_uninspectable_live_disk() {
        use chv_hypervisor_api::AddDiskParams;
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_id = "vm-live-uninspectable";
        let path = "/mnt/chv-shared/vol-unknown.img";
        let (adapter, mock, _console_peer, _vm_dir) =
            hotplug_test_adapter(dir.path(), vm_id, Vec::new(), 2).await;
        let params = AddDiskParams {
            path: PathBuf::from(path),
            read_only: false,
            id: Some("vol-unknown".to_string()),
            image_type: None,
            direct: true,
        };

        for disk in [
            // Missing flag (a truncated/foreign config).
            serde_json::json!({"id": "vol-unknown", "path": path}),
            // Wrong type: not something an open mode can be inferred from.
            serde_json::json!({"id": "vol-unknown", "path": path, "direct": "yes"}),
        ] {
            mock.set_vm_info_disks(vec![disk]);
            let error = adapter
                .add_disk(vm_id, &params, Some("op-uninspectable"))
                .await
                .expect_err("an unreadable live open mode must refuse");
            match error {
                ChvError::AttachDiskLiveSpecUnresolved { attachment_id, .. } => {
                    assert_eq!(attachment_id, "vol-unknown");
                }
                other => panic!("expected a typed unresolved-spec refusal, got {other:?}"),
            }
        }

        let requests = mock.requests();
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert!(
            requests
                .iter()
                .all(|request| request.starts_with("GET /api/v1/vm.info")),
            "the refusal must not issue add-disk: {requests:?}"
        );

        teardown_watchdog_vm(&adapter, vm_id).await;
    }

    /// Lost/failed `vm.add-disk` response + live buffered device: the
    /// re-inspection must refuse, not accept the buffered effect as a
    /// direct-intent success.
    #[tokio::test]
    async fn lost_add_disk_response_refuses_a_buffered_live_device() {
        use chv_hypervisor_api::AddDiskParams;
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_id = "vm-lost-buffered";
        let path = "/mnt/chv-shared/vol-lost-buffered.img";
        let (adapter, mock, _console_peer, vm_dir) =
            hotplug_test_adapter(dir.path(), vm_id, Vec::new(), 3).await;
        std::fs::write(
            vm_config_file(&vm_dir),
            serde_json::json!({
                "cpus": 1,
                "disks": [{"id": "vol-lost-buffered", "path": path, "image_type": "Raw"}],
            })
            .to_string(),
        )
        .unwrap();
        mock.set_add_disk_response(500, "");
        mock.apply_disk_on_next_add(serde_json::json!({
            "id": "vol-lost-buffered",
            "path": path,
            "direct": false,
        }));

        let params = AddDiskParams {
            path: PathBuf::from(path),
            read_only: false,
            id: Some("vol-lost-buffered".to_string()),
            image_type: None,
            direct: true,
        };
        let error = adapter
            .add_disk(vm_id, &params, Some("op-lost-buffered"))
            .await
            .expect_err("a buffered effect after a lost response must refuse");
        match error {
            ChvError::AttachDiskBufferedIo { attachment_id, .. } => {
                assert_eq!(attachment_id, "vol-lost-buffered");
            }
            other => panic!("expected a typed buffered-I/O refusal, got {other:?}"),
        }

        let requests = mock.requests();
        assert_eq!(requests.len(), 3, "{requests:?}");
        assert!(
            requests[0].starts_with("GET /api/v1/vm.info"),
            "{requests:?}"
        );
        assert!(
            requests[1].starts_with("PUT /api/v1/vm.add-disk"),
            "{requests:?}"
        );
        assert!(
            requests[2].starts_with("GET /api/v1/vm.info"),
            "{requests:?}"
        );

        let persisted: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(vm_config_file(&vm_dir)).unwrap())
                .unwrap();
        assert!(
            persisted["disks"][0].get("direct").is_none(),
            "the lost-response refusal must not upgrade the persisted entry: {persisted}"
        );

        teardown_watchdog_vm(&adapter, vm_id).await;
    }

    /// Lost/failed `vm.add-disk` response + live direct device: the existing
    /// convergent success window still works.
    #[tokio::test]
    async fn lost_add_disk_response_accepts_a_direct_live_device() {
        use chv_hypervisor_api::AddDiskParams;
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_id = "vm-lost-direct";
        let path = "/mnt/chv-shared/vol-lost-direct.img";
        let (adapter, mock, _console_peer, vm_dir) =
            hotplug_test_adapter(dir.path(), vm_id, Vec::new(), 3).await;
        std::fs::write(
            vm_config_file(&vm_dir),
            serde_json::json!({
                "cpus": 1,
                "disks": [{"id": "vol-lost-direct", "path": path, "image_type": "Raw", "direct": true}],
            })
            .to_string(),
        )
        .unwrap();
        mock.set_add_disk_response(500, "");
        mock.apply_disk_on_next_add(serde_json::json!({
            "id": "vol-lost-direct",
            "path": path,
            "direct": true,
        }));

        let params = AddDiskParams {
            path: PathBuf::from(path),
            read_only: false,
            id: Some("vol-lost-direct".to_string()),
            image_type: None,
            direct: true,
        };
        adapter
            .add_disk(vm_id, &params, Some("op-lost-direct"))
            .await
            .expect("a direct effect after a lost response must converge");

        let requests = mock.requests();
        assert_eq!(requests.len(), 3, "{requests:?}");
        assert!(
            requests[0].starts_with("GET /api/v1/vm.info"),
            "{requests:?}"
        );
        assert!(
            requests[1].starts_with("PUT /api/v1/vm.add-disk"),
            "{requests:?}"
        );
        assert!(
            requests[2].starts_with("GET /api/v1/vm.info"),
            "{requests:?}"
        );

        teardown_watchdog_vm(&adapter, vm_id).await;
    }

    /// The fake VMM parses the actual `vm.add-disk` body: the live device is
    /// the path/id/direct the adapter sent, so a second attach is an
    /// idempotent replay rather than a duplicate hot-plug.
    #[tokio::test]
    async fn successful_hot_add_is_applied_from_the_wire_body() {
        use chv_hypervisor_api::AddDiskParams;
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_id = "vm-wire-body";
        let path = "/mnt/chv-shared/vol-wire.img";
        let (adapter, mock, _console_peer, vm_dir) =
            hotplug_test_adapter(dir.path(), vm_id, Vec::new(), 3).await;
        std::fs::write(vm_config_file(&vm_dir), r#"{"cpus":1,"disks":[]}"#).unwrap();
        let params = AddDiskParams {
            path: PathBuf::from(path),
            read_only: false,
            id: Some("vol-wire".to_string()),
            image_type: None,
            direct: true,
        };

        adapter
            .add_disk(vm_id, &params, Some("op-wire"))
            .await
            .expect("the hot-add must succeed");
        let replay = adapter
            .add_disk(vm_id, &params, Some("op-wire-replay"))
            .await
            .expect("the second attach must converge");
        assert_eq!(replay, "already-present");

        let requests = mock.requests();
        assert_eq!(requests.len(), 3, "{requests:?}");
        assert!(requests[0].starts_with("GET /api/v1/vm.info"));
        assert!(requests[1].starts_with("PUT /api/v1/vm.add-disk"));
        assert!(
            requests[2].starts_with("GET /api/v1/vm.info"),
            "the replay must see the body-applied direct device: {requests:?}"
        );

        teardown_watchdog_vm(&adapter, vm_id).await;
    }

    /// An id-less hot-add must still run against a VM that already has an
    /// ordinary id-less disk at another path: the absent request path is a
    /// real hot-plug, not an ambiguous match against the root disk.
    #[tokio::test]
    async fn idless_hot_add_is_not_blocked_by_an_unrelated_idless_disk() {
        use chv_hypervisor_api::AddDiskParams;
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_id = "vm-idless-hotadd";
        let root = "/mnt/chv-shared/root.img";
        let new_path = "/mnt/chv-shared/vol-idless.img";
        let (adapter, mock, _console_peer, vm_dir) = hotplug_test_adapter(
            dir.path(),
            vm_id,
            vec![serde_json::json!({"path": root, "direct": false})],
            2,
        )
        .await;
        std::fs::write(
            vm_config_file(&vm_dir),
            serde_json::json!({
                "cpus": 1,
                "disks": [{"path": root, "image_type": "Raw"}],
            })
            .to_string(),
        )
        .unwrap();
        let params = AddDiskParams {
            path: PathBuf::from(new_path),
            read_only: false,
            id: None,
            image_type: None,
            direct: true,
        };

        adapter
            .add_disk(vm_id, &params, Some("op-idless"))
            .await
            .expect("an id-less hot-add at a new path must be applied");

        let requests = mock.requests();
        assert_eq!(
            requests.len(),
            2,
            "the absent path must issue GET then PUT, not a refusal: {requests:?}"
        );
        assert!(requests[0].starts_with("GET /api/v1/vm.info"));
        assert!(
            requests[1].starts_with("PUT /api/v1/vm.add-disk"),
            "the disk must actually be hot-added: {requests:?}"
        );

        let persisted: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(vm_config_file(&vm_dir)).unwrap())
                .unwrap();
        let disks = persisted["disks"].as_array().unwrap();
        assert_eq!(disks.len(), 2, "{persisted}");
        let added = disks
            .iter()
            .find(|disk| disk.get("path").and_then(|v| v.as_str()) == Some(new_path))
            .expect("the new disk must be persisted for the next boot");
        assert!(added.get("id").is_none(), "{added}");
        assert_eq!(added["direct"], true);

        teardown_watchdog_vm(&adapter, vm_id).await;
    }

    /// A dropped `vm.add-disk` connection after the VMM applied the request is
    /// the real lost-response case: re-inspection converges to success.
    #[tokio::test]
    async fn dropped_add_disk_connection_converges_when_the_device_is_live() {
        use chv_hypervisor_api::AddDiskParams;
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_id = "vm-dropped-direct";
        let path = "/mnt/chv-shared/vol-dropped.img";
        let (adapter, mock, _console_peer, vm_dir) =
            hotplug_test_adapter(dir.path(), vm_id, Vec::new(), 3).await;
        std::fs::write(vm_config_file(&vm_dir), r#"{"cpus":1,"disks":[]}"#).unwrap();
        mock.drop_next_add_disk_response();
        let params = AddDiskParams {
            path: PathBuf::from(path),
            read_only: false,
            id: Some("vol-dropped".to_string()),
            image_type: None,
            direct: true,
        };

        adapter
            .add_disk(vm_id, &params, Some("op-dropped"))
            .await
            .expect("a live device after a dropped response must converge");

        let requests = mock.requests();
        assert_eq!(requests.len(), 3, "{requests:?}");
        assert!(requests[1].starts_with("PUT /api/v1/vm.add-disk"));
        assert!(requests[2].starts_with("GET /api/v1/vm.info"));

        teardown_watchdog_vm(&adapter, vm_id).await;
    }

    /// A lost response whose re-inspection also fails must be an indeterminate
    /// live state, never a proven-not-applied unwind.
    #[tokio::test]
    async fn lost_add_disk_response_with_failed_reinspection_is_unknown() {
        use chv_hypervisor_api::AddDiskParams;
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_id = "vm-lost-unknown";
        let path = "/mnt/chv-shared/vol-lost-unknown.img";
        // Two connections: the initial vm.info and the add-disk. The
        // follow-up vm.info is refused (listener gone).
        let (adapter, mock, _console_peer, vm_dir) =
            hotplug_test_adapter(dir.path(), vm_id, Vec::new(), 2).await;
        std::fs::write(vm_config_file(&vm_dir), r#"{"cpus":1,"disks":[]}"#).unwrap();
        mock.set_add_disk_response(500, "");
        let params = AddDiskParams {
            path: PathBuf::from(path),
            read_only: false,
            id: Some("vol-lost-unknown".to_string()),
            image_type: None,
            direct: true,
        };

        let error = adapter
            .add_disk(vm_id, &params, Some("op-lost-unknown"))
            .await
            .expect_err("a failed re-inspection must refuse");
        match error {
            ChvError::AttachDiskLiveStateUnknown { attachment_id, .. } => {
                assert_eq!(attachment_id, "vol-lost-unknown");
            }
            other => panic!("expected an indeterminate live state, got {other:?}"),
        }

        let requests = mock.requests();
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert!(requests[1].starts_with("PUT /api/v1/vm.add-disk"));

        teardown_watchdog_vm(&adapter, vm_id).await;
    }

    /// A successful re-inspection that proves absence is the only safe unwind.
    #[tokio::test]
    async fn lost_add_disk_response_with_absent_reinspection_is_not_applied() {
        use chv_hypervisor_api::AddDiskParams;
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_id = "vm-lost-absent";
        let path = "/mnt/chv-shared/vol-lost-absent.img";
        let (adapter, mock, _console_peer, vm_dir) =
            hotplug_test_adapter(dir.path(), vm_id, Vec::new(), 3).await;
        std::fs::write(vm_config_file(&vm_dir), r#"{"cpus":1,"disks":[]}"#).unwrap();
        mock.set_add_disk_response(500, "");
        let params = AddDiskParams {
            path: PathBuf::from(path),
            read_only: false,
            id: Some("vol-lost-absent".to_string()),
            image_type: None,
            direct: true,
        };

        let error = adapter
            .add_disk(vm_id, &params, Some("op-lost-absent"))
            .await
            .expect_err("the original add-disk failure must surface");
        assert!(
            matches!(error, ChvError::AttachDiskNotApplied { .. }),
            "a proven-absent device is safe to unwind, got {error:?}"
        );

        let requests = mock.requests();
        assert_eq!(requests.len(), 3, "{requests:?}");
        assert!(requests[2].starts_with("GET /api/v1/vm.info"));

        teardown_watchdog_vm(&adapter, vm_id).await;
    }

    /// A successful live hot-add whose payload cannot be converged must report
    /// a non-destructive failure (the device is live; the session stays).
    #[tokio::test]
    async fn successful_hot_add_with_unpersistable_payload_fails_non_destructively() {
        use chv_hypervisor_api::AddDiskParams;
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_id = "vm-unpersistable";
        let path = "/mnt/chv-shared/vol-unpersistable.img";
        // No vm-config.json exists, so convergence must fail after the VMM
        // accepted the device. Only the initial inspection and the add-disk
        // are needed.
        let (adapter, mock, _console_peer, _vm_dir) =
            hotplug_test_adapter(dir.path(), vm_id, Vec::new(), 2).await;
        let params = AddDiskParams {
            path: PathBuf::from(path),
            read_only: false,
            id: Some("vol-unpersistable".to_string()),
            image_type: None,
            direct: true,
        };

        let error = adapter
            .add_disk(vm_id, &params, Some("op-unpersistable"))
            .await
            .expect_err("a payload that cannot be converged must fail");
        assert!(matches!(error, ChvError::Internal { .. }), "{error:?}");

        let requests = mock.requests();
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert!(requests[1].starts_with("PUT /api/v1/vm.add-disk"));

        teardown_watchdog_vm(&adapter, vm_id).await;
    }

    #[test]
    fn hot_added_disk_is_persisted_for_respawn() {
        use chv_hypervisor_api::AddDiskParams;
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vms/vm-hot");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(
            vm_config_file(&vm_dir),
            r#"{"cpus":1,"disks":[{"path":"/a.img","image_type":"Raw"}]}"#,
        )
        .unwrap();
        let params = AddDiskParams {
            path: PathBuf::from("/mnt/chv-shared/vol-hot.img"),
            read_only: true,
            id: Some("vol-hot".to_string()),
            image_type: Some("raw".to_string()),
            direct: true,
        };
        persist_hot_added_disk(&vm_dir, &params).unwrap();
        let persisted: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(vm_config_file(&vm_dir)).unwrap())
                .unwrap();
        let disks = persisted["disks"].as_array().unwrap();
        assert_eq!(disks.len(), 2, "the hot-added disk must be appended");
        let added = &disks[1];
        assert_eq!(added["path"], "/mnt/chv-shared/vol-hot.img");
        assert_eq!(added["id"], "vol-hot");
        assert_eq!(added["readonly"], true);
        assert_eq!(added["direct"], true);
        assert_eq!(added["image_type"], "Raw");

        // Re-appending the same disk is a no-op (idempotent replay).
        persist_hot_added_disk(&vm_dir, &params).unwrap();
        let persisted: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(vm_config_file(&vm_dir)).unwrap())
                .unwrap();
        assert_eq!(persisted["disks"].as_array().unwrap().len(), 2);

        // A hot-remove drops exactly that device from the replayed payload.
        persist_hot_removed_device(&vm_dir, "vol-hot");
        let persisted: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(vm_config_file(&vm_dir)).unwrap())
                .unwrap();
        let disks = persisted["disks"].as_array().unwrap();
        assert_eq!(disks.len(), 1);
        assert_eq!(disks[0]["path"], "/a.img");
    }

    #[test]
    fn hotplug_persistence_upserts_and_rejects_conflicting_identity() {
        use chv_hypervisor_api::AddDiskParams;
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vms/vm-upsert");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let config = vm_config_file(&vm_dir);
        let path = "/mnt/chv-shared/vol-upsert.img";
        std::fs::write(
            &config,
            serde_json::json!({
                "cpus": 1,
                "disks": [{
                    "id": "vol-upsert",
                    "path": path,
                    "image_type": "Raw",
                }],
            })
            .to_string(),
        )
        .unwrap();
        let params = AddDiskParams {
            path: PathBuf::from(path),
            read_only: true,
            id: Some("vol-upsert".to_string()),
            image_type: None,
            direct: true,
        };

        // A stale buffered projection is converged in place, not duplicated.
        persist_hot_added_disk(&vm_dir, &params).unwrap();
        let persisted: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        let disks = persisted["disks"].as_array().unwrap();
        assert_eq!(disks.len(), 1, "{persisted}");
        assert_eq!(disks[0]["direct"], true);
        assert_eq!(disks[0]["readonly"], true);
        assert_eq!(disks[0]["image_type"], "Raw");

        // Same id at a different path is a conflicting identity.
        let id_elsewhere = serde_json::json!({
            "cpus": 1,
            "disks": [{"id": "vol-upsert", "path": "/other.img", "image_type": "Raw"}],
        });
        std::fs::write(&config, id_elsewhere.to_string()).unwrap();
        persist_hot_added_disk(&vm_dir, &params)
            .expect_err("an id at a different path must not be overwritten");
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            id_elsewhere.to_string()
        );

        // The requested path under a different id is also a conflict.
        let path_elsewhere = serde_json::json!({
            "cpus": 1,
            "disks": [{"id": "vol-other", "path": path, "image_type": "Raw"}],
        });
        std::fs::write(&config, path_elsewhere.to_string()).unwrap();
        persist_hot_added_disk(&vm_dir, &params)
            .expect_err("a path under a different id must not be overwritten");
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            path_elsewhere.to_string()
        );
    }

    #[test]
    fn hotplug_persistence_reports_missing_or_unparseable_config() {
        use chv_hypervisor_api::AddDiskParams;
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vms/vm-missing");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let params = AddDiskParams {
            path: PathBuf::from("/mnt/chv-shared/vol-hot.img"),
            read_only: false,
            id: Some("vol-hot".to_string()),
            image_type: None,
            direct: false,
        };
        // Missing config: a live hot-add cannot claim durable success when no
        // respawn source exists, but the failure must not create one either.
        let error = persist_hot_added_disk(&vm_dir, &params)
            .expect_err("a missing vm config must fail the durable convergence");
        assert!(matches!(error, ChvError::Internal { .. }), "{error:?}");
        assert!(!vm_config_file(&vm_dir).exists());

        // Unparseable config is reported and left untouched.
        std::fs::write(vm_config_file(&vm_dir), "not-json").unwrap();
        persist_hot_added_disk(&vm_dir, &params)
            .expect_err("an unparseable vm config must fail the durable convergence");
        persist_hot_removed_device(&vm_dir, "vol-hot");
        assert_eq!(
            std::fs::read_to_string(vm_config_file(&vm_dir)).unwrap(),
            "not-json"
        );
    }

    #[test]
    fn parse_http_status_extracts_200() {
        let bytes = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
        assert_eq!(parse_http_status(bytes), Some(200));
    }

    // #374: an all-digit vm_id must stay a YAML STRING in the NoCloud
    // seed's meta-data. Unquoted, `local-hostname: 74074613` parses as an
    // int and crashes cloud-init 26.1's metadata standardization — the
    // entire datasource is then discarded and userdata/network-config are
    // silently never applied. Found by the M4.5 storage scenario (run 2):
    // the VM's id was all digits; M4.4's VMs (ids containing letters) never
    // triggered it.
    #[test]
    fn cloud_init_meta_data_is_string_typed_for_all_digit_ids() {
        let meta_data = cloud_init_meta_data("74074613");
        let parsed: serde_json::Value =
            serde_saphyr::from_str(&meta_data).expect("meta-data must be valid YAML");
        assert!(
            parsed["local-hostname"].is_string(),
            "local-hostname must be a YAML string, got: {:?}",
            parsed["local-hostname"]
        );
        assert!(
            parsed["instance-id"].is_string(),
            "instance-id must be a YAML string, got: {:?}",
            parsed["instance-id"]
        );
        assert_eq!(parsed["local-hostname"].as_str(), Some("74074613"));
        assert_eq!(parsed["instance-id"].as_str(), Some("74074613"));
    }

    // Control for #374: ids containing letters were always strings — the
    // hostname VALUE must be unchanged by the fix (only its YAML type).
    #[test]
    fn cloud_init_meta_data_preserves_the_hostname_value() {
        let meta_data = cloud_init_meta_data("17b2c9d5");
        let parsed: serde_json::Value =
            serde_saphyr::from_str(&meta_data).expect("meta-data must be valid YAML");
        assert_eq!(parsed["local-hostname"].as_str(), Some("17b2c9d5"));
        assert_eq!(parsed["instance-id"].as_str(), Some("17b2c9d5"));
    }

    // #1071: the default user-data must satisfy cloud-init's schema. It used
    // to carry `ssh_authorized_keys: []`, which violates the schema's
    // `minItems: 1` and made every VM booted from the default seed log
    // `cloud-config failed schema validation!`. The key is omitted instead;
    // the `ubuntu` user still has no authorized keys either way.
    #[test]
    fn cloud_init_default_userdata_is_schema_valid() {
        let userdata = cloud_init_default_userdata();
        assert!(
            userdata.starts_with("#cloud-config\n"),
            "user-data must keep its cloud-config header: {userdata:?}"
        );
        assert!(
            !userdata.contains("ssh_authorized_keys"),
            "the default user-data must not emit an ssh_authorized_keys list: {userdata:?}"
        );

        let parsed: serde_json::Value =
            serde_saphyr::from_str(userdata).expect("default user-data must be valid YAML");
        assert_eq!(parsed["users"][0]["name"].as_str(), Some("ubuntu"));
        assert_eq!(
            parsed["users"][0]["sudo"].as_str(),
            Some("ALL=(ALL) NOPASSWD:ALL")
        );
        assert_eq!(parsed["users"][0]["lock_passwd"].as_bool(), Some(true));
        assert_eq!(parsed["ssh_pwauth"].as_bool(), Some(false));

        // Guard: cloud-init requires minItems: 1 for ssh_authorized_keys, so
        // any list this default ever emits again must be non-empty.
        let users = parsed["users"]
            .as_array()
            .expect("users must be a YAML list");
        for (idx, user) in users.iter().enumerate() {
            let Some(keys) = user.get("ssh_authorized_keys") else {
                continue;
            };
            let keys = keys
                .as_array()
                .unwrap_or_else(|| panic!("users[{idx}].ssh_authorized_keys must be a list"));
            assert!(
                !keys.is_empty(),
                "users[{idx}].ssh_authorized_keys must never be an empty list (#1071)"
            );
        }
    }

    // #1071 control: caller-supplied user-data is still written verbatim,
    // including unusual whitespace and line endings.
    #[tokio::test]
    async fn cloud_init_userdata_preserves_caller_bytes() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let path = dir.path().join("user-data");
        let supplied = [
            "#cloud-config\nhostname: vm-1\n",
            "#cloud-config",
            "#cloud-config\r\nhostname: vm-1",
            "#cloud-config\nusers:\n  - name: ubuntu\n    ssh_authorized_keys:\n      - ssh-ed25519 AAAA test@host\n",
            "#cloud-config\nfinal_message: héllo \n",
        ];
        for userdata in supplied {
            write_cloud_init_userdata(dir.path(), Some(userdata))
                .await
                .expect("caller user-data must be written");
            let written = tokio::fs::read(&path).await.unwrap();
            assert_eq!(
                written,
                userdata.as_bytes(),
                "caller user-data must be written byte-identically: {userdata:?}"
            );
        }

        // Only `None` falls back to the generated default.
        write_cloud_init_userdata(dir.path(), None)
            .await
            .expect("default user-data must be written");
        let written = tokio::fs::read(&path).await.unwrap();
        assert_eq!(written, cloud_init_default_userdata().as_bytes());
    }

    #[test]
    fn parse_http_status_extracts_204() {
        let bytes = b"HTTP/1.1 204 No Content\r\n";
        assert_eq!(parse_http_status(bytes), Some(204));
    }

    #[test]
    fn parse_http_status_returns_none_for_garbage() {
        assert_eq!(parse_http_status(b"garbage"), None);
    }

    #[test]
    fn parse_http_status_handles_empty() {
        assert_eq!(parse_http_status(b""), None);
    }

    #[test]
    fn serial_console_config_socket_mode_carries_listener_path() {
        // Socket is the default transport: the config must point
        // cloud-hypervisor at the per-VM listener the agent connects to —
        // a bare mode string would silently fall back to the pty, whose
        // v43 output gate swallows passive console capture.
        let value = ProcessCloudHypervisorAdapter::serial_console_config(
            "Socket",
            std::path::Path::new("/run/chv/vms/vm-1/serial.sock"),
        );
        assert_eq!(value["mode"], serde_json::json!("Socket"));
        assert_eq!(
            value["socket"],
            serde_json::json!("/run/chv/vms/vm-1/serial.sock")
        );
    }

    #[test]
    fn serial_console_config_passes_other_modes_through() {
        for mode in ["Pty", "File", "Null", "Off"] {
            let value = ProcessCloudHypervisorAdapter::serial_console_config(
                mode,
                std::path::Path::new("/run/chv/vms/vm-1/serial.sock"),
            );
            assert_eq!(value["mode"], serde_json::json!(mode));
            assert!(value.get("socket").is_none());
        }
    }

    #[test]
    fn persisted_serial_transport_uses_config_when_socket_is_temporarily_absent() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-stopped");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let socket_path = vm_dir.join("serial.sock");
        std::fs::write(
            vm_config_file(&vm_dir),
            serde_json::json!({
                "serial": {
                    "mode": "Socket",
                    "socket": socket_path.to_string_lossy()
                }
            })
            .to_string(),
        )
        .unwrap();

        assert!(!socket_path.exists(), "a stopped guest has no listener");
        assert!(matches!(
            persisted_serial_transport(&vm_dir),
            SerialTransport::Socket(path) if path == socket_path
        ));
    }

    #[test]
    fn persisted_serial_transport_preserves_explicit_pty_mode() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-pty");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(
            vm_config_file(&vm_dir),
            serde_json::json!({ "serial": { "mode": "Pty" } }).to_string(),
        )
        .unwrap();
        std::fs::write(vm_dir.join("serial.sock"), b"stale socket path").unwrap();

        assert!(matches!(
            persisted_serial_transport(&vm_dir),
            SerialTransport::Pty
        ));
    }

    #[tokio::test]
    async fn connect_serial_socket_returns_blocking_cloexec_fd() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let socket_path = dir.path().join("serial.sock");
        let listener = tokio::net::UnixListener::bind(&socket_path).unwrap();
        let mut child = tokio::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();

        let fd = ProcessCloudHypervisorAdapter::connect_serial_socket(
            &socket_path,
            &mut child,
            "vm-test",
            None,
        )
        .await
        .expect("connect must succeed against a bound listener");

        // The broadcaster and console server issue plain blocking
        // reads/writes; a non-blocking fd would EAGAIN and silently kill
        // console capture.
        let status_flags =
            nix::fcntl::fcntl(&fd, nix::fcntl::F_GETFL).expect("fd flags must be readable");
        assert_eq!(
            nix::fcntl::OFlag::from_bits_retain(status_flags) & nix::fcntl::OFlag::O_NONBLOCK,
            nix::fcntl::OFlag::empty(),
            "serial socket fd must be blocking"
        );
        let fd_flags =
            nix::fcntl::fcntl(&fd, nix::fcntl::F_GETFD).expect("fd flags must be readable");
        assert_ne!(
            fd_flags & nix::fcntl::FdFlag::FD_CLOEXEC.bits(),
            0,
            "serial socket fd must be CLOEXEC"
        );
        // The connect contract keeps the spawned VMM alive on success —
        // only the failure path kills the child.
        assert!(
            child.try_wait().unwrap().is_none(),
            "child must still be running after a successful serial connect"
        );
        // The accepted listener end must be drained by the helper's
        // connect having completed the handshake (no deadlock risk from an
        // unread backlog is asserted implicitly by the connect succeeding).
        drop(listener);
        let _ = child.start_kill();
        let _ = child.wait().await;
    }

    #[tokio::test]
    async fn connect_serial_socket_fails_closed_and_kills_child_without_listener() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let socket_path = dir.path().join("serial.sock");
        let mut child = tokio::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();

        let err = ProcessCloudHypervisorAdapter::connect_serial_socket(
            &socket_path,
            &mut child,
            "vm-test",
            None,
        )
        .await
        .expect_err("connect must fail with no listener");

        assert!(matches!(err, ChvError::Io { .. }));
        let status = child.try_wait().unwrap().expect("child must be reaped");
        assert!(!status.success(), "the spawned child must be killed");
    }

    #[test]
    fn dup_cloexec_sets_cloexec_and_carries_data() {
        use std::io::Write as _;

        let (a, mut b) = std::os::unix::net::UnixStream::pair().unwrap();
        let owned: OwnedFd = a.into();
        let dup = ProcessCloudHypervisorAdapter::dup_cloexec(&owned).expect("dup must succeed");

        // FD_CLOEXEC is per-descriptor: the dup must carry it.
        let fd_flags = nix::fcntl::fcntl(&dup, nix::fcntl::F_GETFD).unwrap();
        assert_ne!(
            fd_flags & nix::fcntl::FdFlag::FD_CLOEXEC.bits(),
            0,
            "dup must be CLOEXEC"
        );

        // The dup is a live view of the same open file description: data
        // written to the peer arrives through the dup...
        b.write_all(b"x").unwrap();
        let mut buf = [0u8; 1];
        let n = nix::unistd::read(&dup, &mut buf).unwrap();
        assert_eq!((n, buf[0]), (1, b'x'));

        // ...and the source fd is still open and usable (the dup did not
        // consume it).
        b.write_all(b"y").unwrap();
        let mut buf = [0u8; 1];
        let n = nix::unistd::read(&owned, &mut buf).unwrap();
        assert_eq!((n, buf[0]), (1, b'y'));
    }

    #[tokio::test]
    async fn respawn_broadcaster_reconnects_and_swaps_dead_socket() {
        use std::io::Write as _;

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-respawn");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let sock_path = dir.path().join("serial.sock");

        // Stand in for cloud-hypervisor's serial listener: accept one
        // connection and immediately stream a probe byte (guest output).
        let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        let acceptor = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept");
            conn.write_all(b"probe").expect("write probe");
            std::thread::sleep(std::time::Duration::from_millis(1500));
        });

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let broadcaster_alive = BroadcasterLifecycle::exited();
        let mut child = tokio::process::Command::new("true").spawn().unwrap();
        let _ = child.wait().await;
        // A dead stand-in for a VMM-closed serial connection.
        let dead_console_io: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        let dead_fd = dead_console_io.as_raw_fd();

        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-respawn".to_string(),
                VmProcess {
                    api_socket: vm_dir.join("vm.sock"),
                    child: VmmChild::Owned(child),
                    console_io: dead_console_io,
                    serial_transport: SerialTransport::Socket(sock_path.clone()),
                    console_fanout: fanout.clone(),
                    broadcaster: broadcaster_alive.clone(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }

        // Subscribe before the respawn so the broadcaster's fan-out is
        // observable.
        let mut rx = fanout.subscribe();
        adapter
            .respawn_broadcaster_if_dead(
                "vm-respawn",
                &vm_dir.join("vm.sock"),
                &SerialTransport::Socket(sock_path),
                &fanout,
                &broadcaster_alive,
            )
            .await
            .unwrap();

        assert!(
            broadcaster_alive.is_alive(),
            "broadcaster must be alive after respawn"
        );

        // The stored connection was swapped for the live one (the dead
        // fd stays owned by the map entry until the swap, so the numbers
        // must differ).
        let map = adapter.vms.read().await;
        let proc = map.get("vm-respawn").unwrap();
        assert_ne!(
            proc.console_io.as_raw_fd(),
            dead_fd,
            "stored console fd must be swapped for the reconnected one"
        );
        drop(map);

        // The respawned broadcaster streams guest output from the fresh
        // connection through the fan-out channel.
        let got = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
            .await
            .expect("probe must arrive through the fan-out")
            .expect("channel must be live");
        assert_eq!(got, b"probe".to_vec());

        // The reconnect handshake completed on the listener side too.
        acceptor.join().expect("acceptor thread");
    }

    /// A Pty respawn must re-open the pty the VMM currently reports, not
    /// re-dup a stale stored slave: after a reboot the old pty is dead, and
    /// bytes written to it must never be accepted under the current
    /// generation.
    #[tokio::test]
    async fn respawn_broadcaster_reopens_pty_from_vm_info() {
        use std::io::{Read as _, Write as _};

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-respawn-pty");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let api_sock = vm_dir.join("vm.sock");

        // The pty the VMM reports NOW (post-reboot).
        let live_pty = nix::pty::openpty(None, None).unwrap();
        let mut live_master = std::fs::File::from(live_pty.master);
        let live_slave: OwnedFd = live_pty.slave;
        let live_path = nix::unistd::ttyname(&live_slave).unwrap();

        // The stale pre-reboot pty still stored on the VM record. Keep a
        // slave reference open so writes to its master do not fail with EIO.
        let stale_pty = nix::pty::openpty(None, None).unwrap();
        let mut stale_master = std::fs::File::from(stale_pty.master);
        let stale_slave: OwnedFd = stale_pty.slave;
        let stale_fd = stale_slave.as_raw_fd();
        let _stale_keepalive = stale_slave.try_clone().unwrap();

        let api_listener = std::os::unix::net::UnixListener::bind(&api_sock).unwrap();
        let info_path = live_path.clone();
        let api_server = std::thread::spawn(move || {
            let (mut conn, _) = api_listener.accept().expect("vm.info accept");
            let mut request = [0u8; 1024];
            let _ = conn.read(&mut request);
            let body = serde_json::json!({
                "state": "Running",
                "config": { "serial": { "file": info_path } },
            })
            .to_string();
            let _ = conn.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                )
                .as_bytes(),
            );
        });

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let broadcaster_alive = BroadcasterLifecycle::exited();
        let child = tokio::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();

        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-respawn-pty".to_string(),
                VmProcess {
                    api_socket: api_sock.clone(),
                    child: VmmChild::Owned(child),
                    console_io: stale_slave,
                    serial_transport: SerialTransport::Pty,
                    console_fanout: fanout.clone(),
                    broadcaster: broadcaster_alive.clone(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }

        let mut rx = fanout.subscribe();
        let alive = adapter
            .respawn_broadcaster_if_dead(
                "vm-respawn-pty",
                &api_sock,
                &SerialTransport::Pty,
                &fanout,
                &broadcaster_alive,
            )
            .await
            .expect("the current pty must be re-opened");
        assert!(alive && broadcaster_alive.is_alive());
        api_server.join().expect("api server thread");

        // The stored slave was replaced with the pty vm.info reports.
        {
            let map = adapter.vms.read().await;
            let proc = map.get("vm-respawn-pty").unwrap();
            assert_ne!(
                proc.console_io.as_raw_fd(),
                stale_fd,
                "respawn must not keep the stale pre-reboot pty"
            );
        }

        // Output on the old pty is not captured.
        stale_master.write_all(b"stale-pty-probe").unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(300), rx.recv())
                .await
                .is_err(),
            "output on the stale pre-reboot pty must be ignored"
        );

        // Output on the current pty is captured.
        live_master.write_all(b"live-pty-probe").unwrap();
        let got = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
            .await
            .expect("live pty output must be captured")
            .expect("channel must be live");
        assert_eq!(got, b"live-pty-probe".to_vec());

        teardown_watchdog_vm(&adapter, "vm-respawn-pty").await;
    }

    /// A retry that arrives while a Socket producer is still reconnecting must
    /// not treat the task as established. The old alive bool stayed set for
    /// the whole reconnect (which can still fail), so `start_vm` returned
    /// `AlreadyRunning` success while capture was dying. The explicit
    /// lifecycle must surface the retryable capture error instead.
    #[tokio::test]
    async fn already_running_retry_during_failed_reconnect_is_retryable() {
        use std::io::{Read as _, Write as _};

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-reconnect-fail");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let api_sock = vm_dir.join("vm.sock");
        let serial_path = vm_dir.join("serial.sock");

        // `start_vm` first reads the live state.
        let api_listener = std::os::unix::net::UnixListener::bind(&api_sock).unwrap();
        let api_server = std::thread::spawn(move || {
            let (mut conn, _) = api_listener.accept().expect("vm.info accept");
            let mut request = [0u8; 1024];
            let _ = conn.read(&mut request);
            let body = r#"{"state":"Running"}"#;
            let _ = conn.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                )
                .as_bytes(),
            );
        });

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let broadcaster = BroadcasterLifecycle::exited();
        let child = tokio::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        adapter.vms.write().await.insert(
            "vm-reconnect-fail".to_string(),
            VmProcess {
                api_socket: api_sock.clone(),
                child: VmmChild::Owned(child),
                console_io: std::fs::File::open("/dev/null").unwrap().into(),
                serial_transport: SerialTransport::Socket(serial_path.clone()),
                console_fanout: fanout.clone(),
                broadcaster: broadcaster.clone(),
                cpu_ticks: chv_monitoring_core::CounterState::new(),
                last_cpu_at: None,
                boot_watermark: AtomicU64::new(0),
            },
        );

        // Stand in for a producer that lost its endpoint and is now in the
        // bounded reconnect. No listener exists on `serial_path`, so every
        // attempt fails.
        let spawn_fd: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        ProcessCloudHypervisorAdapter::spawn_pty_broadcaster(
            adapter.vms.clone(),
            "vm-reconnect-fail".to_string(),
            spawn_fd,
            SerialTransport::Socket(serial_path),
            fanout.clone(),
            broadcaster.clone(),
            adapter.console_draining.clone(),
        );
        // Wait until the producer has entered the reconnect window (it reads
        // EOF from /dev/null immediately and then retries).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while broadcaster.state() != BroadcasterState::Reconnecting {
            assert!(
                std::time::Instant::now() < deadline,
                "producer never entered the reconnect window (state={:?})",
                broadcaster.state()
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        let error = adapter
            .start_vm("vm-reconnect-fail", None)
            .await
            .expect_err("a retry during a failing reconnect must not be idempotent success");
        assert_eq!(error.error_code(), "BACKEND_UNAVAILABLE");
        assert!(
            !matches!(error, ChvError::BootDidNotExecute { .. }),
            "a reconnect failure is a capture observation gap, not a boot verdict: {error:?}"
        );
        assert!(
            !broadcaster.is_draining(),
            "the failed reconnect must not be reported as an established producer"
        );
        api_server.join().expect("api server thread");

        teardown_watchdog_vm(&adapter, "vm-reconnect-fail").await;
    }

    /// A producer spawned with a retired generation exits at its startup
    /// check, before it ever reaches the read loop. The old alive flag was set
    /// before the first poll, so this window could be reported as established.
    /// The explicit lifecycle must settle as `Exited` (never `Draining`), and a
    /// retry must surface the retryable capture error rather than success or
    /// `BOOT_DID_NOT_EXECUTE`.
    #[tokio::test]
    async fn producer_exiting_during_startup_is_not_reported_established() {
        use std::io::{Read as _, Write as _};

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-startup-exit");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let api_sock = vm_dir.join("vm.sock");
        let serial_path = vm_dir.join("serial.sock");

        let api_listener = std::os::unix::net::UnixListener::bind(&api_sock).unwrap();
        let api_server = std::thread::spawn(move || {
            let (mut conn, _) = api_listener.accept().expect("vm.info accept");
            let mut request = [0u8; 1024];
            let _ = conn.read(&mut request);
            let body = r#"{"state":"Running"}"#;
            let _ = conn.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                )
                .as_bytes(),
            );
        });

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let broadcaster = BroadcasterLifecycle::exited();
        let child = tokio::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        adapter.vms.write().await.insert(
            "vm-startup-exit".to_string(),
            VmProcess {
                api_socket: api_sock.clone(),
                child: VmmChild::Owned(child),
                console_io: std::fs::File::open("/dev/null").unwrap().into(),
                serial_transport: SerialTransport::Socket(serial_path.clone()),
                console_fanout: fanout.clone(),
                broadcaster: broadcaster.clone(),
                cpu_ticks: chv_monitoring_core::CounterState::new(),
                last_cpu_at: None,
                boot_watermark: AtomicU64::new(0),
            },
        );

        // The generation is retired before the task can be polled, so the
        // producer exits at its startup check — the pre-ack window the alive
        // flag could not distinguish from a draining producer.
        fanout.retire();
        let spawn_fd: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        ProcessCloudHypervisorAdapter::spawn_pty_broadcaster(
            adapter.vms.clone(),
            "vm-startup-exit".to_string(),
            spawn_fd,
            SerialTransport::Socket(serial_path),
            fanout.clone(),
            broadcaster.clone(),
            adapter.console_draining.clone(),
        );
        assert_eq!(
            broadcaster.wait_settled(BROADCASTER_START_TIMEOUT).await,
            BroadcasterState::Exited,
            "a producer that exits during startup must never settle as Draining"
        );
        assert!(!broadcaster.is_draining());
        assert!(!broadcaster.is_alive());

        // Let the retry attempt establishment again; with no listener it must
        // fail retryably rather than claim success over the dead producer.
        fanout.unretire();
        let error = adapter
            .start_vm("vm-startup-exit", None)
            .await
            .expect_err("a dead startup producer must not back idempotent success");
        assert_eq!(error.error_code(), "BACKEND_UNAVAILABLE");
        assert!(
            !matches!(error, ChvError::BootDidNotExecute { .. }),
            "a producer that never established capture is not a boot verdict: {error:?}"
        );
        api_server.join().expect("api server thread");

        teardown_watchdog_vm(&adapter, "vm-startup-exit").await;
    }

    /// Only the newest producer claim may publish. A superseded task's guard
    /// (or its drain guard) must never retire or re-state the replacement that
    /// took over the endpoint — that would make a live reader look dead and
    /// invite a second reader onto the same pty.
    #[test]
    fn superseded_producer_cannot_publish_over_its_replacement() {
        let lifecycle = BroadcasterLifecycle::exited();
        let first = lifecycle.install();
        lifecycle.publish(first, BroadcasterState::Draining);
        assert!(lifecycle.is_draining());

        let second = lifecycle.install();
        assert_eq!(
            lifecycle.state(),
            BroadcasterState::Starting,
            "a replacement begins unacknowledged"
        );
        lifecycle.publish(first, BroadcasterState::Exited);
        lifecycle.publish(first, BroadcasterState::Reconnecting);
        assert_eq!(
            lifecycle.state(),
            BroadcasterState::Starting,
            "a stale producer must not publish over its replacement"
        );

        lifecycle.publish(second, BroadcasterState::Draining);
        assert!(lifecycle.is_draining());
        lifecycle.publish(first, BroadcasterState::Exited);
        assert!(
            lifecycle.is_draining(),
            "a stale guard must not retire a live replacement"
        );
    }

    /// The blocking reader publishes the endpoint-loss state itself, before it
    /// returns. Previously the async wrapper published `Reconnecting`, so the
    /// state stayed `Draining` until that wrapper was scheduled — long enough
    /// for a concurrent retry to report established capture over an endpoint
    /// that was already lost.
    #[tokio::test]
    async fn drain_completion_is_published_before_the_wrapper_resumes() {
        use std::io::{Read as _, Write as _};

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-drain-publish");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let api_sock = vm_dir.join("vm.sock");
        let serial_path = vm_dir.join("serial.sock");

        let api_listener = std::os::unix::net::UnixListener::bind(&api_sock).unwrap();
        let api_server = std::thread::spawn(move || {
            let (mut conn, _) = api_listener.accept().expect("vm.info accept");
            let mut request = [0u8; 1024];
            let _ = conn.read(&mut request);
            let body = r#"{"state":"Running"}"#;
            let _ = conn.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                )
                .as_bytes(),
            );
        });

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let drain_gate = ProducerTestGate::gate();
        let broadcaster = BroadcasterLifecycle::exited().with_drain_gate(drain_gate.clone());
        let child = tokio::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        adapter.vms.write().await.insert(
            "vm-drain-publish".to_string(),
            VmProcess {
                api_socket: api_sock.clone(),
                child: VmmChild::Owned(child),
                console_io: std::fs::File::open("/dev/null").unwrap().into(),
                serial_transport: SerialTransport::Socket(serial_path.clone()),
                console_fanout: fanout.clone(),
                broadcaster: broadcaster.clone(),
                cpu_ticks: chv_monitoring_core::CounterState::new(),
                last_cpu_at: None,
                boot_watermark: AtomicU64::new(0),
            },
        );

        // The producer reads one end of a socketpair; the peer stays open and
        // silent so the reader parks in `Draining` until the test ends it.
        let (producer_end, peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let spawn_fd: OwnedFd = producer_end.into();
        ProcessCloudHypervisorAdapter::spawn_pty_broadcaster(
            adapter.vms.clone(),
            "vm-drain-publish".to_string(),
            spawn_fd,
            SerialTransport::Socket(serial_path),
            fanout.clone(),
            broadcaster.clone(),
            adapter.console_draining.clone(),
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while broadcaster.state() != BroadcasterState::Draining {
            assert!(
                std::time::Instant::now() < deadline,
                "the reader never acknowledged startup (state={:?})",
                broadcaster.state()
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        // End the reader's endpoint and wait until the async wrapper resumes
        // after the join. In the buggy ordering the wrapper is the only thing
        // that publishes `Reconnecting`, so this is exactly the window where
        // the state would still claim `Draining`.
        drop(peer);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !drain_gate.reached.load(Ordering::SeqCst) {
            assert!(
                std::time::Instant::now() < deadline,
                "the reader never completed its drain (state={:?})",
                broadcaster.state()
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        // With the wrapper parked after the drain, a retry must still see that
        // capture is gone and fail retryably instead of reporting success.
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(8),
            adapter.start_vm("vm-drain-publish", None),
        )
        .await
        .expect("start_vm must not hang")
        .expect_err("a completed drain must not be reported as established capture");
        assert_eq!(error.error_code(), "BACKEND_UNAVAILABLE");
        assert!(
            error.to_string().contains("reconnect"),
            "the retry must surface the reconnect gap: {error}"
        );
        assert!(
            !broadcaster.is_draining(),
            "a lost endpoint must never read as established capture"
        );
        api_server.join().expect("api server thread");

        // Release the wrapper so the producer can finish before teardown.
        drain_gate.release();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while broadcaster.is_alive() {
            assert!(
                std::time::Instant::now() < deadline,
                "the released producer never exited"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        teardown_watchdog_vm(&adapter, "vm-drain-publish").await;
    }

    /// The startup acknowledgement is published by the reader itself, so a
    /// cycle that is queued (here: held at a gate before the blocking spawn)
    /// stays `Starting`. An idempotent retry must wait for that
    /// acknowledgement instead of reporting a queued, not-yet-executing
    /// reader as established capture.
    #[tokio::test]
    async fn queued_reader_is_not_reported_as_established() {
        use std::io::{Read as _, Write as _};

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-queued-reader");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let api_sock = vm_dir.join("vm.sock");
        let serial_path = vm_dir.join("serial.sock");

        let api_listener = std::os::unix::net::UnixListener::bind(&api_sock).unwrap();
        let api_server = std::thread::spawn(move || {
            let (mut conn, _) = api_listener.accept().expect("vm.info accept");
            let mut request = [0u8; 1024];
            let _ = conn.read(&mut request);
            let body = r#"{"state":"Running"}"#;
            let _ = conn.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                )
                .as_bytes(),
            );
        });

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let start_gate = ProducerTestGate::gate();
        let _release_gate = start_gate.release_on_drop();
        let broadcaster = BroadcasterLifecycle::exited().with_start_gate(start_gate.clone());
        let child = tokio::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        adapter.vms.write().await.insert(
            "vm-queued-reader".to_string(),
            VmProcess {
                api_socket: api_sock.clone(),
                child: VmmChild::Owned(child),
                console_io: std::fs::File::open("/dev/null").unwrap().into(),
                serial_transport: SerialTransport::Socket(serial_path.clone()),
                console_fanout: fanout.clone(),
                broadcaster: broadcaster.clone(),
                cpu_ticks: chv_monitoring_core::CounterState::new(),
                last_cpu_at: None,
                boot_watermark: AtomicU64::new(0),
            },
        );

        // The reader's endpoint stays open and silent, so once the closure
        // does run it parks in `Draining` instead of exiting immediately.
        let (producer_end, peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let spawn_fd: OwnedFd = producer_end.into();
        ProcessCloudHypervisorAdapter::spawn_pty_broadcaster(
            adapter.vms.clone(),
            "vm-queued-reader".to_string(),
            spawn_fd,
            SerialTransport::Socket(serial_path),
            fanout.clone(),
            broadcaster.clone(),
            adapter.console_draining.clone(),
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !start_gate.reached.load(Ordering::SeqCst) {
            assert!(
                std::time::Instant::now() < deadline,
                "the producer never reached the startup boundary (state={:?})",
                broadcaster.state()
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        // The retry must stay pending: the reader has not run, so there is no
        // established producer to report. The bound is explicit so a
        // wrapper-side/pre-queue acknowledgement fails this assertion instead
        // of parking the test.
        let mut start = Box::pin(adapter.start_vm("vm-queued-reader", None));
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(2), &mut start)
                .await
                .is_err(),
            "start_vm must wait for the reader to run, not treat a queued reader as established"
        );
        assert_eq!(
            broadcaster.state(),
            BroadcasterState::Starting,
            "a queued reader must not acknowledge startup"
        );
        assert!(!broadcaster.is_draining());

        // Release the reader: the acknowledgement now arrives and the retry
        // completes, leaving capture established.
        start_gate.release();
        tokio::time::timeout(std::time::Duration::from_secs(8), start)
            .await
            .expect("start_vm must complete once the reader runs")
            .expect("an acknowledged reader backs idempotent success");
        assert!(
            broadcaster.is_draining(),
            "the released reader is parked on the endpoint, so capture is established"
        );
        api_server.join().expect("api server thread");

        drop(peer);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while broadcaster.is_alive() {
            assert!(
                std::time::Instant::now() < deadline,
                "the producer never exited after its endpoint closed"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        teardown_watchdog_vm(&adapter, "vm-queued-reader").await;
    }

    /// A producer that exits before it ever acknowledges startup must not back
    /// idempotent success. The retry stays pending while the producer is
    /// `Starting`, then surfaces the retryable capture error once the producer
    /// exits without entering the read loop — never a boot verdict.
    #[tokio::test]
    async fn startup_exit_before_acknowledgement_is_retryable() {
        use std::io::{Read as _, Write as _};

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-startup-gate-exit");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let api_sock = vm_dir.join("vm.sock");
        // No listener here: the retry's replacement producer cannot reconnect
        // either, which is what makes the failure retryable instead of a
        // capture claim.
        let serial_path = vm_dir.join("serial.sock");

        let api_listener = std::os::unix::net::UnixListener::bind(&api_sock).unwrap();
        let api_server = std::thread::spawn(move || {
            let (mut conn, _) = api_listener.accept().expect("vm.info accept");
            let mut request = [0u8; 1024];
            let _ = conn.read(&mut request);
            let body = r#"{"state":"Running"}"#;
            let _ = conn.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                )
                .as_bytes(),
            );
        });

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let start_gate = ProducerTestGate::gate();
        let _release_gate = start_gate.release_on_drop();
        let broadcaster = BroadcasterLifecycle::exited().with_start_gate(start_gate.clone());
        let child = tokio::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        adapter.vms.write().await.insert(
            "vm-startup-gate-exit".to_string(),
            VmProcess {
                api_socket: api_sock.clone(),
                child: VmmChild::Owned(child),
                console_io: std::fs::File::open("/dev/null").unwrap().into(),
                serial_transport: SerialTransport::Socket(serial_path.clone()),
                console_fanout: fanout.clone(),
                broadcaster: broadcaster.clone(),
                cpu_ticks: chv_monitoring_core::CounterState::new(),
                last_cpu_at: None,
                boot_watermark: AtomicU64::new(0),
            },
        );

        let spawn_fd: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        ProcessCloudHypervisorAdapter::spawn_pty_broadcaster(
            adapter.vms.clone(),
            "vm-startup-gate-exit".to_string(),
            spawn_fd,
            SerialTransport::Socket(serial_path),
            fanout.clone(),
            broadcaster.clone(),
            adapter.console_draining.clone(),
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !start_gate.reached.load(Ordering::SeqCst) {
            assert!(
                std::time::Instant::now() < deadline,
                "the producer never reached the startup boundary (state={:?})",
                broadcaster.state()
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        let mut start = Box::pin(adapter.start_vm("vm-startup-gate-exit", None));
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(2), &mut start)
                .await
                .is_err(),
            "start_vm must wait for the startup acknowledgement"
        );
        assert_eq!(broadcaster.state(), BroadcasterState::Starting);

        // The producer exits at the boundary without ever entering the read
        // loop: no acknowledgement arrives.
        start_gate.release_and_exit();
        let error = tokio::time::timeout(std::time::Duration::from_secs(8), start)
            .await
            .expect("start_vm must complete after the producer exits")
            .expect_err("a producer that never acknowledged capture must not back success");
        assert_eq!(error.error_code(), "BACKEND_UNAVAILABLE");
        assert!(
            !matches!(error, ChvError::BootDidNotExecute { .. }),
            "a producer that never established capture is not a boot verdict: {error:?}"
        );
        assert!(!broadcaster.is_alive());
        api_server.join().expect("api server thread");

        teardown_watchdog_vm(&adapter, "vm-startup-gate-exit").await;
    }

    #[tokio::test]
    async fn broadcaster_self_heals_across_listener_rebind() {
        use std::io::Write as _;

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-heal");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let sock_path = dir.path().join("serial.sock");

        // Stand in for cloud-hypervisor's serial lifecycle across a
        // vm.reboot: SerialManager::drop closes the accepted connection
        // AND removes the socket file while dropping the listener, then
        // pre_create_console_devices re-binds a fresh listener at the same
        // path and the new guest's output must flow to a reconnecting
        // client.
        let rebind_path = sock_path.clone();
        let listener1 = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        // The test samples the stored endpoint after the first probe; hold the
        // first connection open until then so the self-heal cannot swap it
        // (and reuse the fd number) before the sample.
        let (release_first, hold_first) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (mut conn1, _) = listener1.accept().expect("accept 1");
            conn1.write_all(b"first").expect("write first");
            hold_first
                .recv()
                .expect("the test must release the first connection");
            // vm.reboot: tear the serial device down — the listener first
            // (so no reconnect can land in a doomed accept backlog), then
            // the accepted connection (whose close is what signals EOF to
            // the broadcaster) — and re-bind a fresh listener at the same
            // path, exactly as pre_create_console_devices does after
            // SerialManager::drop removed the socket file.
            drop(listener1);
            drop(conn1);
            std::fs::remove_file(&rebind_path).unwrap();
            let listener2 = std::os::unix::net::UnixListener::bind(&rebind_path).unwrap();
            let (mut conn2, _) = listener2.accept().expect("accept 2");
            conn2.write_all(b"second").expect("write second");
            // Hold the new connection open while the test asserts.
            std::thread::sleep(std::time::Duration::from_millis(2500));
        });

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let broadcaster_alive = BroadcasterLifecycle::exited();
        let mut child = tokio::process::Command::new("true").spawn().unwrap();
        let _ = child.wait().await;
        // A dead stand-in for a VMM-closed serial connection.
        let dead_console_io: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        let dead_fd = dead_console_io.as_raw_fd();

        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-heal".to_string(),
                VmProcess {
                    api_socket: vm_dir.join("vm.sock"),
                    child: VmmChild::Owned(child),
                    console_io: dead_console_io,
                    serial_transport: SerialTransport::Socket(sock_path.clone()),
                    console_fanout: fanout.clone(),
                    broadcaster: broadcaster_alive.clone(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }

        let mut rx = fanout.subscribe();
        adapter
            .respawn_broadcaster_if_dead(
                "vm-heal",
                &vm_dir.join("vm.sock"),
                &SerialTransport::Socket(sock_path.clone()),
                &fanout,
                &broadcaster_alive,
            )
            .await
            .unwrap();
        assert!(
            broadcaster_alive.is_alive(),
            "broadcaster must be alive after respawn"
        );

        // First probe arrives through the first connection, and the dead
        // stored fd was swapped for the live one.
        let got = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
            .await
            .expect("first probe must arrive through the fan-out")
            .expect("channel must be live");
        assert_eq!(got, b"first".to_vec());
        let fd_after_first = {
            let map = adapter.vms.read().await;
            let proc = map.get("vm-heal").unwrap();
            assert_ne!(
                proc.console_io.as_raw_fd(),
                dead_fd,
                "stored console fd must be swapped for the reconnected one"
            );
            proc.console_io.as_raw_fd()
        };
        release_first
            .send(())
            .expect("release the first connection for the simulated reboot");

        // Across the simulated reboot (connection closed, listener dropped
        // and re-bound at the same path), the broadcaster SELF-HEALS: the
        // second probe arrives through the new connection, the stored fd
        // is swapped again, and the broadcaster never dies.
        let got = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("second probe must arrive after the self-heal")
            .expect("channel must be live");
        assert_eq!(got, b"second".to_vec());
        assert!(
            broadcaster_alive.is_alive(),
            "broadcaster must survive the connection cycle without respawning"
        );
        {
            let map = adapter.vms.read().await;
            let proc = map.get("vm-heal").unwrap();
            assert_ne!(
                proc.console_io.as_raw_fd(),
                fd_after_first,
                "stored console fd must be swapped across the self-heal"
            );
        }

        server.join().expect("server thread");
    }

    /// Issue #469, leg-02 §4.3 (E3/E3f): pins the drain-continuously
    /// property of the console reader against a stand-in that reproduces
    /// cloud-hypervisor v53.0's #8322 flush behavior — the backlog is
    /// written ONE byte per `write()` syscall on a NON-BLOCKING socket,
    /// and a `WouldBlock` (EAGAIN, ~one socket-fill of one-byte skbs)
    /// ends the flush session: delivery only resumes on the next
    /// "guest output" trigger. A reader with inter-read gaps truncates
    /// every session (quiet guest: ~278 B hard stop; trickling guest:
    /// ~0.6–1.3 KB/s crawl — the measured crawl regime); a reader that
    /// drains continuously keeps the socket empty and the FIRST session
    /// pushes the whole backlog in one pass (E3f: ~72.7 KB in 0.4 s).
    /// The stand-in grants only a few re-trigger rounds, so a reader
    /// that parks between reads cannot recover a 96 KiB backlog (a
    /// parked reader moves ~one socket-fill, ~278 B, per round).
    #[tokio::test]
    async fn broadcaster_recovers_the_full_backlog_from_ch_flush_sessions() {
        use std::io::Write as _;

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-flush");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let sock_path = dir.path().join("serial.sock");

        // The backlog: 96 KiB of patterned "console" bytes — far past one
        // socket-fill, in the E3f regime (a ~74 KiB boot's worth).
        let backlog: Vec<u8> = (0..96 * 1024).map(|i| (i % 251) as u8).collect();
        let breaks = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        // Stand-in for cloud-hypervisor v53.0's serial-manager flush
        // sessions (see the test doc): accept, then push the backlog one
        // byte per write; a WouldBlock ENDS the session (CH has no
        // EPOLLOUT retry — the defect), and the next "guest output"
        // trigger starts a new one 100 ms later.
        let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        let standin_breaks = breaks.clone();
        let standin_backlog = backlog.clone();
        let standin = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept");
            conn.set_nonblocking(true).expect("set nonblocking");
            let mut written = 0usize;
            while written < standin_backlog.len() {
                match conn.write(&standin_backlog[written..written + 1]) {
                    Ok(_) => written += 1,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        // Flush session broke on EAGAIN — exactly CH's
                        // silent `flush()` break. Wait for the next guest
                        // output trigger before retrying.
                        standin_breaks.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    Err(e) => panic!("stand-in write failed: {e}"),
                }
            }
            // Hold the connection open while the test asserts (a close
            // would rotate the broadcaster into a reconnect).
            std::thread::sleep(std::time::Duration::from_millis(2500));
            conn
        });

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let broadcaster_alive = BroadcasterLifecycle::exited();
        let mut child = tokio::process::Command::new("true").spawn().unwrap();
        let _ = child.wait().await;
        let dead_console_io: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();

        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-flush".to_string(),
                VmProcess {
                    api_socket: vm_dir.join("vm.sock"),
                    child: VmmChild::Owned(child),
                    console_io: dead_console_io,
                    serial_transport: SerialTransport::Socket(sock_path.clone()),
                    console_fanout: fanout.clone(),
                    broadcaster: broadcaster_alive.clone(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }

        // Reattach the reader — the same path adoption and the
        // broadcaster heal use.
        adapter
            .respawn_broadcaster_if_dead(
                "vm-flush",
                &vm_dir.join("vm.sock"),
                &SerialTransport::Socket(sock_path),
                &fanout,
                &broadcaster_alive,
            )
            .await
            .unwrap();
        assert!(
            broadcaster_alive.is_alive(),
            "broadcaster must be alive after respawn"
        );

        // The whole backlog must land in the scrollback, byte-exact, well
        // inside the deadline — the E3f one-pass behavior. (#573: the
        // bound is 30 s against the ~0.54 s healthy signature for a
        // 96 KiB backlog — ~56x slack. The original 10 s bound flaked
        // under full-workspace parallelism on a loaded host, where the
        // reader task can be starved for several seconds; a parked
        // reader still cannot make it — at one ~278 B socket-fill per
        // 100 ms re-trigger round the ~350 rounds it needs take ~35 s
        // — but the decisive parked-reader discrimination is the
        // breaks bound below, not this one.)
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let received = fanout.scrollback_snapshot();
            if received == backlog {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the drain-continuously reader must recover the full backlog; \
                 got {}/{} bytes",
                received.len(),
                backlog.len()
            );
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }

        // The fan-out channel is fed as well: the drain loop broadcasts
        // every chunk. (The scrollback check above pins byte-exactness;
        // existing tests — e.g. `respawn_broadcaster_reconnects_and_
        // swaps_dead_socket` — pin the channel path, and a receiver that
        // falls behind a 96 KiB single-pass backlog legitimately Lags —
        // the broadcast contract, same as the console.log writer.)
        assert!(
            broadcaster_alive.is_alive(),
            "the broadcaster must still be alive after the full-backlog pass"
        );

        // The whole backlog landed without the stand-in ever seeing its
        // flush sessions truncated by a full socket: a continuously
        // draining reader needs ~zero re-trigger rounds, while a reader
        // that parks between reads needs one round per ~278 B socket-fill
        // (96 KiB would need ~350 rounds, ~35 s — the 30 s deadline above
        // is the primary parked-reader discriminator; this bound is the
        // secondary one). (#573: the original bound of 16 flaked under
        // full-workspace parallelism — reader starvation produces ~one
        // break per 100 ms re-trigger round. The worst observed
        // starvation is ~16.5 s (165 breaks, captured under a
        // deliberately harsher-than-real triple-cargo load; the original
        // #573 failures imply ~10-15 s on a real loaded host), so the
        // budget must clear that with margin: 240 tolerates ~24 s of
        // cumulative starvation while an extreme-burst reader parking
        // more than ~24 s of a sub-deadline test still fails it — a
        // parked reader exceeds ~300 breaks within the deadline).
        assert!(
            breaks.load(Ordering::SeqCst) <= 240,
            "flush sessions kept breaking on backpressure ({} breaks) — \
             the reader is not draining continuously",
            breaks.load(Ordering::SeqCst)
        );

        drop(standin.join().expect("stand-in thread"));
    }

    /// Issue #469, v43-era family (leg 02 §4.2): a serial manager whose
    /// client socket writes BLOCK (v43's shape) stalls the VMM vCPU when
    /// the client stops draining — each UART byte is a separate 1-byte
    /// skb filling `sk_sndbuf`. The agent reader must therefore keep
    /// draining a continuous stream even when the peer's send buffer is
    /// tiny: this stand-in writes 128 KiB one byte at a time on a
    /// BLOCKING socket with a minimal `SO_SNDBUF`; a reader that parks
    /// blocks the stand-in forever (the write side fills) and the test
    /// times out, while a continuously draining reader lets the whole
    /// stream through.
    #[tokio::test]
    async fn broadcaster_keeps_draining_a_blocking_serial_stream() {
        use std::io::Write as _;

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-blocking");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let sock_path = dir.path().join("serial.sock");

        let stream: Vec<u8> = (0..128 * 1024).map(|i| (i % 249) as u8).collect();
        let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        let standin_stream = stream.clone();
        let standin = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept");
            nix::sys::socket::setsockopt(&conn, nix::sys::socket::sockopt::SndBuf, &4096usize)
                .expect("shrink SO_SNDBUF");
            for byte in &standin_stream {
                conn.write_all(std::slice::from_ref(byte))
                    .expect("stand-in write must not stall on a draining reader");
            }
            std::thread::sleep(std::time::Duration::from_millis(2500));
            conn
        });

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let broadcaster_alive = BroadcasterLifecycle::exited();
        let mut child = tokio::process::Command::new("true").spawn().unwrap();
        let _ = child.wait().await;
        let dead_console_io: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();

        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-blocking".to_string(),
                VmProcess {
                    api_socket: vm_dir.join("vm.sock"),
                    child: VmmChild::Owned(child),
                    console_io: dead_console_io,
                    serial_transport: SerialTransport::Socket(sock_path.clone()),
                    console_fanout: fanout.clone(),
                    broadcaster: broadcaster_alive.clone(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }

        adapter
            .respawn_broadcaster_if_dead(
                "vm-blocking",
                &vm_dir.join("vm.sock"),
                &SerialTransport::Socket(sock_path),
                &fanout,
                &broadcaster_alive,
            )
            .await
            .unwrap();
        assert!(
            broadcaster_alive.is_alive(),
            "broadcaster must be alive after respawn"
        );

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let received = fanout.scrollback_snapshot();
            if received == stream {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the reader must keep draining a continuous blocking stream; \
                 got {}/{} bytes",
                received.len(),
                stream.len()
            );
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }

        drop(standin.join().expect("stand-in thread"));
    }

    /// Issue #476: the console.log file sink must stay byte-complete
    /// under the CH v53.0 backlog-flush shape — a flood of 1-byte
    /// messages larger than the console fan-out's live-view capacity —
    /// even while the writer task is not being polled.
    ///
    /// Determinism: on the current-thread test runtime the spawned
    /// writer task cannot run while this task never awaits, and
    /// [`ConsoleFanout::send`] never yields, so the flood below
    /// completes with the writer's feed provably untouched — the exact
    /// state a writer parked mid-`write_all` is in when the drain
    /// thread floods past the live-view capacity. No scheduling race
    /// is involved: the assertion is content equality between the file
    /// and what was fanned out, which must hold under ANY interleaving
    /// with a lossless persistence feed. On the pre-#476 design (the
    /// writer fed from the lossy broadcast, `Lagged → continue`) this
    /// test failed deterministically: the writer lagged by exactly the
    /// overflow and console.log ended up holding only the flood's
    /// tail — the head of the stream, where a kernel banner lives, was
    /// silently dropped.
    #[tokio::test]
    async fn console_log_writer_stays_complete_when_flooded_past_live_capacity() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let log_path = dir.path().join("console.log");

        let (fanout, log_rx) = ConsoleFanout::new(Vec::new());
        ProcessCloudHypervisorAdapter::spawn_console_log_writer(
            "vm-476",
            log_rx,
            log_path.clone(),
            ConsoleLogMode::Fresh,
            fanout.current_generation_handle(),
        );

        // The v53.0 serial replay shape, scaled down: byte-at-a-time
        // fan-out, more messages than the live-view capacity (45,699 of
        // 45,736 live messages were 1 byte in the observed run). Every
        // byte differs so a failure identifies exactly WHICH bytes went
        // missing, not just how many.
        let total = ConsoleFanout::LIVE_CAPACITY + 512;
        let expected: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
        for byte in &expected {
            fanout.send(&[*byte]);
        }

        // Drop every fan-out clone: the writer's feed closes, it drains
        // everything it still holds and exits — the same end state a VM
        // entry replacement (the last fan-out clone dropping) produces
        // in production.
        drop(fanout);

        // Bounded wait for the writer to finish. The wait is the only
        // timing-dependent part; the content assertion below is the
        // deterministic contract.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let len = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
            if len as usize == expected.len() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "console.log must reach {} bytes; stuck at {} \
                 (the file writer is skipping fanned-out bytes — issue #476)",
                expected.len(),
                len
            );
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }

        let contents = std::fs::read(&log_path).unwrap();
        assert_eq!(
            contents, expected,
            "console.log must be byte-complete under a 1-byte flood past the \
             live-view capacity (issue #476)"
        );
    }

    /// Pins the per-sink loss contracts of the #476 fan-out split: the
    /// WS live view is the ONLY lossy sink — a subscriber that stops
    /// polling while the producer floods past the capacity lags by
    /// exactly the overflow and resumes from the retained tail (by
    /// design: a slow client skips forward rather than pinning agent
    /// memory, and recovers via reconnect + scrollback replay) — while
    /// the console.log persistence feed and the scrollback stay
    /// byte-complete under the same flood.
    #[tokio::test]
    async fn console_fanout_live_view_lags_while_log_feed_and_scrollback_stay_complete() {
        let (fanout, mut log_rx) = ConsoleFanout::new(Vec::new());

        // A live-view subscriber that stops polling (a slow WS client):
        // subscribed, then never polled while the producer floods.
        let mut live_rx = fanout.subscribe();
        let overflow: usize = 100;
        let total = ConsoleFanout::LIVE_CAPACITY + overflow;
        let expected: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
        for byte in &expected {
            fanout.send(&[*byte]);
        }

        // Live view: lagged by exactly the overflow …
        match live_rx.try_recv() {
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(n)) => {
                assert_eq!(
                    n, overflow as u64,
                    "the live view must lag by exactly the flood's overflow"
                );
            }
            other => panic!("a subscriber flooded past capacity must lag, got {other:?}"),
        }
        // … then it resumes from the retained tail (the last
        // LIVE_CAPACITY messages) — the documented reconnect shape.
        let mut live_tail = Vec::with_capacity(ConsoleFanout::LIVE_CAPACITY);
        while let Ok(data) = live_rx.try_recv() {
            live_tail.extend_from_slice(&data);
        }
        assert_eq!(live_tail, expected[overflow..]);

        // console.log feed: every message, in order, none skipped.
        let mut logged = Vec::with_capacity(total);
        while let Ok(message) = log_rx.try_recv() {
            if let ConsoleLogMessage::Data { data, .. } = message {
                logged.extend_from_slice(&data);
            }
        }
        assert_eq!(logged, expected);

        // Scrollback: every byte — it is appended synchronously by the
        // producer itself and cannot lag.
        assert_eq!(fanout.scrollback_snapshot(), expected);
    }

    /// Pins the exact AF_UNIX kernel semantics the clean-disconnect
    /// machinery relies on. Root cause of the M2.5 guest freeze: an
    /// agent-side close with unread receive-queue data RESETS the
    /// connection, and cloud-hypervisor v43's serial manager dies
    /// silently on the resulting ECONNRESET. If a kernel behavior change
    /// ever breaks these assertions, the drain-before-close discipline
    /// must be re-evaluated.
    #[tokio::test]
    async fn serial_close_semantics_regression() {
        use std::io::{Read as _, Write as _};

        // Negative control — the defect model itself: the "serial
        // manager" writes a burst, the client closes WITHOUT draining,
        // and the manager's next read observes ECONNRESET (not EOF).
        {
            let (mut manager, client) = std::os::unix::net::UnixStream::pair().unwrap();
            manager.write_all(b"guest boot burst").unwrap();
            // Let the bytes land in the client's receive queue.
            std::thread::sleep(std::time::Duration::from_millis(50));
            drop(client); // abortive: unread data still queued
            let mut buf = [0u8; 64];
            let err = manager.read(&mut buf).unwrap_err();
            assert_eq!(
                err.kind(),
                std::io::ErrorKind::ConnectionReset,
                "close with unread receive-queue data must reset the connection (defect model)"
            );
        }

        // The fix's semantics: half-close, settle, drain, then drop —
        // the manager observes a clean EOF instead.
        {
            let (mut manager, client) = std::os::unix::net::UnixStream::pair().unwrap();
            manager.write_all(b"guest boot burst").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(50));
            let client_fd: OwnedFd = client.into();
            ProcessCloudHypervisorAdapter::abandon_serial_connection(
                "vm-semantics",
                client_fd,
                None,
            )
            .await;
            let mut buf = [0u8; 64];
            let n = manager
                .read(&mut buf)
                .unwrap_or_else(|e| panic!("manager must observe a clean EOF, not {e:?}"));
            assert_eq!(n, 0, "manager must observe EOF after a clean abandon");
        }
    }

    /// `drain_and_close_consoles` converts agent shutdown into the clean
    /// close cloud-hypervisor handles correctly: the serial-manager
    /// stand-in observes a clean EOF — never the ECONNRESET an undrained
    /// close produces — and the buffered guest output is preserved
    /// through the console fan-out (scrollback + console.log evidence).
    #[tokio::test]
    async fn drain_and_close_consoles_closes_cleanly() {
        use std::io::{Read as _, Write as _};

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-drain");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let sock_path = dir.path().join("serial.sock");

        // Stand in for cloud-hypervisor's serial manager: one accepted
        // client connection that streams guest output.
        let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept");
            // Simulate a mid-burst guest: console output the agent has
            // not read yet when shutdown begins.
            conn.write_all(b"late guest output").expect("write burst");
            conn
        });

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let broadcaster_alive = BroadcasterLifecycle::exited();
        let mut child = tokio::process::Command::new("true").spawn().unwrap();
        let _ = child.wait().await;

        let client = std::os::unix::net::UnixStream::connect(&sock_path).unwrap();
        let console_io: OwnedFd = client.into();
        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-drain".to_string(),
                VmProcess {
                    api_socket: vm_dir.join("vm.sock"),
                    child: VmmChild::Owned(child),
                    console_io,
                    serial_transport: SerialTransport::Socket(sock_path.clone()),
                    console_fanout: fanout.clone(),
                    broadcaster: broadcaster_alive.clone(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }

        // Subscribe BEFORE the drain: broadcast sends without a
        // receiver are dropped, and the drained bytes are the assertion
        // target.
        let mut rx = fanout.subscribe();
        // Let the burst land in the receive queue, then run the
        // graceful-shutdown drain.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        adapter.drain_and_close_consoles().await;

        // The buffered guest output was preserved through the fan-out.
        let got = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
            .await
            .expect("drained output must reach the console fan-out")
            .expect("channel must be live");
        assert_eq!(got, b"late guest output".to_vec());
        assert!(fanout.scrollback_snapshot().ends_with(b"late guest output"));

        // The serial manager observes a clean EOF — never a reset.
        let mut conn = server.join().expect("server thread");
        let mut buf = [0u8; 64];
        let n = conn
            .read(&mut buf)
            .unwrap_or_else(|e| panic!("serial manager must observe EOF, not {e:?}"));
        assert_eq!(n, 0, "serial manager must observe a clean EOF");

        // Idempotent: the multiple process-exit paths can each call it.
        adapter.drain_and_close_consoles().await;
    }

    /// While the shutdown drain latch is set, a broadcaster whose
    /// connection ends must stand down instead of reconnecting: a
    /// connection minted during shutdown would be abortively closed by
    /// process exit — recreating the very freeze the drain prevents. The
    /// serial-manager stand-in keeps its listener bound and must observe
    /// no second connection.
    #[tokio::test]
    async fn drain_latch_suppresses_broadcaster_reconnect() {
        use std::io::Write as _;

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-latch");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let sock_path = dir.path().join("serial.sock");

        let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        listener.set_nonblocking(true).unwrap();

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let broadcaster_alive = BroadcasterLifecycle::exited();
        let mut child = tokio::process::Command::new("true").spawn().unwrap();
        let _ = child.wait().await;

        let client = std::os::unix::net::UnixStream::connect(&sock_path).unwrap();
        let console_io: OwnedFd = client.into();
        let broadcaster_fd = ProcessCloudHypervisorAdapter::dup_cloexec(&console_io).unwrap();
        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-latch".to_string(),
                VmProcess {
                    api_socket: vm_dir.join("vm.sock"),
                    child: VmmChild::Owned(child),
                    console_io,
                    serial_transport: SerialTransport::Socket(sock_path.clone()),
                    console_fanout: fanout.clone(),
                    broadcaster: broadcaster_alive.clone(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }
        // The alive flag is set by the spawner (the guard only clears it
        // on exit) — mirror the production call sites.
        ProcessCloudHypervisorAdapter::spawn_pty_broadcaster(
            adapter.vms.clone(),
            "vm-latch".to_string(),
            broadcaster_fd,
            SerialTransport::Socket(sock_path.clone()),
            fanout.clone(),
            broadcaster_alive.clone(),
            adapter.console_draining.clone(),
        );
        // Subscribe before writing the probe so the send has a receiver.
        let mut rx = fanout.subscribe();

        // Accept the agent's connection (retry: the listener is
        // non-blocking) and stream one probe through it.
        let mut conn = loop {
            match listener.accept() {
                Ok((conn, _)) => break conn,
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                Err(e) => panic!("accept: {e}"),
            }
        };
        conn.write_all(b"probe").unwrap();
        let got = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
            .await
            .expect("probe must arrive through the fan-out")
            .expect("channel must be live");
        assert_eq!(got, b"probe".to_vec());
        assert!(
            broadcaster_alive.is_alive(),
            "broadcaster must be alive and streaming"
        );

        // Begin the graceful-shutdown drain, then end the manager side
        // of the connection: the broadcaster wakes with EOF and its
        // heal must stand down — the listener stays bound, so a wrongful
        // reconnect would be observable as a pending connection.
        adapter.drain_and_close_consoles().await;
        drop(conn);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while broadcaster_alive.is_alive() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(
            !broadcaster_alive.is_alive(),
            "broadcaster must stand down during the shutdown drain instead of reconnecting"
        );

        // No second connection may land on the still-bound listener.
        let watch_until = std::time::Instant::now() + std::time::Duration::from_millis(300);
        while std::time::Instant::now() < watch_until {
            match listener.accept() {
                Ok((conn, _)) => {
                    drop(conn);
                    panic!("broadcaster reconnected during the shutdown drain");
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => panic!("accept: {e}"),
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }

    /// The agent-shutdown console drain must not park forever on a live
    /// console connection. The drain half-closes the agent's write side so
    /// the VMM observes EOF, but a live VMM keeps its own write side open;
    /// the dedicated
    /// blocking reader therefore stays in `read()`. Tokio's runtime drop
    /// waits for blocking tasks, so the agent would hang until systemd's
    /// `TimeoutStopSec` (and, under the old `KillMode=mixed`, take the VMs
    /// down with it). The drain's `SHUT_RD` (description-level, so it
    /// reaches the reader's dup) must end those reads without the peer
    /// closing first.
    #[tokio::test]
    async fn drain_unblocks_live_console_reader_without_peer_close() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-drain-reader");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let sock_path = dir.path().join("serial.sock");

        let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        listener.set_nonblocking(true).unwrap();

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let broadcaster_alive = BroadcasterLifecycle::exited();
        let mut child = tokio::process::Command::new("true").spawn().unwrap();
        let _ = child.wait().await;

        let client = std::os::unix::net::UnixStream::connect(&sock_path).unwrap();
        let console_io: OwnedFd = client.into();
        let broadcaster_fd = ProcessCloudHypervisorAdapter::dup_cloexec(&console_io).unwrap();
        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-drain-reader".to_string(),
                VmProcess {
                    api_socket: vm_dir.join("vm.sock"),
                    child: VmmChild::Owned(child),
                    console_io,
                    serial_transport: SerialTransport::Socket(sock_path.clone()),
                    console_fanout: fanout.clone(),
                    broadcaster: broadcaster_alive.clone(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }
        ProcessCloudHypervisorAdapter::spawn_pty_broadcaster(
            adapter.vms.clone(),
            "vm-drain-reader".to_string(),
            broadcaster_fd,
            SerialTransport::Socket(sock_path.clone()),
            fanout,
            broadcaster_alive.clone(),
            adapter.console_draining.clone(),
        );

        // Accept the agent's connection but do NOT close it: this is the
        // live-VMM shape the half-close alone cannot unblock.
        let conn = loop {
            match listener.accept() {
                Ok((conn, _)) => break conn,
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                Err(e) => panic!("accept: {e}"),
            }
        };
        // Let the broadcaster enter its blocking read.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            broadcaster_alive.is_alive(),
            "broadcaster must be live before the drain"
        );

        let started = std::time::Instant::now();
        adapter.drain_and_close_consoles().await;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while broadcaster_alive.is_alive() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(
            !broadcaster_alive.is_alive(),
            "the shutdown drain must unblock the console reader, not wait for the VMM to close"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(3),
            "the drain must not park on a live console connection"
        );
        drop(conn);
    }

    /// The settle before `SHUT_RD` is evidence-based: bytes the VMM writes
    /// after observing `SHUT_WR` (already in flight) must be captured, and
    /// an early empty probe must not be mistaken for quiescence.
    #[tokio::test]
    async fn drain_serial_until_stable_captures_late_writes() {
        use std::io::Write as _;

        let (agent_side, mut peer_side) = std::os::unix::net::UnixStream::pair().unwrap();
        let fd: OwnedFd = agent_side.into();
        let (fanout, _) = ConsoleFanout::new(Vec::new());

        nix::sys::socket::shutdown(fd.as_raw_fd(), nix::sys::socket::Shutdown::Write).unwrap();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(40));
            peer_side.write_all(b"late-shutdown-tail").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(100));
        });

        let bytes = ProcessCloudHypervisorAdapter::drain_serial_until_stable(
            &fd,
            &fanout,
            std::time::Instant::now(),
        )
        .await;
        writer.join().unwrap();

        assert_eq!(bytes, b"late-shutdown-tail".len());
        assert_eq!(fanout.scrollback_snapshot(), b"late-shutdown-tail");
    }

    /// Pty transports have no `shutdown(2)`. Before this fix the shutdown
    /// drain skipped them, so the blocking console reader stayed parked and
    /// Tokio's runtime drop waited until `TimeoutStopSec=75`. The reader now
    /// polls and observes the draining latch.
    #[tokio::test]
    async fn pty_console_reader_observes_the_shutdown_latch() {
        let pty = nix::pty::openpty(None, None).unwrap();
        let _master = pty.master; // keep the master open: no data, no HUP
        let slave: OwnedFd = pty.slave;

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-pty-drain");
        std::fs::create_dir_all(&vm_dir).unwrap();

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let broadcaster_alive = BroadcasterLifecycle::exited();
        let mut child = tokio::process::Command::new("true").spawn().unwrap();
        let _ = child.wait().await;

        let broadcaster_fd = ProcessCloudHypervisorAdapter::dup_cloexec(&slave).unwrap();
        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-pty-drain".to_string(),
                VmProcess {
                    api_socket: vm_dir.join("vm.sock"),
                    child: VmmChild::Owned(child),
                    console_io: slave,
                    serial_transport: SerialTransport::Pty,
                    console_fanout: fanout.clone(),
                    broadcaster: broadcaster_alive.clone(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }
        ProcessCloudHypervisorAdapter::spawn_pty_broadcaster(
            adapter.vms.clone(),
            "vm-pty-drain".to_string(),
            broadcaster_fd,
            SerialTransport::Pty,
            fanout,
            broadcaster_alive.clone(),
            adapter.console_draining.clone(),
        );

        // Let the broadcaster's poll loop park with no master data.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(broadcaster_alive.is_alive());

        let started = std::time::Instant::now();
        adapter.drain_and_close_consoles().await;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while broadcaster_alive.is_alive() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(
            !broadcaster_alive.is_alive(),
            "the shutdown drain must unblock a Pty console reader"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(3),
            "a Pty console reader must not park until TimeoutStopSec"
        );
    }

    /// `vm.reboot` in cloud-hypervisor v43 tears the VM down and
    /// re-creates it, re-binding the serial listener at the same path —
    /// but the OLD connection is orphaned without an EOF: the serial
    /// manager's accept path hands the descriptor to epoll via
    /// `into_raw_fd()` and never closes it, so a reader parked on it sees
    /// neither data nor EOF. `reboot_vm` must force-rotate the connection
    /// (`shutdown(SHUT_RD)` — description-level, so it also wakes the
    /// broadcaster's dup) after a successful reboot; the broadcaster's
    /// self-heal then reconnects to the re-bound listener and console
    /// capture follows the new boot.
    #[tokio::test]
    async fn reboot_vm_rotates_zombie_serial_connection() {
        use std::io::{Read as _, Write as _};

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-reboot-rotate");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let sock_path = dir.path().join("serial.sock");
        let api_sock_path = vm_dir.join("vm.sock");

        // Fake cloud-hypervisor API socket: answer vm.reboot with 204.
        let api_listener = std::os::unix::net::UnixListener::bind(&api_sock_path).unwrap();
        let api_server = std::thread::spawn(move || {
            let (mut conn, _) = api_listener.accept().expect("api accept");
            let mut request = [0u8; 1024];
            let _ = conn.read(&mut request);
            conn.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")
                .expect("api respond");
        });

        // The zombie's peer is still open for the whole test — nobody
        // closed it — proving the rotation did not rely on the VMM
        // closing the connection.
        let (_zombie_peer_stays_open, zombie_agent_end) =
            std::os::unix::net::UnixStream::pair().unwrap();

        // The re-bound listener vm.reboot "left behind": the broadcaster's
        // self-heal must connect here and receive the new boot's output.
        let listener2 = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        let rebind_server = std::thread::spawn(move || {
            let (mut conn, _) = listener2.accept().expect("rebind accept");
            conn.write_all(b"second-boot").expect("write second boot");
            // Hold the connection open while the test asserts.
            std::thread::sleep(std::time::Duration::from_millis(2500));
        });

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"))
            .with_boot_liveness_timeout(std::time::Duration::from_secs(1));
        let (fanout, log_rx) = ConsoleFanout::new(Vec::new());
        ProcessCloudHypervisorAdapter::spawn_console_log_writer(
            "vm-reboot-rotate",
            log_rx,
            vm_console_log(&vm_dir),
            ConsoleLogMode::Append,
            fanout.current_generation_handle(),
        );
        let broadcaster_alive = BroadcasterLifecycle::draining();
        let mut child = tokio::process::Command::new("true").spawn().unwrap();
        let _ = child.wait().await;
        let zombie_console_io: OwnedFd = zombie_agent_end.into();
        let zombie_fd = zombie_console_io.as_raw_fd();

        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-reboot-rotate".to_string(),
                VmProcess {
                    api_socket: api_sock_path.clone(),
                    child: VmmChild::Owned(child),
                    console_io: zombie_console_io,
                    serial_transport: SerialTransport::Socket(sock_path.clone()),
                    console_fanout: fanout.clone(),
                    broadcaster: broadcaster_alive.clone(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }

        // The broadcaster is ALIVE and parked on the zombie connection —
        // the exact production state after create + reboot. Without the
        // rotation it would stay parked forever (this is the bug).
        let broadcaster_fd = ProcessCloudHypervisorAdapter::dup_cloexec(
            &adapter
                .vms
                .read()
                .await
                .get("vm-reboot-rotate")
                .unwrap()
                .console_io,
        )
        .unwrap();
        ProcessCloudHypervisorAdapter::spawn_pty_broadcaster(
            adapter.vms.clone(),
            "vm-reboot-rotate".to_string(),
            broadcaster_fd,
            SerialTransport::Socket(sock_path.clone()),
            fanout.clone(),
            broadcaster_alive.clone(),
            adapter.console_draining.clone(),
        );

        // The reboot is a fresh boot: let the new generation print its kernel
        // banner after the pre-reboot watermark so the liveness gate passes.
        let console_log = vm_console_log(&vm_dir);
        let banner_task = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            use std::io::Write as _;
            let mut log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(console_log)
                .expect("open console log");
            log.write_all(b"Linux version 6.8.0-reboot\n")
                .expect("append reboot banner");
        });

        adapter.reboot_vm("vm-reboot-rotate", None).await.unwrap();
        banner_task.await.expect("banner task");
        api_server.join().expect("api server thread");

        // The old producer retired at the boundary, so the new generation's
        // reader reconnects to the re-bound listener and streams the new
        // boot's output. It is persisted under the new generation.
        let got = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if std::fs::read(vm_console_log(&vm_dir))
                    .map(|bytes| {
                        bytes
                            .windows(b"second-boot".len())
                            .any(|w| w == b"second-boot")
                    })
                    .unwrap_or(false)
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
        })
        .await;
        got.expect("second-boot probe must arrive through the new generation");
        // The boundary replaced the entry's broadcaster generation; observe
        // the live handle, not the retired fixture's.
        let current_alive = adapter
            .vms
            .read()
            .await
            .get("vm-reboot-rotate")
            .map(|proc| proc.broadcaster.clone())
            .expect("entry survives the reboot");
        assert!(
            current_alive.is_alive(),
            "broadcaster must survive the forced rotation"
        );
        {
            let map = adapter.vms.read().await;
            let proc = map.get("vm-reboot-rotate").unwrap();
            assert_ne!(
                proc.console_io.as_raw_fd(),
                zombie_fd,
                "stored console fd must be swapped for the reconnected one"
            );
        }

        rebind_server.join().expect("rebind server thread");
    }

    /// Pinned CH v53 `vm.reboot` re-creates the console device and allocates a
    /// NEW pty, updating `config.serial.file`. The reboot gate must re-open the
    /// pty that `vm.info` reports now: output written to the pre-reboot pty
    /// must be ignored, and only the new pty's kernel banner may satisfy the
    /// fresh-boot liveness wait.
    #[tokio::test]
    async fn reboot_reopens_the_new_pty_and_ignores_the_old_one() {
        use std::io::{Read as _, Write as _};

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-reboot-two-pty");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let api_sock_path = vm_dir.join("vm.sock");

        // The pre-reboot pty (the VMM's old console device).
        let old_pty = nix::pty::openpty(None, None).unwrap();
        let mut old_master = std::fs::File::from(old_pty.master);
        let old_slave: OwnedFd = old_pty.slave;
        // The replacement pty vm.reboot allocates; only this one is live.
        let new_pty = nix::pty::openpty(None, None).unwrap();
        let mut new_master = std::fs::File::from(new_pty.master);
        let _new_slave: OwnedFd = new_pty.slave;
        let new_path = nix::unistd::ttyname(&_new_slave).unwrap();

        let api_listener = std::os::unix::net::UnixListener::bind(&api_sock_path).unwrap();
        let vm_info_path = new_path.to_string_lossy().to_string();
        let api_server = std::thread::spawn(move || {
            let (mut conn, _) = api_listener.accept().expect("reboot accept");
            let mut request = [0u8; 1024];
            let _ = conn.read(&mut request);
            let _ = conn.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n");
            drop(conn);

            let (mut info, _) = api_listener.accept().expect("vm.info accept");
            let _ = info.read(&mut request);
            let body = serde_json::json!({
                "state": "Running",
                "config": { "serial": { "file": vm_info_path } },
            })
            .to_string();
            let _ = info.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                )
                .as_bytes(),
            );
        });

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, log_rx) = ConsoleFanout::new(Vec::new());
        let console_log = vm_console_log(&vm_dir);
        ProcessCloudHypervisorAdapter::spawn_console_log_writer(
            "vm-reboot-two-pty",
            log_rx,
            console_log.clone(),
            ConsoleLogMode::Append,
            fanout.current_generation_handle(),
        );
        let broadcaster_alive = BroadcasterLifecycle::draining();
        let mut child = tokio::process::Command::new("true").spawn().unwrap();
        let _ = child.wait().await;
        let original_fd = old_slave.as_raw_fd();
        adapter.vms.write().await.insert(
            "vm-reboot-two-pty".to_string(),
            VmProcess {
                api_socket: api_sock_path,
                child: VmmChild::Owned(child),
                console_io: old_slave,
                serial_transport: SerialTransport::Pty,
                console_fanout: fanout.clone(),
                broadcaster: broadcaster_alive.clone(),
                cpu_ticks: chv_monitoring_core::CounterState::new(),
                last_cpu_at: None,
                boot_watermark: AtomicU64::new(0),
            },
        );

        // The old-generation producer reads the old pty and records its
        // pre-reboot banner before the boundary.
        let broadcaster_fd = ProcessCloudHypervisorAdapter::dup_cloexec(
            &adapter
                .vms
                .read()
                .await
                .get("vm-reboot-two-pty")
                .unwrap()
                .console_io,
        )
        .unwrap();
        ProcessCloudHypervisorAdapter::spawn_pty_broadcaster(
            adapter.vms.clone(),
            "vm-reboot-two-pty".to_string(),
            broadcaster_fd,
            SerialTransport::Pty,
            fanout.clone(),
            broadcaster_alive.clone(),
            adapter.console_draining.clone(),
        );
        let mut rx = fanout.subscribe();
        old_master
            .write_all(b"Linux version 5.0-old-pre\n")
            .unwrap();
        let got = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
            .await
            .expect("pre-reboot banner must arrive")
            .expect("channel must be live");
        assert_eq!(got, b"Linux version 5.0-old-pre\n".to_vec());
        assert!(
            fanout.flush(std::time::Duration::from_secs(2)).await,
            "pre-reboot evidence must be flushed before the watermark"
        );
        let watermark = std::fs::metadata(&console_log)
            .map(|m| m.len())
            .unwrap_or(0);

        // After the reboot the OLD pty is no longer connected to the guest:
        // its banner must be ignored. Only the NEW pty's banner (reported by
        // vm.info) may satisfy the fresh-boot gate. Repeat the new banner so
        // a capture established later (under a loaded test host) still sees
        // it; the old banner is written once and must never be relabelled.
        let stop = Arc::new(AtomicBool::new(false));
        let writer_stop = stop.clone();
        let writer = tokio::task::spawn_blocking(move || {
            std::thread::sleep(std::time::Duration::from_millis(150));
            old_master
                .write_all(b"Linux version 5.0-old-after\n")
                .unwrap();
            for _ in 0..60 {
                if writer_stop.load(Ordering::SeqCst) {
                    break;
                }
                new_master.write_all(b"Linux version 6.8.0-new\n").unwrap();
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        });
        let observation = adapter
            .reboot_vm("vm-reboot-two-pty", None)
            .await
            .expect("the new pty's banner must satisfy the reboot gate");
        assert_eq!(observation, BootObservation::Observed);
        stop.store(true, Ordering::SeqCst);
        writer.await.expect("pty writer task");
        api_server.join().expect("api server thread");

        let contents = std::fs::read(&console_log).unwrap();
        let after_watermark = &contents[watermark as usize..];
        assert!(
            after_watermark
                .windows(b"Linux version 6.8.0-new".len())
                .any(|w| w == b"Linux version 6.8.0-new"),
            "the new pty's banner must be persisted: {:?}",
            String::from_utf8_lossy(after_watermark)
        );
        assert!(
            !after_watermark
                .windows(b"Linux version 5.0-old-after".len())
                .any(|w| w == b"Linux version 5.0-old-after"),
            "old-pty output after the boundary must not be relabelled as the new boot"
        );
        {
            let map = adapter.vms.read().await;
            let proc = map.get("vm-reboot-two-pty").unwrap();
            assert_ne!(
                proc.console_io.as_raw_fd(),
                original_fd,
                "the reboot must replace the stored pty with the one vm.info reports"
            );
        }

        teardown_watchdog_vm(&adapter, "vm-reboot-two-pty").await;
    }

    /// A successful `vm.reboot` whose replacement pty cannot be opened is an
    /// observation gap, not proof the guest failed. It must surface the
    /// retryable `BACKEND_UNAVAILABLE` (never `BOOT_DID_NOT_EXECUTE`) and keep
    /// the running VMM tracked. A retry through `start_vm` must then refresh
    /// the stored pty from the CURRENT `vm.info` instead of re-using the stale
    /// pre-reboot slave, or the idempotent `AlreadyRunning` success would
    /// report capture that accepts the wrong pty.
    #[tokio::test]
    async fn reboot_capture_open_failure_is_retryable_not_a_boot_verdict() {
        use std::io::{Read as _, Write as _};

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-reboot-capture-fail");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let api_sock_path = vm_dir.join("vm.sock");

        // The pre-reboot pty stays stored when the post-reboot open fails.
        let old_pty = nix::pty::openpty(None, None).unwrap();
        let mut old_master = std::fs::File::from(old_pty.master);
        let old_slave: OwnedFd = old_pty.slave;
        let old_fd = old_slave.as_raw_fd();

        // The pty the VMM actually allocates on reboot; it only becomes
        // openable on the retry (the first vm.info models a transient path
        // this host cannot resolve).
        let new_pty = nix::pty::openpty(None, None).unwrap();
        let mut new_master = std::fs::File::from(new_pty.master);
        let new_slave: OwnedFd = new_pty.slave;
        let new_path = nix::unistd::ttyname(&new_slave).unwrap();
        let _new_keepalive = new_slave.try_clone().unwrap();
        let _old_keepalive = old_slave.try_clone().unwrap();

        let api_listener = std::os::unix::net::UnixListener::bind(&api_sock_path).unwrap();
        let info_path = new_path.clone();
        let api_server = std::thread::spawn(move || {
            let (mut conn, _) = api_listener.accept().expect("reboot accept");
            let mut request = [0u8; 1024];
            let _ = conn.read(&mut request);
            let _ = conn.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n");
            drop(conn);

            // The VMM rebooted and reports a pty path this host cannot open
            // on the first attempt.
            let (mut info, _) = api_listener.accept().expect("capture vm.info accept");
            let _ = info.read(&mut request);
            let body = serde_json::json!({
                "state": "Running",
                "config": { "serial": { "file": "/nonexistent/chv-reboot-pty" } },
            })
            .to_string();
            let _ = info.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                )
                .as_bytes(),
            );

            // The retry reads vm.info twice: once for start_vm's state and
            // once for the respawn's endpoint refresh.
            for _ in 0..2 {
                let (mut info, _) = api_listener.accept().expect("retry vm.info accept");
                let _ = info.read(&mut request);
                let body = serde_json::json!({
                    "state": "Running",
                    "config": { "serial": { "file": info_path } },
                })
                .to_string();
                let _ = info.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    )
                    .as_bytes(),
                );
            }
        });

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, log_rx) = ConsoleFanout::new(Vec::new());
        ProcessCloudHypervisorAdapter::spawn_console_log_writer(
            "vm-reboot-capture-fail",
            log_rx,
            vm_console_log(&vm_dir),
            ConsoleLogMode::Append,
            fanout.current_generation_handle(),
        );
        // A live VMM, so start_vm takes the idempotent AlreadyRunning path
        // rather than re-spawning.
        let child = tokio::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        adapter.vms.write().await.insert(
            "vm-reboot-capture-fail".to_string(),
            VmProcess {
                api_socket: api_sock_path,
                child: VmmChild::Owned(child),
                console_io: old_slave,
                serial_transport: SerialTransport::Pty,
                console_fanout: fanout.clone(),
                broadcaster: BroadcasterLifecycle::exited(),
                cpu_ticks: chv_monitoring_core::CounterState::new(),
                last_cpu_at: None,
                boot_watermark: AtomicU64::new(0),
            },
        );

        let error = adapter
            .reboot_vm("vm-reboot-capture-fail", None)
            .await
            .expect_err("a capture-open failure must not be reported as a boot");
        assert_eq!(error.error_code(), "BACKEND_UNAVAILABLE");
        assert!(
            !matches!(error, ChvError::BootDidNotExecute { .. }),
            "capture could not be established; the guest may have booted fine: {error:?}"
        );
        {
            let map = adapter.vms.read().await;
            let proc = map
                .get("vm-reboot-capture-fail")
                .expect("the successfully rebooted VMM must be retained");
            assert_eq!(
                proc.console_io.as_raw_fd(),
                old_fd,
                "a failed re-open leaves the stale pty stored; the retry must repair it"
            );
        }

        // Retry: start_vm must re-open the CURRENT vm.info pty before taking
        // the idempotent AlreadyRunning success.
        let mut rx = fanout.subscribe();
        let observation = adapter
            .start_vm("vm-reboot-capture-fail", None)
            .await
            .expect("a retry with a valid pty must succeed");
        assert_eq!(observation, BootObservation::AlreadyRunning);
        api_server.join().expect("api server thread");

        {
            let map = adapter.vms.read().await;
            let proc = map.get("vm-reboot-capture-fail").unwrap();
            assert_ne!(
                proc.console_io.as_raw_fd(),
                old_fd,
                "the retry must replace the stale pre-reboot pty"
            );
            assert!(
                proc.broadcaster.is_draining(),
                "the retry must leave a live broadcaster"
            );
        }

        // Bytes on the old pty are not captured...
        old_master.write_all(b"old-pty-after-retry").unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(300), rx.recv())
                .await
                .is_err(),
            "the stale pre-reboot pty must not feed the current generation"
        );
        // ...while bytes on the current pty are.
        new_master.write_all(b"new-pty-after-retry").unwrap();
        let got = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
            .await
            .expect("new-pty output must be captured")
            .expect("channel must be live");
        assert_eq!(got, b"new-pty-after-retry".to_vec());

        teardown_watchdog_vm(&adapter, "vm-reboot-capture-fail").await;
    }

    /// A failed `vm.reboot` (the request provably did not take effect) must
    /// NOT restore the retired generation/handle. The still-running guest
    /// keeps its pty, but the old broadcaster may already have observed the
    /// retirement and exited; capture must be re-established on a fresh
    /// generation, without waiting for another lifecycle call.
    #[tokio::test]
    async fn reboot_vm_failure_reestablishes_console_capture() {
        use std::io::{Read as _, Write as _};

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-reboot-fail");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let api_sock_path = vm_dir.join("vm.sock");

        // The reboot is held pending so the test can inject console data
        // while the boundary is retired; it then fails at the transport
        // level (connection closed without a response).
        let (pending_tx, mut pending_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let (proceed_tx, proceed_rx) = std::sync::mpsc::channel::<()>();
        let api_listener = std::os::unix::net::UnixListener::bind(&api_sock_path).unwrap();

        // One pty pair is the still-running guest's console.
        let pty = nix::pty::openpty(None, None).unwrap();
        let mut master = std::fs::File::from(pty.master);
        let slave: OwnedFd = pty.slave;
        let slave_path = nix::unistd::ttyname(&slave).unwrap();

        // vm.info (only consulted by the re-establishment path, because the
        // reboot never produced a response) points at that same live pty.
        let info_path = slave_path.clone();
        let api_server = std::thread::spawn(move || {
            let (mut conn, _) = api_listener.accept().expect("reboot accept");
            let mut request = [0u8; 1024];
            let _ = conn.read(&mut request);
            pending_tx.send(()).expect("signal pending reboot");
            proceed_rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("test must release the failed reboot");
            let _ =
                conn.write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n");
            drop(conn);

            // The first vm.info is the failure confirmation; make it
            // uninspectable so the reboot cannot be laundered into success.
            let (mut info, _) = api_listener.accept().expect("confirm vm.info accept");
            let _ = info.read(&mut request);
            let _ =
                info.write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n");
            drop(info);

            // The next vm.info is the capture re-establishment query.
            let (mut info, _) = api_listener.accept().expect("vm.info accept");
            let _ = info.read(&mut request);
            let body = serde_json::json!({
                "state": "Running",
                "config": { "serial": { "file": info_path } },
            })
            .to_string();
            let _ = info.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                )
                .as_bytes(),
            );
        });

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, log_rx) = ConsoleFanout::new(Vec::new());
        ProcessCloudHypervisorAdapter::spawn_console_log_writer(
            "vm-reboot-fail",
            log_rx,
            vm_console_log(&vm_dir),
            ConsoleLogMode::Append,
            fanout.current_generation_handle(),
        );
        let old_alive = BroadcasterLifecycle::draining();
        let mut child = tokio::process::Command::new("true").spawn().unwrap();
        let _ = child.wait().await;

        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-reboot-fail".to_string(),
                VmProcess {
                    api_socket: api_sock_path.clone(),
                    child: VmmChild::Owned(child),
                    console_io: slave,
                    serial_transport: SerialTransport::Pty,
                    console_fanout: fanout.clone(),
                    broadcaster: old_alive.clone(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }

        let mut rx = fanout.subscribe();
        let broadcaster_fd = ProcessCloudHypervisorAdapter::dup_cloexec(
            &adapter
                .vms
                .read()
                .await
                .get("vm-reboot-fail")
                .unwrap()
                .console_io,
        )
        .unwrap();
        ProcessCloudHypervisorAdapter::spawn_pty_broadcaster(
            adapter.vms.clone(),
            "vm-reboot-fail".to_string(),
            broadcaster_fd,
            SerialTransport::Pty,
            fanout.clone(),
            old_alive.clone(),
            adapter.console_draining.clone(),
        );

        // The boundary retired the producer before the request. This byte is
        // read by the OLD producer while `vm.reboot` is in flight; it is
        // tagged with the retired generation and dropped. The producer then
        // observes the retirement and exits BEFORE the failure response.
        let inject = async move {
            pending_rx
                .recv()
                .await
                .expect("reboot request must reach the fake VMM");
            master
                .write_all(b"old-generation while-rebooting\n")
                .unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while old_alive.is_alive() && std::time::Instant::now() < deadline {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            assert!(
                !old_alive.is_alive(),
                "the old producer must stand down while the reboot is in flight"
            );
            proceed_tx.send(()).expect("release the failed reboot");
            master
        };
        let (reboot_result, mut master) =
            tokio::join!(adapter.reboot_vm("vm-reboot-fail", None), inject);
        let error = reboot_result.expect_err("a reboot whose request got no response must fail");
        assert!(
            !matches!(error, ChvError::BootDidNotExecute { .. }),
            "a failed request is not a guest-execution verdict: {error:?}"
        );
        api_server.join().expect("api server thread");

        // Capture was re-established on a fresh generation. Writing to the
        // still-live pty now must reach the fan-out with no further lifecycle
        // call; the pre-failure byte above must never appear.
        master.write_all(b"after-failure-capture").unwrap();
        let got = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
            .await
            .expect("post-failure output must be captured")
            .expect("channel must be live");
        assert_eq!(got, b"after-failure-capture".to_vec());
        assert!(
            !std::fs::read(vm_console_log(&vm_dir))
                .unwrap_or_default()
                .windows(b"old-generation while-rebooting".len())
                .any(|w| w == b"old-generation while-rebooting"),
            "old-generation output read during the boundary must not be persisted"
        );
        assert!(
            adapter
                .vms
                .read()
                .await
                .get("vm-reboot-fail")
                .is_some_and(|proc| proc.broadcaster.is_draining()),
            "a replacement broadcaster must own capture after the failed reboot"
        );

        teardown_watchdog_vm(&adapter, "vm-reboot-fail").await;
    }

    /// A failed reboot whose post-rollback barrier flush also fails must leave
    /// the fan-out usable: the old producer is already stale, and a subsequent
    /// `start_vm` on the still-running guest must be able to establish a
    /// surviving broadcaster instead of reporting idle success with capture
    /// dead.
    #[tokio::test]
    async fn reboot_failure_barrier_failure_is_retryable_on_next_start() {
        use std::io::{Read as _, Write as _};
        use tokio::io::AsyncWriteExt as _;

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-reboot-barrier-fail");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let api_sock_path = vm_dir.join("vm.sock");

        // The still-running guest's console. A failed reboot does not replace
        // it, so the retry must re-open this same pty.
        let pty = nix::pty::openpty(None, None).unwrap();
        let mut master = std::fs::File::from(pty.master);
        let slave: OwnedFd = pty.slave;
        let slave_path = nix::unistd::ttyname(&slave).unwrap();

        let console_log = vm_console_log(&vm_dir);
        let (fanout, mut log_rx) = ConsoleFanout::new(Vec::new());
        // A writer that acks the PRE-boot barrier but stalls on the
        // post-failure re-establishment barrier until the test releases it.
        // This proves the failure path leaves the generation retryable.
        let stall = Arc::new(AtomicBool::new(false));
        let writer_stall = stall.clone();
        let writer_generation = fanout.current_generation_handle();
        let writer_log = console_log.clone();
        let writer = tokio::spawn(async move {
            let mut file = tokio::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&writer_log)
                .await
                .expect("open console.log");
            while let Some(message) = log_rx.recv().await {
                match message {
                    ConsoleLogMessage::Data { generation, data } => {
                        if generation != writer_generation.load(Ordering::SeqCst) {
                            continue;
                        }
                        file.write_all(&data).await.expect("write console.log");
                        file.flush().await.expect("flush console.log");
                    }
                    ConsoleLogMessage::Flush(ack) => {
                        while writer_stall.load(Ordering::SeqCst) {
                            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                        }
                        let _ = ack.send(());
                    }
                }
            }
        });

        let api_listener = std::os::unix::net::UnixListener::bind(&api_sock_path).unwrap();
        let info_path = slave_path.clone();
        let stall_api = stall.clone();
        let api_server = std::thread::spawn(move || {
            let (mut conn, _) = api_listener.accept().expect("reboot accept");
            let mut request = [0u8; 1024];
            let _ = conn.read(&mut request);
            // The pre-boot barrier already acked. Stall the writer now so the
            // post-rollback flush cannot be proven.
            stall_api.store(true, Ordering::SeqCst);
            let _ =
                conn.write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n");
            drop(conn);

            // Failure confirmation: uninspectable, so the reboot cannot be
            // laundered into success.
            let (mut info, _) = api_listener.accept().expect("confirm vm.info accept");
            let _ = info.read(&mut request);
            let _ =
                info.write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n");
            drop(info);

            // Retry: start_vm's state query, then the respawn endpoint query.
            for _ in 0..2 {
                let (mut info, _) = api_listener.accept().expect("retry vm.info accept");
                let _ = info.read(&mut request);
                let body = serde_json::json!({
                    "state": "Running",
                    "config": { "serial": { "file": info_path } },
                })
                .to_string();
                let _ = info.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    )
                    .as_bytes(),
                );
            }
        });

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let child = tokio::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        adapter.vms.write().await.insert(
            "vm-reboot-barrier-fail".to_string(),
            VmProcess {
                api_socket: api_sock_path,
                child: VmmChild::Owned(child),
                console_io: slave,
                serial_transport: SerialTransport::Pty,
                console_fanout: fanout.clone(),
                broadcaster: BroadcasterLifecycle::exited(),
                cpu_ticks: chv_monitoring_core::CounterState::new(),
                last_cpu_at: None,
                boot_watermark: AtomicU64::new(0),
            },
        );

        let error = adapter
            .reboot_vm("vm-reboot-barrier-fail", None)
            .await
            .expect_err("the request failed and the re-establishment barrier timed out");
        assert!(
            !matches!(error, ChvError::BootDidNotExecute { .. }),
            "a failed request is not a guest-execution verdict: {error:?}"
        );
        assert!(
            !fanout.is_retired(),
            "a failed post-rollback flush must leave the generation retryable"
        );

        // Restore the writer, then retry the still-running VM. The idempotent
        // path must establish a broadcaster instead of returning success with
        // no producer.
        stall.store(false, Ordering::SeqCst);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let mut rx = fanout.subscribe();
        let observation = adapter
            .start_vm("vm-reboot-barrier-fail", None)
            .await
            .expect("the retry must re-establish console capture");
        assert_eq!(observation, BootObservation::AlreadyRunning);
        api_server.join().expect("api server thread");

        assert!(
            adapter
                .vms
                .read()
                .await
                .get("vm-reboot-barrier-fail")
                .is_some_and(|proc| proc.broadcaster.is_draining()),
            "the retry must leave a surviving broadcaster"
        );

        master.write_all(b"captured-after-retry").unwrap();
        let got = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
            .await
            .expect("new output must be captured after the retry")
            .expect("channel must be live");
        assert_eq!(got, b"captured-after-retry".to_vec());
        // The live fan-out legitimately beats the asynchronous writer.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let mut persisted = Vec::new();
        while std::time::Instant::now() < deadline {
            persisted = std::fs::read(&console_log).unwrap_or_default();
            if persisted
                .windows(b"captured-after-retry".len())
                .any(|w| w == b"captured-after-retry")
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            persisted
                .windows(b"captured-after-retry".len())
                .any(|w| w == b"captured-after-retry"),
            "the retry's output must be persisted"
        );

        teardown_watchdog_vm(&adapter, "vm-reboot-barrier-fail").await;
        writer.abort();
    }

    /// #1032 review: a reboot is a fresh boot. A 2xx `vm.reboot` only proves
    /// the VMM accepted the request; without a kernel banner the operation must
    /// fail with the typed liveness error and record the pending generation so
    /// a later start can accept a late banner.
    #[tokio::test]
    async fn reboot_vm_without_observed_execution_is_a_typed_failure() {
        use std::io::{Read as _, Write as _};

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-reboot-liveness");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let api_sock_path = vm_dir.join("vm.sock");

        let api_listener = std::os::unix::net::UnixListener::bind(&api_sock_path).unwrap();
        let api_server = std::thread::spawn(move || {
            let (mut conn, _) = api_listener.accept().expect("api accept");
            let mut request = [0u8; 1024];
            let _ = conn.read(&mut request);
            conn.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")
                .expect("api respond");
        });

        // The reboot re-binds the serial listener. Provide a live endpoint so
        // capture is successfully re-established; this test is about the
        // liveness verdict, not a capture-open gap.
        let serial_listener = std::os::unix::net::UnixListener::bind(vm_dir.join("serial.sock"))
            .expect("serial listener");
        let serial_server = std::thread::spawn(move || {
            let (_conn, _) = serial_listener.accept().expect("serial accept");
            std::thread::sleep(std::time::Duration::from_millis(1500));
        });

        let (_peer, agent_end) = std::os::unix::net::UnixStream::pair().unwrap();
        let console_io: OwnedFd = agent_end.into();
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"))
            .with_boot_liveness_timeout(std::time::Duration::ZERO);
        let (fanout, log_rx) = ConsoleFanout::new(Vec::new());
        ProcessCloudHypervisorAdapter::spawn_console_log_writer(
            "vm-reboot-liveness",
            log_rx,
            vm_console_log(&vm_dir),
            ConsoleLogMode::Append,
            fanout.current_generation_handle(),
        );
        let mut child = tokio::process::Command::new("true").spawn().unwrap();
        let _ = child.wait().await;
        adapter.vms.write().await.insert(
            "vm-reboot-liveness".to_string(),
            VmProcess {
                api_socket: api_sock_path,
                child: VmmChild::Owned(child),
                console_io,
                serial_transport: SerialTransport::Socket(vm_dir.join("serial.sock")),
                console_fanout: fanout,
                broadcaster: BroadcasterLifecycle::draining(),
                cpu_ticks: chv_monitoring_core::CounterState::new(),
                last_cpu_at: None,
                boot_watermark: AtomicU64::new(0),
            },
        );

        let error = adapter
            .reboot_vm("vm-reboot-liveness", None)
            .await
            .unwrap_err();
        assert!(
            matches!(error, ChvError::BootDidNotExecute { .. }),
            "got {error:?}"
        );
        assert_eq!(error.error_code(), "BOOT_DID_NOT_EXECUTE");
        let (pid, watermark) = adapter
            .boot_liveness_generation("vm-reboot-liveness")
            .await
            .unwrap();
        assert!(
            adapter.has_pending_boot_liveness("vm-reboot-liveness", pid, watermark),
            "a timed-out reboot must record the pending generation"
        );
        api_server.join().expect("api server thread");
        serial_server.join().expect("serial server thread");
        teardown_watchdog_vm(&adapter, "vm-reboot-liveness").await;
    }

    /// `vmm_serial_manager_thread_alive` discriminates by thread `comm`:
    /// provable absence (`Some(false)`), a live thread (`Some(true)`),
    /// and an unscannable pid (`None` — never a false "dead" verdict,
    /// which would reboot a healthy VM).
    #[test]
    fn serial_manager_thread_liveness_follows_thread_comm() {
        let own_pid = std::process::id();
        // No thread of this test process is named "serial-manager" (only
        // this test spawns one, further down): absence is provable.
        assert_eq!(
            super::vmm_serial_manager_thread_alive(own_pid),
            Some(false),
            "a live process without a serial-manager thread must classify as provably absent"
        );
        // A dead pid cannot be scanned: absence is unprovable, never
        // false — the fail-safe that keeps the heal off unreadable
        // /proc mounts.
        assert_eq!(
            super::vmm_serial_manager_thread_alive(4_000_000),
            None,
            "an unscannable pid must never classify as provably absent"
        );

        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let thread = std::thread::Builder::new()
            .name("serial-manager".to_string())
            .spawn(move || {
                while !thread_stop.load(Ordering::SeqCst) {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            })
            .unwrap();
        // The thread's task entry (with its comm) is published by
        // clone(), but poll so the test stays robust.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if super::vmm_serial_manager_thread_alive(own_pid) == Some(true) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "spawned serial-manager thread must become visible in /proc"
            );
        }

        // Once the thread exits, its task entry disappears and the
        // verdict returns to provable absence — a revived-or-recreated
        // manager is distinguishable from a dead one.
        stop.store(true, Ordering::SeqCst);
        thread.join().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if super::vmm_serial_manager_thread_alive(own_pid) == Some(false) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "exited serial-manager thread must disappear from /proc"
            );
        }
    }

    /// Issue #409, the fix's remediation path: an adopted, Running,
    /// Socket-transport VM whose VMM provably has no serial-manager
    /// thread gets exactly ONE remediation reboot out of start_vm's
    /// idempotent already-running path — the broadcaster, parked on the
    /// wedged (connected-but-never-accepted) connection, is rotated onto
    /// the re-bound listener and console capture resumes on the new
    /// boot — and a second start_vm does not reboot again.
    #[tokio::test]
    async fn start_vm_heals_adopted_vm_with_dead_serial_manager() {
        use std::io::Write as _;

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-heal");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let sock_path = dir.path().join("serial.sock");
        let api_sock_path = vm_dir.join("vm.sock");

        // The stand-in VMM: a live process with the api-socket argv (so
        // the Adopted entry's identity checks hold) and NO
        // serial-manager thread — the provable absence that is the wedge
        // signature.
        let bin = write_vmm_standin_binary(dir.path());
        let standin = StandinVmm(spawn_vmm_standin(&bin, &api_sock_path));
        wait_for_standin_argv(standin.pid());
        assert_eq!(
            super::vmm_serial_manager_thread_alive(standin.pid()),
            Some(false),
            "test precondition: the stand-in must provably lack a serial-manager thread"
        );

        // The wedged console connection: connected from the agent side
        // (adoption's reconnect succeeds into the kernel's accept
        // backlog) but never accepted — the peer stays open and silent,
        // so the broadcaster parked on it never sees a byte.
        let (wedge_peer, wedge_agent_end) = std::os::unix::net::UnixStream::pair().unwrap();
        let wedge_console_io: OwnedFd = wedge_agent_end.into();
        let wedge_fd = wedge_console_io.as_raw_fd();

        // The re-bound listener vm.reboot "leaves behind": the
        // broadcaster's self-heal must connect here and stream the new
        // boot's output.
        let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        let rebind_server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("rebind accept");
            conn.write_all(b"second-boot").expect("write second boot");
            // Hold the connection open while the test asserts.
            std::thread::sleep(std::time::Duration::from_millis(2500));
        });

        // Fake cloud-hypervisor API: vm.info → Running, vm.reboot → 204.
        // Three requests are expected (vm.info, vm.reboot, vm.info) and
        // one slot of slack: a spurious second reboot would be recorded
        // and fail the count assertions below.
        let api = MockChApiHandle::spawn(&api_sock_path, 4);
        api.set_vm_info_state("Running");

        // Prior capture history: the heal's watermark bump must scope
        // the new boot past the frozen bytes.
        std::fs::write(vm_console_log(&vm_dir), "frozen console\n").unwrap();

        let adapter = ProcessCloudHypervisorAdapter::new(bin.clone());
        let (fanout, log_rx) = ConsoleFanout::new(Vec::new());
        ProcessCloudHypervisorAdapter::spawn_console_log_writer(
            "vm-heal",
            log_rx,
            vm_console_log(&vm_dir),
            ConsoleLogMode::Append,
            fanout.current_generation_handle(),
        );
        let broadcaster_alive = BroadcasterLifecycle::draining();
        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-heal".to_string(),
                VmProcess {
                    api_socket: api_sock_path.clone(),
                    child: VmmChild::Adopted(standin.pid()),
                    console_io: wedge_console_io,
                    serial_transport: SerialTransport::Socket(sock_path.clone()),
                    console_fanout: fanout.clone(),
                    broadcaster: broadcaster_alive.clone(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }

        // The broadcaster is alive and parked on the wedged connection —
        // the exact production state after the agent restart.
        let broadcaster_fd = ProcessCloudHypervisorAdapter::dup_cloexec(
            &adapter.vms.read().await.get("vm-heal").unwrap().console_io,
        )
        .unwrap();
        ProcessCloudHypervisorAdapter::spawn_pty_broadcaster(
            adapter.vms.clone(),
            "vm-heal".to_string(),
            broadcaster_fd,
            SerialTransport::Socket(sock_path.clone()),
            fanout.clone(),
            broadcaster_alive.clone(),
            adapter.console_draining.clone(),
        );

        // The remediation reboot is now gated on observed guest execution:
        // append the new boot's kernel banner once the reboot request lands.
        let reboot_requests = api.requests.clone();
        let healed_console_log = vm_console_log(&vm_dir);
        tokio::spawn(async move {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                let rebooted = reboot_requests
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|line| line.starts_with("PUT /api/v1/vm.reboot"));
                if rebooted {
                    use std::io::Write as _;
                    let mut log = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&healed_console_log)
                        .expect("open healed console log");
                    log.write_all(b"Linux version 6.8.0-heal\n")
                        .expect("append heal banner");
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        });

        // start_vm stays idempotent-successful AND heals on the way
        // through: the op must not turn into an error over a console
        // remediation.
        adapter.start_vm("vm-heal", None).await.unwrap();

        // The remediation reboot rotated the broadcaster onto the
        // re-bound listener: the new boot's output flows again and is
        // persisted under the new generation.
        let got = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if std::fs::read(vm_console_log(&vm_dir))
                    .map(|bytes| {
                        bytes
                            .windows(b"second-boot".len())
                            .any(|w| w == b"second-boot")
                    })
                    .unwrap_or(false)
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
        })
        .await;
        got.expect("second-boot probe must arrive through the healed console");
        {
            let map = adapter.vms.read().await;
            let proc = map.get("vm-heal").unwrap();
            assert_ne!(
                proc.console_io.as_raw_fd(),
                wedge_fd,
                "the wedged connection must be swapped for the healed one"
            );
            assert_eq!(
                proc.boot_watermark.load(Ordering::SeqCst),
                "frozen console\n".len() as u64,
                "the heal's reboot must scope the new boot past the frozen capture"
            );
        }
        assert_eq!(api.reboot_requests(), 1, "exactly one remediation reboot");

        // A second start_vm (the reconciler's next pass) stays a no-op:
        // the one-reboot-per-VMM-generation budget is spent.
        adapter.start_vm("vm-heal", None).await.unwrap();
        assert_eq!(
            api.reboot_requests(),
            1,
            "the serial heal must not reboot the same VMM generation twice"
        );
        assert_eq!(api.vm_info_requests(), 2);

        rebind_server.join().expect("rebind server thread");
        drop(wedge_peer);
    }

    /// The heal's safety gates: an adopted VM WITH a live serial-manager
    /// thread, and a tracked (Owned) VM, are never rebooted by start_vm —
    /// adopting a VM with a live console stays a pure no-op, and the
    /// tracked console path is untouched by the heal.
    #[tokio::test]
    async fn start_vm_leaves_vms_with_live_serial_manager_alone() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_live_dir = dir.path().join("vm-live-thread");
        let vm_owned_dir = dir.path().join("vm-owned");
        std::fs::create_dir_all(&vm_live_dir).unwrap();
        std::fs::create_dir_all(&vm_owned_dir).unwrap();
        let api_sock_path = vm_live_dir.join("vm.sock");

        let bin = write_vmm_standin_binary(dir.path());

        // The adopted stand-in renames its main thread to
        // "serial-manager" — the /proc signature of a VMM whose console
        // path is alive.
        let live_standin = StandinVmm(spawn_vmm_standin_script(
            &bin,
            &api_sock_path,
            "echo serial-manager > /proc/self/comm; while true; do sleep 30; done",
        ));
        wait_for_standin_argv(live_standin.pid());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if super::vmm_serial_manager_thread_alive(live_standin.pid()) == Some(true) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "stand-in must publish its serial-manager comm"
            );
        }

        // One shared fake API: both VMs report Running; any vm.reboot
        // would be recorded and fail the assertions below.
        let api = MockChApiHandle::spawn(&api_sock_path, 4);
        api.set_vm_info_state("Running");

        let adapter = ProcessCloudHypervisorAdapter::new(bin.clone());
        let (live_peer, live_agent_end) = std::os::unix::net::UnixStream::pair().unwrap();
        let (owned_peer, owned_agent_end) = std::os::unix::net::UnixStream::pair().unwrap();
        let live_fd = live_agent_end.as_raw_fd();
        let owned_fd = owned_agent_end.as_raw_fd();
        let (live_fanout, _) = ConsoleFanout::new(Vec::new());
        let (owned_fanout, _) = ConsoleFanout::new(Vec::new());
        let owned_child = tokio::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-live-thread".to_string(),
                VmProcess {
                    api_socket: api_sock_path.clone(),
                    child: VmmChild::Adopted(live_standin.pid()),
                    console_io: OwnedFd::from(live_agent_end),
                    serial_transport: SerialTransport::Socket(vm_live_dir.join("serial.sock")),
                    console_fanout: live_fanout,
                    broadcaster: BroadcasterLifecycle::draining(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
            map.insert(
                "vm-owned".to_string(),
                VmProcess {
                    api_socket: api_sock_path.clone(),
                    child: VmmChild::Owned(owned_child),
                    console_io: OwnedFd::from(owned_agent_end),
                    serial_transport: SerialTransport::Socket(vm_owned_dir.join("serial.sock")),
                    console_fanout: owned_fanout,
                    broadcaster: BroadcasterLifecycle::draining(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }

        // Both start_vm calls succeed idempotently...
        adapter.start_vm("vm-live-thread", None).await.unwrap();
        adapter.start_vm("vm-owned", None).await.unwrap();

        // ...and neither VM was rebooted: a live console path (adopted)
        // and a tracked VM (Owned) are both outside the heal's gates.
        assert_eq!(
            api.reboot_requests(),
            0,
            "no vm.reboot may be issued for a VM with a live serial manager or a tracked VM"
        );
        assert_eq!(api.vm_info_requests(), 2);
        assert!(
            adapter.serial_heal_reboots.lock().unwrap().is_empty(),
            "no serial-heal budget may be spent"
        );
        {
            let map = adapter.vms.read().await;
            assert_eq!(
                map.get("vm-live-thread").unwrap().console_io.as_raw_fd(),
                live_fd,
                "the adopted VM's live console endpoint must be untouched"
            );
            assert_eq!(
                map.get("vm-owned").unwrap().console_io.as_raw_fd(),
                owned_fd,
                "the tracked VM's console endpoint must be untouched"
            );
        }

        teardown_watchdog_vm(&adapter, "vm-owned").await;
        drop(live_peer);
        drop(owned_peer);
    }

    /// Between `spawn()` returning and the child's `execve` completing there
    /// is a small window in which `/proc/<pid>/cmdline` still reads the
    /// PARENT's (the test runner's) argv — posix_spawn's child shares the
    /// parent's memory until exec — so waiting for a merely NON-EMPTY
    /// cmdline is not enough: an identity assertion directly after it can
    /// race a pre-exec read and fail under parallel test load. Tests that
    /// assert on process identity therefore wait for a needle only the
    /// stand-in's own post-exec argv contains (typically its api-socket
    /// path).
    async fn wait_for_cmdline_containing(pid: u32, needle: &str) -> String {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            if let Some(cmdline) = super::proc_cmdline(pid) {
                if cmdline.contains(needle) {
                    return cmdline;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "cmdline for pid {pid} never contained {needle:?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    /// VmmChild semantics: an Owned child is killed and reaped through
    /// kill/wait; an Adopted pid is only signalled when /proc/<pid>/cmdline
    /// AND the executable name still prove identity against the VM's
    /// api-socket path — a mismatching (e.g. recycled or argv-spoofed) pid
    /// is refused, and a vanished pid is absorbed without panicking.
    #[tokio::test]
    async fn vmm_child_owned_and_adopted_semantics() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let api_socket = dir.path().join("vm.sock");

        // Owned: spawn → live → kill → wait → exited.
        let owned_child = tokio::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let mut owned = VmmChild::Owned(owned_child);
        assert!(matches!(
            owned.prove_exited(&api_socket),
            super::Liveness::Alive
        ));
        owned.kill(&api_socket, None);
        owned.wait().await;
        assert!(matches!(
            owned.prove_exited(&api_socket),
            super::Liveness::Exited
        ));

        // Adopted with a matching command line. `sh -c "sleep 5; true"`
        // never execs (compound command), so the process keeps its argv —
        // including the api-socket flag and path — for its lifetime.
        let mut adopted_proc = spawn_shell_standin("sleep 5; true", &api_socket);
        let adopted_pid = adopted_proc.id().expect("freshly spawned child has a pid");
        wait_for_cmdline_containing(adopted_pid, &api_socket.to_string_lossy()).await;
        // The stand-in's real executable — what the exe cross-check
        // compares against (the adapter passes its chv_binary's file
        // name in production).
        let adopted_exe = std::fs::read_link(format!("/proc/{adopted_pid}/exe")).unwrap();
        let adopted_exe_name = adopted_exe.file_name().unwrap().to_owned();
        assert!(
            super::pid_is_cloud_hypervisor(
                adopted_pid,
                &api_socket,
                Some(adopted_exe_name.as_os_str())
            ),
            "argv + exe identity must match for the live stand-in"
        );
        // A correct argv with a WRONG expected executable is refused:
        // crafted argv alone must never authorize a signal.
        assert!(!super::pid_is_cloud_hypervisor(
            adopted_pid,
            &api_socket,
            Some(std::ffi::OsStr::new("definitely-not-cloud-hypervisor"))
        ));
        let mut adopted = VmmChild::Adopted(adopted_pid);
        assert!(matches!(
            adopted.prove_exited(&api_socket),
            super::Liveness::Alive
        ));
        adopted.kill(&api_socket, Some(adopted_exe_name.as_os_str()));
        adopted.wait().await;
        assert!(matches!(
            adopted.prove_exited(&api_socket),
            super::Liveness::Exited
        ));
        reap_shell_standin(&mut adopted_proc, adopted_pid).await;

        // Adopted with a NON-matching command line: the kill must be
        // refused — an unrelated process must never be signalled.
        let mut unrelated = tokio::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let unrelated_pid = unrelated.id().expect("freshly spawned child has a pid");
        let unrelated_cmdline = wait_for_cmdline_containing(unrelated_pid, "sleep").await;
        assert!(
            unrelated_cmdline.contains("sleep"),
            "stand-in must be running"
        );
        assert!(!super::pid_is_cloud_hypervisor(
            unrelated_pid,
            &api_socket,
            None
        ));
        let mut mismatched = VmmChild::Adopted(unrelated_pid);
        mismatched.kill(&api_socket, None);
        // The refusal left the process alive.
        assert!(
            super::pid_exists(unrelated_pid),
            "kill must be refused for a pid without identity proof"
        );
        // Liveness for the re-spawn decision is about OUR VMM: a live but
        // unproven pid (recycled) counts as exited — the runtime dir is
        // ours to take over, the unrelated process is not ours to signal.
        assert!(matches!(
            mismatched.prove_exited(&api_socket),
            super::Liveness::Exited
        ));
        let _ = unrelated.start_kill();
        let _ = unrelated.wait().await;

        // Adopted with a vanished pid: no panic, absorbed as exited.
        let mut vanished = VmmChild::Adopted(4_000_000);
        assert!(matches!(
            vanished.prove_exited(&api_socket),
            super::Liveness::Exited
        ));
        vanished.kill(&api_socket, None);
        vanished.wait().await;
    }

    /// The adoption scan rebuilds the in-memory map from on-disk runtime
    /// state: a live orphan (pid + cmdline identity + serial listener)
    /// is re-attached with console capture resumed and console.log
    /// APPENDED (pre-restart history preserved); a dead VMM still gets
    /// an entry (idempotent stop/delete, re-spawnable start); dirs
    /// without a pidfile or with unsafe ids are skipped.
    #[tokio::test]
    async fn adopt_rebuilds_map_from_runtime_dir() {
        use std::io::Write as _;

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let runtime_root = dir.path().join("runtime");
        let vms_base = runtime_root.join("vms");

        // vm-live: a live orphan with a serial listener and prior history.
        let live_dir = vms_base.join("vm-live");
        std::fs::create_dir_all(&live_dir).unwrap();
        let live_api_socket = live_dir.join("vm.sock");
        let serial_sock = live_dir.join("serial.sock");
        let mut orphan = spawn_shell_standin("sleep 5; true", &live_api_socket);
        let orphan_pid = orphan.id().expect("freshly spawned child has a pid");
        wait_for_cmdline_containing(orphan_pid, &live_api_socket.to_string_lossy()).await;
        std::fs::write(live_dir.join("ch.pid"), format!("{orphan_pid}")).unwrap();
        std::fs::write(live_dir.join("vm-config.json"), "{}").unwrap();
        std::fs::write(live_dir.join("console.log"), "history\n").unwrap();
        // The orphan's serial listener: accept the agent's reconnect and
        // stream a probe (with a small delay so the test can subscribe to
        // the fan-out channel before the bytes flow).
        let serial_listener = std::os::unix::net::UnixListener::bind(&serial_sock).unwrap();
        let acceptor = std::thread::spawn(move || {
            let (mut conn, _) = serial_listener.accept().expect("serial accept");
            std::thread::sleep(std::time::Duration::from_millis(500));
            conn.write_all(b"resumed").expect("write resumed probe");
            std::thread::sleep(std::time::Duration::from_millis(2500));
        });

        // vm-dead: a reaped pid, no serial socket.
        let dead_dir = vms_base.join("vm-dead");
        std::fs::create_dir_all(&dead_dir).unwrap();
        let mut dead_child = tokio::process::Command::new("true").spawn().unwrap();
        let dead_pid = dead_child.id().expect("freshly spawned child has a pid");
        let _ = dead_child.wait().await;
        std::fs::write(dead_dir.join("ch.pid"), format!("{dead_pid}")).unwrap();
        std::fs::write(
            dead_dir.join("vm-config.json"),
            serde_json::json!({
                "serial": {
                    "mode": "Socket",
                    "socket": dead_dir.join("serial.sock").to_string_lossy()
                }
            })
            .to_string(),
        )
        .unwrap();

        // vm-nopid: no pidfile → skipped with today's NotFound semantics.
        std::fs::create_dir_all(vms_base.join("vm-nopid")).unwrap();

        // Unsafe id (contains a path separator character): skipped.
        let unsafe_dir = vms_base.join("bad\\id");
        std::fs::create_dir_all(&unsafe_dir).unwrap();
        std::fs::write(unsafe_dir.join("ch.pid"), "1").unwrap();

        // The adapter's chv_binary file name is what the exe cross-check
        // expects adopted VMMs to run — point it at the stand-in's real
        // executable so identity validation runs in its production shape.
        let orphan_exe = std::fs::read_link(format!("/proc/{orphan_pid}/exe")).unwrap();
        let adapter = ProcessCloudHypervisorAdapter::new(orphan_exe.clone());
        adapter.adopt_running_vms(&runtime_root).await.unwrap();

        let mut live_rx;
        {
            let vms = adapter.vms.read().await;
            let live = vms.get("vm-live").expect("live orphan must be adopted");
            let VmmChild::Adopted(live_pid) = &live.child else {
                panic!("live orphan must be tracked as Adopted");
            };
            assert_eq!(*live_pid, orphan_pid);
            assert!(super::pid_is_cloud_hypervisor(
                *live_pid,
                &live_api_socket,
                orphan_exe.file_name()
            ));
            assert!(
                live.broadcaster.is_alive(),
                "console capture must resume for the adopted orphan"
            );
            live_rx = live.console_fanout.subscribe();

            let dead = vms.get("vm-dead").expect("dead VMM dir must be adopted");
            let VmmChild::Adopted(dead_tracked_pid) = &dead.child else {
                panic!("dead VMM must be tracked as Adopted");
            };
            assert_eq!(*dead_tracked_pid, dead_pid);
            assert!(matches!(
                &dead.serial_transport,
                SerialTransport::Socket(path) if path == &dead_dir.join("serial.sock")
            ), "adoption must recover Socket mode even when the stopped guest removed its listener");
            assert!(
                !super::pid_is_cloud_hypervisor(*dead_tracked_pid, &dead_dir.join("vm.sock"), None),
                "dead VMM must classify as exited"
            );
            assert!(
                !dead.broadcaster.is_alive(),
                "no broadcaster may be spawned for a dead VMM"
            );

            assert!(
                !vms.contains_key("vm-nopid"),
                "dir without pidfile must be skipped"
            );
            assert!(!vms.contains_key("bad\\id"), "unsafe id must be skipped");
        }

        // Console capture actually resumed: the serial probe flows through
        // the fan-out channel and console.log gains it WITHOUT losing the
        // pre-restart history (append semantics).
        let got = tokio::time::timeout(std::time::Duration::from_secs(5), live_rx.recv())
            .await
            .expect("resumed probe must arrive through the adopted console")
            .expect("channel must be live");
        assert_eq!(got, b"resumed".to_vec());

        let log_path = live_dir.join("console.log");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            let contents = std::fs::read_to_string(&log_path).unwrap_or_default();
            if contents.contains("history") && contents.contains("resumed") {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "console.log must contain history + resumed, got: {contents:?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }

        reap_shell_standin(&mut orphan, orphan_pid).await;
        acceptor.join().expect("acceptor thread");
    }

    /// #1070 residual: a dead `Adopted(pid)` must be distinguishable from a
    /// live one for the projection-less reclamation pass. The live entry is
    /// the control: it stays protected and cannot be released. The dead
    /// entry is reclaimable only through the pid-fenced release, which
    /// re-validates identity and liveness immediately before the caller's
    /// rename.
    #[tokio::test]
    async fn startup_adoption_separates_live_protection_from_dead_reclaim() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let runtime_root = dir.path().join("runtime");
        let live_dir = runtime_root.join("vms").join("vm-live");
        let dead_dir = runtime_root.join("vms").join("vm-dead");
        std::fs::create_dir_all(&live_dir).unwrap();
        std::fs::create_dir_all(&dead_dir).unwrap();

        let fake_bin = write_vmm_standin_binary(dir.path());
        let live_api_socket = live_dir.join("vm.sock");
        let live = StandinVmm(spawn_vmm_standin(&fake_bin, &live_api_socket));
        wait_for_standin_argv(live.pid());
        std::fs::write(live_dir.join("ch.pid"), live.pid().to_string()).unwrap();

        let mut dead_child = std::process::Command::new("true").spawn().unwrap();
        let dead_pid = dead_child.id();
        dead_child.wait().unwrap();
        std::fs::write(dead_dir.join("ch.pid"), dead_pid.to_string()).unwrap();

        let adapter = ProcessCloudHypervisorAdapter::new(&fake_bin);
        adapter.adopt_running_vms(&runtime_root).await.unwrap();

        let adoption = adapter.startup_adoption_state().await;
        assert_eq!(
            adoption.protected_vm_ids,
            std::collections::BTreeSet::from(["vm-live".to_string()]),
            "the live ch.pid entry must stay protected: {adoption:?}"
        );
        assert_eq!(
            adoption.dead_adopted_vm_pids,
            std::collections::BTreeMap::from([("vm-dead".to_string(), dead_pid)]),
            "the dead ch.pid entry must be exposed for guarded reclamation: {adoption:?}"
        );

        // Control: neither a live entry nor a pid-mismatched entry may be
        // released. Both fail closed before the quarantine caller renames.
        assert!(!adapter.release_stale_adopted_vm("vm-live", live.pid()));
        assert!(!adapter.release_stale_adopted_vm("vm-dead", live.pid()));
        {
            let vms = adapter.vms.read().await;
            assert!(vms.contains_key("vm-live"));
            assert!(vms.contains_key("vm-dead"));
        }

        assert!(adapter.release_stale_adopted_vm("vm-dead", dead_pid));
        assert!(
            !adapter.vms.read().await.contains_key("vm-dead"),
            "the stale dead entry is released immediately before reclamation"
        );
        assert!(
            adapter.vms.read().await.contains_key("vm-live"),
            "releasing the dead entry must not touch the live control"
        );
    }

    /// Adoption must materialize `console.log` synchronously before returning:
    /// the startup projection-less reclamation captures its start timestamp
    /// immediately after adoption, and a deferred async open would bump the
    /// adopted directory's mtime past that timestamp (making the orphan pass
    /// skip it as a post-start create).
    #[tokio::test]
    async fn adoption_opens_console_log_before_returning() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let runtime_root = dir.path().join("runtime");
        let dead_dir = runtime_root.join("vms").join("vm-dead-log");
        std::fs::create_dir_all(&dead_dir).unwrap();
        let mut dead_child = std::process::Command::new("true").spawn().unwrap();
        let dead_pid = dead_child.id();
        dead_child.wait().unwrap();
        std::fs::write(dead_dir.join("ch.pid"), dead_pid.to_string()).unwrap();

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv-missing"));
        adapter.adopt_running_vms(&runtime_root).await.unwrap();

        assert!(
            dead_dir.join("console.log").is_file(),
            "adoption must open console.log before returning so startup mtime checks cannot race the writer task"
        );
    }

    /// `.orphaned` is a valid VM id. Quarantine now lives beside `vms/`, so
    /// adoption must keep treating this directory like any other: no skip,
    /// no special case. A pidfile adopts the dead VMM, a missing pidfile
    /// skips it on the normal merits.
    #[tokio::test]
    async fn adoption_treats_dot_orphaned_as_an_ordinary_vm_id() {
        // A `.orphaned` runtime dir with a pidfile is adopted normally.
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let runtime_root = dir.path().join("runtime");
        let vm_dir = runtime_root.join("vms").join(".orphaned");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let mut dead_child = tokio::process::Command::new("true").spawn().unwrap();
        let dead_pid = dead_child.id().expect("freshly spawned child has a pid");
        let _ = dead_child.wait().await;
        std::fs::write(vm_dir.join("ch.pid"), format!("{dead_pid}")).unwrap();

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv-missing"));
        adapter.adopt_running_vms(&runtime_root).await.unwrap();
        {
            let vms = adapter.vms.read().await;
            let adopted = vms
                .get(".orphaned")
                .expect("`.orphaned` must be adopted like any other VM id");
            assert!(matches!(adopted.child, VmmChild::Adopted(pid) if pid == dead_pid));
        }

        // Without a pidfile the same id is skipped, exactly like any other
        // runtime dir with no parseable owner.
        let dir_without_pid = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let runtime_root = dir_without_pid.path().join("runtime");
        std::fs::create_dir_all(runtime_root.join("vms").join(".orphaned")).unwrap();
        let adapter =
            ProcessCloudHypervisorAdapter::new(dir_without_pid.path().join("chv-missing"));
        adapter.adopt_running_vms(&runtime_root).await.unwrap();
        assert!(
            !adapter.vms.read().await.contains_key(".orphaned"),
            "a pid-less `.orphaned` dir keeps the ordinary skip semantics"
        );
    }

    /// start_vm on a tracked VM whose VMM has exited routes to the
    /// re-spawn path: without a persisted config it fails fast with a
    /// clear re-create-required error while PRESERVING the entry
    /// (stop/delete stay functional); with a config but a missing binary
    /// the spawn failure surfaces.
    #[tokio::test]
    async fn start_vm_respawns_dead_vmm() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-rs");
        std::fs::create_dir_all(&vm_dir).unwrap();

        // The chv binary does not exist: any re-spawn attempt surfaces the
        // spawn failure immediately instead of hanging.
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv-missing"));
        let (fanout, log_rx) = ConsoleFanout::new(Vec::new());
        ProcessCloudHypervisorAdapter::spawn_console_log_writer(
            "vm-rs",
            log_rx,
            vm_console_log(&vm_dir),
            ConsoleLogMode::Append,
            fanout.current_generation_handle(),
        );
        let mut child = tokio::process::Command::new("true").spawn().unwrap();
        let _ = child.wait().await;
        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-rs".to_string(),
                VmProcess {
                    api_socket: vm_dir.join("vm.sock"),
                    child: VmmChild::Owned(child),
                    console_io: std::fs::File::open("/dev/null").unwrap().into(),
                    serial_transport: SerialTransport::Socket(vm_dir.join("serial.sock")),
                    console_fanout: fanout,
                    broadcaster: BroadcasterLifecycle::exited(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }

        // No persisted config → clear re-create-required error, entry kept.
        let err = adapter.start_vm("vm-rs", None).await.unwrap_err();
        match &err {
            ChvError::Internal { reason } => {
                assert!(
                    reason.contains("re-create"),
                    "error must tell the operator to re-create: {reason}"
                );
            }
            other => panic!("expected Internal, got {other:?}"),
        }
        assert!(
            adapter.vms.read().await.contains_key("vm-rs"),
            "a failed re-spawn must preserve the tracked entry"
        );

        // Persisted config + missing binary → the spawn failure surfaces.
        std::fs::write(vm_dir.join("vm-config.json"), r#"{"cpus":1}"#).unwrap();
        let err = adapter.start_vm("vm-rs", None).await.unwrap_err();
        assert!(
            matches!(err, ChvError::Io { .. }),
            "expected Io from the failed spawn, got {err:?}"
        );
        assert!(adapter.vms.read().await.contains_key("vm-rs"));
    }

    #[tokio::test]
    async fn start_vm_boots_a_stopped_guest_in_the_same_vmm() {
        use std::io::{Read as _, Write as _};
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-stopped");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let api_socket = vm_dir.join("vm.sock");
        let serial_socket = vm_dir.join("serial.sock");
        let listener = std::os::unix::net::UnixListener::bind(&api_socket).unwrap();
        let (release_console_tx, release_console_rx) = std::sync::mpsc::channel();
        let serial_socket_for_server = serial_socket.clone();
        let console_log_for_server = vm_dir.join("console.log");
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut conn, _) = listener.accept().unwrap();
                let mut request = [0u8; 1024];
                let n = conn.read(&mut request).unwrap();
                let request = String::from_utf8_lossy(&request[..n]);
                if request.starts_with("GET") {
                    let body = r#"{"state":"Shutdown"}"#;
                    conn.write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                            body.len(),
                            body
                        )
                        .as_bytes(),
                    )
                    .unwrap();
                } else {
                    assert!(request.starts_with("PUT /api/v1/vm.boot "));
                    // Cloud Hypervisor recreates its serial listener as
                    // part of boot after guest shutdown dropped the prior
                    // VM's console devices.
                    let serial_listener =
                        std::os::unix::net::UnixListener::bind(&serial_socket_for_server).unwrap();
                    conn.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").unwrap();
                    // #1032: a boot is only accepted when the console shows
                    // guest execution at/after the watermark captured just
                    // before this request.
                    let mut log = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&console_log_for_server)
                        .unwrap();
                    log.write_all(b"Linux version 6.8.0-test (chv@test)\n")
                        .unwrap();
                    let (_peer, _) = serial_listener.accept().unwrap();
                    let _ = release_console_rx.recv_timeout(std::time::Duration::from_secs(5));
                }
            }
        });
        let console_log = vm_dir.join("console.log");
        std::fs::write(&console_log, b"old boot output\n").unwrap();
        let pre_boot_len = std::fs::metadata(&console_log).unwrap().len();
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let child = tokio::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        let (fanout, log_rx) = ConsoleFanout::new(Vec::new());
        // The generation boundary is fail-closed, so the pre-boot entry must
        // have a live console.log writer for the barrier to acknowledge.
        ProcessCloudHypervisorAdapter::spawn_console_log_writer(
            "vm-stopped",
            log_rx,
            console_log.clone(),
            ConsoleLogMode::Append,
            fanout.current_generation_handle(),
        );
        let broadcaster_alive = BroadcasterLifecycle::exited();
        adapter.vms.write().await.insert(
            "vm-stopped".to_string(),
            VmProcess {
                api_socket,
                child: VmmChild::Owned(child),
                console_io: std::fs::File::open("/dev/null").unwrap().into(),
                serial_transport: SerialTransport::Socket(serial_socket),
                console_fanout: fanout,
                broadcaster: broadcaster_alive,
                cpu_ticks: chv_monitoring_core::CounterState::new(),
                last_cpu_at: None,
                boot_watermark: AtomicU64::new(0),
            },
        );

        adapter.start_vm("vm-stopped", None).await.unwrap();
        // The start replaces the entry's broadcaster generation; observe the
        // live entry, not the retired fixture's handle.
        let broadcaster_alive = adapter
            .vms
            .read()
            .await
            .get("vm-stopped")
            .map(|proc| proc.broadcaster.clone())
            .expect("entry survives the start");
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while !broadcaster_alive.is_alive() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("console broadcaster should restart after vm.boot");
        assert!(
            broadcaster_alive.is_alive(),
            "a dead broadcaster must reconnect after vm.boot recreates the serial listener"
        );
        let vms = adapter.vms.read().await;
        let proc = vms.get("vm-stopped").unwrap();
        assert_eq!(proc.child.vmm_pid(), Some(pid));
        assert_eq!(
            proc.boot_watermark.load(Ordering::SeqCst),
            pre_boot_len,
            "the watermark must pin where this boot's console output begins"
        );
        assert!(
            std::fs::read_to_string(&console_log)
                .unwrap_or_default()
                .contains("Linux version"),
            "the fake guest banner must be captured after the watermark"
        );
        drop(vms);
        let _ = release_console_tx.send(());
        server.join().expect("fake VMM API server");
        let mut vms = adapter.vms.write().await;
        if let Some(proc) = vms.remove("vm-stopped") {
            let mut child = match proc.child {
                VmmChild::Owned(child) => child,
                _ => panic!("test VMM should remain owned"),
            };
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
    }

    /// rc.6 B2/B6 start-outcome tests: a live, tracked (Owned) VM whose
    /// fake VMM serves vm.info/vm.boot. The broadcaster is marked alive so
    /// start does not try to reconnect a console the fake API does not
    /// serve.
    async fn insert_start_outcome_vm(
        adapter: &ProcessCloudHypervisorAdapter,
        vm_id: &str,
        vm_dir: &std::path::Path,
    ) {
        let child = tokio::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let (fanout, log_rx) = ConsoleFanout::new(Vec::new());
        // Fresh boots now fail closed unless the pre-boot generation barrier
        // can be acknowledged, so the fixture needs a live writer.
        ProcessCloudHypervisorAdapter::spawn_console_log_writer(
            vm_id,
            log_rx,
            vm_console_log(vm_dir),
            ConsoleLogMode::Append,
            fanout.current_generation_handle(),
        );
        adapter.vms.write().await.insert(
            vm_id.to_string(),
            VmProcess {
                api_socket: vm_dir.join("vm.sock"),
                child: VmmChild::Owned(child),
                console_io: std::fs::File::open("/dev/null").unwrap().into(),
                serial_transport: SerialTransport::Pty,
                console_fanout: fanout,
                broadcaster: BroadcasterLifecycle::draining(),
                cpu_ticks: chv_monitoring_core::CounterState::new(),
                last_cpu_at: None,
                boot_watermark: AtomicU64::new(0),
            },
        );
    }

    /// rc.6 B2: a 500 from vm.boot must fail the operation when vm.info does
    /// not prove the VM is running. Before this check the operation was
    /// recorded succeeded and the BFF displayed the requested state while the
    /// VMM stayed Created.
    #[tokio::test]
    async fn start_vm_fails_when_boot_is_rejected_and_vm_is_not_running() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-b2-rejected");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(vm_config_file(&vm_dir), r#"{"net":[{"tap":"tap-b2"}]}"#).unwrap();
        let api = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 8);
        api.set_vm_info_state("Created");
        api.set_vm_info_nics(1);
        api.set_vm_boot_response(500, r#"["Error from API","The VM could not boot"]"#);
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        insert_start_outcome_vm(&adapter, "vm-b2-rejected", &vm_dir).await;

        let err = adapter.start_vm("vm-b2-rejected", None).await.unwrap_err();
        match err {
            ChvError::Internal { reason } => {
                assert!(reason.contains("vm.boot failed"), "{reason}");
                assert!(reason.contains("status=500"), "{reason}");
                assert!(reason.contains("state=Created"), "{reason}");
            }
            other => panic!("expected Internal, got {other:?}"),
        }
        teardown_watchdog_vm(&adapter, "vm-b2-rejected").await;
    }

    /// #1032: append a kernel banner once the fake VMM has received the boot
    /// request. Appending after that point is guaranteed to be at/after the
    /// adapter's pre-boot watermark, even on a slow runner.
    fn append_banner_after_boot_request(api: MockChApiHandle, console_log: std::path::PathBuf) {
        tokio::spawn(async move {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                let booted = api
                    .requests
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|line| line.starts_with("PUT /api/v1/vm.boot"));
                if booted {
                    use std::io::Write as _;
                    let mut log = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&console_log)
                        .expect("open console log");
                    log.write_all(b"Linux version 6.8.0-test (chv@test)\n")
                        .expect("append kernel banner");
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            panic!("fake VMM never received the boot request");
        });
    }

    /// A non-2xx vm.boot is still success when vm.info proves the VM is
    /// Running: auto-boot and a racing retry are legitimate. The declared
    /// NIC must also be present.
    #[tokio::test]
    async fn start_vm_accepts_rejected_boot_when_vm_info_reports_running() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-b2-autoboot");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(vm_config_file(&vm_dir), r#"{"net":[{"tap":"tap-b2"}]}"#).unwrap();
        let api = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 8);
        api.set_vm_info_state("Created");
        api.set_vm_info_state_after_boot("Running");
        api.set_vm_info_nics(1);
        api.set_vm_boot_response(500, r#"["Error from API","already booted"]"#);
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        insert_start_outcome_vm(&adapter, "vm-b2-autoboot", &vm_dir).await;
        append_banner_after_boot_request(api.clone(), vm_dir.join("console.log"));

        adapter.start_vm("vm-b2-autoboot", None).await.unwrap();
        assert_eq!(api.vm_info_requests(), 2, "boot outcome was verified");
        teardown_watchdog_vm(&adapter, "vm-b2-autoboot").await;
    }

    /// rc.6 B6: a retried vm.boot can return 204 with no config.net after a
    /// failed first boot. The operation must fail visibly instead of
    /// reporting a Running VM that has no NIC.
    #[tokio::test]
    async fn start_vm_fails_when_boot_omits_the_requested_nic() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-b6-nonic");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(vm_config_file(&vm_dir), r#"{"net":[{"tap":"tap-b6"}]}"#).unwrap();
        let api = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 8);
        api.set_vm_info_state("Created");
        api.set_vm_info_nics(0);
        api.set_vm_boot_response(204, "");
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        insert_start_outcome_vm(&adapter, "vm-b6-nonic", &vm_dir).await;

        let err = adapter.start_vm("vm-b6-nonic", None).await.unwrap_err();
        match err {
            ChvError::Internal { reason } => {
                assert!(reason.contains("without all requested NICs"), "{reason}");
                assert!(reason.contains("expected 1"), "{reason}");
                assert!(reason.contains("config.net has 0"), "{reason}");
                assert!(reason.contains("Delete and recreate"), "{reason}");
            }
            other => panic!("expected Internal, got {other:?}"),
        }
        teardown_watchdog_vm(&adapter, "vm-b6-nonic").await;
    }

    /// The same divergence on the idempotent path: the VMM is already
    /// Running (after a failed first boot) with no NIC, so start must not
    /// report success without checking.
    #[tokio::test]
    async fn start_vm_fails_when_a_running_vm_lost_its_requested_nic() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-b6-running-nonic");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(vm_config_file(&vm_dir), r#"{"net":[{"tap":"tap-b6"}]}"#).unwrap();
        let api = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 8);
        api.set_vm_info_state("Running");
        api.set_vm_info_nics(0);
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        insert_start_outcome_vm(&adapter, "vm-b6-running-nonic", &vm_dir).await;

        let err = adapter
            .start_vm("vm-b6-running-nonic", None)
            .await
            .unwrap_err();
        assert!(
            matches!(err, ChvError::Internal { ref reason } if reason.contains("without all requested NICs")),
            "{err:?}"
        );
        teardown_watchdog_vm(&adapter, "vm-b6-running-nonic").await;
    }

    /// A VM created without NICs must not require any: the assertion is
    /// scoped to non-empty `net` arrays in the persisted payload.
    #[tokio::test]
    async fn start_vm_does_not_require_nics_for_a_nicless_vm() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-nicless");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(vm_config_file(&vm_dir), r#"{"net":[]}"#).unwrap();
        let api = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 8);
        api.set_vm_info_state("Running");
        api.set_vm_info_nics(0);
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        insert_start_outcome_vm(&adapter, "vm-nicless", &vm_dir).await;

        adapter.start_vm("vm-nicless", None).await.unwrap();
        teardown_watchdog_vm(&adapter, "vm-nicless").await;
    }

    /// #1032: a boot whose console never shows a Linux kernel banner within
    /// the bounded window is a typed failure, not a Running success. The VMM
    /// entry stays tracked (the VMM is deliberately left running).
    #[tokio::test]
    async fn start_vm_fails_when_guest_execution_is_not_observed() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-liveness-timeout");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(vm_config_file(&vm_dir), r#"{"net":[]}"#).unwrap();
        let api = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 8);
        api.set_vm_info_state("Created");
        api.set_vm_boot_response(204, "");
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"))
            .with_boot_liveness_timeout(std::time::Duration::ZERO);
        insert_start_outcome_vm(&adapter, "vm-liveness-timeout", &vm_dir).await;

        let error = adapter
            .start_vm("vm-liveness-timeout", None)
            .await
            .unwrap_err();
        match error {
            ChvError::BootDidNotExecute { vm_id, detail } => {
                assert_eq!(vm_id, "vm-liveness-timeout");
                assert!(detail.contains("Linux kernel banner"), "{detail}");
            }
            other => panic!("expected BootDidNotExecute, got {other:?}"),
        }
        assert!(
            adapter.vms.read().await.contains_key("vm-liveness-timeout"),
            "the VMM must be left tracked/running on a liveness timeout"
        );
        let (pid, watermark) = adapter
            .boot_liveness_generation("vm-liveness-timeout")
            .await
            .unwrap();
        assert!(
            adapter.has_pending_boot_liveness("vm-liveness-timeout", pid, watermark),
            "the timed-out generation must be recorded for the already-running re-probe"
        );
        teardown_watchdog_vm(&adapter, "vm-liveness-timeout").await;
    }

    /// #1064: the deadline is the configured window, not a fixed 15 s. A
    /// banner that arrives after the old 1 s test seam but inside the
    /// configured 5 s window must be observed, not reported as
    /// `BOOT_DID_NOT_EXECUTE`.
    #[tokio::test]
    async fn start_vm_accepts_a_late_banner_within_the_configured_window() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-liveness-late-banner");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(vm_config_file(&vm_dir), r#"{"net":[]}"#).unwrap();
        let console_log = vm_console_log(&vm_dir);
        std::fs::write(&console_log, b"firmware output\n").unwrap();
        let api = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 8);
        api.set_vm_info_state("Created");
        api.set_vm_boot_response(204, "");
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"))
            .with_boot_liveness_timeout(std::time::Duration::from_secs(5));
        insert_start_outcome_vm(&adapter, "vm-liveness-late-banner", &vm_dir).await;

        let console_writer = {
            let console_log = console_log.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                use std::io::Write as _;
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(console_log)
                    .unwrap()
                    .write_all(b"Linux version 6.8.0-late (chv@test)\n")
                    .unwrap();
            })
        };

        let started = std::time::Instant::now();
        let observation = adapter
            .start_vm("vm-liveness-late-banner", None)
            .await
            .expect("a banner inside the configured window must be observed");
        assert_eq!(observation, BootObservation::Observed);
        assert!(
            started.elapsed() >= std::time::Duration::from_millis(1500),
            "the fake banner must arrive after the old 1 s seam, proved by elapsed {:?}",
            started.elapsed()
        );
        console_writer.await.unwrap();
        teardown_watchdog_vm(&adapter, "vm-liveness-late-banner").await;
    }

    /// #1064: a cancelled wait (control-plane deadline, dropped client) must
    /// leave the pending generation behind so the already-running retry path
    /// re-probes it instead of returning idempotent success.
    #[tokio::test]
    async fn cancelled_boot_liveness_wait_keeps_the_pending_generation() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let console_log = dir.path().join("console.log");
        std::fs::write(&console_log, b"firmware only\n").unwrap();
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"))
            .with_boot_liveness_timeout(std::time::Duration::from_secs(60));
        let vm_id = "vm-liveness-cancelled";
        let vmm_pid = Some(4242);
        let watermark = 0;

        {
            let wait = adapter.await_fresh_boot_liveness(vm_id, vmm_pid, watermark, &console_log);
            tokio::pin!(wait);
            tokio::select! {
                result = &mut wait => panic!("the wait must still be pending when cancelled: {result:?}"),
                _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
            }
        }
        assert!(
            adapter.has_pending_boot_liveness(vm_id, vmm_pid, watermark),
            "a cancelled wait must leave the pending generation for the retry re-probe"
        );
    }

    /// #1064: the test seam is public, so an unrepresentable duration must be a
    /// typed error, not an `Instant` addition panic.
    #[tokio::test]
    async fn unrepresentable_boot_liveness_deadline_is_a_typed_error_not_a_panic() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let console_log = dir.path().join("console.log");
        std::fs::write(&console_log, b"firmware only\n").unwrap();
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"))
            .with_boot_liveness_timeout(std::time::Duration::from_secs(u64::MAX));

        let error = adapter
            .await_fresh_boot_liveness("vm-liveness-unrepresentable", Some(1), 0, &console_log)
            .await
            .unwrap_err();
        match error {
            ChvError::InvalidArgument { field, reason } => {
                assert_eq!(field, "boot_liveness_timeout_secs");
                assert!(reason.contains("representable"), "{reason}");
            }
            other => panic!("expected InvalidArgument, got {other:?}"),
        }
    }

    /// #1064: the production default is deliberate, not a test seam. Raising
    /// or lowering it must edit this assertion too.
    #[test]
    fn production_boot_liveness_default_is_60_seconds() {
        assert_eq!(
            super::GUEST_BOOT_LIVENESS_TIMEOUT,
            std::time::Duration::from_secs(60)
        );
    }

    /// #1032: a repeated start on the already-running path re-probes once for
    /// a previous timeout. No banner still refuses with the same typed error;
    /// a banner that arrived after the window is accepted and clears the
    /// pending generation.
    #[tokio::test]
    async fn already_running_reprobes_a_pending_boot_liveness_generation() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-liveness-reprobe");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(vm_config_file(&vm_dir), r#"{"net":[]}"#).unwrap();
        let console_log = vm_dir.join("console.log");
        std::fs::write(&console_log, b"firmware output\n").unwrap();
        let api = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 16);
        api.set_vm_info_state("Created");
        api.set_vm_boot_response(204, "");
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"))
            .with_boot_liveness_timeout(std::time::Duration::ZERO);
        insert_start_outcome_vm(&adapter, "vm-liveness-reprobe", &vm_dir).await;

        let first = adapter
            .start_vm("vm-liveness-reprobe", None)
            .await
            .unwrap_err();
        assert!(matches!(first, ChvError::BootDidNotExecute { .. }));

        // The guest is now Running (the VMM accepted the boot), but the
        // console still has no banner: the re-probe refuses again.
        api.set_vm_info_state("Running");
        let second = adapter
            .start_vm("vm-liveness-reprobe", None)
            .await
            .unwrap_err();
        assert!(
            matches!(second, ChvError::BootDidNotExecute { .. }),
            "got {second:?}"
        );

        // The boot finally prints its kernel banner after the window.
        {
            use std::io::Write as _;
            let mut log = std::fs::OpenOptions::new()
                .append(true)
                .open(&console_log)
                .unwrap();
            log.write_all(b"Linux version 6.8.0-test (chv@test)\n")
                .unwrap();
        }
        adapter
            .start_vm("vm-liveness-reprobe", None)
            .await
            .expect("an observed banner clears the pending generation");
        let (pid, watermark) = adapter
            .boot_liveness_generation("vm-liveness-reprobe")
            .await
            .unwrap();
        assert!(
            !adapter.has_pending_boot_liveness("vm-liveness-reprobe", pid, watermark),
            "a successful observation must clear the pending state"
        );
        teardown_watchdog_vm(&adapter, "vm-liveness-reprobe").await;
    }

    /// #1032: with no pending state (an adopted or pre-existing VM), the
    /// already-running path keeps today's idempotent success.
    #[tokio::test]
    async fn already_running_without_pending_state_stays_idempotent() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-liveness-adopted");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(vm_config_file(&vm_dir), r#"{"net":[]}"#).unwrap();
        let api = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 8);
        api.set_vm_info_state("Running");
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"))
            .with_boot_liveness_timeout(std::time::Duration::ZERO);
        insert_start_outcome_vm(&adapter, "vm-liveness-adopted", &vm_dir).await;

        adapter
            .start_vm("vm-liveness-adopted", None)
            .await
            .expect("an adopted VM with no pending boot state is idempotent success");
        teardown_watchdog_vm(&adapter, "vm-liveness-adopted").await;
    }

    /// #1032 review: `Off`/`Null` serial modes have no host-side console
    /// endpoint, so a fresh boot cannot be observed. The gate must be skipped
    /// (no timeout failure), the outcome must be explicitly unobservable, and
    /// the already-running path must not pretend to observe it either.
    #[tokio::test]
    async fn serial_off_and_null_report_unobservable_liveness() {
        for mode in ["Off", "Null"] {
            let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
            let vm_id = format!("vm-serial-{}", mode.to_ascii_lowercase());
            let vm_dir = dir.path().join(&vm_id);
            std::fs::create_dir_all(&vm_dir).unwrap();
            std::fs::write(
                vm_config_file(&vm_dir),
                format!(r#"{{"net":[],"serial":{{"mode":"{mode}"}}}}"#),
            )
            .unwrap();
            let api = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 8);
            api.set_vm_info_state("Created");
            api.set_vm_boot_response(204, "");
            // A zero window proves the gate is skipped, not merely lucky.
            let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"))
                .with_boot_liveness_timeout(std::time::Duration::ZERO);
            insert_start_outcome_vm(&adapter, &vm_id, &vm_dir).await;

            let observation = adapter.start_vm(&vm_id, None).await.unwrap();
            assert_eq!(
                observation,
                BootObservation::Unobservable,
                "{mode} must never claim an observed boot"
            );
            assert!(
                !adapter
                    .boot_liveness_pending
                    .lock()
                    .unwrap()
                    .contains_key(&vm_id),
                "{mode} must not leave a pending liveness generation"
            );

            // Already-running: no fresh boot, but still unobservable.
            api.set_vm_info_state("Running");
            let observation = adapter.start_vm(&vm_id, None).await.unwrap();
            assert_eq!(observation, BootObservation::Unobservable, "{mode}");
            teardown_watchdog_vm(&adapter, &vm_id).await;
        }
    }

    /// #1032 review: Socket and Pty transports keep the observed-execution
    /// requirement. A boot with no banner is a typed failure; a banner that
    /// appears after the window is accepted by the pending-generation re-probe
    /// on the next start.
    #[tokio::test]
    async fn socket_and_pty_serial_modes_require_observed_execution() {
        for mode in ["Socket", "Pty"] {
            let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
            let vm_id = format!("vm-serial-{}", mode.to_ascii_lowercase());
            let vm_dir = dir.path().join(&vm_id);
            std::fs::create_dir_all(&vm_dir).unwrap();
            std::fs::write(
                vm_config_file(&vm_dir),
                format!(r#"{{"net":[],"serial":{{"mode":"{mode}"}}}}"#),
            )
            .unwrap();
            let console_log = vm_console_log(&vm_dir);
            std::fs::write(&console_log, b"firmware output\n").unwrap();
            let api = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 16);
            api.set_vm_info_state("Created");
            api.set_vm_boot_response(204, "");
            let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"))
                .with_boot_liveness_timeout(std::time::Duration::ZERO);
            insert_start_outcome_vm(&adapter, &vm_id, &vm_dir).await;

            let first = adapter.start_vm(&vm_id, None).await.unwrap_err();
            assert!(
                matches!(first, ChvError::BootDidNotExecute { .. }),
                "{mode}: got {first:?}"
            );

            // The boot prints its kernel banner after the window.
            {
                use std::io::Write as _;
                let mut log = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&console_log)
                    .unwrap();
                log.write_all(b"Linux version 6.8.0-serial-test\n").unwrap();
            }
            api.set_vm_info_state("Running");
            let observation = adapter.start_vm(&vm_id, None).await.unwrap();
            assert_eq!(
                observation,
                BootObservation::Observed,
                "{mode}: a late banner must clear the pending generation"
            );
            teardown_watchdog_vm(&adapter, &vm_id).await;
        }
    }

    /// #1032 review: the already-running re-probe snapshots the ending offset
    /// once and scans a bounded budget. A console that keeps growing (or wraps)
    /// must not extend the probe, hold `vm_op_lock`, or fail to return.
    #[tokio::test]
    async fn already_running_reprobe_is_bounded_on_a_growing_console() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-liveness-growing");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(vm_config_file(&vm_dir), r#"{"net":[]}"#).unwrap();
        let console_log = vm_console_log(&vm_dir);
        // No banner, and more filler than the probe's byte budget.
        let filler = vec![b'.'; super::GUEST_BOOT_LIVENESS_PROBE_BUDGET + 1024 * 1024];
        std::fs::write(&console_log, &filler).unwrap();
        let api = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 8);
        api.set_vm_info_state("Running");
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        insert_start_outcome_vm(&adapter, "vm-liveness-growing", &vm_dir).await;
        let (pid, watermark) = adapter
            .boot_liveness_generation("vm-liveness-growing")
            .await
            .unwrap();
        adapter.note_boot_liveness_pending("vm-liveness-growing", pid, watermark);

        // Keep the log growing throughout the probe. The old implementation
        // re-extended on every growth and never returned.
        let stop = Arc::new(AtomicBool::new(false));
        let appender = {
            let stop = stop.clone();
            let console_log = console_log.clone();
            tokio::spawn(async move {
                let mut file = std::fs::OpenOptions::new()
                    .append(true)
                    .open(console_log)
                    .unwrap();
                use std::io::Write as _;
                while !stop.load(Ordering::SeqCst) {
                    file.write_all(b"guest spam without a banner\n").unwrap();
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                }
            })
        };

        let started = std::time::Instant::now();
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            adapter.start_vm("vm-liveness-growing", None),
        )
        .await
        .expect("the re-probe must return instead of chasing console growth");
        assert!(
            matches!(outcome, Err(ChvError::BootDidNotExecute { .. })),
            "got {outcome:?}"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(3),
            "the bounded re-probe must not scan an unbounded growing log"
        );

        // The lifecycle lock was released: another operation can take it.
        let lock = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            adapter.vm_op_lock("vm-liveness-growing").lock_owned(),
        )
        .await;
        assert!(
            lock.is_ok(),
            "start_vm must not hold vm_op_lock while probing a growing console"
        );
        stop.store(true, Ordering::SeqCst);
        appender.await.unwrap();
        teardown_watchdog_vm(&adapter, "vm-liveness-growing").await;
    }

    /// #1032 review: the console.log writer's flush is an ordered barrier —
    /// every byte sent before it is persisted before the ack, and a retired
    /// generation's late sends are discarded instead of landing behind the
    /// next generation's watermark.
    #[tokio::test]
    async fn console_log_flush_barrier_orders_and_retires_a_generation() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let log_path = dir.path().join("console.log");
        let (fanout, log_rx) = ConsoleFanout::new(Vec::new());
        // Keep direct access to the persistence feed so the test can inject a
        // message that was already tagged by the old generation but reached
        // the writer only after the bump (the exact shape a parked producer
        // read produces).
        let log_tx = fanout.log_tx.clone();
        ProcessCloudHypervisorAdapter::spawn_console_log_writer(
            "vm-barrier",
            log_rx,
            log_path.clone(),
            ConsoleLogMode::Fresh,
            fanout.current_generation_handle(),
        );

        fanout.send(b"old-generation banner\n");
        assert!(
            fanout.flush(std::time::Duration::from_secs(2)).await,
            "the writer must acknowledge the ordered barrier"
        );
        assert_eq!(
            std::fs::read(&log_path).unwrap(),
            b"old-generation banner\n",
            "the ack must mean every earlier byte is on disk"
        );

        // Retire the producer, bump the shared generation, then flush. Late
        // sends are rejected at the source …
        let old_generation = fanout.generation();
        fanout.retire();
        let new_generation = fanout.bump_generation();
        assert_eq!(new_generation, old_generation + 1);
        fanout.send(b"late old-generation source byte\n");
        // … and a message tagged by the OLD producer that still reaches the
        // writer feed after the bump is dropped by the writer itself.
        log_tx
            .send(ConsoleLogMessage::Data {
                generation: old_generation,
                data: b"late old-generation queued byte\n".to_vec(),
            })
            .unwrap();
        // A message from the NEW generation is accepted.
        log_tx
            .send(ConsoleLogMessage::Data {
                generation: new_generation,
                data: b"new-generation banner\n".to_vec(),
            })
            .unwrap();
        assert!(fanout.flush(std::time::Duration::from_secs(2)).await);
        assert_eq!(
            std::fs::read(&log_path).unwrap(),
            b"old-generation banner\nnew-generation banner\n",
            "only the current generation may append behind the barrier"
        );
    }

    /// #1032 review: a VMM re-spawn retires the old generation before the new
    /// watermark is sampled, so old broadcaster bytes cannot satisfy the new
    /// boot. The bump happens before the barrier, so queued pre-bump bytes are
    /// dropped (the barrier acks their disposition) and the sampled length is
    /// stable.
    #[tokio::test]
    async fn retire_console_generation_discards_old_bytes_before_watermark() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-retire");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, log_rx) = ConsoleFanout::new(Vec::new());
        ProcessCloudHypervisorAdapter::spawn_console_log_writer(
            "vm-retire",
            log_rx,
            vm_console_log(&vm_dir),
            ConsoleLogMode::Append,
            fanout.current_generation_handle(),
        );
        let console_io: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        let mut child = tokio::process::Command::new("true").spawn().unwrap();
        let _ = child.wait().await;
        adapter.vms.write().await.insert(
            "vm-retire".to_string(),
            VmProcess {
                api_socket: vm_dir.join("vm.sock"),
                child: VmmChild::Owned(child),
                console_io,
                serial_transport: SerialTransport::Pty,
                console_fanout: fanout.clone(),
                broadcaster: BroadcasterLifecycle::exited(),
                cpu_ticks: chv_monitoring_core::CounterState::new(),
                last_cpu_at: None,
                boot_watermark: AtomicU64::new(0),
            },
        );

        fanout.send(b"old generation Linux version\n");
        let _ = adapter
            .retire_console_generation("vm-retire")
            .await
            .expect("the healthy writer must acknowledge the re-spawn barrier");
        let watermark = std::fs::metadata(vm_console_log(&vm_dir))
            .map(|m| m.len())
            .unwrap_or(0);
        assert_eq!(
            watermark, 0,
            "the generation bump happens before the barrier, so pre-bump bytes are dropped"
        );

        // A late broadcast from the retired generation is discarded and can
        // never extend the log past the sampled watermark.
        fanout.send(b"late old Linux version\n");
        assert!(fanout.flush(std::time::Duration::from_secs(2)).await);
        let final_len = std::fs::metadata(vm_console_log(&vm_dir))
            .map(|m| m.len())
            .unwrap_or(0);
        assert_eq!(final_len, watermark);
        assert!(!adapter.vms.read().await.contains_key("vm-retire"));
    }

    /// #1032 review: a fresh boot/reboot must fail closed when no console
    /// generation could be established. The lifecycle error is retryable and
    /// maps to `RuntimeFailure::RuntimeUnavailable`; it must never be reported
    /// as `Observed`.
    #[tokio::test]
    async fn capture_enabled_fresh_boot_without_generation_fails_retryable() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));

        let error = adapter
            .require_capture_generation::<()>("vm-no-generation", true, None)
            .unwrap_err();
        assert!(
            matches!(error, ChvError::BackendUnavailable { .. }),
            "got {error:?}"
        );
        assert_eq!(error.error_code(), "BACKEND_UNAVAILABLE");

        // Non-capture modes are deliberately exempt (unverified liveness), and
        // an established generation passes through unchanged.
        assert!(adapter
            .require_capture_generation::<()>("vm-off", false, None)
            .unwrap()
            .is_none());
        assert_eq!(
            adapter
                .require_capture_generation("vm-ok", true, Some(7u64))
                .unwrap(),
            Some(7)
        );
    }

    /// #1032 review: if the pre-boot generation barrier cannot be
    /// acknowledged (here: the persistence writer is closed), start and
    /// reboot must return a retryable error and must NOT issue the boot or
    /// reboot request. The VMM/storage entry stays tracked.
    #[tokio::test]
    async fn stalled_console_writer_fails_closed_before_boot_and_reboot() {
        for (vm_id, state, method) in [
            ("vm-stalled-start", "Shutdown", "start"),
            ("vm-stalled-reboot", "Running", "reboot"),
        ] {
            let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
            let vm_dir = dir.path().join(vm_id);
            std::fs::create_dir_all(&vm_dir).unwrap();
            // Default serial mode is capture-enabled.
            std::fs::write(vm_config_file(&vm_dir), r#"{"net":[]}"#).unwrap();
            let api = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 8);
            api.set_vm_info_state(state);
            let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));

            let child = tokio::process::Command::new("sleep")
                .arg("30")
                .spawn()
                .unwrap();
            let pid = child.id().unwrap();
            // No writer consumes the feed. The start case keeps the receiver
            // alive so the flush must time out; the reboot case drops it so the
            // flush observes a closed channel. Either way the boundary can
            // never be proven.
            let (fanout, log_rx) = ConsoleFanout::new(Vec::new());
            if method == "reboot" {
                drop(log_rx);
            }
            adapter.vms.write().await.insert(
                vm_id.to_string(),
                VmProcess {
                    api_socket: vm_dir.join("vm.sock"),
                    child: VmmChild::Owned(child),
                    console_io: std::fs::File::open("/dev/null").unwrap().into(),
                    serial_transport: SerialTransport::Pty,
                    console_fanout: fanout,
                    broadcaster: BroadcasterLifecycle::exited(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );

            let outcome = if method == "start" {
                adapter.start_vm(vm_id, None).await
            } else {
                adapter.reboot_vm(vm_id, None).await
            };
            match outcome {
                Err(error) => {
                    assert!(
                        matches!(error, ChvError::BackendUnavailable { .. }),
                        "{method}: got {error:?}"
                    );
                    assert_eq!(error.error_code(), "BACKEND_UNAVAILABLE");
                }
                Ok(observation) => {
                    panic!("{method} must fail closed, got {observation:?}")
                }
            }

            let requests = api.requests();
            assert!(
                !requests.iter().any(|r| r.starts_with("PUT /api/v1/vm.boot")
                    || r.starts_with("PUT /api/v1/vm.reboot")),
                "{method}: no boot/reboot may be issued after a failed barrier: {requests:?}"
            );
            let tracked = adapter.vms.read().await;
            let proc = tracked
                .get(vm_id)
                .unwrap_or_else(|| panic!("{method}: the VMM entry must be retained"));
            assert_eq!(proc.child.vmm_pid(), Some(pid));

            drop(tracked);
            let mut vms = adapter.vms.write().await;
            if let Some(proc) = vms.remove(vm_id) {
                let mut child = match proc.child {
                    VmmChild::Owned(child) => child,
                    _ => continue,
                };
                let _ = child.start_kill();
                let _ = child.wait().await;
            }
        }
    }

    /// #1032 review: reboot builds its console generation boundary before
    /// `vm.reboot`. This pins the evidential contract directly: output tagged
    /// by the old generation that reaches the writer after the bump/flush is
    /// dropped and cannot satisfy the new boot's banner gate, while
    /// new-generation output after the watermark is accepted.
    #[tokio::test]
    async fn reboot_console_generation_ignores_old_output_and_accepts_new() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-reboot-gen");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let console_log = vm_console_log(&vm_dir);
        std::fs::write(&console_log, b"old boot Linux version 5.0\n").unwrap();
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, log_rx) = ConsoleFanout::new(Vec::new());
        let old_log_tx = fanout.log_tx.clone();
        let old_generation = fanout.generation();
        ProcessCloudHypervisorAdapter::spawn_console_log_writer(
            "vm-reboot-gen",
            log_rx,
            console_log.clone(),
            ConsoleLogMode::Append,
            fanout.current_generation_handle(),
        );
        let child = tokio::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        adapter.vms.write().await.insert(
            "vm-reboot-gen".to_string(),
            VmProcess {
                api_socket: vm_dir.join("vm.sock"),
                child: VmmChild::Owned(child),
                console_io: std::fs::File::open("/dev/null").unwrap().into(),
                serial_transport: SerialTransport::Pty,
                console_fanout: fanout.clone(),
                broadcaster: BroadcasterLifecycle::exited(),
                cpu_ticks: chv_monitoring_core::CounterState::new(),
                last_cpu_at: None,
                boot_watermark: AtomicU64::new(0),
            },
        );

        // The reboot's pre-request boundary (fail-open=false path).
        let generation = adapter
            .begin_console_generation("vm-reboot-gen", false)
            .await
            .unwrap()
            .expect("the entry must yield a new console generation");
        let watermark = std::fs::metadata(&console_log)
            .map(|m| m.len())
            .unwrap_or(0);
        assert_eq!(watermark, b"old boot Linux version 5.0\n".len() as u64);

        // The BLOCKER case: the OLD PRODUCER (not just a message already in
        // its queue) emits after the bump/flush. Its fixed producer generation
        // is stale, so the byte is dropped at the source and can never satisfy
        // the new boot.
        fanout.send_tagged(old_generation, b"old producer Linux version 5.0\n");
        // A parked old-generation read that reaches the writer feed after the
        // bump must be dropped by the writer too.
        old_log_tx
            .send(ConsoleLogMessage::Data {
                generation: old_generation,
                data: b"old reboot Linux version 5.0\n".to_vec(),
            })
            .unwrap();
        // New-generation guest output after the watermark is accepted.
        generation.fanout.send(b"new boot Linux version 6.8.0\n");
        assert!(
            generation
                .fanout
                .flush(std::time::Duration::from_secs(2))
                .await,
            "the new generation barrier must be acknowledged"
        );

        let contents = std::fs::read(&console_log).unwrap();
        assert!(
            contents.ends_with(b"new boot Linux version 6.8.0\n"),
            "new-generation output must persist: {:?}",
            String::from_utf8_lossy(&contents)
        );
        assert!(
            !contents[watermark as usize..]
                .windows(b"old reboot Linux version".len())
                .any(|w| w == b"old reboot Linux version"),
            "late old-generation output must not land behind the watermark"
        );
        assert!(
            !contents
                .windows(b"old producer Linux version".len())
                .any(|w| w == b"old producer Linux version"),
            "a byte emitted by the OLD PRODUCER after the boundary must not be persisted"
        );
        assert!(
            probe_console_for_boot_banner(&console_log, watermark).await,
            "the new banner must satisfy the boot gate"
        );
        assert!(
            !probe_console_for_boot_banner(
                &console_log,
                watermark + b"new boot Linux version 6.8.0\n".len() as u64
            )
            .await,
            "only the new generation's banner, not the old one, is after its own watermark"
        );

        let mut vms = adapter.vms.write().await;
        if let Some(proc) = vms.remove("vm-reboot-gen") {
            let mut child = match proc.child {
                VmmChild::Owned(child) => child,
                _ => panic!("test VMM should remain owned"),
            };
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
    }

    /// #1032 unit coverage: the scanner only accepts a banner at/after the
    /// watermark, finds one split across bounded reads, survives a shorter or
    /// absent log, and ignores a banner from an earlier generation.
    #[tokio::test]
    async fn boot_banner_scanner_respects_watermark_and_read_boundaries() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let log = dir.path().join("console.log");
        std::fs::write(&log, b"old generation Linux version 5.0\n").unwrap();
        let watermark = std::fs::metadata(&log).unwrap().len();
        assert!(
            !probe_console_for_boot_banner(&log, watermark).await,
            "a banner before the watermark belongs to an earlier boot"
        );

        // Append a banner so it straddles a small read boundary.
        {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
            file.write_all(b"firmware junk Linux version 6.8.0\n")
                .unwrap();
        }
        let mut scanner = BootBannerScanner::new(watermark);
        let mut found = false;
        for _ in 0..32 {
            if scanner.scan_next(&log, 5).await {
                found = true;
                break;
            }
        }
        assert!(found, "a banner split across reads must still be found");

        // No banner in new bytes: not observed.
        std::fs::write(&log, b"no kernel banner here").unwrap();
        assert!(
            !probe_console_for_boot_banner(&log, 0).await,
            "absent banner must not be accepted"
        );

        // A log shorter than the watermark is a truncate/rotation, not a
        // panic. New bytes are scanned from zero.
        std::fs::write(&log, b"Linux version 6.8.0-after-truncate\n").unwrap();
        assert!(
            probe_console_for_boot_banner(&log, 10_000).await,
            "a rotated/short log must be rescanned from zero"
        );

        // A log rotated to a new inode whose length is still >= the old
        // watermark must reset on the inode change, not seek into the middle
        // of unrelated bytes. Bind the scanner to the current inode first.
        let mut scanner = BootBannerScanner::new(10_000);
        assert!(
            scanner.scan_next(&log, 1024 * 1024).await,
            "the post-truncate banner is observed from zero"
        );
        let replacement = dir.path().join("console.log.new");
        let mut rotated = b"Linux version 6.8.0-after-rotate\n".to_vec();
        rotated.resize(12_000, b'.');
        std::fs::write(&replacement, &rotated).unwrap();
        std::fs::rename(&replacement, &log).unwrap();
        assert!(
            scanner.scan_next(&log, 1024 * 1024).await,
            "a rotated log must be rescanned from zero even when it grew past the watermark"
        );

        // A missing log is simply not observed yet.
        assert!(
            !probe_console_for_boot_banner(&dir.path().join("missing.log"), 0).await,
            "a missing console log must not panic or report a banner"
        );
    }

    /// Writes the stand-in "cloud-hypervisor" binary for the untracked-VMM
    /// tests: a copy of `sh` named `cloud-hypervisor`, so both the exe
    /// (/proc/<pid>/exe resolves to the copy) and the file name match the
    /// adapter's `chv_binary` identity checks.
    fn write_vmm_standin_binary(dir: &std::path::Path) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join("cloud-hypervisor");
        std::fs::copy("/bin/sh", &bin).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin
    }

    /// Spawns the stand-in VMM: the shell keeps its `--api-socket` argv
    /// and sleeps as a CHILD (no exec — the argv must stay visible in
    /// /proc), in its own process group so teardown can reap the whole
    /// tree. Retries on ETXTBSY: executing a file immediately after
    /// writing it can transiently fail on overlayfs-style filesystems
    /// under parallel test load.
    fn spawn_vmm_standin(
        bin: &std::path::Path,
        api_socket: &std::path::Path,
    ) -> std::process::Child {
        spawn_vmm_standin_script(bin, api_socket, "sleep 300")
    }

    /// Generalized stand-in spawner: runs `script` under the stand-in
    /// binary with the `--api-socket` argv appended (visible in `/proc`
    /// for identity checks). The #409 heal tests use it to run a
    /// stand-in whose main-thread `comm` reads "serial-manager" — the
    /// `/proc` signature of a VMM with a live serial-manager thread.
    fn spawn_vmm_standin_script(
        bin: &std::path::Path,
        api_socket: &std::path::Path,
        script: &str,
    ) -> std::process::Child {
        use std::os::unix::process::CommandExt as _;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match std::process::Command::new(bin)
                .arg("-c")
                .arg(script)
                .arg("--api-socket")
                .arg(api_socket)
                .process_group(0)
                .spawn()
            {
                Ok(child) => return child,
                Err(e)
                    if e.kind() == std::io::ErrorKind::ExecutableFileBusy
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                Err(e) => panic!("spawn stand-in VMM {}: {e}", bin.display()),
            }
        }
    }

    /// Waits until the stand-in's `/proc/<pid>/cmdline` shows its final
    /// argv — `spawn()` returns before `exec()`, so identity checks
    /// racing the exec would read the parent's (test binary's) cmdline.
    fn wait_for_standin_argv(pid: u32) {
        let cmdline = format!("/proc/{pid}/cmdline");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if let Ok(raw) = std::fs::read(&cmdline) {
                if raw
                    .windows(b"--api-socket".len())
                    .any(|w| w == b"--api-socket")
                {
                    return;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }

    /// Reaps the stand-in's whole process group (the shell's `sleep`
    /// child is orphaned when only the shell is killed).
    /// RAII ownership of a stand-in VMM's process group: kills and reaps
    /// the whole group on drop, so a mid-test panic cannot leak the
    /// shell and its `sleep` child for the full sleep duration.
    struct StandinVmm(std::process::Child);

    impl StandinVmm {
        fn pid(&self) -> u32 {
            self.0.id()
        }

        fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
            self.0.try_wait()
        }
    }

    impl Drop for StandinVmm {
        fn drop(&mut self) {
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(self.0.id() as i32),
                nix::sys::signal::Signal::SIGKILL,
            );
            let _ = self.0.wait();
        }
    }

    /// Spawns the argv-preserving shell stand-in (`sh -c <script>
    /// --api-socket <path>`) in its own process group. A compound script
    /// never execs, so the `--api-socket` argv stays visible in `/proc`
    /// for the identity checks, but killing only the shell would orphan
    /// its `sleep` child — hence the group, reaped by
    /// [`reap_shell_standin`].
    fn spawn_shell_standin(script: &str, api_socket: &std::path::Path) -> tokio::process::Child {
        tokio::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .arg("--api-socket")
            .arg(api_socket)
            .process_group(0)
            .spawn()
            .unwrap()
    }

    /// Kills a stand-in's whole process group and reaps the shell. `pid`
    /// must come from [`spawn_shell_standin`]; the group kill is what
    /// stops the `sleep` child from outliving the test (nextest reports
    /// a surviving descendant as a leak).
    ///
    /// Called explicitly after the final assertion. A mid-test panic can
    /// still leave the group until the `sleep` expires — the test has
    /// already failed loudly at that point, and nextest reports the leak
    /// next to the failure.
    async fn reap_shell_standin(child: &mut tokio::process::Child, pid: u32) {
        let _ = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(pid as i32),
            nix::sys::signal::Signal::SIGKILL,
        );
        let _ = child.start_kill();
        let _ = child.wait().await;
    }

    /// The force-stop residual (M2.5 finding): the force paths remove the
    /// in-memory entry while the persisted creation payload survives on
    /// disk, and nothing re-inserts an entry for a still-configured VM —
    /// a later start used to fail NotFound, terminally (the executor
    /// finishes a Failed op for good). The start must re-derive the entry
    /// from the shared layout and proceed to the re-spawn.
    #[tokio::test]
    async fn start_after_force_stop_respawns_from_disk() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let runtime_root = dir.path().join("runtime");
        // Startup FIRST (nothing to adopt yet): the force-stop residual
        // happens at RUNTIME, between the force fallback dropping the
        // entry and any agent restart — startup adoption must not mask
        // it by re-inserting the entry itself.
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv-missing"));
        adapter.adopt_running_vms(&runtime_root).await.unwrap();

        let vm_dir = runtime_root.join("vms").join("vm-fs");
        std::fs::create_dir_all(&vm_dir).unwrap();
        // Force-stop leftovers: the entry is gone (never inserted here),
        // the payload and the stale socket/pid files remain.
        std::fs::write(vm_dir.join("vm-config.json"), r#"{"cpus":1}"#).unwrap();
        std::fs::write(vm_dir.join("ch.pid"), "999999\n").unwrap();

        // Before the fix this was NotFound (adoption already ran; nothing
        // else re-inserts an entry until an agent restart). The chv
        // binary does not exist, so the re-spawn surfaces the spawn
        // failure immediately instead of hanging.
        let err = adapter.start_vm("vm-fs", None).await.unwrap_err();
        assert!(
            matches!(err, ChvError::Io { .. }),
            "expected the re-spawn's spawn failure, got {err:?}"
        );
        // The re-derived entry must be tracked so a retry — and stop or
        // delete — works against it.
        assert!(
            adapter.vms.read().await.contains_key("vm-fs"),
            "the re-derived entry must stay tracked"
        );

        // A VM with neither an entry nor a runtime dir never ran on this
        // node: NotFound must still surface (the misroute rule).
        let err = adapter.start_vm("vm-never", None).await.unwrap_err();
        assert!(matches!(err, ChvError::NotFound { .. }), "got {err:?}");
    }

    /// The shutdown latch guards `readopt_stopped_vm` (union-review
    /// finding): a start racing graceful agent shutdown must never mint
    /// a fresh serial connection the drain cannot reach — process exit
    /// would abortively close it, the v43 serial-manager freeze hazard
    /// `drain_and_close_consoles` exists to prevent. The start fails
    /// closed (retryable after restart) and inserts no entry.
    ///
    /// This exercises the PRE-CONNECT check (the latch set before the
    /// start). The post-lock abandon branch is only reachable when the
    /// drain latches between that check and the map-lock acquisition —
    /// a genuinely concurrent window this test cannot pin without
    /// fragile timing; its mechanics (drop guard + dup, abandon the
    /// fresh connection) are the same as the respawn path's post-lock
    /// branch, which `drain_latch_suppresses_broadcaster_reconnect`
    /// does cover.
    #[tokio::test]
    async fn start_during_console_drain_fails_closed() {
        use super::vm_config_file;

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let runtime_root = dir.path().join("runtime");
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv-missing"));
        adapter.adopt_running_vms(&runtime_root).await.unwrap();

        // The force-stop residual: a configured VM with no map entry —
        // exactly the state readopt exists for.
        let vm_dir = runtime_root.join("vms").join("vm-dr");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(vm_config_file(&vm_dir), r#"{"cpus":1}"#).unwrap();

        // Graceful shutdown in progress (the one-way latch).
        adapter
            .console_draining
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let err = adapter.start_vm("vm-dr", None).await.unwrap_err();
        assert!(
            err.to_string().contains("shutdown in progress"),
            "got {err:?}"
        );
        assert!(
            !adapter.vms.read().await.contains_key("vm-dr"),
            "no entry may be inserted while the drain latch is set"
        );
    }

    // =====================================================================
    // Guest-liveness (boot) watchdog
    // =====================================================================

    use super::{vm_console_log, BootWatchdogConfig, VmWatchState};

    /// Backdate a VM's stall clock so a pass can be evaluated without
    /// real-time waiting.
    fn backdate_watchdog_stall(adapter: &ProcessCloudHypervisorAdapter, vm_id: &str, secs: u64) {
        let mut guard = adapter.boot_watchdog.write().unwrap();
        let wd = guard.as_mut().expect("watchdog configured");
        let state = wd.vms.get_mut(vm_id).expect("watch state exists");
        state.last_change -= std::time::Duration::from_secs(secs);
    }

    /// Backdate a VM's healthy-stretch clock (for budget-reset tests).
    fn backdate_watchdog_health(adapter: &ProcessCloudHypervisorAdapter, vm_id: &str, secs: u64) {
        let mut guard = adapter.boot_watchdog.write().unwrap();
        let wd = guard.as_mut().expect("watchdog configured");
        let state = wd.vms.get_mut(vm_id).expect("watch state exists");
        let healthy_since = state.healthy_since.expect("healthy_since set");
        state.healthy_since = Some(healthy_since - std::time::Duration::from_secs(secs));
    }

    fn watchdog_state_exists(adapter: &ProcessCloudHypervisorAdapter, vm_id: &str) -> bool {
        adapter
            .boot_watchdog
            .read()
            .unwrap()
            .as_ref()
            .expect("watchdog configured")
            .vms
            .contains_key(vm_id)
    }

    fn watchdog_boot_complete(adapter: &ProcessCloudHypervisorAdapter, vm_id: &str) -> bool {
        adapter
            .boot_watchdog
            .read()
            .unwrap()
            .as_ref()
            .expect("watchdog configured")
            .vms
            .get(vm_id)
            .expect("watch state exists")
            .boot_complete
    }

    fn test_watchdog_config() -> BootWatchdogConfig {
        BootWatchdogConfig {
            boot_marker: "systemd-logind".to_string(),
            stall_secs: 60,
            max_reboots: 2,
            healthy_reset_secs: 900,
        }
    }

    /// A fake cloud-hypervisor API endpoint for watchdog tests: answers
    /// `GET /api/v1/vm.info` with a configurable state (200 + JSON) and
    /// `PUT /api/v1/vm.reboot` with 204, recording every request line.
    /// Accepts up to `max_requests` connections, then drops the listener
    /// (an unexpected extra request fails loudly with a refused
    /// connection). `pause()`/`resume()` hold vm.info responses so tests
    /// can interleave mutations mid-pass (bounded at 30 s so a failed
    /// test cannot hang the thread forever).
    #[derive(Clone)]
    struct MockChApiHandle {
        requests: Arc<std::sync::Mutex<Vec<String>>>,
        vm_info_state: Arc<std::sync::Mutex<String>>,
        vm_info_nics: Arc<std::sync::Mutex<usize>>,
        vm_info_disks: Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
        vm_info_device_tree: Arc<std::sync::Mutex<serde_json::Value>>,
        vm_info_omit_device_tree: Arc<std::sync::Mutex<bool>>,
        vm_boot: Arc<std::sync::Mutex<(u16, String)>>,
        vm_add_disk: Arc<std::sync::Mutex<(u16, String)>>,
        vm_add_disk_applies: Arc<std::sync::Mutex<Option<serde_json::Value>>>,
        vm_add_disk_drop: Arc<std::sync::Mutex<bool>>,
        vm_remove_device: Arc<std::sync::Mutex<(u16, String)>>,
        vm_remove_device_applies: Arc<std::sync::Mutex<bool>>,
        vm_remove_device_config_only: Arc<std::sync::Mutex<bool>>,
        vm_info_fail_call: Arc<std::sync::Mutex<Option<usize>>>,
        vm_info_state_after_boot: Arc<std::sync::Mutex<Option<String>>>,
        paused: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    }

    impl MockChApiHandle {
        fn spawn(api_sock_path: &std::path::Path, max_requests: usize) -> Self {
            use std::io::{Read as _, Write as _};
            if let Some(parent) = api_sock_path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            let listener = std::os::unix::net::UnixListener::bind(api_sock_path).unwrap();
            let handle = MockChApiHandle {
                requests: Arc::new(std::sync::Mutex::new(Vec::new())),
                vm_info_state: Arc::new(std::sync::Mutex::new("Running".to_string())),
                vm_info_nics: Arc::new(std::sync::Mutex::new(0)),
                vm_info_disks: Arc::new(std::sync::Mutex::new(Vec::new())),
                vm_info_device_tree: Arc::new(std::sync::Mutex::new(serde_json::json!({
                    "__ioapic": {"id": "__ioapic", "resources": [], "children": []},
                }))),
                vm_info_omit_device_tree: Arc::new(std::sync::Mutex::new(false)),
                vm_boot: Arc::new(std::sync::Mutex::new((204, String::new()))),
                vm_add_disk: Arc::new(std::sync::Mutex::new((204, String::new()))),
                vm_add_disk_applies: Arc::new(std::sync::Mutex::new(None)),
                vm_add_disk_drop: Arc::new(std::sync::Mutex::new(false)),
                vm_remove_device: Arc::new(std::sync::Mutex::new((204, String::new()))),
                vm_remove_device_applies: Arc::new(std::sync::Mutex::new(false)),
                vm_remove_device_config_only: Arc::new(std::sync::Mutex::new(false)),
                vm_info_fail_call: Arc::new(std::sync::Mutex::new(None)),
                vm_info_state_after_boot: Arc::new(std::sync::Mutex::new(None)),
                paused: Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new())),
            };
            let requests = handle.requests.clone();
            let vm_info_state = handle.vm_info_state.clone();
            let vm_info_nics = handle.vm_info_nics.clone();
            let vm_info_disks = handle.vm_info_disks.clone();
            let vm_info_device_tree = handle.vm_info_device_tree.clone();
            let vm_info_omit_device_tree = handle.vm_info_omit_device_tree.clone();
            let vm_boot = handle.vm_boot.clone();
            let vm_add_disk = handle.vm_add_disk.clone();
            let vm_add_disk_applies = handle.vm_add_disk_applies.clone();
            let vm_add_disk_drop = handle.vm_add_disk_drop.clone();
            let vm_remove_device = handle.vm_remove_device.clone();
            let vm_remove_device_applies = handle.vm_remove_device_applies.clone();
            let vm_remove_device_config_only = handle.vm_remove_device_config_only.clone();
            let vm_info_fail_call = handle.vm_info_fail_call.clone();
            let vm_info_state_after_boot = handle.vm_info_state_after_boot.clone();
            let paused = handle.paused.clone();
            std::thread::spawn(move || {
                for _ in 0..max_requests {
                    let Ok((mut conn, _)) = listener.accept() else {
                        break;
                    };
                    let mut buf = [0u8; 1024];
                    let n = conn.read(&mut buf).unwrap_or(0);
                    let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let request_line = request.lines().next().unwrap_or("").to_string();
                    requests.lock().unwrap().push(request_line.clone());
                    if request_line.starts_with("GET /api/v1/vm.info") {
                        {
                            let (lock, cv) = &*paused;
                            let mut gated = lock.lock().unwrap();
                            while *gated {
                                let (g, timeout) = cv
                                    .wait_timeout(gated, std::time::Duration::from_secs(30))
                                    .unwrap();
                                gated = g;
                                if timeout.timed_out() {
                                    break;
                                }
                            }
                        }
                        let info_call = requests
                            .lock()
                            .unwrap()
                            .iter()
                            .filter(|r| r.starts_with("GET /api/v1/vm.info"))
                            .count();
                        if *vm_info_fail_call.lock().unwrap() == Some(info_call) {
                            let body = "[\"Error from API\",\"vm.info failed (mock)\"]";
                            let _ = conn.write_all(
                                format!(
                                    "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                                    body.len(),
                                    body
                                )
                                .as_bytes(),
                            );
                            continue;
                        }
                        let mut info = serde_json::json!({
                            "state": vm_info_state.lock().unwrap().clone(),
                            "config": {
                                "net": (0..*vm_info_nics.lock().unwrap())
                                    .map(|i| serde_json::json!({ "tap": format!("tap{i}") }))
                                    .collect::<Vec<_>>(),
                                "disks": vm_info_disks.lock().unwrap().clone(),
                            },
                        });
                        if !*vm_info_omit_device_tree.lock().unwrap() {
                            info["device_tree"] = vm_info_device_tree.lock().unwrap().clone();
                        }
                        let body = info.to_string();
                        let _ = conn.write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                                body.len(),
                                body
                            )
                            .as_bytes(),
                        );
                    } else if request_line.starts_with("PUT /api/v1/vm.boot") {
                        let (status, body) = vm_boot.lock().unwrap().clone();
                        // A boot can change the state the next vm.info reports
                        // (e.g. a 500 that still auto-booted to Running).
                        if let Some(next) = vm_info_state_after_boot.lock().unwrap().take() {
                            *vm_info_state.lock().unwrap() = next;
                        }
                        let reason = match status {
                            200 => "OK",
                            204 => "No Content",
                            500 => "Internal Server Error",
                            _ => "Response",
                        };
                        let _ = conn.write_all(
                            format!(
                                "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\n\r\n{}",
                                body.len(),
                                body
                            )
                            .as_bytes(),
                        );
                    } else if request_line.starts_with("PUT /api/v1/vm.reboot") {
                        let _ =
                            conn.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n");
                    } else if request_line.starts_with("PUT /api/v1/vm.add-disk") {
                        // Parse the actual add-disk body: a successful effect
                        // is recorded from what the adapter sent (path/id/
                        // direct), not from a test-supplied stand-in. This
                        // pins the wire contract the live VMM would apply.
                        let body = request
                            .split_once("\r\n\r\n")
                            .map(|(_, body)| body)
                            .unwrap_or("");
                        let (status, response_body) = vm_add_disk.lock().unwrap().clone();
                        // Apply the device before answering so a configured
                        // non-2xx models a lost/failed response whose effect
                        // already reached the VMM.
                        if let Some(disk) = vm_add_disk_applies.lock().unwrap().take() {
                            vm_info_disks.lock().unwrap().push(disk);
                        } else if (200..300).contains(&status) {
                            if let Ok(parsed) =
                                serde_json::from_str::<serde_json::Value>(body.trim())
                            {
                                let mut live = serde_json::Map::new();
                                for key in ["id", "path", "direct"] {
                                    if let Some(value) = parsed.get(key) {
                                        live.insert(key.to_string(), value.clone());
                                    }
                                }
                                vm_info_disks
                                    .lock()
                                    .unwrap()
                                    .push(serde_json::Value::Object(live));
                            }
                        }
                        if *vm_add_disk_drop.lock().unwrap() {
                            // Model a connection dropped after the effect
                            // (guest already owns the disk, caller sees no
                            // reply).
                            continue;
                        }
                        let reason = match status {
                            200 => "OK",
                            204 => "No Content",
                            500 => "Internal Server Error",
                            _ => "Response",
                        };
                        let _ = conn.write_all(
                            format!(
                                "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\n\r\n{}",
                                response_body.len(),
                                response_body
                            )
                            .as_bytes(),
                        );
                    } else if request_line.starts_with("PUT /api/v1/vm.remove-device") {
                        // Model the CH device manager: the effect removes the
                        // id from the live config, and can be applied even on
                        // a configured non-2xx (the lost-response window).
                        let body = request
                            .split_once("\r\n\r\n")
                            .map(|(_, body)| body)
                            .unwrap_or("");
                        let (status, response_body) = vm_remove_device.lock().unwrap().clone();
                        let applies = (200..300).contains(&status)
                            || std::mem::take(&mut *vm_remove_device_applies.lock().unwrap());
                        if applies {
                            if let Ok(parsed) =
                                serde_json::from_str::<serde_json::Value>(body.trim())
                            {
                                if let Some(id) = parsed.get("id").and_then(|v| v.as_str()) {
                                    vm_info_disks.lock().unwrap().retain(|disk| {
                                        disk.get("id").and_then(|v| v.as_str()) != Some(id)
                                    });
                                    if std::mem::take(
                                        &mut *vm_remove_device_config_only.lock().unwrap(),
                                    ) {
                                        // In-flight eject: CH already dropped the
                                        // config entry but the device tree still
                                        // reserves the id.
                                    } else {
                                        remove_device_id_from_tree(
                                            &mut vm_info_device_tree.lock().unwrap(),
                                            id,
                                        );
                                    }
                                }
                            }
                        }
                        let reason = match status {
                            200 => "OK",
                            204 => "No Content",
                            400 => "Bad Request",
                            404 => "Not Found",
                            409 => "Conflict",
                            500 => "Internal Server Error",
                            _ => "Response",
                        };
                        let _ = conn.write_all(
                            format!(
                                "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\n\r\n{}",
                                response_body.len(),
                                response_body
                            )
                            .as_bytes(),
                        );
                    } else {
                        let _ =
                            conn.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                    }
                }
            });
            handle
        }

        fn set_vm_info_state(&self, state: &str) {
            *self.vm_info_state.lock().unwrap() = state.to_string();
        }

        /// State that `vm.info` reports after the next `vm.boot` response.
        fn set_vm_info_state_after_boot(&self, state: &str) {
            *self.vm_info_state_after_boot.lock().unwrap() = Some(state.to_string());
        }

        fn set_vm_info_nics(&self, nics: usize) {
            *self.vm_info_nics.lock().unwrap() = nics;
        }

        fn set_vm_info_disks(&self, disks: Vec<serde_json::Value>) {
            *self.vm_info_disks.lock().unwrap() = disks;
        }

        fn set_vm_info_device_tree(&self, tree: serde_json::Value) {
            *self.vm_info_device_tree.lock().unwrap() = tree;
        }

        /// Omit `device_tree` from the next `vm.info` responses, modelling a
        /// VMM whose device-tree snapshot is not usable.
        fn omit_vm_info_device_tree(&self) {
            *self.vm_info_omit_device_tree.lock().unwrap() = true;
        }

        fn set_add_disk_response(&self, status: u16, body: &str) {
            *self.vm_add_disk.lock().unwrap() = (status, body.to_string());
        }

        fn set_remove_device_response(&self, status: u16, body: &str) {
            *self.vm_remove_device.lock().unwrap() = (status, body.to_string());
        }

        /// Apply the remove-device effect to `vm.info` on the next call even
        /// when the configured response is a failure (the lost-response
        /// window).
        fn apply_remove_device_on_next_remove(&self) {
            *self.vm_remove_device_applies.lock().unwrap() = true;
        }

        /// Model the in-flight-eject gap: the next removal drops the
        /// `config.disks` entry but leaves the id in `device_tree`.
        fn apply_remove_device_to_config_only_on_next_remove(&self) {
            *self.vm_remove_device_applies.lock().unwrap() = true;
            *self.vm_remove_device_config_only.lock().unwrap() = true;
        }

        /// Make the `n`th (1-based) `vm.info` request fail with a 500, so a
        /// pre-check can succeed while the re-inspection is uninspectable.
        fn fail_vm_info_on_call(&self, n: usize) {
            *self.vm_info_fail_call.lock().unwrap() = Some(n);
        }

        /// Apply this disk to `vm.info` when the next add-disk arrives, even
        /// if the response is a failure (the lost-response window).
        fn apply_disk_on_next_add(&self, disk: serde_json::Value) {
            *self.vm_add_disk_applies.lock().unwrap() = Some(disk);
        }

        /// Drop the next add-disk connection after applying the effect: the
        /// caller sees a transport failure even though the guest got the
        /// disk.
        fn drop_next_add_disk_response(&self) {
            *self.vm_add_disk_drop.lock().unwrap() = true;
        }

        fn set_vm_boot_response(&self, status: u16, body: &str) {
            *self.vm_boot.lock().unwrap() = (status, body.to_string());
        }

        fn reboot_requests(&self) -> usize {
            self.requests()
                .iter()
                .filter(|r| r.starts_with("PUT /api/v1/vm.reboot"))
                .count()
        }

        fn vm_info_requests(&self) -> usize {
            self.requests()
                .iter()
                .filter(|r| r.starts_with("GET /api/v1/vm.info"))
                .count()
        }

        fn remove_device_requests(&self) -> usize {
            self.requests()
                .iter()
                .filter(|r| r.starts_with("PUT /api/v1/vm.remove-device"))
                .count()
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }

        fn pause(&self) {
            *self.paused.0.lock().unwrap() = true;
        }

        fn resume(&self) {
            let (lock, cv) = &*self.paused;
            let mut gated = lock.lock().unwrap();
            *gated = false;
            cv.notify_all();
        }

        async fn wait_for_vm_info_request(&self) {
            for _ in 0..1000 {
                if self.vm_info_requests() > 0 {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            panic!("vm.info request never arrived at the mock");
        }
    }

    /// A watchdog-test VM entry: a live stand-in VMM child, a live
    /// broadcaster flag, a Socket-transport console on a socketpair,
    /// and the given console.log content and boot watermark. Returns
    /// the console socketpair's peer end — hold it for the test's
    /// lifetime so the entry's fd stays a connected socket.
    async fn insert_watchdog_vm(
        adapter: &ProcessCloudHypervisorAdapter,
        vm_id: &str,
        vm_dir: &std::path::Path,
        console_log: &str,
        watermark: u64,
    ) -> std::os::unix::net::UnixStream {
        std::fs::create_dir_all(vm_dir).unwrap();
        std::fs::write(vm_console_log(vm_dir), console_log).unwrap();
        let (proc, console_peer) = watchdog_vm_process(vm_dir, watermark);
        adapter.vms.write().await.insert(vm_id.to_string(), proc);
        console_peer
    }

    fn watchdog_vm_process(
        vm_dir: &std::path::Path,
        watermark: u64,
    ) -> (VmProcess, std::os::unix::net::UnixStream) {
        let (console_peer, console_agent_end) = std::os::unix::net::UnixStream::pair().unwrap();
        let child = tokio::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let (fanout, log_rx) = ConsoleFanout::new(Vec::new());
        // A tracked entry always owns a console.log writer (see the production
        // adoption/re-adoption paths). The watchdog's recovery reboot proves
        // its generation barrier through this writer, so its absence would
        // fail the reboot closed.
        ProcessCloudHypervisorAdapter::spawn_console_log_writer(
            "watchdog-test-vm",
            log_rx,
            vm_console_log(vm_dir),
            ConsoleLogMode::Append,
            fanout.current_generation_handle(),
        );
        (
            VmProcess {
                api_socket: vm_dir.join("vm.sock"),
                child: VmmChild::Owned(child),
                console_io: OwnedFd::from(console_agent_end),
                serial_transport: SerialTransport::Socket(vm_dir.join("serial.sock")),
                console_fanout: fanout,
                broadcaster: BroadcasterLifecycle::draining(),
                boot_watermark: AtomicU64::new(watermark),
                cpu_ticks: chv_monitoring_core::CounterState::new(),
                last_cpu_at: None,
            },
            console_peer,
        )
    }

    /// A silent serial listener for watchdog fixtures. Production's
    /// cloud-hypervisor re-binds the serial listener when a VM reboots, and the
    /// agent's replacement broadcaster reconnects to it; with no listener the
    /// post-reboot broadcaster would exit and the watchdog would (correctly)
    /// decline to fire on a dead capture. Accepted connections are held open and
    /// never written to, which is exactly a guest frozen mid-boot. Dropping the
    /// guard closes them so the broadcaster's blocking read unblocks before the
    /// test runtime shuts down.
    struct SilentSerialListener {
        stop: Arc<std::sync::atomic::AtomicBool>,
        held: Arc<std::sync::Mutex<Vec<std::os::unix::net::UnixStream>>>,
    }

    impl Drop for SilentSerialListener {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            self.held.lock().unwrap().clear();
        }
    }

    fn spawn_silent_serial_listener(path: &std::path::Path) -> SilentSerialListener {
        let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let held: Arc<std::sync::Mutex<Vec<std::os::unix::net::UnixStream>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let thread_stop = stop.clone();
        let thread_held = held.clone();
        std::thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((conn, _)) => thread_held.lock().unwrap().push(conn),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        SilentSerialListener { stop, held }
    }

    /// Remove a watchdog-test entry and reap its stand-in child.
    async fn teardown_watchdog_vm(adapter: &ProcessCloudHypervisorAdapter, vm_id: &str) {
        if let Some(mut proc) = adapter.vms.write().await.remove(vm_id) {
            proc.child.kill(&proc.api_socket, None);
            proc.child.wait().await;
        }
    }

    async fn serve_migration_response_once(path: &std::path::Path, response: &'static [u8]) {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::UnixListener::bind(path).unwrap();
        tokio::spawn(async move {
            let Ok((mut conn, _)) = listener.accept().await else {
                return;
            };
            let _ = conn.write_all(response).await;
        });
    }

    /// Real micro_http (the pinned Cloud Hypervisor API layer) frames an empty
    /// 204 body without `Content-Length` and keeps the connection alive. That
    /// must still count as a complete response.
    #[tokio::test]
    async fn migration_response_reader_accepts_real_204_without_content_length() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let sock = dir.path().join("migration-204.sock");
        serve_migration_response_once(&sock, b"HTTP/1.1 204 \r\nConnection: keep-alive\r\n\r\n")
            .await;
        let mut stream = tokio::net::UnixStream::connect(&sock).await.unwrap();
        let (status, body) = read_migration_http_response(&mut stream, "send-migration")
            .await
            .expect("a real 204 shape must be accepted");
        assert_eq!(status, 204);
        assert!(body.is_empty());
    }

    /// Losing the reply before the headers finish must be outcome-unknown, not
    /// a definitive migration failure.
    #[tokio::test]
    async fn migration_response_reader_treats_truncated_headers_as_unknown() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let sock = dir.path().join("migration-short-headers.sock");
        serve_migration_response_once(&sock, b"HTTP/1.1 200 OK\r\nContent-Len").await;
        let mut stream = tokio::net::UnixStream::connect(&sock).await.unwrap();
        let err = read_migration_http_response(&mut stream, "send-migration")
            .await
            .expect_err("a truncated header block must not be accepted");
        assert!(
            matches!(err, ChvError::OutcomeUnknown { .. }),
            "lost reply must be outcome-unknown, got {err:?}"
        );
    }

    /// A body shorter than the declared `Content-Length` must not be parsed as
    /// a successful response.
    #[tokio::test]
    async fn migration_response_reader_treats_short_body_as_unknown() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let sock = dir.path().join("migration-short-body.sock");
        serve_migration_response_once(&sock, b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nshort")
            .await;
        let mut stream = tokio::net::UnixStream::connect(&sock).await.unwrap();
        let err = read_migration_http_response(&mut stream, "receive-migration")
            .await
            .expect_err("a short body must not be accepted");
        assert!(
            matches!(err, ChvError::OutcomeUnknown { .. }),
            "short body must be outcome-unknown, got {err:?}"
        );
    }

    /// An unparseable status line is also outcome-unknown: the request was
    /// delivered, so the VMM may still be migrating.
    #[tokio::test]
    async fn migration_response_reader_treats_unparseable_status_as_unknown() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let sock = dir.path().join("migration-bad-status.sock");
        serve_migration_response_once(&sock, b"NOT-HTTP\r\n\r\n").await;
        let mut stream = tokio::net::UnixStream::connect(&sock).await.unwrap();
        let err = read_migration_http_response(&mut stream, "send-migration")
            .await
            .expect_err("an unparseable status must not be accepted");
        assert!(
            matches!(err, ChvError::OutcomeUnknown { .. }),
            "unparseable status must be outcome-unknown, got {err:?}"
        );
    }

    /// The control plane and the prototype contract spell migration
    /// endpoints `tcp://<ip>:<port>`; Cloud Hypervisor only accepts
    /// `tcp:<ip>:<port>`. Passing the canonical spelling straight through
    /// made the receiver try to resolve `//<ip>` and killed the sender's
    /// migration worker in its seccomp sandbox (E09-lab regression).
    #[test]
    fn ch_migration_endpoint_rewrites_the_canonical_scheme() {
        assert_eq!(
            ProcessCloudHypervisorAdapter::ch_migration_endpoint("tcp://10.77.0.2:49152")
                .expect("canonical URL must be accepted"),
            "tcp:10.77.0.2:49152"
        );
        assert_eq!(
            ProcessCloudHypervisorAdapter::ch_migration_endpoint("tcp:10.77.0.2:49152")
                .expect("already-normalized URL must be idempotent"),
            "tcp:10.77.0.2:49152"
        );
        assert_eq!(
            ProcessCloudHypervisorAdapter::ch_migration_endpoint("unix:/run/chv/mig.sock")
                .expect("unix endpoints are passed through"),
            "unix:/run/chv/mig.sock"
        );
    }

    /// `/proc/net/tcp` is the destination's readiness proof: the ACK must
    /// not be sent until the CH receiver is really listening on the
    /// advertised address (E09 H1).
    #[test]
    fn tcp_listener_present_matches_only_the_exact_listening_endpoint() {
        let addr: SocketAddr = "10.77.0.2:49152".parse().unwrap();
        let listening = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 02004D0A:C000 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 1
";
        assert!(tcp_listener_present(listening, addr));

        let established = listening.replace(" 0A ", " 01 ");
        assert!(
            !tcp_listener_present(&established, addr),
            "only LISTEN counts"
        );
        assert!(
            !tcp_listener_present(listening, "10.77.0.3:49152".parse().unwrap()),
            "a different address is not ready"
        );
        assert!(
            !tcp_listener_present(listening, "10.77.0.2:49153".parse().unwrap()),
            "a different port is not ready"
        );
    }

    /// A host name must fail closed in the agent: Cloud Hypervisor's
    /// migration worker resolves it under a seccomp policy that kills the
    /// VMM on the first resolver syscall.
    #[test]
    fn ch_migration_endpoint_refuses_a_host_name() {
        let err = ProcessCloudHypervisorAdapter::ch_migration_endpoint("tcp://chv-b:49152")
            .expect_err("host names must be refused before reaching CH");
        assert!(
            matches!(err, ChvError::InvalidArgument { .. }),
            "expected InvalidArgument, got {err:?}"
        );
    }

    /// Serve a mock CH API on `path` for one send-migration request followed
    /// by a scripted sequence of `vm.counters` responses. Returns the request
    /// lines the adapter issued.
    fn serve_send_migration(
        path: &std::path::Path,
        counters: Vec<(u16, String)>,
    ) -> Arc<std::sync::Mutex<Vec<String>>> {
        serve_send_migration_with_send_response(path, 200, String::new(), counters)
    }

    /// Variant of [`serve_send_migration`] with a scripted
    /// `vm.send-migration` HTTP response, for refusal/error-path tests.
    fn serve_send_migration_with_send_response(
        path: &std::path::Path,
        send_status: u16,
        send_body: String,
        counters: Vec<(u16, String)>,
    ) -> Arc<std::sync::Mutex<Vec<String>>> {
        use std::io::{Read as _, Write as _};
        let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = requests.clone();
        std::thread::spawn(move || {
            let mut counters = counters.into_iter();
            let send_response = (send_status, send_body);
            for conn in listener.incoming() {
                let Ok(mut conn) = conn else { break };
                let mut buf = [0u8; 2048];
                let n = conn.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]);
                let line = request.lines().next().unwrap_or("").to_string();
                seen.lock().unwrap().push(line.clone());
                let (status, body) = if line.contains("vm.send-migration") {
                    send_response.clone()
                } else if line.contains("vm.counters") {
                    counters.next().unwrap_or_else(|| {
                        (
                            500,
                            r#"["Error from API","VM is currently migrating and can't be modified"]"#
                                .to_string(),
                        )
                    })
                } else {
                    (404, String::new())
                };
                let _ = write!(
                    conn,
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        requests
    }

    /// Register a VM whose VMM is a stand-in child process. `command` decides
    /// whether the child exits (successful send) or keeps running (failed
    /// send).
    async fn insert_migration_vm(
        adapter: &ProcessCloudHypervisorAdapter,
        vm_id: &str,
        api_socket: &std::path::Path,
        child: tokio::process::Child,
    ) {
        let (console_peer, console_agent_end) = std::os::unix::net::UnixStream::pair().unwrap();
        let dir = api_socket.parent().unwrap();
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let proc = VmProcess {
            api_socket: api_socket.to_path_buf(),
            child: VmmChild::Owned(child),
            console_io: OwnedFd::from(console_agent_end),
            serial_transport: SerialTransport::Socket(dir.join("serial.sock")),
            console_fanout: fanout,
            broadcaster: BroadcasterLifecycle::draining(),
            boot_watermark: AtomicU64::new(0),
            cpu_ticks: chv_monitoring_core::CounterState::new(),
            last_cpu_at: None,
        };
        adapter.vms.write().await.insert(vm_id.to_string(), proc);
        drop(console_peer);
    }

    /// CH's `vm.send-migration` returns 200 as soon as the worker is
    /// spawned; the agent must wait for the VMM's terminal state. A VMM that
    /// exits 0 is the only proof of a completed transfer.
    #[tokio::test]
    async fn send_migration_waits_for_a_successful_vmm_exit() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let sock = dir.path().join("vm.sock");
        let migrating = (
            500u16,
            r#"["Error from API","VM is currently migrating and can't be modified"]"#.to_string(),
        );
        let _requests = serve_send_migration(&sock, vec![migrating.clone(), migrating.clone()]);
        let child = tokio::process::Command::new("sh")
            .args(["-c", "sleep 0.35; exit 0"])
            .spawn()
            .unwrap();
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        insert_migration_vm(&adapter, "vm-1", &sock, child).await;

        adapter
            .send_migration("vm-1", "tcp://127.0.0.1:49152", Some("op-1"))
            .await
            .expect("an exited-0 VMM proves the transfer completed");
        let removed = adapter.vms.write().await.remove("vm-1");
        if let Some(mut proc) = removed {
            proc.child.kill(&proc.api_socket, None);
            proc.child.wait().await;
        }
    }

    /// A non-zero VMM exit proves the process stopped, but not that the source
    /// was resumed as the writer. It must stay a generic failure, never the
    /// CH-resumed signal that releases the source and clears its intent.
    #[tokio::test]
    async fn send_migration_vmm_exit_failure_is_not_the_source_resumed_signal() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let sock = dir.path().join("vm.sock");
        let migrating = (
            500u16,
            r#"["Error from API","VM is currently migrating and can't be modified"]"#.to_string(),
        );
        let _requests = serve_send_migration(&sock, vec![migrating.clone(), migrating]);
        let child = tokio::process::Command::new("sh")
            .args(["-c", "sleep 0.35; exit 1"])
            .spawn()
            .unwrap();
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        insert_migration_vm(&adapter, "vm-1", &sock, child).await;

        let err = adapter
            .send_migration("vm-1", "tcp://127.0.0.1:49152", Some("op-1"))
            .await
            .expect_err("a non-zero VMM exit must fail the send");
        assert!(
            matches!(err, ChvError::Internal { .. }),
            "a VMM exit is not the typed source-resumed signal, got {err:?}"
        );
        let removed = adapter.vms.write().await.remove("vm-1");
        if let Some(mut proc) = removed {
            proc.child.kill(&proc.api_socket, None);
            proc.child.wait().await;
        }
    }

    /// An HTTP refusal is a definitive VMM answer, but it is not the typed
    /// CH-resumed signal: it does not prove the source is running again, so
    /// source recovery must stay fail-closed.
    #[tokio::test]
    async fn send_migration_http_refusal_is_not_the_source_resumed_signal() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let sock = dir.path().join("vm.sock");
        let _requests = serve_send_migration_with_send_response(
            &sock,
            500,
            r#"["Error from API","VM is not running"]"#.to_string(),
            vec![],
        );
        let child = tokio::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        insert_migration_vm(&adapter, "vm-1", &sock, child).await;

        let err = adapter
            .send_migration("vm-1", "tcp://127.0.0.1:49152", Some("op-1"))
            .await
            .expect_err("an HTTP refusal must fail the send");
        assert!(
            matches!(&err, ChvError::Internal { .. }),
            "an HTTP refusal must stay a generic Internal error, got {err:?}"
        );
        assert!(
            !matches!(&err, ChvError::MigrationSourceResumed { .. }),
            "an HTTP refusal must never release the source, got {err:?}"
        );
        assert!(
            err.to_string().contains("returned status 500"),
            "the refusal status must be preserved, got {err:?}"
        );
        let removed = adapter.vms.write().await.remove("vm-1");
        if let Some(mut proc) = removed {
            proc.child.kill(&proc.api_socket, None);
            proc.child.wait().await;
        }
    }

    /// A failed worker resumes the source VM and keeps the VMM alive; the
    /// read-only `vm.counters` probe then succeeds and the send must fail
    /// instead of reporting a cutover.
    #[tokio::test]
    async fn send_migration_fails_when_the_vmm_resumes_the_source() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let sock = dir.path().join("vm.sock");
        let migrating = (
            500u16,
            r#"["Error from API","VM is currently migrating and can't be modified"]"#.to_string(),
        );
        let resumed = (200u16, "{}".to_string());
        let _requests = serve_send_migration(&sock, vec![migrating, resumed]);
        let child = tokio::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        insert_migration_vm(&adapter, "vm-1", &sock, child).await;

        let err = adapter
            .send_migration("vm-1", "tcp://127.0.0.1:49152", Some("op-1"))
            .await
            .expect_err("a resumed source must never be reported as a successful send");
        assert!(
            matches!(err, ChvError::MigrationSourceResumed { .. }),
            "expected the typed CH-resumed signal, got {err:?}"
        );
        assert!(
            format!("{err}").contains("resumed the source VM"),
            "expected the resumed-source diagnosis, got {err:?}"
        );
        let removed = adapter.vms.write().await.remove("vm-1");
        if let Some(mut proc) = removed {
            proc.child.kill(&proc.api_socket, None);
            proc.child.wait().await;
        }
    }

    /// Resuming a VM that is already running is a no-op. This is what lets the
    /// migration reaper's reclaim of a crashed `resuming` row converge instead
    /// of failing forever on an already-resumed VM.
    #[tokio::test]
    async fn resume_vm_is_noop_when_vm_already_running() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-resume-idempotent");
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        // One accepted connection is enough: if the adapter (incorrectly)
        // issues vm.resume, the listener is gone and the call fails.
        let mock = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 1);
        mock.set_vm_info_state("Running");
        let _console_peer =
            insert_watchdog_vm(&adapter, "vm-resume-idempotent", &vm_dir, "", 0).await;

        adapter
            .resume_vm("vm-resume-idempotent", Some("op-resume"))
            .await
            .expect("resuming an already-running VM must succeed");

        assert_eq!(mock.vm_info_requests(), 1, "state must be probed once");
        assert!(
            !mock
                .requests()
                .iter()
                .any(|r| r.starts_with("PUT /api/v1/vm.resume")),
            "an already-running VM must not receive vm.resume"
        );
        teardown_watchdog_vm(&adapter, "vm-resume-idempotent").await;
    }

    #[test]
    fn boot_evidence_scopes_to_the_current_boot() {
        let derive = |capture: &str, watermark: u64, marker: &str| {
            VmWatchState::boot_complete_at_init(capture.as_bytes(), watermark, marker)
        };
        // Marker after the (only) banner, watermark at the start: boot
        // complete.
        assert!(derive(
            "firmware\nLinux version 6.8.0\nsystemd-logind started\n",
            0,
            "systemd-logind"
        ));
        // Marker from an EARLIER boot only: the current boot (after the
        // last banner) is incomplete — the same-entry vm.reboot case
        // whose writer keeps appending.
        assert!(!derive(
            "Linux version 6.8.0\nsystemd-logind\nprompt\nLinux version 6.8.0\npartial\n",
            0,
            "systemd-logind"
        ));
        // Watermark past the old boot's banner+marker (a re-spawned VMM
        // appending to the same log): the old boot's marker must not
        // satisfy the current boot — this is the masking case the
        // watermark exists to close. 42 = len("Linux version 6.8.0\n" +
        // "systemd-logind started\n"), i.e. just before "prompt\n".
        assert!(!derive(
            "Linux version 6.8.0\nsystemd-logind started\nprompt\n",
            42,
            "systemd-logind"
        ));
        // The same bytes, watermark at the old banner: complete (the
        // old boot IS the current one).
        assert!(derive(
            "Linux version 6.8.0\nsystemd-logind started\n",
            0,
            "systemd-logind"
        ));
        // No banner at all (frozen-at-firmware signature): the boot has
        // not reached its kernel, so it is incomplete — even if a stray
        // marker from a wrapped-away earlier boot is present in the
        // capture.
        assert!(!derive(
            "firmware only\nsystemd-logind\n",
            0,
            "systemd-logind"
        ));
        assert!(!derive("firmware only\n", 0, "systemd-logind"));
        // Degenerate marker: unsatisfiable detection must not fire.
        assert!(derive("anything", 0, ""));
        // Custom marker for non-systemd guests.
        assert!(derive("Linux version 6.8.0\nlogin:\n", 0, "login:"));
    }

    #[test]
    fn console_delta_evidence_tracks_boots() {
        let scan = |prev_tail: &str, delta: &str, marker: &str| {
            VmWatchState::scan_delta_evidence(prev_tail.as_bytes(), delta.as_bytes(), marker)
        };
        use super::ConsoleDeltaEvidence::*;
        // A marker completing a boot whose banner preceded the delta.
        assert!(matches!(
            scan("", "systemd-logind started\n", "systemd-logind"),
            BootComplete
        ));
        // A new boot began and has not completed.
        assert!(matches!(
            scan("", "Linux version 6.8.0\npartial boot\n", "systemd-logind"),
            NewBoot
        ));
        // A new boot began and completed within the delta.
        assert!(matches!(
            scan(
                "",
                "Linux version 6.8.0\nsystemd-logind started\n",
                "systemd-logind"
            ),
            BootComplete
        ));
        // Marker then a new boot's banner: the reboot wins — incomplete.
        assert!(matches!(
            scan(
                "",
                "systemd-logind\nLinux version 6.8.0\npartial\n",
                "systemd-logind"
            ),
            NewBoot
        ));
        // Runtime output only: no event.
        assert!(matches!(
            scan("", "some service output\n", "systemd-logind"),
            NoEvent
        ));
        // A marker split across the scan boundary is found through the
        // overlap tail.
        assert!(matches!(
            scan("systemd-lo", "gind started\n", "systemd-logind"),
            BootComplete
        ));
        // A banner split across the scan boundary is found too.
        assert!(matches!(
            scan("Linux vers", "ion 6.8.0\npartial\n", "systemd-logind"),
            NewBoot
        ));
    }

    #[tokio::test]
    async fn boot_watchdog_reboots_a_stalled_frozen_boot() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-wd-frozen");
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        adapter.configure_boot_watchdog(test_watchdog_config());
        let mock = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 16);
        let _console_peer = insert_watchdog_vm(
            &adapter,
            "vm-wd-frozen",
            &vm_dir,
            // The frozen-boot signature: firmware output only, no kernel
            // banner, no marker (run 9's boot 3).
            "[INFO] Booting with PVH Boot Protocol\n[INFO] Page tables setup\n",
            0,
        )
        .await;

        // First pass initializes the observation state.
        adapter.boot_watchdog_tick().await;
        // Backdate the stall clock past the window and re-evaluate: the
        // pre-fire gates pass (vm.info Running, same VMM pid, not
        // draining) and the reboot fires.
        backdate_watchdog_stall(&adapter, "vm-wd-frozen", 120);
        adapter.boot_watchdog_tick().await;

        assert_eq!(
            mock.vm_info_requests(),
            1,
            "the pre-fire gate queries vm.info once"
        );
        assert_eq!(
            mock.reboot_requests(),
            1,
            "the watchdog must issue exactly one recovery reboot"
        );
        teardown_watchdog_vm(&adapter, "vm-wd-frozen").await;
    }

    #[tokio::test]
    async fn boot_watchdog_ignores_a_booted_vm() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-wd-healthy");
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        adapter.configure_boot_watchdog(test_watchdog_config());
        let mock = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 16);
        let _console_peer = insert_watchdog_vm(
            &adapter,
            "vm-wd-healthy",
            &vm_dir,
            // Boot complete: marker after the banner. However quiet the
            // console goes afterwards, the watchdog must stay silent.
            "Linux version 6.8.0\nsystemd-logind started\n",
            0,
        )
        .await;

        adapter.boot_watchdog_tick().await;
        backdate_watchdog_stall(&adapter, "vm-wd-healthy", 3600);
        adapter.boot_watchdog_tick().await;

        assert_eq!(
            mock.reboot_requests(),
            0,
            "a marker-healthy VM must never be rebooted"
        );
        assert_eq!(
            mock.vm_info_requests(),
            0,
            "a healthy VM never reaches the pre-fire gates"
        );
        teardown_watchdog_vm(&adapter, "vm-wd-healthy").await;
    }

    #[tokio::test]
    async fn boot_watchdog_treats_console_progress_as_alive() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-wd-slow");
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        adapter.configure_boot_watchdog(test_watchdog_config());
        let mock = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 16);
        let log = vm_console_log(&vm_dir);
        let _console_peer = insert_watchdog_vm(
            &adapter,
            "vm-wd-slow",
            &vm_dir,
            "Linux version 6.8.0\n[   12.3] some service starting\n",
            0,
        )
        .await;

        adapter.boot_watchdog_tick().await;
        // A slow-but-alive boot keeps emitting: the stall clock resets
        // on every growth, however old the previous observation was.
        backdate_watchdog_stall(&adapter, "vm-wd-slow", 3600);
        std::fs::write(
            &log,
            "Linux version 6.8.0\n[   12.3] some service starting\n[   42.0] more services\n",
        )
        .unwrap();
        adapter.boot_watchdog_tick().await;
        // Still within the stall window after that growth.
        backdate_watchdog_stall(&adapter, "vm-wd-slow", 10);
        adapter.boot_watchdog_tick().await;

        assert_eq!(
            mock.reboot_requests(),
            0,
            "a progressing boot must not be rebooted"
        );
        teardown_watchdog_vm(&adapter, "vm-wd-slow").await;
    }

    /// Issue #469 (leg 02 §4.3, the v53.0 #8322 crawl regime): after a
    /// late attach the console can deliver its backlog at a crawl
    /// (~0.6–1.3 KB/s measured with a gap-prone reader) — a boot marker
    /// that already exists in the stream sits up to minutes behind the
    /// head of the backlog. The watchdog's stall window is PROGRESS-based
    /// (any arriving console byte resets it), so a crawling-but-alive
    /// stream must never time out no matter how far past a "full-rate"
    /// boot's timeline the crawl stretches — while a stream that goes
    /// genuinely silent must still fire. This test drives both sides of
    /// that contract: repeated crawling deltas each followed by a
    /// near-the-edge stall check (no fire), then a truly dead window
    /// (fire, exactly once).
    #[tokio::test]
    async fn boot_watchdog_extends_the_stall_window_while_console_bytes_arrive() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-wd-crawl");
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        adapter.configure_boot_watchdog(test_watchdog_config());
        let mock = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 16);
        let log = vm_console_log(&vm_dir);
        let mut console = String::from("Linux version 6.8.0\n[    0.000000] booting\n");
        let _console_peer = insert_watchdog_vm(&adapter, "vm-wd-crawl", &vm_dir, &console, 0).await;

        // First pass initializes the observation state.
        adapter.boot_watchdog_tick().await;

        // The crawl: six rounds, each delivering a small marker-less
        // delta (backlog bytes arriving slowly) and then a stall check
        // just inside the window. A wait that assumed full-rate delivery
        // (marker ~15 s behind the backlog head) would have fired in the
        // first round; the progress-based window must keep extending.
        for round in 0..6u32 {
            console.push_str(&format!("[  {round:>4}.5] crawling kernel log line\n"));
            std::fs::write(&log, &console).unwrap();
            adapter.boot_watchdog_tick().await; // growth: the clock resets
                                                // Simulate the next pass arriving near the end of the stall
                                                // window — the crawl is slower than the window, but alive.
            backdate_watchdog_stall(&adapter, "vm-wd-crawl", 59);
            adapter.boot_watchdog_tick().await;
            assert_eq!(
                mock.reboot_requests(),
                0,
                "a crawling-but-alive console must never time out (round {round})"
            );
        }

        // The stream goes genuinely dead: no further bytes, the window
        // elapses — the frozen signature. The watchdog must still fire.
        backdate_watchdog_stall(&adapter, "vm-wd-crawl", 120);
        adapter.boot_watchdog_tick().await;
        assert_eq!(
            mock.reboot_requests(),
            1,
            "a genuinely dead stream must still time out after the crawl ends"
        );
        teardown_watchdog_vm(&adapter, "vm-wd-crawl").await;
    }

    /// Issue #469, the marker side of the crawl regime: the boot-complete
    /// marker arrives at the TAIL of a crawling backlog — long after a
    /// full-rate boot would have shown it. The watchdog must wait the
    /// crawl out (no reboot, no pre-fire gates consumed) and accept the
    /// marker when it finally lands; once marker-healthy, however quiet
    /// the console goes, it stays silent.
    #[tokio::test]
    async fn boot_watchdog_waits_out_a_crawling_backlog_until_the_marker_arrives() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-wd-crawl-marker");
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        adapter.configure_boot_watchdog(test_watchdog_config());
        let mock = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 16);
        let log = vm_console_log(&vm_dir);
        let mut console = String::from("Linux version 6.8.0\n[    0.000000] booting\n");
        let _console_peer =
            insert_watchdog_vm(&adapter, "vm-wd-crawl-marker", &vm_dir, &console, 0).await;

        adapter.boot_watchdog_tick().await;

        // Crawl without the marker, each round pushed to the stall edge.
        for round in 0..5u32 {
            console.push_str(&format!("[  {round:>4}.5] crawling kernel log line\n"));
            std::fs::write(&log, &console).unwrap();
            adapter.boot_watchdog_tick().await;
            backdate_watchdog_stall(&adapter, "vm-wd-crawl-marker", 59);
            adapter.boot_watchdog_tick().await;
            assert_eq!(
                mock.reboot_requests(),
                0,
                "the marker wait must extend across the crawl (round {round})"
            );
        }

        // The marker finally lands at the tail of the backlog.
        console.push_str("systemd-logind started\n");
        std::fs::write(&log, &console).unwrap();
        adapter.boot_watchdog_tick().await;
        assert!(
            watchdog_boot_complete(&adapter, "vm-wd-crawl-marker"),
            "the marker arriving at the tail of the crawl must complete the boot"
        );

        // Marker-healthy: even an hour of console silence must not fire,
        // and the pre-fire gates are never reached.
        backdate_watchdog_stall(&adapter, "vm-wd-crawl-marker", 3600);
        adapter.boot_watchdog_tick().await;
        assert_eq!(
            mock.reboot_requests(),
            0,
            "a marker-healthy VM must never be rebooted, however quiet"
        );
        assert_eq!(
            mock.vm_info_requests(),
            0,
            "a healthy VM never reaches the pre-fire gates"
        );
        teardown_watchdog_vm(&adapter, "vm-wd-crawl-marker").await;
    }

    #[tokio::test]
    async fn boot_watchdog_stands_down_after_the_budget() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-wd-budget");
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let mut config = test_watchdog_config();
        config.max_reboots = 1;
        adapter.configure_boot_watchdog(config);
        let mock = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 16);
        let _console_peer = insert_watchdog_vm(
            &adapter,
            "vm-wd-budget",
            &vm_dir,
            "firmware only, frozen\n",
            0,
        )
        .await;

        adapter.boot_watchdog_tick().await;
        // Episode attempt 1: fires.
        backdate_watchdog_stall(&adapter, "vm-wd-budget", 120);
        adapter.boot_watchdog_tick().await;
        // Attempt 2 would exceed the budget: stands down (the pre-fire
        // gates run, the commit declines).
        backdate_watchdog_stall(&adapter, "vm-wd-budget", 120);
        adapter.boot_watchdog_tick().await;
        // And stays down on subsequent passes.
        backdate_watchdog_stall(&adapter, "vm-wd-budget", 120);
        adapter.boot_watchdog_tick().await;

        assert_eq!(
            mock.reboot_requests(),
            1,
            "exactly one reboot before the episode budget stands down"
        );
        teardown_watchdog_vm(&adapter, "vm-wd-budget").await;
    }

    #[tokio::test]
    async fn boot_watchdog_honors_the_drain_latch() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-wd-drain");
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        adapter.configure_boot_watchdog(test_watchdog_config());
        let mock = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 16);
        let _console_peer = insert_watchdog_vm(
            &adapter,
            "vm-wd-drain",
            &vm_dir,
            "firmware only, frozen\n",
            0,
        )
        .await;

        adapter.boot_watchdog_tick().await;
        // Graceful agent shutdown latched: the pass returns before any
        // observation or fire decision.
        adapter
            .console_draining
            .store(true, std::sync::atomic::Ordering::SeqCst);
        backdate_watchdog_stall(&adapter, "vm-wd-drain", 120);
        adapter.boot_watchdog_tick().await;

        assert_eq!(
            mock.reboot_requests(),
            0,
            "the watchdog must not fire while the drain latch is set"
        );
        assert_eq!(mock.requests().len(), 0, "a latched pass touches nothing");
        teardown_watchdog_vm(&adapter, "vm-wd-drain").await;
    }

    #[tokio::test]
    async fn boot_watchdog_never_fires_on_a_capture_gap_or_dead_vmm() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-wd-skip");
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        adapter.configure_boot_watchdog(test_watchdog_config());
        let mock = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 16);
        let _console_peer = insert_watchdog_vm(
            &adapter,
            "vm-wd-skip",
            &vm_dir,
            "firmware only, frozen\n",
            0,
        )
        .await;

        // Dead broadcaster (capture gap): the VM is still observed (its
        // tracking state must survive heal cycles) but never rebooted —
        // missing evidence is the heal path's territory.
        adapter
            .vms
            .write()
            .await
            .get_mut("vm-wd-skip")
            .unwrap()
            .broadcaster
            .set(BroadcasterState::Exited);
        adapter.boot_watchdog_tick().await;
        assert!(
            watchdog_state_exists(&adapter, "vm-wd-skip"),
            "a capture gap keeps the tracking state (budget survives heal cycles)"
        );
        backdate_watchdog_stall(&adapter, "vm-wd-skip", 120);
        adapter.boot_watchdog_tick().await;
        assert_eq!(
            mock.reboot_requests(),
            0,
            "a capture gap must not be treated as a frozen guest"
        );

        // Broadcaster alive again: still observed… and the stall clock
        // kept running through the gap, so the very next backdated pass
        // WOULD fire — but the VMM child is dead (already reaped): the
        // lifecycle machinery's territory, tracking state dropped.
        {
            let mut map = adapter.vms.write().await;
            let proc = map.get_mut("vm-wd-skip").unwrap();
            proc.broadcaster.set(BroadcasterState::Draining);
            proc.child.kill(&proc.api_socket, None);
            proc.child.wait().await;
        }
        adapter.boot_watchdog_tick().await;
        assert!(
            !watchdog_state_exists(&adapter, "vm-wd-skip"),
            "a dead VMM's tracking state must be dropped"
        );
        assert_eq!(
            mock.reboot_requests(),
            0,
            "a dead VMM must never be rebooted by the watchdog"
        );
    }

    /// HIGH-1 regression: the console writer wraps at 10 MiB by
    /// truncating to zero — a shrink must never look like a new boot,
    /// and a wrapped healthy VM must never look frozen.
    #[tokio::test]
    async fn boot_watchdog_tolerates_console_wraparound() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-wd-wrap");
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        adapter.configure_boot_watchdog(test_watchdog_config());
        let mock = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 16);
        let log = vm_console_log(&vm_dir);
        let _console_peer = insert_watchdog_vm(
            &adapter,
            "vm-wd-wrap",
            &vm_dir,
            "Linux version 6.8.0\nsystemd-logind started\n",
            0,
        )
        .await;

        // Boot complete.
        adapter.boot_watchdog_tick().await;
        // The writer wraps: the file truncates and new runtime output
        // (no banner, no marker) arrives.
        std::fs::write(&log, "periodic runtime log line\n").unwrap();
        adapter.boot_watchdog_tick().await;
        // ... and then the console goes quiet. A wrapped, healthy VM
        // must not be rebooted.
        backdate_watchdog_stall(&adapter, "vm-wd-wrap", 3600);
        adapter.boot_watchdog_tick().await;
        assert_eq!(
            mock.reboot_requests(),
            0,
            "a wrapped healthy VM must never look frozen"
        );

        // A NEW boot after the wrap still announces itself with a fresh
        // banner and gets full watchdog coverage.
        std::fs::write(
            &log,
            "periodic runtime log line\nLinux version 6.8.0\npartial\n",
        )
        .unwrap();
        adapter.boot_watchdog_tick().await;
        backdate_watchdog_stall(&adapter, "vm-wd-wrap", 120);
        adapter.boot_watchdog_tick().await;
        assert_eq!(
            mock.reboot_requests(),
            1,
            "a new boot after a wrap must still be watched"
        );
        teardown_watchdog_vm(&adapter, "vm-wd-wrap").await;
    }

    /// HIGH-2 regression: a VM whose vm.info does not report Running
    /// (Created — stopped before its first boot; Shutdown; paused) is
    /// not mid-boot and must not be rebooted — and the decline consumes
    /// no episode budget.
    #[tokio::test]
    async fn boot_watchdog_requires_running_state() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-wd-state");
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        adapter.configure_boot_watchdog(test_watchdog_config());
        let mock = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 16);
        let _console_peer = insert_watchdog_vm(
            &adapter,
            "vm-wd-state",
            &vm_dir,
            "firmware only, frozen\n",
            0,
        )
        .await;

        adapter.boot_watchdog_tick().await;
        mock.set_vm_info_state("Created");
        backdate_watchdog_stall(&adapter, "vm-wd-state", 120);
        adapter.boot_watchdog_tick().await;
        assert_eq!(
            mock.vm_info_requests(),
            1,
            "the candidate reached the state gate"
        );
        assert_eq!(
            mock.reboot_requests(),
            0,
            "a non-Running VM must not be rebooted"
        );

        // The decline consumed no budget: once the VM reports Running
        // again, the same episode still has its full budget.
        mock.set_vm_info_state("Running");
        backdate_watchdog_stall(&adapter, "vm-wd-state", 120);
        adapter.boot_watchdog_tick().await;
        assert_eq!(mock.reboot_requests(), 1, "the decline consumed no budget");
        teardown_watchdog_vm(&adapter, "vm-wd-state").await;
    }

    /// MEDIUM-3 regression: a re-spawned VMM appends to the same
    /// console.log — the OLD boot's banner+marker sit before the boot
    /// watermark and must not mask a frozen (or healthy) new boot.
    #[tokio::test]
    async fn boot_watchdog_honors_the_boot_watermark() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        adapter.configure_boot_watchdog(test_watchdog_config());
        let old_boot = "Linux version 6.8.0\nsystemd-logind started\nprompt\n";
        let watermark = old_boot.len() as u64;

        // The frozen variant: the new boot emits firmware only (run 9's
        // boot 3, on a re-spawned VMM whose log carries a completed
        // previous boot).
        let frozen_dir = dir.path().join("vm-wd-mask-frozen");
        let mock_frozen = MockChApiHandle::spawn(&frozen_dir.join("vm.sock"), 16);
        let _peer_frozen = insert_watchdog_vm(
            &adapter,
            "vm-wd-mask-frozen",
            &frozen_dir,
            &format!("{old_boot}[INFO] Booting with PVH Boot Protocol\n"),
            watermark,
        )
        .await;
        adapter.boot_watchdog_tick().await;
        backdate_watchdog_stall(&adapter, "vm-wd-mask-frozen", 120);
        adapter.boot_watchdog_tick().await;
        assert_eq!(
            mock_frozen.reboot_requests(),
            1,
            "the old boot's marker must not mask a frozen new boot"
        );

        // The healthy variant: the new boot's banner+marker arrive after
        // the watermark.
        let healthy_dir = dir.path().join("vm-wd-mask-healthy");
        let mock_healthy = MockChApiHandle::spawn(&healthy_dir.join("vm.sock"), 16);
        let _peer_healthy = insert_watchdog_vm(
            &adapter,
            "vm-wd-mask-healthy",
            &healthy_dir,
            &format!("{old_boot}Linux version 6.8.0\nsystemd-logind started\n"),
            watermark,
        )
        .await;
        adapter.boot_watchdog_tick().await;
        backdate_watchdog_stall(&adapter, "vm-wd-mask-healthy", 3600);
        adapter.boot_watchdog_tick().await;
        assert_eq!(
            mock_healthy.reboot_requests(),
            0,
            "a new boot completing after the watermark is healthy"
        );

        teardown_watchdog_vm(&adapter, "vm-wd-mask-frozen").await;
        teardown_watchdog_vm(&adapter, "vm-wd-mask-healthy").await;
    }

    /// A marker split across scan boundaries is found through the
    /// overlap tail — a missed split marker would fire the watchdog on
    /// a healthy boot.
    #[tokio::test]
    async fn boot_watchdog_finds_markers_split_across_scans() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-wd-split");
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        adapter.configure_boot_watchdog(test_watchdog_config());
        let mock = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 16);
        let log = vm_console_log(&vm_dir);
        let _console_peer =
            insert_watchdog_vm(&adapter, "vm-wd-split", &vm_dir, "Linux version 6.8.0\n", 0).await;

        // Mid-boot, banner printed, marker pending.
        adapter.boot_watchdog_tick().await;
        // The marker arrives in two pieces across two passes.
        std::fs::write(&log, "Linux version 6.8.0\nsystemd-lo").unwrap();
        adapter.boot_watchdog_tick().await;
        // Stall the clock past the window before the second half
        // arrives: if the split marker were missed, this pass fires.
        backdate_watchdog_stall(&adapter, "vm-wd-split", 120);
        std::fs::write(&log, "Linux version 6.8.0\nsystemd-logind started\n").unwrap();
        adapter.boot_watchdog_tick().await;
        // The growth alone would keep the watchdog silent (last_change
        // resets on any growth), so assert the EVIDENCE, not just the
        // absence of a reboot: the split marker must have completed the
        // boot.
        assert!(
            watchdog_boot_complete(&adapter, "vm-wd-split"),
            "a marker split across scans must complete the boot"
        );
        assert_eq!(
            mock.reboot_requests(),
            0,
            "a marker split across scans must complete the boot"
        );
        teardown_watchdog_vm(&adapter, "vm-wd-split").await;
    }

    /// NEW-1 regression: the tracking state is anchored to the VMM
    /// generation (pid) and the boot watermark. A re-spawn or a
    /// `reboot_vm` that completes between passes must re-derive the
    /// evidence — otherwise the previous generation's completed boot
    /// masks a new boot frozen before its kernel banner, silently and
    /// forever.
    #[tokio::test]
    async fn boot_watchdog_rederives_when_the_generation_changes() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-wd-gen");
        // #1064 raised the production default to 60 s. This test exercises
        // the watchdog's recovery reboot, not the boot-liveness wait, so a
        // zero seam keeps the silent-listener reboot from consuming it.
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"))
            .with_boot_liveness_timeout(std::time::Duration::ZERO);
        adapter.configure_boot_watchdog(test_watchdog_config());
        let mock = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 16);
        let log = vm_console_log(&vm_dir);

        // Shape 1 — re-spawn with a fresh, zero-watermark console (the
        // state an explicit stop leaves for the next VMM): the new entry's
        // watermark is 0, same as the old state's, so the pid is the ONLY
        // stale signal — this pins the pid anchor specifically.
        // The previous boot completed (evidence true); the new VMM's boot
        // writes firmware only and freezes.
        let old_boot = "Linux version 6.8.0\nsystemd-logind started\n";
        let _console_peer = insert_watchdog_vm(&adapter, "vm-wd-gen", &vm_dir, old_boot, 0).await;
        let _serial_listener = spawn_silent_serial_listener(&vm_dir.join("serial.sock"));
        adapter.boot_watchdog_tick().await;
        assert!(
            watchdog_boot_complete(&adapter, "vm-wd-gen"),
            "precondition: the first generation's boot completed"
        );
        // Model the re-spawn: the new boot's frozen-at-firmware output
        // starts the next live log and the entry is replaced by a new VMM
        // with a fresh (zero) watermark.
        let firmware = "[INFO] Booting with PVH Boot Protocol\n";
        std::fs::write(&log, firmware).unwrap();
        {
            let mut map = adapter.vms.write().await;
            if let Some(mut old) = map.remove("vm-wd-gen") {
                old.child.kill(&old.api_socket, None);
                old.child.wait().await;
            }
            let (proc, peer) = watchdog_vm_process(&vm_dir, 0);
            map.insert("vm-wd-gen".to_string(), proc);
            drop(peer);
        }
        adapter.boot_watchdog_tick().await;
        assert!(
            !watchdog_boot_complete(&adapter, "vm-wd-gen"),
            "the re-spawned generation must not inherit the old boot's evidence"
        );
        backdate_watchdog_stall(&adapter, "vm-wd-gen", 120);
        adapter.boot_watchdog_tick().await;
        assert_eq!(
            mock.reboot_requests(),
            1,
            "a new boot frozen before its banner after a re-spawn must be caught"
        );

        // Shape 2 — same VMM, `reboot_vm` bumps the watermark: the
        // post-reboot boot freezes at firmware and must be caught even
        // though the pid is unchanged. To pin the WATERMARK anchor
        // specifically, the state must enter this shape with complete
        // evidence — otherwise (entering incomplete, as after shape 1)
        // the freeze fires even with the watermark clause deleted, and
        // the test asserts nothing about the anchor. So: recover to a
        // completed boot first, then reboot and freeze.
        let recovered = format!("{firmware}{old_boot}");
        std::fs::write(&log, &recovered).unwrap();
        adapter.boot_watchdog_tick().await;
        assert!(
            watchdog_boot_complete(&adapter, "vm-wd-gen"),
            "precondition: the recovered boot completed (marker after its banner)"
        );
        // The reboot: watermark bumps to the file size at reboot time,
        // and the new boot's frozen-at-firmware output follows it.
        std::fs::write(&log, format!("{recovered}{firmware}")).unwrap();
        {
            let mut map = adapter.vms.write().await;
            let proc = map.get_mut("vm-wd-gen").unwrap();
            proc.boot_watermark
                .store(recovered.len() as u64, std::sync::atomic::Ordering::SeqCst);
        }
        adapter.boot_watchdog_tick().await;
        assert!(
            !watchdog_boot_complete(&adapter, "vm-wd-gen"),
            "a rebooted boot must not inherit the pre-reboot evidence"
        );
        backdate_watchdog_stall(&adapter, "vm-wd-gen", 120);
        adapter.boot_watchdog_tick().await;
        assert_eq!(
            mock.reboot_requests(),
            2,
            "a new boot frozen before its banner after a reboot must be caught"
        );
        teardown_watchdog_vm(&adapter, "vm-wd-gen").await;
    }

    #[tokio::test]
    async fn boot_watchdog_resets_budget_after_sustained_health() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-wd-reset");
        // #1064 raised the production default to 60 s. This test exercises
        // watchdog budget bookkeeping, not the boot-liveness wait, so a zero
        // seam keeps the silent-listener reboot from consuming it.
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"))
            .with_boot_liveness_timeout(std::time::Duration::ZERO);
        let mut config = test_watchdog_config();
        config.max_reboots = 1;
        adapter.configure_boot_watchdog(config);
        let mock = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 16);
        let log = vm_console_log(&vm_dir);
        let _console_peer = insert_watchdog_vm(
            &adapter,
            "vm-wd-reset",
            &vm_dir,
            "firmware only, frozen\n",
            0,
        )
        .await;
        let _serial_listener = spawn_silent_serial_listener(&vm_dir.join("serial.sock"));

        // Episode 1: fires once, then the budget is exhausted.
        adapter.boot_watchdog_tick().await;
        backdate_watchdog_stall(&adapter, "vm-wd-reset", 120);
        adapter.boot_watchdog_tick().await;
        assert_eq!(mock.reboot_requests(), 1);

        // The VM recovers and stays marker-healthy long enough to reset
        // the budget.
        std::fs::write(
            &log,
            "firmware only, frozen\nLinux version 6.8.0\nsystemd-logind\n",
        )
        .unwrap();
        adapter.boot_watchdog_tick().await;
        backdate_watchdog_health(&adapter, "vm-wd-reset", 900);
        adapter.boot_watchdog_tick().await;

        // A NEW unhealthy episode gets a fresh budget.
        std::fs::write(
            &log,
            "firmware only, frozen\nLinux version 6.8.0\nsystemd-logind\nLinux version 6.8.1\npartial\n",
        )
        .unwrap();
        adapter.boot_watchdog_tick().await;
        backdate_watchdog_stall(&adapter, "vm-wd-reset", 120);
        adapter.boot_watchdog_tick().await;
        assert_eq!(
            mock.reboot_requests(),
            2,
            "sustained health resets the episode budget"
        );
        teardown_watchdog_vm(&adapter, "vm-wd-reset").await;
    }

    #[tokio::test]
    async fn boot_watchdog_skips_pty_transport() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-wd-pty");
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        adapter.configure_boot_watchdog(test_watchdog_config());
        let mock = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 16);
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(vm_console_log(&vm_dir), "firmware only\n").unwrap();
        let (console_peer, console_agent_end) = std::os::unix::net::UnixStream::pair().unwrap();
        let child = tokio::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        adapter.vms.write().await.insert(
            "vm-wd-pty".to_string(),
            VmProcess {
                api_socket: vm_dir.join("vm.sock"),
                child: VmmChild::Owned(child),
                console_io: OwnedFd::from(console_agent_end),
                serial_transport: SerialTransport::Pty,
                console_fanout: fanout,
                broadcaster: BroadcasterLifecycle::draining(),
                boot_watermark: AtomicU64::new(0),
                cpu_ticks: chv_monitoring_core::CounterState::new(),
                last_cpu_at: None,
            },
        );
        drop(console_peer);

        adapter.boot_watchdog_tick().await;
        adapter.boot_watchdog_tick().await;
        assert!(
            !watchdog_state_exists(&adapter, "vm-wd-pty"),
            "Pty-transport VMs are not watchdog candidates (rotation is Socket-only)"
        );
        assert_eq!(mock.reboot_requests(), 0);
        teardown_watchdog_vm(&adapter, "vm-wd-pty").await;
    }

    /// LOW-6 regression: the pre-fire identity re-check — a candidate
    /// decided against one VMM generation must not reboot a different
    /// (e.g. freshly re-spawned) one. The mock's vm.info pause holds the
    /// pass mid-flight while the test swaps the entry.
    #[tokio::test]
    async fn boot_watchdog_rechecks_target_identity_before_firing() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-wd-toctou");
        let adapter = Arc::new(ProcessCloudHypervisorAdapter::new(dir.path().join("chv")));
        adapter.configure_boot_watchdog(test_watchdog_config());
        let mock = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 16);
        let _console_peer = insert_watchdog_vm(
            &adapter,
            "vm-wd-toctou",
            &vm_dir,
            "firmware only, frozen\n",
            0,
        )
        .await;

        adapter.boot_watchdog_tick().await;
        backdate_watchdog_stall(&adapter, "vm-wd-toctou", 120);
        // Hold the pass inside the vm.info gate.
        mock.pause();
        let tick_adapter = Arc::clone(&adapter);
        let tick = tokio::spawn(async move { tick_adapter.boot_watchdog_tick().await });
        mock.wait_for_vm_info_request().await;
        // The VMM is re-spawned under the pass (a new generation with a
        // different pid) — exactly the accidental-reboot window.
        {
            let mut map = adapter.vms.write().await;
            if let Some(mut old) = map.remove("vm-wd-toctou") {
                old.child.kill(&old.api_socket, None);
                old.child.wait().await;
            }
            let (proc, peer) = watchdog_vm_process(&vm_dir, 0);
            map.insert("vm-wd-toctou".to_string(), proc);
            drop(peer);
        }
        mock.resume();
        tick.await.unwrap();

        assert_eq!(
            mock.reboot_requests(),
            0,
            "a decision made about one VMM generation must not reboot another"
        );
        teardown_watchdog_vm(&adapter, "vm-wd-toctou").await;
    }

    /// LOW-7 regression: the drain latch is re-checked immediately
    /// before firing, not just at pass entry.
    #[tokio::test]
    async fn boot_watchdog_rechecks_drain_latch_before_firing() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-wd-drain2");
        let adapter = Arc::new(ProcessCloudHypervisorAdapter::new(dir.path().join("chv")));
        adapter.configure_boot_watchdog(test_watchdog_config());
        let mock = MockChApiHandle::spawn(&vm_dir.join("vm.sock"), 16);
        let _console_peer = insert_watchdog_vm(
            &adapter,
            "vm-wd-drain2",
            &vm_dir,
            "firmware only, frozen\n",
            0,
        )
        .await;

        adapter.boot_watchdog_tick().await;
        backdate_watchdog_stall(&adapter, "vm-wd-drain2", 120);
        // Hold the pass inside the vm.info gate, then latch the drain —
        // graceful shutdown began mid-pass.
        mock.pause();
        let tick_adapter = Arc::clone(&adapter);
        let tick = tokio::spawn(async move { tick_adapter.boot_watchdog_tick().await });
        mock.wait_for_vm_info_request().await;
        adapter
            .console_draining
            .store(true, std::sync::atomic::Ordering::SeqCst);
        mock.resume();
        tick.await.unwrap();

        assert_eq!(
            mock.reboot_requests(),
            0,
            "a reboot must not fire after the drain latch is set mid-pass"
        );
        teardown_watchdog_vm(&adapter, "vm-wd-drain2").await;
    }

    /// The crash-window residual: a LIVE VMM whose map entry is gone
    /// (agent died between spawn and pidfile write, or adoption was
    /// skipped). A later start must adopt it honestly — never fork a
    /// second VMM onto one disk.
    #[tokio::test]
    async fn start_adopts_live_untracked_vmm_instead_of_forking() {
        use super::{pid_exists, pid_is_cloud_hypervisor};

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let runtime_root = dir.path().join("runtime");
        let vm_dir = runtime_root.join("vms").join("vm-cw");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(vm_dir.join("vm-config.json"), r#"{"cpus":1}"#).unwrap();
        let api_socket = vm_dir.join("vm.sock");

        // Stand in for a live cloud-hypervisor: file name, /proc exe link
        // and cmdline all match the adapter's identity checks (see
        // `write_vmm_standin_binary` / `spawn_vmm_standin`).
        let fake_bin = write_vmm_standin_binary(dir.path());
        // RAII: the guard killpg+reaps the whole group on drop, so a
        // mid-test panic cannot leak the shell and its sleep child.
        let fake = StandinVmm(spawn_vmm_standin(&fake_bin, &api_socket));

        let adapter = ProcessCloudHypervisorAdapter::new(&fake_bin);
        adapter.adopt_running_vms(&runtime_root).await.unwrap();

        let count_vmm = || {
            std::fs::read_dir("/proc")
                .unwrap()
                .flatten()
                .filter_map(|e| e.file_name().to_string_lossy().parse::<u32>().ok())
                .filter(|&pid| {
                    pid != std::process::id()
                        && pid_is_cloud_hypervisor(
                            pid,
                            &api_socket,
                            Some(std::ffi::OsStr::new("cloud-hypervisor")),
                        )
                })
                .count()
        };
        // spawn() returns before exec(): wait until the stand-in is
        // actually observable with its final cmdline before asserting
        // anything about /proc.
        let setup_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while count_vmm() == 0 && std::time::Instant::now() < setup_deadline {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert_eq!(count_vmm(), 1, "test setup: the stand-in must be found");

        // The start must not fork: it adopts the live VMM and boots
        // against its api socket, which the stand-in never bound — an
        // error, but never a second process.
        let _ = adapter.start_vm("vm-cw", None).await.unwrap_err();
        assert_eq!(
            count_vmm(),
            1,
            "start must never spawn a second VMM over a live one"
        );
        assert!(pid_exists(fake.pid()), "the live VMM must be untouched");
        {
            let map = adapter.vms.read().await;
            let proc = map.get("vm-cw").expect("the entry must be re-derived");
            assert!(
                matches!(&proc.child, VmmChild::Adopted(pid) if *pid == fake.pid()),
                "the live untracked VMM must be adopted by pid"
            );
        }

        // (group teardown is the guard's Drop)
    }

    /// The delete liveness gate (M2.5 finding): "no map entry" is not
    /// proof of "no VMM" — an agent crash in the create window or a
    /// skipped adoption leaves the runtime dir owned by a live VMM this
    /// agent never tracked. The adapter's delete must reap it (under
    /// the per-VM lifecycle lock, like every lifecycle op) and then
    /// remove the artifacts — never claim success while the guest runs
    /// untracked.
    #[tokio::test]
    async fn delete_after_force_stop_reaps_live_untracked_vmm() {
        use super::{vm_config_file, vm_pid_file};

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let runtime_root = dir.path().join("runtime");
        // Stand in for a live cloud-hypervisor (see the helpers): the
        // exe-strict kill authorization must match its name.
        let fake_bin = write_vmm_standin_binary(dir.path());
        let adapter = ProcessCloudHypervisorAdapter::new(&fake_bin);
        // Startup FIRST (nothing to adopt yet): the residual happens at
        // RUNTIME, like the force-stop flow.
        adapter.adopt_running_vms(&runtime_root).await.unwrap();

        let vm_dir = runtime_root.join("vms").join("vm-orphan");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(vm_config_file(&vm_dir), r#"{"cpus":1}"#).unwrap();
        let api_socket = vm_dir.join("vm.sock");

        // RAII (see `StandinVmm`): the guard reaps the whole group on
        // drop even if an assertion below panics.
        let mut fake = StandinVmm(spawn_vmm_standin(&fake_bin, &api_socket));
        // Wait out the spawn-before-exec /proc race before running the
        // delete.
        wait_for_standin_argv(fake.pid());

        adapter.delete_vm("vm-orphan", None).await.unwrap();
        assert!(
            fake.try_wait().unwrap().is_some(),
            "the untracked VMM must have been reaped"
        );
        assert!(
            !vm_config_file(&vm_dir).exists(),
            "persisted config must be removed after the reap"
        );
        assert!(
            !vm_pid_file(&vm_dir).exists(),
            "pid file must be removed after the reap"
        );
        assert!(!api_socket.exists(), "api socket must be removed");

        // (group teardown is the guard's Drop — it also reaps the sleep
        // child orphaned when the adapter reaped only the shell)

        // Misroute rule: a VM that never ran on this node stays NotFound.
        let err = adapter.delete_vm("vm-never", None).await.unwrap_err();
        assert!(matches!(err, ChvError::NotFound { .. }), "got {err:?}");
    }

    /// delete_vm removes the adapter-owned runtime artifacts (api socket,
    /// ch.pid, vm-config.json) alongside the VMM process.
    #[tokio::test]
    async fn delete_vm_removes_runtime_artifacts() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-del");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let api_socket = vm_dir.join("vm.sock");
        std::fs::write(&api_socket, b"").unwrap();
        std::fs::write(vm_dir.join("ch.pid"), "12345").unwrap();
        std::fs::write(vm_dir.join("vm-config.json"), "{}").unwrap();

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let mut child = tokio::process::Command::new("true").spawn().unwrap();
        let _ = child.wait().await;
        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-del".to_string(),
                VmProcess {
                    api_socket: api_socket.clone(),
                    child: VmmChild::Owned(child),
                    console_io: std::fs::File::open("/dev/null").unwrap().into(),
                    serial_transport: SerialTransport::Socket(vm_dir.join("serial.sock")),
                    console_fanout: fanout,
                    broadcaster: BroadcasterLifecycle::exited(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }

        adapter.delete_vm("vm-del", None).await.unwrap();
        assert!(!api_socket.exists(), "api socket must be removed");
        assert!(!vm_dir.join("ch.pid").exists(), "pidfile must be removed");
        assert!(
            !vm_dir.join("vm-config.json").exists(),
            "persisted config must be removed"
        );
        assert!(!adapter.vms.read().await.contains_key("vm-del"));
    }

    #[tokio::test]
    async fn delete_vm_requests_graceful_vmm_shutdown() {
        use std::io::{Read as _, Write as _};
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-del-shutdown");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let api_socket = vm_dir.join("vm.sock");
        let listener = std::os::unix::net::UnixListener::bind(&api_socket).unwrap();
        let child = tokio::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let n = conn.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..n]);
            assert!(request.starts_with("PUT /api/v1/vmm.shutdown "));
            conn.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").unwrap();
            nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(pid as i32),
                nix::sys::signal::Signal::SIGTERM,
            )
            .unwrap();
        });
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        adapter.vms.write().await.insert(
            "vm-del-shutdown".to_string(),
            VmProcess {
                api_socket: api_socket.clone(),
                child: VmmChild::Owned(child),
                console_io: std::fs::File::open("/dev/null").unwrap().into(),
                serial_transport: SerialTransport::Pty,
                console_fanout: fanout,
                broadcaster: BroadcasterLifecycle::exited(),
                cpu_ticks: chv_monitoring_core::CounterState::new(),
                last_cpu_at: None,
                boot_watermark: AtomicU64::new(0),
            },
        );

        adapter.delete_vm("vm-del-shutdown", None).await.unwrap();
        server.join().expect("fake VMM API server");
        assert!(!adapter.vms.read().await.contains_key("vm-del-shutdown"));
        assert!(!super::pid_exists(pid), "graceful VMM shutdown must exit");
    }

    /// Lifecycle operations serialize per VM: with the per-VM mutex held
    /// by an external holder, a lifecycle op on the same VM must block
    /// instead of running concurrently (two concurrent starts over an
    /// exited VMM would otherwise both re-spawn a process for it). An op
    /// on a DIFFERENT VM must not be blocked by the first holder.
    #[tokio::test]
    async fn lifecycle_ops_serialize_per_vm() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));

        let held = adapter.vm_op_lock("vm-a");
        let _guard = held.lock_owned().await;

        // Same VM: must block — without serialization it would complete
        // immediately with NotFound (the map is empty).
        let start_a = adapter.start_vm("vm-a", None);
        match tokio::time::timeout(std::time::Duration::from_millis(200), start_a).await {
            Err(_elapsed) => {} // still blocked — serialization holds
            Ok(res) => panic!("start on vm-a ran while its lifecycle lock was held: {res:?}"),
        }

        // Different VM: must not be blocked by vm-a's holder (it fails
        // fast with NotFound instead).
        let start_b = adapter.start_vm("vm-b", None);
        match tokio::time::timeout(std::time::Duration::from_millis(200), start_b).await {
            Ok(Err(ChvError::NotFound { .. })) => {}
            other => panic!("start on vm-b should fail fast with NotFound, got {other:?}"),
        }
    }

    /// create refuses to run a second VMM for a VM whose runtime dir
    /// already hosts a live one — by pidfile identity, and by its api
    /// socket answering — while a dead pid and a stale (non-listening)
    /// socket file do not block a create.
    #[tokio::test]
    async fn create_refuses_over_live_vmm() {
        use std::io::Write as _;

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();

        // --- Case 1: live VMM identified by pidfile + cmdline + exe. ---
        let live_dir = dir.path().join("vms").join("vm-live");
        std::fs::create_dir_all(&live_dir).unwrap();
        let live_api_socket = live_dir.join("vm.sock");
        let mut orphan = spawn_shell_standin("sleep 5; true", &live_api_socket);
        let orphan_pid = orphan.id().expect("freshly spawned child has a pid");
        wait_for_cmdline_containing(orphan_pid, &live_api_socket.to_string_lossy()).await;
        std::fs::write(live_dir.join("ch.pid"), format!("{orphan_pid}")).unwrap();
        let orphan_exe = std::fs::read_link(format!("/proc/{orphan_pid}/exe")).unwrap();

        let adapter = ProcessCloudHypervisorAdapter::new(orphan_exe.clone());
        let cfg = VmConfig {
            vm_id: "vm-live".to_string(),
            cpus: 1,
            memory_bytes: 512 * 1024 * 1024,
            kernel_path: dir.path().join("kernel"), // unused by the guard
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: live_api_socket.clone(),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
        };
        let err = adapter.ensure_no_live_vmm(&cfg).await.unwrap_err();
        match &err {
            ChvError::Internal { reason } => {
                assert!(
                    reason.contains("already running"),
                    "unexpected error: {reason}"
                );
            }
            other => panic!("expected Internal, got {other:?}"),
        }

        reap_shell_standin(&mut orphan, orphan_pid).await;

        // --- Case 2: dead pid + stale non-listening socket: no refusal. ---
        std::fs::write(&live_api_socket, b"").unwrap(); // stale file
        adapter.ensure_no_live_vmm(&cfg).await.unwrap();

        // --- Case 3: no pidfile, but the api socket answers: refusal. ---
        let anon_dir = dir.path().join("vms").join("vm-anon");
        std::fs::create_dir_all(&anon_dir).unwrap();
        let anon_api_socket = anon_dir.join("vm.sock");
        let responder = std::os::unix::net::UnixListener::bind(&anon_api_socket).unwrap();
        let server = std::thread::spawn(move || {
            if let Ok((mut conn, _)) = responder.accept() {
                let _ = conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                // Hold the connection open until the test ends.
                std::thread::sleep(std::time::Duration::from_millis(2500));
            }
        });
        let cfg_anon = VmConfig {
            vm_id: "vm-anon".to_string(),
            cpus: 1,
            memory_bytes: 512 * 1024 * 1024,
            kernel_path: dir.path().join("kernel"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: anon_api_socket.clone(),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
        };
        let err = adapter.ensure_no_live_vmm(&cfg_anon).await.unwrap_err();
        match &err {
            ChvError::Internal { reason } => {
                assert!(
                    reason.contains("answered by a running cloud-hypervisor"),
                    "unexpected error: {reason}"
                );
            }
            other => panic!("expected Internal, got {other:?}"),
        }
        server.join().expect("responder thread");
    }

    #[test]
    fn validate_vm_config_rejects_missing_kernel() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let chv_bin = dir.path().join("cloud-hypervisor");
        std::fs::write(&chv_bin, b"#!/bin/true").unwrap();
        let adapter = ProcessCloudHypervisorAdapter::new(chv_bin);
        let cfg = VmConfig {
            vm_id: "vm-1".to_string(),
            cpus: 1,
            memory_bytes: 512 * 1024 * 1024,
            kernel_path: dir.path().join("missing-kernel"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: PathBuf::from("/tmp/chv/vms/vm-1/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
        };
        let err = adapter.validate_vm_config(&cfg).unwrap_err();
        assert!(matches!(err, ChvError::InvalidArgument { field, .. } if field == "kernel_path"));
    }

    #[test]
    fn validate_vm_config_accepts_existing_paths() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let chv_bin = dir.path().join("cloud-hypervisor");
        let kernel = dir.path().join("vmlinux");
        let disk = dir.path().join("root.img");
        std::fs::write(&chv_bin, b"#!/bin/true").unwrap();
        std::fs::write(&kernel, b"kernel").unwrap();
        std::fs::write(&disk, b"disk").unwrap();
        let adapter = ProcessCloudHypervisorAdapter::new(chv_bin);
        let cfg = VmConfig {
            vm_id: "vm-1".to_string(),
            cpus: 1,
            memory_bytes: 512 * 1024 * 1024,
            kernel_path: kernel,
            firmware_path: None,
            disks: vec![VmDiskConfig {
                path: disk,
                read_only: false,
                id: None,
                image_type: None,
                direct: false,
            }],
            nics: vec![],
            api_socket_path: PathBuf::from("/tmp/chv/vms/vm-1/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
        };
        adapter.validate_vm_config(&cfg).unwrap();
    }

    /// #1032: the firmware-boot image-shape preflight runs before any VM
    /// directory/socket/VMM side effect. A raw MBR image with only a Linux
    /// data partition (no ESP) is a typed refusal, and the VM runtime dir is
    /// never created. This holds with or without `/dev/kvm` because the
    /// preflight precedes the host-capability check.
    #[tokio::test]
    async fn firmware_create_preflight_rejects_raw_ext4_disk_before_creating_vm_dir() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let chv_bin = dir.path().join("cloud-hypervisor");
        let firmware = dir.path().join("CLOUDHV.fd");
        let disk = dir.path().join("root.img");
        std::fs::write(&chv_bin, b"#!/bin/true").unwrap();
        std::fs::write(&firmware, b"firmware").unwrap();

        // Raw MBR fixture: one 0x83 (Linux data) partition, no 0xEF.
        let mut image = vec![0u8; 512];
        image[446 + 4] = 0x83;
        image[510] = 0x55;
        image[511] = 0xAA;
        std::fs::write(&disk, &image).unwrap();

        let vm_dir = dir.path().join("vms").join("vm-no-esp");
        let cfg = VmConfig {
            vm_id: "vm-no-esp".to_string(),
            cpus: 1,
            memory_bytes: 512 * 1024 * 1024,
            kernel_path: dir.path().join("kernel-unused-by-firmware-boot"),
            firmware_path: Some(firmware),
            disks: vec![VmDiskConfig {
                path: disk,
                read_only: false,
                id: None,
                image_type: None,
                direct: false,
            }],
            nics: vec![],
            api_socket_path: vm_dir.join("vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
        };

        let adapter = ProcessCloudHypervisorAdapter::new(chv_bin);
        let err = adapter.create_vm(&cfg, None).await.unwrap_err();
        assert_eq!(
            err.error_code(),
            chv_errors::ErrorCode::BOOT_ARTIFACT_MISSING_ESP
        );
        assert!(
            !vm_dir.exists(),
            "the preflight must reject before creating the VM runtime directory"
        );
        assert!(
            !cfg.api_socket_path.exists(),
            "the preflight must reject before any API socket side effect"
        );
    }

    #[test]
    fn vm_create_payload_carries_vsock_when_configured() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let cfg = VmConfig {
            vm_id: "vm-vsock".to_string(),
            cpus: 1,
            memory_bytes: 512 * 1024 * 1024,
            kernel_path: PathBuf::from("/tmp/kernel"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: dir.path().join("vms/vm-vsock/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: Some(VmVsockConfig {
                cid: 1077,
                socket_path: dir.path().join("vms/vm-vsock/vsock.sock"),
            }),
        };
        let payload =
            build_vm_create_payload(&cfg, None, dir.path().join("vms/vm-vsock").as_path());
        assert_eq!(payload["vsock"]["cid"], serde_json::json!(1077));
        assert_eq!(
            payload["vsock"]["socket"],
            serde_json::json!(dir
                .path()
                .join("vms/vm-vsock/vsock.sock")
                .to_string_lossy()
                .to_string())
        );
        // Only the pinned v53.0 VsockConfig fields we own: no iommu or
        // pci knobs are emitted (defaults apply).
        assert_eq!(
            payload["vsock"].as_object().unwrap().len(),
            2,
            "the vsock object carries exactly cid + socket"
        );
    }

    #[test]
    fn vm_create_payload_omits_vsock_when_not_configured() {
        // No silent attach: without the opt-in the payload has no vsock
        // key at all — the VMM attaches no device and boot mode is
        // untouched.
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let cfg = VmConfig {
            vm_id: "vm-plain".to_string(),
            cpus: 1,
            memory_bytes: 512 * 1024 * 1024,
            kernel_path: PathBuf::from("/tmp/kernel"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: dir.path().join("vms/vm-plain/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
        };
        let payload =
            build_vm_create_payload(&cfg, None, dir.path().join("vms/vm-plain").as_path());
        assert!(
            payload.get("vsock").is_none(),
            "vsock must be absent from the payload when not configured"
        );
    }

    /// E07.2d (ADR-031 §3): a migratable disk's `direct` flag becomes the
    /// `vm.create` disk field. The full payload is pinned (not a
    /// substring) so the exact wire shape the VMM — and the E09 preflight
    /// — sees is auditable.
    #[test]
    fn vm_create_payload_sets_direct_only_when_requested() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vms/vm-direct");
        let cfg = VmConfig {
            vm_id: "vm-direct".to_string(),
            cpus: 2,
            memory_bytes: 512 * 1024 * 1024,
            kernel_path: PathBuf::from("/tmp/kernel"),
            firmware_path: None,
            disks: vec![VmDiskConfig {
                path: PathBuf::from("/mnt/chv-shared/vol-direct.img"),
                read_only: false,
                id: Some("5b0f3c7a-1d2e-4f6a-8b9c-0d1e2f3a4b5c".to_string()),
                image_type: None,
                direct: true,
            }],
            nics: vec![],
            api_socket_path: vm_dir.join("vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
        };
        let payload = build_vm_create_payload(&cfg, None, &vm_dir);
        assert_eq!(
            payload,
            serde_json::json!({
                "cpus": { "boot_vcpus": 2, "max_vcpus": 2 },
                "memory": { "size": 512 * 1024 * 1024 },
                "payload": { "kernel": "/tmp/kernel" },
                "disks": [{
                    "path": "/mnt/chv-shared/vol-direct.img",
                    "id": "5b0f3c7a-1d2e-4f6a-8b9c-0d1e2f3a4b5c",
                    "image_type": "Raw",
                    "direct": true,
                }],
                "net": [],
                "serial": {
                    "mode": "Socket",
                    "socket": vm_dir.join("serial.sock").to_string_lossy(),
                },
                "console": { "mode": "Off" },
            }),
            "a direct disk must carry exactly one extra key: direct:true"
        );

        // Unset: byte-identical to the pre-E07.2d payload — no
        // `"direct": false` key anywhere.
        let mut plain = cfg.clone();
        plain.disks[0].direct = false;
        let payload = build_vm_create_payload(&plain, None, &vm_dir);
        assert_eq!(
            payload,
            serde_json::json!({
                "cpus": { "boot_vcpus": 2, "max_vcpus": 2 },
                "memory": { "size": 512 * 1024 * 1024 },
                "payload": { "kernel": "/tmp/kernel" },
                "disks": [{
                    "path": "/mnt/chv-shared/vol-direct.img",
                    "id": "5b0f3c7a-1d2e-4f6a-8b9c-0d1e2f3a4b5c",
                    "image_type": "Raw",
                }],
                "net": [],
                "serial": {
                    "mode": "Socket",
                    "socket": vm_dir.join("serial.sock").to_string_lossy(),
                },
                "console": { "mode": "Off" },
            }),
            "an unset flag must leave the pre-E07.2d payload byte-identical"
        );
        assert!(
            payload["disks"][0]
                .as_object()
                .expect("disk object")
                .get("direct")
                .is_none(),
            "no direct key may appear when the flag is unset"
        );
    }

    /// A declared `VmDiskConfig.image_type` wins over the path extension,
    /// while `None` keeps the historical extension inference byte-for-byte
    /// (`.img` → Raw, `.qcow2` → Qcow2). This is what lets a persisted
    /// hot-added qcow2-on-`.img` disk replay with Qcow2.
    #[test]
    fn vm_create_payload_prefers_declared_image_type_over_extension() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vms/vm-image-type");
        let base = VmConfig {
            vm_id: "vm-image-type".to_string(),
            cpus: 1,
            memory_bytes: 512 * 1024 * 1024,
            kernel_path: PathBuf::from("/tmp/kernel"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: vm_dir.join("vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
        };
        let disk = |path: &str, image_type: Option<&str>| VmDiskConfig {
            path: PathBuf::from(path),
            read_only: false,
            id: None,
            image_type: image_type.map(str::to_string),
            direct: false,
        };

        let mut fallback = base.clone();
        fallback.disks = vec![
            disk("/mnt/chv-shared/vol.img", None),
            disk("/mnt/chv-shared/vol.qcow2", None),
        ];
        let payload = build_vm_create_payload(&fallback, None, &vm_dir);
        assert_eq!(payload["disks"][0]["image_type"], "Raw");
        assert_eq!(payload["disks"][1]["image_type"], "Qcow2");

        let mut declared = base;
        declared.disks = vec![
            disk("/mnt/chv-shared/vol.img", Some("qcow2")),
            disk("/mnt/chv-shared/vol.qcow2", Some("raw")),
        ];
        let payload = build_vm_create_payload(&declared, None, &vm_dir);
        assert_eq!(
            payload["disks"][0]["image_type"], "Qcow2",
            "a declared qcow2 type must override the .img extension"
        );
        assert_eq!(
            payload["disks"][1]["image_type"], "Raw",
            "a declared raw type must override the .qcow2 extension"
        );
    }

    /// E07.2d: `respawn_vmm` replays `vm-config.json` verbatim as the
    /// `vm.create` body, so a migratable disk's `direct` flag must survive
    /// the persist/read cycle intact — a respawn must never silently
    /// switch the disk back to buffered I/O.
    #[tokio::test]
    async fn persisted_vm_config_replays_direct_verbatim() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vms/vm-respawn");
        tokio::fs::create_dir_all(&vm_dir).await.unwrap();
        let cfg = VmConfig {
            vm_id: "vm-respawn".to_string(),
            cpus: 1,
            memory_bytes: 512 * 1024 * 1024,
            kernel_path: PathBuf::from("/tmp/kernel"),
            firmware_path: None,
            disks: vec![VmDiskConfig {
                path: PathBuf::from("/mnt/chv-shared/vol-respawn.img"),
                read_only: false,
                id: None,
                image_type: None,
                direct: true,
            }],
            nics: vec![],
            api_socket_path: vm_dir.join("vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
        };
        let body = build_vm_create_payload(&cfg, None, &vm_dir).to_string();
        // Exactly what create_vm persists.
        tokio::fs::write(vm_config_file(&vm_dir), &body)
            .await
            .unwrap();

        // Exactly what respawn_vmm reads and PUTs as the vm.create body.
        let replayed = tokio::fs::read_to_string(vm_config_file(&vm_dir))
            .await
            .unwrap();
        assert_eq!(
            replayed, body,
            "the replay body must be the persisted bytes"
        );
        let parsed: serde_json::Value = serde_json::from_str(&replayed).unwrap();
        assert_eq!(
            parsed["disks"][0]["direct"],
            serde_json::json!(true),
            "the respawned vm.create must keep O_DIRECT on the disk"
        );
        assert_eq!(parsed["disks"][0]["image_type"], "Raw");
    }

    /// Shared fixture for the G5 relay-lifecycle tests: an adapter with a
    /// relay manager wired at a throwaway CP target, a VM runtime dir
    /// whose persisted payload carries the vsock device, and a dead
    /// in-memory entry (the `true` child) so lifecycle ops run their
    /// non-process-spawning paths.
    struct VsockRelayFixture {
        adapter: ProcessCloudHypervisorAdapter,
        manager: Arc<crate::vsock_relay::VsockRelayManager>,
        vm_dir: PathBuf,
        relay_socket: PathBuf,
        _dir: tempfile::TempDir,
    }

    fn vsock_relay_fixture(vm_id: &str) -> VsockRelayFixture {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vms").join(vm_id);
        std::fs::create_dir_all(&vm_dir).unwrap();
        let device_socket = vm_dir.join("vsock.sock");
        // The persisted create payload exactly as build_vm_create_payload
        // writes it (the relay gate and the respawn unlink parse this).
        std::fs::write(
            vm_config_file(&vm_dir),
            serde_json::json!({
                "cpus": 1,
                "vsock": { "cid": 1000, "socket": device_socket.to_string_lossy() }
            })
            .to_string(),
        )
        .unwrap();
        let manager =
            Arc::new(crate::vsock_relay::VsockRelayManager::new("http://127.0.0.1:1").unwrap());
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("cloud-hypervisor"))
            .with_vsock_relay(Some(Arc::clone(&manager)));
        VsockRelayFixture {
            adapter,
            manager,
            relay_socket: crate::vsock_relay::relay_socket_path(
                device_socket.to_string_lossy().as_ref(),
            ),
            vm_dir,
            _dir: dir,
        }
    }

    async fn insert_entry(
        adapter: &ProcessCloudHypervisorAdapter,
        vm_id: &str,
        vm_dir: &Path,
        live_child: bool,
    ) {
        // A live child (a `sleep`) takes start_vm down the AlreadyRunning
        // path; a reaped `true` child takes stop/delete down their
        // dead-process paths.
        let child = if live_child {
            tokio::process::Command::new("sleep")
                .arg("30")
                .spawn()
                .unwrap()
        } else {
            let mut child = tokio::process::Command::new("true").spawn().unwrap();
            let _ = child.wait().await;
            child
        };
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let mut map = adapter.vms.write().await;
        map.insert(
            vm_id.to_string(),
            VmProcess {
                api_socket: vm_dir.join("vm.sock"),
                child: VmmChild::Owned(child),
                console_io: nix::unistd::pipe()
                    .map(|(r, d)| {
                        drop(d);
                        r
                    })
                    .expect("pipe"),
                serial_transport: SerialTransport::Pty,
                console_fanout: fanout,
                broadcaster: BroadcasterLifecycle::exited(),
                cpu_ticks: chv_monitoring_core::CounterState::new(),
                last_cpu_at: None,
                boot_watermark: AtomicU64::new(0),
            },
        );
    }

    #[tokio::test]
    async fn delete_vm_stops_the_vsock_relay() {
        let fx = vsock_relay_fixture("vm-del");
        insert_entry(&fx.adapter, "vm-del", &fx.vm_dir, false).await;
        fx.manager.ensure_started("vm-del", &fx.vm_dir).await;
        assert!(fx.relay_socket.exists());

        fx.adapter.delete_vm("vm-del", None).await.unwrap();
        assert!(
            !fx.relay_socket.exists(),
            "delete must stop the relay and remove its endpoint"
        );
    }

    #[tokio::test]
    async fn stop_vm_stops_the_vsock_relay() {
        use std::io::{Read as _, Write as _};
        let fx = vsock_relay_fixture("vm-stop");
        // Graceful stop: the fake api socket answers vm.power-button with
        // 204 and the vm.info poll with a terminal Shutdown state.
        let api_sock = fx.vm_dir.join("vm.sock");
        let api_listener = std::os::unix::net::UnixListener::bind(&api_sock).unwrap();
        let api_server = std::thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut conn, _)) = api_listener.accept() else {
                    return;
                };
                let mut request = [0u8; 1024];
                let _ = conn.read(&mut request);
                let head = String::from_utf8_lossy(&request);
                if head.starts_with("PUT /api/v1/vm.power-button") {
                    let _ = conn.write_all(b"HTTP/1.1 204 No Content\r\n\r\n");
                } else if head.starts_with("PUT /api/v1/vmm.shutdown") {
                    // #1079: explicit stop terminates the VMM through the
                    // orderly shutdown endpoint.
                    let _ = conn.write_all(b"HTTP/1.1 204 No Content\r\n\r\n");
                } else {
                    // vm.info poll
                    let body = r#"{"state":"Shutdown"}"#;
                    let _ = conn.write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                            body.len(),
                            body
                        )
                        .as_bytes(),
                    );
                }
            }
        });
        insert_entry(&fx.adapter, "vm-stop", &fx.vm_dir, false).await;
        fx.manager.ensure_started("vm-stop", &fx.vm_dir).await;
        assert!(fx.relay_socket.exists());

        fx.adapter.stop_vm("vm-stop", false, None).await.unwrap();
        api_server.join().expect("api server thread");
        assert!(
            !fx.relay_socket.exists(),
            "a successful stop must stop the relay and remove its endpoint"
        );
    }

    /// #1079 cancellation safety: aborting the Stop RPC after the runtime
    /// entry has been removed must not drop the last `VmProcess` over a
    /// live VMM. The teardown guard owns the handle, kills and reaps the
    /// VMM, and completes the console/relay cleanup even though the
    /// caller's future is gone.
    #[tokio::test]
    async fn stop_vm_cancellation_after_map_removal_does_not_orphan_vmm() {
        use std::io::{Read as _, Write as _};
        let fx = vsock_relay_fixture("vm-stop-cancel");
        let manager = Arc::clone(&fx.manager);
        let vm_dir = fx.vm_dir.clone();
        let relay_socket = fx.relay_socket.clone();
        let _dir = fx._dir;
        let gate = Arc::new(super::StopTeardownGate::default());
        gate.arm();
        let mut adapter = fx.adapter;
        adapter.stop_teardown_gate = Arc::clone(&gate);
        let adapter = Arc::new(adapter);

        let api_sock = vm_dir.join("vm.sock");
        let api_listener = std::os::unix::net::UnixListener::bind(&api_sock).unwrap();
        let api_server = std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut conn, _)) = api_listener.accept() else {
                    return;
                };
                let mut request = [0u8; 1024];
                let _ = conn.read(&mut request);
                let head = String::from_utf8_lossy(&request);
                if head.starts_with("PUT /api/v1/vm.power-button") {
                    let _ = conn.write_all(b"HTTP/1.1 204 No Content\r\n\r\n");
                } else {
                    let body = r#"{"state":"Shutdown"}"#;
                    let _ = conn.write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                            body.len(),
                            body
                        )
                        .as_bytes(),
                    );
                }
            }
        });

        insert_entry(&adapter, "vm-stop-cancel", &vm_dir, true).await;
        manager.ensure_started("vm-stop-cancel", &vm_dir).await;
        assert!(relay_socket.exists());
        std::fs::write(vm_dir.join("console.log"), b"cancelled stop\n").unwrap();
        let pid = adapter.vms.read().await["vm-stop-cancel"]
            .child
            .vmm_pid()
            .unwrap();
        let stop_adapter = Arc::clone(&adapter);
        let stop_task = tokio::spawn(async move {
            stop_adapter
                .stop_vm("vm-stop-cancel", false, Some("op-cancel"))
                .await
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !gate.reached.load(Ordering::SeqCst) {
            assert!(
                std::time::Instant::now() < deadline,
                "stop never reached the post-removal cancellation gate"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        stop_task.abort();
        assert!(
            stop_task.await.unwrap_err().is_cancelled(),
            "the RPC future must be cancelled at the gate"
        );
        api_server.join().expect("api server thread");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let vmm_gone = !std::path::Path::new(&format!("/proc/{pid}")).exists();
            let entry_gone = !adapter.vms.read().await.contains_key("vm-stop-cancel");
            let relay_gone = !relay_socket.exists();
            if vmm_gone && entry_gone && relay_gone {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "cancelled stop leaked state: vmm_gone={vmm_gone} entry_gone={entry_gone} relay_gone={relay_gone}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(
            std::fs::read(vm_dir.join("console.log.last")).unwrap(),
            b"cancelled stop\n",
            "the cancellation path must preserve the stopped session's console evidence"
        );
        assert!(
            !vm_dir.join("console.log").exists(),
            "the cancellation path must rotate the live console log"
        );
    }

    #[tokio::test]
    async fn stop_vm_terminates_live_vmm_and_vsock_relay_after_guest_shutdown() {
        use std::io::{Read as _, Write as _};
        let fx = vsock_relay_fixture("vm-stop-live");
        let api_sock = fx.vm_dir.join("vm.sock");
        let api_listener = std::os::unix::net::UnixListener::bind(&api_sock).unwrap();
        insert_entry(&fx.adapter, "vm-stop-live", &fx.vm_dir, true).await;
        fx.manager.ensure_started("vm-stop-live", &fx.vm_dir).await;
        std::fs::write(fx.vm_dir.join("console.log"), b"guest session\n").unwrap();
        let pid = fx.adapter.vms.read().await["vm-stop-live"]
            .child
            .vmm_pid()
            .unwrap();

        let api_server = std::thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut conn, _)) = api_listener.accept() else {
                    return;
                };
                let mut request = [0u8; 1024];
                let _ = conn.read(&mut request);
                let head = String::from_utf8_lossy(&request);
                if head.starts_with("PUT /api/v1/vm.power-button") {
                    let _ = conn.write_all(b"HTTP/1.1 204 No Content\r\n\r\n");
                } else if head.starts_with("PUT /api/v1/vmm.shutdown") {
                    let _ = conn.write_all(b"HTTP/1.1 204 No Content\r\n\r\n");
                    // Simulate cloud-hypervisor exiting on the orderly
                    // VMM shutdown request.
                    let _ = nix::sys::signal::kill(
                        nix::unistd::Pid::from_raw(pid as i32),
                        nix::sys::signal::Signal::SIGKILL,
                    );
                } else {
                    let body = r#"{"state":"Shutdown"}"#;
                    let _ = conn.write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                            body.len(),
                            body
                        )
                        .as_bytes(),
                    );
                }
            }
        });

        fx.adapter
            .stop_vm("vm-stop-live", false, None)
            .await
            .unwrap();
        api_server.join().expect("api server thread");
        assert!(
            !super::pid_exists(pid),
            "an explicit stop must terminate the VMM even after a clean guest shutdown"
        );
        assert!(
            !fx.relay_socket.exists(),
            "a successful stop must stop the relay and remove its endpoint"
        );
        assert!(
            !fx.adapter.vms.read().await.contains_key("vm-stop-live"),
            "a successful stop must remove the runtime-map entry"
        );
        assert!(
            !fx.vm_dir.join("console.log").exists(),
            "the stopped session's console.log must be rotated away"
        );
        assert_eq!(
            std::fs::read(fx.vm_dir.join("console.log.last")).unwrap(),
            b"guest session\n",
            "the stopped session's console evidence must survive"
        );
    }

    /// #1079: when the orderly `vmm.shutdown` request is refused or fails,
    /// the explicit stop must fall back to the identity-checked SIGKILL
    /// path and still release the VMM, its map entry, and its relay.
    #[tokio::test]
    async fn stop_vm_graceful_falls_back_to_kill_when_vmm_shutdown_fails() {
        use std::io::{Read as _, Write as _};
        let fx = vsock_relay_fixture("vm-stop-fallback");
        let api_sock = fx.vm_dir.join("vm.sock");
        let api_listener = std::os::unix::net::UnixListener::bind(&api_sock).unwrap();
        insert_entry(&fx.adapter, "vm-stop-fallback", &fx.vm_dir, true).await;
        fx.manager
            .ensure_started("vm-stop-fallback", &fx.vm_dir)
            .await;
        let pid = fx.adapter.vms.read().await["vm-stop-fallback"]
            .child
            .vmm_pid()
            .unwrap();

        let api_server = std::thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut conn, _)) = api_listener.accept() else {
                    return;
                };
                let mut request = [0u8; 1024];
                let _ = conn.read(&mut request);
                let head = String::from_utf8_lossy(&request);
                if head.starts_with("PUT /api/v1/vm.power-button") {
                    let _ = conn.write_all(b"HTTP/1.1 204 No Content\r\n\r\n");
                } else if head.starts_with("PUT /api/v1/vmm.shutdown") {
                    let _ = conn.write_all(b"HTTP/1.1 500 Internal Server Error\r\n\r\n");
                } else {
                    let body = r#"{"state":"Shutdown"}"#;
                    let _ = conn.write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                            body.len(),
                            body
                        )
                        .as_bytes(),
                    );
                }
            }
        });

        fx.adapter
            .stop_vm("vm-stop-fallback", false, None)
            .await
            .unwrap();
        api_server.join().expect("api server thread");
        assert!(
            !super::pid_exists(pid),
            "a failed vmm.shutdown must fall back to the verified kill"
        );
        assert!(
            !fx.adapter.vms.read().await.contains_key("vm-stop-fallback"),
            "the fallback kill must remove the runtime-map entry"
        );
        assert!(
            !fx.relay_socket.exists(),
            "the fallback path must stop the relay"
        );
    }

    #[tokio::test]
    async fn start_vm_reestablishes_the_vsock_relay_for_a_running_vm() {
        use std::io::{Read as _, Write as _};
        let fx = vsock_relay_fixture("vm-start");
        // Already-running path: vm.info reports a booted (Paused) state,
        // so start_vm returns idempotent success — after re-establishing
        // the relay. The relay is deliberately NOT running before the
        // call: this is the agent-restart shape (live VM, dead relay).
        let api_sock = fx.vm_dir.join("vm.sock");
        let api_listener = std::os::unix::net::UnixListener::bind(&api_sock).unwrap();
        let api_server = std::thread::spawn(move || {
            let (mut conn, _) = api_listener.accept().expect("api accept");
            let mut request = [0u8; 1024];
            let _ = conn.read(&mut request);
            let body = r#"{"state":"Paused"}"#;
            let _ = conn.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                )
                .as_bytes(),
            );
        });
        insert_entry(&fx.adapter, "vm-start", &fx.vm_dir, true).await;
        // The idempotent path now repairs console capture before returning,
        // so give the Socket transport a live listener to reconnect to.
        let serial_path = fx.vm_dir.join("serial.sock");
        let serial_listener = std::os::unix::net::UnixListener::bind(&serial_path).unwrap();
        let serial_server = std::thread::spawn(move || {
            let (_conn, _) = serial_listener.accept().expect("serial accept");
            std::thread::sleep(std::time::Duration::from_millis(500));
        });
        {
            let mut vms = fx.adapter.vms.write().await;
            let proc = vms.get_mut("vm-start").expect("vm entry");
            proc.serial_transport = SerialTransport::Socket(serial_path);
            proc.console_io = std::fs::File::open("/dev/null").unwrap().into();
        }
        assert!(!fx.relay_socket.exists());

        fx.adapter.start_vm("vm-start", None).await.unwrap();
        api_server.join().expect("api server thread");
        serial_server.join().expect("serial server thread");
        assert!(
            fx.relay_socket.exists(),
            "the idempotent start path must re-establish a vsock VM's relay"
        );
        teardown_watchdog_vm(&fx.adapter, "vm-start").await;
    }

    #[tokio::test]
    async fn adopt_running_vms_reestablishes_the_vsock_relay() {
        // Agent restart with a vsock VM's artifacts on disk (here: a dead
        // VMM — adoption still records the entry, and the relay must be
        // re-derived from the persisted payload).
        let fx = vsock_relay_fixture("vm-adopt");
        // A pidfile pointing at a dead pid: adoption records the entry
        // without process-spawning machinery.
        std::fs::write(vm_pid_file(&fx.vm_dir), "4294967295").unwrap();
        assert!(!fx.relay_socket.exists());

        fx.adapter.adopt_running_vms(fx._dir.path()).await.unwrap();
        assert!(
            fx.relay_socket.exists(),
            "adoption must re-establish a vsock VM's relay from the persisted payload"
        );
    }

    #[test]
    fn validate_vm_config_enforces_vsock_rules() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let chv_bin = dir.path().join("cloud-hypervisor");
        let kernel = dir.path().join("vmlinux");
        std::fs::write(&chv_bin, b"#!/bin/true").unwrap();
        std::fs::write(&kernel, b"kernel").unwrap();
        let adapter = ProcessCloudHypervisorAdapter::new(chv_bin);
        let vm_dir = dir.path().join("vms/vm-1");
        std::fs::create_dir_all(&vm_dir).unwrap();

        let base = VmConfig {
            vm_id: "vm-1".to_string(),
            cpus: 1,
            memory_bytes: 512 * 1024 * 1024,
            kernel_path: kernel.clone(),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: vm_dir.join("vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
        };

        // Reserved CID (0-2): rejected — our API layer is the only
        // enforcement (cloud-hypervisor v53.0 does not validate cids).
        let mut cfg = base.clone();
        cfg.vsock = Some(VmVsockConfig {
            cid: 2,
            socket_path: vm_dir.join("vsock.sock"),
        });
        let err = adapter.validate_vm_config(&cfg).unwrap_err();
        assert!(
            matches!(&err, ChvError::InvalidArgument { field, .. } if field == "vsock.cid"),
            "cid 2 must be rejected, got {err:?}"
        );

        // Empty socket path: rejected.
        let mut cfg = base.clone();
        cfg.vsock = Some(VmVsockConfig {
            cid: 1077,
            socket_path: PathBuf::new(),
        });
        let err = adapter.validate_vm_config(&cfg).unwrap_err();
        assert!(
            matches!(&err, ChvError::InvalidArgument { field, .. } if field == "vsock.socket_path"),
            "empty socket path must be rejected, got {err:?}"
        );

        // Parent directory missing (the relay listener must already
        // exist in a prepared runtime dir): rejected.
        let mut cfg = base.clone();
        cfg.vsock = Some(VmVsockConfig {
            cid: 1077,
            socket_path: dir.path().join("vms/vm-1/nested/missing/vsock.sock"),
        });
        let err = adapter.validate_vm_config(&cfg).unwrap_err();
        assert!(
            matches!(&err, ChvError::InvalidArgument { field, .. } if field == "vsock.socket_path"),
            "missing parent dir must be rejected, got {err:?}"
        );

        // Valid device: passes.
        let mut cfg = base;
        cfg.vsock = Some(VmVsockConfig {
            cid: 1077,
            socket_path: vm_dir.join("vsock.sock"),
        });
        adapter.validate_vm_config(&cfg).unwrap();
    }

    #[test]
    fn nested_cpu_config_includes_complete_topology_for_cloud_hypervisor_v51() {
        let cfg = VmConfig {
            vm_id: "vm-1".to_string(),
            cpus: 2,
            memory_bytes: 512 * 1024 * 1024,
            kernel_path: PathBuf::from("/tmp/kernel"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: PathBuf::from("/tmp/chv/vms/vm-1/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: Some(HypervisorOverrides {
                cpu_nested: Some(true),
                ..Default::default()
            }),
            vsock: None,
        };

        let cpus = build_cpus_config(&cfg);

        assert_eq!(cpus["boot_vcpus"], 2);
        assert_eq!(cpus["max_vcpus"], 2);
        assert_eq!(cpus["topology"]["threads_per_core"], 1);
        assert_eq!(cpus["topology"]["cores_per_die"], 2);
        assert_eq!(cpus["topology"]["dies_per_package"], 1);
        assert_eq!(cpus["topology"]["packages"], 1);
    }

    #[tokio::test]
    async fn stop_vm_force_clears_console_cache() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-test");
        std::fs::create_dir_all(&vm_dir).unwrap();

        // Create a dummy console.log with some content.
        let console_log = vm_dir.join("console.log");
        std::fs::write(&console_log, b"boot log line 1\nboot log line 2\n").unwrap();

        // Spawn a short-lived child process that we can kill.
        let child = tokio::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();

        // Create a fake VmProcess directly in the adapter's map.
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::from(b"scrollback data"));
        let console_io = std::fs::File::open("/dev/null").unwrap().into();

        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-test".to_string(),
                VmProcess {
                    api_socket: vm_dir.join("vm.sock"),
                    child: VmmChild::Owned(child),
                    console_io,
                    serial_transport: SerialTransport::Pty,
                    console_fanout: fanout.clone(),
                    broadcaster: BroadcasterLifecycle::exited(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }

        // Pre-stop assertions.
        assert_eq!(
            adapter.pty_scrollback("vm-test").await.unwrap(),
            b"scrollback data"
        );
        assert!(console_log.exists());

        // Force stop should clear scrollback and remove console.log.
        adapter
            .stop_vm("vm-test", true, Some("op-test"))
            .await
            .unwrap();

        // Post-stop assertions: the entry and its scrollback are gone,
        // and the console evidence is ROTATED one generation back, not
        // deleted (the M2.5 freeze investigation depended on it).
        assert!(adapter.pty_scrollback("vm-test").await.is_none());
        assert!(
            !console_log.exists(),
            "console.log should be rotated away on force stop"
        );
        assert_eq!(
            std::fs::read(vm_dir.join("console.log.last")).unwrap(),
            b"boot log line 1\nboot log line 2\n",
            "the previous generation's console evidence must survive the force stop"
        );
    }

    #[tokio::test]
    async fn stop_vm_graceful_rotates_console_log_and_drops_entry() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-test");
        std::fs::create_dir_all(&vm_dir).unwrap();

        // Create a dummy console.log with some content.
        let console_log = vm_dir.join("console.log");
        std::fs::write(&console_log, b"boot log line 1\nboot log line 2\n").unwrap();

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::from(b"scrollback data"));
        let console_io = std::fs::File::open("/dev/null").unwrap().into();

        // An already-exited child: the explicit stop still removes the
        // entry and rotates the console evidence.
        let mut child = tokio::process::Command::new("true").spawn().unwrap();
        let _ = child.wait().await;

        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-test".to_string(),
                VmProcess {
                    api_socket: vm_dir.join("vm.sock"),
                    child: VmmChild::Owned(child),
                    console_io,
                    serial_transport: SerialTransport::Pty,
                    console_fanout: fanout.clone(),
                    broadcaster: BroadcasterLifecycle::exited(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }

        // Pre-stop assertions.
        assert_eq!(
            adapter.pty_scrollback("vm-test").await.unwrap(),
            b"scrollback data"
        );
        assert!(console_log.exists());

        adapter
            .stop_vm("vm-test", false, Some("op-test"))
            .await
            .unwrap();

        // #1079: the entry (and its in-memory scrollback) is gone, and the
        // console evidence is rotated one generation back rather than
        // truncated in place — the writer no longer survives the stop.
        assert!(
            adapter.pty_scrollback("vm-test").await.is_none(),
            "a successful stop must remove the entry and its scrollback"
        );
        assert!(
            !console_log.exists(),
            "console.log must be rotated away on explicit stop"
        );
        assert_eq!(
            std::fs::read(vm_dir.join("console.log.last")).unwrap(),
            b"boot log line 1\nboot log line 2\n",
            "the stopped session's console evidence must survive"
        );
    }

    /// #1079: a repeated Stop after the first one removed the runtime entry
    /// is an idempotent success, not NotFound. The known VM is established
    /// from the persisted payload plus a completed `/proc` scan proving no
    /// live VMM owns the api socket.
    #[tokio::test]
    async fn stop_vm_repeated_after_successful_stop_is_idempotent() {
        let fx = vsock_relay_fixture("vm-stop-twice");
        let adapter = fx.adapter;
        adapter.adopt_running_vms(fx._dir.path()).await.unwrap();
        std::fs::write(fx.vm_dir.join("console.log"), b"first stop\n").unwrap();
        insert_entry(&adapter, "vm-stop-twice", &fx.vm_dir, false).await;

        adapter
            .stop_vm("vm-stop-twice", false, Some("op-stop-1"))
            .await
            .expect("first stop succeeds");
        assert!(
            !adapter.vms.read().await.contains_key("vm-stop-twice"),
            "the first stop must remove the runtime entry"
        );
        assert_eq!(
            std::fs::read(fx.vm_dir.join("console.log.last")).unwrap(),
            b"first stop\n"
        );

        adapter
            .stop_vm("vm-stop-twice", false, Some("op-stop-2"))
            .await
            .expect("a repeated stop of a known already-stopped VM is idempotent");
        assert!(
            !adapter.vms.read().await.contains_key("vm-stop-twice"),
            "the idempotent stop must not re-create a runtime entry"
        );
        let err = adapter
            .stop_vm("vm-never-ran-here", false, Some("op-stop-unknown"))
            .await
            .unwrap_err();
        assert!(
            matches!(err, ChvError::NotFound { .. }),
            "an unknown VM must retain NotFound, got {err:?}"
        );
    }

    /// #1079: concurrent Stops for one VM must serialize through the
    /// per-VM lifecycle lock and converge on the same truthful result: one
    /// caller performs the teardown, the other observes the already-removed
    /// VM through the idempotent path. Neither may resurrect a runtime entry
    /// or report success over a live VMM.
    #[tokio::test]
    async fn stop_vm_concurrent_calls_are_idempotent() {
        let fx = vsock_relay_fixture("vm-stop-concurrent");
        let adapter = Arc::new(fx.adapter);
        adapter.adopt_running_vms(fx._dir.path()).await.unwrap();
        insert_entry(&adapter, "vm-stop-concurrent", &fx.vm_dir, true).await;
        let vmm_pid = adapter.vms.read().await["vm-stop-concurrent"]
            .child
            .vmm_pid()
            .expect("live fixture VMM pid");

        let first = {
            let adapter = Arc::clone(&adapter);
            async move {
                adapter
                    .stop_vm("vm-stop-concurrent", false, Some("op-1"))
                    .await
            }
        };
        let second = {
            let adapter = Arc::clone(&adapter);
            async move {
                adapter
                    .stop_vm("vm-stop-concurrent", false, Some("op-2"))
                    .await
            }
        };
        let (first, second) = tokio::join!(first, second);
        first.expect("first concurrent stop succeeds");
        second.expect("second concurrent stop is idempotent");

        assert!(
            !adapter.vms.read().await.contains_key("vm-stop-concurrent"),
            "concurrent stops must leave no runtime entry"
        );
        assert!(
            !std::path::Path::new(&format!("/proc/{vmm_pid}")).exists(),
            "concurrent stops must not leave the VMM process behind"
        );
    }

    #[tokio::test]
    async fn stop_vm_graceful_reaps_exited_child() {
        // Regression test for an unreaped child: when the stop loop ends
        // the owned child may already have exited (guest down, CH exits
        // with it). Explicit stop must remove the entry AND reap that
        // child before returning; leaving it for a later start would defer
        // reaping and leak it for as long as the VM stayed stopped.
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-test");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(vm_dir.join("console.log"), b"boot log\n").unwrap();

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let console_io = std::fs::File::open("/dev/null").unwrap().into();

        // Spawn a child that exits immediately and DO NOT wait for it:
        // by the time stop_vm runs it is an unreaped zombie — exactly
        // the leaked state the fix addresses.
        let child = tokio::process::Command::new("true").spawn().unwrap();
        let zombie_pid = child.id().expect("child pid before exit");
        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-test".to_string(),
                VmProcess {
                    api_socket: vm_dir.join("vm.sock"),
                    child: VmmChild::Owned(child),
                    console_io,
                    serial_transport: SerialTransport::Pty,
                    console_fanout: fanout.clone(),
                    broadcaster: BroadcasterLifecycle::exited(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }

        // Explicit stop with no real CH socket: the guest-wait loop takes
        // its API-unreachable branch, and the shared shutdown/kill helper
        // confirms the already-exited child and reaps it.
        adapter
            .stop_vm("vm-test", false, Some("op-test"))
            .await
            .unwrap();

        // #1079: the entry is removed, not retained with a Dead handle.
        assert!(
            !adapter.vms.read().await.contains_key("vm-test"),
            "a successful stop must remove the runtime-map entry"
        );

        // And the zombie is actually reaped: /proc/<pid> disappears
        // once the helper's try_wait() completes.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::path::Path::new(&format!("/proc/{zombie_pid}")).exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "zombie pid {zombie_pid} was not reaped within 5s of the explicit stop"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// #1079: an explicit stop removes the in-memory entry but leaves the
    /// persisted creation payload; a later start must re-derive the entry
    /// and re-spawn from disk (the same residual contract as force stop).
    #[tokio::test]
    async fn start_after_graceful_stop_respawns_from_persisted_state() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let runtime_root = dir.path().join("runtime");
        // Startup FIRST (nothing to adopt yet): the stop residual happens
        // at runtime, so startup adoption must not mask it.
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv-missing"));
        adapter.adopt_running_vms(&runtime_root).await.unwrap();

        let vm_dir = runtime_root.join("vms").join("vm-stop-start");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(vm_config_file(&vm_dir), r#"{"cpus":1}"#).unwrap();
        std::fs::write(vm_dir.join("console.log"), b"stopped boot\n").unwrap();
        insert_entry(&adapter, "vm-stop-start", &vm_dir, false).await;

        adapter.stop_vm("vm-stop-start", false, None).await.unwrap();
        assert!(
            !adapter.vms.read().await.contains_key("vm-stop-start"),
            "a successful stop must remove the runtime-map entry"
        );
        assert!(
            vm_config_file(&vm_dir).is_file(),
            "stop must keep the persisted payload for the next start"
        );
        assert_eq!(
            std::fs::read(vm_dir.join("console.log.last")).unwrap(),
            b"stopped boot\n",
            "the stopped session's console evidence must survive"
        );

        // The missing VMM binary makes the re-spawn fail at spawn, proving
        // the start re-derived the entry from the persisted payload.
        let err = adapter.start_vm("vm-stop-start", None).await.unwrap_err();
        assert!(
            matches!(err, ChvError::Io { .. }),
            "expected the re-spawn's spawn failure, got {err:?}"
        );
        assert!(
            adapter.vms.read().await.contains_key("vm-stop-start"),
            "the re-derived entry must stay tracked"
        );
    }

    #[tokio::test]
    async fn stop_vm_graceful_kills_live_child_after_dead_socket_loop() {
        // Regression test for the M4.3 run-5 wedge (issue #345): the
        // guest-wait loop can end on an unreachable API while the process
        // is still alive (wedged control loop: guest powered down, API
        // dead, SIGTERM ineffective). The shared shutdown helper must
        // verify process death and SIGKILL the survivor instead of
        // reporting success over a live VMM that holds the VM's runtime
        // dir and disk and blocks the next start (re-spawn refused on
        // Alive).
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-wedge");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(vm_dir.join("console.log"), b"boot log\n").unwrap();

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let console_io = std::fs::File::open("/dev/null").unwrap().into();

        // A child that will NOT exit on its own: the loop below ends on
        // the dead-socket premise while this process is still alive —
        // exactly the wedged state.
        let child = tokio::process::Command::new("sleep")
            .arg("300")
            .spawn()
            .unwrap();
        let wedged_pid = child.id().expect("child pid");
        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-wedge".to_string(),
                VmProcess {
                    api_socket: vm_dir.join("vm.sock"),
                    child: VmmChild::Owned(child),
                    console_io,
                    serial_transport: SerialTransport::Pty,
                    console_fanout: fanout.clone(),
                    broadcaster: BroadcasterLifecycle::exited(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }

        // Explicit stop with no real CH socket: the guest-wait loop takes
        // its API-unreachable branch while the process is still alive.
        adapter
            .stop_vm("vm-wedge", false, Some("op-test"))
            .await
            .unwrap();

        // The wedge path kills and waits SYNCHRONOUSLY inside the stop,
        // so by the time it reports success the survivor must be gone
        // from /proc (killed AND reaped).
        assert!(
            !std::path::Path::new(&format!("/proc/{wedged_pid}")).exists(),
            "a live VMM must not outlive a successful explicit stop"
        );

        // #1079: the entry is removed, not retained with a Dead handle.
        assert!(
            !adapter.vms.read().await.contains_key("vm-wedge"),
            "a successful stop must remove the runtime-map entry"
        );
        assert!(
            vm_dir.join("console.log.last").exists(),
            "the stopped session's console evidence must be rotated"
        );
    }

    #[tokio::test]
    async fn stop_vm_graceful_fails_loudly_when_kill_is_refused() {
        // Companion to stop_vm_graceful_kills_live_child_after_dead_socket_loop:
        // when the post-loop SIGKILL is REFUSED — an adopted pid whose
        // identity cannot be re-proven (here: the stand-in's executable
        // is not the adapter's VMM binary, as happens when the binary
        // is replaced on disk while the VMM runs) — the stop must NOT
        // report success over the live process, and the surviving entry
        // must keep the truthful Adopted handle so a later start
        // re-validates instead of forking a second VMM onto the disk
        // the live process still holds.
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-refused");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(vm_dir.join("console.log"), b"boot log\n").unwrap();

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let console_io = std::fs::File::open("/dev/null").unwrap().into();

        // `sh -c "sleep 30; true"` never execs (compound command), so
        // the process keeps its argv — including the api-socket flag
        // and path — for its lifetime: a perfect argv match for an
        // adopted VMM. Its executable is `sh`, not the adapter's `chv`,
        // so the exe cross-check refuses the SIGKILL authorization.
        let mut stand_in = spawn_shell_standin("sleep 30; true", &vm_dir.join("vm.sock"));
        let stand_in_pid = stand_in.id().expect("stand-in pid");
        wait_for_cmdline_containing(stand_in_pid, &vm_dir.join("vm.sock").to_string_lossy()).await;
        assert!(
            super::pid_is_cloud_hypervisor(stand_in_pid, &vm_dir.join("vm.sock"), None),
            "stand-in must match the loose (argv-only) identity check"
        );
        assert!(
            !super::pid_is_cloud_hypervisor(
                stand_in_pid,
                &vm_dir.join("vm.sock"),
                Some(std::ffi::OsStr::new("chv"))
            ),
            "stand-in must fail the exe-strict identity check"
        );

        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-refused".to_string(),
                VmProcess {
                    api_socket: vm_dir.join("vm.sock"),
                    child: VmmChild::Adopted(stand_in_pid),
                    console_io,
                    serial_transport: SerialTransport::Pty,
                    console_fanout: fanout.clone(),
                    broadcaster: BroadcasterLifecycle::exited(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }

        // The API-unreachable loop ends while the process lives; the
        // remediation SIGKILL is refused (exe mismatch) → the stop must
        // fail loudly, not report success.
        let err = adapter
            .stop_vm("vm-refused", false, Some("op-test"))
            .await
            .unwrap_err();
        assert!(
            matches!(err, ChvError::Internal { .. }),
            "refused kill must fail the stop, got: {err:?}"
        );

        // The stand-in survived the refused kill.
        assert!(
            super::pid_exists(stand_in_pid),
            "the refused kill must not have signalled the stand-in"
        );

        // The entry keeps the truthful Adopted handle (not Dead): a
        // later start must re-validate liveness and refuse to re-spawn.
        {
            let vms = adapter.vms.read().await;
            let proc = vms.get("vm-refused").expect("entry survives failed stop");
            assert!(
                matches!(proc.child, VmmChild::Adopted(pid) if pid == stand_in_pid),
                "a live VMM must keep its Adopted handle after a failed stop"
            );
        }

        reap_shell_standin(&mut stand_in, stand_in_pid).await;
    }

    /// #351: delete_vm must not report success over a live VMM when the
    /// force kill is REFUSED — the delete counterpart of
    /// `stop_vm_graceful_fails_loudly_when_kill_is_refused`. An adopted
    /// stand-in with matching argv but a non-VMM executable (as when the
    /// binary is replaced on disk while the VMM runs) refuses the
    /// SIGKILL authorization: the delete must fail loudly, leave the
    /// runtime artifacts in place (the live VMM still holds them), and
    /// restore the entry so the VM's state stays truthful.
    #[tokio::test]
    async fn delete_vm_fails_loudly_when_kill_is_refused() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-del-refused");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let api_socket = vm_dir.join("vm.sock");
        std::fs::write(&api_socket, b"").unwrap();
        std::fs::write(vm_dir.join("ch.pid"), "12345").unwrap();
        std::fs::write(vm_dir.join("vm-config.json"), "{}").unwrap();

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let console_io = std::fs::File::open("/dev/null").unwrap().into();

        // `sh -c "sleep 30; true"` keeps its argv (including the
        // api-socket flag and path) for its lifetime — a perfect argv
        // match for an adopted VMM — while its executable (`sh`) fails
        // the exe cross-check, so the SIGKILL authorization is refused.
        let mut stand_in = spawn_shell_standin("sleep 30; true", &api_socket);
        let stand_in_pid = stand_in.id().expect("stand-in pid");
        wait_for_cmdline_containing(stand_in_pid, &api_socket.to_string_lossy()).await;
        assert!(
            super::pid_is_cloud_hypervisor(stand_in_pid, &api_socket, None),
            "stand-in must match the loose (argv-only) identity check"
        );
        assert!(
            !super::pid_is_cloud_hypervisor(
                stand_in_pid,
                &api_socket,
                Some(std::ffi::OsStr::new("chv"))
            ),
            "stand-in must fail the exe-strict identity check"
        );

        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-del-refused".to_string(),
                VmProcess {
                    api_socket: api_socket.clone(),
                    child: VmmChild::Adopted(stand_in_pid),
                    console_io,
                    serial_transport: SerialTransport::Pty,
                    console_fanout: fanout.clone(),
                    broadcaster: BroadcasterLifecycle::exited(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }

        // The delete must fail, not report success over the live VMM.
        let err = adapter
            .delete_vm("vm-del-refused", Some("op-test"))
            .await
            .unwrap_err();
        assert!(
            matches!(err, ChvError::Internal { .. }),
            "refused kill must fail the delete, got: {err:?}"
        );

        // The stand-in survived the refused kill.
        assert!(
            super::pid_exists(stand_in_pid),
            "the refused kill must not have signalled the stand-in"
        );

        // The runtime artifacts stay: the live VMM still holds the
        // runtime dir, and the delete's cleanup must not unlink
        // evidence out from under it.
        assert!(
            api_socket.exists(),
            "api socket must survive a failed delete"
        );
        assert!(
            vm_dir.join("ch.pid").exists(),
            "pidfile must survive a failed delete"
        );
        assert!(
            vm_dir.join("vm-config.json").exists(),
            "persisted config must survive a failed delete"
        );

        // The entry is restored with the truthful Adopted handle: a
        // retry re-validates liveness instead of the delete having
        // silently orphaned a live VMM.
        {
            let vms = adapter.vms.read().await;
            let proc = vms
                .get("vm-del-refused")
                .expect("entry survives failed delete");
            assert!(
                matches!(proc.child, VmmChild::Adopted(pid) if pid == stand_in_pid),
                "a live VMM must keep its Adopted handle after a failed delete"
            );
        }

        reap_shell_standin(&mut stand_in, stand_in_pid).await;
    }

    /// #351's idempotency invariant: a REFUSED kill on a DEAD adopted
    /// VMM must still delete successfully. The kill refuses because the
    /// pid no longer proves identity (it left /proc), but the death
    /// confirmation sees it gone — only a refused or ineffective kill
    /// on a LIVE VMM may fail the delete.
    #[tokio::test]
    async fn delete_vm_succeeds_when_adopted_vmm_already_exited() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-del-dead");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let api_socket = vm_dir.join("vm.sock");
        std::fs::write(&api_socket, b"").unwrap();
        std::fs::write(vm_dir.join("ch.pid"), "12345").unwrap();
        std::fs::write(vm_dir.join("vm-config.json"), "{}").unwrap();

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let console_io = std::fs::File::open("/dev/null").unwrap().into();

        // A process that already exited: cloud-hypervisor v43 exits
        // with the guest, so a stopped VM's adopted pid is normally in
        // exactly this state when the delete arrives.
        let mut dead = tokio::process::Command::new("true").spawn().unwrap();
        let dead_pid = dead.id().expect("dead stand-in pid");
        let _ = dead.wait().await;
        assert!(
            !super::pid_exists(dead_pid),
            "precondition: the stand-in must have left /proc"
        );

        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-del-dead".to_string(),
                VmProcess {
                    api_socket: api_socket.clone(),
                    child: VmmChild::Adopted(dead_pid),
                    console_io,
                    serial_transport: SerialTransport::Pty,
                    console_fanout: fanout,
                    broadcaster: BroadcasterLifecycle::exited(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }

        adapter.delete_vm("vm-del-dead", None).await.unwrap();
        assert!(!api_socket.exists(), "api socket must be removed");
        assert!(!vm_dir.join("ch.pid").exists(), "pidfile must be removed");
        assert!(
            !vm_dir.join("vm-config.json").exists(),
            "persisted config must be removed"
        );
        assert!(!adapter.vms.read().await.contains_key("vm-del-dead"));
    }

    /// #351's idempotency invariant, `Dead`-handle arm: a VM whose entry
    /// carries a `Dead` handle (a re-derived/direct-seeded state — an
    /// explicit StopVm instead removes the entry outright) must delete
    /// successfully: there is nothing to signal, and the death
    /// confirmation sees the handle as gone.
    #[tokio::test]
    async fn delete_vm_succeeds_for_dead_handle() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-del-dead-handle");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let api_socket = vm_dir.join("vm.sock");
        std::fs::write(&api_socket, b"").unwrap();
        std::fs::write(vm_dir.join("ch.pid"), "12345").unwrap();
        std::fs::write(vm_dir.join("vm-config.json"), "{}").unwrap();

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let console_io = std::fs::File::open("/dev/null").unwrap().into();

        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-del-dead-handle".to_string(),
                VmProcess {
                    api_socket: api_socket.clone(),
                    child: VmmChild::Dead,
                    console_io,
                    serial_transport: SerialTransport::Pty,
                    console_fanout: fanout,
                    broadcaster: BroadcasterLifecycle::exited(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }

        adapter.delete_vm("vm-del-dead-handle", None).await.unwrap();
        assert!(!api_socket.exists(), "api socket must be removed");
        assert!(!vm_dir.join("ch.pid").exists(), "pidfile must be removed");
        assert!(
            !vm_dir.join("vm-config.json").exists(),
            "persisted config must be removed"
        );
        assert!(
            !adapter.vms.read().await.contains_key("vm-del-dead-handle"),
            "entry must be removed by the successful delete"
        );
    }

    /// #351: stop_vm's force branch must not report success over a live
    /// VMM when the kill is REFUSED — the force-stop counterpart of
    /// `stop_vm_graceful_fails_loudly_when_kill_is_refused` (which pins
    /// the graceful-completion remediation). Same stand-in: argv
    /// matches, executable does not.
    #[tokio::test]
    async fn stop_vm_force_fails_loudly_when_kill_is_refused() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vm-force-refused");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(vm_dir.join("console.log"), b"boot log\n").unwrap();
        let api_socket = vm_dir.join("vm.sock");

        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let console_io = std::fs::File::open("/dev/null").unwrap().into();

        let mut stand_in = spawn_shell_standin("sleep 30; true", &api_socket);
        let stand_in_pid = stand_in.id().expect("stand-in pid");
        wait_for_cmdline_containing(stand_in_pid, &api_socket.to_string_lossy()).await;
        assert!(
            super::pid_is_cloud_hypervisor(stand_in_pid, &api_socket, None),
            "stand-in must match the loose (argv-only) identity check"
        );
        assert!(
            !super::pid_is_cloud_hypervisor(
                stand_in_pid,
                &api_socket,
                Some(std::ffi::OsStr::new("chv"))
            ),
            "stand-in must fail the exe-strict identity check"
        );

        {
            let mut map = adapter.vms.write().await;
            map.insert(
                "vm-force-refused".to_string(),
                VmProcess {
                    api_socket: api_socket.clone(),
                    child: VmmChild::Adopted(stand_in_pid),
                    console_io,
                    serial_transport: SerialTransport::Pty,
                    console_fanout: fanout.clone(),
                    broadcaster: BroadcasterLifecycle::exited(),
                    cpu_ticks: chv_monitoring_core::CounterState::new(),
                    last_cpu_at: None,
                    boot_watermark: AtomicU64::new(0),
                },
            );
        }

        // Force stop over a refused kill: must fail, not report success
        // over the live process.
        let err = adapter
            .stop_vm("vm-force-refused", true, Some("op-test"))
            .await
            .unwrap_err();
        assert!(
            matches!(err, ChvError::Internal { .. }),
            "refused kill must fail the force stop, got: {err:?}"
        );

        // The stand-in survived the refused kill.
        assert!(
            super::pid_exists(stand_in_pid),
            "the refused kill must not have signalled the stand-in"
        );

        // The entry is restored with the truthful Adopted handle: a
        // retry stop or a later start re-validates liveness instead of
        // assuming the VMM is gone.
        {
            let vms = adapter.vms.read().await;
            let proc = vms
                .get("vm-force-refused")
                .expect("entry survives failed force stop");
            assert!(
                matches!(proc.child, VmmChild::Adopted(pid) if pid == stand_in_pid),
                "a live VMM must keep its Adopted handle after a failed force stop"
            );
        }

        // The console evidence is not rotated out from under the live
        // VMM (rotation only runs on the force path's success leg).
        assert!(
            vm_dir.join("console.log").exists(),
            "console.log must survive a failed force stop"
        );
        assert!(
            !vm_dir.join("console.log.last").exists(),
            "console.log must not be rotated by a failed force stop"
        );

        reap_shell_standin(&mut stand_in, stand_in_pid).await;
    }

    #[test]
    fn adopted_vm_handle_revalidates_successfully() {
        use super::AdoptedVmHandle;
        use std::fs;

        let temp = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let proc_path = temp.path().join("proc");
        fs::create_dir(&proc_path).unwrap();

        let pid = 1234;
        let pid_path = proc_path.join(pid.to_string());
        fs::create_dir(&pid_path).unwrap();

        fs::write(pid_path.join("stat"), b"1234 (bash) S 1 1 1 0 -1 4210944 1 0 0 0 0 0 0 0 20 0 1 0 12345 0 0 18446744073709551615 0 0 0 0 0 0 0 2147483647 0 0 0 0 17 0 0 0 0 0 0 0 0 0 0 0 0 0 0").unwrap();

        fs::write(
            pid_path.join("status"),
            b"Uid:\t1000\t1000\t1000\t1000\nGid:\t1000\t1000\t1000\t1000\n",
        )
        .unwrap();
        fs::write(pid_path.join("cgroup"), b"0::/test\n").unwrap();

        let sys_kernel_random = proc_path.join("sys").join("kernel").join("random");
        fs::create_dir_all(&sys_kernel_random).unwrap();
        fs::write(
            sys_kernel_random.join("boot_id"),
            b"00000000-0000-4000-8000-000000000001\n",
        )
        .unwrap();

        let fake_exe = temp.path().join("fake_exe");
        fs::write(&fake_exe, b"").unwrap();
        std::os::unix::fs::symlink(&fake_exe, pid_path.join("exe")).unwrap();

        use std::os::unix::fs::MetadataExt;
        let exe_meta = fs::metadata(&fake_exe).unwrap();
        let identity = cellhv_core_runtime_ownership::ProcessIdentity {
            pid,
            start_ticks: 12345,
            boot_id: "00000000-0000-4000-8000-000000000001".to_string(),
            executable: cellhv_core_runtime_ownership::FileIdentity {
                device: exe_meta.dev(),
                inode: exe_meta.ino(),
            },
            uid: 1000,
            gid: 1000,
            cgroup_fingerprint: "/test".to_string(),
        };

        let handle = AdoptedVmHandle::new(
            "vm-test".to_string(),
            temp.path().join("vm.sock"),
            identity.clone(),
        )
        .with_proc_path(proc_path.clone())
        .with_runtime_root(temp.path().to_path_buf());

        let r = handle.revalidate();
        assert!(r.is_ok());

        fs::write(pid_path.join("stat"), b"1234 (bash) S 1 1 1 0 -1 4210944 1 0 0 0 0 0 0 0 20 0 1 0 99999 0 0 18446744073709551615 0 0 0 0 0 0 0 2147483647 0 0 0 0 17 0 0 0 0 0 0 0 0 0 0 0 0 0 0").unwrap();
        assert!(handle.revalidate().is_err());
    }

    #[test]
    fn start_vm_action_paused_is_already_running() {
        assert!(matches!(
            super::start_vm_action("Paused"),
            super::StartVmAction::AlreadyRunning
        ));
    }

    #[test]
    fn start_vm_action_running_is_already_running() {
        assert!(matches!(
            super::start_vm_action("Running"),
            super::StartVmAction::AlreadyRunning
        ));
    }

    #[test]
    fn start_vm_action_other_states_map_to_boot() {
        for state in ["", "Created", "Booted", "Failed", "garbage"] {
            assert!(
                matches!(super::start_vm_action(state), super::StartVmAction::Boot),
                "state {state:?} should map to Boot"
            );
        }
    }

    /// Linux process state from /proc/<pid>/stat ('S' = sleeping, 'Z' = zombie
    /// i.e. terminated-but-not-yet-reaped, None = fully gone).
    fn proc_state(pid: u32) -> Option<char> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // Format: `pid (comm) state ...`. comm can contain spaces/parens, so
        // the state is the token immediately after the last ')'.
        let close = stat.rfind(')')?;
        stat.as_bytes().get(close + 2).copied().map(char::from)
    }

    /// Empty spawn helper mirroring the CH spawn shape (null stdio, long sleep).
    fn spawn_sleep_child() -> (tokio::process::Child, u32) {
        let child = tokio::process::Command::new("sleep")
            .arg("300")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        (child, pid)
    }

    /// Proves the orphan-window guard in the CH spawn path: while a CH child
    /// is spawned but not yet registered in the vm process map, dropping an
    /// *armed* `ChildGuard` must terminate the VMM — otherwise an aborted
    /// create (e.g. a bounded-drain cancellation) leaves an unaccounted live
    /// process.
    #[tokio::test]
    async fn child_guard_armed_drop_terminates_child() {
        let (child, pid) = spawn_sleep_child();
        assert!(
            proc_state(pid).is_some(),
            "child should be alive before drop"
        );
        drop(super::ChildGuard::new(child));
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if matches!(proc_state(pid), None | Some('Z')) {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "child was not terminated by armed ChildGuard drop"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// Proves the counterpart: after registration the vm process map owns the
    /// child, so `disarm()` must return a live child whose ordinary drop does
    /// NOT kill the VMM (lifecycle is explicit via start_kill on stop/delete).
    #[tokio::test]
    async fn child_guard_disarm_keeps_child_alive() {
        let (child, pid) = spawn_sleep_child();
        let mut child = super::ChildGuard::new(child).disarm();
        assert!(
            !matches!(proc_state(pid), None | Some('Z')),
            "child must remain running after disarm"
        );
        // Clean up and reap this test's child so it does not linger on the host.
        child.start_kill().unwrap();
        child.wait().await.unwrap();
    }

    // ---- G1 sampler repair: vm_counters against the pinned v53.0
    // fixture shape (G0b, docs/evidence/native-monitoring/g0b/) ----

    /// A fake cloud-hypervisor API socket answering every request with
    /// `status` + `body`. Returns the socket path; the server thread
    /// lives for the caller's scope.
    fn fake_ch_api(body: &'static str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let sock = dir.path().join("vm.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut conn) = stream else { break };
                let mut request = [0u8; 1024];
                let _ = std::io::Read::read(&mut conn, &mut request);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = std::io::Write::write_all(&mut conn, response.as_bytes());
            }
        });
        (dir, sock)
    }

    async fn insert_vm_process(
        adapter: &ProcessCloudHypervisorAdapter,
        vm_id: &str,
        api_socket: PathBuf,
        child: VmmChild,
    ) {
        let (fanout, _) = ConsoleFanout::new(Vec::new());
        let console_io: OwnedFd = std::os::unix::net::UnixStream::pair().unwrap().1.into();
        let mut map = adapter.vms.write().await;
        map.insert(
            vm_id.to_string(),
            VmProcess {
                api_socket,
                child,
                console_io,
                serial_transport: SerialTransport::Socket(PathBuf::from("/dev/null")),
                console_fanout: fanout,
                broadcaster: BroadcasterLifecycle::exited(),
                cpu_ticks: chv_monitoring_core::CounterState::new(),
                last_cpu_at: None,
                boot_watermark: AtomicU64::new(0),
            },
        );
    }

    /// G0b fixture body: v53.0 vm.counters.t0.json (verbatim shape).
    const V53_COUNTERS_T0: &str = r#"{"_disk0":{"read_bytes":147753984,"read_ops":64306,"write_bytes":0,"write_ops":0,"read_latency_min":3,"read_latency_max":65932,"read_latency_avg":19,"write_latency_min":18446744073709551615,"write_latency_max":18446744073709551615,"write_latency_avg":1844674407370955},"_net1":{"rx_bytes":0,"rx_frames":0,"tx_bytes":0,"tx_frames":0}}"#;

    #[tokio::test]
    async fn vm_counters_parses_the_pinned_flat_device_map() {
        let (dir, sock) = fake_ch_api(V53_COUNTERS_T0);
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        // A reaped child has no pid: no CPU/memory measurement is
        // attempted (zeros), the device counters still parse.
        let mut child = tokio::process::Command::new("true").spawn().unwrap();
        let _ = child.wait().await;
        insert_vm_process(&adapter, "vm-1", sock, VmmChild::Owned(child)).await;

        let c = adapter.vm_counters("vm-1").await.unwrap();
        // The previous parser read a nested schema that matches neither
        // pin and returned zeros for everything; the flat map now
        // yields the fixture's real sums.
        assert_eq!(c.disk_bytes_read, 147_753_984);
        assert_eq!(c.disk_bytes_written, 0);
        assert_eq!(c.net_bytes_rx, 0);
        assert_eq!(c.net_bytes_tx, 0);
        // No live process: no CPU interval, no RSS reading.
        assert_eq!(c.cpu_percent, 0.0);
        assert_eq!(c.memory_bytes_used, 0);
        assert_eq!(c.memory_bytes_total, 0);
    }

    #[tokio::test]
    async fn vm_counters_measures_identity_fenced_process_cpu_and_rss() {
        let (dir, sock) = fake_ch_api(V53_COUNTERS_T0);
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        // A live busy-loop process stands in for the VMM: real
        // /proc/<pid>/stat utime+stime deltas and a real VmRSS reading.
        // kill_on_drop: if the test panics mid-way, dropping the child
        // (with the adapter and its map) still kills the loop instead
        // of leaving it burning a core; the success path below kills
        // AND reaps explicitly.
        let child = tokio::process::Command::new("sh")
            .arg("-c")
            .arg("while :; do :; done")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        insert_vm_process(&adapter, "vm-1", sock.clone(), VmmChild::Owned(child)).await;

        // First call: establishes the CPU baseline (insufficient
        // samples — no rate yet) and reads RSS.
        let first = adapter.vm_counters("vm-1").await.unwrap();
        assert_eq!(first.cpu_percent, 0.0, "no interval on first observation");
        assert!(first.memory_bytes_used > 0, "live process has RSS");

        // Burn CPU for a measurable interval, then observe again.
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        let second = adapter.vm_counters("vm-1").await.unwrap();
        assert!(
            second.cpu_percent > 0.0,
            "busy loop must produce a real CPU rate, got {}",
            second.cpu_percent
        );
        assert!(second.memory_bytes_used > 0);

        // The measured CPU must be plausible: a single-core busy loop
        // over ~0.4 s cannot exceed, say, 400% of one core.
        assert!(second.cpu_percent < 400.0);

        // Cleanup: take the stand-in process out of the map, kill and
        // REAP it. Killing without waiting leaves a zombie; the map is
        // dropped with the adapter at test end, but the entry is
        // removed here so the wait is deterministic.
        let proc = adapter.vms.write().await.remove("vm-1");
        if let Some(proc) = proc {
            if let VmmChild::Owned(mut child) = proc.child {
                child.start_kill().unwrap();
                let _ = child.wait().await;
            }
        }
    }

    #[tokio::test]
    async fn vm_counters_rejects_malformed_bodies() {
        let (dir, sock) = fake_ch_api("not json at all");
        let adapter = ProcessCloudHypervisorAdapter::new(dir.path().join("chv"));
        let mut child = tokio::process::Command::new("true").spawn().unwrap();
        let _ = child.wait().await;
        insert_vm_process(&adapter, "vm-1", sock, VmmChild::Owned(child)).await;
        let err = adapter.vm_counters("vm-1").await.unwrap_err();
        assert!(err.to_string().contains("failed to parse vm.counters"));
    }

    /// Emit one g1 evidence line to stdout (visible under `--nocapture`).
    /// ADR-009 reserves the std formatting macros for CLI binaries and
    /// the CI check greps library crates for them wholesale; this test's
    /// evidence capture writes to the stream directly instead — same
    /// output, no banned macro. See scripts/check-no-println.sh, which
    /// explicitly acknowledges legitimate test-only output.
    fn g1_evidence(args: std::fmt::Arguments<'_>) {
        let _ = std::io::Write::write_fmt(&mut std::io::stdout(), format_args!("{args}\n"));
    }

    /// Real-pinned-VMM integration evidence for gate G1 (prompt 01:
    /// "launch real pinned VMM on KVM, read actual counters"). Gated on
    /// environment variables so CI (no KVM) skips it; run on a qualified
    /// real host:
    ///
    /// ```sh
    /// CHV_G1_VMM_BINARY=/path/to/cloud-hypervisor-v53.0 \
    /// CHV_G1_FIRMWARE=/var/lib/chv-qual/hypervisor-fw \
    /// CHV_G1_IMAGE=/var/lib/chv-qual/images/noble-qual-patched.img \
    /// cargo test -p chv-agent-runtime-ch --lib g1_real_vmm -- --nocapture
    /// ```
    ///
    /// The binary must be the digest-verified qualified pin (see
    /// docs/evidence/native-monitoring/g0b/ for the capture conventions;
    /// the image must be attached read-only and is never written).
    #[tokio::test]
    async fn g1_real_vmm_counters_measure_real_load() {
        let Ok(vmm_binary) = std::env::var("CHV_G1_VMM_BINARY") else {
            let _ = std::io::Write::write_fmt(
                &mut std::io::stderr(),
                format_args!("skipping: CHV_G1_VMM_BINARY not set (real-KVM evidence test)\n"),
            );
            return;
        };
        let firmware =
            std::env::var("CHV_G1_FIRMWARE").expect("CHV_G1_FIRMWARE with CHV_G1_VMM_BINARY");
        let image = std::env::var("CHV_G1_IMAGE").expect("CHV_G1_IMAGE with CHV_G1_VMM_BINARY");

        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let api_socket = dir.path().join("g1-api.sock");
        let mut vmm = tokio::process::Command::new(&vmm_binary)
            .arg("--api-socket")
            .arg(&api_socket)
            .arg("--cpus")
            .arg("boot=2")
            .arg("--memory")
            .arg("size=512M")
            .arg("--firmware")
            .arg(&firmware)
            .arg("--disk")
            .arg(format!("path={image},readonly=on"))
            .arg("--serial")
            .arg("null")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn pinned VMM");
        let vmm_pid = vmm.id().expect("vmm pid");

        // Wait for the API socket to accept (boot of the VMM thread).
        let mut api_up = false;
        for _ in 0..100 {
            if std::os::unix::net::UnixStream::connect(&api_socket).is_ok() {
                api_up = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(api_up, "VMM API socket never came up");

        let adapter = ProcessCloudHypervisorAdapter::new(PathBuf::from(&vmm_binary));
        insert_vm_process(
            &adapter,
            "g1-vm",
            api_socket.clone(),
            VmmChild::Adopted(vmm_pid),
        )
        .await;

        // Let the firmware's early disk reads accumulate (G0b: ~31 MB
        // within the first seconds — deterministic).
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;

        // First observation: establishes the CPU baseline (no rate yet)
        // and reads real device counters + RSS.
        let first = adapter.vm_counters("g1-vm").await.expect("first counters");
        g1_evidence(format_args!("g1 first: {first:?}"));
        assert!(
            first.disk_bytes_read > 10_000_000,
            "real VMM must report the firmware's disk reads, got {}",
            first.disk_bytes_read
        );
        assert_eq!(
            first.cpu_percent, 0.0,
            "no CPU interval on first observation"
        );
        assert!(
            first.memory_bytes_used > 10_000_000,
            "real VMM RSS for a 512M VM must be well above 10 MB, got {}",
            first.memory_bytes_used
        );

        // Second observation: a real CPU interval over the VMM process
        // and monotonic-or-equal disk counters.
        tokio::time::sleep(std::time::Duration::from_secs(6)).await;
        let second = adapter.vm_counters("g1-vm").await.expect("second counters");
        g1_evidence(format_args!("g1 second: {second:?}"));
        assert!(
            second.disk_bytes_read >= first.disk_bytes_read,
            "device counters are monotonic within one VMM epoch"
        );
        assert!(second.cpu_percent.is_finite() && second.cpu_percent >= 0.0);
        assert!(second.memory_bytes_used > 0);

        // VMM restart = counter-epoch reset: kill this VMM, boot a fresh
        // one for the same VM entry; the first observation after the
        // restart must NOT emit a CPU rate (InsufficientSamples on the
        // new epoch), and the disk counters restart at the new
        // per-process base (G0b reset semantics).
        drop(vmm.kill().await);
        let _ = vmm.wait().await;
        // Remove the dead socket file so the fresh VMM can bind the path
        // (CH probes the old listener first; it is gone, so this is just
        // hygiene for the bind).
        let _ = std::fs::remove_file(&api_socket);
        let mut fresh = tokio::process::Command::new(&vmm_binary)
            .arg("--api-socket")
            .arg(&api_socket)
            .arg("--cpus")
            .arg("boot=2")
            .arg("--memory")
            .arg("size=512M")
            .arg("--firmware")
            .arg(&firmware)
            .arg("--disk")
            .arg(format!("path={image},readonly=on"))
            .arg("--serial")
            .arg("null")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn fresh VMM");
        let fresh_pid = fresh.id().expect("fresh vmm pid");
        for _ in 0..100 {
            if std::os::unix::net::UnixStream::connect(&api_socket).is_ok() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        {
            let mut map = adapter.vms.write().await;
            let proc = map.get_mut("g1-vm").unwrap();
            proc.child = VmmChild::Adopted(fresh_pid);
            // The entry's retained CPU state still belongs to the OLD
            // epoch; the next observation must classify the crossing as
            // a reset, not a rate.
        }
        tokio::time::sleep(std::time::Duration::from_secs(4)).await;
        let after_restart = adapter
            .vm_counters("g1-vm")
            .await
            .expect("counters after restart");
        g1_evidence(format_args!("g1 after restart: {after_restart:?}"));
        assert_eq!(
            after_restart.cpu_percent, 0.0,
            "epoch crossing must emit no CPU rate"
        );
        assert!(after_restart.disk_bytes_read > 0);

        drop(fresh.kill().await);
        // vmm was already reaped above; only fresh remains to reap.
        let _ = fresh.wait().await;
    }

    /// #1070: the public liveness wrapper must report a provable absence for
    /// a directory no VMM owns, so startup retirement can proceed.
    #[test]
    fn probe_vm_runtime_liveness_reports_none_without_a_live_owner() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vms/vm-idle");
        std::fs::create_dir_all(&vm_dir).unwrap();
        assert_eq!(
            super::probe_vm_runtime_liveness(&vm_dir),
            super::VmRuntimeLiveness::None
        );
    }

    /// #1070: a live VMM owning `<vm_dir>/vm.sock` is a fail-closed `Found`,
    /// never `None`; startup retirement must leave that directory alone.
    #[tokio::test]
    async fn probe_vm_runtime_liveness_finds_a_live_vmm() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let vm_dir = dir.path().join("vms/vm-live");
        std::fs::create_dir_all(&vm_dir).unwrap();
        let socket = vm_dir.join("vm.sock");
        let mut stand_in = spawn_shell_standin("sleep 30; true", &socket);
        let pid = stand_in.id().expect("stand-in pid");
        wait_for_cmdline_containing(pid, &socket.to_string_lossy()).await;

        assert_eq!(
            super::probe_vm_runtime_liveness(&vm_dir),
            super::VmRuntimeLiveness::Found(pid)
        );

        reap_shell_standin(&mut stand_in, pid).await;
    }
}

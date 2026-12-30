use async_trait::async_trait;
use chv_errors::ChvError;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

pub mod boot_image;
pub mod resources;
pub mod seed;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct VmInfo {
    pub state: String,
    pub cpus: u32,
    pub memory_bytes: u64,
    /// Configured maximum vCPUs (`config.cpus.max_vcpus`). A live vCPU
    /// increase cannot exceed this reservation.
    #[serde(default)]
    pub max_cpus: u32,
    /// Configured memory hotplug method (for example `Acpi`), when the VMM
    /// advertises one. Absent means no hotplug configuration is proven.
    #[serde(default)]
    pub memory_hotplug_method: Option<String>,
    /// Configured memory hotplug capacity in bytes, when present.
    #[serde(default)]
    pub memory_hotplug_size: u64,
    /// Truthful live memory size in bytes from `vm.info`'s top-level
    /// `memory_actual_size` (#1254). `None` (serialized as JSON `null`) when
    /// the VMM does not report it; never fabricated as zero.
    #[serde(default)]
    pub memory_actual_size: Option<u64>,
    /// Live `config.platform` object reported by `vm.info`, when the VMM
    /// advertises one. `None` when absent or null.
    #[serde(default)]
    pub platform: Option<serde_json::Value>,
    /// Live virtio-balloon target size in bytes from `vm.info`'s
    /// `config.balloon.size` (#1254). `None` when the VMM reports no balloon
    /// device or no parseable target; never fabricated from desired state.
    #[serde(default)]
    pub balloon_size_bytes: Option<u64>,
}

/// Result of a compute-only VM definition update at the adapter seam.
///
/// The process adapter owns the per-VM lifecycle lock across inspection,
/// persisted-config rewrite, and any VMM operation, so the Core runtime only
/// needs the outcome classification for logging/observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComputeUpdateOutcome {
    /// The VM was not running; the target compute was persisted atomically
    /// for the next boot/respawn. No live VMM resize was issued.
    PersistedForNextBoot,
    /// The running VM already matched the target compute; the persisted
    /// next-boot config was verified/converged without a VMM side effect.
    AlreadyConverged,
}

/// #1204 B4.2 internal live-compute progress sink. The adapter invokes this
/// under its per-VM lifecycle lock to durably record per-dimension progress
/// before and after the VMM effect. Implementations must fail closed when the
/// durable write cannot be established.
#[async_trait]
pub trait LiveComputeProgressSink: Send + Sync {
    #[allow(clippy::too_many_arguments)]
    async fn record_progress(
        &self,
        dimension: cellhv_core_types::LiveComputeDimension,
        phase: cellhv_core_types::LiveComputeProgressPhase,
        target: u64,
        observed: u64,
        attempt: u32,
        error_code: Option<&str>,
        reason: Option<&str>,
    ) -> Result<(), ChvError>;

    /// Prior durable `verified` progress loaded from the operation journal.
    /// A retry must inspect durable events together with live state and never
    /// repeat a verified dimension. Default `false` preserves simple sinks.
    fn has_verified_progress(
        &self,
        dimension: cellhv_core_types::LiveComputeDimension,
        target: u64,
    ) -> bool {
        matches!(
            self.latest_progress(dimension),
            Some((cellhv_core_types::LiveComputeProgressPhase::Verified, observed_target))
                if observed_target == target
        )
    }

    /// Latest durable progress `(phase, target)` for one dimension, in durable
    /// sequence order. Retries inspect this together with live `vm.info` and
    /// never blindly resend an unverified dimension.
    fn latest_progress(
        &self,
        _dimension: cellhv_core_types::LiveComputeDimension,
    ) -> Option<(cellhv_core_types::LiveComputeProgressPhase, u64)> {
        None
    }
}

/// Result classification of the gated reservation-aware live compute update.
/// Deterministic preflight/pre-send refusals are returned as `Err`; only
/// post-send ambiguity/partial outcomes use these non-error variants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveComputeUpdateOutcome {
    /// Every dimension was already at target; persisted configuration was
    /// converged/read back without any `/vm.resize` call.
    AlreadyConverged {
        observed_cpus: u32,
        observed_memory_bytes: u64,
    },
    /// Every changed dimension was applied and verified, and persisted
    /// configuration converged/read back.
    Converged {
        observed_cpus: u32,
        observed_memory_bytes: u64,
    },
    /// At least one dimension was confirmed applied while another required
    /// dimension could not be applied (deterministic refusal before its
    /// send). The confirmed compute was persisted before returning.
    Partial {
        confirmed_cpu_target: Option<u64>,
        confirmed_memory_target: Option<u64>,
        observed_cpus: u32,
        observed_memory_bytes: u64,
    },
    /// Post-send outcome could not be attributed safely. `dimension` is set
    /// when a dimension-specific progress `ambiguous` event was recorded;
    /// `None` requires an operation-level result `ambiguous` event.
    Ambiguous {
        dimension: Option<cellhv_core_types::LiveComputeDimension>,
        error_code: String,
        reason: String,
    },
}

/// What a start/reboot observed about guest execution (#1032).
///
/// Only [`BootObservation::Observed`] is positive evidence that the guest
/// actually began executing (a kernel banner on the serial console). Callers
/// must not report `Healthy` from the other variants.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BootObservation {
    /// A kernel banner at/after the boot boundary proved execution.
    #[default]
    Observed,
    /// The VM was already running; this call did not attempt a fresh boot.
    AlreadyRunning,
    /// The VM has no serial-console capture configured (serial mode `Off` or
    /// `Null`), so guest execution cannot be observed. This is an
    /// unverified-liveness configuration, not a qualified boot.
    Unobservable,
}

/// Point-in-time runtime counters for one VM (legacy VmStateReport
/// transport shape).
///
/// Field semantics after the G1 sampler repair (native monitoring
/// campaign, #602; measured on the qualified v53.0 pin — see
/// `docs/evidence/native-monitoring/g0b/`):
///
/// - `cpu_percent` — percent of one core across all vCPUs, from
///   identity-fenced VMM-process CPU time deltas (the pinned
///   `vm.counters` API exposes no CPU counter). `0` also covers
///   "no valid interval yet" and "counter epoch reset" — the legacy
///   transport has no quality field; the v1 sample path replaces this
///   with quality-carrying samples.
/// - `memory_bytes_used` — **host-accounted** VMM-process RSS, not the
///   guest working set. `memory_bytes_total` is the configured guest
///   memory; the two are not comparable (the native spec's host/guest
///   memory split).
/// - `disk_*`/`net_*` — cumulative device counters summed from the
///   pinned `vm.counters` flat device map. A field whose sum is
///   unavailable (a device missing it) is reported as `0` here — again
///   a legacy-transport flattening the sample path replaces.
#[derive(Debug, Clone, Default)]
pub struct VmCounters {
    pub cpu_percent: f64,
    pub memory_bytes_used: u64,
    pub memory_bytes_total: u64,
    pub disk_bytes_read: u64,
    pub disk_bytes_written: u64,
    pub net_bytes_rx: u64,
    pub net_bytes_tx: u64,
    /// Whether `cpu_percent` is a real measurement this cycle (a
    /// process interval elapsed, the VMM identity held, and no epoch
    /// reset intervened). `false` ⇒ the legacy transport flattens to
    /// `0`; the v1 sample path must emit a non-valid quality sample,
    /// never a zero.
    pub cpu_percent_measured: bool,
    /// Whether `memory_bytes_used` is a real reading (the VMM process
    /// identity held for the `/proc/<pid>/stat` read). Same honesty
    /// rule as `cpu_percent_measured`.
    pub memory_measured: bool,
    /// Per-device cumulative counters keyed by the VMM's device id
    /// (`_disk0`, `_net1`, …), straight from the pinned flat
    /// `vm.counters` map — never summed across devices. The summed
    /// `disk_*`/`net_*` fields stay for the legacy transport.
    pub disk_read_by_device: std::collections::BTreeMap<String, u64>,
    pub disk_write_by_device: std::collections::BTreeMap<String, u64>,
    pub net_rx_by_device: std::collections::BTreeMap<String, u64>,
    pub net_tx_by_device: std::collections::BTreeMap<String, u64>,
    /// `(boot_id, vmm start ticks)` identity of the VMM process that
    /// produced these counters — the epoch fence for every counter in
    /// this struct. `None` ⇒ the process identity could not be
    /// established this cycle, and counter samples must not be emitted
    /// (a counter without its epoch cannot be delta-subtracted safely
    /// across a VMM restart).
    pub counter_epoch: Option<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct VmConfig {
    pub vm_id: String,
    pub cpus: u32,
    pub memory_bytes: u64,
    /// #1204 B4.1 create-time vCPU reservation ceiling. `None` preserves the
    /// historical unreserved (`max_vcpus == cpus`) payload bytes.
    pub max_vcpus: Option<u32>,
    /// #1204 B4.1 create-time memory reservation ceiling. `None` preserves
    /// historical unreserved payload bytes (no memory hotplug keys).
    pub max_memory_bytes: Option<u64>,
    /// #1204 B4.1 create-time memory hotplug method. `VirtioMem` is
    /// recognized by the type but rejected by runtime validation in B4.1.
    pub memory_hotplug_method: Option<cellhv_core_types::MemoryHotplugMethod>,
    /// ADR-055 slice 1 explicit `cpus.topology`; `None` preserves historical
    /// payload bytes (unless the nested-CPU override synthesizes one).
    pub topology: Option<chv_common::hypervisor::CpuTopology>,
    /// ADR-055 slice 1 explicit `cpus.core_scheduling`; `None` preserves
    /// historical payload bytes.
    pub core_scheduling: Option<chv_common::hypervisor::CoreScheduling>,
    pub kernel_path: PathBuf,
    pub firmware_path: Option<PathBuf>,
    /// Explicit v1 boot mode. `None` preserves the legacy path-based behavior
    /// (firmware path present => firmware, otherwise direct kernel).
    pub boot_mode: Option<chv_common::BootMode>,
    /// Direct-kernel initramfs path resolved from the same boot artifact set.
    pub initramfs_path: Option<PathBuf>,
    /// Direct-kernel command line (contract §7).
    pub cmdline: Option<String>,
    /// Durable v1 boot identity (contract §6/§7) carried only in memory and
    /// persisted in the per-VM `vm-boot-identity.json` sidecar; never written
    /// into `vm-config.json`. `None` preserves the legacy path-based behavior.
    pub boot_identity: Option<cellhv_core_types::VmBootSpecV1>,
    pub disks: Vec<VmDiskConfig>,
    pub nics: Vec<VmNicConfig>,
    pub api_socket_path: PathBuf,
    pub cloud_init_userdata: Option<String>,
    pub hypervisor_overrides: Option<chv_common::hypervisor::HypervisorOverrides>,
    /// Optional virtio-vsock device (G5 monitoring transport). Strictly
    /// opt-in: `None` — the default — attaches no device and changes
    /// nothing about the VM. The CID is node-scoped (unique among the
    /// running VMs of one host) and assigned by the node authority, not
    /// the control plane; the socket path is the host-side Unix socket
    /// the VMM proxies guest connections to, owned by the node agent —
    /// never a VMM API or control socket.
    pub vsock: Option<VmVsockConfig>,
    /// #1254: optional virtio-balloon device. Strictly opt-in: `None` — the
    /// default — attaches no device and leaves the historical create payload
    /// byte-identical.
    pub balloon: Option<chv_common::balloon::BalloonConfig>,
    /// #1250: stable CHV-owned SMBIOS platform identity emitted into
    /// `vm-config.json` and the CH `platform` create payload. `None` preserves
    /// the pre-change payload shape (optional `kvm_hyperv` only).
    pub platform_identity: Option<chv_common::platform::PlatformIdentity>,
}

/// Runtime-only resolved boot payload (contract §10). Never persisted by the
/// control plane or written into the Core journal as host paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedVmBootPayload {
    Firmware {
        firmware_path: PathBuf,
    },
    DirectKernel {
        kernel_path: PathBuf,
        initramfs_path: Option<PathBuf>,
        cmdline: String,
    },
}

/// The virtio-vsock device contract (cloud-hypervisor `VsockConfig`:
/// `cid` must be `>= 3`; `socket` is the host-side proxy path).
#[derive(Debug, Clone)]
pub struct VmVsockConfig {
    /// Guest CID. `>= 3` (0–2 are reserved: null, hypervisor, host).
    pub cid: u32,
    /// Host-side Unix socket path (under the VM's runtime dir).
    pub socket_path: PathBuf,
}

/// Node-side vsock device preparation shared by every authority path
/// (the Core runtime, the legacy reconciler, and the legacy direct RPC):
/// allocate a durable node-scoped CID from the node's cursor and derive
/// the device socket path under the VM's runtime dir. The caller
/// supplies the node runtime dir (cursor home, e.g.
/// `/var/lib/chv/agent`) and the VM's runtime dir (device socket home).
pub fn prepare_vm_vsock_device(
    node_runtime_dir: &Path,
    vm_dir: &Path,
) -> std::io::Result<VmVsockConfig> {
    let cid = allocate_vsock_cid(&node_runtime_dir.join("vsock-cid-cursor"))?;
    Ok(VmVsockConfig {
        cid,
        socket_path: vm_dir.join("vsock.sock"),
    })
}

/// The fixed guest→host port of the monitoring transport over vsock
/// (the guest connects to CID 2 / `VMADDR_CID_HOST` on this port).
///
/// This is a cross-component contract constant: the pinned
/// cloud-hypervisor v53.0 vsock muxer maps a guest connection to host
/// port `P` onto the Unix socket path `"<device_socket>_<P>"`, so the
/// node-side relay listener filename and the guest's dial target must
/// agree exactly. It is deliberately NOT configurable in v1 — a
/// guest-configured port the relay does not mirror would silently
/// RST every connection. The value is mirrored as a constant in
/// `cmd/chv-monitor-agent` (the guest crate cannot depend on this
/// one); the g5 rig asserts both sides agree.
pub const VSOCK_MONITOR_PORT: u32 = 1024;

/// First CID the allocator hands out (above the reserved 0–2 and any
/// well-known low CIDs, leaving headroom for manual/operator use).
const VSOCK_CID_FLOOR: u32 = 1000;
/// Last CID the allocator hands out; allocation fails loudly beyond it
/// rather than wrapping into reuse.
const VSOCK_CID_CEILING: u32 = 4_000_000_000;

/// Durable, monotonic guest-CID allocation for one node (G5, prompt-06
/// task 2: CID allocation, uniqueness, lifecycle and restart ownership
/// must be explicit).
///
/// The pinned cloud-hypervisor v53.0 does NOT register guest CIDs with
/// the host kernel and does not validate them — uniqueness is a CHV
/// convention, not a kernel hazard (see ADR-026 and the vsock contract).
/// The allocator still makes the convention explicit, durable and
/// restart-stable:
///
/// - CIDs come from a persisted cursor file (durable node state, e.g.
///   `/var/lib/chv/agent/vsock-cid-cursor`) and are strictly monotonic:
///   no two `vm.create` calls on one node ever get the same CID, and
///   CIDs are never recycled after a VM is deleted.
/// - A VMM respawn keeps a VM's CID (it is persisted in the VM's
///   `vm-config.json`); only a fresh create allocates.
/// - A missing cursor file means a fresh node (allocation starts at the
///   floor); a cursor that EXISTS but is malformed fails loudly —
///   guessing could reuse a CID a running VM still carries in its
///   `vm-config.json`. Recovery is explicit: restore the file to a
///   value at or above every allocated CID.
///
/// The read-modify-write is guarded by an exclusive `flock` on a
/// sidecar lock file (`<cursor>.lock`, never renamed) so concurrent
/// creates on one node cannot interleave it.
pub fn allocate_vsock_cid(cursor_path: &Path) -> std::io::Result<u32> {
    use std::io::{Read, Write};

    if let Some(parent) = cursor_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // The commit below REPLACES the value file atomically (tmp+fsync+
    // rename), so the flock must live on a separate, never-renamed
    // lock file: a lock taken on the value file itself could end up
    // held on a dead inode after a concurrent winner's rename (the
    // loser would wake and read the stale pre-commit value — handing
    // out a CID already committed to another VM). The sidecar's inode
    // is stable for the node's lifetime, so the lock always guards the
    // current read-modify-write.
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(cursor_path.with_extension("lock"))?;
    lock_file.lock()?;
    let outcome = (|| -> std::io::Result<u32> {
        let mut buf = String::new();
        match std::fs::OpenOptions::new()
            .read(true)
            .truncate(false)
            .open(cursor_path)
        {
            Ok(mut file) => {
                file.read_to_string(&mut buf)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        // Decide from the content UNDER the lock (a pre-lock existence
        // check races concurrent first allocations). Empty means no
        // allocation has ever committed — either a fresh node, or a
        // crash before the very first write — so starting at the floor
        // is correct and re-use-free. Non-empty and unparseable means
        // a torn write; guessing could reuse a CID a running VM still
        // carries in its vm-config.json, so that fails loudly.
        let last = if buf.trim().is_empty() {
            VSOCK_CID_FLOOR - 1
        } else {
            match buf.trim().parse::<u32>() {
                Ok(v) => v,
                Err(_) => {
                    return Err(std::io::Error::other(format!(
                        "vsock CID cursor at {} is malformed (content {:?}); refusing to \
                         guess — restore it to a value at or above every allocated CID \
                         (each VM's vm-config.json records its vsock cid)",
                        cursor_path.display(),
                        buf.trim()
                    )));
                }
            }
        };
        let next = last
            .checked_add(1)
            .filter(|n| *n <= VSOCK_CID_CEILING)
            .ok_or_else(|| {
                std::io::Error::other(format!(
                    "vsock CID cursor at {} is exhausted (ceiling {}); the node cannot \
                     allocate another vsock CID",
                    cursor_path.display(),
                    VSOCK_CID_CEILING
                ))
            })?;
        // Atomic commit via tmp+fsync+rename: a reader can never
        // observe a torn value (the rename is atomic), and the data is
        // on disk before the rename is (fsync before rename, directory
        // fsync after). The write-in-place pattern this replaces could
        // crash between the write and the set_len and leave a
        // PARSEABLE-BUT-SMALLER value — e.g. "10000" torn to "1000" —
        // which the next allocation would silently treat as the
        // baseline, rebasing the cursor below CIDs already committed to
        // live VMs' vm-config.json and reopening reuse. A readback
        // cannot catch that (the torn value is only observed by the
        // NEXT process, whose own write then verifies intact); only
        // an atomic replace removes the window.
        let tmp_path = cursor_path.with_extension("tmp");
        {
            use std::fs::OpenOptions;
            let mut tmp = OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&tmp_path)?;
            write!(tmp, "{next}")?;
            tmp.sync_all()?;
        }
        std::fs::rename(&tmp_path, cursor_path)?;
        if let Some(parent) = cursor_path.parent() {
            // Best-effort: a failed directory fsync degrades to
            // "durable after the next flush", never to torn content.
            let _ = std::fs::File::open(parent).and_then(|d| d.sync_all());
        }
        Ok(next)
    })();
    // A failed unlock would mask the primary error; the lock is also
    // released when the file drops, so the outcome is what matters.
    let _ = lock_file.unlock();
    outcome
}

/// Maximum virtio-blk serial length accepted by Cloud Hypervisor v53
/// (`virtio_blk.h` `VIRTIO_BLK_ID_BYTES`).
pub const VIRTIO_BLK_SERIAL_MAX_BYTES: usize = 20;

/// Fixed prefix of a CHV-derived virtio-blk serial.
pub const VIRTIO_BLK_SERIAL_PREFIX: &str = "chv";

/// Derive the deterministic, stable virtio-blk guest serial for a durable CHV
/// volume id.
///
/// Scheme: `chv` followed by the first 17 lowercase hex characters of
/// `SHA-256("chv-virtio-blk-serial-v1:" + volume_id)`. The result is exactly
/// [`VIRTIO_BLK_SERIAL_MAX_BYTES`] ASCII bytes and strongly collision-resistant
/// (68 bits of SHA-256, with a recognizable CHV prefix). Linux exposes the
/// guest link as `/dev/disk/by-id/virtio-<serial>`.
///
/// The durable CHV volume id is validated with the canonical safe-id contract;
/// empty, path-like, non-ASCII, control-byte, or otherwise unsafe ids are
/// refused rather than ambiguously truncated. Callers must pass the durable
/// volume id (`DiskSpec.volume_id` in legacy or
/// `StorageAttachmentRef.storage_ref` in Core-managed mode), never an ephemeral
/// attachment handle.
pub fn virtio_blk_serial_for_volume_id(volume_id: &str) -> Result<String, ChvError> {
    if !chv_common::is_safe_id(volume_id) {
        return Err(ChvError::InvalidArgument {
            field: "volume_id".to_string(),
            reason: format!(
                "virtio-blk serial requires a non-empty safe CHV volume id \
                 (ASCII letters, digits, '.', '_', '-', at most 128 characters); got {volume_id:?}"
            ),
        });
    }
    let digest = chv_common::sha256_hex(&format!("chv-virtio-blk-serial-v1:{volume_id}"));
    let hash_chars = VIRTIO_BLK_SERIAL_MAX_BYTES - VIRTIO_BLK_SERIAL_PREFIX.len();
    let serial = format!("{VIRTIO_BLK_SERIAL_PREFIX}{}", &digest[..hash_chars]);
    Ok(serial)
}

/// Validate a persisted or snapshot disk `serial` against the Cloud Hypervisor
/// v53 contract: 1..=20 printable ASCII bytes with no control bytes.
///
/// The derived CHV serial is always 20 ASCII bytes; this validator also
/// accepts shorter legacy/hand-authored ASCII serials already present in
/// persisted configs and snapshots. It rejects empty, oversized, non-ASCII,
/// and control-byte serials fail-closed.
pub fn validate_virtio_blk_serial(serial: &str) -> Result<(), String> {
    if serial.is_empty() {
        return Err("must not be empty".to_string());
    }
    if serial.len() > VIRTIO_BLK_SERIAL_MAX_BYTES {
        return Err(format!(
            "must not exceed {VIRTIO_BLK_SERIAL_MAX_BYTES} bytes"
        ));
    }
    if !serial
        .bytes()
        .all(|byte| byte.is_ascii() && !byte.is_ascii_control())
    {
        return Err(
            "must contain only printable ASCII bytes without control characters".to_string(),
        );
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct VmDiskConfig {
    pub path: PathBuf,
    pub read_only: bool,
    pub id: Option<String>,
    /// Deterministic virtio-blk guest serial derived from the durable CHV
    /// volume id (`None` for disks outside the data-disk scheme, such as the
    /// cloud-init seed ISO and legacy synthetic test disks).
    pub serial: Option<String>,
    /// Declared disk image format (`raw`/`qcow2`), when known. `Some` wins
    /// over path-extension inference in the `vm.create` payload; `None`
    /// keeps the historical extension inference. Recovered from a persisted
    /// hot-add payload so a VMM respawn replays the declared intent.
    pub image_type: Option<String>,
    /// Open this disk with O_DIRECT (`vm.create` disk `direct`, ADR-031
    /// §3, E07.2d). Default `false` (buffered) at every construction
    /// site; only a migratable `nfs` disk carries `true`. Not serialized
    /// — the field becomes the `direct` key in the persisted
    /// `vm-config.json` payload.
    pub direct: bool,
    /// #1258: validated per-disk I/O QoS. `None` emits no
    /// `rate_limiter_config` key so historical payloads stay byte-identical.
    pub qos: Option<DiskQos>,
}

#[derive(Debug, Clone)]
pub struct VmNicConfig {
    /// Stable persisted NIC/port identity (`<attachment_id>::<network_ref>`
    /// for new Core/legacy creates). `None` preserves legacy direct callers
    /// whose payload omits `net[].id`.
    pub id: Option<String>,
    pub network_id: String,
    pub mac_address: String,
    pub ip_address: String,
    pub tap_name: String,
    pub cidr: String,
    pub gateway: String,
    /// Effective network MTU when it differs from Cloud Hypervisor's default
    /// 1500. `None`/1500 is omitted from the CH payload and legacy configs
    /// stay byte-identical.
    pub mtu: Option<u32>,
}

/// Cloud Hypervisor's default virtio-net MTU.
pub const DEFAULT_NET_MTU: u32 = 1500;
/// Cloud Hypervisor v53 net MTU lower bound (`MIN_MTU`).
pub const MIN_NET_MTU: u32 = 1280;
/// CHV/network L2 MTU upper bound.
pub const MAX_NET_MTU: u32 = 9000;

/// Normalize a network MTU for Cloud Hypervisor/runtime propagation. Unset,
/// zero, and the explicit default 1500 all collapse to `None` (omitted);
/// non-default values must stay within the supported 1280-9000 range.
pub fn normalize_net_mtu(mtu: Option<u32>) -> Result<Option<u32>, ChvError> {
    match mtu {
        None | Some(0) | Some(DEFAULT_NET_MTU) => Ok(None),
        Some(mtu) if (MIN_NET_MTU..=MAX_NET_MTU).contains(&mtu) => Ok(Some(mtu)),
        Some(mtu) => Err(ChvError::InvalidArgument {
            field: "mtu".to_string(),
            reason: format!("mtu {mtu} is outside the valid range 1280-9000"),
        }),
    }
}

/// ADR-053 O2b: post-add observation of the live VMM's device set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddedDiskObservation {
    /// The live VMM reports the exact requested disk id/path/open mode/type.
    Present,
    /// The live VMM reports no matching disk (proven absent).
    Absent,
    /// The live VMM's device set could not be read or the matching entry did
    /// not prove the requested open mode/type.
    Uninspectable,
}

#[derive(Debug, Clone)]
pub struct AddDiskParams {
    pub path: PathBuf,
    pub read_only: bool,
    pub id: Option<String>,
    /// Deterministic virtio-blk guest serial derived from the durable CHV
    /// volume id; persisted with the hot-added disk so respawn/restore keeps
    /// the same guest identity. `None` preserves legacy callers that do not
    /// supply a serial.
    pub serial: Option<String>,
    /// Declared disk image format (`raw`/`qcow2`) carried from the storage
    /// attachment, when known. `Some` is emitted as Cloud Hypervisor's
    /// `image_type`; `None` omits the key so Cloud Hypervisor autodetects
    /// exactly as it did before this field existed. Never inferred from the
    /// path: an NFS qcow2 volume is still exported as `{id}.img`.
    pub image_type: Option<String>,
    /// O_DIRECT intent for a hot-plugged disk (E07.2d). Honoured when the
    /// runtime persists the disk into `vm-config.json` so a VMM respawn
    /// replays the same open mode; defaults to buffered for every legacy
    /// caller that does not set it.
    pub direct: bool,
    /// #1258: validated per-disk I/O QoS. `None` omits `rate_limiter_config`
    /// from the live `vm.add-disk` body and the persisted config.
    pub qos: Option<DiskQos>,
}

/// ADR-053 O2c: post-add observation of the live VMM's network device set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddedNetObservation {
    /// The live VMM reports the exact requested NIC id/tap/MAC.
    Present,
    /// The live VMM reports no matching NIC (proven absent).
    Absent,
    /// The live VMM's network device set could not be read or a matching
    /// entry was malformed/ambiguous.
    Uninspectable,
}

#[derive(Debug, Clone)]
pub struct AddNetParams {
    pub tap_name: String,
    pub mac_address: String,
    pub id: Option<String>,
    /// Effective network MTU when it differs from the default 1500.
    pub mtu: Option<u32>,
}

/// Failure phase for [`HypervisorAdapter::snapshot_vm_lifecycle`].
///
/// The caller needs the phase to distinguish a pre-effect inspection refusal
/// from a post-pause/ post-snapshot outcome that may have left the guest
/// paused or the artifact partial.
#[derive(Debug)]
pub enum SnapshotVmFailure {
    /// `vm.info` failed before any mutation.
    Inspect(ChvError),
    /// Pause failed; neither snapshot nor resume was attempted.
    Pause(ChvError),
    /// The snapshot request failed; a running guest was resumed successfully.
    Snapshot(ChvError),
    /// The snapshot request failed and the guest could not be proven resumed.
    SnapshotAndResume {
        snapshot: ChvError,
        resume: ChvError,
    },
    /// The snapshot succeeded or was indeterminate, but the guest could not be
    /// proven resumed.
    Resume(ChvError),
    /// The caller's resume gate refused the post-snapshot resume. The guest is
    /// left paused for inspection. `snapshot_error` preserves the snapshot
    /// request outcome (when it failed) so a post-send
    /// `OutcomeUnknown`/`Timeout` snapshot is not reported as a definite
    /// conflict when the artifact may be partial or committed.
    ResumeRefused {
        reason: String,
        snapshot_error: Option<ChvError>,
    },
}

/// Durable resume fence consulted by the snapshot lifecycle between the
/// snapshot request and resuming a paused guest.
#[async_trait]
pub trait SnapshotResumeGate: Send + Sync {
    /// `Some(reason)` refuses the internal resume; the guest stays paused.
    ///
    /// The lifecycle calls this after the snapshot and again immediately
    /// before sending the resume request (under the adapter's per-VM lifecycle
    /// lock when it has one), so a fence persisted between those points is
    /// still honoured. Implementations must be read-only with respect to the
    /// guest and must not acquire a lock that is held while waiting on the
    /// adapter lifecycle lock.
    async fn resume_refusal(&self, vm_id: &str, operation_id: &str) -> Option<String>;

    /// The internal resume succeeded for this operation.
    async fn resume_admitted(&self, vm_id: &str, operation_id: &str);
}

/// One stopped-VM network attachment mutation executed by a hypervisor
/// adapter while the adapter holds the per-VM lifecycle lock and has proven
/// the VM stopped.
///
/// The callback owns the nwd side effects and the persisted
/// `vm-config.json`/cloud-init mutation. Returning `Err` keeps the adapter's
/// teardown and rollback path intact; the adapter must not mutate the VMM
/// after a failed callback.
#[async_trait]
pub trait StoppedVmNetworkMutation: Send + Sync {
    async fn apply(&self) -> Result<(), ChvError>;
}

/// Outcome of [`HypervisorAdapter::apply_stopped_vm_network_mutation`].
#[derive(Debug)]
pub enum StoppedVmNetworkMutationError {
    /// The adapter could not prove the VM is in a stopped CH state
    /// (`Stopped`/`Created`/`Shutdown`), or could not read its state safely.
    /// Carries diagnostic context; callers map it to the stable public
    /// operator-facing refusal.
    RequiresStoppedVm { reason: String },
    /// The pre-callback VMM teardown or the mutation callback failed.
    Failed(ChvError),
}

/// One live-VM network attachment mutation executed by a hypervisor adapter
/// while the adapter holds the per-VM lifecycle lock and has proven the VM
/// Running.
///
/// The callback owns the nwd port attach/rollback, live `vm.add-net` and
/// observation, and persisted `vm-config.json` convergence. Returning `Err`
/// surfaces to the adapter without any further VMM mutation.
///
/// Lock order: the adapter's per-VM lifecycle lock is held for the whole
/// callback. Implementations may call nwd, whose ordering is
/// `network_op_lock -> fabric_ops -> executor/nft locks`; nwd never calls back
/// into the agent adapter, so the strict order is
/// `agent per-VM lifecycle lock -> nwd per-network lock -> fabric_ops ->
/// executor/nft locks` and cannot deadlock.
#[async_trait]
pub trait LiveVmNetworkAttachMutation: Send + Sync {
    async fn apply(&self) -> Result<(), ChvError>;
}

/// Outcome of [`HypervisorAdapter::apply_live_vm_network_attach`].
#[derive(Debug)]
pub enum LiveVmNetworkAttachMutationError {
    /// The adapter could not prove the VM is in the Running CH state, or could
    /// not read its state safely. Carries diagnostic context; callers map it
    /// to the stable public operator-facing refusal.
    RequiresRunningVm { reason: String },
    /// The pre-callback VMM inspection or the mutation callback failed.
    Failed(ChvError),
}

#[async_trait]
pub trait HypervisorAdapter: Send + Sync + 'static {
    // --- VM Lifecycle ---
    async fn create_vm(
        &self,
        config: &VmConfig,
        operation_id: Option<&str>,
    ) -> Result<String, ChvError>;
    async fn start_vm(
        &self,
        vm_id: &str,
        operation_id: Option<&str>,
    ) -> Result<BootObservation, ChvError>;
    async fn stop_vm(
        &self,
        vm_id: &str,
        force: bool,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError>;
    async fn delete_vm(&self, vm_id: &str, operation_id: Option<&str>) -> Result<(), ChvError>;
    async fn reboot_vm(
        &self,
        vm_id: &str,
        operation_id: Option<&str>,
    ) -> Result<BootObservation, ChvError>;
    async fn pause_vm(&self, vm_id: &str, operation_id: Option<&str>) -> Result<(), ChvError>;
    async fn resume_vm(&self, vm_id: &str, operation_id: Option<&str>) -> Result<(), ChvError>;
    async fn power_button(&self, vm_id: &str, operation_id: Option<&str>) -> Result<(), ChvError>;
    /// Inject a non-maskable interrupt into a running guest.
    ///
    /// Diagnostic side effect only: implementations must not mutate persisted
    /// desired/observed VM power state. The default fails closed so unrelated
    /// adapters cannot silently report success.
    ///
    /// This low-level entry point does not probe the live VM state or acquire
    /// an adapter-owned lifecycle lock beyond what the implementation itself
    /// does. Lifecycle admission paths (Core runtime and legacy NMI handler)
    /// MUST call [`Self::inject_nmi_if_running`] so the live Running proof and
    /// the `vm.nmi` send are atomic against pause/stop.
    async fn inject_nmi(&self, _vm_id: &str, _operation_id: Option<&str>) -> Result<(), ChvError> {
        Err(ChvError::Unimplemented {
            reason: "NMI injection is unsupported by this hypervisor adapter".to_string(),
        })
    }

    /// Atomically prove the live VMM is `Running` and inject an NMI under the
    /// adapter's per-VM lifecycle lock.
    ///
    /// Implementations that own a per-VM lifecycle lock MUST acquire it before
    /// probing `vm.info`, MUST hold it across the Running check and the
    /// `vm.nmi` send, and MUST issue zero `vm.nmi` requests when the VM is not
    /// Running, missing, or uninspectable. A pause/stop that wins the lock
    /// before this operation must therefore prevent the NMI entirely.
    ///
    /// Refusals use the stable NMI precondition/not-found shapes:
    /// `NotFound` for an absent VM, `Precondition("INJECT_NMI_VM_STATE_UNOBSERVED")`
    /// when the live state cannot be read, and
    /// `Precondition("INJECT_NMI_VM_NOT_RUNNING")` for any non-Running state.
    /// Post-send transport ambiguity keeps `OutcomeUnknown`/`Timeout`.
    ///
    /// The default fails closed as `Unimplemented` so adapters that cannot
    /// provide the atomic probe+send contract never silently weaken it.
    async fn inject_nmi_if_running(
        &self,
        _vm_id: &str,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        Err(ChvError::Unimplemented {
            reason:
                "atomic running-guarded NMI injection is unsupported by this hypervisor adapter"
                    .to_string(),
        })
    }

    // --- Resource Management ---
    async fn resize_vm(
        &self,
        vm_id: &str,
        cpus: Option<u32>,
        memory_bytes: Option<u64>,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError>;

    /// Apply a desired-definition compute update (vCPUs and memory),
    /// optionally atomically converging the persisted next-boot platform
    /// identity in the same replacement.
    ///
    /// This is the Core `UpdateVm` seam: adapters that implement it own the
    /// per-VM lifecycle lock across inspection, persisted next-boot config
    /// convergence, and any VMM side effect. When `platform` is `Some`, the
    /// adapter validates the identity against `vm_id` before any side effect
    /// and atomically merges the canonical platform object with the target
    /// compute into the persisted next-boot `vm-config.json` (preserving
    /// unrelated fields such as `platform.kvm_hyperv`). When `platform` is
    /// `None`, existing persisted platform configuration is preserved and
    /// never dropped.
    ///
    /// A running VM whose observed compute already matches the target
    /// converges persisted configuration (including a requested platform
    /// assignment) without a live VMM side effect; a running VM that needs a
    /// live change must be refused before any side effect unless the adapter
    /// genuinely supports and preflights it. A non-running VM persists the
    /// target config atomically for the next boot/respawn.
    ///
    /// The default is a typed refusal so adapters that have not implemented
    /// compute updates fail closed rather than silently reporting success.
    async fn update_vm_compute(
        &self,
        _vm_id: &str,
        _cpus: u32,
        _memory_bytes: u64,
        _platform: Option<&chv_common::platform::PlatformIdentity>,
        _operation_id: Option<&str>,
    ) -> Result<ComputeUpdateOutcome, ChvError> {
        Err(ChvError::Unimplemented {
            reason: "compute update is unsupported by this hypervisor adapter".to_string(),
        })
    }

    /// Apply a full desired-definition compute update, including ADR-055
    /// slice-1 `topology`/`core_scheduling` replacement (explicit `None`
    /// clears the previously persisted opt-in). Adapters that have not
    /// implemented placement-aware updates delegate only legacy no-placement
    /// computes and refuse requests carrying explicit placement.
    async fn update_vm_compute_spec(
        &self,
        vm_id: &str,
        compute: &cellhv_core_types::ComputeSpec,
        platform: Option<&chv_common::platform::PlatformIdentity>,
        operation_id: Option<&str>,
    ) -> Result<ComputeUpdateOutcome, ChvError> {
        if compute.topology.is_some() || compute.core_scheduling.is_some() {
            return Err(ChvError::Unimplemented {
                reason: "topology/core_scheduling compute updates are unsupported by this hypervisor adapter".to_string(),
            });
        }
        if compute.max_vcpus.is_some()
            || compute.max_memory_bytes.is_some()
            || compute.memory_hotplug_method.is_some()
        {
            return Err(ChvError::Precondition {
                code: cellhv_core_types::COMPUTE_RESERVATION_SUPPORT_UNPROVEN.to_string(),
                reason: "compute reservation fields are unsupported by this hypervisor adapter; refusing to strip or apply them through the legacy compute update path"
                    .to_string(),
            });
        }
        self.update_vm_compute(
            vm_id,
            compute.vcpus,
            compute.memory_bytes,
            platform,
            operation_id,
        )
        .await
    }

    /// #1204 B4.2 gated reservation-aware live compute update. Default fails
    /// closed as `Unimplemented`. Implementations MUST acquire the per-VM
    /// lifecycle lock, re-check the live state, immutable reservation proof
    /// (`max_cpus`, ACPI method, exact memory hotplug capacity), growth-only
    /// bounds, and granularity before any side effect; apply changed
    /// dimensions deterministically CPU-then-memory, skipping dimensions
    /// already at target; record durable `send` progress before each VMM
    /// `/vm.resize` request; verify post-send `vm.info` and persisted-config
    /// rewrite/readback; record `verified`; and never use the legacy
    /// `resize_vm` method, resume/stop/restart the VM, or blindly resend.
    async fn live_update_vm_compute_spec(
        &self,
        _vm_id: &str,
        _compute: &cellhv_core_types::ComputeSpec,
        _platform: Option<&chv_common::platform::PlatformIdentity>,
        _operation_id: Option<&str>,
        _attempt: u32,
        _progress: &dyn LiveComputeProgressSink,
    ) -> Result<LiveComputeUpdateOutcome, ChvError> {
        Err(ChvError::Unimplemented {
            reason:
                "reservation-aware live compute update is unsupported by this hypervisor adapter"
                    .to_string(),
        })
    }

    /// Converge the persisted next-boot platform identity without mutating a
    /// live VMM.
    ///
    /// #1250: assigning the stable SMBIOS identity to an existing VM is a
    /// metadata-only Core update. The adapter owns the per-VM lifecycle lock
    /// and atomically rewrites only the persisted `vm-config.json` platform
    /// fields for the next cold boot/respawn. A running guest is never
    /// changed: for a tracked non-running VMM the adapter retires that VMM
    /// after the durable rewrite so the next start respawns from the updated
    /// payload instead of `/vm.boot`ing stale config. Missing persisted
    /// config (the VM was never materialized on this node) is a no-op; a
    /// malformed persisted payload fails closed.
    ///
    /// The default fails closed as `Unimplemented`.
    async fn update_vm_platform_identity(
        &self,
        _vm_id: &str,
        _platform: &chv_common::platform::PlatformIdentity,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        Err(ChvError::Unimplemented {
            reason: "platform identity update is unsupported by this hypervisor adapter"
                .to_string(),
        })
    }

    /// Converge a VM's next-boot hugepage memory policy under the adapter's
    /// per-VM lifecycle lock (#1256 slice 2). Implementations MUST refuse
    /// live-VMM states (including Running/Paused) typed `Precondition`
    /// `HUGE_PAGE_UPDATE_REQUIRES_STOPPED` before any config or VMM mutation,
    /// atomically rewrite/readback/verify the persisted next-boot config for
    /// non-live states, clear the explicit size key when absent, and retire a
    /// stale non-running tracked VMM only after durable convergence. The
    /// default fails closed as `Unimplemented`.
    async fn update_vm_hugepage_policy(
        &self,
        _vm_id: &str,
        _memory_hugepages: Option<bool>,
        _memory_hugepage_size_bytes: Option<u64>,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        Err(ChvError::Unimplemented {
            reason: "hugepage policy update is unsupported by this hypervisor adapter".to_string(),
        })
    }

    /// Retarget a VM's configured virtio-balloon live under the adapter's
    /// per-VM lifecycle lock (#1254).
    ///
    /// Implementations MUST require a configured balloon and a live Running
    /// VMM, MUST validate the target against live configured memory bounds,
    /// MUST issue the live Cloud Hypervisor resize without restarting the VM,
    /// and MUST converge the persisted next-boot `vm-config.json` balloon
    /// target. The default fails closed as `Unimplemented`.
    async fn update_vm_balloon_target(
        &self,
        _vm_id: &str,
        _desired_balloon_bytes: u64,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        Err(ChvError::Unimplemented {
            reason: "balloon target update is unsupported by this hypervisor adapter".to_string(),
        })
    }

    /// Run a stopped-VM network attachment mutation under the adapter's
    /// per-VM lifecycle lock and stopped-state proof.
    ///
    /// The adapter MUST prove the VM stopped under the lock before invoking
    /// `mutation`, MUST hold the lock across the proof, teardown, callback and
    /// any rollback/cleanup, and MUST reject any state it cannot prove is one
    /// of the Cloud Hypervisor stopped vocabulary (`Stopped`, `Created`,
    /// `Shutdown`) or an absent/`NotFound` VMM. Every tracked VMM reporting
    /// that stopped vocabulary is torn down BEFORE `mutation` runs so its
    /// stale loaded config cannot be reused by the next start; a teardown
    /// failure MUST restore the live runtime entry and fail without running
    /// the callback, while a callback failure after successful teardown
    /// leaves the VMM truthfully retired so a retry converges. The default
    /// fails closed as `Unimplemented`.
    async fn apply_stopped_vm_network_mutation(
        &self,
        _vm_id: &str,
        _operation_id: Option<&str>,
        _mutation: &dyn StoppedVmNetworkMutation,
    ) -> Result<(), StoppedVmNetworkMutationError> {
        Err(StoppedVmNetworkMutationError::Failed(
            ChvError::Unimplemented {
                reason: "stopped-VM network mutation is unsupported by this hypervisor adapter"
                    .to_string(),
            },
        ))
    }

    /// Run a live-VM network attachment mutation under the adapter's per-VM
    /// lifecycle lock and Running-state proof.
    ///
    /// The adapter MUST acquire the per-VM lifecycle lock, recheck that the
    /// VMM is `Running` under that lock before invoking `mutation`, MUST hold
    /// the lock across the callback, and MUST NOT send `vm.add-net` if the VM
    /// is not Running or its state cannot be read. A pause/stop that completes
    /// while the mutation waits for the lock must serialize ahead of the
    /// mutation and prevent every side effect.
    ///
    /// Lock order: the per-VM lifecycle lock is held while `mutation` runs.
    /// The runtime callback calls nwd, whose own ordering is
    /// `network_op_lock -> fabric_ops -> executor/nft locks`; nwd never calls
    /// back into the agent adapter, so there is no inversion.
    ///
    /// The default fails closed as `Unimplemented`.
    async fn apply_live_vm_network_attach(
        &self,
        _vm_id: &str,
        _operation_id: Option<&str>,
        _mutation: &dyn LiveVmNetworkAttachMutation,
    ) -> Result<(), LiveVmNetworkAttachMutationError> {
        Err(LiveVmNetworkAttachMutationError::Failed(
            ChvError::Unimplemented {
                reason: "live-VM network attachment is unsupported by this hypervisor adapter"
                    .to_string(),
            },
        ))
    }

    async fn add_disk(
        &self,
        vm_id: &str,
        params: &AddDiskParams,
        operation_id: Option<&str>,
    ) -> Result<String, ChvError>;

    /// Observe whether the live VMM currently owns the exact requested disk.
    /// ADR-053 O2b online attach requires positive `Present` observation
    /// after `add_disk`; RPC acceptance alone is never success. The default
    /// fails closed as unsupported so an adapter cannot silently skip proof.
    async fn observe_added_disk(
        &self,
        _vm_id: &str,
        _params: &AddDiskParams,
        _operation_id: Option<&str>,
    ) -> Result<AddedDiskObservation, ChvError> {
        Err(ChvError::Unimplemented {
            reason: "added-disk observation is unsupported by this hypervisor adapter".to_string(),
        })
    }

    async fn remove_device(
        &self,
        vm_id: &str,
        device_id: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError>;

    async fn add_net(
        &self,
        vm_id: &str,
        params: &AddNetParams,
        operation_id: Option<&str>,
    ) -> Result<String, ChvError>;

    /// Observe whether the live VMM currently owns the exact requested NIC.
    /// ADR-053 O2c online NIC attach requires positive `Present` observation
    /// after `add_net`; RPC acceptance alone is never success. The default
    /// fails closed as unsupported so an adapter cannot silently skip proof.
    async fn observe_added_net(
        &self,
        _vm_id: &str,
        _params: &AddNetParams,
        _operation_id: Option<&str>,
    ) -> Result<AddedNetObservation, ChvError> {
        Err(ChvError::Unimplemented {
            reason: "added-net observation is unsupported by this hypervisor adapter".to_string(),
        })
    }

    async fn resize_disk(
        &self,
        vm_id: &str,
        disk_id: &str,
        new_size_bytes: u64,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError>;

    // --- Introspection ---
    async fn vm_info(&self, vm_id: &str) -> Result<VmInfo, ChvError>;
    async fn vm_counters(&self, vm_id: &str) -> Result<VmCounters, ChvError>;
    async fn ping(&self, vm_id: &str) -> Result<bool, ChvError>;

    // --- Snapshots ---
    async fn snapshot_vm(
        &self,
        vm_id: &str,
        destination: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError>;

    /// Coordinate a crash-consistent VM snapshot under one adapter-owned
    /// per-VM lifecycle lock: inspect the guest, pause it when running, issue
    /// the snapshot, consult `resume_gate`, and resume a paused guest whether
    /// the snapshot succeeded or failed.
    ///
    /// Adapters that own a per-VM lifecycle lock MUST override this method so
    /// the lock spans `vm.info` -> pause -> snapshot -> gate -> resume. The
    /// default preserves the per-call contract for adapters without one.
    async fn snapshot_vm_lifecycle(
        &self,
        vm_id: &str,
        destination: &str,
        operation_id: &str,
        resume_gate: &dyn SnapshotResumeGate,
    ) -> Result<(), SnapshotVmFailure> {
        let info = self
            .vm_info(vm_id)
            .await
            .map_err(SnapshotVmFailure::Inspect)?;
        let was_running = info.state.eq_ignore_ascii_case("running");
        if was_running {
            self.pause_vm(vm_id, Some(operation_id))
                .await
                .map_err(SnapshotVmFailure::Pause)?;
        }
        let snapshot_result = self
            .snapshot_vm(vm_id, destination, Some(operation_id))
            .await;
        if was_running {
            if let Some(reason) = resume_gate.resume_refusal(vm_id, operation_id).await {
                return Err(SnapshotVmFailure::ResumeRefused {
                    reason,
                    snapshot_error: snapshot_result.err(),
                });
            }
            // Re-check immediately before issuing the resume request. A fence
            // persisted after the first check (including while an adapter
            // reads the live state before resuming) must still keep the guest
            // paused.
            if let Some(reason) = resume_gate.resume_refusal(vm_id, operation_id).await {
                return Err(SnapshotVmFailure::ResumeRefused {
                    reason,
                    snapshot_error: snapshot_result.err(),
                });
            }
            if let Err(resume_error) = self.resume_vm(vm_id, Some(operation_id)).await {
                return Err(match snapshot_result {
                    Ok(()) => SnapshotVmFailure::Resume(resume_error),
                    Err(snapshot_error) => SnapshotVmFailure::SnapshotAndResume {
                        snapshot: snapshot_error,
                        resume: resume_error,
                    },
                });
            }
            resume_gate.resume_admitted(vm_id, operation_id).await;
        }
        match snapshot_result {
            Ok(()) => Ok(()),
            Err(error) => Err(SnapshotVmFailure::Snapshot(error)),
        }
    }

    async fn restore_snapshot(
        &self,
        vm_id: &str,
        source: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError>;

    /// Restore a snapshot with validated optional Cloud Hypervisor v53
    /// restore options. Omitted options preserve the legacy behavior.
    ///
    /// Adapters that cannot forward explicit options must refuse them fail
    /// closed instead of silently dropping them; the default does exactly
    /// that and only delegates when no override was supplied.
    async fn restore_snapshot_with_options(
        &self,
        vm_id: &str,
        source: &str,
        options: &chv_common::restore_options::RestoreOptions,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        options
            .validate()
            .map_err(|error| ChvError::InvalidArgument {
                field: error.field.to_string(),
                reason: error.reason,
            })?;
        if options.is_some() {
            return Err(ChvError::InvalidArgument {
                field: "restore_options".to_string(),
                reason: "this hypervisor adapter does not support explicit restore options"
                    .to_string(),
            });
        }
        self.restore_snapshot(vm_id, source, operation_id).await
    }

    /// Restore a snapshot directory into a freshly spawned VM process,
    /// leaving the VM paused for a supervised resume.
    ///
    /// This is distinct from [`Self::restore_snapshot`] (the legacy tracked
    /// VMM `vm.restore` path): a Core-managed fresh restore must never issue
    /// `vm.create` or cold-boot; it starts a new VMM bound to the VM's
    /// runtime directory, restores the snapshot into it, and reports failure
    /// closed. Adapters that have not implemented it fail closed with a typed
    /// `Unimplemented`.
    async fn restore_snapshot_fresh(
        &self,
        _vm_id: &str,
        _snapshot_dir: &str,
        _operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        Err(ChvError::Unimplemented {
            reason: "fresh snapshot restore is unsupported by this hypervisor adapter".to_string(),
        })
    }

    /// Fresh restore with validated optional restore options. Adapters that
    /// cannot honor explicit overrides refuse them fail closed; omitted
    /// options delegate to the legacy fresh restore.
    async fn restore_snapshot_fresh_with_options(
        &self,
        vm_id: &str,
        snapshot_dir: &str,
        options: &chv_common::restore_options::RestoreOptions,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        options
            .validate()
            .map_err(|error| ChvError::InvalidArgument {
                field: error.field.to_string(),
                reason: error.reason,
            })?;
        if options.is_some() {
            return Err(ChvError::InvalidArgument {
                field: "restore_options".to_string(),
                reason: "this hypervisor adapter does not support explicit restore options"
                    .to_string(),
            });
        }
        self.restore_snapshot_fresh(vm_id, snapshot_dir, operation_id)
            .await
    }

    // --- Migration ---
    /// Initiate sending VM memory/state to a destination.
    ///
    /// Calls `PUT /api/v1/vm.send-migration` with `destination_url` plus the
    /// four explicit Cloud Hypervisor v53 tuning fields from `options`
    /// (`downtime_ms`, `timeout_s`, `timeout_strategy`, `connections`), and
    /// the ADR-056 mandatory `tls_dir` for every `tcp:` destination. `unix:`
    /// destinations must receive `tls_dir = None`. Implementations must
    /// validate the options, endpoint restrictions, and materialized TLS
    /// directory before connecting or issuing the HTTP request.
    async fn send_migration(
        &self,
        vm_id: &str,
        destination_url: &str,
        options: &chv_common::migration_tuning::MigrationSendOptions,
        tls_dir: Option<&str>,
        operation_id: Option<&str>,
        migration_id: Option<&str>,
    ) -> Result<(), ChvError>;

    /// Open a migration receiving socket.
    /// Calls PUT /api/v1/vm.receive-migration with {"receiver_url": "..."} and
    /// the ADR-056 mandatory `tls_dir` for every `tcp:` URL. `unix:` URLs must
    /// receive `tls_dir = None`.
    async fn receive_migration(
        &self,
        vm_id: &str,
        receiver_url: &str,
        tls_dir: Option<&str>,
        operation_id: Option<&str>,
        migration_id: Option<&str>,
    ) -> Result<(), ChvError>;

    /// Wait until the hypervisor's migration receiver is actually listening
    /// on `receiver_url`.
    ///
    /// `receive_migration` blocks until the transfer finishes, so callers
    /// that must not let a peer dial a not-yet-bound endpoint (the E09
    /// destination must ACK only once the receiver is ready) need an early
    /// readiness signal. Adapters that cannot observe the hypervisor's
    /// socket — test doubles — use the default, which reports ready.
    async fn receive_migration_ready(
        &self,
        _receiver_url: &str,
        _timeout: std::time::Duration,
    ) -> Result<(), ChvError> {
        Ok(())
    }

    /// Check VM state (useful for monitoring migration progress).
    /// Returns the current VM state string from GET /api/v1/vm.info.
    async fn get_vm_state(&self, vm_id: &str) -> Result<String, ChvError>;

    // --- Diagnostics ---
    async fn coredump(
        &self,
        vm_id: &str,
        destination: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError>;

    // --- PTY ---
    async fn pty_master(&self, _vm_id: &str) -> Option<OwnedFd> {
        None
    }

    async fn pty_output_rx(
        &self,
        _vm_id: &str,
    ) -> Option<tokio::sync::broadcast::Receiver<Vec<u8>>> {
        None
    }

    async fn pty_scrollback(&self, _vm_id: &str) -> Option<Vec<u8>> {
        None
    }
}

pub use resources::AlwaysInUse;
pub use resources::NoObservedAttachments;
pub use resources::{
    ensure_vm_runtime_dir, nic_id, vm_api_socket, vm_runtime_dir, BalloonConfig, DiskQos,
    HostResourceController, NetworkL2Spec, NetworkUsageLookup, ObservedAttachmentSource,
    ObservedVmAttachments, VmNicAttachmentRef, DEFAULT_NIC_CIDR, DISK_QOS_REFILL_TIME_MS,
};
// Relocated to chv-common (#356 N5) so nwd's derived-names teardown fallback
// shares the definition; re-exported here so existing imports keep working.
pub use chv_common::bridge_name_for_network;

#[cfg(test)]
mod vsock_tests {
    use super::{allocate_vsock_cid, VSOCK_CID_FLOOR};

    #[test]
    fn vsock_cid_allocation_is_monotonic_and_durable() {
        let dir = tempfile::tempdir().unwrap();
        let cursor = dir.path().join("vsock-cid-cursor");
        // Fresh node: first allocation is the floor.
        assert_eq!(allocate_vsock_cid(&cursor).unwrap(), VSOCK_CID_FLOOR);
        // Strictly monotonic across calls, and persisted (new call, same file).
        assert_eq!(allocate_vsock_cid(&cursor).unwrap(), VSOCK_CID_FLOOR + 1);
        assert_eq!(allocate_vsock_cid(&cursor).unwrap(), VSOCK_CID_FLOOR + 2);
        // The cursor file records the last allocated value.
        assert_eq!(
            std::fs::read_to_string(&cursor).unwrap().trim(),
            (VSOCK_CID_FLOOR + 2).to_string()
        );
    }

    #[test]
    fn vsock_cid_commit_is_an_atomic_replace_with_a_stable_lock_sidecar() {
        // The commit is tmp+fsync+rename over the value file, and the
        // flock lives on a never-renamed sidecar: a lock on the value
        // file itself could be held on a dead inode after a concurrent
        // winner's rename (stale read → duplicate CID).
        let dir = tempfile::tempdir().unwrap();
        let cursor = dir.path().join("vsock-cid-cursor");
        assert_eq!(allocate_vsock_cid(&cursor).unwrap(), VSOCK_CID_FLOOR);
        assert!(
            cursor.with_extension("lock").exists(),
            "lock sidecar exists"
        );
        assert!(cursor.exists(), "value file committed");
        assert!(
            !cursor.with_extension("tmp").exists(),
            "no tmp staging file lingers"
        );
    }

    #[test]
    fn vsock_cid_allocation_starts_at_floor_for_existing_cursor_value() {
        // A pre-seeded cursor (e.g. operator-restored after corruption)
        // resumes above it — never below.
        let dir = tempfile::tempdir().unwrap();
        let cursor = dir.path().join("vsock-cid-cursor");
        std::fs::write(&cursor, "5000").unwrap();
        assert_eq!(allocate_vsock_cid(&cursor).unwrap(), 5001);
    }

    #[test]
    fn vsock_cid_allocation_fails_loudly_on_malformed_cursor() {
        // Guessing could reuse a CID a running VM still carries; the
        // allocator must refuse, not reset.
        let dir = tempfile::tempdir().unwrap();
        let cursor = dir.path().join("vsock-cid-cursor");
        std::fs::write(&cursor, "not-a-number").unwrap();
        let err = allocate_vsock_cid(&cursor).unwrap_err();
        assert!(err.to_string().contains("malformed"), "{err}");
    }

    #[test]
    fn vsock_cid_allocation_fails_loudly_on_exhaustion() {
        let dir = tempfile::tempdir().unwrap();
        let cursor = dir.path().join("vsock-cid-cursor");
        std::fs::write(&cursor, u32::MAX.to_string()).unwrap();
        let err = allocate_vsock_cid(&cursor).unwrap_err();
        assert!(err.to_string().contains("exhausted"), "{err}");
    }

    #[test]
    fn vsock_cid_allocation_concurrent_calls_stay_monotonic() {
        // The flock must serialize concurrent read-modify-write cycles:
        // N parallel allocations yield N distinct, gap-free values.
        let dir = tempfile::tempdir().unwrap();
        let cursor = dir.path().join("vsock-cid-cursor");
        let cursor = std::sync::Arc::new(cursor);
        let mut handles = Vec::new();
        for _ in 0..16 {
            let cursor = std::sync::Arc::clone(&cursor);
            handles.push(std::thread::spawn(move || {
                allocate_vsock_cid(&cursor).unwrap()
            }));
        }
        let mut values: Vec<u32> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        values.sort_unstable();
        let expected: Vec<u32> = (VSOCK_CID_FLOOR..VSOCK_CID_FLOOR + 16).collect();
        assert_eq!(values, expected);
    }
}

#[cfg(test)]
mod virtio_blk_serial_tests {
    use super::{
        validate_virtio_blk_serial, virtio_blk_serial_for_volume_id, VIRTIO_BLK_SERIAL_MAX_BYTES,
    };

    #[test]
    fn serial_is_deterministic_ascii_and_bounded() {
        let volume_id = "vol-0195f2f0-4f44-7b4f-9d3a-0f7f3f0a7b11";
        let first = virtio_blk_serial_for_volume_id(volume_id).unwrap();
        let second = virtio_blk_serial_for_volume_id(volume_id).unwrap();
        assert_eq!(first, second, "same durable volume id must map identically");
        assert_eq!(first.len(), VIRTIO_BLK_SERIAL_MAX_BYTES);
        assert!(first.is_ascii(), "serial must be ASCII: {first:?}");
        assert!(first.starts_with("chv"), "serial must carry the CHV prefix");
        let hash = first.strip_prefix("chv").expect("CHV prefix");
        assert_eq!(hash.len(), VIRTIO_BLK_SERIAL_MAX_BYTES - 3);
        assert!(hash
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
        assert_eq!(validate_virtio_blk_serial(&first), Ok(()));
        assert_eq!(
            virtio_blk_serial_for_volume_id("vol-1").unwrap(),
            "chv8974333b8a0fb497d",
            "scheme is pinned: chv + first 17 lowercase hex of SHA-256(prefix + volume_id)"
        );
    }

    #[test]
    fn distinct_volume_ids_get_distinct_serials() {
        let ids = [
            "vol-1",
            "vol-2",
            "vol-1-copy",
            "vol-10",
            "0195f2f0-4f44-7b4f-9d3a-0f7f3f0a7b11",
            "0195f2f0-4f44-7b4f-9d3a-0f7f3f0a7b12",
            "a-very-long-volume-id-with-many-distinct-segments-0001",
            "a-very-long-volume-id-with-many-distinct-segments-0002",
        ];
        let mut serials = std::collections::BTreeSet::new();
        for id in ids {
            let serial = virtio_blk_serial_for_volume_id(id).unwrap();
            assert!(serials.insert(serial), "serial collision for {id}");
        }
        assert_eq!(serials.len(), ids.len());
    }

    #[test]
    fn unsafe_or_empty_volume_ids_are_refused() {
        for bad in [
            "",
            " ",
            "vol 1",
            "vol/1",
            "vol\\1",
            "vol:1",
            "..",
            "vol\n1",
            "vol\u{7f}1",
            "vol-é",
            "vol\0-1",
        ] {
            let error =
                virtio_blk_serial_for_volume_id(bad).expect_err("unsafe volume id must be refused");
            assert!(
                error.to_string().contains("volume_id"),
                "refusal should name the field: {error}"
            );
        }
        let too_long = "a".repeat(129);
        assert!(virtio_blk_serial_for_volume_id(&too_long).is_err());
    }

    #[test]
    fn persisted_serial_validation_enforces_ascii_length_and_controls() {
        assert_eq!(validate_virtio_blk_serial("chv0123456789abcde"), Ok(()));
        assert_eq!(validate_virtio_blk_serial("disk-serial"), Ok(()));
        assert!(validate_virtio_blk_serial("").is_err());
        assert!(validate_virtio_blk_serial("123456789012345678901").is_err());
        assert!(validate_virtio_blk_serial("disk\0serial").is_err());
        assert!(validate_virtio_blk_serial("disk\nserial").is_err());
        assert!(validate_virtio_blk_serial("disk\u{7f}serial").is_err());
        assert!(validate_virtio_blk_serial("disk-é").is_err());
    }
}

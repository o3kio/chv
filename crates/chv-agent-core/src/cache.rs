use crate::connectivity::ConnectivityState;
use crate::state_machine::{guard_transition, NodeState, StateMachine};
use chv_errors::ChvError;
use control_plane_node_api::control_plane_node_api as proto;
use prost::Message;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

const CACHE_VERSION: u32 = 1;
const CACHE_FILE_MODE: u32 = 0o600;
type SaveHook = Arc<dyn Fn() -> io::Result<()> + Send + Sync>;

/// Why the applied-disk spec for a VM could not be read when a
/// shared-storage migration asked whether every migratable disk is
/// O_DIRECT.
///
/// This is deliberately an error, not an empty list: "unknown" must never
/// be projected as "clean" (see [`NodeCache::buffered_nfs_volumes`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BufferedNfsSpecError {
    /// The projection has no VM fragment for the requested VM.
    FragmentMissing,
    /// The fragment's `spec_json` is not valid UTF-8.
    NotUtf8,
    /// The fragment is UTF-8 but not a parseable VM spec.
    Malformed(String),
}

impl std::fmt::Display for BufferedNfsSpecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FragmentMissing => write!(f, "no applied VM disk fragment"),
            Self::NotUtf8 => write!(f, "applied VM disk fragment is not valid UTF-8"),
            Self::Malformed(error) => {
                write!(
                    f,
                    "applied VM disk fragment is not a parseable spec: {error}"
                )
            }
        }
    }
}

/// Whether `incoming` is a strictly older generation than `current`.
///
/// Generations are decimal strings on the wire. A pair that does not parse
/// is not ordered here: the caller keeps the existing non-numeric behaviour
/// rather than silently refusing an update it cannot compare.
fn is_lower_generation(incoming: &str, current: &str) -> bool {
    match (incoming.parse::<u64>(), current.parse::<u64>()) {
        (Ok(incoming), Ok(current)) => incoming < current,
        _ => false,
    }
}

#[derive(Default)]
struct SaveOrder {
    next: u64,
    last_committed: u64,
}

fn save_order(path: &Path) -> io::Result<Arc<Mutex<SaveOrder>>> {
    static ORDERS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<SaveOrder>>>>> = OnceLock::new();
    let key = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    {
        let mut orders = ORDERS
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .map_err(|_| io::Error::other("cache save order registry poisoned"))?;
        Ok(Arc::clone(orders.entry(key).or_insert_with(|| {
            Arc::new(Mutex::new(SaveOrder::default()))
        })))
    }
}

fn reserve_save(path: &Path) -> io::Result<(Arc<Mutex<SaveOrder>>, u64)> {
    let order = save_order(path)?;
    let sequence = {
        let mut state = order
            .lock()
            .map_err(|_| io::Error::other("cache save order poisoned"))?;
        state.next = state
            .next
            .checked_add(1)
            .ok_or_else(|| io::Error::other("cache save sequence exhausted"))?;
        state.next
    };
    Ok((order, sequence))
}

fn effective_uid() -> u32 {
    // SAFETY: `geteuid` takes no arguments, has no preconditions, and only
    // reads the calling process's effective user ID.
    unsafe { libc::geteuid() }
}

fn validate_cache_parent(parent: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(parent)?;
    if !metadata.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cache parent must be a real directory, not a symlink or special file",
        ));
    }
    if metadata.uid() != effective_uid() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "cache parent must be owned by the service user",
        ));
    }
    if metadata.mode() & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "cache parent must not be group- or world-writable",
        ));
    }
    Ok(())
}

fn validate_cache_destination(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata)
            if metadata.file_type().is_file()
                && metadata.uid() == effective_uid()
                && metadata.mode() & 0o777 == CACHE_FILE_MODE
                && metadata.nlink() == 1 =>
        {
            Ok(())
        }
        Ok(metadata) if metadata.file_type().is_file() => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "cache destination must be owner-owned 0600 with one link",
        )),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cache destination must be a regular file, not a symlink or special file",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn atomic_replace_cache_inner<F, G>(
    path: &Path,
    contents: &[u8],
    before_rename: F,
    after_rename: G,
) -> io::Result<()>
where
    F: FnOnce() -> io::Result<bool>,
    G: FnOnce() -> io::Result<()>,
{
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    validate_cache_parent(parent)?;
    validate_cache_destination(path)?;

    let file_name = path.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "cache path has no file name")
    })?;
    let mut temp_path = PathBuf::from(parent);
    temp_path.push(format!(
        ".{}.{}.tmp",
        file_name.to_string_lossy(),
        uuid::Uuid::new_v4()
    ));

    let mut renamed = false;
    let result = (|| {
        let mut temp = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(CACHE_FILE_MODE)
            .open(&temp_path)?;
        temp.write_all(contents)?;
        temp.flush()?;
        temp.sync_all()?;
        if !before_rename()? {
            return Ok(());
        }

        // Recheck after writing to narrow the replacement race and reject a
        // symlink or special file introduced while the temporary file was built.
        validate_cache_destination(path)?;
        fs::rename(&temp_path, path)?;
        renamed = true;
        after_rename()?;
        fs::File::open(parent)?.sync_all()
    })();

    if !renamed {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

fn atomic_replace_cache(
    path: &Path,
    contents: &[u8],
    order: &Mutex<SaveOrder>,
    sequence: u64,
    before_rename: Option<&SaveHook>,
) -> io::Result<()> {
    let _authority_lock = cellhv_core_fs::AuthorityLock::acquire(path)?;
    atomic_replace_cache_inner(
        path,
        contents,
        || {
            if let Some(hook) = before_rename {
                hook()?;
            }
            let state = order
                .lock()
                .map_err(|_| io::Error::other("cache save order poisoned"))?;
            Ok(sequence >= state.last_committed)
        },
        || {
            let mut state = order
                .lock()
                .map_err(|_| io::Error::other("cache save order poisoned"))?;
            state.last_committed = state.last_committed.max(sequence);
            Ok(())
        },
    )
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesiredStateFragment {
    pub id: String,
    pub kind: String,
    pub generation: String,
    pub spec_json: Vec<u8>,
    pub policy_json: Vec<u8>,
    pub updated_at: String,
    pub updated_by: String,
}

/// #1005: node-local proof that this agent saw a VM end here (or refused its
/// create). `recorded_unix_ms` bounds how long the evidence must be kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalVmTombstone {
    /// `deleted` or `create_refused`.
    pub reason: String,
    pub recorded_unix_ms: i64,
}

/// How long a node-local VM tombstone stays usable for delete convergence.
/// The control plane retries a lost delete ack on the order of minutes, so a
/// week is far beyond any retry window while keeping stale local evidence
/// (which could absorb a misrouted delete) short-lived.
pub const LOCAL_VM_TOMBSTONE_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// Hard cap on retained tombstones; the oldest are evicted first. Eviction
/// only narrows convergence back to the pre-#1005 behaviour (the runtime
/// `NotFound` surfaces), so it is safe.
pub const LOCAL_VM_TOMBSTONE_MAX: usize = 4096;

/// #1070: retained evidence that a cached VM fragment was retired at startup
/// because the Core authority definitively does not know the VM.
///
/// The fragment itself is removed (it must stop being re-reported every
/// telemetry tick), but the id/generation/reason survive so an operator can
/// still explain the orphaned runtime directory that was quarantined beside
/// it. This is node-local audit evidence, not desired state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetiredVmFragment {
    /// Generation the retired fragment was last observed at.
    #[serde(default)]
    pub generation: String,
    /// Wall-clock instant the retirement ran.
    #[serde(default)]
    pub retired_unix_ms: i64,
    /// Stable reason (`authority_unknown` for the startup retirement).
    #[serde(default)]
    pub reason: String,
}

/// Hard cap on [`NodeCache::retired_vm_fragments`]; the oldest entries are
/// evicted first. A long-lived node only retires startup-orphaned records, so
/// this only exists to keep a copied or damaged cache from growing without
/// bound. Eviction is safe: the fragment is already gone from the projection.
pub const RETIRED_VM_FRAGMENT_MAX: usize = 64;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmNicAttachment {
    pub nic_id: String,
    pub network_id: String,
    /// #792: the guest MAC, used to release the NIC's DHCP reservation on
    /// delete. Defaulted for caches written before this field existed; the
    /// delete path falls back to the projected VmSpec when it is empty.
    #[serde(default)]
    pub mac_address: String,
}

/// B3: node-local power-state evidence for a projected VM, populated from
/// authoritative Core projections / successful power-op projections. Stored
/// separately from the legacy `VmSpec` shape because that spec carries only
/// desired state and is shared with the legacy migration importer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmPowerStateEvidence {
    #[serde(default)]
    pub desired_power_state: String,
    #[serde(default)]
    pub observed_power_state: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmAttachmentState {
    #[serde(default)]
    pub volume_ids: Vec<String>,
    /// #876: the generation of the intent that attached each raw disk. A
    /// `CreateVm` opens its disks without a per-volume mutation, so this
    /// captures the create generation the volume's control-plane desired row
    /// was written with. Kept separate from `NodeCache::volume_generations`,
    /// whose id set must exactly match `volume_fragments` (a migration
    /// invariant): a VM-attached raw disk has no volume fragment.
    #[serde(default)]
    pub volume_generations: HashMap<String, String>,
    #[serde(default)]
    pub nics: Vec<VmNicAttachment>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PendingControlPlaneMessageKind {
    NodeStateReport,
    VmStateReport,
    VolumeStateReport,
    NetworkStateReport,
    PublishEvent,
    PublishAlert,
    ReportNodeInventory,
    ReportServiceVersions,
    MigrationProgressReport,
}

/// Subject returned by [`PendingControlPlaneMessage::subject`] when the typed
/// payload cannot be decoded or carries no id. It is stable so the permanent-
/// drop deduper converges instead of emitting one warning per corrupted entry.
pub const UNKNOWN_PENDING_SUBJECT: &str = "<unknown>";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingControlPlaneMessage {
    pub kind: PendingControlPlaneMessageKind,
    pub payload: Vec<u8>,
}

impl PendingControlPlaneMessage {
    fn encode<T: Message>(kind: PendingControlPlaneMessageKind, message: T) -> Self {
        Self {
            kind,
            payload: message.encode_to_vec(),
        }
    }

    fn decode<T: Message + Default>(&self) -> Result<T, ChvError> {
        T::decode(self.payload.as_slice()).map_err(|e| ChvError::InvalidArgument {
            field: "pending_control_plane_message".to_string(),
            reason: e.to_string(),
        })
    }

    pub fn node_state(message: proto::NodeStateReport) -> Self {
        Self::encode(PendingControlPlaneMessageKind::NodeStateReport, message)
    }

    pub fn vm_state(message: proto::VmStateReport) -> Self {
        Self::encode(PendingControlPlaneMessageKind::VmStateReport, message)
    }

    pub fn volume_state(message: proto::VolumeStateReport) -> Self {
        Self::encode(PendingControlPlaneMessageKind::VolumeStateReport, message)
    }

    pub fn network_state(message: proto::NetworkStateReport) -> Self {
        Self::encode(PendingControlPlaneMessageKind::NetworkStateReport, message)
    }

    pub fn event(message: proto::PublishEventRequest) -> Self {
        Self::encode(PendingControlPlaneMessageKind::PublishEvent, message)
    }

    pub fn alert(message: proto::PublishAlertRequest) -> Self {
        Self::encode(PendingControlPlaneMessageKind::PublishAlert, message)
    }

    pub fn node_inventory(message: proto::ReportNodeInventoryRequest) -> Self {
        Self::encode(PendingControlPlaneMessageKind::ReportNodeInventory, message)
    }

    pub fn service_versions(message: proto::ReportServiceVersionsRequest) -> Self {
        Self::encode(
            PendingControlPlaneMessageKind::ReportServiceVersions,
            message,
        )
    }

    pub fn migration_progress(message: proto::MigrationProgress) -> Self {
        Self::encode(
            PendingControlPlaneMessageKind::MigrationProgressReport,
            message,
        )
    }

    pub fn decode_node_state(&self) -> Result<proto::NodeStateReport, ChvError> {
        self.decode()
    }

    pub fn decode_vm_state(&self) -> Result<proto::VmStateReport, ChvError> {
        self.decode()
    }

    pub fn decode_volume_state(&self) -> Result<proto::VolumeStateReport, ChvError> {
        self.decode()
    }

    pub fn decode_network_state(&self) -> Result<proto::NetworkStateReport, ChvError> {
        self.decode()
    }

    pub fn decode_event(&self) -> Result<proto::PublishEventRequest, ChvError> {
        self.decode()
    }

    pub fn decode_alert(&self) -> Result<proto::PublishAlertRequest, ChvError> {
        self.decode()
    }

    pub fn decode_node_inventory(&self) -> Result<proto::ReportNodeInventoryRequest, ChvError> {
        self.decode()
    }

    pub fn decode_service_versions(&self) -> Result<proto::ReportServiceVersionsRequest, ChvError> {
        self.decode()
    }

    pub fn decode_migration_progress(&self) -> Result<proto::MigrationProgress, ChvError> {
        self.decode()
    }

    /// #1070: the id this pending message is about, decoded from its typed
    /// payload. Used only to key the permanent-drop log deduper — never to
    /// route or mutate state — so a decode failure or an empty id degrades to
    /// a stable sentinel instead of suppressing the warning.
    pub fn subject(&self) -> String {
        let id = match self.kind {
            PendingControlPlaneMessageKind::NodeStateReport => self
                .decode_node_state()
                .map(|message| Some(message.node_id)),
            PendingControlPlaneMessageKind::VmStateReport => {
                self.decode_vm_state().map(|message| Some(message.vm_id))
            }
            PendingControlPlaneMessageKind::VolumeStateReport => self
                .decode_volume_state()
                .map(|message| Some(message.volume_id)),
            PendingControlPlaneMessageKind::NetworkStateReport => self
                .decode_network_state()
                .map(|message| Some(message.network_id)),
            PendingControlPlaneMessageKind::PublishEvent => {
                self.decode_event().map(|message| Some(message.node_id))
            }
            PendingControlPlaneMessageKind::PublishAlert => {
                self.decode_alert().map(|message| Some(message.node_id))
            }
            PendingControlPlaneMessageKind::ReportNodeInventory => self
                .decode_node_inventory()
                .map(|message| message.inventory.map(|inventory| inventory.node_id)),
            PendingControlPlaneMessageKind::ReportServiceVersions => self
                .decode_service_versions()
                .map(|message| message.versions.map(|versions| versions.node_id)),
            PendingControlPlaneMessageKind::MigrationProgressReport => self
                .decode_migration_progress()
                .map(|message| Some(message.vm_id)),
        };
        match id {
            Ok(Some(id)) if !id.is_empty() => id,
            Ok(Some(_)) | Ok(None) | Err(_) => UNKNOWN_PENDING_SUBJECT.to_string(),
        }
    }
}

/// E07.3: durable hint for a class-`nfs` volume lease this agent acquired.
///
/// The CP `volume_lease` row is the arbiter; this record only lets a release
/// after an agent restart present the committed epoch instead of guessing.
/// It carries no secret: the locator is the operator-visible export path and
/// the operation id is the control-plane dispatch id. `backend_class` and
/// `locator` are recorded so the stord export witness can be released even
/// on a Core-runtime close path that no longer has the disk spec.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseRecordHint {
    /// The node that owns the grant. Always this node for a locally cached
    /// record; kept explicit so a copied/handwritten cache cannot be used to
    /// release another node's authority.
    pub node_id: String,
    pub epoch: u64,
    pub operation_id: String,
    pub expires_unix_ms: i64,
    #[serde(default)]
    pub backend_class: String,
    #[serde(default)]
    pub locator: String,
    /// The backend locator options that were current when the grant was
    /// acquired (E07 review D1). The stord witness release needs the export
    /// identity (`nfs_mount_path`, `nfs_fsid`) to find
    /// `<mount>/.chv/leases/<volume_id>.lease`; without it the release is
    /// refused and every close leaves a stale `held` witness on the export.
    /// Empty for pre-fix rows and for paths whose spec carried no identity.
    #[serde(default)]
    pub options: std::collections::HashMap<String, String>,
    /// E09 (contract §4 rules 3 and 5): which kind of authoritative row this
    /// hint remembers. Empty (the historical shape) is a write grant;
    /// [`LEASE_HINT_PURPOSE_HANDOFF_PREPARE`] is a migration destination's
    /// non-writable `E+1` ticket. A prepared hint grants nothing: it is never
    /// renewed, never enforced, and its release touches only the ticket.
    #[serde(default)]
    pub purpose: String,
    /// E09: the source has successfully sent the memory stream and the CP is
    /// about to activate the destination at `E+1`. This hint still records
    /// epoch `E`, which the CP now refuses as stale; the marker tells the
    /// renewal tick to skip it instead of running the pause → stop →
    /// `write_unfenced` ladder over a handoff that is proceeding correctly.
    /// It grants nothing and is removed without a CP or witness release.
    #[serde(default)]
    pub handed_off: bool,
    /// #1396: explicit durable protocol attachment identity recorded by a
    /// destination standby open. The renewal worker and activation
    /// observation must replay the same stord session during witness
    /// promotion and later verification. Additive optional field: legacy
    /// cache JSON without it loads as `None`, and `None` keeps the historical
    /// serialized shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_id: Option<String>,
}

/// E09 (ADR-033 §5 step 3, contract §4 rule 7): a source agent's durable
/// record that it entered the `MigrateVm` path for a VM.
///
/// Written **before** `send_migration` is invoked and persisted with the
/// cache. If the agent restarts while the transfer is in flight, the intent
/// survives and reconciliation refuses to resume or recreate the source: the
/// old VMM may still be sending, and resuming it would run two divergent
/// guests after cutover. It is cleared only when the VMM answered definitively
/// that nothing was handed off and the source is the writer again, when this
/// node is explicitly chosen as the destination, or when the VM is deleted.
/// It is never cleared after a successful send or an unknown outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationIntent {
    /// The control-plane operation that owns this attempt.
    pub operation_id: String,
    /// The destination named by the dispatch; audit context only.
    pub destination_node_id: String,
    pub recorded_unix_ms: i64,
}

/// The [`LeaseRecordHint::purpose`] value for a migration destination's
/// prepared (non-writable) handoff ticket (E09).
pub const LEASE_HINT_PURPOSE_HANDOFF_PREPARE: &str = "handoff_prepare";

impl LeaseRecordHint {
    /// Whether this hint is a destination's prepared handoff ticket rather
    /// than a write grant.
    pub fn is_prepared(&self) -> bool {
        self.purpose == LEASE_HINT_PURPOSE_HANDOFF_PREPARE
    }
}

/// What lease-loss enforcement left a VM in (E07 D-CL1 rule 3).
///
/// Recorded on the durable [`LeaseFence`] so a later reconcile pass can tell
/// why the VM must not be started again. `paused` and `stopped` mean the local
/// VMM was observed non-executing; `unfenced` means neither pause nor stop was
/// confirmed (the write_unfenced report path).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseFenceAction {
    Paused,
    Stopped,
    Unfenced,
}

impl LeaseFenceAction {
    /// Stable lowercase spelling, used in logs and the persisted cache.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Paused => "paused",
            Self::Stopped => "stopped",
            Self::Unfenced => "unfenced",
        }
    }
}

/// #1080: node-bound authoritative last-observed generation for a volume.
///
/// Kept outside `volume_generations` so a Core-managed `ObserveVolumeGeneration`
/// backfill does not violate the migration invariant that
/// `volume_generations` and `volume_fragments` have identical id sets. The
/// recorded `node_id` binds the observation to the node identity that
/// observed it; a cache loaded or re-identified under a different node never
/// treats the previous node's observation as authorization to destroy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedVolumeGeneration {
    pub node_id: String,
    pub generation: String,
}

/// A durable per-VM "lease-fenced, do not start" record.
///
/// The enforcement ladder (`volume_lease_renewal`) writes one after it
/// confirms a VM is no longer executing, and legacy `reconcile_vms` refuses to
/// start or re-create a VM that has one. Only an explicit, successful operator
/// `StartVm`/`RebootVm` (or a delete) clears it: no automatic path — renewal,
/// recovery, attach, or reconcile — may resume a lease-fenced VM. An explicit
/// `ResumeVm` under the current epoch is admitted through a separate,
/// non-clearing operation-scoped authorization while the fence itself stays.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseFence {
    /// Volume whose lost authority fenced this VM.
    pub volume_id: String,
    /// Committed epoch the enforcement ladder acted under.
    pub epoch: u64,
    /// What enforcement left the VM in.
    pub action: LeaseFenceAction,
    /// Wall-clock instant the fence was recorded.
    pub at_unix_ms: i64,
    /// Operation id of an explicit operator `StartVm`/`RebootVm` that the
    /// agent verified against the CP lease row and admitted through the Core
    /// executor. `None` on every fence written by enforcement: a fence
    /// rewritten by enforcement therefore invalidates an authorization that a
    /// concurrent start obtained before the rewrite.
    #[serde(default)]
    pub authorized_operation_id: Option<String>,
    /// Operation id of an explicit operator `ResumeVm` that the agent verified
    /// against the CP lease row before submitting the Core operation. The
    /// executor admits only this operation id and clears just this
    /// authorization after a successful resume; the fence itself is retained.
    /// `None` on every fence written by enforcement, and must never be created
    /// on an unfenced VM.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_authorized_operation_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NodeCache {
    pub cache_version: u32,
    pub node_id: String,
    pub observed_generation: String,
    pub node_state: String,
    #[serde(default)]
    pub enrollment_complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_key_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_path: Option<String>,
    /// Node-server certificate the TCP listener serves (ADR-029 §3). Distinct
    /// from `certificate_path`, which is the clientAuth-only node-client
    /// credential and must never be served.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_certificate_path: Option<String>,
    /// Private key for `server_certificate_path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_private_key_path: Option<String>,
    /// Path to the mode-0600 per-node credential file inside the live
    /// identity generation (#1054). Only the path is cached; the secret is
    /// never written to `cache.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_credential_path: Option<String>,
    /// ADR-056 migration TLS identity paths inside the live generation. Only
    /// public paths are cached; migration private keys never enter the cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration_ca_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration_client_certificate_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration_client_private_key_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration_server_certificate_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration_server_private_key_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_certificate_rotation_unix_ms: Option<i64>,
    pub vm_generations: HashMap<String, String>,
    pub volume_generations: HashMap<String, String>,
    /// #876 review: per-VM volumes that predate a reconcile create attempt,
    /// mapped to the generation known for each (empty = unknown).
    ///
    /// Deliberately NOT stored in `volume_generations`, whose id set must
    /// exactly match `volume_fragments` for the Core migration. A raw boot
    /// disk has no volume fragment, so a marker there would make the cache
    /// unimportable. This map survives a failed create's attachment unwind
    /// (and a restart), so the retry still treats those disks as
    /// pre-existing instead of freezing the VM's newer intent generation.
    /// The legacy migration schema declares and ignores it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pre_existing_volume_generations: BTreeMap<String, BTreeMap<String, String>>,
    /// #1080: node-bound authoritative last-observed volume generation used by
    /// the Core-managed delete equality gate. Deliberately separate from
    /// `volume_generations`, whose id set must exactly match
    /// `volume_fragments` for the Core migration. The legacy migration schema
    /// declares and ignores it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub observed_volume_generations: BTreeMap<String, ObservedVolumeGeneration>,
    /// #1005: node-local evidence that this agent accepted a create for the
    /// VM and later deleted it, or refused its create before journaling a
    /// fragment. A delete must not absorb a runtime `NotFound` for a VM this
    /// node never heard of (a misrouted delete), but a refused create leaves
    /// neither a fragment nor a runtime dir — this tombstone is then the only
    /// local proof, and it also keeps a duplicate delete converging after the
    /// first success cleared the fragment. Removed when a create for the same
    /// id is accepted, and bounded by [`LOCAL_VM_TOMBSTONE_TTL_MS`] /
    /// [`LOCAL_VM_TOMBSTONE_MAX`] so a long-lived node cannot accumulate
    /// stale local evidence forever.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub local_vm_tombstones: BTreeMap<String, LocalVmTombstone>,
    pub network_generations: HashMap<String, String>,
    pub vm_fragments: HashMap<String, DesiredStateFragment>,
    pub volume_fragments: HashMap<String, DesiredStateFragment>,
    pub network_fragments: HashMap<String, DesiredStateFragment>,
    #[serde(default)]
    pub vm_attachments: HashMap<String, VmAttachmentState>,
    /// Issue #1395: durable per-VM volume associations for the VM's current
    /// local membership, recorded independently of the disposable attachment
    /// projection. Authoritative full VM projections replace the set,
    /// attachment/ownership transfer scrubs the volume from every other VM,
    /// and rebuild prunes VMs absent from the Core set. It is used as a
    /// fallback by lifecycle gates only when the live attachment projection
    /// is absent (for example a legacy cache). The legacy migration schema
    /// declares and ignores it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vm_volume_associations: BTreeMap<String, BTreeSet<String>>,
    /// Issue #1395: explicit source-handoff reminder for a VM whose source
    /// compatibility projection was forgotten after migration completion.
    /// The current membership (`vm_volume_associations`) is removed with the
    /// projection, while this marker retains only the exact source volumes
    /// needed to retire their stale lease hints and refuse a stale start on
    /// the source. It is cleared when the VM is authoritatively re-projected
    /// on this node (for example a migration back or recreate), deleted, or
    /// when one of its volumes is transferred to another VM / destroyed. The
    /// legacy migration schema declares and ignores it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub source_migration_volume_reminders: BTreeMap<String, BTreeSet<String>>,
    /// B3: desired + observed power-state evidence for the VM axis. Absent in
    /// an old `cache.json` and omitted when empty. Declared/ignored by the
    /// legacy migration schema so pre-B3 caches still load and import.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vm_power_states: BTreeMap<String, VmPowerStateEvidence>,
    #[serde(default)]
    pub volume_handles: HashMap<String, String>,
    /// E07.3: committed class-`nfs` lease hints, keyed by volume id. Absent
    /// in an old `cache.json`; `serde(default)` keeps that file loadable.
    #[serde(default)]
    pub volume_leases: BTreeMap<String, LeaseRecordHint>,
    /// E09 B1: durable source migration intents, keyed by vm id. Written
    /// before `send_migration` is invoked and cleared only when the outcome
    /// is known to be pre-send or handed off. A non-empty entry forbids every
    /// automatic start/restart of the VM on this node.
    #[serde(default)]
    pub migration_intents: BTreeMap<String, MigrationIntent>,
    /// E07 D-CL1: VMs fenced by lease-loss enforcement, keyed by VM id.
    /// `serde(default)` keeps an old `cache.json` (which has no such key)
    /// loadable. Durable on purpose: a restart must not resurrect a VM that
    /// enforcement paused or stopped. Removed only by an explicit successful
    /// operator `StartVm`/`RebootVm` or a VM delete.
    #[serde(default)]
    pub lease_fenced_vms: BTreeMap<String, LeaseFence>,
    /// #1070: authority-unknown VM fragments retired at startup, keyed by VM
    /// id. The projection entry itself is removed (so telemetry stops
    /// reporting it); this bounded map retains the generation, instant, and
    /// reason for operator inspection. Absent in an old `cache.json` and
    /// omitted when empty, so both directions of a cache upgrade load.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub retired_vm_fragments: BTreeMap<String, RetiredVmFragment>,
    #[serde(default)]
    pub pending_control_plane: Vec<PendingControlPlaneMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(skip)]
    pub connectivity_state: ConnectivityState,
}

/// Encode one Core network attachment in the legacy `VmSpec.nics` JSON shape.
/// Shared by the full VM projection and the per-mutation network projections
/// so attach/detach/replace keep the same lossless field set.
fn network_attachment_nic_json(
    vm_id: &str,
    network: &cellhv_core_types::NetworkAttachmentRef,
) -> serde_json::Value {
    let addressing = network.addressing.as_ref();
    let l2 = network.l2.as_ref();
    serde_json::json!({
        "network_id": network.network_ref.clone(),
        "attachment_id": network.attachment_id.clone(),
        "mac_address": network
            .mac_address
            .clone()
            .unwrap_or_else(|| projected_mac(vm_id, &network.network_ref, &network.attachment_id)),
        "ip_address": addressing.map(|a| a.ip_address.clone()).unwrap_or_default(),
        "tap_name": "",
        "cidr": addressing.map(|a| a.cidr.clone()).unwrap_or_else(|| chv_hypervisor_api::resources::DEFAULT_NIC_CIDR.to_string()),
        "gateway": addressing.map(|a| a.gateway.clone()).unwrap_or_default(),
        "firewall_policy_json": network.firewall_policy_json.clone(),
        "vlan_id": l2.and_then(|l| l.vlan_id),
        "uplink_iface": l2.and_then(|l| l.uplink_iface.clone()),
        "l2_segment_id": l2.and_then(|l| l.l2_segment_id.clone()),
        "mtu": l2.and_then(|l| l.mtu),
        "dhcp_mode": l2.and_then(|l| l.dhcp_mode.clone()),
        "migratable": l2.map(|l| l.migratable),
        "role": l2.and_then(|l| l.role.clone()),
    })
}

/// Resolve the attachment id of a projected `VmSpec.nics` entry, falling back
/// to the legacy `{vm_id}-{network_id}` convention for pre-B1 fragments that
/// have no explicit `attachment_id` field.
fn projected_nic_attachment_id(vm_id: &str, nic: &serde_json::Value) -> Option<String> {
    if let Some(id) = nic.get("attachment_id").and_then(|value| value.as_str()) {
        if !id.is_empty() {
            return Some(id.to_string());
        }
    }
    nic.get("network_id")
        .and_then(|value| value.as_str())
        .map(|network_id| {
            cellhv_nodecache_migration::legacy_network_attachment_id(vm_id, network_id)
        })
}

fn vm_nic_attachment(network: &cellhv_core_types::NetworkAttachmentRef) -> VmNicAttachment {
    // #1252a: the cache's attachment axis must carry the same encoded port id
    // that create/attach handed to nwd and persisted in `net[].id`. Storing
    // the bare Core attachment id here made post-restart delete/fallback drain
    // target a different TAP/metadata key than the one actually created.
    VmNicAttachment {
        nic_id: chv_agent_runtime_ch::process::network_port_id(
            &network.attachment_id,
            &network.network_ref,
        ),
        network_id: network.network_ref.clone(),
        mac_address: network.mac_address.clone().unwrap_or_default(),
    }
}

/// Whether two cached NIC ids name the same Core attachment, accepting the
/// legacy bare id and the #1252a encoded `<attachment>::<network>` form.
pub(crate) fn nic_ids_same_attachment(left: &str, right: &str) -> bool {
    left == right
        || chv_agent_runtime_ch::process::network_port_matches_attachment(left, right)
        || chv_agent_runtime_ch::process::network_port_matches_attachment(right, left)
}

/// Exact identity of one projected disk for carrying truthful cached
/// capacity across a projection/rebuild when Core omits `size_bytes`.
type DiskCapacityKey = (String, Option<String>);

fn normalized_attachment_id(attachment_id: &str) -> Option<String> {
    if attachment_id.is_empty() {
        None
    } else {
        Some(attachment_id.to_string())
    }
}

fn disk_capacity_key(storage: &cellhv_core_types::StorageAttachmentRef) -> DiskCapacityKey {
    (
        storage.storage_ref.clone(),
        normalized_attachment_id(&storage.attachment_id),
    )
}

/// Extract per-disk capacity evidence from a cached VM fragment, keyed by
/// exact `(volume_id, attachment_id)` identity. Unparseable/absent capacity
/// is skipped — never fabricated.
fn cached_disk_capacities_from_fragment(
    fragment: &DesiredStateFragment,
) -> HashMap<DiskCapacityKey, u64> {
    let mut capacities = HashMap::new();
    let Ok(spec) = serde_json::from_slice::<serde_json::Value>(&fragment.spec_json) else {
        return capacities;
    };
    let Some(disks) = spec.get("disks").and_then(|value| value.as_array()) else {
        return capacities;
    };
    for disk in disks {
        let Some(volume_id) = disk.get("volume_id").and_then(|value| value.as_str()) else {
            continue;
        };
        let attachment_id = disk
            .get("attachment_id")
            .and_then(|value| value.as_str())
            .and_then(normalized_attachment_id);
        let Some(size_bytes) = disk.get("size_bytes").and_then(|value| value.as_u64()) else {
            continue;
        };
        capacities.insert((volume_id.to_string(), attachment_id), size_bytes);
    }
    capacities
}

fn projected_vm_spec(
    def: &cellhv_core_types::VmDefinition,
    preserved_capacities: &HashMap<DiskCapacityKey, u64>,
) -> serde_json::Value {
    let vm_id = def.id.as_str();
    let desired_state = match def.requested_power_state {
        cellhv_core_types::RequestedPowerState::Running => "Running",
        cellhv_core_types::RequestedPowerState::Stopped => "Stopped",
        cellhv_core_types::RequestedPowerState::Paused => "Paused",
    };
    // The projected legacy spec mirrors every Core-modeled field so a
    // rebuild → re-import round trip is lossless. `to_value` on this plain
    // struct is infallible (primitive/String fields only).
    let hypervisor_overrides = def
        .hypervisor_tuning
        .as_ref()
        .map(serde_json::to_value)
        .and_then(Result::ok);
    let disk_seed_path = def
        .storage
        .first()
        .and_then(|storage| storage.seed_from.clone());
    let mut projected = serde_json::json!({
        "name": def.name.clone(),
        "cpus": def.compute.vcpus,
        "memory_bytes": def.compute.memory_bytes,
        "kernel_path": def.boot.kernel.clone(),
        "firmware_path": def.boot.firmware.clone(),
        "disk_seed_path": disk_seed_path,
        "disks": def.storage.iter().map(|storage| {
            let preserved_size_bytes = if storage.size_bytes.is_none() {
                preserved_capacities.get(&disk_capacity_key(storage)).copied()
            } else {
                None
            };
            storage_disk_json(storage, preserved_size_bytes)
        }).collect::<Vec<_>>(),
        "nics": def.networks.iter()
            .map(|network| network_attachment_nic_json(vm_id, network))
            .collect::<Vec<_>>(),
        "desired_state": desired_state,
        "cloud_init_userdata": def.cloud_init_userdata.clone(),
        "hypervisor_overrides": hypervisor_overrides,
    });
    // ADR-055 slice 1: preserve resolved explicit CPU placement across
    // projection and legacy-cache import; absent stays absent so historical
    // cache bytes remain unchanged.
    if let Some(topology) = &def.compute.topology {
        if let Ok(value) = serde_json::to_value(topology) {
            projected["topology"] = value;
        }
    }
    if let Some(core_scheduling) = def.compute.core_scheduling {
        projected["core_scheduling"] = serde_json::json!(core_scheduling);
    }
    // #1204 B4.1: preserve additive create-time reservation fields across
    // projection and legacy-cache import; absent stays absent so historical
    // cache bytes remain unchanged.
    if let Some(max_vcpus) = def.compute.max_vcpus {
        projected["max_vcpus"] = serde_json::json!(max_vcpus);
    }
    if let Some(max_memory_bytes) = def.compute.max_memory_bytes {
        projected["max_memory_bytes"] = serde_json::json!(max_memory_bytes);
    }
    if let Some(memory_hotplug_method) = def.compute.memory_hotplug_method {
        projected["memory_hotplug_method"] = serde_json::json!(memory_hotplug_method);
    }
    // #1250: preserve the resolved platform identity across projection and
    // legacy-cache import; absent stays absent for old no-identity configs.
    if let Some(platform) = &def.platform {
        if let Ok(value) = serde_json::to_value(platform) {
            projected["platform"] = value;
        }
    }
    // #1253 / ADR-022: preserve explicit v1 direct-kernel boot identity across
    // NodeCache projection/rebuild. Only logical digest + cmdline are carried;
    // node-local resolved paths remain runtime-only.
    match &def.boot.v1 {
        Some(cellhv_core_types::VmBootSpecV1::DirectKernel { boot_set, cmdline }) => {
            projected["boot_mode"] = serde_json::json!(cellhv_core_types::BootMode::DirectKernel);
            projected["boot_set_digest"] = serde_json::json!(boot_set.digest);
            projected["cmdline"] = serde_json::json!(cmdline);
        }
        Some(cellhv_core_types::VmBootSpecV1::Firmware { firmware }) => {
            projected["boot_mode"] = serde_json::json!(cellhv_core_types::BootMode::Firmware);
            projected["firmware_artifact"] = serde_json::json!(firmware);
        }
        None => {}
    }
    projected
}

fn requested_power_state_evidence(state: cellhv_core_types::RequestedPowerState) -> &'static str {
    match state {
        cellhv_core_types::RequestedPowerState::Running => "running",
        cellhv_core_types::RequestedPowerState::Stopped => "stopped",
        cellhv_core_types::RequestedPowerState::Paused => "paused",
    }
}

fn observed_power_state_evidence(state: cellhv_core_types::ObservedPowerState) -> &'static str {
    match state {
        cellhv_core_types::ObservedPowerState::Unknown => "unknown",
        cellhv_core_types::ObservedPowerState::Created => "created",
        cellhv_core_types::ObservedPowerState::Running => "running",
        cellhv_core_types::ObservedPowerState::Stopped => "stopped",
        cellhv_core_types::ObservedPowerState::Paused => "paused",
        cellhv_core_types::ObservedPowerState::Failed => "failed",
    }
}

fn normalize_power_state_label(label: &str) -> String {
    label.trim().to_ascii_lowercase()
}

impl NodeCache {
    pub fn new(node_id: impl Into<String>) -> Self {
        Self {
            cache_version: CACHE_VERSION,
            node_id: node_id.into(),
            observed_generation: "0".to_string(),
            node_state: "Bootstrapping".to_string(),
            enrollment_complete: false,
            certificate_path: None,
            private_key_path: None,
            ca_path: None,
            server_certificate_path: None,
            server_private_key_path: None,
            node_credential_path: None,
            migration_ca_path: None,
            migration_client_certificate_path: None,
            migration_client_private_key_path: None,
            migration_server_certificate_path: None,
            migration_server_private_key_path: None,
            last_certificate_rotation_unix_ms: None,
            vm_generations: HashMap::new(),
            volume_generations: HashMap::new(),
            pre_existing_volume_generations: BTreeMap::new(),
            observed_volume_generations: BTreeMap::new(),
            local_vm_tombstones: BTreeMap::new(),
            network_generations: HashMap::new(),
            vm_fragments: HashMap::new(),
            volume_fragments: HashMap::new(),
            network_fragments: HashMap::new(),
            vm_attachments: HashMap::new(),
            vm_volume_associations: BTreeMap::new(),
            source_migration_volume_reminders: BTreeMap::new(),
            vm_power_states: BTreeMap::new(),
            volume_handles: HashMap::new(),
            volume_leases: BTreeMap::new(),
            migration_intents: BTreeMap::new(),
            lease_fenced_vms: BTreeMap::new(),
            retired_vm_fragments: BTreeMap::new(),
            pending_control_plane: Vec::new(),
            last_error: None,
            connectivity_state: ConnectivityState::Disconnected,
        }
    }

    pub async fn load(path: &Path) -> Result<Self, ChvError> {
        let (cache, _) = Self::load_with_projection_upgrade(path).await?;
        Ok(cache)
    }

    /// Load and validate a cache, reporting whether the known pre-#1203
    /// projection shape was upgraded in memory.
    ///
    /// Callers that own startup persistence can use the flag to write the
    /// normalized projection back before another component validates the
    /// raw on-disk bytes (for example the Core import planner). A healthy
    /// cache always reports `false` and is not rewritten.
    pub async fn load_with_projection_upgrade(path: &Path) -> Result<(Self, bool), ChvError> {
        if !path.exists() {
            return Err(ChvError::NotFound {
                resource: "cache".to_string(),
                id: path.to_string_lossy().to_string(),
            });
        }
        let text = tokio::fs::read_to_string(path)
            .await
            .map_err(|e| ChvError::Io {
                path: path.to_string_lossy().to_string(),
                source: e,
            })?;
        let cache: NodeCache =
            serde_json::from_str(&text).map_err(|e| ChvError::InvalidArgument {
                field: "cache".to_string(),
                reason: format!("parse error: {}", e),
            })?;
        if cache.cache_version != CACHE_VERSION {
            return Err(ChvError::InvalidArgument {
                field: "cache".to_string(),
                reason: format!(
                    "cache version mismatch: expected {}, got {}",
                    CACHE_VERSION, cache.cache_version
                ),
            });
        }
        // #1005: bound retained local VM tombstones across restarts.
        let mut cache = cache;
        cache.prune_local_vm_tombstones(chv_common::now_unix_ms());
        // #1070: bound retained retirement evidence on load as well, so a
        // copied or damaged cache cannot grow it without bound.
        cache.prune_retired_vm_fragments();
        // #1203: upgrade only the known legacy projection shape (a
        // fragment-less volume generation recorded by the old Core volume
        // projection, or a fragment-only volume desired state) without
        // inventing fragments/capacity, then fail closed on every remaining
        // fragment/generation invariant violation.
        let upgraded = cache.upgrade_legacy_projection_invariants();
        cache.validate_projection_invariants()?;
        Ok((cache, upgraded))
    }

    /// Validate the fragment/generation pairing required by the Core import
    /// migration and by the compatibility projection itself.
    ///
    /// Every generation entry in the fragment-backed axes (`vm`, `volume`,
    /// `network`) must have a matching fragment with the same id, kind, and
    /// generation, and every fragment must have the matching generation
    /// entry. `observed_volume_generations` and `observed_generation` are
    /// separate node-local evidence maps and are deliberately not part of the
    /// fragment-pairing invariant.
    pub fn validate_projection_invariants(&self) -> Result<(), ChvError> {
        Self::validate_fragment_axis("vm", &self.vm_fragments, &self.vm_generations)?;
        Self::validate_fragment_axis("volume", &self.volume_fragments, &self.volume_generations)?;
        Self::validate_fragment_axis(
            "network",
            &self.network_fragments,
            &self.network_generations,
        )?;
        Ok(())
    }

    fn validate_fragment_axis(
        kind: &str,
        fragments: &HashMap<String, DesiredStateFragment>,
        generations: &HashMap<String, String>,
    ) -> Result<(), ChvError> {
        let fragment_ids: std::collections::BTreeSet<&String> = fragments.keys().collect();
        let generation_ids: std::collections::BTreeSet<&String> = generations.keys().collect();
        if fragment_ids != generation_ids {
            return Err(ChvError::InvalidArgument {
                field: "cache".to_string(),
                reason: format!(
                    "malformed NodeCache: {kind}_fragments and {kind}_generations must contain identical IDs"
                ),
            });
        }
        for (id, fragment) in fragments {
            if fragment.id != *id || fragment.kind != kind {
                return Err(ChvError::InvalidArgument {
                    field: "cache".to_string(),
                    reason: format!(
                        "malformed NodeCache: {kind} fragment {id} identity or kind mismatch"
                    ),
                });
            }
            if generations.get(id) != Some(&fragment.generation) {
                return Err(ChvError::InvalidArgument {
                    field: "cache".to_string(),
                    reason: format!(
                        "malformed NodeCache: {kind} fragment {id} generation mismatch"
                    ),
                });
            }
        }
        Ok(())
    }

    /// Upgrade the known pre-#1203 projection shapes on load.
    ///
    /// - A fragment-less `volume_generations` entry came from observing a
    ///   standalone volume / Core volume projection. Preserve it in the
    ///   node-bound `observed_volume_generations` evidence map (monotonic)
    ///   and remove the orphan generation-map entry; never invent a volume
    ///   fragment.
    /// - A fragment-only volume desired-state entry (legacy
    ///   `ApplyVolumeDesiredState`) gets its own fragment generation into
    ///   `volume_generations` so the pair matches; the fragment is not
    ///   fabricated, it already carries its generation.
    /// - A volume fragment whose generation lagged its generation-map entry
    ///   (the pre-fix resize projection updated only the map) is aligned to
    ///   the newer recorded map generation. A map entry older than its
    ///   fragment is not a known legacy shape; it is left for validation to
    ///   reject fail-closed.
    fn upgrade_legacy_projection_invariants(&mut self) -> bool {
        let mut upgraded = false;
        let orphan_volume_ids: Vec<String> = self
            .volume_generations
            .keys()
            .filter(|id| !self.volume_fragments.contains_key(*id))
            .cloned()
            .collect();
        for volume_id in orphan_volume_ids {
            if let Some(generation) = self.volume_generations.remove(&volume_id) {
                self.record_observed_volume_generation(&volume_id, generation);
                upgraded = true;
            }
        }
        let unpaired_volume_fragments: Vec<(String, String)> = self
            .volume_fragments
            .iter()
            .filter(|(id, _)| !self.volume_generations.contains_key(*id))
            .map(|(id, fragment)| (id.clone(), fragment.generation.clone()))
            .collect();
        for (volume_id, generation) in unpaired_volume_fragments {
            self.volume_generations.insert(volume_id, generation);
            upgraded = true;
        }
        let mismatched_volume_fragments: Vec<(String, String)> = self
            .volume_fragments
            .iter()
            .filter_map(|(id, fragment)| {
                self.volume_generations.get(id).and_then(|generation| {
                    (generation != &fragment.generation
                        && is_lower_generation(&fragment.generation, generation))
                    .then(|| (id.clone(), generation.clone()))
                })
            })
            .collect();
        for (volume_id, generation) in mismatched_volume_fragments {
            if let Some(fragment) = self.volume_fragments.get_mut(&volume_id) {
                fragment.generation = generation;
                upgraded = true;
            }
        }
        upgraded
    }

    pub async fn save(&self, path: &Path) -> Result<(), ChvError> {
        self.save_ordered(path, None).await
    }

    async fn save_ordered(
        &self,
        path: &Path,
        before_rename: Option<SaveHook>,
    ) -> Result<(), ChvError> {
        self.validate_projection_invariants()?;
        let contents = serde_json::to_vec_pretty(self).map_err(|e| ChvError::Internal {
            reason: format!("serialize error: {}", e),
        })?;
        let (order, sequence) = reserve_save(path).map_err(|e| ChvError::Io {
            path: path.to_string_lossy().to_string(),
            source: e,
        })?;
        let owned_path = path.to_path_buf();
        let error_path = path.to_string_lossy().to_string();
        tokio::task::spawn_blocking(move || {
            atomic_replace_cache(
                &owned_path,
                &contents,
                &order,
                sequence,
                before_rename.as_ref(),
            )
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("cache persistence task failed: {e}"),
        })?
        .map_err(|e| ChvError::Io {
            path: error_path,
            source: e,
        })
    }

    /// Record the generation a resource's mutation applied.
    ///
    /// VM and volume generations are monotonic maxima (#876 review). The
    /// orchestrator accepts several operations per resource and dispatches
    /// them concurrently, so a newer intent may finish before an older one.
    /// An unconditional insert let the older completion regress the cache,
    /// and the control-plane observed-state upsert would then accept the
    /// stale value (for VMs permanently). Equal generations still refresh.
    ///
    /// #1203 invariant: the fragment-backed axes (`vm`, `volume`, `network`)
    /// never create an orphan generation entry. A generation is recorded on
    /// such an axis only when the matching fragment already exists, and the
    /// fragment's generation is advanced together with the map so the two
    /// always match. Volume observations additionally always update the
    /// node-bound `observed_volume_generations` evidence map (even for a
    /// standalone fragment-less volume), which is the delete/convergence
    /// authority. `node` has no fragment axis and keeps the scalar
    /// `observed_generation`.
    pub fn observe_generation(&mut self, kind: &str, id: &str, generation: impl Into<String>) {
        let gen = generation.into();
        match kind {
            "vm" => {
                if self.vm_fragments.contains_key(id) {
                    self.observe_vm_generation(id, gen);
                } else {
                    self.vm_generations.remove(id);
                }
            }
            "volume" => {
                // The legacy observation path is authoritative for the delete
                // equality gate too, so a legacy node and a Core-managed node
                // agree on what this node last observed (#1080 F1).
                self.record_observed_volume_generation(id, gen.clone());
                if self.volume_fragments.contains_key(id) {
                    self.observe_volume_generation_paired(id, gen);
                } else {
                    // A standalone volume has no fragment: keep the
                    // observation in the node-bound evidence map only.
                    self.volume_generations.remove(id);
                }
            }
            "network" => {
                if let Some(fragment) = self.network_fragments.get(id) {
                    // Keep a legacy fragment-only pair complete even when the
                    // incoming generation is stale and cannot advance it.
                    if !self.network_generations.contains_key(id) {
                        self.network_generations
                            .insert(id.to_string(), fragment.generation.clone());
                    }
                    let current = self
                        .network_generations
                        .get(id)
                        .or_else(|| self.network_fragments.get(id).map(|f| &f.generation));
                    if current.is_some_and(|current| is_lower_generation(&gen, current)) {
                        return;
                    }
                    if let Some(fragment) = self.network_fragments.get_mut(id) {
                        fragment.generation = gen.clone();
                    }
                    self.network_generations.insert(id.to_string(), gen);
                } else {
                    self.network_generations.remove(id);
                }
            }
            "node" => {
                self.observed_generation = gen;
            }
            _ => {}
        };
    }

    /// Advance a fragment-backed volume generation together with its fragment.
    fn observe_volume_generation_paired(&mut self, id: &str, generation: String) {
        let Some(fragment) = self.volume_fragments.get(id) else {
            return;
        };
        // Keep a legacy fragment-only pair complete even when the incoming
        // generation is stale and cannot advance it.
        if !self.volume_generations.contains_key(id) {
            self.volume_generations
                .insert(id.to_string(), fragment.generation.clone());
        }
        let current = self
            .volume_generations
            .get(id)
            .or_else(|| self.volume_fragments.get(id).map(|f| &f.generation));
        if current.is_some_and(|current| is_lower_generation(&generation, current)) {
            return;
        }
        if let Some(fragment) = self.volume_fragments.get_mut(id) {
            fragment.generation = generation.clone();
        }
        self.volume_generations.insert(id.to_string(), generation);
    }

    /// Record the node-bound authoritative last-observed generation for a
    /// volume (#1080 F1).
    ///
    /// An entry recorded under a different node identity is replaced rather
    /// than treated as this node's observation. Within one node identity the
    /// observed value is monotonic: an out-of-order older completion or
    /// backfill must not regress a newer observation.
    pub fn record_observed_volume_generation(&mut self, id: &str, generation: impl Into<String>) {
        let generation = generation.into();
        if let Some(current) = self.observed_volume_generations.get(id) {
            if current.node_id == self.node_id
                && is_lower_generation(&generation, &current.generation)
            {
                return;
            }
        }
        self.observed_volume_generations.insert(
            id.to_string(),
            ObservedVolumeGeneration {
                node_id: self.node_id.clone(),
                generation,
            },
        );
    }

    /// The authoritative last-observed generation for a volume on THIS node.
    ///
    /// Returns `None` when the volume was never observed or when the recorded
    /// observation belongs to another node identity (a re-enrolled cache must
    /// fail closed rather than authorize a destroy from stale evidence).
    pub fn observed_volume_generation(&self, id: &str) -> Option<&str> {
        self.observed_volume_generations
            .get(id)
            .filter(|entry| entry.node_id == self.node_id)
            .map(|entry| entry.generation.as_str())
    }

    /// Change this cache's node identity, clearing node-bound observations
    /// when the identity actually changes. Every code path that adopts a new
    /// enrolled node identity must use this instead of assigning `node_id`
    /// directly so an observation from the previous node can never authorize a
    /// delete on the new one.
    pub fn set_node_id(&mut self, node_id: impl Into<String>) {
        let node_id = node_id.into();
        if node_id != self.node_id {
            self.observed_volume_generations.clear();
        }
        self.node_id = node_id;
    }

    /// Record the control-plane generation a VM lifecycle intent applied.
    ///
    /// A power-op projection patches only the fragment's desired state, so
    /// without this the fragment (and therefore telemetry) would keep
    /// reporting the older Core/create generation while the control plane's
    /// `vm_desired_state.desired_generation` advanced — the #860 scale
    /// mismatch. Updating both the map and the projected fragment keeps the
    /// two legacy-compatibility readers (`get_generation` and
    /// `reported_vms`) on the same authority.
    pub fn observe_vm_generation(&mut self, vm_id: &str, generation: impl Into<String>) {
        let generation = generation.into();
        let Some(fragment) = self.vm_fragments.get(vm_id) else {
            // #1203: never create an orphan vm generation without a fragment.
            self.vm_generations.remove(vm_id);
            return;
        };
        // Keep a legacy fragment-only pair complete even when the incoming
        // generation is stale and cannot advance it.
        if !self.vm_generations.contains_key(vm_id) {
            self.vm_generations
                .insert(vm_id.to_string(), fragment.generation.clone());
        }
        // #876 review: post-I/O completions race. A newer operation may finish
        // first, so an older one must not regress either the map or the
        // fragment it feeds to telemetry.
        let current = self
            .vm_generations
            .get(vm_id)
            .or_else(|| self.vm_fragments.get(vm_id).map(|f| &f.generation));
        if current.is_some_and(|current| is_lower_generation(&generation, current)) {
            return;
        }
        if let Some(fragment) = self.vm_fragments.get_mut(vm_id) {
            fragment.generation = generation.clone();
        }
        self.vm_generations.insert(vm_id.to_string(), generation);
    }

    pub fn get_generation(&self, kind: &str, id: &str) -> Option<&String> {
        match kind {
            "vm" => self.vm_generations.get(id),
            "volume" => self.volume_generations.get(id),
            "network" => self.network_generations.get(id),
            "node" => Some(&self.observed_generation),
            _ => None,
        }
    }

    /// The newest known generation used for desired-state ordering checks.
    ///
    /// For volumes this is the max of the paired desired-state entry and the
    /// node-bound observation, so a newer desired-state fragment cannot be
    /// overwritten by an older dispatch. This is deliberately NOT the delete
    /// equality authority: a desired-only fragment without observed evidence
    /// must not authorize a destroy. Delete equality uses
    /// [`Self::observed_delete_generation`].
    pub fn latest_known_generation(&self, kind: &str, id: &str) -> Option<&String> {
        if kind != "volume" {
            return self.get_generation(kind, id);
        }
        let paired = self.volume_generations.get(id);
        let observed = self
            .observed_volume_generations
            .get(id)
            .filter(|entry| entry.node_id == self.node_id)
            .map(|entry| &entry.generation);
        match (paired, observed) {
            (Some(paired), Some(observed)) => {
                if is_lower_generation(paired, observed) {
                    Some(observed)
                } else {
                    Some(paired)
                }
            }
            (Some(paired), None) => Some(paired),
            (None, Some(observed)) => Some(observed),
            (None, None) => None,
        }
    }

    /// The generation this node last observed for a volume, used by the
    /// legacy direct-stord delete equality gate (contract rule 10).
    ///
    /// This is never paired desired-state state: a desired-only fragment
    /// without node-bound observed evidence must fail delete equality closed.
    pub fn observed_delete_generation(&self, id: &str) -> Option<&str> {
        self.observed_volume_generation(id)
    }

    pub fn current_node_state(&self) -> NodeState {
        self.node_state.parse().unwrap_or(NodeState::Bootstrapping)
    }

    pub fn transition_node_state(&mut self, to: NodeState) -> Result<NodeState, ChvError> {
        let from = self.current_node_state();
        guard_transition(from, to);
        let mut state_machine = StateMachine::new(from);
        state_machine.transition(to)?;
        let current = state_machine.current();
        self.node_state = current.as_str().to_string();
        Ok(current)
    }

    pub fn is_stale(&self, kind: &str, id: &str, incoming: &str) -> Result<bool, ChvError> {
        let current = self
            .latest_known_generation(kind, id)
            .map(|s| s.as_str())
            .unwrap_or("");
        if current.is_empty() {
            return Ok(false);
        }
        if incoming.is_empty() {
            return Ok(false);
        }
        match (incoming.parse::<u64>(), current.parse::<u64>()) {
            (Ok(a), Ok(b)) => Ok(a < b),
            _ => Err(ChvError::InvalidArgument {
                field: "desired_state_version".to_string(),
                reason: format!(
                    "generation must be numeric, current={}, incoming={}",
                    current, incoming
                ),
            }),
        }
    }

    pub fn store_fragment(&mut self, kind: &str, id: &str, fragment: DesiredStateFragment) {
        // #1203: keep the fragment and its generation entry paired in one
        // atomic cache update; the Core migration requires identical ID sets
        // and equal fragment/map generations on every fragment-backed axis.
        let generation = fragment.generation.clone();
        // A late completion must never regress either half of an already
        // paired axis. Equal generations still refresh the desired payload;
        // only a strictly older generation is a complete no-op.
        let current = match kind {
            "vm" => self.vm_generations.get(id).or_else(|| {
                self.vm_fragments
                    .get(id)
                    .map(|fragment| &fragment.generation)
            }),
            "volume" => self.volume_generations.get(id).or_else(|| {
                self.volume_fragments
                    .get(id)
                    .map(|fragment| &fragment.generation)
            }),
            "network" => self.network_generations.get(id).or_else(|| {
                self.network_fragments
                    .get(id)
                    .map(|fragment| &fragment.generation)
            }),
            _ => None,
        };
        if current.is_some_and(|current| is_lower_generation(&generation, current)) {
            return;
        }
        match kind {
            "vm" => {
                self.vm_fragments.insert(id.to_string(), fragment);
                self.vm_generations.insert(id.to_string(), generation);
            }
            "volume" => {
                self.volume_fragments.insert(id.to_string(), fragment);
                self.volume_generations.insert(id.to_string(), generation);
            }
            "network" => {
                self.network_fragments.insert(id.to_string(), fragment);
                self.network_generations.insert(id.to_string(), generation);
            }
            _ => {}
        };
    }

    pub fn get_fragment(&self, kind: &str, id: &str) -> Option<&DesiredStateFragment> {
        match kind {
            "vm" => self.vm_fragments.get(id),
            "volume" => self.volume_fragments.get(id),
            "network" => self.network_fragments.get(id),
            _ => None,
        }
    }

    pub fn remove_fragment(&mut self, kind: &str, id: &str) {
        match kind {
            "vm" => {
                self.vm_fragments.remove(id);
                self.vm_generations.remove(id);
            }
            "volume" => {
                self.volume_fragments.remove(id);
                self.volume_generations.remove(id);
            }
            "network" => {
                self.network_fragments.remove(id);
                self.network_generations.remove(id);
            }
            _ => {}
        };
    }

    /// Record a VM's attached volumes/NICs without claiming an attach
    /// generation.
    ///
    /// Callers that know which intent opened the disks must use
    /// [`Self::observe_vm_attachment_with_generation`]; this form is for
    /// callers that only observed the attachment (lease renewal, an already
    /// cached record) and must not invent a generation from the VM's current
    /// one. #876 review: a plausible-but-wrong generation would be persisted
    /// by the monotonic observed-state upsert and could not be corrected.
    pub fn observe_vm_attachment(
        &mut self,
        vm_id: &str,
        volume_ids: &[String],
        nics: &[VmNicAttachment],
    ) {
        self.observe_vm_attachment_inner(vm_id, volume_ids, nics, None);
    }

    /// Record a VM's attached volumes/NICs and freeze the generation of the
    /// intent that attached them (#876). The raw disks opened by `CreateVm`
    /// or reconciliation have no per-volume mutation, so this is the only
    /// generation telemetry can report for them. An existing entry is never
    /// overwritten: a later VM power op must not move a volume whose desired
    /// row never moved.
    pub fn observe_vm_attachment_with_generation(
        &mut self,
        vm_id: &str,
        volume_ids: &[String],
        nics: &[VmNicAttachment],
        generation: &str,
    ) {
        self.observe_vm_attachment_inner(vm_id, volume_ids, nics, Some(generation));
    }

    /// Record a VM's attached volumes/NICs and freeze `generation` only for
    /// volumes that were not already known to this node.
    ///
    /// Reconcile create can re-open a disk a pre-fix cache already attached
    /// but never gave a per-disk generation (#876 review). That disk's
    /// attach generation is not the VM's current intent generation, and the
    /// monotonic CP upsert would make a wrong value permanent, so it must
    /// stay unknown (visible drift). Only an id genuinely attached for the
    /// first time in this call may freeze `generation`.
    ///
    /// "Already known" means the persisted attachment row, the managed
    /// `volume_generations` registry, or a
    /// [`Self::pre_existing_volume_generations`] marker. The marker survives
    /// a failed create's unwind and restart, so a retry still treats the
    /// boot disks as pre-existing instead of adopting the VM's newer
    /// power-op generation.
    pub fn observe_vm_attachment_first_attach_generation(
        &mut self,
        vm_id: &str,
        volume_ids: &[String],
        nics: &[VmNicAttachment],
        generation: &str,
    ) {
        let pre_existing: std::collections::HashSet<String> = self
            .vm_attachments
            .get(vm_id)
            .map(|state| state.volume_ids.iter().cloned().collect())
            .unwrap_or_default();
        let marked_pre_existing = self.pre_existing_volume_generations.get(vm_id);
        let newly_attached: Vec<String> = volume_ids
            .iter()
            .filter(|volume_id| {
                !pre_existing.contains(*volume_id)
                    && !self.volume_generations.contains_key(*volume_id)
                    && !marked_pre_existing.is_some_and(|markers| markers.contains_key(*volume_id))
            })
            .cloned()
            .collect();
        self.observe_vm_attachment_inner(vm_id, volume_ids, nics, None);
        if !newly_attached.is_empty() {
            self.observe_volume_attachment_generations(vm_id, &newly_attached, generation);
        }
    }

    /// Record volumes that predate a reconcile create attempt and the
    /// generation known for each (empty = unknown).
    ///
    /// A volume already attached before the attempt must stay identifiable
    /// as pre-existing even if the attempt fails and its unwind removes the
    /// `vm_attachments` row. The marker lives outside `volume_generations`
    /// (whose id set must match `volume_fragments`), survives the unwind and
    /// restart, and preserves a known per-attachment/per-volume generation
    /// instead of downgrading it to unknown.
    pub fn remember_pre_existing_volumes(&mut self, vm_id: &str, volume_ids: &[String]) {
        if volume_ids.is_empty() {
            return;
        }
        let attachment_generations = self
            .vm_attachments
            .get(vm_id)
            .map(|state| state.volume_generations.clone())
            .unwrap_or_default();
        let markers = self
            .pre_existing_volume_generations
            .entry(vm_id.to_string())
            .or_default();
        for volume_id in volume_ids {
            let known = attachment_generations
                .get(volume_id)
                .filter(|generation| !generation.is_empty())
                .or_else(|| {
                    self.volume_generations
                        .get(volume_id)
                        .filter(|generation| !generation.is_empty())
                })
                .cloned()
                .or_else(|| markers.get(volume_id).cloned())
                .unwrap_or_default();
            let entry = markers.entry(volume_id.clone()).or_default();
            if !known.is_empty() && (entry.is_empty() || is_lower_generation(entry, &known)) {
                *entry = known;
            }
        }
    }

    /// Drop a volume's pre-existing marker for one VM after a confirmed
    /// detach, so a later genuine attach can record its own generation.
    pub fn forget_pre_existing_volume(&mut self, vm_id: &str, volume_id: &str) {
        let remove_vm = if let Some(markers) = self.pre_existing_volume_generations.get_mut(vm_id) {
            markers.remove(volume_id);
            markers.is_empty()
        } else {
            false
        };
        if remove_vm {
            self.pre_existing_volume_generations.remove(vm_id);
        }
    }

    /// Remove `volume_ids` from every other VM's current associations and
    /// source-handoff reminders. A volume has one current local VM owner, so
    /// observing or projecting it for `vm_id` supersedes any historical
    /// association on another VM.
    fn supersede_volume_associations(&mut self, vm_id: &str, volume_ids: &[String]) {
        if volume_ids.is_empty() {
            return;
        }
        for (other_vm, associated) in &mut self.vm_volume_associations {
            if other_vm == vm_id {
                continue;
            }
            for volume_id in volume_ids {
                associated.remove(volume_id);
            }
        }
        self.vm_volume_associations
            .retain(|_, associated| !associated.is_empty());
        for (other_vm, reminded) in &mut self.source_migration_volume_reminders {
            if other_vm == vm_id {
                continue;
            }
            for volume_id in volume_ids {
                reminded.remove(volume_id);
            }
        }
        self.source_migration_volume_reminders
            .retain(|_, reminded| !reminded.is_empty());
    }

    fn volume_live_owner_other_than(&self, volume_id: &str, vm_id: &str) -> bool {
        self.vm_attachments.iter().any(|(other_vm, state)| {
            other_vm != vm_id && state.volume_ids.iter().any(|id| id == volume_id)
        }) || self.vm_fragments.iter().any(|(other_vm, fragment)| {
            other_vm != vm_id
                && fragment_volume_ids(fragment)
                    .iter()
                    .any(|id| id == volume_id)
        })
    }

    /// Replace one VM's current volume association set from an authoritative
    /// full VM projection. The VM's source-handoff reminder is cleared
    /// because the VM now has a live local projection again, and any volume
    /// now owned by this VM is scrubbed from every other VM's membership and
    /// reminder.
    fn replace_vm_volume_associations(&mut self, vm_id: &str, volume_ids: &[String]) {
        let mut volumes = BTreeSet::new();
        for volume_id in volume_ids {
            volumes.insert(volume_id.clone());
        }
        self.supersede_volume_associations(vm_id, volume_ids);
        self.source_migration_volume_reminders.remove(vm_id);
        if volumes.is_empty() {
            self.vm_volume_associations.remove(vm_id);
        } else {
            self.vm_volume_associations
                .insert(vm_id.to_string(), volumes);
        }
    }

    /// Replace one VM's live attachment projection from an authoritative full
    /// VM definition, preserving per-volume attach generations for volumes
    /// that remain attached.
    fn replace_vm_attachment_projection(
        &mut self,
        vm_id: &str,
        volume_ids: &[String],
        nics: &[VmNicAttachment],
        attach_generation: Option<&str>,
    ) {
        let previous = self.vm_attachments.get(vm_id);
        let previous_generations = previous
            .map(|state| state.volume_generations.clone())
            .unwrap_or_default();
        let previous_nics = previous.map(|state| state.nics.clone()).unwrap_or_default();
        let mut state = VmAttachmentState::default();
        for volume_id in volume_ids {
            if !state.volume_ids.iter().any(|id| id == volume_id) {
                state.volume_ids.push(volume_id.clone());
            }
        }
        for nic in nics {
            let mut nic = nic.clone();
            if nic.mac_address.is_empty() {
                if let Some(existing) = previous_nics
                    .iter()
                    .find(|existing| nic_ids_same_attachment(&existing.nic_id, &nic.nic_id))
                {
                    nic.mac_address = existing.mac_address.clone();
                }
            }
            match state
                .nics
                .iter_mut()
                .find(|existing| nic_ids_same_attachment(&existing.nic_id, &nic.nic_id))
            {
                Some(existing) => *existing = nic,
                None => state.nics.push(nic),
            }
        }
        for volume_id in &state.volume_ids {
            if let Some(generation) = previous_generations.get(volume_id) {
                state
                    .volume_generations
                    .insert(volume_id.clone(), generation.clone());
            }
        }
        if let Some(markers) = self.pre_existing_volume_generations.get(vm_id).cloned() {
            for volume_id in &state.volume_ids {
                if let Some(generation) = markers
                    .get(volume_id)
                    .filter(|generation| !generation.is_empty())
                {
                    state
                        .volume_generations
                        .entry(volume_id.clone())
                        .or_insert_with(|| generation.clone());
                }
            }
        }
        if let Some(generation) = attach_generation {
            for volume_id in &state.volume_ids {
                state
                    .volume_generations
                    .entry(volume_id.clone())
                    .or_insert_with(|| generation.to_string());
            }
        }
        self.vm_attachments.insert(vm_id.to_string(), state);
    }

    fn observe_vm_attachment_inner(
        &mut self,
        vm_id: &str,
        volume_ids: &[String],
        nics: &[VmNicAttachment],
        attach_generation: Option<&str>,
    ) {
        // A live attachment observation means this VM has a local projection
        // again; any forgotten-source reminder is now historical and must not
        // leak into the recreated/reprojected VM.
        self.source_migration_volume_reminders.remove(vm_id);
        if !volume_ids.is_empty() {
            self.supersede_volume_associations(vm_id, volume_ids);
            let associated = self
                .vm_volume_associations
                .entry(vm_id.to_string())
                .or_default();
            for volume_id in volume_ids {
                associated.insert(volume_id.clone());
            }
        }
        let state = self.vm_attachments.entry(vm_id.to_string()).or_default();
        for volume_id in volume_ids {
            if !state.volume_ids.contains(volume_id) {
                state.volume_ids.push(volume_id.clone());
            }
        }
        for nic in nics {
            match state
                .nics
                .iter_mut()
                .find(|existing| nic_ids_same_attachment(&existing.nic_id, &nic.nic_id))
            {
                Some(existing) => {
                    // #1252a: converge a legacy bare-id cache row to the
                    // encoded authoritative port id on reprojection while
                    // keeping attachment matching backward-compatible.
                    if existing.nic_id != nic.nic_id {
                        existing.nic_id = nic.nic_id.clone();
                    }
                    existing.network_id = nic.network_id.clone();
                    // #792: fill the MAC for a cache written before the field
                    // existed; never overwrite a recorded value with an empty
                    // one.
                    if existing.mac_address.is_empty() && !nic.mac_address.is_empty() {
                        existing.mac_address = nic.mac_address.clone();
                    }
                }
                None => state.nics.push(nic.clone()),
            }
        }
        // A pre-existing disk with a known generation keeps it even when a
        // failed create removed the attachment row: restore it from the
        // surviving marker so telemetry never downgrades a known generation
        // to empty (#876 review).
        if let Some(markers) = self.pre_existing_volume_generations.get(vm_id).cloned() {
            for volume_id in volume_ids {
                if let Some(generation) = markers
                    .get(volume_id)
                    .filter(|generation| !generation.is_empty())
                {
                    state
                        .volume_generations
                        .entry(volume_id.clone())
                        .or_insert_with(|| generation.clone());
                }
            }
        }
        if let Some(generation) = attach_generation {
            self.observe_volume_attachment_generations(vm_id, volume_ids, generation);
        }
    }

    /// Record the generation of the VM intent that attached each volume
    /// (#876). Existing entries are preserved: a later power op must not move
    /// the volume's reported generation, and a volume previously attached by
    /// its own mutation keeps that mutation's generation.
    pub fn observe_volume_attachment_generations(
        &mut self,
        vm_id: &str,
        volume_ids: &[String],
        generation: &str,
    ) {
        let state = self.vm_attachments.entry(vm_id.to_string()).or_default();
        for volume_id in volume_ids {
            state
                .volume_generations
                .entry(volume_id.clone())
                .or_insert_with(|| generation.to_string());
        }
    }

    /// Drop the given volumes/NICs from a VM's cached attachment record,
    /// leaving the VM's other state alone. A create path that unwinds the
    /// resources it prepared calls this so the cache never claims an
    /// attachment that was closed, while a re-attach (which never observed a
    /// new attachment) leaves the record in place for the next tick.
    pub fn observe_vm_detachment(
        &mut self,
        vm_id: &str,
        volume_ids: &[String],
        nic_ids: &[String],
    ) {
        let mut remove_associations = false;
        if let Some(associated) = self.vm_volume_associations.get_mut(vm_id) {
            for volume_id in volume_ids {
                associated.remove(volume_id);
            }
            remove_associations = associated.is_empty();
        }
        if remove_associations {
            self.vm_volume_associations.remove(vm_id);
        }
        let after_detach_reminders =
            if let Some(reminded) = self.source_migration_volume_reminders.get_mut(vm_id) {
                for volume_id in volume_ids {
                    reminded.remove(volume_id);
                }
                reminded.is_empty()
            } else {
                false
            };
        if after_detach_reminders {
            self.source_migration_volume_reminders.remove(vm_id);
        }
        if let Some(state) = self.vm_attachments.get_mut(vm_id) {
            state
                .volume_ids
                .retain(|volume_id| !volume_ids.contains(volume_id));
            state
                .volume_generations
                .retain(|volume_id, _| !volume_ids.contains(volume_id));
            state.nics.retain(|nic| !nic_ids.contains(&nic.nic_id));
            if state.volume_ids.is_empty() && state.nics.is_empty() {
                self.vm_attachments.remove(vm_id);
            }
        }
    }

    /// Forget every local fact about a volume whose backing store is gone.
    ///
    /// A confirmed `DeleteVolume` destroys the backing file, so the volume
    /// must disappear from telemetry (handle, attachment and created-volume
    /// inventory) in the same cache write that acks the delete. Leaving any
    /// of them behind would keep reporting a deleted volume forever.
    pub fn forget_volume(&mut self, volume_id: &str) {
        self.volume_handles.remove(volume_id);
        self.volume_generations.remove(volume_id);
        self.observed_volume_generations.remove(volume_id);
        self.volume_fragments.remove(volume_id);
        // Scrub the deleted volume from every VM fragment's disk list so its
        // cached capacity can never be carried onto a future projection that
        // reuses the same volume/attachment identity.
        for fragment in self.vm_fragments.values_mut() {
            scrub_volume_disk_from_fragment(fragment, volume_id);
        }
        let marker_vms = self
            .pre_existing_volume_generations
            .iter()
            .filter(|(_, markers)| markers.contains_key(volume_id))
            .map(|(vm_id, _)| vm_id.clone())
            .collect::<Vec<_>>();
        for vm_id in marker_vms {
            self.forget_pre_existing_volume(&vm_id, volume_id);
        }
        let attached_vms = self
            .vm_attachments
            .iter()
            .filter(|(_, state)| state.volume_ids.iter().any(|id| id == volume_id))
            .map(|(vm_id, _)| vm_id.clone())
            .collect::<Vec<_>>();
        for vm_id in attached_vms {
            if let Some(state) = self.vm_attachments.get_mut(&vm_id) {
                state.volume_ids.retain(|id| id != volume_id);
                state.volume_generations.remove(volume_id);
                if state.volume_ids.is_empty() && state.nics.is_empty() {
                    self.vm_attachments.remove(&vm_id);
                }
            }
        }
        self.vm_volume_associations.retain(|_, associated| {
            associated.remove(volume_id);
            !associated.is_empty()
        });
        self.source_migration_volume_reminders
            .retain(|_, reminded| {
                reminded.remove(volume_id);
                !reminded.is_empty()
            });
    }

    /// Drop every cached record for a deleted VM, including node-local safety
    /// markers.
    ///
    /// Only actual delete/retirement paths may call this: the explicit
    /// `DeleteVm` handler, legacy reconcile's delete pass, and Core VM
    /// deletion/retirement funnel here because a deleted VM has nothing left
    /// for a lease fence, migration intent, or pre-existing-volume marker to
    /// protect. A source migration success is *not* a delete — it must call
    /// [`Self::forget_vm_projection`] instead so those safety markers survive
    /// the guest handing off to the destination.
    pub fn remove_vm_state(&mut self, vm_id: &str) {
        self.vm_generations.remove(vm_id);
        self.vm_fragments.remove(vm_id);
        self.vm_attachments.remove(vm_id);
        self.vm_volume_associations.remove(vm_id);
        self.source_migration_volume_reminders.remove(vm_id);
        self.vm_power_states.remove(vm_id);
        self.pre_existing_volume_generations.remove(vm_id);
        self.lease_fenced_vms.remove(vm_id);
        self.migration_intents.remove(vm_id);
    }

    /// Forget only the local compatibility projection of a VM that migrated
    /// away successfully.
    ///
    /// Clears the fragment, observed generation, power evidence, current
    /// membership, and attachment telemetry so a stale source node stops
    /// reporting the handed-off guest. Before clearing, captures the exact
    /// source volumes into the explicit `source_migration_volume_reminders`
    /// marker needed to retire their handed-off lease hints and refuse a
    /// stale source start after the projection is gone. Preserves node-local
    /// safety state (`lease_fenced_vms`, `migration_intents`, and
    /// `pre_existing_volume_generations`) that a migration transfer must not
    /// erase.
    pub fn forget_vm_projection(&mut self, vm_id: &str) {
        let (had_projection, volumes) = self.snapshot_vm_source_volumes(vm_id);
        self.store_source_migration_reminder(vm_id, had_projection, volumes);
        self.vm_generations.remove(vm_id);
        self.vm_fragments.remove(vm_id);
        self.vm_attachments.remove(vm_id);
        self.vm_volume_associations.remove(vm_id);
        self.vm_power_states.remove(vm_id);
    }

    /// Snapshot the exact current source volume set for `vm_id` before any
    /// local projection is cleared. Prefer the live attachment projection,
    /// then the fragment, then the legacy association fallback, and always
    /// exclude volumes live-owned by another VM.
    fn snapshot_vm_source_volumes(&self, vm_id: &str) -> (bool, BTreeSet<String>) {
        let had_projection = self.vm_generations.contains_key(vm_id)
            || self.vm_fragments.contains_key(vm_id)
            || self.vm_attachments.contains_key(vm_id);
        let mut volumes: BTreeSet<String> = if let Some(state) = self.vm_attachments.get(vm_id) {
            state.volume_ids.iter().cloned().collect()
        } else if let Some(fragment) = self.vm_fragments.get(vm_id) {
            fragment_volume_ids(fragment).into_iter().collect()
        } else {
            self.vm_volume_associations
                .get(vm_id)
                .cloned()
                .unwrap_or_default()
        };
        volumes.retain(|volume_id| !self.volume_live_owner_other_than(volume_id, vm_id));
        (had_projection, volumes)
    }

    /// Store a snapshotted source volume set as the explicit source-handoff
    /// reminder. A true projection replaces the reminder; a repeated forget
    /// with no projection left preserves an existing reminder and only seeds
    /// one from a legacy association fallback when none exists yet.
    fn store_source_migration_reminder(
        &mut self,
        vm_id: &str,
        had_projection: bool,
        volumes: BTreeSet<String>,
    ) {
        if !volumes.is_empty() {
            if had_projection {
                // The projection's exact disk set supersedes any previous
                // source reminder.
                self.source_migration_volume_reminders
                    .insert(vm_id.to_string(), volumes);
            } else {
                // A repeated forget with no projection left must not erase the
                // reminder captured by the true source forget. Only seed the
                // marker from a legacy association fallback when no reminder
                // exists yet.
                let reminder = self
                    .source_migration_volume_reminders
                    .entry(vm_id.to_string())
                    .or_default();
                if reminder.is_empty() {
                    reminder.extend(volumes);
                }
            }
        } else if had_projection {
            self.source_migration_volume_reminders.remove(vm_id);
        }
    }

    /// #1070: retire the cached projection of an authority-unknown VM.
    ///
    /// Moves the observed generation into [`Self::retired_vm_fragments`] (the
    /// bounded audit record), then clears every per-VM map owned by
    /// [`Self::remove_vm_state`]. Tombstones, the pending control-plane queue,
    /// and previously retired records are deliberately untouched: they are
    /// node-local evidence, not projection state. Returns `None` when the id
    /// has no cached state to retire.
    pub(crate) fn retire_vm_fragment(
        &mut self,
        vm_id: &str,
        reason: &str,
        now_unix_ms: i64,
    ) -> Option<RetiredVmFragment> {
        let generation = self
            .vm_generations
            .get(vm_id)
            .cloned()
            .or_else(|| {
                self.vm_fragments
                    .get(vm_id)
                    .map(|fragment| fragment.generation.clone())
            })
            .unwrap_or_default();
        if !self.vm_generations.contains_key(vm_id) && !self.vm_fragments.contains_key(vm_id) {
            return None;
        }
        let retired = RetiredVmFragment {
            generation,
            retired_unix_ms: now_unix_ms,
            reason: reason.to_string(),
        };
        self.retired_vm_fragments
            .insert(vm_id.to_string(), retired.clone());
        self.remove_vm_state(vm_id);
        self.prune_retired_vm_fragments();
        Some(retired)
    }

    /// Evict the oldest [`Self::retired_vm_fragments`] entries beyond
    /// [`RETIRED_VM_FRAGMENT_MAX`]. Called on insert and load.
    pub fn prune_retired_vm_fragments(&mut self) {
        let excess = self
            .retired_vm_fragments
            .len()
            .saturating_sub(RETIRED_VM_FRAGMENT_MAX);
        if excess == 0 {
            return;
        }
        let mut by_age: Vec<(i64, String)> = self
            .retired_vm_fragments
            .iter()
            .map(|(id, retired)| (retired.retired_unix_ms, id.clone()))
            .collect();
        by_age.sort();
        for (_, id) in by_age.into_iter().take(excess) {
            self.retired_vm_fragments.remove(&id);
        }
    }

    /// Record node-local evidence about this VM (#1005): `reason` is
    /// `deleted` after a successful/absorbed delete or `create_refused` when a
    /// create was refused before its fragment was journaled. See
    /// [`Self::local_vm_tombstones`].
    pub fn record_local_vm_tombstone(&mut self, vm_id: &str, reason: &str) {
        let now = chv_common::now_unix_ms();
        self.local_vm_tombstones.insert(
            vm_id.to_string(),
            LocalVmTombstone {
                reason: reason.to_string(),
                recorded_unix_ms: now,
            },
        );
        self.prune_local_vm_tombstones(now);
    }

    /// Drop tombstones past [`LOCAL_VM_TOMBSTONE_TTL_MS`] and, if still over
    /// [`LOCAL_VM_TOMBSTONE_MAX`], the oldest entries. Called on every record
    /// and on [`Self::load`] so a long-lived node does not grow or persist an
    /// unbounded map.
    pub fn prune_local_vm_tombstones(&mut self, now_unix_ms: i64) {
        self.local_vm_tombstones.retain(|_, tombstone| {
            now_unix_ms.saturating_sub(tombstone.recorded_unix_ms) <= LOCAL_VM_TOMBSTONE_TTL_MS
        });
        let excess = self
            .local_vm_tombstones
            .len()
            .saturating_sub(LOCAL_VM_TOMBSTONE_MAX);
        if excess == 0 {
            return;
        }
        let mut by_age: Vec<(i64, String)> = self
            .local_vm_tombstones
            .iter()
            .map(|(id, tombstone)| (tombstone.recorded_unix_ms, id.clone()))
            .collect();
        by_age.sort();
        for (_, id) in by_age.into_iter().take(excess) {
            self.local_vm_tombstones.remove(&id);
        }
    }

    pub fn has_local_vm_tombstone(&self, vm_id: &str) -> bool {
        self.local_vm_tombstones.contains_key(vm_id)
    }

    /// A new accepted create supersedes any earlier tombstone for the id.
    pub fn clear_local_vm_tombstone(&mut self, vm_id: &str) {
        self.local_vm_tombstones.remove(vm_id);
    }

    pub fn vm_attachment_state(&self, vm_id: &str) -> Option<&VmAttachmentState> {
        self.vm_attachments.get(vm_id)
    }

    pub fn vm_power_state_evidence(&self, vm_id: &str) -> Option<&VmPowerStateEvidence> {
        self.vm_power_states.get(vm_id)
    }

    /// Re-project one successful dynamic attach into the VM's cached desired
    /// spec and attachment axis (E07).
    ///
    /// The fragment's `spec_json` is the legacy `VmSpec` shape. The disk is
    /// encoded exactly as `project_vm_with_generation` encodes it, so the
    /// re-attach loop, migration importer, and buffered-I/O check all see the
    /// new disk. Returns false (no save) when the VM has no fragment or the
    /// disk is already present.
    pub fn project_attach_disk(
        &mut self,
        vm_id: &str,
        storage: &cellhv_core_types::StorageAttachmentRef,
    ) -> bool {
        let disk_json = storage_disk_json(storage, None);
        let volume_id = storage.storage_ref.clone();
        let Some(fragment) = self.vm_fragments.get(vm_id) else {
            return false;
        };
        let Ok(raw) = std::str::from_utf8(&fragment.spec_json) else {
            return false;
        };
        let Ok(mut spec) = serde_json::from_str::<serde_json::Value>(raw) else {
            return false;
        };
        let Some(disks) = spec.get_mut("disks").and_then(|value| value.as_array_mut()) else {
            return false;
        };
        if disks.iter().any(|disk| {
            disk.get("volume_id").and_then(|value| value.as_str()) == Some(volume_id.as_str())
        }) {
            return false;
        }
        disks.push(disk_json);
        let mut fragment = fragment.clone();
        if let Ok(encoded) = serde_json::to_vec(&spec) {
            fragment.spec_json = encoded;
        }
        self.vm_fragments.insert(vm_id.to_string(), fragment);
        self.observe_vm_attachment(vm_id, std::slice::from_ref(&volume_id), &[]);
        true
    }

    /// Converge a successful volume resize's capacity onto an existing
    /// projected VM disk. The durable `attached_vm_id` bounds the update to
    /// the one VM that owns the attachment (detached resizes have no VM
    /// projection); only an already-projected matching disk is updated —
    /// this never invents a VM fragment, disk, or attachment entry. Returns
    /// true when a cached disk capacity changed.
    pub fn project_resize_volume_capacity(
        &mut self,
        volume_id: &str,
        attached_vm_id: Option<&str>,
        capacity_bytes: u64,
    ) -> bool {
        let Some(vm_id) = attached_vm_id else {
            return false;
        };
        let Some(fragment) = self.vm_fragments.get(vm_id) else {
            return false;
        };
        let Ok(raw) = std::str::from_utf8(&fragment.spec_json) else {
            return false;
        };
        let Ok(mut spec) = serde_json::from_str::<serde_json::Value>(raw) else {
            return false;
        };
        let Some(disks) = spec.get_mut("disks").and_then(|value| value.as_array_mut()) else {
            return false;
        };
        let mut changed = false;
        for disk in disks.iter_mut() {
            if disk.get("volume_id").and_then(|value| value.as_str()) != Some(volume_id) {
                continue;
            }
            if disk.get("size_bytes").and_then(|value| value.as_u64()) == Some(capacity_bytes) {
                continue;
            }
            if let Some(object) = disk.as_object_mut() {
                object.insert(
                    "size_bytes".to_string(),
                    serde_json::Value::from(capacity_bytes),
                );
                changed = true;
            }
        }
        if !changed {
            return false;
        }
        let mut fragment = fragment.clone();
        if let Ok(encoded) = serde_json::to_vec(&spec) {
            fragment.spec_json = encoded;
        }
        self.vm_fragments.insert(vm_id.to_string(), fragment);
        true
    }

    /// Re-project one successful dynamic detach into the VM's cached desired
    /// spec and attachment axis (E07). Returns false when the VM has no
    /// fragment or did not carry the volume.
    pub fn project_detach_disk(&mut self, vm_id: &str, volume_id: &str) -> bool {
        let Some(fragment) = self.vm_fragments.get(vm_id) else {
            return false;
        };
        let Ok(raw) = std::str::from_utf8(&fragment.spec_json) else {
            return false;
        };
        let Ok(mut spec) = serde_json::from_str::<serde_json::Value>(raw) else {
            return false;
        };
        let Some(disks) = spec.get_mut("disks").and_then(|value| value.as_array_mut()) else {
            return false;
        };
        let before = disks.len();
        disks.retain(|disk| {
            disk.get("volume_id").and_then(|value| value.as_str()) != Some(volume_id)
        });
        if disks.len() == before {
            return false;
        }
        let mut fragment = fragment.clone();
        if let Ok(encoded) = serde_json::to_vec(&spec) {
            fragment.spec_json = encoded;
        }
        self.vm_fragments.insert(vm_id.to_string(), fragment);
        if let Some(state) = self.vm_attachments.get_mut(vm_id) {
            state.volume_ids.retain(|id| id != volume_id);
            state.volume_generations.remove(volume_id);
        }
        let mut remove_associations = false;
        if let Some(associated) = self.vm_volume_associations.get_mut(vm_id) {
            associated.remove(volume_id);
            remove_associations = associated.is_empty();
        }
        if remove_associations {
            self.vm_volume_associations.remove(vm_id);
        }
        let remove_reminder =
            if let Some(reminded) = self.source_migration_volume_reminders.get_mut(vm_id) {
                reminded.remove(volume_id);
                reminded.is_empty()
            } else {
                false
            };
        if remove_reminder {
            self.source_migration_volume_reminders.remove(vm_id);
        }
        true
    }

    /// Re-project one successful stopped-VM network attach into the VM's
    /// cached desired spec and attachment axis. Returns false when the VM has
    /// no fragment or already carries the attachment.
    pub fn project_attach_network(
        &mut self,
        vm_id: &str,
        network: &cellhv_core_types::NetworkAttachmentRef,
    ) -> bool {
        let Some(fragment) = self.vm_fragments.get(vm_id) else {
            return false;
        };
        let Ok(raw) = std::str::from_utf8(&fragment.spec_json) else {
            return false;
        };
        let Ok(mut spec) = serde_json::from_str::<serde_json::Value>(raw) else {
            return false;
        };
        let Some(nics) = spec.get_mut("nics").and_then(|value| value.as_array_mut()) else {
            return false;
        };
        if nics.iter().any(|nic| {
            projected_nic_attachment_id(vm_id, nic).as_deref()
                == Some(network.attachment_id.as_str())
        }) {
            return false;
        }
        nics.push(network_attachment_nic_json(vm_id, network));
        let mut fragment = fragment.clone();
        if let Ok(encoded) = serde_json::to_vec(&spec) {
            fragment.spec_json = encoded;
        }
        self.vm_fragments.insert(vm_id.to_string(), fragment);
        let nic = vm_nic_attachment(network);
        self.observe_vm_attachment(vm_id, &[], std::slice::from_ref(&nic));
        true
    }

    /// Re-project one successful stopped-VM network detach into the VM's
    /// cached desired spec and attachment axis. Returns false when the VM has
    /// no fragment or did not carry the attachment.
    pub fn project_detach_network(&mut self, vm_id: &str, attachment_id: &str) -> bool {
        let Some(fragment) = self.vm_fragments.get(vm_id) else {
            return false;
        };
        let Ok(raw) = std::str::from_utf8(&fragment.spec_json) else {
            return false;
        };
        let Ok(mut spec) = serde_json::from_str::<serde_json::Value>(raw) else {
            return false;
        };
        let Some(nics) = spec.get_mut("nics").and_then(|value| value.as_array_mut()) else {
            return false;
        };
        let before = nics.len();
        nics.retain(|nic| {
            projected_nic_attachment_id(vm_id, nic).as_deref() != Some(attachment_id)
        });
        if nics.len() == before {
            return false;
        }
        let mut fragment = fragment.clone();
        if let Ok(encoded) = serde_json::to_vec(&spec) {
            fragment.spec_json = encoded;
        }
        self.vm_fragments.insert(vm_id.to_string(), fragment);
        let mut remove_vm_state = false;
        if let Some(state) = self.vm_attachments.get_mut(vm_id) {
            state
                .nics
                .retain(|nic| !nic_ids_same_attachment(&nic.nic_id, attachment_id));
            remove_vm_state = state.volume_ids.is_empty() && state.nics.is_empty();
        }
        if remove_vm_state {
            self.vm_attachments.remove(vm_id);
        }
        true
    }

    /// Re-project one successful stopped-VM network replacement atomically
    /// into the cached desired spec and attachment axis. Returns false when
    /// the VM has no fragment or does not carry the target attachment.
    pub fn project_replace_network_attachment(
        &mut self,
        vm_id: &str,
        attachment_id: &str,
        network: &cellhv_core_types::NetworkAttachmentRef,
    ) -> bool {
        let Some(fragment) = self.vm_fragments.get(vm_id) else {
            return false;
        };
        let Ok(raw) = std::str::from_utf8(&fragment.spec_json) else {
            return false;
        };
        let Ok(mut spec) = serde_json::from_str::<serde_json::Value>(raw) else {
            return false;
        };
        let Some(nics) = spec.get_mut("nics").and_then(|value| value.as_array_mut()) else {
            return false;
        };
        let Some(slot) = nics
            .iter_mut()
            .find(|nic| projected_nic_attachment_id(vm_id, nic).as_deref() == Some(attachment_id))
        else {
            return false;
        };
        *slot = network_attachment_nic_json(vm_id, network);
        let mut fragment = fragment.clone();
        if let Ok(encoded) = serde_json::to_vec(&spec) {
            fragment.spec_json = encoded;
        }
        self.vm_fragments.insert(vm_id.to_string(), fragment);
        let updated = vm_nic_attachment(network);
        let state = self.vm_attachments.entry(vm_id.to_string()).or_default();
        match state
            .nics
            .iter_mut()
            .find(|existing| nic_ids_same_attachment(&existing.nic_id, attachment_id))
        {
            Some(existing) => *existing = updated,
            None => state.nics.push(updated),
        }
        true
    }

    /// Volume ids associated with `vm_id` for compatibility/telemetry: the
    /// durable current membership plus any explicit forgotten-source
    /// reminder plus the live attachment projection. Sorted for deterministic
    /// refusal and retirement order. Lifecycle gates use
    /// [`Self::vm_gate_volumes`] instead so historical state cannot affect a
    /// VM that still has a live attachment projection.
    pub fn vm_associated_volumes(&self, vm_id: &str) -> Vec<String> {
        let mut volumes = self.remembered_vm_volume_ids(vm_id);
        if let Some(state) = self.vm_attachments.get(vm_id) {
            volumes.extend(state.volume_ids.iter().cloned());
        }
        volumes.into_iter().collect()
    }

    fn remembered_vm_volume_ids(&self, vm_id: &str) -> BTreeSet<String> {
        let mut volumes = BTreeSet::new();
        if let Some(associated) = self.vm_volume_associations.get(vm_id) {
            volumes.extend(associated.iter().cloned());
        }
        if let Some(reminded) = self.source_migration_volume_reminders.get(vm_id) {
            volumes.extend(reminded.iter().cloned());
        }
        volumes
    }

    /// Durable fallback used only when no live projection exists. An explicit
    /// source-handoff reminder is the exact captured source disk set and wins
    /// over any legacy association left in a pre-fix cache.
    fn forgotten_vm_volume_ids(&self, vm_id: &str) -> BTreeSet<String> {
        if let Some(reminded) = self.source_migration_volume_reminders.get(vm_id) {
            if !reminded.is_empty() {
                return reminded.iter().cloned().collect();
            }
        }
        self.vm_volume_associations
            .get(vm_id)
            .map(|associated| associated.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Volume ids a start/reboot/resume authority gate must inspect for
    /// `vm_id`.
    ///
    /// A live attachment projection is authoritative when present: only its
    /// current volumes are checked, so a historical association cannot
    /// suppress a valid start of a projected VM. Only when the projection is
    /// absent (a legacy cache or a forgotten migration source) fall back to
    /// the durable association / source-reminder markers, excluding any
    /// volume currently projected for a different VM.
    pub fn vm_gate_volumes(&self, vm_id: &str) -> Vec<String> {
        if let Some(state) = self.vm_attachments.get(vm_id) {
            let volumes: BTreeSet<String> = state.volume_ids.iter().cloned().collect();
            return volumes.into_iter().collect();
        }
        if let Some(fragment) = self.vm_fragments.get(vm_id) {
            // A fragment-only legacy projection is still a live local VM
            // projection; its exact disk set is authoritative over historical
            // durable associations.
            let volumes: BTreeSet<String> = fragment_volume_ids(fragment).into_iter().collect();
            return volumes.into_iter().collect();
        }
        let mut volumes = self.forgotten_vm_volume_ids(vm_id);
        volumes.retain(|volume_id| !self.volume_live_owner_other_than(volume_id, vm_id));
        volumes.into_iter().collect()
    }

    /// Exact source volume list for retirement after migration handoff.
    ///
    /// Prefer the live projection (the exact disks the source VM currently
    /// owns on this node). If the projection was already forgotten, use the
    /// explicit source-handoff reminder rather than any historical union.
    /// Volumes currently projected for another VM are always excluded so a
    /// late source retirement can never mark a different VM's live lease.
    pub fn vm_source_handoff_volumes(&self, vm_id: &str) -> Vec<String> {
        let mut volumes: BTreeSet<String> = if let Some(state) = self.vm_attachments.get(vm_id) {
            state.volume_ids.iter().cloned().collect()
        } else if let Some(fragment) = self.vm_fragments.get(vm_id) {
            fragment_volume_ids(fragment).into_iter().collect()
        } else {
            self.forgotten_vm_volume_ids(vm_id)
        };
        volumes.retain(|volume_id| !self.volume_live_owner_other_than(volume_id, vm_id));
        volumes.into_iter().collect()
    }

    /// E09 (contract §4 rule 8): the first associated `nfs` volume whose
    /// lease hint is a destination's prepared `handoff_prepare` ticket. A
    /// prepared hint grants no write authority, so a VM holding one is a
    /// standby destination and must not be booted before the control plane
    /// promotes the destination at the next epoch. Scoped through the VM's
    /// live attachment projection, or the durable fallback only when the
    /// projection is forgotten, so a hint on an unrelated/stale volume cannot
    /// suppress a start while a forgotten projection cannot hide the ticket.
    pub fn vm_has_prepared_hint(&self, vm_id: &str) -> Option<String> {
        self.vm_gate_volumes(vm_id).into_iter().find(|volume_id| {
            self.volume_leases
                .get(volume_id)
                .is_some_and(|hint| hint.is_prepared() && hint.backend_class == "nfs")
        })
    }

    /// E09: the first associated volume whose hint records that the source
    /// has already handed the VM to the destination (`send_migration`
    /// succeeded). Reconciliation must never restart such a VM on the source;
    /// the CP is about to activate the destination. Scoped through the VM's
    /// live attachment projection, or the durable fallback only when the
    /// projection is forgotten, so a hint on an unrelated/stale volume cannot
    /// suppress a start while a forgotten projection cannot hide the handoff.
    pub fn vm_has_handed_off_hint(&self, vm_id: &str) -> Option<String> {
        self.vm_gate_volumes(vm_id).into_iter().find(|volume_id| {
            self.volume_leases
                .get(volume_id)
                .is_some_and(|hint| hint.handed_off)
        })
    }

    /// E09 B1: record the durable source migration intent for `vm_id`.
    ///
    /// Overwrites any previous intent: a second dispatch for the same VM is a
    /// control-plane bug, and the newest operation is the one whose cleanup
    /// must be able to clear it.
    pub fn record_migration_intent(
        &mut self,
        vm_id: &str,
        operation_id: &str,
        destination_node_id: &str,
        recorded_unix_ms: i64,
    ) {
        self.migration_intents.insert(
            vm_id.to_string(),
            MigrationIntent {
                operation_id: operation_id.to_string(),
                destination_node_id: destination_node_id.to_string(),
                recorded_unix_ms,
            },
        );
    }

    /// The unresolved migration intent for `vm_id`, if any.
    pub fn migration_intent(&self, vm_id: &str) -> Option<&MigrationIntent> {
        self.migration_intents.get(vm_id)
    }

    /// Clear `vm_id`'s intent only if it belongs to `operation_id`. Returns
    /// whether an entry was removed. A stale task that finishes late must
    /// never clear a newer attempt's intent.
    pub fn clear_migration_intent_for(&mut self, vm_id: &str, operation_id: &str) -> bool {
        let matches = self
            .migration_intents
            .get(vm_id)
            .is_some_and(|intent| intent.operation_id == operation_id);
        if matches {
            self.migration_intents.remove(vm_id);
        }
        matches
    }

    /// Clear `vm_id`'s intent unconditionally and return what was removed.
    ///
    /// Used when this node is explicitly chosen as a migration **destination**
    /// for the VM: the control plane has reassigned ownership, so any intent
    /// this node recorded as the source is obsolete and must not block the
    /// received guest's later restarts.
    pub fn clear_migration_intent(&mut self, vm_id: &str) -> Option<MigrationIntent> {
        self.migration_intents.remove(vm_id)
    }

    /// VM ids this cache records as attached to `volume_id` (E07.3
    /// self-pause). Sorted so the enforcement order is deterministic.
    pub fn vms_attached_to_volume(&self, volume_id: &str) -> Vec<String> {
        let mut vms: Vec<String> = self
            .vm_attachments
            .iter()
            .filter(|(_, state)| state.volume_ids.iter().any(|id| id == volume_id))
            .map(|(vm_id, _)| vm_id.clone())
            .collect();
        vms.sort();
        vms
    }

    /// The durable lease fence for `vm_id`, if enforcement fenced it.
    pub fn lease_fence(&self, vm_id: &str) -> Option<&LeaseFence> {
        self.lease_fenced_vms.get(vm_id)
    }

    /// Insert/replace the lease fence for `vm_id`. Returns the previous entry.
    pub fn record_lease_fence(&mut self, vm_id: &str, fence: LeaseFence) -> Option<LeaseFence> {
        self.lease_fenced_vms.insert(vm_id.to_string(), fence)
    }

    /// Clear the lease fence for `vm_id`. Returns whether an entry existed.
    ///
    /// Only an explicit, successful operator start/reboot (or a delete) calls
    /// this; no automatic reconcile/renewal/recovery path may.
    pub fn clear_lease_fence(&mut self, vm_id: &str) -> bool {
        self.lease_fenced_vms.remove(vm_id).is_some()
    }

    /// Authorize one explicit start/reboot operation against an existing
    /// lease fence. Returns whether a fence was present and updated.
    ///
    /// The Core executor consults the fence before it calls the hypervisor,
    /// so the authorization is operation-scoped: a later enforcement batch
    /// rewrites the fence (with `authorized_operation_id = None`) and thereby
    /// invalidates this authorization. A no-op when there is no fence: an
    /// unfenced VM needs no authorization, and this must never create a fence.
    /// The authorization id is the derived Core operation id that the executor
    /// sees for the journaled operation.
    pub fn authorize_lease_fence_start(&mut self, vm_id: &str, operation_id: &str) -> bool {
        match self.lease_fenced_vms.get_mut(vm_id) {
            Some(fence) => {
                fence.authorized_operation_id = Some(operation_id.to_string());
                true
            }
            None => false,
        }
    }

    /// Withdraw a previously recorded start authorization while keeping the
    /// fence. Returns whether an authorization was cleared.
    ///
    /// Used when the Core submission that the authorization was minted for
    /// fails: the fence must still block the next start, and the spent
    /// authorization must not admit a different operation.
    pub fn clear_lease_fence_authorization(&mut self, vm_id: &str) -> bool {
        match self.lease_fenced_vms.get_mut(vm_id) {
            Some(fence) if fence.authorized_operation_id.is_some() => {
                fence.authorized_operation_id = None;
                true
            }
            _ => false,
        }
    }

    /// Authorize one explicit resume operation against an existing lease
    /// fence. Returns whether a fence was present and updated.
    ///
    /// The Core executor consults the fence before it calls the hypervisor and
    /// admits only this operation id. Unlike the start authorization, a
    /// matching resume admission clears only this field; the fence remains
    /// durable because a successful resume does not lift it. A no-op when
    /// there is no fence: an unfenced VM needs no authorization, and this must
    /// never create a fence. A fence rewritten by enforcement never carries
    /// this authorization.
    pub fn authorize_lease_fence_resume(&mut self, vm_id: &str, operation_id: &str) -> bool {
        match self.lease_fenced_vms.get_mut(vm_id) {
            Some(fence) => {
                fence.resume_authorized_operation_id = Some(operation_id.to_string());
                true
            }
            None => false,
        }
    }

    /// Withdraw a previously recorded resume authorization for `operation_id`
    /// while keeping the fence. Returns whether a matching authorization was
    /// cleared.
    ///
    /// Used when the Core submission that minted the authorization fails or
    /// already identifies a terminal operation replay: the fence must stay,
    /// and the spent authorization must not admit a later resume.
    pub fn clear_lease_fence_resume_authorization(
        &mut self,
        vm_id: &str,
        operation_id: &str,
    ) -> bool {
        match self.lease_fenced_vms.get_mut(vm_id) {
            Some(fence)
                if fence.resume_authorized_operation_id.as_deref() == Some(operation_id) =>
            {
                fence.resume_authorized_operation_id = None;
                true
            }
            _ => false,
        }
    }

    pub fn enqueue_pending_message(&mut self, message: PendingControlPlaneMessage) {
        self.pending_control_plane.push(message);
    }

    pub fn pending_control_plane_messages(&self) -> &[PendingControlPlaneMessage] {
        &self.pending_control_plane
    }

    pub fn replace_pending_control_plane_messages(
        &mut self,
        messages: Vec<PendingControlPlaneMessage>,
    ) {
        self.pending_control_plane = messages;
    }

    pub fn vm_network_ids(&self) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        for frag in self.vm_fragments.values() {
            let raw = match std::str::from_utf8(&frag.spec_json) {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!(fragment_id = %frag.id, error = %e, "failed to decode vm_fragment spec_json as utf-8");
                    continue;
                }
            };
            match crate::spec::VmSpec::from_json(raw) {
                Ok(spec) => {
                    for nic in &spec.nics {
                        seen.insert(nic.network_id.clone());
                    }
                }
                Err(e) => {
                    tracing::warn!(fragment_id = %frag.id, error = %e, "failed to parse vm_fragment spec_json");
                }
            }
        }
        seen.into_iter().collect()
    }

    pub fn update_vm_desired_state(&mut self, vm_id: &str, desired_state: &str) {
        if self.vm_fragments.contains_key(vm_id) {
            if let Some(frag) = self.vm_fragments.get_mut(vm_id) {
                if let Ok(mut spec) = serde_json::from_slice::<serde_json::Value>(&frag.spec_json) {
                    spec["desired_state"] = serde_json::Value::String(desired_state.to_string());
                    if let Ok(bytes) = serde_json::to_vec(&spec) {
                        frag.spec_json = bytes;
                    }
                }
            }
            self.vm_power_states
                .entry(vm_id.to_string())
                .or_default()
                .desired_power_state = normalize_power_state_label(desired_state);
        }
    }

    /// B3: record both desired and observed power-state evidence after a
    /// successful power operation whose observed outcome is known.
    pub fn update_vm_power_state(
        &mut self,
        vm_id: &str,
        desired_state: &str,
        observed_state: &str,
    ) {
        if !self.vm_fragments.contains_key(vm_id) {
            return;
        }
        self.update_vm_desired_state(vm_id, desired_state);
        self.vm_power_states
            .entry(vm_id.to_string())
            .or_default()
            .observed_power_state = normalize_power_state_label(observed_state);
    }

    /// #1249: record only the observed power-state evidence after a successful
    /// legacy lifecycle transition. The cached desired state is preserved
    /// (the control plane owns desired intent), and the update applies only
    /// when the VM is present in this cache. This keeps the legacy NMI proof
    /// from seeing stale `Running` evidence after pause/stop.
    pub fn update_vm_observed_power_state(&mut self, vm_id: &str, observed_state: &str) {
        if !self.vm_fragments.contains_key(vm_id) {
            return;
        }
        self.vm_power_states
            .entry(vm_id.to_string())
            .or_default()
            .observed_power_state = normalize_power_state_label(observed_state);
    }

    pub fn vm_volume_handles(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (vm_id, frag) in &self.vm_fragments {
            let raw = match std::str::from_utf8(&frag.spec_json) {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!(fragment_id = %frag.id, error = %e, "failed to decode vm_fragment spec_json as utf-8");
                    continue;
                }
            };
            match crate::spec::VmSpec::from_json(raw) {
                Ok(spec) => {
                    for disk in &spec.disks {
                        out.push((vm_id.clone(), disk.volume_id.clone()));
                    }
                }
                Err(e) => {
                    tracing::warn!(fragment_id = %frag.id, error = %e, "failed to parse vm_fragment spec_json");
                }
            }
        }
        out
    }

    /// Backend class per `(vm_id, volume_id)` disk in the desired-state VM
    /// fragments (#379 PR 1): the spec's `backend_class` when set, else the
    /// historical `"local"` default. The re-attach loop threads this into
    /// its stord opens instead of the inline literal; no producer sets the
    /// field yet (the CP carry is PR 2), so every value is `"local"`.
    pub fn vm_volume_backend_classes(&self) -> HashMap<(String, String), String> {
        self.vm_volume_disk_specs()
            .into_iter()
            .map(|(key, disk)| (key, disk.backend_class_or_local().to_string()))
            .collect()
    }

    /// The full disk spec per `(vm_id, volume_id)` in the desired-state VM
    /// fragments (E07.2b). The re-attach loop needs more than the class:
    /// an `nfs` disk's export identity travels in the spec, and a reopen
    /// without it would be guessed rather than validated.
    pub fn vm_volume_disk_specs(&self) -> HashMap<(String, String), crate::spec::DiskSpec> {
        let mut out = HashMap::new();
        for (vm_id, frag) in &self.vm_fragments {
            let raw = match std::str::from_utf8(&frag.spec_json) {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!(fragment_id = %frag.id, error = %e, "failed to decode vm_fragment spec_json as utf-8");
                    continue;
                }
            };
            match crate::spec::VmSpec::from_json(raw) {
                Ok(spec) => {
                    for disk in spec.disks {
                        out.insert((vm_id.clone(), disk.volume_id.clone()), disk);
                    }
                }
                Err(e) => {
                    tracing::warn!(fragment_id = %frag.id, error = %e, "failed to parse vm_fragment spec_json");
                }
            }
        }
        out
    }

    /// E09 H6: the attached `nfs` volumes on `vm_id` whose applied disk spec
    /// is **not** opened with `direct=true`.
    ///
    /// Shared-storage migration requires O_DIRECT on every migratable disk
    /// (`chv-live-migration-v1` §3, `MIGRATION_DISK_BUFFERED_IO`): a buffered
    /// source can leave dirty page-cache pages on its host that the
    /// destination, reading the same export through its own client cache,
    /// would never see. The control plane computes `direct=true` from the
    /// volume row, but the agent must refuse on what it actually applied —
    /// a VM created before that invariant (or reconciled from an older
    /// fragment) must not be handed off as if it were direct.
    /// #869: this query is **fail-closed**. A missing VM fragment, a
    /// non-UTF-8 `spec_json`, or an unparseable spec returns
    /// [`BufferedNfsSpecError`] instead of an empty (clean) list. An empty
    /// list would let a shared-storage migration proceed without ever
    /// proving that the disks the source applied are O_DIRECT; the caller
    /// must refuse with a typed unresolved-spec code rather than treat
    /// "unknown" as "clean".
    pub fn buffered_nfs_volumes(&self, vm_id: &str) -> Result<Vec<String>, BufferedNfsSpecError> {
        let frag = self
            .vm_fragments
            .get(vm_id)
            .ok_or(BufferedNfsSpecError::FragmentMissing)?;
        let raw =
            std::str::from_utf8(&frag.spec_json).map_err(|_| BufferedNfsSpecError::NotUtf8)?;
        let spec = crate::spec::VmSpec::from_json(raw)
            .map_err(|error| BufferedNfsSpecError::Malformed(error.to_string()))?;
        let mut buffered: Vec<String> = spec
            .disks
            .into_iter()
            .filter(|disk| {
                // m2: the create carrier may mark a class-`nfs` disk without
                // embedding the `nfs` block (a reconcile fragment from an
                // older projection, or a hand-built definition). The class
                // alone is enough to know the disk lives on a shared export,
                // so an absent block must not smuggle a buffered disk past
                // the O_DIRECT preflight.
                (disk.nfs.is_some() || disk.backend_class.as_deref() == Some("nfs"))
                    && disk.direct != Some(true)
            })
            .map(|disk| disk.volume_id)
            .collect();
        buffered.sort();
        Ok(buffered)
    }

    /// Project a single Core `VmDefinition` into the legacy compatibility VM
    /// axis of the cache (fragment + generation + attachments + desired state).
    ///
    /// M2.2b: this is a *projection* derived from one authoritative Core
    /// terminal outcome — it is never the authority for desired state. The
    /// projected legacy `VmSpec` mirrors every Core-modeled field (disk
    /// sizing/seed, per-NIC addressing, cloud-init userdata, hypervisor
    /// tuning) so a rebuild → re-import round trip is lossless; the only
    /// synthesized value is the runtime-owned `tap_name: ""`. Absent
    /// addressing projects the topology default CIDR, matching what the
    /// single effector applies. Pinned by
    /// `projected_vm_spec_round_trips_through_both_legacy_parsers`.
    pub fn project_vm(
        &mut self,
        def: &cellhv_core_types::VmDefinition,
        updated_at: String,
        updated_by: String,
    ) {
        self.project_vm_with_generation(
            def,
            def.resource_version.get().to_string(),
            updated_at,
            updated_by,
        );
    }

    /// Project a Core VM under an explicit observed generation.
    ///
    /// The generation recorded here is the value telemetry reports, not
    /// necessarily the Core `resource_version`: a legacy control-plane
    /// lifecycle carries its monotonic generation in operation metadata, and
    /// #860 requires the agent to echo that value rather than the unrelated
    /// Core counter. Rebuild callers pass the generation already observed in
    /// the persistent cache so a restart does not regress a converged VM.
    pub fn project_vm_with_generation(
        &mut self,
        def: &cellhv_core_types::VmDefinition,
        generation: String,
        updated_at: String,
        updated_by: String,
    ) -> bool {
        let vm_id = def.id.as_str();
        let current = self.vm_generations.get(vm_id).or_else(|| {
            self.vm_fragments
                .get(vm_id)
                .map(|fragment| &fragment.generation)
        });
        if current.is_some_and(|current| is_lower_generation(&generation, current)) {
            // A late CreateVm/rebuild completion must not regress the
            // converged fragment, paired generation, attachments, or power
            // evidence — mirror `project_vm_update_with_generation`.
            return false;
        }
        let preserved_capacities = self
            .vm_fragments
            .get(vm_id)
            .map(cached_disk_capacities_from_fragment)
            .unwrap_or_default();
        self.project_vm_with_generation_preserving(
            def,
            generation,
            updated_at,
            updated_by,
            &preserved_capacities,
        );
        true
    }

    fn project_vm_with_generation_preserving(
        &mut self,
        def: &cellhv_core_types::VmDefinition,
        generation: String,
        updated_at: String,
        updated_by: String,
        preserved_capacities: &HashMap<DiskCapacityKey, u64>,
    ) {
        let vm_id = def.id.as_str();
        let spec = projected_vm_spec(def, preserved_capacities);
        self.store_fragment(
            "vm",
            vm_id,
            DesiredStateFragment {
                id: vm_id.to_string(),
                kind: "vm".to_string(),
                generation: generation.clone(),
                spec_json: serde_json::to_vec(&spec).unwrap_or_default(),
                policy_json: Vec::new(),
                updated_at,
                updated_by,
            },
        );
        self.observe_generation("vm", vm_id, generation.clone());
        self.vm_power_states.insert(
            vm_id.to_string(),
            VmPowerStateEvidence {
                desired_power_state: requested_power_state_evidence(def.requested_power_state)
                    .to_string(),
                observed_power_state: observed_power_state_evidence(def.observed_power_state)
                    .to_string(),
            },
        );
        let volume_ids = def
            .storage
            .iter()
            .map(|storage| storage.storage_ref.clone())
            .collect::<Vec<_>>();
        let nics = def
            .networks
            .iter()
            .map(vm_nic_attachment)
            .collect::<Vec<_>>();
        // Replace both the live attachment projection and the durable current
        // membership with this authoritative full VM disk set, clearing any
        // stale historical association/source reminder for the VM.
        self.replace_vm_volume_associations(vm_id, &volume_ids);
        // Freeze the projected generation for each raw disk (#876): this is
        // the create/projected intent that opened them, so it is the volume's
        // observed generation until a per-volume mutation supersedes it.
        self.replace_vm_attachment_projection(vm_id, &volume_ids, &nics, Some(&generation));
    }

    /// Project a successful `UpdateVm` (compute and/or operator metadata) into
    /// the compatibility VM axis while preserving per-disk attach generations
    /// and never regressing the observed generation.
    ///
    /// Unlike `project_vm_with_generation` (used for create/rebuild), this
    /// does not re-freeze per-disk attach generations: the update does not
    /// change storage/network topology, so the volume attachment generation
    /// recorded at attach time must survive. The authoritative full definition
    /// still replaces current membership/attachment topology, clearing stale
    /// historical associations while preserving generations for retained
    /// volumes.
    pub fn project_vm_update_with_generation(
        &mut self,
        def: &cellhv_core_types::VmDefinition,
        generation: String,
        updated_at: String,
        updated_by: String,
    ) -> bool {
        let vm_id = def.id.as_str();
        if let Some(current) = self.vm_generations.get(vm_id) {
            if is_lower_generation(&generation, current) {
                // A stale completion must be a complete no-op: substituting
                // the newer generation while still storing the older spec or
                // attachments would corrupt the converged view and attach
                // state.
                return false;
            }
        }
        let preserved_capacities = self
            .vm_fragments
            .get(vm_id)
            .map(cached_disk_capacities_from_fragment)
            .unwrap_or_default();
        let spec = projected_vm_spec(def, &preserved_capacities);
        self.store_fragment(
            "vm",
            vm_id,
            DesiredStateFragment {
                id: vm_id.to_string(),
                kind: "vm".to_string(),
                generation: generation.clone(),
                spec_json: serde_json::to_vec(&spec).unwrap_or_default(),
                policy_json: Vec::new(),
                updated_at,
                updated_by,
            },
        );
        self.observe_generation("vm", vm_id, generation);
        self.vm_power_states.insert(
            vm_id.to_string(),
            VmPowerStateEvidence {
                desired_power_state: requested_power_state_evidence(def.requested_power_state)
                    .to_string(),
                observed_power_state: observed_power_state_evidence(def.observed_power_state)
                    .to_string(),
            },
        );
        let volume_ids = def
            .storage
            .iter()
            .map(|storage| storage.storage_ref.clone())
            .collect::<Vec<_>>();
        let nics = def
            .networks
            .iter()
            .map(vm_nic_attachment)
            .collect::<Vec<_>>();
        self.replace_vm_volume_associations(vm_id, &volume_ids);
        self.replace_vm_attachment_projection(vm_id, &volume_ids, &nics, None);
        true
    }

    /// Rebuild the compatibility VM axis of the cache from the Core store's
    /// authoritative VM list (startup rebuild in core-managed mode).
    ///
    /// Only the VM axis is replaced — `vm_fragments`, `vm_generations`,
    /// `vm_attachments` — so a rebuild never discards volume/network axis state
    /// (Core M1's lifecycle does not yet model arbitrary volume/network desired
    /// state, and those axes belong to the legacy compatibility surface). Every
    /// entry is projected with `"core-rebuild"` attribution so a rebuilt entry
    /// is distinguishable from a live projection.
    pub fn rebuild_from_core(&mut self, vms: &[cellhv_core_types::VmDefinition]) {
        self.rebuild_from_core_with_generations(vms, &std::collections::BTreeMap::new());
    }

    /// Rebuild the compatibility projection while honoring durable per-VM
    /// lifecycle generations from the Core operation journal.
    ///
    /// `durable_generations` is required after cache loss or when the
    /// persisted cache predates a converged migration: the Core
    /// `resource_version` is a small VM CAS counter, not the CP lifecycle
    /// generation, so falling back to it would make destination telemetry
    /// regress below the CP-converged `vm_observed_state` generation.
    pub fn rebuild_from_core_with_generations(
        &mut self,
        vms: &[cellhv_core_types::VmDefinition],
        durable_generations: &std::collections::BTreeMap<String, u64>,
    ) {
        self.rebuild_from_core_with_generations_and_authority(vms, durable_generations, vms);
    }

    /// Rebuild the compatibility projection while distinguishing the exact
    /// projected Core VM set from the full authority-known VM set.
    ///
    /// A completed migration source is still authority-known but omitted from
    /// the compatibility projection so it is not reported as a local guest.
    /// Its explicit source-handoff reminder must survive restart until the
    /// source hint is retired or the VM is authoritatively re-projected or
    /// deleted. A VM unknown to the authority is pruned from both current
    /// associations and source reminders.
    pub fn rebuild_from_core_with_generations_and_authority(
        &mut self,
        vms: &[cellhv_core_types::VmDefinition],
        durable_generations: &std::collections::BTreeMap<String, u64>,
        authority_vms: &[cellhv_core_types::VmDefinition],
    ) {
        // #860: the observed generation is a local fact (the last lifecycle
        // intent this node applied), not a Core field. Preserve it for VMs
        // that survive the rebuild; re-projecting `resource_version` here
        // would undo a converged legacy lifecycle on every agent restart.
        let observed_generations = self.vm_generations.clone();
        // The per-volume attach generation is a separate local fact (the
        // generation that opened the disk), so preserve it independently of
        // the VM's current generation.
        let observed_attachment_generations: std::collections::HashMap<
            String,
            std::collections::HashMap<String, String>,
        > = self
            .vm_attachments
            .iter()
            .map(|(vm_id, state)| (vm_id.clone(), state.volume_generations.clone()))
            .collect();
        // #1203: Core's definition may omit a disk's `size_bytes` (for
        // example after an online resize whose capacity was observed only by
        // the agent). Snapshot the cached exact-identity capacity evidence
        // before clearing the VM axis and carry it only where Core is silent.
        let observed_disk_capacities: std::collections::HashMap<
            String,
            HashMap<DiskCapacityKey, u64>,
        > = self
            .vm_fragments
            .iter()
            .map(|(vm_id, fragment)| {
                (
                    vm_id.clone(),
                    cached_disk_capacities_from_fragment(fragment),
                )
            })
            .collect();
        // #1395: an authority-known source VM omitted from the compatibility
        // projection (a durably completed migration source) may still carry
        // its pre-restart attachment projection/association but no reminder
        // yet, because the agent crashed between recording source completion
        // and retiring/forgetting its local projection. Snapshot those exact
        // source disks into the reminder before clearing the VM axis so
        // journal replay can still mark the source lease hints handed off.
        let rebuilt_vm_ids: std::collections::HashSet<&str> =
            vms.iter().map(|def| def.id.as_str()).collect();
        let authority_vm_ids: std::collections::HashSet<&str> =
            authority_vms.iter().map(|def| def.id.as_str()).collect();
        let omitted_authority_vm_ids: Vec<String> = authority_vms
            .iter()
            .map(|def| def.id.as_str())
            .filter(|vm_id| !rebuilt_vm_ids.contains(vm_id))
            .map(str::to_string)
            .collect();
        for vm_id in &omitted_authority_vm_ids {
            let (had_projection, volumes) = self.snapshot_vm_source_volumes(vm_id);
            // Never discard an already-captured reminder just because the
            // surviving projection carries no volume evidence.
            if !volumes.is_empty() {
                self.store_source_migration_reminder(vm_id, had_projection, volumes);
            }
        }
        self.vm_fragments.clear();
        self.vm_generations.clear();
        self.vm_attachments.clear();
        self.vm_power_states.clear();
        // Associations are current membership only: prune VMs absent from the
        // projected Core set. Present VMs are replaced below by their exact
        // projected disk set. Source reminders for present VMs are cleared as
        // authoritative projection clears them; reminders for a
        // source-migrated VM intentionally omitted from the compatibility
        // projection set survive only while the VM remains authority-known.
        self.vm_volume_associations.clear();
        self.source_migration_volume_reminders.retain(|vm_id, _| {
            authority_vm_ids.contains(vm_id.as_str()) && !rebuilt_vm_ids.contains(vm_id.as_str())
        });
        for def in vms {
            let durable_generation = durable_generations.get(def.id.as_str()).copied();
            let mut generation = def.resource_version.get().to_string();
            if let Some(durable) = durable_generation {
                let durable = durable.to_string();
                if is_lower_generation(&generation, &durable) {
                    generation = durable;
                }
            }
            if let Some(observed) = observed_generations.get(def.id.as_str()) {
                if is_lower_generation(&generation, observed) {
                    generation = observed.clone();
                }
            }
            let preserved_capacities = observed_disk_capacities
                .get(def.id.as_str())
                .cloned()
                .unwrap_or_default();
            self.project_vm_with_generation_preserving(
                def,
                generation,
                "core-rebuild".to_string(),
                "core".to_string(),
                &preserved_capacities,
            );
            if let Some(state) = self.vm_attachments.get_mut(def.id.as_str()) {
                // #876 review: Core's `resource_version` is not the legacy
                // attach generation, so a rebuild must not freeze the raw
                // projected value for a disk whose real attach generation is
                // unknown. Start empty, restore generations the persistent
                // cache actually recorded, and—only when the operation journal
                // has a durable lifecycle generation for this VM—carry that
                // durable generation as the fallback for disks without a
                // recorded attach generation. An unknown disk on a legacy
                // VM with no journal generation still reports no generation
                // (visible drift) instead of a plausible-but-wrong one that
                // the monotonic upsert would make permanent.
                state.volume_generations.clear();
                let previous = observed_attachment_generations.get(def.id.as_str());
                let volume_ids = state.volume_ids.clone();
                for volume_id in volume_ids {
                    if let Some(generation) = previous.and_then(|map| map.get(&volume_id)) {
                        state
                            .volume_generations
                            .insert(volume_id, generation.clone());
                    } else if let Some(durable) = durable_generation {
                        state
                            .volume_generations
                            .insert(volume_id, durable.to_string());
                    }
                }
            }
        }
    }

    /// VM ids referenced by the live cache that the Core authority does not
    /// know. A non-empty result means the on-disk cache is not a pure
    /// projection of the authority — either a stale projection (a mutation
    /// that committed to Core but crashed before the cache save) or a
    /// restored legacy cache that activation did not import. [`Self::rebuild_from_core`]
    /// would destroy the only surviving record of those VMs, so startup
    /// callers must retire them first (#1070) — moving each into
    /// [`Self::retired_vm_fragments`] under the authority/liveness guards —
    /// or refuse the rebuild entirely when a guard fails.
    pub fn unadopted_cache_vm_ids(
        &self,
        authority: &[cellhv_core_types::VmDefinition],
    ) -> Vec<String> {
        let authority_ids: std::collections::HashSet<&str> = authority
            .iter()
            .map(|definition| definition.id.as_str())
            .collect();
        self.vm_generations
            .keys()
            .filter(|id| !authority_ids.contains(id.as_str()))
            .cloned()
            .collect()
    }
}

/// Encode one Core `StorageAttachmentRef` as the legacy `DiskSpec` JSON shape
/// the projected `VmSpec` carries.
///
/// Shared by the full-VM projection and the incremental attach projection so
/// both produce byte-identical disks (the re-attach loop, migration importer,
/// and buffered-I/O check all parse this shape). Absent fields stay absent —
/// the same shape the CP's `AgentDiskSpec` emits.
fn storage_disk_json(
    storage: &cellhv_core_types::StorageAttachmentRef,
    preserved_size_bytes: Option<u64>,
) -> serde_json::Value {
    let mut disk = serde_json::json!({
        "volume_id": storage.storage_ref.clone(),
        "read_only": storage.read_only,
        "size_bytes": storage.size_bytes.or(preserved_size_bytes),
    });
    // O2a: preserve the durable Core attachment id so online-resize evidence
    // can prove exact attachment/session identity after projection/rebuild.
    disk["attachment_id"] = serde_json::Value::String(storage.attachment_id.clone());
    // #379 PR 2 (A7): the per-disk backend class projects back onto the
    // legacy axis — keyed only when present, the same absent-means-local
    // shape the CP's AgentDiskSpec emits — so a core-managed node's
    // re-attach loop (A2's class source) and the migration importer keep
    // seeing the class after a rebuild.
    if let Some(backend_class) = &storage.backend_class {
        disk["backend_class"] = serde_json::Value::String(backend_class.clone());
    }
    // E07: the export identity and O_DIRECT intent must survive a
    // projection/rebuild. Dropping them would make a later buffered-I/O
    // migration check see a clean spec for a disk that is actually
    // shared+buffered (fail-OPEN), and the re-attach loop would reopen an nfs
    // disk without its validated export. Keyed only when present, matching
    // the legacy `DiskSpec` absent shape.
    if let (Some(mount_path), Some(fsid), Some(image_type), Some(migratable)) = (
        storage.nfs_mount_path.as_ref(),
        storage.nfs_fsid.as_ref(),
        storage.image_type.as_ref(),
        storage.migratable,
    ) {
        disk["nfs"] = serde_json::json!({
            "mount_path": mount_path.clone(),
            "fsid": fsid.clone(),
            "image_type": image_type.clone(),
            "migratable": migratable,
        });
    }
    // Preserve an explicit non-NFS image format (including a known raw local
    // disk) across projection/rebuild so the resolved spec and any later
    // attach/open payload do not fall back to path autodetection. Absent
    // stays absent — never invent a type from the path. NFS carries its format
    // in the export block above, matching the CP carrier shape.
    if storage.nfs_mount_path.is_none() && storage.nfs_fsid.is_none() {
        if let Some(image_type) = &storage.image_type {
            disk["image_type"] = serde_json::Value::String(image_type.clone());
        }
    }
    if let Some(direct) = storage.direct {
        disk["direct"] = serde_json::Value::Bool(direct);
    }
    // #1258: preserve per-volume disk QoS across projection/rebuild. Only
    // emitted when configured so unconfigured payloads stay unchanged.
    if let Some(qos) = chv_hypervisor_api::DiskQos::normalize_option(storage.qos) {
        if let Ok(value) = serde_json::to_value(qos) {
            disk["qos"] = value;
        }
    }
    disk
}

/// Deterministic locally-administered unicast MAC derived from a VM + network
/// identity, used when a Core `NetworkAttachmentRef` carries no MAC.
///
/// Core M1 does not model a requested MAC (M2.2a's effector lets the hypervisor
/// assign one at runtime), but the legacy compatibility `VmSpec` requires a
/// non-empty `mac_address` (`VmSpec::validate`). Projecting a stable placeholder
/// keeps the compatibility surface valid; the actual runtime NIC MAC is
/// observable independently, not via this projected `VmSpec`.
///
/// Format: `02:00:00:HH:HH:HH` — unicast, locally administered — where HH are
/// the low 24 bits of an FNV-1a hash of `{vm_id}\0{network_ref}\0{attachment_id}`.
/// Deterministic across restarts (no hasher-state dependency), collision-resistant
/// enough for a compatibility view.
fn projected_mac(vm_id: &str, network_ref: &str, attachment_id: &str) -> String {
    let mut state: u64 = 0xcbf2_9ce4_8422_2325;
    let mut bytes = vm_id.as_bytes().to_vec();
    bytes.push(0);
    bytes.extend_from_slice(network_ref.as_bytes());
    bytes.push(0);
    bytes.extend_from_slice(attachment_id.as_bytes());
    for b in bytes {
        state ^= u64::from(b);
        state = state.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!(
        "02:00:00:{:02x}:{:02x}:{:02x}",
        ((state >> 16) & 0xff) as u8,
        ((state >> 8) & 0xff) as u8,
        (state & 0xff) as u8
    )
}

/// Volume ids declared by a projected `VmSpec` fragment. Unparseable or
/// disk-less fragments yield an empty list.
fn fragment_volume_ids(fragment: &DesiredStateFragment) -> Vec<String> {
    let Ok(raw) = std::str::from_utf8(&fragment.spec_json) else {
        return Vec::new();
    };
    match crate::spec::VmSpec::from_json(raw) {
        Ok(spec) => spec.disks.into_iter().map(|disk| disk.volume_id).collect(),
        Err(_) => Vec::new(),
    }
}

/// Remove one deleted volume's disk entries from a projected `VmSpec`
/// fragment. Unparseable or disk-less fragments are left untouched.
fn scrub_volume_disk_from_fragment(fragment: &mut DesiredStateFragment, volume_id: &str) {
    let Ok(mut spec) = serde_json::from_slice::<serde_json::Value>(&fragment.spec_json) else {
        return;
    };
    let Some(disks) = spec.get_mut("disks").and_then(|value| value.as_array_mut()) else {
        return;
    };
    let before = disks.len();
    disks.retain(|disk| disk.get("volume_id").and_then(|value| value.as_str()) != Some(volume_id));
    if disks.len() == before {
        return;
    }
    if let Ok(encoded) = serde_json::to_vec(&spec) {
        fragment.spec_json = encoded;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use control_plane_node_api::control_plane_node_api as proto;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[tokio::test]
    async fn cache_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        let mut cache = NodeCache::new("node-1");
        cache.store_fragment("vm", "vm-1", vm_fragment("vm-1", "5"));
        cache.save(&path).await.unwrap();

        let loaded = NodeCache::load(&path).await.unwrap();
        assert_eq!(loaded.node_id, "node-1");
        assert_eq!(loaded.vm_generations.get("vm-1"), Some(&"5".to_string()));
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            CACHE_FILE_MODE
        );
    }

    /// #1005 review: tombstone evidence must survive the restart that a
    /// lost-ack delete retry can cross, and must not be retained forever.
    #[tokio::test]
    async fn local_vm_tombstones_survive_a_restart_and_expire() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        let now = chv_common::now_unix_ms();
        let mut cache = NodeCache::new("node-1");
        cache.record_local_vm_tombstone("vm-fresh", "deleted");
        cache.local_vm_tombstones.insert(
            "vm-expired".to_string(),
            LocalVmTombstone {
                reason: "create_refused".to_string(),
                recorded_unix_ms: now - LOCAL_VM_TOMBSTONE_TTL_MS - 1,
            },
        );
        cache.save(&path).await.unwrap();

        let loaded = NodeCache::load(&path).await.unwrap();
        assert!(
            loaded.has_local_vm_tombstone("vm-fresh"),
            "a fresh tombstone must survive save/load; that is the retry evidence"
        );
        assert_eq!(
            loaded.local_vm_tombstones["vm-fresh"].reason, "deleted",
            "the reason round-trips"
        );
        assert!(
            !loaded.has_local_vm_tombstone("vm-expired"),
            "tombstones past the TTL are pruned on load"
        );
    }

    #[test]
    fn local_vm_tombstones_evict_the_oldest_past_the_cap() {
        let mut cache = NodeCache::new("node-1");
        let now = chv_common::now_unix_ms();
        for index in 0..LOCAL_VM_TOMBSTONE_MAX {
            cache.local_vm_tombstones.insert(
                format!("vm-{index:05}"),
                LocalVmTombstone {
                    reason: "deleted".to_string(),
                    recorded_unix_ms: now - 1_000 + index as i64,
                },
            );
        }
        cache.record_local_vm_tombstone("vm-newest", "deleted");
        assert_eq!(cache.local_vm_tombstones.len(), LOCAL_VM_TOMBSTONE_MAX);
        assert!(
            !cache.has_local_vm_tombstone("vm-00000"),
            "the oldest entry is evicted first"
        );
        assert!(cache.has_local_vm_tombstone("vm-newest"));
    }

    #[tokio::test]
    async fn old_cache_without_volume_leases_still_loads_and_a_new_one_roundtrips() {
        // E07.3: `volume_leases` is additive. A cache.json written by an
        // older agent has no such key; `serde(default)` must keep it
        // loadable, and a new cache must persist the hint.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");

        let old = serde_json::to_value(NodeCache::new("node-1")).unwrap();
        let mut old = old.as_object().unwrap().clone();
        assert!(old.remove("volume_leases").is_some());
        assert!(old.remove("lease_fenced_vms").is_some());
        std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(CACHE_FILE_MODE)).unwrap();

        let loaded = NodeCache::load(&path).await.expect("old cache loads");
        assert!(loaded.volume_leases.is_empty());
        assert!(loaded.lease_fenced_vms.is_empty());

        let mut cache = NodeCache::new("node-1");
        cache.volume_leases.insert(
            "vol-1".to_string(),
            LeaseRecordHint {
                node_id: "node-1".to_string(),
                epoch: 9,
                operation_id: "op-1".to_string(),
                expires_unix_ms: 1_700_000_030_000,
                backend_class: "nfs".to_string(),
                locator: "/mnt/chv-shared/vol-1.img".to_string(),
                options: Default::default(),
                purpose: String::new(),
                handed_off: false,
                attachment_id: None,
            },
        );
        cache.save(&path).await.unwrap();
        let reloaded = NodeCache::load(&path).await.unwrap();
        assert_eq!(reloaded.volume_leases.get("vol-1").unwrap().epoch, 9);
    }

    /// E09: a prepared handoff hint (and the handed-off marker) round-trip
    /// through `NodeCache` save/load, and an old row without the additive
    /// keys loads as an ordinary write hint. This is the durable record the
    /// destination promotes after cutover and the source skips after a
    /// successful send.
    #[tokio::test]
    async fn prepared_lease_hint_round_trips_and_defaults_to_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        let mut cache = NodeCache::new("node-1");
        cache.volume_leases.insert(
            "vol-prepared".to_string(),
            LeaseRecordHint {
                node_id: "node-dest".to_string(),
                epoch: 8,
                operation_id: "op-prepare".to_string(),
                expires_unix_ms: 1_700_000_030_000,
                backend_class: "nfs".to_string(),
                locator: "/mnt/chv-shared/vol-prepared.img".to_string(),
                options: Default::default(),
                purpose: LEASE_HINT_PURPOSE_HANDOFF_PREPARE.to_string(),
                handed_off: false,
                attachment_id: None,
            },
        );
        cache.volume_leases.insert(
            "vol-handed-off".to_string(),
            LeaseRecordHint {
                node_id: "node-source".to_string(),
                epoch: 7,
                operation_id: "op-send".to_string(),
                expires_unix_ms: 1_700_000_030_000,
                backend_class: "nfs".to_string(),
                locator: "/mnt/chv-shared/vol-handed-off.img".to_string(),
                options: Default::default(),
                purpose: String::new(),
                handed_off: true,
                attachment_id: None,
            },
        );
        cache.save(&path).await.unwrap();

        let reloaded = NodeCache::load(&path).await.unwrap();
        let prepared = reloaded.volume_leases.get("vol-prepared").unwrap();
        assert!(prepared.is_prepared());
        assert_eq!(prepared.epoch, 8);
        assert!(!prepared.handed_off);
        let handed_off = reloaded.volume_leases.get("vol-handed-off").unwrap();
        assert!(!handed_off.is_prepared(), "empty purpose is a write hint");
        assert!(handed_off.handed_off);

        // A row written before the additive keys existed is a write hint
        // with neither marker set (never silently prepared/handed off).
        let mut legacy = serde_json::to_value(prepared).unwrap();
        let object = legacy.as_object_mut().unwrap();
        assert!(object.remove("purpose").is_some());
        assert!(object.remove("handed_off").is_some());
        let legacy: LeaseRecordHint = serde_json::from_value(legacy).unwrap();
        assert!(!legacy.is_prepared());
        assert!(!legacy.handed_off);
        assert_eq!(legacy.attachment_id, None);
    }

    /// #1396: the explicit attachment identity persisted on a destination
    /// prepared hint survives a cache round-trip. Legacy JSON without the
    /// additive field loads as `None`, and a `None` hint keeps the old
    /// serialized shape (the key is omitted).
    #[tokio::test]
    async fn prepared_lease_hint_explicit_attachment_id_round_trips_additively() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        let explicit = LeaseRecordHint {
            node_id: "node-dest".to_string(),
            epoch: 8,
            operation_id: "op-prepare".to_string(),
            expires_unix_ms: 1_700_000_030_000,
            backend_class: "nfs".to_string(),
            locator: "/mnt/chv-shared/vol-explicit.img".to_string(),
            options: Default::default(),
            purpose: LEASE_HINT_PURPOSE_HANDOFF_PREPARE.to_string(),
            handed_off: false,
            attachment_id: Some("disk-shared-7".to_string()),
        };
        let mut cache = NodeCache::new("node-1");
        cache
            .volume_leases
            .insert("vol-explicit".to_string(), explicit.clone());
        let mut legacy_shape = explicit.clone();
        legacy_shape.attachment_id = None;
        cache
            .volume_leases
            .insert("vol-legacy".to_string(), legacy_shape.clone());
        cache.save(&path).await.unwrap();

        let reloaded = NodeCache::load(&path).await.unwrap();
        let loaded_explicit = reloaded.volume_leases.get("vol-explicit").unwrap();
        assert_eq!(
            loaded_explicit.attachment_id.as_deref(),
            Some("disk-shared-7")
        );
        assert_eq!(
            reloaded.volume_leases.get("vol-legacy").unwrap(),
            &legacy_shape
        );

        let explicit_json = serde_json::to_value(&explicit).unwrap();
        assert_eq!(
            explicit_json
                .get("attachment_id")
                .and_then(|value| value.as_str()),
            Some("disk-shared-7")
        );
        let none_json = serde_json::to_value(&legacy_shape).unwrap();
        assert!(
            !none_json.as_object().unwrap().contains_key("attachment_id"),
            "a None attachment_id must preserve the historical serialized shape"
        );
        let mut legacy_json = explicit_json;
        assert!(legacy_json
            .as_object_mut()
            .unwrap()
            .remove("attachment_id")
            .is_some());
        let legacy_loaded: LeaseRecordHint = serde_json::from_value(legacy_json).unwrap();
        assert_eq!(legacy_loaded.attachment_id, None);
        assert_eq!(loaded_explicit, &explicit);
    }

    /// E07 D-CL1: the per-VM lease fence must survive a save/load cycle so a
    /// restart cannot resurrect a VM that enforcement paused or stopped, and
    /// the fence action must round-trip as the documented lowercase spelling.
    #[tokio::test]
    async fn lease_fences_survive_a_cache_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        let mut cache = NodeCache::new("node-1");
        cache.record_lease_fence(
            "vm-paused",
            LeaseFence {
                volume_id: "vol-1".to_string(),
                epoch: 7,
                action: LeaseFenceAction::Paused,
                at_unix_ms: 1_700_000_000_000,
                authorized_operation_id: None,
                resume_authorized_operation_id: None,
            },
        );
        cache.record_lease_fence(
            "vm-stopped",
            LeaseFence {
                volume_id: "vol-1".to_string(),
                epoch: 7,
                action: LeaseFenceAction::Stopped,
                at_unix_ms: 1_700_000_000_001,
                authorized_operation_id: None,
                resume_authorized_operation_id: None,
            },
        );
        cache.record_lease_fence(
            "vm-unfenced",
            LeaseFence {
                volume_id: "vol-2".to_string(),
                epoch: 3,
                action: LeaseFenceAction::Unfenced,
                at_unix_ms: 1_700_000_000_002,
                authorized_operation_id: None,
                resume_authorized_operation_id: None,
            },
        );
        cache.save(&path).await.unwrap();

        let reloaded = NodeCache::load(&path).await.expect("reload cache");
        assert_eq!(reloaded.lease_fenced_vms.len(), 3);
        let paused = reloaded.lease_fence("vm-paused").expect("vm-paused fence");
        assert_eq!(paused.volume_id, "vol-1");
        assert_eq!(paused.epoch, 7);
        assert_eq!(paused.action, LeaseFenceAction::Paused);
        assert_eq!(paused.action.as_str(), "paused");
        assert_eq!(
            reloaded.lease_fence("vm-stopped").map(|f| f.action),
            Some(LeaseFenceAction::Stopped)
        );
        assert_eq!(
            reloaded.lease_fence("vm-unfenced").map(|f| f.action),
            Some(LeaseFenceAction::Unfenced)
        );
        let persisted = std::fs::read_to_string(&path).unwrap();
        assert!(
            persisted.contains("\"unfenced\""),
            "the fence action is persisted in its documented spelling"
        );
    }

    fn projected_definition(vm_id: &str) -> cellhv_core_types::VmDefinition {
        use cellhv_core_types::{
            BootSpec, ComputeSpec, NetworkAttachmentRef, ObservedPowerState, RequestedPowerState,
            ResourceVersion, StorageAttachmentRef, VmDefinition, VmId,
        };
        VmDefinition {
            balloon: None,
            id: VmId::new(vm_id).unwrap(),

            display_name: None,
            description: None,
            labels: std::collections::BTreeMap::new(),
            name: format!("{vm_id}-guest"),
            boot: BootSpec::new("/kernel").unwrap(),
            compute: ComputeSpec::new(2, 1024).unwrap(),
            storage: vec![StorageAttachmentRef {
                attachment_id: "vol-0".to_string(),
                storage_ref: "vol-0".to_string(),
                read_only: false,
                size_bytes: None,
                seed_from: None,
                backend_class: None,
                nfs_mount_path: None,
                nfs_fsid: None,
                image_type: None,
                migratable: None,
                direct: None,
                locator: None,
                qos: None,
            }],
            networks: vec![NetworkAttachmentRef {
                attachment_id: "nic-0".to_string(),
                network_ref: "net-0".to_string(),
                mac_address: Some("02:00:00:00:00:01".to_string()),
                addressing: None,
                firewall_policy_json: None,
                l2: None,
            }],
            requested_power_state: RequestedPowerState::Running,
            observed_power_state: ObservedPowerState::Unknown,
            resource_version: ResourceVersion::new(3).unwrap(),
            cloud_init_userdata: None,
            hypervisor_tuning: None,
            vsock: None,
            platform: None,
            media: Vec::new(),
            boot_order: Vec::new(),
        }
    }

    fn projected_definition_with_volumes(
        vm_id: &str,
        volume_ids: &[&str],
    ) -> cellhv_core_types::VmDefinition {
        let mut def = projected_definition(vm_id);
        let template = def.storage[0].clone();
        def.storage = volume_ids
            .iter()
            .map(|volume_id| {
                let mut storage = template.clone();
                storage.attachment_id = format!("disk-{volume_id}");
                storage.storage_ref = (*volume_id).to_string();
                storage
            })
            .collect();
        def
    }

    #[test]
    fn projection_projects_observed_power_state_verbatim() {
        let mut cache = NodeCache::new("node-1");
        let mut running = projected_definition("vm-running");
        running.observed_power_state = cellhv_core_types::ObservedPowerState::Running;
        cache.project_vm(
            &running,
            "1700000000000".to_string(),
            "requester".to_string(),
        );
        assert_eq!(
            cache
                .vm_power_state_evidence("vm-running")
                .unwrap()
                .observed_power_state,
            "running"
        );

        // An authoritative Unknown is a legitimate fail-closed observation
        // (for example after an observation refresh fails); direct projection
        // must clear stale Running evidence rather than preserve it.
        let mut unknown = projected_definition("vm-running");
        unknown.observed_power_state = cellhv_core_types::ObservedPowerState::Unknown;
        cache.project_vm_with_generation(
            &unknown,
            "1700000000001".to_string(),
            "requester".to_string(),
            "requester".to_string(),
        );
        assert_eq!(
            cache
                .vm_power_state_evidence("vm-running")
                .unwrap()
                .observed_power_state,
            "unknown"
        );

        running.observed_power_state = cellhv_core_types::ObservedPowerState::Running;
        cache.project_vm_update_with_generation(
            &running,
            "1700000000002".to_string(),
            "requester".to_string(),
            "requester".to_string(),
        );
        assert_eq!(
            cache
                .vm_power_state_evidence("vm-running")
                .unwrap()
                .observed_power_state,
            "running"
        );
        assert!(cache.project_vm_update_with_generation(
            &unknown,
            "1700000000003".to_string(),
            "requester".to_string(),
            "requester".to_string(),
        ));
        assert_eq!(
            cache
                .vm_power_state_evidence("vm-running")
                .unwrap()
                .observed_power_state,
            "unknown"
        );

        // A genuinely unobserved VM still stays Unknown (never inferred from
        // requested state).
        let fresh = projected_definition("vm-fresh-unknown");
        cache.project_vm(&fresh, "1700000000004".to_string(), "requester".to_string());
        let evidence = cache.vm_power_state_evidence("vm-fresh-unknown").unwrap();
        assert_eq!(evidence.desired_power_state, "running");
        assert_eq!(evidence.observed_power_state, "unknown");
    }

    #[test]
    fn project_vm_writes_the_legacy_vm_axis() {
        let mut cache = NodeCache::new("node-1");
        cache.project_vm(
            &projected_definition("vm-a"),
            "1700000000000".to_string(),
            "requester".to_string(),
        );

        let frag = cache.get_fragment("vm", "vm-a").unwrap();
        assert_eq!(frag.kind, "vm");
        assert_eq!(frag.generation, "3");
        assert_eq!(frag.updated_at, "1700000000000");
        assert_eq!(frag.updated_by, "requester");
        assert_eq!(cache.get_generation("vm", "vm-a"), Some(&"3".to_string()));

        let spec_json = std::str::from_utf8(&frag.spec_json).unwrap();
        let spec = crate::spec::VmSpec::from_json(spec_json).unwrap();
        assert_eq!(spec.name, "vm-a-guest");
        assert_eq!(spec.cpus, 2);
        assert_eq!(spec.memory_bytes, 1024);
        assert_eq!(spec.kernel_path, "/kernel");
        assert_eq!(spec.firmware_path, None);
        assert_eq!(spec.desired_state, "Running");
        assert_eq!(spec.cloud_init_userdata, None);
        assert_eq!(spec.hypervisor_overrides, None);
        assert_eq!(spec.disks.len(), 1);
        assert_eq!(spec.disks[0].volume_id, "vol-0");
        assert!(!spec.disks[0].read_only);
        assert_eq!(spec.nics.len(), 1);
        assert_eq!(spec.nics[0].network_id, "net-0");
        assert_eq!(spec.nics[0].mac_address, "02:00:00:00:00:01");
        assert_eq!(
            spec.nics[0].cidr,
            chv_hypervisor_api::resources::DEFAULT_NIC_CIDR
        );
        assert!(spec.validate().is_ok());

        let attachment = cache.vm_attachment_state("vm-a").unwrap();
        assert_eq!(attachment.volume_ids, vec!["vol-0".to_string()]);
        assert_eq!(attachment.nics.len(), 1);
        assert_eq!(attachment.nics[0].nic_id, "nic-0::net-0");
        assert_eq!(attachment.nics[0].network_id, "net-0");
    }

    #[test]
    fn local_image_type_projects_top_level_while_nfs_keeps_format_in_block() {
        use cellhv_core_types::StorageAttachmentRef;
        let mut definition = projected_definition("vm-image-type");
        definition.storage = vec![
            StorageAttachmentRef {
                attachment_id: "vol-local-raw".to_string(),
                storage_ref: "vol-local-raw".to_string(),
                read_only: false,
                size_bytes: Some(4096),
                seed_from: None,
                backend_class: Some("local".to_string()),
                nfs_mount_path: None,
                nfs_fsid: None,
                image_type: Some("raw".to_string()),
                migratable: None,
                direct: None,
                locator: None,
                qos: None,
            },
            StorageAttachmentRef {
                attachment_id: "vol-local-unknown".to_string(),
                storage_ref: "vol-local-unknown".to_string(),
                read_only: false,
                size_bytes: Some(4096),
                seed_from: None,
                backend_class: Some("local".to_string()),
                nfs_mount_path: None,
                nfs_fsid: None,
                image_type: None,
                migratable: None,
                direct: None,
                locator: None,
                qos: None,
            },
            StorageAttachmentRef {
                attachment_id: "vol-nfs-qcow2".to_string(),
                storage_ref: "vol-nfs-qcow2".to_string(),
                read_only: false,
                size_bytes: Some(4096),
                seed_from: None,
                backend_class: Some("nfs".to_string()),
                nfs_mount_path: Some("/mnt/chv-shared".to_string()),
                nfs_fsid: Some("fs-1".to_string()),
                image_type: Some("qcow2".to_string()),
                migratable: Some(false),
                direct: Some(true),
                locator: None,
                qos: None,
            },
        ];
        let mut cache = NodeCache::new("node-1");
        cache.project_vm(
            &definition,
            "1700000000000".to_string(),
            "requester".to_string(),
        );
        let fragment = cache.get_fragment("vm", "vm-image-type").unwrap();
        let spec: serde_json::Value = serde_json::from_slice(&fragment.spec_json).unwrap();
        let disks = spec["disks"].as_array().unwrap();
        assert_eq!(disks[0]["image_type"], "raw");
        assert!(
            disks[1].get("image_type").is_none(),
            "an undeclared local format must stay absent: {}",
            disks[1]
        );
        assert!(
            disks[2].get("image_type").is_none(),
            "NFS carries its format only inside the nfs block: {}",
            disks[2]
        );
        assert_eq!(disks[2]["nfs"]["image_type"], "qcow2");

        // Incremental attach projection preserves the same shape.
        let mut incremental = NodeCache::new("node-1");
        incremental.project_vm(
            &projected_definition("vm-incremental"),
            "1700000000000".to_string(),
            "requester".to_string(),
        );
        let raw_attach = StorageAttachmentRef {
            attachment_id: "vol-attach-raw".to_string(),
            storage_ref: "vol-attach-raw".to_string(),
            read_only: false,
            size_bytes: None,
            seed_from: None,
            backend_class: Some("local".to_string()),
            nfs_mount_path: None,
            nfs_fsid: None,
            image_type: Some("raw".to_string()),
            migratable: None,
            direct: Some(true),
            locator: None,
            qos: None,
        };
        assert!(incremental.project_attach_disk("vm-incremental", &raw_attach));
        let bare_attach = StorageAttachmentRef {
            attachment_id: "vol-attach-bare".to_string(),
            storage_ref: "vol-attach-bare".to_string(),
            image_type: None,
            ..raw_attach
        };
        assert!(incremental.project_attach_disk("vm-incremental", &bare_attach));
        let fragment = incremental.get_fragment("vm", "vm-incremental").unwrap();
        let spec: serde_json::Value = serde_json::from_slice(&fragment.spec_json).unwrap();
        let disks = spec["disks"].as_array().unwrap();
        let raw_disk = disks
            .iter()
            .find(|disk| disk["volume_id"] == "vol-attach-raw")
            .expect("projected raw disk");
        assert_eq!(raw_disk["image_type"], "raw");
        let bare_disk = disks
            .iter()
            .find(|disk| disk["volume_id"] == "vol-attach-bare")
            .expect("projected bare disk");
        assert!(
            bare_disk.get("image_type").is_none(),
            "an absent declaration must never be invented by projection: {bare_disk}"
        );
    }

    #[test]
    fn project_vm_carries_platform_identity_only_when_present() {
        let uuid = "550e8400-e29b-41d4-a716-446655440000";
        let mut definition = projected_definition("vm-platform");
        definition.platform = Some(cellhv_core_types::PlatformIdentity {
            uuid: uuid.to_string(),
            oem_strings: vec!["asset-01".to_string()],
        });
        let mut cache = NodeCache::new("node-1");
        cache.project_vm(
            &definition,
            "1700000000000".to_string(),
            "requester".to_string(),
        );
        let frag = cache.get_fragment("vm", "vm-platform").unwrap();
        let spec_json = std::str::from_utf8(&frag.spec_json).unwrap();
        let spec = crate::spec::VmSpec::from_json(spec_json).unwrap();
        assert_eq!(
            spec.platform,
            Some(cellhv_core_types::PlatformIdentity {
                uuid: uuid.to_string(),
                oem_strings: vec!["asset-01".to_string()],
            })
        );

        // A pre-#1250 definition projects without a platform key so old
        // no-identity specs remain byte-shaped like the legacy cache.
        let mut legacy_cache = NodeCache::new("node-1");
        legacy_cache.project_vm(
            &projected_definition("vm-plain"),
            "1700000000000".to_string(),
            "requester".to_string(),
        );
        let frag = legacy_cache.get_fragment("vm", "vm-plain").unwrap();
        let raw: serde_json::Value = serde_json::from_slice(&frag.spec_json).unwrap();
        assert!(
            raw.get("platform").is_none(),
            "absent platform identity must stay omitted: {raw}"
        );
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        assert_eq!(spec.platform, None);
    }

    #[test]
    fn project_vm_projects_distinct_macs_for_duplicate_network_refs() {
        use cellhv_core_types::NetworkAttachmentRef;
        // Two NICs on one VM sharing a network_ref (neither requesting a MAC)
        // must still get DISTINCT deterministic placeholder MACs — the
        // derivation hashes vm_id + network_ref + attachment_id, so a shared
        // network_ref cannot collapse both NICs onto one MAC.
        let mut def = projected_definition("vm-dup");
        def.networks = vec![
            NetworkAttachmentRef {
                attachment_id: "nic-0".to_string(),
                network_ref: "net-0".to_string(),
                mac_address: None,
                addressing: None,
                firewall_policy_json: None,
                l2: None,
            },
            NetworkAttachmentRef {
                attachment_id: "nic-1".to_string(),
                network_ref: "net-0".to_string(),
                mac_address: None,
                addressing: None,
                firewall_policy_json: None,
                l2: None,
            },
        ];
        let mut cache = NodeCache::new("node-1");
        cache.project_vm(&def, "1700000000000".to_string(), "requester".to_string());
        let frag = cache.get_fragment("vm", "vm-dup").unwrap();
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        assert_eq!(spec.nics.len(), 2);
        let mac0 = &spec.nics[0].mac_address;
        let mac1 = &spec.nics[1].mac_address;
        assert!(mac0.starts_with("02:00:00:") && mac1.starts_with("02:00:00:"));
        assert_ne!(
            mac0, mac1,
            "duplicate network_ref NICs must not share a placeholder MAC"
        );
        assert!(spec.validate().is_ok());
    }

    #[test]
    fn projected_vm_spec_round_trips_through_both_legacy_parsers() {
        use cellhv_core_types::{NicAddressing, StorageAttachmentRef};

        // Fully populated with every Core-modeled field, and with the
        // legacy-convention attachment ids every real definition carries
        // (the adapter and the migration both derive
        // `{vm_id}-{network_id}` / `{volume_id}`); the migration's
        // deterministic-identity check rejects anything else by design.
        let mut def = projected_definition("vm-a");
        def.boot.initial_disk = Some("/var/lib/chv/images/ubuntu.img".to_string());
        def.storage = vec![StorageAttachmentRef {
            attachment_id: "vol-0".to_string(),
            storage_ref: "vol-0".to_string(),
            read_only: false,
            size_bytes: Some(10_737_418_240),
            seed_from: Some("/var/lib/chv/images/ubuntu.img".to_string()),
            backend_class: Some("lvm".to_string()),
            nfs_mount_path: None,
            nfs_fsid: None,
            image_type: None,
            migratable: None,
            direct: None,
            locator: None,
            qos: None,
        }];
        def.networks = vec![cellhv_core_types::NetworkAttachmentRef {
            attachment_id: "vm-a-net-0".to_string(),
            network_ref: "net-0".to_string(),
            mac_address: Some("02:00:00:00:00:01".to_string()),
            addressing: Some(NicAddressing {
                ip_address: "10.200.0.47".to_string(),
                cidr: "10.200.0.0/24".to_string(),
                gateway: "10.200.0.1".to_string(),
            }),
            firewall_policy_json: None,
            l2: None,
        }];
        def.cloud_init_userdata = Some("#cloud-config".to_string());
        let placement_topology = cellhv_core_types::CpuTopology {
            threads_per_core: 2,
            cores_per_die: 2,
            dies_per_package: 1,
            packages: 1,
        };
        def.compute = cellhv_core_types::ComputeSpec::new_with_reservation(
            2,
            1_073_741_824,
            Some(placement_topology),
            Some(cellhv_core_types::CoreScheduling::Off),
            Some(4),
            Some(2_147_483_648),
            Some(cellhv_core_types::MemoryHotplugMethod::Acpi),
        )
        .unwrap();
        def.hypervisor_tuning = Some(cellhv_core_types::HypervisorTuning {
            cpu_nested: Some(true),
            rng_src: Some("/dev/hwrng".to_string()),
            serial_mode: Some("File".to_string()),
            ..Default::default()
        });

        let mut cache = NodeCache::new("node-1");
        cache.project_vm(&def, "1700000000000".to_string(), "requester".to_string());
        // #1054: enrollment writes this node-local path into the cache. The
        // rebuild → re-import reader must accept it even though Core has no
        // representation for the credential itself.
        cache.node_credential_path =
            Some("/var/lib/chv/agent/identity/g1/node-credential.json".to_string());

        // Reader 1: the in-node legacy spec parser (reconcile readers).
        let frag = cache.get_fragment("vm", "vm-a").unwrap();
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        assert_eq!(
            spec.disk_seed_path.as_deref(),
            Some("/var/lib/chv/images/ubuntu.img")
        );
        assert_eq!(spec.disks[0].size_bytes, Some(10_737_418_240));
        // #379 PR 2 (A7 projection): the class projects back onto the
        // legacy axis, so a core-managed node's re-attach loop and the
        // migration importer keep seeing it after a rebuild.
        assert_eq!(spec.disks[0].backend_class.as_deref(), Some("lvm"));
        assert_eq!(spec.nics[0].ip_address, "10.200.0.47");
        assert_eq!(spec.nics[0].cidr, "10.200.0.0/24");
        assert_eq!(spec.nics[0].gateway, "10.200.0.1");
        assert_eq!(spec.cloud_init_userdata.as_deref(), Some("#cloud-config"));
        assert_eq!(spec.topology, Some(Some(placement_topology)));
        assert_eq!(
            spec.core_scheduling,
            Some(Some(cellhv_core_types::CoreScheduling::Off))
        );
        assert_eq!(spec.max_vcpus, Some(4));
        assert_eq!(spec.max_memory_bytes, Some(2_147_483_648));
        assert_eq!(
            spec.memory_hotplug_method,
            Some(cellhv_core_types::MemoryHotplugMethod::Acpi)
        );
        let overrides = spec.hypervisor_overrides.as_ref().unwrap();
        assert_eq!(overrides.cpu_nested, Some(true));
        assert_eq!(overrides.rng_src.as_deref(), Some("/dev/hwrng"));
        assert_eq!(overrides.serial_mode.as_deref(), Some("File"));
        assert!(spec.validate().is_ok());

        // Reader 2: the rebuild → re-import path (deny_unknown_fields over
        // the full cache document, not just the fragment).
        let bytes = serde_json::to_vec(&cache).unwrap();
        let plan = cellhv_nodecache_migration::plan(&bytes).unwrap();
        let definition = &plan.definitions()[0];
        assert_eq!(
            definition.boot.initial_disk.as_deref(),
            Some("/var/lib/chv/images/ubuntu.img")
        );
        assert_eq!(definition.storage[0].size_bytes, Some(10_737_418_240));
        assert_eq!(
            definition.storage[0].seed_from.as_deref(),
            Some("/var/lib/chv/images/ubuntu.img")
        );
        assert_eq!(
            definition.storage[0].backend_class.as_deref(),
            Some("lvm"),
            "the class must survive the rebuild → re-import round trip"
        );
        let addressing = definition.networks[0].addressing.as_ref().unwrap();
        assert_eq!(addressing.ip_address, "10.200.0.47");
        assert_eq!(addressing.cidr, "10.200.0.0/24");
        assert_eq!(addressing.gateway, "10.200.0.1");
        assert_eq!(
            definition.cloud_init_userdata.as_deref(),
            Some("#cloud-config")
        );
        assert_eq!(definition.compute.topology, Some(placement_topology));
        assert_eq!(
            definition.compute.core_scheduling,
            Some(cellhv_core_types::CoreScheduling::Off)
        );
        assert_eq!(definition.compute.max_vcpus, Some(4));
        assert_eq!(definition.compute.max_memory_bytes, Some(2_147_483_648));
        assert_eq!(
            definition.compute.memory_hotplug_method,
            Some(cellhv_core_types::MemoryHotplugMethod::Acpi)
        );
        let tuning = definition.hypervisor_tuning.as_ref().unwrap();
        assert_eq!(tuning.cpu_nested, Some(true));
        assert_eq!(tuning.rng_src.as_deref(), Some("/dev/hwrng"));
        assert_eq!(tuning.serial_mode.as_deref(), Some("File"));
    }

    #[test]
    fn project_vm_maps_power_state_and_defaults_unmodeled_fields() {
        use cellhv_core_types::{NetworkAttachmentRef, RequestedPowerState};
        let mut def = projected_definition("vm-stop");
        def.requested_power_state = RequestedPowerState::Stopped;
        def.networks = vec![NetworkAttachmentRef {
            attachment_id: "nic-1".to_string(),
            network_ref: "net-1".to_string(),
            mac_address: None,
            addressing: None,
            firewall_policy_json: None,
            l2: None,
        }];
        let mut cache = NodeCache::new("node-1");
        cache.project_vm(&def, "core-rebuild".to_string(), "core".to_string());

        let frag = cache.get_fragment("vm", "vm-stop").unwrap();
        let projected: serde_json::Value =
            serde_json::from_slice(&frag.spec_json).expect("projection JSON");
        assert!(
            projected.get("topology").is_none() && projected.get("core_scheduling").is_none(),
            "absent placement must stay omitted from projected legacy specs"
        );
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        assert_eq!(spec.desired_state, "Stopped");
        // Core M1 does not model per-NIC addressing or a MAC; the projection
        // mirrors the single effector's residual (empty addressing, default
        // CIDR) rather than inventing values.
        assert_eq!(spec.nics.len(), 1);
        assert_eq!(spec.nics[0].network_id, "net-1");
        // A Core def with no requested MAC must still produce a valid legacy
        // VmSpec: the projection emits a deterministic locally-administered MAC
        // instead of an empty string (which `VmSpec::validate` rejects).
        let mac = &spec.nics[0].mac_address;
        assert!(
            !mac.is_empty(),
            "projected MAC must be non-empty, got {mac:?}"
        );
        assert!(mac.starts_with("02:00:00:"), "projected MAC: {mac}");
        assert_eq!(mac.len(), "02:00:00:00:00:00".len());
        assert!(spec.validate().is_ok());
        assert_eq!(spec.nics[0].ip_address, "");
        assert_eq!(spec.nics[0].tap_name, "");
        assert_eq!(spec.nics[0].gateway, "");
    }

    #[test]
    fn project_vm_maps_paused_power_state_and_migration_round_trips_it() {
        use cellhv_core_types::RequestedPowerState;
        let mut def = projected_definition("vm-paused");
        def.requested_power_state = RequestedPowerState::Paused;
        // The migration validates every modeled attachment field; this test
        // is about the requested power state, so keep the network axis empty.
        def.networks.clear();
        let mut cache = NodeCache::new("node-1");
        cache.project_vm(&def, "1700000000000".to_string(), "requester".to_string());

        let frag = cache.get_fragment("vm", "vm-paused").unwrap();
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        assert_eq!(spec.desired_state, "Paused");
        assert!(spec.validate().is_ok());

        let bytes = serde_json::to_vec(&cache).unwrap();
        let plan = cellhv_nodecache_migration::plan(&bytes).unwrap();
        assert_eq!(
            plan.definitions()[0].requested_power_state,
            RequestedPowerState::Paused
        );
    }

    #[test]
    fn vm_generations_use_the_cp_authority_and_survive_rebuild() {
        let mut cache = NodeCache::new("node-1");
        // A legacy Core lifecycle carries the control-plane generation, which
        // is unrelated to (and much larger than) `resource_version` (#860).
        cache.project_vm_with_generation(
            &projected_definition("vm-a"),
            "1760000000000".to_string(),
            "t".to_string(),
            "cp".to_string(),
        );
        assert_eq!(
            cache.get_generation("vm", "vm-a"),
            Some(&"1760000000000".to_string())
        );
        assert_eq!(
            cache.get_fragment("vm", "vm-a").unwrap().generation,
            "1760000000000"
        );
        // The raw disk's create generation is frozen at attach time (#876)
        // so later VM power ops cannot move the volume report away from its
        // volume desired generation.
        assert_eq!(
            cache
                .vm_attachment_state("vm-a")
                .unwrap()
                .volume_generations
                .get("vol-0"),
            Some(&"1760000000000".to_string())
        );

        cache.observe_vm_generation("vm-a", "1760000000001");
        assert_eq!(
            cache
                .vm_attachment_state("vm-a")
                .unwrap()
                .volume_generations
                .get("vol-0"),
            Some(&"1760000000000".to_string()),
            "a VM power op must not rewrite the volume's attach generation"
        );

        // A restart rebuild must not regress the observed VM generation to
        // the Core counter, and must retain the volume generation.
        cache.rebuild_from_core(&[projected_definition("vm-a")]);
        assert_eq!(
            cache.get_generation("vm", "vm-a"),
            Some(&"1760000000001".to_string())
        );
        assert_eq!(
            cache.get_fragment("vm", "vm-a").unwrap().generation,
            "1760000000001"
        );
        assert_eq!(
            cache
                .vm_attachment_state("vm-a")
                .unwrap()
                .volume_generations
                .get("vol-0"),
            Some(&"1760000000000".to_string())
        );
    }

    #[test]
    fn rebuild_from_core_replaces_only_the_vm_axis() {
        let mut cache = NodeCache::new("node-1");
        // Pre-existing VM axis state the rebuild must discard...
        cache.project_vm(
            &projected_definition("vm-stale"),
            "old".to_string(),
            "legacy".to_string(),
        );
        // ...and volume/network axis state the rebuild must preserve.
        cache.store_fragment(
            "volume",
            "vol-keep",
            DesiredStateFragment {
                id: "vol-keep".to_string(),
                kind: "volume".to_string(),
                generation: "1".to_string(),
                spec_json: vec![],
                policy_json: vec![],
                updated_at: "keep".to_string(),
                updated_by: "cp".to_string(),
            },
        );
        cache.observe_generation("volume", "vol-keep", "1");
        cache.store_fragment(
            "network",
            "net-keep",
            axis_fragment("network", "net-keep", "2"),
        );

        let fresh = vec![projected_definition("vm-new")];
        cache.rebuild_from_core(&fresh);

        assert!(cache.get_fragment("vm", "vm-stale").is_none());
        assert!(cache.vm_attachment_state("vm-stale").is_none());
        assert!(cache.get_generation("vm", "vm-stale").is_none());
        let projected = cache.get_fragment("vm", "vm-new").unwrap();
        assert_eq!(projected.updated_by, "core");
        assert_eq!(projected.updated_at, "core-rebuild");
        assert_eq!(cache.get_generation("vm", "vm-new"), Some(&"3".to_string()));
        // Volume/network axes untouched.
        assert!(cache.get_fragment("volume", "vol-keep").is_some());
        assert_eq!(
            cache.get_generation("volume", "vol-keep"),
            Some(&"1".to_string())
        );
        assert_eq!(
            cache.get_generation("network", "net-keep"),
            Some(&"2".to_string())
        );
    }

    #[test]
    fn rebuild_from_core_does_not_invent_attach_generations() {
        // #876 review: a pre-fix cache has an attachment but no per-disk
        // generation. Core's `resource_version` (or the VM's current
        // generation after a power op) is NOT that generation: freezing it
        // would persist a plausible-but-wrong value through the monotonic CP
        // upsert and hide the real drift permanently.
        let mut cache = NodeCache::new("node-1");
        cache.observe_vm_attachment("vm-a", &["vol-0".to_string()], &[]);
        cache.observe_generation("vm", "vm-a", "42");
        cache.observe_generation("vm", "vm-a", "43"); // a later power op

        cache.rebuild_from_core(&[projected_definition("vm-a")]);

        let state = cache.vm_attachment_state("vm-a").expect("attachment");
        assert!(
            state.volume_generations.is_empty(),
            "an unknown attach generation must stay unknown after a rebuild"
        );
        let reports = crate::telemetry::volume_states_for_tick(
            &cache.volume_handles,
            &cache.volume_generations,
            &cache.vm_attachments,
        );
        assert_eq!(
            reports.get("vol-0").map(|s| s.observed_generation.as_str()),
            Some(""),
            "the tick must report no generation (visible drift), never the VM's"
        );
    }

    #[test]
    fn rebuild_from_core_preserves_a_known_per_disk_attach_generation() {
        let mut cache = NodeCache::new("node-1");
        cache.observe_vm_attachment_with_generation("vm-a", &["vol-0".to_string()], &[], "41");
        cache.observe_generation("vm", "vm-a", "43");

        cache.rebuild_from_core(&[projected_definition("vm-a")]);

        let state = cache.vm_attachment_state("vm-a").expect("attachment");
        assert_eq!(
            state.volume_generations.get("vol-0"),
            Some(&"41".to_string()),
            "the real attach generation must survive a restart, not the VM's current one"
        );
    }

    #[test]
    fn rebuild_from_core_uses_durable_generation_after_cache_loss() {
        let mut cache = NodeCache::new("node-1");
        let mut def = projected_definition("vm-migrated-cache-loss");
        // Core's small per-VM CAS counter is far below the converged CP
        // migration generation and must not regress destination telemetry.
        def.resource_version = cellhv_core_types::ResourceVersion::new(2).unwrap();
        let durable = BTreeMap::from([("vm-migrated-cache-loss".to_string(), 9000_u64)]);
        cache.rebuild_from_core_with_generations(&[def], &durable);

        assert_eq!(
            cache.get_generation("vm", "vm-migrated-cache-loss"),
            Some(&"9000".to_string())
        );
        let fragment = cache
            .get_fragment("vm", "vm-migrated-cache-loss")
            .expect("rebuilt fragment");
        assert_eq!(fragment.generation, "9000");
        let attachments = cache
            .vm_attachment_state("vm-migrated-cache-loss")
            .expect("rebuilt attachment");
        assert_eq!(
            attachments.volume_generations.get("vol-0"),
            Some(&"9000".to_string()),
            "cache-loss rebuild falls back to the durable journal generation, not resource_version 2"
        );
        let volume_telemetry = crate::telemetry::volume_states_for_tick_from_cache(&cache);
        assert_eq!(
            volume_telemetry
                .get("vol-0")
                .map(|state| state.observed_generation.as_str()),
            Some("9000")
        );
        cache.validate_projection_invariants().unwrap();
    }

    #[test]
    fn rebuild_from_core_preserves_persisted_converged_migration_generation_and_attachments() {
        let mut cache = NodeCache::new("node-1");
        let mut def = projected_definition("vm-migrated-persisted");
        def.resource_version = cellhv_core_types::ResourceVersion::new(2).unwrap();
        cache.project_vm_with_generation(
            &def,
            "9000".to_string(),
            "cp".to_string(),
            "core".to_string(),
        );
        let durable = BTreeMap::from([("vm-migrated-persisted".to_string(), 9000_u64)]);
        cache.rebuild_from_core_with_generations(&[def], &durable);

        assert_eq!(
            cache.get_generation("vm", "vm-migrated-persisted"),
            Some(&"9000".to_string())
        );
        let fragment = cache
            .get_fragment("vm", "vm-migrated-persisted")
            .expect("rebuilt fragment");
        assert_eq!(fragment.generation, "9000");
        let attachments = cache
            .vm_attachment_state("vm-migrated-persisted")
            .expect("rebuilt attachment");
        assert_eq!(
            attachments.volume_generations.get("vol-0"),
            Some(&"9000".to_string()),
            "a persisted converged attachment generation must survive restart"
        );
        let volume_telemetry = crate::telemetry::volume_states_for_tick_from_cache(&cache);
        assert_eq!(
            volume_telemetry
                .get("vol-0")
                .map(|state| state.observed_generation.as_str()),
            Some("9000")
        );
        cache.validate_projection_invariants().unwrap();
    }

    #[test]
    fn forget_vm_projection_clears_projection_but_preserves_safety_markers() {
        let mut cache = NodeCache::new("node-1");
        populate_vm_axis(&mut cache, "vm-migrated", "9000");
        // Give the volume a handle so the telemetry change is observable.
        cache.store_fragment(
            "volume",
            "vol-vm-migrated",
            axis_fragment("volume", "vol-vm-migrated", "9000"),
        );
        cache
            .volume_handles
            .insert("vol-vm-migrated".to_string(), "handle".to_string());
        cache.forget_vm_projection("vm-migrated");

        assert!(!cache.vm_generations.contains_key("vm-migrated"));
        assert!(!cache.vm_fragments.contains_key("vm-migrated"));
        assert!(!cache.vm_attachments.contains_key("vm-migrated"));
        assert!(!cache.vm_power_states.contains_key("vm-migrated"));
        assert!(
            cache.migration_intents.contains_key("vm-migrated"),
            "migration intent must survive source forget"
        );
        assert!(
            cache.lease_fenced_vms.contains_key("vm-migrated"),
            "lease fence must survive source forget"
        );
        assert!(
            cache
                .pre_existing_volume_generations
                .contains_key("vm-migrated"),
            "pre-existing volume safety markers must survive source forget"
        );
        assert_eq!(
            cache.vm_associated_volumes("vm-migrated"),
            vec!["vol-vm-migrated".to_string()],
            "the exact source reminder keeps the volume visible to compatibility telemetry"
        );
        assert!(
            !cache.vm_volume_associations.contains_key("vm-migrated"),
            "source forget removes current membership from the association map"
        );
        assert_eq!(
            cache.source_migration_volume_reminders.get("vm-migrated"),
            Some(&BTreeSet::from(["vol-vm-migrated".to_string()])),
            "source forget retains only the explicit retirement reminder"
        );
        let reports = crate::telemetry::volume_states_for_tick_from_cache(&cache);
        assert_eq!(
            reports
                .get("vol-vm-migrated")
                .map(|state| (state.runtime_status, state.attached_vm_id.as_deref())),
            Some(("Available", None)),
            "source forget stops reporting the attachment while preserving the volume itself"
        );
        cache.validate_projection_invariants().unwrap();
    }

    #[tokio::test]
    async fn durable_vm_volume_associations_survive_forget_persist_and_scrub() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        let mut cache = NodeCache::new("node-1");
        cache.observe_vm_attachment("vm-1", &["vol-1".to_string()], &[]);
        cache.forget_vm_projection("vm-1");
        assert_eq!(
            cache.vm_associated_volumes("vm-1"),
            vec!["vol-1".to_string()],
            "forgetting the projection keeps the durable association"
        );
        cache.save(&path).await.expect("save cache");
        let mut reloaded = NodeCache::load(&path).await.expect("load cache");
        assert_eq!(
            reloaded.vm_associated_volumes("vm-1"),
            vec!["vol-1".to_string()],
            "the association survives a restart"
        );
        assert_eq!(
            reloaded.source_migration_volume_reminders.get("vm-1"),
            Some(&BTreeSet::from(["vol-1".to_string()])),
            "the explicit source reminder survives a restart"
        );
        assert!(
            !reloaded.vm_volume_associations.contains_key("vm-1"),
            "forgetting the projection removes current membership"
        );
        reloaded.forget_volume("vol-1");
        assert!(
            reloaded.vm_associated_volumes("vm-1").is_empty(),
            "destroying the backing volume scrubs its stale association"
        );
        assert!(!reloaded
            .source_migration_volume_reminders
            .contains_key("vm-1"));
    }

    #[test]
    fn source_round_trip_with_changed_disks_replaces_membership_and_reminder() {
        let mut cache = NodeCache::new("node-1");
        let old = projected_definition_with_volumes("vm-a", &["vol-old"]);
        cache.project_vm_with_generation(&old, "5".to_string(), "t".to_string(), "cp".to_string());
        assert_eq!(
            cache.vm_volume_associations.get("vm-a"),
            Some(&BTreeSet::from(["vol-old".to_string()]))
        );

        cache.forget_vm_projection("vm-a");
        assert!(
            !cache.vm_volume_associations.contains_key("vm-a"),
            "source forget removes current membership"
        );
        assert_eq!(
            cache.source_migration_volume_reminders.get("vm-a"),
            Some(&BTreeSet::from(["vol-old".to_string()])),
            "source forget retains an explicit reminder of the exact source disks"
        );
        assert_eq!(cache.vm_gate_volumes("vm-a"), vec!["vol-old".to_string()]);
        assert_eq!(
            cache.vm_source_handoff_volumes("vm-a"),
            vec!["vol-old".to_string()]
        );

        // A repeated source forget with no projection left must not lose the
        // reminder captured by the first true source forget.
        cache.forget_vm_projection("vm-a");
        assert_eq!(
            cache.source_migration_volume_reminders.get("vm-a"),
            Some(&BTreeSet::from(["vol-old".to_string()]))
        );

        // The VM returns to this node as a destination with a changed disk
        // set. The authoritative full projection replaces both current
        // membership and the old source reminder.
        let new = projected_definition_with_volumes("vm-a", &["vol-new"]);
        assert!(cache.project_vm_with_generation(
            &new,
            "9".to_string(),
            "t2".to_string(),
            "cp".to_string(),
        ));
        assert_eq!(
            cache.vm_volume_associations.get("vm-a"),
            Some(&BTreeSet::from(["vol-new".to_string()]))
        );
        assert!(!cache.source_migration_volume_reminders.contains_key("vm-a"));
        assert_eq!(
            cache.vm_attachment_state("vm-a").unwrap().volume_ids,
            vec!["vol-new".to_string()]
        );
        assert_eq!(cache.vm_gate_volumes("vm-a"), vec!["vol-new".to_string()]);
        assert_eq!(
            cache.vm_source_handoff_volumes("vm-a"),
            vec!["vol-new".to_string()]
        );
        assert_eq!(
            cache.vm_associated_volumes("vm-a"),
            vec!["vol-new".to_string()],
            "the old historical volume is no longer associated with the VM"
        );

        // A subsequent source migration remembers only the new disk set.
        cache.forget_vm_projection("vm-a");
        assert_eq!(
            cache.source_migration_volume_reminders.get("vm-a"),
            Some(&BTreeSet::from(["vol-new".to_string()]))
        );
    }

    #[test]
    fn stale_association_and_reminder_for_reassigned_volume_do_not_claim_other_vm() {
        let mut cache = NodeCache::new("node-1");
        cache.observe_vm_attachment("vm-new", &["vol-1".to_string()], &[]);
        // Simulate a pre-fix persisted cache with monotonic historical
        // membership/reminder left on a different VM id.
        let stale = BTreeSet::from(["vol-1".to_string()]);
        cache
            .vm_volume_associations
            .insert("vm-old".to_string(), stale.clone());
        cache
            .source_migration_volume_reminders
            .insert("vm-old".to_string(), stale);
        assert!(
            cache.vm_gate_volumes("vm-old").is_empty(),
            "a stale association for a volume live-owned by another VM cannot gate the old VM"
        );
        assert!(
            cache.vm_source_handoff_volumes("vm-old").is_empty(),
            "source retirement cannot mark a volume live-owned by another VM"
        );
        assert_eq!(cache.vm_gate_volumes("vm-new"), vec!["vol-1".to_string()]);
        assert_eq!(
            cache.vm_source_handoff_volumes("vm-new"),
            vec!["vol-1".to_string()]
        );
        assert_eq!(
            cache.vm_associated_volumes("vm-old"),
            vec!["vol-1".to_string()],
            "compatibility telemetry still exposes historical association"
        );

        // A fresh authoritative projection/observation of the volume for
        // another VM scrubs the stale membership and reminder directly.
        let reassigned = projected_definition_with_volumes("vm-other", &["vol-1"]);
        cache.project_vm_with_generation(
            &reassigned,
            "7".to_string(),
            "t".to_string(),
            "cp".to_string(),
        );
        assert!(!cache
            .source_migration_volume_reminders
            .contains_key("vm-old"));
        assert!(!cache.vm_volume_associations.contains_key("vm-old"));
    }

    #[test]
    fn delete_and_rebuild_prune_associations_and_only_authority_omitted_reminders() {
        let mut cache = NodeCache::new("node-1");
        let deleted = projected_definition_with_volumes("vm-delete", &["vol-d"]);
        cache.project_vm_with_generation(
            &deleted,
            "5".to_string(),
            "t".to_string(),
            "cp".to_string(),
        );
        cache.forget_vm_projection("vm-delete");
        assert!(cache
            .source_migration_volume_reminders
            .contains_key("vm-delete"));
        cache.remove_vm_state("vm-delete");
        assert!(
            !cache.vm_volume_associations.contains_key("vm-delete")
                && !cache
                    .source_migration_volume_reminders
                    .contains_key("vm-delete"),
            "actual VM delete clears current membership and source reminder"
        );

        // Recreating the same VM id starts from the new authoritative disks
        // and is not refused by the deleted VM's old history.
        let recreated = projected_definition_with_volumes("vm-delete", &["vol-r"]);
        assert!(cache.project_vm_with_generation(
            &recreated,
            "1".to_string(),
            "t2".to_string(),
            "cp".to_string(),
        ));
        assert_eq!(
            cache.vm_gate_volumes("vm-delete"),
            vec!["vol-r".to_string()]
        );
        assert!(!cache
            .source_migration_volume_reminders
            .contains_key("vm-delete"));

        let gone = projected_definition_with_volumes("vm-gone", &["vol-g"]);
        cache.project_vm_with_generation(&gone, "3".to_string(), "t".to_string(), "cp".to_string());
        let source = projected_definition_with_volumes("vm-source", &["vol-s"]);
        cache.project_vm_with_generation(
            &source,
            "3".to_string(),
            "t".to_string(),
            "cp".to_string(),
        );
        cache.forget_vm_projection("vm-source");
        let keep_old = projected_definition_with_volumes("vm-keep", &["vol-k-old"]);
        cache.project_vm_with_generation(
            &keep_old,
            "3".to_string(),
            "t".to_string(),
            "cp".to_string(),
        );
        let keep_new = projected_definition_with_volumes("vm-keep", &["vol-k-new"]);
        let authority = vec![source.clone(), keep_new.clone()];
        cache.rebuild_from_core_with_generations_and_authority(
            std::slice::from_ref(&keep_new),
            &BTreeMap::new(),
            &authority,
        );
        assert!(!cache.vm_volume_associations.contains_key("vm-gone"));
        assert_eq!(
            cache.vm_volume_associations.get("vm-keep"),
            Some(&BTreeSet::from(["vol-k-new".to_string()]))
        );
        assert_eq!(
            cache.source_migration_volume_reminders.get("vm-source"),
            Some(&BTreeSet::from(["vol-s".to_string()])),
            "an authority-known completed source omitted from projection keeps its reminder"
        );
        assert!(!cache.vm_volume_associations.contains_key("vm-source"));

        // Once the VM is no longer authority-known either, the reminder is
        // pruned as deleted state.
        cache.rebuild_from_core_with_generations_and_authority(
            std::slice::from_ref(&keep_new),
            &BTreeMap::new(),
            std::slice::from_ref(&keep_new),
        );
        assert!(!cache
            .source_migration_volume_reminders
            .contains_key("vm-source"));
    }

    #[test]
    fn rebuild_captures_omitted_source_projection_into_reminder_before_clear() {
        let mut cache = NodeCache::new("node-1");
        let source = projected_definition_with_volumes("vm-source", &["vol-source", "vol-owned"]);
        cache.project_vm_with_generation(
            &source,
            "5".to_string(),
            "t".to_string(),
            "cp".to_string(),
        );
        let owner = projected_definition_with_volumes("vm-owner", &["vol-owned"]);
        cache.project_vm_with_generation(
            &owner,
            "4".to_string(),
            "t".to_string(),
            "cp".to_string(),
        );
        assert!(
            !cache
                .source_migration_volume_reminders
                .contains_key("vm-source"),
            "the crash window leaves projection evidence but no reminder yet"
        );

        let authority = vec![source.clone(), owner.clone()];
        cache.rebuild_from_core_with_generations_and_authority(
            std::slice::from_ref(&owner),
            &BTreeMap::new(),
            &authority,
        );

        assert_eq!(
            cache.source_migration_volume_reminders.get("vm-source"),
            Some(&BTreeSet::from(["vol-source".to_string()])),
            "rebuild snapshots the omitted source's exact disks before clearing the VM axis and excludes another VM's live volume"
        );
        assert!(cache.vm_attachment_state("vm-source").is_none());
        assert!(!cache.vm_volume_associations.contains_key("vm-source"));
        assert_eq!(
            cache.vm_gate_volumes("vm-source"),
            vec!["vol-source".to_string()]
        );
        assert_eq!(
            cache.vm_source_handoff_volumes("vm-source"),
            vec!["vol-source".to_string()]
        );
        assert_eq!(
            cache.vm_volume_associations.get("vm-owner"),
            Some(&BTreeSet::from(["vol-owned".to_string()]))
        );
    }

    #[test]
    fn first_attach_generation_does_not_backfill_a_pre_existing_disk() {
        // #876 review: a pre-fix cache attached the disk but recorded no
        // generation. A power op then advanced the VM's current intent to
        // 43. Reconcile create re-opens the same disk and must not freeze 43
        // as its attach generation: the volume's desired row is still at 1,
        // and the monotonic CP upsert would turn 43 into permanent false
        // drift. The unknown generation must stay empty (visible drift).
        let mut cache = NodeCache::new("node-1");
        cache.observe_vm_attachment("vm-a", &["vol-0".to_string()], &[]);
        cache.observe_vm_generation("vm-a", "43");

        cache.observe_vm_attachment_first_attach_generation(
            "vm-a",
            &["vol-0".to_string()],
            &[],
            "43",
        );

        let state = cache.vm_attachment_state("vm-a").expect("attachment");
        assert!(
            state.volume_generations.is_empty(),
            "a pre-existing disk without a known generation must not adopt the VM's current one"
        );
        let reports = crate::telemetry::volume_states_for_tick(
            &cache.volume_handles,
            &cache.volume_generations,
            &cache.vm_attachments,
        );
        assert_eq!(
            reports.get("vol-0").map(|s| s.observed_generation.as_str()),
            Some(""),
            "the tick must report empty (visible drift), never the power-op generation"
        );
    }

    #[test]
    fn first_attach_generation_freezes_only_genuinely_new_disks() {
        let mut cache = NodeCache::new("node-1");
        cache.observe_vm_attachment("vm-a", &["vol-old".to_string()], &[]);

        cache.observe_vm_attachment_first_attach_generation(
            "vm-a",
            &["vol-old".to_string(), "vol-new".to_string()],
            &[],
            "7",
        );

        let state = cache.vm_attachment_state("vm-a").expect("attachment");
        assert_eq!(
            state.volume_generations.get("vol-old"),
            None,
            "the already-attached disk keeps its unknown generation"
        );
        assert_eq!(
            state.volume_generations.get("vol-new"),
            Some(&"7".to_string()),
            "a disk attached for the first time in this call freezes the intent generation"
        );
    }

    #[test]
    fn generation_writes_do_not_regress_under_out_of_order_completion() {
        // #876 review: the orchestrator dispatches accepted operations for
        // one resource concurrently, so generation 9 can complete before
        // generation 8. The older completion must not move either axis back.
        let mut cache = NodeCache::new("node-1");
        let fragment = DesiredStateFragment {
            id: "vm-a".to_string(),
            kind: "vm".to_string(),
            generation: "9".to_string(),
            spec_json: b"{}".to_vec(),
            policy_json: vec![],
            updated_at: "2024-01-01T00:00:00Z".to_string(),
            updated_by: "cp".to_string(),
        };
        cache.store_fragment("vm", "vm-a", fragment);

        cache.observe_vm_generation("vm-a", "9");
        cache.observe_vm_generation("vm-a", "8");
        cache.observe_generation("vm", "vm-a", "8");
        assert_eq!(
            cache.get_generation("vm", "vm-a"),
            Some(&"9".to_string()),
            "an older VM completion must not regress the map"
        );
        assert_eq!(
            cache.get_fragment("vm", "vm-a").unwrap().generation,
            "9",
            "the projected fragment telemetry reads must not regress either"
        );

        cache.store_fragment("volume", "vol-a", axis_fragment("volume", "vol-a", "9"));
        cache.observe_generation("volume", "vol-a", "9");
        cache.observe_generation("volume", "vol-a", "8");
        assert_eq!(
            cache.get_generation("volume", "vol-a"),
            Some(&"9".to_string()),
            "an older volume completion must not regress the map"
        );
        assert_eq!(
            cache.get_fragment("volume", "vol-a").unwrap().generation,
            "9",
            "the paired volume fragment must not regress either"
        );

        // Equal still refreshes and a newer generation still advances.
        cache.observe_generation("volume", "vol-a", "9");
        cache.observe_generation("volume", "vol-a", "10");
        assert_eq!(
            cache.get_generation("volume", "vol-a"),
            Some(&"10".to_string())
        );
        assert_eq!(
            cache.get_fragment("volume", "vol-a").unwrap().generation,
            "10",
            "the paired volume fragment advances with the map"
        );
    }

    #[test]
    fn unadopted_cache_vm_ids_empty_when_projection_mirrors_authority() {
        // The designed steady state: every VM the cache references is known
        // to the authority, so the startup rebuild may proceed.
        let mut cache = NodeCache::new("node-1");
        cache.project_vm(
            &projected_definition("vm-a"),
            "3".to_string(),
            "controller".to_string(),
        );
        cache.project_vm(
            &projected_definition("vm-b"),
            "1".to_string(),
            "controller".to_string(),
        );
        let authority = vec![projected_definition("vm-a"), projected_definition("vm-b")];
        assert!(cache.unadopted_cache_vm_ids(&authority).is_empty());
    }

    #[test]
    fn unadopted_cache_vm_ids_flags_cache_beside_partial_authority() {
        // A restored legacy cache (or a projection from a crashed save) can
        // reference VMs the authority does not know: those ids are exactly
        // what a rebuild would destroy, so the guard must flag them.
        let mut cache = NodeCache::new("node-1");
        cache.project_vm(
            &projected_definition("vm-a"),
            "3".to_string(),
            "controller".to_string(),
        );
        cache.project_vm(
            &projected_definition("vm-precious"),
            "1".to_string(),
            "controller".to_string(),
        );
        let authority = vec![projected_definition("vm-a")];
        assert_eq!(
            cache.unadopted_cache_vm_ids(&authority),
            vec!["vm-precious".to_string()]
        );
    }

    #[test]
    fn unadopted_cache_vm_ids_empty_for_authority_vms_missing_from_cache() {
        // The inverse direction is NOT divergence: authority VMs absent from
        // the cache are simply projected in by the rebuild.
        let mut cache = NodeCache::new("node-1");
        cache.project_vm(
            &projected_definition("vm-a"),
            "3".to_string(),
            "controller".to_string(),
        );
        let authority = vec![
            projected_definition("vm-a"),
            projected_definition("vm-authority-only"),
        ];
        assert!(cache.unadopted_cache_vm_ids(&authority).is_empty());
    }

    #[test]
    fn interrupted_atomic_replace_preserves_last_good_cache() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        let original = serde_json::to_vec_pretty(&NodeCache::new("node-original")).unwrap();
        atomic_replace_cache_inner(&path, &original, || Ok(true), || Ok(())).unwrap();

        let replacement = serde_json::to_vec_pretty(&NodeCache::new("node-replacement")).unwrap();
        let error = atomic_replace_cache_inner(
            &path,
            &replacement,
            || Err(io::Error::other("injected failure before rename")),
            || Ok(()),
        )
        .unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn cancelled_older_save_cannot_overwrite_newer_snapshot() {
        use std::sync::mpsc;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let entered_tx = Arc::new(Mutex::new(Some(entered_tx)));
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let hook: SaveHook = Arc::new(move || {
            entered_tx
                .lock()
                .map_err(|_| io::Error::other("test entered lock poisoned"))?
                .take()
                .ok_or_else(|| io::Error::other("test hook entered more than once"))?
                .send(())
                .map_err(|_| io::Error::other("test entered receiver dropped"))?;
            release_rx
                .lock()
                .map_err(|_| io::Error::other("test release lock poisoned"))?
                .recv()
                .map_err(|_| io::Error::other("test release sender dropped"))?;
            Ok(())
        });

        let old_path = path.clone();
        let old = tokio::spawn(async move {
            NodeCache::new("node-old")
                .save_ordered(&old_path, Some(hook))
                .await
        });
        entered_rx.await.unwrap();
        old.abort();

        let new_path = path.clone();
        let new = tokio::spawn(async move { NodeCache::new("node-new").save(&new_path).await });
        let order = save_order(&path).unwrap();
        for _ in 0..100 {
            if order.lock().unwrap().next >= 2 {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(order.lock().unwrap().next, 2);
        release_tx.send(()).unwrap();
        new.await.unwrap().unwrap();

        assert_eq!(NodeCache::load(&path).await.unwrap().node_id, "node-new");
        assert!(fs::read_dir(dir.path()).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")));
    }

    #[tokio::test]
    async fn newer_reservation_without_a_job_does_not_suppress_older_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let entered_tx = Arc::new(Mutex::new(Some(entered_tx)));
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let hook: SaveHook = Arc::new(move || {
            entered_tx
                .lock()
                .map_err(|_| io::Error::other("test entered lock poisoned"))?
                .take()
                .ok_or_else(|| io::Error::other("test hook entered more than once"))?
                .send(())
                .map_err(|_| io::Error::other("test entered receiver dropped"))?;
            release_rx
                .lock()
                .map_err(|_| io::Error::other("test release lock poisoned"))?
                .recv()
                .map_err(|_| io::Error::other("test release sender dropped"))?;
            Ok(())
        });

        let old_path = path.clone();
        let old = tokio::spawn(async move {
            NodeCache::new("node-old")
                .save_ordered(&old_path, Some(hook))
                .await
        });
        entered_rx.await.unwrap();

        let (_, reserved_but_never_started) = reserve_save(&path).unwrap();
        assert_eq!(reserved_but_never_started, 2);
        release_tx.send(()).unwrap();
        old.await.unwrap().unwrap();

        assert_eq!(NodeCache::load(&path).await.unwrap().node_id, "node-old");
        assert_eq!(save_order(&path).unwrap().lock().unwrap().last_committed, 1);
    }

    #[tokio::test]
    async fn cache_save_rejects_symlink_destination_without_touching_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.json");
        let path = dir.path().join("cache.json");
        fs::write(&target, b"last-good").unwrap();
        symlink(&target, &path).unwrap();

        let result = NodeCache::new("node-1").save(&path).await;

        assert!(matches!(result, Err(ChvError::Io { .. })));
        assert_eq!(fs::read(&target).unwrap(), b"last-good");
        assert!(fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[tokio::test]
    async fn cache_save_rejects_unsafe_mode_and_hardlinked_destination() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        fs::write(&path, b"last-good").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();

        assert!(matches!(
            NodeCache::new("node-1").save(&path).await,
            Err(ChvError::Io { .. })
        ));
        assert_eq!(fs::read(&path).unwrap(), b"last-good");

        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let external = dir.path().join("external-link.json");
        fs::hard_link(&path, &external).unwrap();
        assert!(matches!(
            NodeCache::new("node-1").save(&path).await,
            Err(ChvError::Io { .. })
        ));
        assert_eq!(fs::read(&path).unwrap(), b"last-good");
        assert_eq!(fs::read(&external).unwrap(), b"last-good");
    }

    #[tokio::test]
    async fn cache_save_rejects_symlink_authority_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        let lock_path = cellhv_core_fs::lock_path(&path).unwrap();
        let target = dir.path().join("lock-target");
        fs::write(&target, b"do-not-touch").unwrap();
        symlink(&target, &lock_path).unwrap();

        let result = NodeCache::new("node-1").save(&path).await;

        assert!(matches!(result, Err(ChvError::Io { .. })));
        assert_eq!(fs::read(&target).unwrap(), b"do-not-touch");
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn cache_save_rejects_writable_service_parent_before_mutation() {
        let dir = tempfile::tempdir().unwrap();
        let unsafe_parent = dir.path().join("unsafe");
        fs::create_dir(&unsafe_parent).unwrap();
        fs::set_permissions(&unsafe_parent, fs::Permissions::from_mode(0o777)).unwrap();
        let path = unsafe_parent.join("cache.json");

        let result = NodeCache::new("node-1").save(&path).await;

        assert!(matches!(result, Err(ChvError::Io { .. })));
        assert_eq!(fs::read_dir(&unsafe_parent).unwrap().count(), 0);
        fs::set_permissions(&unsafe_parent, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[tokio::test]
    async fn cache_save_requires_pre_existing_service_parent() {
        let dir = tempfile::tempdir().unwrap();
        let missing_parent = dir.path().join("not-created");
        let path = missing_parent.join("cache.json");

        let result = NodeCache::new("node-1").save(&path).await;

        assert!(matches!(result, Err(ChvError::Io { .. })));
        assert!(!missing_parent.exists());
    }

    #[tokio::test]
    async fn concurrent_cache_saves_leave_one_complete_document() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        let mut saves = Vec::new();
        for index in 0..32 {
            let path = path.clone();
            saves.push(tokio::spawn(async move {
                NodeCache::new(format!("node-{index}"))
                    .save(&path)
                    .await
                    .unwrap();
            }));
        }
        for save in saves {
            save.await.unwrap();
        }

        let loaded = NodeCache::load(&path).await.unwrap();
        assert!(loaded.node_id.starts_with("node-"));
        assert!(fs::read_dir(dir.path()).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")));
    }

    #[test]
    fn cache_stale_generation() {
        let mut cache = NodeCache::new("node-1");
        cache.store_fragment("vm", "vm-1", vm_fragment("vm-1", "10"));
        assert!(cache.is_stale("vm", "vm-1", "9").unwrap());
        assert!(!cache.is_stale("vm", "vm-1", "10").unwrap());
        assert!(!cache.is_stale("vm", "vm-1", "11").unwrap());
        assert!(!cache.is_stale("vm", "vm-1", "").unwrap());
    }

    #[test]
    fn cache_empty_generation_not_stale() {
        let cache = NodeCache::new("node-1");
        assert!(!cache.is_stale("vm", "vm-1", "1").unwrap());
    }

    #[test]
    fn cache_non_numeric_generation_rejected() {
        let mut cache = NodeCache::new("node-1");
        cache.store_fragment("vm", "vm-1", vm_fragment("vm-1", "v2"));
        let err = cache.is_stale("vm", "vm-1", "v1").unwrap_err();
        assert!(matches!(err, ChvError::InvalidArgument { .. }));
    }

    #[test]
    fn cache_transition_node_state_uses_persisted_state() {
        let mut cache = NodeCache::new("node-1");
        cache.node_state = NodeState::TenantReady.as_str().to_string();
        let current = cache.transition_node_state(NodeState::Draining).unwrap();
        assert_eq!(current, NodeState::Draining);
        assert_eq!(cache.node_state, "Draining");
    }

    #[test]
    fn cache_tracks_and_removes_vm_attachment_state() {
        let mut cache = NodeCache::new("node-1");
        cache.observe_vm_attachment(
            "vm-1",
            &["vol-1".to_string()],
            &[VmNicAttachment {
                nic_id: "vm-1-net-1".to_string(),
                network_id: "net-1".to_string(),
                mac_address: String::new(),
            }],
        );
        let attachments = cache.vm_attachment_state("vm-1").unwrap();
        assert_eq!(attachments.volume_ids, vec!["vol-1".to_string()]);
        assert_eq!(
            attachments.nics,
            vec![VmNicAttachment {
                nic_id: "vm-1-net-1".to_string(),
                network_id: "net-1".to_string(),
                mac_address: String::new(),
            }]
        );

        cache.observe_generation("vm", "vm-1", "2");
        cache.store_fragment(
            "vm",
            "vm-1",
            DesiredStateFragment {
                id: "vm-1".to_string(),
                kind: "vm".to_string(),
                generation: "2".to_string(),
                spec_json: vec![],
                policy_json: vec![],
                updated_at: String::new(),
                updated_by: String::new(),
            },
        );
        cache.record_lease_fence(
            "vm-1",
            LeaseFence {
                volume_id: "vol-1".to_string(),
                epoch: 7,
                action: LeaseFenceAction::Stopped,
                at_unix_ms: 1_700_000_000_000,
                authorized_operation_id: None,
                resume_authorized_operation_id: None,
            },
        );
        assert_eq!(
            cache.vm_associated_volumes("vm-1"),
            vec!["vol-1".to_string()]
        );
        cache
            .source_migration_volume_reminders
            .insert("vm-1".to_string(), BTreeSet::from(["vol-1".to_string()]));
        cache.remove_vm_state("vm-1");
        assert!(cache.vm_attachment_state("vm-1").is_none());
        assert!(
            cache.vm_associated_volumes("vm-1").is_empty(),
            "an actual VM delete clears current associations and source reminders"
        );
        assert!(!cache.vm_volume_associations.contains_key("vm-1"));
        assert!(!cache.source_migration_volume_reminders.contains_key("vm-1"));
        assert!(cache.get_generation("vm", "vm-1").is_none());
        assert!(cache.get_fragment("vm", "vm-1").is_none());
        assert!(
            cache.lease_fence("vm-1").is_none(),
            "a deleted VM must not keep a durable lease fence"
        );
    }

    /// E07 round-4: the Core executor's operation-scoped authorization. The
    /// field only ever appears on an existing fence, an enforcement rewrite
    /// (which always writes `None`) invalidates a prior authorization, and a
    /// cache written before the field existed still loads.
    #[tokio::test]
    async fn lease_fence_authorization_is_operation_scoped_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        let mut cache = NodeCache::new("node-1");

        assert!(
            !cache.authorize_lease_fence_start("vm-1", "op-start"),
            "authorizing an unfenced VM must not create a fence"
        );
        assert!(cache.lease_fence("vm-1").is_none());

        cache.record_lease_fence(
            "vm-1",
            LeaseFence {
                volume_id: "vol-1".to_string(),
                epoch: 7,
                action: LeaseFenceAction::Paused,
                at_unix_ms: 1_700_000_000_000,
                authorized_operation_id: None,
                resume_authorized_operation_id: None,
            },
        );
        assert!(cache.authorize_lease_fence_start("vm-1", "op-start"));
        assert_eq!(
            cache
                .lease_fence("vm-1")
                .and_then(|fence| fence.authorized_operation_id.as_deref()),
            Some("op-start")
        );
        cache.save(&path).await.unwrap();
        let reloaded = NodeCache::load(&path).await.expect("reload cache");
        assert_eq!(
            reloaded
                .lease_fence("vm-1")
                .and_then(|fence| fence.authorized_operation_id.as_deref()),
            Some("op-start"),
            "the authorization must survive a cache round trip"
        );

        // Enforcement rewrites the fence and always writes `None`.
        cache.record_lease_fence(
            "vm-1",
            LeaseFence {
                volume_id: "vol-1".to_string(),
                epoch: 7,
                action: LeaseFenceAction::Stopped,
                at_unix_ms: 1_700_000_000_001,
                authorized_operation_id: None,
                resume_authorized_operation_id: None,
            },
        );
        assert_eq!(
            cache
                .lease_fence("vm-1")
                .and_then(|fence| fence.authorized_operation_id.as_deref()),
            None,
            "an enforcement rewrite must invalidate a prior authorization"
        );

        // A fence serialized before this field existed loads with `None`.
        let legacy = serde_json::json!({
            "volume_id": "vol-1",
            "epoch": 7,
            "action": "paused",
            "at_unix_ms": 1_700_000_000_000_i64
        });
        let legacy_fence: LeaseFence = serde_json::from_value(legacy).expect("old fence loads");
        assert_eq!(legacy_fence.authorized_operation_id, None);
        assert_eq!(legacy_fence.resume_authorized_operation_id, None);

        assert!(!cache.clear_lease_fence_authorization("vm-2"));
        assert!(cache.authorize_lease_fence_start("vm-1", "op-start"));
        assert!(cache.clear_lease_fence_authorization("vm-1"));
        assert!(
            cache.lease_fence("vm-1").is_some(),
            "clearing the authorization keeps the fence"
        );
        assert_eq!(
            cache
                .lease_fence("vm-1")
                .and_then(|fence| fence.authorized_operation_id.as_deref()),
            None
        );
    }

    /// Row 9: resume carries its own operation-scoped, non-clearing
    /// authorization on an existing fence. Enforcement rewrites clear it, a
    /// matching withdrawal clears only the authorization for that operation id
    /// while retaining the fence, and an unfenced VM is never given a fence.
    #[tokio::test]
    async fn lease_fence_resume_authorization_is_operation_scoped_and_retains_fence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        let mut cache = NodeCache::new("node-1");

        assert!(
            !cache.authorize_lease_fence_resume("vm-1", "op-resume"),
            "authorizing an unfenced VM must not create a fence"
        );
        assert!(cache.lease_fence("vm-1").is_none());

        cache.record_lease_fence(
            "vm-1",
            LeaseFence {
                volume_id: "vol-1".to_string(),
                epoch: 7,
                action: LeaseFenceAction::Paused,
                at_unix_ms: 1_700_000_000_000,
                authorized_operation_id: None,
                resume_authorized_operation_id: None,
            },
        );
        assert!(cache.authorize_lease_fence_resume("vm-1", "op-resume"));
        cache.save(&path).await.unwrap();
        let reloaded = NodeCache::load(&path).await.expect("reload cache");
        assert_eq!(
            reloaded
                .lease_fence("vm-1")
                .and_then(|fence| fence.resume_authorized_operation_id.as_deref()),
            Some("op-resume"),
            "the resume authorization must survive a cache round trip"
        );
        assert!(
            reloaded
                .lease_fence("vm-1")
                .is_some_and(|fence| fence.authorized_operation_id.is_none()),
            "resume authorization must remain separate from start authorization"
        );

        // Enforcement rewrites the fence and always writes `None`.
        cache.record_lease_fence(
            "vm-1",
            LeaseFence {
                volume_id: "vol-1".to_string(),
                epoch: 7,
                action: LeaseFenceAction::Stopped,
                at_unix_ms: 1_700_000_000_001,
                authorized_operation_id: None,
                resume_authorized_operation_id: None,
            },
        );
        assert!(cache
            .lease_fence("vm-1")
            .is_some_and(|fence| fence.resume_authorized_operation_id.is_none()));

        assert!(cache.authorize_lease_fence_resume("vm-1", "op-resume"));
        assert!(
            !cache.clear_lease_fence_resume_authorization("vm-1", "op-other"),
            "a different operation id must not clear the authorization"
        );
        assert!(
            cache.clear_lease_fence_resume_authorization("vm-1", "op-resume"),
            "the matching operation id clears its own authorization"
        );
        assert!(
            cache.lease_fence("vm-1").is_some(),
            "clearing the resume authorization retains the fence"
        );
        assert!(cache
            .lease_fence("vm-1")
            .is_some_and(|fence| fence.resume_authorized_operation_id.is_none()));
    }

    #[test]
    fn legacy_vm_nic_attachment_without_mac_deserializes_and_backfills() {
        // A cache written before #792 has no `mac_address` field.
        let legacy: VmNicAttachment =
            serde_json::from_str(r#"{"nic_id":"nic-1","network_id":"net-1"}"#)
                .expect("legacy attachment deserializes");
        assert!(legacy.mac_address.is_empty());

        let mut cache = NodeCache::new("node-1");
        cache.observe_vm_attachment("vm-1", &[], std::slice::from_ref(&legacy));
        // A later projection of the same NIC fills the MAC.
        cache.observe_vm_attachment(
            "vm-1",
            &[],
            &[VmNicAttachment {
                nic_id: "nic-1".to_string(),
                network_id: "net-1".to_string(),
                mac_address: "02:00:00:00:00:09".to_string(),
            }],
        );
        assert_eq!(
            cache.vm_attachment_state("vm-1").unwrap().nics[0].mac_address,
            "02:00:00:00:00:09"
        );
        // An empty observation never erases a recorded MAC.
        cache.observe_vm_attachment(
            "vm-1",
            &[],
            &[VmNicAttachment {
                nic_id: "nic-1".to_string(),
                network_id: "net-1".to_string(),
                mac_address: String::new(),
            }],
        );
        assert_eq!(
            cache.vm_attachment_state("vm-1").unwrap().nics[0].mac_address,
            "02:00:00:00:00:09"
        );
    }

    #[tokio::test]
    async fn cache_version_mismatch_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        let mut cache = NodeCache::new("node-1");
        cache.cache_version = 999;
        cache.save(&path).await.unwrap();

        let result = NodeCache::load(&path).await;
        assert!(
            matches!(result, Err(ChvError::InvalidArgument { .. })),
            "expected version mismatch error, got {:?}",
            result
        );
    }

    #[test]
    fn cache_fragment_roundtrip() {
        let mut cache = NodeCache::new("node-1");
        let frag = DesiredStateFragment {
            id: "vm-1".to_string(),
            kind: "vm".to_string(),
            generation: "5".to_string(),
            spec_json: b"{}".to_vec(),
            policy_json: vec![],
            updated_at: "2024-01-01T00:00:00Z".to_string(),
            updated_by: "cp".to_string(),
        };
        cache.store_fragment("vm", "vm-1", frag.clone());
        assert_eq!(cache.get_fragment("vm", "vm-1").unwrap().generation, "5");
        cache.remove_fragment("vm", "vm-1");
        assert!(cache.get_fragment("vm", "vm-1").is_none());
    }

    #[test]
    fn vm_network_ids_extracts_from_spec_json() {
        let mut cache = NodeCache::new("node-1");
        cache.store_fragment("vm", "vm-1", DesiredStateFragment {
            id: "vm-1".to_string(),
            kind: "vm".to_string(),
            generation: "1".to_string(),
            spec_json: br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[{"network_id":"net-1","mac_address":"00:00:00:00:00:01","ip_address":"10.0.0.2"}]}"#.to_vec(),
            policy_json: vec![],
            updated_at: "2024-01-01T00:00:00Z".to_string(),
            updated_by: "cp".to_string(),
        });
        let ids = cache.vm_network_ids();
        assert_eq!(ids, vec!["net-1"]);
    }

    #[test]
    fn vm_volume_handles_extracts_from_spec_json() {
        let mut cache = NodeCache::new("node-1");
        cache.store_fragment("vm", "vm-1", DesiredStateFragment {
            id: "vm-1".to_string(),
            kind: "vm".to_string(),
            generation: "1".to_string(),
            spec_json: br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-1","read_only":false},{"volume_id":"vol-2","read_only":false}],"nics":[]}"#.to_vec(),
            policy_json: vec![],
            updated_at: "2024-01-01T00:00:00Z".to_string(),
            updated_by: "cp".to_string(),
        });
        let mut handles = cache.vm_volume_handles();
        handles.sort();
        assert_eq!(
            handles,
            vec![
                ("vm-1".to_string(), "vol-1".to_string()),
                ("vm-1".to_string(), "vol-2".to_string())
            ]
        );
    }

    /// Review H6: the agent refuses on the disk spec it actually applied, not
    /// on the control plane's claim that the disk is O_DIRECT.
    #[test]
    fn buffered_nfs_volumes_reports_every_non_direct_migratable_disk() {
        let mut cache = NodeCache::new("node-1");
        cache.store_fragment("vm", "vm-1", DesiredStateFragment {
            id: "vm-1".to_string(),
            kind: "vm".to_string(),
            generation: "1".to_string(),
            spec_json: br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-buffered","nfs":{"mount_path":"/mnt/chv-shared","fsid":"fs-1","image_type":"raw","migratable":true}},{"volume_id":"vol-direct","nfs":{"mount_path":"/mnt/chv-shared","fsid":"fs-1","image_type":"raw","migratable":true},"direct":true},{"volume_id":"vol-class-only","backend_class":"nfs"},{"volume_id":"vol-local","direct":false}],"nics":[]}"#.to_vec(),
            policy_json: vec![],
            updated_at: "2024-01-01T00:00:00Z".to_string(),
            updated_by: "cp".to_string(),
        });
        assert_eq!(
            cache.buffered_nfs_volumes("vm-1"),
            Ok(vec![
                "vol-buffered".to_string(),
                // m2: the class alone identifies a shared-export disk. An
                // older/reconcile fragment may lack the embedded `nfs`
                // block, but it must not smuggle a buffered disk past the
                // O_DIRECT preflight.
                "vol-class-only".to_string(),
            ]),
            "an nfs disk without direct=true is buffered, with or without the nfs block"
        );
        assert_eq!(
            cache.buffered_nfs_volumes("vm-absent"),
            Err(BufferedNfsSpecError::FragmentMissing),
            "an absent fragment is unresolved, never an empty (clean) list"
        );
    }

    /// #869 fail-closed: a fragment that cannot be decoded or parsed is an
    /// unresolved spec, not a clean one. Admitting the migration on an
    /// unreadable spec would skip the O_DIRECT proof entirely.
    #[test]
    fn buffered_nfs_volumes_refuses_an_unparseable_fragment() {
        let mut cache = NodeCache::new("node-1");
        cache.store_fragment(
            "vm",
            "vm-malformed",
            DesiredStateFragment {
                id: "vm-malformed".to_string(),
                kind: "vm".to_string(),
                generation: "1".to_string(),
                spec_json: b"{not-json".to_vec(),
                policy_json: vec![],
                updated_at: "2024-01-01T00:00:00Z".to_string(),
                updated_by: "cp".to_string(),
            },
        );
        assert!(matches!(
            cache.buffered_nfs_volumes("vm-malformed"),
            Err(BufferedNfsSpecError::Malformed(_))
        ));
        cache.store_fragment(
            "vm",
            "vm-not-utf8",
            DesiredStateFragment {
                id: "vm-not-utf8".to_string(),
                kind: "vm".to_string(),
                generation: "1".to_string(),
                spec_json: vec![0xff, 0xfe],
                policy_json: vec![],
                updated_at: "2024-01-01T00:00:00Z".to_string(),
                updated_by: "cp".to_string(),
            },
        );
        assert_eq!(
            cache.buffered_nfs_volumes("vm-not-utf8"),
            Err(BufferedNfsSpecError::NotUtf8)
        );
    }

    /// Review B1: the deterministic/operation-scoped clearing helpers never
    /// let a late task clear a newer attempt's intent.
    #[test]
    fn migration_intent_is_operation_scoped_and_destination_clears_are_unconditional() {
        let mut cache = NodeCache::new("node-1");
        cache.record_migration_intent("vm-1", "op-old", "node-b", 1_000);
        assert!(
            !cache.clear_migration_intent_for("vm-1", "op-other"),
            "another operation must not clear the intent"
        );
        assert!(cache.migration_intent("vm-1").is_some());
        assert!(
            cache.clear_migration_intent_for("vm-1", "op-old"),
            "the owning operation clears it"
        );
        assert!(cache.migration_intent("vm-1").is_none());

        cache.record_migration_intent("vm-1", "op-source", "node-b", 2_000);
        let stale = cache
            .clear_migration_intent("vm-1")
            .expect("a destination adoption clears any stale source intent");
        assert_eq!(stale.operation_id, "op-source");
        assert!(cache.migration_intent("vm-1").is_none());
    }

    #[test]
    fn vm_volume_backend_classes_default_to_local_when_absent() {
        // #379 PR 1 pin (A2's class source): the per-disk class comes from
        // the same desired-state spec the re-attach pairs come from — a
        // set field passes through, an absent field (every producer today)
        // resolves to the historical "local" default.
        let mut cache = NodeCache::new("node-1");
        cache.store_fragment("vm", "vm-1", DesiredStateFragment {
            id: "vm-1".to_string(),
            kind: "vm".to_string(),
            generation: "1".to_string(),
            spec_json: br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-1","backend_class":"lvm"},{"volume_id":"vol-2"}],"nics":[]}"#.to_vec(),
            policy_json: vec![],
            updated_at: "2024-01-01T00:00:00Z".to_string(),
            updated_by: "cp".to_string(),
        });
        let classes = cache.vm_volume_backend_classes();
        assert_eq!(
            classes.get(&("vm-1".to_string(), "vol-1".to_string())),
            Some(&"lvm".to_string())
        );
        assert_eq!(
            classes.get(&("vm-1".to_string(), "vol-2".to_string())),
            Some(&"local".to_string())
        );
    }

    #[test]
    fn vm_network_ids_deduplicates() {
        let mut cache = NodeCache::new("node-1");
        for id in ["vm-1", "vm-2"] {
            cache.store_fragment("vm", id, DesiredStateFragment {
                id: id.to_string(),
                kind: "vm".to_string(),
                generation: "1".to_string(),
                spec_json: br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[{"network_id":"net-1","mac_address":"00:00:00:00:00:01","ip_address":"10.0.0.2"}]}"#.to_vec(),
                policy_json: vec![],
                updated_at: "2024-01-01T00:00:00Z".to_string(),
                updated_by: "cp".to_string(),
            });
        }
        let ids: std::collections::HashSet<String> = cache.vm_network_ids().into_iter().collect();
        assert_eq!(ids.len(), 1);
        assert!(ids.contains("net-1"));
    }

    #[test]
    fn update_vm_desired_state_patches_spec_json() {
        let mut cache = NodeCache::new("node-1");
        cache.store_fragment("vm", "vm-1", DesiredStateFragment {
            id: "vm-1".to_string(),
            kind: "vm".to_string(),
            generation: "1".to_string(),
            spec_json: br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[],"desired_state":"Running"}"#.to_vec(),
            policy_json: vec![],
            updated_at: String::new(),
            updated_by: String::new(),
        });
        cache.update_vm_desired_state("vm-1", "Stopped");
        let frag = cache.get_fragment("vm", "vm-1").unwrap();
        let spec: serde_json::Value = serde_json::from_slice(&frag.spec_json).unwrap();
        assert_eq!(spec["desired_state"], "Stopped");

        cache.update_vm_desired_state("vm-1", "Running");
        let frag = cache.get_fragment("vm", "vm-1").unwrap();
        let spec: serde_json::Value = serde_json::from_slice(&frag.spec_json).unwrap();
        assert_eq!(spec["desired_state"], "Running");
    }

    #[test]
    fn update_vm_desired_state_noop_for_missing_vm() {
        let mut cache = NodeCache::new("node-1");
        cache.update_vm_desired_state("nonexistent", "Stopped");
    }

    #[test]
    fn cache_tracks_pending_control_plane_messages() {
        let mut cache = NodeCache::new("node-1");
        let report = proto::NodeStateReport {
            node_id: "node-1".to_string(),
            state: "TenantReady".to_string(),
            observed_generation: "5".to_string(),
            health_status: "Healthy".to_string(),
            last_error: String::new(),
            reported_unix_ms: 0,
        };

        cache.enqueue_pending_message(PendingControlPlaneMessage::node_state(report.clone()));

        assert_eq!(cache.pending_control_plane_messages().len(), 1);
        let decoded = cache.pending_control_plane_messages()[0]
            .decode_node_state()
            .unwrap();
        assert_eq!(decoded.node_id, report.node_id);
        assert_eq!(decoded.state, report.state);
    }

    fn axis_fragment(kind: &str, id: &str, generation: &str) -> DesiredStateFragment {
        DesiredStateFragment {
            id: id.to_string(),
            kind: kind.to_string(),
            generation: generation.to_string(),
            spec_json: b"{}".to_vec(),
            policy_json: Vec::new(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            updated_by: "cp".to_string(),
        }
    }

    fn vm_fragment(id: &str, generation: &str) -> DesiredStateFragment {
        axis_fragment("vm", id, generation)
    }

    fn populate_vm_axis(cache: &mut NodeCache, id: &str, generation: &str) {
        cache.store_fragment("vm", id, vm_fragment(id, generation));
        cache.vm_attachments.insert(
            id.to_string(),
            VmAttachmentState {
                volume_ids: vec![format!("vol-{id}")],
                volume_generations: HashMap::from([(format!("vol-{id}"), generation.to_string())]),
                nics: Vec::new(),
            },
        );
        cache.pre_existing_volume_generations.insert(
            id.to_string(),
            BTreeMap::from([(format!("vol-{id}"), generation.to_string())]),
        );
        cache.lease_fenced_vms.insert(
            id.to_string(),
            LeaseFence {
                volume_id: format!("vol-{id}"),
                epoch: 1,
                action: LeaseFenceAction::Paused,
                at_unix_ms: 1,
                authorized_operation_id: None,
                resume_authorized_operation_id: None,
            },
        );
        cache.migration_intents.insert(
            id.to_string(),
            MigrationIntent {
                operation_id: format!("op-{id}"),
                destination_node_id: "node-2".to_string(),
                recorded_unix_ms: 1,
            },
        );
    }

    /// #1070: retirement must clear exactly the six per-VM projection maps,
    /// retain the bounded audit record, and leave node-local evidence alone.
    #[test]
    fn retire_vm_fragment_clears_exactly_the_six_vm_maps() {
        let mut cache = NodeCache::new("node-1");
        populate_vm_axis(&mut cache, "vm-stale", "7");
        populate_vm_axis(&mut cache, "vm-known", "3");
        cache.record_local_vm_tombstone("vm-stale", "deleted");
        cache.enqueue_pending_message(PendingControlPlaneMessage::node_state(
            proto::NodeStateReport {
                node_id: "node-1".to_string(),
                ..Default::default()
            },
        ));
        cache.retired_vm_fragments.insert(
            "vm-older".to_string(),
            RetiredVmFragment {
                generation: "2".to_string(),
                retired_unix_ms: 1,
                reason: "authority_unknown".to_string(),
            },
        );

        let retired = cache
            .retire_vm_fragment("vm-stale", "authority_unknown", 42)
            .expect("stale fragment must retire");
        assert_eq!(retired.generation, "7");
        assert_eq!(retired.retired_unix_ms, 42);

        assert!(!cache.vm_generations.contains_key("vm-stale"));
        assert!(!cache.vm_fragments.contains_key("vm-stale"));
        assert!(!cache.vm_attachments.contains_key("vm-stale"));
        assert!(!cache
            .pre_existing_volume_generations
            .contains_key("vm-stale"));
        assert!(!cache.lease_fenced_vms.contains_key("vm-stale"));
        assert!(!cache.migration_intents.contains_key("vm-stale"));

        assert_eq!(
            cache.retired_vm_fragments.get("vm-stale"),
            Some(&RetiredVmFragment {
                generation: "7".to_string(),
                retired_unix_ms: 42,
                reason: "authority_unknown".to_string(),
            })
        );
        assert!(cache.retired_vm_fragments.contains_key("vm-older"));
        assert_eq!(cache.vm_generations.get("vm-known"), Some(&"3".to_string()));
        assert!(cache.vm_fragments.contains_key("vm-known"));
        assert!(cache.vm_attachments.contains_key("vm-known"));
        assert!(cache
            .pre_existing_volume_generations
            .contains_key("vm-known"));
        assert!(cache.lease_fenced_vms.contains_key("vm-known"));
        assert!(cache.migration_intents.contains_key("vm-known"));
        assert!(
            cache.has_local_vm_tombstone("vm-stale"),
            "tombstones are node-local evidence, not projection state"
        );
        assert_eq!(
            cache.pending_control_plane_messages().len(),
            1,
            "the pending queue must not be dropped with a retired fragment"
        );
    }

    #[test]
    fn retired_vm_fragments_are_bounded_and_drop_the_oldest() {
        let mut cache = NodeCache::new("node-1");
        for index in 0..(RETIRED_VM_FRAGMENT_MAX + 5) {
            let id = format!("vm-{index}");
            cache.store_fragment("vm", &id, vm_fragment(&id, &index.to_string()));
            cache
                .retire_vm_fragment(&id, "authority_unknown", index as i64)
                .unwrap();
        }
        assert_eq!(cache.retired_vm_fragments.len(), RETIRED_VM_FRAGMENT_MAX);
        assert!(!cache.retired_vm_fragments.contains_key("vm-0"));
        assert!(cache
            .retired_vm_fragments
            .contains_key(&format!("vm-{}", RETIRED_VM_FRAGMENT_MAX + 4)));
    }

    #[tokio::test]
    async fn retired_vm_fragments_are_cache_compatible_both_ways() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");

        // An old cache written before #1070 has no field at all.
        let mut old = NodeCache::new("node-1");
        old.store_fragment("vm", "vm-known", vm_fragment("vm-known", "1"));
        let mut value: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&old).unwrap()).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .remove("retired_vm_fragments");
        assert!(value.get("retired_vm_fragments").is_none());
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        let loaded = NodeCache::load(&path).await.unwrap();
        assert!(loaded.retired_vm_fragments.is_empty());

        // A new cache reloads the retained record.
        std::fs::remove_file(&path).unwrap();
        let mut new = NodeCache::new("node-1");
        new.store_fragment("vm", "vm-stale", vm_fragment("vm-stale", "7"));
        new.retire_vm_fragment("vm-stale", "authority_unknown", 123)
            .unwrap();
        new.save(&path).await.unwrap();
        let reloaded = NodeCache::load(&path).await.unwrap();
        assert_eq!(
            reloaded.retired_vm_fragments.get("vm-stale"),
            Some(&RetiredVmFragment {
                generation: "7".to_string(),
                retired_unix_ms: 123,
                reason: "authority_unknown".to_string(),
            })
        );
    }

    #[test]
    fn pending_message_subject_decodes_the_carried_id() {
        let vm = PendingControlPlaneMessage::vm_state(proto::VmStateReport {
            vm_id: "vm-1".to_string(),
            ..Default::default()
        });
        assert_eq!(vm.subject(), "vm-1");

        let node = PendingControlPlaneMessage::node_state(proto::NodeStateReport {
            node_id: "node-1".to_string(),
            ..Default::default()
        });
        assert_eq!(node.subject(), "node-1");

        let migration = PendingControlPlaneMessage::migration_progress(proto::MigrationProgress {
            vm_id: "vm-migrating".to_string(),
            ..Default::default()
        });
        assert_eq!(migration.subject(), "vm-migrating");

        let corrupt = PendingControlPlaneMessage {
            kind: PendingControlPlaneMessageKind::VmStateReport,
            payload: vec![0xff],
        };
        assert_eq!(corrupt.subject(), UNKNOWN_PENDING_SUBJECT);
    }

    #[test]
    fn observed_volume_generation_is_node_bound_monotonic_and_forgotten() {
        let mut cache = NodeCache::new("node-1");
        cache.observe_generation("volume", "vol-a", "3");
        assert_eq!(cache.observed_volume_generation("vol-a"), Some("3"));
        // Same node: older observation never regresses; newer advances.
        cache.record_observed_volume_generation("vol-a", "2");
        assert_eq!(cache.observed_volume_generation("vol-a"), Some("3"));
        cache.record_observed_volume_generation("vol-a", "4");
        assert_eq!(cache.observed_volume_generation("vol-a"), Some("4"));

        // A cache re-identified as another node must fail closed.
        cache.set_node_id("node-2");
        assert_eq!(cache.observed_volume_generation("vol-a"), None);
        assert!(!cache.observed_volume_generations.contains_key("vol-a"));
        cache.record_observed_volume_generation("vol-a", "5");
        assert_eq!(cache.observed_volume_generation("vol-a"), Some("5"));
        // A stale entry persisted under a foreign node id never authorizes.
        cache.observed_volume_generations.insert(
            "vol-foreign".to_string(),
            ObservedVolumeGeneration {
                node_id: "node-1".to_string(),
                generation: "9".to_string(),
            },
        );
        assert_eq!(cache.observed_volume_generation("vol-foreign"), None);
        cache.forget_volume("vol-a");
        assert_eq!(cache.observed_volume_generation("vol-a"), None);
    }

    #[tokio::test]
    async fn observed_volume_generations_survive_cache_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        let mut cache = NodeCache::new("node-1");
        cache.record_observed_volume_generation("vol-persist", "7");
        cache.save(&path).await.unwrap();
        let loaded = NodeCache::load(&path).await.unwrap();
        assert_eq!(loaded.observed_volume_generation("vol-persist"), Some("7"));
    }
    #[test]
    fn update_vm_projection_preserves_attachment_generations_and_monotonic_generation() {
        let mut cache = NodeCache::new("node-1");
        let mut original = projected_definition("vm-a");
        original.storage = vec![cellhv_core_types::StorageAttachmentRef {
            attachment_id: "vol-0".to_string(),
            storage_ref: "vol-0".to_string(),
            read_only: false,
            size_bytes: None,
            seed_from: None,
            backend_class: None,
            nfs_mount_path: None,
            nfs_fsid: None,
            image_type: None,
            migratable: None,
            direct: None,
            locator: None,
            qos: None,
        }];
        cache.project_vm_with_generation(
            &original,
            "5".to_string(),
            "t".to_string(),
            "cp".to_string(),
        );
        assert_eq!(
            cache
                .vm_attachment_state("vm-a")
                .unwrap()
                .volume_generations
                .get("vol-0"),
            Some(&"5".to_string())
        );

        let mut updated = original.clone();
        updated.compute = cellhv_core_types::ComputeSpec::new(4, 4096).unwrap();
        updated.resource_version = cellhv_core_types::ResourceVersion::new(2).unwrap();
        cache.project_vm_update_with_generation(
            &updated,
            "6".to_string(),
            "t2".to_string(),
            "cp".to_string(),
        );
        let frag = cache.get_fragment("vm", "vm-a").unwrap();
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        assert_eq!((spec.cpus, spec.memory_bytes), (4, 4096));
        assert_eq!(frag.generation, "6");
        assert_eq!(cache.get_generation("vm", "vm-a"), Some(&"6".to_string()));
        assert_eq!(
            cache
                .vm_attachment_state("vm-a")
                .unwrap()
                .volume_generations
                .get("vol-0"),
            Some(&"5".to_string()),
            "compute update must preserve the volume attach generation"
        );

        // An out-of-order older completion with a DIFFERENT spec/attachments
        // must be a complete no-op, not overwrite the newer payload while
        // substituting the newer generation.
        let mut stale = updated.clone();
        stale.compute = cellhv_core_types::ComputeSpec::new(1, 512).unwrap();
        stale.resource_version = cellhv_core_types::ResourceVersion::new(1).unwrap();
        stale.storage.push(cellhv_core_types::StorageAttachmentRef {
            attachment_id: "vol-stale".to_string(),
            storage_ref: "vol-stale".to_string(),
            read_only: false,
            size_bytes: None,
            seed_from: None,
            backend_class: None,
            nfs_mount_path: None,
            nfs_fsid: None,
            image_type: None,
            migratable: None,
            direct: None,
            locator: None,
            qos: None,
        });
        stale
            .networks
            .push(cellhv_core_types::NetworkAttachmentRef {
                attachment_id: "nic-stale".to_string(),
                network_ref: "net-stale".to_string(),
                mac_address: Some("02:00:00:00:00:99".to_string()),
                addressing: None,
                firewall_policy_json: None,
                l2: None,
            });
        assert!(
            !cache.project_vm_update_with_generation(
                &stale,
                "4".to_string(),
                "t3".to_string(),
                "cp".to_string(),
            ),
            "stale generation projection must report a no-op"
        );
        assert_eq!(cache.get_generation("vm", "vm-a"), Some(&"6".to_string()));
        let stale_frag = cache.get_fragment("vm", "vm-a").unwrap();
        assert_eq!(stale_frag.generation, "6");
        let stale_spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&stale_frag.spec_json).unwrap())
                .unwrap();
        assert_eq!(
            (stale_spec.cpus, stale_spec.memory_bytes),
            (4, 4096),
            "stale projection must not overwrite the newer compute spec"
        );
        let attachment = cache.vm_attachment_state("vm-a").unwrap();
        assert!(
            !attachment.volume_ids.iter().any(|id| id == "vol-stale"),
            "stale projection must not add stale volumes: {:?}",
            attachment.volume_ids
        );
        assert!(
            !attachment.nics.iter().any(|nic| nic.nic_id == "nic-stale"),
            "stale projection must not add stale nics: {:?}",
            attachment.nics
        );
        assert_eq!(
            attachment.volume_generations.get("vol-0"),
            Some(&"5".to_string())
        );

        // Rebuild from Core keeps the converged spec/generation and per-disk
        // attach generation.
        cache.rebuild_from_core(&[updated.clone()]);
        let rebuilt_frag = cache.get_fragment("vm", "vm-a").unwrap();
        let rebuilt_spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&rebuilt_frag.spec_json).unwrap())
                .unwrap();
        assert_eq!((rebuilt_spec.cpus, rebuilt_spec.memory_bytes), (4, 4096));
        assert_eq!(cache.get_generation("vm", "vm-a"), Some(&"6".to_string()));
        assert_eq!(
            cache
                .vm_attachment_state("vm-a")
                .unwrap()
                .volume_generations
                .get("vol-0"),
            Some(&"5".to_string())
        );
    }

    #[test]
    fn projected_vm_spec_preserves_v1_boot_identity_across_rebuild() {
        let mut direct = projected_definition("vm-boot-direct");
        let digest = format!("sha256:{}", "d".repeat(64));
        direct.boot = cellhv_core_types::BootSpec::direct_kernel(
            cellhv_core_types::BootArtifactSetRef::new(&digest).unwrap(),
            "console=hvc0 root=/dev/vda1 rw",
        )
        .unwrap();
        let mut cache = NodeCache::new("node-1");
        cache.project_vm(
            &direct,
            "1700000000000".to_string(),
            "requester".to_string(),
        );
        let frag = cache.get_fragment("vm", "vm-boot-direct").unwrap();
        let spec: crate::spec::VmSpec =
            serde_json::from_slice(&frag.spec_json).expect("projected direct spec parses");
        assert_eq!(
            spec.boot_mode,
            Some(cellhv_core_types::BootMode::DirectKernel)
        );
        assert_eq!(spec.boot_set_digest.as_deref(), Some(digest.as_str()));
        assert_eq!(
            spec.cmdline.as_deref(),
            Some("console=hvc0 root=/dev/vda1 rw")
        );
        assert!(spec.firmware_path.is_none());
        assert!(spec.kernel_path.is_empty());
        spec.validate().expect("projected direct spec validates");

        cache.rebuild_from_core(&[direct]);
        let rebuilt = cache.get_fragment("vm", "vm-boot-direct").unwrap();
        let rebuilt_spec: crate::spec::VmSpec =
            serde_json::from_slice(&rebuilt.spec_json).expect("rebuilt direct spec parses");
        assert_eq!(rebuilt_spec.boot_mode, spec.boot_mode);
        assert_eq!(rebuilt_spec.boot_set_digest, spec.boot_set_digest);
        assert_eq!(rebuilt_spec.cmdline, spec.cmdline);

        let firmware_ref = cellhv_core_types::BootArtifactRef {
            digest: format!("sha256:{}", "f".repeat(64)),
            size_bytes: 4194304,
            media_type: cellhv_core_types::BootArtifactMediaType::Firmware,
            architecture: "x86_64".to_string(),
        };
        let mut firmware = projected_definition("vm-boot-firmware");
        firmware.boot = cellhv_core_types::BootSpec::firmware_v1(firmware_ref.clone()).unwrap();
        cache.project_vm(
            &firmware,
            "1700000000001".to_string(),
            "requester".to_string(),
        );
        let frag = cache.get_fragment("vm", "vm-boot-firmware").unwrap();
        let fw_spec: crate::spec::VmSpec =
            serde_json::from_slice(&frag.spec_json).expect("projected firmware spec parses");
        assert_eq!(
            fw_spec.boot_mode,
            Some(cellhv_core_types::BootMode::Firmware)
        );
        assert_eq!(fw_spec.firmware_artifact, Some(firmware_ref));
        assert!(fw_spec.kernel_path.is_empty());
        assert!(fw_spec.boot_set_digest.is_none());
        assert!(fw_spec.cmdline.is_none());
        fw_spec
            .validate()
            .expect("projected firmware spec validates");
    }

    fn write_raw_cache(path: &Path, value: &serde_json::Value) {
        std::fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(CACHE_FILE_MODE)).unwrap();
    }

    #[tokio::test]
    async fn observe_generation_never_creates_fragment_orphans_for_any_subject_type() {
        let mut cache = NodeCache::new("node-1");
        cache.observe_generation("vm", "vm-unbacked", "9");
        cache.observe_generation("volume", "vol-unbacked", "9");
        cache.observe_generation("network", "net-unbacked", "9");
        cache.observe_generation("node", "node-1", "11");

        assert!(
            !cache.vm_generations.contains_key("vm-unbacked"),
            "vm observation must not create a fragment-less generation"
        );
        assert!(
            !cache.volume_generations.contains_key("vol-unbacked"),
            "volume observation must not create a fragment-less generation"
        );
        assert!(
            !cache.network_generations.contains_key("net-unbacked"),
            "network observation must not create a fragment-less generation"
        );
        assert_eq!(
            cache.observed_volume_generation("vol-unbacked"),
            Some("9"),
            "fragment-less volume observation stays in node-bound evidence"
        );
        assert_eq!(cache.observed_generation, "11", "node keeps its scalar");
        cache.validate_projection_invariants().unwrap();

        // Fragment-backed axes pair atomically on store and advance
        // monotonically together; remove clears both halves.
        cache.store_fragment("vm", "vm-1", vm_fragment("vm-1", "5"));
        cache.store_fragment("volume", "vol-1", axis_fragment("volume", "vol-1", "5"));
        cache.store_fragment("network", "net-1", axis_fragment("network", "net-1", "5"));
        for (kind, id) in [("vm", "vm-1"), ("volume", "vol-1"), ("network", "net-1")] {
            cache.observe_generation(kind, id, "4");
            assert_eq!(
                cache.get_generation(kind, id).map(String::as_str),
                Some("5")
            );
            assert_eq!(
                cache.get_fragment(kind, id).unwrap().generation.as_str(),
                "5",
                "{kind} stale observation must not regress either half"
            );
            cache.observe_generation(kind, id, "6");
            assert_eq!(
                cache.get_generation(kind, id).map(String::as_str),
                Some("6")
            );
            assert_eq!(
                cache.get_fragment(kind, id).unwrap().generation.as_str(),
                "6",
                "{kind} advance moves fragment and map together"
            );
            cache.validate_projection_invariants().unwrap();
        }
        for (kind, id) in [("vm", "vm-1"), ("volume", "vol-1"), ("network", "net-1")] {
            cache.remove_fragment(kind, id);
            assert!(cache.get_generation(kind, id).is_none());
            assert!(cache.get_fragment(kind, id).is_none());
        }
        cache.validate_projection_invariants().unwrap();
    }

    #[tokio::test]
    async fn load_upgrades_legacy_fragmentless_volume_generation_and_preserves_capacity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        let mut def = projected_definition("vm-a");
        def.storage[0].attachment_id = "disk-qual-1203-a".to_string();
        def.storage[0].storage_ref = "vol-data".to_string();
        def.storage[0].size_bytes = Some(134_217_728);
        def.networks.clear();

        let mut cache = NodeCache::new("node-1");
        cache.project_vm(&def, "1".to_string(), "core".to_string());
        cache.record_observed_volume_generation("vol-data", "1798469166570");
        let mut value = serde_json::to_value(&cache).unwrap();
        // Exact live legacy shape: volume fragment omitted, orphan
        // volume_generations entry, node-bound observation, cached capacity.
        value["volume_generations"] = serde_json::json!({
            "vol-data": "1798469166570"
        });
        assert!(value["volume_fragments"].as_object().unwrap().is_empty());
        write_raw_cache(&path, &value);

        let (loaded, upgraded) = NodeCache::load_with_projection_upgrade(&path)
            .await
            .expect("known legacy shape upgrades instead of failing");
        assert!(upgraded);
        assert!(
            loaded.volume_generations.is_empty(),
            "the fragment-less generation entry is removed, not paired with a fabricated fragment"
        );
        assert!(loaded.volume_fragments.is_empty());
        assert_eq!(
            loaded.observed_volume_generation("vol-data"),
            Some("1798469166570"),
            "truthful generation evidence survives the upgrade"
        );
        let frag = loaded.get_fragment("vm", "vm-a").unwrap();
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        assert_eq!(spec.disks[0].size_bytes, Some(134_217_728));
        loaded.validate_projection_invariants().unwrap();

        loaded.save(&path).await.unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let plan = cellhv_nodecache_migration::plan(&bytes)
            .expect("normalized cache must plan cleanly for Core import");
        assert_eq!(plan.definitions().len(), 1);
        assert_eq!(
            plan.definitions()[0].storage[0].size_bytes,
            Some(134_217_728)
        );
        let reloaded = NodeCache::load(&path).await.unwrap();
        assert_eq!(
            reloaded.observed_volume_generation("vol-data"),
            Some("1798469166570")
        );
        let frag = reloaded.get_fragment("vm", "vm-a").unwrap();
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        assert_eq!(spec.disks[0].size_bytes, Some(134_217_728));
    }

    #[tokio::test]
    async fn load_upgrades_known_legacy_volume_pair_shapes_without_dropping_observed_state() {
        let dir = tempfile::tempdir().unwrap();

        // Fragment-only volume desired state from an old ApplyVolumeDesiredState.
        let fragment_only_path = dir.path().join("fragment-only.json");
        let mut cache = NodeCache::new("node-1");
        cache.store_fragment(
            "volume",
            "vol-only",
            axis_fragment("volume", "vol-only", "4"),
        );
        let mut value = serde_json::to_value(&cache).unwrap();
        value["volume_generations"]
            .as_object_mut()
            .unwrap()
            .remove("vol-only");
        write_raw_cache(&fragment_only_path, &value);
        let (loaded, upgraded) = NodeCache::load_with_projection_upgrade(&fragment_only_path)
            .await
            .unwrap();
        assert!(upgraded);
        assert_eq!(
            loaded
                .get_generation("volume", "vol-only")
                .map(String::as_str),
            Some("4")
        );
        assert_eq!(
            loaded
                .get_fragment("volume", "vol-only")
                .unwrap()
                .generation,
            "4"
        );
        assert!(loaded.volume_fragments.contains_key("vol-only"));
        assert_eq!(
            loaded.observed_delete_generation("vol-only"),
            None,
            "legacy fragment-only desired state must not satisfy delete equality"
        );
        assert!(
            !crate::telemetry::volume_states_for_tick_from_cache(&loaded).contains_key("vol-only"),
            "legacy fragment-only desired state must not emit Available telemetry"
        );
        loaded.validate_projection_invariants().unwrap();

        // A pre-fix resize projection advanced only the map, leaving the
        // fragment at the older generation. Load aligns the fragment to the
        // newer recorded map generation and preserves observed evidence.
        let lagged_path = dir.path().join("lagged.json");
        let mut cache = NodeCache::new("node-1");
        cache.store_fragment("volume", "vol-lag", axis_fragment("volume", "vol-lag", "2"));
        cache.record_observed_volume_generation("vol-lag", "5");
        let mut value = serde_json::to_value(&cache).unwrap();
        value["volume_generations"]["vol-lag"] = serde_json::json!("5");
        write_raw_cache(&lagged_path, &value);
        let (loaded, upgraded) = NodeCache::load_with_projection_upgrade(&lagged_path)
            .await
            .unwrap();
        assert!(upgraded);
        assert_eq!(
            loaded
                .get_generation("volume", "vol-lag")
                .map(String::as_str),
            Some("5")
        );
        assert_eq!(
            loaded.get_fragment("volume", "vol-lag").unwrap().generation,
            "5"
        );
        assert_eq!(loaded.observed_volume_generation("vol-lag"), Some("5"));
        loaded.validate_projection_invariants().unwrap();

        // A healthy cache (paired axes + independent observed evidence) loads
        // unchanged and reports no rewrite.
        let healthy_path = dir.path().join("healthy.json");
        let mut healthy = NodeCache::new("node-1");
        healthy.store_fragment("vm", "vm-1", vm_fragment("vm-1", "5"));
        healthy.store_fragment("volume", "vol-1", axis_fragment("volume", "vol-1", "5"));
        healthy.store_fragment("network", "net-1", axis_fragment("network", "net-1", "5"));
        healthy.record_observed_volume_generation("vol-1", "7");
        healthy.save(&healthy_path).await.unwrap();
        let before = std::fs::read(&healthy_path).unwrap();
        let (loaded, upgraded) = NodeCache::load_with_projection_upgrade(&healthy_path)
            .await
            .unwrap();
        assert!(!upgraded);
        assert_eq!(loaded.observed_volume_generation("vol-1"), Some("7"));
        assert_eq!(
            loaded.get_generation("volume", "vol-1").map(String::as_str),
            Some("5")
        );
        assert_eq!(std::fs::read(&healthy_path).unwrap(), before);
    }

    #[tokio::test]
    async fn malformed_projection_cache_is_rejected_fail_closed_without_rewrite() {
        async fn write_raw_and_load(
            value: &serde_json::Value,
        ) -> Result<(NodeCache, bool), ChvError> {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("cache.json");
            write_raw_cache(&path, value);
            let before = std::fs::read(&path).unwrap();
            let result = NodeCache::load_with_projection_upgrade(&path).await;
            assert_eq!(
                std::fs::read(&path).unwrap(),
                before,
                "a rejected cache must not be rewritten"
            );
            result
        }

        let base = || NodeCache::new("node-1");

        // Orphan generation on vm/network axes.
        let mut value = serde_json::to_value(base()).unwrap();
        value["vm_generations"]["vm-orphan"] = serde_json::json!("1");
        let error = write_raw_and_load(&value).await.unwrap_err();
        assert!(
            matches!(&error, ChvError::InvalidArgument { reason, .. } if reason.contains("vm_fragments and vm_generations")),
            "unexpected error: {error}"
        );

        let mut value = serde_json::to_value(base()).unwrap();
        value["network_generations"]["net-orphan"] = serde_json::json!("1");
        let error = write_raw_and_load(&value).await.unwrap_err();
        assert!(
            matches!(&error, ChvError::InvalidArgument { reason, .. } if reason.contains("network_fragments and network_generations")),
            "unexpected error: {error}"
        );

        // Fragment-only vm axis is not a known upgrade shape: reject.
        let mut cache = base();
        cache.store_fragment("vm", "vm-1", vm_fragment("vm-1", "5"));
        let mut value = serde_json::to_value(&cache).unwrap();
        value["vm_generations"]
            .as_object_mut()
            .unwrap()
            .remove("vm-1");
        let error = write_raw_and_load(&value).await.unwrap_err();
        assert!(
            matches!(&error, ChvError::InvalidArgument { reason, .. } if reason.contains("vm_fragments and vm_generations")),
            "unexpected error: {error}"
        );

        // A volume map entry older than its fragment is not the known lagged
        // legacy shape; fail closed instead of regressing the fragment.
        let mut cache = base();
        cache.store_fragment(
            "volume",
            "vol-older-map",
            axis_fragment("volume", "vol-older-map", "9"),
        );
        let mut value = serde_json::to_value(&cache).unwrap();
        value["volume_generations"]["vol-older-map"] = serde_json::json!("8");
        let error = write_raw_and_load(&value).await.unwrap_err();
        assert!(
            matches!(&error, ChvError::InvalidArgument { reason, .. } if reason.contains("volume fragment vol-older-map generation mismatch")),
            "unexpected error: {error}"
        );

        // Identity/kind mismatch is rejected.
        let mut cache = base();
        cache.store_fragment("vm", "vm-1", vm_fragment("vm-1", "5"));
        let mut value = serde_json::to_value(&cache).unwrap();
        value["vm_fragments"]["vm-1"]["kind"] = serde_json::json!("volume");
        let error = write_raw_and_load(&value).await.unwrap_err();
        assert!(
            matches!(&error, ChvError::InvalidArgument { reason, .. } if reason.contains("identity or kind mismatch")),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn save_rejects_malformed_in_memory_projection_invariants() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        let mut cache = NodeCache::new("node-1");
        cache
            .volume_generations
            .insert("vol-orphan".to_string(), "1".to_string());
        let error = cache.save(&path).await.unwrap_err();
        assert!(
            matches!(&error, ChvError::InvalidArgument { reason, .. } if reason.contains("volume_fragments and volume_generations")),
            "unexpected error: {error}"
        );
        assert!(
            !path.exists(),
            "a failed validation must not leave a cache document"
        );
    }

    #[tokio::test]
    async fn rebuild_and_reload_preserve_cached_disk_capacity_for_matching_attachment() {
        use cellhv_core_types::StorageAttachmentRef;
        let disk =
            |attachment_id: &str, volume_id: &str, size_bytes: Option<u64>| StorageAttachmentRef {
                attachment_id: attachment_id.to_string(),
                storage_ref: volume_id.to_string(),
                read_only: false,
                size_bytes,
                seed_from: None,
                backend_class: Some("local".to_string()),
                nfs_mount_path: None,
                nfs_fsid: None,
                image_type: Some("raw".to_string()),
                migratable: None,
                direct: None,
                locator: None,
                qos: None,
            };
        let mut def = projected_definition("vm-a");
        def.storage = vec![
            disk("disk-qual-1203-a", "vol-a", None),
            disk("disk-qual-1203-b", "vol-b", Some(4096)),
        ];
        let mut cache = NodeCache::new("node-1");
        cache.project_vm(&def, "1".to_string(), "core".to_string());
        assert!(cache.project_resize_volume_capacity("vol-a", Some("vm-a"), 134_217_728));
        cache.record_observed_volume_generation("vol-a", "1798469166570");
        cache.validate_projection_invariants().unwrap();

        // Restart rebuild sees Core storage with no size_bytes (the live
        // defect). The matching attachment keeps its cached capacity; a disk
        // whose attachment identity changed gets no carried capacity.
        let mut restart_def = def.clone();
        restart_def.storage[0].size_bytes = None;
        restart_def.storage[1].attachment_id = "disk-qual-1203-b-changed".to_string();
        restart_def.storage[1].size_bytes = None;
        cache.rebuild_from_core(&[restart_def]);
        cache.validate_projection_invariants().unwrap();
        let frag = cache.get_fragment("vm", "vm-a").unwrap();
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        assert_eq!(spec.disks[0].size_bytes, Some(134_217_728));
        assert_eq!(
            spec.disks[1].size_bytes, None,
            "changed attachment identity must not inherit another disk's capacity"
        );
        assert_eq!(
            cache.observed_volume_generation("vol-a"),
            Some("1798469166570")
        );

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        cache.save(&path).await.unwrap();
        let mut reloaded = NodeCache::load(&path).await.unwrap();
        reloaded.validate_projection_invariants().unwrap();
        assert_eq!(
            reloaded.observed_volume_generation("vol-a"),
            Some("1798469166570")
        );
        let frag = reloaded.get_fragment("vm", "vm-a").unwrap();
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        assert_eq!(spec.disks[0].size_bytes, Some(134_217_728));
        assert_eq!(spec.disks[1].size_bytes, None);

        // Core's explicit size is authoritative over cached evidence.
        let mut explicit_def = def.clone();
        explicit_def.storage[0].size_bytes = Some(268_435_456);
        reloaded.rebuild_from_core(&[explicit_def]);
        let frag = reloaded.get_fragment("vm", "vm-a").unwrap();
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        assert_eq!(spec.disks[0].size_bytes, Some(268_435_456));

        // A disk removed from Core does not resurrect from cached capacity.
        let mut removed_def = def.clone();
        removed_def.storage.remove(0);
        reloaded.rebuild_from_core(&[removed_def]);
        let frag = reloaded.get_fragment("vm", "vm-a").unwrap();
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        assert_eq!(spec.disks.len(), 1);
        assert_eq!(spec.disks[0].volume_id, "vol-b");
    }
    #[tokio::test]
    async fn forget_volume_scrubs_deleted_disks_from_vm_fragments_and_capacity() {
        let mut def = projected_definition("vm-a");
        def.storage[0].storage_ref = "vol-del".to_string();
        def.storage[0].attachment_id = "disk-del".to_string();
        def.storage[0].size_bytes = Some(134_217_728);
        let mut keep = def.storage[0].clone();
        keep.storage_ref = "vol-keep".to_string();
        keep.attachment_id = "disk-keep".to_string();
        keep.size_bytes = Some(4096);
        def.storage.push(keep);

        let mut cache = NodeCache::new("node-1");
        cache.project_vm(&def, "1".to_string(), "core".to_string());
        cache.forget_volume("vol-del");

        let frag = cache.get_fragment("vm", "vm-a").unwrap();
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        assert_eq!(spec.disks.len(), 1, "deleted volume disk must be scrubbed");
        assert_eq!(spec.disks[0].volume_id, "vol-keep");
        assert_eq!(spec.disks[0].size_bytes, Some(4096));
        cache.validate_projection_invariants().unwrap();

        // A later rebuild that sees the same deleted volume/attachment id with
        // Core omitting capacity must not resurrect the stale cached size.
        let mut restart = def.clone();
        restart.storage[0].size_bytes = None;
        cache.rebuild_from_core(&[restart]);
        let frag = cache.get_fragment("vm", "vm-a").unwrap();
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        let deleted = spec
            .disks
            .iter()
            .find(|disk| disk.volume_id == "vol-del")
            .expect("Core still attaches the volume id");
        assert_eq!(
            deleted.size_bytes, None,
            "scrubbed capacity must not be reused for the same id"
        );
    }

    #[test]
    fn store_fragment_and_project_vm_reject_lower_generation_regression() {
        let mut cache = NodeCache::new("node-1");
        for (kind, id) in [("vm", "vm-1"), ("volume", "vol-1"), ("network", "net-1")] {
            cache.store_fragment(kind, id, axis_fragment(kind, id, "5"));
            let mut stale = axis_fragment(kind, id, "4");
            stale.spec_json = b"{\"stale\":true}".to_vec();
            stale.updated_at = "stale".to_string();
            cache.store_fragment(kind, id, stale);
            assert_eq!(
                cache.get_generation(kind, id).map(String::as_str),
                Some("5"),
                "{kind} lower-generation store_fragment must not regress the paired map"
            );
            let fragment = cache.get_fragment(kind, id).unwrap();
            assert_eq!(
                fragment.generation, "5",
                "{kind} lower-generation store_fragment must not regress the fragment"
            );
            assert_ne!(
                fragment.spec_json,
                b"{\"stale\":true}".to_vec(),
                "{kind} stale fragment payload must be a complete no-op"
            );
        }
        cache.validate_projection_invariants().unwrap();

        let mut newer = projected_definition("vm-stale-create");
        newer.storage[0].attachment_id = "disk-new".to_string();
        newer.storage[0].storage_ref = "vol-new".to_string();
        assert!(
            cache.project_vm_with_generation(
                &newer,
                "10".to_string(),
                "t1".to_string(),
                "cp".to_string(),
            ),
            "newer projection applies"
        );
        let before_spec = cache
            .get_fragment("vm", "vm-stale-create")
            .unwrap()
            .spec_json
            .clone();
        let before_volumes = cache
            .vm_attachment_state("vm-stale-create")
            .unwrap()
            .volume_ids
            .clone();
        let before_observed_power = cache
            .vm_power_state_evidence("vm-stale-create")
            .unwrap()
            .observed_power_state
            .clone();

        let mut stale = projected_definition("vm-stale-create");
        stale.compute = cellhv_core_types::ComputeSpec::new(1, 512).unwrap();
        stale.storage[0].attachment_id = "disk-stale".to_string();
        stale.storage[0].storage_ref = "vol-stale".to_string();
        stale.observed_power_state = cellhv_core_types::ObservedPowerState::Stopped;
        stale.requested_power_state = cellhv_core_types::RequestedPowerState::Stopped;
        assert!(
            !cache.project_vm_with_generation(
                &stale,
                "9".to_string(),
                "t2".to_string(),
                "cp".to_string(),
            ),
            "lower-generation projection must report no-op so callers do not save as refreshed"
        );

        assert_eq!(
            cache
                .get_generation("vm", "vm-stale-create")
                .map(String::as_str),
            Some("10")
        );
        let fragment = cache.get_fragment("vm", "vm-stale-create").unwrap();
        assert_eq!(fragment.generation, "10");
        assert_eq!(
            fragment.spec_json, before_spec,
            "stale CreateVm projection must not overwrite the newer spec"
        );
        assert_eq!(
            cache
                .vm_attachment_state("vm-stale-create")
                .unwrap()
                .volume_ids,
            before_volumes,
            "stale CreateVm projection must not replace attachments"
        );
        assert_eq!(
            cache
                .vm_power_state_evidence("vm-stale-create")
                .unwrap()
                .observed_power_state,
            before_observed_power,
            "stale CreateVm projection must not overwrite power evidence"
        );
    }
    #[test]
    fn projected_unreserved_vm_spec_omits_reservation_and_imports_unreserved() {
        let mut def = projected_definition("vm-unreserved");
        def.networks.clear();
        let mut cache = NodeCache::new("node-1");
        cache.project_vm(&def, "1700000000000".to_string(), "requester".to_string());
        let frag = cache.get_fragment("vm", "vm-unreserved").unwrap();
        let projected: serde_json::Value = serde_json::from_slice(&frag.spec_json).unwrap();
        assert!(projected.get("max_vcpus").is_none());
        assert!(projected.get("max_memory_bytes").is_none());
        assert!(projected.get("memory_hotplug_method").is_none());
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        assert_eq!(spec.max_vcpus, None);
        assert_eq!(spec.max_memory_bytes, None);
        assert_eq!(spec.memory_hotplug_method, None);

        let bytes = serde_json::to_vec(&cache).unwrap();
        let plan = cellhv_nodecache_migration::plan(&bytes).unwrap();
        let imported = &plan.definitions()[0];
        assert_eq!(imported.compute.max_vcpus, None);
        assert_eq!(imported.compute.max_memory_bytes, None);
        assert_eq!(imported.compute.memory_hotplug_method, None);
        assert!(!imported.compute.has_reservation());
    }
}

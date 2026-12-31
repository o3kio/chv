use clap::Subcommand;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncWrite, AsyncWriteExt};

use crate::client::{BffClient, CliError, ConsoleWebSocket};
use crate::confirmation::Confirmation;
use crate::output::{self, OutputFormat};

#[derive(Subcommand)]
pub enum VmCommands {
    /// List virtual machines (optionally filtered)
    List {
        /// Filter by power state (maps to BFF `filters.powerState`)
        #[arg(long)]
        state: Option<String>,
        /// Filter by placement/observed node id (maps to BFF `filters.nodeId`)
        #[arg(long)]
        node: Option<String>,
        /// Search VM id/name/node (maps to BFF `filters.query`)
        #[arg(long)]
        name: Option<String>,
        /// Filter by VM label (`key` or `key=value`; maps to BFF
        /// `filters.label`)
        #[arg(long, value_name = "KEY[=VALUE]")]
        label: Option<String>,
    },
    /// Get details of a specific VM
    #[command(alias = "show")]
    Get {
        /// VM identifier
        vm_id: String,
    },
    /// Create a new virtual machine
    Create {
        /// Name for the new VM
        name: String,
        /// Number of vCPUs
        #[arg(long)]
        cpu: Option<u32>,
        /// Memory size (e.g. "2G", "512M")
        #[arg(long)]
        memory: Option<String>,
        /// Base image to use
        #[arg(long)]
        image: Option<String>,
        /// Network to attach
        #[arg(long)]
        network: Option<String>,
        /// Placement node. With `--placement explicit` (or no policy) this
        /// names the target; omit it to let the control plane place
        /// implicitly when exactly one node is schedulable.
        #[arg(long)]
        node: Option<String>,
        /// Placement policy: `explicit` (default when `--node` is given) or
        /// `least-allocated` (derived, lowest committed ratio, tie-break by
        /// node id). With more than one schedulable node, give `--node` or
        /// `--placement least-allocated`; otherwise the request is refused.
        #[arg(long)]
        placement: Option<String>,
        /// Hard anti-affinity group: no two members share a node
        #[arg(long)]
        anti_affinity_group: Option<String>,
        /// Boot volume storage class (local, iscsi, ceph, lvm, nfs) — validated
        /// against the same shared vocabulary the BFF checks (#372 DP9)
        #[arg(long)]
        storage_class: Option<String>,
        /// Boot volume size in GiB (#372 DP9)
        #[arg(long)]
        disk_size_gb: Option<i64>,
        /// Cloud-init userdata, or `@file` to read it from a file (#372 DP9)
        #[arg(long)]
        cloud_init: Option<String>,
        /// Boot mode: `firmware` (default) or `direct-kernel` (ADR-022).
        /// Firmware boot remains the default; direct kernel requires an image
        /// with a verified boot artifact set prepared.
        #[arg(long, value_name = "MODE")]
        boot_mode: Option<String>,
        /// Direct-kernel command line (required with `--boot-mode direct-kernel`;
        /// forbidden otherwise). Kernel/initramfs/firmware host paths are not
        /// accepted by the API.
        #[arg(long, value_name = "CMDLINE")]
        cmdline: Option<String>,
        /// Enable the opt-in virtio-balloon device (target size defaults to 0)
        #[arg(long)]
        balloon: bool,
        /// Enable virtio-balloon with this initial target size, e.g. "256M"
        #[arg(long, value_name = "SIZE")]
        balloon_size: Option<String>,
        /// Disable balloon deflation on guest OOM (default: enabled)
        #[arg(long)]
        balloon_no_deflate_on_oom: bool,
        /// Disable balloon free-page reporting (default: enabled)
        #[arg(long)]
        balloon_no_free_page_reporting: bool,
    },
    /// Start a virtual machine
    Start {
        /// VM identifier
        vm_id: String,
    },
    /// Stop a virtual machine
    Stop {
        /// VM identifier
        vm_id: String,
    },
    /// Reboot a virtual machine (alias: restart)
    #[command(alias = "restart")]
    Reboot {
        /// VM identifier
        vm_id: String,
    },
    /// Delete a virtual machine
    Delete {
        /// VM identifier
        vm_id: String,
    },
    /// Inject a non-maskable interrupt (NMI) into a running VM
    ///
    /// Diagnostic only: this may crash the guest OS. It does not reboot or
    /// recover the VM. Requires admin privileges and confirmation.
    Nmi {
        /// VM identifier
        vm_id: String,
    },
    /// Retarget a running VM's configured virtio-balloon device
    ///
    /// Admin-only and audited. The VM must already have been created with a
    /// balloon device; the target must stay below configured VM memory.
    Balloon {
        /// VM identifier
        vm_id: String,
        /// New balloon target size, e.g. "256M" (0 releases the target)
        #[arg(long, value_name = "SIZE")]
        size: String,
        /// Optional caller-supplied idempotency key; reuse it to replay an
        /// exact retry safely
        #[arg(long, value_name = "ID")]
        operation_id: Option<String>,
    },
    /// Migrate a VM to another node
    Migrate {
        /// VM identifier
        vm_id: String,
        /// Target node ID
        #[arg(long)]
        to: String,
        /// Required: pause the VM for the full transfer (stop-the-world).
        /// Live migration is disabled until #394 is proven; omitting this
        /// flag fails closed without sending a request.
        #[arg(long)]
        pause_first: bool,
        /// Optional advanced CHV v53 migration maximum downtime in
        /// milliseconds (>= 1; default 300 when omitted).
        #[arg(long, value_name = "MS")]
        downtime_ms: Option<u64>,
        /// Optional advanced CHV v53 migration timeout in seconds
        /// (>= 1; default 3600 when omitted; timeout_strategy is Cancel).
        #[arg(long, value_name = "SECONDS")]
        timeout_s: Option<u64>,
    },
    /// Update a VM's display name, description or labels
    ///
    /// Pass at least one of --name, --description, --clear-description,
    /// --label or --clear-labels. Repeated --label flags replace the label
    /// set. Use --clear-labels to remove all labels and --description ""
    /// (or --clear-description) to clear the description.
    Set {
        /// VM identifier
        vm_id: String,
        /// New display name (1-64 chars of [A-Za-z0-9 ._-])
        #[arg(long)]
        name: Option<String>,
        /// New description (pass an empty string to clear)
        #[arg(long)]
        description: Option<String>,
        /// Clear the VM description
        #[arg(long, conflicts_with = "description")]
        clear_description: bool,
        /// Set a label as KEY=VALUE (repeatable; replaces the label set)
        #[arg(long = "label", value_name = "KEY=VALUE")]
        labels: Vec<String>,
        /// Clear all VM labels
        #[arg(long, conflicts_with = "labels")]
        clear_labels: bool,
        /// Caller-observed desired generation for compare-and-swap
        #[arg(long, value_name = "GENERATION")]
        expected_generation: Option<u64>,
        /// Wait for the metadata update task to reach a terminal status
        #[arg(long)]
        wait: bool,
        /// Give up after this many seconds when --wait is set (default 900)
        #[arg(long, default_value_t = 900)]
        timeout: u64,
    },
    /// Resize a VM's resources
    ///
    /// Pass at least one of --cpu or --memory. An omitted dimension is left
    /// unchanged (the server resolves it from the VM's current desired state).
    Resize {
        /// VM identifier
        vm_id: String,
        /// New vCPU count (omitted: left unchanged)
        #[arg(long)]
        cpu: Option<u32>,
        /// New memory size, e.g. "4G" (omitted: left unchanged)
        #[arg(long)]
        memory: Option<String>,
        /// New virtio-balloon target size, e.g. "256M". Requires a VM created
        /// with a balloon; cannot be combined with --cpu/--memory. Admin-only
        /// audited live mutation; routes through the balloon mutation action.
        #[arg(long, value_name = "SIZE", conflicts_with_all = ["cpu", "memory"])]
        balloon_size: Option<String>,
    },
    /// Manage a VM's attached disks/volumes
    Disk {
        #[command(subcommand)]
        command: VmDiskCommands,
    },
    /// Manage a VM's network interfaces (NICs)
    ///
    /// The BFF/Core network attachment operations are stopped-VM only; online
    /// NIC hot-plug is not exposed.
    Nic {
        #[command(subcommand)]
        command: VmNicCommands,
    },
    /// Manage a VM's ISO media (read-only raw disk) attachments
    ///
    /// Attach/detach are stopped-VM only and update next-boot configuration.
    /// There is no ATAPI/CD-ROM device, no guest eject signal, and detach
    /// never deletes the host file.
    Iso {
        #[command(subcommand)]
        command: VmIsoCommands,
    },
    /// Manage a VM's firmware boot-order hint (storage/media attachment ids)
    ///
    /// Stopped firmware-boot VMs only. The order is a next-boot configuration
    /// hint; it is not a guarantee that firmware boots from a specific device.
    /// Direct-kernel boot and network/PXE entries are not eligible.
    BootOrder {
        #[command(subcommand)]
        command: VmBootOrderCommands,
    },
    /// Manage VM snapshots
    Snapshot {
        #[command(subcommand)]
        command: VmSnapshotCommands,
    },
    /// Attach to a VM's serial console over the node agent WebSocket
    ///
    /// Interactive only: detach with Ctrl-] (0x1D). Refused with
    /// --output json|yaml because the stream is raw PTY data.
    Console {
        /// VM identifier
        vm_id: String,
    },
    /// Show a VM's serial console boot log (optionally poll for changes)
    BootLog {
        /// VM identifier
        vm_id: String,
        /// Poll for new/changed output until Ctrl-C (polling, not streaming)
        #[arg(long)]
        follow: bool,
        /// Poll interval in seconds when --follow is set (default 2)
        #[arg(long, default_value_t = 2)]
        interval: u64,
    },
    /// Import a VM from a qcow2 disk image
    Import {
        /// Name for the imported VM
        name: String,
        /// Path to the qcow2 disk image file
        #[arg(long)]
        file: String,
    },
}

#[derive(Subcommand)]
pub enum VmDiskCommands {
    /// List volumes attached to a VM
    List {
        /// VM identifier
        vm_id: String,
    },
    /// Create a standalone data volume on the VM's node and attach it
    Add {
        /// VM identifier
        vm_id: String,
        /// New volume capacity in GiB (1..=65536)
        #[arg(long, value_name = "GIB")]
        size: i64,
        /// Storage class (local, iscsi, ceph, lvm, nfs)
        #[arg(long, value_name = "CLASS")]
        class: Option<String>,
        /// Volume display name (default: <vm_id>-disk)
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// #1258: sustained bandwidth cap in bytes/second
        #[arg(long, value_name = "BYTES_PER_SEC")]
        max_bytes_per_sec: Option<i64>,
        /// #1258: sustained I/O operations cap per second
        #[arg(long, value_name = "IOPS")]
        max_iops: Option<i64>,
        /// #1258: optional one-time bandwidth burst in bytes (requires --max-bytes-per-sec)
        #[arg(long, value_name = "BYTES")]
        max_bytes_burst: Option<i64>,
        /// #1258: optional one-time operations burst (requires --max-iops)
        #[arg(long, value_name = "IOPS")]
        max_iops_burst: Option<i64>,
        /// Wait for the create and attach tasks to finish (one shared deadline)
        #[arg(long)]
        wait: bool,
        /// Give up after this many seconds when --wait is set (default 900)
        #[arg(long, default_value_t = 900)]
        timeout: u64,
    },
    /// Attach an existing volume to a VM
    Attach {
        /// VM identifier
        vm_id: String,
        /// Volume identifier
        volume_id: String,
        /// Wait for the attach task to reach a terminal status
        #[arg(long)]
        wait: bool,
        /// Give up after this many seconds when --wait is set (default 900)
        #[arg(long, default_value_t = 900)]
        timeout: u64,
    },
    /// Detach a volume from a VM (destructive confirmation required)
    Detach {
        /// VM identifier
        vm_id: String,
        /// Volume identifier
        volume_id: String,
        /// Wait for the detach task to reach a terminal status
        #[arg(long)]
        wait: bool,
        /// Give up after this many seconds when --wait is set (default 900)
        #[arg(long, default_value_t = 900)]
        timeout: u64,
    },
    /// Resize a volume attached to a stopped VM (offline growth) or, with
    /// explicit capability-gated online intent, to a strictly Running VM
    ///
    /// Routes to the existing volume resize mutation (`POST /v1/volumes/mutate`,
    /// action `resize`). Core-managed offline resize is qualified only for local
    /// raw data volumes, growth-only, and requires a positive expected
    /// generation; the attached VM must be proven Stopped. `--online` requires
    /// the durable `--attachment-id` and fails closed unless the owning node
    /// durably advertises `online-volume-resize` for that Running VM.
    Resize {
        /// VM identifier the volume is attached to
        vm_id: String,
        /// Volume identifier
        volume_id: String,
        /// New capacity in GiB (growth-only; 1..=65536)
        #[arg(long, value_name = "GIB")]
        size: i64,
        /// Caller-observed volume desired generation (must be positive)
        #[arg(long, value_name = "GENERATION")]
        expected_generation: u64,
        /// #1203: request online growth for the attached running VM. Fails
        /// closed unless the durable online_resize_gate is supported.
        #[arg(long)]
        online: bool,
        /// #1203: durable attachment identity (required with --online; never
        /// derived from the volume id)
        #[arg(long, value_name = "ID")]
        attachment_id: Option<String>,
        /// Wait for the resize task to reach a terminal status
        #[arg(long)]
        wait: bool,
        /// Give up after this many seconds when --wait is set (default 900)
        #[arg(long, default_value_t = 900)]
        timeout: u64,
    },
}

#[derive(Subcommand)]
pub enum VmNicCommands {
    /// List NIC attachments on a VM
    List {
        /// VM identifier
        vm_id: String,
    },
    /// Attach a NIC to a stopped VM
    ///
    /// Posts to `POST /v1/vms/nics/attach`. When `--attachment-id` is omitted
    /// the server allocates a one-shot attachment id (a lost-response retry
    /// may allocate a new suffix - inspect `vm nic list` before retrying);
    /// when `--mac` is omitted the server derives the MAC/IPAM addressing.
    /// Running-VM live NIC hot-plug is not exposed.
    Add {
        /// VM identifier
        vm_id: String,
        /// Network identifier
        #[arg(long, value_name = "NETWORK")]
        network: String,
        /// Optional MAC address (colon-separated; canonicalized locally)
        #[arg(long, value_name = "MAC")]
        mac: Option<String>,
        /// Optional explicit attachment id for retry-safe idempotency.
        /// Omitting it is a one-shot server allocation: a lost-response retry
        /// may allocate a new suffix, so inspect `vm nic list` before retrying.
        #[arg(long, value_name = "ID")]
        attachment_id: Option<String>,
        /// Wait for the attach task to reach a terminal status
        #[arg(long)]
        wait: bool,
        /// Give up after this many seconds when --wait is set (default 900)
        #[arg(long, default_value_t = 900)]
        timeout: u64,
    },
    /// Remove a NIC from a VM (destructive confirmation required)
    Remove {
        /// VM identifier
        vm_id: String,
        /// Network attachment identifier (`nic_id` from `vm nic list`)
        attachment_id: String,
        /// Wait for the detach task to reach a terminal status
        #[arg(long)]
        wait: bool,
        /// Give up after this many seconds when --wait is set (default 900)
        #[arg(long, default_value_t = 900)]
        timeout: u64,
    },
    /// Replace a NIC's network in one operation
    ///
    /// Posts to `POST /v1/vms/nics/replace` as a single mutation; it never
    /// chains a separate detach and attach. Running-VM live NIC changes are
    /// not exposed.
    Set {
        /// VM identifier
        vm_id: String,
        /// Network attachment identifier (`nic_id` from `vm nic list`)
        attachment_id: String,
        /// Replacement network identifier
        #[arg(long, value_name = "NETWORK")]
        network: String,
        /// Wait for the replace task to reach a terminal status
        #[arg(long)]
        wait: bool,
        /// Give up after this many seconds when --wait is set (default 900)
        #[arg(long, default_value_t = 900)]
        timeout: u64,
    },
}

#[derive(Subcommand)]
pub enum VmIsoCommands {
    /// Attach approved ISO media (read-only raw disk) to a stopped VM
    ///
    /// Posts to `POST /v1/vms/iso-media/attach`. The node runtime validates
    /// the path against its configured media roots at execution time; an
    /// administrator must register/approve the media first.
    Attach {
        /// VM identifier
        vm_id: String,
        /// Absolute host path to the ISO media file
        source_path: String,
        /// Optional explicit attachment id for retry-safe idempotency
        #[arg(long, value_name = "ID")]
        attachment_id: Option<String>,
        /// Caller-observed VM desired generation (must be positive)
        #[arg(long, value_name = "GENERATION")]
        expected_generation: Option<u64>,
        /// Wait for the operation to reach a terminal status
        #[arg(long)]
        wait: bool,
        /// Give up after this many seconds when --wait is set (default 900)
        #[arg(long, default_value_t = 900)]
        timeout: u64,
    },
    /// Detach ISO media from next-boot configuration (destructive confirmation
    /// required; never deletes the host file)
    Detach {
        /// VM identifier
        vm_id: String,
        /// ISO media attachment identifier (`attachment_id`)
        attachment_id: String,
        /// Caller-observed VM desired generation (must be positive)
        #[arg(long, value_name = "GENERATION")]
        expected_generation: Option<u64>,
        /// Wait for the operation to reach a terminal status
        #[arg(long)]
        wait: bool,
        /// Give up after this many seconds when --wait is set (default 900)
        #[arg(long, default_value_t = 900)]
        timeout: u64,
    },
}

#[derive(Subcommand)]
pub enum VmBootOrderCommands {
    /// Show the VM's current boot-order hint and media/boot gate state
    Show {
        /// VM identifier
        vm_id: String,
    },
    /// Set the firmware boot-order hint to a comma-separated attachment id list
    Set {
        /// VM identifier
        vm_id: String,
        /// Comma-separated storage/media attachment ids in boot order
        attachment_ids: String,
        /// Caller-observed VM desired generation (must be positive)
        #[arg(long, value_name = "GENERATION")]
        expected_generation: Option<u64>,
        /// Wait for the operation to reach a terminal status
        #[arg(long)]
        wait: bool,
        /// Give up after this many seconds when --wait is set (default 900)
        #[arg(long, default_value_t = 900)]
        timeout: u64,
    },
    /// Clear the firmware boot-order hint
    Clear {
        /// VM identifier
        vm_id: String,
        /// Caller-observed VM desired generation (must be positive)
        #[arg(long, value_name = "GENERATION")]
        expected_generation: Option<u64>,
        /// Wait for the operation to reach a terminal status
        #[arg(long)]
        wait: bool,
        /// Give up after this many seconds when --wait is set (default 900)
        #[arg(long, default_value_t = 900)]
        timeout: u64,
    },
}

#[derive(Subcommand)]
pub enum VmSnapshotCommands {
    /// List snapshots for a VM
    List {
        /// VM identifier
        vm_id: String,
    },
    /// Create a VM snapshot
    Create {
        /// VM identifier
        vm_id: String,
        /// Snapshot name
        #[arg(long)]
        name: String,
        /// Optional snapshot description
        #[arg(long)]
        description: Option<String>,
        /// Wait for the snapshot creation task to reach a terminal status
        #[arg(long)]
        wait: bool,
        /// Give up after this many seconds when --wait is set (default 900)
        #[arg(long, default_value_t = 900)]
        timeout: u64,
    },
    /// Restore a VM snapshot (destructive: replaces current VM state)
    Restore {
        /// Snapshot identifier
        snapshot_id: String,
        /// Caller-observed VM desired generation (required by Core-managed
        /// restore; read it from `chvctl vm get <vm_id>`)
        #[arg(long, value_name = "GENERATION")]
        expected_generation: Option<u64>,
        /// Pre-fault guest memory during restore (Cloud Hypervisor v53
        /// `prefault`). Omitted means the CHV default `false`; cannot be
        /// combined with `--memory-restore-mode OnDemand`.
        #[arg(long)]
        prefault: bool,
        /// Memory restore mode for Cloud Hypervisor v53: `Copy` (default) or
        /// `OnDemand`. OnDemand keeps the snapshot backing file in use while
        /// the restored VM runs, so deleting that snapshot is refused until
        /// the VM is stopped or deleted. Omitted preserves the default `Copy`.
        #[arg(long, value_name = "MODE")]
        memory_restore_mode: Option<String>,
        /// Wait for the restore task to reach a terminal status
        #[arg(long)]
        wait: bool,
        /// Give up after this many seconds when --wait is set (default 900)
        #[arg(long, default_value_t = 900)]
        timeout: u64,
    },
    /// Delete a VM snapshot (synchronous: artifact removal + row delete)
    Delete {
        /// Snapshot identifier
        snapshot_id: String,
        /// Present for wait-flag consistency; delete is synchronous and has
        /// no task id, so no polling is performed
        #[arg(long)]
        wait: bool,
        /// Give up after this many seconds when --wait is set (default 900);
        /// validated locally even though delete is synchronous
        #[arg(long, default_value_t = 900)]
        timeout: u64,
    },
}

/// Validate a `key` or `key=value` label filter against the shared bounded
/// label vocabulary. A malformed key is refused locally before any request.
fn validate_label_filter(label: &str) -> Result<(), CliError> {
    let (key, value) = match label.split_once('=') {
        Some((key, value)) => (key.trim(), Some(value.trim())),
        None => (label, None),
    };
    if key.is_empty() {
        return Err(CliError::Usage(format!(
            "invalid --label {label:?}: expected KEY or KEY=VALUE"
        )));
    }
    let mut probe = std::collections::BTreeMap::new();
    probe.insert(key.to_string(), value.unwrap_or("").to_string());
    cellhv_core_types::validate_vm_labels(&probe)
        .map_err(|e| CliError::Usage(format!("invalid --label {label:?}: {e}")))
}

/// Parse repeated `--label KEY=VALUE` flags into a validated label map.
fn parse_vm_labels(
    labels: &[String],
) -> Result<std::collections::BTreeMap<String, String>, CliError> {
    let mut parsed = std::collections::BTreeMap::new();
    for raw in labels {
        let (key, value) = raw.split_once('=').ok_or_else(|| {
            CliError::Usage(format!("invalid --label {raw:?}: expected KEY=VALUE"))
        })?;
        if key.is_empty() {
            return Err(CliError::Usage(format!(
                "invalid --label {raw:?}: label key must not be empty"
            )));
        }
        parsed.insert(key.to_string(), value.to_string());
    }
    cellhv_core_types::validate_vm_labels(&parsed)
        .map_err(|e| CliError::Usage(format!("invalid --label: {e}")))?;
    Ok(parsed)
}

/// Build the validated BFF `/v1/vms/metadata` request body for `vm set`.
fn build_vm_set_body(
    vm_id: &str,
    name: Option<String>,
    description: Option<String>,
    clear_description: bool,
    labels: &[String],
    clear_labels: bool,
    expected_generation: Option<u64>,
) -> Result<Value, CliError> {
    if vm_id.trim().is_empty() {
        return Err(CliError::Usage("vm_id must not be empty".into()));
    }
    if name.is_none()
        && description.is_none()
        && !clear_description
        && labels.is_empty()
        && !clear_labels
    {
        return Err(CliError::Usage(
            "vm set requires at least one of --name, --description, --clear-description, --label or --clear-labels".into(),
        ));
    }
    let mut body = serde_json::Map::new();
    body.insert("vm_id".into(), json!(vm_id));
    if let Some(name) = name {
        cellhv_core_types::validate_vm_display_name(&name)
            .map_err(|e| CliError::Usage(format!("invalid --name {name:?}: {e}")))?;
        body.insert("name".into(), json!(name));
    }
    if clear_description {
        body.insert("description".into(), Value::Null);
    } else if let Some(description) = description {
        if description.is_empty() {
            body.insert("description".into(), Value::Null);
        } else {
            cellhv_core_types::validate_vm_description(&description)
                .map_err(|e| CliError::Usage(format!("invalid --description: {e}")))?;
            body.insert("description".into(), json!(description));
        }
    }
    if clear_labels {
        body.insert("labels".into(), json!({}));
    } else if !labels.is_empty() {
        let parsed = parse_vm_labels(labels)?;
        body.insert("labels".into(), json!(parsed));
    }
    if let Some(expected) = expected_generation {
        if expected == 0 {
            return Err(CliError::Usage(
                "--expected-generation must be a positive integer".into(),
            ));
        }
        body.insert("expected_generation".into(), json!(expected));
    }
    Ok(Value::Object(body))
}

/// Build the BFF `/v1/vms` list request body using the exact filter keys the
/// UI/BFF contract accepts (`query`, `label`, `powerState`, `health`,
/// `nodeId`). `--label` is either `key` or `key=value`; the same shared
/// label validation the BFF/Core uses rejects malformed values locally.
fn build_vm_list_body(
    state: Option<String>,
    node: Option<String>,
    name: Option<String>,
    label: Option<String>,
) -> Result<Value, CliError> {
    let mut filters = serde_json::Map::new();
    if let Some(label) = label
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
    {
        validate_label_filter(&label)?;
        filters.insert("label".into(), json!(label));
    }
    if let Some(state) = state
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
    {
        filters.insert("powerState".into(), json!(state));
    }
    if let Some(node) = node.map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
        if !node.eq_ignore_ascii_case("all") {
            filters.insert("nodeId".into(), json!(node));
        }
    }
    if let Some(name) = name.map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
        filters.insert("query".into(), json!(name));
    }
    let mut body = serde_json::Map::new();
    if !filters.is_empty() {
        body.insert("filters".into(), Value::Object(filters));
    }
    Ok(Value::Object(body))
}

pub async fn execute(
    client: &BffClient,
    command: VmCommands,
    format: &OutputFormat,
) -> Result<(), CliError> {
    let confirmation = Confirmation::from_terminal(false);
    execute_with_confirmation(client, command, format, &confirmation).await
}

pub async fn execute_with_confirmation(
    client: &BffClient,
    command: VmCommands,
    format: &OutputFormat,
    confirmation: &Confirmation,
) -> Result<(), CliError> {
    match command {
        VmCommands::List {
            state,
            node,
            name,
            label,
        } => {
            let body = build_vm_list_body(state, node, name, label)?;
            let resp = client.post("/v1/vms", &body).await?;
            let items = resp
                .get("items")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            output::print_list(
                &items,
                &["vm_id", "name", "power_state", "node_id", "cpu", "memory"],
                format,
            )?;
        }
        VmCommands::Get { vm_id } => {
            let resp = client
                .post("/v1/vms/get", &json!({ "vm_id": vm_id }))
                .await?;
            output::print_value(&resp, format)?;
        }
        VmCommands::Create {
            name,
            cpu,
            memory,
            image,
            network,
            node,
            placement,
            anti_affinity_group,
            storage_class,
            disk_size_gb,
            cloud_init,
            boot_mode,
            cmdline,
            balloon,
            balloon_size,
            balloon_no_deflate_on_oom,
            balloon_no_free_page_reporting,
        } => {
            // Field names follow the BFF create_vm contract: cpu_count,
            // memory_bytes, image_ref, network_id (the legacy "cpu"/"memory"/
            // "image"/"network" spellings are not read by the handler and
            // were silently ignored, always creating a default-spec VM).
            // The #372 DP9 flags (node_id, storage_class, volume_size_gb,
            // cloud_init_userdata) map to the same handler's fields.
            let mut body = json!({ "name": name });
            if let Some(c) = cpu {
                body["cpu_count"] = json!(c);
            }
            if let Some(m) = memory {
                body["memory_bytes"] = json!(parse_size_bytes(&m)?);
            }
            if let Some(i) = image {
                body["image_ref"] = json!(i);
            }
            if let Some(n) = network {
                body["network_id"] = json!(n);
            }
            if let Some(n) = node {
                body["node_id"] = json!(n);
            }
            // Validate the policy client-side so the operator sees the exact
            // flag error without a round trip; the BFF re-validates.
            let policy = match placement.as_deref().map(str::trim) {
                None | Some("") => None,
                Some("explicit") => Some("explicit".to_string()),
                Some("least-allocated") => Some("least-allocated".to_string()),
                Some(other) => {
                    return Err(CliError::Parse(format!(
                        "invalid --placement {other:?}: must be 'explicit' or 'least-allocated'"
                    )))
                }
            };
            if policy.as_deref() == Some("explicit") && body.get("node_id").is_none() {
                return Err(CliError::Parse(
                    "--placement explicit requires --node".into(),
                ));
            }
            if policy.as_deref() == Some("least-allocated") && body.get("node_id").is_some() {
                return Err(CliError::Parse(
                    "--placement least-allocated does not accept --node; omit it or use --placement explicit".into(),
                ));
            }
            if policy.is_some() || anti_affinity_group.is_some() {
                let mut block = serde_json::Map::new();
                if let Some(policy) = policy {
                    block.insert("policy".into(), json!(policy));
                }
                if let Some(group) = anti_affinity_group {
                    let group = group.trim();
                    if group.is_empty() {
                        return Err(CliError::Parse(
                            "--anti-affinity-group must not be empty".into(),
                        ));
                    }
                    block.insert("anti_affinity_group".into(), json!(group));
                }
                body["placement"] = Value::Object(block);
            }
            if let Some(class) = storage_class {
                // Trim before validating AND before sending (review round
                // 1, parity with the BFF): the BFF trims the class before
                // its vocabulary check, so an untrimmed client-side
                // compare would over-reject (e.g. a shell tab-completion
                // trailing space) — same vocabulary, same rules both
                // sides.
                let class = class.trim();
                validate_storage_class(class)?;
                body["storage_class"] = json!(class);
            }
            if let Some(gb) = disk_size_gb {
                // Mirror the BFF's full 1..=64-TiB bound so the client
                // rejects with the same rule the server enforces
                // (review round 1); the server check stays
                // authoritative. The ceiling is the single shared
                // constant (`chv_hypervisor_api::resources::
                // MAX_VOLUME_BYTES` — the shared-vocabulary home
                // chvctl already imports for the class list, per the
                // #513 PR 3 consolidation; previously a local literal),
                // derived here into the GiB units this flag and the
                // BFF's `volume_size_gb` field use.
                const MAX_VOLUME_SIZE_GB: i64 =
                    chv_hypervisor_api::resources::MAX_VOLUME_BYTES / 1024 / 1024 / 1024;
                if gb <= 0 || gb > MAX_VOLUME_SIZE_GB {
                    return Err(CliError::Parse(format!(
                        "invalid --disk-size-gb {gb}: must be between 1 and {MAX_VOLUME_SIZE_GB} GiB (64 TiB)"
                    )));
                }
                body["volume_size_gb"] = json!(gb);
            }
            if let Some(userdata) = cloud_init {
                body["cloud_init_userdata"] = json!(resolve_cloud_init_userdata(&userdata)?);
            }
            // ADR-022 explicit boot selection. CLI spelling is `direct-kernel`;
            // the HTTP/JSON contract value is `direct_kernel`.
            if let Some(raw_mode) = boot_mode {
                let mode = match raw_mode.trim() {
                    "firmware" => "firmware",
                    "direct-kernel" => "direct_kernel",
                    other => {
                        return Err(CliError::Parse(format!(
                            "invalid --boot-mode {other:?}: must be 'firmware' or 'direct-kernel'"
                        )))
                    }
                };
                body["boot_mode"] = json!(mode);
            }
            if let Some(cmdline) = cmdline {
                if body.get("boot_mode").and_then(Value::as_str) != Some("direct_kernel") {
                    return Err(CliError::Parse(
                        "--cmdline requires --boot-mode direct-kernel".into(),
                    ));
                }
                cellhv_core_types::validate_boot_cmdline("cmdline", &cmdline)
                    .map_err(|e| CliError::Parse(format!("invalid --cmdline: {e}")))?;
                body["cmdline"] = json!(cmdline);
            }
            if body.get("boot_mode").and_then(Value::as_str) == Some("direct_kernel")
                && body.get("cmdline").is_none()
            {
                return Err(CliError::Parse(
                    "--boot-mode direct-kernel requires --cmdline".into(),
                ));
            }
            if balloon
                || balloon_size.is_some()
                || balloon_no_deflate_on_oom
                || balloon_no_free_page_reporting
            {
                if (balloon_no_deflate_on_oom || balloon_no_free_page_reporting)
                    && !balloon
                    && balloon_size.is_none()
                {
                    return Err(CliError::Parse(
                        "balloon feature flags require --balloon or --balloon-size".into(),
                    ));
                }
                let size_bytes = match balloon_size.as_deref() {
                    Some(raw) => {
                        let bytes = parse_size_bytes(raw)?;
                        if bytes < 0 {
                            return Err(CliError::Parse(format!(
                                "invalid --balloon-size {raw:?}: must be non-negative"
                            )));
                        }
                        bytes as u64
                    }
                    None => 0,
                };
                let config = chv_common::balloon::BalloonConfig {
                    enabled: true,
                    size_bytes,
                    deflate_on_oom: !balloon_no_deflate_on_oom,
                    free_page_reporting: !balloon_no_free_page_reporting,
                };
                config
                    .validate()
                    .map_err(|reason| CliError::Parse(format!("invalid balloon: {reason}")))?;
                body["balloon"] = serde_json::to_value(config)
                    .map_err(|e| CliError::Parse(format!("failed to encode balloon: {e}")))?;
            }
            let resp = client.post("/v1/vms/create", &body).await?;
            output::print_status(format, create_acceptance_line(&name, &resp)?);
            output::print_value(&resp, format)?;
        }
        VmCommands::Start { vm_id } => {
            let body = json!({ "vm_id": vm_id, "action": "start", "force": false });
            client.post("/v1/vms/mutate", &body).await?;
            output::print_status(format, format!("VM {vm_id} starting."));
        }
        VmCommands::Stop { vm_id } => {
            let body = json!({ "vm_id": vm_id, "action": "stop", "force": false });
            client.post("/v1/vms/mutate", &body).await?;
            output::print_status(format, format!("VM {vm_id} stopping."));
        }
        VmCommands::Reboot { vm_id } => {
            // The BFF mutation contract accepts "restart" (mapped to the
            // reboot_vm RPC); "reboot" is rejected as an invalid action.
            let body = json!({ "vm_id": vm_id, "action": "restart", "force": false });
            client.post("/v1/vms/mutate", &body).await?;
            output::print_status(format, format!("VM {vm_id} rebooting."));
        }
        VmCommands::Delete { vm_id } => {
            confirmation.confirm("delete VM", &vm_id)?;
            let body = json!({ "vm_id": vm_id });
            let resp = client.post("/v1/vms/delete", &body).await?;
            output::print_status(format, delete_acceptance_line(&vm_id, &resp)?);
            output::print_value(&resp, format)?;
        }
        VmCommands::Nmi { vm_id } => {
            eprintln!("{NMI_CRASH_WARNING}");
            confirmation.confirm("inject NMI into", &vm_id)?;
            let operation_id = generate_nmi_operation_id();
            let body = build_nmi_body(&vm_id, &operation_id);
            let resp = client.post("/v1/vms/mutate", &body).await?;
            output::print_status(format, nmi_acceptance_line(&vm_id, &operation_id, &resp)?);
            output::print_value(&resp, format)?;
        }
        VmCommands::Balloon {
            vm_id,
            size,
            operation_id,
        } => {
            let target = parse_balloon_size_arg(&size)?;
            let body = build_balloon_body(&vm_id, target, operation_id.as_deref())?;
            let resp = client.post("/v1/vms/mutate", &body).await?;
            output::print_status(format, balloon_acceptance_line(&vm_id, &resp)?);
            output::print_value(&resp, format)?;
        }
        VmCommands::Migrate {
            vm_id,
            to,
            pause_first,
            downtime_ms,
            timeout_s,
        } => {
            crate::commands::require_pause_first(pause_first)?;
            let mut body = json!({
                "vm_id": vm_id,
                "action": "migrate",
                "target_node_id": to,
                "pause_first": pause_first,
            });
            // Issue #1247: validate optional advanced tuning with the same
            // shared rules as CP/BFF; omit absent keys so the request body
            // stays byte-identical to the pre-#1247 shape.
            crate::commands::validate_migration_tuning(downtime_ms, timeout_s)?;
            if let Some(ms) = downtime_ms {
                body["downtime_ms"] = json!(ms);
            }
            if let Some(secs) = timeout_s {
                body["timeout_s"] = json!(secs);
            }
            client.post("/v1/vms/mutate", &body).await?;
            output::print_status(format, format!("VM {vm_id} migrating to node {to}."));
        }
        VmCommands::Set {
            vm_id,
            name,
            description,
            clear_description,
            labels,
            clear_labels,
            expected_generation,
            wait,
            timeout,
        } => {
            let body = build_vm_set_body(
                &vm_id,
                name,
                description,
                clear_description,
                &labels,
                clear_labels,
                expected_generation,
            )?;
            let deadline = if wait {
                Some(super::timeout_deadline(timeout)?)
            } else {
                None
            };
            let resp = client.post("/v1/vms/metadata", &body).await?;
            output::print_status(format, format!("VM {vm_id} metadata update accepted."));
            super::task::finish_task_command(client, resp, wait, timeout, deadline, format).await?;
        }
        VmCommands::Resize {
            vm_id,
            cpu,
            memory,
            balloon_size,
        } => {
            if let Some(size) = balloon_size {
                let target = parse_balloon_size_arg(&size)?;
                let body = build_balloon_body(&vm_id, target, None)?;
                let resp = client.post("/v1/vms/mutate", &body).await?;
                output::print_status(format, balloon_acceptance_line(&vm_id, &resp)?);
                output::print_value(&resp, format)?;
            } else {
                // Same field names as create: cpu_count / memory_bytes.
                // #1001: a partial resize is a first-class request — only the
                // flags the operator supplied are sent, and the BFF resolves an
                // omitted dimension from the VM's current desired state inside
                // its transaction (no client-side read-modify-write).
                let mut body = json!({ "vm_id": vm_id });
                if let Some(c) = cpu {
                    body["cpu_count"] = json!(c);
                }
                if let Some(m) = memory {
                    body["memory_bytes"] = json!(parse_size_bytes(&m)?);
                }
                client.post("/v1/vms/resize", &body).await?;
                output::print_status(format, format!("VM {vm_id} resized."));
            }
        }
        VmCommands::Disk { command } => {
            execute_disk(client, command, format, confirmation).await?;
        }
        VmCommands::Nic { command } => {
            execute_nic(client, command, format, confirmation).await?;
        }
        VmCommands::Iso { command } => {
            execute_iso(client, command, format, confirmation).await?;
        }
        VmCommands::BootOrder { command } => {
            execute_boot_order(client, command, format).await?;
        }
        VmCommands::Snapshot { command } => {
            execute_snapshot(client, command, format, confirmation).await?;
        }
        VmCommands::Console { vm_id } => {
            execute_console(client, &vm_id, format).await?;
        }
        VmCommands::BootLog {
            vm_id,
            follow,
            interval,
        } => {
            execute_boot_log(client, &vm_id, follow, interval, format).await?;
        }
        VmCommands::Import { name, file } => {
            // The BFF import contract (`POST /v1/vms/import`, refs
            // #386/#481) is multipart — the route's whole request
            // shape is a `name` text field and a `file` binary field
            // whose first four bytes must be the qcow2 magic (the
            // server rejects anything else with a 400). The CSRF gate
            // requires a non-empty `x-csrf-token` header on multipart
            // (#531); the client's multipart method sends it — see
            // `BffClient::post_multipart`'s doc comment.
            let file_name = std::path::Path::new(&file)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("disk.qcow2")
                .to_string();
            let bytes = read_import_file(&file)?;
            let resp = client
                .post_multipart("/v1/vms/import", &name, &file_name, bytes)
                .await?;
            output::print_status(format, "VM import initiated.");
            output::print_value(&resp, format)?;
        }
    }
    Ok(())
}

async fn execute_disk(
    client: &BffClient,
    command: VmDiskCommands,
    format: &OutputFormat,
    confirmation: &Confirmation,
) -> Result<(), CliError> {
    match command {
        VmDiskCommands::List { vm_id } => {
            let resp = client
                .post("/v1/vms/get", &json!({ "vm_id": vm_id }))
                .await?;
            let items = resp
                .pointer("/summary/attached_volumes")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            output::print_list(
                &items,
                &[
                    "volume_id",
                    "name",
                    "size",
                    "device_name",
                    "read_only",
                    "health",
                ],
                format,
            )?;
        }
        VmDiskCommands::Add {
            vm_id,
            size,
            class,
            name,
            max_bytes_per_sec,
            max_iops,
            max_bytes_burst,
            max_iops_burst,
            wait,
            timeout,
        } => {
            // Validate every client-side argument and the bounded deadline
            // before any request (including the VM lookup).
            let capacity_bytes = super::parse_size_gib(size, "--size")?;
            let qos = super::volume::parse_disk_qos_flags(
                max_bytes_per_sec,
                max_iops,
                max_bytes_burst,
                max_iops_burst,
            )?;
            let class = match class {
                Some(class) => {
                    let class = class.trim();
                    validate_storage_class(class)?;
                    Some(class.to_string())
                }
                None => None,
            };
            let volume_name = name.unwrap_or_else(|| format!("{vm_id}-disk"));
            validate_display_name(&volume_name)?;
            let deadline = if wait {
                Some(super::timeout_deadline(timeout)?)
            } else {
                None
            };

            // A5 two-step contract: the VM lookup supplies the placement node
            // (standalone volumes have no default node); create the volume,
            // then attach it through the volume mutate route.
            let vm_view = client
                .post("/v1/vms/get", &json!({ "vm_id": vm_id }))
                .await?;
            let node_id = vm_view
                .pointer("/summary/node_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|node_id| !node_id.is_empty())
                .ok_or_else(|| {
                    CliError::Parse(format!(
                        "VM {vm_id} detail did not include summary.node_id; cannot place volume"
                    ))
                })?;
            let mut create_body = json!({
                "name": volume_name,
                "node_id": node_id,
                "capacity_bytes": capacity_bytes,
            });
            if let Some(class) = class {
                create_body["storage_class"] = json!(class);
            }
            if let Some(qos) = qos {
                create_body["qos"] = json!(qos);
            }
            let create_resp = client.post("/v1/volumes/create", &create_body).await?;
            if create_resp.get("accepted").and_then(Value::as_bool) != Some(true) {
                return Err(CliError::Task(format!(
                    "volume creation for VM {vm_id} was not accepted: {create_resp}"
                )));
            }
            let volume_id = create_resp
                .get("volume_id")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    CliError::Parse("volume create response did not include volume_id".into())
                })?
                .to_string();
            output::print_status(
                format,
                format!(
                    "Volume {volume_id} creation accepted for VM {vm_id} (name {volume_name}){}; \
                     acceptance is not proof the volume exists.",
                    task_suffix(&create_resp)
                ),
            );

            let mut create_status = Value::Null;
            if wait {
                let deadline = deadline.ok_or_else(|| {
                    CliError::Usage("internal error: --wait deadline was not computed".into())
                })?;
                let create_task = create_resp
                    .get("task_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        CliError::Parse("volume create response did not include task_id".into())
                    })?;
                match super::task::wait_for_task(client, create_task, timeout, deadline, format)
                    .await?
                {
                    super::task::TaskWait::Succeeded(detail) => create_status = detail,
                    super::task::TaskWait::Failed { error, detail } => {
                        output::print_value(
                            &json!({
                                "volume_create": {
                                    "accepted": &create_resp,
                                    "status": detail,
                                }
                            }),
                            format,
                        )?;
                        return Err(error);
                    }
                    super::task::TaskWait::TimedOut { error, detail } => {
                        output::print_value(
                            &json!({
                                "volume_create": {
                                    "accepted": &create_resp,
                                    "status": detail,
                                }
                            }),
                            format,
                        )?;
                        return Err(error);
                    }
                }
            }

            let attach_body = json!({
                "volume_id": volume_id,
                "action": "attach",
                "force": false,
                "vm_id": vm_id,
            });
            let attach_resp = client.post("/v1/volumes/mutate", &attach_body).await?;
            if attach_resp.get("accepted").and_then(Value::as_bool) != Some(true) {
                output::print_value(
                    &json!({
                        "volume_create": {
                            "accepted": &create_resp,
                            "status": create_status,
                        },
                        "attach": &attach_resp,
                    }),
                    format,
                )?;
                return Err(CliError::Task(format!(
                    "attach for volume {volume_id} to VM {vm_id} was not accepted: {attach_resp}"
                )));
            }
            output::print_status(
                format,
                format!(
                    "Volume {volume_id} attach accepted for VM {vm_id}{}.",
                    task_suffix(&attach_resp)
                ),
            );

            if !wait {
                output::print_value(
                    &json!({
                        "volume_create": &create_resp,
                        "attach": &attach_resp,
                    }),
                    format,
                )?;
            } else {
                let deadline = deadline.ok_or_else(|| {
                    CliError::Usage("internal error: --wait deadline was not computed".into())
                })?;
                let attach_task = attach_resp
                    .get("task_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        CliError::Parse("attach response did not include task_id".into())
                    })?;
                match super::task::wait_for_task(client, attach_task, timeout, deadline, format)
                    .await?
                {
                    super::task::TaskWait::Succeeded(detail) => {
                        output::print_value(
                            &json!({
                                "volume_create": {
                                    "accepted": &create_resp,
                                    "status": create_status,
                                },
                                "attach": {
                                    "accepted": &attach_resp,
                                    "status": detail,
                                },
                            }),
                            format,
                        )?;
                    }
                    super::task::TaskWait::Failed { error, detail } => {
                        output::print_value(
                            &json!({
                                "volume_create": {
                                    "accepted": &create_resp,
                                    "status": create_status,
                                },
                                "attach": {
                                    "accepted": &attach_resp,
                                    "status": detail,
                                },
                            }),
                            format,
                        )?;
                        return Err(error);
                    }
                    super::task::TaskWait::TimedOut { error, detail } => {
                        output::print_value(
                            &json!({
                                "volume_create": {
                                    "accepted": &create_resp,
                                    "status": create_status,
                                },
                                "attach": {
                                    "accepted": &attach_resp,
                                    "status": detail,
                                },
                            }),
                            format,
                        )?;
                        return Err(error);
                    }
                }
            }
        }
        VmDiskCommands::Attach {
            vm_id,
            volume_id,
            wait,
            timeout,
        } => {
            let deadline = if wait {
                Some(super::timeout_deadline(timeout)?)
            } else {
                None
            };
            let body = json!({
                "volume_id": volume_id,
                "action": "attach",
                "force": false,
                "vm_id": vm_id,
            });
            let resp = client.post("/v1/volumes/mutate", &body).await?;
            output::print_status(
                format,
                format!(
                    "Volume {volume_id} attach accepted for VM {vm_id}{}.",
                    task_suffix(&resp)
                ),
            );
            super::task::finish_task_command(client, resp, wait, timeout, deadline, format).await?;
        }
        VmDiskCommands::Detach {
            vm_id,
            volume_id,
            wait,
            timeout,
        } => {
            let deadline = if wait {
                Some(super::timeout_deadline(timeout)?)
            } else {
                None
            };
            confirmation.confirm("detach disk", &volume_id)?;
            let body = json!({
                "volume_id": volume_id,
                "action": "detach",
                "force": false,
                "vm_id": vm_id,
            });
            let resp = client.post("/v1/volumes/mutate", &body).await?;
            output::print_status(
                format,
                format!(
                    "Volume {volume_id} detach accepted from VM {vm_id}{}.",
                    task_suffix(&resp)
                ),
            );
            super::task::finish_task_command(client, resp, wait, timeout, deadline, format).await?;
        }
        VmDiskCommands::Resize {
            vm_id,
            volume_id,
            size,
            expected_generation,
            online,
            attachment_id,
            wait,
            timeout,
        } => {
            // Local validation must run before any request: size mirrors the
            // shared GiB/64-TiB bound and expected_generation must be positive
            // (zero is refused even though clap requires the flag).
            let resize_bytes = super::parse_size_gib(size, "--size")?;
            if expected_generation == 0 {
                return Err(CliError::Usage(
                    "--expected-generation must be greater than zero".into(),
                ));
            }
            let attachment_id =
                super::validate_online_resize_flags(&volume_id, online, attachment_id.as_deref())?;
            let deadline = if wait {
                Some(super::timeout_deadline(timeout)?)
            } else {
                None
            };
            // The BFF resize mutation derives `attached_vm_id` from the
            // durable volume row and ignores a caller-supplied VM id. Verify
            // the operator's `<vm_id>` against `/v1/volumes/get` first so a
            // missing, detached, or mismatched VM/volume relation is refused
            // locally before any mutation request (detached callers use
            // `volume resize`).
            let volume_view = client
                .post("/v1/volumes/get", &json!({ "volume_id": volume_id }))
                .await?;
            let attached_vm_id = volume_view
                .pointer("/summary/attached_vm_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if attached_vm_id.is_empty() {
                return Err(CliError::Usage(format!(
                    "volume {volume_id} is detached; vm disk resize requires it attached to VM {vm_id} (use volume resize for detached volumes)"
                )));
            }
            if attached_vm_id != vm_id {
                return Err(CliError::Usage(format!(
                    "volume {volume_id} is attached to VM {attached_vm_id}, not VM {vm_id}; refusing mismatched VM/volume resize"
                )));
            }
            if let Some(attachment_id) = attachment_id.as_deref() {
                // #1203: explicit online intent is sent only when the durable
                // read projection proves the capability, authority, scope,
                // strict Running VM, absent pending marker, and matching
                // durable attachment identity. The server still admits/refuses
                // authoritatively.
                let summary = volume_view
                    .get("summary")
                    .ok_or_else(|| CliError::Parse("unexpected /v1/volumes/get shape".into()))?;
                super::verify_online_resize_gate(summary, &volume_id, attachment_id)?;
            }
            let mut body = json!({
                "volume_id": volume_id,
                "action": "resize",
                "force": false,
                "resize_bytes": resize_bytes,
                "expected_generation": expected_generation,
            });
            if let Some(attachment_id) = attachment_id {
                body["online"] = json!(true);
                body["attachment_id"] = json!(attachment_id);
            }
            // Same B3 volume resize wire contract as `volume resize` and the
            // WebUI: attached/offline growth and stopped-VM admission are
            // checked by the server from durable attachment and power-state
            // evidence; the preflight above pins the operator-facing VM.
            let resp = client.post("/v1/volumes/mutate", &body).await?;
            if online {
                output::print_status(
                    format,
                    format!(
                        "Volume {volume_id} online resize accepted for VM {vm_id}{}; this is acceptance, not completion.",
                        task_suffix(&resp)
                    ),
                );
                output::print_status(format, super::ONLINE_RESIZE_ACCEPTED_NOTE);
            } else {
                output::print_status(
                    format,
                    format!(
                        "Volume {volume_id} resize accepted for VM {vm_id}{}.",
                        task_suffix(&resp)
                    ),
                );
                output::print_status(
                    format,
                    "Note: resizing grows the virtual disk only; expanding the guest filesystem is the operator's job.",
                );
            }
            super::task::finish_task_command(client, resp, wait, timeout, deadline, format).await?;
        }
    }
    Ok(())
}

/// Validate a NIC route identifier with the same safe-identifier rule the BFF
/// enforces for `vm_id`/`attachment_id`/`network_id`; trims before sending.
fn validate_nic_identifier(flag: &str, value: &str) -> Result<String, CliError> {
    let trimmed = value.trim();
    if !chv_common::is_safe_id(trimmed) {
        return Err(CliError::Parse(format!(
            "invalid {flag} {value:?}: must be a safe ASCII identifier (letters, digits, '.', '_', '-'; max 128 characters; no '.', '..', or ':')"
        )));
    }
    Ok(trimmed.to_string())
}

/// Validate and canonicalize an explicit `--mac` value with the same
/// canonical form the BFF requires. Invalid values fail locally before any
/// request.
fn canonical_nic_mac(value: &str) -> Result<String, CliError> {
    cellhv_core_types::canonical_mac_address(value, "mac_address").map_err(|_| {
        CliError::Parse(format!(
            "invalid --mac {value:?}: mac_address must be a colon-separated MAC address such as 02:00:00:00:00:01"
        ))
    })
}

async fn execute_nic(
    client: &BffClient,
    command: VmNicCommands,
    format: &OutputFormat,
    confirmation: &Confirmation,
) -> Result<(), CliError> {
    match command {
        VmNicCommands::List { vm_id } => {
            let vm_id = validate_nic_identifier("vm_id", &vm_id)?;
            let resp = client
                .post("/v1/vms/get", &json!({ "vm_id": vm_id }))
                .await?;
            let items = resp
                .pointer("/summary/attached_nics")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            output::print_list(
                &items,
                &[
                    "nic_id",
                    "network_id",
                    "network_name",
                    "mac_address",
                    "ip_address",
                    "nic_model",
                    "addressing_mode",
                ],
                format,
            )?;
        }
        VmNicCommands::Add {
            vm_id,
            network,
            mac,
            attachment_id,
            wait,
            timeout,
        } => {
            let vm_id = validate_nic_identifier("vm_id", &vm_id)?;
            let network_id = validate_nic_identifier("--network", &network)?;
            let attachment_id = attachment_id
                .as_deref()
                .map(|id| validate_nic_identifier("--attachment-id", id))
                .transpose()?;
            let mac_address = mac.as_deref().map(canonical_nic_mac).transpose()?;
            let deadline = if wait {
                Some(super::timeout_deadline(timeout)?)
            } else {
                None
            };
            let mut body = json!({
                "vm_id": vm_id,
                "network_id": network_id,
            });
            if let Some(attachment_id) = attachment_id {
                body["attachment_id"] = json!(attachment_id);
            }
            if let Some(mac_address) = mac_address {
                body["mac_address"] = json!(mac_address);
            }
            let resp = client.post("/v1/vms/nics/attach", &body).await?;
            let attachment_id = resp
                .get("attachment_id")
                .and_then(Value::as_str)
                .unwrap_or("<pending>");
            output::print_status(
                format,
                format!(
                    "NIC {attachment_id} attach accepted for VM {vm_id} on network {network_id}{}.",
                    task_suffix(&resp)
                ),
            );
            super::task::finish_task_command(client, resp, wait, timeout, deadline, format).await?;
        }
        VmNicCommands::Remove {
            vm_id,
            attachment_id,
            wait,
            timeout,
        } => {
            let vm_id = validate_nic_identifier("vm_id", &vm_id)?;
            let attachment_id = validate_nic_identifier("attachment_id", &attachment_id)?;
            let deadline = if wait {
                Some(super::timeout_deadline(timeout)?)
            } else {
                None
            };
            confirmation.confirm("remove NIC", &attachment_id)?;
            let body = json!({
                "vm_id": vm_id,
                "attachment_id": attachment_id,
            });
            let resp = client.post("/v1/vms/nics/detach", &body).await?;
            output::print_status(
                format,
                format!(
                    "NIC {attachment_id} remove accepted for VM {vm_id}{}.",
                    task_suffix(&resp)
                ),
            );
            super::task::finish_task_command(client, resp, wait, timeout, deadline, format).await?;
        }
        VmNicCommands::Set {
            vm_id,
            attachment_id,
            network,
            wait,
            timeout,
        } => {
            let vm_id = validate_nic_identifier("vm_id", &vm_id)?;
            let attachment_id = validate_nic_identifier("attachment_id", &attachment_id)?;
            let network_id = validate_nic_identifier("--network", &network)?;
            let deadline = if wait {
                Some(super::timeout_deadline(timeout)?)
            } else {
                None
            };
            let body = json!({
                "vm_id": vm_id,
                "attachment_id": attachment_id,
                "network_id": network_id,
            });
            let resp = client.post("/v1/vms/nics/replace", &body).await?;
            output::print_status(
                format,
                format!(
                    "NIC {attachment_id} replace accepted for VM {vm_id} to network {network_id}{}.",
                    task_suffix(&resp)
                ),
            );
            super::task::finish_task_command(client, resp, wait, timeout, deadline, format).await?;
        }
    }
    Ok(())
}

fn validate_vm_media_generation(expected_generation: Option<u64>) -> Result<(), CliError> {
    if expected_generation == Some(0) {
        return Err(CliError::Parse(
            "--expected-generation must be a positive integer".into(),
        ));
    }
    Ok(())
}

fn validate_iso_source_path(source_path: &str) -> Result<String, CliError> {
    let trimmed = source_path.trim();
    cellhv_core_types::validate_iso_media_source_path(trimmed, "source_path")
        .map_err(|e| CliError::Parse(format!("invalid source_path {source_path:?}: {e}")))?;
    Ok(trimmed.to_string())
}

fn parse_boot_order_ids(raw: &str) -> Result<Vec<String>, CliError> {
    let mut ids = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for part in raw.split(',') {
        let id = part.trim();
        if id.is_empty() {
            return Err(CliError::Parse(
                "boot-order ids must be a comma-separated list of non-empty attachment ids; use `boot-order clear` for an empty order".into(),
            ));
        }
        let id = validate_nic_identifier("attachment_id", id)?;
        if !seen.insert(id.clone()) {
            return Err(CliError::Parse(format!(
                "duplicate boot-order attachment id {id:?}"
            )));
        }
        ids.push(id);
    }
    if ids.is_empty() {
        return Err(CliError::Parse(
            "boot-order ids must not be empty; use `boot-order clear` to clear the order".into(),
        ));
    }
    Ok(ids)
}

async fn execute_iso(
    client: &BffClient,
    command: VmIsoCommands,
    format: &OutputFormat,
    confirmation: &Confirmation,
) -> Result<(), CliError> {
    match command {
        VmIsoCommands::Attach {
            vm_id,
            source_path,
            attachment_id,
            expected_generation,
            wait,
            timeout,
        } => {
            let vm_id = validate_nic_identifier("vm_id", &vm_id)?;
            let source_path = validate_iso_source_path(&source_path)?;
            let attachment_id = attachment_id
                .as_deref()
                .map(|id| validate_nic_identifier("--attachment-id", id))
                .transpose()?;
            validate_vm_media_generation(expected_generation)?;
            let deadline = if wait {
                Some(super::timeout_deadline(timeout)?)
            } else {
                None
            };
            let mut body = json!({
                "vm_id": vm_id,
                "source_path": source_path,
                "read_only": true,
            });
            if let Some(attachment_id) = attachment_id {
                body["attachment_id"] = json!(attachment_id);
            }
            if let Some(expected_generation) = expected_generation {
                body["expected_generation"] = json!(expected_generation);
            }
            let resp = client.post("/v1/vms/iso-media/attach", &body).await?;
            let attachment_id = resp
                .get("attachment_id")
                .and_then(Value::as_str)
                .unwrap_or("<pending>");
            output::print_status(
                format,
                format!(
                    "ISO media (read-only disk) attachment {attachment_id} accepted for VM {vm_id}{}. \
                     This updates next-boot configuration only; the VM must be stopped and no live \
                     device presence or boot success is claimed.",
                    task_suffix(&resp)
                ),
            );
            super::task::finish_task_command(client, resp, wait, timeout, deadline, format).await?;
        }
        VmIsoCommands::Detach {
            vm_id,
            attachment_id,
            expected_generation,
            wait,
            timeout,
        } => {
            let vm_id = validate_nic_identifier("vm_id", &vm_id)?;
            let attachment_id = validate_nic_identifier("attachment_id", &attachment_id)?;
            validate_vm_media_generation(expected_generation)?;
            let deadline = if wait {
                Some(super::timeout_deadline(timeout)?)
            } else {
                None
            };
            confirmation.confirm("detach ISO media", &attachment_id)?;
            let mut body = json!({
                "vm_id": vm_id,
                "attachment_id": attachment_id,
            });
            if let Some(expected_generation) = expected_generation {
                body["expected_generation"] = json!(expected_generation);
            }
            let resp = client.post("/v1/vms/iso-media/detach", &body).await?;
            output::print_status(
                format,
                format!(
                    "ISO media (read-only disk) detach accepted for VM {vm_id}{}. This removes the \
                     media from next-boot configuration only, sends no guest removal signal, and does \
                     not delete the host file.",
                    task_suffix(&resp)
                ),
            );
            super::task::finish_task_command(client, resp, wait, timeout, deadline, format).await?;
        }
    }
    Ok(())
}

async fn execute_boot_order(
    client: &BffClient,
    command: VmBootOrderCommands,
    format: &OutputFormat,
) -> Result<(), CliError> {
    match command {
        VmBootOrderCommands::Show { vm_id } => {
            let vm_id = validate_nic_identifier("vm_id", &vm_id)?;
            let resp = client
                .post("/v1/vms/get", &json!({ "vm_id": vm_id }))
                .await?;
            let summary = resp.get("summary").cloned().unwrap_or(Value::Null);
            let boot_order = summary
                .get("boot_order")
                .cloned()
                .unwrap_or_else(|| json!([]));
            let body = json!({
                "vm_id": vm_id,
                "boot_order": boot_order,
                "media_attachments": summary
                    .get("media_attachments")
                    .cloned()
                    .unwrap_or_else(|| json!([])),
                "media_boot_gate": summary.get("media_boot_gate").cloned().unwrap_or(Value::Null),
                "semantics": "next-boot configuration hint only; firmware-dependent; not a boot-success guarantee",
            });
            output::print_value(&body, format)?;
        }
        VmBootOrderCommands::Set {
            vm_id,
            attachment_ids,
            expected_generation,
            wait,
            timeout,
        } => {
            execute_boot_order_update(
                client,
                vm_id,
                parse_boot_order_ids(&attachment_ids)?,
                expected_generation,
                wait,
                timeout,
                format,
            )
            .await?;
        }
        VmBootOrderCommands::Clear {
            vm_id,
            expected_generation,
            wait,
            timeout,
        } => {
            execute_boot_order_update(
                client,
                vm_id,
                Vec::new(),
                expected_generation,
                wait,
                timeout,
                format,
            )
            .await?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn execute_boot_order_update(
    client: &BffClient,
    vm_id: String,
    ordered_attachment_ids: Vec<String>,
    expected_generation: Option<u64>,
    wait: bool,
    timeout: u64,
    format: &OutputFormat,
) -> Result<(), CliError> {
    let vm_id = validate_nic_identifier("vm_id", &vm_id)?;
    validate_vm_media_generation(expected_generation)?;
    let deadline = if wait {
        Some(super::timeout_deadline(timeout)?)
    } else {
        None
    };
    let mut body = json!({
        "vm_id": vm_id,
        "ordered_attachment_ids": ordered_attachment_ids,
    });
    if let Some(expected_generation) = expected_generation {
        body["expected_generation"] = json!(expected_generation);
    }
    let resp = client.post("/v1/vms/boot-order", &body).await?;
    output::print_status(
        format,
        format!(
            "Boot order update accepted for VM {vm_id}{}. This is a next-boot firmware-dependent \
             configuration hint only (VM must be stopped); it does not guarantee that the guest \
             boots from a specific device.",
            task_suffix(&resp)
        ),
    );
    super::task::finish_task_command(client, resp, wait, timeout, deadline, format).await?;
    Ok(())
}

async fn execute_snapshot(
    client: &BffClient,
    command: VmSnapshotCommands,
    format: &OutputFormat,
    confirmation: &Confirmation,
) -> Result<(), CliError> {
    match command {
        VmSnapshotCommands::List { vm_id } => {
            let resp = client
                .post("/v1/vms/snapshots", &json!({ "vm_id": vm_id }))
                .await?;
            let items = resp
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            output::print_list(
                &items,
                &[
                    "snapshot_id",
                    "name",
                    "description",
                    "status",
                    "size_bytes",
                    "includes_memory",
                    "created_at",
                ],
                format,
            )?;
        }
        VmSnapshotCommands::Create {
            vm_id,
            name,
            description,
            wait,
            timeout,
        } => {
            let deadline = if wait {
                Some(super::timeout_deadline(timeout)?)
            } else {
                None
            };
            let mut body = json!({
                "vm_id": vm_id,
                "name": name,
            });
            if let Some(description) = description {
                body["description"] = json!(description);
            }
            let resp = client.post("/v1/vms/snapshots/create", &body).await?;
            if resp.get("accepted").and_then(Value::as_bool) != Some(true) {
                return Err(CliError::Task(format!(
                    "snapshot creation for VM {vm_id} was not accepted: {resp}"
                )));
            }
            if let Some(warning) = resp
                .get("warning")
                .and_then(Value::as_str)
                .filter(|warning| !warning.is_empty())
            {
                output::print_status(format, format!("Warning: {warning}"));
            }
            let snapshot_id = resp
                .get("snapshot_id")
                .and_then(Value::as_str)
                .unwrap_or("<pending>");
            output::print_status(
                format,
                format!(
                    "Snapshot '{name}' creation accepted for VM {vm_id} (snapshot_id {snapshot_id}){}; \
                     acceptance is not proof the snapshot was created.",
                    task_suffix(&resp)
                ),
            );
            super::task::finish_task_command(client, resp, wait, timeout, deadline, format).await?;
        }
        VmSnapshotCommands::Restore {
            snapshot_id,
            expected_generation,
            prefault,
            memory_restore_mode,
            wait,
            timeout,
        } => {
            if let Some(0) = expected_generation {
                return Err(CliError::Usage(
                    "--expected-generation must be greater than zero".into(),
                ));
            }
            let memory_restore_mode = match memory_restore_mode.as_deref() {
                None => None,
                Some(raw) => Some(
                    chv_common::restore_options::MemoryRestoreMode::parse(raw.trim())
                        .ok_or_else(|| {
                            CliError::Usage(format!(
                                "invalid --memory-restore-mode {raw:?}: expected 'Copy' or 'OnDemand'"
                            ))
                        })?,
                ),
            };
            let restore_options = chv_common::restore_options::RestoreOptions {
                prefault: prefault.then_some(true),
                memory_restore_mode,
            };
            restore_options
                .validate()
                .map_err(|error| CliError::Usage(format!("invalid restore options: {error}")))?;
            let deadline = if wait {
                Some(super::timeout_deadline(timeout)?)
            } else {
                None
            };
            confirmation.confirm("restore snapshot", &snapshot_id)?;
            let mut body = json!({ "snapshot_id": snapshot_id });
            if let Some(generation) = expected_generation {
                body["expected_generation"] = json!(generation);
            }
            if prefault {
                body["prefault"] = json!(true);
            }
            if let Some(mode) = memory_restore_mode {
                body["memory_restore_mode"] = json!(mode.as_str());
            }
            let resp = client.post("/v1/vms/snapshots/restore", &body).await?;
            if resp.get("accepted").and_then(Value::as_bool) != Some(true) {
                return Err(CliError::Task(format!(
                    "snapshot restore for {snapshot_id} was not accepted: {resp}"
                )));
            }
            let ondemand_note = if memory_restore_mode
                == Some(chv_common::restore_options::MemoryRestoreMode::OnDemand)
            {
                " OnDemand restore: keep this snapshot until the VM is stopped or deleted; deleting it is refused while the restore is active."
            } else {
                ""
            };
            output::print_status(
                format,
                format!(
                    "Snapshot {snapshot_id} restore accepted{}; \
                     acceptance is not proof the restore completed.{ondemand_note}",
                    task_suffix(&resp)
                ),
            );
            super::task::finish_task_command(client, resp, wait, timeout, deadline, format).await?;
        }
        VmSnapshotCommands::Delete {
            snapshot_id,
            wait,
            timeout,
        } => {
            // Delete is synchronous and has no task id, but the flag contract
            // is uniform: validate an out-of-range deadline before any POST
            // and before prompting for destructive confirmation.
            if wait {
                super::timeout_deadline(timeout)?;
            }
            confirmation.confirm("delete snapshot", &snapshot_id)?;
            let resp = client
                .post(
                    "/v1/vms/snapshots/delete",
                    &json!({ "snapshot_id": snapshot_id }),
                )
                .await?;
            if resp.get("accepted").and_then(Value::as_bool) != Some(true) {
                return Err(CliError::Task(format!(
                    "snapshot delete for {snapshot_id} was not accepted: {resp}"
                )));
            }
            if wait {
                output::print_status(
                    format,
                    format!(
                        "Snapshot {snapshot_id} deleted (synchronous operation; no task tracked)."
                    ),
                );
            } else {
                output::print_status(format, format!("Snapshot {snapshot_id} deleted."));
            }
            output::print_value(&resp, format)?;
        }
    }
    Ok(())
}

fn task_suffix(resp: &Value) -> String {
    match resp.get("task_id").and_then(Value::as_str) {
        Some(task_id) => format!(", task {task_id}"),
        None => String::new(),
    }
}

fn validate_display_name(name: &str) -> Result<(), CliError> {
    if !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'.' | b'_' | b'-'))
    {
        Ok(())
    } else {
        Err(CliError::Parse(format!(
            "invalid --name {name:?}: must match ^[A-Za-z0-9 ._-]{{1,64}}$"
        )))
    }
}

async fn execute_console(
    client: &BffClient,
    vm_id: &str,
    format: &OutputFormat,
) -> Result<(), CliError> {
    if format.is_machine() {
        return Err(CliError::Usage(
            "`vm console` relays raw serial-console output and cannot be combined with \
             --output json|yaml; use `vm boot-log` for machine-readable console output"
                .to_string(),
        ));
    }
    let resp = client.get(&format!("/v1/vms/{vm_id}/console-url")).await?;
    let url = resp
        .get("url")
        .and_then(Value::as_str)
        .filter(|url| !url.is_empty())
        .ok_or_else(|| CliError::Parse("console-url response missing url".into()))?;
    let token = resp
        .get("token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| CliError::Parse("console-url response missing token".into()))?;
    let ws_url = client.resolve_console_url(url)?;
    let ws = client.connect_console_websocket(&ws_url, token).await?;
    let _raw_mode = RawModeGuard::enable_if_tty()?;
    let stdin_rx = spawn_console_stdin()?;
    relay_console(ws, stdin_rx, tokio::io::stdout()).await
}

/// Read stdin on a dedicated std thread and forward chunks over a Tokio
/// channel. A Tokio blocking stdin read cannot be cancelled: dropping the
/// relay future would leave a pending blocking task that runtime shutdown
/// waits on, hanging after server close/error while the stdin pipe stays open.
/// A plain detached std thread does not participate in Tokio shutdown.
fn spawn_console_stdin() -> Result<tokio::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>, CliError>
{
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    std::thread::Builder::new()
        .name("chvctl-console-stdin".to_string())
        .spawn(move || {
            use std::io::Read;
            let stdin = std::io::stdin();
            let mut stdin = stdin.lock();
            let mut buf = [0u8; 4096];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.blocking_send(Ok(buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) => {
                        let _ = tx.blocking_send(Err(error));
                        break;
                    }
                }
            }
        })
        .map_err(|e| CliError::Io(format!("failed to start console stdin reader: {e}")))?;
    Ok(rx)
}

/// Relay one serial-console WebSocket session.
///
/// Input bytes (from the stdin reader channel) are sent as binary frames to
/// the PTY; `0x1D` (Ctrl-]) detaches cleanly by sending a WebSocket close
/// frame (bytes before it in the same read are still forwarded). Incoming
/// binary/text frames are written verbatim to `output`. EOF on stdin (channel
/// closed) also detaches cleanly.
pub(crate) async fn relay_console<W>(
    ws: ConsoleWebSocket,
    mut input: tokio::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>,
    mut output: W,
) -> Result<(), CliError>
where
    W: AsyncWrite + Unpin,
{
    use tokio_tungstenite::tungstenite::Message;

    let (mut ws_tx, mut ws_rx) = ws.split();
    loop {
        tokio::select! {
            chunk = input.recv() => {
                match chunk {
                    None => {
                        let _ = ws_tx.send(Message::Close(None)).await;
                        return Ok(());
                    }
                    Some(Ok(data)) => {
                        if let Some(pos) = data.iter().position(|&b| b == 0x1D) {
                            if pos > 0 {
                                ws_tx
                                    .send(Message::Binary(data[..pos].to_vec().into()))
                                    .await
                                    .map_err(|e| CliError::Http(format!(
                                        "failed to send console input: {e}"
                                    )))?;
                            }
                            let _ = ws_tx.send(Message::Close(None)).await;
                            return Ok(());
                        }
                        ws_tx
                            .send(Message::Binary(data.into()))
                            .await
                            .map_err(|e| CliError::Http(format!(
                                "failed to send console input: {e}"
                            )))?;
                    }
                    Some(Err(e)) => return Err(CliError::Io(format!(
                        "failed to read console input: {e}"
                    ))),
                }
            }
            message = ws_rx.next() => {
                match message {
                    Some(Ok(Message::Binary(data))) => {
                        output.write_all(&data).await.map_err(|e| {
                            CliError::Io(format!("failed to write console output: {e}"))
                        })?;
                        output.flush().await.map_err(|e| {
                            CliError::Io(format!("failed to flush console output: {e}"))
                        })?;
                    }
                    Some(Ok(Message::Text(text))) => {
                        output.write_all(text.as_bytes()).await.map_err(|e| {
                            CliError::Io(format!("failed to write console output: {e}"))
                        })?;
                        output.flush().await.map_err(|e| {
                            CliError::Io(format!("failed to flush console output: {e}"))
                        })?;
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        ws_tx.send(Message::Pong(payload)).await.map_err(|e| {
                            CliError::Http(format!("failed to answer console ping: {e}"))
                        })?;
                    }
                    Some(Ok(Message::Close(_))) | None => return Ok(()),
                    Some(Ok(_)) => {}
                    Some(Err(e)) => {
                        return Err(CliError::Http(format!(
                            "console WebSocket error: {e}"
                        )));
                    }
                }
            }
        }
    }
}

/// Put an interactive terminal into raw mode for the duration of the console
/// session and restore the saved settings on every exit path.
#[cfg(unix)]
struct RawModeGuard {
    original: Option<libc::termios>,
}

#[cfg(unix)]
impl RawModeGuard {
    fn enable_if_tty() -> Result<Self, CliError> {
        use std::io::IsTerminal;
        if !std::io::stdin().is_terminal() {
            return Ok(Self { original: None });
        }
        let mut current = std::mem::MaybeUninit::<libc::termios>::uninit();
        // SAFETY: `current` is a valid writable `termios` buffer and
        // STDIN_FILENO is the process's standard input descriptor.
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, current.as_mut_ptr()) } != 0 {
            return Ok(Self { original: None });
        }
        // SAFETY: `tcgetattr` succeeded and initialized `current`.
        let original = unsafe { current.assume_init() };
        let mut raw = original;
        // SAFETY: `raw` is a valid initialized `termios` value.
        unsafe { libc::cfmakeraw(&mut raw) };
        // SAFETY: `raw` is a valid `termios` value and STDIN_FILENO is open.
        if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) } != 0 {
            return Err(CliError::Io(format!(
                "failed to set terminal raw mode: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(Self {
            original: Some(original),
        })
    }
}

#[cfg(unix)]
impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if let Some(original) = self.original {
            // SAFETY: restoring the previously captured `termios` value on
            // the process's standard input; failure here is not actionable
            // during drop.
            unsafe {
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &original);
            }
        }
    }
}

#[cfg(not(unix))]
struct RawModeGuard;

#[cfg(not(unix))]
impl RawModeGuard {
    fn enable_if_tty() -> Result<Self, CliError> {
        Ok(Self)
    }
}

async fn execute_boot_log(
    client: &BffClient,
    vm_id: &str,
    follow: bool,
    interval: u64,
    format: &OutputFormat,
) -> Result<(), CliError> {
    if interval == 0 {
        return Err(CliError::Usage(
            "--interval must be at least 1 second".to_string(),
        ));
    }
    if follow && format.is_machine() {
        return Err(CliError::Usage(
            "`vm boot-log --follow` polls continuously and cannot be combined with \
             --output json|yaml; omit --follow to fetch one machine-readable document"
                .to_string(),
        ));
    }

    let initial = fetch_boot_log(client, vm_id).await?;
    if !follow {
        if format.is_machine() {
            output::print_value(&initial, format)?;
        } else {
            print_boot_log_content(initial.get("content").and_then(Value::as_str).unwrap_or(""))?;
        }
        return Ok(());
    }

    // Polling follow mode (table output only): no streaming claim is made.
    eprintln!(
        "Polling console log for VM {vm_id} every {interval}s (Ctrl-C to stop); \
         this is polling, not a live stream."
    );
    let mut last_content = initial
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    print_boot_log_content(&last_content)?;

    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);
    loop {
        let sleep = tokio::time::sleep(std::time::Duration::from_secs(interval));
        tokio::pin!(sleep);
        tokio::select! {
            _ = &mut sleep => {}
            result = &mut ctrl_c => {
                result.map_err(|e| {
                    CliError::Io(format!("failed to listen for Ctrl-C: {e}"))
                })?;
                eprintln!("Detached from polled boot log for VM {vm_id}.");
                return Ok(());
            }
        }
        // Keep listening for Ctrl-C while the poll HTTP request is in flight
        // so a hung/slow request can still be interrupted cleanly.
        let resp = tokio::select! {
            result = &mut ctrl_c => {
                result.map_err(|e| {
                    CliError::Io(format!("failed to listen for Ctrl-C: {e}"))
                })?;
                eprintln!("Detached from polled boot log for VM {vm_id}.");
                return Ok(());
            }
            fetched = fetch_boot_log(client, vm_id) => fetched?,
        };
        let current = resp.get("content").and_then(Value::as_str).unwrap_or("");
        if let Some(delta) = boot_log_delta(&last_content, current) {
            print_boot_log_content(delta)?;
        }
        last_content = current.to_string();
    }
}

async fn fetch_boot_log(client: &BffClient, vm_id: &str) -> Result<Value, CliError> {
    client
        .post("/v1/vms/console", &json!({ "vm_id": vm_id }))
        .await
}

/// Return only new/changed content relative to what was last printed:
/// appended suffixes are printed alone; a rewritten or truncated tail is
/// reprinted whole.
fn boot_log_delta<'a>(previous: &str, current: &'a str) -> Option<&'a str> {
    if current == previous {
        None
    } else if let Some(suffix) = current.strip_prefix(previous) {
        if suffix.is_empty() {
            None
        } else {
            Some(suffix)
        }
    } else {
        Some(current)
    }
}

fn print_boot_log_content(content: &str) -> Result<(), CliError> {
    use std::io::Write;
    if content.is_empty() {
        return Ok(());
    }
    print!("{content}");
    if !content.ends_with('\n') {
        println!();
    }
    std::io::stdout()
        .flush()
        .map_err(|e| CliError::Io(format!("failed to flush console output: {e}")))
}

/// Validate `--storage-class` against the single shared DP3 vocabulary
/// (`chv_hypervisor_api::resources::BACKEND_CLASSES` — the same list the
/// BFF's create handler validates against, #372 DP9/#379). Rejecting
/// client-side keeps a typo from becoming a server round trip, but the
/// BFF check remains authoritative.
pub(crate) fn validate_storage_class(class: &str) -> Result<(), CliError> {
    if chv_hypervisor_api::resources::is_known_backend_class(class) {
        Ok(())
    } else {
        Err(CliError::Parse(format!(
            "unknown storage_class {class:?}: must be one of {}",
            chv_hypervisor_api::resources::BACKEND_CLASSES.join(", ")
        )))
    }
}

/// Resolve `--cloud-init <userdata-or-@file>`: a leading `@` reads the
/// userdata from the file, anything else is the userdata itself (#372
/// DP9 — the same convention curl uses).
pub(crate) fn resolve_cloud_init_userdata(input: &str) -> Result<String, CliError> {
    match input.strip_prefix('@') {
        Some(path) => std::fs::read_to_string(path)
            .map_err(|e| CliError::Io(format!("failed to read cloud-init file {path:?}: {e}"))),
        None => Ok(input.to_string()),
    }
}

/// Read the qcow2 disk image `vm import --file` uploads (#532). The
/// server validates the qcow2 magic (a non-qcow2 file is a loud 400
/// naming it), so the client only proves the file is readable — the
/// same client-thin/server-authoritative split `--storage-class` uses.
/// A regular-file + size guard runs first (review-folded): an
/// unbounded `std::fs::read` would buffer a near-cap file entirely
/// into heap, and a device or FIFO path would read until OOM.
pub(crate) fn read_import_file(path: &str) -> Result<Vec<u8>, CliError> {
    /// Mirrors the server's `MAX_FILE_SIZE` (the import handler's
    /// 100 GiB cap) so an oversized file fails loudly client-side
    /// instead of buffering the bytes first.
    const IMPORT_FILE_MAX_BYTES: u64 = 100 * 1024 * 1024 * 1024;

    let meta = std::fs::metadata(path)
        .map_err(|e| CliError::Io(format!("failed to read image file {path:?}: {e}")))?;
    if !meta.is_file() {
        return Err(CliError::Io(format!(
            "image file {path:?} is not a regular file — refusing to read it \
             (a device or FIFO would read without end)"
        )));
    }
    if meta.len() > IMPORT_FILE_MAX_BYTES {
        return Err(CliError::Io(format!(
            "image file {path:?} is {} bytes — over the 100 GiB upload limit \
             the server enforces",
            meta.len()
        )));
    }
    std::fs::read(path)
        .map_err(|e| CliError::Io(format!("failed to read image file {path:?}: {e}")))
}

/// Parse a human size ("512M", "2G", "1.5GiB", "4096") into bytes.
///
/// Suffixes are binary (K/M/G/T = KiB/MiB/GiB/TiB, base 1024), matching the
/// BFF's MiB-based `memory_mb` handling and display formatting. A bare
/// number is bytes.
pub(crate) fn parse_size_bytes(input: &str) -> Result<i64, CliError> {
    let s = input.trim();
    if s.is_empty() {
        return Err(CliError::Parse("empty size string".into()));
    }
    let (num_part, suffix) =
        s.split_at(s.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(s.len()));
    let num: f64 = num_part
        .trim()
        .parse()
        .map_err(|_| CliError::Parse(format!("invalid size: {input:?}")))?;
    if num < 0.0 {
        return Err(CliError::Parse(format!("negative size: {input:?}")));
    }
    let mult: i64 = match suffix
        .trim_end_matches("B")
        .trim_end_matches("i")
        .to_uppercase()
        .as_str()
    {
        "" => 1,
        "K" => 1024,
        "M" => 1024 * 1024,
        "G" => 1024 * 1024 * 1024,
        "T" => 1024_i64 * 1024 * 1024 * 1024,
        _ => return Err(CliError::Parse(format!("unknown size suffix: {input:?}"))),
    };
    let bytes = num * mult as f64;
    if !bytes.is_finite() || bytes > i64::MAX as f64 {
        return Err(CliError::Parse(format!("size out of range: {input:?}")));
    }
    Ok(bytes as i64)
}

/// #969: `POST /v1/vms/create` answers 2xx with an acceptance receipt for
/// an asynchronous create, not proof that the VM ever materialized. A
/// deterministic agent refusal (for example an undersized boot disk) turns the
/// create task `Failed` and lands on the observed VM state, so this line must
/// never claim creation.
fn create_acceptance_line(name: &str, resp: &Value) -> Result<String, CliError> {
    if resp.get("accepted").and_then(Value::as_bool) != Some(true) {
        return Err(CliError::Task(format!(
            "create for VM '{name}' was not accepted: {resp}"
        )));
    }
    let vm_id = resp
        .get("vm_id")
        .and_then(Value::as_str)
        .unwrap_or("<pending>");
    Ok(match resp.get("task_id").and_then(Value::as_str) {
        Some(task_id) => format!(
            "VM creation accepted (vm_id {vm_id}, task {task_id}); acceptance is not proof it \
             materialized — run `chvctl vm get {vm_id}` to confirm it came up."
        ),
        None => format!("VM creation accepted (vm_id {vm_id})."),
    })
}

/// #1249: explicit warning shown before the NMI confirmation prompt.
pub const NMI_CRASH_WARNING: &str =
    "Warning: injecting an NMI is a guest diagnostic. This may crash the guest OS.";

/// #1249: fresh per-invocation idempotency key for the journal-only NMI
/// action. NMI does not advance the desired generation, so each operator
/// invocation must carry a distinct safe id.
fn parse_balloon_size_arg(raw: &str) -> Result<u64, CliError> {
    let bytes = parse_size_bytes(raw)?;
    if bytes < 0 {
        return Err(CliError::Parse(format!(
            "invalid balloon size {raw:?}: must be non-negative"
        )));
    }
    if bytes as u64 > i64::MAX as u64 {
        return Err(CliError::Parse(format!(
            "invalid balloon size {raw:?}: exceeds signed 64-bit bound"
        )));
    }
    Ok(bytes as u64)
}

pub(crate) fn build_balloon_body(
    vm_id: &str,
    balloon_size_bytes: u64,
    operation_id: Option<&str>,
) -> Result<Value, CliError> {
    let mut body = json!({
        "vm_id": vm_id,
        "action": "balloon",
        "balloon_size_bytes": balloon_size_bytes,
    });
    if let Some(operation_id) = operation_id {
        chv_common::validate_safe_id(operation_id)
            .map_err(|reason| CliError::Parse(format!("invalid --operation-id: {reason}")))?;
        body["operation_id"] = json!(operation_id);
    }
    Ok(body)
}

pub(crate) fn balloon_acceptance_line(vm_id: &str, resp: &Value) -> Result<String, CliError> {
    if resp.get("accepted").and_then(Value::as_bool) != Some(true) {
        return Err(CliError::Task(format!(
            "balloon target mutation for VM '{vm_id}' was not accepted: {resp}"
        )));
    }
    let target = resp
        .get("balloon")
        .and_then(|b| b.get("target_size_bytes"))
        .and_then(Value::as_u64);
    let actual = resp
        .get("memory_actual_bytes")
        .cloned()
        .unwrap_or(Value::Null);
    Ok(match (target, resp.get("task_id").and_then(Value::as_str)) {
        (Some(target), Some(task_id)) => format!(
            "Balloon target for VM {vm_id} accepted at {target} bytes (actual memory: {actual}; task {task_id})."
        ),
        (Some(target), None) => {
            format!("Balloon target for VM {vm_id} accepted at {target} bytes (actual memory: {actual}).")
        }
        (None, Some(task_id)) => format!(
            "Balloon target for VM {vm_id} accepted (actual memory: {actual}; task {task_id})."
        ),
        (None, None) => {
            format!("Balloon target for VM {vm_id} accepted (actual memory: {actual}).")
        }
    })
}

fn generate_nmi_operation_id() -> String {
    format!("nmi-{}", chv_common::gen_resource_id())
}

fn build_nmi_body(vm_id: &str, operation_id: &str) -> Value {
    json!({
        "vm_id": vm_id,
        "action": "nmi",
        "force": false,
        "operation_id": operation_id,
    })
}

/// #1249: acceptance of a journal-only diagnostic is not proof the guest
/// reacted or even survived; never claim recovery or completion here.
fn nmi_acceptance_line(vm_id: &str, operation_id: &str, resp: &Value) -> Result<String, CliError> {
    if resp.get("accepted").and_then(Value::as_bool) != Some(true) {
        return Err(CliError::Task(format!(
            "NMI injection into VM {vm_id} was not accepted: {resp}"
        )));
    }
    let task_id = resp
        .get("task_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .unwrap_or(operation_id);
    Ok(format!(
        "NMI injection into VM {vm_id} accepted (operation {task_id}); this is a \
         diagnostic side effect and does not reboot or recover the guest."
    ))
}

/// #970: delete is asynchronous and the endpoint may replay a recorded
/// outcome. Only claim success when the response says the request was
/// accepted; disclose a replayed status instead of claiming completion.
fn delete_acceptance_line(vm_id: &str, resp: &Value) -> Result<String, CliError> {
    if resp.get("accepted").and_then(Value::as_bool) != Some(true) {
        return Err(CliError::Task(format!(
            "delete for VM {vm_id} was not accepted: {resp}"
        )));
    }
    Ok(match resp.get("recorded_status").and_then(Value::as_str) {
        Some("Succeeded") => format!("VM {vm_id} already deleted."),
        Some(status) => format!("VM {vm_id} deletion already in progress ({status})."),
        None => format!("VM {vm_id} deletion accepted."),
    })
}

#[cfg(test)]
mod tests {
    use super::{
        build_nmi_body, build_vm_list_body, build_vm_set_body, create_acceptance_line,
        delete_acceptance_line, generate_nmi_operation_id, nmi_acceptance_line, parse_size_bytes,
        parse_vm_labels, read_import_file, resolve_cloud_init_userdata, validate_storage_class,
        NMI_CRASH_WARNING,
    };

    #[test]
    fn parses_plain_bytes() {
        assert_eq!(parse_size_bytes("4096").unwrap(), 4096);
        assert_eq!(parse_size_bytes("0").unwrap(), 0);
    }

    #[test]
    fn parses_binary_suffixes() {
        assert_eq!(parse_size_bytes("512M").unwrap(), 512 * 1024 * 1024);
        assert_eq!(parse_size_bytes("2G").unwrap(), 2 * 1024 * 1024 * 1024);
        assert_eq!(parse_size_bytes("1T").unwrap(), 1024_i64.pow(4));
        assert_eq!(parse_size_bytes("128K").unwrap(), 128 * 1024);
    }

    #[test]
    fn parses_iec_and_uppercase_spellings() {
        assert_eq!(parse_size_bytes("512MiB").unwrap(), 512 * 1024 * 1024);
        assert_eq!(parse_size_bytes("512MB").unwrap(), 512 * 1024 * 1024);
        assert_eq!(parse_size_bytes("1g").unwrap(), 1024 * 1024 * 1024);
        assert_eq!(
            parse_size_bytes("1.5G").unwrap(),
            (1.5 * 1024.0 * 1024.0 * 1024.0) as i64
        );
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_size_bytes("").is_err());
        assert!(parse_size_bytes("M").is_err());
        assert!(parse_size_bytes("12X").is_err());
        assert!(parse_size_bytes("-2G").is_err());
        assert!(parse_size_bytes("abc").is_err());
    }

    #[test]
    fn storage_class_validation_matches_the_shared_vocabulary() {
        // The DP3 list the BFF validates against — every entry accepts.
        for class in chv_hypervisor_api::resources::BACKEND_CLASSES {
            assert!(validate_storage_class(class).is_ok(), "{class} must accept");
        }
        // Unknown classes reject client-side instead of a server 400…
        assert!(validate_storage_class("bogus").is_err());
        // …including the stord-boundary-only local aliases the BFF
        // rejects (#379: "local-file"/"localdisk" never accept here).
        assert!(validate_storage_class("localdisk").is_err());
        assert!(validate_storage_class("local-file").is_err());
        assert!(validate_storage_class("").is_err());
        // Whitespace: the validator itself is EXACT-match — the Create
        // arm trims the flag value before it reaches here and before it
        // goes on the wire (parity with the BFF, which also trims
        // before its vocabulary check), which is what makes that trim
        // load-bearing. The trim's end-to-end pin is the
        // vm_create_storage_class_row contract row, which passes
        // "local " (trailing space) and asserts the journaled boot
        // volume carries "local" — dropping the arm's trim flips that
        // row red (this exact-match rejection fires client-side).
        assert!(validate_storage_class(" lvm").is_err());
        assert!(validate_storage_class("local ").is_err());
    }

    #[test]
    fn cloud_init_userdata_passes_through_verbatim() {
        assert_eq!(
            resolve_cloud_init_userdata("#cloud-config\n").unwrap(),
            "#cloud-config\n"
        );
    }

    #[test]
    fn cloud_init_at_file_reads_the_file() {
        let dir = tempfile::tempdir().expect("cloud-init tempdir");
        let path = dir.path().join("user-data");
        std::fs::write(&path, "#cloud-config\nhostname: vm-1\n").expect("write user-data");
        let at_input = format!("@{}", path.display());
        assert_eq!(
            resolve_cloud_init_userdata(&at_input).unwrap(),
            "#cloud-config\nhostname: vm-1\n"
        );
    }

    #[test]
    fn cloud_init_at_missing_file_is_a_loud_error() {
        let err = resolve_cloud_init_userdata("@/nonexistent/chvctl/user-data").unwrap_err();
        assert!(err.to_string().contains("cloud-init file"));
    }

    #[test]
    fn import_file_reads_the_file() {
        let dir = tempfile::tempdir().expect("import tempdir");
        let path = dir.path().join("disk.qcow2");
        std::fs::write(&path, b"QFI\xfbrest-of-disk").expect("write disk image");
        assert_eq!(
            read_import_file(path.to_str().unwrap()).unwrap(),
            b"QFI\xfbrest-of-disk".to_vec()
        );
    }

    #[test]
    fn import_at_missing_file_is_a_loud_error() {
        let err = read_import_file("/nonexistent/chvctl/disk.qcow2").unwrap_err();
        assert!(err.to_string().contains("image file"));
    }

    #[test]
    fn import_at_oversize_file_is_refused_before_reading() {
        let dir = tempfile::tempdir().expect("import tempdir");
        let path = dir.path().join("huge.qcow2");
        // A sparse file: its metadata length is over the cap without
        // occupying disk, so the guard trips before any byte is read.
        std::fs::File::create(&path)
            .expect("create sparse file")
            .set_len(101 * 1024 * 1024 * 1024)
            .expect("set sparse length");
        let err = read_import_file(path.to_str().unwrap()).unwrap_err();
        assert!(
            err.to_string().contains("100 GiB"),
            "the oversize refusal must name the cap: {err}"
        );
    }

    #[test]
    fn import_at_non_regular_file_is_refused() {
        // /dev/null is a character device — readable-looking but not a
        // regular file; the guard must refuse it before any read.
        let err = read_import_file("/dev/null").unwrap_err();
        assert!(
            err.to_string().contains("not a regular file"),
            "the non-regular refusal must name it: {err}"
        );
    }

    // #969: the create receipt must never claim the VM was created.
    #[test]
    fn create_acceptance_names_the_task_and_never_claims_creation() {
        let line = create_acceptance_line(
            "contract-vm",
            &serde_json::json!({
                "accepted": true,
                "vm_id": "vm-1",
                "task_id": "op-1",
            }),
        )
        .expect("an accepted create has a line");
        assert!(line.contains("VM creation accepted"), "{line}");
        assert!(line.contains("vm-1") && line.contains("op-1"), "{line}");
        // #969 review round 2: `task watch` can still see the submit-level
        // `Succeeded` before the effect fails, so do not advertise it as the
        // way to confirm creation.
        assert!(line.contains("chvctl vm get vm-1"), "{line}");
        assert!(!line.contains("task watch"), "{line}");
        assert!(!line.contains("created successfully"), "{line}");
    }

    #[test]
    fn create_not_accepted_is_an_error() {
        let err = create_acceptance_line(
            "contract-vm",
            &serde_json::json!({ "accepted": false, "reason": "quota" }),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("was not accepted"),
            "an unaccepted create must fail loudly: {err}"
        );
    }

    // #970: delete wording distinguishes a fresh acceptance, an
    // in-progress replay, and an already-deleted replay.
    #[test]
    fn delete_acceptance_distinguishes_fresh_replay_and_completed() {
        let fresh = delete_acceptance_line("vm-1", &serde_json::json!({ "accepted": true }))
            .expect("fresh delete line");
        assert_eq!(fresh, "VM vm-1 deletion accepted.");

        let replay = delete_acceptance_line(
            "vm-1",
            &serde_json::json!({ "accepted": true, "recorded_status": "Accepted" }),
        )
        .expect("in-flight replay line");
        assert!(
            replay.contains("already in progress (Accepted)"),
            "{replay}"
        );

        let done = delete_acceptance_line(
            "vm-1",
            &serde_json::json!({ "accepted": true, "recorded_status": "Succeeded" }),
        )
        .expect("completed replay line");
        assert_eq!(done, "VM vm-1 already deleted.");
    }

    #[test]
    fn delete_not_accepted_is_an_error() {
        let err = delete_acceptance_line(
            "vm-1",
            &serde_json::json!({ "accepted": false, "code": "STALE_GENERATION" }),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("was not accepted"),
            "an unaccepted delete must fail loudly: {err}"
        );
    }

    #[test]
    fn vm_list_filters_map_to_the_bff_contract_keys() {
        let body = build_vm_list_body(
            Some(" running ".to_string()),
            Some(" n-1 ".to_string()),
            Some(" web ".to_string()),
            None,
        )
        .expect("valid filters build");
        assert_eq!(
            body,
            serde_json::json!({
                "filters": {
                    "powerState": "running",
                    "nodeId": "n-1",
                    "query": "web"
                }
            })
        );
    }

    #[test]
    fn vm_list_no_filters_keeps_the_existing_empty_body() {
        let body = build_vm_list_body(
            Some("".to_string()),
            Some("all".to_string()),
            Some("  ".to_string()),
            None,
        )
        .expect("empty filters build");
        assert_eq!(body, serde_json::json!({}));
    }

    #[test]
    fn vm_list_label_filter_maps_to_the_bff_contract_key() {
        let body = build_vm_list_body(None, None, None, Some("tier=web".to_string()))
            .expect("label filter builds");
        assert_eq!(
            body,
            serde_json::json!({ "filters": { "label": "tier=web" } })
        );
        let err = build_vm_list_body(None, None, None, Some("=bad".to_string()))
            .expect_err("empty label key is refused");
        assert!(matches!(err, crate::client::CliError::Usage(_)));
        assert!(err.to_string().contains("--label"), "{err}");
    }

    #[test]
    fn vm_set_body_parses_and_validates_metadata() {
        let body = build_vm_set_body(
            "vm-1",
            Some("Web Frontend".to_string()),
            Some("primary node".to_string()),
            false,
            &["tier=web".to_string(), "env=prod".to_string()],
            false,
            Some(7),
        )
        .expect("valid set body");
        assert_eq!(
            body,
            serde_json::json!({
                "vm_id": "vm-1",
                "name": "Web Frontend",
                "description": "primary node",
                "labels": { "env": "prod", "tier": "web" },
                "expected_generation": 7
            })
        );
        let clear =
            build_vm_set_body("vm-1", None, None, true, &[], true, None).expect("clear body");
        assert_eq!(
            clear,
            serde_json::json!({
                "vm_id": "vm-1",
                "description": null,
                "labels": {}
            })
        );
        let err = build_vm_set_body(
            "vm-1",
            None,
            None,
            false,
            &["malformed".to_string()],
            false,
            None,
        )
        .expect_err("malformed label rejected");
        assert!(matches!(err, crate::client::CliError::Usage(_)));
        let empty = build_vm_set_body("vm-1", None, None, false, &[], false, None)
            .expect_err("empty update rejected");
        assert!(empty.to_string().contains("at least one"));
        let err = parse_vm_labels(&["=value".to_string()]).expect_err("empty key rejected");
        assert!(err.to_string().contains("empty"));
    }
    #[test]
    fn vm_nmi_body_matches_the_bff_contract_and_operation_ids_are_fresh() {
        let first = generate_nmi_operation_id();
        let second = generate_nmi_operation_id();
        assert!(first.starts_with("nmi-"), "{first}");
        assert!(second.starts_with("nmi-"), "{second}");
        assert_ne!(first, second, "each invocation gets a fresh operation id");
        chv_common::validate_safe_id(&first).expect("generated operation id is a safe id");
        chv_common::validate_safe_id(&second).expect("generated operation id is a safe id");

        let body = build_nmi_body("vm-1", &first);
        assert_eq!(
            body,
            serde_json::json!({
                "vm_id": "vm-1",
                "action": "nmi",
                "force": false,
                "operation_id": first,
            })
        );
    }

    #[test]
    fn vm_nmi_warning_and_acceptance_are_truthful() {
        assert!(
            NMI_CRASH_WARNING.contains("This may crash the guest OS"),
            "{NMI_CRASH_WARNING}"
        );
        let accepted = nmi_acceptance_line(
            "vm-1",
            "nmi-op",
            &serde_json::json!({ "accepted": true, "task_id": "nmi-op" }),
        )
        .expect("accepted NMI has a line");
        assert!(
            accepted.contains("vm-1") && accepted.contains("nmi-op"),
            "{accepted}"
        );
        assert!(
            accepted.contains("does not reboot or recover"),
            "{accepted}"
        );
        assert!(!accepted.contains("crashed successfully"), "{accepted}");

        let refused = nmi_acceptance_line(
            "vm-1",
            "nmi-op",
            &serde_json::json!({ "accepted": false, "code": "INJECT_NMI_VM_NOT_RUNNING" }),
        )
        .expect_err("unaccepted NMI must fail loudly");
        assert!(
            refused.to_string().contains("was not accepted"),
            "{refused}"
        );
    }
}

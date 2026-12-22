use clap::Subcommand;
use serde_json::{json, Value};

use crate::client::{BffClient, CliError};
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
        /// Filter by VM label (not currently supported by the BFF VM list
        /// filter contract; rejected locally rather than sent as an
        /// unsupported filter)
        #[arg(long)]
        label: Option<String>,
    },
    /// Get details of a specific VM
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
    /// Reboot a virtual machine
    Reboot {
        /// VM identifier
        vm_id: String,
    },
    /// Delete a virtual machine
    Delete {
        /// VM identifier
        vm_id: String,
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

/// Build the BFF `/v1/vms` list request body using the exact filter keys the
/// UI/BFF contract accepts (`query`, `powerState`, `health`, `nodeId`).
/// `--label` is rejected locally because neither the BFF filter contract nor
/// VM list items support labels yet; sending an invented key would only
/// produce a 400.
fn build_vm_list_body(
    state: Option<String>,
    node: Option<String>,
    name: Option<String>,
    label: Option<String>,
) -> Result<Value, CliError> {
    if let Some(label) = label {
        let label = label.trim();
        if !label.is_empty() {
            return Err(CliError::Usage(format!(
                "--label {label:?} is not supported: the BFF VM list filter \
                 contract accepts query, powerState, health, and nodeId, and VM \
                 list items expose no labels yet"
            )));
        }
    }
    let mut filters = serde_json::Map::new();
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
        VmCommands::Migrate {
            vm_id,
            to,
            pause_first,
        } => {
            crate::commands::require_pause_first(pause_first)?;
            let body = json!({
                "vm_id": vm_id,
                "action": "migrate",
                "target_node_id": to,
                "pause_first": pause_first,
            });
            client.post("/v1/vms/mutate", &body).await?;
            output::print_status(format, format!("VM {vm_id} migrating to node {to}."));
        }
        VmCommands::Resize { vm_id, cpu, memory } => {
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
        build_vm_list_body, create_acceptance_line, delete_acceptance_line, parse_size_bytes,
        read_import_file, resolve_cloud_init_userdata, validate_storage_class,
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
    fn vm_list_label_filter_is_rejected_locally_not_invented() {
        let err = build_vm_list_body(None, None, None, Some("tier=web".to_string()))
            .expect_err("unsupported label filter is refused");
        assert!(matches!(err, crate::client::CliError::Usage(_)));
        assert!(err.to_string().contains("--label"), "{err}");
        assert!(
            err.to_string().contains("powerState"),
            "the error names the actual BFF filter contract: {err}"
        );
    }
}

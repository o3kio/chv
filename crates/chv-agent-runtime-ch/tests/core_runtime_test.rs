#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! Integration tests for the single full-side-effect Core runtime (M2.2a).
//!
//! These drive `CloudHypervisorCoreRuntime::execute` with real journal entries
//! whose `request` is the canonical envelope (as the executor would produce),
//! using `MockHostResourceController` + `MockCloudHypervisorAdapter` so no
//! real stord/nwd/KVM is needed. They also smoke the public mock exports for
//! cross-crate use.

use cellhv_core_executor::{CoreVmRuntime, ExecutionFailureCode, JournalExecutor, RuntimeFailure};
use cellhv_core_operations::{
    Acceptance, AttemptToken, AuthorityActor, AuthorityActorJoin, AuthorityHandle, ClaimResult,
    HugePageHostSnapshot, HugePagePoolSnapshot, MutationCommand, OperationJournalEntry,
    OperationService, RecoveryClassification, RecoveryDisposition, SubmitMutation, TerminalOutcome,
};
use cellhv_core_types::{
    BootSpec, ComputeSpec, HostId, HostIdentity, HypervisorTuning, IdempotencyKey,
    MemoryHotplugMethod, NetworkAttachmentRef, ObservedPowerState, Operation, OperationId,
    OperationKind, OperationRequestMetadata, OperationStatus, OperationSubject,
    RequestedPowerState, ResourceVersion, StorageAttachmentRef, VmDefinition, VmId, VolumeId,
};
use chv_agent_runtime_ch::adapter::ComputeUpdateOutcome;
use chv_agent_runtime_ch::core_runtime::CloudHypervisorCoreRuntime;
use chv_agent_runtime_ch::mock::{MockCloudHypervisorAdapter, MockHostResourceController};
use chv_agent_runtime_ch::process::ProcessCloudHypervisorAdapter;
use chv_agent_runtime_ch::CloudHypervisorAdapter;
use chv_errors::ChvError;
use chv_hypervisor_api::resources::{
    vm_api_socket, vm_config_file, vm_pid_file, ObservedAttachmentSource, ObservedVmAttachments,
    VmNicAttachmentRef,
};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;

const FAKE_GENISOIMAGE_SCRIPT: &str = r#"#!/bin/sh
set -eu
out=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -output) out="$2"; shift 2 ;;
    -volid) shift 2 ;;
    -joliet|-rock) shift ;;
    *) break ;;
  esac
done
{
  for f in "$@"; do
    printf 'CHVTESTISO-FILE:%s\n' "$(basename "$f")"
    cat "$f"
    printf '\nCHVTESTISO-END\n'
  done
} > "$out"
"#;

/// Point seed-ISO rebuilds at a deterministic stand-in once per test process
/// so these integration tests do not require the host `genisoimage` package.
fn install_fake_genisoimage() {
    static FAKE_BIN: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    let bin = FAKE_BIN.get_or_init(|| {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "chv-core-runtime-test-genisoimage-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("fake genisoimage dir");
        let bin = dir.join("genisoimage");
        std::fs::write(&bin, FAKE_GENISOIMAGE_SCRIPT).expect("write fake genisoimage");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake genisoimage");
        bin
    });
    chv_agent_runtime_ch::process::set_genisoimage_binary_for_tests(bin.clone());
}

fn definition(vm_id: &str, nvols: usize, nnics: usize) -> VmDefinition {
    let storage = (0..nvols)
        .map(|i| StorageAttachmentRef {
            attachment_id: format!("vol-{i}"),
            storage_ref: format!("vol-{i}"),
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
        })
        .collect();
    let networks = (0..nnics)
        .map(|i| NetworkAttachmentRef {
            attachment_id: format!("{vm_id}-net{i}"),
            network_ref: format!("net-{i}"),
            mac_address: Some(format!("02:00:00:00:00:{i:02x}")),
            addressing: None,
            firewall_policy_json: None,
            l2: None,
        })
        .collect();
    VmDefinition {
        balloon: None,
        id: VmId::new(vm_id).expect("vm id"),

        display_name: None,
        description: None,
        labels: std::collections::BTreeMap::new(),
        name: format!("{vm_id}-guest"),
        boot: BootSpec::new("/kernel").expect("boot"),
        compute: ComputeSpec::new(2, 1024).expect("compute"),
        storage,
        networks,
        requested_power_state: RequestedPowerState::Stopped,
        observed_power_state: ObservedPowerState::Unknown,
        resource_version: ResourceVersion::ONE,
        cloud_init_userdata: None,
        hypervisor_tuning: None,
        vsock: None,
        platform: None,
        media: Vec::new(),
        boot_order: Vec::new(),
    }
}

/// Build the canonical envelope JSON exactly as `canonical_request` does:
/// `{"command": <internally-tagged command>, "expected_vm_version": N}`.
fn envelope(command: MutationCommand) -> serde_json::Value {
    serde_json::json!({
        "command": command,
        "expected_vm_version": 1,
    })
}

/// Build a journal entry carrying the given request value.
fn entry(
    kind: OperationKind,
    vm_id: &str,
    op_id: &str,
    request: serde_json::Value,
) -> OperationJournalEntry {
    OperationJournalEntry {
        operation: Operation {
            id: OperationId::new(op_id).expect("op id"),
            kind,
            subject: cellhv_core_types::OperationSubject::Vm(VmId::new(vm_id).expect("vm id")),
            status: OperationStatus::Running,
            request_fingerprint: "fingerprint".to_string(),
            attempt_count: 1,
            max_attempts: 3,
        },
        request,
        result: None,
        error: None,
        request_metadata: None,
        recovery_assessment: None,
        update_vm_effect: None,
        update_vm_platform_assigned: None,
    }
}

/// Build a journal entry whose operation subject is a volume (snapshot/clone).
fn volume_entry(
    kind: OperationKind,
    volume_id: &str,
    op_id: &str,
    request: serde_json::Value,
) -> OperationJournalEntry {
    OperationJournalEntry {
        operation: Operation {
            id: OperationId::new(op_id).expect("op id"),
            kind,
            subject: OperationSubject::Volume(VolumeId::new(volume_id).expect("volume id")),
            status: OperationStatus::Running,
            request_fingerprint: "fingerprint".to_string(),
            attempt_count: 1,
            max_attempts: 3,
        },
        request,
        result: None,
        error: None,
        request_metadata: None,
        recovery_assessment: None,
        update_vm_effect: None,
        update_vm_platform_assigned: None,
    }
}

struct Harness {
    _dir: TempDir,
    runtime_dir: PathBuf,
    adapter: Arc<MockCloudHypervisorAdapter>,
    controller: Arc<MockHostResourceController>,
    runtime: Arc<CloudHypervisorCoreRuntime>,
}

/// E04 M2: the runtime's real default is fail-closed. Tests that exercise
/// volume snapshot/clone wire this no-attachment oracle unless they are
/// pinning the attached-running refusal.
struct NoVolumeInUse;

#[async_trait::async_trait]
impl chv_agent_runtime_ch::core_runtime::VolumeInUseOracle for NoVolumeInUse {
    async fn running_attachment(&self, _volume_id: &str) -> Option<String> {
        None
    }

    async fn any_attachment(&self, _volume_id: &str) -> Option<String> {
        None
    }

    async fn resize_attachment(
        &self,
        _volume_id: &str,
    ) -> chv_agent_runtime_ch::core_runtime::ResizeAttachmentEvidence {
        chv_agent_runtime_ch::core_runtime::ResizeAttachmentEvidence::Detached
    }
}

/// #1080 F1: test generation oracle; `Some(value)` models this node's
/// authoritative last-observed volume generation, `None` models unobserved
/// (fail closed).
struct StaticVolumeGeneration(Option<u64>);

#[async_trait::async_trait]
impl chv_agent_runtime_ch::core_runtime::VolumeGenerationOracle for StaticVolumeGeneration {
    async fn observed_generation(&self, _volume_id: &str) -> Option<u64> {
        self.0
    }
}

struct StaticVolumeInUse(String);

#[async_trait::async_trait]
impl chv_agent_runtime_ch::core_runtime::VolumeInUseOracle for StaticVolumeInUse {
    async fn running_attachment(&self, _volume_id: &str) -> Option<String> {
        Some(self.0.clone())
    }
}

/// #1080: models a volume attached to a stopped VM (or one with an open but
/// unattached session): snapshot/clone may proceed, delete must fail closed.
struct StaticAnyAttachment(String);

#[async_trait::async_trait]
impl chv_agent_runtime_ch::core_runtime::VolumeInUseOracle for StaticAnyAttachment {
    async fn running_attachment(&self, _volume_id: &str) -> Option<String> {
        None
    }

    async fn any_attachment(&self, _volume_id: &str) -> Option<String> {
        Some(self.0.clone())
    }

    async fn resize_attachment(
        &self,
        _volume_id: &str,
    ) -> chv_agent_runtime_ch::core_runtime::ResizeAttachmentEvidence {
        chv_agent_runtime_ch::core_runtime::ResizeAttachmentEvidence::Attached {
            vm_id: self.0.clone(),
            desired_power_state: Some("Stopped".to_string()),
            observed_power_state: Some("Stopped".to_string()),
        }
    }
}

/// B3: configurable resize evidence oracle. `any_attachment` stays
/// fail-closed so tests prove resize uses only the distinct evidence path.
struct StaticResizeEvidence(chv_agent_runtime_ch::core_runtime::ResizeAttachmentEvidence);

#[async_trait::async_trait]
impl chv_agent_runtime_ch::core_runtime::VolumeInUseOracle for StaticResizeEvidence {
    async fn running_attachment(&self, _volume_id: &str) -> Option<String> {
        None
    }

    async fn any_attachment(&self, _volume_id: &str) -> Option<String> {
        Some("<fail-closed-any-attachment>".to_string())
    }

    async fn resize_attachment(
        &self,
        _volume_id: &str,
    ) -> chv_agent_runtime_ch::core_runtime::ResizeAttachmentEvidence {
        self.0.clone()
    }

    async fn resize_online_attachment(
        &self,
        _volume_id: &str,
        _attachment_id: &str,
    ) -> chv_agent_runtime_ch::core_runtime::ResizeAttachmentEvidence {
        self.0.clone()
    }
}

fn harness(fail_on: Option<&str>) -> Harness {
    install_fake_genisoimage();
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime_dir = dir.path().join("runtime");
    let adapter =
        Arc::new(MockCloudHypervisorAdapter::default().with_runtime_dir(runtime_dir.clone()));
    let controller = Arc::new(match fail_on {
        Some(step) => MockHostResourceController::new_with_fail(step),
        None => MockHostResourceController::new(),
    });
    let runtime = Arc::new(
        CloudHypervisorCoreRuntime::new(adapter.clone(), controller.clone(), runtime_dir.clone())
            .with_volume_in_use(Arc::new(NoVolumeInUse))
            .with_volume_generation(Arc::new(StaticVolumeGeneration(Some(3)))),
    );
    Harness {
        _dir: dir,
        runtime_dir,
        adapter,
        controller,
        runtime,
    }
}

/// Same as [`harness`] but with the runtime's node-level default backend
/// class overridden (#379 PR 1), so tests can pin that the configured
/// class value — not an inline literal — reaches the storage controller.
fn harness_with_backend_class(backend_class: &str) -> Harness {
    harness_with(|rt| rt.with_default_backend_class(backend_class))
}

/// Same as [`harness`] but with the runtime's LVM volume group overridden
/// (#379 PR 3, DP5), so tests can pin that the operator's configured
/// group — not the default — shapes the dm-path locator of LVM-class
/// opens. The node-level default backend class stays "local"; tests drive
/// the LVM arm via the per-attachment class.
fn harness_with_lvm(volume_group: &str) -> Harness {
    harness_with(|rt| rt.with_lvm_volume_group(volume_group))
}

fn harness_with(
    configure: impl FnOnce(CloudHypervisorCoreRuntime) -> CloudHypervisorCoreRuntime,
) -> Harness {
    install_fake_genisoimage();
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime_dir = dir.path().join("runtime");
    let adapter =
        Arc::new(MockCloudHypervisorAdapter::default().with_runtime_dir(runtime_dir.clone()));
    let controller = Arc::new(MockHostResourceController::new());
    let runtime = Arc::new(configure(
        CloudHypervisorCoreRuntime::new(adapter.clone(), controller.clone(), runtime_dir.clone())
            .with_volume_in_use(Arc::new(NoVolumeInUse))
            .with_volume_generation(Arc::new(StaticVolumeGeneration(Some(3)))),
    ));
    Harness {
        _dir: dir,
        runtime_dir,
        adapter,
        controller,
        runtime,
    }
}

fn calls(controller: &MockHostResourceController) -> Vec<String> {
    controller.calls.lock().expect("calls lock").clone()
}

fn snapshot_destination(h: &Harness, vm_id: &str, artifact: &str) -> String {
    h.runtime_dir
        .join("vms")
        .join(vm_id)
        .join("snapshots")
        .join(artifact)
        .to_string_lossy()
        .into_owned()
}

fn is_subsequence(haystack: &[String], needle: &[&str]) -> bool {
    let mut hay = haystack.iter();
    for want in needle {
        loop {
            match hay.next() {
                Some(got) if got == want => break,
                Some(_) => continue,
                None => return false,
            }
        }
    }
    true
}

fn vm_dir_path(h: &Harness, vm_id: &str) -> PathBuf {
    h.runtime_dir.join("vms").join(vm_id)
}

#[tokio::test]
async fn create_vm_performs_full_side_effects() {
    let h = harness(None);
    let vm_id = "vm-a";
    let command = MutationCommand::CreateVm {
        definition: definition(vm_id, 2, 1),
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create",
            envelope(command),
        ))
        .await;
    assert!(result.is_ok(), "create must succeed: {result:?}");

    // Full side-effect sequencing: open+attach per volume in order, then
    // ensure+attach_nic per network.
    let log = calls(&h.controller);
    assert!(
        is_subsequence(
            &log,
            &["open:vol-0", "attach:vol-0", "open:vol-1", "attach:vol-1"]
        ),
        "volume open/attach ordering: {log:?}"
    );
    assert!(
        is_subsequence(&log, &["ensure:net-0", "attach_nic:vm-a-net0::net-0"]),
        "network ensure/attach ordering: {log:?}"
    );

    // Adapter received the exact config derived from the Core definition.
    let vms = h.adapter.vms.lock().expect("vms lock");
    let config = vms
        .get(vm_id)
        .expect("vm must be present in the adapter map");
    assert_eq!(
        config.api_socket_path,
        h.runtime_dir.join("vms").join(vm_id).join("vm.sock")
    );
    assert_eq!(config.cpus, 2);
    assert_eq!(config.memory_bytes, 1024);
    assert_eq!(config.kernel_path, PathBuf::from("/kernel"));
    assert_eq!(config.disks.len(), 2, "two disks");
    assert_eq!(config.disks[0].path, PathBuf::from("/dev/mock/vol-0"));
    assert_eq!(config.disks[0].id.as_deref(), Some("vol-0"));
    assert_eq!(config.disks[1].path, PathBuf::from("/dev/mock/vol-1"));
    assert_eq!(config.disks[1].id.as_deref(), Some("vol-1"));
    assert_eq!(config.nics.len(), 1, "one nic");
    assert_eq!(config.nics[0].tap_name, "tap-vm-a-net0::net-0");
    assert_eq!(config.nics[0].mac_address, "02:00:00:00:00:00");
    assert_eq!(config.nics[0].cidr, "10.0.0.0/24");
    // Without control-plane addressing the NIC stays unassigned and the
    // gateway empty (topology defaults), and no tuning/userdata is invented.
    assert_eq!(config.nics[0].ip_address, "");
    assert_eq!(config.nics[0].gateway, "");
    assert_eq!(config.cloud_init_userdata, None);
    assert_eq!(config.hypervisor_overrides, None);
    drop(vms);
    // No provisioning hints on the definition: both volumes open bare.
    let options = h.controller.open_options.lock().expect("options lock");
    assert_eq!(options.len(), 2, "two opens");
    assert!(options[0].2.is_empty(), "no hints on vol-0: {options:?}");
    assert!(options[1].2.is_empty(), "no hints on vol-1: {options:?}");
    drop(options);

    // VM runtime dir exists with mode 0o775.
    let vm_dir = vm_dir_path(&h, vm_id);
    let metadata = std::fs::metadata(&vm_dir).expect("vm dir exists");
    assert_eq!(
        metadata.permissions().mode() & 0o777,
        0o775,
        "vm dir must be 0o775"
    );
}

#[tokio::test]
async fn create_vm_propagates_effective_network_mtu_to_adapter_artifacts_and_topology() {
    let h = harness(None);
    let vm_id = "vm-mtu-create";
    let mut def = definition(vm_id, 0, 1);
    def.networks[0].l2 = Some(cellhv_core_types::NetworkAttachmentL2 {
        mtu: Some(1400),
        ..Default::default()
    });
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-mtu",
            envelope(MutationCommand::CreateVm { definition: def }),
        ))
        .await;
    assert!(result.is_ok(), "create must succeed: {result:?}");

    {
        let vms = h.adapter.vms.lock().expect("vms lock");
        let config = vms.get(vm_id).expect("created vm config");
        assert_eq!(
            config.nics[0].mtu,
            Some(1400),
            "non-default network MTU must reach the adapter VmNicConfig"
        );
    }
    assert_eq!(
        *h.controller.network_l2_mtus.lock().unwrap(),
        vec![("net-0".to_string(), Some(1400))],
        "nwd topology ensure must receive the network L2 MTU"
    );
    let vm_dir = vm_dir_path(&h, vm_id);
    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap())
            .unwrap();
    assert_eq!(config["net"][0]["mtu"], serde_json::json!(1400));
    let sidecar: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(vm_dir.join("network-attachments.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(sidecar["attachments"][0]["mtu"], serde_json::json!(1400));

    // Explicit default 1500 canonicalizes to omitted on every artifact.
    let default_vm = "vm-mtu-create-default";
    let mut default_def = definition(default_vm, 0, 1);
    default_def.networks[0].l2 = Some(cellhv_core_types::NetworkAttachmentL2 {
        mtu: Some(1500),
        ..Default::default()
    });
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            default_vm,
            "op-create-mtu-default",
            envelope(MutationCommand::CreateVm {
                definition: default_def,
            }),
        ))
        .await;
    assert!(
        result.is_ok(),
        "default-MTU create must succeed: {result:?}"
    );
    {
        let vms = h.adapter.vms.lock().expect("vms lock");
        let config = vms.get(default_vm).expect("created default vm config");
        assert_eq!(config.nics[0].mtu, None);
    }
    let default_dir = vm_dir_path(&h, default_vm);
    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(default_dir.join("vm-config.json")).unwrap())
            .unwrap();
    assert!(config["net"][0].get("mtu").is_none(), "{config}");
    let sidecar: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(default_dir.join("network-attachments.json")).unwrap(),
    )
    .unwrap();
    assert!(sidecar["attachments"][0].get("mtu").is_none(), "{sidecar}");
}

/// #1252a: a normal CreateVm must persist the encoded NIC id into both
/// `vm-config.json` and the durable `network-attachments.json` sidecar so a
/// later stopped compute update crossing 1<->2 vCPUs (plain <-> multi_queue
/// TAP) reconciles TAPs and queues through the production persistence path
/// without hand-seeded fixtures.
#[tokio::test]
async fn create_vm_then_stopped_compute_update_crossing_vcpus_uses_persisted_nic_identity() {
    let h = harness(None);
    let vm_id = "vm-create-mq-update";
    let mut def = definition(vm_id, 0, 1);
    def.compute = ComputeSpec::new(1, 1024).expect("1 vCPU compute");
    def.networks[0].addressing = Some(cellhv_core_types::NicAddressing {
        ip_address: "10.200.0.50".to_string(),
        cidr: "10.200.0.0/24".to_string(),
        gateway: "10.200.0.1".to_string(),
    });
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-mq-update",
            envelope(MutationCommand::CreateVm { definition: def }),
        ))
        .await;
    assert!(result.is_ok(), "create must succeed: {result:?}");

    let expected_port_id = format!("{vm_id}-net0::net-0");
    let vm_dir = vm_dir_path(&h, vm_id);
    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap())
            .unwrap();
    assert_eq!(config["cpus"]["boot_vcpus"], 1);
    assert_eq!(config["net"][0]["id"], expected_port_id);
    assert_eq!(config["net"][0]["mac"], "02:00:00:00:00:00");
    assert!(config["net"][0].get("num_queues").is_none());
    let metadata_path = vm_dir.join("network-attachments.json");
    let metadata_before = std::fs::read(&metadata_path).expect("create persisted sidecar");
    let metadata: serde_json::Value = serde_json::from_slice(&metadata_before).unwrap();
    assert_eq!(metadata["attachments"][0]["port_id"], expected_port_id);
    assert_eq!(
        metadata["attachments"][0]["attachment_id"],
        format!("{vm_id}-net0")
    );
    assert_eq!(metadata["attachments"][0]["network_id"], "net-0");
    assert_eq!(
        metadata["attachments"][0]["mac_address"],
        "02:00:00:00:00:00"
    );
    assert_eq!(metadata["attachments"][0]["ip_address"], "10.200.0.50");

    // 1 -> 2 vCPUs: plain TAP -> multi_queue TAP, net queues 2 -> 4.
    let resources_up = Arc::new(MockHostResourceController::new());
    let adapter_up = ProcessCloudHypervisorAdapter::new(h.runtime_dir.join("chv"));
    adapter_up.set_host_resources(resources_up.clone());
    adapter_up.adopt_running_vms(&h.runtime_dir).await.unwrap();
    let outcome = adapter_up
        .update_vm_compute(vm_id, 2, 1024, None, Some("op-mq-up"))
        .await
        .expect("stopped 1->2 compute update must converge");
    assert_eq!(outcome, ComputeUpdateOutcome::PersistedForNextBoot);
    assert_eq!(
        resources_up.calls.lock().unwrap().clone(),
        vec![
            format!("detach_nic:{expected_port_id}"),
            format!("attach_nic:{expected_port_id}"),
        ],
        "1->2 vCPU update must recreate the TAP with multi_queue through the persisted id"
    );
    assert_eq!(
        *resources_up.nic_attach_multi_queue.lock().unwrap(),
        vec![true]
    );
    let config_up: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap())
            .unwrap();
    assert_eq!(config_up["cpus"]["boot_vcpus"], 2);
    assert_eq!(config_up["net"][0]["id"], expected_port_id);
    assert_eq!(config_up["net"][0]["num_queues"], 4);
    assert_eq!(std::fs::read(&metadata_path).unwrap(), metadata_before);

    // 2 -> 1 vCPUs: multi_queue TAP -> plain TAP, default net queues omitted.
    let resources_down = Arc::new(MockHostResourceController::new());
    let adapter_down = ProcessCloudHypervisorAdapter::new(h.runtime_dir.join("chv"));
    adapter_down.set_host_resources(resources_down.clone());
    adapter_down
        .adopt_running_vms(&h.runtime_dir)
        .await
        .unwrap();
    let outcome = adapter_down
        .update_vm_compute(vm_id, 1, 1024, None, Some("op-mq-down"))
        .await
        .expect("stopped 2->1 compute update must converge");
    assert_eq!(outcome, ComputeUpdateOutcome::PersistedForNextBoot);
    assert_eq!(
        resources_down.calls.lock().unwrap().clone(),
        vec![
            format!("detach_nic:{expected_port_id}"),
            format!("attach_nic:{expected_port_id}"),
        ],
        "2->1 vCPU update must restore the plain TAP through the persisted id"
    );
    assert_eq!(
        *resources_down.nic_attach_multi_queue.lock().unwrap(),
        vec![false]
    );
    let config_down: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap())
            .unwrap();
    assert_eq!(config_down["cpus"]["boot_vcpus"], 1);
    assert_eq!(config_down["net"][0]["id"], expected_port_id);
    assert!(config_down["net"][0].get("num_queues").is_none());
    assert_eq!(std::fs::read(&metadata_path).unwrap(), metadata_before);
}

/// #1036: a create requesting `Running` must issue the boot before the
/// operation is reported successful. The adapter create alone only spawns the
/// VMM (CH state `Created`); without this the API reports Running over a guest
/// that never executed.
#[tokio::test]
async fn create_vm_with_requested_running_boots_the_guest() {
    let h = harness(None);
    let vm_id = "vm-boot-on-create";
    let mut def = definition(vm_id, 1, 1);
    def.requested_power_state = RequestedPowerState::Running;
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-boot",
            envelope(MutationCommand::CreateVm { definition: def }),
        ))
        .await;
    assert!(result.is_ok(), "create must succeed: {result:?}");
    assert_eq!(
        h.adapter
            .start_calls
            .lock()
            .expect("start calls")
            .as_slice(),
        [vm_id],
        "a Running create must issue exactly one boot"
    );
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .expect("states")
            .get(vm_id)
            .map(String::as_str),
        Some("Running")
    );
    assert_eq!(
        h.runtime.debug_side_effects_len(),
        1,
        "the successful create must still record its drain handles"
    );
}

/// #1036: `Stopped` is a create-only request and must never boot.
#[tokio::test]
async fn create_vm_with_requested_stopped_does_not_boot() {
    let h = harness(None);
    let vm_id = "vm-stopped-on-create";
    let mut def = definition(vm_id, 1, 0);
    def.requested_power_state = RequestedPowerState::Stopped;
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-stopped",
            envelope(MutationCommand::CreateVm { definition: def }),
        ))
        .await;
    assert!(result.is_ok(), "Stopped create must succeed: {result:?}");
    assert!(
        h.adapter
            .start_calls
            .lock()
            .expect("start calls")
            .is_empty(),
        "a Stopped create must not issue a boot"
    );
    assert_eq!(h.runtime.debug_side_effects_len(), 1);
}

/// Row 9: a `Paused` create materialises the VMM without booting the guest.
#[tokio::test]
async fn create_vm_with_requested_paused_does_not_boot() {
    let h = harness(None);
    let vm_id = "vm-paused-on-create";
    let mut def = definition(vm_id, 1, 0);
    def.requested_power_state = RequestedPowerState::Paused;
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-paused",
            envelope(MutationCommand::CreateVm { definition: def }),
        ))
        .await;
    assert!(result.is_ok(), "Paused create must succeed: {result:?}");
    assert!(
        h.adapter
            .start_calls
            .lock()
            .expect("start calls")
            .is_empty(),
        "a Paused create must not issue a boot"
    );
    assert_eq!(h.runtime.debug_side_effects_len(), 1);
}

/// #1036: a failed boot must fail the create (never a false Succeeded) while
/// keeping the side-effect entry, so a later delete can still drain the
/// volumes/NICs the runtime owns. The VM itself is deliberately left for the
/// delete: a start failure can be ambiguous (the guest may have booted and the
/// reply was lost), so the create path must not destroy it implicitly.
#[tokio::test]
async fn create_vm_boot_failure_fails_and_keeps_handles_for_delete() {
    let h = harness(None);
    let vm_id = "vm-boot-fail";
    let mut def = definition(vm_id, 1, 1);
    def.requested_power_state = RequestedPowerState::Running;
    // #1032: the adapter's typed boot-liveness failure must take the same
    // post-materialisation retention path as any other create-time boot
    // failure.
    *h.adapter.boot_did_not_execute.lock().expect("knob") = true;
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-boot-fail",
            envelope(MutationCommand::CreateVm { definition: def }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::BootDidNotExecute)),
        "a failed boot must fail the create with the materialised-boot code: {result:?}"
    );
    assert_eq!(
        h.adapter
            .start_calls
            .lock()
            .expect("start calls")
            .as_slice(),
        [vm_id],
        "the create must have attempted the boot"
    );
    assert!(
        h.adapter.vms.lock().expect("vms lock").contains_key(vm_id),
        "the created VMM entry is retained for explicit delete/start"
    );
    assert_eq!(
        h.runtime.debug_side_effects_len(),
        1,
        "the drain handles must survive a failed boot"
    );

    // The retained bookkeeping is usable: a delete drains it and removes the
    // VM, leaving no stranded handles.
    *h.adapter.boot_did_not_execute.lock().expect("knob") = false;
    let delete = MutationCommand::DeleteVm {
        vm_id: VmId::new(vm_id).expect("vm id"),
    };
    let deleted = h
        .runtime
        .execute(entry(
            OperationKind::DeleteVm,
            vm_id,
            "op-delete-after-boot-fail",
            envelope(delete),
        ))
        .await;
    assert!(
        deleted.is_ok(),
        "delete after a failed boot must succeed: {deleted:?}"
    );
    assert!(!h.adapter.vms.lock().expect("vms lock").contains_key(vm_id));
    assert_eq!(
        h.runtime.debug_side_effects_len(),
        0,
        "the delete must drain the retained entry"
    );
}

/// #1032 review: a console-generation barrier failure is a RETRYABLE
/// lifecycle failure that never issued `vm.boot`. The create must preserve
/// `RUNTIME_UNAVAILABLE` (not collapse it into the terminal
/// `BOOT_DID_NOT_EXECUTE` verdict) and keep the materialised VMM/storage
/// handles so a retry/delete can drain them.
#[tokio::test]
async fn create_vm_console_barrier_failure_is_retryable_and_retains_handles() {
    let h = harness(None);
    let vm_id = "vm-boot-barrier-fail";
    let mut def = definition(vm_id, 1, 1);
    def.requested_power_state = RequestedPowerState::Running;
    *h.adapter.start_backend_unavailable.lock().expect("knob") = true;
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-barrier-fail",
            envelope(MutationCommand::CreateVm { definition: def }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::RuntimeUnavailable)),
        "a fail-closed console barrier must stay retryable: {result:?}"
    );
    assert_eq!(
        h.adapter
            .start_calls
            .lock()
            .expect("start calls")
            .as_slice(),
        [vm_id],
        "the create must have reached the adapter's boot attempt"
    );
    assert!(
        h.adapter.vms.lock().expect("vms lock").contains_key(vm_id),
        "the materialised VMM is retained after a barrier failure"
    );
    assert_eq!(
        h.runtime.debug_side_effects_len(),
        1,
        "the drain handles must survive a fail-closed barrier"
    );
}

/// #1036/#1015 review: the side-effect bookkeeping runs AFTER the VMM and
/// storage exist. A failure to record it must not be reported with a
/// releasable code (`Internal`), because the control plane would detach the
/// live boot volume. It must report the materialised-boot code instead.
#[tokio::test]
async fn create_side_effect_bookkeeping_failure_reports_boot_did_not_execute() {
    let h = harness(None);
    let vm_id = "vm-poisoned-bookkeeping";
    let mut def = definition(vm_id, 1, 1);
    def.requested_power_state = RequestedPowerState::Running;
    // Materialise the VMM and storage, then make the side-effect map
    // unavailable exactly like an internal poisoned-lock bug.
    h.runtime.debug_poison_side_effects();

    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-poisoned",
            envelope(MutationCommand::CreateVm { definition: def }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::BootDidNotExecute)),
        "a post-materialisation bookkeeping failure must use the retained-storage code: {result:?}"
    );
    assert!(
        h.adapter.vms.lock().expect("vms lock").contains_key(vm_id),
        "the VMM was already materialised and is retained"
    );
    assert!(
        !calls(&h.controller).is_empty(),
        "the create performed its volume/NIC side effects before the bookkeeping failed"
    );
    // The poisoned lock also makes the test observer read 0; the durable
    // observed-attachment fallback is the delete path's remaining source.
    assert_eq!(h.runtime.debug_side_effects_len(), 0);
}

/// #1036/#1015 review: the journal VM subject is validated before any side
/// effect. A CreateVm entry whose subject is not a VM must be refused while
/// nothing exists, not after the adapter created a VMM.
#[tokio::test]
async fn create_without_a_vm_subject_is_refused_before_materialising_anything() {
    let h = harness(None);
    let def = definition("vm-subject-mismatch", 1, 1);
    let result = h
        .runtime
        .execute(volume_entry(
            OperationKind::CreateVm,
            "vol-subject",
            "op-create-no-vm-subject",
            envelope(MutationCommand::CreateVm { definition: def }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::InvalidRequest)),
        "a create without a VM subject is an invalid request: {result:?}"
    );
    assert!(
        h.controller.calls.lock().expect("calls").is_empty(),
        "no volume/NIC side effect may run for an invalid journal subject"
    );
    assert!(
        h.adapter.vms.lock().expect("vms lock").is_empty(),
        "no VMM may be created for an invalid journal subject"
    );
}

/// #1036/#1015 review: the create-time boot must not bypass the lease fence,
/// and a fenced create must be refused BEFORE it materialises anything — no
/// VM directory, no volume/NIC attach, no adapter create, no boot.
#[tokio::test]
async fn lease_fenced_create_is_refused_before_materialising_anything() {
    let h = harness(None);
    let oracle = RecordingFenceOracle::fenced_with_authorization(None);
    let runtime = fenced_runtime(&h, oracle.clone());
    let vm_id = "vm-fenced-create";
    let mut def = definition(vm_id, 1, 1);
    def.requested_power_state = RequestedPowerState::Running;

    let result = runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-fenced",
            envelope(MutationCommand::CreateVm { definition: def }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "a fenced create must be refused with Conflict, got {result:?}"
    );
    assert!(
        h.controller.calls.lock().expect("calls").is_empty(),
        "a refused create must not open/attach a volume or NIC"
    );
    assert!(
        h.adapter.vms.lock().expect("vms").is_empty(),
        "a refused create must not reach adapter.create_vm"
    );
    assert!(
        h.adapter.start_calls.lock().expect("starts").is_empty(),
        "a refused create must not reach adapter.start_vm"
    );
    assert_eq!(
        runtime.debug_side_effects_len(),
        0,
        "a refused create records no drain handles"
    );
    assert!(
        !vm_dir_path(&h, vm_id).exists(),
        "a refused create must not create the VM runtime directory"
    );
    assert_eq!(
        oracle.refusals.lock().unwrap().len(),
        1,
        "the create consulted the fence before any side effect"
    );
    assert!(
        oracle.admitted.lock().unwrap().is_empty(),
        "a refused create never reports an admitted start"
    );
    assert!(oracle.is_fenced(), "the fence survives a refused create");
}

#[tokio::test]
async fn create_vm_volume_opens_default_to_the_local_backend_class() {
    // #379 PR 1 pin (A3): the Core executor's volume opens resolve the
    // backend class from the runtime instead of an inline literal; a
    // default-constructed runtime must keep sending exactly "local" (the
    // historical literal) while no producer exists.
    let h = harness(None);
    let vm_id = "vm-cls-default";
    let command = MutationCommand::CreateVm {
        definition: definition(vm_id, 1, 1),
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-cls-default",
            envelope(command),
        ))
        .await;
    assert!(result.is_ok(), "create must succeed: {result:?}");
    let opens = h.controller.open_options.lock().expect("options lock");
    assert_eq!(opens.len(), 1, "one open: {opens:?}");
    assert_eq!(
        opens[0].1, "local",
        "absent class must default to the historical local literal"
    );
}

#[tokio::test]
async fn create_vm_volume_opens_thread_the_configured_backend_class() {
    // #379 PR 1 pin (A3), red/green: the node-level default backend class
    // configured on the runtime must reach the storage controller's open
    // call — reverting the A3 site to the "local" literal fails this test.
    let h = harness_with_backend_class("lvm");
    let vm_id = "vm-cls-lvm";
    let command = MutationCommand::CreateVm {
        definition: definition(vm_id, 1, 1),
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-cls-lvm",
            envelope(command),
        ))
        .await;
    assert!(result.is_ok(), "create must succeed: {result:?}");
    let opens = h.controller.open_options.lock().expect("options lock");
    assert_eq!(opens.len(), 1, "one open: {opens:?}");
    assert_eq!(opens[0].1, "lvm", "the configured class must reach stord");
}

#[tokio::test]
async fn create_vm_volume_opens_thread_the_attachment_backend_class() {
    // #379 PR 2 pin (A3 consumer / A7 producer): the per-attachment class
    // carried by the Core definition overrides the runtime's node-level
    // default — a default-constructed runtime ("local") opens a
    // class-carrying attachment with the definition's class, and a
    // class-less attachment on the SAME definition still gets the
    // runtime default. Red/green: reverting the A3 site to the bare
    // runtime default fails the vol-cls assertion.
    let h = harness(None);
    let vm_id = "vm-cls-att";
    let mut def = definition(vm_id, 2, 0);
    def.storage[0].backend_class = Some("lvm".to_string());
    let command = MutationCommand::CreateVm { definition: def };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-cls-att",
            envelope(command),
        ))
        .await;
    assert!(result.is_ok(), "create must succeed: {result:?}");
    let opens = h.controller.open_options.lock().expect("options lock");
    assert_eq!(opens.len(), 2, "two opens: {opens:?}");
    assert_eq!(
        opens[0].1, "lvm",
        "the attachment's class must override the runtime default"
    );
    assert_eq!(
        opens[1].1, "local",
        "a class-less attachment keeps the runtime default"
    );
}

#[tokio::test]
async fn create_vm_lvm_opens_carry_the_dm_path_locator() {
    // #379 PR 3 pin (A3 / DP5), red/green: an LVM-class volume open must
    // carry the `/dev/mapper/{vg}-{vid}` dm-path locator (shaped from the
    // runtime's configured volume group) instead of the historical
    // `{volume_id}.img` under the VM dir — the device_allowlist on an LVM
    // node admits the dm-path token and denies the VM-dir path. Reverting
    // the A3 locator branch to the always-img form fails this test.
    let h = harness_with_lvm("qual-vg");
    let vm_id = "vm-lvm-loc";
    let mut def = definition(vm_id, 2, 0);
    def.storage[1].backend_class = Some("lvm".to_string());
    let command = MutationCommand::CreateVm { definition: def };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-lvm-loc",
            envelope(command),
        ))
        .await;
    assert!(result.is_ok(), "create must succeed: {result:?}");
    let locators = h.controller.open_locators.lock().expect("locators lock");
    assert_eq!(locators.len(), 2, "two opens: {locators:?}");
    assert_eq!(
        locators[0].1,
        vm_dir_path(&h, vm_id).join("vol-0.img").to_string_lossy(),
        "a local-class open keeps the historical VM-dir .img locator"
    );
    assert_eq!(
        locators[1].1, "/dev/mapper/qual-vg-vol-1",
        "an lvm-class open must carry the dm-path locator shaped from the configured VG"
    );
    drop(locators);
}

#[tokio::test]
async fn create_vm_carries_provisioning_hints_addressing_and_tuning() {
    let h = harness(None);
    let vm_id = "vm-tuned";
    let mut def = definition(vm_id, 2, 1);
    // Boot disk: sized + seeded; second disk: pre-provisioned (no hints).
    def.storage[0].size_bytes = Some(10_737_418_240);
    def.storage[0].seed_from = Some("/var/lib/chv/images/ubuntu.img".to_string());
    def.networks[0].addressing = Some(cellhv_core_types::NicAddressing {
        ip_address: "10.200.0.47".to_string(),
        cidr: "10.200.0.0/24".to_string(),
        gateway: "10.200.0.1".to_string(),
    });
    def.cloud_init_userdata = Some("#cloud-config".to_string());
    def.hypervisor_tuning = Some(cellhv_core_types::HypervisorTuning {
        cpu_nested: Some(true),
        rng_src: Some("/dev/hwrng".to_string()),
        ..Default::default()
    });
    let command = MutationCommand::CreateVm { definition: def };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-tuned",
            envelope(command),
        ))
        .await;
    assert!(result.is_ok(), "create must succeed: {result:?}");

    // Provisioning hints reach the storage layer exactly once, on the boot
    // disk; the pre-provisioned second disk opens without options.
    let options = h
        .controller
        .open_options
        .lock()
        .expect("options lock")
        .clone();
    assert_eq!(options.len(), 2, "two opens: {options:?}");
    assert_eq!(options[0].0, "vol-0");
    assert_eq!(
        options[0].2.get("size_bytes").map(String::as_str),
        Some("10737418240")
    );
    assert_eq!(
        options[0].2.get("seed_from").map(String::as_str),
        Some("/var/lib/chv/images/ubuntu.img")
    );
    assert_eq!(options[1].0, "vol-1");
    assert!(options[1].2.is_empty(), "no hints on vol-1: {options:?}");

    // Addressing and tuning reach the hypervisor config verbatim.
    let vms = h.adapter.vms.lock().expect("vms lock");
    let config = vms
        .get(vm_id)
        .expect("vm must be present in the adapter map");
    assert_eq!(config.nics[0].ip_address, "10.200.0.47");
    assert_eq!(config.nics[0].cidr, "10.200.0.0/24");
    assert_eq!(config.nics[0].gateway, "10.200.0.1");
    assert_eq!(config.cloud_init_userdata.as_deref(), Some("#cloud-config"));
    let overrides = config
        .hypervisor_overrides
        .as_ref()
        .expect("tuning must reach the hypervisor config");
    assert_eq!(overrides.cpu_nested, Some(true));
    assert_eq!(overrides.rng_src.as_deref(), Some("/dev/hwrng"));
}

#[tokio::test]
async fn create_vm_threads_the_vsock_device_opt_in() {
    let h = harness(None);

    // Opt-in: the device is prepared with a node-scoped, durable,
    // monotonic CID and the VM runtime-dir socket path.
    let vm_id = "vm-vsock";
    let mut def = definition(vm_id, 1, 1);
    def.vsock = Some(cellhv_core_types::VsockDeviceSpec { enabled: true });
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-vsock",
            envelope(MutationCommand::CreateVm { definition: def }),
        ))
        .await;
    assert!(result.is_ok(), "create must succeed: {result:?}");
    {
        let vms = h.adapter.vms.lock().expect("vms lock");
        let config = vms.get(vm_id).expect("vm must be present");
        let vsock = config.vsock.as_ref().expect("device must be attached");
        assert_eq!(vsock.cid, 1000, "fresh node: first CID is the floor");
        assert_eq!(
            vsock.socket_path,
            vm_dir_path(&h, vm_id).join("vsock.sock"),
            "device socket lives in the VM runtime dir"
        );
    }
    // The cursor is durable node state: it records the last allocation.
    assert_eq!(
        std::fs::read_to_string(h.runtime_dir.join("vsock-cid-cursor"))
            .expect("cursor file")
            .trim(),
        "1000"
    );

    // A second opted-in VM gets a distinct, monotonic CID — node-scoped
    // uniqueness by construction.
    let vm_id2 = "vm-vsock-2";
    let mut def2 = definition(vm_id2, 1, 1);
    def2.vsock = Some(cellhv_core_types::VsockDeviceSpec { enabled: true });
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id2,
            "op-create-vsock-2",
            envelope(MutationCommand::CreateVm { definition: def2 }),
        ))
        .await;
    assert!(result.is_ok(), "second create must succeed: {result:?}");
    {
        let vms = h.adapter.vms.lock().expect("vms lock");
        let config = vms.get(vm_id2).expect("vm2 must be present");
        assert_eq!(config.vsock.as_ref().expect("device 2").cid, 1001);
    }

    // No opt-in, no device — the default is and stays inert (no silent
    // attach, boot mode untouched).
    let vm_id3 = "vm-plain";
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id3,
            "op-create-plain",
            envelope(MutationCommand::CreateVm {
                definition: definition(vm_id3, 1, 1),
            }),
        ))
        .await;
    assert!(result.is_ok(), "plain create must succeed: {result:?}");
    {
        let vms = h.adapter.vms.lock().expect("vms lock");
        let config = vms.get(vm_id3).expect("vm3 must be present");
        assert!(
            config.vsock.is_none(),
            "no device without the opt-in: {:?}",
            config.vsock
        );
    }
}

#[tokio::test]
async fn create_vm_applies_attach_time_firewall_policy() {
    // #355: a policy snapshot carried on the network attachment is
    // applied via nwd AFTER the topology is ensured (nwd scopes the
    // policy to the ensured topology's CHV-owned interfaces and fails
    // closed without them) and BEFORE the NIC attaches (no guest traffic
    // outside the CHV boundary). The recorded policy is the snapshot
    // verbatim.
    let h = harness(None);
    let vm_id = "vm-policy";
    let policy = r#"[{"direction":"inbound","action":"accept","protocol":"icmp"}]"#;
    let mut def = definition(vm_id, 1, 1);
    def.networks[0].firewall_policy_json = Some(policy.to_string());
    let command = MutationCommand::CreateVm { definition: def };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-policy",
            envelope(command),
        ))
        .await;
    assert!(result.is_ok(), "create must succeed: {result:?}");

    let calls = h.controller.calls.lock().expect("calls lock").clone();
    let ensure = calls
        .iter()
        .position(|c| c.starts_with("ensure:net-0"))
        .expect("topology ensure must be recorded");
    let policy_at = calls
        .iter()
        .position(|c| c.starts_with("policy:net-0:") && c.ends_with(policy))
        .expect("policy application must be recorded with the snapshot verbatim");
    let attach = calls
        .iter()
        .position(|c| c.starts_with("attach_nic:"))
        .expect("nic attach must be recorded");
    assert!(
        ensure < policy_at && policy_at < attach,
        "policy must apply after ensure and before the nic attaches: {calls:?}"
    );
}

#[tokio::test]
async fn policy_version_is_content_derived_and_stable_across_nics_and_retries() {
    // The policy_version passed to nwd is bookkeeping for later
    // re-scoping, but it must be CONTENT-derived so that retries (and
    // multiple NICs on the same network within one create) are
    // idempotent — the same snapshot always yields the same version.
    // One set_firewall_policy is issued per NIC (network-scoped RPC,
    // cheap and idempotent).
    let h = harness(None);
    let policy = r#"[{"direction":"inbound","action":"accept","protocol":"tcp"}]"#;

    // Two NICs on DIFFERENT networks (net-0, net-1) carrying the SAME
    // snapshot, in one create.
    let vm_id = "vm-two-nics";
    let mut def = definition(vm_id, 1, 2);
    def.networks[0].firewall_policy_json = Some(policy.to_string());
    def.networks[1].firewall_policy_json = Some(policy.to_string());
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-two-nics",
            envelope(MutationCommand::CreateVm { definition: def }),
        ))
        .await;
    assert!(result.is_ok(), "create must succeed: {result:?}");

    // A retry-equivalent: a second VM with the same snapshot.
    let vm_id = "vm-two-nics-2";
    let mut def = definition(vm_id, 1, 1);
    def.networks[0].firewall_policy_json = Some(policy.to_string());
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-two-nics-2",
            envelope(MutationCommand::CreateVm { definition: def }),
        ))
        .await;
    assert!(result.is_ok(), "create must succeed: {result:?}");

    let calls = h.controller.calls.lock().expect("calls lock").clone();
    let policy_calls: Vec<&String> = calls
        .iter()
        .filter(|c| c.starts_with("policy:") && c.ends_with(policy))
        .collect();
    assert_eq!(
        policy_calls.len(),
        3,
        "one policy application per NIC (2 nics + 1 on the second VM): {calls:?}"
    );
    // Records are "policy:<network_id>:<version>:<json>"; the version is
    // the field between the network id and the known json suffix.
    let suffix = format!(":{policy}");
    let versions: std::collections::HashSet<&str> = policy_calls
        .iter()
        .map(|c| {
            let net_start = "policy:".len();
            let net_end = net_start + c[net_start..].find(':').expect("network delimiter") + 1;
            &c[net_end..c.len() - suffix.len()]
        })
        .collect();
    assert_eq!(
        versions.len(),
        1,
        "the same snapshot must always yield the same content-derived version: {calls:?}"
    );
    assert!(
        versions.iter().all(|v| v.starts_with("attach-")),
        "versions must carry the attach- prefix: {calls:?}"
    );
}

#[tokio::test]
async fn create_vm_applies_the_dp4_baseline_without_user_rules() {
    // The DP4 half of #355 (ruled 2026-10-08): no snapshot, a blank, or
    // an empty ruleset (`[]` = no user rules) is NO LONGER a skip —
    // rule-less networks get the shared BASELINE (DHCP/DNS/conntrack
    // allows) on top of default-deny at attach, replacing both the
    // pre-DP4 unfiltered skip and the #360 never-apply cutoff. Every
    // VM create on such a network records exactly one baseline policy
    // application per NIC, and its content-derived version is stable.
    let h = harness(None);
    let baseline = chv_common::firewall::baseline_policy_json();

    for (vm_id, snapshot) in [
        ("vm-nopolicy", None),
        ("vm-emptylist", Some("[]")),
        ("vm-blank", Some("")),
        ("vm-whitespace", Some("   ")),
    ] {
        let mut def = definition(vm_id, 1, 1);
        def.networks[0].firewall_policy_json = snapshot.map(str::to_string);
        let result = h
            .runtime
            .execute(entry(
                OperationKind::CreateVm,
                vm_id,
                &format!("op-create-{vm_id}"),
                envelope(MutationCommand::CreateVm { definition: def }),
            ))
            .await;
        assert!(result.is_ok(), "create must succeed: {result:?}");
    }

    let calls = h.controller.calls.lock().expect("calls lock").clone();
    let policy_calls: Vec<&String> = calls
        .iter()
        .filter(|c| c.starts_with("policy:") && c.ends_with(&baseline))
        .collect();
    assert_eq!(
        policy_calls.len(),
        4,
        "one baseline policy application per create: {calls:?}"
    );
    assert!(
        policy_calls
            .iter()
            .all(|c| c.starts_with("policy:net-0:attach-")),
        "baseline applications carry the content-derived attach- version: {calls:?}"
    );
    // One version across all four — the baseline is a constant, so its
    // content-derived version must be too (retry idempotency).
    let versions: std::collections::HashSet<&str> = policy_calls
        .iter()
        .map(|c| {
            let net_start = "policy:".len();
            let net_end = net_start + c[net_start..].find(':').expect("network delimiter") + 1;
            let suffix = format!(":{baseline}");
            &c[net_end..c.len() - suffix.len()]
        })
        .collect();
    assert_eq!(
        versions.len(),
        1,
        "the baseline's content-derived version must be constant: {calls:?}"
    );
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.starts_with("ensure:net-0"))
            .count(),
        4,
        "topology is still ensured for every VM: {calls:?}"
    );
}

#[tokio::test]
async fn create_vm_defaults_empty_nic_cidr_like_the_legacy_path() {
    // A network row without a CIDR makes the BFF emit an empty cidr next to
    // an assigned ip (build_agent_vm_spec uses unwrap_or_default); the Core
    // executor must default it to the topology default exactly like the
    // legacy reconcile path instead of routing an empty CIDR to nwd.
    let h = harness(None);
    let vm_id = "vm-nocidr";
    let mut def = definition(vm_id, 1, 1);
    def.networks[0].addressing = Some(cellhv_core_types::NicAddressing {
        ip_address: "10.200.0.47".to_string(),
        cidr: String::new(),
        gateway: String::new(),
    });
    let command = MutationCommand::CreateVm { definition: def };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-nocidr",
            envelope(command),
        ))
        .await;
    assert!(result.is_ok(), "create must succeed: {result:?}");
    let vms = h.adapter.vms.lock().expect("vms lock");
    let config = vms
        .get(vm_id)
        .expect("vm must be present in the adapter map");
    assert_eq!(config.nics[0].cidr, "10.0.0.0/24");
    assert_eq!(config.nics[0].ip_address, "10.200.0.47");
    assert_eq!(config.nics[0].gateway, "");
}

#[tokio::test]
async fn create_vm_failure_midway_unwinds() {
    // Fail when opening the 2nd volume: volume 1 is opened+attached and must be
    // detached+closed, volume 2's open fails so nothing to clean, and the VM
    // dir is removed.
    let h = harness(Some("open:2"));
    let vm_id = "vm-b";
    let command = MutationCommand::CreateVm {
        definition: definition(vm_id, 2, 1),
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-fail",
            envelope(command),
        ))
        .await;
    assert!(result.is_err(), "create must fail: {result:?}");

    // The adapter must never have been asked to create the VM.
    assert!(
        !h.adapter.vms.lock().expect("vms lock").contains_key(vm_id),
        "adapter must not contain the failed VM"
    );

    // No leaked handles: every opened volume has a matching close, every
    // attached nic a matching detach_nic.
    let log = calls(&h.controller);
    assert!(
        is_subsequence(&log, &["open:vol-0", "attach:vol-0", "detach:vol-0"]),
        "first volume must be closed: {log:?}"
    );
    let opened: Vec<&str> = log.iter().filter_map(|c| c.strip_prefix("open:")).collect();
    for volume in &opened {
        assert!(
            log.iter().any(|c| c == &format!("close:{volume}")),
            "no close for opened volume {volume}: {log:?}"
        );
    }
    let attached_nics: Vec<&str> = log
        .iter()
        .filter_map(|c| c.strip_prefix("attach_nic:"))
        .collect();
    for nic in &attached_nics {
        assert!(
            log.iter().any(|c| c == &format!("detach_nic:{nic}")),
            "no detach_nic for attached nic {nic}: {log:?}"
        );
    }
    // VM dir removed (best-effort teardown).
    assert!(
        !vm_dir_path(&h, vm_id).exists(),
        "vm dir should be removed after failed create"
    );
}

/// #1032 review: a typed adapter refusal (the firmware-boot ESP preflight)
/// happens after the Core runtime has prepared the runtime dir and volume
/// session. The refusal must keep its stable code and unwind that prepared
/// state, leaving no VMM, no open session and no VM dir behind.
#[tokio::test]
async fn create_vm_esp_preflight_refusal_unwinds_prepared_resources() {
    let h = harness(None);
    let vm_id = "vm-no-esp";
    h.adapter
        .fail_next_create_with(ChvError::BootArtifactMissingEsp {
            detail: "fixture: raw image proves no ESP".to_string(),
        });
    let command = MutationCommand::CreateVm {
        definition: definition(vm_id, 1, 0),
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-no-esp",
            envelope(command),
        ))
        .await;
    assert_eq!(
        result.expect_err("the ESP refusal must fail the create"),
        RuntimeFailure::BootArtifactMissingEsp,
        "the adapter's typed refusal must survive the runtime error mapping"
    );

    assert!(
        !h.adapter.vms.lock().expect("vms lock").contains_key(vm_id),
        "no VMM may exist after an ESP refusal"
    );
    let log = calls(&h.controller);
    assert!(
        is_subsequence(
            &log,
            &["open:vol-0", "attach:vol-0", "detach:vol-0", "close:vol-0",]
        ),
        "the prepared volume session must be unwound: {log:?}"
    );
    assert!(
        !vm_dir_path(&h, vm_id).exists(),
        "the transient VM runtime dir must be removed"
    );
}

/// Finding E: a vsock-device preparation failure happens after every volume
/// and NIC is already attached. It must run the same partial-create teardown
/// as a failed adapter create — not leave the sessions/NICs behind.
#[tokio::test]
async fn create_vm_vsock_preparation_failure_unwinds_prepared_resources() {
    let h = harness(None);
    std::fs::create_dir_all(&h.runtime_dir).expect("runtime dir");
    // A non-empty unparseable cursor is the allocator's fail-loud torn-write
    // case, so the opted-in create fails deterministically after storage/NIC
    // preparation.
    std::fs::write(h.runtime_dir.join("vsock-cid-cursor"), b"not-a-cid").expect("corrupt cursor");

    let vm_id = "vm-vsock-fail";
    let mut def = definition(vm_id, 1, 1);
    def.vsock = Some(cellhv_core_types::VsockDeviceSpec { enabled: true });
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-vsock-fail",
            envelope(MutationCommand::CreateVm { definition: def }),
        ))
        .await;
    assert!(
        result.is_err(),
        "a corrupt CID cursor must fail an opted-in create: {result:?}"
    );
    assert!(
        !h.adapter.vms.lock().expect("vms lock").contains_key(vm_id),
        "adapter must not contain the failed VM"
    );

    let log = calls(&h.controller);
    assert!(
        is_subsequence(
            &log,
            &[
                "open:vol-0",
                "attach:vol-0",
                "ensure:net-0",
                "attach_nic:vm-vsock-fail-net0::net-0",
                "detach_nic:vm-vsock-fail-net0::net-0",
                "detach:vol-0",
                "close:vol-0",
            ]
        ),
        "a vsock failure must unwind the already-prepared volumes and NICs: {log:?}"
    );
    assert!(
        !vm_dir_path(&h, vm_id).exists(),
        "the partial-create teardown removes the VM dir"
    );
}

/// #368 residue-idempotency (mock tier): the requeued create a re-drive
/// executes is a FRESH CreateVm operation over the same definition — its
/// effector re-runs the full side-effect set (open/attach per volume,
/// ensure/attach_nic per network, adapter create, vm dir) against the
/// residue a terminally-failed create can leave behind (the M4.7 F3
/// shape: storage that stayed attached because the failing provider was
/// also the one the unwind talks to). The re-execution must converge,
/// not fail on pre-attached storage.
///
/// The local-backend residue semantics (re-open does not re-seed or
/// resize an already-provisioned volume) are pinned separately against
/// a real `LocalFileBackend` in chv-stord-core; ceph/iscsi/lvm have no
/// equivalent pin (unpinned, see the #368 design doc residual risk).
#[tokio::test]
async fn create_reexecution_over_attached_residue_converges() {
    let h = harness(None);
    let vm_id = "vm-redrive";
    let command = MutationCommand::CreateVm {
        definition: definition(vm_id, 2, 1),
    };

    // The original execution: full side effects land (storage attached,
    // topology ensured, VM created).
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-original",
            envelope(command.clone()),
        ))
        .await
        .expect("original create must succeed");
    let first_run_log = calls(&h.controller);
    assert!(is_subsequence(
        &first_run_log,
        &["open:vol-0", "attach:vol-0", "open:vol-1", "attach:vol-1"]
    ));

    // The requeued re-drive: a NEW operation id carrying the same
    // definition (exactly what `requeue_failed_create` journals — the
    // envelope is re-derived from the live row). It re-executes the full
    // side-effect set against the already-attached residue and must
    // converge.
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-requeued",
            envelope(command),
        ))
        .await
        .expect("re-executed create over residue must succeed");

    // The re-drive actually re-ran the side-effect set (it did not skip
    // because "already done") — one full open/attach pass per execution.
    let log = calls(&h.controller);
    let opens: Vec<&str> = log.iter().filter_map(|c| c.strip_prefix("open:")).collect();
    assert_eq!(
        opens,
        vec!["vol-0", "vol-1", "vol-0", "vol-1"],
        "each execution must open every volume: {log:?}"
    );
    let attaches: Vec<&str> = log
        .iter()
        .filter_map(|c| c.strip_prefix("attach:"))
        .collect();
    assert_eq!(
        attaches,
        vec!["vol-0", "vol-1", "vol-0", "vol-1"],
        "each execution must attach every volume: {log:?}"
    );
    // The VM runtime dir is create_dir_all — re-execution keeps it.
    assert!(vm_dir_path(&h, vm_id).exists());
}

#[tokio::test]
async fn delete_vm_drains_side_effects() {
    let h = harness(None);
    let vm_id = "vm-c";
    let create = MutationCommand::CreateVm {
        definition: definition(vm_id, 2, 1),
    };
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create",
            envelope(create),
        ))
        .await
        .expect("create succeeds");

    let delete = MutationCommand::DeleteVm {
        vm_id: VmId::new(vm_id).expect("vm id"),
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::DeleteVm,
            vm_id,
            "op-del",
            envelope(delete),
        ))
        .await;
    assert!(result.is_ok(), "delete must succeed: {result:?}");
    assert!(
        !h.adapter.vms.lock().expect("vms lock").contains_key(vm_id),
        "adapter must no longer contain the VM"
    );

    // Volumes drained in reverse (detach+close each), then NICs detached.
    let log = calls(&h.controller);
    assert!(
        is_subsequence(
            &log,
            &[
                "detach:vol-1",
                "close:vol-1",
                "detach:vol-0",
                "close:vol-0",
                "detach_nic:vm-c-net0::net-0",
            ]
        ),
        "delete drain ordering: {log:?}"
    );
    let opened: Vec<&str> = log.iter().filter_map(|c| c.strip_prefix("open:")).collect();
    let closed: Vec<&str> = log
        .iter()
        .filter_map(|c| c.strip_prefix("close:"))
        .collect();
    assert_eq!(
        opened.len(),
        closed.len(),
        "every opened volume must be closed: {log:?}"
    );
    for volume in &opened {
        assert!(
            closed.contains(volume),
            "no close for opened volume {volume}: {log:?}"
        );
    }
}

#[tokio::test]
async fn create_then_restart_delete_without_state() {
    let h = harness(None);
    let vm_id = "vm-d";
    let create = MutationCommand::CreateVm {
        definition: definition(vm_id, 1, 1),
    };
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create",
            envelope(create),
        ))
        .await
        .expect("create succeeds");

    // Simulate an agent restart: a FRESH runtime with an empty in-memory map
    // (same adapter + controller — the daemons/CH are still up).
    let restarted = Arc::new(CloudHypervisorCoreRuntime::new(
        h.adapter.clone(),
        h.controller.clone(),
        h.runtime_dir.clone(),
    ));
    let delete = MutationCommand::DeleteVm {
        vm_id: VmId::new(vm_id).expect("vm id"),
    };
    let result = restarted
        .execute(entry(
            OperationKind::DeleteVm,
            vm_id,
            "op-del",
            envelope(delete),
        ))
        .await;
    // Delete still succeeds (the missing handle state is a logged crash
    // residual, not an op failure); the adapter VM is gone.
    assert!(
        result.is_ok(),
        "delete after restart must succeed: {result:?}"
    );
    assert!(
        !h.adapter.vms.lock().expect("vms lock").contains_key(vm_id),
        "adapter must no longer contain the VM"
    );
    // No drain was possible (fresh runtime has no handle state).
    let log = calls(&h.controller);
    assert!(
        !log.iter()
            .any(|c| c.starts_with("detach:") || c.starts_with("close:")),
        "no handle drain expected without in-memory state: {log:?}"
    );
}

/// A controllable [`ObservedAttachmentSource`] for the fallback-drain
/// tests: returns a preset answer and counts how often it was consulted.
struct TestAttachmentSource {
    attachments: ObservedVmAttachments,
    queries: std::sync::Mutex<Vec<String>>,
}

impl TestAttachmentSource {
    fn new(attachments: ObservedVmAttachments) -> Arc<Self> {
        Arc::new(Self {
            attachments,
            queries: std::sync::Mutex::new(Vec::new()),
        })
    }

    fn queried(&self, vm_id: &str) -> usize {
        self.queries
            .lock()
            .expect("queries lock")
            .iter()
            .filter(|vm| vm == &vm_id)
            .count()
    }
}

#[async_trait::async_trait]
impl ObservedAttachmentSource for TestAttachmentSource {
    async fn observed_attachments(&self, vm_id: &str) -> Result<ObservedVmAttachments, ChvError> {
        self.queries
            .lock()
            .expect("queries lock")
            .push(vm_id.to_string());
        Ok(self.attachments.clone())
    }
}

/// #405: a delete with NO in-memory runtime record (the VM was created
/// before an agent restart) but cache-observed attachments must still
/// drain stord detach/close and nwd detach from the durable
/// observed-attachment source — this is the live M4.7 run-1 leak (host
/// taps `tap-c4f4aed3`/`tap-027c51ae` survived two HTTP-200 deletes).
#[tokio::test]
async fn delete_after_restart_drains_from_observed_attachments() {
    let h = harness(None);
    let vm_id = "vm-r";
    let create = MutationCommand::CreateVm {
        definition: definition(vm_id, 1, 1),
    };
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create",
            envelope(create),
        ))
        .await
        .expect("create succeeds");

    // The post-restart world: a FRESH runtime (empty in-memory map; same
    // adapter + controller — the daemons/CH are still up) wired with the
    // durable observed-attachment source, carrying what the NodeCache
    // projection would have recorded for the pre-restart create: volume
    // ids (a handle only where one was durably recorded) and nic ids.
    let source = TestAttachmentSource::new(ObservedVmAttachments {
        volumes: vec![
            ("vol-0".to_string(), None),
            ("vol-1".to_string(), Some("handle-vol-1".to_string())),
        ],
        nics: vec![VmNicAttachmentRef {
            nic_id: format!("{vm_id}-net-0"),
            network_id: "net-0".to_string(),
            mac_address: "02:00:00:00:00:01".to_string(),
        }],
    });
    let restarted = Arc::new(
        CloudHypervisorCoreRuntime::new(
            h.adapter.clone(),
            h.controller.clone(),
            h.runtime_dir.clone(),
        )
        .with_observed_attachments(source),
    );
    let delete = MutationCommand::DeleteVm {
        vm_id: VmId::new(vm_id).expect("vm id"),
    };
    let result = restarted
        .execute(entry(
            OperationKind::DeleteVm,
            vm_id,
            "op-del",
            envelope(delete),
        ))
        .await;
    assert!(
        result.is_ok(),
        "delete after restart must succeed: {result:?}"
    );
    assert!(
        !h.adapter.vms.lock().expect("vms lock").contains_key(vm_id),
        "adapter must no longer contain the VM"
    );
    // The fallback drained: every observed volume detached, the one with a
    // live stord session was closed after its detach (its cached handle
    // was gone — the post-restart case), the volume with neither a cached
    // handle nor a live session was NOT closed, and every observed nic was
    // detached (the tap removal).
    let log = calls(&h.controller);
    assert!(
        is_subsequence(
            &log,
            &[
                "detach:vol-0",
                "detach:vol-1",
                "close:vol-1",
                "detach_nic:vm-r-net-0",
            ]
        ),
        "fallback drain must detach volumes, close the handle-bearing one, and detach nics: {log:?}"
    );
    assert!(
        !log.iter().any(|c| c == "close:vol-0"),
        "a volume with no cached handle and no live stord session must not be closed: {log:?}"
    );
    // No last-detach network teardown on the fallback path (residue until
    // network delete / node reprovision, as before the fallback existed).
    assert!(
        !log.iter().any(|c| c.starts_with("net_teardown:")),
        "the fallback must not tear network topology down: {log:?}"
    );
}

/// #711: the post-restart delete's cached handle is gone, but stord's
/// durable session table still has the live attachment for `(volume,
/// vm)`. The fallback drain detaches (clearing `vm_id` and marking the
/// row `detached`), then closes every detached session for the volume —
/// restoring the tracked path's detach-then-close pair instead of
/// leaving a detached row behind.
#[tokio::test]
async fn delete_after_restart_closes_the_detached_session() {
    let h = harness(None);
    let vm_id = "vm-resolve";
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create",
            envelope(MutationCommand::CreateVm {
                definition: definition(vm_id, 1, 1),
            }),
        ))
        .await
        .expect("create succeeds");

    // The post-restart world: the cache handle died with the process, but
    // stord still reports the session attached to this VM.
    h.controller
        .add_volume_session("vol-0", vm_id, "handle-vol-0");
    let source = TestAttachmentSource::new(ObservedVmAttachments {
        volumes: vec![("vol-0".to_string(), None)],
        nics: vec![VmNicAttachmentRef {
            nic_id: format!("{vm_id}-net-0"),
            network_id: "net-0".to_string(),
            mac_address: "02:00:00:00:00:01".to_string(),
        }],
    });
    let restarted = Arc::new(
        CloudHypervisorCoreRuntime::new(
            h.adapter.clone(),
            h.controller.clone(),
            h.runtime_dir.clone(),
        )
        .with_observed_attachments(source),
    );
    let result = restarted
        .execute(entry(
            OperationKind::DeleteVm,
            vm_id,
            "op-del-resolve",
            envelope(MutationCommand::DeleteVm {
                vm_id: VmId::new(vm_id).expect("vm id"),
            }),
        ))
        .await;
    assert!(
        result.is_ok(),
        "delete after restart must succeed: {result:?}"
    );
    let log = calls(&h.controller);
    assert!(
        is_subsequence(
            &log,
            &["detach:vol-0", "close:vol-0", "detach_nic:vm-resolve-net-0",]
        ),
        "the detached session must be closed AFTER the detach: {log:?}"
    );
}

/// #711's error policy: stord's detached-session close is part of the
/// best-effort fallback drain, so a transient failure logs and continues —
/// the detach still runs and the already-deleted VM's op still succeeds
/// (matching every other drain step). The session remains for a retry.
#[tokio::test]
async fn fallback_drain_close_failure_is_best_effort() {
    let h = harness(Some("close_detached:1"));
    let vm_id = "vm-resolve-fail";
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create",
            envelope(MutationCommand::CreateVm {
                definition: definition(vm_id, 1, 0),
            }),
        ))
        .await
        .expect("create succeeds");

    h.controller
        .add_volume_session("vol-0", vm_id, "handle-vol-0");
    let source = TestAttachmentSource::new(ObservedVmAttachments {
        volumes: vec![("vol-0".to_string(), None)],
        nics: Vec::new(),
    });
    let restarted = Arc::new(
        CloudHypervisorCoreRuntime::new(
            h.adapter.clone(),
            h.controller.clone(),
            h.runtime_dir.clone(),
        )
        .with_observed_attachments(source),
    );
    let result = restarted
        .execute(entry(
            OperationKind::DeleteVm,
            vm_id,
            "op-del-close-fail",
            envelope(MutationCommand::DeleteVm {
                vm_id: VmId::new(vm_id).expect("vm id"),
            }),
        ))
        .await;
    assert!(
        result.is_ok(),
        "a failed detached-session close must not fail the delete: {result:?}"
    );
    let log = calls(&h.controller);
    assert!(
        log.iter().any(|c| c == "detach:vol-0"),
        "the detach must still run before the close attempt: {log:?}"
    );
    assert!(
        !log.iter().any(|c| c == "close:vol-0"),
        "a failed close must leave the session for a retry: {log:?}"
    );
}

/// The tracked (in-memory-record-present) delete path is unchanged by the
/// fallback: the observed-attachment source is never consulted, and the
/// drain comes from the in-memory record exactly as before.
#[tokio::test]
async fn tracked_delete_never_consults_the_fallback_source() {
    // Wire the source into the runtime BEFORE the create, so the delete
    // runs on a runtime whose in-memory map DOES hold the VM's record —
    // a source that would return WRONG attachments if consulted.
    let source = TestAttachmentSource::new(ObservedVmAttachments {
        volumes: vec![("vol-bogus".to_string(), Some("handle-bogus".to_string()))],
        nics: vec![VmNicAttachmentRef {
            nic_id: "vm-tracked-net-bogus".to_string(),
            network_id: "net-bogus".to_string(),
            mac_address: "02:00:00:00:00:02".to_string(),
        }],
    });
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime_dir = dir.path().join("runtime");
    let adapter = Arc::new(MockCloudHypervisorAdapter::default());
    let controller = Arc::new(MockHostResourceController::new());
    let runtime = Arc::new(
        CloudHypervisorCoreRuntime::new(adapter.clone(), controller.clone(), runtime_dir)
            .with_observed_attachments(source.clone()),
    );

    let vm_id = "vm-tracked";
    let create = MutationCommand::CreateVm {
        definition: definition(vm_id, 2, 1),
    };
    runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create",
            envelope(create),
        ))
        .await
        .expect("create succeeds");
    assert_eq!(runtime.debug_side_effects_len(), 1);

    let delete = MutationCommand::DeleteVm {
        vm_id: VmId::new(vm_id).expect("vm id"),
    };
    let result = runtime
        .execute(entry(
            OperationKind::DeleteVm,
            vm_id,
            "op-del",
            envelope(delete),
        ))
        .await;
    assert!(result.is_ok(), "tracked delete must succeed: {result:?}");
    assert_eq!(
        source.queried(vm_id),
        0,
        "the fallback source must not be consulted for a tracked delete"
    );
    assert!(
        !adapter.vms.lock().expect("vms lock").contains_key(vm_id),
        "adapter must no longer contain the VM"
    );
    // The in-memory record drove the drain (reverse-order detach+close of
    // BOTH volumes — a handle-less fallback drain would have closed
    // neither).
    let log = calls(&controller);
    assert!(
        is_subsequence(
            &log,
            &[
                "detach:vol-1",
                "close:vol-1",
                "detach:vol-0",
                "close:vol-0",
                "detach_nic:vm-tracked-net0::net-0",
            ]
        ),
        "tracked drain ordering must be unchanged: {log:?}"
    );
    assert!(
        !log.iter().any(|c| c.contains("bogus")),
        "no fallback attachment may leak into a tracked drain: {log:?}"
    );
    assert_eq!(
        runtime.debug_side_effects_len(),
        0,
        "successful tracked delete must remove the entry"
    );
}

/// #711 review: the tracked delete arm must sweep detached rows too. A
/// close that failed on an earlier attempt leaves `runtime_status =
/// "detached"`; without the sweep that row would survive until the next
/// agent restart (the fallback arm) and trip session-count checks.
#[tokio::test]
async fn tracked_delete_sweeps_leftover_detached_sessions() {
    let h = harness(None);
    let vm_id = "vm-tracked-sweep";
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create",
            envelope(MutationCommand::CreateVm {
                definition: definition(vm_id, 1, 0),
            }),
        ))
        .await
        .expect("create succeeds");
    // A crash-window orphan from an earlier attempt: `vm_id` cleared, marked
    // detached, and carrying a handle this delete does not close directly.
    h.controller.add_detached_session("vol-0", "handle-orphan");

    let result = h
        .runtime
        .execute(entry(
            OperationKind::DeleteVm,
            vm_id,
            "op-del",
            envelope(MutationCommand::DeleteVm {
                vm_id: VmId::new(vm_id).expect("vm id"),
            }),
        ))
        .await;
    assert!(result.is_ok(), "tracked delete must succeed: {result:?}");
    assert!(
        h.controller
            .volume_sessions
            .lock()
            .expect("sessions lock")
            .is_empty(),
        "the detached row must be swept by the tracked drain: {:?}",
        h.controller.volume_sessions.lock().unwrap()
    );
}

/// The fallback drain is fail-open exactly like the tracked drain: a
/// failing cleanup step (detach, close, or detach_nic) logs and continues,
/// and the delete still succeeds — a missing tap or an unknown volume must
/// never fail an already-deleted VM's op.
#[tokio::test]
async fn fallback_drain_cleanup_failures_do_not_fail_the_delete() {
    for fail_step in ["detach:1", "close:1", "detach_nic:1"] {
        // The fail knob arms a cleanup step (detach/close/detach_nic) that
        // a SUCCESSFUL create never calls, so one shared controller can
        // serve both the pre-restart create and the post-restart delete.
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime_dir = dir.path().join("runtime");
        let adapter = Arc::new(MockCloudHypervisorAdapter::default());
        let controller = Arc::new(MockHostResourceController::new_with_fail(fail_step));
        let vm_id = "vm-fail";
        CloudHypervisorCoreRuntime::new(adapter.clone(), controller.clone(), runtime_dir.clone())
            .execute(entry(
                OperationKind::CreateVm,
                vm_id,
                "op-create",
                envelope(MutationCommand::CreateVm {
                    definition: definition(vm_id, 1, 1),
                }),
            ))
            .await
            .expect("create succeeds");

        let source = TestAttachmentSource::new(ObservedVmAttachments {
            volumes: vec![("vol-0".to_string(), Some("handle-vol-0".to_string()))],
            nics: vec![VmNicAttachmentRef {
                nic_id: "vm-fail-net-0".to_string(),
                network_id: "net-0".to_string(),
                mac_address: "02:00:00:00:00:03".to_string(),
            }],
        });
        let restarted = Arc::new(
            CloudHypervisorCoreRuntime::new(adapter.clone(), controller.clone(), runtime_dir)
                .with_observed_attachments(source),
        );
        let delete = MutationCommand::DeleteVm {
            vm_id: VmId::new(vm_id).expect("vm id"),
        };
        let result = restarted
            .execute(entry(
                OperationKind::DeleteVm,
                vm_id,
                "op-del-fallback-fail",
                envelope(delete),
            ))
            .await;
        assert!(
            result.is_ok(),
            "a failing fallback cleanup step ({fail_step}) must not fail the delete: {result:?}"
        );
        // The drain continued past the injected failure: the OTHER cleanup
        // steps still ran (each case fails exactly one step).
        let log = calls(&controller);
        if fail_step != "detach:1" {
            assert!(
                log.iter().any(|c| c == "detach:vol-0"),
                "the volume detach must still run ({fail_step}): {log:?}"
            );
        }
        if fail_step != "close:1" {
            assert!(
                log.iter().any(|c| c == "close:vol-0"),
                "the volume close must still run ({fail_step}): {log:?}"
            );
        }
        if fail_step != "detach_nic:1" {
            assert!(
                log.iter().any(|c| c == "detach_nic:vm-fail-net-0"),
                "the nic detach must still run ({fail_step}): {log:?}"
            );
        }
    }
}

/// The fail-open default: with NO observed-attachment source wired (the
/// pre-#405 composition, and today's core-native mode), a post-restart
/// delete still succeeds and drains nothing — pinned by
/// `create_then_restart_delete_without_state` above; this test pins the
/// same for the empty-source case (a cache that observed nothing).
#[tokio::test]
async fn delete_after_restart_with_empty_observed_attachments_drains_nothing() {
    let h = harness(None);
    let vm_id = "vm-empty";
    let create = MutationCommand::CreateVm {
        definition: definition(vm_id, 1, 1),
    };
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create",
            envelope(create),
        ))
        .await
        .expect("create succeeds");

    let source = TestAttachmentSource::new(ObservedVmAttachments::default());
    let restarted = Arc::new(
        CloudHypervisorCoreRuntime::new(
            h.adapter.clone(),
            h.controller.clone(),
            h.runtime_dir.clone(),
        )
        .with_observed_attachments(source),
    );
    let delete = MutationCommand::DeleteVm {
        vm_id: VmId::new(vm_id).expect("vm id"),
    };
    let result = restarted
        .execute(entry(
            OperationKind::DeleteVm,
            vm_id,
            "op-del",
            envelope(delete),
        ))
        .await;
    assert!(
        result.is_ok(),
        "delete with an empty observed source must succeed: {result:?}"
    );
    let log = calls(&h.controller);
    assert!(
        !log.iter()
            .any(|c| c.starts_with("detach:") || c.starts_with("close:")),
        "nothing to drain when the source observed nothing: {log:?}"
    );
}

#[tokio::test]
async fn delete_after_force_stop_is_idempotent() {
    // Run 8d of the M2.5 qualification: the force-stop path removes the
    // adapter's map entry (pre-existing force-stop semantics), so a delete
    // issued afterwards finds no runtime entry and the adapter reports
    // NotFound. The VM exists at the authority and its runtime dir is on
    // disk — the delete must complete the adapter-owned artifact cleanup
    // itself and succeed, not fail NOT_FOUND on every retry.
    let h = harness(None);
    let vm_id = "vm-force";

    // The force-stopped state: no adapter entry (the force path removed it),
    // but the runtime dir with the adapter's artifacts and the
    // storage-layer volume backing.
    let vm_dir = vm_dir_path(&h, vm_id);
    std::fs::create_dir_all(&vm_dir).expect("vm dir");
    std::fs::write(vm_pid_file(&vm_dir), "12345").expect("pid file");
    std::fs::write(vm_config_file(&vm_dir), "{}").expect("persisted config");
    let boot_identity = vm_dir.join("vm-boot-identity.json");
    std::fs::write(&boot_identity, "{}").expect("boot identity sidecar");
    let media_state = vm_dir.join("vm-media-state.json");
    std::fs::write(
        &media_state,
        r#"{"media":[],"boot_order":[],"base_disk_order":[]}"#,
    )
    .expect("media state sidecar");
    drop(std::os::unix::net::UnixListener::bind(vm_api_socket(&vm_dir)).expect("api socket"));
    std::fs::write(vm_dir.join("vol-0.img"), b"disk").expect("volume backing");

    let delete = MutationCommand::DeleteVm {
        vm_id: VmId::new(vm_id).expect("vm id"),
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::DeleteVm,
            vm_id,
            "op-del-force",
            envelope(delete),
        ))
        .await;
    assert!(
        result.is_ok(),
        "delete after force stop must succeed: {result:?}"
    );
    assert!(!vm_pid_file(&vm_dir).exists(), "pid file must be removed");
    assert!(
        !vm_config_file(&vm_dir).exists(),
        "persisted config must be removed"
    );
    assert!(
        !vm_api_socket(&vm_dir).exists(),
        "api socket must be removed"
    );
    assert!(
        !boot_identity.exists(),
        "boot identity sidecar must be removed by orphan cleanup"
    );
    assert!(
        !media_state.exists(),
        "media state sidecar must be removed by orphan cleanup"
    );
    // #792 retain-and-detach contract: the runtime delete removes only the
    // adapter-owned artifacts (pid/config/api socket). The volume backing file
    // is storage/authority-owned and MUST survive — the control plane detaches
    // the volume row but never deletes the backing.
    assert!(
        vm_dir.join("vol-0.img").exists(),
        "storage-layer files (retained volume backing) must survive the runtime delete"
    );
}

#[tokio::test]
async fn delete_after_force_stop_preserves_suspicious_orphan_artifacts() {
    let h = harness(None);
    let vm_id = "vm-force-suspicious";
    let vm_dir = vm_dir_path(&h, vm_id);
    let outside = h.runtime_dir.join("outside-targets");
    std::fs::create_dir_all(&vm_dir).expect("vm dir");
    std::fs::create_dir_all(&outside).expect("outside dir");
    let pid_target = outside.join("pid-target");
    let config_target = outside.join("config-target");
    std::fs::write(&pid_target, "pid-untouched").expect("pid target");
    std::fs::write(&config_target, "config-untouched").expect("config target");
    let identity_target = outside.join("identity-target");
    std::fs::write(&identity_target, "identity-untouched").expect("identity target");
    let media_target = outside.join("media-target");
    std::fs::write(&media_target, "media-untouched").expect("media target");
    let media_state = vm_dir.join("vm-media-state.json");
    std::os::unix::fs::symlink(&media_target, &media_state).expect("media state symlink");
    std::os::unix::fs::symlink(&pid_target, vm_pid_file(&vm_dir)).expect("pid symlink");
    std::os::unix::fs::symlink(&config_target, vm_config_file(&vm_dir)).expect("config symlink");
    let boot_identity = vm_dir.join("vm-boot-identity.json");
    std::os::unix::fs::symlink(&identity_target, &boot_identity).expect("boot identity symlink");
    let api_socket = vm_api_socket(&vm_dir);
    std::fs::write(&api_socket, b"regular-preserved").expect("regular api socket path");

    let delete = MutationCommand::DeleteVm {
        vm_id: VmId::new(vm_id).expect("vm id"),
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::DeleteVm,
            vm_id,
            "op-del-force-suspicious",
            envelope(delete),
        ))
        .await;
    assert!(
        result.is_ok(),
        "delete must succeed even when suspicious artifacts are preserved: {result:?}"
    );
    assert_eq!(
        std::fs::read(&api_socket).expect("regular api path preserved"),
        b"regular-preserved",
        "orphan cleanup must not unlink a regular file at the api socket path"
    );
    assert!(
        std::fs::symlink_metadata(vm_pid_file(&vm_dir))
            .expect("pid symlink metadata")
            .file_type()
            .is_symlink(),
        "orphan cleanup must not follow or replace a symlinked pidfile"
    );
    assert!(
        std::fs::symlink_metadata(vm_config_file(&vm_dir))
            .expect("config symlink metadata")
            .file_type()
            .is_symlink(),
        "orphan cleanup must not follow or replace a symlinked config"
    );
    assert!(
        std::fs::symlink_metadata(&boot_identity)
            .expect("boot identity symlink metadata")
            .file_type()
            .is_symlink(),
        "orphan cleanup must not follow or replace a symlinked boot identity sidecar"
    );
    assert_eq!(
        std::fs::read_to_string(&pid_target).unwrap(),
        "pid-untouched"
    );
    assert_eq!(
        std::fs::read_to_string(&config_target).unwrap(),
        "config-untouched"
    );
    assert_eq!(
        std::fs::read_to_string(&identity_target).unwrap(),
        "identity-untouched"
    );
    assert!(
        std::fs::symlink_metadata(&media_state)
            .expect("media state symlink metadata")
            .file_type()
            .is_symlink(),
        "orphan cleanup must not follow or replace a symlinked media state sidecar"
    );
    assert_eq!(
        std::fs::read_to_string(&media_target).unwrap(),
        "media-untouched"
    );
}

/// #1070 residual: normal Core-managed deletion is a retain-and-detach
/// operation. Create materializes the runtime directory, delete removes only
/// adapter-owned artifacts, and a freshly constructed post-restart runtime
/// must still find the VM directory and volume backing in place. Startup
/// orphan reclamation must not confuse this with a projection-less orphan.
#[tokio::test]
async fn create_delete_then_restart_preserves_vm_dir_and_volume_backing() {
    let h = harness(None);
    let vm_id = "vm-retained-delete";
    let create = MutationCommand::CreateVm {
        definition: definition(vm_id, 1, 0),
    };
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-retained",
            envelope(create),
        ))
        .await
        .expect("create succeeds");

    let vm_dir = vm_dir_path(&h, vm_id);
    assert!(vm_dir.is_dir(), "create must materialize the VM directory");
    let backing = vm_dir.join("vol-0.img");
    std::fs::write(&backing, b"retained disk bytes").expect("storage-layer backing");

    let delete = MutationCommand::DeleteVm {
        vm_id: VmId::new(vm_id).expect("vm id"),
    };
    h.runtime
        .execute(entry(
            OperationKind::DeleteVm,
            vm_id,
            "op-delete-retained",
            envelope(delete.clone()),
        ))
        .await
        .expect("delete succeeds");
    assert!(vm_dir.is_dir(), "normal delete retains the VM directory");
    assert_eq!(
        std::fs::read(&backing).unwrap(),
        b"retained disk bytes",
        "normal delete retains volume backing"
    );

    // Model the agent restart with a fresh runtime and adapter, then replay
    // the idempotent delete the journal may still owe. Neither step may turn
    // the retained directory/backing into startup-orphan reclamation.
    let restarted = CloudHypervisorCoreRuntime::new(
        Arc::new(MockCloudHypervisorAdapter::default()),
        Arc::new(MockHostResourceController::new()),
        h.runtime_dir.clone(),
    );
    restarted
        .execute(entry(
            OperationKind::DeleteVm,
            vm_id,
            "op-delete-retained-after-restart",
            envelope(delete),
        ))
        .await
        .expect("post-restart delete stays idempotent");
    assert!(
        vm_dir.is_dir(),
        "the VM directory must survive the restart and replay"
    );
    assert_eq!(
        std::fs::read(&backing).unwrap(),
        b"retained disk bytes",
        "the volume backing must survive the restart and replay"
    );
}

#[tokio::test]
async fn delete_without_runtime_dir_stays_not_found() {
    // No adapter entry AND no runtime dir: the VM never ran on this node.
    // NotFound must surface — a delete misrouted to the wrong node must
    // not be silently swallowed as an idempotent success.
    let h = harness(None);
    let vm_id = "vm-never";

    let delete = MutationCommand::DeleteVm {
        vm_id: VmId::new(vm_id).expect("vm id"),
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::DeleteVm,
            vm_id,
            "op-del-never",
            envelope(delete),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::NotFound)),
        "delete without any runtime footprint must stay NotFound, got {result:?}"
    );
}

#[tokio::test]
async fn start_vm_boot_liveness_timeout_maps_to_boot_did_not_execute() {
    // #1032: the adapter's typed boot-liveness failure must reach the caller
    // as `RuntimeFailure::BootDidNotExecute` (the #1042 retention code), never
    // the generic `Internal` collapse.
    let h = harness(None);
    let vm_id = "vm-liveness";
    *h.adapter.boot_did_not_execute.lock().expect("knob") = true;
    let start = MutationCommand::StartVm {
        vm_id: VmId::new(vm_id).expect("vm id"),
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::StartVm,
            vm_id,
            "op-start-liveness",
            envelope(start),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::BootDidNotExecute)),
        "a boot-liveness timeout must use the typed retention code: {result:?}"
    );
    assert_eq!(
        h.adapter
            .start_calls
            .lock()
            .expect("start calls")
            .as_slice(),
        [vm_id]
    );
}

#[tokio::test]
async fn start_stop_reboot_passthrough() {
    let h = harness(None);
    let vm_id = "vm-e";

    let start = MutationCommand::StartVm {
        vm_id: VmId::new(vm_id).expect("vm id"),
    };
    h.runtime
        .execute(entry(
            OperationKind::StartVm,
            vm_id,
            "op-start",
            envelope(start),
        ))
        .await
        .expect("start succeeds");

    let stop = MutationCommand::StopVm {
        vm_id: VmId::new(vm_id).expect("vm id"),
    };
    h.runtime
        .execute(entry(
            OperationKind::StopVm,
            vm_id,
            "op-stop",
            envelope(stop),
        ))
        .await
        .expect("stop succeeds");

    let reboot = MutationCommand::RebootVm {
        vm_id: VmId::new(vm_id).expect("vm id"),
    };
    h.runtime
        .execute(entry(
            OperationKind::RebootVm,
            vm_id,
            "op-reboot",
            envelope(reboot),
        ))
        .await
        .expect("reboot succeeds");
}

/// #1256 slice 2: acceptance-only serialization is insufficient when the host
/// has fewer free hugepages than the sum of accepted stopped-VM reservations.
/// With total=16 and free=12 (4 externally occupied), two stopped 8-page VMs
/// both pass acceptance; the node-local materialization critical section plus
/// fresh-probe/Core revalidation must let only the first reach the adapter and
/// refuse the second `HUGE_PAGE_CAPACITY_EXHAUSTED` before VMM materialization.
#[tokio::test]
async fn concurrent_hugepage_start_materialization_serializes_and_refuses_second() {
    let dir = tempfile::tempdir().expect("tempdir");
    let core_dir = dir.path().join("core");
    std::fs::create_dir_all(&core_dir).expect("core dir");
    std::fs::set_permissions(&core_dir, std::fs::Permissions::from_mode(0o700))
        .expect("core dir mode");
    let runtime_dir = dir.path().join("runtime");
    let adapter =
        Arc::new(MockCloudHypervisorAdapter::default().with_runtime_dir(runtime_dir.clone()));
    let controller = Arc::new(MockHostResourceController::new());
    let runtime = Arc::new(
        CloudHypervisorCoreRuntime::new(adapter.clone(), controller, runtime_dir)
            .with_volume_in_use(Arc::new(NoVolumeInUse))
            .with_volume_generation(Arc::new(StaticVolumeGeneration(Some(3)))),
    );
    let host = HostIdentity {
        id: HostId::new("node-hugepage-serial").unwrap(),
        resource_version: ResourceVersion::ONE,
    };
    let mut service =
        OperationService::create_new(&core_dir.join("core.db"), &host).expect("core service");
    let probe_adapter = adapter.clone();
    service.set_hugepage_probe_provider(Arc::new(move || {
        let free_pages = if probe_adapter.start_calls.lock().unwrap().is_empty() {
            12
        } else {
            // The first VMM consumed its 8 pages; 4 remain externally occupied.
            4
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        HugePageHostSnapshot::ok(
            2_097_152,
            now,
            vec![HugePagePoolSnapshot {
                page_size_bytes: 2_097_152,
                total_pages: 16,
                free_pages,
                reserved_pages: 0,
                surplus_pages: 0,
            }],
        )
    }));

    let vm_ids = ["vm-hp-serial-a", "vm-hp-serial-b"];
    for vm_id in vm_ids {
        let mut def = definition(vm_id, 0, 0);
        def.compute = ComputeSpec::new(2, 16 * 1024 * 1024).expect("compute");
        def.hypervisor_tuning = Some(HypervisorTuning {
            memory_hugepages: Some(true),
            memory_hugepage_size_bytes: Some(2_097_152),
            ..HypervisorTuning::default()
        });
        service
            .submit(online_seed_submission(
                MutationCommand::CreateVm {
                    definition: def.clone(),
                },
                &format!("seed-hp-create-{vm_id}"),
                &format!("seed-hp-create-key-{vm_id}"),
                Some(ResourceVersion::ONE),
            ))
            .expect("create accepted with total=16/free=12");
        service
            .persist_observed_vm_state(&def.id, ObservedPowerState::Stopped)
            .expect("observed stopped");
    }

    let (authority, join) = AuthorityActor::spawn(service, 16).expect("authority actor");
    runtime.bind_migration_authority(authority.clone()).await;

    let mut entries = Vec::new();
    for (index, vm_id) in vm_ids.into_iter().enumerate() {
        let vm_id = VmId::new(vm_id).expect("vm id");
        let current = authority.vm(vm_id.clone()).await.expect("current vm");
        let accepted = authority
            .submit(online_seed_submission(
                MutationCommand::StartVm { vm_id },
                &format!("op-hp-serial-start-{index}"),
                &format!("key-hp-serial-start-{index}"),
                Some(current.resource_version),
            ))
            .await
            .expect("both starts accepted while free=12");
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        let token = AttemptToken::new(format!("attempt-hp-serial-{index}")).unwrap();
        let entry = match authority
            .execution_handle()
            .claim_attempt(accepted.operation.id, token)
            .await
            .expect("claim start")
        {
            ClaimResult::Acquired(entry) => entry,
            other => panic!("expected acquired start entry, got {other:?}"),
        };
        entries.push(entry);
    }
    assert_eq!(entries.len(), 2);

    let (result_a, result_b) = tokio::join!(
        runtime.execute(entries.remove(0)),
        runtime.execute(entries.remove(0))
    );
    let results = [result_a, result_b];
    assert_eq!(
        results.iter().filter(|result| result.is_ok()).count(),
        1,
        "exactly one start may materialize: {results:?}"
    );
    assert_eq!(
        results
            .iter()
            .filter(|result| matches!(result, Err(RuntimeFailure::HugePageCapacityExhausted(_))))
            .count(),
        1,
        "the competing start must refuse HUGE_PAGE_CAPACITY_EXHAUSTED: {results:?}"
    );
    assert_eq!(
        adapter.start_calls.lock().unwrap().len(),
        1,
        "the refused start must never reach adapter.start_vm"
    );

    let _ = authority.shutdown().await;
    join.join().await.unwrap();
}

struct HugePageRuntimeAuthority {
    _dir: TempDir,
    authority: AuthorityHandle,
    join: Option<AuthorityActorJoin>,
    snapshot: Arc<std::sync::Mutex<HugePageHostSnapshot>>,
}

impl HugePageRuntimeAuthority {
    async fn finish(mut self) {
        let _ = self.authority.shutdown().await;
        if let Some(join) = self.join.take() {
            join.join().await.unwrap();
        }
    }
}

fn hugepage_runtime_snapshot(free_pages: u64) -> HugePageHostSnapshot {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    HugePageHostSnapshot::ok(
        2_097_152,
        now,
        vec![HugePagePoolSnapshot {
            page_size_bytes: 2_097_152,
            total_pages: 16,
            free_pages,
            reserved_pages: 0,
            surplus_pages: 0,
        }],
    )
}

async fn spawn_hugepage_runtime_authority(
    initial_free_pages: u64,
    seed: impl FnOnce(&mut OperationService),
) -> HugePageRuntimeAuthority {
    let dir = tempfile::tempdir().expect("tempdir");
    let core_dir = dir.path().join("core");
    std::fs::create_dir_all(&core_dir).expect("core dir");
    std::fs::set_permissions(&core_dir, std::fs::Permissions::from_mode(0o700))
        .expect("core dir mode");
    let host = HostIdentity {
        id: HostId::new("node-hugepage-admission").unwrap(),
        resource_version: ResourceVersion::ONE,
    };
    let mut service =
        OperationService::create_new(&core_dir.join("core.db"), &host).expect("core service");
    let snapshot = Arc::new(std::sync::Mutex::new(hugepage_runtime_snapshot(
        initial_free_pages,
    )));
    let provider_snapshot = Arc::clone(&snapshot);
    service
        .set_hugepage_probe_provider(Arc::new(move || provider_snapshot.lock().unwrap().clone()));
    seed(&mut service);
    let (authority, join) = AuthorityActor::spawn(service, 16).expect("authority actor");
    HugePageRuntimeAuthority {
        _dir: dir,
        authority,
        join: Some(join),
        snapshot,
    }
}

fn seed_hugepage_runtime_vm(
    service: &mut OperationService,
    vm_id: &str,
    observed: ObservedPowerState,
) {
    let mut def = definition(vm_id, 0, 0);
    def.compute = ComputeSpec::new(2, 16 * 1024 * 1024).expect("compute");
    def.hypervisor_tuning = Some(HypervisorTuning {
        memory_hugepages: Some(true),
        memory_hugepage_size_bytes: Some(2_097_152),
        ..HypervisorTuning::default()
    });
    service
        .submit(online_seed_submission(
            MutationCommand::CreateVm {
                definition: def.clone(),
            },
            &format!("seed-hp-create-{vm_id}"),
            &format!("seed-hp-create-key-{vm_id}"),
            Some(ResourceVersion::ONE),
        ))
        .expect("hugepage create accepted under free=12");
    service
        .persist_observed_vm_state(&def.id, observed)
        .expect("persist stale observed state");
}

async fn claim_hugepage_operation(
    authority: &AuthorityHandle,
    vm_id: &str,
    command: MutationCommand,
    operation_id: &str,
) -> OperationJournalEntry {
    let current = authority
        .vm(VmId::new(vm_id).unwrap())
        .await
        .expect("current VM");
    let accepted = authority
        .submit(online_seed_submission(
            command,
            operation_id,
            &format!("key-{operation_id}"),
            Some(current.resource_version),
        ))
        .await
        .expect("operation accepted under free=12");
    assert_eq!(accepted.disposition, Acceptance::Accepted);
    let token = AttemptToken::new(format!("attempt-{operation_id}")).unwrap();
    match authority
        .execution_handle()
        .claim_attempt(accepted.operation.id, token)
        .await
        .expect("claim operation")
    {
        ClaimResult::Acquired(entry) => entry,
        other => panic!("expected acquired entry, got {other:?}"),
    }
}

/// #1256 slice 2 finding 2: durable `observed_power_state` alone must never
/// let a materialization path skip the fresh free-page check. A stale
/// Running/Paused row with a dead/missing VMM (adapter has no runtime entry
/// and the `/proc` socket-owner scan proves no live VMM) must refuse
/// `HUGE_PAGE_CAPACITY_EXHAUSTED` before the adapter is invoked.
#[tokio::test]
async fn stale_observed_running_or_paused_with_dead_vmm_refuses_hugepage_materialization() {
    for (label, kind, observed) in [
        (
            "start-stale-running",
            OperationKind::StartVm,
            ObservedPowerState::Running,
        ),
        (
            "reboot-stale-running",
            OperationKind::RebootVm,
            ObservedPowerState::Running,
        ),
        (
            "resume-stale-paused",
            OperationKind::ResumeVm,
            ObservedPowerState::Paused,
        ),
    ] {
        let h = harness(None);
        let vm_id = format!("vm-hp-stale-{label}");
        let fixture = spawn_hugepage_runtime_authority(12, |service| {
            seed_hugepage_runtime_vm(service, &vm_id, observed);
        })
        .await;
        h.runtime
            .bind_migration_authority(fixture.authority.clone())
            .await;
        // If the guard ever lets the call through, these knobs make the
        // adapter attempt fail as Internal instead of a capacity refusal.
        *h.adapter.fail_start.lock().unwrap() = true;
        *h.adapter.fail_resume.lock().unwrap() = true;
        let vm = VmId::new(&vm_id).unwrap();
        let command = match kind {
            OperationKind::StartVm => MutationCommand::StartVm { vm_id: vm },
            OperationKind::RebootVm => MutationCommand::RebootVm { vm_id: vm },
            OperationKind::ResumeVm => MutationCommand::ResumeVm { vm_id: vm },
            _ => unreachable!(),
        };
        let entry = claim_hugepage_operation(
            &fixture.authority,
            &vm_id,
            command,
            &format!("op-hp-stale-{label}"),
        )
        .await;
        // The host now has only 4 free pages while this VM needs 8.
        *fixture.snapshot.lock().unwrap() = hugepage_runtime_snapshot(4);
        let result = h.runtime.execute(entry).await;
        assert!(
            matches!(result, Err(RuntimeFailure::HugePageCapacityExhausted(_))),
            "{label}: stale observed {observed:?} with dead VMM must refuse capacity: {result:?}"
        );
        assert!(
            h.adapter.start_calls.lock().unwrap().is_empty(),
            "{label}: refusal must precede adapter start/respawn"
        );
        assert!(
            h.adapter.resume_calls.lock().unwrap().is_empty(),
            "{label}: refusal must precede adapter resume"
        );
        assert!(
            h.adapter.lifecycle_calls.lock().unwrap().is_empty(),
            "{label}: refusal must precede any adapter lifecycle materialization"
        );
        assert_eq!(
            h.adapter.vm_info_calls.lock().unwrap().as_slice(),
            [vm_id.as_str()],
            "{label}: runtime must probe actual VMM liveness once"
        );
        fixture.finish().await;
    }
}

/// #1256 slice 2 finding 2 companion: when the runtime proves a live VMM
/// already owns the paused VM's hugepage allocation, resume reuses that
/// allocation without requiring fresh free pages.
#[tokio::test]
async fn live_vmm_resume_reuses_hugepage_allocation_without_free_pages() {
    let h = harness(None);
    let vm_id = "vm-hp-live-resume";
    let fixture = spawn_hugepage_runtime_authority(12, |service| {
        seed_hugepage_runtime_vm(service, vm_id, ObservedPowerState::Paused);
    })
    .await;
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    h.adapter.seed_vm(vm_id, "Paused");
    let entry = claim_hugepage_operation(
        &fixture.authority,
        vm_id,
        MutationCommand::ResumeVm {
            vm_id: VmId::new(vm_id).unwrap(),
        },
        "op-hp-live-resume",
    )
    .await;
    *fixture.snapshot.lock().unwrap() = hugepage_runtime_snapshot(4);
    let result = h.runtime.execute(entry).await;
    assert!(
        result.is_ok(),
        "live paused resume must succeed: {result:?}"
    );
    assert_eq!(
        h.adapter.resume_calls.lock().unwrap().as_slice(),
        [vm_id],
        "resume must reach the existing live VMM"
    );
    fixture.finish().await;
}

/// #1256 slice 2 finding 2 restore paths: a fresh restore (no marker) and a
/// dead/absent retry after a prior completed restore (`restored_paused`) or
/// interrupted restore (`restore_intent`) materialize a new VMM and must
/// require fresh free pages even when the durable row says Running/Paused.
#[tokio::test]
async fn stale_observed_running_or_paused_refuses_restore_materialization_without_free_pages() {
    for (label, observed, phase) in [
        ("fresh-no-marker-running", ObservedPowerState::Running, None),
        ("fresh-no-marker-paused", ObservedPowerState::Paused, None),
        (
            "restored-paused-dead-retry",
            ObservedPowerState::Paused,
            Some(RestorePhase::RestoredPaused),
        ),
        (
            "restore-intent-dead-retry",
            ObservedPowerState::Running,
            Some(RestorePhase::RestoreIntent),
        ),
    ] {
        let h = harness(None);
        let vm_id = format!("vm-hp-restore-{label}");
        let fixture = spawn_hugepage_runtime_authority(12, |service| {
            seed_hugepage_runtime_vm(service, &vm_id, observed);
        })
        .await;
        h.runtime
            .bind_migration_authority(fixture.authority.clone())
            .await;
        let snapshot_dir = seed_snapshot_restore_with_config(
            &h,
            &vm_id,
            "snap-1",
            restore_config_with_compute(&h, &vm_id, 2, 16 * 1024 * 1024),
        );
        let canonical = std::fs::canonicalize(&snapshot_dir).expect("canonical snapshot");
        let canonical_text = canonical.to_string_lossy().into_owned();
        if let Some(phase) = phase {
            write_restore_marker(&h, &vm_id, phase, &canonical_text);
        }
        let current = fixture
            .authority
            .vm(VmId::new(&vm_id).unwrap())
            .await
            .expect("current VM");
        let entry = claim_hugepage_operation(
            &fixture.authority,
            &vm_id,
            MutationCommand::RestoreSnapshot {
                vm_id: VmId::new(&vm_id).unwrap(),
                snapshot_path: "snap-1".to_string(),
                expected_generation: current.resource_version,
                restore_options: Default::default(),
            },
            &format!("op-hp-restore-{label}"),
        )
        .await;
        *fixture.snapshot.lock().unwrap() = hugepage_runtime_snapshot(4);
        let result = h.runtime.execute(entry).await;
        assert!(
            matches!(result, Err(RuntimeFailure::HugePageCapacityExhausted(_))),
            "{label}: stale observed {observed:?} restore must refuse capacity: {result:?}"
        );
        assert!(
            h.adapter
                .restore_snapshot_fresh_calls
                .lock()
                .unwrap()
                .is_empty(),
            "{label}: refusal must precede adapter fresh restore"
        );
        let marker_phase = read_marker(&vm_dir_path(&h, &vm_id))
            .expect("read marker")
            .map(|marker| marker.phase);
        assert_eq!(
            marker_phase, phase,
            "{label}: refusal must not advance or create the restore marker"
        );
        fixture.finish().await;
    }
}

/// D-CL1 rule 3 executor gate: records what the runtime asked and what it
/// admitted, so a refusal can be distinguished from a silent adapter call.
#[derive(Default)]
struct RecordingFenceOracle {
    fence: std::sync::Mutex<bool>,
    authorized: std::sync::Mutex<Option<String>>,
    resume_authorized: std::sync::Mutex<Option<String>>,
    refusals: std::sync::Mutex<Vec<(String, String)>>,
    admitted: std::sync::Mutex<Vec<(String, String)>>,
    resume_refusals: std::sync::Mutex<Vec<(String, String)>>,
    resume_admissions: std::sync::Mutex<Vec<(String, String)>>,
    fence_on_next_resume_check: std::sync::Mutex<bool>,
    admit_next_resume_check_then_fence: std::sync::Mutex<bool>,
}

impl RecordingFenceOracle {
    fn fenced_with_authorization(operation_id: Option<&str>) -> Arc<Self> {
        let oracle = Arc::new(Self::default());
        *oracle.fence.lock().unwrap() = true;
        *oracle.authorized.lock().unwrap() = operation_id.map(str::to_string);
        oracle
    }

    fn fenced_with_resume_authorization(operation_id: Option<&str>) -> Arc<Self> {
        let oracle = Arc::new(Self::default());
        *oracle.fence.lock().unwrap() = true;
        *oracle.resume_authorized.lock().unwrap() = operation_id.map(str::to_string);
        oracle
    }

    fn enforcement_rewrite(&self) {
        *self.authorized.lock().unwrap() = None;
        *self.resume_authorized.lock().unwrap() = None;
    }

    fn enforcement_fence(&self) {
        *self.fence.lock().unwrap() = true;
        self.enforcement_rewrite();
    }

    /// Model a lease-enforcement fence written during the snapshot pause
    /// window: the VM is unfenced when pause runs, and the next resume check
    /// observes a fresh enforcement fence with no authorization.
    fn fence_on_next_resume_check(&self) {
        *self.fence_on_next_resume_check.lock().unwrap() = true;
    }

    /// Model a lease-enforcement fence persisted after the first post-snapshot
    /// resume check admitted and before the adapter sends `vm.resume`: the
    /// first check returns `None`, then the durable fence appears so the
    /// immediate pre-resume re-check must refuse.
    fn admit_next_resume_check_then_fence(&self) {
        *self.admit_next_resume_check_then_fence.lock().unwrap() = true;
    }

    fn is_fenced(&self) -> bool {
        *self.fence.lock().unwrap()
    }
}

#[async_trait::async_trait]
impl chv_agent_runtime_ch::core_runtime::LeaseFenceOracle for RecordingFenceOracle {
    async fn start_refusal(&self, vm_id: &str, operation_id: &str) -> Option<String> {
        if !*self.fence.lock().unwrap() {
            return None;
        }
        let authorized = self.authorized.lock().unwrap().clone();
        if authorized.as_deref() == Some(operation_id) {
            return None;
        }
        self.refusals
            .lock()
            .unwrap()
            .push((vm_id.to_string(), operation_id.to_string()));
        Some(format!(
            "NFS_LEASE_FENCED_VM: {vm_id} is fenced; {operation_id} is not authorized"
        ))
    }

    async fn start_admitted(&self, vm_id: &str, operation_id: &str) {
        let authorized = self.authorized.lock().unwrap().clone();
        if authorized.as_deref() == Some(operation_id) {
            *self.fence.lock().unwrap() = false;
        }
        self.admitted
            .lock()
            .unwrap()
            .push((vm_id.to_string(), operation_id.to_string()));
    }

    async fn resume_refusal(&self, vm_id: &str, operation_id: &str) -> Option<String> {
        if std::mem::take(&mut *self.fence_on_next_resume_check.lock().unwrap()) {
            self.enforcement_fence();
        }
        if std::mem::take(&mut *self.admit_next_resume_check_then_fence.lock().unwrap()) {
            // This check observes no fence and admits; enforcement persists
            // the durable fence before the adapter actually sends vm.resume.
            self.enforcement_fence();
            return None;
        }
        if !*self.fence.lock().unwrap() {
            return None;
        }
        let authorized = self.resume_authorized.lock().unwrap().clone();
        if authorized.as_deref() == Some(operation_id) {
            return None;
        }
        self.resume_refusals
            .lock()
            .unwrap()
            .push((vm_id.to_string(), operation_id.to_string()));
        Some(format!(
            "NFS_LEASE_FENCED_VM: {vm_id} is fenced; resume {operation_id} is not authorized"
        ))
    }

    async fn resume_admitted(&self, vm_id: &str, operation_id: &str) {
        let mut authorized = self.resume_authorized.lock().unwrap();
        if authorized.as_deref() == Some(operation_id) {
            *authorized = None;
        }
        drop(authorized);
        self.resume_admissions
            .lock()
            .unwrap()
            .push((vm_id.to_string(), operation_id.to_string()));
    }
}

fn fenced_runtime(
    h: &Harness,
    oracle: Arc<RecordingFenceOracle>,
) -> Arc<CloudHypervisorCoreRuntime> {
    Arc::new(
        CloudHypervisorCoreRuntime::new(
            h.adapter.clone(),
            h.controller.clone(),
            h.runtime_dir.clone(),
        )
        .with_lease_fence_oracle(oracle),
    )
}

#[tokio::test]
async fn lease_fenced_start_and_reboot_are_refused_before_the_adapter() {
    let h = harness(None);
    let oracle = RecordingFenceOracle::fenced_with_authorization(None);
    let runtime = fenced_runtime(&h, oracle.clone());
    let vm_id = "vm-fenced";

    for (kind, command) in [
        (
            OperationKind::StartVm,
            MutationCommand::StartVm {
                vm_id: VmId::new(vm_id).expect("vm id"),
            },
        ),
        (
            OperationKind::RebootVm,
            MutationCommand::RebootVm {
                vm_id: VmId::new(vm_id).expect("vm id"),
            },
        ),
    ] {
        let op_id = format!("op-{kind:?}");
        let result = runtime
            .execute(entry(kind, vm_id, &op_id, envelope(command)))
            .await;
        assert!(
            matches!(result, Err(RuntimeFailure::Conflict)),
            "{kind:?} for a fenced VM must be refused with Conflict, got {result:?}"
        );
        assert!(
            oracle.admitted.lock().unwrap().is_empty(),
            "a refused {kind:?} must never reach the adapter (start_admitted is only called after a successful adapter call)"
        );
    }
    assert_eq!(
        oracle.refusals.lock().unwrap().len(),
        2,
        "both start-family operations consulted the oracle"
    );
    assert!(oracle.is_fenced(), "the fence survives a refused start");
}

#[tokio::test]
async fn authorized_start_is_admitted_and_clears_the_fence() {
    let h = harness(None);
    let oracle = RecordingFenceOracle::fenced_with_authorization(Some("op-authorized"));
    let runtime = fenced_runtime(&h, oracle.clone());
    let vm_id = "vm-authorized";

    runtime
        .execute(entry(
            OperationKind::StartVm,
            vm_id,
            "op-authorized",
            envelope(MutationCommand::StartVm {
                vm_id: VmId::new(vm_id).expect("vm id"),
            }),
        ))
        .await
        .expect("the authorized operation is admitted");

    assert_eq!(
        oracle.admitted.lock().unwrap().as_slice(),
        [(vm_id.to_string(), "op-authorized".to_string())],
        "the adapter call happened before start_admitted"
    );
    assert!(
        !oracle.is_fenced(),
        "a successful authorized start clears the fence"
    );

    // A different operation is still refused after the clear only if a new
    // fence exists; here the authorization is simply not reusable.
    let oracle = RecordingFenceOracle::fenced_with_authorization(Some("op-authorized"));
    let runtime = fenced_runtime(&h, oracle.clone());
    let result = runtime
        .execute(entry(
            OperationKind::RebootVm,
            vm_id,
            "op-other",
            envelope(MutationCommand::RebootVm {
                vm_id: VmId::new(vm_id).expect("vm id"),
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "the authorization is scoped to one operation id"
    );
}

/// Row 9: pause is not a start-family effect, so it never consults or admits
/// the lease fence; a fenced VM can still be paused.
#[tokio::test]
async fn pause_does_not_consult_or_admit_the_start_fence() {
    let h = harness(None);
    let oracle = RecordingFenceOracle::fenced_with_authorization(None);
    let runtime = fenced_runtime(&h, oracle.clone());
    let vm_id = "vm-pause-fenced";

    let pause = runtime
        .execute(entry(
            OperationKind::PauseVm,
            vm_id,
            "op-pause",
            envelope(MutationCommand::PauseVm {
                vm_id: VmId::new(vm_id).expect("vm id"),
            }),
        ))
        .await;
    assert!(pause.is_ok(), "pause must succeed: {pause:?}");
    assert_eq!(h.adapter.pause_calls.lock().unwrap().as_slice(), [vm_id]);
    assert!(oracle.refusals.lock().unwrap().is_empty());
    assert!(oracle.resume_refusals.lock().unwrap().is_empty());
    assert!(oracle.admitted.lock().unwrap().is_empty());
    assert!(oracle.resume_admissions.lock().unwrap().is_empty());
    assert!(oracle.is_fenced());
}

/// Row 9: a fenced VM's resume is refused by the executor unless the handler
/// persisted an operation-scoped resume authorization for this exact Core
/// operation. This is also the crash-restarted `Accepted` replay path where
/// the handler authority check does not run again.
#[tokio::test]
async fn fenced_resume_without_persisted_authorization_is_refused() {
    let h = harness(None);
    let oracle = RecordingFenceOracle::fenced_with_authorization(None);
    let runtime = fenced_runtime(&h, oracle.clone());
    let vm_id = "vm-resume-unauthorized";

    let result = runtime
        .execute(entry(
            OperationKind::ResumeVm,
            vm_id,
            "op-resume",
            envelope(MutationCommand::ResumeVm {
                vm_id: VmId::new(vm_id).expect("vm id"),
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "a fenced resume without resume authorization must be refused, got {result:?}"
    );
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert_eq!(
        oracle.resume_refusals.lock().unwrap().as_slice(),
        [(vm_id.to_string(), "op-resume".to_string())]
    );
    assert!(oracle.resume_admissions.lock().unwrap().is_empty());
    assert!(oracle.is_fenced(), "a refused resume retains the fence");
}

/// Row 9: a VM that was unfenced when the handler submitted but became fenced
/// before execution must not resume without a matching persisted authorization.
#[tokio::test]
async fn resume_is_refused_when_a_fence_appears_before_execution() {
    let h = harness(None);
    let oracle = Arc::new(RecordingFenceOracle::default());
    let runtime = fenced_runtime(&h, oracle.clone());
    oracle.enforcement_fence();
    let vm_id = "vm-resume-new-fence";

    let result = runtime
        .execute(entry(
            OperationKind::ResumeVm,
            vm_id,
            "op-resume",
            envelope(MutationCommand::ResumeVm {
                vm_id: VmId::new(vm_id).expect("vm id"),
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "a resume racing a new enforcement fence must be refused, got {result:?}"
    );
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(oracle.is_fenced());
}

/// Row 9: the executor admits the operation-scoped resume authorization, calls
/// the adapter once, clears only that authorization, and retains the fence.
#[tokio::test]
async fn authorized_resume_is_admitted_clears_authorization_and_keeps_fence() {
    let h = harness(None);
    let oracle = RecordingFenceOracle::fenced_with_resume_authorization(Some("op-resume"));
    let runtime = fenced_runtime(&h, oracle.clone());
    let vm_id = "vm-resume-authorized";

    let resume = runtime
        .execute(entry(
            OperationKind::ResumeVm,
            vm_id,
            "op-resume",
            envelope(MutationCommand::ResumeVm {
                vm_id: VmId::new(vm_id).expect("vm id"),
            }),
        ))
        .await;
    assert!(resume.is_ok(), "authorized resume must succeed: {resume:?}");
    assert_eq!(
        h.adapter.resume_calls.lock().unwrap().as_slice(),
        [vm_id],
        "resume reaches the adapter once"
    );
    assert_eq!(
        oracle.resume_admissions.lock().unwrap().as_slice(),
        [(vm_id.to_string(), "op-resume".to_string())]
    );
    assert!(
        oracle.admitted.lock().unwrap().is_empty(),
        "resume never reports a start admission"
    );
    assert!(
        oracle.is_fenced(),
        "a successful resume retains the lease fence"
    );

    // The authorization is cleared after admission; a replay of the same
    // operation id is refused rather than resumed again.
    let replay = runtime
        .execute(entry(
            OperationKind::ResumeVm,
            vm_id,
            "op-resume",
            envelope(MutationCommand::ResumeVm {
                vm_id: VmId::new(vm_id).expect("vm id"),
            }),
        ))
        .await;
    assert!(
        matches!(replay, Err(RuntimeFailure::Conflict)),
        "the resume authorization is single-use, got {replay:?}"
    );
    assert_eq!(h.adapter.resume_calls.lock().unwrap().as_slice(), [vm_id]);
}

/// Row 9: an enforcement rewrite invalidates a persisted resume authorization
/// even if its operation id matches.
#[tokio::test]
async fn enforcement_rewrite_invalidates_a_prior_resume_authorization() {
    let h = harness(None);
    let oracle = RecordingFenceOracle::fenced_with_resume_authorization(Some("op-resume"));
    oracle.enforcement_rewrite();
    let runtime = fenced_runtime(&h, oracle.clone());
    let vm_id = "vm-resume-rewritten";

    let result = runtime
        .execute(entry(
            OperationKind::ResumeVm,
            vm_id,
            "op-resume",
            envelope(MutationCommand::ResumeVm {
                vm_id: VmId::new(vm_id).expect("vm id"),
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "a rewritten fence must invalidate the resume authorization, got {result:?}"
    );
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(oracle.is_fenced());
}

#[tokio::test]
async fn enforcement_rewrite_invalidates_a_prior_start_authorization() {
    let h = harness(None);
    let oracle = RecordingFenceOracle::fenced_with_authorization(Some("op-start"));
    oracle.enforcement_rewrite();
    let runtime = fenced_runtime(&h, oracle.clone());
    let vm_id = "vm-rewritten";

    let result = runtime
        .execute(entry(
            OperationKind::StartVm,
            vm_id,
            "op-start",
            envelope(MutationCommand::StartVm {
                vm_id: VmId::new(vm_id).expect("vm id"),
            }),
        ))
        .await;

    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "a fence rewritten by enforcement (no authorization) must refuse the prior operation, got {result:?}"
    );
    assert!(oracle.admitted.lock().unwrap().is_empty());
    assert!(oracle.is_fenced());
}

#[tokio::test]
async fn running_vm_network_attachment_commands_are_refused_without_side_effects() {
    let h = harness(None);
    let vm_id = "vm-f";
    let vm = VmId::new(vm_id).expect("vm id");
    // Seed a live VM so the assertions prove an existing VMM is unchanged,
    // not merely that a fresh adapter remains empty.
    h.adapter.seed_vm(vm_id, "Running");
    let before_vms = format!("{:?}", *h.adapter.vms.lock().unwrap());
    let before_states = h.adapter.vm_states.lock().unwrap().clone();
    let attachment = NetworkAttachmentRef {
        attachment_id: format!("{vm_id}-netx"),
        network_ref: "net-x".to_string(),
        mac_address: None,
        addressing: None,
        firewall_policy_json: None,
        l2: None,
    };
    let cases: Vec<(OperationKind, MutationCommand)> = vec![
        (
            OperationKind::AttachNetwork,
            MutationCommand::AttachNetwork {
                vm_id: vm.clone(),
                attachment: attachment.clone(),
                online: false,
            },
        ),
        (
            OperationKind::DetachNetwork,
            MutationCommand::DetachNetwork {
                vm_id: vm.clone(),
                attachment_id: format!("{vm_id}-netx"),
            },
        ),
        (
            OperationKind::ReplaceNetworkAttachment,
            MutationCommand::ReplaceNetworkAttachment {
                vm_id: vm.clone(),
                attachment_id: format!("{vm_id}-netx"),
                attachment: NetworkAttachmentRef {
                    network_ref: "net-y".to_string(),
                    ..attachment
                },
            },
        ),
    ];
    for (op_index, (kind, command)) in cases.into_iter().enumerate() {
        let result = h
            .runtime
            .execute(entry(
                kind,
                vm_id,
                &format!("op-{}-{}", kind_name(kind), op_index),
                envelope(command),
            ))
            .await;
        assert!(
            matches!(
                result,
                Err(RuntimeFailure::NetworkAttachmentRequiresStoppedVm)
            ),
            "{kind:?} must be typed stopped-VM Unsupported for a running VM, got {result:?}"
        );
    }
    // Stopped-only admission refuses all three commands before any
    // adapter/controller side effect: the seeded VM config and observed state
    // are unchanged and every adapter/controller call log is empty. The
    // projection paths are exercised separately by the stopped-VM tests.
    let after_vms = format!("{:?}", *h.adapter.vms.lock().unwrap());
    assert_eq!(
        after_vms, before_vms,
        "network attachment commands must not create or mutate a VMM"
    );
    assert_eq!(
        *h.adapter.vm_states.lock().unwrap(),
        before_states,
        "network attachment commands must not change observed VM state"
    );
    assert!(
        h.adapter.start_calls.lock().unwrap().is_empty(),
        "network attachment commands must not start a VM"
    );
    assert!(
        h.adapter.pause_calls.lock().unwrap().is_empty(),
        "network attachment commands must not pause a VM"
    );
    assert!(
        h.adapter.resume_calls.lock().unwrap().is_empty(),
        "network attachment commands must not resume a VM"
    );
    assert!(
        h.adapter.added_disks.lock().unwrap().is_empty(),
        "network attachment commands must not add disks"
    );
    assert!(
        h.adapter.added_disk_params.lock().unwrap().is_empty(),
        "network attachment commands must not record hotplug disk params"
    );
    assert!(
        h.adapter.removed_devices.lock().unwrap().is_empty(),
        "network attachment commands must not remove devices"
    );
    assert!(
        h.adapter.snapshot_calls.lock().unwrap().is_empty(),
        "network attachment commands must not snapshot a VM"
    );
    assert!(
        h.adapter.lifecycle_calls.lock().unwrap().is_empty(),
        "network attachment commands must not drive lifecycle calls"
    );
    assert!(
        h.adapter.update_calls.lock().unwrap().is_empty(),
        "network attachment commands must not update VM compute"
    );
    assert!(
        h.adapter
            .restore_snapshot_fresh_calls
            .lock()
            .unwrap()
            .is_empty(),
        "network attachment commands must not restore a snapshot"
    );
    let controller = &h.controller;
    assert!(
        calls(controller).is_empty(),
        "network attachment commands must not touch host resources: {:?}",
        calls(controller)
    );
    assert!(controller.open_options.lock().unwrap().is_empty());
    assert!(controller.open_locators.lock().unwrap().is_empty());
    assert!(controller.open_read_only.lock().unwrap().is_empty());
    assert!(controller.snapshot_calls.lock().unwrap().is_empty());
    assert!(controller.clone_calls.lock().unwrap().is_empty());
    assert!(controller.destroy_calls.lock().unwrap().is_empty());
    assert!(controller.delete_snapshot_calls.lock().unwrap().is_empty());
    assert!(controller.restore_snapshot_calls.lock().unwrap().is_empty());
    assert!(controller
        .restore_snapshot_fences
        .lock()
        .unwrap()
        .is_empty());
    assert!(controller.provision_calls.lock().unwrap().is_empty());
    assert!(controller.resize_calls.lock().unwrap().is_empty());
}

fn seed_network_config_with_cpus(
    h: &Harness,
    vm_id: &str,
    state: &str,
    net: serde_json::Value,
    boot_vcpus: u32,
) {
    h.adapter.seed_vm(vm_id, state);
    let dir = vm_dir_path(h, vm_id);
    std::fs::create_dir_all(&dir).expect("vm dir");
    let payload = serde_json::json!({
        "cpus": {"boot_vcpus": boot_vcpus, "max_vcpus": boot_vcpus},
        "memory": {"size": 1024},
        "disks": [],
        "net": net,
    });
    std::fs::write(dir.join("vm-config.json"), payload.to_string()).expect("write config");
}

fn seed_network_config(h: &Harness, vm_id: &str, state: &str, net: serde_json::Value) {
    seed_network_config_with_cpus(h, vm_id, state, net, 1);
}

fn network_attachment(attachment_id: &str, network_ref: &str, mac: &str) -> NetworkAttachmentRef {
    let mut octets = mac.split(':');
    let _ = octets.next();
    NetworkAttachmentRef {
        attachment_id: attachment_id.to_string(),
        network_ref: network_ref.to_string(),
        mac_address: Some(mac.to_string()),
        addressing: Some(cellhv_core_types::NicAddressing {
            ip_address: format!("10.200.0.{}", 10 + (attachment_id.len() % 200)),
            cidr: "10.200.0.0/24".to_string(),
            gateway: "10.200.0.1".to_string(),
        }),
        firewall_policy_json: None,
        l2: None,
    }
}

#[tokio::test]
async fn stopped_vm_network_attach_writes_config_and_nwd_port() {
    let h = harness(None);
    let vm_id = "vm-net-attach";
    seed_network_config(&h, vm_id, "Stopped", serde_json::json!([]));
    let attachment = network_attachment("nic-a", "net-a", "02:00:00:00:00:01");
    let result = h
        .runtime
        .execute(entry(
            OperationKind::AttachNetwork,
            vm_id,
            "op-net-attach",
            envelope(MutationCommand::AttachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment,
                online: false,
            }),
        ))
        .await;
    assert!(result.is_ok(), "stopped attach must converge: {result:?}");
    let config: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).expect("config"),
    )
    .expect("config json");
    let net = config["net"].as_array().expect("net array");
    assert_eq!(net.len(), 1);
    assert_eq!(net[0]["id"], "nic-a::net-a");
    assert_eq!(net[0]["mac"], "02:00:00:00:00:01");
    assert_eq!(net[0]["tap"], "tap-nic-a::net-a");
    assert!(
        net[0].get("num_queues").is_none() && net[0].get("queue_size").is_none(),
        "1-vCPU Core attach must omit default net queue keys: {:?}",
        net[0]
    );
    let log = calls(&h.controller);
    assert!(
        is_subsequence(&log, &["ensure:net-a", "attach_nic:nic-a::net-a",]),
        "topology then nwd attach: {log:?}"
    );
    assert!(log.iter().any(|call| call.starts_with("policy:net-a:")));
    assert_eq!(
        *h.controller.nic_attach_multi_queue.lock().unwrap(),
        vec![false],
        "1-vCPU Core attach must create a plain tap"
    );
}

#[tokio::test]
async fn stopped_vm_network_attach_propagates_mtu_to_config_sidecar_seed_and_topology() {
    let h = harness(None);
    let vm_id = "vm-net-attach-mtu";
    seed_network_config(&h, vm_id, "Stopped", serde_json::json!([]));
    let mut attachment = network_attachment("nic-a", "net-a", "02:00:00:00:00:41");
    attachment.l2 = Some(cellhv_core_types::NetworkAttachmentL2 {
        mtu: Some(1400),
        ..Default::default()
    });
    let result = h
        .runtime
        .execute(entry(
            OperationKind::AttachNetwork,
            vm_id,
            "op-net-attach-mtu",
            envelope(MutationCommand::AttachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment,
                online: false,
            }),
        ))
        .await;
    assert!(result.is_ok(), "stopped attach must converge: {result:?}");

    assert_eq!(
        *h.controller.network_l2_mtus.lock().unwrap(),
        vec![("net-a".to_string(), Some(1400))],
        "stopped attach must propagate the network L2 MTU to topology ensure"
    );
    let vm_dir = vm_dir_path(&h, vm_id);
    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap())
            .unwrap();
    assert_eq!(config["net"][0]["mtu"], serde_json::json!(1400));
    let sidecar: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(vm_dir.join("network-attachments.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(sidecar["attachments"][0]["mtu"], serde_json::json!(1400));
    let network_config =
        std::fs::read_to_string(vm_dir.join("seed").join("network-config")).unwrap();
    assert!(
        network_config.contains("    mtu: 1400\n"),
        "{network_config}"
    );
}

#[tokio::test]
async fn stopped_vm_network_attach_invalid_mtu_fails_closed_before_side_effects() {
    let h = harness(None);
    let vm_id = "vm-net-attach-bad-mtu";
    seed_network_config(&h, vm_id, "Stopped", serde_json::json!([]));
    let config_path = vm_dir_path(&h, vm_id).join("vm-config.json");
    let before = std::fs::read_to_string(&config_path).unwrap();
    let mut attachment = network_attachment("nic-a", "net-a", "02:00:00:00:00:42");
    attachment.l2 = Some(cellhv_core_types::NetworkAttachmentL2 {
        mtu: Some(1279),
        ..Default::default()
    });
    let result = h
        .runtime
        .execute(entry(
            OperationKind::AttachNetwork,
            vm_id,
            "op-net-attach-bad-mtu",
            envelope(MutationCommand::AttachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment,
                online: false,
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::InvalidRequest)),
        "out-of-range network MTU must fail closed typed InvalidRequest, got {result:?}"
    );
    assert!(
        calls(&h.controller).is_empty(),
        "invalid MTU must fail before any topology/firewall/nwd call: {:?}",
        calls(&h.controller)
    );
    assert!(h.controller.nic_attach_requests.lock().unwrap().is_empty());
    assert_eq!(
        std::fs::read_to_string(&config_path).unwrap(),
        before,
        "invalid MTU refusal must not rewrite vm-config.json"
    );
    assert!(
        !vm_dir_path(&h, vm_id)
            .join("network-attachments.json")
            .exists(),
        "invalid MTU refusal must not persist sidecar metadata"
    );
}

#[tokio::test]
async fn stopped_vm_network_attach_persists_derived_net_queues_for_boot_vcpus() {
    let h = harness(None);
    let vm_id = "vm-net-attach-mq";
    seed_network_config_with_cpus(&h, vm_id, "Stopped", serde_json::json!([]), 4);
    let attachment = network_attachment("nic-mq", "net-mq", "02:00:00:00:00:11");
    let result = h
        .runtime
        .execute(entry(
            OperationKind::AttachNetwork,
            vm_id,
            "op-net-attach-mq",
            envelope(MutationCommand::AttachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment,
                online: false,
            }),
        ))
        .await;
    assert!(result.is_ok(), "stopped attach must converge: {result:?}");
    let config: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).expect("config"),
    )
    .expect("config json");
    let net = config["net"].as_array().expect("net array");
    assert_eq!(net.len(), 1);
    assert_eq!(
        net[0],
        serde_json::json!({
            "id": "nic-mq::net-mq",
            "mac": "02:00:00:00:00:11",
            "tap": "tap-nic-mq::net-mq",
            "num_queues": 8,
        }),
        "Core stopped attach must persist the 4-vCPU derived NIC queue layout"
    );
    assert_eq!(
        *h.controller.nic_attach_multi_queue.lock().unwrap(),
        vec![true],
        "4-vCPU Core attach must create a multi_queue tap"
    );
}

#[tokio::test]
async fn stopped_vm_network_attach_malformed_persisted_cpus_fails_closed_before_nwd() {
    let h = harness(None);
    let vm_id = "vm-net-attach-bad-cpus";
    h.adapter.seed_vm(vm_id, "Stopped");
    let dir = vm_dir_path(&h, vm_id);
    std::fs::create_dir_all(&dir).expect("vm dir");
    let payload = serde_json::json!({
        "cpus": {"boot_vcpus": 0, "max_vcpus": 1},
        "memory": {"size": 1024},
        "disks": [],
        "net": [],
    });
    let config_path = dir.join("vm-config.json");
    std::fs::write(&config_path, payload.to_string()).expect("write config");
    let before = std::fs::read_to_string(&config_path).expect("read config");
    let result = h
        .runtime
        .execute(entry(
            OperationKind::AttachNetwork,
            vm_id,
            "op-net-attach-bad-cpus",
            envelope(MutationCommand::AttachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment: network_attachment("nic-a", "net-a", "02:00:00:00:00:31"),
                online: false,
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Internal)),
        "malformed persisted boot vCPUs must fail closed, got {result:?}"
    );
    assert!(
        calls(&h.controller).is_empty(),
        "malformed persisted config must fail before topology/policy/nwd side effects: {:?}",
        calls(&h.controller)
    );
    assert!(
        h.controller.nic_attach_requests.lock().unwrap().is_empty(),
        "malformed persisted config must not reach nwd attach"
    );
    assert_eq!(
        std::fs::read_to_string(&config_path).expect("read config"),
        before,
        "refusal must leave persisted config untouched"
    );
}

#[tokio::test]
async fn running_vm_network_attach_is_refused_typed() {
    let h = harness(None);
    let vm_id = "vm-net-running";
    seed_network_config(&h, vm_id, "Running", serde_json::json!([]));
    let before = std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).unwrap();
    let result = h
        .runtime
        .execute(entry(
            OperationKind::AttachNetwork,
            vm_id,
            "op-net-running-attach",
            envelope(MutationCommand::AttachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment: network_attachment("nic-a", "net-a", "02:00:00:00:00:01"),
                online: false,
            }),
        ))
        .await;
    assert!(
        matches!(
            result,
            Err(RuntimeFailure::NetworkAttachmentRequiresStoppedVm)
        ),
        "running VM attach must be typed Unsupported, got {result:?}"
    );
    assert!(calls(&h.controller).is_empty(), "no host side effects");
    assert_eq!(
        std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).unwrap(),
        before,
        "running refusal must leave the persisted config untouched"
    );
}

#[tokio::test]
async fn stopped_vm_network_mutations_reject_colon_ids_and_ambiguous_legacy_ports() {
    let h = harness(None);
    let vm_id = "vm-net-colon";
    seed_network_config(&h, vm_id, "Stopped", serde_json::json!([]));

    let attach = h
        .runtime
        .execute(entry(
            OperationKind::AttachNetwork,
            vm_id,
            "op-net-colon-attach",
            envelope(MutationCommand::AttachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment: network_attachment("a::b", "net-a", "02:00:00:00:00:11"),
                online: false,
            }),
        ))
        .await;
    assert!(
        matches!(attach, Err(RuntimeFailure::InvalidRequest)),
        "colon attachment id must fail typed InvalidRequest, got {attach:?}"
    );
    let attach_network = h
        .runtime
        .execute(entry(
            OperationKind::AttachNetwork,
            vm_id,
            "op-net-colon-network",
            envelope(MutationCommand::AttachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment: network_attachment("nic-a", "net::b", "02:00:00:00:00:12"),
                online: false,
            }),
        ))
        .await;
    assert!(
        matches!(attach_network, Err(RuntimeFailure::InvalidRequest)),
        "colon network id must fail typed InvalidRequest, got {attach_network:?}"
    );
    let detach = h
        .runtime
        .execute(entry(
            OperationKind::DetachNetwork,
            vm_id,
            "op-net-colon-detach",
            envelope(MutationCommand::DetachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "a::b".to_string(),
            }),
        ))
        .await;
    assert!(
        matches!(detach, Err(RuntimeFailure::InvalidRequest)),
        "colon detach id must fail typed InvalidRequest, got {detach:?}"
    );
    let replace = h
        .runtime
        .execute(entry(
            OperationKind::ReplaceNetworkAttachment,
            vm_id,
            "op-net-colon-replace",
            envelope(MutationCommand::ReplaceNetworkAttachment {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-a".to_string(),
                attachment: network_attachment("nic-a", "net::b", "02:00:00:00:00:13"),
            }),
        ))
        .await;
    assert!(
        matches!(replace, Err(RuntimeFailure::InvalidRequest)),
        "colon replace network id must fail typed InvalidRequest, got {replace:?}"
    );
    assert!(
        calls(&h.controller).is_empty(),
        "invalid colon requests must have no host side effects"
    );

    // A persisted ambiguous legacy port id must not be prefix-matched as
    // attachment "a"; fail closed and leave the config untouched.
    let h = harness(None);
    let vm_id = "vm-net-ambiguous-legacy";
    let config = serde_json::json!([
        {"id": "a::net::x", "mac": "02:00:00:00:00:21", "tap": "tap-ambiguous"}
    ]);
    seed_network_config(&h, vm_id, "Stopped", config.clone());
    let before = std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).unwrap();
    let detach_a = h
        .runtime
        .execute(entry(
            OperationKind::DetachNetwork,
            vm_id,
            "op-net-ambiguous-detach-a",
            envelope(MutationCommand::DetachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "a".to_string(),
            }),
        ))
        .await;
    assert!(
        matches!(detach_a, Err(RuntimeFailure::Conflict)),
        "ambiguous persisted port must fail closed typed Conflict, got {detach_a:?}"
    );
    assert!(
        calls(&h.controller).is_empty(),
        "ambiguous persisted port must not be detached"
    );
    assert_eq!(
        std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).unwrap(),
        before,
        "ambiguous persisted config must stay untouched"
    );
}

#[tokio::test]
async fn stopped_vm_network_attach_rolls_back_nwd_port_when_config_write_fails() {
    let h = harness(None);
    let vm_id = "vm-net-attach-rollback";
    seed_network_config(&h, vm_id, "Stopped", serde_json::json!([]));
    // Make the post-attach seed rebuild fail so config persistence fails
    // after nwd has already created the tap.
    std::fs::write(vm_dir_path(&h, vm_id).join("seed"), b"blocking-file").unwrap();
    let result = h
        .runtime
        .execute(entry(
            OperationKind::AttachNetwork,
            vm_id,
            "op-net-attach-rollback",
            envelope(MutationCommand::AttachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment: network_attachment("nic-a", "net-a", "02:00:00:00:00:01"),
                online: false,
            }),
        ))
        .await;
    assert!(
        result.is_err(),
        "config persistence failure must fail: {result:?}"
    );
    let log = calls(&h.controller);
    assert!(
        is_subsequence(
            &log,
            &["attach_nic:nic-a::net-a", "detach_nic:nic-a::net-a",]
        ),
        "failed config write must roll the nwd port back: {log:?}"
    );
}

#[tokio::test]
async fn stopped_vm_network_detach_removes_nwd_port_and_config_idempotently() {
    let h = harness(None);
    let vm_id = "vm-net-detach";
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"id": "nic-a::net-a", "mac": "02:00:00:00:00:01", "tap": "tap-nic-a::net-a"}
        ]),
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-a::net-a",
            "attachment_id": "nic-a",
            "network_id": "net-a",
            "mac_address": "02:00:00:00:00:01",
            "ip_address": "10.54.0.10",
            "cidr": "10.54.0.0/24",
            "gateway": "10.54.0.1",
        }]),
    );
    let result = h
        .runtime
        .execute(entry(
            OperationKind::DetachNetwork,
            vm_id,
            "op-net-detach",
            envelope(MutationCommand::DetachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-a".to_string(),
            }),
        ))
        .await;
    assert!(result.is_ok(), "stopped detach must converge: {result:?}");
    let config: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).expect("config"),
    )
    .expect("config json");
    assert_eq!(config["net"].as_array().map(Vec::len), Some(0));
    assert!(calls(&h.controller)
        .iter()
        .any(|call| call == "detach_nic:nic-a::net-a"));

    let replay = h
        .runtime
        .execute(entry(
            OperationKind::DetachNetwork,
            vm_id,
            "op-net-detach-replay",
            envelope(MutationCommand::DetachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-a".to_string(),
            }),
        ))
        .await;
    assert!(
        replay.is_ok(),
        "detach of a missing attachment must converge idempotently: {replay:?}"
    );
}

#[tokio::test]
async fn stopped_vm_network_replace_propagates_new_mtu_to_config_sidecar_and_seed() {
    let h = harness(None);
    let vm_id = "vm-net-replace-mtu";
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"id": "nic-a::net-a", "mac": "02:00:00:00:00:51", "tap": "tap-old", "mtu": 1400}
        ]),
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-a::net-a",
            "attachment_id": "nic-a",
            "network_id": "net-a",
            "mac_address": "02:00:00:00:00:51",
            "ip_address": "10.200.0.51",
            "cidr": "10.200.0.0/24",
            "gateway": "10.200.0.1",
            "mtu": 1400,
        }]),
    );
    let mut attachment = network_attachment_with_addressing(
        "nic-a",
        "net-b",
        "02:00:00:00:00:52",
        "10.200.0.52",
        "10.200.0.0/24",
        "10.200.0.1",
    );
    attachment.l2 = Some(cellhv_core_types::NetworkAttachmentL2 {
        mtu: Some(1280),
        ..Default::default()
    });
    let result = h
        .runtime
        .execute(entry(
            OperationKind::ReplaceNetworkAttachment,
            vm_id,
            "op-net-replace-mtu",
            envelope(MutationCommand::ReplaceNetworkAttachment {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-a".to_string(),
                attachment,
            }),
        ))
        .await;
    assert!(result.is_ok(), "stopped replace must converge: {result:?}");
    let vm_dir = vm_dir_path(&h, vm_id);
    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap())
            .unwrap();
    let net = config["net"].as_array().expect("net array");
    assert_eq!(net.len(), 1);
    assert_eq!(net[0]["id"], "nic-a::net-b");
    assert_eq!(net[0]["mtu"], serde_json::json!(1280));
    let sidecar: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(vm_dir.join("network-attachments.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(sidecar["attachments"][0]["port_id"], "nic-a::net-b");
    assert_eq!(sidecar["attachments"][0]["mtu"], serde_json::json!(1280));
    let network_config =
        std::fs::read_to_string(vm_dir.join("seed").join("network-config")).unwrap();
    assert!(
        network_config.contains("    mtu: 1280\n"),
        "{network_config}"
    );
    assert!(
        h.controller
            .network_l2_mtus
            .lock()
            .unwrap()
            .contains(&("net-b".to_string(), Some(1280))),
        "replace must propagate the new network L2 MTU to topology ensure"
    );
}

#[tokio::test]
async fn stopped_vm_network_replace_rollback_preserves_previous_mtu_in_artifacts() {
    let h = harness(None);
    let vm_id = "vm-net-replace-mtu-rollback";
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"id": "nic-a::net-a", "mac": "02:00:00:00:00:53", "tap": "tap-nic-a::net-a", "mtu": 1400}
        ]),
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-a::net-a",
            "attachment_id": "nic-a",
            "network_id": "net-a",
            "mac_address": "02:00:00:00:00:53",
            "ip_address": "10.200.0.53",
            "cidr": "10.200.0.0/24",
            "gateway": "10.200.0.1",
            "mtu": 1400,
        }]),
    );
    let vm_dir = vm_dir_path(&h, vm_id);
    let before_config = std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap();
    let before_sidecar = std::fs::read_to_string(vm_dir.join("network-attachments.json")).unwrap();
    std::fs::write(vm_dir.join("seed"), b"blocking-file").unwrap();
    let mut attachment = network_attachment_with_addressing(
        "nic-a",
        "net-b",
        "02:00:00:00:00:54",
        "10.200.0.54",
        "10.200.0.0/24",
        "10.200.0.1",
    );
    attachment.l2 = Some(cellhv_core_types::NetworkAttachmentL2 {
        mtu: Some(1300),
        ..Default::default()
    });
    let result = h
        .runtime
        .execute(entry(
            OperationKind::ReplaceNetworkAttachment,
            vm_id,
            "op-net-replace-mtu-rollback",
            envelope(MutationCommand::ReplaceNetworkAttachment {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-a".to_string(),
                attachment,
            }),
        ))
        .await;
    assert!(
        result.is_err(),
        "persistence failure must fail replace: {result:?}"
    );
    let log = calls(&h.controller);
    assert!(
        is_subsequence(
            &log,
            &[
                "attach_nic:nic-a::net-b",
                "detach_nic:nic-a::net-a",
                "attach_nic:nic-a::net-a",
                "detach_nic:nic-a::net-b",
            ]
        ),
        "failed replace must reattach the previous port and remove the new one: {log:?}"
    );
    assert_eq!(
        std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap(),
        before_config,
        "rollback must preserve the previous net MTU in config"
    );
    assert_eq!(
        std::fs::read_to_string(vm_dir.join("network-attachments.json")).unwrap(),
        before_sidecar,
        "rollback must preserve the previous net MTU in sidecar metadata"
    );
    let persisted: serde_json::Value = serde_json::from_str(&before_sidecar).unwrap();
    assert_eq!(persisted["attachments"][0]["mtu"], serde_json::json!(1400));
}

#[tokio::test]
async fn stopped_vm_network_replace_creates_new_port_before_removing_old() {
    let h = harness(None);
    let vm_id = "vm-net-replace";
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"id": "nic-a::net-a", "mac": "02:00:00:00:00:01", "tap": "tap-old"}
        ]),
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-a::net-a",
            "attachment_id": "nic-a",
            "network_id": "net-a",
            "mac_address": "02:00:00:00:00:01",
            "ip_address": "10.200.0.11",
            "cidr": "10.200.0.0/24",
            "gateway": "10.200.0.1",
        }]),
    );
    let result = h
        .runtime
        .execute(entry(
            OperationKind::ReplaceNetworkAttachment,
            vm_id,
            "op-net-replace",
            envelope(MutationCommand::ReplaceNetworkAttachment {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-a".to_string(),
                attachment: network_attachment("nic-a", "net-b", "02:00:00:00:00:02"),
            }),
        ))
        .await;
    assert!(result.is_ok(), "stopped replace must converge: {result:?}");
    let config: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).expect("config"),
    )
    .expect("config json");
    let net = config["net"].as_array().expect("net array");
    assert_eq!(net.len(), 1);
    assert_eq!(net[0]["id"], "nic-a::net-b");
    assert_eq!(net[0]["mac"], "02:00:00:00:00:02");
    assert_eq!(net[0]["tap"], "tap-nic-a::net-b");
    let log = calls(&h.controller);
    assert!(
        is_subsequence(
            &log,
            &["attach_nic:nic-a::net-b", "detach_nic:nic-a::net-a",]
        ),
        "replace must create the new port before deleting the old: {log:?}"
    );
}

#[tokio::test]
async fn stopped_vm_network_replace_same_network_updates_the_port_in_place() {
    let h = harness(None);
    let vm_id = "vm-net-replace-same-network";
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"id": "nic-a::net-a", "mac": "02:00:00:00:00:01", "tap": "tap-old"}
        ]),
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-a::net-a",
            "attachment_id": "nic-a",
            "network_id": "net-a",
            "mac_address": "02:00:00:00:00:01",
            "ip_address": "10.200.0.11",
            "cidr": "10.200.0.0/24",
            "gateway": "10.200.0.1",
        }]),
    );
    let result = h
        .runtime
        .execute(entry(
            OperationKind::ReplaceNetworkAttachment,
            vm_id,
            "op-net-replace-same-network",
            envelope(MutationCommand::ReplaceNetworkAttachment {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-a".to_string(),
                attachment: network_attachment("nic-a", "net-a", "02:00:00:00:00:02"),
            }),
        ))
        .await;
    assert!(
        result.is_ok(),
        "same-network replace must converge: {result:?}"
    );
    let config: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).expect("config"),
    )
    .expect("config json");
    let net = config["net"].as_array().expect("net array");
    assert_eq!(net.len(), 1);
    assert_eq!(net[0]["id"], "nic-a::net-a");
    assert_eq!(net[0]["mac"], "02:00:00:00:00:02");
    assert_eq!(net[0]["tap"], "tap-nic-a::net-a");
    let log = calls(&h.controller);
    assert!(
        log.iter().any(|call| call == "attach_nic:nic-a::net-a"),
        "same-network replace must re-ensure the existing port id: {log:?}"
    );
    assert!(
        !log.iter().any(|call| call == "detach_nic:nic-a::net-a"),
        "same-network replace must not delete the port it reuses: {log:?}"
    );
    let requests = h.controller.nic_attach_requests.lock().unwrap().clone();
    assert_eq!(
        requests.len(),
        1,
        "same-network replace attaches once: {requests:?}"
    );
    assert_eq!(
        requests[0].5, "02:00:00:00:00:01",
        "same-port replace must ask nwd to replace the previous MAC's DHCP reservation"
    );
    assert!(
        log.iter().any(
            |call| call == "replace_nic_dhcp:nic-a::net-a:02:00:00:00:00:01->02:00:00:00:00:02"
        ),
        "same-network replace must release the old MAC reservation: {log:?}"
    );

    // Same MAC with a new IP must re-assert the reservation against the same
    // MAC so nwd updates the IP in place rather than adding a duplicate.
    let h = harness(None);
    let vm_id = "vm-net-replace-same-mac-new-ip";
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"id": "nic-a::net-a", "mac": "02:00:00:00:00:03", "tap": "tap-old"}
        ]),
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-a::net-a",
            "attachment_id": "nic-a",
            "network_id": "net-a",
            "mac_address": "02:00:00:00:00:03",
            "ip_address": "10.200.0.76",
            "cidr": "10.200.0.0/24",
            "gateway": "10.200.0.1",
        }]),
    );
    let result = h
        .runtime
        .execute(entry(
            OperationKind::ReplaceNetworkAttachment,
            vm_id,
            "op-net-replace-same-mac-new-ip",
            envelope(MutationCommand::ReplaceNetworkAttachment {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-a".to_string(),
                attachment: network_attachment_with_addressing(
                    "nic-a",
                    "net-a",
                    "02:00:00:00:00:03",
                    "10.200.0.77",
                    "10.200.0.0/24",
                    "10.200.0.1",
                ),
            }),
        ))
        .await;
    assert!(
        result.is_ok(),
        "same-MAC new-IP replace must converge: {result:?}"
    );
    let requests = h.controller.nic_attach_requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(
        requests[0],
        (
            "nic-a::net-a".to_string(),
            vm_id.to_string(),
            "net-a".to_string(),
            "02:00:00:00:00:03".to_string(),
            "10.200.0.77".to_string(),
            "02:00:00:00:00:03".to_string(),
        ),
        "same-MAC new-IP replace must pass the same previous MAC and the new IP"
    );
    let log = calls(&h.controller);
    assert!(
        log.iter().any(
            |call| call == "replace_nic_dhcp:nic-a::net-a:02:00:00:00:00:03->02:00:00:00:00:03"
        ),
        "same-MAC replace must still re-assert DHCP with the same MAC: {log:?}"
    );
}

#[tokio::test]
async fn stopped_vm_network_same_port_replace_failure_compensates_previous_port() {
    let h = harness(Some("attach_nic:1"));
    let vm_id = "vm-net-same-port-replace-compensation";
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"id": "nic-a::net-a", "mac": "02:00:00:00:00:01", "tap": "tap-old"}
        ]),
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-a::net-a",
            "attachment_id": "nic-a",
            "network_id": "net-a",
            "mac_address": "02:00:00:00:00:01",
            "ip_address": "10.200.0.11",
            "cidr": "10.200.0.0/24",
            "gateway": "10.200.0.1",
        }]),
    );
    let dir = vm_dir_path(&h, vm_id);
    let before_config = std::fs::read_to_string(dir.join("vm-config.json")).unwrap();
    let before_sidecar = std::fs::read_to_string(dir.join("network-attachments.json")).unwrap();
    let result = h
        .runtime
        .execute(entry(
            OperationKind::ReplaceNetworkAttachment,
            vm_id,
            "op-net-same-port-replace-compensation",
            envelope(MutationCommand::ReplaceNetworkAttachment {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-a".to_string(),
                attachment: network_attachment_with_addressing(
                    "nic-a",
                    "net-a",
                    "02:00:00:00:00:02",
                    "10.200.0.22",
                    "10.200.0.0/24",
                    "10.200.0.1",
                ),
            }),
        ))
        .await;
    assert!(
        result.is_err(),
        "injected same-port attach failure must surface an error: {result:?}"
    );
    assert!(
        !matches!(result, Err(RuntimeFailure::RuntimeUnavailable)),
        "successful compensation must preserve the original failure, got {result:?}"
    );
    let log = calls(&h.controller);
    assert!(
        is_subsequence(&log, &["attach_nic:nic-a::net-a"]),
        "failed same-port replace must defensively reattach the previous port: {log:?}"
    );
    assert!(
        log.iter().any(|call| {
            call == "replace_nic_dhcp:nic-a::net-a:02:00:00:00:00:02->02:00:00:00:00:01"
        }),
        "compensation must restore the old DHCP reservation and release the attempted new MAC: {log:?}"
    );
    let requests = h.controller.nic_attach_requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(
        requests[0],
        (
            "nic-a::net-a".to_string(),
            vm_id.to_string(),
            "net-a".to_string(),
            "02:00:00:00:00:01".to_string(),
            "10.200.0.11".to_string(),
            "02:00:00:00:00:02".to_string(),
        ),
        "compensation must reattach the durable old MAC/IP and pass the attempted new MAC for DHCP rollback"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("vm-config.json")).unwrap(),
        before_config,
        "failed replace must not rewrite persisted config"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("network-attachments.json")).unwrap(),
        before_sidecar,
        "failed replace must not rewrite durable sidecar metadata"
    );
}

#[tokio::test]
async fn stopped_vm_network_same_port_config_rollback_recreates_old_plain_tap_for_legacy_net_entry()
{
    let h = harness(None);
    let vm_id = "vm-net-same-port-legacy-queue-rollback";
    // Legacy persisted entry without queue keys normalizes to CH's default
    // 2 net queues (a plain TAP), even though 4 vCPUs derive a multi_queue TAP
    // for a newly attached NIC.
    seed_network_config_with_cpus(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"id": "nic-a::net-a", "mac": "02:00:00:00:00:01", "tap": "tap-old"}
        ]),
        4,
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-a::net-a",
            "attachment_id": "nic-a",
            "network_id": "net-a",
            "mac_address": "02:00:00:00:00:01",
            "ip_address": "10.200.0.11",
            "cidr": "10.200.0.0/24",
            "gateway": "10.200.0.1",
        }]),
    );
    let dir = vm_dir_path(&h, vm_id);
    let before_config = std::fs::read_to_string(dir.join("vm-config.json")).unwrap();
    let before_sidecar = std::fs::read_to_string(dir.join("network-attachments.json")).unwrap();
    // The old TAP is absent, so the new 4-vCPU same-port attach creates a
    // fresh multi_queue TAP (new_tap_created=true). Block the seed rebuild so
    // config persistence fails after that attach.
    std::fs::write(dir.join("seed"), b"blocking-file").unwrap();
    let result = h
        .runtime
        .execute(entry(
            OperationKind::ReplaceNetworkAttachment,
            vm_id,
            "op-net-same-port-legacy-queue-rollback",
            envelope(MutationCommand::ReplaceNetworkAttachment {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-a".to_string(),
                attachment: network_attachment_with_addressing(
                    "nic-a",
                    "net-a",
                    "02:00:00:00:00:02",
                    "10.200.0.22",
                    "10.200.0.0/24",
                    "10.200.0.1",
                ),
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Internal)),
        "config persistence failure must preserve the original typed failure, got {result:?}"
    );
    let log = calls(&h.controller);
    assert!(
        is_subsequence(
            &log,
            &[
                "attach_nic:nic-a::net-a",
                "detach_nic:nic-a::net-a",
                "attach_nic:nic-a::net-a",
            ]
        ),
        "same-port config rollback must detach the newly created TAP before reattaching the old port: {log:?}"
    );
    assert_eq!(
        *h.controller.nic_attach_multi_queue.lock().unwrap(),
        vec![true, false],
        "new 4-vCPU attach must request multi_queue, then restore the old legacy entry as a plain TAP"
    );
    let requests = h.controller.nic_attach_requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_eq!(requests[0].3, "02:00:00:00:00:02");
    assert_eq!(
        requests[1],
        (
            "nic-a::net-a".to_string(),
            vm_id.to_string(),
            "net-a".to_string(),
            "02:00:00:00:00:01".to_string(),
            "10.200.0.11".to_string(),
            "02:00:00:00:00:02".to_string(),
        ),
        "rollback must reattach the durable old MAC/IP and release the attempted new MAC"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("vm-config.json")).unwrap(),
        before_config,
        "failed replace rollback must preserve vm-config"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("network-attachments.json")).unwrap(),
        before_sidecar,
        "failed replace rollback must preserve sidecar metadata"
    );
}

#[tokio::test]
async fn stopped_vm_network_same_port_replace_queue_change_recreates_preexisting_tap() {
    let h = harness(None);
    let vm_id = "vm-net-same-port-legacy-queue-success";
    // Legacy persisted entry without queue keys normalizes to CH's default
    // 2 net queues (plain TAP), while 4 vCPUs derive a multi_queue TAP.
    seed_network_config_with_cpus(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"id": "nic-a::net-a", "mac": "02:00:00:00:00:01", "tap": "tap-old"}
        ]),
        4,
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-a::net-a",
            "attachment_id": "nic-a",
            "network_id": "net-a",
            "mac_address": "02:00:00:00:00:01",
            "ip_address": "10.200.0.11",
            "cidr": "10.200.0.0/24",
            "gateway": "10.200.0.1",
        }]),
    );
    // The same-port TAP already exists (nwd would reuse it as-is without the
    // pre-detach, leaving a plain TAP behind a multi_queue persisted config).
    h.controller.mark_existing_tap_nic("nic-a::net-a");
    let result = h
        .runtime
        .execute(entry(
            OperationKind::ReplaceNetworkAttachment,
            vm_id,
            "op-net-same-port-legacy-queue-success",
            envelope(MutationCommand::ReplaceNetworkAttachment {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-a".to_string(),
                attachment: network_attachment_with_addressing(
                    "nic-a",
                    "net-a",
                    "02:00:00:00:00:02",
                    "10.200.0.22",
                    "10.200.0.0/24",
                    "10.200.0.1",
                ),
            }),
        ))
        .await;
    assert!(
        result.is_ok(),
        "same-port replace with a queue layout change must converge: {result:?}"
    );
    let log = calls(&h.controller);
    assert!(
        is_subsequence(
            &log,
            &["detach_nic:nic-a::net-a", "attach_nic:nic-a::net-a"]
        ),
        "same-port replace with a queue layout change must detach the old TAP before recreating it: {log:?}"
    );
    assert_eq!(
        log.iter()
            .filter(|call| call.starts_with("detach_nic:"))
            .count(),
        1,
        "successful replace should pre-detach the old TAP exactly once: {log:?}"
    );
    assert_eq!(
        *h.controller.nic_attach_multi_queue.lock().unwrap(),
        vec![true],
        "pre-detached replacement TAP must be created with multi_queue requested"
    );
    let requests = h.controller.nic_attach_requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0].3, "02:00:00:00:00:02");
    assert_eq!(
        requests[0].5, "02:00:00:00:00:01",
        "same-port replace must release the previous MAC's DHCP reservation"
    );
    assert!(
        h.controller.existing_tap_nic_ids.lock().unwrap().is_empty(),
        "detach must clear the pre-existing TAP marker so the replacement is not reused"
    );
    let config: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).expect("config"),
    )
    .expect("config json");
    assert_eq!(config["net"][0]["id"], "nic-a::net-a");
    assert_eq!(config["net"][0]["mac"], "02:00:00:00:00:02");
    assert_eq!(
        config["net"][0]["num_queues"], 8,
        "persisted config must carry the 4-vCPU multi-queue layout"
    );
}

#[tokio::test]
async fn stopped_vm_network_same_port_pre_detach_failure_restores_old_plain_tap() {
    let h = harness(Some("detach_nic:1"));
    let vm_id = "vm-net-same-port-queue-pre-detach-failure";
    seed_network_config_with_cpus(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"id": "nic-a::net-a", "mac": "02:00:00:00:00:01", "tap": "tap-old"}
        ]),
        4,
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-a::net-a",
            "attachment_id": "nic-a",
            "network_id": "net-a",
            "mac_address": "02:00:00:00:00:01",
            "ip_address": "10.200.0.11",
            "cidr": "10.200.0.0/24",
            "gateway": "10.200.0.1",
        }]),
    );
    let dir = vm_dir_path(&h, vm_id);
    let before_config = std::fs::read_to_string(dir.join("vm-config.json")).unwrap();
    let before_sidecar = std::fs::read_to_string(dir.join("network-attachments.json")).unwrap();
    let result = h
        .runtime
        .execute(entry(
            OperationKind::ReplaceNetworkAttachment,
            vm_id,
            "op-net-same-port-queue-pre-detach-failure",
            envelope(MutationCommand::ReplaceNetworkAttachment {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-a".to_string(),
                attachment: network_attachment_with_addressing(
                    "nic-a",
                    "net-a",
                    "02:00:00:00:00:02",
                    "10.200.0.22",
                    "10.200.0.0/24",
                    "10.200.0.1",
                ),
            }),
        ))
        .await;
    assert!(
        result.is_err(),
        "injected pre-detach failure must surface an error: {result:?}"
    );
    let log = calls(&h.controller);
    assert!(
        log.iter().any(|call| call == "attach_nic:nic-a::net-a"),
        "pre-detach failure must restore the previous port: {log:?}"
    );
    assert!(
        !log.iter().any(|call| call.starts_with("replace_nic_dhcp:")),
        "no new attach was attempted, so rollback must not rewrite DHCP reservations: {log:?}"
    );
    assert_eq!(
        *h.controller.nic_attach_multi_queue.lock().unwrap(),
        vec![false],
        "restored old port must keep the legacy entry's plain TAP"
    );
    let requests = h.controller.nic_attach_requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(
        requests[0],
        (
            "nic-a::net-a".to_string(),
            vm_id.to_string(),
            "net-a".to_string(),
            "02:00:00:00:00:01".to_string(),
            "10.200.0.11".to_string(),
            String::new(),
        ),
        "restore must reattach the durable old MAC/IP without claiming a new MAC replacement"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("vm-config.json")).unwrap(),
        before_config,
        "failed replace must preserve vm-config"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("network-attachments.json")).unwrap(),
        before_sidecar,
        "failed replace must preserve sidecar metadata"
    );
}

#[tokio::test]
async fn stopped_vm_network_same_port_attach_failure_with_queue_change_recreates_old_plain_tap() {
    let h = harness(Some("attach_nic:1"));
    let vm_id = "vm-net-same-port-queue-attach-failure";
    seed_network_config_with_cpus(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"id": "nic-a::net-a", "mac": "02:00:00:00:00:01", "tap": "tap-old"}
        ]),
        4,
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-a::net-a",
            "attachment_id": "nic-a",
            "network_id": "net-a",
            "mac_address": "02:00:00:00:00:01",
            "ip_address": "10.200.0.11",
            "cidr": "10.200.0.0/24",
            "gateway": "10.200.0.1",
        }]),
    );
    let result = h
        .runtime
        .execute(entry(
            OperationKind::ReplaceNetworkAttachment,
            vm_id,
            "op-net-same-port-queue-attach-failure",
            envelope(MutationCommand::ReplaceNetworkAttachment {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-a".to_string(),
                attachment: network_attachment_with_addressing(
                    "nic-a",
                    "net-a",
                    "02:00:00:00:00:02",
                    "10.200.0.22",
                    "10.200.0.0/24",
                    "10.200.0.1",
                ),
            }),
        ))
        .await;
    assert!(
        result.is_err(),
        "injected same-port attach failure must surface an error: {result:?}"
    );
    let log = calls(&h.controller);
    assert!(
        is_subsequence(
            &log,
            &["detach_nic:nic-a::net-a", "attach_nic:nic-a::net-a"]
        ),
        "same-port attach failure with a queue-flag change must detach before restoring the old port: {log:?}"
    );
    assert_eq!(
        *h.controller.nic_attach_multi_queue.lock().unwrap(),
        vec![false],
        "rollback must recreate the legacy entry's plain TAP after a multi_queue attach attempt fails"
    );
    let requests = h.controller.nic_attach_requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(
        requests[0],
        (
            "nic-a::net-a".to_string(),
            vm_id.to_string(),
            "net-a".to_string(),
            "02:00:00:00:00:01".to_string(),
            "10.200.0.11".to_string(),
            "02:00:00:00:00:02".to_string(),
        ),
        "compensation must reattach the durable old MAC/IP and release the attempted new MAC"
    );
}

#[tokio::test]
async fn stopped_vm_network_replace_rolls_back_new_port_when_old_detach_fails() {
    let h = harness(Some("detach_nic:1"));
    let vm_id = "vm-net-replace-rollback";
    let old_net = serde_json::json!([
        {"id": "nic-a::net-a", "mac": "02:00:00:00:00:01", "tap": "tap-old"}
    ]);
    seed_network_config(&h, vm_id, "Stopped", old_net.clone());
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-a::net-a",
            "attachment_id": "nic-a",
            "network_id": "net-a",
            "mac_address": "02:00:00:00:00:01",
            "ip_address": "10.200.0.11",
            "cidr": "10.200.0.0/24",
            "gateway": "10.200.0.1",
        }]),
    );
    let before = std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).unwrap();
    let result = h
        .runtime
        .execute(entry(
            OperationKind::ReplaceNetworkAttachment,
            vm_id,
            "op-net-replace-rollback",
            envelope(MutationCommand::ReplaceNetworkAttachment {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-a".to_string(),
                attachment: network_attachment("nic-a", "net-b", "02:00:00:00:00:02"),
            }),
        ))
        .await;
    assert!(
        result.is_err(),
        "old detach failure must fail the replace: {result:?}"
    );
    assert_eq!(
        std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).unwrap(),
        before,
        "rollback must preserve the old persisted config"
    );
    let log = calls(&h.controller);
    assert!(
        is_subsequence(
            &log,
            &["attach_nic:nic-a::net-b", "detach_nic:nic-a::net-b",]
        ),
        "old detach failure must roll back the new port: {log:?}"
    );
}

fn network_attachment_with_addressing(
    attachment_id: &str,
    network_ref: &str,
    mac: &str,
    ip: &str,
    cidr: &str,
    gateway: &str,
) -> NetworkAttachmentRef {
    NetworkAttachmentRef {
        attachment_id: attachment_id.to_string(),
        network_ref: network_ref.to_string(),
        mac_address: Some(mac.to_string()),
        addressing: Some(cellhv_core_types::NicAddressing {
            ip_address: ip.to_string(),
            cidr: cidr.to_string(),
            gateway: gateway.to_string(),
        }),
        firewall_policy_json: None,
        l2: None,
    }
}

fn seed_sidecar_metadata(h: &Harness, vm_id: &str, attachments: serde_json::Value) {
    let dir = vm_dir_path(h, vm_id);
    std::fs::create_dir_all(&dir).expect("vm dir");
    std::fs::write(
        dir.join("network-attachments.json"),
        serde_json::json!({"version": 1, "attachments": attachments}).to_string(),
    )
    .expect("write sidecar metadata");
}

fn seed_seed_network_config(h: &Harness, vm_id: &str, network_config: &str) {
    let seed_dir = vm_dir_path(h, vm_id).join("seed");
    std::fs::create_dir_all(&seed_dir).expect("seed dir");
    std::fs::write(seed_dir.join("network-config"), network_config)
        .expect("write seed network-config");
}

struct MockMutationProbe {
    calls: Arc<std::sync::atomic::AtomicUsize>,
    lock_was_held: Arc<std::sync::atomic::AtomicBool>,
    vmm_tracked_in_callback: Arc<std::sync::atomic::AtomicBool>,
    adapter: Arc<MockCloudHypervisorAdapter>,
    vm_id: String,
    fail: bool,
}

impl MockMutationProbe {
    fn new(adapter: Arc<MockCloudHypervisorAdapter>, vm_id: &str) -> Self {
        Self {
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            lock_was_held: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            vmm_tracked_in_callback: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            adapter,
            vm_id: vm_id.to_string(),
            fail: false,
        }
    }

    fn failing(adapter: Arc<MockCloudHypervisorAdapter>, vm_id: &str) -> Self {
        Self {
            fail: true,
            ..Self::new(adapter, vm_id)
        }
    }
}

#[async_trait::async_trait]
impl chv_agent_runtime_ch::adapter::StoppedVmNetworkMutation for MockMutationProbe {
    async fn apply(&self) -> Result<(), ChvError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let lock = self.adapter.vm_op_lock(&self.vm_id);
        self.lock_was_held.store(
            lock.try_lock().is_err(),
            std::sync::atomic::Ordering::SeqCst,
        );
        let tracked = self.adapter.vms.lock().unwrap().contains_key(&self.vm_id);
        self.vmm_tracked_in_callback
            .store(tracked, std::sync::atomic::Ordering::SeqCst);
        if self.fail {
            Err(ChvError::Internal {
                reason: "injected mock network mutation failure".to_string(),
            })
        } else {
            Ok(())
        }
    }
}

#[tokio::test]
async fn mock_stopped_vm_network_mutation_holds_lock_and_retires_vmm_before_callback() {
    for state in ["Stopped", "Created", "Shutdown"] {
        let adapter = Arc::new(MockCloudHypervisorAdapter::default());
        let vm_id = format!("vm-mock-net-{}", state.to_ascii_lowercase());
        adapter.seed_vm(&vm_id, state);
        let probe = MockMutationProbe::new(adapter.clone(), &vm_id);

        adapter
            .apply_stopped_vm_network_mutation(&vm_id, Some("op-mock-net"), &probe)
            .await
            .unwrap_or_else(|error| panic!("{state}: mutation failed: {error:?}"));
        assert_eq!(
            probe.calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "{state}: callback must run once"
        );
        assert!(
            probe
                .lock_was_held
                .load(std::sync::atomic::Ordering::SeqCst),
            "{state}: per-VM lifecycle lock must be held across the callback"
        );
        assert!(
            !probe
                .vmm_tracked_in_callback
                .load(std::sync::atomic::Ordering::SeqCst),
            "{state}: tracked VMM (even raw Stopped) must be retired before the callback"
        );
        assert!(
            !adapter.vms.lock().unwrap().contains_key(&vm_id),
            "{state}: stale-config VMM must be retired after callback success"
        );
        assert!(
            !adapter.vm_states.lock().unwrap().contains_key(&vm_id),
            "{state}: stale state entry must be removed"
        );
    }
}

#[tokio::test]
async fn mock_stopped_vm_network_mutation_failure_preserves_vmm_and_rejects_running_states() {
    for state in ["Stopped", "Created", "Shutdown"] {
        let adapter = Arc::new(MockCloudHypervisorAdapter::default());
        let vm_id = format!("vm-mock-net-fail-{}", state.to_ascii_lowercase());
        adapter.seed_vm(&vm_id, state);
        let probe = MockMutationProbe::failing(adapter.clone(), &vm_id);
        let error = adapter
            .apply_stopped_vm_network_mutation(&vm_id, Some("op-mock-net-fail"), &probe)
            .await
            .expect_err("injected failure must surface");
        assert!(
            matches!(
                error,
                chv_agent_runtime_ch::adapter::StoppedVmNetworkMutationError::Failed(
                    ChvError::Internal { .. }
                )
            ),
            "{state}: expected Failed(Internal), got {error:?}"
        );
        assert_eq!(probe.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(
            !probe
                .vmm_tracked_in_callback
                .load(std::sync::atomic::Ordering::SeqCst),
            "{state}: callback runs only after pre-callback teardown"
        );
        assert!(
            !adapter.vms.lock().unwrap().contains_key(&vm_id),
            "{state}: callback failure after successful teardown leaves the VMM truthfully retired"
        );
        assert!(
            !adapter.vm_states.lock().unwrap().contains_key(&vm_id),
            "{state}: callback failure after teardown removes the runtime state"
        );

        // Retry after the truthful callback failure converges through the
        // absent-VMM path without needing the retired entry.
        let retry = MockMutationProbe::new(adapter.clone(), &vm_id);
        adapter
            .apply_stopped_vm_network_mutation(&vm_id, Some("op-mock-net-retry"), &retry)
            .await
            .expect("retry must converge against the retired VMM");
        assert_eq!(retry.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    // Teardown failure must restore the VMM/state and prevent callback side
    // effects so a later retry can converge through the normal path.
    for state in ["Stopped", "Created", "Shutdown"] {
        let adapter = Arc::new(MockCloudHypervisorAdapter::default());
        let vm_id = format!("vm-mock-net-teardown-fail-{}", state.to_ascii_lowercase());
        adapter.seed_vm(&vm_id, state);
        adapter.fail_next_vmm_teardown_with(ChvError::Internal {
            reason: "injected mock teardown failure".to_string(),
        });
        let probe = MockMutationProbe::new(adapter.clone(), &vm_id);
        let error = adapter
            .apply_stopped_vm_network_mutation(&vm_id, Some("op-mock-net-teardown-fail"), &probe)
            .await
            .expect_err("injected teardown failure must surface");
        assert!(
            matches!(
                error,
                chv_agent_runtime_ch::adapter::StoppedVmNetworkMutationError::Failed(
                    ChvError::Internal { .. }
                )
            ),
            "{state}: expected Failed(Internal), got {error:?}"
        );
        assert_eq!(
            probe.calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "{state}: teardown failure must prevent callback side effects"
        );
        assert!(
            adapter.vms.lock().unwrap().contains_key(&vm_id),
            "{state}: teardown failure must restore the tracked VMM"
        );
        assert_eq!(
            adapter
                .vm_states
                .lock()
                .unwrap()
                .get(&vm_id)
                .map(String::as_str),
            Some(state),
            "{state}: teardown failure must restore the previous VM state"
        );

        let retry = MockMutationProbe::new(adapter.clone(), &vm_id);
        adapter
            .apply_stopped_vm_network_mutation(&vm_id, Some("op-mock-net-teardown-retry"), &retry)
            .await
            .expect("retry after restored teardown failure must converge");
        assert_eq!(retry.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(
            !adapter.vms.lock().unwrap().contains_key(&vm_id),
            "{state}: retry retires the restored VMM"
        );
    }

    for state in ["Running", "Paused", "Unknown"] {
        let adapter = Arc::new(MockCloudHypervisorAdapter::default());
        let vm_id = format!("vm-mock-net-reject-{}", state.to_ascii_lowercase());
        adapter.seed_vm(&vm_id, state);
        let probe = MockMutationProbe::new(adapter.clone(), &vm_id);
        let error = adapter
            .apply_stopped_vm_network_mutation(&vm_id, Some("op-mock-net-reject"), &probe)
            .await
            .expect_err("non-stopped state must be refused");
        assert!(
            matches!(
                error,
                chv_agent_runtime_ch::adapter::StoppedVmNetworkMutationError::RequiresStoppedVm { .. }
            ),
            "{state}: expected RequiresStoppedVm, got {error:?}"
        );
        assert_eq!(
            probe.calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "{state}: callback must not run"
        );
    }

    let adapter = Arc::new(MockCloudHypervisorAdapter::default());
    adapter.seed_vm("vm-mock-net-read-error", "Stopped");
    adapter.fail_next_get_vm_state();
    let probe = MockMutationProbe::new(adapter.clone(), "vm-mock-net-read-error");
    let error = adapter
        .apply_stopped_vm_network_mutation(
            "vm-mock-net-read-error",
            Some("op-mock-net-read-error"),
            &probe,
        )
        .await
        .expect_err("vm.info failure must fail closed");
    assert!(matches!(
        error,
        chv_agent_runtime_ch::adapter::StoppedVmNetworkMutationError::RequiresStoppedVm { .. }
    ));
    assert_eq!(probe.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn legacy_id_less_network_detach_fails_closed_without_metadata() {
    let h = harness(None);
    let vm_id = "vm-net-legacy-detach";
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"mac": "02:00:00:00:00:41", "tap": "tap-legacy"}
        ]),
    );
    let before = std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).unwrap();
    let result = h
        .runtime
        .execute(entry(
            OperationKind::DetachNetwork,
            vm_id,
            "op-net-legacy-detach",
            envelope(MutationCommand::DetachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-legacy".to_string(),
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "unresolved legacy id-less detach must fail closed typed Conflict, got {result:?}"
    );
    assert!(
        calls(&h.controller).is_empty(),
        "failing closed must not touch nwd: {:?}",
        calls(&h.controller)
    );
    assert_eq!(
        std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).unwrap(),
        before,
        "failing closed must not rewrite vm-config"
    );
    assert!(
        !vm_dir_path(&h, vm_id)
            .join("network-attachments.json")
            .exists(),
        "failing closed must not create metadata"
    );
}

struct NetworkAuthority {
    _dir: TempDir,
    authority: AuthorityHandle,
    join: Option<AuthorityActorJoin>,
}

impl NetworkAuthority {
    async fn with_attachment(vm_id: &str, attachment: NetworkAttachmentRef) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let core_dir = dir.path().join("core");
        std::fs::create_dir_all(&core_dir).expect("core dir");
        std::fs::set_permissions(&core_dir, std::fs::Permissions::from_mode(0o700))
            .expect("core dir mode");
        let host = HostIdentity {
            id: HostId::new("node-1").unwrap(),
            resource_version: ResourceVersion::ONE,
        };
        let mut service =
            OperationService::create_new(&core_dir.join("core.db"), &host).expect("core service");
        let mut definition = definition(vm_id, 0, 0);
        definition.networks = vec![attachment];
        service
            .submit(online_seed_submission(
                MutationCommand::CreateVm { definition },
                &format!("seed-create-{vm_id}"),
                &format!("seed-create-key-{vm_id}"),
                Some(ResourceVersion::ONE),
            ))
            .expect("create authority VM");
        let (authority, join) = AuthorityActor::spawn(service, 16).expect("authority actor");
        Self {
            _dir: dir,
            authority,
            join: Some(join),
        }
    }

    async fn finish(mut self) {
        let _ = self.authority.shutdown().await;
        if let Some(join) = self.join.take() {
            join.join().await.unwrap();
        }
    }
}

/// #1252a Low: the migration-authority metadata fallback must derive the
/// attachment identity version from durable artifacts (encoded for new VMs,
/// bare legacy for id-less pre-#1252a payloads) and fail closed on ambiguity.
#[tokio::test]
async fn network_metadata_authority_fallback_uses_persisted_identity_version() {
    // New encoded attachment: explicit encoded `net[].id` resolves to the
    // encoded nwd port id and detach converges on that port.
    let h = harness(None);
    let vm_id = "vm-auth-encoded";
    let fixture = NetworkAuthority::with_attachment(
        vm_id,
        network_attachment_with_addressing(
            "nic-auth",
            "net-auth",
            "02:00:00:00:00:a1",
            "10.201.0.11",
            "10.201.0.0/24",
            "10.201.0.1",
        ),
    )
    .await;
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"id": "nic-auth::net-auth", "mac": "02:00:00:00:00:a1", "tap": "tap-auth"}
        ]),
    );
    let result = h
        .runtime
        .execute(entry(
            OperationKind::DetachNetwork,
            vm_id,
            "op-auth-encoded",
            envelope(MutationCommand::DetachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-auth".to_string(),
            }),
        ))
        .await;
    assert!(
        result.is_ok(),
        "encoded attachment detach must resolve its encoded authority identity: {result:?}"
    );
    assert!(
        calls(&h.controller)
            .iter()
            .any(|call| call == "detach_nic:nic-auth::net-auth"),
        "encoded persisted identity must reach nwd: {:?}",
        calls(&h.controller)
    );
    fixture.finish().await;

    // Legacy id-less attachment: authority fallback resolves the legacy bare
    // `{vm_id}-{network_id}` nwd id from the unique persisted MAC.
    let h = harness(None);
    let vm_id = "vm-auth-legacy";
    let fixture = NetworkAuthority::with_attachment(
        vm_id,
        network_attachment_with_addressing(
            "nic-auth",
            "net-auth",
            "02:00:00:00:00:a2",
            "10.201.0.12",
            "10.201.0.0/24",
            "10.201.0.1",
        ),
    )
    .await;
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"mac": "02:00:00:00:00:a2", "tap": "tap-auth-legacy"}
        ]),
    );
    let result = h
        .runtime
        .execute(entry(
            OperationKind::DetachNetwork,
            vm_id,
            "op-auth-legacy",
            envelope(MutationCommand::DetachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-auth".to_string(),
            }),
        ))
        .await;
    assert!(
        result.is_ok(),
        "legacy id-less attachment detach must resolve its legacy authority identity: {result:?}"
    );
    assert!(
        calls(&h.controller)
            .iter()
            .any(|call| call == "detach_nic:vm-auth-legacy-net-auth"),
        "legacy id-less attachment must detach the bare legacy nwd id: {:?}",
        calls(&h.controller)
    );
    fixture.finish().await;

    // Ambiguous identity: two legacy id-less entries claim the attachment MAC,
    // so the authority fallback must fail closed instead of guessing.
    let h = harness(None);
    let vm_id = "vm-auth-ambiguous";
    let fixture = NetworkAuthority::with_attachment(
        vm_id,
        network_attachment_with_addressing(
            "nic-auth",
            "net-auth",
            "02:00:00:00:00:a3",
            "10.201.0.13",
            "10.201.0.0/24",
            "10.201.0.1",
        ),
    )
    .await;
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"mac": "02:00:00:00:00:a3", "tap": "tap-auth-a"},
            {"mac": "02:00:00:00:00:a3", "tap": "tap-auth-b"}
        ]),
    );
    let before = std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).unwrap();
    let result = h
        .runtime
        .execute(entry(
            OperationKind::DetachNetwork,
            vm_id,
            "op-auth-ambiguous",
            envelope(MutationCommand::DetachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-auth".to_string(),
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "ambiguous persisted identity must fail closed typed Conflict, got {result:?}"
    );
    assert!(
        calls(&h.controller).is_empty(),
        "ambiguous identity must not touch nwd: {:?}",
        calls(&h.controller)
    );
    assert_eq!(
        std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).unwrap(),
        before
    );

    // Missing identity evidence (empty persisted net[]) is equally ambiguous:
    // the authority fallback must not guess either identity version.
    seed_network_config(&h, vm_id, "Stopped", serde_json::json!([]));
    let result = h
        .runtime
        .execute(entry(
            OperationKind::DetachNetwork,
            vm_id,
            "op-auth-missing-evidence",
            envelope(MutationCommand::DetachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-auth".to_string(),
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "missing durable identity evidence must fail closed typed Conflict, got {result:?}"
    );
    assert!(
        calls(&h.controller).is_empty(),
        "missing evidence must not touch nwd: {:?}",
        calls(&h.controller)
    );
    fixture.finish().await;
}

#[tokio::test]
async fn legacy_id_less_network_detach_converges_when_sidecar_unambiguously_resolves_mac() {
    let h = harness(None);
    let vm_id = "vm-net-legacy-resolved";
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"mac": "02:00:00:00:00:42", "tap": "tap-legacy"}
        ]),
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-legacy::net-legacy",
            "attachment_id": "nic-legacy",
            "network_id": "net-legacy",
            "mac_address": "02:00:00:00:00:42",
            "ip_address": "10.55.0.42",
            "cidr": "10.55.0.0/24",
            "gateway": "10.55.0.1",
        }]),
    );
    let result = h
        .runtime
        .execute(entry(
            OperationKind::DetachNetwork,
            vm_id,
            "op-net-legacy-resolved",
            envelope(MutationCommand::DetachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-legacy".to_string(),
            }),
        ))
        .await;
    assert!(
        result.is_ok(),
        "unambiguously resolved legacy detach must converge: {result:?}"
    );
    let config: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(config["net"].as_array().map(Vec::len), Some(0));
    let log = calls(&h.controller);
    assert!(
        log.iter()
            .any(|call| call == "detach_nic:nic-legacy::net-legacy"),
        "resolved legacy port must be detached through nwd: {log:?}"
    );
    let metadata: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(vm_dir_path(&h, vm_id).join("network-attachments.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(metadata["attachments"].as_array().map(Vec::len), Some(0));
}

#[tokio::test]
async fn legacy_id_less_network_replace_resolves_by_mac_and_replaces_config_and_sidecar() {
    let h = harness(None);
    let vm_id = "vm-net-legacy-replace";
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"mac": "02:00:00:00:00:43", "tap": "tap-legacy"}
        ]),
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-legacy::net-a",
            "attachment_id": "nic-legacy",
            "network_id": "net-a",
            "mac_address": "02:00:00:00:00:43",
            "ip_address": "10.56.0.43",
            "cidr": "10.56.0.0/24",
            "gateway": "10.56.0.1",
        }]),
    );
    let result = h
        .runtime
        .execute(entry(
            OperationKind::ReplaceNetworkAttachment,
            vm_id,
            "op-net-legacy-replace",
            envelope(MutationCommand::ReplaceNetworkAttachment {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-legacy".to_string(),
                attachment: network_attachment_with_addressing(
                    "nic-legacy",
                    "net-b",
                    "02:00:00:00:00:44",
                    "10.57.0.44",
                    "10.57.0.0/24",
                    "10.57.0.1",
                ),
            }),
        ))
        .await;
    assert!(
        result.is_ok(),
        "legacy MAC-resolved replace must converge: {result:?}"
    );
    let config: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).unwrap(),
    )
    .unwrap();
    let net = config["net"].as_array().unwrap();
    assert_eq!(net.len(), 1);
    assert_eq!(net[0]["id"], "nic-legacy::net-b");
    assert_eq!(net[0]["mac"], "02:00:00:00:00:44");
    let metadata: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(vm_dir_path(&h, vm_id).join("network-attachments.json"))
            .expect("read network attachments metadata"),
    )
    .expect("parse network attachments metadata");
    let metadata = metadata["attachments"]
        .as_array()
        .expect("attachments array");
    assert_eq!(metadata.len(), 1);
    assert_eq!(metadata[0]["network_id"], "net-b");
    let log = calls(&h.controller);
    assert!(
        log.iter()
            .any(|call| call == "attach_nic:nic-legacy::net-b")
            && log
                .iter()
                .any(|call| call == "detach_nic:nic-legacy::net-a"),
        "legacy replace must swap nwd ports: {log:?}"
    );
}

#[tokio::test]
async fn legacy_id_less_seed_only_network_detach_recovers_real_cidr_from_seed() {
    let vm_id = "vm-net-legacy-seed-detach";
    let source = TestAttachmentSource::new(ObservedVmAttachments {
        volumes: Vec::new(),
        nics: vec![VmNicAttachmentRef {
            nic_id: "nic-legacy::net-legacy".to_string(),
            network_id: "net-legacy".to_string(),
            mac_address: "02:00:00:00:00:61".to_string(),
        }],
    });
    let h = harness_with(|rt| rt.with_observed_attachments(source));
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"mac": "02:00:00:00:00:61", "tap": "tap-legacy"}
        ]),
    );
    seed_seed_network_config(
        &h,
        vm_id,
        concat!(
            "version: 2\n",
            "ethernets:\n",
            "  id0:\n",
            "    match:\n",
            "      macaddress: \"02:00:00:00:00:61\"\n",
            "    dhcp4: false\n",
            "    addresses:\n",
            "      - 10.203.5.61/23\n",
            "    routes:\n",
            "      - to: default\n",
            "        via: 10.203.4.1\n",
        ),
    );
    let vm_dir = vm_dir_path(&h, vm_id);
    assert!(
        !vm_dir.join("network-attachments.json").exists(),
        "regression must exercise the seed-only recovery path without sidecar metadata"
    );

    let result = h
        .runtime
        .execute(entry(
            OperationKind::DetachNetwork,
            vm_id,
            "op-net-legacy-seed-detach",
            envelope(MutationCommand::DetachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-legacy".to_string(),
            }),
        ))
        .await;
    assert!(
        result.is_ok(),
        "seed-only legacy detach must reconstruct the real 10.203.4.0/23 subnet for preflight: {result:?}"
    );
    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap())
            .unwrap();
    assert_eq!(config["net"].as_array().map(Vec::len), Some(0));
    let log = calls(&h.controller);
    assert!(
        log.iter()
            .any(|call| call == "detach_nic:nic-legacy::net-legacy"),
        "seed-resolved legacy port must be detached through nwd: {log:?}"
    );
}

#[tokio::test]
async fn legacy_id_less_seed_only_network_replace_without_seed_gateway_omits_incomplete_addressing()
{
    let vm_id = "vm-net-legacy-seed-replace";
    let source = TestAttachmentSource::new(ObservedVmAttachments {
        volumes: Vec::new(),
        nics: vec![VmNicAttachmentRef {
            nic_id: "nic-legacy::net-legacy".to_string(),
            network_id: "net-legacy".to_string(),
            mac_address: "02:00:00:00:00:62".to_string(),
        }],
    });
    let h = harness_with(|rt| rt.with_observed_attachments(source));
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"mac": "02:00:00:00:00:62", "tap": "tap-legacy"}
        ]),
    );
    seed_seed_network_config(
        &h,
        vm_id,
        concat!(
            "version: 2\n",
            "ethernets:\n",
            "  id0:\n",
            "    match:\n",
            "      macaddress: \"02:00:00:00:00:62\"\n",
            "    dhcp4: false\n",
            "    addresses:\n",
            "      - 10.204.0.62/24\n",
        ),
    );
    let vm_dir = vm_dir_path(&h, vm_id);
    assert!(
        !vm_dir.join("network-attachments.json").exists(),
        "regression must exercise the seed-only recovery path without sidecar metadata"
    );

    let result = h
        .runtime
        .execute(entry(
            OperationKind::ReplaceNetworkAttachment,
            vm_id,
            "op-net-legacy-seed-replace",
            envelope(MutationCommand::ReplaceNetworkAttachment {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-legacy".to_string(),
                attachment: network_attachment_with_addressing(
                    "nic-legacy",
                    "net-new",
                    "02:00:00:00:00:63",
                    "10.205.0.63",
                    "10.205.0.0/24",
                    "10.205.0.1",
                ),
            }),
        ))
        .await;
    assert!(
        result.is_ok(),
        "seed-only legacy replace without a seed route must omit the incomplete CIDR/gateway tuple: {result:?}"
    );
    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap())
            .unwrap();
    let net = config["net"].as_array().unwrap();
    assert_eq!(net.len(), 1);
    assert_eq!(net[0]["id"], "nic-legacy::net-new");
    assert_eq!(net[0]["mac"], "02:00:00:00:00:63");
    let metadata: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(vm_dir.join("network-attachments.json"))
            .expect("read network attachments metadata"),
    )
    .expect("parse network attachments metadata");
    let metadata = metadata["attachments"]
        .as_array()
        .expect("attachments array");
    assert_eq!(metadata.len(), 1);
    assert_eq!(metadata[0]["network_id"], "net-new");
    let log = calls(&h.controller);
    assert!(
        log.iter()
            .any(|call| call == "attach_nic:nic-legacy::net-new")
            && log
                .iter()
                .any(|call| call == "detach_nic:nic-legacy::net-legacy"),
        "seed-resolved legacy replace must swap nwd ports: {log:?}"
    );
}

#[tokio::test]
async fn legacy_seed_only_detach_preserves_unrouted_remaining_nic_prefix_in_rebuilt_seed() {
    let vm_id = "vm-net-legacy-seed-remaining";
    let source = TestAttachmentSource::new(ObservedVmAttachments {
        volumes: Vec::new(),
        nics: vec![
            VmNicAttachmentRef {
                nic_id: "nic-mutated::net-a".to_string(),
                network_id: "net-a".to_string(),
                mac_address: "02:00:00:00:00:71".to_string(),
            },
            VmNicAttachmentRef {
                nic_id: "nic-retained::net-b".to_string(),
                network_id: "net-b".to_string(),
                mac_address: "02:00:00:00:00:72".to_string(),
            },
        ],
    });
    let h = harness_with(|rt| rt.with_observed_attachments(source));
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"mac": "02:00:00:00:00:71", "tap": "tap-a"},
            {"mac": "02:00:00:00:00:72", "tap": "tap-b"}
        ]),
    );
    seed_seed_network_config(
        &h,
        vm_id,
        concat!(
            "version: 2\n",
            "ethernets:\n",
            "  id0:\n",
            "    match:\n",
            "      macaddress: \"02:00:00:00:00:71\"\n",
            "    dhcp4: false\n",
            "    addresses:\n",
            "      - 10.203.5.71/23\n",
            "    routes:\n",
            "      - to: default\n",
            "        via: 10.203.4.1\n",
            "  id1:\n",
            "    match:\n",
            "      macaddress: \"02:00:00:00:00:72\"\n",
            "    dhcp4: false\n",
            "    addresses:\n",
            "      - 10.44.0.20/23\n",
        ),
    );
    let vm_dir = vm_dir_path(&h, vm_id);
    assert!(
        !vm_dir.join("network-attachments.json").exists(),
        "regression must exercise seed-only recovery without sidecar metadata"
    );

    let result = h
        .runtime
        .execute(entry(
            OperationKind::DetachNetwork,
            vm_id,
            "op-net-legacy-seed-remaining",
            envelope(MutationCommand::DetachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-mutated".to_string(),
            }),
        ))
        .await;
    assert!(
        result.is_ok(),
        "seed-only detach must succeed while retaining the unrouted legacy NIC: {result:?}"
    );
    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap())
            .unwrap();
    let net = config["net"].as_array().unwrap();
    assert_eq!(net.len(), 1);
    assert_eq!(net[0]["mac"], "02:00:00:00:00:72");
    let rebuilt = std::fs::read_to_string(vm_dir.join("seed").join("network-config")).unwrap();
    assert!(
        rebuilt.contains("- 10.44.0.20/23"),
        "retained unrouted legacy NIC must keep its original /23 prefix in the rebuilt seed: {rebuilt}"
    );
    assert!(
        !rebuilt.contains("- 10.44.0.20/24"),
        "rebuilt seed must not fall back to /24 for a legacy prefix: {rebuilt}"
    );
    assert!(
        rebuilt.contains("macaddress: \"02:00:00:00:00:72\"")
            && !rebuilt.contains("macaddress: \"02:00:00:00:00:71\""),
        "rebuilt seed must contain only the retained NIC: {rebuilt}"
    );
}

#[tokio::test]
async fn replace_metadata_only_missing_config_entry_logs_context_and_fails_without_side_effects() {
    let h = harness(None);
    let vm_id = "vm-net-replace-missing-config";
    // The persisted config exists but carries only an unrelated NIC entry, so
    // the target attachment resolves from durable metadata with
    // `has_config_entry = false` and the refusal log reports the config state.
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"id": "other::net-a", "mac": "02:00:00:00:00:40", "tap": "tap-other::net-a"}
        ]),
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-gone::net-a",
            "attachment_id": "nic-gone",
            "network_id": "net-a",
            "mac_address": "02:00:00:00:00:45",
            "ip_address": "10.58.0.45",
            "cidr": "10.58.0.0/24",
            "gateway": "10.58.0.1",
        }]),
    );
    let before = std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).unwrap();
    let result = h
        .runtime
        .execute(entry(
            OperationKind::ReplaceNetworkAttachment,
            vm_id,
            "op-net-replace-missing-config",
            envelope(MutationCommand::ReplaceNetworkAttachment {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-gone".to_string(),
                attachment: network_attachment_with_addressing(
                    "nic-gone",
                    "net-b",
                    "02:00:00:00:00:46",
                    "10.59.0.46",
                    "10.59.0.0/24",
                    "10.59.0.1",
                ),
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::InvalidRequest)),
        "metadata-only attachment with no persisted config entry must fail replace, got {result:?}"
    );
    assert!(calls(&h.controller).is_empty());
    assert_eq!(
        std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).unwrap(),
        before
    );
    let metadata: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(vm_dir_path(&h, vm_id).join("network-attachments.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        metadata["attachments"].as_array().map(Vec::len),
        Some(1),
        "failed missing-config replace must not mutate durable metadata"
    );
}

#[tokio::test]
async fn detach_rollback_refuses_to_reattach_without_durable_addressing() {
    let h = harness(None);
    let vm_id = "vm-net-detach-rollback-empty-ip";
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"id": "nic-a::net-a", "mac": "02:00:00:00:00:51", "tap": "tap-nic-a::net-a"}
        ]),
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-a::net-a",
            "attachment_id": "nic-a",
            "network_id": "net-a",
            "mac_address": "02:00:00:00:00:51",
            "ip_address": "",
            "cidr": "10.60.0.0/24",
            "gateway": "10.60.0.1",
        }]),
    );
    // Block cloud-init seed rebuild so config persistence fails after nwd
    // detach and triggers the rollback path.
    let vm_dir = vm_dir_path(&h, vm_id);
    std::fs::write(vm_dir.join("seed"), b"blocking-file").unwrap();
    let before = std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap();
    let result = h
        .runtime
        .execute(entry(
            OperationKind::DetachNetwork,
            vm_id,
            "op-net-detach-rollback-empty-ip",
            envelope(MutationCommand::DetachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-a".to_string(),
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "unsafe rollback addressing must fail closed typed Conflict before side effects, got {result:?}"
    );
    let log = calls(&h.controller);
    assert!(
        log.is_empty(),
        "detach preflight refusal must not delete the nwd port: {log:?}"
    );
    assert_eq!(
        h.controller
            .nic_attach_requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.1 == vm_id)
            .count(),
        0,
        "no empty-addressed nwd attach may be issued"
    );
    assert_eq!(
        std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap(),
        before,
        "pre-mutation config must stay unchanged"
    );
    assert_eq!(
        std::fs::read_to_string(vm_dir.join("seed")).unwrap(),
        "blocking-file",
        "refusal must not touch seed rebuild state"
    );
}

#[tokio::test]
async fn replace_rollback_preserves_previous_mac_and_addressing_and_never_passes_empty_ip() {
    let h = harness(None);
    let vm_id = "vm-net-replace-rollback-addressing";
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"id": "nic-a::net-a", "mac": "02:00:00:00:00:61", "tap": "tap-nic-a::net-a"}
        ]),
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-a::net-a",
            "attachment_id": "nic-a",
            "network_id": "net-a",
            "mac_address": "02:00:00:00:00:61",
            "ip_address": "10.61.0.61",
            "cidr": "10.61.0.0/24",
            "gateway": "10.61.0.1",
        }]),
    );
    let vm_dir = vm_dir_path(&h, vm_id);
    std::fs::write(vm_dir.join("seed"), b"blocking-file").unwrap();
    let before = std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap();
    let result = h
        .runtime
        .execute(entry(
            OperationKind::ReplaceNetworkAttachment,
            vm_id,
            "op-net-replace-rollback-addressing",
            envelope(MutationCommand::ReplaceNetworkAttachment {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-a".to_string(),
                attachment: network_attachment_with_addressing(
                    "nic-a",
                    "net-b",
                    "02:00:00:00:00:62",
                    "10.62.0.62",
                    "10.62.0.0/24",
                    "10.62.0.1",
                ),
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Internal)),
        "a persistence failure whose rollback succeeds must surface the original failure mapping, got {result:?}"
    );
    let log = calls(&h.controller);
    assert!(
        is_subsequence(
            &log,
            &[
                "attach_nic:nic-a::net-b",
                "detach_nic:nic-a::net-a",
                "attach_nic:nic-a::net-a",
                "detach_nic:nic-a::net-b",
            ]
        ),
        "replace failure must restore the old port and remove the new one: {log:?}"
    );
    let requests = h.controller.nic_attach_requests.lock().unwrap().clone();
    assert_eq!(
        requests.len(),
        2,
        "new attach + rollback old attach: {requests:?}"
    );
    assert_eq!(
        requests[0],
        (
            "nic-a::net-b".to_string(),
            vm_id.to_string(),
            "net-b".to_string(),
            "02:00:00:00:00:62".to_string(),
            "10.62.0.62".to_string(),
            String::new(),
        )
    );
    assert_eq!(
        requests[1],
        (
            "nic-a::net-a".to_string(),
            vm_id.to_string(),
            "net-a".to_string(),
            "02:00:00:00:00:61".to_string(),
            "10.61.0.61".to_string(),
            String::new(),
        ),
        "rollback reattach must carry the durable previous MAC/IP, not empty values"
    );
    assert_eq!(
        std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap(),
        before
    );
}

#[tokio::test]
async fn poisoned_side_effect_mutex_fails_closed_typed_for_all_network_mutations() {
    for (label, kind, command, seed_net) in [
        (
            "attach",
            OperationKind::AttachNetwork,
            MutationCommand::AttachNetwork {
                vm_id: VmId::new("vm-net-poison").expect("vm id"),
                attachment: network_attachment_with_addressing(
                    "nic-a",
                    "net-a",
                    "02:00:00:00:00:71",
                    "10.63.0.71",
                    "10.63.0.0/24",
                    "10.63.0.1",
                ),
                online: false,
            },
            serde_json::json!([]),
        ),
        (
            "detach",
            OperationKind::DetachNetwork,
            MutationCommand::DetachNetwork {
                vm_id: VmId::new("vm-net-poison").expect("vm id"),
                attachment_id: "nic-a".to_string(),
            },
            serde_json::json!([
                {"id": "nic-a::net-a", "mac": "02:00:00:00:00:71", "tap": "tap-nic-a::net-a"}
            ]),
        ),
        (
            "replace",
            OperationKind::ReplaceNetworkAttachment,
            MutationCommand::ReplaceNetworkAttachment {
                vm_id: VmId::new("vm-net-poison").expect("vm id"),
                attachment_id: "nic-a".to_string(),
                attachment: network_attachment_with_addressing(
                    "nic-a",
                    "net-b",
                    "02:00:00:00:00:72",
                    "10.64.0.72",
                    "10.64.0.0/24",
                    "10.64.0.1",
                ),
            },
            serde_json::json!([
                {"id": "nic-a::net-a", "mac": "02:00:00:00:00:71", "tap": "tap-nic-a::net-a"}
            ]),
        ),
    ] {
        let h = harness(None);
        seed_network_config(&h, "vm-net-poison", "Stopped", seed_net);
        let before =
            std::fs::read_to_string(vm_dir_path(&h, "vm-net-poison").join("vm-config.json"))
                .unwrap();
        h.runtime.debug_poison_side_effects();
        let result = h
            .runtime
            .execute(entry(
                kind,
                "vm-net-poison",
                &format!("op-net-poison-{label}"),
                envelope(command),
            ))
            .await;
        assert!(
            matches!(result, Err(RuntimeFailure::Internal)),
            "{label}: poisoned mutex must fail typed Internal, got {result:?}"
        );
        assert!(
            calls(&h.controller).is_empty(),
            "{label}: poisoned mutex must fail before any host side effect: {:?}",
            calls(&h.controller)
        );
        assert_eq!(
            std::fs::read_to_string(vm_dir_path(&h, "vm-net-poison").join("vm-config.json"))
                .unwrap(),
            before,
            "{label}: poisoned mutex must not rewrite config"
        );
    }
}

#[tokio::test]
async fn stopped_vm_network_attach_replace_detach_rebuilds_cloud_init_network_config() {
    let h = harness(None);
    let vm_id = "vm-net-seed";
    seed_network_config(&h, vm_id, "Stopped", serde_json::json!([]));
    let vm_dir = vm_dir_path(&h, vm_id);
    let network_config =
        || std::fs::read_to_string(vm_dir.join("seed").join("network-config")).unwrap();

    h.runtime
        .execute(entry(
            OperationKind::AttachNetwork,
            vm_id,
            "op-net-seed-attach",
            envelope(MutationCommand::AttachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment: network_attachment_with_addressing(
                    "nic-a",
                    "net-a",
                    "02:00:00:00:00:81",
                    "10.65.0.81",
                    "10.65.0.0/24",
                    "10.65.0.1",
                ),
                online: false,
            }),
        ))
        .await
        .expect("attach must rebuild seed");
    let attached = network_config();
    assert!(attached.contains("02:00:00:00:00:81"), "{attached}");
    assert!(attached.contains("- 10.65.0.81/24"), "{attached}");
    assert!(attached.contains("via: 10.65.0.1"), "{attached}");

    h.runtime
        .execute(entry(
            OperationKind::ReplaceNetworkAttachment,
            vm_id,
            "op-net-seed-replace",
            envelope(MutationCommand::ReplaceNetworkAttachment {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-a".to_string(),
                attachment: network_attachment_with_addressing(
                    "nic-a",
                    "net-b",
                    "02:00:00:00:00:82",
                    "10.66.0.82",
                    "10.66.0.0/24",
                    "10.66.0.1",
                ),
            }),
        ))
        .await
        .expect("replace must rebuild seed");
    let replaced = network_config();
    assert!(!replaced.contains("02:00:00:00:00:81"), "{replaced}");
    assert!(replaced.contains("02:00:00:00:00:82"), "{replaced}");
    assert!(replaced.contains("- 10.66.0.82/24"), "{replaced}");
    assert!(replaced.contains("via: 10.66.0.1"), "{replaced}");

    h.runtime
        .execute(entry(
            OperationKind::DetachNetwork,
            vm_id,
            "op-net-seed-detach",
            envelope(MutationCommand::DetachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-a".to_string(),
            }),
        ))
        .await
        .expect("detach must rebuild seed");
    let detached = network_config();
    assert!(!detached.contains("02:00:00:00:00:82"), "{detached}");
    assert!(!detached.contains("10.66.0.82"), "{detached}");
    assert!(detached.contains("dhcp4: true"), "{detached}");
    assert!(vm_dir.join("seed.iso").is_file());
}

fn update_definition(vm_id: &str, vcpus: u32, memory_bytes: u64) -> VmDefinition {
    let mut def = definition(vm_id, 0, 0);
    def.compute = ComputeSpec::new(vcpus, memory_bytes).expect("compute");
    def.resource_version = ResourceVersion::new(2).expect("version");
    def
}

#[tokio::test]
async fn update_vm_stopped_persists_target_compute() {
    let h = harness(None);
    let vm_id = "vm-update-stopped";
    h.adapter.seed_vm(vm_id, "Stopped");
    let definition = update_definition(vm_id, 4, 4096);
    let result = h
        .runtime
        .execute(entry(
            OperationKind::UpdateVm,
            vm_id,
            "op-update-stopped",
            envelope(MutationCommand::UpdateVm { definition }),
        ))
        .await;
    assert!(result.is_ok(), "stopped update must converge: {result:?}");
    assert_eq!(
        *h.adapter.update_calls.lock().unwrap(),
        vec![(vm_id.to_string(), 4, 4096)]
    );
    let vms = h.adapter.vms.lock().unwrap();
    let config = vms.get(vm_id).expect("vm config");
    assert_eq!((config.cpus, config.memory_bytes), (4, 4096));
}

#[tokio::test]
async fn update_vm_running_already_converged_has_no_restart_side_effect() {
    let h = harness(None);
    let vm_id = "vm-update-converged";
    h.adapter.seed_vm(vm_id, "Running");
    // seed_vm records 1 vCPU / 1024 bytes; target the same compute.
    let definition = update_definition(vm_id, 1, 1024);
    let result = h
        .runtime
        .execute(entry(
            OperationKind::UpdateVm,
            vm_id,
            "op-update-converged",
            envelope(MutationCommand::UpdateVm { definition }),
        ))
        .await;
    assert!(
        result.is_ok(),
        "converged running update must succeed: {result:?}"
    );
    assert_eq!(
        *h.adapter.update_calls.lock().unwrap(),
        vec![(vm_id.to_string(), 1, 1024)]
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn update_vm_running_changed_is_typed_unsupported_without_mutation() {
    let h = harness(None);
    let vm_id = "vm-update-running";
    h.adapter.seed_vm(vm_id, "Running");
    let definition = update_definition(vm_id, 4, 4096);
    let result = h
        .runtime
        .execute(entry(
            OperationKind::UpdateVm,
            vm_id,
            "op-update-running",
            envelope(MutationCommand::UpdateVm { definition }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Unsupported)),
        "running live change must be a typed Unsupported refusal, got {result:?}"
    );
    let vms = h.adapter.vms.lock().unwrap();
    let config = vms.get(vm_id).expect("vm config");
    assert_eq!(
        (config.cpus, config.memory_bytes),
        (1, 1024),
        "refusal must happen before any config mutation"
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn update_vm_running_reserved_compute_change_is_unsupported_and_never_restarted() {
    let h = harness(None);
    let vm_id = "vm-update-running-reserved";
    h.adapter.seed_vm(vm_id, "Running");
    {
        let mut vms = h.adapter.vms.lock().unwrap();
        let config = vms.get_mut(vm_id).expect("seeded vm");
        config.cpus = 2;
        config.memory_bytes = 1024;
        config.max_vcpus = Some(4);
        config.max_memory_bytes = Some(4096);
        config.memory_hotplug_method = Some(MemoryHotplugMethod::Acpi);
    }
    let mut definition = update_definition(vm_id, 2, 1024);
    definition.compute = ComputeSpec::new_with_reservation(
        3,
        2048,
        None,
        None,
        Some(4),
        Some(4096),
        Some(MemoryHotplugMethod::Acpi),
    )
    .unwrap();
    let result = h
        .runtime
        .execute(entry(
            OperationKind::UpdateVm,
            vm_id,
            "op-update-running-reserved",
            envelope(MutationCommand::UpdateVm { definition }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Unsupported)),
        "running reserved live compute change must remain typed Unsupported: {result:?}"
    );
    let vms = h.adapter.vms.lock().unwrap();
    let config = vms.get(vm_id).expect("vm config");
    assert_eq!((config.cpus, config.memory_bytes), (2, 1024));
    assert_eq!(config.max_vcpus, Some(4));
    assert_eq!(config.max_memory_bytes, Some(4096));
    assert_eq!(
        config.memory_hotplug_method,
        Some(MemoryHotplugMethod::Acpi)
    );
    assert!(
        h.adapter.start_calls.lock().unwrap().is_empty(),
        "running live compute refusal must never implicitly restart the VM"
    );
    assert!(
        calls(&h.controller).is_empty(),
        "no host resource side effects are allowed: {:?}",
        calls(&h.controller)
    );
}

#[tokio::test]
async fn update_vm_ambiguous_outcome_is_mapped_to_ambiguous_not_internal() {
    let h = harness(None);
    let vm_id = "vm-update-ambiguous";
    h.adapter.seed_vm(vm_id, "Stopped");
    h.adapter
        .fail_next_update_compute_with(ChvError::OutcomeUnknown {
            operation: "vm.update-compute".to_string(),
            reason: "connection lost after config rename".to_string(),
        });
    let definition = update_definition(vm_id, 4, 4096);
    let result = h
        .runtime
        .execute(entry(
            OperationKind::UpdateVm,
            vm_id,
            "op-update-ambiguous",
            envelope(MutationCommand::UpdateVm { definition }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Ambiguous)),
        "post-effect uncertainty must not become a terminal failure class: {result:?}"
    );
}

#[tokio::test]
async fn update_vm_unimplemented_adapter_is_terminal_unsupported() {
    let h = harness(None);
    let vm_id = "vm-update-unimplemented";
    h.adapter.seed_vm(vm_id, "Running");
    h.adapter
        .fail_next_update_compute_with(ChvError::Unimplemented {
            reason: "adapter does not support update".to_string(),
        });
    let definition = update_definition(vm_id, 4, 4096);
    let result = h
        .runtime
        .execute(entry(
            OperationKind::UpdateVm,
            vm_id,
            "op-update-unimplemented",
            envelope(MutationCommand::UpdateVm { definition }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Unsupported)),
        "deterministic adapter refusal must be Unsupported, got {result:?}"
    );
}

#[tokio::test]
async fn update_vm_metadata_only_skips_adapter_vmm_probe_config_write_and_teardown() {
    let h = harness(None);
    let vm_id = "vm-update-metadata-only";
    // Model a running VM with a persisted next-boot config. Metadata-only
    // convergence must not probe vm.info, call update_vm_compute, rewrite or
    // remove vm-config.json, or tear the VMM down.
    h.adapter.seed_vm(vm_id, "Running");
    let vm_dir = h.runtime_dir.join("vms").join(vm_id);
    std::fs::create_dir_all(&vm_dir).unwrap();
    let config_path = vm_config_file(&vm_dir);
    let original_config = r#"{"cpus":1,"memory_bytes":1024}"#;
    std::fs::write(&config_path, original_config).unwrap();
    // Arm deterministic failures on every VMM-touching seam so any accidental
    // call fails the test instead of being masked by a mock success.
    h.adapter.fail_next_vm_info_with(ChvError::Internal {
        reason: "metadata-only must not call vm_info".to_string(),
    });
    h.adapter.fail_next_update_compute_with(ChvError::Internal {
        reason: "metadata-only must not call update_vm_compute".to_string(),
    });
    *h.adapter.fail_delete.lock().unwrap() = true;

    let mut definition = update_definition(vm_id, 4, 4096);
    definition.display_name = Some("Web 01".to_string());
    definition.description = Some("customer web tier".to_string());
    definition
        .labels
        .insert("env".to_string(), "prod".to_string());
    let mut journal = entry(
        OperationKind::UpdateVm,
        vm_id,
        "op-update-metadata-only",
        envelope(MutationCommand::UpdateVm { definition }),
    );
    journal.update_vm_effect = Some(cellhv_core_types::UpdateVmEffect::MetadataOnly);
    let result = h.runtime.execute(journal).await;
    assert!(
        result.is_ok(),
        "metadata-only update must converge: {result:?}"
    );

    assert!(h.adapter.update_calls.lock().unwrap().is_empty());
    assert!(h.adapter.vm_info_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert_eq!(
        std::fs::read_to_string(&config_path).unwrap(),
        original_config
    );
    // The VM stays running and its compute config is untouched.
    let vms = h.adapter.vms.lock().unwrap();
    let config = vms.get(vm_id).expect("vm config");
    assert_eq!((config.cpus, config.memory_bytes), (1, 1024));
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get(vm_id)
            .map(String::as_str),
        Some("Running")
    );
}

#[tokio::test]
async fn update_vm_metadata_only_converges_platform_identity_without_compute_vmm_call() {
    let h = harness(None);
    let vm_id = "vm-update-platform-metadata-only";
    h.adapter.seed_vm(vm_id, "Running");
    let vm_dir = h.runtime_dir.join("vms").join(vm_id);
    std::fs::create_dir_all(&vm_dir).unwrap();
    let config_path = vm_config_file(&vm_dir);
    let original_config = r#"{"cpus":1,"memory_bytes":1024}"#;
    std::fs::write(&config_path, original_config).unwrap();
    h.adapter.fail_next_vm_info_with(ChvError::Internal {
        reason: "metadata-only platform convergence must not call vm_info".to_string(),
    });
    h.adapter.fail_next_update_compute_with(ChvError::Internal {
        reason: "metadata-only platform convergence must not call update_vm_compute".to_string(),
    });
    *h.adapter.fail_delete.lock().unwrap() = true;

    let identity = cellhv_core_types::PlatformIdentity {
        uuid: "550e8400-e29b-41d4-a716-446655440000".to_string(),
        oem_strings: vec!["asset-01".to_string()],
    };
    let mut definition = update_definition(vm_id, 1, 1024);
    definition.platform = Some(identity.clone());
    let mut journal = entry(
        OperationKind::UpdateVm,
        vm_id,
        "op-update-platform-metadata-only",
        envelope(MutationCommand::UpdateVm { definition }),
    );
    journal.update_vm_effect = Some(cellhv_core_types::UpdateVmEffect::MetadataOnly);
    journal.update_vm_platform_assigned = Some(true);
    let result = h.runtime.execute(journal).await;
    assert!(
        result.is_ok(),
        "metadata-only platform convergence must succeed: {result:?}"
    );

    assert!(h.adapter.update_calls.lock().unwrap().is_empty());
    assert!(h.adapter.vm_info_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert_eq!(
        *h.adapter.update_platform_calls.lock().unwrap(),
        vec![(vm_id.to_string(), identity.clone())]
    );
    // The mock adapter updates its stored next-boot config; the running state
    // and config file are not torn down by the Core runtime.
    assert_eq!(
        std::fs::read_to_string(&config_path).unwrap(),
        original_config,
        "Core runtime delegates persisted config convergence to the adapter"
    );
    let vms = h.adapter.vms.lock().unwrap();
    let config = vms.get(vm_id).expect("vm config");
    assert_eq!(config.platform_identity, Some(identity));
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get(vm_id)
            .map(String::as_str),
        Some("Running")
    );
}

#[tokio::test]
async fn update_vm_metadata_only_assigned_false_is_pure_noop_even_with_platform_identity() {
    let h = harness(None);
    let vm_id = "vm-update-platform-not-assigned";
    h.adapter.seed_vm(vm_id, "Running");
    h.adapter.fail_next_vm_info_with(ChvError::Internal {
        reason: "metadata-only no-op must not call vm_info".to_string(),
    });
    h.adapter.fail_next_update_compute_with(ChvError::Internal {
        reason: "metadata-only no-op must not call update_vm_compute".to_string(),
    });
    h.adapter
        .fail_next_update_platform_with(ChvError::Internal {
            reason: "metadata-only no-op must not call update_vm_platform_identity".to_string(),
        });
    *h.adapter.fail_delete.lock().unwrap() = true;

    let identity = cellhv_core_types::PlatformIdentity {
        uuid: "550e8400-e29b-41d4-a716-446655440000".to_string(),
        oem_strings: vec!["asset-01".to_string()],
    };
    let mut definition = update_definition(vm_id, 1, 1024);
    definition.platform = Some(identity);
    let mut journal = entry(
        OperationKind::UpdateVm,
        vm_id,
        "op-update-platform-not-assigned",
        envelope(MutationCommand::UpdateVm { definition }),
    );
    journal.update_vm_effect = Some(cellhv_core_types::UpdateVmEffect::MetadataOnly);
    journal.update_vm_platform_assigned = Some(false);
    let result = h.runtime.execute(journal).await;
    assert!(
        result.is_ok(),
        "durable non-assignment metadata-only update must be a pure no-op: {result:?}"
    );
    assert!(h.adapter.update_calls.lock().unwrap().is_empty());
    assert!(h.adapter.vm_info_calls.lock().unwrap().is_empty());
    assert!(h.adapter.update_platform_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    let vms = h.adapter.vms.lock().unwrap();
    let config = vms.get(vm_id).expect("vm config");
    assert_eq!(config.platform_identity, None);
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get(vm_id)
            .map(String::as_str),
        Some("Running")
    );
}

#[tokio::test]
async fn update_vm_metadata_only_assigned_true_without_platform_fails_closed() {
    let h = harness(None);
    let vm_id = "vm-update-platform-missing-definition";
    h.adapter.seed_vm(vm_id, "Running");
    h.adapter
        .fail_next_update_platform_with(ChvError::Internal {
            reason: "invalid metadata-only classification must not call the adapter".to_string(),
        });
    let definition = update_definition(vm_id, 1, 1024);
    assert_eq!(definition.platform, None);
    let mut journal = entry(
        OperationKind::UpdateVm,
        vm_id,
        "op-update-platform-missing-definition",
        envelope(MutationCommand::UpdateVm { definition }),
    );
    journal.update_vm_effect = Some(cellhv_core_types::UpdateVmEffect::MetadataOnly);
    journal.update_vm_platform_assigned = Some(true);
    let result = h.runtime.execute(journal).await;
    assert_eq!(
        result,
        Err(RuntimeFailure::InvalidRequest),
        "assigned:true without a definition platform must fail closed"
    );
    assert!(h.adapter.update_calls.lock().unwrap().is_empty());
    assert!(h.adapter.vm_info_calls.lock().unwrap().is_empty());
    assert!(h.adapter.update_platform_calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn update_vm_legacy_metadata_only_with_platform_fails_closed() {
    let h = harness(None);
    let vm_id = "vm-update-platform-legacy-unclassified";
    h.adapter.seed_vm(vm_id, "Running");
    h.adapter
        .fail_next_update_platform_with(ChvError::Internal {
            reason: "legacy metadata-only must never call the adapter".to_string(),
        });
    let identity = cellhv_core_types::PlatformIdentity {
        uuid: "550e8400-e29b-41d4-a716-446655440000".to_string(),
        oem_strings: vec!["asset-01".to_string()],
    };
    let mut definition = update_definition(vm_id, 1, 1024);
    definition.platform = Some(identity);
    let mut journal = entry(
        OperationKind::UpdateVm,
        vm_id,
        "op-update-platform-legacy-unclassified",
        envelope(MutationCommand::UpdateVm { definition }),
    );
    journal.update_vm_effect = Some(cellhv_core_types::UpdateVmEffect::MetadataOnly);
    assert_eq!(journal.update_vm_platform_assigned, None);
    let result = h.runtime.execute(journal).await;
    assert_eq!(
        result,
        Err(RuntimeFailure::InvalidRequest),
        "legacy metadata-only journal with a platform identity must fail closed"
    );
    assert!(h.adapter.update_calls.lock().unwrap().is_empty());
    assert!(h.adapter.vm_info_calls.lock().unwrap().is_empty());
    assert!(h.adapter.update_platform_calls.lock().unwrap().is_empty());
    let vms = h.adapter.vms.lock().unwrap();
    assert_eq!(vms.get(vm_id).expect("vm config").platform_identity, None);
}

#[tokio::test]
async fn update_vm_compute_with_initial_platform_assignment_converges_atomically_in_mock_config() {
    let h = harness(None);
    let vm_id = "vm-update-compute-platform";
    h.adapter.seed_vm(vm_id, "Stopped");
    let identity = cellhv_core_types::PlatformIdentity {
        uuid: "550e8400-e29b-41d4-a716-446655440000".to_string(),
        oem_strings: vec!["asset-01".to_string()],
    };
    let mut definition = update_definition(vm_id, 4, 4096);
    definition.platform = Some(identity.clone());
    let mut journal = entry(
        OperationKind::UpdateVm,
        vm_id,
        "op-update-compute-platform",
        envelope(MutationCommand::UpdateVm { definition }),
    );
    journal.update_vm_effect = Some(cellhv_core_types::UpdateVmEffect::ComputeChanged);
    journal.update_vm_platform_assigned = Some(true);
    let result = h.runtime.execute(journal).await;
    assert!(
        result.is_ok(),
        "combined compute + initial platform assignment must converge: {result:?}"
    );
    assert_eq!(
        *h.adapter.update_calls.lock().unwrap(),
        vec![(vm_id.to_string(), 4, 4096)]
    );
    assert!(h.adapter.update_platform_calls.lock().unwrap().is_empty());
    let vms = h.adapter.vms.lock().unwrap();
    let config = vms.get(vm_id).expect("vm config");
    assert_eq!((config.cpus, config.memory_bytes), (4, 4096));
    assert_eq!(config.platform_identity, Some(identity));
}

#[tokio::test]
async fn update_vm_noop_metadata_and_compute_skips_adapter_vmm_probe_config_write_and_teardown() {
    let h = harness(None);
    let vm_id = "vm-update-noop";
    // Model a running VM with a persisted next-boot config matching the
    // desired definition: both compute and metadata are unchanged. Core
    // classifies this complete no-op as MetadataOnly, so convergence must not
    // probe vm.info, call update_vm_compute, rewrite/remove vm-config.json, or
    // tear the VMM down.
    h.adapter.seed_vm(vm_id, "Running");
    let vm_dir = h.runtime_dir.join("vms").join(vm_id);
    std::fs::create_dir_all(&vm_dir).unwrap();
    let config_path = vm_config_file(&vm_dir);
    let original_config = r#"{"cpus":1,"memory_bytes":1024}"#;
    std::fs::write(&config_path, original_config).unwrap();
    h.adapter.fail_next_vm_info_with(ChvError::Internal {
        reason: "metadata-only no-op must not call vm_info".to_string(),
    });
    h.adapter.fail_next_update_compute_with(ChvError::Internal {
        reason: "metadata-only no-op must not call update_vm_compute".to_string(),
    });
    *h.adapter.fail_delete.lock().unwrap() = true;

    // seed_vm records 1 vCPU / 1024 bytes; update_definition leaves metadata
    // at its defaults, matching the stored definition exactly.
    let definition = update_definition(vm_id, 1, 1024);
    let mut journal = entry(
        OperationKind::UpdateVm,
        vm_id,
        "op-update-noop",
        envelope(MutationCommand::UpdateVm { definition }),
    );
    journal.update_vm_effect = Some(cellhv_core_types::UpdateVmEffect::MetadataOnly);
    let result = h.runtime.execute(journal).await;
    assert!(result.is_ok(), "no-op update must converge: {result:?}");

    assert!(h.adapter.update_calls.lock().unwrap().is_empty());
    assert!(h.adapter.vm_info_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.controller.destroy_calls.lock().unwrap().is_empty());
    assert_eq!(
        std::fs::read_to_string(&config_path).unwrap(),
        original_config
    );
    let vms = h.adapter.vms.lock().unwrap();
    let config = vms.get(vm_id).expect("vm config");
    assert_eq!((config.cpus, config.memory_bytes), (1, 1024));
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get(vm_id)
            .map(String::as_str),
        Some("Running")
    );
}

#[tokio::test]
async fn update_vm_legacy_journal_without_classification_uses_compute_path() {
    let h = harness(None);
    let vm_id = "vm-update-legacy-journal";
    h.adapter.seed_vm(vm_id, "Stopped");
    let mut definition = update_definition(vm_id, 4, 4096);
    definition.display_name = Some("Legacy".to_string());
    let journal = entry(
        OperationKind::UpdateVm,
        vm_id,
        "op-update-legacy-journal",
        envelope(MutationCommand::UpdateVm { definition }),
    );
    assert_eq!(journal.update_vm_effect, None);
    let result = h.runtime.execute(journal).await;
    assert!(result.is_ok(), "legacy update must converge: {result:?}");
    assert_eq!(
        *h.adapter.update_calls.lock().unwrap(),
        vec![(vm_id.to_string(), 4, 4096)]
    );
}

#[tokio::test]
async fn volume_snapshot_executes_through_the_resource_controller() {
    let h = harness(None);
    let volume_id = VolumeId::new("vol-e04").expect("volume id");
    let command = MutationCommand::SnapshotVolume {
        volume_id: volume_id.clone(),
        snapshot_name: "snap-e04".to_string(),
        source_generation: ResourceVersion::new(3).expect("version"),
    };
    let result = h
        .runtime
        .execute(volume_entry(
            OperationKind::SnapshotVolume,
            volume_id.as_str(),
            "op-snap-e04",
            envelope(command),
        ))
        .await;
    assert!(
        result.is_ok(),
        "a volume snapshot must execute through stord: {result:?}"
    );
    assert_eq!(
        h.controller.snapshot_calls.lock().unwrap().clone(),
        vec![("vol-e04".to_string(), "snap-e04".to_string())],
        "the source volume and snapshot name must reach the storage seam"
    );
    assert_eq!(
        calls(&h.controller),
        vec!["snapshot:vol-e04:snap-e04".to_string()],
        "no other storage side effect may run"
    );
}

#[tokio::test]
async fn clone_executes_through_the_resource_controller() {
    let h = harness(None);
    let source = VolumeId::new("vol-e04-src").expect("volume id");
    let target = VolumeId::new("vol-e04-dst").expect("volume id");
    let command = MutationCommand::CloneVolume {
        source_volume_id: source.clone(),
        target_volume_id: target.clone(),
        snapshot_name: target.as_str().to_string(),
        source_generation: ResourceVersion::new(3).expect("version"),
    };
    let result = h
        .runtime
        .execute(volume_entry(
            OperationKind::CloneVolume,
            target.as_str(),
            "op-clone-e04",
            envelope(command),
        ))
        .await;
    assert!(
        result.is_ok(),
        "a clone must execute through stord: {result:?}"
    );
    assert_eq!(
        h.controller.clone_calls.lock().unwrap().clone(),
        vec![("vol-e04-src".to_string(), "vol-e04-dst".to_string())],
        "the source is read and the target names the new artifact"
    );
}

/// E04 M2: a volume snapshot whose source is attached to a running VM is
/// refused with the typed SNAPSHOT_IN_USE outcome and never reaches stord.
#[tokio::test]
async fn snapshot_volume_refuses_a_source_attached_to_a_running_vm() {
    let h = harness_with(|rt| {
        rt.with_volume_in_use(Arc::new(StaticVolumeInUse("vm-live".to_string())))
    });
    let volume_id = VolumeId::new("vol-live").expect("volume id");
    let command = MutationCommand::SnapshotVolume {
        volume_id: volume_id.clone(),
        snapshot_name: "snap-live".to_string(),
        source_generation: ResourceVersion::new(3).expect("version"),
    };
    let result = h
        .runtime
        .execute(volume_entry(
            OperationKind::SnapshotVolume,
            volume_id.as_str(),
            "op-snap-live",
            envelope(command),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::SnapshotInUse)),
        "a live-disk snapshot must fail as SnapshotInUse, got {result:?}"
    );
    assert!(
        h.controller.snapshot_calls.lock().unwrap().is_empty(),
        "the refused snapshot must not reach the storage seam"
    );
}

/// E04 M2: a clone reads the source; a source attached to a running VM is
/// refused before the target artifact is touched.
#[tokio::test]
async fn clone_refuses_a_source_attached_to_a_running_vm() {
    let h = harness_with(|rt| {
        rt.with_volume_in_use(Arc::new(StaticVolumeInUse("vm-live".to_string())))
    });
    let source = VolumeId::new("vol-live-src").expect("volume id");
    let target = VolumeId::new("vol-live-dst").expect("volume id");
    let command = MutationCommand::CloneVolume {
        source_volume_id: source.clone(),
        target_volume_id: target.clone(),
        snapshot_name: target.as_str().to_string(),
        source_generation: ResourceVersion::new(3).expect("version"),
    };
    let result = h
        .runtime
        .execute(volume_entry(
            OperationKind::CloneVolume,
            target.as_str(),
            "op-clone-live",
            envelope(command),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::SnapshotInUse)),
        "a live-source clone must fail as SnapshotInUse, got {result:?}"
    );
    assert!(
        h.controller.clone_calls.lock().unwrap().is_empty(),
        "the refused clone must not reach the storage seam"
    );
}

/// E04 M9: the VM snapshot artifact is an id confined to the VM's snapshot
/// root; traversal/absolute values are refused before the hypervisor sees
/// them.
#[tokio::test]
async fn snapshot_vm_refuses_a_traversal_destination() {
    let h = harness(None);
    h.adapter.seed_vm("vm-e04-escape", "Stopped");
    for destination in ["../escape", "/tmp/escape", "a/b", ".."] {
        let command = MutationCommand::SnapshotVm {
            vm_id: VmId::new("vm-e04-escape").expect("vm id"),
            snapshot_name: destination.to_string(),
        };
        let result = h
            .runtime
            .execute(entry(
                OperationKind::SnapshotVm,
                "vm-e04-escape",
                "op-vm-snap-escape",
                envelope(command),
            ))
            .await;
        assert!(
            matches!(result, Err(RuntimeFailure::InvalidRequest)),
            "{destination:?} must be refused as InvalidRequest, got {result:?}"
        );
    }
    assert!(
        h.adapter.snapshot_calls.lock().unwrap().is_empty(),
        "no unsafe destination may reach the hypervisor"
    );
    assert!(
        !h.runtime_dir.exists(),
        "refused destinations must not create the runtime/snapshot root"
    );
}

/// E04 M9: the BFF sends an absolute destination under the agent runtime
/// dir. That path shape remains valid as long as its canonical parent is the
/// VM's snapshot root; the hypervisor receives the confined path.
#[tokio::test]
async fn snapshot_vm_accepts_an_absolute_destination_inside_the_snapshot_root() {
    let h = harness(None);
    h.adapter.seed_vm("vm-e04-abs", "Stopped");
    let requested = h
        .runtime_dir
        .join("vms")
        .join("vm-e04-abs")
        .join("snapshots")
        .join("snap-abs");
    let command = MutationCommand::SnapshotVm {
        vm_id: VmId::new("vm-e04-abs").expect("vm id"),
        snapshot_name: requested.to_string_lossy().into_owned(),
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::SnapshotVm,
            "vm-e04-abs",
            "op-vm-snap-abs",
            envelope(command),
        ))
        .await;
    assert!(
        result.is_ok(),
        "an absolute destination inside the root must be accepted: {result:?}"
    );
    let canonical_root = std::fs::canonicalize(
        h.runtime_dir
            .join("vms")
            .join("vm-e04-abs")
            .join("snapshots"),
    )
    .expect("canonical snapshot root");
    let expected = canonical_root.join("snap-abs");
    assert!(
        expected.is_dir(),
        "the confined destination leaf must be pre-created before the hypervisor call"
    );
    assert_eq!(
        h.adapter.lifecycle_calls.lock().unwrap().clone(),
        vec![format!(
            "snapshot:vm-e04-abs:{}",
            expected.to_string_lossy()
        )],
        "the hypervisor sees the confined canonical path"
    );
}

#[tokio::test]
async fn unparseable_clone_envelope_has_no_side_effects() {
    // E04: the executor's lock-set fallback only has the journal subject
    // (the clone target) when the envelope cannot be parsed. That is safe
    // because the runtime refuses BEFORE any effect, so it can never read
    // the source without the source lock. Pin the zero-effect invariant.
    let h = harness(None);
    let request = serde_json::json!({
        "command": {
            "CloneVolume": {
                "source_volume_id": "vol-e04-src",
                "target_volume_id": "vol-e04-dst",
                "snapshot_name": "vol-e04-dst",
                "source_generation": 3
            }
        }
        // `expected_vm_version` deliberately missing: not the canonical
        // envelope shape, so it is unparseable.
    });
    let result = h
        .runtime
        .execute(volume_entry(
            OperationKind::CloneVolume,
            "vol-e04-dst",
            "op-clone-unparseable",
            request,
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::InvalidRequest)),
        "an unparseable clone must fail closed, got {result:?}"
    );
    assert!(
        calls(&h.controller).is_empty(),
        "no controller side effect may run: {:?}",
        calls(&h.controller)
    );
    assert!(h.controller.clone_calls.lock().unwrap().is_empty());
    assert!(h.controller.snapshot_calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn snapshot_vm_pauses_snapshots_and_resumes_a_running_guest() {
    let h = harness(None);
    h.adapter.seed_vm("vm-e04-snap", "Running");
    let command = MutationCommand::SnapshotVm {
        vm_id: VmId::new("vm-e04-snap").expect("vm id"),
        snapshot_name: "vm-e04-snap".to_string(),
    };
    let dest = snapshot_destination(&h, "vm-e04-snap", "vm-e04-snap");
    let result = h
        .runtime
        .execute(entry(
            OperationKind::SnapshotVm,
            "vm-e04-snap",
            "op-vm-snap",
            envelope(command),
        ))
        .await;
    assert!(
        result.is_ok(),
        "running VM snapshot must succeed: {result:?}"
    );
    assert_eq!(
        h.adapter.lifecycle_calls.lock().unwrap().clone(),
        vec![
            "pause:vm-e04-snap".to_string(),
            format!("snapshot:vm-e04-snap:{dest}"),
            "resume:vm-e04-snap".to_string(),
        ],
        "the pause window must wrap exactly the snapshot"
    );
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-e04-snap")
            .map(String::as_str),
        Some("Running"),
        "the guest must be running after the snapshot"
    );
    assert!(
        std::path::Path::new(&dest).is_dir(),
        "a successful snapshot keeps its destination leaf for the artifacts"
    );
}

#[tokio::test]
async fn snapshot_vm_of_a_stopped_guest_skips_the_pause_window() {
    let h = harness(None);
    h.adapter.seed_vm("vm-e04-stopped", "Stopped");
    let command = MutationCommand::SnapshotVm {
        vm_id: VmId::new("vm-e04-stopped").expect("vm id"),
        snapshot_name: "vm-e04-stopped".to_string(),
    };
    let dest = snapshot_destination(&h, "vm-e04-stopped", "vm-e04-stopped");
    let result = h
        .runtime
        .execute(entry(
            OperationKind::SnapshotVm,
            "vm-e04-stopped",
            "op-vm-snap-stopped",
            envelope(command),
        ))
        .await;
    assert!(
        result.is_ok(),
        "stopped VM snapshot must succeed: {result:?}"
    );
    assert_eq!(
        h.adapter.lifecycle_calls.lock().unwrap().clone(),
        vec![format!("snapshot:vm-e04-stopped:{dest}")],
        "a stopped guest is not paused or resumed"
    );
    assert!(h.adapter.pause_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn failed_running_vm_snapshot_still_resumes_the_guest() {
    let h = harness(None);
    h.adapter.seed_vm("vm-e04-fail", "Running");
    *h.adapter.fail_snapshot.lock().unwrap() = true;
    let command = MutationCommand::SnapshotVm {
        vm_id: VmId::new("vm-e04-fail").expect("vm id"),
        snapshot_name: "vm-e04-fail".to_string(),
    };
    let dest = snapshot_destination(&h, "vm-e04-fail", "vm-e04-fail");
    let result = h
        .runtime
        .execute(entry(
            OperationKind::SnapshotVm,
            "vm-e04-fail",
            "op-vm-snap-fail",
            envelope(command),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Internal)),
        "a failed snapshot must fail the operation, got {result:?}"
    );
    assert_eq!(
        h.adapter.lifecycle_calls.lock().unwrap().clone(),
        vec![
            "pause:vm-e04-fail".to_string(),
            "resume:vm-e04-fail".to_string(),
        ],
        "resume must still run after a failed snapshot"
    );
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-e04-fail")
            .map(String::as_str),
        Some("Running")
    );
    assert!(
        h.adapter.snapshot_calls.lock().unwrap().is_empty(),
        "a failed snapshot must not be recorded as a successful snapshot call"
    );
    assert!(
        !std::path::Path::new(&dest).exists(),
        "a definite CH failure with no artifacts must remove the empty pre-created leaf"
    );
}

/// Defect A: a definite CH snapshot failure that left a partial artifact in
/// the destination leaf preserves that leaf fail-closed (never deletes guest
/// data) and leaves the host/runtime bookkeeping unchanged.
#[tokio::test]
async fn snapshot_vm_definite_failure_preserves_partial_artifacts() {
    let h = harness(None);
    h.adapter.seed_vm("vm-e04-partial", "Stopped");
    h.adapter
        .fail_next_snapshot_leaving_partial_artifact(ChvError::Internal {
            reason: "vm.snapshot returned unexpected status 500: partial".to_string(),
        });
    let command = MutationCommand::SnapshotVm {
        vm_id: VmId::new("vm-e04-partial").expect("vm id"),
        snapshot_name: "vm-e04-partial".to_string(),
    };
    let dest = snapshot_destination(&h, "vm-e04-partial", "vm-e04-partial");
    let result = h
        .runtime
        .execute(entry(
            OperationKind::SnapshotVm,
            "vm-e04-partial",
            "op-vm-snap-partial",
            envelope(command),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Internal)),
        "a definite CH failure must surface Internal, got {result:?}"
    );
    let dest = std::path::Path::new(&dest);
    assert!(
        dest.join("memory-ranges").is_file(),
        "partial artifacts must be preserved, not recursively deleted"
    );
    assert_eq!(
        std::fs::read(dest.join("memory-ranges")).unwrap(),
        b"partial-snapshot"
    );
    assert!(h.adapter.snapshot_calls.lock().unwrap().is_empty());
    assert!(h.adapter.pause_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-e04-partial")
            .map(String::as_str),
        Some("Stopped"),
        "the guest state must remain unchanged"
    );
}

#[tokio::test]
async fn snapshot_vm_of_an_unknown_guest_fails_closed() {
    let h = harness(None);
    let command = MutationCommand::SnapshotVm {
        vm_id: VmId::new("vm-e04-missing").expect("vm id"),
        snapshot_name: "vm-e04-missing".to_string(),
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::SnapshotVm,
            "vm-e04-missing",
            "op-vm-snap-missing",
            envelope(command),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::NotFound)),
        "an unknown guest must fail closed as NotFound, got {result:?}"
    );
    assert!(h.adapter.lifecycle_calls.lock().unwrap().is_empty());
    assert!(
        !h.runtime_dir.exists(),
        "an unknown guest refusal must not leave runtime/snapshot directories behind"
    );
}

/// E04 P5-C3: the runtime trusts neither the journal kind nor the journal
/// subject and command subject agreeing. A mismatched entry is refused before
/// any destination directory or hypervisor side effect.
#[tokio::test]
async fn snapshot_vm_refuses_journal_kind_and_subject_mismatch_without_side_effects() {
    let h = harness(None);
    h.adapter.seed_vm("vm-e04-mismatch", "Running");
    let command = || MutationCommand::SnapshotVm {
        vm_id: VmId::new("vm-e04-mismatch").expect("vm id"),
        snapshot_name: "vm-e04-mismatch".to_string(),
    };

    let wrong_kind = h
        .runtime
        .execute(entry(
            OperationKind::CloneVolume,
            "vm-e04-mismatch",
            "op-vm-snap-wrong-kind",
            envelope(command()),
        ))
        .await;
    assert!(
        matches!(wrong_kind, Err(RuntimeFailure::InvalidRequest)),
        "a non-SnapshotVm journal kind must be refused, got {wrong_kind:?}"
    );

    let wrong_subject = h
        .runtime
        .execute(entry(
            OperationKind::SnapshotVm,
            "vm-e04-other",
            "op-vm-snap-wrong-subject",
            envelope(command()),
        ))
        .await;
    assert!(
        matches!(wrong_subject, Err(RuntimeFailure::InvalidRequest)),
        "a journal subject that disagrees with the command VM must be refused, got {wrong_subject:?}"
    );

    let volume_subject = h
        .runtime
        .execute(volume_entry(
            OperationKind::SnapshotVm,
            "vol-e04-not-a-vm",
            "op-vm-snap-volume-subject",
            envelope(command()),
        ))
        .await;
    assert!(
        matches!(volume_subject, Err(RuntimeFailure::InvalidRequest)),
        "a volume journal subject must be refused for SnapshotVm, got {volume_subject:?}"
    );

    assert!(h.adapter.lifecycle_calls.lock().unwrap().is_empty());
    assert!(h.adapter.pause_calls.lock().unwrap().is_empty());
    assert!(h.adapter.snapshot_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(
        !h.runtime_dir.exists(),
        "mismatched journal entries must not create the snapshot root"
    );
}

/// E04 P5-C3: a pre-existing destination leaf (file or directory) is refused
/// so a snapshot can never overwrite or coalesce into an existing artifact.
#[tokio::test]
async fn snapshot_vm_refuses_an_existing_destination_leaf_without_side_effects() {
    for (leaf, make_dir) in [("snap-occupied", true), ("snap-occupied", false)] {
        let h = harness(None);
        h.adapter.seed_vm("vm-e04-collision", "Running");
        let snapshots = h
            .runtime_dir
            .join("vms")
            .join("vm-e04-collision")
            .join("snapshots");
        std::fs::create_dir_all(&snapshots).expect("snapshot root");
        let occupied = snapshots.join(leaf);
        if make_dir {
            std::fs::create_dir(&occupied).expect("existing directory leaf");
        } else {
            std::fs::write(&occupied, b"occupied").expect("existing file leaf");
        }
        let command = MutationCommand::SnapshotVm {
            vm_id: VmId::new("vm-e04-collision").expect("vm id"),
            snapshot_name: leaf.to_string(),
        };
        let result = h
            .runtime
            .execute(entry(
                OperationKind::SnapshotVm,
                "vm-e04-collision",
                "op-vm-snap-collision",
                envelope(command),
            ))
            .await;
        assert!(
            matches!(result, Err(RuntimeFailure::InvalidRequest)),
            "an existing leaf (dir={make_dir}) must be refused, got {result:?}"
        );
        assert!(h.adapter.lifecycle_calls.lock().unwrap().is_empty());
        assert!(h.adapter.pause_calls.lock().unwrap().is_empty());
        assert!(h.adapter.snapshot_calls.lock().unwrap().is_empty());
        assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    }
}

/// E04 P5-C3: a symlinked snapshot root that redirects outside the VM runtime
/// dir is refused without traversing or creating anything outside it.
#[tokio::test]
async fn snapshot_vm_refuses_a_symlinked_snapshot_root_without_side_effects() {
    let h = harness(None);
    h.adapter.seed_vm("vm-e04-symlink", "Running");
    let vm_dir = h.runtime_dir.join("vms").join("vm-e04-symlink");
    std::fs::create_dir_all(&vm_dir).expect("vm runtime dir");
    let outside = h.runtime_dir.parent().unwrap().join("outside-snapshots");
    std::fs::create_dir_all(&outside).expect("outside directory");
    std::os::unix::fs::symlink(&outside, vm_dir.join("snapshots")).expect("symlink root");

    let command = MutationCommand::SnapshotVm {
        vm_id: VmId::new("vm-e04-symlink").expect("vm id"),
        snapshot_name: "snap-escape".to_string(),
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::SnapshotVm,
            "vm-e04-symlink",
            "op-vm-snap-symlink",
            envelope(command),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::InvalidRequest)),
        "a symlinked snapshot root must be refused, got {result:?}"
    );
    assert!(h.adapter.lifecycle_calls.lock().unwrap().is_empty());
    assert!(h.adapter.pause_calls.lock().unwrap().is_empty());
    assert!(h.adapter.snapshot_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(
        !outside.join("snap-escape").exists(),
        "nothing may be created through the symlinked root"
    );
}

/// E04 P5-C3: a typed pause refusal maps to its stable typed runtime failure
/// and never starts the snapshot window or resumes a guest that was not
/// paused by this operation.
#[tokio::test]
async fn snapshot_vm_pause_refusal_is_typed_and_skips_snapshot_and_resume() {
    let h = harness(None);
    h.adapter.seed_vm("vm-e04-pause-refused", "Running");
    h.adapter.fail_next_pause_with(ChvError::Precondition {
        code: "VM_PAUSE_REFUSED".to_string(),
        reason: "hypervisor refused pause".to_string(),
    });
    let command = MutationCommand::SnapshotVm {
        vm_id: VmId::new("vm-e04-pause-refused").expect("vm id"),
        snapshot_name: "vm-e04-pause-refused".to_string(),
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::SnapshotVm,
            "vm-e04-pause-refused",
            "op-vm-snap-pause-refused",
            envelope(command),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "a precondition pause refusal must preserve its typed conflict mapping, got {result:?}"
    );
    assert_eq!(
        h.adapter.pause_calls.lock().unwrap().clone(),
        vec!["vm-e04-pause-refused".to_string()],
        "the pause attempt must be recorded"
    );
    assert_eq!(
        h.adapter.lifecycle_calls.lock().unwrap().clone(),
        vec!["pause:vm-e04-pause-refused".to_string()],
        "neither snapshot nor resume may run after a refused pause"
    );
    assert!(h.adapter.snapshot_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-e04-pause-refused")
            .map(String::as_str),
        Some("Running"),
        "the guest state is unchanged by the refused pause"
    );
    let dest = snapshot_destination(&h, "vm-e04-pause-refused", "vm-e04-pause-refused");
    assert!(
        !std::path::Path::new(&dest).exists(),
        "a definite pre-snapshot failure removes the empty pre-created leaf"
    );
}

/// E04 P5-C3: a lease fence written during the snapshot pause window blocks
/// the internal resume. The guest is left paused (never resumed as a stale
/// writer), the operation returns a typed refusal, and the fence retains no
/// resume authorization.
#[tokio::test]
async fn snapshot_vm_internal_resume_refused_when_fenced_between_pause_and_resume() {
    let h = harness(None);
    h.adapter.seed_vm("vm-e04-fenced-resume", "Running");
    let oracle = Arc::new(RecordingFenceOracle::default());
    oracle.fence_on_next_resume_check();
    let runtime = fenced_runtime(&h, oracle.clone());
    let command = MutationCommand::SnapshotVm {
        vm_id: VmId::new("vm-e04-fenced-resume").expect("vm id"),
        snapshot_name: "snap-fenced".to_string(),
    };
    let dest = snapshot_destination(&h, "vm-e04-fenced-resume", "snap-fenced");
    let result = runtime
        .execute(entry(
            OperationKind::SnapshotVm,
            "vm-e04-fenced-resume",
            "op-vm-snap-fenced",
            envelope(command),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "a fenced internal resume must be refused with Conflict, got {result:?}"
    );
    assert_eq!(
        h.adapter.lifecycle_calls.lock().unwrap().clone(),
        vec![
            "pause:vm-e04-fenced-resume".to_string(),
            format!("snapshot:vm-e04-fenced-resume:{dest}"),
        ],
        "the snapshot completes under pause, then the fence refusal skips resume"
    );
    assert!(
        h.adapter.resume_calls.lock().unwrap().is_empty(),
        "a fenced guest must not be resumed by the snapshot path"
    );
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-e04-fenced-resume")
            .map(String::as_str),
        Some("Paused"),
        "the guest is left paused for inspection/recovery"
    );
    assert_eq!(
        oracle.resume_refusals.lock().unwrap().as_slice(),
        [(
            "vm-e04-fenced-resume".to_string(),
            "op-vm-snap-fenced".to_string()
        )]
    );
    assert!(oracle.resume_admissions.lock().unwrap().is_empty());
    assert!(oracle.is_fenced());
}

/// E04 P5-C3 re-review: a post-send ambiguous snapshot (`OutcomeUnknown` or
/// `Timeout`) combined with a lease-fence refusal of the internal resume must
/// stay `Ambiguous` for inspection — never a definite `Conflict`/`Failed` —
/// while still skipping `vm.resume` and leaving the guest paused.
#[tokio::test]
async fn snapshot_vm_ambiguous_snapshot_with_fence_refusal_stays_ambiguous() {
    for (label, snapshot_error) in [
        (
            "outcome-unknown",
            ChvError::OutcomeUnknown {
                operation: "vm.snapshot".to_string(),
                reason: "lost snapshot reply".to_string(),
            },
        ),
        (
            "timeout",
            ChvError::Timeout {
                operation: "vm.snapshot".to_string(),
                secs: 30,
            },
        ),
    ] {
        let h = harness(None);
        let vm_id = format!("vm-e04-snap-{label}-fenced");
        h.adapter.seed_vm(&vm_id, "Running");
        h.adapter.fail_next_snapshot_with(snapshot_error);
        let oracle = Arc::new(RecordingFenceOracle::default());
        oracle.fence_on_next_resume_check();
        let runtime = fenced_runtime(&h, oracle.clone());
        let command = MutationCommand::SnapshotVm {
            vm_id: VmId::new(&vm_id).expect("vm id"),
            snapshot_name: "snap-ambiguous-fenced".to_string(),
        };
        let op_id = format!("op-vm-snap-{label}-fenced");
        let result = runtime
            .execute(entry(
                OperationKind::SnapshotVm,
                &vm_id,
                &op_id,
                envelope(command),
            ))
            .await;
        assert!(
            matches!(result, Err(RuntimeFailure::Ambiguous)),
            "{label}: ambiguous snapshot plus fence refusal must stay Ambiguous, got {result:?}"
        );
        assert_eq!(
            h.adapter.lifecycle_calls.lock().unwrap().clone(),
            vec![format!("pause:{vm_id}")],
            "{label}: the fence refusal skips the internal resume"
        );
        assert!(
            h.adapter.resume_calls.lock().unwrap().is_empty(),
            "{label}: a fenced snapshot path must not issue resume"
        );
        assert_eq!(
            h.adapter
                .vm_states
                .lock()
                .unwrap()
                .get(&vm_id)
                .map(String::as_str),
            Some("Paused"),
            "{label}: the guest remains paused for inspection/recovery"
        );
        assert_eq!(
            oracle.resume_refusals.lock().unwrap().as_slice(),
            [(vm_id.clone(), op_id.clone())],
            "{label}: the fence was consulted before resume"
        );
        assert!(
            oracle.resume_admissions.lock().unwrap().is_empty(),
            "{label}: a refused resume is never admitted"
        );
        assert!(oracle.is_fenced(), "{label}: the fence is retained");
    }
}

/// E04 P5-C3 re-review: a fence written after the first post-snapshot gate
/// admission (and before the adapter sends `vm.resume`) must be caught by the
/// immediate pre-resume re-check. The guest stays paused and no resume runs.
#[tokio::test]
async fn snapshot_vm_fence_written_between_resume_checks_keeps_guest_paused() {
    let h = harness(None);
    let vm_id = "vm-e04-resume-recheck";
    h.adapter.seed_vm(vm_id, "Running");
    let oracle = Arc::new(RecordingFenceOracle::default());
    oracle.admit_next_resume_check_then_fence();
    let runtime = fenced_runtime(&h, oracle.clone());
    let command = MutationCommand::SnapshotVm {
        vm_id: VmId::new(vm_id).expect("vm id"),
        snapshot_name: "snap-resume-recheck".to_string(),
    };
    let dest = snapshot_destination(&h, vm_id, "snap-resume-recheck");
    let result = runtime
        .execute(entry(
            OperationKind::SnapshotVm,
            vm_id,
            "op-vm-snap-recheck",
            envelope(command),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "a fence persisted before the resume request must refuse with Conflict, got {result:?}"
    );
    assert_eq!(
        h.adapter.lifecycle_calls.lock().unwrap().clone(),
        vec![format!("pause:{vm_id}"), format!("snapshot:{vm_id}:{dest}"),],
        "the pre-resume re-check skips vm.resume"
    );
    assert!(
        h.adapter.resume_calls.lock().unwrap().is_empty(),
        "no stale resume may run after the fence is persisted"
    );
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get(vm_id)
            .map(String::as_str),
        Some("Paused"),
        "the guest remains paused"
    );
    assert_eq!(
        oracle.resume_refusals.lock().unwrap().as_slice(),
        [(vm_id.to_string(), "op-vm-snap-recheck".to_string())],
        "the second gate check observed the fence"
    );
    assert!(oracle.resume_admissions.lock().unwrap().is_empty());
    assert!(oracle.is_fenced());
}

/// E04 P5-C3: after an interrupted running snapshot is resolved by an
/// operator, a guest left paused is resumed only through an explicit
/// `ResumeVm` operation (no automatic paused-marker resume effector exists).
#[tokio::test]
async fn snapshot_crash_paused_guest_resumes_via_explicit_operator_resume() {
    let h = harness(None);
    let vm_id = "vm-e04-paused-after-crash";
    h.adapter.seed_vm(vm_id, "Paused");

    let result = h
        .runtime
        .execute(entry(
            OperationKind::ResumeVm,
            vm_id,
            "op-explicit-resume",
            envelope(MutationCommand::ResumeVm {
                vm_id: VmId::new(vm_id).expect("vm id"),
            }),
        ))
        .await;
    assert!(
        result.is_ok(),
        "explicit operator ResumeVm must resume a paused guest: {result:?}"
    );
    assert_eq!(
        h.adapter.lifecycle_calls.lock().unwrap().clone(),
        vec![format!("resume:{vm_id}")],
        "only the explicit resume touches the paused guest"
    );
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get(vm_id)
            .map(String::as_str),
        Some("Running")
    );
}

#[tokio::test]
async fn snapshot_vm_pause_ambiguous_outcome_skips_snapshot_and_resume() {
    let h = harness(None);
    h.adapter.seed_vm("vm-e04-pause-unknown", "Running");
    h.adapter.fail_next_pause_with(ChvError::OutcomeUnknown {
        operation: "vm.pause".to_string(),
        reason: "lost reply".to_string(),
    });
    let command = MutationCommand::SnapshotVm {
        vm_id: VmId::new("vm-e04-pause-unknown").expect("vm id"),
        snapshot_name: "vm-e04-pause-unknown".to_string(),
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::SnapshotVm,
            "vm-e04-pause-unknown",
            "op-vm-snap-pause-unknown",
            envelope(command),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Ambiguous)),
        "an indeterminate pause outcome must be Ambiguous, got {result:?}"
    );
    assert_eq!(
        h.adapter.lifecycle_calls.lock().unwrap().clone(),
        vec!["pause:vm-e04-pause-unknown".to_string()]
    );
    assert!(h.adapter.snapshot_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
}

/// E04 P5-C3: after the snapshot has been attempted, a failed resume means the
/// guest may remain paused. The runtime must surface Ambiguous (never a
/// definite terminal failure and never a blind retry) and must have attempted
/// the resume exactly once.
#[tokio::test]
async fn snapshot_vm_resume_failure_after_snapshot_is_ambiguous() {
    let h = harness(None);
    h.adapter.seed_vm("vm-e04-resume-fail", "Running");
    *h.adapter.fail_resume.lock().unwrap() = true;
    let command = MutationCommand::SnapshotVm {
        vm_id: VmId::new("vm-e04-resume-fail").expect("vm id"),
        snapshot_name: "snap-committed".to_string(),
    };
    let dest = snapshot_destination(&h, "vm-e04-resume-fail", "snap-committed");
    let result = h
        .runtime
        .execute(entry(
            OperationKind::SnapshotVm,
            "vm-e04-resume-fail",
            "op-vm-snap-resume-fail",
            envelope(command),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Ambiguous)),
        "a failed resume after snapshot must be Ambiguous, got {result:?}"
    );
    assert_eq!(
        h.adapter.lifecycle_calls.lock().unwrap().clone(),
        vec![
            "pause:vm-e04-resume-fail".to_string(),
            format!("snapshot:vm-e04-resume-fail:{dest}"),
            "resume:vm-e04-resume-fail".to_string(),
        ],
        "the snapshot is written and resume attempted before ambiguity is reported"
    );
    assert_eq!(
        h.adapter.resume_calls.lock().unwrap().clone(),
        vec!["vm-e04-resume-fail".to_string()],
        "resume must be attempted exactly once (no blind retry)"
    );
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-e04-resume-fail")
            .map(String::as_str),
        Some("Paused"),
        "the mock models the guest remaining paused after resume failure"
    );
}

/// E04 P5-C3: an indeterminate snapshot outcome still resumes the guest; the
/// operation reports Ambiguous because the artifact may or may not exist.
#[tokio::test]
async fn snapshot_vm_typed_ambiguous_snapshot_failure_still_resumes_the_guest() {
    let h = harness(None);
    h.adapter.seed_vm("vm-e04-snap-unknown", "Running");
    h.adapter.fail_next_snapshot_with(ChvError::OutcomeUnknown {
        operation: "vm.snapshot".to_string(),
        reason: "lost snapshot reply".to_string(),
    });
    let command = MutationCommand::SnapshotVm {
        vm_id: VmId::new("vm-e04-snap-unknown").expect("vm id"),
        snapshot_name: "snap-unknown".to_string(),
    };
    let dest = snapshot_destination(&h, "vm-e04-snap-unknown", "snap-unknown");
    let result = h
        .runtime
        .execute(entry(
            OperationKind::SnapshotVm,
            "vm-e04-snap-unknown",
            "op-vm-snap-unknown",
            envelope(command),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Ambiguous)),
        "an indeterminate snapshot outcome must be Ambiguous, got {result:?}"
    );
    assert_eq!(
        h.adapter.lifecycle_calls.lock().unwrap().clone(),
        vec![
            "pause:vm-e04-snap-unknown".to_string(),
            "resume:vm-e04-snap-unknown".to_string(),
        ],
        "resume must still run after an indeterminate snapshot outcome"
    );
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-e04-snap-unknown")
            .map(String::as_str),
        Some("Running"),
        "the guest is resumed even though the snapshot outcome is ambiguous"
    );
    assert!(
        std::path::Path::new(&dest).is_dir(),
        "an ambiguous snapshot outcome must preserve the destination leaf for inspection"
    );
}

#[tokio::test]
async fn snapshot_vm_snapshot_and_resume_failure_is_ambiguous() {
    let h = harness(None);
    h.adapter.seed_vm("vm-e04-both-fail", "Running");
    *h.adapter.fail_snapshot.lock().unwrap() = true;
    *h.adapter.fail_resume.lock().unwrap() = true;
    let command = MutationCommand::SnapshotVm {
        vm_id: VmId::new("vm-e04-both-fail").expect("vm id"),
        snapshot_name: "snap-both-fail".to_string(),
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::SnapshotVm,
            "vm-e04-both-fail",
            "op-vm-snap-both-fail",
            envelope(command),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Ambiguous)),
        "a failed snapshot plus failed resume must be Ambiguous, got {result:?}"
    );
    assert_eq!(
        h.adapter.lifecycle_calls.lock().unwrap().clone(),
        vec![
            "pause:vm-e04-both-fail".to_string(),
            "resume:vm-e04-both-fail".to_string(),
        ]
    );
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-e04-both-fail")
            .map(String::as_str),
        Some("Paused")
    );
}

#[tokio::test]
async fn attach_and_detach_volume_hotplug_through_the_runtime() {
    let h = harness(None);
    let vm_id = "vm-attach";
    let vm = VmId::new(vm_id).expect("vm id");

    // A running VM with one disk, so the runtime records a side-effect entry
    // it can reuse for the later detach close.
    let create = MutationCommand::CreateVm {
        definition: definition(vm_id, 1, 0),
    };
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create",
            envelope(create),
        ))
        .await
        .expect("create must succeed");

    let attachment = StorageAttachmentRef {
        attachment_id: "vol-hot".to_string(),
        storage_ref: "vol-hot".to_string(),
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
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::AttachVolume,
            vm_id,
            "op-attach",
            envelope(MutationCommand::AttachVolume {
                vm_id: vm.clone(),
                attachment: attachment.clone(),
                online: false,
            }),
        ))
        .await;
    assert!(result.is_ok(), "attach must succeed: {result:?}");
    let log = calls(&h.controller);
    assert!(
        is_subsequence(&log, &["open:vol-hot", "attach:vol-hot"]),
        "attach must open under the lease, then attach: {log:?}"
    );
    assert_eq!(
        h.adapter.added_disks.lock().unwrap().as_slice(),
        &[(vm_id.to_string(), PathBuf::from("/dev/mock/vol-hot"), false)],
        "the exported disk must be hot-plugged with the attachment id as device id"
    );

    let result = h
        .runtime
        .execute(entry(
            OperationKind::DetachVolume,
            vm_id,
            "op-detach",
            envelope(MutationCommand::DetachVolume {
                vm_id: vm.clone(),
                attachment_id: attachment.attachment_id.clone(),
                storage_ref: attachment.storage_ref.clone(),
            }),
        ))
        .await;
    assert!(result.is_ok(), "detach must succeed: {result:?}");
    assert_eq!(
        h.adapter.removed_devices.lock().unwrap().as_slice(),
        &[(vm_id.to_string(), attachment.attachment_id.clone())],
        "detach must hot-remove the device before releasing the session"
    );
    let log = calls(&h.controller);
    assert!(
        is_subsequence(&log, &["detach:vol-hot", "close:vol-hot"]),
        "detach must detach then close (release the lease): {log:?}"
    );
}

/// #949: a failed `vm.remove-device` may only complete the detach when a live
/// re-inspection proves the device absent. With no inspectable VMM (the mock
/// adapter has no `vm.info` seam) the existing failure stands and the stord
/// session is preserved.
#[tokio::test]
async fn detach_failed_removal_without_proven_absence_preserves_the_session() {
    let h = harness(None);
    let vm_id = "vm-detach-unproven";
    let volume = "vol-unproven";
    h.adapter.fail_next_remove_device_with(ChvError::Internal {
        reason: "vm.remove-device returned an unexpected status 400".to_string(),
    });
    h.controller
        .add_volume_session(volume, vm_id, "handle-unproven");

    let result = h
        .runtime
        .execute(entry(
            OperationKind::DetachVolume,
            vm_id,
            "op-detach-unproven",
            envelope(MutationCommand::DetachVolume {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: volume.to_string(),
                storage_ref: volume.to_string(),
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Internal)),
        "unproven absence keeps the existing typed failure: {result:?}"
    );
    assert!(
        h.adapter.removed_devices.lock().unwrap().is_empty(),
        "a failed removal must not be recorded as a removed device"
    );
    let log = calls(&h.controller);
    assert!(
        !log.iter()
            .any(|call| call.starts_with("detach:") || call.starts_with("close:")),
        "unproven absence must preserve the stord session: {log:?}"
    );
}

/// m4: a migratable NFS dynamic attach must carry `direct=true` all the way
/// to the adapter seam (the create path already mirrors
/// `direct: nfs.migratable`). Without it the guest mounts a buffered shared
/// disk and a later migration preflight refuses the VM.
#[tokio::test]
async fn migratable_attach_carries_direct_to_the_adapter() {
    let h = harness(None);
    let vm_id = "vm-attach-direct";
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-direct",
            envelope(MutationCommand::CreateVm {
                definition: definition(vm_id, 0, 0),
            }),
        ))
        .await
        .expect("create must succeed");

    let attachment = StorageAttachmentRef {
        attachment_id: "vol-direct".to_string(),
        storage_ref: "vol-direct".to_string(),
        read_only: false,
        size_bytes: None,
        seed_from: None,
        backend_class: Some("nfs".to_string()),
        nfs_mount_path: Some("/mnt/chv-shared".to_string()),
        nfs_fsid: Some("0x5f3a1c2b0000000a".to_string()),
        image_type: Some("raw".to_string()),
        migratable: Some(true),
        direct: Some(true),
        locator: None,
        qos: None,
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::AttachVolume,
            vm_id,
            "op-attach-direct",
            envelope(MutationCommand::AttachVolume {
                vm_id: VmId::new(vm_id).unwrap(),
                attachment,
                online: false,
            }),
        ))
        .await;
    assert!(result.is_ok(), "migratable attach must succeed: {result:?}");
    let params = h.adapter.added_disk_params.lock().unwrap();
    assert_eq!(params.len(), 1, "exactly one hot-plug");
    assert!(
        params[0].direct,
        "a migratable nfs attach must hot-plug with O_DIRECT, got {params:?}"
    );
    assert_eq!(
        params[0].image_type.as_deref(),
        Some("raw"),
        "the declared nfs image_type must reach the adapter, got {params:?}"
    );
}

/// #950: an NFS volume is exported as `{volume_id}.img` even when its content
/// is qcow2. The declared type must reach the hot-plug request instead of being
/// re-inferred from the path (which would wrongly say Raw).
#[tokio::test]
async fn attach_carries_declared_qcow2_type_for_an_img_path() {
    let h = harness(None);
    let vm_id = "vm-attach-qcow2";
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-qcow2",
            envelope(MutationCommand::CreateVm {
                definition: definition(vm_id, 0, 0),
            }),
        ))
        .await
        .expect("create must succeed");

    let attachment = StorageAttachmentRef {
        attachment_id: "vol-qcow2".to_string(),
        storage_ref: "vol-qcow2".to_string(),
        read_only: false,
        size_bytes: None,
        seed_from: None,
        backend_class: Some("nfs".to_string()),
        nfs_mount_path: Some("/mnt/chv-shared".to_string()),
        nfs_fsid: Some("0x5f3a1c2b0000000a".to_string()),
        image_type: Some("QCOW2".to_string()),
        migratable: Some(false),
        direct: None,
        locator: None,
        qos: None,
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::AttachVolume,
            vm_id,
            "op-attach-qcow2",
            envelope(MutationCommand::AttachVolume {
                vm_id: VmId::new(vm_id).unwrap(),
                attachment,
                online: false,
            }),
        ))
        .await;
    assert!(result.is_ok(), "qcow2 attach must succeed: {result:?}");
    let params = h.adapter.added_disk_params.lock().unwrap();
    assert_eq!(params.len(), 1, "exactly one hot-plug");
    assert_eq!(
        params[0].image_type.as_deref(),
        Some("qcow2"),
        "the declared qcow2 type must not be re-inferred from the .img path: {params:?}"
    );
}

/// #950: an unrecognized declared type is refused before any stord side effect
/// rather than silently becoming Raw.
#[tokio::test]
async fn attach_rejects_an_unknown_declared_image_type() {
    let h = harness(None);
    let vm_id = "vm-attach-vmdk";
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-vmdk",
            envelope(MutationCommand::CreateVm {
                definition: definition(vm_id, 0, 0),
            }),
        ))
        .await
        .expect("create must succeed");

    let attachment = StorageAttachmentRef {
        attachment_id: "vol-vmdk".to_string(),
        storage_ref: "vol-vmdk".to_string(),
        read_only: false,
        size_bytes: None,
        seed_from: None,
        backend_class: Some("nfs".to_string()),
        nfs_mount_path: Some("/mnt/chv-shared".to_string()),
        nfs_fsid: Some("0x5f3a1c2b0000000a".to_string()),
        image_type: Some("vmdk".to_string()),
        migratable: Some(true),
        direct: None,
        locator: None,
        qos: None,
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::AttachVolume,
            vm_id,
            "op-attach-vmdk",
            envelope(MutationCommand::AttachVolume {
                vm_id: VmId::new(vm_id).unwrap(),
                attachment,
                online: false,
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::InvalidRequest)),
        "an unknown declared image_type must be InvalidRequest, got {result:?}"
    );
    assert!(
        h.adapter.added_disk_params.lock().unwrap().is_empty(),
        "the refusal must precede any hot-plug"
    );
}

/// m4/#936: only an add-disk proven not to have reached the VMM may unwind
/// the stord session. Here the adapter reports `AttachDiskNotApplied`, so the
/// attach detaches + closes and surfaces the typed failure.
#[tokio::test]
async fn add_disk_not_applied_unwinds_the_attach_session() {
    let h = harness(None);
    let vm_id = "vm-add-disk-fail";
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-addfail",
            envelope(MutationCommand::CreateVm {
                definition: definition(vm_id, 0, 0),
            }),
        ))
        .await
        .expect("create must succeed");

    h.adapter
        .fail_next_add_disk_with(ChvError::AttachDiskNotApplied {
            reason: "vm.add-disk was proven absent on re-inspection".to_string(),
        });
    let attachment = StorageAttachmentRef {
        attachment_id: "vol-addfail".to_string(),
        storage_ref: "vol-addfail".to_string(),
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
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::AttachVolume,
            vm_id,
            "op-addfail",
            envelope(MutationCommand::AttachVolume {
                vm_id: VmId::new(vm_id).unwrap(),
                attachment,
                online: false,
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::AttachDiskNotApplied)),
        "a proven-not-applied add_disk keeps its typed code, got {result:?}"
    );
    assert!(
        h.adapter.added_disks.lock().unwrap().is_empty(),
        "the failed hot-plug must not be recorded as applied"
    );
    let log = calls(&h.controller);
    assert!(
        is_subsequence(
            &log,
            &[
                "open:vol-addfail",
                "attach:vol-addfail",
                "detach:vol-addfail",
                "close:vol-addfail"
            ]
        ),
        "the failed attach must detach and close the session: {log:?}"
    );
}

/// #936 blocker: an already-live buffered device is never unwound. Detaching
/// or closing the stord session would revoke the lease under the live disk the
/// guest is actively using.
#[tokio::test]
async fn already_live_add_disk_failure_does_not_unwind_the_session() {
    let h = harness(None);
    let vm_id = "vm-add-disk-live";
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-addlive",
            envelope(MutationCommand::CreateVm {
                definition: definition(vm_id, 0, 0),
            }),
        ))
        .await
        .expect("create must succeed");

    h.adapter
        .fail_next_add_disk_with(ChvError::AttachDiskBufferedIo {
            attachment_id: "vol-addlive".to_string(),
            reason: "live device is buffered".to_string(),
        });
    let attachment = StorageAttachmentRef {
        attachment_id: "vol-addlive".to_string(),
        storage_ref: "vol-addlive".to_string(),
        read_only: false,
        size_bytes: None,
        seed_from: None,
        backend_class: None,
        nfs_mount_path: None,
        nfs_fsid: None,
        image_type: None,
        migratable: None,
        direct: Some(true),
        locator: None,
        qos: None,
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::AttachVolume,
            vm_id,
            "op-addlive",
            envelope(MutationCommand::AttachVolume {
                vm_id: VmId::new(vm_id).unwrap(),
                attachment,
                online: false,
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::AttachDiskBufferedIo)),
        "the buffered refusal must keep its typed code, got {result:?}"
    );
    let log = calls(&h.controller);
    assert!(
        !log.iter().any(|call| call.starts_with("detach:")),
        "an already-live disk must never be detached: {log:?}"
    );
    assert!(
        !log.iter().any(|call| call.starts_with("close:")),
        "an already-live disk must never have its session closed: {log:?}"
    );
}

/// #936 blocker: an indeterminate add-disk outcome (the VMM may own the
/// device) is also never unwound, and its typed code survives to the executor.
#[tokio::test]
async fn unknown_live_add_disk_failure_does_not_unwind_the_session() {
    let h = harness(None);
    let vm_id = "vm-add-disk-unknown";
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-addunknown",
            envelope(MutationCommand::CreateVm {
                definition: definition(vm_id, 0, 0),
            }),
        ))
        .await
        .expect("create must succeed");

    h.adapter
        .fail_next_add_disk_with(ChvError::AttachDiskLiveStateUnknown {
            attachment_id: "vol-addunknown".to_string(),
            reason: "re-inspection failed after a lost response".to_string(),
        });
    let attachment = StorageAttachmentRef {
        attachment_id: "vol-addunknown".to_string(),
        storage_ref: "vol-addunknown".to_string(),
        read_only: false,
        size_bytes: None,
        seed_from: None,
        backend_class: None,
        nfs_mount_path: None,
        nfs_fsid: None,
        image_type: None,
        migratable: None,
        direct: Some(true),
        locator: None,
        qos: None,
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::AttachVolume,
            vm_id,
            "op-addunknown",
            envelope(MutationCommand::AttachVolume {
                vm_id: VmId::new(vm_id).unwrap(),
                attachment,
                online: false,
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::AttachDiskLiveStateUnknown)),
        "the indeterminate live state must keep its typed code, got {result:?}"
    );
    let log = calls(&h.controller);
    assert!(
        !log.iter().any(|call| call.starts_with("detach:")),
        "an indeterminate live state must never be detached: {log:?}"
    );
    assert!(
        !log.iter().any(|call| call.starts_with("close:")),
        "an indeterminate live state must never have its session closed: {log:?}"
    );
}

/// m4: when the device removal succeeds but the follow-up close fails, the
/// detach must report the failure (the lease may still be held) rather than
/// claim success. The removed device is real, so a retry's `NotFound` arm is
/// the recovery path.
#[tokio::test]
async fn detach_close_failure_escalates_after_device_removal() {
    let h = harness(Some("close:1"));
    let vm_id = "vm-detach-close-fail";
    let vm = VmId::new(vm_id).unwrap();
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-closefail",
            envelope(MutationCommand::CreateVm {
                definition: definition(vm_id, 0, 0),
            }),
        ))
        .await
        .expect("create must succeed");

    let attachment = StorageAttachmentRef {
        attachment_id: "vol-closefail".to_string(),
        storage_ref: "vol-closefail".to_string(),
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
    };
    h.runtime
        .execute(entry(
            OperationKind::AttachVolume,
            vm_id,
            "op-attach-closefail",
            envelope(MutationCommand::AttachVolume {
                vm_id: vm.clone(),
                attachment: attachment.clone(),
                online: false,
            }),
        ))
        .await
        .expect("attach must succeed");

    let result = h
        .runtime
        .execute(entry(
            OperationKind::DetachVolume,
            vm_id,
            "op-detach-closefail",
            envelope(MutationCommand::DetachVolume {
                vm_id: vm,
                attachment_id: attachment.attachment_id.clone(),
                storage_ref: attachment.storage_ref.clone(),
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Internal)),
        "a failed release must surface as a terminal effect failure, got {result:?}"
    );
    assert_eq!(
        h.adapter.removed_devices.lock().unwrap().as_slice(),
        &[(vm_id.to_string(), attachment.attachment_id.clone())],
        "the device removal still happened before the failed close"
    );
    let log = calls(&h.controller);
    assert!(
        log.iter().any(|call| call == "detach:vol-closefail"),
        "stord detach must precede the close: {log:?}"
    );
    assert!(
        !log.iter().any(|call| call == "close:vol-closefail"),
        "the injected close failure must not be recorded as a success: {log:?}"
    );
}

/// m4/#936: when liveness cannot be determined (a probe error that is not
/// `NotFound`), the attach must fail closed rather than guess "stopped" and
/// silently defer the disk. A prior attempt may have hot-plugged the disk, so
/// the stord session is preserved (never a guess-driven unwind).
#[tokio::test]
async fn indeterminate_vm_probe_fails_closed_without_unwinding_the_attach() {
    let h = harness(None);
    let vm_id = "vm-probe-unknown";
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-probe-unknown",
            envelope(MutationCommand::CreateVm {
                definition: definition(vm_id, 0, 0),
            }),
        ))
        .await
        .expect("create must succeed");

    h.adapter.fail_next_get_vm_state();
    let attachment = StorageAttachmentRef {
        attachment_id: "vol-probe-unknown".to_string(),
        storage_ref: "vol-probe-unknown".to_string(),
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
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::AttachVolume,
            vm_id,
            "op-probe-unknown",
            envelope(MutationCommand::AttachVolume {
                vm_id: VmId::new(vm_id).unwrap(),
                attachment,
                online: false,
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Internal)),
        "an indeterminate liveness probe must fail the attach, got {result:?}"
    );
    assert!(
        h.adapter.added_disks.lock().unwrap().is_empty(),
        "no hot-plug may run when liveness is unknown"
    );
    let log = calls(&h.controller);
    assert!(
        is_subsequence(
            &log,
            &["open:vol-probe-unknown", "attach:vol-probe-unknown"]
        ),
        "the session must be opened/attached before the indeterminate probe: {log:?}"
    );
    assert!(
        !log.iter().any(|call| call.starts_with("detach:")),
        "an indeterminate probe must not detach the live session: {log:?}"
    );
    assert!(
        !log.iter().any(|call| call.starts_with("close:")),
        "an indeterminate probe must not close the live session: {log:?}"
    );
}

/// m4/#936: for a stopped VM the persisted `vm.create` payload is the only
/// effect. If it cannot be updated (here unparseable), the attach must fail
/// without unwinding: a persistence error can occur after the atomic rename,
/// so the next-boot config may already carry the disk and the lease must not
/// be revoked.
#[tokio::test]
async fn persist_for_next_boot_failure_fails_without_unwinding_the_attach() {
    let h = harness(None);
    let vm_id = "vm-persist-fail";
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-persist-fail",
            envelope(MutationCommand::CreateVm {
                definition: definition(vm_id, 0, 0),
            }),
        ))
        .await
        .expect("create must succeed");

    // A VMM that exited (NotFound) makes the persisted payload the only
    // destination; make that payload unusable.
    let vm_dir = vm_dir_path(&h, vm_id);
    std::fs::create_dir_all(&vm_dir).expect("vm dir");
    std::fs::write(vm_config_file(&vm_dir), "not-json").expect("corrupt payload");
    h.adapter.vms.lock().unwrap().remove(vm_id);

    let attachment = StorageAttachmentRef {
        attachment_id: "vol-persist-fail".to_string(),
        storage_ref: "vol-persist-fail".to_string(),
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
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::AttachVolume,
            vm_id,
            "op-persist-fail",
            envelope(MutationCommand::AttachVolume {
                vm_id: VmId::new(vm_id).unwrap(),
                attachment,
                online: false,
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Internal)),
        "an unpersistable stopped attach must fail, got {result:?}"
    );
    let log = calls(&h.controller);
    assert!(
        is_subsequence(&log, &["open:vol-persist-fail", "attach:vol-persist-fail"]),
        "the session must be opened/attached before persistence: {log:?}"
    );
    assert!(
        !log.iter().any(|call| call.starts_with("detach:")),
        "a persistence failure must not detach the session: {log:?}"
    );
    assert!(
        !log.iter().any(|call| call.starts_with("close:")),
        "a persistence failure must not close the session: {log:?}"
    );
}

fn kind_name(kind: OperationKind) -> &'static str {
    match kind {
        OperationKind::UpdateVm => "update",
        OperationKind::AttachVolume => "attach-volume",
        OperationKind::DetachVolume => "detach-volume",
        OperationKind::AttachNetwork => "attach-network",
        OperationKind::DetachNetwork => "detach-network",
        OperationKind::SnapshotVm => "snapshot-vm",
        OperationKind::SnapshotVolume => "snapshot-volume",
        OperationKind::CloneVolume => "clone-volume",
        _ => "other",
    }
}

#[tokio::test]
async fn malformed_envelope_is_invalid_request() {
    let h = harness(None);
    let request = serde_json::json!({"not_a_command": true, "unexpected": "shape"});
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            "vm-g",
            "op-malformed",
            request,
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::InvalidRequest)),
        "malformed request must be InvalidRequest, got {result:?}"
    );
}

#[tokio::test]
async fn create_vm_kind_with_non_create_command_is_invalid() {
    let h = harness(None);
    // A CreateVm-kind operation whose envelope carries a DeleteVm command is a
    // journal-integrity failure, not a user mistake.
    let command = MutationCommand::DeleteVm {
        vm_id: VmId::new("vm-x").expect("vm id"),
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            "vm-kind",
            "op-kind",
            envelope(command),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::InvalidRequest)),
        "CreateVm-kind with a non-create command must be InvalidRequest, got {result:?}"
    );
    assert!(
        calls(&h.controller).is_empty(),
        "no side effects may run for a mismatched command"
    );
}

#[tokio::test]
async fn create_unwind_never_attached_volume_is_close_only() {
    // Fail attaching the 2nd volume. Volume 1 is opened+attached and must be
    // detached+closed; volume 2 is opened but NEVER attached, so its unwind
    // must be close-only (HostResourceController contract: a never-attached
    // volume is closed without a detach).
    let h = harness(Some("attach:2"));
    let vm_id = "vm-closeonly";
    let command = MutationCommand::CreateVm {
        definition: definition(vm_id, 2, 0),
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-closeonly",
            envelope(command),
        ))
        .await;
    assert!(result.is_err(), "create must fail: {result:?}");

    let log = calls(&h.controller);
    // First volume attached: detach+close.
    assert!(
        is_subsequence(
            &log,
            &["open:vol-0", "attach:vol-0", "detach:vol-0", "close:vol-0"]
        ),
        "attached volume must detach+close: {log:?}"
    );
    // Second volume's attach never happened -> close only, NEVER detach.
    assert!(
        log.iter().any(|c| c == "close:vol-1"),
        "never-attached volume must still be closed: {log:?}"
    );
    assert!(
        !log.iter().any(|c| c == "detach:vol-1"),
        "never-attached volume must NOT be detached (contract violation): {log:?}"
    );
    assert!(
        !log.iter().any(|c| c == "attach:vol-1"),
        "second attach must not have succeeded: {log:?}"
    );
    assert!(
        !h.adapter.vms.lock().expect("vms lock").contains_key(vm_id),
        "adapter must not contain the failed VM"
    );
    assert!(
        !vm_dir_path(&h, vm_id).exists(),
        "vm dir should be removed after failed create"
    );
}

#[tokio::test]
async fn delete_drains_side_effects_when_adapter_delete_fails() {
    let h = harness(None);
    let vm_id = "vm-drainfail";
    let create = MutationCommand::CreateVm {
        definition: definition(vm_id, 2, 1),
    };
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create",
            envelope(create),
        ))
        .await
        .expect("create succeeds");
    assert_eq!(
        h.runtime.debug_side_effects_len(),
        1,
        "create tracks one entry"
    );

    // Make the hypervisor delete fail deterministically.
    *h.adapter.fail_delete.lock().unwrap() = true;
    let delete = MutationCommand::DeleteVm {
        vm_id: VmId::new(vm_id).expect("vm id"),
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::DeleteVm,
            vm_id,
            "op-del-fail",
            envelope(delete.clone()),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Internal)),
        "failed hypervisor delete must surface the effect failure (mapped from ChvError::Internal via the fail_delete knob), got {result:?}"
    );
    // The VM was NOT removed by the mock (delete failed).
    assert!(
        h.adapter.vms.lock().expect("vms lock").contains_key(vm_id),
        "adapter VM must survive a failed delete for retry"
    );

    // Drain ran DESPITE the delete failure: every volume detach+close, every
    // nic detached, and the tracked entry is kept for a later retry.
    let log = calls(&h.controller);
    assert!(
        is_subsequence(
            &log,
            &[
                "detach:vol-1",
                "close:vol-1",
                "detach:vol-0",
                "close:vol-0",
                "detach_nic:vm-drainfail-net0::net-0",
            ]
        ),
        "failed delete must still drain side effects: {log:?}"
    );
    assert_eq!(
        h.runtime.debug_side_effects_len(),
        1,
        "tracked entry must survive a failed delete for retry"
    );

    // A SECOND delete (failure cleared) succeeds and finishes the drain.
    *h.adapter.fail_delete.lock().unwrap() = false;
    let result = h
        .runtime
        .execute(entry(
            OperationKind::DeleteVm,
            vm_id,
            "op-del-retry",
            envelope(delete),
        ))
        .await;
    assert!(result.is_ok(), "retry delete must succeed: {result:?}");
    assert!(
        !h.adapter.vms.lock().expect("vms lock").contains_key(vm_id),
        "adapter VM must be gone after the retry delete"
    );
    assert_eq!(
        h.runtime.debug_side_effects_len(),
        0,
        "no entry may remain after a successful delete"
    );
    let log = calls(&h.controller);
    let detaches: Vec<&str> = log
        .iter()
        .filter_map(|c| c.strip_prefix("detach:"))
        .collect();
    assert!(
        detaches.iter().filter(|v| v == &&"vol-0").count() >= 2
            && detaches.iter().filter(|v| v == &&"vol-1").count() >= 2,
        "retry delete must drain the retained entry again: {log:?}"
    );
}

/// A controllable [`NetworkUsageLookup`] for the last-detach tests: the
/// test's model of the durable Core store's live VM list, as
/// `(vm_id, network_id)` pairs.
struct TestNetworkUsage {
    vms: std::sync::Mutex<Vec<(String, String)>>,
}

impl TestNetworkUsage {
    fn new(vms: &[(&str, &str)]) -> Arc<Self> {
        Arc::new(Self {
            vms: std::sync::Mutex::new(
                vms.iter()
                    .map(|(vm, net)| ((*vm).to_owned(), (*net).to_owned()))
                    .collect(),
            ),
        })
    }

    /// Model the store's accept-time tombstone: a deleted VM no longer
    /// protects its networks.
    fn tombstone(&self, vm_id: &str) {
        self.vms
            .lock()
            .expect("vms lock")
            .retain(|(vm, _)| vm != vm_id);
    }
}

impl chv_hypervisor_api::NetworkUsageLookup for TestNetworkUsage {
    fn network_in_use(&self, network_id: &str, excluding_vm: &str) -> bool {
        self.vms
            .lock()
            .expect("vms lock")
            .iter()
            .any(|(vm, net)| vm != excluding_vm && net == network_id)
    }
}

fn harness_with_usage(usage: Arc<dyn chv_hypervisor_api::NetworkUsageLookup>) -> Harness {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime_dir = dir.path().join("runtime");
    let adapter = Arc::new(MockCloudHypervisorAdapter::default());
    let controller = Arc::new(MockHostResourceController::new());
    let runtime = Arc::new(
        CloudHypervisorCoreRuntime::new(adapter.clone(), controller.clone(), runtime_dir.clone())
            .with_network_usage(usage),
    );
    Harness {
        _dir: dir,
        runtime_dir,
        adapter,
        controller,
        runtime,
    }
}

async fn create_for_delete_tests(h: &Harness, vm_id: &str, op_id: &str) {
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            op_id,
            envelope(MutationCommand::CreateVm {
                definition: definition(vm_id, 1, 1),
            }),
        ))
        .await
        .expect("create succeeds");
}

async fn delete_for_delete_tests(h: &Harness, vm_id: &str, op_id: &str) {
    h.runtime
        .execute(entry(
            OperationKind::DeleteVm,
            vm_id,
            op_id,
            envelope(MutationCommand::DeleteVm {
                vm_id: VmId::new(vm_id).expect("vm id"),
            }),
        ))
        .await
        .expect("delete succeeds");
}

#[tokio::test]
async fn delete_vm_tears_down_network_topology_on_last_detach() {
    // #356 N5: a successful delete of the node's LAST VM on a network
    // tears the network's host topology down via nwd. The decision comes
    // from the DURABLE usage authority — while another VM still uses the
    // network, no teardown fires; once the last user is gone (and its
    // delete tombstoned it in the authority), the teardown fires exactly
    // once for the network.
    let usage = TestNetworkUsage::new(&[("vm-a", "net-0"), ("vm-b", "net-0")]);
    let h = harness_with_usage(usage.clone());
    create_for_delete_tests(&h, "vm-a", "op-create-a").await;
    create_for_delete_tests(&h, "vm-b", "op-create-b").await;

    // vm-b still uses net-0: deleting vm-a must NOT tear it down.
    delete_for_delete_tests(&h, "vm-a", "op-del-a").await;
    assert!(
        !calls(&h.controller)
            .iter()
            .any(|c| c.starts_with("net_teardown:")),
        "a network another VM still uses must not be torn down: {:?}",
        calls(&h.controller)
    );

    // Model the authority: vm-a's accepted delete tombstoned it. Now
    // vm-b is the last user — deleting it must tear net-0 down.
    usage.tombstone("vm-a");
    delete_for_delete_tests(&h, "vm-b", "op-del-b").await;
    let teardowns: Vec<String> = calls(&h.controller)
        .into_iter()
        .filter(|c| c.starts_with("net_teardown:"))
        .collect();
    assert_eq!(
        teardowns,
        vec!["net_teardown:net-0".to_string()],
        "the last user's delete must tear the network down exactly once"
    );
}

#[tokio::test]
async fn delete_vm_without_a_usage_authority_never_tears_down_networks() {
    // The fail-closed default: without `with_network_usage`, no teardown
    // ever fires — host residue is cleaned by network delete / node
    // reprovision instead of risking an outage on a wrong decision.
    let h = harness(None);
    create_for_delete_tests(&h, "vm-only", "op-create").await;
    delete_for_delete_tests(&h, "vm-only", "op-del").await;
    assert!(
        !calls(&h.controller)
            .iter()
            .any(|c| c.starts_with("net_teardown:")),
        "the default (fail-closed) lookup must never authorize a teardown: {:?}",
        calls(&h.controller)
    );
}

#[tokio::test]
async fn failed_delete_never_tears_down_network_topology() {
    // The store tombstones a VM when its DeleteVm is ACCEPTED — before the
    // effector runs — so the usage authority alone cannot distinguish a
    // deleted VM from one whose delete FAILED with its VMM still running
    // and its taps still enslaved. The runtime must gate the teardown on
    // the delete's SUCCESS: a failed delete keeps the entry for retry and
    // must not tear the network down even when the authority says the
    // network is otherwise unused.
    let usage = TestNetworkUsage::new(&[("vm-fail", "net-0")]);
    let h = harness_with_usage(usage.clone());
    create_for_delete_tests(&h, "vm-fail", "op-create").await;
    *h.adapter.fail_delete.lock().unwrap() = true;
    let result = h
        .runtime
        .execute(entry(
            OperationKind::DeleteVm,
            "vm-fail",
            "op-del-fail",
            envelope(MutationCommand::DeleteVm {
                vm_id: VmId::new("vm-fail").expect("vm id"),
            }),
        ))
        .await;
    assert!(result.is_err(), "the delete must fail: {result:?}");
    // Even with the authority reporting the network as unused (the
    // tombstone landed at accept), no teardown may fire.
    usage.tombstone("vm-fail");
    assert!(
        !calls(&h.controller)
            .iter()
            .any(|c| c.starts_with("net_teardown:")),
        "a failed delete must not tear the network down: {:?}",
        calls(&h.controller)
    );
}

#[tokio::test]
async fn sibling_failed_delete_vetoes_last_detach_teardown() {
    // The store tombstones a VM at DeleteVm ACCEPT time, so a sibling whose
    // delete then FAILED (retry pending, VMM still running, taps still
    // enslaved on the shared bridge) is invisible to the durable usage
    // authority. Its retained side-effects entry must VETO this VM's
    // teardown — otherwise a successful delete here would tear the bridge
    // out from under the failed-delete VM's live VMM.
    let usage = TestNetworkUsage::new(&[("vm-a", "net-0"), ("vm-b", "net-0")]);
    let h = harness_with_usage(usage.clone());
    create_for_delete_tests(&h, "vm-a", "op-create-a").await;
    create_for_delete_tests(&h, "vm-b", "op-create-b").await;

    // vm-a's delete is accepted (the authority tombstones it) but the
    // effector FAILS: the runtime retains vm-a's entry for the retry.
    usage.tombstone("vm-a");
    *h.adapter.fail_delete.lock().unwrap() = true;
    let result = h
        .runtime
        .execute(entry(
            OperationKind::DeleteVm,
            "vm-a",
            "op-del-a-fail",
            envelope(MutationCommand::DeleteVm {
                vm_id: VmId::new("vm-a").expect("vm id"),
            }),
        ))
        .await;
    assert!(result.is_err(), "vm-a's delete must fail: {result:?}");
    *h.adapter.fail_delete.lock().unwrap() = false;

    // vm-b deletes successfully. The authority now sees nobody on net-0
    // (both tombstoned) — the in-session veto is the only guard left.
    usage.tombstone("vm-b");
    delete_for_delete_tests(&h, "vm-b", "op-del-b").await;
    assert!(
        !calls(&h.controller)
            .iter()
            .any(|c| c.starts_with("net_teardown:")),
        "a sibling failed-delete's retained entry must veto the teardown: {:?}",
        calls(&h.controller)
    );

    // Control: once the failed delete is retried successfully (its entry
    // drains away), a subsequent last user WOULD tear down. Delete vm-a
    // again successfully — net-0 is now truly unused.
    delete_for_delete_tests(&h, "vm-a", "op-del-a-retry").await;
    let teardowns: Vec<String> = calls(&h.controller)
        .into_iter()
        .filter(|c| c.starts_with("net_teardown:"))
        .collect();
    assert_eq!(
        teardowns,
        vec!["net_teardown:net-0".to_string()],
        "after the failed delete's successful retry, the teardown must fire"
    );
}

#[tokio::test]
async fn delete_removes_side_effects_entry_after_success() {
    let h = harness(None);
    let vm_id = "vm-entries";
    let create = MutationCommand::CreateVm {
        definition: definition(vm_id, 1, 1),
    };
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create",
            envelope(create),
        ))
        .await
        .expect("create succeeds");
    assert_eq!(h.runtime.debug_side_effects_len(), 1);

    let delete = MutationCommand::DeleteVm {
        vm_id: VmId::new(vm_id).expect("vm id"),
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::DeleteVm,
            vm_id,
            "op-del",
            envelope(delete),
        ))
        .await;
    assert!(result.is_ok(), "delete must succeed: {result:?}");
    assert_eq!(
        h.runtime.debug_side_effects_len(),
        0,
        "successful delete must remove the tracked entry"
    );
}

/// Build a CreateVm envelope whose `request` carries the given raw definition
/// JSON for public-path tests that verify end-to-end rejection of path-unsafe
/// ids (no side effects, no fs mutation). Layer A (`VmDefinition` serde
/// try_from → validate) already rejects these inputs at deserialization, so the
/// Layer-B `is_safe_resource_id`/`verify_vm_dir_within_base` guards are
/// defense-in-depth, covered only by the dedicated in-crate unit tests.
fn create_envelope_with_raw_definition(definition: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "command": {
            "command": "create_vm",
            "definition": definition,
        },
        "expected_vm_version": 1,
    })
}

fn raw_definition(id: &str, storage: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "name": "evil",
        "boot": {"kernel": "/kernel", "firmware": null, "initial_disk": null},
        "compute": {"vcpus": 2, "memory_bytes": 1024},
        "storage": storage,
        "networks": [],
        "requested_power_state": "stopped",
        "observed_power_state": "unknown",
        "resource_version": 1,
    })
}

#[tokio::test]
async fn create_rejects_path_unsafe_vm_id() {
    let h = harness(None);
    let request = create_envelope_with_raw_definition(raw_definition(
        "../../../etc/evil",
        serde_json::json!([]),
    ));
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            "vm-safe-op",
            "op-evil-id",
            request,
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::InvalidRequest)),
        "path-unsafe vm id must be InvalidRequest, got {result:?}"
    );
    assert!(
        calls(&h.controller).is_empty(),
        "no side effects may run for a path-unsafe vm id"
    );
    // No fs mutation: the runtime never created `{runtime_dir}/vms`.
    assert!(
        !h.runtime_dir.join("vms").exists(),
        "no vms tree may be created for a path-unsafe vm id"
    );
}

#[tokio::test]
async fn create_rejects_path_unsafe_storage_ref() {
    let h = harness(None);
    let request = create_envelope_with_raw_definition(raw_definition(
        "vm-safe",
        serde_json::json!([{
            "attachment_id": "disk-0",
            "storage_ref": "../vol-0",
            "read_only": false,
        }]),
    ));
    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            "vm-safe",
            "op-evil-storage",
            request,
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::InvalidRequest)),
        "path-unsafe storage_ref must be InvalidRequest, got {result:?}"
    );
    assert!(
        calls(&h.controller).is_empty(),
        "no side effects may run for a path-unsafe storage_ref"
    );
    assert!(
        !h.runtime_dir.join("vms").exists(),
        "no vms tree may be created for a path-unsafe storage_ref"
    );
}

/// E07: a Core-managed `nfs` open must shape the same absolute locator and
/// the same four locator options the legacy create/reconcile paths send, and
/// must carry the CP's O_DIRECT intent into the hypervisor disk config.
#[tokio::test]
async fn create_vm_nfs_open_shapes_the_export_locator_options_and_direct() {
    let h = harness(None);
    let vm_id = "vm-nfs";
    let mut def = definition(vm_id, 0, 0);
    def.storage = vec![StorageAttachmentRef {
        attachment_id: "disk-0".to_string(),
        storage_ref: "vol-nfs".to_string(),
        read_only: false,
        size_bytes: None,
        seed_from: None,
        backend_class: Some("nfs".to_string()),
        nfs_mount_path: Some("/mnt/chv-shared".to_string()),
        nfs_fsid: Some("0x5f3a1c2b0000000a".to_string()),
        image_type: Some("raw".to_string()),
        migratable: Some(true),
        direct: Some(true),
        locator: None,
        qos: None,
    }];

    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-nfs",
            envelope(MutationCommand::CreateVm { definition: def }),
        ))
        .await
        .expect("a migratable nfs create must open through the Core runtime");

    // Exact locator at the resource boundary.
    let locators = h.controller.open_locators.lock().expect("locators lock");
    assert_eq!(
        locators.as_slice(),
        &[(
            "vol-nfs".to_string(),
            "/mnt/chv-shared/vol-nfs.img".to_string()
        )],
        "the nfs locator must be the validated mount root plus the volume file"
    );

    // Exact option map (the four backend-contract keys, nothing else), and
    // the class the open dispatched with.
    let opens = h.controller.open_options.lock().expect("options lock");
    assert_eq!(opens.len(), 1, "exactly one volume open");
    let (volume_id, backend_class, options) = &opens[0];
    assert_eq!(volume_id, "vol-nfs");
    assert_eq!(backend_class, "nfs");
    assert_eq!(options.len(), 4, "no extra keys: {options:?}");
    assert_eq!(
        options.get("nfs_mount_path").map(String::as_str),
        Some("/mnt/chv-shared")
    );
    assert_eq!(
        options.get("nfs_fsid").map(String::as_str),
        Some("0x5f3a1c2b0000000a")
    );
    assert_eq!(options.get("image_type").map(String::as_str), Some("raw"));
    assert_eq!(options.get("migratable").map(String::as_str), Some("true"));

    // The Core definition's read-only intent reached the resource seam.
    let read_only = h.controller.open_read_only.lock().expect("read_only lock");
    assert_eq!(read_only.as_slice(), &[("vol-nfs".to_string(), false)]);

    // The adapter receives direct=true and read_only=false for the disk.
    let vms = h.adapter.vms.lock().expect("vms lock");
    let config = vms.get(vm_id).expect("vm must be present");
    assert_eq!(config.disks.len(), 1);
    assert!(
        config.disks[0].direct,
        "a migratable nfs disk must be created with O_DIRECT"
    );
    assert!(!config.disks[0].read_only);
    let expected_serial = chv_hypervisor_api::virtio_blk_serial_for_volume_id("vol-nfs").unwrap();
    assert_eq!(
        config.disks[0].serial.as_deref(),
        Some(expected_serial.as_str()),
        "serial must derive from the durable storage_ref, not the attachment id"
    );
    assert_ne!(
        config.disks[0].serial.as_deref(),
        Some(
            chv_hypervisor_api::virtio_blk_serial_for_volume_id("disk-0")
                .unwrap()
                .as_str()
        ),
        "ephemeral attachment id must never determine guest disk identity"
    );
}

/// #950: a create-time NFS volume is exported as `{volume_id}.img` even when
/// its content is qcow2. The declared type must reach the adapter's
/// `VmDiskConfig` (and the stord open, canonicalized) instead of the create
/// path passing `None` and letting the boot payload infer Raw from `.img`.
#[tokio::test]
async fn create_vm_nfs_carries_declared_qcow2_image_type_for_img_locator() {
    let h = harness(None);
    let vm_id = "vm-nfs-qcow2";
    let mut def = definition(vm_id, 0, 0);
    def.storage = vec![StorageAttachmentRef {
        attachment_id: "disk-qcow2".to_string(),
        storage_ref: "vol-nfs-qcow2".to_string(),
        read_only: false,
        size_bytes: None,
        seed_from: None,
        backend_class: Some("nfs".to_string()),
        nfs_mount_path: Some("/mnt/chv-shared".to_string()),
        nfs_fsid: Some("0x5f3a1c2b0000000a".to_string()),
        image_type: Some("qcow2".to_string()),
        migratable: Some(false),
        direct: None,
        locator: None,
        qos: None,
    }];

    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-nfs-qcow2",
            envelope(MutationCommand::CreateVm { definition: def }),
        ))
        .await
        .expect("a qcow2-on-img nfs create must open through the Core runtime");

    // The `.img` locator is the NFS shape; its content is declared qcow2.
    let locators = h.controller.open_locators.lock().expect("locators lock");
    assert_eq!(
        locators.as_slice(),
        &[(
            "vol-nfs-qcow2".to_string(),
            "/mnt/chv-shared/vol-nfs-qcow2.img".to_string()
        )],
        "the nfs locator stays `{{volume_id}}.img`"
    );

    // The canonical token reaches stord's locator options, not the raw input.
    let opens = h.controller.open_options.lock().expect("options lock");
    assert_eq!(
        opens[0].2.get("image_type").map(String::as_str),
        Some("qcow2")
    );

    // The create path must hand the declared type to the adapter; before the
    // fix this disk reached `create_vm` with `image_type: None`, so the
    // persisted `vm.create` payload inferred Raw from the `.img` path.
    let vms = h.adapter.vms.lock().expect("vms lock");
    let config = vms.get(vm_id).expect("vm must be present");
    assert_eq!(config.disks.len(), 1);
    assert_eq!(
        config.disks[0].image_type.as_deref(),
        Some("qcow2"),
        "the create path must carry the declared qcow2 type, got {:?}",
        config.disks[0].image_type
    );
}

/// #950: with no declared type the create path keeps `None`, so the
/// `vm.create` payload's historical extension fallback still emits `Raw` for
/// a `.img` disk (pinned by `process.rs`'s
/// `vm_create_payload_prefers_declared_image_type_over_extension`).
#[tokio::test]
async fn create_vm_without_declared_image_type_keeps_none_for_img_fallback() {
    let h = harness(None);
    let vm_id = "vm-no-image-type";
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-no-image-type",
            envelope(MutationCommand::CreateVm {
                definition: definition(vm_id, 1, 0),
            }),
        ))
        .await
        .expect("create must succeed");

    let locators = h.controller.open_locators.lock().expect("locators lock");
    assert!(
        locators[0].1.ends_with("/vol-0.img"),
        "the local locator is the historical `.img` path: {locators:?}"
    );
    let vms = h.adapter.vms.lock().expect("vms lock");
    let config = vms.get(vm_id).expect("vm must be present");
    assert_eq!(
        config.disks[0].image_type, None,
        "an undeclared type must stay None so the payload keeps its extension fallback"
    );
}

/// E07 regression: a non-`nfs` Core open keeps the historical VM-dir
/// locator, its size/seed hints only, buffered I/O, and the read-only
/// intent from the definition — no export options leak into other classes.
#[tokio::test]
async fn create_vm_non_nfs_open_keeps_the_historical_locator_and_options() {
    let h = harness(None);
    let vm_id = "vm-local";
    let mut def = definition(vm_id, 0, 0);
    def.storage = vec![StorageAttachmentRef {
        attachment_id: "disk-0".to_string(),
        storage_ref: "vol-local".to_string(),
        read_only: false,
        size_bytes: Some(10_737_418_240),
        seed_from: Some("/var/lib/chv/images/ubuntu.img".to_string()),
        backend_class: None,
        nfs_mount_path: None,
        nfs_fsid: None,
        image_type: None,
        migratable: None,
        direct: None,
        locator: None,
        qos: None,
    }];

    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-local",
            envelope(MutationCommand::CreateVm { definition: def }),
        ))
        .await
        .expect("a local create must keep working unchanged");

    let expected_locator = vm_dir_path(&h, vm_id)
        .join("vol-local.img")
        .to_string_lossy()
        .into_owned();
    let locators = h.controller.open_locators.lock().expect("locators lock");
    assert_eq!(
        locators.as_slice(),
        &[("vol-local".to_string(), expected_locator)],
        "a non-nfs open keeps the VM-directory locator"
    );

    let opens = h.controller.open_options.lock().expect("options lock");
    let (_, backend_class, options) = &opens[0];
    assert_eq!(backend_class, "local");
    assert_eq!(options.len(), 2, "size + seed only: {options:?}");
    assert_eq!(
        options.get("size_bytes").map(String::as_str),
        Some("10737418240")
    );
    assert_eq!(
        options.get("seed_from").map(String::as_str),
        Some("/var/lib/chv/images/ubuntu.img")
    );
    for key in ["nfs_mount_path", "nfs_fsid", "image_type", "migratable"] {
        assert!(
            !options.contains_key(key),
            "non-nfs open must not carry {key}: {options:?}"
        );
    }

    let read_only = h.controller.open_read_only.lock().expect("read_only lock");
    assert_eq!(read_only.as_slice(), &[("vol-local".to_string(), false)]);

    let vms = h.adapter.vms.lock().expect("vms lock");
    let config = vms.get(vm_id).expect("vm must be present");
    assert!(!config.disks[0].direct, "absent direct stays buffered");
    assert!(!config.disks[0].read_only);
}

/// E07 parity with the legacy `DiskSpec::locator_options` rule: an export
/// identity on a non-`nfs` class is a malformed definition, never silently
/// ignored (and no volume is opened).
#[tokio::test]
async fn create_vm_refuses_an_nfs_identity_on_a_non_nfs_class_before_any_open() {
    let h = harness(None);
    let vm_id = "vm-mismatch";
    let mut def = definition(vm_id, 0, 0);
    def.storage = vec![StorageAttachmentRef {
        attachment_id: "disk-0".to_string(),
        storage_ref: "vol-local".to_string(),
        read_only: false,
        size_bytes: None,
        seed_from: None,
        backend_class: Some("local".to_string()),
        nfs_mount_path: Some("/mnt/chv-shared".to_string()),
        nfs_fsid: Some("0x5f3a1c2b0000000a".to_string()),
        image_type: Some("raw".to_string()),
        migratable: Some(true),
        direct: None,
        locator: None,
        qos: None,
    }];

    let result = h
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-mismatch",
            envelope(MutationCommand::CreateVm { definition: def }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::InvalidRequest)),
        "an identity on a non-nfs class must be InvalidRequest, got {result:?}"
    );
    assert!(
        !calls(&h.controller)
            .iter()
            .any(|call| call.starts_with("open:")),
        "no volume open may run for a mismatched identity: {:?}",
        calls(&h.controller)
    );
}

/// M1: when the VMM process is gone (a stopped VM with no live runtime), the
/// attachment is staged in the persisted `vm.create` payload, which is exactly
/// what the next start's respawn replays; the stord open/attach still happens
/// so the write session exists for that boot.
#[tokio::test]
async fn stopped_vm_attach_persists_the_disk_for_the_next_boot() {
    let h = harness(None);
    let vm_id = "vm-stopped";
    let create = MutationCommand::CreateVm {
        definition: definition(vm_id, 0, 0),
    };
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-stopped",
            envelope(create),
        ))
        .await
        .expect("create must succeed");

    // The real process adapter persists the create payload; the mock keeps
    // only the in-memory config, so write the payload the respawn reads.
    let vm_dir = vm_dir_path(&h, vm_id);
    std::fs::create_dir_all(&vm_dir).expect("vm dir");
    std::fs::write(
        vm_config_file(&vm_dir),
        serde_json::json!({
            "cpus": {"boot_vcpus": 2, "max_vcpus": 2},
            "memory": {"size": 1024},
            "disks": []
        })
        .to_string(),
    )
    .expect("persisted payload");

    // Model a VMM process that has exited: no live adapter entry, so the
    // runtime probe is `NotFound` and the payload is the next boot's source.
    h.adapter.vms.lock().unwrap().remove(vm_id);
    assert!(
        matches!(
            h.adapter.get_vm_state(vm_id).await,
            Err(chv_errors::ChvError::NotFound { .. })
        ),
        "the fixture must exercise the no-live-VMM branch"
    );

    let attachment = StorageAttachmentRef {
        attachment_id: "attach-stopped".to_string(),
        storage_ref: "vol-stopped".to_string(),
        read_only: false,
        size_bytes: None,
        seed_from: None,
        backend_class: Some("local".to_string()),
        nfs_mount_path: None,
        nfs_fsid: None,
        image_type: Some("raw".to_string()),
        migratable: None,
        direct: Some(true),
        locator: Some("vol-stopped.img".to_string()),
        qos: None,
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::AttachVolume,
            vm_id,
            "op-attach-stopped",
            envelope(MutationCommand::AttachVolume {
                vm_id: VmId::new(vm_id).unwrap(),
                attachment,
                online: false,
            }),
        ))
        .await;
    assert!(result.is_ok(), "stopped attach must succeed: {result:?}");

    // The stord session was opened and bound to the VM (next boot's lease),
    // with the durable Core attachment identity as the protocol handle and
    // the declared raw format carried to stord, but no hot-plug was attempted
    // against the absent VMM.
    assert_eq!(
        h.controller.open_attachment_ids.lock().unwrap().clone(),
        vec![("vol-stopped".to_string(), "attach-stopped".to_string())],
        "offline attach must request stord's protocol handle by the durable attachment id"
    );
    let open_options = h.controller.open_options.lock().unwrap().clone();
    assert_eq!(
        open_options
            .last()
            .and_then(|(_, _, options)| options.get("image_type"))
            .map(String::as_str),
        Some("raw"),
        "the declared local raw format must reach stord: {open_options:?}"
    );
    let log = calls(&h.controller);
    assert!(
        is_subsequence(&log, &["open:vol-stopped", "attach:vol-stopped"]),
        "the stopped attach still holds the session: {log:?}"
    );
    assert!(
        h.adapter.added_disks.lock().unwrap().is_empty(),
        "an absent VMM must not receive a hot-plug call"
    );

    // The persisted payload carries the disk, exactly as a respawn replays it.
    let payload: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(vm_config_file(&vm_dir)).expect("payload readable"),
    )
    .expect("payload parses");
    let disks = payload
        .get("disks")
        .and_then(|value| value.as_array())
        .expect("disks array");
    assert_eq!(disks.len(), 1, "the attachment must be staged: {payload}");
    assert_eq!(
        disks[0].get("id").and_then(|v| v.as_str()),
        Some("attach-stopped"),
        "the device id remains the explicit attachment id"
    );
    assert_eq!(
        disks[0].get("path").and_then(|v| v.as_str()),
        Some("/dev/mock/vol-stopped")
    );
    assert_eq!(
        disks[0].get("num_queues").and_then(|v| v.as_u64()),
        Some(2),
        "the derived multiqueue layout must survive into the next boot"
    );
    assert_eq!(
        disks[0].get("direct").and_then(|v| v.as_bool()),
        Some(true),
        "the O_DIRECT intent must survive into the next boot"
    );
    assert_eq!(
        disks[0].get("image_type").and_then(|v| v.as_str()),
        Some("Raw"),
        "the explicit raw format must persist so Cloud Hypervisor does not autodetect and disable sector-0 writes"
    );
    let expected_serial =
        chv_hypervisor_api::virtio_blk_serial_for_volume_id("vol-stopped").unwrap();
    assert_eq!(
        disks[0].get("serial").and_then(|v| v.as_str()),
        Some(expected_serial.as_str()),
        "the staged next-boot disk must carry the durable volume id serial"
    );
    assert_ne!(
        disks[0].get("serial").and_then(|v| v.as_str()),
        Some(
            chv_hypervisor_api::virtio_blk_serial_for_volume_id("attach-stopped")
                .unwrap()
                .as_str()
        ),
        "the ephemeral attachment id must not drive the persisted serial"
    );
}

/// M1: a stopped-but-alive VMM (a guest-initiated shutdown leaves the
/// process under `--no-shutdown`, state `Shutdown`/`Created`; this test
/// seeds that shape directly) must receive the disk in its device manager so
/// the *in-place* `/vm.boot` carries it. Persisting only `vm-config.json`
/// would be a lie here: the same process boots again and never re-reads the
/// payload. An explicit operator StopVm instead terminates the VMM and its
/// next start replays the persisted payload through a fresh process.
#[tokio::test]
async fn stopped_vm_attach_reaches_the_live_vmms_device_manager() {
    let h = harness(None);
    let vm_id = "vm-shutdown-live";
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-shutdown",
            envelope(MutationCommand::CreateVm {
                definition: definition(vm_id, 0, 0),
            }),
        ))
        .await
        .expect("create must succeed");
    h.adapter.seed_vm(vm_id, "Shutdown");

    let attachment = StorageAttachmentRef {
        attachment_id: "vol-shutdown".to_string(),
        storage_ref: "vol-shutdown".to_string(),
        read_only: false,
        size_bytes: None,
        seed_from: None,
        backend_class: Some("local".to_string()),
        nfs_mount_path: None,
        nfs_fsid: None,
        image_type: Some("raw".to_string()),
        migratable: None,
        direct: Some(true),
        locator: Some("vol-shutdown.img".to_string()),
        qos: None,
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::AttachVolume,
            vm_id,
            "op-attach-shutdown",
            envelope(MutationCommand::AttachVolume {
                vm_id: VmId::new(vm_id).unwrap(),
                attachment,
                online: false,
            }),
        ))
        .await;
    assert!(
        result.is_ok(),
        "attach to a stopped-but-alive VMM must succeed: {result:?}"
    );
    let params = h.adapter.added_disk_params.lock().unwrap();
    assert_eq!(
        params.len(),
        1,
        "the disk must reach the live VMM's device manager for the in-place boot"
    );
    assert!(params[0].direct, "O_DIRECT must survive the stopped attach");
    assert_eq!(
        params[0].image_type.as_deref(),
        Some("raw"),
        "the explicit raw format must reach the add-disk payload instead of path autodetect"
    );
    assert_eq!(
        h.controller.open_attachment_ids.lock().unwrap().clone(),
        vec![("vol-shutdown".to_string(), "vol-shutdown".to_string())],
        "the stopped live-VMM branch binds stord's protocol handle to the durable attachment id"
    );
}

/// Wave 8 L2: a stopped/offline attach binds stord's protocol session handle
/// to the durable Core attachment id (with the explicit raw format), and a
/// later online resize carrying that same identity matches the session and
/// grows the carrier. This is the full offline-attach -> online-resize chain
/// that previously failed with a backend-handle/session mismatch.
#[tokio::test]
async fn offline_raw_attach_explicit_identity_chain_matches_online_resize() {
    let fixture = OnlineAuthority::running().await;
    let h = online_harness(online_attached_evidence(
        ONLINE_RESIZE_VM,
        ONLINE_RESIZE_ATTACHMENT,
        Some("Running"),
        Some("Running"),
    ));
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            ONLINE_RESIZE_VM,
            "op-offline-chain-create",
            envelope(MutationCommand::CreateVm {
                definition: definition(ONLINE_RESIZE_VM, 0, 0),
            }),
        ))
        .await
        .expect("create chain VM");

    // Model an absent VMM process and a persisted next-boot payload.
    let vm_dir = vm_dir_path(&h, ONLINE_RESIZE_VM);
    std::fs::create_dir_all(&vm_dir).expect("vm dir");
    std::fs::write(
        vm_config_file(&vm_dir),
        serde_json::json!({
            "cpus": {"boot_vcpus": 2, "max_vcpus": 2},
            "memory": {"size": 1024},
            "disks": []
        })
        .to_string(),
    )
    .expect("persisted payload");
    h.adapter.vms.lock().unwrap().remove(ONLINE_RESIZE_VM);

    let attachment = StorageAttachmentRef {
        attachment_id: ONLINE_RESIZE_ATTACHMENT.to_string(),
        storage_ref: ONLINE_RESIZE_VOLUME.to_string(),
        read_only: false,
        size_bytes: None,
        seed_from: None,
        backend_class: Some("local".to_string()),
        nfs_mount_path: None,
        nfs_fsid: None,
        image_type: Some("raw".to_string()),
        migratable: None,
        direct: Some(true),
        locator: Some(format!("{ONLINE_RESIZE_VOLUME}.img")),
        qos: None,
    };
    h.runtime
        .execute(entry(
            OperationKind::AttachVolume,
            ONLINE_RESIZE_VM,
            "op-offline-chain-attach",
            envelope(MutationCommand::AttachVolume {
                vm_id: VmId::new(ONLINE_RESIZE_VM).unwrap(),
                attachment,
                online: false,
            }),
        ))
        .await
        .expect("offline raw attach succeeds");

    let opened = h.controller.open_attachment_ids.lock().unwrap().clone();
    assert_eq!(
        opened,
        vec![(
            ONLINE_RESIZE_VOLUME.to_string(),
            ONLINE_RESIZE_ATTACHMENT.to_string()
        )],
        "offline attach must open stord by the durable attachment id, not a backend-derived handle"
    );
    let persisted: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(vm_config_file(&vm_dir)).expect("payload readable"),
    )
    .expect("payload parses");
    assert_eq!(persisted["disks"][0]["id"], ONLINE_RESIZE_ATTACHMENT);
    assert_eq!(
        persisted["disks"][0]["image_type"], "Raw",
        "the next-boot payload must carry the explicit raw format"
    );

    // The durable stord session is keyed by the explicit protocol id recorded
    // above; the subsequent online resize uses that same identity.
    let session_handle = opened[0].1.clone();
    h.controller
        .add_volume_session(ONLINE_RESIZE_VOLUME, ONLINE_RESIZE_VM, &session_handle);
    h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;

    let command = online_resize_command(
        ONLINE_RESIZE_VOLUME,
        Some(ONLINE_RESIZE_VM),
        Some(ONLINE_RESIZE_ATTACHMENT),
    );
    let (operation_id, _token, entry) = submit_and_claim_online(
        &fixture.authority,
        command,
        "op-offline-chain-resize",
        "offline-chain-resize-key",
        "attempt-offline-chain-resize",
    )
    .await;
    let result = h
        .runtime
        .execute(entry)
        .await
        .expect("online resize matching the offline attachment identity succeeds")
        .expect("online resize result metadata");
    assert_eq!(result["capacity_bytes"], serde_json::json!(8192));
    assert_eq!(
        result["attachment_id"],
        serde_json::json!(ONLINE_RESIZE_ATTACHMENT)
    );
    let resize_calls = h.controller.resize_calls.lock().unwrap().clone();
    assert_eq!(resize_calls.len(), 1);
    assert!(resize_calls[0].online);
    assert_eq!(
        resize_calls[0].attachment_id.as_deref(),
        Some(ONLINE_RESIZE_ATTACHMENT)
    );
    assert_eq!(
        resize_calls[0].attached_vm_id.as_deref(),
        Some(ONLINE_RESIZE_VM)
    );
    assert_eq!(resize_calls[0].expected_old_size_bytes, 4096);
    assert_eq!(resize_calls[0].new_size_bytes, 8192);
    assert_eq!(
        h.adapter.resize_disk_calls.lock().unwrap().clone(),
        vec![(
            ONLINE_RESIZE_VM.to_owned(),
            ONLINE_RESIZE_ATTACHMENT.to_owned(),
            8192,
            Some(operation_id.as_str().to_owned()),
        )]
    );
    fixture.finish().await;
}

/// Wave 8 L2: the offline-attach identity fix must not weaken fail-closed
/// matching; a resize naming an attachment id whose stord session is bound to
/// a different identity is still refused before any resize side effect.
#[tokio::test]
async fn offline_attach_identity_mismatch_still_refuses_online_resize() {
    let fixture = OnlineAuthority::running().await;
    let h = online_harness(online_attached_evidence(
        ONLINE_RESIZE_VM,
        ONLINE_RESIZE_ATTACHMENT,
        Some("Running"),
        Some("Running"),
    ));
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            ONLINE_RESIZE_VM,
            "op-offline-mismatch-create",
            envelope(MutationCommand::CreateVm {
                definition: definition(ONLINE_RESIZE_VM, 0, 0),
            }),
        ))
        .await
        .expect("create mismatch VM");
    let vm_dir = vm_dir_path(&h, ONLINE_RESIZE_VM);
    std::fs::create_dir_all(&vm_dir).expect("vm dir");
    std::fs::write(
        vm_config_file(&vm_dir),
        serde_json::json!({
            "cpus": {"boot_vcpus": 2, "max_vcpus": 2},
            "memory": {"size": 1024},
            "disks": []
        })
        .to_string(),
    )
    .expect("persisted payload");
    h.adapter.vms.lock().unwrap().remove(ONLINE_RESIZE_VM);

    let offline_attachment_id = "disk-offline-other";
    h.runtime
        .execute(entry(
            OperationKind::AttachVolume,
            ONLINE_RESIZE_VM,
            "op-offline-mismatch-attach",
            envelope(MutationCommand::AttachVolume {
                vm_id: VmId::new(ONLINE_RESIZE_VM).unwrap(),
                attachment: StorageAttachmentRef {
                    attachment_id: offline_attachment_id.to_string(),
                    storage_ref: ONLINE_RESIZE_VOLUME.to_string(),
                    read_only: false,
                    size_bytes: None,
                    seed_from: None,
                    backend_class: Some("local".to_string()),
                    nfs_mount_path: None,
                    nfs_fsid: None,
                    image_type: Some("raw".to_string()),
                    migratable: None,
                    direct: Some(true),
                    locator: Some(format!("{ONLINE_RESIZE_VOLUME}.img")),
                    qos: None,
                },
                online: false,
            }),
        ))
        .await
        .expect("offline attach succeeds");
    let opened = h.controller.open_attachment_ids.lock().unwrap().clone();
    assert_eq!(opened[0].1, offline_attachment_id);
    h.controller.add_volume_session(
        ONLINE_RESIZE_VOLUME,
        ONLINE_RESIZE_VM,
        offline_attachment_id,
    );
    h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;

    let command = online_resize_command(
        ONLINE_RESIZE_VOLUME,
        Some(ONLINE_RESIZE_VM),
        Some(ONLINE_RESIZE_ATTACHMENT),
    );
    let (_operation_id, _token, entry) = submit_and_claim_online(
        &fixture.authority,
        command,
        "op-offline-mismatch-resize",
        "offline-mismatch-resize-key",
        "attempt-offline-mismatch-resize",
    )
    .await;
    let result = h.runtime.execute(entry).await;
    assert!(
        matches!(result, Err(RuntimeFailure::VolumeInUse)),
        "an attachment identity that does not match the active stord session must fail closed: {result:?}"
    );
    let resize_calls = h.controller.resize_calls.lock().unwrap().clone();
    assert_eq!(
        resize_calls.len(),
        1,
        "the mismatch reached stord admission"
    );
    assert_eq!(
        resize_calls[0].attachment_id.as_deref(),
        Some(ONLINE_RESIZE_ATTACHMENT)
    );
    assert!(
        h.adapter.resize_disk_calls.lock().unwrap().is_empty(),
        "mismatched session must never touch the device path"
    );
    fixture.finish().await;
}

fn create_volume_command(volume_id: &str) -> MutationCommand {
    MutationCommand::CreateVolume {
        volume_id: VolumeId::new(volume_id).expect("volume id"),
        source_generation: ResourceVersion::new(1).expect("version"),
        backend_class: "local".to_string(),
        size_bytes: 4096,
        image_type: Some("raw".to_string()),
        migratable: Some(true),
        nfs_mount_path: None,
        nfs_fsid: None,
        owner_id: "u-operator".to_string(),
        volume_kind: "data".to_string(),
    }
}

async fn execute_create(
    h: &Harness,
    volume_id: &str,
    command: MutationCommand,
) -> Result<Option<serde_json::Value>, RuntimeFailure> {
    h.runtime
        .execute(volume_entry(
            OperationKind::CreateVolume,
            volume_id,
            "op-create-1080",
            envelope(command),
        ))
        .await
}

#[tokio::test]
async fn create_volume_local_provisions_standalone_carrier_without_vm_projection() {
    let h = harness(None);
    let volume_id = "vol-create-local";
    let result = execute_create(&h, volume_id, create_volume_command(volume_id)).await;
    assert!(
        result.is_ok(),
        "local data volume create must succeed: {result:?}"
    );
    assert_eq!(result.unwrap(), None, "no VM desired state is projected");
    let provision_calls = h.controller.provision_calls.lock().unwrap().clone();
    assert_eq!(provision_calls.len(), 1);
    assert_eq!(provision_calls[0].0, volume_id);
    assert_eq!(provision_calls[0].1, "local");
    assert_eq!(provision_calls[0].2, format!("{volume_id}.img"));
    assert_eq!(provision_calls[0].4, 4096);
    assert_eq!(provision_calls[0].5.as_deref(), Some("op-create-1080"));
    let options = &provision_calls[0].3;
    assert_eq!(options.get("image_type").map(String::as_str), Some("raw"));
    assert_eq!(options.get("migratable").map(String::as_str), Some("true"));
    assert_eq!(options.len(), 2);
    assert_eq!(
        calls(&h.controller),
        vec![format!("provision:{volume_id}")],
        "standalone create must not open/attach or touch any VM"
    );
    assert!(h.adapter.vms.lock().unwrap().is_empty());
}

#[tokio::test]
async fn create_volume_defaults_absent_identity_options_and_omits_unset_provenance_options() {
    let h = harness(None);
    let volume_id = "vol-create-defaults";
    let command = MutationCommand::CreateVolume {
        volume_id: VolumeId::new(volume_id).expect("volume id"),
        source_generation: ResourceVersion::new(1).expect("version"),
        backend_class: "local".to_string(),
        size_bytes: 8192,
        image_type: None,
        migratable: None,
        nfs_mount_path: None,
        nfs_fsid: None,
        owner_id: "u-operator".to_string(),
        volume_kind: "data".to_string(),
    };
    let result = execute_create(&h, volume_id, command).await;
    assert!(result.is_ok(), "{result:?}");
    let provision_calls = h.controller.provision_calls.lock().unwrap().clone();
    assert_eq!(provision_calls.len(), 1);
    assert!(provision_calls[0].3.is_empty());
    assert_eq!(provision_calls[0].4, 8192);
}

#[tokio::test]
async fn create_volume_refuses_subject_mismatch_and_invalid_provenance() {
    let h = harness(None);
    let command = create_volume_command("vol-command-target");
    let result = h
        .runtime
        .execute(volume_entry(
            OperationKind::CreateVolume,
            "vol-journal-subject",
            "op-create-mismatch",
            envelope(command),
        ))
        .await;
    assert!(matches!(result, Err(RuntimeFailure::InvalidRequest)));

    let cases: Vec<(&str, MutationCommand, Option<RuntimeFailure>)> = vec![
        (
            "non-data volume kind",
            MutationCommand::CreateVolume {
                volume_id: VolumeId::new("vol-bad-kind").unwrap(),
                source_generation: ResourceVersion::new(1).unwrap(),
                backend_class: "local".to_string(),
                size_bytes: 4096,
                image_type: Some("raw".to_string()),
                migratable: Some(true),
                nfs_mount_path: None,
                nfs_fsid: None,
                owner_id: "u-operator".to_string(),
                volume_kind: "root".to_string(),
            },
            None,
        ),
        (
            "empty owner",
            MutationCommand::CreateVolume {
                volume_id: VolumeId::new("vol-bad-owner").unwrap(),
                source_generation: ResourceVersion::new(1).unwrap(),
                backend_class: "local".to_string(),
                size_bytes: 4096,
                image_type: Some("raw".to_string()),
                migratable: Some(true),
                nfs_mount_path: None,
                nfs_fsid: None,
                owner_id: String::new(),
                volume_kind: "data".to_string(),
            },
            None,
        ),
        (
            "path-like owner",
            MutationCommand::CreateVolume {
                volume_id: VolumeId::new("vol-bad-owner2").unwrap(),
                source_generation: ResourceVersion::new(1).unwrap(),
                backend_class: "local".to_string(),
                size_bytes: 4096,
                image_type: Some("raw".to_string()),
                migratable: Some(true),
                nfs_mount_path: None,
                nfs_fsid: None,
                owner_id: "../operator".to_string(),
                volume_kind: "data".to_string(),
            },
            None,
        ),
        (
            "unknown backend class",
            MutationCommand::CreateVolume {
                volume_id: VolumeId::new("vol-bad-class").unwrap(),
                source_generation: ResourceVersion::new(1).unwrap(),
                backend_class: "bogus".to_string(),
                size_bytes: 4096,
                image_type: Some("raw".to_string()),
                migratable: Some(true),
                nfs_mount_path: None,
                nfs_fsid: None,
                owner_id: "u-operator".to_string(),
                volume_kind: "data".to_string(),
            },
            None,
        ),
        (
            "non-local backend class",
            MutationCommand::CreateVolume {
                volume_id: VolumeId::new("vol-lvm").unwrap(),
                source_generation: ResourceVersion::new(1).unwrap(),
                backend_class: "lvm".to_string(),
                size_bytes: 4096,
                image_type: Some("raw".to_string()),
                migratable: Some(true),
                nfs_mount_path: None,
                nfs_fsid: None,
                owner_id: "u-operator".to_string(),
                volume_kind: "data".to_string(),
            },
            Some(RuntimeFailure::Unsupported),
        ),
        (
            "nfs class",
            MutationCommand::CreateVolume {
                volume_id: VolumeId::new("vol-nfs").unwrap(),
                source_generation: ResourceVersion::new(1).unwrap(),
                backend_class: "nfs".to_string(),
                size_bytes: 4096,
                image_type: Some("raw".to_string()),
                migratable: Some(true),
                nfs_mount_path: Some("/mnt/chv-shared".to_string()),
                nfs_fsid: Some("0x1".to_string()),
                owner_id: "u-operator".to_string(),
                volume_kind: "data".to_string(),
            },
            Some(RuntimeFailure::Unsupported),
        ),
        (
            "local carrying nfs mount",
            MutationCommand::CreateVolume {
                volume_id: VolumeId::new("vol-bad-mix").unwrap(),
                source_generation: ResourceVersion::new(1).unwrap(),
                backend_class: "local".to_string(),
                size_bytes: 4096,
                image_type: Some("raw".to_string()),
                migratable: Some(true),
                nfs_mount_path: Some("/mnt/chv-shared".to_string()),
                nfs_fsid: None,
                owner_id: "u-operator".to_string(),
                volume_kind: "data".to_string(),
            },
            None,
        ),
        (
            "local carrying stale fsid",
            MutationCommand::CreateVolume {
                volume_id: VolumeId::new("vol-bad-fsid").unwrap(),
                source_generation: ResourceVersion::new(1).unwrap(),
                backend_class: "local".to_string(),
                size_bytes: 4096,
                image_type: Some("raw".to_string()),
                migratable: Some(true),
                nfs_mount_path: None,
                nfs_fsid: Some("0x1".to_string()),
                owner_id: "u-operator".to_string(),
                volume_kind: "data".to_string(),
            },
            None,
        ),
        (
            "zero size",
            MutationCommand::CreateVolume {
                volume_id: VolumeId::new("vol-bad-size").unwrap(),
                source_generation: ResourceVersion::new(1).unwrap(),
                backend_class: "local".to_string(),
                size_bytes: 0,
                image_type: Some("raw".to_string()),
                migratable: Some(true),
                nfs_mount_path: None,
                nfs_fsid: None,
                owner_id: "u-operator".to_string(),
                volume_kind: "data".to_string(),
            },
            None,
        ),
        (
            "oversized",
            MutationCommand::CreateVolume {
                volume_id: VolumeId::new("vol-bad-big").unwrap(),
                source_generation: ResourceVersion::new(1).unwrap(),
                backend_class: "local".to_string(),
                size_bytes: chv_hypervisor_api::resources::MAX_VOLUME_BYTES as u64 + 1,
                image_type: Some("raw".to_string()),
                migratable: Some(true),
                nfs_mount_path: None,
                nfs_fsid: None,
                owner_id: "u-operator".to_string(),
                volume_kind: "data".to_string(),
            },
            None,
        ),
        (
            "declared qcow2",
            MutationCommand::CreateVolume {
                volume_id: VolumeId::new("vol-bad-qcow2").unwrap(),
                source_generation: ResourceVersion::new(1).unwrap(),
                backend_class: "local".to_string(),
                size_bytes: 4096,
                image_type: Some("qcow2".to_string()),
                migratable: None,
                nfs_mount_path: None,
                nfs_fsid: None,
                owner_id: "u-operator".to_string(),
                volume_kind: "data".to_string(),
            },
            None,
        ),
        (
            "unknown image type",
            MutationCommand::CreateVolume {
                volume_id: VolumeId::new("vol-bad-image").unwrap(),
                source_generation: ResourceVersion::new(1).unwrap(),
                backend_class: "local".to_string(),
                size_bytes: 4096,
                image_type: Some("vmdk".to_string()),
                migratable: None,
                nfs_mount_path: None,
                nfs_fsid: None,
                owner_id: "u-operator".to_string(),
                volume_kind: "data".to_string(),
            },
            None,
        ),
    ];
    for (label, command, expected) in cases {
        let volume_id = match &command {
            MutationCommand::CreateVolume { volume_id, .. } => volume_id.as_str().to_string(),
            _ => unreachable!("test only constructs CreateVolume"),
        };
        let result = execute_create(&h, &volume_id, command).await;
        let expected = expected.unwrap_or(RuntimeFailure::InvalidRequest);
        assert!(
            matches!(result, Err(ref failure) if std::mem::discriminant(failure) == std::mem::discriminant(&expected)),
            "{label} must be refused as {expected:?}, got {result:?}"
        );
    }
    assert!(
        h.controller.provision_calls.lock().unwrap().is_empty(),
        "no invalid create may reach the storage seam"
    );

    // Zero source generation is rejected at canonical-envelope decode.
    let mut zero_generation = envelope(create_volume_command("vol-zero-gen"));
    zero_generation["command"]["source_generation"] = serde_json::json!(0);
    let result = h
        .runtime
        .execute(volume_entry(
            OperationKind::CreateVolume,
            "vol-zero-gen",
            "op-create-zero-gen",
            zero_generation,
        ))
        .await;
    assert!(matches!(result, Err(RuntimeFailure::InvalidRequest)));
    assert!(
        h.controller.provision_calls.lock().unwrap().is_empty(),
        "a malformed journal cannot reach storage"
    );
}

#[tokio::test]
async fn create_volume_maps_storage_failure_without_projection() {
    let h = harness(None);
    *h.controller.fail_next.lock().unwrap() = Some("provision:1".to_string());
    let volume_id = "vol-create-fail";
    let result = execute_create(&h, volume_id, create_volume_command(volume_id)).await;
    assert!(
        matches!(result, Err(RuntimeFailure::Internal)),
        "injected provisioning failure must surface as Internal, got {result:?}"
    );
    assert!(
        calls(&h.controller).is_empty(),
        "the failed provision records no successful side effect or fallback"
    );
    assert!(h.controller.provision_calls.lock().unwrap().is_empty());
}

fn delete_volume_command(volume_id: &str) -> MutationCommand {
    MutationCommand::DeleteVolume {
        volume_id: VolumeId::new(volume_id).expect("volume id"),
        source_generation: ResourceVersion::new(3).expect("version"),
        expected_generation: ResourceVersion::new(3).expect("version"),
        backend_class: "local".to_string(),
        nfs_mount_path: None,
        nfs_fsid: None,
        image_type: None,
        migratable: None,
        owner_id: "u-operator".to_string(),
        volume_kind: "data".to_string(),
        create_reclaim_operation_id: None,
        create_reclaim_vm_id: None,
    }
}

async fn execute_delete(
    h: &Harness,
    volume_id: &str,
    command: MutationCommand,
) -> Result<Option<serde_json::Value>, RuntimeFailure> {
    h.runtime
        .execute(volume_entry(
            OperationKind::DeleteVolume,
            volume_id,
            "op-delete-1080",
            envelope(command),
        ))
        .await
}

#[tokio::test]
async fn delete_volume_local_executes_through_the_resource_controller() {
    let h = harness(None);
    let volume_id = "vol-delete-local";
    let result = execute_delete(&h, volume_id, delete_volume_command(volume_id)).await;
    assert!(
        result.is_ok(),
        "detached data volume delete must succeed: {result:?}"
    );
    let destroy_calls = h.controller.destroy_calls.lock().unwrap().clone();
    assert_eq!(destroy_calls.len(), 1);
    assert_eq!(destroy_calls[0].0, volume_id);
    assert_eq!(destroy_calls[0].1, "local");
    assert_eq!(destroy_calls[0].2, "vol-delete-local.img");
    assert!(destroy_calls[0].3.is_empty());
    assert_eq!(
        calls(&h.controller),
        vec![format!("destroy:{volume_id}")],
        "no other storage side effect may run"
    );
}

#[tokio::test]
async fn delete_volume_lvm_shapes_dm_locator_and_normalizes_image_type() {
    let h = harness_with_lvm("vg-custom");
    let volume_id = "vol-delete-lvm";
    let mut command = delete_volume_command(volume_id);
    if let MutationCommand::DeleteVolume {
        backend_class,
        image_type,
        ..
    } = &mut command
    {
        *backend_class = "lvm".to_string();
        *image_type = Some("QCOW2".to_string());
    }
    let result = execute_delete(&h, volume_id, command).await;
    assert!(
        result.is_ok(),
        "detached LVM volume delete must succeed: {result:?}"
    );
    let destroy_calls = h.controller.destroy_calls.lock().unwrap().clone();
    assert_eq!(destroy_calls.len(), 1);
    assert_eq!(destroy_calls[0].1, "lvm");
    assert_eq!(destroy_calls[0].2, "/dev/mapper/vg-custom-vol-delete-lvm");
    assert_eq!(
        destroy_calls[0].3.get("image_type").map(String::as_str),
        Some("qcow2"),
        "declared image_type must be normalized through the shared producer"
    );
}

#[tokio::test]
async fn delete_volume_nfs_shapes_locator_and_export_options() {
    let h = harness(None);
    let volume_id = "vol-delete-nfs";
    let command = MutationCommand::DeleteVolume {
        volume_id: VolumeId::new(volume_id).expect("volume id"),
        source_generation: ResourceVersion::new(3).expect("version"),
        expected_generation: ResourceVersion::new(3).expect("version"),
        backend_class: "nfs".to_string(),
        nfs_mount_path: Some("/mnt/chv-shared".to_string()),
        nfs_fsid: Some("0x5f3a1c2b0000000a".to_string()),
        image_type: Some("raw".to_string()),
        migratable: Some(true),
        owner_id: "u-operator".to_string(),
        volume_kind: "data".to_string(),
        create_reclaim_operation_id: None,
        create_reclaim_vm_id: None,
    };
    let result = execute_delete(&h, volume_id, command).await;
    assert!(
        result.is_ok(),
        "detached NFS volume delete must succeed: {result:?}"
    );
    let destroy_calls = h.controller.destroy_calls.lock().unwrap().clone();
    assert_eq!(destroy_calls.len(), 1);
    assert_eq!(destroy_calls[0].1, "nfs");
    assert_eq!(destroy_calls[0].2, "/mnt/chv-shared/vol-delete-nfs.img");
    assert_eq!(destroy_calls[0].3.len(), 4);
    assert_eq!(
        destroy_calls[0].3.get("nfs_mount_path").map(String::as_str),
        Some("/mnt/chv-shared")
    );
    assert_eq!(
        destroy_calls[0].3.get("nfs_fsid").map(String::as_str),
        Some("0x5f3a1c2b0000000a")
    );
    assert_eq!(
        destroy_calls[0].3.get("image_type").map(String::as_str),
        Some("raw")
    );
    assert_eq!(
        destroy_calls[0].3.get("migratable").map(String::as_str),
        Some("true")
    );
}

#[tokio::test]
async fn delete_volume_refuses_any_attachment_not_only_running() {
    let h = harness_with(|rt| {
        rt.with_volume_in_use(Arc::new(StaticAnyAttachment("vm-stopped".to_string())))
    });
    let result = execute_delete(
        &h,
        "vol-attached-stopped",
        delete_volume_command("vol-attached-stopped"),
    )
    .await;
    assert!(
        matches!(result, Err(RuntimeFailure::VolumeInUse)),
        "any durable attachment must refuse delete with VolumeInUse, got {result:?}"
    );
    assert!(
        h.controller.destroy_calls.lock().unwrap().is_empty(),
        "refused delete must never reach the storage seam"
    );
    assert!(calls(&h.controller).is_empty());
}

#[tokio::test]
async fn delete_volume_default_oracles_refuse_fail_closed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let controller = Arc::new(MockHostResourceController::new());
    let runtime = Arc::new(CloudHypervisorCoreRuntime::new(
        Arc::new(MockCloudHypervisorAdapter::default()),
        controller.clone(),
        dir.path().join("runtime"),
    ));
    let command = delete_volume_command("vol-default-refuse");
    let result = runtime
        .execute(volume_entry(
            OperationKind::DeleteVolume,
            "vol-default-refuse",
            "op-delete-default",
            envelope(command.clone()),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::VolumeGenerationMismatch)),
        "a runtime without a wired generation oracle must fail closed before side effects, got {result:?}"
    );
    assert!(controller.destroy_calls.lock().unwrap().is_empty());

    // With only a matching generation oracle, the default fail-closed
    // attachment oracle still refuses before the storage seam.
    let dir = tempfile::tempdir().expect("tempdir");
    let controller = Arc::new(MockHostResourceController::new());
    let runtime = Arc::new(
        CloudHypervisorCoreRuntime::new(
            Arc::new(MockCloudHypervisorAdapter::default()),
            controller.clone(),
            dir.path().join("runtime"),
        )
        .with_volume_generation(Arc::new(StaticVolumeGeneration(Some(3)))),
    );
    let result = runtime
        .execute(volume_entry(
            OperationKind::DeleteVolume,
            "vol-default-refuse",
            "op-delete-default-in-use",
            envelope(command),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::VolumeInUse)),
        "a runtime without a wired in-use oracle must fail closed, got {result:?}"
    );
    assert!(controller.destroy_calls.lock().unwrap().is_empty());
    assert!(calls(&controller).is_empty());
}

#[tokio::test]
async fn delete_volume_expected_generation_mismatch_fails_closed_before_side_effects() {
    let h = harness_with(|rt| rt.with_volume_generation(Arc::new(StaticVolumeGeneration(Some(4)))));
    let volume_id = "vol-gen-mismatch";
    // Even an unattached session that a successful delete would close must
    // survive untouched: the equality gate precedes every side effect.
    h.controller
        .add_volume_session(volume_id, "", "handle-open");
    let result = execute_delete(&h, volume_id, delete_volume_command(volume_id)).await;
    assert!(
        matches!(result, Err(RuntimeFailure::VolumeGenerationMismatch)),
        "a mismatched expected_generation must fail closed, got {result:?}"
    );
    assert!(
        calls(&h.controller).is_empty(),
        "no close/lease/destroy side effect may run before the generation gate"
    );
    assert!(
        h.controller.destroy_calls.lock().unwrap().is_empty(),
        "destroy must never be reached on a generation mismatch"
    );
}

#[tokio::test]
async fn delete_volume_zero_expected_generation_fails_invalid_request() {
    let h = harness(None);
    let volume_id = "vol-gen-zero";
    let command = delete_volume_command(volume_id);
    let mut request = envelope(command);
    request["command"]["expected_generation"] = serde_json::json!(0);
    let result = h
        .runtime
        .execute(volume_entry(
            OperationKind::DeleteVolume,
            volume_id,
            "op-delete-1080",
            request,
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::InvalidRequest)),
        "zero expected_generation must be InvalidRequest, got {result:?}"
    );
    assert!(calls(&h.controller).is_empty());
    assert!(h.controller.destroy_calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn delete_volume_unobserved_generation_fails_closed_before_side_effects() {
    let h = harness_with(|rt| rt.with_volume_generation(Arc::new(StaticVolumeGeneration(None))));
    let volume_id = "vol-gen-unobserved";
    let result = execute_delete(&h, volume_id, delete_volume_command(volume_id)).await;
    assert!(
        matches!(result, Err(RuntimeFailure::VolumeGenerationMismatch)),
        "an unobserved volume generation must fail closed, got {result:?}"
    );
    assert!(calls(&h.controller).is_empty());
    assert!(h.controller.destroy_calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn delete_volume_zero_observed_generation_is_not_authoritative() {
    let h = harness_with(|rt| rt.with_volume_generation(Arc::new(StaticVolumeGeneration(Some(0)))));
    let volume_id = "vol-gen-zero-observed";
    let result = execute_delete(&h, volume_id, delete_volume_command(volume_id)).await;
    assert!(
        matches!(result, Err(RuntimeFailure::VolumeGenerationMismatch)),
        "a zero observation must fail closed, got {result:?}"
    );
    assert!(calls(&h.controller).is_empty());
}

#[tokio::test]
async fn delete_volume_refuses_in_memory_side_effect_attachment() {
    let h = harness(None);
    let vm_id = "vm-delete-owned";
    let command = MutationCommand::CreateVm {
        definition: definition(vm_id, 1, 0),
    };
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-delete-owned",
            envelope(command),
        ))
        .await
        .expect("create must succeed");
    let result = execute_delete(&h, "vol-0", delete_volume_command("vol-0")).await;
    assert!(
        matches!(result, Err(RuntimeFailure::VolumeInUse)),
        "an in-memory VM side-effect entry must refuse delete, got {result:?}"
    );
    assert!(h.controller.destroy_calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn delete_volume_maps_a_surviving_stord_session_to_volume_in_use() {
    let h = harness(None);
    h.controller
        .add_volume_session("vol-session", "vm-live", "handle-live");
    let result = execute_delete(&h, "vol-session", delete_volume_command("vol-session")).await;
    assert!(
        matches!(result, Err(RuntimeFailure::VolumeInUse)),
        "stord's surviving-session refusal must map to VolumeInUse, got {result:?}"
    );
}

#[tokio::test]
async fn delete_volume_refuses_mismatched_subject_and_provenance() {
    let h = harness(None);
    // The journal subject must match the command's target volume.
    let command = delete_volume_command("vol-command-target");
    let result = h
        .runtime
        .execute(volume_entry(
            OperationKind::DeleteVolume,
            "vol-journal-subject",
            "op-delete-mismatch",
            envelope(command),
        ))
        .await;
    assert!(matches!(result, Err(RuntimeFailure::InvalidRequest)));

    let cases: Vec<(&str, MutationCommand)> = vec![
        (
            "non-data volume kind",
            MutationCommand::DeleteVolume {
                volume_id: VolumeId::new("vol-bad-kind").unwrap(),
                source_generation: ResourceVersion::new(3).unwrap(),
                expected_generation: ResourceVersion::new(3).expect("version"),
                backend_class: "local".to_string(),
                nfs_mount_path: None,
                nfs_fsid: None,
                image_type: None,
                migratable: None,
                owner_id: "u-operator".to_string(),
                volume_kind: "root".to_string(),
                create_reclaim_operation_id: None,
                create_reclaim_vm_id: None,
            },
        ),
        (
            "empty owner",
            MutationCommand::DeleteVolume {
                volume_id: VolumeId::new("vol-bad-owner").unwrap(),
                source_generation: ResourceVersion::new(3).unwrap(),
                expected_generation: ResourceVersion::new(3).expect("version"),
                backend_class: "local".to_string(),
                nfs_mount_path: None,
                nfs_fsid: None,
                image_type: None,
                migratable: None,
                owner_id: String::new(),
                volume_kind: "data".to_string(),
                create_reclaim_operation_id: None,
                create_reclaim_vm_id: None,
            },
        ),
        (
            "path-like owner",
            MutationCommand::DeleteVolume {
                volume_id: VolumeId::new("vol-bad-owner2").unwrap(),
                source_generation: ResourceVersion::new(3).unwrap(),
                expected_generation: ResourceVersion::new(3).expect("version"),
                backend_class: "local".to_string(),
                nfs_mount_path: None,
                nfs_fsid: None,
                image_type: None,
                migratable: None,
                owner_id: "../operator".to_string(),
                volume_kind: "data".to_string(),
                create_reclaim_operation_id: None,
                create_reclaim_vm_id: None,
            },
        ),
        (
            "unknown backend class",
            MutationCommand::DeleteVolume {
                volume_id: VolumeId::new("vol-bad-class").unwrap(),
                source_generation: ResourceVersion::new(3).unwrap(),
                expected_generation: ResourceVersion::new(3).expect("version"),
                backend_class: "bogus".to_string(),
                nfs_mount_path: None,
                nfs_fsid: None,
                image_type: None,
                migratable: None,
                owner_id: "u-operator".to_string(),
                volume_kind: "data".to_string(),
                create_reclaim_operation_id: None,
                create_reclaim_vm_id: None,
            },
        ),
        (
            "non-NFS carrying NFS fields",
            MutationCommand::DeleteVolume {
                volume_id: VolumeId::new("vol-bad-mix").unwrap(),
                source_generation: ResourceVersion::new(3).unwrap(),
                expected_generation: ResourceVersion::new(3).expect("version"),
                backend_class: "local".to_string(),
                nfs_mount_path: Some("/mnt/chv-shared".to_string()),
                nfs_fsid: None,
                image_type: None,
                migratable: None,
                owner_id: "u-operator".to_string(),
                volume_kind: "data".to_string(),
                create_reclaim_operation_id: None,
                create_reclaim_vm_id: None,
            },
        ),
        (
            "NFS missing fsid",
            MutationCommand::DeleteVolume {
                volume_id: VolumeId::new("vol-bad-nfs").unwrap(),
                source_generation: ResourceVersion::new(3).unwrap(),
                expected_generation: ResourceVersion::new(3).expect("version"),
                backend_class: "nfs".to_string(),
                nfs_mount_path: Some("/mnt/chv-shared".to_string()),
                nfs_fsid: None,
                image_type: Some("raw".to_string()),
                migratable: Some(false),
                owner_id: "u-operator".to_string(),
                volume_kind: "data".to_string(),
                create_reclaim_operation_id: None,
                create_reclaim_vm_id: None,
            },
        ),
        (
            "NFS relative mount path",
            MutationCommand::DeleteVolume {
                volume_id: VolumeId::new("vol-bad-nfs-rel").unwrap(),
                source_generation: ResourceVersion::new(3).unwrap(),
                expected_generation: ResourceVersion::new(3).expect("version"),
                backend_class: "nfs".to_string(),
                nfs_mount_path: Some("relative/path".to_string()),
                nfs_fsid: Some("fsid".to_string()),
                image_type: Some("raw".to_string()),
                migratable: Some(false),
                owner_id: "u-operator".to_string(),
                volume_kind: "data".to_string(),
                create_reclaim_operation_id: None,
                create_reclaim_vm_id: None,
            },
        ),
        (
            "non-NFS invalid image type",
            MutationCommand::DeleteVolume {
                volume_id: VolumeId::new("vol-bad-image").unwrap(),
                source_generation: ResourceVersion::new(3).unwrap(),
                expected_generation: ResourceVersion::new(3).expect("version"),
                backend_class: "local".to_string(),
                nfs_mount_path: None,
                nfs_fsid: None,
                image_type: Some("vmdk".to_string()),
                migratable: None,
                owner_id: "u-operator".to_string(),
                volume_kind: "data".to_string(),
                create_reclaim_operation_id: None,
                create_reclaim_vm_id: None,
            },
        ),
    ];
    for (label, command) in cases {
        let volume_id = match &command {
            MutationCommand::DeleteVolume { volume_id, .. } => volume_id.as_str().to_string(),
            _ => unreachable!("test only constructs DeleteVolume"),
        };
        let result = execute_delete(&h, &volume_id, command).await;
        assert!(
            matches!(result, Err(RuntimeFailure::InvalidRequest)),
            "{label} must be refused as InvalidRequest, got {result:?}"
        );
    }
    assert!(
        h.controller.destroy_calls.lock().unwrap().is_empty(),
        "no invalid delete may reach the storage seam"
    );
}

fn delete_snapshot_command(volume_id: &str, snapshot_name: &str) -> MutationCommand {
    MutationCommand::DeleteVolumeSnapshot {
        volume_id: VolumeId::new(volume_id).expect("volume id"),
        snapshot_name: snapshot_name.to_string(),
        // G is the Core dispatch/journal generation. E is the caller-observed
        // destructive precondition. They are deliberately different here.
        source_generation: ResourceVersion::new(7).expect("dispatch generation"),
        expected_generation: ResourceVersion::new(3).expect("observed generation"),
        backend_class: "local".to_string(),
        volume_spec_json: br#"{}"#.to_vec(),
        owner_id: "u-operator".to_string(),
        volume_kind: "data".to_string(),
    }
}

fn snapshot_delete_metadata(legacy_generation: u64) -> Option<OperationRequestMetadata> {
    Some(OperationRequestMetadata {
        requested_by: "u-operator".to_string(),
        external_operation_id: "op-delete-snapshot-runtime".to_string(),
        request_unix_ms: 1,
        legacy_generation: Some(legacy_generation),
    })
}

async fn execute_delete_snapshot_with_metadata(
    h: &Harness,
    volume_id: &str,
    request: serde_json::Value,
    metadata: Option<OperationRequestMetadata>,
) -> Result<Option<serde_json::Value>, RuntimeFailure> {
    let mut entry = volume_entry(
        OperationKind::DeleteVolumeSnapshot,
        volume_id,
        "op-delete-snapshot-runtime",
        request,
    );
    entry.request_metadata = metadata;
    h.runtime.execute(entry).await
}

/// The runtime must compare the node-observed generation with E while G stays
/// bound to the journal metadata. Substituting one for the other would refuse
/// every auto-generation Core dispatch or destroy the wrong observation fence.
#[tokio::test]
async fn delete_volume_snapshot_executes_with_distinct_dispatch_and_observed_generations() {
    let h = harness(None);
    let volume_id = "vol-delete-snapshot-local";
    let result = execute_delete_snapshot_with_metadata(
        &h,
        volume_id,
        envelope(delete_snapshot_command(volume_id, "snap-1")),
        snapshot_delete_metadata(7),
    )
    .await;
    assert!(
        result.is_ok(),
        "detached, generation-clean snapshot delete must succeed: {result:?}"
    );
    assert_eq!(
        h.controller
            .delete_snapshot_calls
            .lock()
            .unwrap()
            .as_slice(),
        [(volume_id.to_string(), "snap-1".to_string())]
    );
    assert_eq!(
        calls(&h.controller),
        vec![format!("delete_snapshot:{volume_id}:snap-1")],
        "the only storage side effect is the named snapshot delete"
    );
}

#[tokio::test]
async fn delete_volume_snapshot_refuses_generation_and_journal_mismatches_before_side_effects() {
    for (label, observed, metadata) in [
        (
            "observed generation mismatch",
            Some(4),
            snapshot_delete_metadata(7),
        ),
        ("unobserved generation", None, snapshot_delete_metadata(7)),
        ("zero observation", Some(0), snapshot_delete_metadata(7)),
        ("missing dispatch metadata", Some(3), None),
        (
            "dispatch metadata names another generation",
            Some(3),
            snapshot_delete_metadata(6),
        ),
    ] {
        let h = harness_with(|rt| {
            rt.with_volume_generation(Arc::new(StaticVolumeGeneration(observed)))
        });
        let result = execute_delete_snapshot_with_metadata(
            &h,
            "vol-delete-snapshot-generation",
            envelope(delete_snapshot_command(
                "vol-delete-snapshot-generation",
                "snap-1",
            )),
            metadata,
        )
        .await;
        let expected = if label == "observed generation mismatch"
            || label == "unobserved generation"
            || label == "zero observation"
        {
            matches!(result, Err(RuntimeFailure::VolumeGenerationMismatch))
        } else {
            matches!(result, Err(RuntimeFailure::InvalidRequest))
        };
        assert!(expected, "{label}: unexpected result {result:?}");
        assert!(
            h.controller
                .delete_snapshot_calls
                .lock()
                .unwrap()
                .is_empty(),
            "{label}: no snapshot side effect may run"
        );
        assert!(calls(&h.controller).is_empty(), "{label}: {result:?}");
    }
}

#[tokio::test]
async fn delete_volume_snapshot_refuses_any_attachment_and_in_memory_ownership() {
    let h = harness_with(|rt| {
        rt.with_volume_in_use(Arc::new(StaticAnyAttachment("vm-stopped".to_string())))
    });
    let result = execute_delete_snapshot_with_metadata(
        &h,
        "vol-delete-snapshot-attached",
        envelope(delete_snapshot_command(
            "vol-delete-snapshot-attached",
            "snap-1",
        )),
        snapshot_delete_metadata(7),
    )
    .await;
    assert!(
        matches!(result, Err(RuntimeFailure::VolumeInUse)),
        "a stopped-VM attachment must refuse snapshot deletion: {result:?}"
    );
    assert!(h
        .controller
        .delete_snapshot_calls
        .lock()
        .unwrap()
        .is_empty());

    let h = harness(None);
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            "vm-snapshot-owner",
            "op-create-snapshot-owner",
            envelope(MutationCommand::CreateVm {
                definition: definition("vm-snapshot-owner", 1, 0),
            }),
        ))
        .await
        .expect("create must succeed");
    let result = execute_delete_snapshot_with_metadata(
        &h,
        "vol-0",
        envelope(delete_snapshot_command("vol-0", "snap-1")),
        snapshot_delete_metadata(7),
    )
    .await;
    assert!(
        matches!(result, Err(RuntimeFailure::VolumeInUse)),
        "in-memory VM ownership must refuse snapshot deletion: {result:?}"
    );
    assert!(h
        .controller
        .delete_snapshot_calls
        .lock()
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn delete_volume_snapshot_refuses_invalid_subject_and_provenance() {
    let h = harness(None);
    let result = h
        .runtime
        .execute({
            let mut entry = volume_entry(
                OperationKind::DeleteVolumeSnapshot,
                "vol-journal-subject",
                "op-delete-snapshot-runtime",
                envelope(delete_snapshot_command("vol-command-target", "snap-1")),
            );
            entry.request_metadata = snapshot_delete_metadata(7);
            entry
        })
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::InvalidRequest)),
        "journal subject and command volume must match: {result:?}"
    );

    let mut invalid_commands = Vec::new();
    let mut command = delete_snapshot_command("vol-bad-owner", "snap-1");
    if let MutationCommand::DeleteVolumeSnapshot { owner_id, .. } = &mut command {
        *owner_id = String::new();
    }
    invalid_commands.push(("empty owner", command));

    let mut command = delete_snapshot_command("vol-bad-kind", "snap-1");
    if let MutationCommand::DeleteVolumeSnapshot { volume_kind, .. } = &mut command {
        *volume_kind = "root".to_string();
    }
    invalid_commands.push(("non-data volume kind", command));

    let mut command = delete_snapshot_command("vol-bad-backend", "snap-1");
    if let MutationCommand::DeleteVolumeSnapshot { backend_class, .. } = &mut command {
        *backend_class = "nfs".to_string();
    }
    invalid_commands.push(("unsupported backend", command));

    let mut command = delete_snapshot_command("vol-bad-spec", "snap-1");
    if let MutationCommand::DeleteVolumeSnapshot {
        volume_spec_json, ..
    } = &mut command
    {
        *volume_spec_json = br#"{"nfs":{"mount_path":"/mnt/shared"}}"#.to_vec();
    }
    invalid_commands.push(("NFS provenance", command));

    invalid_commands.push((
        "unsafe snapshot name",
        delete_snapshot_command("vol-bad-snapshot", "../snap-1"),
    ));

    for (label, command) in invalid_commands {
        let volume_id = match &command {
            MutationCommand::DeleteVolumeSnapshot { volume_id, .. } => {
                volume_id.as_str().to_string()
            }
            _ => unreachable!("test only constructs DeleteVolumeSnapshot"),
        };
        let result = execute_delete_snapshot_with_metadata(
            &h,
            &volume_id,
            envelope(command),
            snapshot_delete_metadata(7),
        )
        .await;
        assert!(
            matches!(result, Err(RuntimeFailure::InvalidRequest)),
            "{label}: unexpected result {result:?}"
        );
    }

    // Zero generations cannot be constructed as ResourceVersion values, so
    // mutate the canonical envelope exactly as a corrupted journal would.
    for field in ["source_generation", "expected_generation"] {
        let mut request = envelope(delete_snapshot_command("vol-zero-generation", "snap-1"));
        request["command"][field] = serde_json::json!(0);
        let result = execute_delete_snapshot_with_metadata(
            &h,
            "vol-zero-generation",
            request,
            snapshot_delete_metadata(7),
        )
        .await;
        assert!(
            matches!(result, Err(RuntimeFailure::InvalidRequest)),
            "{field}=0: unexpected result {result:?}"
        );
    }

    assert!(
        h.controller
            .delete_snapshot_calls
            .lock()
            .unwrap()
            .is_empty(),
        "no invalid snapshot delete may reach the storage seam"
    );
    assert!(calls(&h.controller).is_empty());
}

fn restore_volume_command(volume_id: &str, snapshot_name: &str) -> MutationCommand {
    MutationCommand::RestoreVolume {
        volume_id: VolumeId::new(volume_id).expect("volume id"),
        snapshot_name: snapshot_name.to_string(),
        // G is the Core dispatch/journal generation; E is the caller-observed
        // generation compared against this node's authority.
        source_generation: ResourceVersion::new(7).expect("dispatch generation"),
        expected_generation: ResourceVersion::new(3).expect("observed generation"),
        backend_class: "local".to_string(),
        volume_spec_json: br#"{"image_type":"raw","migratable":true}"#.to_vec(),
        owner_id: "u-operator".to_string(),
        volume_kind: "data".to_string(),
    }
}

fn restore_metadata(legacy_generation: u64) -> Option<OperationRequestMetadata> {
    Some(OperationRequestMetadata {
        requested_by: "u-operator".to_string(),
        external_operation_id: "op-restore-runtime".to_string(),
        request_unix_ms: 1,
        legacy_generation: Some(legacy_generation),
    })
}

async fn execute_restore_with_metadata(
    h: &Harness,
    volume_id: &str,
    request: serde_json::Value,
    metadata: Option<OperationRequestMetadata>,
) -> Result<Option<serde_json::Value>, RuntimeFailure> {
    let mut entry = volume_entry(
        OperationKind::RestoreVolume,
        volume_id,
        "op-restore-runtime",
        request,
    );
    entry.request_metadata = metadata;
    h.runtime.execute(entry).await
}

#[tokio::test]
async fn restore_volume_executes_with_distinct_dispatch_and_observed_generations() {
    let h = harness(None);
    let volume_id = "vol-restore-local";
    let result = execute_restore_with_metadata(
        &h,
        volume_id,
        envelope(restore_volume_command(volume_id, "snap-1")),
        restore_metadata(7),
    )
    .await;
    assert!(
        result.is_ok(),
        "detached, generation-clean volume restore must succeed: {result:?}"
    );
    assert_eq!(result.unwrap(), None, "no VM desired state is projected");
    assert_eq!(
        h.controller
            .restore_snapshot_calls
            .lock()
            .unwrap()
            .as_slice(),
        [(volume_id.to_string(), "snap-1".to_string())]
    );
    assert_eq!(
        h.controller
            .restore_snapshot_fences
            .lock()
            .unwrap()
            .as_slice(),
        [(
            volume_id.to_string(),
            "snap-1".to_string(),
            Some("op-restore-runtime".to_string()),
            Some(3),
        )],
        "runtime must forward the operation id and caller-observed generation fence"
    );
    assert_eq!(
        calls(&h.controller),
        vec![format!("restore_snapshot:{volume_id}:snap-1")],
        "the only storage side effect is the named snapshot restore"
    );
}

#[tokio::test]
async fn restore_volume_refuses_generation_and_journal_mismatches_before_side_effects() {
    for (label, observed, metadata) in [
        ("observed generation mismatch", Some(4), restore_metadata(7)),
        ("unobserved generation", None, restore_metadata(7)),
        ("zero observation", Some(0), restore_metadata(7)),
        ("missing dispatch metadata", Some(3), None),
        (
            "dispatch metadata names another generation",
            Some(3),
            restore_metadata(6),
        ),
    ] {
        let h = harness_with(|rt| {
            rt.with_volume_generation(Arc::new(StaticVolumeGeneration(observed)))
        });
        let result = execute_restore_with_metadata(
            &h,
            "vol-restore-generation",
            envelope(restore_volume_command("vol-restore-generation", "snap-1")),
            metadata,
        )
        .await;
        let expected = if matches!(observed, Some(4) | Some(0) | None) {
            matches!(result, Err(RuntimeFailure::VolumeGenerationMismatch))
        } else {
            matches!(result, Err(RuntimeFailure::InvalidRequest))
        };
        assert!(expected, "{label}: unexpected result {result:?}");
        assert!(
            h.controller
                .restore_snapshot_calls
                .lock()
                .unwrap()
                .is_empty(),
            "{label}: no restore side effect may run"
        );
        assert!(calls(&h.controller).is_empty(), "{label}: {result:?}");
    }
}

#[tokio::test]
async fn restore_volume_refuses_any_attachment_in_memory_ownership_and_live_session() {
    let h = harness_with(|rt| {
        rt.with_volume_in_use(Arc::new(StaticAnyAttachment("vm-stopped".to_string())))
    });
    let result = execute_restore_with_metadata(
        &h,
        "vol-restore-attached",
        envelope(restore_volume_command("vol-restore-attached", "snap-1")),
        restore_metadata(7),
    )
    .await;
    assert!(
        matches!(result, Err(RuntimeFailure::VolumeInUse)),
        "a stopped-VM attachment must refuse restore: {result:?}"
    );
    assert!(h
        .controller
        .restore_snapshot_calls
        .lock()
        .unwrap()
        .is_empty());

    let h = harness(None);
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            "vm-restore-owner",
            "op-create-restore-owner",
            envelope(MutationCommand::CreateVm {
                definition: definition("vm-restore-owner", 1, 0),
            }),
        ))
        .await
        .expect("create must succeed");
    let result = execute_restore_with_metadata(
        &h,
        "vol-0",
        envelope(restore_volume_command("vol-0", "snap-1")),
        restore_metadata(7),
    )
    .await;
    assert!(
        matches!(result, Err(RuntimeFailure::VolumeInUse)),
        "in-memory VM ownership must refuse restore: {result:?}"
    );
    assert!(h
        .controller
        .restore_snapshot_calls
        .lock()
        .unwrap()
        .is_empty());

    let h = harness(None);
    h.controller
        .add_volume_session("vol-restore-session", "vm-live", "handle-live");
    let result = execute_restore_with_metadata(
        &h,
        "vol-restore-session",
        envelope(restore_volume_command("vol-restore-session", "snap-1")),
        restore_metadata(7),
    )
    .await;
    assert!(
        matches!(result, Err(RuntimeFailure::VolumeInUse)),
        "stord's surviving-session refusal must map to VolumeInUse: {result:?}"
    );
    assert_eq!(
        h.controller
            .restore_snapshot_calls
            .lock()
            .unwrap()
            .as_slice(),
        [("vol-restore-session".to_string(), "snap-1".to_string())]
    );
}

#[tokio::test]
async fn restore_volume_refuses_invalid_subject_provenance_and_generations() {
    let h = harness(None);
    let mut entry = volume_entry(
        OperationKind::RestoreVolume,
        "vol-journal-subject",
        "op-restore-runtime",
        envelope(restore_volume_command("vol-command-target", "snap-1")),
    );
    entry.request_metadata = restore_metadata(7);
    let result = h.runtime.execute(entry).await;
    assert!(
        matches!(result, Err(RuntimeFailure::InvalidRequest)),
        "journal subject and command volume must match: {result:?}"
    );

    let mut invalid_commands = Vec::new();
    let mut command = restore_volume_command("vol-bad-owner", "snap-1");
    if let MutationCommand::RestoreVolume { owner_id, .. } = &mut command {
        *owner_id = String::new();
    }
    invalid_commands.push(("empty owner", command));

    let mut command = restore_volume_command("vol-bad-owner-path", "snap-1");
    if let MutationCommand::RestoreVolume { owner_id, .. } = &mut command {
        *owner_id = "../operator".to_string();
    }
    invalid_commands.push(("path-like owner", command));

    let mut command = restore_volume_command("vol-bad-kind", "snap-1");
    if let MutationCommand::RestoreVolume { volume_kind, .. } = &mut command {
        *volume_kind = "root".to_string();
    }
    invalid_commands.push(("non-data volume kind", command));

    let mut command = restore_volume_command("vol-bad-class", "snap-1");
    if let MutationCommand::RestoreVolume { backend_class, .. } = &mut command {
        *backend_class = "nfs".to_string();
    }
    invalid_commands.push(("unsupported backend", command));

    let mut command = restore_volume_command("vol-bad-unknown-class", "snap-1");
    if let MutationCommand::RestoreVolume { backend_class, .. } = &mut command {
        *backend_class = "bogus".to_string();
    }
    invalid_commands.push(("unknown backend", command));

    let mut command = restore_volume_command("vol-bad-spec", "snap-1");
    if let MutationCommand::RestoreVolume {
        volume_spec_json, ..
    } = &mut command
    {
        *volume_spec_json = br#"{"nfs":{"mount_path":"/mnt/shared"}}"#.to_vec();
    }
    invalid_commands.push(("NFS provenance", command));

    let mut command = restore_volume_command("vol-bad-unknown-spec", "snap-1");
    if let MutationCommand::RestoreVolume {
        volume_spec_json, ..
    } = &mut command
    {
        *volume_spec_json = br#"{"size_bytes":4096}"#.to_vec();
    }
    invalid_commands.push(("unknown spec key", command));

    let mut command = restore_volume_command("vol-bad-qcow2", "snap-1");
    if let MutationCommand::RestoreVolume {
        volume_spec_json, ..
    } = &mut command
    {
        *volume_spec_json = br#"{"image_type":"qcow2"}"#.to_vec();
    }
    invalid_commands.push(("qcow2 provenance", command));

    let mut command = restore_volume_command("vol-bad-migratable", "snap-1");
    if let MutationCommand::RestoreVolume {
        volume_spec_json, ..
    } = &mut command
    {
        *volume_spec_json = br#"{"migratable":"yes"}"#.to_vec();
    }
    invalid_commands.push(("non-bool migratable", command));

    invalid_commands.push((
        "unsafe snapshot name",
        restore_volume_command("vol-bad-snapshot", "../snap-1"),
    ));
    invalid_commands.push((
        "whitespace snapshot name",
        restore_volume_command("vol-bad-snapshot-ws", " snap-1"),
    ));
    invalid_commands.push((
        "prefixed snapshot name",
        restore_volume_command("vol-bad-snapshot-prefix", "snapshot_name=snap-1"),
    ));
    invalid_commands.push((
        "long snapshot name",
        restore_volume_command("vol-bad-snapshot-long", &"a".repeat(256)),
    ));
    invalid_commands.push((
        "non-ascii snapshot name",
        restore_volume_command("vol-bad-snapshot-unicode", "snap-é"),
    ));
    let mut unicode_owner = restore_volume_command("vol-bad-owner-unicode", "snap-1");
    if let MutationCommand::RestoreVolume { owner_id, .. } = &mut unicode_owner {
        *owner_id = "u-é".to_string();
    }
    invalid_commands.push(("non-ascii owner", unicode_owner));
    invalid_commands.push((
        "non-ascii volume id",
        restore_volume_command("vol-é", "snap-1"),
    ));
    let mut too_large_generation = restore_volume_command("vol-bad-generation", "snap-1");
    if let MutationCommand::RestoreVolume {
        expected_generation,
        ..
    } = &mut too_large_generation
    {
        *expected_generation =
            ResourceVersion::new(i64::MAX as u64 + 1).expect("non-zero generation");
    }
    invalid_commands.push((
        "expected generation exceeds signed journal bound",
        too_large_generation,
    ));

    for (label, command) in invalid_commands {
        let volume_id = match &command {
            MutationCommand::RestoreVolume { volume_id, .. } => volume_id.as_str().to_string(),
            _ => unreachable!("test only constructs RestoreVolume"),
        };
        let result =
            execute_restore_with_metadata(&h, &volume_id, envelope(command), restore_metadata(7))
                .await;
        let expected = if label == "unsupported backend" {
            RuntimeFailure::Unsupported
        } else {
            RuntimeFailure::InvalidRequest
        };
        assert!(
            matches!(result, Err(ref failure) if std::mem::discriminant(failure) == std::mem::discriminant(&expected)),
            "{label}: expected {expected:?}, got {result:?}"
        );
    }

    for field in ["source_generation", "expected_generation"] {
        let mut request = envelope(restore_volume_command("vol-zero-generation", "snap-1"));
        request["command"][field] = serde_json::json!(0);
        let result =
            execute_restore_with_metadata(&h, "vol-zero-generation", request, restore_metadata(7))
                .await;
        assert!(
            matches!(result, Err(RuntimeFailure::InvalidRequest)),
            "{field}=0: unexpected result {result:?}"
        );
    }

    assert!(
        h.controller
            .restore_snapshot_calls
            .lock()
            .unwrap()
            .is_empty(),
        "no invalid restore may reach the storage seam"
    );
    assert!(calls(&h.controller).is_empty());
}

#[tokio::test]
async fn restore_volume_maps_backend_failure_without_projection() {
    let h = harness(None);
    *h.controller.fail_next.lock().unwrap() = Some("restore_snapshot:1".to_string());
    let volume_id = "vol-restore-fail";
    let result = execute_restore_with_metadata(
        &h,
        volume_id,
        envelope(restore_volume_command(volume_id, "snap-1")),
        restore_metadata(7),
    )
    .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Internal)),
        "injected backend failure must surface as Internal, got {result:?}"
    );
    assert!(calls(&h.controller).is_empty());
}

fn resize_volume_command(volume_id: &str) -> MutationCommand {
    resize_volume_command_attached(volume_id, None)
}

fn resize_volume_command_attached(
    volume_id: &str,
    attached_vm_id: Option<&str>,
) -> MutationCommand {
    MutationCommand::ResizeVolume {
        volume_id: VolumeId::new(volume_id).expect("volume id"),
        source_generation: ResourceVersion::new(3).expect("version"),
        expected_generation: ResourceVersion::new(3).expect("version"),
        backend_class: "local".to_string(),
        size_bytes: 8192,
        current_size_bytes: 4096,
        image_type: Some("raw".to_string()),
        migratable: Some(true),
        nfs_mount_path: None,
        nfs_fsid: None,
        owner_id: "u-operator".to_string(),
        volume_kind: "data".to_string(),
        attached_vm_id: attached_vm_id.map(|vm| VmId::new(vm).expect("vm id")),
        online: false,
        attachment_id: None,
    }
}

async fn execute_resize(
    h: &Harness,
    volume_id: &str,
    command: MutationCommand,
) -> Result<Option<serde_json::Value>, RuntimeFailure> {
    h.runtime
        .execute(volume_entry(
            OperationKind::ResizeVolume,
            volume_id,
            "op-resize-16",
            envelope(command),
        ))
        .await
}

#[tokio::test]
async fn resize_volume_local_executes_without_session_or_vm_projection() {
    let h = harness(None);
    let volume_id = "vol-resize-local";
    let result = execute_resize(&h, volume_id, resize_volume_command(volume_id)).await;
    assert!(
        result.is_ok(),
        "detached local raw data volume resize must succeed: {result:?}"
    );
    assert_eq!(result.unwrap(), None, "no VM desired state is projected");
    let resize_calls = h.controller.resize_calls.lock().unwrap().clone();
    assert_eq!(resize_calls.len(), 1);
    let call = &resize_calls[0];
    assert_eq!(call.volume_id, volume_id);
    assert_eq!(call.backend_class, "local");
    assert_eq!(call.locator, format!("{volume_id}.img"));
    assert_eq!(call.expected_old_size_bytes, 4096);
    assert_eq!(call.new_size_bytes, 8192);
    assert_eq!(call.expected_generation, 3);
    assert_eq!(call.owner_id, "u-operator");
    assert_eq!(call.volume_kind, "data");
    assert_eq!(call.image_type.as_deref(), Some("raw"));
    assert_eq!(call.operation_id, "op-resize-16");
    assert_eq!(
        call.options.get("image_type").map(String::as_str),
        Some("raw")
    );
    assert_eq!(
        call.options.get("migratable").map(String::as_str),
        Some("true")
    );
    assert_eq!(call.options.len(), 2);
    assert_eq!(
        calls(&h.controller),
        vec![format!("resize:{volume_id}")],
        "standalone resize must not open a session, touch a VM, or destroy"
    );
    assert!(h.adapter.vms.lock().unwrap().is_empty());
}

#[tokio::test]
async fn resize_volume_stopped_attached_local_raw_grows_and_forwards_owner() {
    let attached = harness_with(|rt| {
        rt.with_volume_in_use(Arc::new(StaticAnyAttachment("vm-stopped".to_string())))
    });
    let volume_id = "vol-resize-attached";
    let result = execute_resize(
        &attached,
        volume_id,
        resize_volume_command_attached(volume_id, Some("vm-stopped")),
    )
    .await;
    assert!(
        result.is_ok(),
        "stopped-attached local raw resize must succeed: {result:?}"
    );
    assert_eq!(result.unwrap(), None, "no VM desired state is projected");
    let resize_calls = attached.controller.resize_calls.lock().unwrap().clone();
    assert_eq!(resize_calls.len(), 1);
    assert_eq!(
        resize_calls[0].attached_vm_id.as_deref(),
        Some("vm-stopped"),
        "stord receives the explicit attachment owner; runtime never hot-plugs"
    );
    assert_eq!(
        calls(&attached.controller),
        vec![format!("resize:{volume_id}")],
        "offline attached resize must not open a session, start/stop a VM, or hot-plug"
    );
    assert!(attached.adapter.vms.lock().unwrap().is_empty());

    let missing_owner = harness_with(|rt| {
        rt.with_volume_in_use(Arc::new(StaticAnyAttachment("vm-stopped".to_string())))
    });
    let result = execute_resize(
        &missing_owner,
        "vol-resize-attached-missing-owner",
        resize_volume_command("vol-resize-attached-missing-owner"),
    )
    .await;
    assert!(
        matches!(result, Err(RuntimeFailure::ResizeAttachmentRequired)),
        "attached volume without attached_vm_id must refuse, got {result:?}"
    );
    assert!(missing_owner
        .controller
        .resize_calls
        .lock()
        .unwrap()
        .is_empty());
    assert!(calls(&missing_owner.controller).is_empty());
}

#[tokio::test]
async fn resize_volume_refuses_mismatched_ambiguous_handles_and_vm_states() {
    use chv_agent_runtime_ch::core_runtime::ResizeAttachmentEvidence;
    let evidence_cases: Vec<(&str, ResizeAttachmentEvidence, Option<RuntimeFailure>)> = vec![
        (
            "attached owner mismatch",
            ResizeAttachmentEvidence::Attached {
                vm_id: "vm-durable".to_string(),
                desired_power_state: Some("Stopped".to_string()),
                observed_power_state: Some("Stopped".to_string()),
            },
            Some(RuntimeFailure::ResizeAttachmentMismatch),
        ),
        (
            "supplied id without attachment",
            ResizeAttachmentEvidence::Detached,
            Some(RuntimeFailure::ResizeAttachmentMismatch),
        ),
        (
            "ambiguous ownership",
            ResizeAttachmentEvidence::Ambiguous {
                reason: "two fragments".to_string(),
            },
            Some(RuntimeFailure::ResizeAttachmentAmbiguous),
        ),
        (
            "active resident handle",
            ResizeAttachmentEvidence::ActiveHandle {
                owner: "vm-handle".to_string(),
            },
            Some(RuntimeFailure::VolumeInUse),
        ),
        (
            "oracle refused",
            ResizeAttachmentEvidence::Refused {
                reason: "unresolved".to_string(),
            },
            Some(RuntimeFailure::VolumeInUse),
        ),
        (
            "desired running",
            ResizeAttachmentEvidence::Attached {
                vm_id: "vm-state".to_string(),
                desired_power_state: Some("Running".to_string()),
                observed_power_state: Some("Stopped".to_string()),
            },
            Some(RuntimeFailure::ResizeVmNotStopped),
        ),
        (
            "paused both",
            ResizeAttachmentEvidence::Attached {
                vm_id: "vm-state".to_string(),
                desired_power_state: Some("Paused".to_string()),
                observed_power_state: Some("Paused".to_string()),
            },
            Some(RuntimeFailure::ResizeVmNotStopped),
        ),
        (
            "observed running",
            ResizeAttachmentEvidence::Attached {
                vm_id: "vm-state".to_string(),
                desired_power_state: Some("Stopped".to_string()),
                observed_power_state: Some("Running".to_string()),
            },
            Some(RuntimeFailure::ResizeVmNotStopped),
        ),
        (
            "missing desired",
            ResizeAttachmentEvidence::Attached {
                vm_id: "vm-state".to_string(),
                desired_power_state: None,
                observed_power_state: Some("Stopped".to_string()),
            },
            Some(RuntimeFailure::ResizeVmStateUnobserved),
        ),
        (
            "missing observed",
            ResizeAttachmentEvidence::Attached {
                vm_id: "vm-state".to_string(),
                desired_power_state: Some("Stopped".to_string()),
                observed_power_state: None,
            },
            Some(RuntimeFailure::ResizeVmStateUnobserved),
        ),
        (
            "unknown observed",
            ResizeAttachmentEvidence::Attached {
                vm_id: "vm-state".to_string(),
                desired_power_state: Some("Stopped".to_string()),
                observed_power_state: Some("Unknown".to_string()),
            },
            Some(RuntimeFailure::ResizeVmStateUnobserved),
        ),
    ];
    for (label, evidence, expected) in evidence_cases {
        let h = harness_with(|rt| rt.with_volume_in_use(Arc::new(StaticResizeEvidence(evidence))));
        let volume_id = "vol-resize-evidence";
        let requested_owner =
            if label == "supplied id without attachment" || label == "attached owner mismatch" {
                Some("vm-request")
            } else {
                Some("vm-state")
            };
        let result = execute_resize(
            &h,
            volume_id,
            resize_volume_command_attached(volume_id, requested_owner),
        )
        .await;
        let expected = expected.expect("expected refusal");
        assert!(
            matches!(result, Err(ref failure) if std::mem::discriminant(failure) == std::mem::discriminant(&expected)),
            "{label}: expected {expected:?}, got {result:?}"
        );
        assert!(
            h.controller.resize_calls.lock().unwrap().is_empty(),
            "{label}: must refuse before stord"
        );
        assert!(
            calls(&h.controller).is_empty(),
            "{label}: must not touch VM/session lifecycle"
        );
    }
}

#[tokio::test]
async fn resize_volume_refuses_attachment_and_surviving_session() {
    let attached = harness_with(|rt| {
        rt.with_volume_in_use(Arc::new(StaticAnyAttachment("vm-stopped".to_string())))
    });
    let result = execute_resize(
        &attached,
        "vol-resize-attached",
        resize_volume_command("vol-resize-attached"),
    )
    .await;
    assert!(
        matches!(result, Err(RuntimeFailure::ResizeAttachmentRequired)),
        "durable attachment without explicit attached_vm_id must refuse, got {result:?}"
    );
    assert!(attached.controller.resize_calls.lock().unwrap().is_empty());
    assert!(calls(&attached.controller).is_empty());

    let in_memory = harness(None);
    in_memory
        .runtime
        .execute(entry(
            OperationKind::CreateVm,
            "vm-resize-owned",
            "op-create-resize-owned",
            envelope(MutationCommand::CreateVm {
                definition: definition("vm-resize-owned", 1, 0),
            }),
        ))
        .await
        .expect("create must succeed");
    // The created VM owns `vol-0`; resizing it must fail closed.
    let result = execute_resize(&in_memory, "vol-0", resize_volume_command("vol-0")).await;
    assert!(
        matches!(result, Err(RuntimeFailure::VolumeInUse)),
        "in-memory VM side-effect entry must refuse resize, got {result:?}"
    );
    assert!(in_memory.controller.resize_calls.lock().unwrap().is_empty());

    let session = harness(None);
    session
        .controller
        .add_volume_session("vol-resize-session", "vm-live", "handle-live");
    let result = execute_resize(
        &session,
        "vol-resize-session",
        resize_volume_command("vol-resize-session"),
    )
    .await;
    assert!(
        matches!(result, Err(RuntimeFailure::VolumeInUse)),
        "stord's surviving-session refusal must map to VolumeInUse, got {result:?}"
    );
    assert!(!session.controller.resize_calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn resize_volume_generation_oracles_fail_closed_before_side_effects() {
    let mismatch =
        harness_with(|rt| rt.with_volume_generation(Arc::new(StaticVolumeGeneration(Some(4)))));
    let result = execute_resize(
        &mismatch,
        "vol-resize-mismatch",
        resize_volume_command("vol-resize-mismatch"),
    )
    .await;
    assert!(
        matches!(result, Err(RuntimeFailure::VolumeGenerationMismatch)),
        "a mismatched expected_generation must fail closed, got {result:?}"
    );
    assert!(calls(&mismatch.controller).is_empty());
    assert!(mismatch.controller.resize_calls.lock().unwrap().is_empty());

    let unobserved =
        harness_with(|rt| rt.with_volume_generation(Arc::new(StaticVolumeGeneration(None))));
    let result = execute_resize(
        &unobserved,
        "vol-resize-unobserved",
        resize_volume_command("vol-resize-unobserved"),
    )
    .await;
    assert!(matches!(
        result,
        Err(RuntimeFailure::VolumeGenerationMismatch)
    ));
    assert!(calls(&unobserved.controller).is_empty());

    let default_dir = tempfile::tempdir().expect("tempdir");
    let controller = Arc::new(MockHostResourceController::new());
    let runtime = Arc::new(CloudHypervisorCoreRuntime::new(
        Arc::new(MockCloudHypervisorAdapter::default()),
        controller.clone(),
        default_dir.path().join("runtime"),
    ));
    let result = runtime
        .execute(volume_entry(
            OperationKind::ResizeVolume,
            "vol-resize-default",
            "op-resize-default",
            envelope(resize_volume_command("vol-resize-default")),
        ))
        .await;
    assert!(matches!(
        result,
        Err(RuntimeFailure::VolumeGenerationMismatch)
    ));
    assert!(calls(&controller).is_empty());
}

#[tokio::test]
async fn resize_volume_refuses_mismatched_subject_and_provenance() {
    let h = harness(None);
    let command = resize_volume_command("vol-command-target");
    let result = h
        .runtime
        .execute(volume_entry(
            OperationKind::ResizeVolume,
            "vol-journal-subject",
            "op-resize-mismatch",
            envelope(command),
        ))
        .await;
    assert!(matches!(result, Err(RuntimeFailure::InvalidRequest)));

    let cases: Vec<(&str, MutationCommand, Option<RuntimeFailure>)> = vec![
        (
            "non-data volume kind",
            {
                let mut command = resize_volume_command("vol-bad-kind");
                if let MutationCommand::ResizeVolume { volume_kind, .. } = &mut command {
                    *volume_kind = "root".to_string();
                }
                command
            },
            None,
        ),
        (
            "path-like owner",
            {
                let mut command = resize_volume_command("vol-bad-owner");
                if let MutationCommand::ResizeVolume { owner_id, .. } = &mut command {
                    *owner_id = "../operator".to_string();
                }
                command
            },
            None,
        ),
        (
            "non-local backend class",
            {
                let mut command = resize_volume_command("vol-bad-class");
                if let MutationCommand::ResizeVolume { backend_class, .. } = &mut command {
                    *backend_class = "lvm".to_string();
                }
                command
            },
            Some(RuntimeFailure::Unsupported),
        ),
        (
            "local carrying nfs mount",
            {
                let mut command = resize_volume_command("vol-bad-mix");
                if let MutationCommand::ResizeVolume { nfs_mount_path, .. } = &mut command {
                    *nfs_mount_path = Some("/mnt/chv-shared".to_string());
                }
                command
            },
            None,
        ),
        (
            "zero current size",
            {
                let mut command = resize_volume_command("vol-bad-old");
                if let MutationCommand::ResizeVolume {
                    current_size_bytes, ..
                } = &mut command
                {
                    *current_size_bytes = 0;
                }
                command
            },
            None,
        ),
        (
            "equal size",
            {
                let mut command = resize_volume_command("vol-bad-equal");
                if let MutationCommand::ResizeVolume {
                    current_size_bytes,
                    size_bytes,
                    ..
                } = &mut command
                {
                    *size_bytes = *current_size_bytes;
                }
                command
            },
            None,
        ),
        (
            "oversized",
            {
                let mut command = resize_volume_command("vol-bad-big");
                if let MutationCommand::ResizeVolume { size_bytes, .. } = &mut command {
                    *size_bytes = chv_hypervisor_api::resources::MAX_VOLUME_BYTES as u64 + 1;
                }
                command
            },
            None,
        ),
        (
            "declared qcow2",
            {
                let mut command = resize_volume_command("vol-bad-qcow2");
                if let MutationCommand::ResizeVolume { image_type, .. } = &mut command {
                    *image_type = Some("qcow2".to_string());
                }
                command
            },
            None,
        ),
    ];
    for (label, command, expected) in cases {
        let volume_id = match &command {
            MutationCommand::ResizeVolume { volume_id, .. } => volume_id.as_str().to_string(),
            _ => unreachable!("test only constructs ResizeVolume"),
        };
        let result = execute_resize(&h, &volume_id, command).await;
        let expected = expected.unwrap_or(RuntimeFailure::InvalidRequest);
        assert!(
            matches!(result, Err(ref failure) if std::mem::discriminant(failure) == std::mem::discriminant(&expected)),
            "{label} must be refused as {expected:?}, got {result:?}"
        );
    }
    assert!(
        h.controller.resize_calls.lock().unwrap().is_empty(),
        "no invalid resize may reach the storage seam"
    );

    // Zero expected_generation is rejected: growth/validation sees 0.
    let mut request = envelope(resize_volume_command("vol-zero-gen"));
    request["command"]["expected_generation"] = serde_json::json!(0);
    let result = h
        .runtime
        .execute(volume_entry(
            OperationKind::ResizeVolume,
            "vol-zero-gen",
            "op-resize-zero-gen",
            request,
        ))
        .await;
    assert!(matches!(result, Err(RuntimeFailure::InvalidRequest)));
    assert!(h.controller.resize_calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn resize_volume_maps_backend_failure_without_projection() {
    let h = harness(None);
    *h.controller.fail_next.lock().unwrap() = Some("resize:1".to_string());
    let volume_id = "vol-resize-fail";
    let result = execute_resize(&h, volume_id, resize_volume_command(volume_id)).await;
    assert!(
        matches!(result, Err(RuntimeFailure::Internal)),
        "injected backend failure must surface as Internal, got {result:?}"
    );
    assert!(
        calls(&h.controller).is_empty(),
        "the failed resize records no successful side effect"
    );
}

// -------------------------------------------------------------------------
// ADR-053 O2a: Core-managed ONLINE volume resize runtime
// -------------------------------------------------------------------------

const ONLINE_RESIZE_VOLUME: &str = "vol-online";
const ONLINE_RESIZE_ATTACHMENT: &str = "disk-online";
const ONLINE_RESIZE_VM: &str = "vm-online";

struct OnlineAuthority {
    _dir: TempDir,
    authority: AuthorityHandle,
    join: Option<AuthorityActorJoin>,
}

impl OnlineAuthority {
    async fn running() -> Self {
        Self::with_seed(seed_online_running_service).await
    }

    async fn with_seed(seed: impl FnOnce(&mut OperationService)) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let core_dir = dir.path().join("core");
        std::fs::create_dir_all(&core_dir).expect("core dir");
        std::fs::set_permissions(&core_dir, std::fs::Permissions::from_mode(0o700))
            .expect("core dir mode");
        let host = HostIdentity {
            id: HostId::new("node-1").unwrap(),
            resource_version: ResourceVersion::ONE,
        };
        let mut service =
            OperationService::create_new(&core_dir.join("core.db"), &host).expect("core service");
        seed(&mut service);
        let (authority, join) = AuthorityActor::spawn(service, 16).expect("authority actor");
        Self {
            _dir: dir,
            authority,
            join: Some(join),
        }
    }

    async fn finish(mut self) {
        let _ = self.authority.shutdown().await;
        if let Some(join) = self.join.take() {
            join.join().await.unwrap();
        }
    }
}

fn online_seed_submission(
    command: MutationCommand,
    operation: &str,
    key: &str,
    expected_vm_version: Option<ResourceVersion>,
) -> SubmitMutation {
    SubmitMutation {
        operation_id: OperationId::new(operation).unwrap(),
        idempotency_scope: "online-runtime-tests".to_owned(),
        idempotency_key: IdempotencyKey::new(key).unwrap(),
        expected_vm_version,
        metadata: OperationRequestMetadata {
            requested_by: "test-requester".to_owned(),
            external_operation_id: format!("external-{operation}"),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: None,
        },
        command,
    }
}

fn seed_online_running_service(service: &mut OperationService) {
    let vm_id = VmId::new(ONLINE_RESIZE_VM).unwrap();
    service
        .submit(online_seed_submission(
            MutationCommand::CreateVm {
                definition: definition(ONLINE_RESIZE_VM, 0, 0),
            },
            "seed-create-online-vm",
            "seed-create-online-vm-key",
            Some(ResourceVersion::ONE),
        ))
        .expect("create online VM");
    service
        .persist_observed_vm_state(&vm_id, ObservedPowerState::Stopped)
        .expect("observed stopped");
    let version_now = service.vm(&vm_id).unwrap().resource_version;
    service
        .submit(online_seed_submission(
            MutationCommand::AttachVolume {
                vm_id: vm_id.clone(),
                attachment: StorageAttachmentRef {
                    attachment_id: ONLINE_RESIZE_ATTACHMENT.to_owned(),
                    storage_ref: ONLINE_RESIZE_VOLUME.to_owned(),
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
                },
                online: false,
            },
            "seed-attach-online-volume",
            "seed-attach-online-volume-key",
            Some(version_now),
        ))
        .expect("attach online volume");
    let after_attach = service.vm(&vm_id).unwrap().resource_version;
    service
        .submit(online_seed_submission(
            MutationCommand::StartVm {
                vm_id: vm_id.clone(),
            },
            "seed-start-online-vm",
            "seed-start-online-vm-key",
            Some(after_attach),
        ))
        .expect("start online VM");
    service
        .persist_observed_vm_state(&vm_id, ObservedPowerState::Running)
        .expect("observed running");
}

fn online_resize_command(
    volume_id: &str,
    attached_vm_id: Option<&str>,
    attachment_id: Option<&str>,
) -> MutationCommand {
    MutationCommand::ResizeVolume {
        volume_id: VolumeId::new(volume_id).unwrap(),
        source_generation: ResourceVersion::new(3).unwrap(),
        expected_generation: ResourceVersion::new(3).unwrap(),
        backend_class: "local".to_owned(),
        size_bytes: 8192,
        current_size_bytes: 4096,
        image_type: Some("raw".to_owned()),
        migratable: Some(true),
        nfs_mount_path: None,
        nfs_fsid: None,
        owner_id: "u-operator".to_owned(),
        volume_kind: "data".to_owned(),
        attached_vm_id: attached_vm_id.map(|vm| VmId::new(vm).unwrap()),
        online: true,
        attachment_id: attachment_id.map(str::to_owned),
    }
}

fn online_attached_evidence(
    vm_id: &str,
    attachment_id: &str,
    desired: Option<&str>,
    observed: Option<&str>,
) -> chv_agent_runtime_ch::core_runtime::ResizeAttachmentEvidence {
    chv_agent_runtime_ch::core_runtime::ResizeAttachmentEvidence::OnlineAttached {
        vm_id: vm_id.to_owned(),
        attachment_id: attachment_id.to_owned(),
        desired_power_state: desired.map(str::to_owned),
        observed_power_state: observed.map(str::to_owned),
    }
}

fn online_harness(
    evidence: chv_agent_runtime_ch::core_runtime::ResizeAttachmentEvidence,
) -> Harness {
    harness_with(|rt| rt.with_volume_in_use(Arc::new(StaticResizeEvidence(evidence))))
}

/// Snapshot of the mock stord session bindings `(volume, vm, handle, status)`.
///
/// Equality is a regression **guard** that these resize/stop paths do not
/// close, reopen, detach, or rebind sessions. The mock controller's resize path
/// never rewrites sessions, so this is not positive proof of underlying stord
/// identity preservation; it only catches unexpected session mutation.
fn session_identities(
    controller: &MockHostResourceController,
) -> Vec<(String, String, String, String)> {
    controller
        .volume_sessions
        .lock()
        .unwrap()
        .iter()
        .map(|session| {
            (
                session.volume_id.clone(),
                session.vm_id.clone(),
                session.attachment_handle.clone(),
                session.runtime_status.clone(),
            )
        })
        .collect()
}

/// Complete the fixture's accepted seed operations (create/attach/start) so a
/// `JournalExecutor` scanning the authority drives only the operation under
/// test. Seed desired state was already persisted at accept time; finishing
/// only closes the journal rows.
async fn settle_ready_operations(authority: &AuthorityHandle) {
    for entry in authority.operations().await.expect("list seed operations") {
        if entry.operation.status != OperationStatus::Accepted {
            continue;
        }
        let token = AttemptToken::new(format!("settle-{}", entry.operation.id.as_str()))
            .expect("seed settle token");
        match authority
            .execution_handle()
            .claim_attempt(entry.operation.id.clone(), token.clone())
            .await
            .expect("claim seed operation")
        {
            ClaimResult::Acquired(_) => {
                authority
                    .execution_handle()
                    .finish(entry.operation.id, token, TerminalOutcome::Succeeded(None))
                    .await
                    .expect("finish seed operation");
            }
            ClaimResult::Replay(_) => {}
            ClaimResult::Refused(_) => panic!("accepted seed operation must not be claim-refused"),
        }
    }
}

async fn submit_and_claim_online(
    authority: &AuthorityHandle,
    command: MutationCommand,
    operation_id: &str,
    key: &str,
    attempt_token: &str,
) -> (OperationId, AttemptToken, OperationJournalEntry) {
    let accepted = authority
        .submit(online_seed_submission(command, operation_id, key, None))
        .await
        .expect("online resize accepted");
    assert_eq!(accepted.disposition, Acceptance::Accepted);
    let token = AttemptToken::new(attempt_token).unwrap();
    let entry = match authority
        .execution_handle()
        .claim_attempt(accepted.operation.id.clone(), token.clone())
        .await
        .expect("claim online resize")
    {
        ClaimResult::Acquired(entry) => entry,
        ClaimResult::Replay(_) => panic!("fresh online resize must be acquired, not replayed"),
        ClaimResult::Refused(_) => panic!("fresh online resize must not be claim-refused"),
    };
    (accepted.operation.id, token, entry)
}

async fn resize_events(
    authority: &AuthorityHandle,
    operation_id: &OperationId,
) -> Vec<cellhv_core_types::OperationEvent> {
    authority
        .list_operation_events(operation_id.clone())
        .await
        .expect("list operation events")
        .into_iter()
        .filter(|event| event.kind.starts_with("resize."))
        .collect()
}

#[tokio::test]
async fn online_resize_orders_stord_before_device_and_records_durable_evidence() {
    let fixture = OnlineAuthority::running().await;
    let h = online_harness(online_attached_evidence(
        ONLINE_RESIZE_VM,
        ONLINE_RESIZE_ATTACHMENT,
        Some("Running"),
        Some("Running"),
    ));
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
    h.controller.add_volume_session(
        ONLINE_RESIZE_VOLUME,
        ONLINE_RESIZE_VM,
        ONLINE_RESIZE_ATTACHMENT,
    );

    let command = online_resize_command(
        ONLINE_RESIZE_VOLUME,
        Some(ONLINE_RESIZE_VM),
        Some(ONLINE_RESIZE_ATTACHMENT),
    );
    let (operation_id, token, entry) = submit_and_claim_online(
        &fixture.authority,
        command.clone(),
        "op-online-success",
        "online-success-key",
        "attempt-online-success",
    )
    .await;
    let result = h
        .runtime
        .execute(entry)
        .await
        .expect("online resize succeeds");
    let result = result.expect("online resize returns result metadata");
    assert_eq!(result["capacity_bytes"], serde_json::json!(8192));
    assert_eq!(result["capacity_exposed"], serde_json::json!(true));
    assert_eq!(result["guest_grown"], serde_json::json!(false));
    assert_eq!(result["volume_id"], serde_json::json!(ONLINE_RESIZE_VOLUME));
    assert_eq!(
        result["attached_vm_id"],
        serde_json::json!(ONLINE_RESIZE_VM)
    );
    assert_eq!(
        result["attachment_id"],
        serde_json::json!(ONLINE_RESIZE_ATTACHMENT)
    );

    let resize_calls = h.controller.resize_calls.lock().unwrap().clone();
    assert_eq!(resize_calls.len(), 1, "stord growth called exactly once");
    let stord = &resize_calls[0];
    assert!(stord.online);
    assert_eq!(stord.volume_id, ONLINE_RESIZE_VOLUME);
    assert_eq!(stord.backend_class, "local");
    assert_eq!(stord.locator, format!("{ONLINE_RESIZE_VOLUME}.img"));
    assert_eq!(stord.attached_vm_id.as_deref(), Some(ONLINE_RESIZE_VM));
    assert_eq!(
        stord.attachment_id.as_deref(),
        Some(ONLINE_RESIZE_ATTACHMENT)
    );
    assert_eq!(stord.expected_old_size_bytes, 4096);
    assert_eq!(stord.new_size_bytes, 8192);
    assert_eq!(stord.expected_generation, 3);
    assert_eq!(stord.operation_id, operation_id.as_str());
    assert_eq!(stord.image_type.as_deref(), Some("raw"));
    assert_eq!(
        stord.options.get("image_type").map(String::as_str),
        Some("raw")
    );
    assert_eq!(
        stord.options.get("migratable").map(String::as_str),
        Some("true")
    );

    assert_eq!(
        h.adapter.resize_disk_calls.lock().unwrap().clone(),
        vec![(
            ONLINE_RESIZE_VM.to_owned(),
            ONLINE_RESIZE_ATTACHMENT.to_owned(),
            8192,
            Some(operation_id.as_str().to_owned()),
        )],
        "device resize targets the exact VM, disk/attachment id, and new size"
    );
    assert_eq!(
        calls(&h.controller),
        vec![format!("resize:{ONLINE_RESIZE_VOLUME}")]
    );
    assert!(
        h.adapter.lifecycle_calls.lock().unwrap().is_empty(),
        "online resize must never create/stop/restart/recreate the VMM"
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.pause_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get(ONLINE_RESIZE_VM)
            .map(String::as_str),
        Some("Running"),
        "the VMM stays Running throughout"
    );

    let events = resize_events(&fixture.authority, &operation_id).await;
    let kinds: Vec<_> = events.iter().map(|event| event.kind.as_str()).collect();
    assert_eq!(kinds, vec!["resize.storage_grown", "resize.device_resized"]);
    assert_eq!(
        events[0].payload["volume_id"],
        serde_json::json!(ONLINE_RESIZE_VOLUME)
    );
    assert_eq!(
        events[0].payload["vm_id"],
        serde_json::json!(ONLINE_RESIZE_VM)
    );
    assert_eq!(
        events[0].payload["attachment_id"],
        serde_json::json!(ONLINE_RESIZE_ATTACHMENT)
    );
    assert_eq!(
        events[0].payload["expected_old_size_bytes"],
        serde_json::json!(4096)
    );
    assert_eq!(events[0].payload["new_size_bytes"], serde_json::json!(8192));
    assert_eq!(events[1].payload["new_size_bytes"], serde_json::json!(8192));
    assert_eq!(
        events[1].payload["attachment_id"],
        serde_json::json!(ONLINE_RESIZE_ATTACHMENT)
    );

    fixture
        .authority
        .execution_handle()
        .finish(
            operation_id,
            token,
            TerminalOutcome::Succeeded(Some(result)),
        )
        .await
        .expect("finish online resize");
    fixture.finish().await;
}

#[tokio::test]
async fn online_resize_partial_retry_revalidates_stord_and_retries_only_device() {
    let fixture = OnlineAuthority::running().await;
    let h = online_harness(online_attached_evidence(
        ONLINE_RESIZE_VM,
        ONLINE_RESIZE_ATTACHMENT,
        Some("Running"),
        Some("Running"),
    ));
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
    h.controller.add_volume_session(
        ONLINE_RESIZE_VOLUME,
        ONLINE_RESIZE_VM,
        ONLINE_RESIZE_ATTACHMENT,
    );
    h.adapter.fail_next_resize_disk_with(ChvError::Internal {
        reason: "device resize refused before applying".to_owned(),
    });

    let command = online_resize_command(
        ONLINE_RESIZE_VOLUME,
        Some(ONLINE_RESIZE_VM),
        Some(ONLINE_RESIZE_ATTACHMENT),
    );
    let (operation_id, token, entry) = submit_and_claim_online(
        &fixture.authority,
        command.clone(),
        "op-online-partial",
        "online-partial-key",
        "attempt-online-partial",
    )
    .await;
    let result = h.runtime.execute(entry).await;
    assert!(
        matches!(result, Err(RuntimeFailure::ResizeStorageGrownDevicePending)),
        "a proven-not-applied device failure after storage growth is the typed partial, got {result:?}"
    );
    assert_eq!(h.controller.resize_calls.lock().unwrap().len(), 1);
    assert_eq!(h.adapter.resize_disk_calls.lock().unwrap().len(), 1);
    let events = resize_events(&fixture.authority, &operation_id).await;
    let kinds: Vec<_> = events.iter().map(|event| event.kind.as_str()).collect();
    assert_eq!(
        kinds,
        vec!["resize.storage_grown", "resize.device_pending"],
        "partial must prove storage grown and device pending, never device resized"
    );

    fixture
        .authority
        .execution_handle()
        .finish(
            operation_id.clone(),
            token,
            TerminalOutcome::Failed(serde_json::json!({
                "code": "RESIZE_STORAGE_GROWN_DEVICE_PENDING",
                "reason": "storage grown; device resize pending",
                "partial": true,
                "storage_grown": true,
                "device_pending": true,
            })),
        )
        .await
        .expect("finish partial");
    assert_eq!(
        fixture
            .authority
            .operation(operation_id.clone())
            .await
            .unwrap()
            .operation
            .status,
        OperationStatus::Failed
    );

    // Re-submitting the same idempotency key (even with a fresh submitted
    // operation id) maps back to the existing partial row and re-arms it
    // while preserving events.
    let rearmed = fixture
        .authority
        .submit(online_seed_submission(
            command.clone(),
            "op-online-partial-retry",
            "online-partial-key",
            None,
        ))
        .await
        .expect("same-operation partial retry re-arms");
    assert_eq!(rearmed.disposition, Acceptance::Replay);
    assert_eq!(rearmed.operation.id, operation_id);
    assert_eq!(rearmed.operation.status, OperationStatus::Accepted);

    let retry_token = AttemptToken::new("attempt-online-partial-retry").unwrap();
    let retry_entry = match fixture
        .authority
        .execution_handle()
        .claim_attempt(operation_id.clone(), retry_token.clone())
        .await
        .unwrap()
    {
        ClaimResult::Acquired(entry) => entry,
        ClaimResult::Replay(_) => panic!("rearmed partial must be acquired"),
        ClaimResult::Refused(_) => panic!("rearmed partial must not be refused"),
    };
    let retry_result = h
        .runtime
        .execute(retry_entry)
        .await
        .expect("same-op retry succeeds after device resize");
    assert_eq!(
        retry_result.as_ref().unwrap()["capacity_exposed"],
        serde_json::json!(true)
    );

    let stord_retry_calls = h.controller.resize_calls.lock().unwrap().clone();
    assert_eq!(
        stord_retry_calls.len(),
        2,
        "same-op retry re-calls stord to revalidate the committed claim/size/session"
    );
    assert_eq!(
        stord_retry_calls[0], stord_retry_calls[1],
        "the revalidation carrier is identical and never a second growth target"
    );
    let device_calls = h.adapter.resize_disk_calls.lock().unwrap().clone();
    assert_eq!(device_calls.len(), 2, "device step retried exactly once");
    assert_eq!(device_calls[0], device_calls[1]);

    let events = resize_events(&fixture.authority, &operation_id).await;
    let kinds: Vec<_> = events.iter().map(|event| event.kind.as_str()).collect();
    assert_eq!(
        kinds,
        vec![
            "resize.storage_grown",
            "resize.device_pending",
            "resize.device_resized",
        ],
        "storage-grown evidence is idempotent; the retry completes only the device step"
    );
    fixture
        .authority
        .execution_handle()
        .finish(
            operation_id,
            retry_token,
            TerminalOutcome::Succeeded(retry_result),
        )
        .await
        .expect("finish retried online resize");
    fixture.finish().await;
}

#[tokio::test]
async fn online_resize_repeated_device_failures_replay_deterministic_device_pending_event() {
    let fixture = OnlineAuthority::running().await;
    let h = online_harness(online_attached_evidence(
        ONLINE_RESIZE_VM,
        ONLINE_RESIZE_ATTACHMENT,
        Some("Running"),
        Some("Running"),
    ));
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
    h.controller.add_volume_session(
        ONLINE_RESIZE_VOLUME,
        ONLINE_RESIZE_VM,
        ONLINE_RESIZE_ATTACHMENT,
    );
    let command = online_resize_command(
        ONLINE_RESIZE_VOLUME,
        Some(ONLINE_RESIZE_VM),
        Some(ONLINE_RESIZE_ATTACHMENT),
    );

    h.adapter.fail_next_resize_disk_with(ChvError::Internal {
        reason: "first device refusal".to_owned(),
    });
    let (operation_id, token, entry) = submit_and_claim_online(
        &fixture.authority,
        command.clone(),
        "op-online-device-reason",
        "online-device-reason-key",
        "attempt-online-device-reason-1",
    )
    .await;
    let first = h.runtime.execute(entry).await;
    assert!(
        matches!(first, Err(RuntimeFailure::ResizeStorageGrownDevicePending)),
        "first device failure must be typed partial, got {first:?}"
    );
    let partial_outcome = TerminalOutcome::Failed(serde_json::json!({
        "code": "RESIZE_STORAGE_GROWN_DEVICE_PENDING",
        "reason": "storage grown; device resize pending after device refusal",
        "partial": true,
        "storage_grown": true,
        "device_pending": true,
    }));
    fixture
        .authority
        .execution_handle()
        .finish(operation_id.clone(), token, partial_outcome.clone())
        .await
        .expect("finish first partial");

    fixture
        .authority
        .submit(online_seed_submission(
            command.clone(),
            "op-online-device-reason-retry-2",
            "online-device-reason-key",
            None,
        ))
        .await
        .expect("rearm after first partial");
    let second_token = AttemptToken::new("attempt-online-device-reason-2").unwrap();
    let second_entry = match fixture
        .authority
        .execution_handle()
        .claim_attempt(operation_id.clone(), second_token.clone())
        .await
        .unwrap()
    {
        ClaimResult::Acquired(entry) => entry,
        ClaimResult::Replay(_) => panic!("first rearm must acquire"),
        ClaimResult::Refused(_) => panic!("first rearm must not be refused"),
    };
    // A different error reason on retry must not alter the deterministic
    // event payload; volatile failure text is logged, not journaled.
    h.adapter.fail_next_resize_disk_with(ChvError::Internal {
        reason: "second, completely different device refusal text".to_owned(),
    });
    let second = h.runtime.execute(second_entry).await;
    assert!(
        matches!(second, Err(RuntimeFailure::ResizeStorageGrownDevicePending)),
        "second device failure must also stay typed partial, got {second:?}"
    );
    let events = resize_events(&fixture.authority, &operation_id).await;
    let kinds: Vec<_> = events.iter().map(|event| event.kind.as_str()).collect();
    assert_eq!(
        kinds,
        vec!["resize.storage_grown", "resize.device_pending"],
        "retry must idempotently replay the single device_pending event"
    );
    let pending = events
        .iter()
        .find(|event| event.kind == "resize.device_pending")
        .expect("device_pending event");
    assert!(
        pending.payload.get("reason").is_none(),
        "volatile failure reason must not be stored in the idempotent payload: {}",
        pending.payload
    );
    assert_eq!(
        pending.payload,
        serde_json::json!({
            "volume_id": ONLINE_RESIZE_VOLUME,
            "vm_id": ONLINE_RESIZE_VM,
            "attachment_id": ONLINE_RESIZE_ATTACHMENT,
            "new_size_bytes": 8192,
            "expected_generation": 3,
        })
    );
    fixture
        .authority
        .execution_handle()
        .finish(operation_id, second_token, partial_outcome)
        .await
        .expect("finish second partial");
    fixture.finish().await;
}

#[tokio::test]
async fn online_resize_ambiguous_outcomes_retain_claim_without_rollback_or_blind_resend() {
    let ambiguous_errors = [
        ChvError::OutcomeUnknown {
            operation: "vm.resize_disk".to_owned(),
            reason: "reply lost after send".to_owned(),
        },
        ChvError::Timeout {
            operation: "vm.resize_disk".to_owned(),
            secs: 5,
        },
        ChvError::BackendUnavailable {
            backend: "ch".to_owned(),
            reason: "connection closed".to_owned(),
        },
    ];
    for (index, error) in ambiguous_errors.into_iter().enumerate() {
        let fixture = OnlineAuthority::running().await;
        let h = online_harness(online_attached_evidence(
            ONLINE_RESIZE_VM,
            ONLINE_RESIZE_ATTACHMENT,
            Some("Running"),
            Some("Running"),
        ));
        h.runtime
            .bind_migration_authority(fixture.authority.clone())
            .await;
        h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
        h.controller.add_volume_session(
            ONLINE_RESIZE_VOLUME,
            ONLINE_RESIZE_VM,
            ONLINE_RESIZE_ATTACHMENT,
        );
        h.adapter.fail_next_resize_disk_with(error);

        let command = online_resize_command(
            ONLINE_RESIZE_VOLUME,
            Some(ONLINE_RESIZE_VM),
            Some(ONLINE_RESIZE_ATTACHMENT),
        );
        let (operation_id, _token, entry) = submit_and_claim_online(
            &fixture.authority,
            command,
            &format!("op-online-ambiguous-{index}"),
            &format!("online-ambiguous-key-{index}"),
            &format!("attempt-online-ambiguous-{index}"),
        )
        .await;
        let result = h.runtime.execute(entry).await;
        assert!(
            matches!(result, Err(RuntimeFailure::Ambiguous)),
            "ambiguous device outcome #{index} must retain claim for inspection, got {result:?}"
        );
        assert_eq!(
            fixture
                .authority
                .operation(operation_id.clone())
                .await
                .unwrap()
                .operation
                .status,
            OperationStatus::Running,
            "ambiguous outcome leaves the operation non-terminal"
        );
        assert_eq!(
            h.adapter.resize_disk_calls.lock().unwrap().len(),
            1,
            "no blind resend after ambiguous device reply"
        );
        assert!(
            h.adapter.lifecycle_calls.lock().unwrap().is_empty(),
            "no rollback/stop/restart of the VMM on ambiguous outcome"
        );
        let events = resize_events(&fixture.authority, &operation_id).await;
        let kinds: Vec<_> = events.iter().map(|event| event.kind.as_str()).collect();
        assert_eq!(kinds, vec!["resize.storage_grown"]);
        assert!(
            !h.controller
                .destroy_calls
                .lock()
                .unwrap()
                .iter()
                .any(|call| call.0 == ONLINE_RESIZE_VOLUME),
            "no destructive truncate/close rollback on ambiguous outcome"
        );
        fixture.finish().await;
    }

    // Storage-step ambiguous reply: never call the device step or fabricate
    // storage-grown evidence; the claim stays for inspection.
    let fixture = OnlineAuthority::running().await;
    let h = online_harness(online_attached_evidence(
        ONLINE_RESIZE_VM,
        ONLINE_RESIZE_ATTACHMENT,
        Some("Running"),
        Some("Running"),
    ));
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
    h.controller.add_volume_session(
        ONLINE_RESIZE_VOLUME,
        ONLINE_RESIZE_VM,
        ONLINE_RESIZE_ATTACHMENT,
    );
    h.controller
        .fail_next_resize_with(ChvError::OutcomeUnknown {
            operation: "stord.resize_volume".to_owned(),
            reason: "reply lost after send".to_owned(),
        });
    let command = online_resize_command(
        ONLINE_RESIZE_VOLUME,
        Some(ONLINE_RESIZE_VM),
        Some(ONLINE_RESIZE_ATTACHMENT),
    );
    let (operation_id, _token, entry) = submit_and_claim_online(
        &fixture.authority,
        command,
        "op-online-storage-ambiguous",
        "online-storage-ambiguous-key",
        "attempt-online-storage-ambiguous",
    )
    .await;
    let result = h.runtime.execute(entry).await;
    assert!(matches!(result, Err(RuntimeFailure::Ambiguous)));
    assert!(
        h.adapter.resize_disk_calls.lock().unwrap().is_empty(),
        "device step must not run when storage growth outcome is unknown"
    );
    assert!(
        resize_events(&fixture.authority, &operation_id)
            .await
            .is_empty(),
        "no storage-grown evidence may be fabricated from an unknown reply"
    );
    assert_eq!(
        fixture
            .authority
            .operation(operation_id)
            .await
            .unwrap()
            .operation
            .status,
        OperationStatus::Running
    );
    fixture.finish().await;
}

#[tokio::test]
async fn online_resize_lost_reply_through_executor_is_inspect_required_without_replay() {
    let fixture = OnlineAuthority::running().await;
    settle_ready_operations(&fixture.authority).await;
    let h = online_harness(online_attached_evidence(
        ONLINE_RESIZE_VM,
        ONLINE_RESIZE_ATTACHMENT,
        Some("Running"),
        Some("Running"),
    ));
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
    h.controller.add_volume_session(
        ONLINE_RESIZE_VOLUME,
        ONLINE_RESIZE_VM,
        ONLINE_RESIZE_ATTACHMENT,
    );
    let sessions_before = session_identities(&h.controller);
    h.adapter
        .fail_next_resize_disk_with(ChvError::OutcomeUnknown {
            operation: "vm.resize_disk".to_owned(),
            reason: "reply lost after device send".to_owned(),
        });

    let command = online_resize_command(
        ONLINE_RESIZE_VOLUME,
        Some(ONLINE_RESIZE_VM),
        Some(ONLINE_RESIZE_ATTACHMENT),
    );
    let accepted = fixture
        .authority
        .submit(online_seed_submission(
            command.clone(),
            "op-online-lost-reply",
            "online-lost-reply-key",
            None,
        ))
        .await
        .expect("online resize accepted");
    assert_eq!(accepted.disposition, Acceptance::Accepted);
    let operation_id = accepted.operation.id.clone();

    let executor = JournalExecutor::start(
        fixture.authority.execution_handle(),
        h.runtime.clone(),
        1,
        4,
    )
    .expect("executor");
    let scan = executor.scan_ready().await.expect("initial scan");
    assert_eq!(scan.scheduled, vec![operation_id.clone()]);

    // Shutdown deterministically awaits the in-flight task and records the
    // abandonment marker; no wall-clock polling is needed to observe it.
    let report = executor.shutdown().await.expect("shutdown");
    assert_eq!(report.completed, 0, "ambiguous outcome is never success");
    assert_eq!(report.failures.len(), 1);
    assert_eq!(
        report.failures[0].operation_id.as_ref(),
        Some(&operation_id)
    );
    assert_eq!(
        report.failures[0].code,
        ExecutionFailureCode::RuntimeAmbiguous
    );

    let entry = fixture
        .authority
        .operation(operation_id.clone())
        .await
        .expect("ambiguous operation entry");
    assert_eq!(entry.operation.status, OperationStatus::Running);
    assert_eq!(entry.operation.attempt_count, 1, "claimed exactly once");
    assert!(entry.error.is_none() && entry.result.is_none());
    let assessment = entry
        .recovery_assessment
        .as_ref()
        .expect("ambiguity must be durably observed as a recovery assessment");
    assert_eq!(
        assessment.classification,
        RecoveryClassification::ExitedOwned
    );
    assert_eq!(
        assessment.disposition,
        RecoveryDisposition::ExitedPendingPolicy
    );
    assert_eq!(
        assessment.evidence,
        serde_json::json!({"source": "executor-abandonment", "code": "RUNTIME_AMBIGUOUS"})
    );

    // A fresh executor models process restart: the ambiguous operation must
    // still classify as InspectRequired and never be rescheduled or replayed.
    let restarted = JournalExecutor::start(
        fixture.authority.execution_handle(),
        h.runtime.clone(),
        1,
        4,
    )
    .expect("fresh executor");
    let restart_scan = restarted.scan_ready().await.expect("restart scan");
    assert!(
        restart_scan.inspect_required.contains(&operation_id),
        "restart classification must keep the ambiguity InspectRequired: {restart_scan:?}"
    );
    assert!(
        restart_scan.scheduled.is_empty(),
        "restart must never reschedule the ambiguous operation: {restart_scan:?}"
    );
    assert!(restart_scan.quarantined.is_empty());

    // Exact idempotent replay must not rearm or reschedule the in-doubt
    // operation, and repeated scans must remain observation-only.
    let replay = fixture
        .authority
        .submit(online_seed_submission(
            command,
            "op-online-lost-reply",
            "online-lost-reply-key",
            None,
        ))
        .await
        .expect("idempotent replay");
    assert_eq!(replay.disposition, Acceptance::Replay);
    assert_eq!(replay.operation.id, operation_id);
    assert_eq!(replay.operation.status, OperationStatus::Running);
    let replay_scan = restarted
        .scan_ready()
        .await
        .expect("replay observation scan");
    assert!(replay_scan.inspect_required.contains(&operation_id));
    assert!(
        replay_scan.scheduled.is_empty(),
        "replay must remain observation-only: {replay_scan:?}"
    );
    let restart_report = restarted.shutdown().await.expect("restart shutdown");
    assert_eq!(restart_report.acquired, 0);
    assert_eq!(restart_report.completed, 0);
    assert!(
        restart_report.failures.is_empty(),
        "restart re-observation must not retry or fail again: {restart_report:?}"
    );
    let entry_after_restart = fixture
        .authority
        .operation(operation_id.clone())
        .await
        .expect("ambiguous entry after restart");
    assert_eq!(
        entry_after_restart.operation.status,
        OperationStatus::Running
    );
    assert_eq!(
        entry_after_restart.operation.attempt_count, 1,
        "restart/replay must not claim the ambiguous operation again"
    );

    assert_eq!(
        h.controller.resize_calls.lock().unwrap().len(),
        1,
        "the backing store was attempted once and never re-mutated by scans/replay"
    );
    assert_eq!(
        h.adapter.resize_disk_calls.lock().unwrap().len(),
        1,
        "the ambiguous device send is never blindly replayed"
    );
    assert!(
        h.controller.destroy_calls.lock().unwrap().is_empty(),
        "ambiguous outcome must not truncate/destroy the backing store"
    );
    assert!(
        h.adapter.lifecycle_calls.lock().unwrap().is_empty(),
        "ambiguous outcome must not create/stop/restart/pause/recreate the VMM"
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.pause_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get(ONLINE_RESIZE_VM)
            .map(String::as_str),
        Some("Running")
    );
    assert_eq!(
        session_identities(&h.controller),
        sessions_before,
        "session snapshot guard: ambiguity must not close/reopen/detach the mock session"
    );
    let events = resize_events(&fixture.authority, &operation_id).await;
    assert_eq!(
        events
            .iter()
            .map(|event| event.kind.as_str())
            .collect::<Vec<_>>(),
        vec!["resize.storage_grown"],
        "no device-resized or device-pending evidence may be fabricated for an unknown reply"
    );
    fixture.finish().await;
}

#[tokio::test]
async fn online_resize_stale_generation_through_executor_is_terminal_typed_refusal() {
    let fixture = OnlineAuthority::running().await;
    settle_ready_operations(&fixture.authority).await;
    let h = harness_with(|rt| {
        rt.with_volume_in_use(Arc::new(StaticResizeEvidence(online_attached_evidence(
            ONLINE_RESIZE_VM,
            ONLINE_RESIZE_ATTACHMENT,
            Some("Running"),
            Some("Running"),
        ))))
        .with_volume_generation(Arc::new(StaticVolumeGeneration(Some(4))))
    });
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
    h.controller.add_volume_session(
        ONLINE_RESIZE_VOLUME,
        ONLINE_RESIZE_VM,
        ONLINE_RESIZE_ATTACHMENT,
    );
    let sessions_before = session_identities(&h.controller);
    let vm_before = fixture
        .authority
        .vm(VmId::new(ONLINE_RESIZE_VM).unwrap())
        .await
        .expect("vm before refusal");

    let command = online_resize_command(
        ONLINE_RESIZE_VOLUME,
        Some(ONLINE_RESIZE_VM),
        Some(ONLINE_RESIZE_ATTACHMENT),
    );
    let accepted = fixture
        .authority
        .submit(online_seed_submission(
            command.clone(),
            "op-online-stale-generation",
            "online-stale-generation-key",
            None,
        ))
        .await
        .expect("online resize accepted while node observation is stale");
    assert_eq!(accepted.disposition, Acceptance::Accepted);
    let operation_id = accepted.operation.id.clone();

    let executor = JournalExecutor::start(
        fixture.authority.execution_handle(),
        h.runtime.clone(),
        1,
        4,
    )
    .expect("executor");
    let scan = executor.scan_ready().await.expect("initial scan");
    assert_eq!(scan.scheduled, vec![operation_id.clone()]);
    let report = executor.shutdown().await.expect("shutdown");
    assert_eq!(
        report.completed, 1,
        "deterministic refusal must terminalize"
    );
    assert!(
        report.failures.is_empty(),
        "deterministic staleness is terminal Failed, never ambiguous/InspectRequired: {report:?}"
    );

    let entry = fixture
        .authority
        .operation(operation_id.clone())
        .await
        .expect("refused operation entry");
    assert_eq!(entry.operation.status, OperationStatus::Failed);
    assert!(entry.recovery_assessment.is_none());
    assert_eq!(
        entry
            .error
            .as_ref()
            .and_then(|error| error.get("code"))
            .and_then(serde_json::Value::as_str),
        Some("VOLUME_GENERATION_MISMATCH")
    );
    assert_eq!(
        entry.error,
        Some(serde_json::json!({"code": "VOLUME_GENERATION_MISMATCH"})),
        "stale generation is a typed deterministic refusal with no partial flags"
    );

    // Terminal refusal is not InspectRequired and a fresh executor has no work.
    let resumed = JournalExecutor::start(
        fixture.authority.execution_handle(),
        h.runtime.clone(),
        1,
        4,
    )
    .expect("fresh executor");
    let scan = resumed.scan_ready().await.expect("post-refusal scan");
    assert!(scan.scheduled.is_empty());
    assert!(scan.inspect_required.is_empty());
    assert!(scan.quarantined.is_empty());
    let report = resumed.shutdown().await.expect("fresh shutdown");
    assert_eq!(report.acquired, 0);
    assert!(report.failures.is_empty());

    // Exact replay stays terminal; it never re-arms a non-partial refusal.
    let replay = fixture
        .authority
        .submit(online_seed_submission(
            command,
            "op-online-stale-generation",
            "online-stale-generation-key",
            None,
        ))
        .await
        .expect("terminal replay");
    assert_eq!(replay.disposition, Acceptance::Replay);
    assert_eq!(replay.operation.status, OperationStatus::Failed);

    assert!(
        h.controller.resize_calls.lock().unwrap().is_empty(),
        "stale generation must refuse before any stord/backing mutation"
    );
    assert!(
        h.controller.destroy_calls.lock().unwrap().is_empty(),
        "stale generation must never destroy/truncate backing storage"
    );
    assert!(
        h.controller.calls.lock().unwrap().is_empty(),
        "no resource-controller side effect may occur before the generation fence"
    );
    assert!(
        h.adapter.resize_disk_calls.lock().unwrap().is_empty(),
        "stale generation must refuse before any guest device mutation"
    );
    assert!(h.adapter.lifecycle_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.pause_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get(ONLINE_RESIZE_VM)
            .map(String::as_str),
        Some("Running")
    );
    assert_eq!(
        session_identities(&h.controller),
        sessions_before,
        "session snapshot guard: refusal must not close/reopen/detach the mock session"
    );
    assert_eq!(
        fixture
            .authority
            .vm(VmId::new(ONLINE_RESIZE_VM).unwrap())
            .await
            .expect("vm after refusal"),
        vm_before,
        "refusal must preserve the durable VM/attachment identity"
    );
    assert!(resize_events(&fixture.authority, &operation_id)
        .await
        .is_empty());
    fixture.finish().await;
}

#[tokio::test]
async fn online_resize_partial_retry_through_executor_rearms_same_operation_idempotently() {
    let fixture = OnlineAuthority::running().await;
    settle_ready_operations(&fixture.authority).await;
    let h = online_harness(online_attached_evidence(
        ONLINE_RESIZE_VM,
        ONLINE_RESIZE_ATTACHMENT,
        Some("Running"),
        Some("Running"),
    ));
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
    h.controller.add_volume_session(
        ONLINE_RESIZE_VOLUME,
        ONLINE_RESIZE_VM,
        ONLINE_RESIZE_ATTACHMENT,
    );
    let sessions_before = session_identities(&h.controller);
    h.adapter.fail_next_resize_disk_with(ChvError::Internal {
        reason: "device resize refused before applying through executor".to_owned(),
    });

    let command = online_resize_command(
        ONLINE_RESIZE_VOLUME,
        Some(ONLINE_RESIZE_VM),
        Some(ONLINE_RESIZE_ATTACHMENT),
    );
    let accepted = fixture
        .authority
        .submit(online_seed_submission(
            command.clone(),
            "op-online-partial-executor",
            "online-partial-executor-key",
            None,
        ))
        .await
        .expect("online resize accepted");
    assert_eq!(accepted.disposition, Acceptance::Accepted);
    let operation_id = accepted.operation.id.clone();

    let executor = JournalExecutor::start(
        fixture.authority.execution_handle(),
        h.runtime.clone(),
        1,
        4,
    )
    .expect("partial executor");
    let scan = executor.scan_ready().await.expect("partial scan");
    assert_eq!(scan.scheduled, vec![operation_id.clone()]);
    let report = executor.shutdown().await.expect("partial shutdown");
    assert_eq!(report.completed, 1);
    assert!(report.failures.is_empty());

    let partial = fixture
        .authority
        .operation(operation_id.clone())
        .await
        .expect("partial operation entry");
    assert_eq!(partial.operation.status, OperationStatus::Failed);
    assert!(partial.recovery_assessment.is_none());
    let error = partial.error.clone().expect("typed partial error");
    assert_eq!(
        error.get("code").and_then(serde_json::Value::as_str),
        Some("RESIZE_STORAGE_GROWN_DEVICE_PENDING")
    );
    assert_eq!(error["partial"], serde_json::json!(true));
    assert_eq!(error["storage_grown"], serde_json::json!(true));
    assert_eq!(error["device_pending"], serde_json::json!(true));
    assert_eq!(h.controller.resize_calls.lock().unwrap().len(), 1);
    assert_eq!(h.adapter.resize_disk_calls.lock().unwrap().len(), 1);
    assert_eq!(
        resize_events(&fixture.authority, &operation_id)
            .await
            .iter()
            .map(|event| event.kind.as_str())
            .collect::<Vec<_>>(),
        vec!["resize.storage_grown", "resize.device_pending"]
    );

    // Re-submitting the same idempotency key with a fresh submitted operation
    // id maps back to the existing partial row and re-arms that same operation.
    let rearmed = fixture
        .authority
        .submit(online_seed_submission(
            command.clone(),
            "op-online-partial-executor-retry",
            "online-partial-executor-key",
            None,
        ))
        .await
        .expect("same-idempotency-key partial retry re-arms the existing operation");
    assert_eq!(rearmed.disposition, Acceptance::Replay);
    assert_eq!(rearmed.operation.id, operation_id);
    assert_eq!(rearmed.operation.status, OperationStatus::Accepted);

    let retry_executor = JournalExecutor::start(
        fixture.authority.execution_handle(),
        h.runtime.clone(),
        1,
        4,
    )
    .expect("retry executor");
    let scan = retry_executor.scan_ready().await.expect("retry scan");
    assert_eq!(
        scan.scheduled,
        vec![operation_id.clone()],
        "the retry runs the same operation, never a new operation id"
    );
    let report = retry_executor.shutdown().await.expect("retry shutdown");
    assert_eq!(report.completed, 1);
    assert!(report.failures.is_empty());

    let completed = fixture
        .authority
        .operation(operation_id.clone())
        .await
        .expect("completed retry entry");
    assert_eq!(completed.operation.status, OperationStatus::Succeeded);
    assert!(completed.error.is_none());
    let result = completed.result.expect("retry result");
    assert_eq!(result["capacity_bytes"], serde_json::json!(8192));
    assert_eq!(result["capacity_exposed"], serde_json::json!(true));
    assert_eq!(result["volume_id"], serde_json::json!(ONLINE_RESIZE_VOLUME));
    assert_eq!(
        result["attached_vm_id"],
        serde_json::json!(ONLINE_RESIZE_VM)
    );
    assert_eq!(
        result["attachment_id"],
        serde_json::json!(ONLINE_RESIZE_ATTACHMENT)
    );

    let stord_calls = h.controller.resize_calls.lock().unwrap().clone();
    assert_eq!(
        stord_calls.len(),
        2,
        "retry only revalidates the committed stord claim; it never grows a second target"
    );
    assert_eq!(stord_calls[0], stord_calls[1]);
    let device_calls = h.adapter.resize_disk_calls.lock().unwrap().clone();
    assert_eq!(
        device_calls.len(),
        2,
        "only the pending device step is retried once"
    );
    assert_eq!(device_calls[0], device_calls[1]);
    assert!(
        h.controller.destroy_calls.lock().unwrap().is_empty(),
        "partial retry must not truncate/destroy the grown backing storage"
    );
    assert!(h.adapter.lifecycle_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.pause_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get(ONLINE_RESIZE_VM)
            .map(String::as_str),
        Some("Running")
    );
    assert_eq!(
        session_identities(&h.controller),
        sessions_before,
        "session snapshot guard: partial retry must not close/reopen/detach the mock session"
    );
    let events = resize_events(&fixture.authority, &operation_id).await;
    assert_eq!(
        events
            .iter()
            .map(|event| event.kind.as_str())
            .collect::<Vec<_>>(),
        vec![
            "resize.storage_grown",
            "resize.device_pending",
            "resize.device_resized",
        ],
        "storage-grown/device-pending evidence is idempotent; retry completes only device"
    );
    let non_seed_ops = fixture
        .authority
        .operations()
        .await
        .expect("operations")
        .into_iter()
        .filter(|entry| {
            entry.operation.subject
                == OperationSubject::Volume(VolumeId::new(ONLINE_RESIZE_VOLUME).unwrap())
        })
        .collect::<Vec<_>>();
    assert_eq!(
        non_seed_ops.len(),
        1,
        "retry did not create a duplicate operation"
    );
    assert_eq!(non_seed_ops[0].operation.id, operation_id);
    fixture.finish().await;
}

/// Wraps the real runtime so the executor-facing seam records whether two
/// scheduled operations ever enter `CoreVmRuntime::execute` concurrently. The
/// short sleep widens the overlap window if the per-VM lock were missing.
struct RaceObservedRuntime {
    inner: Arc<CloudHypervisorCoreRuntime>,
    active: std::sync::Mutex<Vec<String>>,
    overlaps: std::sync::Mutex<Vec<String>>,
    max_active: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl CoreVmRuntime for RaceObservedRuntime {
    async fn execute(
        &self,
        operation: OperationJournalEntry,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        let operation_id = operation.operation.id.to_string();
        {
            let mut active = self.active.lock().unwrap();
            if !active.is_empty() {
                self.overlaps
                    .lock()
                    .unwrap()
                    .push(format!("{operation_id} entered while {active:?} active"));
            }
            active.push(operation_id.clone());
            self.max_active
                .fetch_max(active.len(), std::sync::atomic::Ordering::SeqCst);
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        let result = self.inner.execute(operation).await;
        self.active
            .lock()
            .unwrap()
            .retain(|active_id| active_id != &operation_id);
        result
    }

    async fn bind_migration_authority(&self, authority: AuthorityHandle) {
        self.inner.bind_migration_authority(authority).await;
    }
}

/// Submitting StopVm synchronously persists desired power state `Stopped`
/// before the executor starts, so an already-accepted online resize must fail
/// closed regardless of ordering. The executor-facing runtime wrapper also
/// proves the same-VM operations never overlap in `execute` (single-writer).
#[tokio::test]
async fn online_resize_accepted_before_stop_intent_fails_closed_under_serialized_execution() {
    let fixture = OnlineAuthority::running().await;
    settle_ready_operations(&fixture.authority).await;
    let h = online_harness(online_attached_evidence(
        ONLINE_RESIZE_VM,
        ONLINE_RESIZE_ATTACHMENT,
        Some("Running"),
        Some("Running"),
    ));
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
    h.controller.add_volume_session(
        ONLINE_RESIZE_VOLUME,
        ONLINE_RESIZE_VM,
        ONLINE_RESIZE_ATTACHMENT,
    );
    let sessions_before = session_identities(&h.controller);

    let vm_id = VmId::new(ONLINE_RESIZE_VM).unwrap();
    let version = fixture
        .authority
        .vm(vm_id.clone())
        .await
        .expect("vm before race")
        .resource_version;
    let stop_id = OperationId::new("op-online-race-stop").unwrap();
    let accepted_resize = fixture
        .authority
        .submit(online_seed_submission(
            online_resize_command(
                ONLINE_RESIZE_VOLUME,
                Some(ONLINE_RESIZE_VM),
                Some(ONLINE_RESIZE_ATTACHMENT),
            ),
            "op-online-race-resize",
            "online-race-resize-key",
            None,
        ))
        .await
        .expect("online resize accepted while VM is running");
    assert_eq!(accepted_resize.disposition, Acceptance::Accepted);
    let accepted_stop = fixture
        .authority
        .submit(online_seed_submission(
            MutationCommand::StopVm { vm_id },
            stop_id.as_str(),
            "online-race-stop-key",
            Some(version),
        ))
        .await
        .expect("concurrent stop accepted");
    assert_eq!(accepted_stop.disposition, Acceptance::Accepted);

    let observed_runtime = Arc::new(RaceObservedRuntime {
        inner: h.runtime.clone(),
        active: std::sync::Mutex::new(Vec::new()),
        overlaps: std::sync::Mutex::new(Vec::new()),
        max_active: std::sync::atomic::AtomicUsize::new(0),
    });
    let executor = JournalExecutor::start(
        fixture.authority.execution_handle(),
        observed_runtime.clone(),
        2,
        4,
    )
    .expect("race executor");
    let scan = executor.scan_ready().await.expect("race scan");
    assert_eq!(
        scan.scheduled.len(),
        2,
        "both racing ops are scheduled: {scan:?}"
    );
    assert!(scan.scheduled.contains(&accepted_resize.operation.id));
    assert!(scan.scheduled.contains(&stop_id));
    let report = executor.shutdown().await.expect("race shutdown");
    assert_eq!(report.completed, 2);
    assert!(
        report.failures.is_empty(),
        "deterministic refusal is terminal, never ambiguous/quarantined: {report:?}"
    );
    assert!(
        observed_runtime.overlaps.lock().unwrap().is_empty(),
        "same-VM resize and stop must never overlap in runtime execute: {:?}",
        observed_runtime.overlaps.lock().unwrap()
    );
    assert_eq!(
        observed_runtime
            .max_active
            .load(std::sync::atomic::Ordering::SeqCst),
        1,
        "same-VM resize and stop must execute single-writer"
    );

    let resize = fixture
        .authority
        .operation(accepted_resize.operation.id.clone())
        .await
        .expect("resize entry");
    assert_eq!(resize.operation.status, OperationStatus::Failed);
    assert!(resize.recovery_assessment.is_none());
    assert_eq!(
        resize.error,
        Some(serde_json::json!({"code": "RESIZE_VM_NOT_RUNNING"})),
        "accepted stop intent must fence the racing online resize closed"
    );
    let stop = fixture
        .authority
        .operation(stop_id)
        .await
        .expect("stop entry");
    assert_eq!(stop.operation.status, OperationStatus::Succeeded);

    assert!(
        h.controller.resize_calls.lock().unwrap().is_empty(),
        "fenced resize must not grow backing storage"
    );
    assert!(
        h.controller.destroy_calls.lock().unwrap().is_empty(),
        "fenced resize must not destroy/truncate backing storage"
    );
    assert!(
        h.adapter.resize_disk_calls.lock().unwrap().is_empty(),
        "fenced resize must not touch the guest device"
    );
    assert!(h.adapter.lifecycle_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.pause_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get(ONLINE_RESIZE_VM)
            .map(String::as_str),
        Some("Stopped"),
        "the serialized stop must be the only lifecycle transition"
    );
    assert_eq!(
        session_identities(&h.controller),
        sessions_before,
        "session snapshot guard: stop race must not close/reopen/detach the mock session"
    );
    assert!(resize_events(&fixture.authority, &resize.operation.id)
        .await
        .is_empty());
    let resumed = JournalExecutor::start(
        fixture.authority.execution_handle(),
        h.runtime.clone(),
        1,
        4,
    )
    .expect("post-race executor");
    let scan = resumed.scan_ready().await.expect("post-race scan");
    assert!(scan.scheduled.is_empty());
    assert!(scan.inspect_required.is_empty());
    assert!(scan.quarantined.is_empty());
    resumed.shutdown().await.expect("post-race shutdown");
    fixture.finish().await;
}

#[tokio::test]
async fn online_resize_refuses_evidence_and_malformed_fields_before_side_effects() {
    use chv_agent_runtime_ch::core_runtime::ResizeAttachmentEvidence;
    let evidence_cases: Vec<(&str, ResizeAttachmentEvidence, Option<&str>, RuntimeFailure)> = vec![
        (
            "generic Attached evidence",
            ResizeAttachmentEvidence::Attached {
                vm_id: ONLINE_RESIZE_VM.to_owned(),
                desired_power_state: Some("Running".to_owned()),
                observed_power_state: Some("Running".to_owned()),
            },
            Some(ONLINE_RESIZE_VM),
            RuntimeFailure::ResizeAttachmentMismatch,
        ),
        (
            "wrong attachment id",
            online_attached_evidence(
                ONLINE_RESIZE_VM,
                "disk-other",
                Some("Running"),
                Some("Running"),
            ),
            Some(ONLINE_RESIZE_VM),
            RuntimeFailure::ResizeAttachmentMismatch,
        ),
        (
            "detached volume",
            ResizeAttachmentEvidence::Detached,
            Some(ONLINE_RESIZE_VM),
            RuntimeFailure::ResizeAttachmentRequired,
        ),
        (
            "active resident handle",
            ResizeAttachmentEvidence::ActiveHandle {
                owner: ONLINE_RESIZE_VM.to_owned(),
            },
            Some(ONLINE_RESIZE_VM),
            RuntimeFailure::VolumeInUse,
        ),
        (
            "ambiguous ownership",
            ResizeAttachmentEvidence::Ambiguous {
                reason: "two owners".to_owned(),
            },
            Some(ONLINE_RESIZE_VM),
            RuntimeFailure::ResizeAttachmentAmbiguous,
        ),
        (
            "oracle refused",
            ResizeAttachmentEvidence::Refused {
                reason: "unresolved".to_owned(),
            },
            Some(ONLINE_RESIZE_VM),
            RuntimeFailure::VolumeInUse,
        ),
        (
            "requested owner disagrees with durable owner",
            online_attached_evidence(
                ONLINE_RESIZE_VM,
                ONLINE_RESIZE_ATTACHMENT,
                Some("Running"),
                Some("Running"),
            ),
            Some("vm-other"),
            RuntimeFailure::ResizeAttachmentMismatch,
        ),
        (
            "desired paused",
            online_attached_evidence(
                ONLINE_RESIZE_VM,
                ONLINE_RESIZE_ATTACHMENT,
                Some("Paused"),
                Some("Running"),
            ),
            Some(ONLINE_RESIZE_VM),
            RuntimeFailure::ResizeVmNotRunning,
        ),
        (
            "observed paused",
            online_attached_evidence(
                ONLINE_RESIZE_VM,
                ONLINE_RESIZE_ATTACHMENT,
                Some("Running"),
                Some("Paused"),
            ),
            Some(ONLINE_RESIZE_VM),
            RuntimeFailure::ResizeVmNotRunning,
        ),
        (
            "desired stopped",
            online_attached_evidence(
                ONLINE_RESIZE_VM,
                ONLINE_RESIZE_ATTACHMENT,
                Some("Stopped"),
                Some("Running"),
            ),
            Some(ONLINE_RESIZE_VM),
            RuntimeFailure::ResizeVmNotRunning,
        ),
        (
            "observed unknown",
            online_attached_evidence(
                ONLINE_RESIZE_VM,
                ONLINE_RESIZE_ATTACHMENT,
                Some("Running"),
                Some("Unknown"),
            ),
            Some(ONLINE_RESIZE_VM),
            RuntimeFailure::ResizeVmStateUnobserved,
        ),
        (
            "missing desired state",
            online_attached_evidence(
                ONLINE_RESIZE_VM,
                ONLINE_RESIZE_ATTACHMENT,
                None,
                Some("Running"),
            ),
            Some(ONLINE_RESIZE_VM),
            RuntimeFailure::ResizeVmStateUnobserved,
        ),
        (
            "missing observed state",
            online_attached_evidence(
                ONLINE_RESIZE_VM,
                ONLINE_RESIZE_ATTACHMENT,
                Some("Running"),
                None,
            ),
            Some(ONLINE_RESIZE_VM),
            RuntimeFailure::ResizeVmStateUnobserved,
        ),
    ];
    for (label, evidence, requested_vm, expected) in evidence_cases {
        let h = online_harness(evidence);
        h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
        h.controller.add_volume_session(
            ONLINE_RESIZE_VOLUME,
            ONLINE_RESIZE_VM,
            ONLINE_RESIZE_ATTACHMENT,
        );
        let result = execute_resize(
            &h,
            ONLINE_RESIZE_VOLUME,
            online_resize_command(
                ONLINE_RESIZE_VOLUME,
                requested_vm,
                Some(ONLINE_RESIZE_ATTACHMENT),
            ),
        )
        .await;
        assert!(
            matches!(result, Err(ref failure) if std::mem::discriminant(failure) == std::mem::discriminant(&expected)),
            "{label}: expected {expected:?}, got {result:?}"
        );
        assert!(
            h.controller.resize_calls.lock().unwrap().is_empty(),
            "{label}: must refuse before stord"
        );
        assert!(
            h.adapter.resize_disk_calls.lock().unwrap().is_empty(),
            "{label}: must never reach device resize"
        );
        assert!(
            h.adapter.lifecycle_calls.lock().unwrap().is_empty(),
            "{label}: must not touch VMM lifecycle"
        );
    }

    let valid_evidence = online_attached_evidence(
        ONLINE_RESIZE_VM,
        ONLINE_RESIZE_ATTACHMENT,
        Some("Running"),
        Some("Running"),
    );
    let malformed: Vec<(&str, MutationCommand)> = vec![
        (
            "online missing attachment_id",
            online_resize_command(ONLINE_RESIZE_VOLUME, Some(ONLINE_RESIZE_VM), None),
        ),
        (
            "online empty attachment_id",
            online_resize_command(ONLINE_RESIZE_VOLUME, Some(ONLINE_RESIZE_VM), Some("")),
        ),
        (
            "online unsafe attachment_id",
            online_resize_command(
                ONLINE_RESIZE_VOLUME,
                Some(ONLINE_RESIZE_VM),
                Some("../disk"),
            ),
        ),
        (
            "online missing attached_vm_id",
            online_resize_command(ONLINE_RESIZE_VOLUME, None, Some(ONLINE_RESIZE_ATTACHMENT)),
        ),
        (
            "offline with attachment_id",
            MutationCommand::ResizeVolume {
                volume_id: VolumeId::new(ONLINE_RESIZE_VOLUME).unwrap(),
                source_generation: ResourceVersion::new(3).unwrap(),
                expected_generation: ResourceVersion::new(3).unwrap(),
                backend_class: "local".to_owned(),
                size_bytes: 8192,
                current_size_bytes: 4096,
                image_type: Some("raw".to_owned()),
                migratable: Some(true),
                nfs_mount_path: None,
                nfs_fsid: None,
                owner_id: "u-operator".to_owned(),
                volume_kind: "data".to_owned(),
                attached_vm_id: Some(VmId::new(ONLINE_RESIZE_VM).unwrap()),
                online: false,
                attachment_id: Some(ONLINE_RESIZE_ATTACHMENT.to_owned()),
            },
        ),
        ("online shrink", {
            let mut command = online_resize_command(
                ONLINE_RESIZE_VOLUME,
                Some(ONLINE_RESIZE_VM),
                Some(ONLINE_RESIZE_ATTACHMENT),
            );
            if let MutationCommand::ResizeVolume { size_bytes, .. } = &mut command {
                *size_bytes = 4096;
            }
            command
        }),
        ("online qcow2", {
            let mut command = online_resize_command(
                ONLINE_RESIZE_VOLUME,
                Some(ONLINE_RESIZE_VM),
                Some(ONLINE_RESIZE_ATTACHMENT),
            );
            if let MutationCommand::ResizeVolume { image_type, .. } = &mut command {
                *image_type = Some("qcow2".to_owned());
            }
            command
        }),
        ("online with nfs fields", {
            let mut command = online_resize_command(
                ONLINE_RESIZE_VOLUME,
                Some(ONLINE_RESIZE_VM),
                Some(ONLINE_RESIZE_ATTACHMENT),
            );
            if let MutationCommand::ResizeVolume { nfs_mount_path, .. } = &mut command {
                *nfs_mount_path = Some("/mnt/chv-shared".to_owned());
            }
            command
        }),
    ];
    for (label, command) in malformed {
        let h = online_harness(valid_evidence.clone());
        h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
        h.controller.add_volume_session(
            ONLINE_RESIZE_VOLUME,
            ONLINE_RESIZE_VM,
            ONLINE_RESIZE_ATTACHMENT,
        );
        let result = execute_resize(&h, ONLINE_RESIZE_VOLUME, command).await;
        assert!(
            matches!(result, Err(RuntimeFailure::InvalidRequest)),
            "{label}: expected InvalidRequest, got {result:?}"
        );
        assert!(h.controller.resize_calls.lock().unwrap().is_empty());
        assert!(h.adapter.resize_disk_calls.lock().unwrap().is_empty());
    }

    // Online non-local class remains Unsupported before stord.
    let mut non_local = online_resize_command(
        ONLINE_RESIZE_VOLUME,
        Some(ONLINE_RESIZE_VM),
        Some(ONLINE_RESIZE_ATTACHMENT),
    );
    if let MutationCommand::ResizeVolume { backend_class, .. } = &mut non_local {
        *backend_class = "lvm".to_owned();
    }
    let h = online_harness(valid_evidence.clone());
    h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
    let result = execute_resize(&h, ONLINE_RESIZE_VOLUME, non_local).await;
    assert!(matches!(result, Err(RuntimeFailure::Unsupported)));
    assert!(h.controller.resize_calls.lock().unwrap().is_empty());

    // Generation mismatch refuses before any side effect.
    let h = harness_with(|rt| {
        rt.with_volume_in_use(Arc::new(StaticResizeEvidence(valid_evidence.clone())))
            .with_volume_generation(Arc::new(StaticVolumeGeneration(Some(4))))
    });
    h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
    let result = execute_resize(
        &h,
        ONLINE_RESIZE_VOLUME,
        online_resize_command(
            ONLINE_RESIZE_VOLUME,
            Some(ONLINE_RESIZE_VM),
            Some(ONLINE_RESIZE_ATTACHMENT),
        ),
    )
    .await;
    assert!(matches!(
        result,
        Err(RuntimeFailure::VolumeGenerationMismatch)
    ));
    assert!(h.controller.resize_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resize_disk_calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn online_resize_validates_authority_and_vmm_reachability_before_side_effects() {
    let command = || {
        online_resize_command(
            ONLINE_RESIZE_VOLUME,
            Some(ONLINE_RESIZE_VM),
            Some(ONLINE_RESIZE_ATTACHMENT),
        )
    };
    let evidence = online_attached_evidence(
        ONLINE_RESIZE_VM,
        ONLINE_RESIZE_ATTACHMENT,
        Some("Running"),
        Some("Running"),
    );

    // Missing bound Core authority: durable step evidence cannot be written.
    let h = online_harness(evidence.clone());
    h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
    h.controller.add_volume_session(
        ONLINE_RESIZE_VOLUME,
        ONLINE_RESIZE_VM,
        ONLINE_RESIZE_ATTACHMENT,
    );
    let result = execute_resize(&h, ONLINE_RESIZE_VOLUME, command()).await;
    assert!(
        matches!(result, Err(RuntimeFailure::RuntimeUnavailable)),
        "missing Core authority must fail closed before stord, got {result:?}"
    );
    assert!(h.controller.resize_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resize_disk_calls.lock().unwrap().is_empty());

    // Authority VM observed state must be strictly Running.
    let fixture = OnlineAuthority::running().await;
    let h = online_harness(evidence.clone());
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
    h.controller.add_volume_session(
        ONLINE_RESIZE_VOLUME,
        ONLINE_RESIZE_VM,
        ONLINE_RESIZE_ATTACHMENT,
    );
    fixture
        .authority
        .persist_observed_vm_state(
            VmId::new(ONLINE_RESIZE_VM).unwrap(),
            ObservedPowerState::Paused,
        )
        .await
        .unwrap();
    let result = execute_resize(&h, ONLINE_RESIZE_VOLUME, command()).await;
    assert!(
        matches!(result, Err(RuntimeFailure::ResizeVmNotRunning)),
        "authority observed Paused must refuse, got {result:?}"
    );
    assert!(h.controller.resize_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resize_disk_calls.lock().unwrap().is_empty());
    fixture
        .authority
        .persist_observed_vm_state(
            VmId::new(ONLINE_RESIZE_VM).unwrap(),
            ObservedPowerState::Unknown,
        )
        .await
        .unwrap();
    let result = execute_resize(&h, ONLINE_RESIZE_VOLUME, command()).await;
    assert!(matches!(
        result,
        Err(RuntimeFailure::ResizeVmStateUnobserved)
    ));
    assert!(h.controller.resize_calls.lock().unwrap().is_empty());
    fixture.finish().await;

    // Authority VM desired Paused while observed Running must refuse.
    let fixture = OnlineAuthority::running().await;
    let h = online_harness(evidence.clone());
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
    h.controller.add_volume_session(
        ONLINE_RESIZE_VOLUME,
        ONLINE_RESIZE_VM,
        ONLINE_RESIZE_ATTACHMENT,
    );
    let vm_id = VmId::new(ONLINE_RESIZE_VM).unwrap();
    let vm_version = fixture
        .authority
        .vm(vm_id.clone())
        .await
        .unwrap()
        .resource_version;
    fixture
        .authority
        .submit(online_seed_submission(
            MutationCommand::PauseVm { vm_id },
            "online-pause-vm",
            "online-pause-vm-key",
            Some(vm_version),
        ))
        .await
        .unwrap();
    let result = execute_resize(&h, ONLINE_RESIZE_VOLUME, command()).await;
    assert!(matches!(result, Err(RuntimeFailure::ResizeVmNotRunning)));
    assert!(h.controller.resize_calls.lock().unwrap().is_empty());
    fixture.finish().await;

    // Authority VM missing.
    let fixture = OnlineAuthority::running().await;
    let h = harness_with(|rt| {
        rt.with_volume_in_use(Arc::new(StaticResizeEvidence(online_attached_evidence(
            "vm-ghost",
            ONLINE_RESIZE_ATTACHMENT,
            Some("Running"),
            Some("Running"),
        ))))
    });
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    let result = execute_resize(
        &h,
        ONLINE_RESIZE_VOLUME,
        online_resize_command(
            ONLINE_RESIZE_VOLUME,
            Some("vm-ghost"),
            Some(ONLINE_RESIZE_ATTACHMENT),
        ),
    )
    .await;
    assert!(matches!(result, Err(RuntimeFailure::ResizeVmNotFound)));
    assert!(h.controller.resize_calls.lock().unwrap().is_empty());
    fixture.finish().await;

    // VMM not Running / missing / unreachable.
    for (label, seed, arm_error, expected) in [
        ("vmm paused", true, None, RuntimeFailure::ResizeVmNotRunning),
        ("vmm missing", false, None, RuntimeFailure::ResizeVmNotFound),
        (
            "vmm unreachable",
            true,
            Some(ChvError::Internal {
                reason: "vmm socket unavailable".to_owned(),
            }),
            RuntimeFailure::ResizeVmNotRunning,
        ),
    ] {
        let fixture = OnlineAuthority::running().await;
        let h = online_harness(evidence.clone());
        h.runtime
            .bind_migration_authority(fixture.authority.clone())
            .await;
        if seed {
            h.adapter.seed_vm(
                ONLINE_RESIZE_VM,
                if label == "vmm paused" {
                    "Paused"
                } else {
                    "Running"
                },
            );
        }
        if let Some(error) = arm_error {
            h.adapter.fail_next_vm_info_with(error);
        }
        h.controller.add_volume_session(
            ONLINE_RESIZE_VOLUME,
            ONLINE_RESIZE_VM,
            ONLINE_RESIZE_ATTACHMENT,
        );
        let result = execute_resize(&h, ONLINE_RESIZE_VOLUME, command()).await;
        assert!(
            matches!(result, Err(ref failure) if std::mem::discriminant(failure) == std::mem::discriminant(&expected)),
            "{label}: expected {expected:?}, got {result:?}"
        );
        assert!(
            h.controller.resize_calls.lock().unwrap().is_empty(),
            "{label}: must refuse before stord"
        );
        assert!(
            h.adapter.resize_disk_calls.lock().unwrap().is_empty(),
            "{label}: must refuse before device resize"
        );
        fixture.finish().await;
    }
}

// -------------------------------------------------------------------------
// Row 4: Core-managed VM snapshot restore
// -------------------------------------------------------------------------

use chv_agent_runtime_ch::restore_marker::{
    marker_path, read_marker, write_marker, RestoreMarker, RestorePhase,
};

fn restore_config(h: &Harness, vm_id: &str) -> serde_json::Value {
    restore_config_with_compute(h, vm_id, 1, 1024)
}

fn restore_config_with_compute(
    h: &Harness,
    vm_id: &str,
    boot_vcpus: u32,
    memory_bytes: u64,
) -> serde_json::Value {
    let vm_dir = vm_dir_path(h, vm_id);
    serde_json::json!({
        "cpus": { "boot_vcpus": boot_vcpus, "max_vcpus": boot_vcpus },
        "memory": { "size": memory_bytes },
        "payload": { "kernel": "/kernel" },
        "disks": [],
        "net": [],
        "serial": {
            "mode": "Socket",
            "socket": vm_dir.join("serial.sock").to_string_lossy(),
        },
        "console": { "mode": "Off" },
    })
}

fn seed_snapshot_restore(h: &Harness, vm_id: &str, artifact: &str) -> PathBuf {
    seed_snapshot_restore_with_config(h, vm_id, artifact, restore_config(h, vm_id))
}

fn seed_snapshot_restore_with_config(
    h: &Harness,
    vm_id: &str,
    artifact: &str,
    config: serde_json::Value,
) -> PathBuf {
    let vm_dir = vm_dir_path(h, vm_id);
    let snapshot_dir = vm_dir.join("snapshots").join(artifact);
    std::fs::create_dir_all(&snapshot_dir).expect("snapshot dir");
    std::fs::write(
        vm_config_file(&vm_dir),
        serde_json::to_vec(&config).unwrap(),
    )
    .expect("persisted config");
    std::fs::write(
        snapshot_dir.join("config.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .expect("snapshot config");
    std::fs::write(snapshot_dir.join("state.json"), br#"{"vcpus":{}}"#).expect("snapshot state");
    std::fs::write(snapshot_dir.join("memory-ranges"), b"").expect("memory ranges");
    snapshot_dir
}

fn restore_snapshot_entry(vm_id: &str, op_id: &str, snapshot_path: &str) -> OperationJournalEntry {
    entry(
        OperationKind::RestoreSnapshot,
        vm_id,
        op_id,
        envelope(MutationCommand::RestoreSnapshot {
            vm_id: VmId::new(vm_id).unwrap(),
            snapshot_path: snapshot_path.to_string(),
            expected_generation: ResourceVersion::ONE,
            restore_options: Default::default(),
        }),
    )
}

fn write_restore_marker(h: &Harness, vm_id: &str, phase: RestorePhase, path: &str) {
    let vm_dir = vm_dir_path(h, vm_id);
    write_marker(
        &vm_dir,
        &RestoreMarker {
            phase,
            snapshot_path: path.to_string(),
            restore_options: Default::default(),
        },
    )
    .expect("write restore marker");
}

fn restore_snapshot_entry_with_options(
    vm_id: &str,
    op_id: &str,
    snapshot_path: &str,
    restore_options: chv_common::restore_options::RestoreOptions,
) -> OperationJournalEntry {
    entry(
        OperationKind::RestoreSnapshot,
        vm_id,
        op_id,
        envelope(MutationCommand::RestoreSnapshot {
            vm_id: VmId::new(vm_id).unwrap(),
            snapshot_path: snapshot_path.to_string(),
            expected_generation: ResourceVersion::ONE,
            restore_options,
        }),
    )
}

fn on_demand_restore_pin(canonical_snapshot: &Path) -> chv_common::restore_pin::RestorePin {
    chv_common::restore_pin::RestorePin {
        schema_version: chv_common::restore_pin::RESTORE_PIN_SCHEMA_VERSION,
        memory_restore_mode: chv_common::restore_options::MemoryRestoreMode::OnDemand,
        canonical_snapshot_path: canonical_snapshot
            .to_str()
            .expect("utf8 canonical snapshot")
            .to_string(),
        staging_snapshot_path: None,
        canonical_artifacts: chv_agent_runtime_ch::restore_marker::fingerprint_snapshot_dir(
            canonical_snapshot,
        )
        .expect("fingerprint snapshot"),
        staging_artifacts: Vec::new(),
    }
}

#[tokio::test]
async fn restore_snapshot_forwards_explicit_options_and_records_them_in_marker() {
    use chv_common::restore_options::{MemoryRestoreMode, RestoreOptions};

    let h = harness(None);
    let vm_id = "vm-restore-options";
    let snapshot_dir = seed_snapshot_restore(&h, vm_id, "snap-1");
    let canonical = std::fs::canonicalize(&snapshot_dir).expect("canonical snapshot");
    let canonical_text = canonical.to_str().expect("utf8 snapshot").to_string();
    let options = RestoreOptions {
        prefault: Some(true),
        memory_restore_mode: Some(MemoryRestoreMode::Copy),
    };
    let result = h
        .runtime
        .execute(restore_snapshot_entry_with_options(
            vm_id,
            "op-restore-options",
            "snap-1",
            options,
        ))
        .await;
    assert!(result.is_ok(), "explicit options must restore: {result:?}");
    assert_eq!(
        h.adapter
            .restore_snapshot_fresh_options
            .lock()
            .unwrap()
            .as_slice(),
        &[options],
        "Core runtime must forward validated options to the adapter"
    );
    let marker = read_marker(&vm_dir_path(&h, vm_id))
        .expect("read marker")
        .expect("restored marker");
    assert_eq!(marker.phase, RestorePhase::RestoredPaused);
    assert_eq!(marker.snapshot_path, canonical_text);
    assert_eq!(marker.restore_options, options);
}

#[tokio::test]
async fn restore_snapshot_option_mismatch_conflicts_before_adapter_call() {
    use chv_common::restore_options::{MemoryRestoreMode, RestoreOptions};

    let h = harness(None);
    let vm_id = "vm-restore-options-mismatch";
    let snapshot_dir = seed_snapshot_restore(&h, vm_id, "snap-1");
    let canonical = std::fs::canonicalize(&snapshot_dir).expect("canonical snapshot");
    let canonical_text = canonical.to_str().expect("utf8 snapshot").to_string();
    let marker_options = RestoreOptions {
        prefault: Some(true),
        memory_restore_mode: Some(MemoryRestoreMode::Copy),
    };
    write_marker(
        &vm_dir_path(&h, vm_id),
        &RestoreMarker {
            phase: RestorePhase::RestoreIntent,
            snapshot_path: canonical_text,
            restore_options: marker_options,
        },
    )
    .expect("write marker");
    let result = h
        .runtime
        .execute(restore_snapshot_entry_with_options(
            vm_id,
            "op-restore-options-mismatch",
            "snap-1",
            RestoreOptions {
                prefault: Some(false),
                memory_restore_mode: Some(MemoryRestoreMode::OnDemand),
            },
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "changed options on recovery must fail closed with Conflict: {result:?}"
    );
    assert!(
        h.adapter
            .restore_snapshot_fresh_calls
            .lock()
            .unwrap()
            .is_empty(),
        "option mismatch must refuse before any fresh restore"
    );
}

#[tokio::test]
async fn on_demand_restore_recovery_fails_closed_on_missing_or_tampered_pin() {
    use chv_common::restore_options::{MemoryRestoreMode, RestoreOptions};

    let h = harness(None);
    let vm_id = "vm-restore-ondemand-guard";
    let snapshot_dir = seed_snapshot_restore(&h, vm_id, "snap-1");
    let canonical = std::fs::canonicalize(&snapshot_dir).expect("canonical snapshot");
    let canonical_text = canonical.to_str().expect("utf8 snapshot").to_string();
    let options = RestoreOptions {
        prefault: Some(false),
        memory_restore_mode: Some(MemoryRestoreMode::OnDemand),
    };
    let vm_dir = vm_dir_path(&h, vm_id);
    // Missing pin on a restored_paused or resuming marker must still fail
    // closed before any adapter call.
    write_marker(
        &vm_dir,
        &RestoreMarker {
            phase: RestorePhase::RestoredPaused,
            snapshot_path: canonical_text.clone(),
            restore_options: options,
        },
    )
    .expect("write marker");
    let missing = h
        .runtime
        .execute(restore_snapshot_entry_with_options(
            vm_id,
            "op-ondemand-missing-pin",
            "snap-1",
            options,
        ))
        .await;
    assert!(
        matches!(missing, Err(RuntimeFailure::Conflict)),
        "missing OnDemand pin on restored_paused must fail closed: {missing:?}"
    );
    write_marker(
        &vm_dir,
        &RestoreMarker {
            phase: RestorePhase::Resuming,
            snapshot_path: canonical_text.clone(),
            restore_options: options,
        },
    )
    .expect("write resuming marker");
    let resuming = h
        .runtime
        .execute(restore_snapshot_entry_with_options(
            vm_id,
            "op-ondemand-missing-pin-resuming",
            "snap-1",
            options,
        ))
        .await;
    assert!(
        matches!(resuming, Err(RuntimeFailure::Conflict)),
        "missing OnDemand pin on resuming must fail closed: {resuming:?}"
    );
    assert!(h
        .adapter
        .restore_snapshot_fresh_calls
        .lock()
        .unwrap()
        .is_empty());

    // Retryable restore_intent may have rolled back to no pin; a matching pin
    // remains required for RestoredPaused/Resuming but not this dead intent.
    write_marker(
        &vm_dir,
        &RestoreMarker {
            phase: RestorePhase::RestoreIntent,
            snapshot_path: canonical_text.clone(),
            restore_options: options,
        },
    )
    .expect("write intent marker");

    // Valid pin but tampered snapshot artifact: fail closed before restore.
    let pin = on_demand_restore_pin(&canonical);
    chv_agent_runtime_ch::restore_marker::write_pin(&vm_dir, &pin).expect("write restore pin");
    let original_state = std::fs::read(canonical.join("state.json")).unwrap();
    std::fs::write(canonical.join("state.json"), br#"{"tampered":true}"#)
        .expect("tamper snapshot state");
    let tampered = h
        .runtime
        .execute(restore_snapshot_entry_with_options(
            vm_id,
            "op-ondemand-tampered",
            "snap-1",
            options,
        ))
        .await;
    assert!(
        matches!(tampered, Err(RuntimeFailure::Conflict)),
        "tampered OnDemand backing artifact must fail closed: {tampered:?}"
    );
    assert!(h
        .adapter
        .restore_snapshot_fresh_calls
        .lock()
        .unwrap()
        .is_empty());

    // Restore bytes: matching pin lets the retry complete and preserves pin.
    std::fs::write(canonical.join("state.json"), &original_state).expect("restore state");
    let recovered = h
        .runtime
        .execute(restore_snapshot_entry_with_options(
            vm_id,
            "op-ondemand-recovered",
            "snap-1",
            options,
        ))
        .await;
    assert!(
        recovered.is_ok(),
        "matching OnDemand pin must allow recovery: {recovered:?}"
    );
    assert_eq!(
        chv_agent_runtime_ch::restore_marker::read_pin(&vm_dir)
            .expect("read pin")
            .as_ref(),
        Some(&pin),
        "recovery must not clear the active OnDemand pin"
    );
}

#[tokio::test]
async fn on_demand_restore_intent_missing_pin_requires_proven_dead_vmm() {
    use chv_common::restore_options::{MemoryRestoreMode, RestoreOptions};

    let h = harness(None);
    let options = RestoreOptions {
        prefault: Some(false),
        memory_restore_mode: Some(MemoryRestoreMode::OnDemand),
    };

    // With a live VMM, a missing pin on RestoreIntent still fails closed.
    let live_id = "vm-ondemand-intent-missing-live";
    let live_snapshot = seed_snapshot_restore(&h, live_id, "snap-1");
    let live_canonical = std::fs::canonicalize(&live_snapshot)
        .expect("canonical snapshot")
        .to_string_lossy()
        .into_owned();
    write_marker(
        &vm_dir_path(&h, live_id),
        &RestoreMarker {
            phase: RestorePhase::RestoreIntent,
            snapshot_path: live_canonical,
            restore_options: options,
        },
    )
    .expect("write marker");
    h.adapter.seed_vm(live_id, "Running");
    let live = h
        .runtime
        .execute(restore_snapshot_entry_with_options(
            live_id,
            "op-ondemand-intent-missing-live",
            "snap-1",
            options,
        ))
        .await;
    assert!(
        matches!(live, Err(RuntimeFailure::Conflict)),
        "live VMM with missing OnDemand pin must fail closed: {live:?}"
    );

    // With the VMM proven dead, the retryable intent is allowed to re-enter the
    // real restore path so the durable pin can be recreated.
    let dead_id = "vm-ondemand-intent-missing-dead";
    let dead_snapshot = seed_snapshot_restore(&h, dead_id, "snap-1");
    let dead_canonical = std::fs::canonicalize(&dead_snapshot)
        .expect("canonical snapshot")
        .to_string_lossy()
        .into_owned();
    write_marker(
        &vm_dir_path(&h, dead_id),
        &RestoreMarker {
            phase: RestorePhase::RestoreIntent,
            snapshot_path: dead_canonical.clone(),
            restore_options: options,
        },
    )
    .expect("write marker");
    let recovered = h
        .runtime
        .execute(restore_snapshot_entry_with_options(
            dead_id,
            "op-ondemand-intent-missing-dead",
            "snap-1",
            options,
        ))
        .await;
    assert!(
        recovered.is_ok(),
        "proven-dead RestoreIntent with missing pin must retry: {recovered:?}"
    );
    assert_eq!(
        h.adapter
            .restore_snapshot_fresh_calls
            .lock()
            .unwrap()
            .as_slice(),
        &[(
            dead_id.to_string(),
            dead_canonical,
            Some("op-ondemand-intent-missing-dead".to_string()),
        )],
        "only the proven-dead intent may reach the adapter"
    );
}

#[tokio::test]
async fn restore_snapshot_executes_fresh_restore_and_records_restored_paused_marker() {
    let h = harness(None);
    let vm_id = "vm-restore-happy";
    let snapshot_dir = seed_snapshot_restore(&h, vm_id, "snap-1");
    let canonical = std::fs::canonicalize(&snapshot_dir).expect("canonical snapshot");
    let canonical_text = canonical.to_string_lossy().into_owned();

    let result = h
        .runtime
        .execute(restore_snapshot_entry(vm_id, "op-restore-happy", "snap-1"))
        .await;
    assert!(result.is_ok(), "qualified restore must succeed: {result:?}");
    assert_eq!(result.unwrap(), None);

    assert_eq!(
        h.adapter
            .restore_snapshot_fresh_calls
            .lock()
            .unwrap()
            .clone(),
        vec![(
            vm_id.to_string(),
            canonical_text.clone(),
            Some("op-restore-happy".to_string())
        )]
    );
    assert_eq!(
        h.adapter.lifecycle_calls.lock().unwrap().clone(),
        vec![format!("restore-fresh:{vm_id}:{canonical_text}")],
        "only the fresh restore may run (no create/pause/resume/cold boot)"
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.pause_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(calls(&h.controller).is_empty());
    assert_eq!(
        h.adapter.vm_info(vm_id).await.expect("restored VM").state,
        "Paused"
    );
    assert_eq!(
        read_marker(&vm_dir_path(&h, vm_id)).unwrap(),
        Some(RestoreMarker {
            phase: RestorePhase::RestoredPaused,
            snapshot_path: canonical_text,
            restore_options: Default::default(),
        })
    );
}

async fn authority_bound_restore_fixture(vm_id: &str, compute: ComputeSpec) -> OnlineAuthority {
    let vm_id = vm_id.to_string();
    OnlineAuthority::with_seed(move |service| {
        service.set_compute_reservation_support(true);
        let mut def = definition(&vm_id, 0, 0);
        def.compute = compute;
        service
            .submit(online_seed_submission(
                MutationCommand::CreateVm {
                    definition: def.clone(),
                },
                &format!("seed-restore-authority-{vm_id}"),
                &format!("seed-restore-authority-key-{vm_id}"),
                Some(ResourceVersion::ONE),
            ))
            .expect("create restore authority VM");
        service
            .persist_observed_vm_state(&def.id, ObservedPowerState::Stopped)
            .expect("observed stopped");
    })
    .await
}

#[tokio::test]
async fn restore_snapshot_authority_bound_preserves_matching_reserved_configuration() {
    let h = harness(None);
    let vm_id = "vm-restore-reserved-ok";
    let compute = ComputeSpec::new_with_reservation(
        2,
        4096,
        None,
        None,
        Some(4),
        Some(8192),
        Some(MemoryHotplugMethod::Acpi),
    )
    .unwrap();
    let fixture = authority_bound_restore_fixture(vm_id, compute).await;
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    let mut config = restore_config_with_compute(&h, vm_id, 2, 4096);
    config["cpus"]["max_vcpus"] = serde_json::json!(4);
    config["memory"]["hotplug_method"] = serde_json::json!("Acpi");
    config["memory"]["hotplug_size"] = serde_json::json!(4096);
    let snapshot_dir = seed_snapshot_restore_with_config(&h, vm_id, "snap-1", config);
    let canonical = std::fs::canonicalize(&snapshot_dir).expect("canonical snapshot");

    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_id,
            "op-restore-reserved-ok",
            "snap-1",
        ))
        .await;
    assert!(
        result.is_ok(),
        "matching durable reservation must restore: {result:?}"
    );
    assert_eq!(
        h.adapter
            .restore_snapshot_fresh_calls
            .lock()
            .unwrap()
            .as_slice(),
        &[(
            vm_id.to_string(),
            canonical.to_string_lossy().into_owned(),
            Some("op-restore-reserved-ok".to_string()),
        )]
    );
    assert_eq!(
        read_marker(&vm_dir_path(&h, vm_id))
            .expect("read marker")
            .expect("restored marker")
            .phase,
        RestorePhase::RestoredPaused
    );
    fixture.finish().await;
}

#[tokio::test]
async fn restore_snapshot_authority_bound_restores_legacy_default_acpi_unreserved_config() {
    for (label, include_null_size) in [("absent_size", false), ("null_size", true)] {
        let h = harness(None);
        let vm_id = format!("vm-restore-legacy-acpi-{label}");
        let fixture =
            authority_bound_restore_fixture(&vm_id, ComputeSpec::new(2, 4096).unwrap()).await;
        h.runtime
            .bind_migration_authority(fixture.authority.clone())
            .await;
        let mut config = restore_config_with_compute(&h, &vm_id, 2, 4096);
        config["memory"]["hotplug_method"] = serde_json::json!("Acpi");
        if include_null_size {
            config["memory"]["hotplug_size"] = serde_json::Value::Null;
        }
        let snapshot_dir = seed_snapshot_restore_with_config(&h, &vm_id, "snap-1", config);
        let canonical = std::fs::canonicalize(&snapshot_dir).expect("canonical snapshot");

        let result = h
            .runtime
            .execute(restore_snapshot_entry(
                &vm_id,
                &format!("op-restore-legacy-acpi-{label}"),
                "snap-1",
            ))
            .await;
        assert!(
            result.is_ok(),
            "{label}: legacy default ACPI unreserved config must restore: {result:?}"
        );
        assert_eq!(
            h.adapter
                .restore_snapshot_fresh_calls
                .lock()
                .unwrap()
                .as_slice(),
            &[(
                vm_id.clone(),
                canonical.to_string_lossy().into_owned(),
                Some(format!("op-restore-legacy-acpi-{label}")),
            )]
        );
        assert_eq!(
            read_marker(&vm_dir_path(&h, &vm_id))
                .expect("read marker")
                .expect("restored marker")
                .phase,
            RestorePhase::RestoredPaused
        );
        fixture.finish().await;
    }
}

#[tokio::test]
async fn restore_snapshot_authority_bound_refuses_reservation_mismatch_without_side_effects() {
    // Durable definition reserved; persisted/snapshot config tries to strip
    // (unreserved) or alter the ceiling.
    for (label, persisted_patch) in [
        ("stripped", None),
        (
            "altered_ceiling",
            Some(serde_json::json!({
                "max_vcpus": 4,
                "hotplug_method": "Acpi",
                "hotplug_size": 2048
            })),
        ),
    ] {
        let h = harness(None);
        let vm_id = format!("vm-restore-reserved-mismatch-{label}");
        let compute = ComputeSpec::new_with_reservation(
            2,
            4096,
            None,
            None,
            Some(4),
            Some(8192),
            Some(MemoryHotplugMethod::Acpi),
        )
        .unwrap();
        let fixture = authority_bound_restore_fixture(&vm_id, compute).await;
        h.runtime
            .bind_migration_authority(fixture.authority.clone())
            .await;
        let mut config = restore_config_with_compute(&h, &vm_id, 2, 4096);
        match persisted_patch {
            None => {}
            Some(patch) => {
                config["cpus"]["max_vcpus"] = patch["max_vcpus"].clone();
                config["memory"]["hotplug_method"] = patch["hotplug_method"].clone();
                config["memory"]["hotplug_size"] = patch["hotplug_size"].clone();
            }
        }
        let _ = seed_snapshot_restore_with_config(&h, &vm_id, "snap-1", config);
        let result = h
            .runtime
            .execute(restore_snapshot_entry(
                &vm_id,
                &format!("op-restore-reserved-mismatch-{label}"),
                "snap-1",
            ))
            .await;
        assert!(
            matches!(result, Err(RuntimeFailure::InvalidRequest)),
            "{label}: durable reservation mismatch must fail closed: {result:?}"
        );
        assert!(
            h.adapter
                .restore_snapshot_fresh_calls
                .lock()
                .unwrap()
                .is_empty(),
            "{label}: mismatch must precede adapter restore"
        );
        assert!(
            read_marker(&vm_dir_path(&h, &vm_id))
                .expect("read marker")
                .is_none(),
            "{label}: mismatch must not write a restore marker"
        );
        fixture.finish().await;
    }

    // Durable definition unreserved; persisted config cannot gain a
    // reservation even when snapshot and persisted agree with each other.
    let h = harness(None);
    let vm_id = "vm-restore-unreserved-gain";
    let fixture = authority_bound_restore_fixture(vm_id, ComputeSpec::new(2, 4096).unwrap()).await;
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    let mut config = restore_config_with_compute(&h, vm_id, 2, 4096);
    config["cpus"]["max_vcpus"] = serde_json::json!(4);
    let _ = seed_snapshot_restore_with_config(&h, vm_id, "snap-1", config);
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_id,
            "op-restore-unreserved-gain",
            "snap-1",
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::InvalidRequest)),
        "unreserved definition must not gain reservation on restore: {result:?}"
    );
    assert!(h
        .adapter
        .restore_snapshot_fresh_calls
        .lock()
        .unwrap()
        .is_empty());
    assert!(read_marker(&vm_dir_path(&h, vm_id))
        .expect("read marker")
        .is_none());
    fixture.finish().await;
}

#[tokio::test]
async fn restore_snapshot_authority_bound_refuses_missing_durable_definition() {
    let h = harness(None);
    let vm_id = "vm-restore-authority-missing";
    let fixture = OnlineAuthority::with_seed(|_| {}).await;
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    let _ = seed_snapshot_restore(&h, vm_id, "snap-1");
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_id,
            "op-restore-authority-missing",
            "snap-1",
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::InvalidRequest)),
        "missing durable definition must fail closed: {result:?}"
    );
    assert!(h
        .adapter
        .restore_snapshot_fresh_calls
        .lock()
        .unwrap()
        .is_empty());
    assert!(read_marker(&vm_dir_path(&h, vm_id))
        .expect("read marker")
        .is_none());
    fixture.finish().await;
}

#[tokio::test]
async fn restore_snapshot_accepts_authorized_absolute_snapshot_path() {
    let h = harness(None);
    let vm_id = "vm-restore-abs";
    let snapshot_dir = seed_snapshot_restore(&h, vm_id, "snap-abs");
    let canonical = std::fs::canonicalize(&snapshot_dir).expect("canonical snapshot");
    let requested = snapshot_dir.to_string_lossy().into_owned();

    let result = h
        .runtime
        .execute(restore_snapshot_entry(vm_id, "op-restore-abs", &requested))
        .await;
    assert!(
        result.is_ok(),
        "absolute confined path must succeed: {result:?}"
    );
    assert_eq!(
        h.adapter.restore_snapshot_fresh_calls.lock().unwrap()[0].1,
        canonical.to_string_lossy()
    );
    assert_eq!(
        read_marker(&vm_dir_path(&h, vm_id)).unwrap(),
        Some(RestoreMarker {
            phase: RestorePhase::RestoredPaused,
            snapshot_path: canonical.to_string_lossy().into_owned(),
            restore_options: Default::default(),
        })
    );
}

#[tokio::test]
async fn restore_snapshot_refuses_kind_and_subject_mismatches_before_side_effects() {
    let h = harness(None);
    let vm_id = "vm-restore-mismatch";
    let _ = seed_snapshot_restore(&h, vm_id, "snap-1");

    // Wrong command variant for the kind.
    let wrong_command = entry(
        OperationKind::RestoreSnapshot,
        vm_id,
        "op-restore-wrong-command",
        envelope(MutationCommand::SnapshotVm {
            vm_id: VmId::new(vm_id).unwrap(),
            snapshot_name: "snap-1".to_string(),
        }),
    );
    let result = h.runtime.execute(wrong_command).await;
    assert!(matches!(result, Err(RuntimeFailure::InvalidRequest)));

    // Journal subject disagrees with the command VM.
    let wrong_subject = entry(
        OperationKind::RestoreSnapshot,
        "vm-other-subject",
        "op-restore-wrong-subject",
        envelope(MutationCommand::RestoreSnapshot {
            vm_id: VmId::new(vm_id).unwrap(),
            snapshot_path: "snap-1".to_string(),
            expected_generation: ResourceVersion::ONE,
            restore_options: Default::default(),
        }),
    );
    let result = h.runtime.execute(wrong_subject).await;
    assert!(matches!(result, Err(RuntimeFailure::InvalidRequest)));

    // Unsafe VM id in the command.
    let unsafe_vm = entry(
        OperationKind::RestoreSnapshot,
        "..",
        "op-restore-unsafe-vm",
        envelope(MutationCommand::RestoreSnapshot {
            vm_id: VmId::new("..").unwrap(),
            snapshot_path: "snap-1".to_string(),
            expected_generation: ResourceVersion::ONE,
            restore_options: Default::default(),
        }),
    );
    let result = h.runtime.execute(unsafe_vm).await;
    assert!(matches!(result, Err(RuntimeFailure::InvalidRequest)));

    assert!(h
        .adapter
        .restore_snapshot_fresh_calls
        .lock()
        .unwrap()
        .is_empty());
    assert!(calls(&h.controller).is_empty());
    assert_eq!(read_marker(&vm_dir_path(&h, vm_id)).unwrap(), None);
}

#[tokio::test]
async fn restore_snapshot_refuses_unconfined_or_missing_artifacts_before_side_effects() {
    let h = harness(None);

    // No VM runtime/snapshot root at all.
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            "vm-artifact-no-root",
            "op-artifact-no-root",
            "snap-1",
        ))
        .await;
    assert!(matches!(result, Err(RuntimeFailure::InvalidRequest)));
    assert_eq!(
        read_marker(&vm_dir_path(&h, "vm-artifact-no-root")).unwrap(),
        None
    );

    // Traversal request.
    let vm_id = "vm-artifact-traversal";
    let _ = seed_snapshot_restore(&h, vm_id, "snap-1");
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_id,
            "op-artifact-traversal",
            "../vm-artifact-traversal",
        ))
        .await;
    assert!(matches!(result, Err(RuntimeFailure::InvalidRequest)));
    assert_eq!(read_marker(&vm_dir_path(&h, vm_id)).unwrap(), None);

    // Absolute path outside the VM snapshot root.
    let outside = h.runtime_dir.join("outside-snapshot");
    std::fs::create_dir_all(&outside).unwrap();
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_id,
            "op-artifact-outside",
            &outside.to_string_lossy(),
        ))
        .await;
    assert!(matches!(result, Err(RuntimeFailure::InvalidRequest)));
    assert_eq!(read_marker(&vm_dir_path(&h, vm_id)).unwrap(), None);

    // Leaf symlink.
    let vm_symlink = "vm-artifact-leaf-symlink";
    let real = seed_snapshot_restore(&h, vm_symlink, "real-snap");
    let link = vm_dir_path(&h, vm_symlink)
        .join("snapshots")
        .join("link-snap");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_symlink,
            "op-artifact-leaf-symlink",
            "link-snap",
        ))
        .await;
    assert!(matches!(result, Err(RuntimeFailure::InvalidRequest)));
    assert_eq!(read_marker(&vm_dir_path(&h, vm_symlink)).unwrap(), None);

    // Missing/invalid required artifacts.
    type SnapshotDirMutator = fn(&PathBuf);
    let cases: [(&str, SnapshotDirMutator); 9] = [
        ("vm-artifact-missing-config", |dir| {
            std::fs::remove_file(dir.join("config.json")).unwrap();
        }),
        ("vm-artifact-config-symlink", |dir| {
            std::fs::remove_file(dir.join("config.json")).unwrap();
            std::os::unix::fs::symlink("/etc/hostname", dir.join("config.json")).unwrap();
        }),
        ("vm-artifact-config-invalid-json", |dir| {
            std::fs::write(dir.join("config.json"), b"{not-json").unwrap();
        }),
        ("vm-artifact-config-empty", |dir| {
            std::fs::write(dir.join("config.json"), b"   ").unwrap();
        }),
        ("vm-artifact-missing-state", |dir| {
            std::fs::remove_file(dir.join("state.json")).unwrap();
        }),
        ("vm-artifact-invalid-state", |dir| {
            std::fs::write(dir.join("state.json"), b"not json").unwrap();
        }),
        ("vm-artifact-null-state", |dir| {
            std::fs::write(dir.join("state.json"), b"null").unwrap();
        }),
        ("vm-artifact-missing-memory-ranges", |dir| {
            std::fs::remove_file(dir.join("memory-ranges")).unwrap();
        }),
        ("vm-artifact-memory-ranges-dir", |dir| {
            std::fs::remove_file(dir.join("memory-ranges")).unwrap();
            std::fs::create_dir(dir.join("memory-ranges")).unwrap();
        }),
    ];
    for (vm_case, mutate) in cases {
        let snapshot_dir = seed_snapshot_restore(&h, vm_case, "snap-1");
        mutate(&snapshot_dir);
        let result = h
            .runtime
            .execute(restore_snapshot_entry(
                vm_case,
                &format!("op-{vm_case}"),
                "snap-1",
            ))
            .await;
        assert!(
            matches!(result, Err(RuntimeFailure::InvalidRequest)),
            "{vm_case} must fail closed as InvalidRequest, got {result:?}"
        );
        assert_eq!(
            read_marker(&vm_dir_path(&h, vm_case)).unwrap(),
            None,
            "{vm_case} must not write a restore marker"
        );
    }

    // Snapshot root symlink is refused too.
    let vm_root_symlink = "vm-artifact-root-symlink";
    let _ = seed_snapshot_restore(&h, vm_root_symlink, "snap-1");
    let snapshots_root = vm_dir_path(&h, vm_root_symlink).join("snapshots");
    let moved = vm_dir_path(&h, vm_root_symlink).join("snapshots-real");
    std::fs::rename(&snapshots_root, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &snapshots_root).unwrap();
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_root_symlink,
            "op-root-symlink",
            "snap-1",
        ))
        .await;
    assert!(matches!(result, Err(RuntimeFailure::InvalidRequest)));
    assert_eq!(
        read_marker(&vm_dir_path(&h, vm_root_symlink)).unwrap(),
        None
    );

    assert!(
        h.adapter
            .restore_snapshot_fresh_calls
            .lock()
            .unwrap()
            .is_empty(),
        "invalid artifacts must never reach the hypervisor"
    );
    assert!(calls(&h.controller).is_empty());
}

#[tokio::test]
async fn restore_snapshot_refuses_cross_vm_or_tampered_snapshot_config_before_side_effects() {
    let h = harness(None);

    let mutate_snapshot_config =
        |vm_id: &str,
         snapshot_dir: &PathBuf,
         mutate: &dyn Fn(&Harness, &str, &mut serde_json::Value)| {
            let persisted_path = vm_config_file(&vm_dir_path(&h, vm_id));
            let persisted_before = std::fs::read(&persisted_path).unwrap();
            let mut config: serde_json::Value =
                serde_json::from_slice(&std::fs::read(snapshot_dir.join("config.json")).unwrap())
                    .unwrap();
            mutate(&h, vm_id, &mut config);
            std::fs::write(
                snapshot_dir.join("config.json"),
                serde_json::to_vec(&config).unwrap(),
            )
            .unwrap();
            // Cross-checking is read-only: the authorized persisted config must
            // stay byte-identical across every refusal.
            assert_eq!(std::fs::read(&persisted_path).unwrap(), persisted_before);
        };

    // Cross-VM / unauthorized disk path.
    let vm_cross = "vm-config-cross-vm";
    let snap_cross = seed_snapshot_restore(&h, vm_cross, "snap-1");
    mutate_snapshot_config(vm_cross, &snap_cross, &|_h, _vm, config| {
        config["disks"] = serde_json::json!([
            { "path": "/var/lib/chv/vms/vm-other/disk.img" }
        ]);
    });
    let result = h
        .runtime
        .execute(restore_snapshot_entry(vm_cross, "op-cross-vm", "snap-1"))
        .await;
    assert!(matches!(result, Err(RuntimeFailure::BootSnapshotMismatch)));
    assert_eq!(read_marker(&vm_dir_path(&h, vm_cross)).unwrap(), None);

    // Tampered boot kernel path.
    let vm_kernel = "vm-config-tampered-kernel";
    let snap_kernel = seed_snapshot_restore(&h, vm_kernel, "snap-1");
    mutate_snapshot_config(vm_kernel, &snap_kernel, &|_h, _vm, config| {
        config["payload"] = serde_json::json!({ "kernel": "/tampered/kernel" });
    });
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_kernel,
            "op-tampered-kernel",
            "snap-1",
        ))
        .await;
    assert!(matches!(result, Err(RuntimeFailure::BootSnapshotMismatch)));
    assert_eq!(read_marker(&vm_dir_path(&h, vm_kernel)).unwrap(), None);

    // Disk path set mismatch (snapshot dropped an authorized disk).
    let vm_disk_set = "vm-config-disk-set";
    let snap_disk_set = seed_snapshot_restore(&h, vm_disk_set, "snap-1");
    let persisted_path = vm_config_file(&vm_dir_path(&h, vm_disk_set));
    let mut persisted: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&persisted_path).unwrap()).unwrap();
    let disk_path = vm_dir_path(&h, vm_disk_set)
        .join("disk.img")
        .to_string_lossy()
        .into_owned();
    persisted["disks"] = serde_json::json!([{ "path": disk_path }]);
    std::fs::write(&persisted_path, serde_json::to_vec(&persisted).unwrap()).unwrap();
    let result = h
        .runtime
        .execute(restore_snapshot_entry(vm_disk_set, "op-disk-set", "snap-1"))
        .await;
    assert!(matches!(result, Err(RuntimeFailure::BootSnapshotMismatch)));
    assert_eq!(read_marker(&vm_dir_path(&h, vm_disk_set)).unwrap(), None);
    let _ = snap_disk_set;

    // Serial transport mismatch.
    let vm_serial = "vm-config-serial-mismatch";
    let snap_serial = seed_snapshot_restore(&h, vm_serial, "snap-1");
    mutate_snapshot_config(vm_serial, &snap_serial, &|_h, _vm, config| {
        config["serial"] = serde_json::json!({ "mode": "Off" });
    });
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_serial,
            "op-serial-mismatch",
            "snap-1",
        ))
        .await;
    assert!(matches!(result, Err(RuntimeFailure::BootSnapshotMismatch)));
    assert_eq!(read_marker(&vm_dir_path(&h, vm_serial)).unwrap(), None);

    // Unauthorized vsock device addition.
    let vm_vsock = "vm-config-vsock-mismatch";
    let snap_vsock = seed_snapshot_restore(&h, vm_vsock, "snap-1");
    let vsock_socket = vm_dir_path(&h, vm_vsock)
        .join("vsock.sock")
        .to_string_lossy()
        .into_owned();
    mutate_snapshot_config(vm_vsock, &snap_vsock, &move |_h, _vm, config| {
        config["vsock"] = serde_json::json!({ "cid": 3, "socket": vsock_socket });
    });
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_vsock,
            "op-vsock-mismatch",
            "snap-1",
        ))
        .await;
    assert!(matches!(result, Err(RuntimeFailure::BootSnapshotMismatch)));
    assert_eq!(read_marker(&vm_dir_path(&h, vm_vsock)).unwrap(), None);

    assert!(
        h.adapter
            .restore_snapshot_fresh_calls
            .lock()
            .unwrap()
            .is_empty(),
        "tampered snapshot configs must never reach the hypervisor"
    );
    assert!(calls(&h.controller).is_empty());
}

#[tokio::test]
async fn restore_snapshot_retry_re_restores_from_restore_intent_and_is_idempotent_when_paused() {
    let h = harness(None);
    let vm_id = "vm-restore-retry";
    let snapshot_dir = seed_snapshot_restore(&h, vm_id, "snap-1");
    let canonical = std::fs::canonicalize(&snapshot_dir).unwrap();
    let canonical_text = canonical.to_string_lossy().into_owned();
    write_restore_marker(&h, vm_id, RestorePhase::RestoreIntent, &canonical_text);

    // The mock has no runtime entry -> dead VMM -> safely re-restore from the
    // marker's confined path (never cold-boot/create).
    let result = h
        .runtime
        .execute(restore_snapshot_entry(vm_id, "op-restore-retry", "snap-1"))
        .await;
    assert!(
        result.is_ok(),
        "restore_intent retry must succeed: {result:?}"
    );
    assert_eq!(
        h.adapter
            .restore_snapshot_fresh_calls
            .lock()
            .unwrap()
            .clone(),
        vec![(
            vm_id.to_string(),
            canonical_text.clone(),
            Some("op-restore-retry".to_string())
        )]
    );
    assert_eq!(
        read_marker(&vm_dir_path(&h, vm_id)).unwrap(),
        Some(RestoreMarker {
            phase: RestorePhase::RestoredPaused,
            snapshot_path: canonical_text.clone(),
            restore_options: Default::default(),
        })
    );
    assert_eq!(h.adapter.vm_info(vm_id).await.unwrap().state, "Paused");
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.pause_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());

    // Replaying the completed restore while the VMM is live and Paused is an
    // idempotent success with no second hypervisor restore.
    let retry = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_id,
            "op-restore-retry-2",
            "snap-1",
        ))
        .await;
    assert!(
        retry.is_ok(),
        "paused restored retry must be idempotent: {retry:?}"
    );
    assert_eq!(
        h.adapter.restore_snapshot_fresh_calls.lock().unwrap().len(),
        1
    );
    assert_eq!(
        read_marker(&vm_dir_path(&h, vm_id)).unwrap(),
        Some(RestoreMarker {
            phase: RestorePhase::RestoredPaused,
            snapshot_path: canonical_text,
            restore_options: Default::default(),
        })
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn restore_snapshot_marker_failures_and_wrong_states_fail_closed() {
    let h = harness(None);

    // restore_intent with a live or unexpected VMM state fails closed.
    for (vm_id, state) in [
        ("vm-marker-intent-running", "Running"),
        ("vm-marker-intent-paused", "Paused"),
        ("vm-marker-intent-created", "Created"),
        ("vm-marker-intent-unexpected", "Unknown"),
    ] {
        let snapshot_dir = seed_snapshot_restore(&h, vm_id, "snap-1");
        let canonical = std::fs::canonicalize(&snapshot_dir).unwrap();
        let canonical_text = canonical.to_string_lossy().into_owned();
        write_restore_marker(&h, vm_id, RestorePhase::RestoreIntent, &canonical_text);
        h.adapter.seed_vm(vm_id, state);
        let result = h
            .runtime
            .execute(restore_snapshot_entry(
                vm_id,
                &format!("op-{vm_id}"),
                "snap-1",
            ))
            .await;
        assert!(
            matches!(result, Err(RuntimeFailure::Conflict)),
            "{vm_id} ({state}) must fail closed as Conflict, got {result:?}"
        );
        assert_eq!(
            read_marker(&vm_dir_path(&h, vm_id)).unwrap(),
            Some(RestoreMarker {
                phase: RestorePhase::RestoreIntent,
                snapshot_path: canonical_text,
                restore_options: Default::default(),
            })
        );
    }

    // restored_paused with a wrong state or mismatched path fails closed.
    let vm_running = "vm-marker-paused-running";
    let snap_running = seed_snapshot_restore(&h, vm_running, "snap-1");
    let canonical_running = std::fs::canonicalize(&snap_running)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    write_restore_marker(
        &h,
        vm_running,
        RestorePhase::RestoredPaused,
        &canonical_running,
    );
    h.adapter.seed_vm(vm_running, "Running");
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_running,
            "op-marker-paused-running",
            "snap-1",
        ))
        .await;
    assert!(matches!(result, Err(RuntimeFailure::Conflict)));

    let vm_mismatch = "vm-marker-path-mismatch";
    let snap_mismatch = seed_snapshot_restore(&h, vm_mismatch, "snap-1");
    let _ = std::fs::canonicalize(&snap_mismatch).unwrap();
    write_restore_marker(
        &h,
        vm_mismatch,
        RestorePhase::RestoredPaused,
        "/var/lib/chv/vms/other/snapshots/snap-1",
    );
    h.adapter.seed_vm(vm_mismatch, "Paused");
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_mismatch,
            "op-marker-path-mismatch",
            "snap-1",
        ))
        .await;
    assert!(matches!(result, Err(RuntimeFailure::Conflict)));

    // resuming is always fail-closed on restore retry (live, dead, paused).
    for (vm_id, seeded_state) in [
        ("vm-marker-resuming-running", Some("Running")),
        ("vm-marker-resuming-dead", None),
        ("vm-marker-resuming-paused", Some("Paused")),
    ] {
        let snapshot_dir = seed_snapshot_restore(&h, vm_id, "snap-1");
        let canonical = std::fs::canonicalize(&snapshot_dir)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        write_restore_marker(&h, vm_id, RestorePhase::Resuming, &canonical);
        if let Some(state) = seeded_state {
            h.adapter.seed_vm(vm_id, state);
        }
        let result = h
            .runtime
            .execute(restore_snapshot_entry(
                vm_id,
                &format!("op-{vm_id}"),
                "snap-1",
            ))
            .await;
        assert!(
            matches!(result, Err(RuntimeFailure::Conflict)),
            "{vm_id} resuming marker must fail closed, got {result:?}"
        );
    }

    // Malformed marker file fails closed as Conflict, not a silent retry.
    let vm_malformed = "vm-marker-malformed";
    let _ = seed_snapshot_restore(&h, vm_malformed, "snap-1");
    std::fs::write(marker_path(&vm_dir_path(&h, vm_malformed)), b"not-json").unwrap();
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_malformed,
            "op-marker-malformed",
            "snap-1",
        ))
        .await;
    assert!(matches!(result, Err(RuntimeFailure::Conflict)));

    assert!(
        h.adapter
            .restore_snapshot_fresh_calls
            .lock()
            .unwrap()
            .is_empty(),
        "no failed/malformed marker may trigger a fresh restore"
    );
    assert!(calls(&h.controller).is_empty());
}

#[tokio::test]
async fn restore_snapshot_marker_errors_precede_artifact_and_config_validation() {
    let h = harness(None);

    // Malformed marker with no snapshot artifacts and no persisted config:
    // the marker error must win instead of being masked as InvalidRequest.
    let vm_malformed = "vm-precedence-malformed";
    let vm_dir = vm_dir_path(&h, vm_malformed);
    std::fs::create_dir_all(&vm_dir).unwrap();
    let marker_path = marker_path(&vm_dir);
    std::fs::write(&marker_path, b"not-json").unwrap();
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_malformed,
            "op-precedence-malformed",
            "snap-missing",
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "malformed marker must fail closed as Conflict, got {result:?}"
    );
    assert_eq!(std::fs::read_to_string(&marker_path).unwrap(), "not-json");

    // Resuming marker wins over a missing snapshot directory and missing
    // persisted vm-config.
    let vm_resuming = "vm-precedence-resuming";
    let vm_dir = vm_dir_path(&h, vm_resuming);
    let snapshot_dir = seed_snapshot_restore(&h, vm_resuming, "snap-1");
    let canonical = std::fs::canonicalize(&snapshot_dir)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    write_restore_marker(&h, vm_resuming, RestorePhase::Resuming, &canonical);
    std::fs::remove_dir_all(&snapshot_dir).unwrap();
    std::fs::remove_file(vm_config_file(&vm_dir)).unwrap();
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_resuming,
            "op-precedence-resuming",
            "snap-1",
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "resuming marker must win over artifact/config errors, got {result:?}"
    );

    // Mismatched restored_paused marker wins over missing snapshot artifacts
    // and missing persisted vm-config (snapshot directory still resolves).
    let vm_mismatch = "vm-precedence-mismatch";
    let vm_dir = vm_dir_path(&h, vm_mismatch);
    let snapshot_dir = seed_snapshot_restore(&h, vm_mismatch, "snap-1");
    write_restore_marker(
        &h,
        vm_mismatch,
        RestorePhase::RestoredPaused,
        "/var/lib/chv/vms/other/snapshots/snap-1",
    );
    std::fs::remove_file(snapshot_dir.join("config.json")).unwrap();
    std::fs::remove_file(snapshot_dir.join("state.json")).unwrap();
    std::fs::remove_file(vm_config_file(&vm_dir)).unwrap();
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_mismatch,
            "op-precedence-mismatch",
            "snap-1",
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "mismatched marker must win over artifact/config errors, got {result:?}"
    );

    // None of these marker failures may dispatch a fresh restore.
    assert!(h
        .adapter
        .restore_snapshot_fresh_calls
        .lock()
        .unwrap()
        .is_empty());
    assert!(calls(&h.controller).is_empty());
}

#[tokio::test]
async fn restore_snapshot_restored_paused_dead_vmm_retries_fresh_restore() {
    let h = harness(None);
    let vm_id = "vm-marker-paused-dead";
    let snapshot_dir = seed_snapshot_restore(&h, vm_id, "snap-1");
    let canonical = std::fs::canonicalize(&snapshot_dir)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    write_restore_marker(&h, vm_id, RestorePhase::RestoredPaused, &canonical);

    // A restarted agent/core runtime has the durable restored_paused marker
    // but no live VMM entry. Retrying the operation must re-run the fresh
    // restore from the confined artifact instead of failing permanently.
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_id,
            "op-marker-paused-dead-retry",
            "snap-1",
        ))
        .await;
    assert!(
        result.is_ok(),
        "dead restored_paused retry must succeed: {result:?}"
    );
    assert_eq!(
        h.adapter
            .restore_snapshot_fresh_calls
            .lock()
            .unwrap()
            .clone(),
        vec![(
            vm_id.to_string(),
            canonical.clone(),
            Some("op-marker-paused-dead-retry".to_string()),
        )]
    );
    assert_eq!(
        read_marker(&vm_dir_path(&h, vm_id)).unwrap(),
        Some(RestoreMarker {
            phase: RestorePhase::RestoredPaused,
            snapshot_path: canonical.clone(),
            restore_options: Default::default(),
        })
    );
    assert_eq!(h.adapter.vm_info(vm_id).await.unwrap().state, "Paused");

    // A further retry sees the live paused VMM and is idempotent.
    let again = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_id,
            "op-marker-paused-dead-retry-2",
            "snap-1",
        ))
        .await;
    assert!(
        again.is_ok(),
        "live paused retry must be idempotent: {again:?}"
    );
    assert_eq!(
        h.adapter.restore_snapshot_fresh_calls.lock().unwrap().len(),
        1
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn restore_snapshot_adapter_marker_write_failure_leaves_retryable_intent() {
    let h = harness(None);
    let vm_id = "vm-restore-marker-write-failure";
    let snapshot_dir = seed_snapshot_restore(&h, vm_id, "snap-1");
    let canonical = std::fs::canonicalize(&snapshot_dir)
        .unwrap()
        .to_string_lossy()
        .into_owned();

    h.adapter.fail_next_restore_marker_write();
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_id,
            "op-restore-marker-failure",
            "snap-1",
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "adapter marker-write failure (Precondition) must surface as Conflict, got {result:?}"
    );
    assert_eq!(
        read_marker(&vm_dir_path(&h, vm_id)).unwrap(),
        Some(RestoreMarker {
            phase: RestorePhase::RestoreIntent,
            snapshot_path: canonical.clone(),
            restore_options: Default::default(),
        }),
        "marker-write failure must leave the retryable restore_intent"
    );
    assert!(
        h.adapter.vm_info(vm_id).await.is_err(),
        "failed adapter marker write must not leave a registered VM"
    );

    // A retry from restore_intent re-runs and records restored_paused.
    let retry = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_id,
            "op-restore-marker-failure-retry",
            "snap-1",
        ))
        .await;
    assert!(
        retry.is_ok(),
        "retry after marker-write failure must succeed: {retry:?}"
    );
    assert_eq!(
        read_marker(&vm_dir_path(&h, vm_id)).unwrap(),
        Some(RestoreMarker {
            phase: RestorePhase::RestoredPaused,
            snapshot_path: canonical,
            restore_options: Default::default(),
        })
    );
    assert_eq!(
        h.adapter.restore_snapshot_fresh_calls.lock().unwrap().len(),
        2,
        "initial failed attempt plus successful retry both invoke the adapter"
    );
}

#[tokio::test]
async fn restore_snapshot_rejects_adapter_success_without_expected_marker() {
    let h = harness(None);
    let vm_id = "vm-restore-no-marker";
    let snapshot_dir = seed_snapshot_restore(&h, vm_id, "snap-1");
    let canonical = std::fs::canonicalize(&snapshot_dir)
        .unwrap()
        .to_string_lossy()
        .into_owned();

    h.adapter.skip_next_restore_marker_write();
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_id,
            "op-restore-no-marker",
            "snap-1",
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "adapter success without the restored_paused marker must fail closed as Conflict, got {result:?}"
    );
    assert_eq!(
        read_marker(&vm_dir_path(&h, vm_id)).unwrap(),
        Some(RestoreMarker {
            phase: RestorePhase::RestoreIntent,
            snapshot_path: canonical,
            restore_options: Default::default(),
        }),
        "Core must not synthesize or advance the marker when the adapter skipped it"
    );
    assert_eq!(
        h.adapter.restore_snapshot_fresh_calls.lock().unwrap().len(),
        1
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn restore_snapshot_adapter_failure_leaves_retryable_intent_marker() {
    let h = harness(None);
    let vm_id = "vm-restore-failure";
    let snapshot_dir = seed_snapshot_restore(&h, vm_id, "snap-1");
    let canonical = std::fs::canonicalize(&snapshot_dir)
        .unwrap()
        .to_string_lossy()
        .into_owned();

    *h.adapter.fail_restore_snapshot_fresh.lock().unwrap() = true;
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_id,
            "op-restore-failure",
            "snap-1",
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Internal)),
        "adapter failure must surface as Internal, got {result:?}"
    );
    assert_eq!(
        read_marker(&vm_dir_path(&h, vm_id)).unwrap(),
        Some(RestoreMarker {
            phase: RestorePhase::RestoreIntent,
            snapshot_path: canonical.clone(),
            restore_options: Default::default(),
        }),
        "failed fresh restore must leave the fail-closed retryable intent"
    );
    assert!(h
        .adapter
        .restore_snapshot_fresh_calls
        .lock()
        .unwrap()
        .is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());

    // The retry sees restore_intent + no live VMM and re-runs only the fresh
    // restore from the recorded confined path.
    *h.adapter.fail_restore_snapshot_fresh.lock().unwrap() = false;
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_id,
            "op-restore-failure-retry",
            "snap-1",
        ))
        .await;
    assert!(result.is_ok(), "retry must succeed: {result:?}");
    assert_eq!(
        h.adapter
            .restore_snapshot_fresh_calls
            .lock()
            .unwrap()
            .clone(),
        vec![(
            vm_id.to_string(),
            canonical.clone(),
            Some("op-restore-failure-retry".to_string())
        )]
    );
    assert_eq!(
        read_marker(&vm_dir_path(&h, vm_id)).unwrap(),
        Some(RestoreMarker {
            phase: RestorePhase::RestoredPaused,
            snapshot_path: canonical,
            restore_options: Default::default(),
        })
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
}

fn marker_standin_socket(vm_dir: &Path) -> PathBuf {
    vm_dir.join("vm.sock")
}

async fn spawn_marker_standin(vm_dir: &Path) -> (tokio::process::Child, u32) {
    let socket = marker_standin_socket(vm_dir);
    let child = tokio::process::Command::new("sh")
        .arg("-c")
        .arg("sleep 30; true")
        .arg("--api-socket")
        .arg(&socket)
        .process_group(0)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn marker stand-in");
    let pid = child.id().expect("stand-in pid");
    let needle = socket.to_string_lossy().into_owned();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let cmdline = std::fs::read(format!("/proc/{pid}/cmdline"))
            .map(|raw| String::from_utf8_lossy(&raw).replace('\0', " "))
            .unwrap_or_default();
        if cmdline.contains(&needle) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "stand-in cmdline never contained {needle:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    (child, pid)
}

async fn reap_marker_standin(child: &mut tokio::process::Child, pid: u32) {
    let _ = nix::sys::signal::killpg(
        nix::unistd::Pid::from_raw(pid as i32),
        nix::sys::signal::Signal::SIGKILL,
    );
    let _ = child.start_kill();
    let _ = child.wait().await;
}

#[tokio::test]
async fn restore_snapshot_marker_intent_vm_info_error_proven_dead_retries() {
    let h = harness(None);
    let vm_id = "vm-marker-vm-info-error-dead";
    let snapshot_dir = seed_snapshot_restore(&h, vm_id, "snap-1");
    let canonical = std::fs::canonicalize(&snapshot_dir)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    write_restore_marker(&h, vm_id, RestorePhase::RestoreIntent, &canonical);
    h.adapter.fail_next_vm_info_with(ChvError::Io {
        path: "/proc".to_string(),
        source: std::io::Error::other("injected vm_info Io error"),
    });

    // vm_info is not authoritative: with no live process owning the runtime
    // dir socket, the retry is proven dead and may re-run the fresh restore.
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_id,
            "op-marker-vm-info-error-dead",
            "snap-1",
        ))
        .await;
    assert!(
        result.is_ok(),
        "proven-dead vm_info error retry must succeed: {result:?}"
    );
    assert_eq!(
        h.adapter
            .restore_snapshot_fresh_calls
            .lock()
            .unwrap()
            .clone(),
        vec![(
            vm_id.to_string(),
            canonical.clone(),
            Some("op-marker-vm-info-error-dead".to_string()),
        )]
    );
    assert_eq!(
        read_marker(&vm_dir_path(&h, vm_id)).unwrap(),
        Some(RestoreMarker {
            phase: RestorePhase::RestoredPaused,
            snapshot_path: canonical,
            restore_options: Default::default(),
        })
    );
    assert_eq!(h.adapter.vm_info(vm_id).await.unwrap().state, "Paused");
}

#[tokio::test]
async fn restore_snapshot_marker_live_process_conflicts_when_vm_info_fails_or_not_found() {
    let h = harness(None);
    let vm_id = "vm-marker-live-no-info";
    let snapshot_dir = seed_snapshot_restore(&h, vm_id, "snap-1");
    let canonical = std::fs::canonicalize(&snapshot_dir)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    write_restore_marker(&h, vm_id, RestorePhase::RestoreIntent, &canonical);
    let (mut standin, pid) = spawn_marker_standin(&vm_dir_path(&h, vm_id)).await;

    for (label, error) in [
        (
            "non-NotFound Io",
            ChvError::Io {
                path: "/proc".to_string(),
                source: std::io::Error::other("injected vm_info Io error"),
            },
        ),
        (
            "NotFound",
            ChvError::NotFound {
                resource: "vm".to_string(),
                id: vm_id.to_string(),
            },
        ),
    ] {
        h.adapter.fail_next_vm_info_with(error);
        let result = h
            .runtime
            .execute(restore_snapshot_entry(
                vm_id,
                &format!("op-marker-live-{label}"),
                "snap-1",
            ))
            .await;
        assert!(
            matches!(result, Err(RuntimeFailure::Conflict)),
            "{label}: live VMM without vm_info must fail closed as Conflict, got {result:?}"
        );
        assert!(
            h.adapter
                .restore_snapshot_fresh_calls
                .lock()
                .unwrap()
                .is_empty(),
            "{label}: no fresh restore may run over a live VMM"
        );
        assert_eq!(
            read_marker(&vm_dir_path(&h, vm_id)).unwrap(),
            Some(RestoreMarker {
                phase: RestorePhase::RestoreIntent,
                snapshot_path: canonical.clone(),
                restore_options: Default::default(),
            }),
            "{label}: refusal must leave the marker unchanged"
        );
        assert!(std::fs::read_to_string(format!("/proc/{pid}/cmdline")).is_ok());
    }

    // restored_paused with a live VMM whose vm_info errors is also not proof
    // of a dead VMM: it must conflict rather than re-run the fresh restore.
    write_restore_marker(&h, vm_id, RestorePhase::RestoredPaused, &canonical);
    h.adapter.fail_next_vm_info_with(ChvError::Io {
        path: "/proc".to_string(),
        source: std::io::Error::other("injected vm_info Io error"),
    });
    let result = h
        .runtime
        .execute(restore_snapshot_entry(
            vm_id,
            "op-marker-paused-live-no-info",
            "snap-1",
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "restored_paused live VMM without vm_info must conflict, got {result:?}"
    );
    assert!(h
        .adapter
        .restore_snapshot_fresh_calls
        .lock()
        .unwrap()
        .is_empty());

    reap_marker_standin(&mut standin, pid).await;
}

#[tokio::test]
async fn legacy_id_less_network_detach_fails_closed_for_mismatched_and_ambiguous_metadata() {
    // Metadata that resolves an attachment id but names a different MAC than
    // the sole legacy id-less entry is not an unambiguous resolution.
    let h = harness(None);
    let vm_id = "vm-net-legacy-mismatch";
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"mac": "02:00:00:00:00:91", "tap": "tap-legacy"}
        ]),
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-legacy::net-legacy",
            "attachment_id": "nic-legacy",
            "network_id": "net-legacy",
            "mac_address": "02:00:00:00:00:99",
            "ip_address": "10.93.0.99",
            "cidr": "10.93.0.0/24",
            "gateway": "10.93.0.1",
        }]),
    );
    let vm_dir = vm_dir_path(&h, vm_id);
    let before_config = std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap();
    let before_metadata = std::fs::read_to_string(vm_dir.join("network-attachments.json")).unwrap();
    let result = h
        .runtime
        .execute(entry(
            OperationKind::DetachNetwork,
            vm_id,
            "op-net-legacy-mismatch",
            envelope(MutationCommand::DetachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-legacy".to_string(),
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "mismatched legacy metadata must fail closed typed Conflict, got {result:?}"
    );
    assert!(
        calls(&h.controller).is_empty(),
        "{:?}",
        calls(&h.controller)
    );
    assert_eq!(
        std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap(),
        before_config
    );
    assert_eq!(
        std::fs::read_to_string(vm_dir.join("network-attachments.json")).unwrap(),
        before_metadata
    );

    // Metadata for an unrelated attachment id leaves the id-less entries
    // unresolved and fails closed without side effects.
    let h = harness(None);
    let vm_id = "vm-net-legacy-unrelated-meta";
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"mac": "02:00:00:00:00:92", "tap": "tap-legacy"}
        ]),
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-other::net-legacy",
            "attachment_id": "nic-other",
            "network_id": "net-legacy",
            "mac_address": "02:00:00:00:00:92",
            "ip_address": "10.94.0.92",
            "cidr": "10.94.0.0/24",
            "gateway": "10.94.0.1",
        }]),
    );
    let before_config =
        std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).unwrap();
    let result = h
        .runtime
        .execute(entry(
            OperationKind::DetachNetwork,
            vm_id,
            "op-net-legacy-unrelated-meta",
            envelope(MutationCommand::DetachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-legacy".to_string(),
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "unrelated metadata must not resolve a legacy entry, got {result:?}"
    );
    assert!(
        calls(&h.controller).is_empty(),
        "{:?}",
        calls(&h.controller)
    );
    assert_eq!(
        std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).unwrap(),
        before_config
    );

    // Two legacy id-less entries sharing the metadata MAC are ambiguous and
    // must also fail closed.
    let h = harness(None);
    let vm_id = "vm-net-legacy-ambiguous";
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"mac": "02:00:00:00:00:93", "tap": "tap-legacy-a"},
            {"mac": "02:00:00:00:00:93", "tap": "tap-legacy-b"}
        ]),
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-legacy::net-legacy",
            "attachment_id": "nic-legacy",
            "network_id": "net-legacy",
            "mac_address": "02:00:00:00:00:93",
            "ip_address": "10.95.0.93",
            "cidr": "10.95.0.0/24",
            "gateway": "10.95.0.1",
        }]),
    );
    let before_config =
        std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).unwrap();
    let result = h
        .runtime
        .execute(entry(
            OperationKind::DetachNetwork,
            vm_id,
            "op-net-legacy-ambiguous",
            envelope(MutationCommand::DetachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-legacy".to_string(),
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "ambiguous duplicate legacy entries must fail closed typed Conflict, got {result:?}"
    );
    assert!(
        calls(&h.controller).is_empty(),
        "{:?}",
        calls(&h.controller)
    );
    assert_eq!(
        std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).unwrap(),
        before_config
    );
}

#[tokio::test]
async fn stopped_vm_network_attach_and_replace_refuse_empty_mac_or_ip_without_side_effects() {
    for (label, kind, command) in [
        (
            "attach-empty-mac",
            OperationKind::AttachNetwork,
            MutationCommand::AttachNetwork {
                vm_id: VmId::new("vm-net-empty").expect("vm id"),
                attachment: {
                    let mut attachment = network_attachment_with_addressing(
                        "nic-a",
                        "net-a",
                        "02:00:00:00:00:01",
                        "10.96.0.11",
                        "10.96.0.0/24",
                        "10.96.0.1",
                    );
                    attachment.mac_address = None;
                    attachment
                },
                online: false,
            },
        ),
        (
            "attach-empty-ip",
            OperationKind::AttachNetwork,
            MutationCommand::AttachNetwork {
                vm_id: VmId::new("vm-net-empty").expect("vm id"),
                attachment: network_attachment_with_addressing(
                    "nic-a",
                    "net-a",
                    "02:00:00:00:00:01",
                    "",
                    "10.96.0.0/24",
                    "10.96.0.1",
                ),
                online: false,
            },
        ),
        (
            "replace-empty-mac",
            OperationKind::ReplaceNetworkAttachment,
            MutationCommand::ReplaceNetworkAttachment {
                vm_id: VmId::new("vm-net-empty").expect("vm id"),
                attachment_id: "nic-a".to_string(),
                attachment: {
                    let mut attachment = network_attachment_with_addressing(
                        "nic-a",
                        "net-b",
                        "02:00:00:00:00:02",
                        "10.97.0.12",
                        "10.97.0.0/24",
                        "10.97.0.1",
                    );
                    attachment.mac_address = None;
                    attachment
                },
            },
        ),
        (
            "replace-empty-ip",
            OperationKind::ReplaceNetworkAttachment,
            MutationCommand::ReplaceNetworkAttachment {
                vm_id: VmId::new("vm-net-empty").expect("vm id"),
                attachment_id: "nic-a".to_string(),
                attachment: network_attachment_with_addressing(
                    "nic-a",
                    "net-b",
                    "02:00:00:00:00:02",
                    "",
                    "10.97.0.0/24",
                    "10.97.0.1",
                ),
            },
        ),
    ] {
        let h = harness(None);
        let vm_id = "vm-net-empty";
        let replacing = matches!(kind, OperationKind::ReplaceNetworkAttachment);
        let seed_net = if replacing {
            serde_json::json!([
                {"id": "nic-a::net-a", "mac": "02:00:00:00:00:01", "tap": "tap-nic-a::net-a"}
            ])
        } else {
            serde_json::json!([])
        };
        seed_network_config(&h, vm_id, "Stopped", seed_net);
        if replacing {
            seed_sidecar_metadata(
                &h,
                vm_id,
                serde_json::json!([{
                    "port_id": "nic-a::net-a",
                    "attachment_id": "nic-a",
                    "network_id": "net-a",
                    "mac_address": "02:00:00:00:00:01",
                    "ip_address": "10.200.0.11",
                    "cidr": "10.200.0.0/24",
                    "gateway": "10.200.0.1",
                }]),
            );
        }
        let vm_dir = vm_dir_path(&h, vm_id);
        let before = std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap();
        let metadata_before = std::fs::read_to_string(vm_dir.join("network-attachments.json")).ok();
        let result = h
            .runtime
            .execute(entry(
                kind,
                vm_id,
                &format!("op-{label}"),
                envelope(command),
            ))
            .await;
        assert!(
            matches!(result, Err(RuntimeFailure::InvalidRequest)),
            "{label}: empty MAC/IP must fail closed InvalidRequest, got {result:?}"
        );
        assert!(
            calls(&h.controller).is_empty(),
            "{label}: refusal must happen before any nwd side effect: {:?}",
            calls(&h.controller)
        );
        assert_eq!(
            std::fs::read_to_string(vm_dir_path(&h, vm_id).join("vm-config.json")).unwrap(),
            before,
            "{label}: refusal must not rewrite vm-config"
        );
        assert_eq!(
            std::fs::read_to_string(vm_dir.join("network-attachments.json")).ok(),
            metadata_before,
            "{label}: refusal must not create or mutate metadata"
        );
    }
}

#[tokio::test]
async fn detach_rollback_refuses_to_reattach_without_durable_mac() {
    let h = harness(None);
    let vm_id = "vm-net-detach-rollback-empty-mac";
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"id": "nic-a::net-a", "mac": "", "tap": "tap-nic-a::net-a"}
        ]),
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-a::net-a",
            "attachment_id": "nic-a",
            "network_id": "net-a",
            "mac_address": "",
            "ip_address": "10.98.0.51",
            "cidr": "10.98.0.0/24",
            "gateway": "10.98.0.1",
        }]),
    );
    let vm_dir = vm_dir_path(&h, vm_id);
    std::fs::write(vm_dir.join("seed"), b"blocking-file").unwrap();
    let before = std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap();
    let result = h
        .runtime
        .execute(entry(
            OperationKind::DetachNetwork,
            vm_id,
            "op-net-detach-rollback-empty-mac",
            envelope(MutationCommand::DetachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-a".to_string(),
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "unsafe rollback addressing must fail closed typed Conflict before side effects, got {result:?}"
    );
    let log = calls(&h.controller);
    assert!(
        log.is_empty(),
        "detach preflight refusal must not delete the nwd port: {log:?}"
    );
    assert_eq!(
        h.controller
            .nic_attach_requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.1 == vm_id)
            .count(),
        0
    );
    assert_eq!(
        std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap(),
        before
    );
    assert_eq!(
        std::fs::read_to_string(vm_dir.join("seed")).unwrap(),
        "blocking-file"
    );
}

#[tokio::test]
async fn replace_preflight_refuses_unavailable_rollback_addressing_without_side_effects() {
    let cases = [
        (
            "empty-ip",
            serde_json::json!([
                {"id": "nic-a::net-a", "mac": "02:00:00:00:00:51", "tap": "tap-nic-a::net-a"}
            ]),
            Some(serde_json::json!([{
                "port_id": "nic-a::net-a",
                "attachment_id": "nic-a",
                "network_id": "net-a",
                "mac_address": "02:00:00:00:00:51",
                "ip_address": "",
                "cidr": "10.99.0.0/24",
                "gateway": "10.99.0.1",
            }])),
        ),
        (
            "empty-mac",
            serde_json::json!([
                {"id": "nic-a::net-a", "mac": "", "tap": "tap-nic-a::net-a"}
            ]),
            Some(serde_json::json!([{
                "port_id": "nic-a::net-a",
                "attachment_id": "nic-a",
                "network_id": "net-a",
                "mac_address": "",
                "ip_address": "10.99.0.51",
                "cidr": "10.99.0.0/24",
                "gateway": "10.99.0.1",
            }])),
        ),
        (
            "missing-sidecar",
            serde_json::json!([
                {"id": "nic-a::net-a", "mac": "02:00:00:00:00:51", "tap": "tap-nic-a::net-a"}
            ]),
            None,
        ),
        (
            "malformed-mac",
            serde_json::json!([
                {"id": "nic-a::net-a", "mac": "02:00:00:00:00:GG", "tap": "tap-nic-a::net-a"}
            ]),
            Some(serde_json::json!([{
                "port_id": "nic-a::net-a",
                "attachment_id": "nic-a",
                "network_id": "net-a",
                "mac_address": "02:00:00:00:00:51",
                "ip_address": "10.99.0.51",
                "cidr": "10.99.0.0/24",
                "gateway": "10.99.0.1",
            }])),
        ),
        (
            "malformed-ip",
            serde_json::json!([
                {"id": "nic-a::net-a", "mac": "02:00:00:00:00:51", "tap": "tap-nic-a::net-a"}
            ]),
            Some(serde_json::json!([{
                "port_id": "nic-a::net-a",
                "attachment_id": "nic-a",
                "network_id": "net-a",
                "mac_address": "02:00:00:00:00:51",
                "ip_address": "999.99.0.51",
                "cidr": "10.99.0.0/24",
                "gateway": "10.99.0.1",
            }])),
        ),
        (
            "malformed-cidr",
            serde_json::json!([
                {"id": "nic-a::net-a", "mac": "02:00:00:00:00:51", "tap": "tap-nic-a::net-a"}
            ]),
            Some(serde_json::json!([{
                "port_id": "nic-a::net-a",
                "attachment_id": "nic-a",
                "network_id": "net-a",
                "mac_address": "02:00:00:00:00:51",
                "ip_address": "10.99.0.51",
                "cidr": "10.99.0.99/24",
                "gateway": "10.99.0.1",
            }])),
        ),
        (
            "malformed-network-id-legacy",
            serde_json::json!([
                {"mac": "02:00:00:00:00:51", "tap": "tap-legacy"}
            ]),
            Some(serde_json::json!([{
                "port_id": "legacy-port",
                "attachment_id": "nic-a",
                "network_id": "bad..net",
                "mac_address": "02:00:00:00:00:51",
                "ip_address": "10.99.0.51",
                "cidr": "10.99.0.0/24",
                "gateway": "10.99.0.1",
            }])),
        ),
    ];

    for (label, net, sidecar) in cases {
        let h = harness(None);
        let vm_id = format!("vm-net-replace-preflight-{label}");
        seed_network_config(&h, &vm_id, "Stopped", net);
        if let Some(sidecar) = sidecar {
            seed_sidecar_metadata(&h, &vm_id, sidecar);
        }
        let vm_dir = vm_dir_path(&h, &vm_id);
        // A blocking seed file proves the refusal never reaches config/seed
        // rebuild side effects either.
        std::fs::write(vm_dir.join("seed"), b"blocking-file").unwrap();
        let config_before = std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap();
        let metadata_path = vm_dir.join("network-attachments.json");
        let metadata_before = std::fs::read_to_string(&metadata_path).ok();
        let result = h
            .runtime
            .execute(entry(
                OperationKind::ReplaceNetworkAttachment,
                &vm_id,
                &format!("op-net-replace-preflight-{label}"),
                envelope(MutationCommand::ReplaceNetworkAttachment {
                    vm_id: VmId::new(&vm_id).expect("vm id"),
                    attachment_id: "nic-a".to_string(),
                    attachment: network_attachment_with_addressing(
                        "nic-a",
                        "net-b",
                        "02:00:00:00:00:52",
                        "10.99.0.62",
                        "10.99.0.0/24",
                        "10.99.0.1",
                    ),
                }),
            ))
            .await;
        assert!(
            matches!(result, Err(RuntimeFailure::Conflict)),
            "{label}: unavailable rollback addressing must fail closed typed Conflict before side effects, got {result:?}"
        );
        let log = calls(&h.controller);
        assert!(
            !log.iter()
                .any(|call| call.starts_with("attach_nic:") || call.starts_with("detach_nic:")),
            "{label}: preflight refusal must not attach or detach any nwd port: {log:?}"
        );
        assert_eq!(
            h.controller
                .nic_attach_requests
                .lock()
                .unwrap()
                .iter()
                .filter(|request| request.1 == vm_id)
                .count(),
            0,
            "{label}: no nwd attach request may be issued"
        );
        assert_eq!(
            std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap(),
            config_before,
            "{label}: pre-mutation config must stay unchanged"
        );
        assert_eq!(
            std::fs::read_to_string(vm_dir.join("seed")).unwrap(),
            "blocking-file",
            "{label}: refusal must not touch seed rebuild state"
        );
        assert_eq!(
            std::fs::read_to_string(&metadata_path).ok(),
            metadata_before,
            "{label}: refusal must not create or mutate sidecar metadata"
        );
    }
}

#[tokio::test]
async fn detach_preflight_refuses_malformed_persisted_and_legacy_metadata_without_side_effects() {
    let cases = [
        (
            "malformed-mac",
            serde_json::json!([
                {"id": "nic-a::net-a", "mac": "02:00:00:00:00:GG", "tap": "tap-nic-a::net-a"}
            ]),
            serde_json::json!([{
                "port_id": "nic-a::net-a",
                "attachment_id": "nic-a",
                "network_id": "net-a",
                "mac_address": "02:00:00:00:00:51",
                "ip_address": "10.97.0.51",
                "cidr": "10.97.0.0/24",
                "gateway": "10.97.0.1",
            }]),
        ),
        (
            "malformed-ip",
            serde_json::json!([
                {"id": "nic-a::net-a", "mac": "02:00:00:00:00:51", "tap": "tap-nic-a::net-a"}
            ]),
            serde_json::json!([{
                "port_id": "nic-a::net-a",
                "attachment_id": "nic-a",
                "network_id": "net-a",
                "mac_address": "02:00:00:00:00:51",
                "ip_address": "999.97.0.51",
                "cidr": "10.97.0.0/24",
                "gateway": "10.97.0.1",
            }]),
        ),
        (
            "malformed-cidr",
            serde_json::json!([
                {"id": "nic-a::net-a", "mac": "02:00:00:00:00:51", "tap": "tap-nic-a::net-a"}
            ]),
            serde_json::json!([{
                "port_id": "nic-a::net-a",
                "attachment_id": "nic-a",
                "network_id": "net-a",
                "mac_address": "02:00:00:00:00:51",
                "ip_address": "10.97.0.51",
                "cidr": "10.97.0.99/24",
                "gateway": "10.97.0.1",
            }]),
        ),
        (
            "malformed-network-id-legacy",
            serde_json::json!([
                {"mac": "02:00:00:00:00:51", "tap": "tap-legacy"}
            ]),
            serde_json::json!([{
                "port_id": "legacy-port",
                "attachment_id": "nic-a",
                "network_id": "bad..net",
                "mac_address": "02:00:00:00:00:51",
                "ip_address": "10.97.0.51",
                "cidr": "10.97.0.0/24",
                "gateway": "10.97.0.1",
            }]),
        ),
    ];

    for (label, net, sidecar) in cases {
        let h = harness(None);
        let vm_id = format!("vm-net-detach-malformed-{label}");
        seed_network_config(&h, &vm_id, "Stopped", net);
        seed_sidecar_metadata(&h, &vm_id, sidecar);
        let vm_dir = vm_dir_path(&h, &vm_id);
        std::fs::write(vm_dir.join("seed"), b"blocking-file").unwrap();
        let config_before = std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap();
        let metadata_path = vm_dir.join("network-attachments.json");
        let metadata_before = std::fs::read_to_string(&metadata_path).ok();
        let result = h
            .runtime
            .execute(entry(
                OperationKind::DetachNetwork,
                &vm_id,
                &format!("op-net-detach-malformed-{label}"),
                envelope(MutationCommand::DetachNetwork {
                    vm_id: VmId::new(&vm_id).expect("vm id"),
                    attachment_id: "nic-a".to_string(),
                }),
            ))
            .await;
        assert!(
            matches!(result, Err(RuntimeFailure::Conflict)),
            "{label}: malformed persisted rollback metadata must fail closed typed Conflict before side effects, got {result:?}"
        );
        let log = calls(&h.controller);
        assert!(
            log.is_empty(),
            "{label}: preflight refusal must not detach or attach any nwd port: {log:?}"
        );
        assert_eq!(
            h.controller
                .nic_attach_requests
                .lock()
                .unwrap()
                .iter()
                .filter(|request| request.1 == vm_id)
                .count(),
            0,
            "{label}: no nwd request may be issued"
        );
        assert_eq!(
            std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap(),
            config_before,
            "{label}: pre-mutation config must stay unchanged"
        );
        assert_eq!(
            std::fs::read_to_string(&metadata_path).ok(),
            metadata_before,
            "{label}: refusal must not mutate sidecar metadata"
        );
        assert_eq!(
            std::fs::read_to_string(vm_dir.join("seed")).unwrap(),
            "blocking-file",
            "{label}: refusal must not touch seed state"
        );
    }
}

#[tokio::test]
async fn detach_and_replace_preflight_refuse_malformed_persisted_net_queue_without_side_effects() {
    for mode in ["detach", "replace"] {
        let h = harness(None);
        let vm_id = format!("vm-net-{mode}-malformed-queue");
        seed_network_config_with_cpus(
            &h,
            &vm_id,
            "Stopped",
            serde_json::json!([
                {
                    "id": "nic-a::net-a",
                    "mac": "02:00:00:00:00:51",
                    "tap": "tap-nic-a::net-a",
                    "num_queues": 3
                }
            ]),
            4,
        );
        seed_sidecar_metadata(
            &h,
            &vm_id,
            serde_json::json!([{
                "port_id": "nic-a::net-a",
                "attachment_id": "nic-a",
                "network_id": "net-a",
                "mac_address": "02:00:00:00:00:51",
                "ip_address": "10.200.0.51",
                "cidr": "10.200.0.0/24",
                "gateway": "10.200.0.1",
            }]),
        );
        let vm_dir = vm_dir_path(&h, &vm_id);
        let config_before = std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap();
        let metadata_path = vm_dir.join("network-attachments.json");
        let metadata_before = std::fs::read_to_string(&metadata_path).unwrap();
        let operation = match mode {
            "detach" => entry(
                OperationKind::DetachNetwork,
                &vm_id,
                &format!("op-net-{mode}-malformed-queue"),
                envelope(MutationCommand::DetachNetwork {
                    vm_id: VmId::new(&vm_id).expect("vm id"),
                    attachment_id: "nic-a".to_string(),
                }),
            ),
            _ => entry(
                OperationKind::ReplaceNetworkAttachment,
                &vm_id,
                &format!("op-net-{mode}-malformed-queue"),
                envelope(MutationCommand::ReplaceNetworkAttachment {
                    vm_id: VmId::new(&vm_id).expect("vm id"),
                    attachment_id: "nic-a".to_string(),
                    attachment: network_attachment("nic-a", "net-a", "02:00:00:00:00:52"),
                }),
            ),
        };
        let result = h.runtime.execute(operation).await;
        assert!(
            matches!(result, Err(RuntimeFailure::Internal)),
            "{mode}: malformed persisted net queue fields must fail closed in preflight, got {result:?}"
        );
        assert!(
            calls(&h.controller).is_empty(),
            "{mode}: preflight refusal must not touch topology/policy/nwd: {:?}",
            calls(&h.controller)
        );
        assert!(
            h.controller.nic_attach_requests.lock().unwrap().is_empty(),
            "{mode}: preflight refusal must not issue an nwd attach request"
        );
        assert_eq!(
            std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap(),
            config_before,
            "{mode}: preflight refusal must leave persisted config untouched"
        );
        assert_eq!(
            std::fs::read_to_string(&metadata_path).unwrap(),
            metadata_before,
            "{mode}: preflight refusal must leave sidecar metadata untouched"
        );
    }
}

#[tokio::test]
async fn stopped_vm_network_attach_reused_tap_is_preserved_when_config_persistence_fails() {
    let h = harness(None);
    let vm_id = "vm-net-reused-tap-rollback";
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"id": "nic-a::net-a", "mac": "02:00:00:00:00:01", "tap": "tap-nic-a::net-a"}
        ]),
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-a::net-a",
            "attachment_id": "nic-a",
            "network_id": "net-a",
            "mac_address": "02:00:00:00:00:01",
            "ip_address": "10.200.0.41",
            "cidr": "10.200.0.0/24",
            "gateway": "10.200.0.1",
        }]),
    );
    // The port already exists (idempotent replay/replace): nwd reports
    // tap_created = false. Config persistence fails because `seed` is a file.
    h.controller.mark_existing_tap_nic("nic-a::net-a");
    let vm_dir = vm_dir_path(&h, vm_id);
    std::fs::write(vm_dir.join("seed"), b"blocking-file").unwrap();
    let before_config = std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap();
    let before_sidecar = std::fs::read_to_string(vm_dir.join("network-attachments.json")).unwrap();
    let result = h
        .runtime
        .execute(entry(
            OperationKind::AttachNetwork,
            vm_id,
            "op-net-reused-tap-rollback",
            envelope(MutationCommand::AttachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment: network_attachment_with_addressing(
                    "nic-a",
                    "net-a",
                    "02:00:00:00:00:01",
                    "10.200.0.41",
                    "10.200.0.0/24",
                    "10.200.0.1",
                ),
                online: false,
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Internal)),
        "config persistence failure must preserve the original typed failure, got {result:?}"
    );
    let log = calls(&h.controller);
    assert!(
        log.iter().any(|call| call == "attach_nic:nic-a::net-a"),
        "attach must have run on the reused tap: {log:?}"
    );
    assert!(
        !log.iter().any(|call| call.starts_with("detach_nic:")),
        "a reused pre-existing tap must never be deleted on config rollback: {log:?}"
    );
    assert_eq!(
        std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap(),
        before_config,
        "failed attach rollback must preserve vm-config"
    );
    assert_eq!(
        std::fs::read_to_string(vm_dir.join("network-attachments.json")).unwrap(),
        before_sidecar,
        "failed attach rollback must preserve sidecar metadata"
    );
}

#[tokio::test]
async fn stopped_vm_network_replace_pre_mutation_failure_does_not_reattach_previous_port() {
    let h = harness(Some("ensure:1"));
    let vm_id = "vm-net-same-port-pre-mutation";
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"id": "nic-a::net-a", "mac": "02:00:00:00:00:01", "tap": "tap-nic-a::net-a"}
        ]),
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-a::net-a",
            "attachment_id": "nic-a",
            "network_id": "net-a",
            "mac_address": "02:00:00:00:00:01",
            "ip_address": "10.200.0.11",
            "cidr": "10.200.0.0/24",
            "gateway": "10.200.0.1",
        }]),
    );
    let result = h
        .runtime
        .execute(entry(
            OperationKind::ReplaceNetworkAttachment,
            vm_id,
            "op-net-same-port-pre-mutation",
            envelope(MutationCommand::ReplaceNetworkAttachment {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-a".to_string(),
                attachment: network_attachment_with_addressing(
                    "nic-a",
                    "net-a",
                    "02:00:00:00:00:02",
                    "10.200.0.22",
                    "10.200.0.0/24",
                    "10.200.0.1",
                ),
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::Internal)),
        "pre-mutation failure must preserve original typed failure, got {result:?}"
    );
    let log = calls(&h.controller);
    assert!(
        !log.iter()
            .any(|call| call.starts_with("attach_nic:") || call.starts_with("detach_nic:")),
        "topology failure before nwd attach must not trigger same-port compensation: {log:?}"
    );
}

#[tokio::test]
async fn stopped_vm_network_replace_config_failure_attempts_new_port_detach_after_old_reattach_fails(
) {
    // First attach (the new port) succeeds; second attach (rollback reattach
    // of the previous port) fails. Config persistence also fails afterwards.
    let h = harness(Some("attach_nic:2"));
    let vm_id = "vm-net-replace-old-reattach-fails";
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"id": "nic-a::net-a", "mac": "02:00:00:00:00:01", "tap": "tap-nic-a::net-a"}
        ]),
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-a::net-a",
            "attachment_id": "nic-a",
            "network_id": "net-a",
            "mac_address": "02:00:00:00:00:01",
            "ip_address": "10.200.0.11",
            "cidr": "10.200.0.0/24",
            "gateway": "10.200.0.1",
        }]),
    );
    let vm_dir = vm_dir_path(&h, vm_id);
    std::fs::write(vm_dir.join("seed"), b"blocking-file").unwrap();
    let before_config = std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap();
    let result = h
        .runtime
        .execute(entry(
            OperationKind::ReplaceNetworkAttachment,
            vm_id,
            "op-net-replace-old-reattach-fails",
            envelope(MutationCommand::ReplaceNetworkAttachment {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-a".to_string(),
                attachment: network_attachment_with_addressing(
                    "nic-a",
                    "net-b",
                    "02:00:00:00:00:02",
                    "10.62.0.62",
                    "10.62.0.0/24",
                    "10.62.0.1",
                ),
            }),
        ))
        .await;
    match result {
        Err(RuntimeFailure::NetworkAttachmentRollbackFailed {
            original, rollback, ..
        }) => {
            assert_eq!(
                *original,
                RuntimeFailure::Internal,
                "combined failure must retain the original typed failure"
            );
            assert!(
                rollback.contains("reattach previous port nic-a::net-a"),
                "combined failure must report the failed old-port reattach: {rollback}"
            );
        }
        other => panic!("expected combined rollback failure, got {other:?}"),
    }
    let log = calls(&h.controller);
    // The injected old-port reattach failure happens before the mock records
    // the call, so its attempt is proven by the combined rollback detail; the
    // subsequent new-port detach must still be recorded (in order).
    assert!(
        is_subsequence(
            &log,
            &[
                "attach_nic:nic-a::net-b",
                "detach_nic:nic-a::net-a",
                "detach_nic:nic-a::net-b",
            ]
        ),
        "new-port detach must still run after old-port reattach fails: {log:?}"
    );
    assert_eq!(
        std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap(),
        before_config
    );
}

#[tokio::test]
async fn stopped_vm_network_attach_rollback_failure_reports_combined_error() {
    let h = harness(Some("detach_nic:1"));
    let vm_id = "vm-net-attach-rollback-fails";
    seed_network_config(&h, vm_id, "Stopped", serde_json::json!([]));
    // Make the post-attach seed rebuild fail so config persistence fails
    // after nwd attach and triggers the failing rollback detach.
    std::fs::write(vm_dir_path(&h, vm_id).join("seed"), b"blocking-file").unwrap();
    let result = h
        .runtime
        .execute(entry(
            OperationKind::AttachNetwork,
            vm_id,
            "op-net-attach-rollback-fails",
            envelope(MutationCommand::AttachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment: network_attachment("nic-a", "net-a", "02:00:00:00:00:01"),
                online: false,
            }),
        ))
        .await;
    match result {
        Err(RuntimeFailure::NetworkAttachmentRollbackFailed {
            original, rollback, ..
        }) => {
            assert_eq!(*original, RuntimeFailure::Internal);
            assert!(
                rollback.contains("detach new port nic-a::net-a"),
                "combined failure must report failed new-port detach: {rollback}"
            );
        }
        other => panic!("expected combined rollback failure, got {other:?}"),
    }
    let log = calls(&h.controller);
    assert!(
        log.iter().any(|call| call == "attach_nic:nic-a::net-a"),
        "attach must have happened before rollback: {log:?}"
    );
    assert!(
        !log.iter().any(|call| call.starts_with("detach_nic:")),
        "an injected rollback detach failure is not recorded as success: {log:?}"
    );
}

#[tokio::test]
async fn stopped_vm_network_detach_rollback_failure_reports_combined_error() {
    let h = harness(Some("attach_nic:1"));
    let vm_id = "vm-net-detach-rollback-fails";
    seed_network_config(
        &h,
        vm_id,
        "Stopped",
        serde_json::json!([
            {"id": "nic-a::net-a", "mac": "02:00:00:00:00:01", "tap": "tap-nic-a::net-a"}
        ]),
    );
    seed_sidecar_metadata(
        &h,
        vm_id,
        serde_json::json!([{
            "port_id": "nic-a::net-a",
            "attachment_id": "nic-a",
            "network_id": "net-a",
            "mac_address": "02:00:00:00:00:01",
            "ip_address": "10.200.0.51",
            "cidr": "10.200.0.0/24",
            "gateway": "10.200.0.1",
        }]),
    );
    let vm_dir = vm_dir_path(&h, vm_id);
    std::fs::write(vm_dir.join("seed"), b"blocking-file").unwrap();
    let before_config = std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap();
    let result = h
        .runtime
        .execute(entry(
            OperationKind::DetachNetwork,
            vm_id,
            "op-net-detach-rollback-fails",
            envelope(MutationCommand::DetachNetwork {
                vm_id: VmId::new(vm_id).expect("vm id"),
                attachment_id: "nic-a".to_string(),
            }),
        ))
        .await;
    match result {
        Err(RuntimeFailure::NetworkAttachmentRollbackFailed {
            original, rollback, ..
        }) => {
            assert_eq!(*original, RuntimeFailure::Internal);
            assert!(
                rollback.contains("reattach previous port nic-a::net-a"),
                "combined failure must report failed previous-port reattach: {rollback}"
            );
        }
        other => panic!("expected combined rollback failure, got {other:?}"),
    }
    let log = calls(&h.controller);
    assert!(
        log.iter().any(|call| call == "detach_nic:nic-a::net-a"),
        "detach must have happened before rollback: {log:?}"
    );
    assert!(
        !log.iter().any(|call| call.starts_with("attach_nic:")),
        "an injected rollback reattach failure is not recorded as success: {log:?}"
    );
    assert_eq!(
        std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap(),
        before_config
    );
}

// -------------------------------------------------------------------------
// ADR-053 O2b: Core-managed ONLINE disk attach runtime
// -------------------------------------------------------------------------

const ONLINE_ATTACH_VOLUME: &str = "vol-online-attach";
const ONLINE_ATTACH_ATTACHMENT: &str = "disk-online-attach";

fn online_attach_attachment(volume_id: &str, attachment_id: &str) -> StorageAttachmentRef {
    StorageAttachmentRef {
        attachment_id: attachment_id.to_owned(),
        storage_ref: volume_id.to_owned(),
        read_only: false,
        size_bytes: None,
        seed_from: None,
        backend_class: Some("local".to_owned()),
        nfs_mount_path: None,
        nfs_fsid: None,
        image_type: Some("raw".to_owned()),
        migratable: None,
        direct: None,
        locator: Some(format!("{volume_id}.img")),
        qos: None,
    }
}

fn online_attach_command(volume_id: &str, attachment_id: &str) -> MutationCommand {
    MutationCommand::AttachVolume {
        vm_id: VmId::new(ONLINE_RESIZE_VM).unwrap(),
        attachment: online_attach_attachment(volume_id, attachment_id),
        online: true,
    }
}

fn online_attach_entry(command: MutationCommand, op_id: &str) -> OperationJournalEntry {
    entry(
        OperationKind::AttachVolume,
        ONLINE_RESIZE_VM,
        op_id,
        envelope(command),
    )
}

async fn submit_and_claim_online_attach(
    authority: &AuthorityHandle,
    command: MutationCommand,
    operation_id: &str,
    key: &str,
    attempt_token: &str,
) -> (OperationId, AttemptToken, OperationJournalEntry) {
    let version = authority
        .vm(VmId::new(ONLINE_RESIZE_VM).unwrap())
        .await
        .expect("online attach target VM")
        .resource_version;
    let accepted = authority
        .submit(online_seed_submission(
            command,
            operation_id,
            key,
            Some(version),
        ))
        .await
        .expect("online attach accepted");
    assert_eq!(accepted.disposition, Acceptance::Accepted);
    let token = AttemptToken::new(attempt_token).unwrap();
    let entry = match authority
        .execution_handle()
        .claim_attempt(accepted.operation.id.clone(), token.clone())
        .await
        .expect("claim online attach")
    {
        ClaimResult::Acquired(entry) => entry,
        ClaimResult::Replay(_) => panic!("fresh online attach must be acquired, not replayed"),
        ClaimResult::Refused(_) => panic!("fresh online attach must not be claim-refused"),
    };
    (accepted.operation.id, token, entry)
}

async fn attach_events(
    authority: &AuthorityHandle,
    operation_id: &OperationId,
) -> Vec<cellhv_core_types::OperationEvent> {
    authority
        .list_operation_events(operation_id.clone())
        .await
        .expect("list operation events")
        .into_iter()
        .filter(|event| event.kind.starts_with("attach."))
        .collect()
}

#[tokio::test]
async fn online_attach_requires_observed_device_presence_and_records_durable_evidence() {
    let fixture = OnlineAuthority::running().await;
    let h = harness(None);
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");

    let command = online_attach_command(ONLINE_ATTACH_VOLUME, ONLINE_ATTACH_ATTACHMENT);
    let (operation_id, token, entry) = submit_and_claim_online_attach(
        &fixture.authority,
        command.clone(),
        "op-online-attach-success",
        "online-attach-success-key",
        "attempt-online-attach-success",
    )
    .await;
    let result = h
        .runtime
        .execute(entry)
        .await
        .expect("online attach succeeds")
        .expect("online attach returns metadata");
    assert_eq!(result["volume_id"], serde_json::json!(ONLINE_ATTACH_VOLUME));
    assert_eq!(result["vm_id"], serde_json::json!(ONLINE_RESIZE_VM));
    assert_eq!(
        result["attachment_id"],
        serde_json::json!(ONLINE_ATTACH_ATTACHMENT)
    );
    assert_eq!(result["observed_device_present"], serde_json::json!(true));
    assert_eq!(result["guest_visibility"], serde_json::json!(false));

    let params = h.adapter.added_disk_params.lock().unwrap().clone();
    assert_eq!(params.len(), 1, "exactly one hot-plug");
    assert_eq!(
        params[0].id.as_deref(),
        Some(ONLINE_ATTACH_ATTACHMENT),
        "the explicit attachment id must be the device id, never derived from volume id"
    );
    assert_eq!(
        params[0].path,
        PathBuf::from(format!("/dev/mock/{ONLINE_ATTACH_VOLUME}"))
    );
    let expected_serial =
        chv_hypervisor_api::virtio_blk_serial_for_volume_id(ONLINE_ATTACH_VOLUME).unwrap();
    assert_eq!(
        params[0].serial.as_deref(),
        Some(expected_serial.as_str()),
        "online attach serial must derive from the durable volume id"
    );
    assert_ne!(
        params[0].serial.as_deref(),
        Some(
            chv_hypervisor_api::virtio_blk_serial_for_volume_id(ONLINE_ATTACH_ATTACHMENT)
                .unwrap()
                .as_str()
        ),
        "the distinct attachment id must not become the virtio-blk serial"
    );
    assert_eq!(params[0].image_type.as_deref(), Some("raw"));
    assert!(!params[0].read_only);
    assert!(!params[0].direct);

    let log = calls(&h.controller);
    assert!(
        is_subsequence(
            &log,
            &[
                &format!("open:{ONLINE_ATTACH_VOLUME}"),
                &format!("attach:{ONLINE_ATTACH_VOLUME}"),
            ]
        ),
        "online attach must open the explicit session then attach: {log:?}"
    );
    assert!(
        !log.iter()
            .any(|call| call.starts_with("detach:") || call.starts_with("close:")),
        "successful online attach keeps the session: {log:?}"
    );
    assert!(
        h.adapter.lifecycle_calls.lock().unwrap().is_empty(),
        "online attach must never stop/restart/recreate or stage the VM"
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.pause_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get(ONLINE_RESIZE_VM)
            .map(String::as_str),
        Some("Running"),
        "the VMM stays Running"
    );
    assert!(
        !vm_dir_path(&h, ONLINE_RESIZE_VM)
            .join("vm-config.json")
            .exists(),
        "online attach must not stage a next-boot vm-config.json"
    );

    let events = attach_events(&fixture.authority, &operation_id).await;
    let kinds: Vec<_> = events.iter().map(|event| event.kind.as_str()).collect();
    assert_eq!(
        kinds,
        vec!["attach.session_opened", "attach.device_added"],
        "online attach records durable step evidence, separate from observed device truth"
    );
    assert_eq!(
        events[0].payload["attachment_id"],
        serde_json::json!(ONLINE_ATTACH_ATTACHMENT)
    );
    assert_eq!(
        events[0].payload["volume_id"],
        serde_json::json!(ONLINE_ATTACH_VOLUME)
    );
    assert_eq!(
        events[0].payload["vm_id"],
        serde_json::json!(ONLINE_RESIZE_VM)
    );
    assert_eq!(
        events[1].payload["observed_device_present"],
        serde_json::json!(true)
    );

    fixture
        .authority
        .execution_handle()
        .finish(
            operation_id,
            token,
            TerminalOutcome::Succeeded(Some(result)),
        )
        .await
        .expect("finish online attach");
    fixture.finish().await;
}

#[tokio::test]
async fn online_attach_unobserved_or_ambiguous_add_disk_preserves_session_for_inspection() {
    enum Arm {
        Observation(chv_hypervisor_api::AddedDiskObservation),
        ObserveError(ChvError),
        AddDiskError(ChvError),
    }
    let cases = vec![
        (
            "absent device",
            Arm::Observation(chv_hypervisor_api::AddedDiskObservation::Absent),
        ),
        (
            "uninspectable device",
            Arm::Observation(chv_hypervisor_api::AddedDiskObservation::Uninspectable),
        ),
        (
            "observe error",
            Arm::ObserveError(ChvError::OutcomeUnknown {
                operation: "vm.info".to_owned(),
                reason: "lost inspection reply".to_owned(),
            }),
        ),
        (
            "ambiguous add_disk",
            Arm::AddDiskError(ChvError::OutcomeUnknown {
                operation: "vm.add-disk".to_owned(),
                reason: "reply lost after send".to_owned(),
            }),
        ),
    ];
    for (index, (label, arm)) in cases.into_iter().enumerate() {
        let fixture = OnlineAuthority::running().await;
        let h = harness(None);
        h.runtime
            .bind_migration_authority(fixture.authority.clone())
            .await;
        h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
        match arm {
            Arm::Observation(observation) => {
                h.adapter.set_next_add_disk_observation(observation);
            }
            Arm::ObserveError(error) => {
                h.adapter.fail_next_observe_added_disk_with(error);
            }
            Arm::AddDiskError(error) => {
                h.adapter.fail_next_add_disk_with(error);
            }
        }
        let command = online_attach_command(ONLINE_ATTACH_VOLUME, ONLINE_ATTACH_ATTACHMENT);
        let (operation_id, _token, entry) = submit_and_claim_online_attach(
            &fixture.authority,
            command,
            &format!("op-online-attach-ambiguous-{index}"),
            &format!("online-attach-ambiguous-key-{index}"),
            &format!("attempt-online-attach-ambiguous-{index}"),
        )
        .await;
        let result = h.runtime.execute(entry).await;
        assert!(
            matches!(result, Err(RuntimeFailure::Ambiguous)),
            "{label}: unproven device outcome must be Ambiguous, got {result:?}"
        );
        let log = calls(&h.controller);
        assert!(
            !log.iter()
                .any(|call| call.starts_with("detach:") || call.starts_with("close:")),
            "{label}: ambiguous outcome must preserve the session: {log:?}"
        );
        assert!(
            h.adapter.lifecycle_calls.lock().unwrap().is_empty(),
            "{label}: no stop/restart/recreate/rollback"
        );
        assert!(
            !vm_dir_path(&h, ONLINE_RESIZE_VM)
                .join("vm-config.json")
                .exists(),
            "{label}: online attach never stages vm-config.json"
        );
        let events = attach_events(&fixture.authority, &operation_id).await;
        let kinds: Vec<_> = events.iter().map(|event| event.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["attach.session_opened"],
            "{label}: no device_added evidence without positive observation"
        );
        assert_eq!(
            fixture
                .authority
                .operation(operation_id)
                .await
                .unwrap()
                .operation
                .status,
            OperationStatus::Running,
            "{label}: operation remains non-terminal for inspection"
        );
        fixture.finish().await;
    }
}

#[tokio::test]
async fn online_attach_proven_not_applied_add_disk_unwinds_session() {
    let fixture = OnlineAuthority::running().await;
    let h = harness(None);
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
    h.adapter
        .fail_next_add_disk_with(ChvError::AttachDiskNotApplied {
            reason: "vm.add-disk was proven absent on re-inspection".to_owned(),
        });
    let command = online_attach_command(ONLINE_ATTACH_VOLUME, ONLINE_ATTACH_ATTACHMENT);
    let (operation_id, _token, entry) = submit_and_claim_online_attach(
        &fixture.authority,
        command,
        "op-online-attach-not-applied",
        "online-attach-not-applied-key",
        "attempt-online-attach-not-applied",
    )
    .await;
    let result = h.runtime.execute(entry).await;
    assert!(
        matches!(result, Err(RuntimeFailure::AttachDiskNotApplied)),
        "proven-not-applied add_disk keeps its typed code, got {result:?}"
    );
    assert!(
        h.adapter.added_disks.lock().unwrap().is_empty(),
        "the failed hot-plug is never recorded as applied"
    );
    let log = calls(&h.controller);
    assert!(
        is_subsequence(
            &log,
            &[
                &format!("open:{ONLINE_ATTACH_VOLUME}"),
                &format!("attach:{ONLINE_ATTACH_VOLUME}"),
                &format!("detach:{ONLINE_ATTACH_VOLUME}"),
                &format!("close:{ONLINE_ATTACH_VOLUME}"),
            ]
        ),
        "proven-not-applied must unwind detach+close: {log:?}"
    );
    assert!(
        h.adapter.lifecycle_calls.lock().unwrap().is_empty(),
        "unwind must not touch VMM lifecycle"
    );
    assert!(
        !vm_dir_path(&h, ONLINE_RESIZE_VM)
            .join("vm-config.json")
            .exists(),
        "online attach must not stage the failed disk for next boot"
    );
    let events = attach_events(&fixture.authority, &operation_id).await;
    let kinds: Vec<_> = events.iter().map(|event| event.kind.as_str()).collect();
    assert_eq!(kinds, vec!["attach.session_opened"]);
    fixture.finish().await;
}

#[tokio::test]
async fn online_attach_refuses_unqualified_fields_and_legacy_identity_before_side_effects() {
    let canonical = online_attach_attachment(ONLINE_ATTACH_VOLUME, ONLINE_ATTACH_ATTACHMENT);
    struct Case {
        label: &'static str,
        attachment: StorageAttachmentRef,
        expected: RuntimeFailure,
    }
    let cases = vec![
        Case {
            label: "legacy derived id",
            attachment: StorageAttachmentRef {
                attachment_id: ONLINE_ATTACH_VOLUME.to_owned(),
                ..canonical.clone()
            },
            expected: RuntimeFailure::AttachLegacyIdForbidden,
        },
        Case {
            label: "read-only",
            attachment: StorageAttachmentRef {
                read_only: true,
                ..canonical.clone()
            },
            expected: RuntimeFailure::AttachOnlineFieldsInvalid,
        },
        Case {
            label: "size provisioning hint",
            attachment: StorageAttachmentRef {
                size_bytes: Some(4096),
                ..canonical.clone()
            },
            expected: RuntimeFailure::AttachOnlineFieldsInvalid,
        },
        Case {
            label: "seed copy hint",
            attachment: StorageAttachmentRef {
                seed_from: Some("vol-seed".to_owned()),
                ..canonical.clone()
            },
            expected: RuntimeFailure::AttachOnlineFieldsInvalid,
        },
        Case {
            label: "non-local backend",
            attachment: StorageAttachmentRef {
                backend_class: Some("nfs".to_owned()),
                ..canonical.clone()
            },
            expected: RuntimeFailure::AttachOnlineFieldsInvalid,
        },
        Case {
            label: "nfs export identity",
            attachment: StorageAttachmentRef {
                nfs_mount_path: Some("/mnt/chv-shared".to_owned()),
                nfs_fsid: Some("0x5f3a1c2b0000000a".to_owned()),
                migratable: Some(false),
                ..canonical.clone()
            },
            expected: RuntimeFailure::AttachOnlineFieldsInvalid,
        },
        Case {
            label: "qcow2 image",
            attachment: StorageAttachmentRef {
                image_type: Some("qcow2".to_owned()),
                ..canonical.clone()
            },
            expected: RuntimeFailure::AttachOnlineFieldsInvalid,
        },
        Case {
            label: "direct hint",
            attachment: StorageAttachmentRef {
                direct: Some(true),
                ..canonical.clone()
            },
            expected: RuntimeFailure::AttachOnlineFieldsInvalid,
        },
        Case {
            label: "non-canonical locator",
            attachment: StorageAttachmentRef {
                locator: Some("other.img".to_owned()),
                ..canonical.clone()
            },
            expected: RuntimeFailure::AttachOnlineFieldsInvalid,
        },
        Case {
            label: "missing locator",
            attachment: StorageAttachmentRef {
                locator: None,
                ..canonical.clone()
            },
            expected: RuntimeFailure::AttachOnlineFieldsInvalid,
        },
    ];
    for case in cases {
        let h = harness(None);
        let command = MutationCommand::AttachVolume {
            vm_id: VmId::new(ONLINE_RESIZE_VM).unwrap(),
            attachment: case.attachment,
            online: true,
        };
        let result = h
            .runtime
            .execute(online_attach_entry(command, "op-online-attach-fields"))
            .await;
        assert!(
            matches!(result, Err(ref failure) if std::mem::discriminant(failure) == std::mem::discriminant(&case.expected)),
            "{}: expected {:?}, got {result:?}",
            case.label,
            case.expected
        );
        assert!(
            calls(&h.controller).is_empty(),
            "{}: must refuse before any stord side effect",
            case.label
        );
        assert!(
            h.adapter.added_disk_params.lock().unwrap().is_empty(),
            "{}: must refuse before add-disk",
            case.label
        );
    }
}

#[tokio::test]
async fn online_attach_refuses_authority_vmm_state_and_attachment_conflicts_without_fallback() {
    // Missing bound Core authority.
    let h = harness(None);
    h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
    let result = h
        .runtime
        .execute(online_attach_entry(
            online_attach_command(ONLINE_ATTACH_VOLUME, ONLINE_ATTACH_ATTACHMENT),
            "op-online-attach-no-authority",
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::RuntimeUnavailable)),
        "missing Core authority must fail closed before stord, got {result:?}"
    );
    assert!(calls(&h.controller).is_empty());
    assert!(h.adapter.added_disk_params.lock().unwrap().is_empty());

    // Authority VM missing (manual entry bypasses submission-time validation;
    // the runtime must still fail closed).
    let fixture = OnlineAuthority::running().await;
    let h = harness(None);
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    let result = h
        .runtime
        .execute(entry(
            OperationKind::AttachVolume,
            "vm-ghost",
            "op-online-attach-ghost",
            envelope(MutationCommand::AttachVolume {
                vm_id: VmId::new("vm-ghost").unwrap(),
                attachment: online_attach_attachment(
                    ONLINE_ATTACH_VOLUME,
                    ONLINE_ATTACH_ATTACHMENT,
                ),
                online: true,
            }),
        ))
        .await;
    assert!(
        matches!(result, Err(RuntimeFailure::AttachVmNotFound)),
        "missing authority VM must be typed, got {result:?}"
    );
    assert!(calls(&h.controller).is_empty());
    assert!(h.adapter.added_disk_params.lock().unwrap().is_empty());
    fixture.finish().await;

    // Authority observed Paused / Unknown.
    for (observed, expected) in [
        (
            ObservedPowerState::Paused,
            RuntimeFailure::AttachVmNotRunning,
        ),
        (
            ObservedPowerState::Unknown,
            RuntimeFailure::AttachVmStateUnobserved,
        ),
    ] {
        let fixture = OnlineAuthority::running().await;
        let h = harness(None);
        h.runtime
            .bind_migration_authority(fixture.authority.clone())
            .await;
        h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
        let command = online_attach_command(ONLINE_ATTACH_VOLUME, ONLINE_ATTACH_ATTACHMENT);
        let (_op, _token, claimed) = submit_and_claim_online_attach(
            &fixture.authority,
            command,
            "op-online-attach-observed",
            "online-attach-observed-key",
            "attempt-online-attach-observed",
        )
        .await;
        fixture
            .authority
            .persist_observed_vm_state(VmId::new(ONLINE_RESIZE_VM).unwrap(), observed)
            .await
            .unwrap();
        let result = h.runtime.execute(claimed).await;
        assert!(
            matches!(result, Err(ref failure) if std::mem::discriminant(failure) == std::mem::discriminant(&expected)),
            "authority observed {observed:?}: expected {expected:?}, got {result:?}"
        );
        assert!(calls(&h.controller).is_empty());
        assert!(h.adapter.added_disk_params.lock().unwrap().is_empty());
        assert!(h.adapter.lifecycle_calls.lock().unwrap().is_empty());
        fixture.finish().await;
    }

    // Authority desired Paused while observed Running.
    let fixture = OnlineAuthority::running().await;
    let h = harness(None);
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
    let command = online_attach_command(ONLINE_ATTACH_VOLUME, ONLINE_ATTACH_ATTACHMENT);
    let (_op, _token, claimed) = submit_and_claim_online_attach(
        &fixture.authority,
        command,
        "op-online-attach-desired",
        "online-attach-desired-key",
        "attempt-online-attach-desired",
    )
    .await;
    let vm_id = VmId::new(ONLINE_RESIZE_VM).unwrap();
    let version = fixture
        .authority
        .vm(vm_id.clone())
        .await
        .unwrap()
        .resource_version;
    fixture
        .authority
        .submit(online_seed_submission(
            MutationCommand::PauseVm { vm_id },
            "op-online-attach-pause",
            "online-attach-pause-key",
            Some(version),
        ))
        .await
        .unwrap();
    let result = h.runtime.execute(claimed).await;
    assert!(
        matches!(result, Err(RuntimeFailure::AttachVmNotRunning)),
        "authority desired Paused must refuse, got {result:?}"
    );
    assert!(calls(&h.controller).is_empty());
    assert!(h.adapter.added_disk_params.lock().unwrap().is_empty());
    fixture.finish().await;

    // Live VMM not Running / missing / unreachable.
    for (label, seed_state, vm_info_error, expected) in [
        (
            "vmm paused",
            Some("Paused"),
            None,
            RuntimeFailure::AttachVmNotRunning,
        ),
        ("vmm missing", None, None, RuntimeFailure::AttachVmNotFound),
        (
            "vmm unreachable",
            Some("Running"),
            Some(ChvError::Internal {
                reason: "vmm socket unavailable".to_owned(),
            }),
            RuntimeFailure::AttachVmUnreachable,
        ),
    ] {
        let fixture = OnlineAuthority::running().await;
        let h = harness(None);
        h.runtime
            .bind_migration_authority(fixture.authority.clone())
            .await;
        if let Some(state) = seed_state {
            h.adapter.seed_vm(ONLINE_RESIZE_VM, state);
        }
        if let Some(error) = vm_info_error {
            h.adapter.fail_next_vm_info_with(error);
        }
        let command = online_attach_command(ONLINE_ATTACH_VOLUME, ONLINE_ATTACH_ATTACHMENT);
        let (_op, _token, claimed) = submit_and_claim_online_attach(
            &fixture.authority,
            command,
            &format!("op-online-attach-vmm-{}", label.replace(' ', "-")),
            &format!("online-attach-vmm-key-{}", label.replace(' ', "-")),
            &format!("attempt-online-attach-vmm-{}", label.replace(' ', "-")),
        )
        .await;
        let result = h.runtime.execute(claimed).await;
        assert!(
            matches!(result, Err(ref failure) if std::mem::discriminant(failure) == std::mem::discriminant(&expected)),
            "{label}: expected {expected:?}, got {result:?}"
        );
        assert!(calls(&h.controller).is_empty(), "{label}: no stord open");
        assert!(
            h.adapter.added_disk_params.lock().unwrap().is_empty(),
            "{label}: no add-disk"
        );
        assert!(
            h.adapter.lifecycle_calls.lock().unwrap().is_empty(),
            "{label}: never stop/restart/recreate"
        );
        assert!(
            !vm_dir_path(&h, ONLINE_RESIZE_VM)
                .join("vm-config.json")
                .exists(),
            "{label}: never stage next-boot config"
        );
        fixture.finish().await;
    }

    // Active attachment oracle conflict.
    let fixture = OnlineAuthority::running().await;
    let h = harness_with(|rt| {
        rt.with_volume_in_use(Arc::new(StaticAnyAttachment(ONLINE_RESIZE_VM.to_owned())))
    });
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
    let command = online_attach_command(ONLINE_ATTACH_VOLUME, ONLINE_ATTACH_ATTACHMENT);
    let (_op, _token, claimed) = submit_and_claim_online_attach(
        &fixture.authority,
        command,
        "op-online-attach-active",
        "online-attach-active-key",
        "attempt-online-attach-active",
    )
    .await;
    let result = h.runtime.execute(claimed).await;
    assert!(
        matches!(result, Err(RuntimeFailure::AttachVolumeAttached)),
        "active attachment must refuse, got {result:?}"
    );
    assert!(calls(&h.controller).is_empty());
    assert!(h.adapter.added_disk_params.lock().unwrap().is_empty());
    fixture.finish().await;

    // Resident side-effect conflict: an existing in-memory attachment for the
    // same volume must refuse before a second stord open/hot-plug.
    let fixture = OnlineAuthority::running().await;
    let h = harness(None);
    h.runtime
        .execute(entry(
            OperationKind::CreateVm,
            ONLINE_RESIZE_VM,
            "op-online-attach-create",
            envelope(MutationCommand::CreateVm {
                definition: definition(ONLINE_RESIZE_VM, 0, 0),
            }),
        ))
        .await
        .expect("create VM for side-effect entry");
    h.runtime
        .execute(entry(
            OperationKind::AttachVolume,
            ONLINE_RESIZE_VM,
            "op-online-attach-offline-seed",
            envelope(MutationCommand::AttachVolume {
                vm_id: VmId::new(ONLINE_RESIZE_VM).unwrap(),
                attachment: StorageAttachmentRef {
                    attachment_id: "offline-seed".to_owned(),
                    storage_ref: ONLINE_ATTACH_VOLUME.to_owned(),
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
                },
                online: false,
            }),
        ))
        .await
        .expect("seed offline side effect");
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    let calls_before = calls(&h.controller);
    let command = online_attach_command(ONLINE_ATTACH_VOLUME, ONLINE_ATTACH_ATTACHMENT);
    let (_op, _token, claimed) = submit_and_claim_online_attach(
        &fixture.authority,
        command,
        "op-online-attach-side-effect",
        "online-attach-side-effect-key",
        "attempt-online-attach-side-effect",
    )
    .await;
    let result = h.runtime.execute(claimed).await;
    assert!(
        matches!(result, Err(RuntimeFailure::AttachAttachmentConflict)),
        "resident side-effect conflict must refuse, got {result:?}"
    );
    assert_eq!(
        calls(&h.controller),
        calls_before,
        "conflict refusal must not open/attach stord again"
    );
    assert!(
        h.adapter.lifecycle_calls.lock().unwrap().is_empty(),
        "conflict refusal must not touch VMM lifecycle"
    );
    fixture.finish().await;
}

#[tokio::test]
async fn online_attach_explicit_handle_mismatch_close_failure_escalates_with_both_causes() {
    let fixture = OnlineAuthority::running().await;
    let h = harness(None);
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
    h.controller
        .return_next_open_attachment_handle("stord-returned-wrong-handle");
    h.controller.fail_step_once("close:1");

    let command = online_attach_command(ONLINE_ATTACH_VOLUME, ONLINE_ATTACH_ATTACHMENT);
    let (operation_id, _token, entry) = submit_and_claim_online_attach(
        &fixture.authority,
        command,
        "op-online-attach-handle-mismatch-close-fail",
        "online-attach-handle-mismatch-close-fail-key",
        "attempt-online-attach-handle-mismatch-close-fail",
    )
    .await;
    let result = h.runtime.execute(entry).await;
    let Err(failure) = result else {
        panic!("mismatched explicit handle with failed close must escalate: {result:?}");
    };
    let RuntimeFailure::VolumeSessionCleanupFailed {
        ref original,
        ref original_detail,
        ref cleanup,
    } = failure
    else {
        panic!("expected VolumeSessionCleanupFailed, got {failure:?}");
    };
    assert_eq!(original.as_ref(), &RuntimeFailure::Conflict);
    assert_eq!(failure.code(), "RUNTIME_UNAVAILABLE");
    assert!(
        original_detail.contains("stord-returned-wrong-handle")
            && original_detail.contains(ONLINE_ATTACH_ATTACHMENT),
        "must retain the handle mismatch identity: {original_detail}"
    );
    assert!(
        cleanup.contains("mock injected failure at close:1"),
        "must retain the failed close cause: {cleanup}"
    );

    let log = calls(&h.controller);
    assert!(
        log.iter()
            .any(|call| call == &format!("open:{ONLINE_ATTACH_VOLUME}")),
        "open must precede the mismatch close: {log:?}"
    );
    assert!(
        !log.iter()
            .any(|call| call.starts_with("attach:") || call.starts_with("close:")),
        "neither the refused attach nor the failed close may be recorded as success: {log:?}"
    );
    assert!(
        h.adapter.added_disk_params.lock().unwrap().is_empty(),
        "mismatched explicit handle must never reach add-disk"
    );
    assert!(
        attach_events(&fixture.authority, &operation_id)
            .await
            .is_empty(),
        "mismatch happens before attach.session_opened evidence"
    );
    fixture.finish().await;
}

#[tokio::test]
async fn online_attach_explicit_handle_mismatch_unwinds_and_returns_conflict_when_close_succeeds() {
    let fixture = OnlineAuthority::running().await;
    let h = harness(None);
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    h.adapter.seed_vm(ONLINE_RESIZE_VM, "Running");
    h.controller
        .return_next_open_attachment_handle("stord-returned-wrong-handle");

    let command = online_attach_command(ONLINE_ATTACH_VOLUME, ONLINE_ATTACH_ATTACHMENT);
    let (_operation_id, _token, entry) = submit_and_claim_online_attach(
        &fixture.authority,
        command,
        "op-online-attach-handle-mismatch-close-ok",
        "online-attach-handle-mismatch-close-ok-key",
        "attempt-online-attach-handle-mismatch-close-ok",
    )
    .await;
    let result = h.runtime.execute(entry).await;
    assert!(
        matches!(result, Err(RuntimeFailure::Conflict)),
        "mismatched explicit handle without close failure stays typed Conflict: {result:?}"
    );
    let log = calls(&h.controller);
    assert!(
        is_subsequence(
            &log,
            &[
                &format!("open:{ONLINE_ATTACH_VOLUME}"),
                &format!("close:{ONLINE_ATTACH_VOLUME}"),
            ]
        ),
        "mismatch must close the returned handle: {log:?}"
    );
    assert!(
        !log.iter().any(|call| call.starts_with("attach:")),
        "mismatch must never attach: {log:?}"
    );
    assert!(h.adapter.added_disk_params.lock().unwrap().is_empty());
    fixture.finish().await;
}

#[tokio::test]
async fn attach_failure_followed_by_close_failure_escalates_with_both_causes() {
    let h = harness(None);
    let vm_id = "vm-attach-cleanup-fail";
    let volume_id = "vol-attach-cleanup-fail";
    h.controller.fail_step_once("attach:1");
    h.controller.fail_step_once("close:1");
    let attachment = StorageAttachmentRef {
        attachment_id: "disk-attach-cleanup-fail".to_string(),
        storage_ref: volume_id.to_string(),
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
    };
    let result = h
        .runtime
        .execute(entry(
            OperationKind::AttachVolume,
            vm_id,
            "op-attach-cleanup-fail",
            envelope(MutationCommand::AttachVolume {
                vm_id: VmId::new(vm_id).unwrap(),
                attachment,
                online: false,
            }),
        ))
        .await;
    let Err(failure) = result else {
        panic!("attach + close failure must escalate: {result:?}");
    };
    let RuntimeFailure::VolumeSessionCleanupFailed {
        ref original,
        ref original_detail,
        ref cleanup,
    } = failure
    else {
        panic!("expected VolumeSessionCleanupFailed, got {failure:?}");
    };
    assert_eq!(original.as_ref(), &RuntimeFailure::Internal);
    assert_eq!(failure.code(), "RUNTIME_UNAVAILABLE");
    assert!(
        original_detail.contains("mock injected failure at attach:1"),
        "must retain the attach cause: {original_detail}"
    );
    assert!(
        cleanup.contains("mock injected failure at close:1"),
        "must retain the close cause: {cleanup}"
    );

    let log = calls(&h.controller);
    assert!(
        log.iter().any(|call| call == &format!("open:{volume_id}")),
        "open must precede the failed attach: {log:?}"
    );
    assert!(
        !log.iter()
            .any(|call| call.starts_with("attach:") || call.starts_with("close:")),
        "injected attach/close failures must not be recorded as success: {log:?}"
    );
    assert!(
        h.adapter.added_disk_params.lock().unwrap().is_empty(),
        "failed stord attach must never reach add-disk"
    );
    assert!(
        h.adapter.lifecycle_calls.lock().unwrap().is_empty(),
        "cleanup failure must not touch VMM lifecycle"
    );
}

// -------------------------------------------------------------------------
// ADR-053 O2c: Core-managed ONLINE NIC attach runtime
// -------------------------------------------------------------------------

const ONLINE_NIC_VM: &str = ONLINE_RESIZE_VM;

fn online_network_attachment(
    attachment_id: &str,
    network_ref: &str,
    mac: &str,
) -> NetworkAttachmentRef {
    NetworkAttachmentRef {
        attachment_id: attachment_id.to_string(),
        network_ref: network_ref.to_string(),
        mac_address: Some(mac.to_string()),
        addressing: Some(cellhv_core_types::NicAddressing {
            ip_address: "10.201.0.21".to_string(),
            cidr: "10.201.0.0/24".to_string(),
            gateway: "10.201.0.1".to_string(),
        }),
        firewall_policy_json: None,
        l2: Some(cellhv_core_types::NetworkAttachmentL2 {
            uplink_iface: Some("eth0".to_string()),
            ..Default::default()
        }),
    }
}

fn online_network_attach_command(attachment: NetworkAttachmentRef) -> MutationCommand {
    MutationCommand::AttachNetwork {
        vm_id: VmId::new(ONLINE_NIC_VM).unwrap(),
        attachment,
        online: true,
    }
}

fn online_network_seed(h: &Harness) {
    seed_network_config(
        h,
        ONLINE_NIC_VM,
        "Running",
        serde_json::json!([
            {"mac": "02:00:00:00:00:99", "tap": "tap-legacy"}
        ]),
    );
}

#[tokio::test]
async fn online_network_attach_uses_live_path_and_replay_never_duplicates_nic() {
    let fixture = OnlineAuthority::running().await;
    let h = harness(None);
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    online_network_seed(&h);
    let attachment = online_network_attachment("nic-online-a", "net-online", "02:00:00:00:00:21");
    let (operation_id, token, entry) = submit_and_claim_online_attach(
        &fixture.authority,
        online_network_attach_command(attachment.clone()),
        "op-online-net-attach",
        "online-net-attach-key",
        "attempt-online-net-attach",
    )
    .await;
    let result = h
        .runtime
        .execute(entry.clone())
        .await
        .expect("online NIC attach succeeds")
        .expect("online NIC attach returns metadata");
    assert_eq!(result["vm_id"], serde_json::json!(ONLINE_NIC_VM));
    assert_eq!(result["attachment_id"], serde_json::json!("nic-online-a"));
    assert_eq!(result["network_id"], serde_json::json!("net-online"));
    assert_eq!(
        result["port_id"],
        serde_json::json!("nic-online-a::net-online")
    );
    assert_eq!(result["observed_device_present"], serde_json::json!(true));
    assert_eq!(result["guest_visibility"], serde_json::json!(false));

    let params = h.adapter.added_net_params.lock().unwrap().clone();
    assert_eq!(params.len(), 1, "exactly one live NIC add");
    assert_eq!(params[0].id.as_deref(), Some("nic-online-a::net-online"));
    assert_eq!(params[0].tap_name, "tap-nic-online-a::net-online");
    assert_eq!(params[0].mac_address, "02:00:00:00:00:21");

    let log = calls(&h.controller);
    assert!(
        is_subsequence(
            &log,
            &["ensure:net-online", "attach_nic:nic-online-a::net-online",]
        ),
        "online attach must ensure topology/firewall and nwd port: {log:?}"
    );
    assert!(
        log.iter()
            .any(|call| call.starts_with("policy:net-online:")),
        "firewall must be applied before the port: {log:?}"
    );
    assert!(
        !log.iter().any(|call| call.starts_with("detach_nic:")),
        "successful online attach must keep the port: {log:?}"
    );
    assert!(
        h.adapter.lifecycle_calls.lock().unwrap().is_empty(),
        "online NIC attach must never stop/restart/recreate the VM"
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.pause_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get(ONLINE_NIC_VM)
            .map(String::as_str),
        Some("Running")
    );

    let vm_dir = vm_dir_path(&h, ONLINE_NIC_VM);
    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap())
            .unwrap();
    let net = config["net"].as_array().unwrap();
    assert_eq!(net.len(), 2, "legacy NIC plus the new NIC: {net:?}");
    assert_eq!(net[1]["id"], "nic-online-a::net-online");
    assert_eq!(net[1]["mac"], "02:00:00:00:00:21");
    assert_eq!(net[1]["tap"], "tap-nic-online-a::net-online");
    let metadata = std::fs::read_to_string(vm_dir.join("network-attachments.json")).unwrap();
    assert!(metadata.contains("nic-online-a"), "{metadata}");

    let events = attach_events(&fixture.authority, &operation_id).await;
    let kinds: Vec<_> = events.iter().map(|event| event.kind.as_str()).collect();
    assert_eq!(
        kinds,
        vec!["attach.network_port_attached", "attach.device_added"],
        "online NIC attach records durable port/device evidence"
    );
    assert_eq!(
        events[0].payload["port_id"],
        serde_json::json!("nic-online-a::net-online")
    );
    assert_eq!(
        events[1].payload["observed_device_present"],
        serde_json::json!(true)
    );

    // Replay converges without adding a duplicate NIC or config entry.
    let replay = h
        .runtime
        .execute(entry)
        .await
        .expect("online NIC replay converges")
        .expect("replay metadata");
    assert_eq!(
        replay["port_id"],
        serde_json::json!("nic-online-a::net-online")
    );
    assert_eq!(
        h.adapter.added_net_params.lock().unwrap().len(),
        1,
        "replay must never apply a duplicate NIC"
    );
    assert_eq!(h.adapter.added_nets.lock().unwrap().len(), 1);
    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap())
            .unwrap();
    assert_eq!(config["net"].as_array().unwrap().len(), 2);
    assert!(
        !calls(&h.controller)
            .iter()
            .any(|call| call.starts_with("detach_nic:")),
        "replay must not remove the live port"
    );

    fixture
        .authority
        .execution_handle()
        .finish(
            operation_id,
            token,
            TerminalOutcome::Succeeded(Some(result)),
        )
        .await
        .expect("finish online NIC attach");
    fixture.finish().await;
}

#[tokio::test]
async fn online_network_attach_propagates_nondefault_mtu_to_add_net_and_artifacts() {
    let fixture = OnlineAuthority::running().await;
    let h = harness(None);
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    online_network_seed(&h);
    let mut attachment =
        online_network_attachment("nic-online-mtu", "net-mtu", "02:00:00:00:00:23");
    attachment.l2.as_mut().unwrap().mtu = Some(1400);
    let (_, _, entry) = submit_and_claim_online_attach(
        &fixture.authority,
        online_network_attach_command(attachment),
        "op-online-net-attach-mtu",
        "online-net-attach-mtu-key",
        "attempt-online-net-attach-mtu",
    )
    .await;
    let result = h
        .runtime
        .execute(entry)
        .await
        .expect("online NIC attach succeeds")
        .expect("online NIC attach returns metadata");
    assert_eq!(result["observed_device_present"], serde_json::json!(true));

    let params = h.adapter.added_net_params.lock().unwrap().clone();
    assert_eq!(params.len(), 1);
    assert_eq!(
        params[0].mtu,
        Some(1400),
        "online add_net must carry the effective non-default MTU"
    );
    assert!(
        h.controller
            .network_l2_mtus
            .lock()
            .unwrap()
            .contains(&("net-mtu".to_string(), Some(1400))),
        "online attach must propagate the L2 MTU to topology ensure"
    );
    let vm_dir = vm_dir_path(&h, ONLINE_NIC_VM);
    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap())
            .unwrap();
    let net = config["net"].as_array().expect("net array");
    assert_eq!(net.len(), 2, "legacy NIC plus online NIC: {net:?}");
    assert_eq!(net[1]["mtu"], serde_json::json!(1400));
    let sidecar: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(vm_dir.join("network-attachments.json")).unwrap(),
    )
    .unwrap();
    let entry = sidecar["attachments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["port_id"] == "nic-online-mtu::net-mtu")
        .expect("online sidecar entry");
    assert_eq!(entry["mtu"], serde_json::json!(1400));
    fixture.finish().await;
}

#[tokio::test]
async fn online_vm_network_attach_persists_derived_net_queues_for_boot_vcpus() {
    let fixture = OnlineAuthority::running().await;
    let h = harness(None);
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    seed_network_config_with_cpus(&h, ONLINE_NIC_VM, "Running", serde_json::json!([]), 4);
    let attachment = online_network_attachment("nic-online-mq", "net-mq", "02:00:00:00:00:22");
    let (_, _, entry) = submit_and_claim_online_attach(
        &fixture.authority,
        online_network_attach_command(attachment),
        "op-online-net-attach-mq",
        "online-net-attach-mq-key",
        "attempt-online-net-attach-mq",
    )
    .await;
    let result = h
        .runtime
        .execute(entry)
        .await
        .expect("online NIC attach succeeds")
        .expect("online NIC attach returns metadata");
    assert_eq!(result["observed_device_present"], serde_json::json!(true));

    let config: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(vm_dir_path(&h, ONLINE_NIC_VM).join("vm-config.json"))
            .expect("config"),
    )
    .expect("config json");
    let net = config["net"].as_array().expect("net array");
    assert_eq!(net.len(), 1);
    assert_eq!(
        net[0],
        serde_json::json!({
            "id": "nic-online-mq::net-mq",
            "mac": "02:00:00:00:00:22",
            "tap": "tap-nic-online-mq::net-mq",
            "num_queues": 8,
        }),
        "Core online attach must persist the 4-vCPU derived NIC queue layout"
    );
    assert_eq!(
        *h.controller.nic_attach_multi_queue.lock().unwrap(),
        vec![true],
        "4-vCPU online attach must create a multi_queue tap"
    );
    fixture.finish().await;
}

#[tokio::test]
async fn online_network_attach_proven_not_applied_rolls_back_port_and_reports_rollback_failure() {
    for (rollback_fails, expect_combined) in [(false, false), (true, true)] {
        let fixture = OnlineAuthority::running().await;
        let h = harness(if rollback_fails {
            Some("detach_nic:1")
        } else {
            None
        });
        h.runtime
            .bind_migration_authority(fixture.authority.clone())
            .await;
        online_network_seed(&h);
        h.adapter
            .fail_next_add_net_with(ChvError::AttachNetNotApplied {
                reason: "proven absent after re-inspection".to_string(),
            });
        let attachment =
            online_network_attachment("nic-online-a", "net-online", "02:00:00:00:00:22");
        let (_operation_id, _token, entry) = submit_and_claim_online_attach(
            &fixture.authority,
            online_network_attach_command(attachment),
            if rollback_fails {
                "op-online-net-not-applied-rb-fail"
            } else {
                "op-online-net-not-applied"
            },
            if rollback_fails {
                "online-net-not-applied-rb-fail-key"
            } else {
                "online-net-not-applied-key"
            },
            if rollback_fails {
                "attempt-online-net-not-applied-rb-fail"
            } else {
                "attempt-online-net-not-applied"
            },
        )
        .await;
        let result = h.runtime.execute(entry).await;
        if expect_combined {
            match result {
                Err(RuntimeFailure::NetworkAttachmentRollbackFailed {
                    original, rollback, ..
                }) => {
                    assert_eq!(*original, RuntimeFailure::AttachNetNotApplied);
                    assert!(
                        rollback.contains("detach new port nic-online-a::net-online"),
                        "{rollback}"
                    );
                }
                other => panic!("expected combined rollback failure, got {other:?}"),
            }
        } else {
            assert!(
                matches!(result, Err(RuntimeFailure::AttachNetNotApplied)),
                "proven not-applied must stay typed, got {result:?}"
            );
        }
        let log = calls(&h.controller);
        assert!(
            log.iter()
                .any(|call| call == "attach_nic:nic-online-a::net-online"),
            "port was attached before the pre-device failure: {log:?}"
        );
        if rollback_fails {
            assert!(
                !log.iter().any(|call| call.starts_with("detach_nic:")),
                "injected detach failure is not recorded as success: {log:?}"
            );
        } else {
            assert!(
                log.iter()
                    .any(|call| call == "detach_nic:nic-online-a::net-online"),
                "proven not-applied must roll back the new port: {log:?}"
            );
        }
        assert!(
            h.adapter.added_net_params.lock().unwrap().is_empty(),
            "not-applied device must not be recorded live"
        );
        let config: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(vm_dir_path(&h, ONLINE_NIC_VM).join("vm-config.json"))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            config["net"].as_array().unwrap().len(),
            1,
            "pre-device failure must not persist the new NIC"
        );
        fixture.finish().await;
    }
}

#[tokio::test]
async fn online_network_attach_proven_not_applied_preserves_reused_tap_and_reports_rollback_failure(
) {
    for (rollback_fails, expect_combined) in [(false, false), (true, true)] {
        let fixture = OnlineAuthority::running().await;
        let h = harness(if rollback_fails {
            Some("rollback_nic_preserve_tap:1")
        } else {
            None
        });
        h.controller
            .mark_existing_tap_nic("nic-online-a::net-online");
        h.runtime
            .bind_migration_authority(fixture.authority.clone())
            .await;
        online_network_seed(&h);
        h.adapter
            .fail_next_add_net_with(ChvError::AttachNetNotApplied {
                reason: "proven absent after re-inspection".to_string(),
            });
        let attachment =
            online_network_attachment("nic-online-a", "net-online", "02:00:00:00:00:25");
        let (_operation_id, _token, entry) = submit_and_claim_online_attach(
            &fixture.authority,
            online_network_attach_command(attachment),
            if rollback_fails {
                "op-online-net-reused-tap-rb-fail"
            } else {
                "op-online-net-reused-tap"
            },
            if rollback_fails {
                "online-net-reused-tap-rb-fail-key"
            } else {
                "online-net-reused-tap-key"
            },
            if rollback_fails {
                "attempt-online-net-reused-tap-rb-fail"
            } else {
                "attempt-online-net-reused-tap"
            },
        )
        .await;
        let result = h.runtime.execute(entry).await;
        if expect_combined {
            match result {
                Err(RuntimeFailure::NetworkAttachmentRollbackFailed {
                    original, rollback, ..
                }) => {
                    assert_eq!(*original, RuntimeFailure::AttachNetNotApplied);
                    assert!(
                        rollback.contains("rollback reused-tap port nic-online-a::net-online"),
                        "{rollback}"
                    );
                }
                other => panic!("expected combined rollback failure, got {other:?}"),
            }
        } else {
            assert!(
                matches!(result, Err(RuntimeFailure::AttachNetNotApplied)),
                "proven not-applied must stay typed, got {result:?}"
            );
        }
        let log = calls(&h.controller);
        assert!(
            log.iter()
                .any(|call| call == "attach_nic:nic-online-a::net-online"),
            "port was attached before the pre-device failure: {log:?}"
        );
        assert!(
            !log.iter().any(|call| call.starts_with("detach_nic:")),
            "reused pre-existing tap must never be deleted: {log:?}"
        );
        if rollback_fails {
            assert!(
                !log.iter()
                    .any(|call| call.starts_with("rollback_nic_preserve_tap:")),
                "injected rollback failure is not recorded as success: {log:?}"
            );
        } else {
            assert!(
                log.iter()
                    .any(|call| call == "rollback_nic_preserve_tap:nic-online-a::net-online"),
                "proven not-applied must release the new port while preserving the reused tap: {log:?}"
            );
        }
        assert!(
            h.adapter.added_net_params.lock().unwrap().is_empty(),
            "not-applied device must not be recorded live"
        );
        fixture.finish().await;
    }
}

#[tokio::test]
async fn online_network_attach_ambiguous_and_post_device_failures_preserve_live_port() {
    // Generic/unknown add-net errors, absent/uninspectable observations, and
    // config convergence failures all preserve the live port/NIC.
    for mode in [
        "add-error",
        "unknown-state",
        "observe-absent",
        "config-fail",
    ] {
        let fixture = OnlineAuthority::running().await;
        let h = harness(None);
        h.runtime
            .bind_migration_authority(fixture.authority.clone())
            .await;
        online_network_seed(&h);
        let vm_dir = vm_dir_path(&h, ONLINE_NIC_VM);
        if mode == "config-fail" {
            std::fs::write(vm_dir.join("seed"), b"blocking-file").unwrap();
        }
        match mode {
            "add-error" => h.adapter.fail_next_add_net(),
            "unknown-state" => {
                h.adapter
                    .fail_next_add_net_with(ChvError::AttachNetLiveStateUnknown {
                        attachment_id: "nic-online-a::net-online".to_string(),
                        reason: "lost reply and unreadable vm.info".to_string(),
                    })
            }
            "observe-absent" => h
                .adapter
                .set_next_add_net_observation(chv_hypervisor_api::AddedNetObservation::Absent),
            "config-fail" => {}
            _ => unreachable!(),
        }
        let attachment =
            online_network_attachment("nic-online-a", "net-online", "02:00:00:00:00:23");
        let (_operation_id, _token, entry) = submit_and_claim_online_attach(
            &fixture.authority,
            online_network_attach_command(attachment),
            &format!("op-online-net-{mode}"),
            &format!("online-net-{mode}-key"),
            &format!("attempt-online-net-{mode}"),
        )
        .await;
        let result = h.runtime.execute(entry.clone()).await;
        assert!(
            matches!(result, Err(RuntimeFailure::Ambiguous)),
            "{mode}: ambiguous/post-device failure must preserve for inspection, got {result:?}"
        );
        let log = calls(&h.controller);
        assert!(
            log.iter()
                .any(|call| call == "attach_nic:nic-online-a::net-online"),
            "{mode}: port must have been created: {log:?}"
        );
        assert!(
            !log.iter().any(|call| call.starts_with("detach_nic:")),
            "{mode}: ambiguous/post-device failure must never detach the port: {log:?}"
        );
        if matches!(mode, "observe-absent" | "config-fail") {
            assert_eq!(
                h.adapter.added_nets.lock().unwrap().len(),
                1,
                "{mode}: live NIC is preserved"
            );
        }
        assert!(
            h.adapter.lifecycle_calls.lock().unwrap().is_empty(),
            "{mode}: no stop/restart"
        );

        if mode == "config-fail" {
            // Remove the blocking seed path and replay: the live NIC is
            // observed, no duplicate add-net occurs, and config converges.
            std::fs::remove_file(vm_dir.join("seed")).unwrap();
            let converged = h
                .runtime
                .execute(entry)
                .await
                .expect("idempotent replay converges config")
                .expect("converged metadata");
            assert_eq!(
                converged["observed_device_present"],
                serde_json::json!(true)
            );
            assert_eq!(
                h.adapter.added_net_params.lock().unwrap().len(),
                1,
                "config convergence replay must not duplicate the live NIC"
            );
            let config: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(config["net"].as_array().unwrap().len(), 2);
        }
        fixture.finish().await;
    }
}

#[tokio::test]
async fn online_network_attach_waits_for_lifecycle_lock_and_rechecks_running_under_lock() {
    for state in ["Paused", "Stopped"] {
        let fixture = OnlineAuthority::running().await;
        let h = harness(None);
        h.runtime
            .bind_migration_authority(fixture.authority.clone())
            .await;
        online_network_seed(&h);
        let attachment =
            online_network_attachment("nic-online-a", "net-online", "02:00:00:00:00:25");
        let (_operation_id, _token, entry) = submit_and_claim_online_attach(
            &fixture.authority,
            online_network_attach_command(attachment),
            &format!("op-online-net-lock-{state}"),
            &format!("online-net-lock-{state}-key"),
            &format!("attempt-online-net-lock-{state}"),
        )
        .await;

        let held = h.adapter.vm_op_lock(ONLINE_NIC_VM).lock_owned().await;
        let runtime = h.runtime.clone();
        let task = tokio::spawn(async move { runtime.execute(entry).await });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(
            h.adapter.add_net_calls.lock().unwrap().is_empty(),
            "{state}: live attach must wait for the per-VM lifecycle lock before any add-net"
        );
        assert!(
            calls(&h.controller).is_empty(),
            "{state}: live attach must wait for the per-VM lifecycle lock before any nwd side effect"
        );
        // Model a pause/stop that wins the lifecycle lock while the attach is
        // queued: the under-lock Running recheck must observe it and skip the
        // entire mutation callback (no nwd port attach, no vm.add-net).
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .insert(ONLINE_NIC_VM.to_string(), state.to_string());
        drop(held);
        let result = task.await.expect("task must not panic");
        assert!(
            matches!(result, Err(RuntimeFailure::AttachVmNotRunning)),
            "{state}: pause/stop that wins the lock must refuse before side effects, got {result:?}"
        );
        assert!(
            h.adapter.add_net_calls.lock().unwrap().is_empty(),
            "{state}: no add-net after pause/stop won the lifecycle lock"
        );
        assert!(
            h.adapter.added_net_params.lock().unwrap().is_empty(),
            "{state}: no live NIC record after pause/stop won the lifecycle lock"
        );
        assert!(
            calls(&h.controller).is_empty(),
            "{state}: no nwd port attach/rollback after pause/stop won the lifecycle lock"
        );
        fixture.finish().await;
    }
}

#[tokio::test]
async fn online_network_attach_live_spec_unresolved_preserves_port_and_requires_inspection() {
    // AttachNetLiveSpecUnresolved (malformed or conflicting live config.net)
    // does NOT prove the add-net was not applied and may coexist with an
    // already-live matching NIC. It must preserve the nwd port/device state
    // without any rollback and surface non-terminal Ambiguous so the executor
    // classifies the operation InspectRequired.
    for (mode, reused_tap) in [("malformed", false), ("conflicting", true)] {
        let fixture = OnlineAuthority::running().await;
        let h = harness(None);
        h.runtime
            .bind_migration_authority(fixture.authority.clone())
            .await;
        online_network_seed(&h);
        let attachment =
            online_network_attachment("nic-online-a", "net-online", "02:00:00:00:00:26");
        match mode {
            "malformed" => {
                h.adapter
                    .fail_next_add_net_with(ChvError::AttachNetLiveSpecUnresolved {
                        attachment_id: "nic-online-a::net-online".to_string(),
                        reason: "malformed config.net entry".to_string(),
                    })
            }
            "conflicting" => {
                h.controller
                    .mark_existing_tap_nic("nic-online-a::net-online");
                // Seed a conflicting live NIC with the same explicit id but a
                // different tap/MAC; the mock add_net refuses it with the same
                // typed unresolved-live-spec error the process adapter emits.
                h.adapter.added_nets.lock().unwrap().push((
                    ONLINE_NIC_VM.to_string(),
                    chv_hypervisor_api::AddNetParams {
                        tap_name: "tap-conflicting".to_string(),
                        mac_address: "02:00:00:00:00:99".to_string(),
                        id: Some("nic-online-a::net-online".to_string()),
                        mtu: None,
                    },
                ));
            }
            _ => unreachable!(),
        }
        let (operation_id, _token, entry) = submit_and_claim_online_attach(
            &fixture.authority,
            online_network_attach_command(attachment),
            &format!("op-online-net-unresolved-{mode}"),
            &format!("online-net-unresolved-{mode}-key"),
            &format!("attempt-online-net-unresolved-{mode}"),
        )
        .await;
        let result = h.runtime.execute(entry).await;
        assert!(
            matches!(result, Err(RuntimeFailure::Ambiguous)),
            "{mode}: unresolved live spec must preserve for inspection, got {result:?}"
        );
        let log = calls(&h.controller);
        assert!(
            log.iter()
                .any(|call| call == "attach_nic:nic-online-a::net-online"),
            "{mode}: port was attached before add-net: {log:?}"
        );
        assert!(
            !log.iter().any(|call| call.starts_with("detach_nic:")),
            "{mode}: unresolved live spec must never detach/remove the port: {log:?}"
        );
        assert!(
            !log.iter()
                .any(|call| call.starts_with("rollback_nic_preserve_tap:")),
            "{mode}: unresolved live spec must never roll back a reused-tap port: {log:?}"
        );
        if reused_tap {
            assert!(
                !h.controller.existing_tap_nic_ids.lock().unwrap().is_empty(),
                "conflicting mode exercises the reused-tap rollback branch"
            );
        }
        assert!(
            h.adapter.lifecycle_calls.lock().unwrap().is_empty(),
            "{mode}: no stop/restart/recreate"
        );
        let execution = fixture.authority.execution_handle();
        let operation = execution
            .operation(operation_id.clone())
            .await
            .expect("operation record");
        assert_eq!(
            operation.operation.status,
            OperationStatus::Running,
            "{mode}: unresolved live spec must stay non-terminal"
        );
        // Mirror the executor's abandonment path: an Ambiguous runtime
        // failure abandons the Running operation and classifies it
        // InspectRequired (never terminal Failed/retry).
        let marked = execution
            .mark_operation_abandoned(
                operation_id.clone(),
                RuntimeFailure::Ambiguous.code().to_string(),
            )
            .await
            .expect("mark abandoned");
        assert!(marked, "{mode}: Running operation must be marked abandoned");
        let restarts = execution
            .restart_operations()
            .await
            .expect("classify restart operations");
        assert!(
            restarts.iter().any(|restart| {
                restart.entry.operation.id == operation_id
                    && restart.disposition
                        == cellhv_core_operations::RestartDisposition::InspectRequired
            }),
            "{mode}: abandoned Ambiguous operation must classify InspectRequired, got {restarts:?}"
        );
        fixture.finish().await;
    }
}

#[tokio::test]
async fn online_network_attach_refuses_unqualified_fields_without_side_effects() {
    let h = harness(None);
    let vm_id = ONLINE_NIC_VM;
    online_network_seed(&h);
    let valid = online_network_attachment("nic-online-a", "net-online", "02:00:00:00:00:24");
    let legacy_id = NetworkAttachmentRef {
        attachment_id: format!("{vm_id}-net-online"),
        ..valid.clone()
    };
    let no_mac = NetworkAttachmentRef {
        mac_address: None,
        ..valid.clone()
    };
    let no_addressing = NetworkAttachmentRef {
        addressing: None,
        ..valid.clone()
    };
    let non_access = NetworkAttachmentRef {
        l2: None,
        ..valid.clone()
    };
    for (index, (attachment, expected)) in [
        (legacy_id, RuntimeFailure::AttachLegacyIdForbidden),
        (no_mac, RuntimeFailure::AttachOnlineFieldsInvalid),
        (no_addressing, RuntimeFailure::AttachOnlineFieldsInvalid),
        (non_access, RuntimeFailure::AttachOnlineFieldsInvalid),
    ]
    .into_iter()
    .enumerate()
    {
        let result = h
            .runtime
            .execute(entry(
                OperationKind::AttachNetwork,
                vm_id,
                &format!("op-online-net-invalid-{index}"),
                envelope(online_network_attach_command(attachment)),
            ))
            .await;
        assert!(
            matches!(result, Err(ref failure) if *failure == expected),
            "case {index}: expected {expected:?}, got {result:?}"
        );
    }
    assert!(
        calls(&h.controller).is_empty(),
        "invalid online intent must have no side effects"
    );
    assert!(h.adapter.add_net_calls.lock().unwrap().is_empty());
    assert!(h.adapter.lifecycle_calls.lock().unwrap().is_empty());
}

// -------------------------------------------------------------------------
// Issue #1249: Core-managed diagnostic NMI injection
// -------------------------------------------------------------------------

const NMI_RUNNING_VM: &str = "vm-nmi-running";
const NMI_STOPPED_VM: &str = "vm-nmi-stopped";
const NMI_PAUSED_VM: &str = "vm-nmi-paused";
const NMI_CREATED_VM: &str = "vm-nmi-created";
const NMI_UNKNOWN_VM: &str = "vm-nmi-unknown";
const NMI_DESIRED_STOPPED_RUNNING_VM: &str = "vm-nmi-desired-stopped-observed-running";

fn create_nmi_seed_vm(service: &mut OperationService, vm_id: &str) {
    service
        .submit(online_seed_submission(
            MutationCommand::CreateVm {
                definition: definition(vm_id, 0, 0),
            },
            &format!("create-{vm_id}"),
            &format!("create-{vm_id}-key"),
            Some(ResourceVersion::ONE),
        ))
        .unwrap_or_else(|error| panic!("create NMI seed VM {vm_id}: {error:?}"));
}

fn start_nmi_seed_vm(service: &mut OperationService, vm_id: &str) {
    let id = VmId::new(vm_id).unwrap();
    service
        .persist_observed_vm_state(&id, ObservedPowerState::Running)
        .expect("observed running before seed start");
    let version = service.vm(&id).unwrap().resource_version;
    service
        .submit(online_seed_submission(
            MutationCommand::StartVm { vm_id: id },
            &format!("start-{vm_id}"),
            &format!("start-{vm_id}-key"),
            Some(version),
        ))
        .unwrap_or_else(|error| panic!("start NMI seed VM {vm_id}: {error:?}"));
}

fn seed_nmi_state_service(service: &mut OperationService) {
    create_nmi_seed_vm(service, NMI_RUNNING_VM);
    start_nmi_seed_vm(service, NMI_RUNNING_VM);

    create_nmi_seed_vm(service, NMI_STOPPED_VM);
    service
        .persist_observed_vm_state(
            &VmId::new(NMI_STOPPED_VM).unwrap(),
            ObservedPowerState::Stopped,
        )
        .expect("observed stopped");

    create_nmi_seed_vm(service, NMI_PAUSED_VM);
    start_nmi_seed_vm(service, NMI_PAUSED_VM);
    service
        .persist_observed_vm_state(
            &VmId::new(NMI_PAUSED_VM).unwrap(),
            ObservedPowerState::Paused,
        )
        .expect("observed paused");

    create_nmi_seed_vm(service, NMI_CREATED_VM);
    service
        .persist_observed_vm_state(
            &VmId::new(NMI_CREATED_VM).unwrap(),
            ObservedPowerState::Created,
        )
        .expect("observed created");

    create_nmi_seed_vm(service, NMI_UNKNOWN_VM);

    create_nmi_seed_vm(service, NMI_DESIRED_STOPPED_RUNNING_VM);
    service
        .persist_observed_vm_state(
            &VmId::new(NMI_DESIRED_STOPPED_RUNNING_VM).unwrap(),
            ObservedPowerState::Running,
        )
        .expect("desired-stopped VM observed running");
}

fn nmi_entry(vm_id: &str, op_id: &str) -> OperationJournalEntry {
    entry(
        OperationKind::InjectNmiVm,
        vm_id,
        op_id,
        envelope(MutationCommand::InjectNmiVm {
            vm_id: VmId::new(vm_id).expect("vm id"),
        }),
    )
}

async fn submit_and_claim_nmi(
    authority: &AuthorityHandle,
    vm_id: &str,
    operation_id: &str,
    key: &str,
    attempt_token: &str,
) -> (OperationId, AttemptToken, OperationJournalEntry) {
    let id = VmId::new(vm_id).expect("vm id");
    let version = authority
        .vm(id.clone())
        .await
        .expect("NMI target VM")
        .resource_version;
    let accepted = authority
        .submit(online_seed_submission(
            MutationCommand::InjectNmiVm { vm_id: id },
            operation_id,
            key,
            Some(version),
        ))
        .await
        .expect("NMI accepted");
    assert_eq!(accepted.disposition, Acceptance::Accepted);
    let token = AttemptToken::new(attempt_token).unwrap();
    let entry = match authority
        .execution_handle()
        .claim_attempt(accepted.operation.id.clone(), token.clone())
        .await
        .expect("claim NMI")
    {
        ClaimResult::Acquired(entry) => entry,
        ClaimResult::Replay(_) => panic!("fresh NMI must be acquired, not replayed"),
        ClaimResult::Refused(_) => panic!("fresh NMI must not be claim-refused"),
    };
    (accepted.operation.id, token, entry)
}

#[tokio::test]
async fn inject_nmi_running_vm_invokes_adapter_once_and_preserves_durable_state() {
    let fixture = OnlineAuthority::with_seed(seed_nmi_state_service).await;
    let h = harness(None);
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    h.adapter.seed_vm(NMI_RUNNING_VM, "Running");
    let vm_id = VmId::new(NMI_RUNNING_VM).unwrap();
    let before = fixture.authority.vm(vm_id.clone()).await.unwrap();
    let (operation_id, _token, entry) = submit_and_claim_nmi(
        &fixture.authority,
        NMI_RUNNING_VM,
        "op-nmi-running-success",
        "nmi-running-success-key",
        "attempt-nmi-running-success",
    )
    .await;

    let result = h.runtime.execute(entry).await.expect("NMI must succeed");
    assert_eq!(result, None, "journal-only NMI returns no payload");
    assert_eq!(
        *h.adapter.nmi_calls.lock().unwrap(),
        vec![NMI_RUNNING_VM.to_string()],
        "running NMI invokes the adapter exactly once with the target VM"
    );
    assert!(
        h.adapter.lifecycle_calls.lock().unwrap().is_empty(),
        "NMI must not perform lifecycle transitions"
    );
    assert!(
        calls(&h.controller).is_empty(),
        "NMI must not request host resource controller side effects"
    );
    assert_eq!(
        fixture.authority.vm(vm_id).await.unwrap(),
        before,
        "NMI must not change desired/observed power state or resource version"
    );
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get(NMI_RUNNING_VM)
            .map(String::as_str),
        Some("Running"),
        "adapter VM state is unchanged"
    );
    let operation = fixture
        .authority
        .operation(operation_id)
        .await
        .expect("NMI operation remains readable");
    assert_eq!(operation.operation.kind, OperationKind::InjectNmiVm);
    fixture.finish().await;
}

#[tokio::test]
async fn inject_nmi_refuses_non_running_unobserved_and_missing_without_adapter_calls() {
    let fixture = OnlineAuthority::with_seed(seed_nmi_state_service).await;
    let h = harness(None);
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    for (vm_id, state) in [
        (NMI_RUNNING_VM, "Running"),
        (NMI_STOPPED_VM, "Stopped"),
        (NMI_PAUSED_VM, "Paused"),
        (NMI_CREATED_VM, "Created"),
    ] {
        h.adapter.seed_vm(vm_id, state);
    }
    let cases = [
        (NMI_STOPPED_VM, RuntimeFailure::InjectNmiVmNotRunning),
        (NMI_PAUSED_VM, RuntimeFailure::InjectNmiVmNotRunning),
        (NMI_CREATED_VM, RuntimeFailure::InjectNmiVmNotRunning),
        (NMI_UNKNOWN_VM, RuntimeFailure::InjectNmiVmStateUnobserved),
        (
            NMI_DESIRED_STOPPED_RUNNING_VM,
            RuntimeFailure::InjectNmiVmNotRunning,
        ),
        ("vm-nmi-missing", RuntimeFailure::InjectNmiVmNotFound),
    ];
    for (index, (vm_id, expected)) in cases.into_iter().enumerate() {
        let id = VmId::new(vm_id).unwrap();
        let before = fixture.authority.vm(id.clone()).await.ok();
        let result = h
            .runtime
            .execute(nmi_entry(vm_id, &format!("op-nmi-refuse-{index}")))
            .await;
        assert_eq!(
            result,
            Err(expected),
            "{vm_id} must fail with the typed NMI refusal"
        );
        assert_eq!(
            fixture.authority.vm(id).await.ok(),
            before,
            "{vm_id} must not change durable VM state on refusal"
        );
        assert_eq!(
            h.adapter
                .vm_states
                .lock()
                .unwrap()
                .get(vm_id)
                .map(String::as_str),
            match vm_id {
                NMI_RUNNING_VM => Some("Running"),
                NMI_STOPPED_VM => Some("Stopped"),
                NMI_PAUSED_VM => Some("Paused"),
                NMI_CREATED_VM => Some("Created"),
                _ => None,
            },
            "{vm_id} adapter state must be unchanged"
        );
    }
    let invalid_id = h
        .runtime
        .execute(nmi_entry("bad/vm", "op-nmi-invalid-id"))
        .await;
    assert_eq!(
        invalid_id,
        Err(RuntimeFailure::InvalidRequest),
        "unsafe vm_id must fail before any state read or adapter call"
    );
    assert!(
        h.adapter.nmi_calls.lock().unwrap().is_empty(),
        "refused NMI must never call the adapter"
    );
    assert!(
        h.adapter.lifecycle_calls.lock().unwrap().is_empty(),
        "refused NMI must not perform lifecycle transitions"
    );
    assert!(
        calls(&h.controller).is_empty(),
        "refused NMI must not request host side effects"
    );

    let unbound = harness(None);
    let unbound_result = unbound
        .runtime
        .execute(nmi_entry(NMI_RUNNING_VM, "op-nmi-unbound"))
        .await;
    assert_eq!(
        unbound_result,
        Err(RuntimeFailure::InjectNmiVmStateUnobserved),
        "NMI without a bound durable authority must fail closed as unobserved"
    );
    assert!(
        unbound.adapter.nmi_calls.lock().unwrap().is_empty(),
        "unbound NMI must never call the adapter"
    );
    fixture.finish().await;
}

#[tokio::test]
async fn inject_nmi_refuses_stale_durable_running_when_live_probe_is_not_running() {
    let fixture = OnlineAuthority::with_seed(seed_nmi_state_service).await;
    let h = harness(None);
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    let vm_id = VmId::new(NMI_RUNNING_VM).unwrap();
    let before = fixture.authority.vm(vm_id.clone()).await.unwrap();
    let (_operation_id, _token, entry) = submit_and_claim_nmi(
        &fixture.authority,
        NMI_RUNNING_VM,
        "op-nmi-stale-durable",
        "nmi-stale-durable-key",
        "attempt-nmi-stale-durable",
    )
    .await;
    // Durable state still says Running, but the live guest stopped out of band.
    h.adapter.seed_vm(NMI_RUNNING_VM, "Stopped");

    let result = h.runtime.execute(entry).await;
    assert_eq!(
        result,
        Err(RuntimeFailure::InjectNmiVmNotRunning),
        "a stale durable Running must not authorize NMI when the live guest is not Running"
    );
    assert_eq!(
        fixture.authority.vm(vm_id).await.unwrap(),
        before,
        "refusal must not mutate durable VM state"
    );
    assert!(
        h.adapter.nmi_calls.lock().unwrap().is_empty(),
        "refusal must not invoke adapter NMI"
    );
    assert!(h.adapter.lifecycle_calls.lock().unwrap().is_empty());
    assert!(calls(&h.controller).is_empty());
    fixture.finish().await;
}

/// #1249 review: Core NMI admission uses the atomic adapter operation, so a
/// pause/stop that wins the per-VM lifecycle lock changes the live state
/// before the under-lock probe. The queued NMI waits without probing or
/// calling the adapter NMI, then refuses with zero NMI calls.
#[tokio::test]
async fn inject_nmi_waits_for_lifecycle_lock_and_refuses_when_pause_or_stop_wins() {
    for state in ["Paused", "Stopped"] {
        let fixture = OnlineAuthority::with_seed(seed_nmi_state_service).await;
        let h = harness(None);
        h.runtime
            .bind_migration_authority(fixture.authority.clone())
            .await;
        h.adapter.seed_vm(NMI_RUNNING_VM, "Running");
        let (_operation_id, _token, entry) = submit_and_claim_nmi(
            &fixture.authority,
            NMI_RUNNING_VM,
            &format!("op-nmi-lock-race-{state}"),
            &format!("nmi-lock-race-{state}-key"),
            &format!("attempt-nmi-lock-race-{state}"),
        )
        .await;
        let held = h.adapter.vm_op_lock(NMI_RUNNING_VM).lock_owned().await;
        let runtime = h.runtime.clone();
        let task = tokio::spawn(async move { runtime.execute(entry).await });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(
            h.adapter.vm_info_calls.lock().unwrap().is_empty(),
            "{state}: queued NMI must not probe before locking the lifecycle"
        );
        assert!(
            h.adapter.nmi_calls.lock().unwrap().is_empty(),
            "{state}: queued NMI must not call adapter NMI while lock is held"
        );
        // Model the lock holder completing pause/stop before releasing.
        h.adapter.seed_vm(NMI_RUNNING_VM, state);
        drop(held);
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("NMI task completes")
            .expect("NMI task joins");
        assert_eq!(
            result,
            Err(RuntimeFailure::InjectNmiVmNotRunning),
            "{state}: under-lock probe must observe the post-pause/stop state"
        );
        assert_eq!(
            h.adapter.vm_info_calls.lock().unwrap().as_slice(),
            [NMI_RUNNING_VM]
        );
        assert!(
            h.adapter.nmi_calls.lock().unwrap().is_empty(),
            "{state}: refusal must send zero adapter NMI calls"
        );
        assert!(h.adapter.lifecycle_calls.lock().unwrap().is_empty());
        fixture.finish().await;
    }
}

#[tokio::test]
async fn inject_nmi_fails_closed_when_live_probe_errors_or_vm_is_missing() {
    let fixture = OnlineAuthority::with_seed(seed_nmi_state_service).await;
    let h = harness(None);
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    h.adapter.seed_vm(NMI_RUNNING_VM, "Running");
    let vm_id = VmId::new(NMI_RUNNING_VM).unwrap();
    let before = fixture.authority.vm(vm_id.clone()).await.unwrap();

    let (_operation_id, _token, entry) = submit_and_claim_nmi(
        &fixture.authority,
        NMI_RUNNING_VM,
        "op-nmi-live-probe-error",
        "nmi-live-probe-error-key",
        "attempt-nmi-live-probe-error",
    )
    .await;
    h.adapter.fail_next_vm_info_with(ChvError::Internal {
        reason: "adapter probe unavailable".to_string(),
    });
    let probe_error = h.runtime.execute(entry).await;
    assert_eq!(
        probe_error,
        Err(RuntimeFailure::InjectNmiVmStateUnobserved),
        "a failed live probe must fail closed as unobserved"
    );
    assert_eq!(
        fixture.authority.vm(vm_id.clone()).await.unwrap(),
        before,
        "probe refusal must not mutate durable VM state"
    );
    assert!(h.adapter.nmi_calls.lock().unwrap().is_empty());

    let (_operation_id, _token, entry) = submit_and_claim_nmi(
        &fixture.authority,
        NMI_RUNNING_VM,
        "op-nmi-live-missing",
        "nmi-live-missing-key",
        "attempt-nmi-live-missing",
    )
    .await;
    h.adapter.vms.lock().unwrap().remove(NMI_RUNNING_VM);
    let missing = h.runtime.execute(entry).await;
    assert_eq!(
        missing,
        Err(RuntimeFailure::InjectNmiVmNotFound),
        "a live NotFound probe must map to the typed NMI not-found refusal"
    );
    assert_eq!(
        fixture.authority.vm(vm_id).await.unwrap(),
        before,
        "missing-live refusal must not mutate durable VM state"
    );
    assert!(
        h.adapter.nmi_calls.lock().unwrap().is_empty(),
        "fail-closed probes must never invoke adapter NMI"
    );
    assert!(h.adapter.lifecycle_calls.lock().unwrap().is_empty());
    assert!(calls(&h.controller).is_empty());
    fixture.finish().await;
}

#[tokio::test]
async fn inject_nmi_maps_adapter_errors_to_typed_failures() {
    let fixture = OnlineAuthority::with_seed(seed_nmi_state_service).await;
    let h = harness(None);
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    h.adapter.seed_vm(NMI_RUNNING_VM, "Running");
    let cases = [
        (
            ChvError::Precondition {
                code: "INJECT_NMI_VM_NOT_RUNNING".to_string(),
                reason: "adapter not running".to_string(),
            },
            RuntimeFailure::InjectNmiVmNotRunning,
        ),
        (
            ChvError::Precondition {
                code: "INJECT_NMI_VM_STATE_UNOBSERVED".to_string(),
                reason: "adapter unobserved".to_string(),
            },
            RuntimeFailure::InjectNmiVmStateUnobserved,
        ),
        (
            ChvError::NotFound {
                resource: "vm".to_string(),
                id: NMI_RUNNING_VM.to_string(),
            },
            RuntimeFailure::InjectNmiVmNotFound,
        ),
        (
            ChvError::OutcomeUnknown {
                operation: "vm.nmi".to_string(),
                reason: "lost reply".to_string(),
            },
            RuntimeFailure::Ambiguous,
        ),
        (
            ChvError::Timeout {
                operation: "vm.nmi".to_string(),
                secs: 30,
            },
            RuntimeFailure::Ambiguous,
        ),
    ];
    let case_count = cases.len();
    for (index, (error, expected)) in cases.into_iter().enumerate() {
        h.adapter.fail_next_nmi_with(error);
        let result = h
            .runtime
            .execute(nmi_entry(
                NMI_RUNNING_VM,
                &format!("op-nmi-adapter-error-{index}"),
            ))
            .await;
        assert_eq!(
            result,
            Err(expected),
            "adapter error case {index} must map to its typed failure"
        );
    }
    assert_eq!(h.adapter.nmi_calls.lock().unwrap().len(), case_count);
    fixture.finish().await;
}

#[tokio::test]
async fn inject_nmi_interrupted_operation_is_inspect_required_and_never_replayed() {
    let fixture = OnlineAuthority::with_seed(seed_nmi_state_service).await;
    let h = harness(None);
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    h.adapter.seed_vm(NMI_RUNNING_VM, "Running");
    let (operation_id, _token, _entry) = submit_and_claim_nmi(
        &fixture.authority,
        NMI_RUNNING_VM,
        "op-nmi-interrupted",
        "nmi-interrupted-key",
        "attempt-nmi-interrupted",
    )
    .await;
    let execution = fixture.authority.execution_handle();
    let marked = execution
        .mark_operation_abandoned(operation_id.clone(), "INTERRUPTED".to_string())
        .await
        .expect("mark NMI abandoned");
    assert!(marked, "claimed NMI must be markable abandoned");
    let restarts = execution
        .restart_operations()
        .await
        .expect("list restart operations");
    assert!(
        restarts.iter().any(|restart| {
            restart.entry.operation.id == operation_id
                && restart.disposition
                    == cellhv_core_operations::RestartDisposition::InspectRequired
        }),
        "interrupted NMI must be InspectRequired, got {restarts:?}"
    );
    let replay = execution
        .claim_attempt(
            operation_id,
            AttemptToken::new("attempt-nmi-replay").unwrap(),
        )
        .await;
    assert!(
        replay.is_err(),
        "InspectRequired NMI must never be automatically re-claimed/replayed: {replay:?}"
    );
    assert!(
        h.adapter.nmi_calls.lock().unwrap().is_empty(),
        "interrupted NMI must not invoke the adapter"
    );
    fixture.finish().await;
}

// ── #1213 stopped-VM ISO media / firmware boot order runtime tests ──────

fn media_iso_fixture_bytes() -> Vec<u8> {
    let mut bytes = vec![0u8; 24 * 2048];
    let pvd = &mut bytes[16 * 2048..17 * 2048];
    pvd[0] = 1;
    pvd[1..6].copy_from_slice(b"CD001");
    pvd[6] = 1;
    pvd[80..84].copy_from_slice(&24u32.to_le_bytes());
    pvd[84..88].copy_from_slice(&24u32.to_be_bytes());
    pvd[120..122].copy_from_slice(&1u16.to_le_bytes());
    pvd[122..124].copy_from_slice(&1u16.to_be_bytes());
    pvd[128..130].copy_from_slice(&2048u16.to_le_bytes());
    pvd[130..132].copy_from_slice(&2048u16.to_be_bytes());
    let root = &mut pvd[156..190];
    root[0] = 34;
    root[2..6].copy_from_slice(&18u32.to_le_bytes());
    root[6..10].copy_from_slice(&18u32.to_be_bytes());
    root[10..14].copy_from_slice(&2048u32.to_le_bytes());
    root[14..18].copy_from_slice(&2048u32.to_be_bytes());
    root[25] = 0x02;
    root[32] = 1;
    root[33] = 0x00;
    let term = &mut bytes[17 * 2048..18 * 2048];
    term[0] = 255;
    term[1..6].copy_from_slice(b"CD001");
    term[6] = 1;
    bytes
}

fn media_iso_fixture(dir: &Path) -> PathBuf {
    let path = dir.join("install.iso");
    std::fs::write(&path, media_iso_fixture_bytes()).expect("write ISO fixture");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    path
}

fn seed_media_vm_config(runtime_dir: &Path, vm_id: &str, direct_kernel: bool) {
    let vm_dir = runtime_dir.join("vms").join(vm_id);
    std::fs::create_dir_all(&vm_dir).unwrap();
    let payload = if direct_kernel {
        serde_json::json!({"kernel": "/boot/vmlinux"})
    } else {
        serde_json::json!({"firmware": "/usr/share/OVMF/OVMF.fd"})
    };
    let config = serde_json::json!({
        "cpus": {"boot_vcpus": 1, "max_vcpus": 1},
        "payload": payload,
        "disks": [
            {"id": "disk-a", "path": "/var/lib/chv/disk-a.raw", "image_type": "Raw"},
            {"id": "disk-b", "path": "/var/lib/chv/disk-b.raw", "image_type": "Raw"},
        ],
        "net": [],
    });
    std::fs::write(vm_config_file(&vm_dir), config.to_string()).unwrap();
}

fn media_runtime_fixture(
    direct_kernel: bool,
) -> (
    TempDir,
    PathBuf,
    PathBuf,
    PathBuf,
    Arc<MockCloudHypervisorAdapter>,
    Arc<MockHostResourceController>,
    Arc<CloudHypervisorCoreRuntime>,
) {
    install_fake_genisoimage();
    let dir = tempfile::tempdir().expect("tempdir");
    let media_root = dir.path().join("media");
    std::fs::create_dir_all(&media_root).unwrap();
    let iso = media_iso_fixture(&media_root);
    let runtime_dir = dir.path().join("runtime");
    let adapter =
        Arc::new(MockCloudHypervisorAdapter::default().with_runtime_dir(runtime_dir.clone()));
    let controller = Arc::new(MockHostResourceController::new());
    let runtime = Arc::new(
        CloudHypervisorCoreRuntime::new(adapter.clone(), controller.clone(), runtime_dir.clone())
            .with_media_roots(vec![media_root.clone()])
            .with_volume_in_use(Arc::new(NoVolumeInUse))
            .with_volume_generation(Arc::new(StaticVolumeGeneration(Some(3)))),
    );
    seed_media_vm_config(&runtime_dir, "vm-media", direct_kernel);
    (
        dir,
        media_root,
        iso,
        runtime_dir,
        adapter,
        controller,
        runtime,
    )
}

#[tokio::test]
async fn iso_media_boot_order_runtime_rejects_running_vm_without_side_effects() {
    let (_dir, media_root, iso, runtime_dir, adapter, controller, runtime) =
        media_runtime_fixture(false);
    adapter.seed_vm("vm-media", "Running");
    let config_path = runtime_dir.join("vms/vm-media/vm-config.json");
    let before = std::fs::read_to_string(&config_path).unwrap();
    let attachment = cellhv_core_types::IsoMediaAttachmentRef {
        attachment_id: "media-a".into(),
        source_path: iso.to_string_lossy().into_owned(),
    };

    let error = runtime
        .execute(entry(
            OperationKind::AttachIsoMedia,
            "vm-media",
            "op-media-running-attach",
            envelope(MutationCommand::AttachIsoMedia {
                vm_id: VmId::new("vm-media").unwrap(),
                attachment,
            }),
        ))
        .await
        .expect_err("running VM must refuse ISO media attach");
    assert!(
        matches!(error, RuntimeFailure::IsoMediaVmNotStopped),
        "{error:?}"
    );
    let error = runtime
        .execute(entry(
            OperationKind::UpdateBootOrder,
            "vm-media",
            "op-media-running-order",
            envelope(MutationCommand::UpdateBootOrder {
                vm_id: VmId::new("vm-media").unwrap(),
                ordered_attachment_ids: vec!["disk-b".into()],
            }),
        ))
        .await
        .expect_err("running VM must refuse boot-order update");
    assert!(
        matches!(error, RuntimeFailure::BootOrderVmNotStopped),
        "{error:?}"
    );
    let error = runtime
        .execute(entry(
            OperationKind::DetachIsoMedia,
            "vm-media",
            "op-media-running-detach",
            envelope(MutationCommand::DetachIsoMedia {
                vm_id: VmId::new("vm-media").unwrap(),
                attachment_id: "media-a".into(),
            }),
        ))
        .await
        .expect_err("running VM must refuse ISO media detach");
    assert!(
        matches!(error, RuntimeFailure::IsoMediaVmNotStopped),
        "{error:?}"
    );

    assert_eq!(std::fs::read_to_string(&config_path).unwrap(), before);
    assert!(!runtime_dir
        .join("vms/vm-media/vm-media-state.json")
        .exists());
    assert!(adapter.added_disks.lock().unwrap().is_empty());
    assert!(adapter.removed_devices.lock().unwrap().is_empty());
    assert!(calls(&controller).is_empty());
    assert!(iso.exists());
    assert!(media_root.exists());
}

#[tokio::test]
async fn iso_media_and_boot_order_runtime_persist_next_boot_across_restart_without_legacy_calls() {
    let (_dir, _media_root, iso, runtime_dir, adapter, controller, runtime) =
        media_runtime_fixture(false);
    let attachment = cellhv_core_types::IsoMediaAttachmentRef {
        attachment_id: "media-a".into(),
        source_path: iso.to_string_lossy().into_owned(),
    };
    runtime
        .execute(entry(
            OperationKind::AttachIsoMedia,
            "vm-media",
            "op-media-stopped-attach",
            envelope(MutationCommand::AttachIsoMedia {
                vm_id: VmId::new("vm-media").unwrap(),
                attachment,
            }),
        ))
        .await
        .expect("stopped attach must persist next-boot config");
    let config_path = runtime_dir.join("vms/vm-media/vm-config.json");
    let payload: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    let media_disk = payload["disks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|disk| disk["id"] == "media-a")
        .expect("media disk entry persisted");
    assert_eq!(media_disk["readonly"], serde_json::json!(true));
    assert_eq!(media_disk["image_type"], serde_json::json!("Raw"));

    // Detaching an ordinary storage disk is a generic storage/media id
    // collision, not a boot-order reference refusal.
    let error = runtime
        .execute(entry(
            OperationKind::DetachIsoMedia,
            "vm-media",
            "op-media-storage-disk-collision",
            envelope(MutationCommand::DetachIsoMedia {
                vm_id: VmId::new("vm-media").unwrap(),
                attachment_id: "disk-a".into(),
            }),
        ))
        .await
        .expect_err("storage disk id must not detach as ISO media");
    assert!(matches!(error, RuntimeFailure::Conflict), "{error:?}");

    // Unknown/duplicate boot-order references are invalid requests, never
    // direct-kernel refusals (this VM is firmware-booted).
    for (op_id, order) in [
        ("op-media-unknown-order-ref", vec!["missing".to_string()]),
        (
            "op-media-duplicate-order-ref",
            vec!["disk-a".to_string(), "disk-a".to_string()],
        ),
    ] {
        let error = runtime
            .execute(entry(
                OperationKind::UpdateBootOrder,
                "vm-media",
                op_id,
                envelope(MutationCommand::UpdateBootOrder {
                    vm_id: VmId::new("vm-media").unwrap(),
                    ordered_attachment_ids: order,
                }),
            ))
            .await
            .expect_err("invalid boot-order references must be refused");
        assert!(
            matches!(error, RuntimeFailure::InvalidRequest),
            "{op_id}: {error:?}"
        );
    }

    // A fresh runtime instance (simulating agent restart) converges the boot
    // order and detach from the durable persisted sidecar only.
    let restarted = Arc::new(
        CloudHypervisorCoreRuntime::new(adapter.clone(), controller.clone(), runtime_dir.clone())
            .with_media_roots(vec![iso.parent().unwrap().to_path_buf()])
            .with_volume_in_use(Arc::new(NoVolumeInUse))
            .with_volume_generation(Arc::new(StaticVolumeGeneration(Some(3)))),
    );
    restarted
        .execute(entry(
            OperationKind::UpdateBootOrder,
            "vm-media",
            "op-media-boot-order",
            envelope(MutationCommand::UpdateBootOrder {
                vm_id: VmId::new("vm-media").unwrap(),
                ordered_attachment_ids: vec!["media-a".into(), "disk-b".into()],
            }),
        ))
        .await
        .expect("firmware boot order must persist");
    let payload: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    let ids: Vec<&str> = payload["disks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|disk| disk["id"].as_str())
        .collect();
    assert_eq!(ids, vec!["media-a", "disk-b", "disk-a"]);

    let error = restarted
        .execute(entry(
            OperationKind::DetachIsoMedia,
            "vm-media",
            "op-media-referenced-detach",
            envelope(MutationCommand::DetachIsoMedia {
                vm_id: VmId::new("vm-media").unwrap(),
                attachment_id: "media-a".into(),
            }),
        ))
        .await
        .expect_err("referenced media detach must be refused");
    assert!(
        matches!(error, RuntimeFailure::IsoMediaDetachReferencedByBootOrder),
        "{error:?}"
    );

    restarted
        .execute(entry(
            OperationKind::UpdateBootOrder,
            "vm-media",
            "op-media-clear-order",
            envelope(MutationCommand::UpdateBootOrder {
                vm_id: VmId::new("vm-media").unwrap(),
                ordered_attachment_ids: Vec::new(),
            }),
        ))
        .await
        .expect("empty boot order clear must persist");
    restarted
        .execute(entry(
            OperationKind::DetachIsoMedia,
            "vm-media",
            "op-media-stopped-detach",
            envelope(MutationCommand::DetachIsoMedia {
                vm_id: VmId::new("vm-media").unwrap(),
                attachment_id: "media-a".into(),
            }),
        ))
        .await
        .expect("detach must remove next-boot media only");
    let payload: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    assert!(payload["disks"]
        .as_array()
        .unwrap()
        .iter()
        .all(|disk| disk["id"] != "media-a"));
    assert!(iso.exists(), "detach must preserve the host ISO file");
    assert!(adapter.added_disks.lock().unwrap().is_empty());
    assert!(adapter.removed_devices.lock().unwrap().is_empty());
    assert!(calls(&controller).is_empty());
}

#[tokio::test]
async fn boot_order_runtime_refuses_non_empty_direct_kernel_but_allows_clear() {
    let (_dir, _media_root, _iso, runtime_dir, _adapter, _controller, runtime) =
        media_runtime_fixture(true);
    let error = runtime
        .execute(entry(
            OperationKind::UpdateBootOrder,
            "vm-media",
            "op-media-direct-order",
            envelope(MutationCommand::UpdateBootOrder {
                vm_id: VmId::new("vm-media").unwrap(),
                ordered_attachment_ids: vec!["disk-a".into()],
            }),
        ))
        .await
        .expect_err("direct-kernel non-empty boot order must refuse");
    assert!(
        matches!(error, RuntimeFailure::BootOrderDirectKernelUnsupported),
        "{error:?}"
    );
    runtime
        .execute(entry(
            OperationKind::UpdateBootOrder,
            "vm-media",
            "op-media-direct-clear",
            envelope(MutationCommand::UpdateBootOrder {
                vm_id: VmId::new("vm-media").unwrap(),
                ordered_attachment_ids: Vec::new(),
            }),
        ))
        .await
        .expect("direct-kernel empty boot order clear is allowed");
    assert!(runtime_dir.join("vms/vm-media/vm-config.json").exists());
}

#[tokio::test]
async fn create_media_initial_sidecar_failure_returns_ambiguous_with_retained_side_effects() {
    install_fake_genisoimage();
    let dir = tempfile::tempdir().expect("tempdir");
    let media_root = dir.path().join("media");
    std::fs::create_dir_all(&media_root).unwrap();
    let iso = media_iso_fixture(&media_root);
    let runtime_dir = dir.path().join("runtime");
    let adapter =
        Arc::new(MockCloudHypervisorAdapter::default().with_runtime_dir(runtime_dir.clone()));
    let controller = Arc::new(MockHostResourceController::new());
    let runtime = Arc::new(
        CloudHypervisorCoreRuntime::new(adapter.clone(), controller.clone(), runtime_dir.clone())
            .with_media_roots(vec![media_root.clone()])
            .with_volume_in_use(Arc::new(NoVolumeInUse))
            .with_volume_generation(Arc::new(StaticVolumeGeneration(Some(3)))),
    );
    let vm_id = "vm-media-create-sidecar-fail";
    let mut def = definition(vm_id, 0, 0);
    def.media = vec![cellhv_core_types::IsoMediaAttachmentRef {
        attachment_id: "media-a".into(),
        source_path: iso.canonicalize().unwrap().to_string_lossy().into_owned(),
    }];
    runtime.debug_fail_next_initial_media_persist();
    let error = runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-media-sidecar-fail",
            envelope(MutationCommand::CreateVm { definition: def }),
        ))
        .await
        .expect_err("initial media sidecar writer failure must be ambiguous");
    assert!(
        matches!(error, RuntimeFailure::Ambiguous),
        "post-materialization sidecar failure must map to Ambiguous, got {error:?}"
    );
    assert_eq!(
        runtime.debug_side_effects_len(),
        1,
        "the materialized VMM side-effect handle must be retained for teardown"
    );
    assert!(
        adapter.vms.lock().unwrap().contains_key(vm_id),
        "the VMM was materialized before sidecar persistence"
    );
    let vm_dir = runtime_dir.join("vms").join(vm_id);
    assert!(vm_config_file(&vm_dir).is_file());
    assert!(
        !vm_dir.join("vm-media-state.json").exists(),
        "injected failure must not create a durable sidecar"
    );
}

#[tokio::test]
async fn create_media_with_non_empty_boot_order_persists_and_starts() {
    install_fake_genisoimage();
    let dir = tempfile::tempdir().expect("tempdir");
    let media_root = dir.path().join("media");
    std::fs::create_dir_all(&media_root).unwrap();
    let iso = media_iso_fixture(&media_root);
    let runtime_dir = dir.path().join("runtime");
    let adapter =
        Arc::new(MockCloudHypervisorAdapter::default().with_runtime_dir(runtime_dir.clone()));
    let controller = Arc::new(MockHostResourceController::new());
    let runtime = Arc::new(
        CloudHypervisorCoreRuntime::new(adapter.clone(), controller.clone(), runtime_dir.clone())
            .with_media_roots(vec![media_root.clone()])
            .with_volume_in_use(Arc::new(NoVolumeInUse))
            .with_volume_generation(Arc::new(StaticVolumeGeneration(Some(3)))),
    );
    let vm_id = "vm-media-create-boot-order";
    let mut def = definition(vm_id, 0, 0);
    def.boot.firmware = Some("/usr/share/OVMF/OVMF.fd".into());
    def.media = vec![cellhv_core_types::IsoMediaAttachmentRef {
        attachment_id: "media-a".into(),
        source_path: iso.canonicalize().unwrap().to_string_lossy().into_owned(),
    }];
    def.boot_order = vec!["media-a".into()];
    runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-media-boot-order",
            envelope(MutationCommand::CreateVm { definition: def }),
        ))
        .await
        .expect("create with non-empty boot order must succeed");
    let vm_dir = runtime_dir.join("vms").join(vm_id);
    let sidecar: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(vm_dir.join("vm-media-state.json")).unwrap())
            .unwrap();
    assert_eq!(sidecar["boot_order"], serde_json::json!(["media-a"]));
    assert_eq!(sidecar["base_disk_order"], serde_json::json!(["media-a"]));
    assert_eq!(sidecar["media"].as_array().unwrap().len(), 1);
    runtime
        .execute(entry(
            OperationKind::StartVm,
            vm_id,
            "op-start-media-boot-order",
            envelope(MutationCommand::StartVm {
                vm_id: VmId::new(vm_id).unwrap(),
            }),
        ))
        .await
        .expect("start after create with non-empty boot order must succeed");
}

#[tokio::test]
async fn create_storage_and_media_boot_order_restores_original_baseline_when_cleared() {
    install_fake_genisoimage();
    let dir = tempfile::tempdir().expect("tempdir");
    let media_root = dir.path().join("media");
    std::fs::create_dir_all(&media_root).unwrap();
    let iso = media_iso_fixture(&media_root);
    let runtime_dir = dir.path().join("runtime");
    let adapter =
        Arc::new(MockCloudHypervisorAdapter::default().with_runtime_dir(runtime_dir.clone()));
    *adapter.create_vm_state.lock().unwrap() = Some("Stopped".to_string());
    let controller = Arc::new(MockHostResourceController::new());
    let runtime = Arc::new(
        CloudHypervisorCoreRuntime::new(adapter.clone(), controller.clone(), runtime_dir.clone())
            .with_media_roots(vec![media_root.clone()])
            .with_volume_in_use(Arc::new(NoVolumeInUse))
            .with_volume_generation(Arc::new(StaticVolumeGeneration(Some(3)))),
    );
    let vm_id = "vm-media-create-baseline";
    let mut def = definition(vm_id, 2, 0);
    def.boot.firmware = Some("/usr/share/OVMF/OVMF.fd".into());
    def.media = vec![cellhv_core_types::IsoMediaAttachmentRef {
        attachment_id: "media-a".into(),
        source_path: iso.canonicalize().unwrap().to_string_lossy().into_owned(),
    }];
    def.boot_order = vec!["media-a".into()];
    runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-media-baseline",
            envelope(MutationCommand::CreateVm { definition: def }),
        ))
        .await
        .expect("create with storage, media, and non-empty boot order must succeed");
    let vm_dir = runtime_dir.join("vms").join(vm_id);
    let sidecar_path = vm_dir.join("vm-media-state.json");
    let sidecar: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&sidecar_path).unwrap()).unwrap();
    assert_eq!(sidecar["boot_order"], serde_json::json!(["media-a"]));
    assert_eq!(
        sidecar["base_disk_order"],
        serde_json::json!(["vol-0", "vol-1", "media-a"]),
        "initial sidecar must preserve the pre-promotion baseline order"
    );
    let config_path = vm_config_file(&vm_dir);
    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    let initial_ids: Vec<&str> = config["disks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|disk| disk["id"].as_str())
        .collect();
    assert_eq!(initial_ids, vec!["media-a", "vol-0", "vol-1"]);

    runtime
        .execute(entry(
            OperationKind::UpdateBootOrder,
            vm_id,
            "op-clear-media-baseline",
            envelope(MutationCommand::UpdateBootOrder {
                vm_id: VmId::new(vm_id).unwrap(),
                ordered_attachment_ids: Vec::new(),
            }),
        ))
        .await
        .expect("clearing boot order must restore the baseline disk order");
    let cleared: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    let cleared_ids: Vec<&str> = cleared["disks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|disk| disk["id"].as_str())
        .collect();
    assert_eq!(
        cleared_ids,
        vec!["vol-0", "vol-1", "media-a"],
        "clearing boot order must restore the original emitted baseline order"
    );
    let cleared_sidecar: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&sidecar_path).unwrap()).unwrap();
    assert_eq!(
        cleared_sidecar["base_disk_order"],
        serde_json::json!(["vol-0", "vol-1", "media-a"])
    );
    assert_eq!(cleared_sidecar["boot_order"], serde_json::json!([]));
}

#[tokio::test]
async fn storage_detach_referenced_by_boot_order_refuses_without_side_effects() {
    let (_dir, _media_root, iso, runtime_dir, adapter, controller, runtime) =
        media_runtime_fixture(false);
    let attachment = cellhv_core_types::IsoMediaAttachmentRef {
        attachment_id: "media-a".into(),
        source_path: iso.to_string_lossy().into_owned(),
    };
    runtime
        .execute(entry(
            OperationKind::AttachIsoMedia,
            "vm-media",
            "op-media-storage-ref-attach",
            envelope(MutationCommand::AttachIsoMedia {
                vm_id: VmId::new("vm-media").unwrap(),
                attachment,
            }),
        ))
        .await
        .expect("media attach must persist sidecar");
    runtime
        .execute(entry(
            OperationKind::UpdateBootOrder,
            "vm-media",
            "op-media-storage-ref-order",
            envelope(MutationCommand::UpdateBootOrder {
                vm_id: VmId::new("vm-media").unwrap(),
                ordered_attachment_ids: vec!["media-a".into(), "disk-a".into()],
            }),
        ))
        .await
        .expect("boot order may reference an ordinary storage attachment");
    let vm_dir = runtime_dir.join("vms/vm-media");
    let config_path = vm_config_file(&vm_dir);
    let sidecar_path = vm_dir.join("vm-media-state.json");
    let config_before = std::fs::read_to_string(&config_path).unwrap();
    let sidecar_before = std::fs::read_to_string(&sidecar_path).unwrap();

    let result = runtime
        .execute(entry(
            OperationKind::DetachVolume,
            "vm-media",
            "op-storage-detach-disk-a",
            envelope(MutationCommand::DetachVolume {
                vm_id: VmId::new("vm-media").unwrap(),
                attachment_id: "disk-a".into(),
                storage_ref: "disk-a".into(),
            }),
        ))
        .await;
    assert!(
        matches!(
            result,
            Err(RuntimeFailure::StorageDetachReferencedByBootOrder)
        ),
        "boot-referenced storage detach must be refused with the typed code: {result:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&config_path).unwrap(),
        config_before
    );
    assert_eq!(
        std::fs::read_to_string(&sidecar_path).unwrap(),
        sidecar_before
    );
    assert!(
        adapter.removed_devices.lock().unwrap().is_empty(),
        "the refused detach must not reach the VMM removal seam"
    );
    assert!(
        calls(&controller).is_empty(),
        "the refused detach must not release the stord session"
    );
}

#[tokio::test]
async fn ordinary_storage_detach_updates_sidecar_and_start_succeeds() {
    install_fake_genisoimage();
    let dir = tempfile::tempdir().expect("tempdir");
    let media_root = dir.path().join("media");
    std::fs::create_dir_all(&media_root).unwrap();
    let iso = media_iso_fixture(&media_root);
    let runtime_dir = dir.path().join("runtime");
    let adapter =
        Arc::new(MockCloudHypervisorAdapter::default().with_runtime_dir(runtime_dir.clone()));
    *adapter.create_vm_state.lock().unwrap() = Some("Stopped".to_string());
    let controller = Arc::new(MockHostResourceController::new());
    let runtime = Arc::new(
        CloudHypervisorCoreRuntime::new(adapter.clone(), controller.clone(), runtime_dir.clone())
            .with_media_roots(vec![media_root.clone()])
            .with_volume_in_use(Arc::new(NoVolumeInUse))
            .with_volume_generation(Arc::new(StaticVolumeGeneration(Some(3)))),
    );
    let vm_id = "vm-storage-detach-start";
    let mut def = definition(vm_id, 1, 0);
    def.boot.firmware = Some("/usr/share/OVMF/OVMF.fd".into());
    def.media = vec![cellhv_core_types::IsoMediaAttachmentRef {
        attachment_id: "media-a".into(),
        source_path: iso.canonicalize().unwrap().to_string_lossy().into_owned(),
    }];
    def.boot_order = vec!["media-a".into()];
    runtime
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create-storage-detach-start",
            envelope(MutationCommand::CreateVm { definition: def }),
        ))
        .await
        .expect("create with storage and media must succeed");
    let vm_dir = runtime_dir.join("vms").join(vm_id);
    let sidecar_path = vm_dir.join("vm-media-state.json");
    let sidecar: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&sidecar_path).unwrap()).unwrap();
    assert_eq!(
        sidecar["base_disk_order"],
        serde_json::json!(["vol-0", "media-a"])
    );

    runtime
        .execute(entry(
            OperationKind::DetachVolume,
            vm_id,
            "op-detach-non-boot-storage",
            envelope(MutationCommand::DetachVolume {
                vm_id: VmId::new(vm_id).unwrap(),
                attachment_id: "vol-0".into(),
                storage_ref: "vol-0".into(),
            }),
        ))
        .await
        .expect("ordinary storage detach not referenced by boot order must succeed");
    let sidecar: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&sidecar_path).unwrap()).unwrap();
    assert_eq!(sidecar["base_disk_order"], serde_json::json!(["media-a"]));
    assert_eq!(sidecar["boot_order"], serde_json::json!(["media-a"]));
    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(vm_config_file(&vm_dir)).unwrap()).unwrap();
    let ids: Vec<&str> = config["disks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|disk| disk["id"].as_str())
        .collect();
    assert_eq!(ids, vec!["media-a"]);

    runtime
        .execute(entry(
            OperationKind::StartVm,
            vm_id,
            "op-start-after-storage-detach",
            envelope(MutationCommand::StartVm {
                vm_id: VmId::new(vm_id).unwrap(),
            }),
        ))
        .await
        .expect("start after ordinary storage detach must succeed");
}

// ─────────────────────────────────────────────────────────────────────
// #974 narrow boot-reclaim identity on the Core runtime delete path.
// ─────────────────────────────────────────────────────────────────────

fn create_reclaim_delete_command(
    volume_id: &str,
    create_operation_id: &str,
    create_vm_id: &str,
) -> MutationCommand {
    MutationCommand::DeleteVolume {
        volume_id: VolumeId::new(volume_id).expect("volume id"),
        source_generation: ResourceVersion::new(4).expect("version"),
        expected_generation: ResourceVersion::new(3).expect("version"),
        backend_class: "local".to_string(),
        nfs_mount_path: None,
        nfs_fsid: None,
        image_type: None,
        migratable: None,
        owner_id: "u-operator".to_string(),
        volume_kind: "boot".to_string(),
        create_reclaim_operation_id: Some(create_operation_id.to_string()),
        create_reclaim_vm_id: Some(create_vm_id.to_string()),
    }
}

#[tokio::test]
async fn create_reclaim_boot_delete_uses_exact_embedded_vm_locator_existing_and_absent() {
    let h = harness(None);
    let vm_id = "vm-boot-reclaim-974";
    let volume_id = "vol-boot-reclaim-974";
    let vm_dir = h.runtime_dir.join("vms").join(vm_id);
    std::fs::create_dir_all(&vm_dir).expect("create vm runtime dir");
    let artifact = vm_dir.join(format!("{volume_id}.img"));
    std::fs::write(&artifact, b"partial-boot").expect("seed partial boot artifact");
    let expected = std::fs::canonicalize(&artifact)
        .expect("canonical artifact")
        .to_string_lossy()
        .into_owned();

    let result = execute_delete(
        &h,
        volume_id,
        create_reclaim_delete_command(volume_id, "op-create-974", vm_id),
    )
    .await;
    assert!(
        result.is_ok(),
        "marked boot reclaim with proven embedded locator must succeed: {result:?}"
    );
    let calls = h.controller.destroy_calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, volume_id);
    assert_eq!(calls[0].1, "local");
    assert_eq!(
        calls[0].2, expected,
        "destroy must name the exact canonical {{runtime_dir}}/vms/{{vm_id}}/{{volume_id}}.img locator"
    );

    // Missing artifact (idempotent destroy) is valid at the same exact shape.
    let h = harness(None);
    std::fs::create_dir_all(h.runtime_dir.join("vms").join(vm_id)).expect("create vm dir");
    let absent_id = "vol-boot-reclaim-absent";
    let result = execute_delete(
        &h,
        absent_id,
        create_reclaim_delete_command(absent_id, "op-create-absent", vm_id),
    )
    .await;
    assert!(
        result.is_ok(),
        "absent boot artifact remains idempotent success: {result:?}"
    );
    let expected_absent = std::fs::canonicalize(h.runtime_dir.join("vms").join(vm_id))
        .expect("canonical vm dir")
        .join(format!("{absent_id}.img"))
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        h.controller.destroy_calls.lock().unwrap()[0].2,
        expected_absent
    );
}

#[tokio::test]
async fn create_reclaim_boot_delete_preserves_lvm_and_nfs_locator_parity() {
    let h = harness_with_lvm("vg-boot");
    let volume_id = "vol-boot-lvm-974";
    let mut command = create_reclaim_delete_command(volume_id, "op-create-lvm", "vm-boot-lvm");
    if let MutationCommand::DeleteVolume {
        backend_class,
        image_type,
        ..
    } = &mut command
    {
        *backend_class = "lvm".to_string();
        *image_type = Some("qcow2".to_string());
    }
    let result = execute_delete(&h, volume_id, command).await;
    assert!(result.is_ok(), "LVM boot reclaim must succeed: {result:?}");
    let calls = h.controller.destroy_calls.lock().unwrap().clone();
    assert_eq!(calls[0].1, "lvm");
    assert_eq!(calls[0].2, "/dev/mapper/vg-boot-vol-boot-lvm-974");
    assert_eq!(
        calls[0].3.get("image_type").map(String::as_str),
        Some("qcow2")
    );

    let h = harness(None);
    let volume_id = "vol-boot-nfs-974";
    let command = MutationCommand::DeleteVolume {
        volume_id: VolumeId::new(volume_id).expect("volume id"),
        source_generation: ResourceVersion::new(4).expect("version"),
        expected_generation: ResourceVersion::new(3).expect("version"),
        backend_class: "nfs".to_string(),
        nfs_mount_path: Some("/mnt/chv-shared".to_string()),
        nfs_fsid: Some("0x5f3a1c2b0000000a".to_string()),
        image_type: Some("raw".to_string()),
        migratable: Some(true),
        owner_id: "u-operator".to_string(),
        volume_kind: "boot".to_string(),
        create_reclaim_operation_id: Some("op-create-nfs".to_string()),
        create_reclaim_vm_id: Some("vm-boot-nfs".to_string()),
    };
    let result = execute_delete(&h, volume_id, command).await;
    assert!(result.is_ok(), "NFS boot reclaim must succeed: {result:?}");
    let calls = h.controller.destroy_calls.lock().unwrap().clone();
    assert_eq!(calls[0].1, "nfs");
    assert_eq!(calls[0].2, "/mnt/chv-shared/vol-boot-nfs-974.img");
    assert_eq!(
        calls[0].3.get("nfs_fsid").map(String::as_str),
        Some("0x5f3a1c2b0000000a")
    );
    assert_eq!(
        calls[0].3.get("image_type").map(String::as_str),
        Some("raw")
    );
    assert_eq!(
        calls[0].3.get("migratable").map(String::as_str),
        Some("true")
    );
}

#[tokio::test]
async fn create_reclaim_boot_delete_rejects_identity_provenance_and_escape() {
    let h = harness(None);
    std::fs::create_dir_all(h.runtime_dir.join("vms").join("vm-boot-bad")).expect("create vm dir");

    let mut commands: Vec<(String, MutationCommand)> = Vec::new();
    // Missing/paired identity on a boot delete keeps historical refusal.
    let mut missing = delete_volume_command("vol-bad-974");
    if let MutationCommand::DeleteVolume {
        volume_kind,
        create_reclaim_operation_id,
        create_reclaim_vm_id,
        ..
    } = &mut missing
    {
        *volume_kind = "boot".to_string();
        *create_reclaim_operation_id = None;
        *create_reclaim_vm_id = None;
    }
    commands.push(("normal boot delete refused".to_string(), missing));

    // Half-pair is typed identity invalid.
    let mut half = create_reclaim_delete_command("vol-bad-974", "op-create-bad", "vm-boot-bad");
    if let MutationCommand::DeleteVolume {
        create_reclaim_vm_id,
        ..
    } = &mut half
    {
        *create_reclaim_vm_id = None;
    }
    commands.push(("half identity pair".to_string(), half));

    // Identity on non-boot kind.
    let mut wrong_kind =
        create_reclaim_delete_command("vol-bad-974", "op-create-bad", "vm-boot-bad");
    if let MutationCommand::DeleteVolume { volume_kind, .. } = &mut wrong_kind {
        *volume_kind = "data".to_string();
    }
    commands.push(("identity on data kind".to_string(), wrong_kind));

    // Unsafe identity id.
    commands.push((
        "unsafe create operation id".to_string(),
        create_reclaim_delete_command("vol-bad-974", "../op-create-bad", "vm-boot-bad"),
    ));

    // Identity must not name the delete operation itself.
    commands.push((
        "self-referential identity".to_string(),
        create_reclaim_delete_command("vol-bad-974", "op-delete-1080", "vm-boot-bad"),
    ));

    // A create-reclaim tombstone generation must be strictly fresher than the
    // caller's expected generation.
    let mut stale_generation =
        create_reclaim_delete_command("vol-bad-974", "op-create-bad", "vm-boot-bad");
    if let MutationCommand::DeleteVolume {
        source_generation,
        expected_generation,
        ..
    } = &mut stale_generation
    {
        *source_generation = ResourceVersion::new(3).expect("version");
        *expected_generation = ResourceVersion::new(3).expect("version");
    }
    commands.push(("stale generation pair".to_string(), stale_generation));

    let mut older_generation =
        create_reclaim_delete_command("vol-bad-974", "op-create-bad", "vm-boot-bad");
    if let MutationCommand::DeleteVolume {
        source_generation,
        expected_generation,
        ..
    } = &mut older_generation
    {
        *source_generation = ResourceVersion::new(2).expect("version");
        *expected_generation = ResourceVersion::new(3).expect("version");
    }
    commands.push(("older generation pair".to_string(), older_generation));

    // Unknown backend has typed locator refusal under identity.
    let mut unsupported =
        create_reclaim_delete_command("vol-bad-974", "op-create-bad", "vm-boot-bad");
    if let MutationCommand::DeleteVolume { backend_class, .. } = &mut unsupported {
        *backend_class = "bogus".to_string();
    }
    commands.push(("unsupported backend".to_string(), unsupported));

    // Local with NFS fields cannot prove the create locator.
    let mut local_nfs =
        create_reclaim_delete_command("vol-bad-974", "op-create-bad", "vm-boot-bad");
    if let MutationCommand::DeleteVolume {
        nfs_mount_path,
        nfs_fsid,
        image_type,
        migratable,
        ..
    } = &mut local_nfs
    {
        *nfs_mount_path = Some("/mnt/chv-shared".to_string());
        *nfs_fsid = Some("0x1".to_string());
        *image_type = Some("raw".to_string());
        *migratable = Some(true);
    }
    commands.push(("local with nfs identity".to_string(), local_nfs));

    // NFS identity with missing facts cannot prove locator.
    let mut nfs_missing =
        create_reclaim_delete_command("vol-bad-974", "op-create-bad", "vm-boot-bad");
    if let MutationCommand::DeleteVolume { backend_class, .. } = &mut nfs_missing {
        *backend_class = "nfs".to_string();
    }
    commands.push(("nfs missing export identity".to_string(), nfs_missing));

    for (label, command) in commands {
        let result = execute_delete(&h, "vol-bad-974", command).await;
        let expected = if label == "normal boot delete refused" {
            matches!(result, Err(RuntimeFailure::InvalidRequest))
        } else if label == "unsupported backend"
            || label == "local with nfs identity"
            || label == "nfs missing export identity"
        {
            matches!(result, Err(RuntimeFailure::CreateReclaimLocatorUnproven))
        } else if label == "stale generation pair" || label == "older generation pair" {
            matches!(result, Err(RuntimeFailure::CreateReclaimGenerationInvalid))
        } else {
            matches!(result, Err(RuntimeFailure::CreateReclaimIdentityInvalid))
        };
        assert!(expected, "{label}: unexpected runtime result {result:?}");
        assert!(
            h.controller.destroy_calls.lock().unwrap().is_empty(),
            "{label}: refusal must not reach destroy"
        );
    }

    // Historical error preservation: unmarked malformed requests keep the
    // existing InvalidRequest/mapped-validation shape.
    let mut normal_bad_backend = delete_volume_command("vol-bad-974");
    if let MutationCommand::DeleteVolume { backend_class, .. } = &mut normal_bad_backend {
        *backend_class = "bogus".to_string();
    }
    let result = execute_delete(&h, "vol-bad-974", normal_bad_backend).await;
    assert!(
        matches!(result, Err(RuntimeFailure::InvalidRequest)),
        "unmarked unknown backend keeps historical InvalidRequest: {result:?}"
    );

    // Symlinked VM directory escaping the runtime base is unproven.
    let escaped = harness(None);
    let outside = tempfile::tempdir().expect("outside");
    std::fs::create_dir_all(escaped.runtime_dir.join("vms")).expect("create vms root");
    std::os::unix::fs::symlink(
        outside.path(),
        escaped.runtime_dir.join("vms").join("vm-escape"),
    )
    .expect("symlink escape");
    let result = execute_delete(
        &escaped,
        "vol-escape-974",
        create_reclaim_delete_command("vol-escape-974", "op-create-escape", "vm-escape"),
    )
    .await;
    assert!(
        matches!(result, Err(RuntimeFailure::CreateReclaimLocatorUnproven)),
        "symlink escape must fail closed: {result:?}"
    );
    assert!(escaped.controller.destroy_calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn create_reclaim_boot_delete_refuses_symlinks_to_sibling_vm_or_artifact() {
    // A VM directory symlink to a sibling VM inside `vms` must not authorize
    // deleting that sibling's boot artifact.
    let h = harness(None);
    let vms = h.runtime_dir.join("vms");
    let sibling_vm = vms.join("vm-sibling");
    std::fs::create_dir_all(&sibling_vm).expect("create sibling vm dir");
    let sibling_artifact = sibling_vm.join("vol-vm-link.img");
    std::fs::write(&sibling_artifact, b"sibling-vm-boot").expect("seed sibling artifact");
    std::os::unix::fs::symlink("vm-sibling", vms.join("vm-target")).expect("link vm dir");
    let result = execute_delete(
        &h,
        "vol-vm-link",
        create_reclaim_delete_command("vol-vm-link", "op-create-vm-link", "vm-target"),
    )
    .await;
    assert!(
        matches!(result, Err(RuntimeFailure::CreateReclaimLocatorUnproven)),
        "VM directory symlink to a sibling VM must fail closed: {result:?}"
    );
    assert!(h.controller.destroy_calls.lock().unwrap().is_empty());
    assert_eq!(
        std::fs::read(&sibling_artifact).expect("sibling artifact survives"),
        b"sibling-vm-boot"
    );

    // An artifact symlink resolving into another VM directory under the same
    // `vms` tree must also fail closed.
    let h = harness(None);
    let vms = h.runtime_dir.join("vms");
    let target_dir = vms.join("vm-artifact-target");
    let other_dir = vms.join("vm-artifact-other");
    std::fs::create_dir_all(&target_dir).expect("create target vm dir");
    std::fs::create_dir_all(&other_dir).expect("create other vm dir");
    let other_artifact = other_dir.join("vol-other.img");
    std::fs::write(&other_artifact, b"other-vm-boot").expect("seed other artifact");
    std::os::unix::fs::symlink(
        "../vm-artifact-other/vol-other.img",
        target_dir.join("vol-link.img"),
    )
    .expect("link artifact to sibling vm");
    let result = execute_delete(
        &h,
        "vol-link",
        create_reclaim_delete_command("vol-link", "op-create-art-link", "vm-artifact-target"),
    )
    .await;
    assert!(
        matches!(result, Err(RuntimeFailure::CreateReclaimLocatorUnproven)),
        "artifact symlink to a sibling VM file must fail closed: {result:?}"
    );
    assert!(h.controller.destroy_calls.lock().unwrap().is_empty());
    assert_eq!(
        std::fs::read(&other_artifact).expect("other artifact survives"),
        b"other-vm-boot"
    );

    // Even a symlink to another file in the same VM directory is not the
    // exact create locator and must fail closed.
    let h = harness(None);
    let vm_dir = h.runtime_dir.join("vms").join("vm-same-artifact-dir");
    std::fs::create_dir_all(&vm_dir).expect("create same vm dir");
    let other_file = vm_dir.join("other.img");
    std::fs::write(&other_file, b"same-dir-other").expect("seed same-dir file");
    std::os::unix::fs::symlink("other.img", vm_dir.join("vol-same-link.img"))
        .expect("link artifact within vm dir");
    let result = execute_delete(
        &h,
        "vol-same-link",
        create_reclaim_delete_command(
            "vol-same-link",
            "op-create-same-art-link",
            "vm-same-artifact-dir",
        ),
    )
    .await;
    assert!(
        matches!(result, Err(RuntimeFailure::CreateReclaimLocatorUnproven)),
        "artifact symlink off the exact filename must fail closed: {result:?}"
    );
    assert!(h.controller.destroy_calls.lock().unwrap().is_empty());
    assert_eq!(
        std::fs::read(&other_file).expect("same-dir file survives"),
        b"same-dir-other"
    );
}

#[tokio::test]
async fn create_reclaim_boot_delete_keeps_attachment_gate() {
    let h = harness_with(|rt| {
        rt.with_volume_in_use(Arc::new(StaticAnyAttachment("vm-failed-974".to_string())))
    });
    std::fs::create_dir_all(h.runtime_dir.join("vms").join("vm-failed-974"))
        .expect("create vm runtime dir");
    let result = execute_delete(
        &h,
        "vol-attached-boot-974",
        create_reclaim_delete_command("vol-attached-boot-974", "op-create-att", "vm-failed-974"),
    )
    .await;
    assert!(
        matches!(result, Err(RuntimeFailure::VolumeInUse)),
        "attachment/handle gate still refuses boot reclaim before destroy: {result:?}"
    );
    assert!(h.controller.destroy_calls.lock().unwrap().is_empty());
}

const LIVE_COMPUTE_RUNTIME_VM: &str = "vm-live-compute-runtime";

fn live_compute_reserved(cpus: u32, memory_bytes: u64) -> ComputeSpec {
    ComputeSpec::new_with_reservation(
        cpus,
        memory_bytes,
        None,
        None,
        Some(4),
        Some(4096),
        Some(MemoryHotplugMethod::Acpi),
    )
    .expect("reserved compute")
}

async fn live_compute_authority(op_id: &str) -> OnlineAuthority {
    let op = op_id.to_owned();
    OnlineAuthority::with_seed(move |service| {
        service.set_compute_reservation_support(true);
        service.set_live_compute_update_support(true);
        let vm_id = VmId::new(LIVE_COMPUTE_RUNTIME_VM).unwrap();
        let mut create = definition(LIVE_COMPUTE_RUNTIME_VM, 0, 0);
        create.compute = live_compute_reserved(2, 1024);
        service
            .submit(online_seed_submission(
                MutationCommand::CreateVm { definition: create },
                "seed-live-create",
                "seed-live-create-key",
                Some(ResourceVersion::ONE),
            ))
            .expect("create live VM");
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Running)
            .expect("observed running");
        let current = service.vm(&vm_id).expect("created VM");
        let start_version = current.resource_version;
        service
            .submit(online_seed_submission(
                MutationCommand::StartVm {
                    vm_id: vm_id.clone(),
                },
                "seed-live-start",
                "seed-live-start-key",
                Some(start_version),
            ))
            .expect("start live VM");
        let current = service.vm(&vm_id).expect("started VM");
        let mut target = current.clone();
        target.resource_version = current.resource_version.next().expect("next version");
        target.compute = live_compute_reserved(3, 2048);
        target.observed_power_state = ObservedPowerState::Running;
        service
            .submit(online_seed_submission(
                MutationCommand::UpdateVm { definition: target },
                &op,
                &format!("{op}-key"),
                Some(current.resource_version),
            ))
            .expect("accept live update");
    })
    .await
}

async fn claim_live_compute_entry(
    authority: &AuthorityHandle,
    op_id: &str,
) -> OperationJournalEntry {
    let operation_id = OperationId::new(op_id).expect("op id");
    let token = AttemptToken::new(format!("attempt-{op_id}")).expect("token");
    match authority
        .execution_handle()
        .claim_attempt(operation_id, token)
        .await
        .expect("claim live update")
    {
        ClaimResult::Acquired(entry) => entry,
        ClaimResult::Replay(_) => panic!("fresh live update must be acquired"),
        ClaimResult::Refused(_) => panic!("fresh live update must not be claim-refused"),
    }
}

fn live_compute_harness() -> Harness {
    let h = harness(None);
    h.adapter.seed_vm(LIVE_COMPUTE_RUNTIME_VM, "Running");
    {
        let mut vms = h.adapter.vms.lock().expect("vms lock");
        let config = vms
            .get_mut(LIVE_COMPUTE_RUNTIME_VM)
            .expect("seeded live VM");
        config.cpus = 2;
        config.memory_bytes = 1024;
        config.max_vcpus = Some(4);
        config.max_memory_bytes = Some(4096);
        config.memory_hotplug_method = Some(MemoryHotplugMethod::Acpi);
    }
    h
}

fn signal_events(
    events: &[cellhv_core_types::OperationEvent],
) -> Vec<&cellhv_core_types::OperationEvent> {
    events
        .iter()
        .filter(|event| event.kind.starts_with("operation.live_compute."))
        .collect()
}

#[tokio::test]
async fn b4_2_runtime_live_compute_default_gates_refuse_before_side_effects() {
    let op_id = "op-live-runtime-gated";
    let fixture = live_compute_authority(op_id).await;
    let h = live_compute_harness();
    let entry = claim_live_compute_entry(&fixture.authority, op_id).await;

    // 1. Default-false runtime support refuses before any adapter/VMM call.
    let result = h.runtime.execute(entry.clone()).await;
    assert!(
        matches!(
            result,
            Err(RuntimeFailure::LiveComputeUpdateSupportUnproven)
        ),
        "default-off runtime support must refuse typed: {result:?}"
    );
    assert!(h.adapter.live_update_calls.lock().unwrap().is_empty());
    assert!(h
        .adapter
        .live_update_dimension_calls
        .lock()
        .unwrap()
        .is_empty());
    assert!(signal_events(
        &fixture
            .authority
            .list_operation_events(OperationId::new(op_id).unwrap())
            .await
            .unwrap()
    )
    .is_empty());

    // 2. Enabled runtime support without a bound durable authority refuses.
    h.runtime.set_live_compute_update_support(true);
    let result = h.runtime.execute(entry.clone()).await;
    assert!(
        matches!(
            result,
            Err(RuntimeFailure::LiveComputeUpdateSupportUnproven)
        ),
        "unbound durable authority must refuse typed: {result:?}"
    );
    assert!(h.adapter.live_update_calls.lock().unwrap().is_empty());

    // 3. Bound authority with unproven granularity refuses typed before any
    //    progress or dimension side effect.
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    let result = h.runtime.execute(entry).await;
    assert!(
        matches!(
            result,
            Err(RuntimeFailure::LiveComputeUpdateGranularityUnproven)
        ),
        "unproven granularity must fail closed typed: {result:?}"
    );
    assert_eq!(h.adapter.live_update_calls.lock().unwrap().len(), 1);
    assert!(h
        .adapter
        .live_update_dimension_calls
        .lock()
        .unwrap()
        .is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.lifecycle_calls.lock().unwrap().is_empty());
    {
        let config = h.adapter.vms.lock().unwrap();
        let config = config.get(LIVE_COMPUTE_RUNTIME_VM).unwrap();
        assert_eq!((config.cpus, config.memory_bytes), (2, 1024));
    }
    assert!(signal_events(
        &fixture
            .authority
            .list_operation_events(OperationId::new(op_id).unwrap())
            .await
            .unwrap()
    )
    .is_empty());
    fixture.finish().await;
}

#[tokio::test]
async fn b4_2_runtime_live_compute_converges_in_order_records_durable_events_and_replays_without_dispatch(
) {
    let op_id = "op-live-runtime-converge";
    let fixture = live_compute_authority(op_id).await;
    let h = live_compute_harness();
    *h.adapter.live_compute_granularity_proven.lock().unwrap() = true;
    h.runtime.set_live_compute_update_support(true);
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    let entry = claim_live_compute_entry(&fixture.authority, op_id).await;

    let result = h.runtime.execute(entry.clone()).await;
    assert_eq!(result.expect("live compute converged"), None);

    // CPU-then-memory order with only the changed dimension sent per call.
    let dimension_calls = h
        .adapter
        .live_update_dimension_calls
        .lock()
        .unwrap()
        .clone();
    assert_eq!(
        dimension_calls,
        vec![
            (
                LIVE_COMPUTE_RUNTIME_VM.to_owned(),
                cellhv_core_types::LiveComputeDimension::Cpu,
                3,
                1
            ),
            (
                LIVE_COMPUTE_RUNTIME_VM.to_owned(),
                cellhv_core_types::LiveComputeDimension::Memory,
                2048,
                1
            ),
        ]
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.pause_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.lifecycle_calls.lock().unwrap().is_empty());
    assert!(h.adapter.update_calls.lock().unwrap().is_empty());
    {
        let vms = h.adapter.vms.lock().unwrap();
        let config = vms.get(LIVE_COMPUTE_RUNTIME_VM).unwrap();
        assert_eq!((config.cpus, config.memory_bytes), (3, 2048));
        assert_eq!(config.max_vcpus, Some(4));
        assert_eq!(config.max_memory_bytes, Some(4096));
        assert_eq!(
            config.memory_hotplug_method,
            Some(MemoryHotplugMethod::Acpi)
        );
    }

    let operation_id = OperationId::new(op_id).unwrap();
    let events = fixture
        .authority
        .list_operation_events(operation_id.clone())
        .await
        .unwrap();
    let signal = signal_events(&events);
    let kinds: Vec<_> = signal.iter().map(|event| event.kind.as_str()).collect();
    assert_eq!(
        kinds,
        vec![
            "operation.live_compute.progress",
            "operation.live_compute.progress",
            "operation.live_compute.progress",
            "operation.live_compute.progress",
            "operation.live_compute.result",
        ]
    );
    assert_eq!(signal[0].payload["dimension"], serde_json::json!("cpu"));
    assert_eq!(signal[0].payload["phase"], serde_json::json!("send"));
    assert_eq!(signal[0].payload["target"], serde_json::json!(3));
    assert_eq!(signal[0].payload["observed"], serde_json::json!(2));
    assert_eq!(
        signal[0].id.as_str(),
        cellhv_core_types::live_compute_progress_event_id(
            op_id,
            cellhv_core_types::LiveComputeDimension::Cpu,
            cellhv_core_types::LiveComputeProgressPhase::Send,
            3,
            2,
            1,
        )
    );
    assert_eq!(signal[1].payload["dimension"], serde_json::json!("cpu"));
    assert_eq!(signal[1].payload["phase"], serde_json::json!("verified"));
    assert_eq!(signal[1].payload["observed"], serde_json::json!(3));
    assert_eq!(signal[2].payload["dimension"], serde_json::json!("memory"));
    assert_eq!(signal[2].payload["phase"], serde_json::json!("send"));
    assert_eq!(signal[2].payload["target"], serde_json::json!(2048));
    assert_eq!(signal[2].payload["observed"], serde_json::json!(1024));
    assert_eq!(signal[3].payload["dimension"], serde_json::json!("memory"));
    assert_eq!(signal[3].payload["phase"], serde_json::json!("verified"));
    assert_eq!(signal[3].payload["observed"], serde_json::json!(2048));
    assert_eq!(signal[4].payload["phase"], serde_json::json!("converged"));
    assert_eq!(
        signal[4].payload["confirmed_dimensions"],
        serde_json::json!(["cpu", "memory"])
    );
    assert_eq!(
        signal[4].payload["targets"],
        serde_json::json!({"cpu": 3, "memory": 2048})
    );
    assert_eq!(
        signal[4].id.as_str(),
        cellhv_core_types::live_compute_result_event_id(
            op_id,
            cellhv_core_types::LiveComputeResultPhase::Converged,
            &[
                cellhv_core_types::LiveComputeDimension::Cpu,
                cellhv_core_types::LiveComputeDimension::Memory,
            ],
            &cellhv_core_types::LiveComputeResultTargets {
                cpu: Some(3),
                memory: Some(2048),
            },
            1,
        )
    );
    let event_count = events.len();
    let calls_after_first = h.adapter.live_update_calls.lock().unwrap().clone();
    assert_eq!(calls_after_first.len(), 1);

    // Replay of the validated terminal converged marker dispatches no VMM
    // call and appends no duplicate progress/result event.
    let replay = h.runtime.execute(entry).await;
    assert_eq!(replay.expect("terminal replay converges"), None);
    assert_eq!(
        h.adapter.live_update_calls.lock().unwrap().clone(),
        calls_after_first
    );
    assert_eq!(
        h.adapter.live_update_dimension_calls.lock().unwrap().len(),
        2
    );
    assert_eq!(
        fixture
            .authority
            .list_operation_events(operation_id)
            .await
            .unwrap()
            .len(),
        event_count
    );
    fixture.finish().await;
}

#[tokio::test]
async fn b4_2_runtime_live_compute_partial_is_durable_and_retry_skips_verified_dimension() {
    let op_id = "op-live-runtime-partial";
    let fixture = live_compute_authority(op_id).await;
    let h = live_compute_harness();
    *h.adapter.live_compute_granularity_proven.lock().unwrap() = true;
    h.runtime.set_live_compute_update_support(true);
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    let entry = claim_live_compute_entry(&fixture.authority, op_id).await;
    h.adapter.refuse_live_compute_memory_before_send();

    let result = h.runtime.execute(entry.clone()).await;
    assert!(
        matches!(result, Err(RuntimeFailure::LiveComputeUpdatePartial)),
        "partial live compute must return non-terminal partial for inspect/retry: {result:?}"
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.lifecycle_calls.lock().unwrap().is_empty());
    {
        let vms = h.adapter.vms.lock().unwrap();
        let config = vms.get(LIVE_COMPUTE_RUNTIME_VM).unwrap();
        assert_eq!((config.cpus, config.memory_bytes), (3, 1024));
    }
    let operation_id = OperationId::new(op_id).unwrap();
    assert_eq!(
        fixture
            .authority
            .operation(operation_id.clone())
            .await
            .unwrap()
            .operation
            .status,
        OperationStatus::Running,
        "partial live compute must remain non-terminal and inspectable"
    );
    let after_partial = fixture
        .authority
        .list_operation_events(operation_id.clone())
        .await
        .unwrap();
    let signal = signal_events(&after_partial);
    let kinds: Vec<_> = signal.iter().map(|event| event.kind.as_str()).collect();
    assert_eq!(
        kinds,
        vec![
            "operation.live_compute.progress",
            "operation.live_compute.progress",
            "operation.live_compute.result",
        ]
    );
    assert_eq!(signal[2].payload["phase"], serde_json::json!("partial"));
    assert_eq!(
        signal[2].payload["confirmed_dimensions"],
        serde_json::json!(["cpu"])
    );
    assert_eq!(
        signal[2].payload["targets"],
        serde_json::json!({"cpu": 3, "memory": 2048})
    );

    // Same-operation retry inspects durable CPU verification and live state,
    // skips the verified CPU dimension, and converges only memory.
    let retry = h.runtime.execute(entry).await;
    assert_eq!(retry.expect("partial retry converges"), None);
    let dimension_calls = h
        .adapter
        .live_update_dimension_calls
        .lock()
        .unwrap()
        .clone();
    assert_eq!(
        dimension_calls,
        vec![
            (
                LIVE_COMPUTE_RUNTIME_VM.to_owned(),
                cellhv_core_types::LiveComputeDimension::Cpu,
                3,
                1
            ),
            (
                LIVE_COMPUTE_RUNTIME_VM.to_owned(),
                cellhv_core_types::LiveComputeDimension::Memory,
                2048,
                1
            ),
        ],
        "retry must not resend the verified CPU dimension"
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.lifecycle_calls.lock().unwrap().is_empty());
    {
        let vms = h.adapter.vms.lock().unwrap();
        let config = vms.get(LIVE_COMPUTE_RUNTIME_VM).unwrap();
        assert_eq!((config.cpus, config.memory_bytes), (3, 2048));
        assert_eq!(config.max_memory_bytes, Some(4096));
    }
    let after_retry = fixture
        .authority
        .list_operation_events(operation_id)
        .await
        .unwrap();
    let signal = signal_events(&after_retry);
    assert_eq!(
        signal.last().map(|event| event.payload["phase"].clone()),
        Some(serde_json::json!("converged"))
    );
    assert!(
        after_retry.len() > after_partial.len(),
        "retry must append durable memory progress and converged result"
    );
    fixture.finish().await;
}

#[tokio::test]
async fn b4_2_runtime_live_compute_post_send_ambiguity_inspects_not_resends() {
    let op_id = "op-live-runtime-ambiguous";
    let fixture = live_compute_authority(op_id).await;
    let h = live_compute_harness();
    *h.adapter.live_compute_granularity_proven.lock().unwrap() = true;
    h.runtime.set_live_compute_update_support(true);
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    let entry = claim_live_compute_entry(&fixture.authority, op_id).await;
    h.adapter
        .make_next_live_update_ambiguous(cellhv_core_types::LiveComputeDimension::Cpu);

    let result = h.runtime.execute(entry.clone()).await;
    assert!(
        matches!(result, Err(RuntimeFailure::Ambiguous)),
        "post-send ambiguity must be non-terminal worth inspection: {result:?}"
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.lifecycle_calls.lock().unwrap().is_empty());
    let operation_id = OperationId::new(op_id).unwrap();
    let after_ambiguous = fixture
        .authority
        .list_operation_events(operation_id.clone())
        .await
        .unwrap();
    let signal = signal_events(&after_ambiguous);
    let kinds: Vec<_> = signal.iter().map(|event| event.kind.as_str()).collect();
    assert_eq!(
        kinds,
        vec![
            "operation.live_compute.progress",
            "operation.live_compute.progress",
        ]
    );
    assert_eq!(signal[1].payload["phase"], serde_json::json!("ambiguous"));
    assert_eq!(signal[1].payload["dimension"], serde_json::json!("cpu"));
    assert_eq!(
        signal[1].payload["error_code"],
        serde_json::json!("VMM_RESIZE_OUTCOME_UNKNOWN")
    );

    // Recovery inspects live vm.info (CPU already applied) and records
    // verified progress without resending CPU; only memory is sent.
    let retry = h.runtime.execute(entry).await;
    assert_eq!(retry.expect("ambiguity recovery converges"), None);
    let dimension_calls = h
        .adapter
        .live_update_dimension_calls
        .lock()
        .unwrap()
        .clone();
    assert_eq!(
        dimension_calls,
        vec![
            (
                LIVE_COMPUTE_RUNTIME_VM.to_owned(),
                cellhv_core_types::LiveComputeDimension::Cpu,
                3,
                1
            ),
            (
                LIVE_COMPUTE_RUNTIME_VM.to_owned(),
                cellhv_core_types::LiveComputeDimension::Memory,
                2048,
                1
            ),
        ],
        "recovery must not blindly resend the ambiguous CPU dimension after observing target"
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.lifecycle_calls.lock().unwrap().is_empty());
    let after_retry = fixture
        .authority
        .list_operation_events(operation_id)
        .await
        .unwrap();
    let signal = signal_events(&after_retry);
    let kinds: Vec<_> = signal.iter().map(|event| event.kind.as_str()).collect();
    assert_eq!(
        kinds,
        vec![
            "operation.live_compute.progress",
            "operation.live_compute.progress",
            "operation.live_compute.progress",
            "operation.live_compute.progress",
            "operation.live_compute.progress",
            "operation.live_compute.result",
        ]
    );
    assert_eq!(signal[2].payload["dimension"], serde_json::json!("cpu"));
    assert_eq!(signal[2].payload["phase"], serde_json::json!("verified"));
    assert_eq!(signal[5].payload["phase"], serde_json::json!("converged"));
    fixture.finish().await;
}

#[tokio::test]
async fn b4_2_runtime_live_compute_operation_level_config_ambiguity_records_result_marker() {
    let op_id = "op-live-runtime-config-ambiguous";
    let fixture = live_compute_authority(op_id).await;
    let h = live_compute_harness();
    *h.adapter.live_compute_granularity_proven.lock().unwrap() = true;
    h.runtime.set_live_compute_update_support(true);
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    let entry = claim_live_compute_entry(&fixture.authority, op_id).await;
    h.adapter
        .make_next_live_update_config_ambiguous(cellhv_core_types::LiveComputeDimension::Cpu);

    let result = h.runtime.execute(entry).await;
    assert!(
        matches!(result, Err(RuntimeFailure::Ambiguous)),
        "post-VMM config/readback failure must be ambiguous: {result:?}"
    );
    let operation_id = OperationId::new(op_id).unwrap();
    let events = fixture
        .authority
        .list_operation_events(operation_id)
        .await
        .unwrap();
    let signal = signal_events(&events);
    let kinds: Vec<_> = signal.iter().map(|event| event.kind.as_str()).collect();
    assert_eq!(
        kinds,
        vec![
            "operation.live_compute.progress",
            "operation.live_compute.result",
        ],
        "operation-level ambiguity records a result marker, not a dimension ambiguity"
    );
    assert_eq!(signal[1].payload["phase"], serde_json::json!("ambiguous"));
    assert_eq!(
        signal[1].payload["error_code"],
        serde_json::json!("LIVE_COMPUTE_CONFIG_AMBIGUOUS")
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.lifecycle_calls.lock().unwrap().is_empty());
    fixture.finish().await;
}

#[tokio::test]
async fn b4_2_runtime_live_compute_same_desired_fully_observed_converges_without_dimension_dispatch(
) {
    let op_id = "op-live-runtime-same-desired";
    let op = op_id.to_owned();
    let fixture = OnlineAuthority::with_seed(move |service| {
        service.set_compute_reservation_support(true);
        service.set_live_compute_update_support(true);
        let vm_id = VmId::new(LIVE_COMPUTE_RUNTIME_VM).unwrap();
        let mut create = definition(LIVE_COMPUTE_RUNTIME_VM, 0, 0);
        create.compute = live_compute_reserved(3, 2048);
        service
            .submit(online_seed_submission(
                MutationCommand::CreateVm { definition: create },
                "seed-same-desired-create",
                "seed-same-desired-create-key",
                Some(ResourceVersion::ONE),
            ))
            .expect("create live VM");
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Running)
            .expect("observed running");
        let current = service.vm(&vm_id).expect("created VM");
        let start_version = current.resource_version;
        service
            .submit(online_seed_submission(
                MutationCommand::StartVm {
                    vm_id: vm_id.clone(),
                },
                "seed-same-desired-start",
                "seed-same-desired-start-key",
                Some(start_version),
            ))
            .expect("start live VM");
        let current = service.vm(&vm_id).expect("started VM");
        let mut same_desired = current.clone();
        same_desired.resource_version = current.resource_version.next().expect("next version");
        same_desired.observed_power_state = ObservedPowerState::Running;
        service
            .submit(online_seed_submission(
                MutationCommand::UpdateVm {
                    definition: same_desired,
                },
                &op,
                &format!("{op}-key"),
                Some(current.resource_version),
            ))
            .expect("accept same-desired live update");
    })
    .await;
    let h = live_compute_harness();
    *h.adapter.live_compute_granularity_proven.lock().unwrap() = true;
    {
        let mut vms = h.adapter.vms.lock().expect("vms lock");
        let config = vms
            .get_mut(LIVE_COMPUTE_RUNTIME_VM)
            .expect("seeded live VM");
        config.cpus = 3;
        config.memory_bytes = 2048;
    }
    h.runtime.set_live_compute_update_support(true);
    h.runtime
        .bind_migration_authority(fixture.authority.clone())
        .await;
    let entry = claim_live_compute_entry(&fixture.authority, op_id).await;

    let result = h.runtime.execute(entry).await;
    assert_eq!(
        result.expect("fully observed same-desired target converges"),
        None
    );
    assert_eq!(h.adapter.live_update_calls.lock().unwrap().len(), 1);
    assert!(
        h.adapter
            .live_update_dimension_calls
            .lock()
            .unwrap()
            .is_empty(),
        "fully observed target must not dispatch per-dimension VMM mutations"
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.pause_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.lifecycle_calls.lock().unwrap().is_empty());
    assert!(h.adapter.update_calls.lock().unwrap().is_empty());

    let operation_id = OperationId::new(op_id).unwrap();
    let events = fixture
        .authority
        .list_operation_events(operation_id)
        .await
        .unwrap();
    let signal = signal_events(&events);
    assert_eq!(signal.len(), 1);
    assert_eq!(signal[0].kind, "operation.live_compute.result");
    assert_eq!(signal[0].payload["phase"], serde_json::json!("converged"));
    assert_eq!(
        signal[0].payload["confirmed_dimensions"],
        serde_json::json!(["cpu", "memory"])
    );
    fixture.finish().await;
}

#![allow(clippy::expect_used, reason = "integration test code")]

//! End-to-end pin for the #405 fix at the composition layer: a VM created
//! through the real `CloudHypervisorCoreRuntime`, then deleted by a FRESH
//! runtime (an agent restart emptied the in-memory side-effect map) whose
//! delete drains from `NodeCacheAttachmentSource` — the production
//! observed-attachment source wired in `cmd/chv-agent` core-managed mode.
//!
//! This is the exact live failure from M4.7 run 1: both deletes returned
//! HTTP 200 while the host taps (`tap-c4f4aed3`, `tap-027c51ae`) and the
//! stord sessions survived, because the legacy-core delete path had no
//! fallback side-effect drain. The cache population below uses
//! `NodeCache::project_vm` — the same function the live projection (after
//! a create) and the startup rebuild (`rebuild_from_core`, before the
//! executor starts on every restart) both use — so the nic ids and volume
//! ids asserted here are the ones production derives.

use cellhv_core_executor::CoreVmRuntime;
use cellhv_core_operations::{MutationCommand, OperationJournalEntry};
use cellhv_core_types::{
    BootSpec, ComputeSpec, NetworkAttachmentRef, NicAddressing, ObservedPowerState, Operation,
    OperationId, OperationKind, OperationStatus, RequestedPowerState, ResourceVersion,
    StorageAttachmentRef, VmDefinition, VmId,
};
use chv_agent_core::cache::NodeCache;
use chv_agent_core::resources::NodeCacheAttachmentSource;
use chv_agent_runtime_ch::core_runtime::CloudHypervisorCoreRuntime;
use chv_agent_runtime_ch::mock::{MockCloudHypervisorAdapter, MockHostResourceController};
use std::sync::Arc;
use tempfile::TempDir;

fn definition(vm_id: &str) -> VmDefinition {
    VmDefinition {
        balloon: None,
        id: VmId::new(vm_id).expect("vm id"),

        display_name: None,
        description: None,
        labels: std::collections::BTreeMap::new(),
        name: format!("{vm_id}-guest"),
        boot: BootSpec::new("/kernel").expect("boot"),
        compute: ComputeSpec::new(2, 1024).expect("compute"),
        storage: vec![
            StorageAttachmentRef {
                attachment_id: format!("{vm_id}-vol-0"),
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
            },
            StorageAttachmentRef {
                attachment_id: format!("{vm_id}-vol-1"),
                storage_ref: "vol-1".to_string(),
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
        ],
        networks: vec![NetworkAttachmentRef {
            attachment_id: format!("{vm_id}-net-0"),
            network_ref: "net-0".to_string(),
            mac_address: Some("02:00:00:00:00:01".to_string()),
            addressing: Some(NicAddressing {
                ip_address: "10.200.0.11".to_string(),
                cidr: "10.200.0.0/24".to_string(),
                gateway: "10.200.0.1".to_string(),
            }),
            firewall_policy_json: None,
            l2: None,
        }],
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

fn envelope(command: MutationCommand) -> serde_json::Value {
    serde_json::json!({
        "command": command,
        "expected_vm_version": 1,
    })
}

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

/// The #405 live sequence: create → (agent restart: fresh runtime, cache
/// rebuilt from the Core store) → delete. The delete must drain the
/// pre-restart VM's stord detach and nwd detach from the cache-observed
/// attachments instead of leaking them behind a 200.
#[tokio::test]
async fn restarted_delete_drains_pre_restart_vm_from_the_node_cache() {
    let dir = TempDir::new().expect("tempdir");
    let runtime_dir = dir.path().join("runtime");
    let adapter =
        Arc::new(MockCloudHypervisorAdapter::default().with_runtime_dir(runtime_dir.clone()));
    let controller = Arc::new(MockHostResourceController::new());
    let vm_id = "vm-pre-restart";
    let encoded_port_id = "vm-pre-restart-net-0::net-0";

    // 1. The pre-restart agent creates the VM through the Core runtime.
    let creating = Arc::new(CloudHypervisorCoreRuntime::new(
        adapter.clone(),
        controller.clone(),
        runtime_dir.clone(),
    ));
    creating
        .execute(entry(
            OperationKind::CreateVm,
            vm_id,
            "op-create",
            envelope(MutationCommand::CreateVm {
                definition: definition(vm_id),
            }),
        ))
        .await
        .expect("create succeeds");

    // #1252a: create must persist the encoded nwd port id in both the
    // vm-config net entry and the sidecar DHCP/addressing metadata.
    let vm_dir = runtime_dir.join("vms").join(vm_id);
    let config: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(vm_dir.join("vm-config.json")).expect("persisted vm config"),
    )
    .expect("parse vm config");
    let net = config["net"].as_array().expect("config net array");
    assert_eq!(net.len(), 1);
    assert_eq!(net[0]["id"], encoded_port_id);
    assert_eq!(net[0]["mac"], "02:00:00:00:00:01");
    let sidecar: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(vm_dir.join("network-attachments.json"))
            .expect("persisted network metadata"),
    )
    .expect("parse network metadata");
    let attachments = sidecar["attachments"]
        .as_array()
        .expect("sidecar attachments");
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0]["port_id"], encoded_port_id);
    assert_eq!(attachments[0]["attachment_id"], "vm-pre-restart-net-0");
    assert_eq!(attachments[0]["network_id"], "net-0");
    assert_eq!(attachments[0]["mac_address"], "02:00:00:00:00:01");
    assert_eq!(attachments[0]["ip_address"], "10.200.0.11");
    assert_eq!(attachments[0]["cidr"], "10.200.0.0/24");
    assert_eq!(attachments[0]["gateway"], "10.200.0.1");

    // 2. The restart: the cache carries the VM axis the startup rebuild
    //    re-seeds from the Core store (`rebuild_from_core` → `project_vm`),
    //    and a FRESH runtime starts with an empty in-memory map, wired
    //    with the NodeCache observed-attachment source exactly as
    //    `cmd/chv-agent` core-managed mode wires it.
    let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
    {
        let mut cache = cache.lock().await;
        cache.rebuild_from_core(&[definition(vm_id)]);
    }
    let restarted = Arc::new(
        CloudHypervisorCoreRuntime::new(adapter.clone(), controller.clone(), runtime_dir.clone())
            .with_observed_attachments(Arc::new(
                NodeCacheAttachmentSource::new(cache).with_runtime_dir(runtime_dir.clone()),
            )),
    );

    // 3. stord still holds the pre-restart VM's live session for vol-0,
    //    while vol-1 has no session (already closed/never attached). The
    //    cached handle died with the agent process, so only stord's
    //    durable session table can supply vol-0's handle (#711).
    controller.add_volume_session("vol-0", vm_id, "handle-vol-0");

    // 4. The post-restart delete: must succeed AND drain.
    restarted
        .execute(entry(
            OperationKind::DeleteVm,
            vm_id,
            "op-delete",
            envelope(MutationCommand::DeleteVm {
                vm_id: VmId::new(vm_id).expect("vm id"),
            }),
        ))
        .await
        .expect("delete after restart must succeed");

    let log = controller.calls.lock().expect("calls lock").clone();
    // The fallback drained the pre-restart VM's volumes and NIC with the
    // SAME encoded nwd port id the create path used.
    for expected in [
        "detach:vol-0",
        "detach:vol-1",
        "detach_nic:vm-pre-restart-net-0::net-0",
    ] {
        assert!(
            log.iter().any(|c| c == expected),
            "fallback drain must issue {expected}: {log:?}"
        );
    }
    assert!(
        !log.iter().any(|c| c == "detach_nic:vm-pre-restart-net-0"),
        "fallback drain must not pass the bare legacy id and leak the encoded TAP: {log:?}"
    );
    assert_eq!(
        controller
            .nic_attach_requests
            .lock()
            .expect("attach lock")
            .len(),
        1,
        "create must issue exactly one nwd attach"
    );
    let attach = controller.nic_attach_requests.lock().expect("attach lock")[0].clone();
    assert_eq!(
        attach,
        (
            encoded_port_id.to_string(),
            vm_id.to_string(),
            "net-0".to_string(),
            "02:00:00:00:00:01".to_string(),
            "10.200.0.11".to_string(),
            String::new(),
        ),
        "create must attach the encoded port with its DHCP reservation addressing"
    );
    let detach = controller.nic_detach_requests.lock().expect("detach lock")[0].clone();
    assert_eq!(
        controller
            .nic_detach_requests
            .lock()
            .expect("detach lock")
            .len(),
        1,
        "delete must issue one nwd detach"
    );
    assert_eq!(
        detach,
        (
            encoded_port_id.to_string(),
            vm_id.to_string(),
            "net-0".to_string(),
            "02:00:00:00:00:01".to_string(),
            Some("op-delete".to_string()),
        ),
        "restart delete must detach the same encoded port + network/MAC so nwd releases its DHCP reservation"
    );
    // nwd derives the host TAP name from the port id via fnv1a_hash. Prove
    // create and delete target the same TAP and that it is NOT the legacy
    // bare-id TAP (which would survive the encoded detach as a leaked tap).
    let created_tap = format!("tap-{:08x}", chv_common::fnv1a_hash(&attach.0));
    let deleted_tap = format!("tap-{:08x}", chv_common::fnv1a_hash(&detach.0));
    let legacy_tap = format!("tap-{:08x}", chv_common::fnv1a_hash("vm-pre-restart-net-0"));
    assert_eq!(
        created_tap, deleted_tap,
        "create and restart-delete must target the identical hashed TAP"
    );
    assert_ne!(
        created_tap, legacy_tap,
        "the encoded port TAP must be distinct from the pre-#1252a bare-id TAP"
    );
    // The adapter-owned config and sidecar (DHCP/addressing metadata) are
    // removed by the delete; otherwise a later recreate/restart could read
    // stale attachment identity.
    assert!(
        !vm_dir.join("vm-config.json").exists(),
        "delete must remove the persisted vm-config artifact"
    );
    assert!(
        !vm_dir.join("network-attachments.json").exists(),
        "delete must remove the persisted network attachment/DHCP metadata sidecar"
    );
    // vol-0's session is found from stord's durable table after the detach
    // cleared `vm_id`, so it is closed exactly like the live path (#711).
    // vol-1 has no live session, so it is detached only.
    assert!(
        is_subsequence(&log, &["detach:vol-0", "close:vol-0"]),
        "the detached session must be closed after the detach: {log:?}"
    );
    assert!(
        !log.iter().any(|c| c == "close:vol-1"),
        "a volume with no live stord session must not be closed: {log:?}"
    );
}

/// Pre-#1252a compatibility: a VM persisted with an id-less `net` entry (no
/// encoded port id and no sidecar) still resolves to its legacy bare
/// `{vm_id}-{network}` nwd id from the persisted MAC even though the current
/// NodeCache projection carries the encoded id.
#[tokio::test]
async fn restarted_delete_resolves_legacy_id_less_artifacts_to_legacy_nwd_id() {
    let dir = TempDir::new().expect("tempdir");
    let runtime_dir = dir.path().join("runtime");
    let adapter =
        Arc::new(MockCloudHypervisorAdapter::default().with_runtime_dir(runtime_dir.clone()));
    let controller = Arc::new(MockHostResourceController::new());
    let vm_id = "vm-legacy-restart";
    let legacy_port_id = format!("{vm_id}-net-0");
    let encoded_port_id = format!("{legacy_port_id}::net-0");

    let vm_dir = runtime_dir.join("vms").join(vm_id);
    std::fs::create_dir_all(&vm_dir).expect("vm dir");
    std::fs::write(
        vm_dir.join("vm-config.json"),
        serde_json::json!({
            "cpus": {"boot_vcpus": 2, "max_vcpus": 2},
            "memory": {"size": 1048576},
            "disks": [],
            "net": [{
                "mac": "02:00:00:00:00:01",
                "tap": format!("tap-{:08x}", chv_common::fnv1a_hash(&legacy_port_id)),
            }],
        })
        .to_string(),
    )
    .expect("write legacy config");
    adapter.seed_vm(vm_id, "Stopped");

    let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
    {
        let mut cache = cache.lock().await;
        cache.rebuild_from_core(&[definition(vm_id)]);
    }
    let restarted = Arc::new(
        CloudHypervisorCoreRuntime::new(adapter.clone(), controller.clone(), runtime_dir.clone())
            .with_observed_attachments(Arc::new(
                NodeCacheAttachmentSource::new(cache).with_runtime_dir(runtime_dir.clone()),
            )),
    );

    restarted
        .execute(entry(
            OperationKind::DeleteVm,
            vm_id,
            "op-delete-legacy",
            envelope(MutationCommand::DeleteVm {
                vm_id: VmId::new(vm_id).expect("vm id"),
            }),
        ))
        .await
        .expect("delete of legacy id-less artifacts must succeed");

    let log = controller.calls.lock().expect("calls lock").clone();
    assert!(
        log.iter()
            .any(|c| c == &format!("detach_nic:{legacy_port_id}")),
        "legacy id-less artifacts must resolve to the legacy bare nwd id: {log:?}"
    );
    assert!(
        !log.iter()
            .any(|c| c == &format!("detach_nic:{encoded_port_id}")),
        "a legacy VM must not be detached with an encoded id it never used: {log:?}"
    );
    let detach = controller.nic_detach_requests.lock().expect("detach lock")[0].clone();
    assert_eq!(
        detach.0, legacy_port_id,
        "detach must target the legacy TAP hash, not the encoded one"
    );
    assert_eq!(
        format!("tap-{:08x}", chv_common::fnv1a_hash(&detach.0)),
        format!("tap-{:08x}", chv_common::fnv1a_hash(&legacy_port_id)),
    );
    assert_eq!(detach.2, "net-0");
    assert_eq!(detach.3, "02:00:00:00:00:01");
    assert!(
        !vm_dir.join("vm-config.json").exists(),
        "legacy delete must remove the persisted config"
    );
}

/// Ordering helper for the #711 close-after-detach pin.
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

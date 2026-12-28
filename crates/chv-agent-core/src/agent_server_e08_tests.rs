use super::{build_volume_copy_request, volume_copy_phase_name};
use crate::agent_server::tests::{test_meta, test_server_with_mock_runtime};
use control_plane_node_api::control_plane_node_api as proto;

fn request() -> proto::MigrateVolumeRequest {
    proto::MigrateVolumeRequest {
        volume_id: "vol-1".to_string(),
        operation_id: "op_0123456789abcdef".to_string(),
        source_class: "local".to_string(),
        target_class: "nfs".to_string(),
        nfs_mount_path: "/mnt/chv-shared".to_string(),
        nfs_fsid: "0x5f3a1c2b0000000a".to_string(),
        lease: Some(proto::VolumeMigrationLease {
            lease_epoch: 7,
            lease_holder_node_id: "node-a".to_string(),
            lease_operation_id: "op_0123456789abcdef".to_string(),
            lease_expires_unix_ms: 1_800_000_000_000,
        }),
        digest_algo: "sha256".to_string(),
        chunk_bytes: 1024,
        ..Default::default()
    }
}

/// The composition gate: a valid E08 copy request on a node with a Core
/// authority attached passes the carrier gate and reaches the stord relay
/// (here the test socket is absent, so it fails `Unavailable`, never the
/// old `Unimplemented` core-managed refusal).
#[tokio::test]
async fn core_managed_migrate_volume_passes_the_gate_into_stord_relay() {
    let (mut server, _mock, _dir) = test_server_with_mock_runtime();
    server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
    let mut req = request();
    req.meta = Some(test_meta("1"));
    req.node_id = "node-1".to_string();
    let err = proto::lifecycle_service_server::LifecycleService::migrate_volume(
        &server,
        tonic::Request::new(req),
    )
    .await
    .expect_err("the absent test stord socket must fail the relay");
    assert_eq!(err.code(), tonic::Code::Unavailable);
    assert_ne!(err.code(), tonic::Code::Unimplemented);
    assert!(
        err.message().contains("stord unavailable"),
        "the request must reach the stord relay: {}",
        err.message()
    );
}

/// D-E08-10: the agent derives both locators; the CP never supplies one.
#[test]
fn derives_the_temp_and_source_locators_from_the_export_identity() {
    let built = build_volume_copy_request(&request(), "op_0123456789abcdef").unwrap();
    assert_eq!(built.volume_id, "vol-1");
    assert_eq!(built.copy_id, "op_0123456789abcdef");
    assert_eq!(built.source.as_ref().unwrap().locator, "vol-1.img");
    assert_eq!(built.source.as_ref().unwrap().backend_class, "local");
    let dest = built.dest.as_ref().unwrap();
    assert_eq!(dest.backend_class, "nfs");
    assert!(
        dest.locator.starts_with("/mnt/chv-shared/vol-1.migr-"),
        "{}",
        dest.locator
    );
    assert!(dest.locator.ends_with(".img"), "{}", dest.locator);
    assert_ne!(
        dest.locator, "/mnt/chv-shared/vol-1.img",
        "the copy must never write the final path"
    );
    assert_eq!(
        dest.options.get("nfs_mount_path").map(String::as_str),
        Some("/mnt/chv-shared")
    );
    assert_eq!(
        dest.options.get("image_type").map(String::as_str),
        Some("raw")
    );
    let lease = built.dest_lease.as_ref().expect("lease forwarded");
    assert_eq!(lease.lease_epoch, 7);
    assert_eq!(lease.lease_holder_node_id, "node-a");
}

/// The temp tag is stable across retries of the same operation, so the
/// replay/destroy contract can address the same file.
#[test]
fn the_temp_tag_is_deterministic_for_one_operation() {
    let first = build_volume_copy_request(&request(), "op_0123456789abcdef").unwrap();
    let second = build_volume_copy_request(&request(), "op_0123456789abcdef").unwrap();
    assert_eq!(
        first.dest.as_ref().unwrap().locator,
        second.dest.as_ref().unwrap().locator
    );
}

#[test]
fn refuses_an_unpermitted_target_or_source_class() {
    let mut nfs = request();
    nfs.target_class = "lvm".to_string();
    assert!(build_volume_copy_request(&nfs, "op_0123456789abcdef").is_err());

    let mut local = request();
    local.source_class = "nfs".to_string();
    assert!(build_volume_copy_request(&local, "op_0123456789abcdef").is_err());
}

#[test]
fn refuses_a_copy_without_the_export_identity_or_a_lease() {
    let mut no_mount = request();
    no_mount.nfs_mount_path.clear();
    assert!(build_volume_copy_request(&no_mount, "op_0123456789abcdef").is_err());

    let mut no_lease = request();
    no_lease.lease = None;
    assert!(build_volume_copy_request(&no_lease, "op_0123456789abcdef").is_err());

    let mut zero_epoch = request();
    zero_epoch.lease.as_mut().unwrap().lease_epoch = 0;
    assert!(build_volume_copy_request(&zero_epoch, "op_0123456789abcdef").is_err());
}

#[test]
fn phase_names_are_stable_for_the_journal() {
    use chv_stord_api::chv_stord_api::VolumeCopyPhase as P;
    assert_eq!(volume_copy_phase_name(P::Unspecified), "Unknown");
    assert_eq!(volume_copy_phase_name(P::Precheck), "Pending");
    assert_eq!(volume_copy_phase_name(P::Copying), "Copying");
    assert_eq!(volume_copy_phase_name(P::Verifying), "Verifying");
    assert_eq!(volume_copy_phase_name(P::Completed), "Completed");
    assert_eq!(volume_copy_phase_name(P::Failed), "Failed");
    assert_eq!(volume_copy_phase_name(P::RolledBack), "RolledBack");
}

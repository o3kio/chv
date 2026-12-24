#![allow(clippy::unwrap_used, reason = "integration test code")]

use chv_observability::Metrics;
use chv_stord_api::chv_stord_api::{
    storage_service_client::StorageServiceClient, AttachVolumeToVmRequest, BackendLocator,
    CloseVolumeRequest, DetachVolumeFromVmRequest, DevicePolicy, ListVolumeSessionsRequest,
    OpenVolumeRequest, PrepareCloneRequest, PrepareSnapshotRequest, ResizeVolumeRequest,
    RestoreSnapshotRequest, SetDevicePolicyRequest, VolumeHealthRequest,
};
use chv_stord_backends::LocalFileBackend;
use chv_stord_core::migration::auth::{MigrationLimits, MigrationReceiverAuthorization};
use chv_stord_core::store::SessionStore;
use chv_stord_core::StorageServer;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;
use tokio::net::UnixStream;
use tonic::transport::{Endpoint, Uri};
use tower::service_fn;

async fn make_client(socket: PathBuf) -> StorageServiceClient<tonic::transport::Channel> {
    let channel = Endpoint::try_from("http://[::]:50051")
        .unwrap()
        .connect_with_connector(service_fn(move |_: Uri| {
            let s = socket.clone();
            async move {
                let stream = UnixStream::connect(s).await?;
                Ok::<_, std::io::Error>(hyper_util::rt::tokio::TokioIo::new(stream))
            }
        }))
        .await
        .unwrap();
    StorageServiceClient::new(channel)
}

async fn setup_server() -> (
    tempfile::TempDir,
    PathBuf,
    StorageServiceClient<tonic::transport::Channel>,
) {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("stord.sock");

    let backend = LocalFileBackend::new(dir.path().to_path_buf());
    let server = StorageServer::new(
        backend,
        dir.path().to_path_buf(),
        Metrics::new(),
        vec!["local".to_string()],
        vec![],
        vec![],
        vec![],
        None,
        None,
        MigrationReceiverAuthorization::DenyAll,
        MigrationLimits::default(),
        None,
    );

    let socket_clone = socket.clone();
    tokio::spawn(async move {
        server.serve(&socket_clone, None).await.ok();
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    let client = make_client(socket.clone()).await;
    (dir, socket, client)
}

#[tokio::test]
async fn open_close_health_list_smoke() {
    let (_dir, _socket, mut client) = setup_server().await;

    // OpenVolume
    let open_req = OpenVolumeRequest {
        meta: None,
        volume_id: "vol-1".to_string(),
        backend: Some(BackendLocator {
            backend_class: "local".to_string(),
            locator: "vol-1.img".to_string(),
            options: Default::default(),
        }),
        policy: None,
        lease: None,
        standby: false,
        attachment_id: String::new(),
    };

    let open_resp = client
        .open_volume(open_req.clone())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(open_resp.volume_id, "vol-1");
    assert_eq!(open_resp.export_kind, "raw");
    let handle = open_resp.attachment_handle;

    // Idempotent open returns same handle
    let open_resp2 = client.open_volume(open_req).await.unwrap().into_inner();
    assert_eq!(open_resp2.attachment_handle, handle);

    // GetVolumeHealth
    let health_resp = client
        .get_volume_health(VolumeHealthRequest {
            volume_id: "vol-1".to_string(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(health_resp.volume_id, "vol-1");
    assert_eq!(health_resp.health_status, "healthy");
    assert_eq!(health_resp.backend_state, "open");

    // ListVolumeSessions
    let list_resp = client
        .list_volume_sessions(ListVolumeSessionsRequest {})
        .await
        .unwrap()
        .into_inner();
    assert_eq!(list_resp.sessions.len(), 1);
    assert_eq!(list_resp.sessions[0].volume_id, "vol-1");
    assert_eq!(list_resp.sessions[0].attachment_handle, handle);

    // CloseVolume
    let close_resp = client
        .close_volume(CloseVolumeRequest {
            meta: None,
            volume_id: "vol-1".to_string(),
            attachment_handle: handle.clone(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(close_resp.status, "OK");

    // Idempotent close: second close succeeds
    let close_resp2 = client
        .close_volume(CloseVolumeRequest {
            meta: None,
            volume_id: "vol-1".to_string(),
            attachment_handle: handle,
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(close_resp2.status, "OK");

    // Health after close = unknown/closed
    let health_resp2 = client
        .get_volume_health(VolumeHealthRequest {
            volume_id: "vol-1".to_string(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(health_resp2.health_status, "unknown");
    assert_eq!(health_resp2.backend_state, "closed");
}

#[tokio::test]
async fn attach_and_detach_volume_smoke() {
    let (_dir, _socket, mut client) = setup_server().await;

    // Open volume
    let open_resp = client
        .open_volume(OpenVolumeRequest {
            meta: None,
            volume_id: "vol-1".to_string(),
            backend: Some(BackendLocator {
                backend_class: "local".to_string(),
                locator: "vol-1.img".to_string(),
                options: Default::default(),
            }),
            policy: None,
            lease: None,
            standby: false,
            attachment_id: String::new(),
        })
        .await
        .unwrap()
        .into_inner();
    let handle = open_resp.attachment_handle;

    // Attach volume to VM
    let attach_resp = client
        .attach_volume_to_vm(AttachVolumeToVmRequest {
            meta: None,
            volume_id: "vol-1".to_string(),
            vm_id: "vm-1".to_string(),
            attachment_handle: handle.clone(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(attach_resp.volume_id, "vol-1");
    assert_eq!(attach_resp.vm_id, "vm-1");
    assert_eq!(attach_resp.result.as_ref().unwrap().status, "OK");

    // List sessions to verify attachment state
    let list_resp = client
        .list_volume_sessions(ListVolumeSessionsRequest {})
        .await
        .unwrap()
        .into_inner();
    assert_eq!(list_resp.sessions.len(), 1);
    assert_eq!(list_resp.sessions[0].vm_id, "vm-1");
    assert_eq!(list_resp.sessions[0].runtime_status, "attached");

    // Detach volume from VM
    let detach_resp = client
        .detach_volume_from_vm(DetachVolumeFromVmRequest {
            meta: None,
            volume_id: "vol-1".to_string(),
            vm_id: "vm-1".to_string(),
            force: false,
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(detach_resp.status, "OK");

    // Verify session is marked detached (distinct from an opened-but-not-
    // attached session, so the agent's sweep cannot close a live open).
    let list_resp2 = client
        .list_volume_sessions(ListVolumeSessionsRequest {})
        .await
        .unwrap()
        .into_inner();
    assert_eq!(list_resp2.sessions[0].vm_id, "");
    assert_eq!(list_resp2.sessions[0].runtime_status, "detached");

    // Idempotent detach: no session with vm_id should still return OK
    let detach_resp2 = client
        .detach_volume_from_vm(DetachVolumeFromVmRequest {
            meta: None,
            volume_id: "vol-1".to_string(),
            vm_id: "vm-1".to_string(),
            force: false,
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(detach_resp2.status, "OK");

    // Close volume
    let _ = client
        .close_volume(CloseVolumeRequest {
            meta: None,
            volume_id: "vol-1".to_string(),
            attachment_handle: handle,
        })
        .await
        .unwrap()
        .into_inner();
}

#[tokio::test]
async fn close_refuses_a_session_that_is_still_attached() {
    let (_dir, _socket, mut client) = setup_server().await;

    let open_resp = client
        .open_volume(OpenVolumeRequest {
            meta: None,
            volume_id: "vol-close-guard".to_string(),
            backend: Some(BackendLocator {
                backend_class: "local".to_string(),
                locator: "vol-close-guard.img".to_string(),
                options: Default::default(),
            }),
            policy: None,
            lease: None,
            standby: false,
            attachment_id: String::new(),
        })
        .await
        .unwrap()
        .into_inner();
    let handle = open_resp.attachment_handle;

    let attach_resp = client
        .attach_volume_to_vm(AttachVolumeToVmRequest {
            meta: None,
            volume_id: "vol-close-guard".to_string(),
            vm_id: "vm-guard".to_string(),
            attachment_handle: handle.clone(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(attach_resp.result.unwrap().status, "OK");

    // A close racing a re-attach must not yank the live session: stord
    // refuses and the row survives, still attached.
    let close_resp = client
        .close_volume(CloseVolumeRequest {
            meta: None,
            volume_id: "vol-close-guard".to_string(),
            attachment_handle: handle.clone(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(close_resp.status, "error");
    assert!(
        close_resp.human_summary.contains("attached to VM vm-guard"),
        "the refusal must name the live VM: {close_resp:?}"
    );
    let list_resp = client
        .list_volume_sessions(ListVolumeSessionsRequest {})
        .await
        .unwrap()
        .into_inner();
    assert_eq!(list_resp.sessions.len(), 1);
    assert_eq!(list_resp.sessions[0].runtime_status, "attached");

    // The cooperative path still works: detach first, then close.
    client
        .detach_volume_from_vm(DetachVolumeFromVmRequest {
            meta: None,
            volume_id: "vol-close-guard".to_string(),
            vm_id: "vm-guard".to_string(),
            force: false,
        })
        .await
        .unwrap();
    let close_resp = client
        .close_volume(CloseVolumeRequest {
            meta: None,
            volume_id: "vol-close-guard".to_string(),
            attachment_handle: handle,
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(close_resp.status, "OK");
    let list_resp = client
        .list_volume_sessions(ListVolumeSessionsRequest {})
        .await
        .unwrap()
        .into_inner();
    assert!(list_resp.sessions.is_empty());
}

#[tokio::test]
async fn attach_volume_missing_session_returns_not_found() {
    let (_dir, _socket, mut client) = setup_server().await;

    let attach_resp = client
        .attach_volume_to_vm(AttachVolumeToVmRequest {
            meta: None,
            volume_id: "vol-missing".to_string(),
            vm_id: "vm-1".to_string(),
            attachment_handle: "no-handle".to_string(),
        })
        .await
        .unwrap()
        .into_inner();
    let result = attach_resp.result.unwrap();
    assert_eq!(result.status, "error");
    assert_eq!(result.error_code, "NOT_FOUND");
}

#[tokio::test]
async fn allowlist_rejects_unknown_backend() {
    let (_dir, _socket, mut client) = setup_server().await;

    let resp = client
        .open_volume(OpenVolumeRequest {
            meta: None,
            volume_id: "vol-1".to_string(),
            backend: Some(BackendLocator {
                backend_class: "iscsi".to_string(),
                locator: "tgt".to_string(),
                options: Default::default(),
            }),
            policy: None,
            lease: None,
            standby: false,
            attachment_id: String::new(),
        })
        .await
        .unwrap()
        .into_inner();

    let result = resp.result.unwrap();
    assert_eq!(result.status, "error");
    assert_eq!(result.error_code, "BACKEND_UNAVAILABLE");
}

#[tokio::test]
async fn resize_volume_smoke() {
    let (dir, _socket, mut client) = setup_server().await;

    let locator = "vol-resize.img".to_string();
    let path = dir.path().join(&locator);
    {
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(&[0u8; 512]).unwrap();
    }

    let open_resp = client
        .open_volume(OpenVolumeRequest {
            meta: None,
            volume_id: "vol-resize".to_string(),
            backend: Some(BackendLocator {
                backend_class: "local".to_string(),
                locator,
                options: Default::default(),
            }),
            policy: None,
            lease: None,
            standby: false,
            attachment_id: String::new(),
        })
        .await
        .unwrap()
        .into_inner();
    let handle = open_resp.attachment_handle;

    let resize_resp = client
        .resize_volume(ResizeVolumeRequest {
            meta: None,
            volume_id: "vol-resize".to_string(),
            new_size_bytes: 1024,
            backend: None,
            expected_old_size_bytes: 0,
            expected_generation: 0,
            owner_id: String::new(),
            volume_kind: String::new(),
            image_type: String::new(),
            attached_vm_id: String::new(),
            attachment_id: String::new(),
            online: false,
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(resize_resp.status, "OK");

    let meta = std::fs::metadata(&path).unwrap();
    assert_eq!(meta.len(), 1024);

    client
        .close_volume(CloseVolumeRequest {
            meta: None,
            volume_id: "vol-resize".to_string(),
            attachment_handle: handle,
        })
        .await
        .unwrap()
        .into_inner();
}

#[tokio::test]
async fn set_device_policy_smoke() {
    let (_dir, _socket, mut client) = setup_server().await;

    let open_resp = client
        .open_volume(OpenVolumeRequest {
            meta: None,
            volume_id: "vol-policy".to_string(),
            backend: Some(BackendLocator {
                backend_class: "local".to_string(),
                locator: "vol-policy.img".to_string(),
                options: Default::default(),
            }),
            policy: None,
            lease: None,
            standby: false,
            attachment_id: String::new(),
        })
        .await
        .unwrap()
        .into_inner();
    let handle = open_resp.attachment_handle;

    let policy_resp = client
        .set_device_policy(SetDevicePolicyRequest {
            meta: None,
            volume_id: "vol-policy".to_string(),
            policy: Some(DevicePolicy {
                read_bps: 1000,
                write_bps: 2000,
                read_iops: 100,
                write_iops: 100,
                burst_allowed: false,
                read_only: false,
                no_exec: false,
                io_scheduler: String::new(),
                cache_mode: String::new(),
            }),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(policy_resp.status, "OK");

    client
        .close_volume(CloseVolumeRequest {
            meta: None,
            volume_id: "vol-policy".to_string(),
            attachment_handle: handle,
        })
        .await
        .unwrap()
        .into_inner();
}

#[tokio::test]
async fn set_device_policy_missing_session_returns_not_found() {
    let (_dir, _socket, mut client) = setup_server().await;

    let policy_resp = client
        .set_device_policy(SetDevicePolicyRequest {
            meta: None,
            volume_id: "vol-missing".to_string(),
            policy: Some(DevicePolicy {
                read_bps: 1000,
                write_bps: 2000,
                read_iops: 100,
                write_iops: 100,
                burst_allowed: false,
                read_only: false,
                no_exec: false,
                io_scheduler: String::new(),
                cache_mode: String::new(),
            }),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(policy_resp.status, "error");
    assert_eq!(policy_resp.error_code, "NOT_FOUND");
}

#[tokio::test]
async fn resize_volume_missing_session_returns_not_found() {
    let (_dir, _socket, mut client) = setup_server().await;

    let resize_resp = client
        .resize_volume(ResizeVolumeRequest {
            meta: None,
            volume_id: "vol-missing".to_string(),
            new_size_bytes: 1024,
            backend: None,
            expected_old_size_bytes: 0,
            expected_generation: 0,
            owner_id: String::new(),
            volume_kind: String::new(),
            image_type: String::new(),
            attached_vm_id: String::new(),
            attachment_id: String::new(),
            online: false,
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(resize_resp.status, "error");
    assert_eq!(resize_resp.error_code, "NOT_FOUND");
}

#[tokio::test]
async fn prepare_snapshot_smoke() {
    let (dir, _socket, mut client) = setup_server().await;

    let locator = "vol-snap.img".to_string();
    let path = dir.path().join(&locator);
    {
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(&[0u8; 512]).unwrap();
    }

    let open_resp = client
        .open_volume(OpenVolumeRequest {
            meta: None,
            volume_id: "vol-snap".to_string(),
            backend: Some(BackendLocator {
                backend_class: "local".to_string(),
                locator,
                options: Default::default(),
            }),
            policy: None,
            lease: None,
            standby: false,
            attachment_id: String::new(),
        })
        .await
        .unwrap()
        .into_inner();
    let handle = open_resp.attachment_handle;

    let resp = client
        .prepare_snapshot(PrepareSnapshotRequest {
            meta: None,
            volume_id: "vol-snap".to_string(),
            snapshot_name: "snap1".to_string(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(resp.status, "OK");

    let snap_path = dir.path().join("vol-snap-snap1.img");
    assert!(snap_path.exists());

    client
        .close_volume(CloseVolumeRequest {
            meta: None,
            volume_id: "vol-snap".to_string(),
            attachment_handle: handle,
        })
        .await
        .unwrap()
        .into_inner();
}

#[tokio::test]
async fn prepare_clone_smoke() {
    let (dir, _socket, mut client) = setup_server().await;

    let locator = "vol-clone.img".to_string();
    let path = dir.path().join(&locator);
    {
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(&[0u8; 512]).unwrap();
    }

    let open_resp = client
        .open_volume(OpenVolumeRequest {
            meta: None,
            volume_id: "vol-clone".to_string(),
            backend: Some(BackendLocator {
                backend_class: "local".to_string(),
                locator,
                options: Default::default(),
            }),
            policy: None,
            lease: None,
            standby: false,
            attachment_id: String::new(),
        })
        .await
        .unwrap()
        .into_inner();
    let handle = open_resp.attachment_handle;

    let resp = client
        .prepare_clone(PrepareCloneRequest {
            meta: None,
            volume_id: "vol-clone".to_string(),
            clone_name: "clone1".to_string(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(resp.status, "OK");

    // #540: the clone's backing file lands at the TARGET's carrier
    // locator `{clone_id}.img` — the relative name every open path
    // (create carrier, standalone attach, #522 destroy) resolves under
    // stord's runtime dir — not the pre-#540
    // `{source_id}-{clone_id}.img` no open path navigated.
    let clone_path = dir.path().join("clone1.img");
    assert!(clone_path.exists());
    assert!(
        !dir.path().join("vol-clone-clone1.img").exists(),
        "the pre-#540 unreachable clone name must not be minted"
    );

    client
        .close_volume(CloseVolumeRequest {
            meta: None,
            volume_id: "vol-clone".to_string(),
            attachment_handle: handle,
        })
        .await
        .unwrap()
        .into_inner();
}

/// #939: plant the copy pipeline's `.part` path as a symlink to `/dev/full`,
/// so the real backend hits an `ENOSPC` on its first write without needing
/// root or a quota-limited filesystem.
fn plant_enospc_part(dir: &std::path::Path, dest_file: &str) {
    let part = dir.join(format!(".{dest_file}.{}.part", std::process::id()));
    let _ = std::fs::remove_file(&part);
    std::os::unix::fs::symlink("/dev/full", &part).unwrap();
}

fn assert_copy_failure_left_no_artifact(dir: &std::path::Path, dest_file: &str) {
    assert!(
        !dir.join(dest_file).exists(),
        "no final-named artifact may appear after an ENOSPC copy failure"
    );
    let part = dir.join(format!(".{dest_file}.{}.part", std::process::id()));
    assert!(
        !part.exists(),
        "the failed copy must remove its .part entry"
    );
}

/// #939: a real `/dev/full`-backed snapshot copy failure is an in-band
/// `RESOURCE_EXHAUSTED` result at the stord API, not `BACKEND_UNAVAILABLE`;
/// the same response then survives the agent's checked prepare seam as a
/// typed `ChvError::ResourceExhausted` (the class the Core runtime journals).
#[tokio::test]
async fn prepare_snapshot_enospc_is_resource_exhausted_through_agent_checked_seam() {
    let (dir, socket, mut client) = setup_server().await;

    let volume_id = "vol-snap-enospc";
    let locator = format!("{volume_id}.img");
    let path = dir.path().join(&locator);
    {
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(&[7u8; 4096]).unwrap();
    }

    let open_resp = client
        .open_volume(OpenVolumeRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            backend: Some(BackendLocator {
                backend_class: "local".to_string(),
                locator,
                options: Default::default(),
            }),
            policy: None,
            lease: None,
            standby: false,
            attachment_id: String::new(),
        })
        .await
        .unwrap()
        .into_inner();
    let handle = open_resp.attachment_handle;

    let snapshot_name = "snap-enospc";
    let dest_file = format!("{volume_id}-{snapshot_name}.img");
    plant_enospc_part(dir.path(), &dest_file);

    let resp = client
        .prepare_snapshot(PrepareSnapshotRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            snapshot_name: snapshot_name.to_string(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(resp.status, "error");
    assert_eq!(resp.error_code, "RESOURCE_EXHAUSTED");
    assert!(
        resp.human_summary.contains("CAPACITY_EXHAUSTED:"),
        "the backend reason must name the capacity condition: {}",
        resp.human_summary
    );
    assert_copy_failure_left_no_artifact(dir.path(), &dest_file);

    // Same real response through the agent seam the Core executor uses.
    plant_enospc_part(dir.path(), &dest_file);
    let mut stord = chv_agent_core::StordClient::connect(&socket).await.unwrap();
    let error = stord
        .prepare_snapshot_checked(volume_id, snapshot_name, Some("op-939"))
        .await
        .expect_err("the checked seam must fail on the in-band capacity refusal");
    assert!(
        matches!(error, chv_errors::ChvError::ResourceExhausted { .. }),
        "expected ResourceExhausted through the agent seam, got {error:?}"
    );
    assert_eq!(
        error.error_code(),
        chv_errors::ErrorCode::RESOURCE_EXHAUSTED
    );
    assert_copy_failure_left_no_artifact(dir.path(), &dest_file);

    client
        .close_volume(CloseVolumeRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            attachment_handle: handle,
        })
        .await
        .unwrap()
        .into_inner();
}

/// #939/#946: the clone analogue of the snapshot `/dev/full` smoke test. The
/// pre-copy capacity probe passes (the destination has room), then the real
/// copy hits `ENOSPC`, so this pins the copy-time classification: the clone
/// contract refusal `CLONE_CAPACITY`, not the generic `RESOURCE_EXHAUSTED`.
#[tokio::test]
async fn prepare_clone_enospc_is_the_clone_capacity_refusal_through_agent_checked_seam() {
    let (dir, socket, mut client) = setup_server().await;

    let volume_id = "vol-clone-enospc";
    let locator = format!("{volume_id}.img");
    let path = dir.path().join(&locator);
    {
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(&[7u8; 4096]).unwrap();
    }

    let open_resp = client
        .open_volume(OpenVolumeRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            backend: Some(BackendLocator {
                backend_class: "local".to_string(),
                locator,
                options: Default::default(),
            }),
            policy: None,
            lease: None,
            standby: false,
            attachment_id: String::new(),
        })
        .await
        .unwrap()
        .into_inner();
    let handle = open_resp.attachment_handle;

    let clone_name = "clone-enospc";
    let dest_file = format!("{clone_name}.img");
    plant_enospc_part(dir.path(), &dest_file);

    let resp = client
        .prepare_clone(PrepareCloneRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            clone_name: clone_name.to_string(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(resp.status, "error");
    assert_eq!(resp.error_code, "CLONE_CAPACITY");
    assert!(
        resp.human_summary.contains("for clone"),
        "the backend reason must name the clone copy step: {}",
        resp.human_summary
    );
    assert_copy_failure_left_no_artifact(dir.path(), &dest_file);

    // Same real response through the agent seam the Core executor uses.
    plant_enospc_part(dir.path(), &dest_file);
    let mut stord = chv_agent_core::StordClient::connect(&socket).await.unwrap();
    let error = stord
        .prepare_clone_checked(volume_id, clone_name, Some("op-939"))
        .await
        .expect_err("the checked seam must fail on the in-band capacity refusal");
    assert!(
        matches!(error, chv_errors::ChvError::CloneCapacity { .. }),
        "expected CloneCapacity through the agent seam, got {error:?}"
    );
    assert_eq!(error.error_code(), chv_errors::ErrorCode::CLONE_CAPACITY);
    assert_copy_failure_left_no_artifact(dir.path(), &dest_file);

    client
        .close_volume(CloseVolumeRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            attachment_handle: handle,
        })
        .await
        .unwrap()
        .into_inner();
}

#[tokio::test]
async fn prepare_snapshot_missing_session_returns_not_found() {
    let (_dir, _socket, mut client) = setup_server().await;

    let resp = client
        .prepare_snapshot(PrepareSnapshotRequest {
            meta: None,
            volume_id: "vol-missing".to_string(),
            snapshot_name: "snap1".to_string(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(resp.status, "error");
    assert_eq!(resp.error_code, "NOT_FOUND");
}

#[tokio::test]
async fn prepare_clone_missing_session_returns_not_found() {
    let (_dir, _socket, mut client) = setup_server().await;

    let resp = client
        .prepare_clone(PrepareCloneRequest {
            meta: None,
            volume_id: "vol-missing".to_string(),
            clone_name: "clone1".to_string(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(resp.status, "error");
    assert_eq!(resp.error_code, "NOT_FOUND");
}

#[tokio::test]
async fn sqlite_persistence_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("stord-persist.sock");
    let db_path = dir.path().join("stord.db");

    let backend = LocalFileBackend::new(dir.path().to_path_buf());
    let store = SessionStore::new(&db_path).unwrap();
    let server = StorageServer::new(
        backend,
        dir.path().to_path_buf(),
        Metrics::new(),
        vec!["local".to_string()],
        vec![],
        vec![],
        vec![],
        None,
        None,
        MigrationReceiverAuthorization::DenyAll,
        MigrationLimits::default(),
        Some(store),
    );
    let socket_clone = socket.clone();
    let db_path_clone = db_path.clone();
    tokio::spawn(async move {
        server.serve(&socket_clone, Some(&db_path_clone)).await.ok();
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut client = make_client(socket).await;

    // Open volume
    let open_resp = client
        .open_volume(OpenVolumeRequest {
            meta: None,
            volume_id: "vol-persist".to_string(),
            backend: Some(BackendLocator {
                backend_class: "local".to_string(),
                locator: "vol-persist.img".to_string(),
                options: Default::default(),
            }),
            policy: None,
            lease: None,
            standby: false,
            attachment_id: String::new(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(open_resp.volume_id, "vol-persist");

    // Verify persisted to SQLite by opening a new store connection
    let store2 = SessionStore::new(&db_path).unwrap();
    let sessions = store2.list().await.unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].volume_id, "vol-persist");
    assert_eq!(
        sessions[0].backend_class, "local",
        "the open locator's class must be persisted with the session"
    );

    // Close volume
    client
        .close_volume(CloseVolumeRequest {
            meta: None,
            volume_id: "vol-persist".to_string(),
            attachment_handle: open_resp.attachment_handle,
        })
        .await
        .unwrap()
        .into_inner();

    // Verify removed from SQLite
    let store3 = SessionStore::new(&db_path).unwrap();
    let sessions = store3.list().await.unwrap();
    assert!(sessions.is_empty());
}

/// #946: the backend class registry is process memory. A stord restart
/// hydrates sessions from SQLite without calling `backend.open`, so it must
/// also repopulate the registry from the persisted class. Seed an `nfs`-class
/// session (the shape a pre-restart `nfs` open writes), start the server, and
/// drive a real restore copy into a `/dev/full` temp: the refusal must carry
/// `NFS_CAPACITY_EXHAUSTED`, not the generic `CAPACITY_EXHAUSTED`.
#[tokio::test]
async fn hydrated_nfs_session_class_names_nfs_capacity_on_restore() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("stord-hydrate.sock");
    let db_path = dir.path().join("stord.db");

    // The live volume and its snapshot live under the runtime dir; the
    // persisted handle resolves the live path exactly as a hydrated real
    // session would.
    let volume_path = dir.path().join("vol-1.img");
    std::fs::write(&volume_path, vec![7u8; 4096]).unwrap();
    std::fs::write(dir.path().join("vol-1-snap1.img"), vec![7u8; 4096]).unwrap();

    // Seed the persisted session with a non-default class and no in-process
    // open behind it.
    let seed_store = SessionStore::new(&db_path).unwrap();
    seed_store
        .upsert(&chv_stord_core::session::Session {
            backend_handle: String::new(),
            volume_id: "vol-1".to_string(),
            vm_id: None,
            attachment_handle: "local-vol-1-vol-1.img".to_string(),
            copy_id: None,
            export_kind: "raw".to_string(),
            export_path: volume_path.to_string_lossy().to_string(),
            runtime_status: "open".to_string(),
            backend_class: "nfs".to_string(),

            backend_locator: String::new(),
            open_options: String::new(),
            device_policy: String::new(),
        })
        .await
        .unwrap();

    // Restore copies into `vol-1.img.restore-tmp`; point it at `/dev/full` so
    // the first write is ENOSPC without filling the test disk.
    let restore_tmp = dir.path().join("vol-1.img.restore-tmp");
    std::os::unix::fs::symlink("/dev/full", &restore_tmp).unwrap();

    let backend = LocalFileBackend::new(dir.path().to_path_buf());
    let server = StorageServer::new(
        backend,
        dir.path().to_path_buf(),
        Metrics::new(),
        vec!["local".to_string()],
        vec![],
        vec![],
        vec![],
        None,
        None,
        MigrationReceiverAuthorization::DenyAll,
        MigrationLimits::default(),
        Some(SessionStore::new(&db_path).unwrap()),
    );
    let socket_clone = socket.clone();
    let db_path_clone = db_path.clone();
    tokio::spawn(async move {
        server.serve(&socket_clone, Some(&db_path_clone)).await.ok();
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut client = make_client(socket).await;

    let resp = client
        .restore_snapshot(RestoreSnapshotRequest {
            meta: None,
            volume_id: "vol-1".to_string(),
            snapshot_name: "snap1".to_string(),
            require_detached: false,
            require_exists: false,
            expected_generation: 0,
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(resp.status, "error");
    assert_eq!(resp.error_code, "RESOURCE_EXHAUSTED");
    assert!(
        resp.human_summary.contains("NFS_CAPACITY_EXHAUSTED:"),
        "a hydrated nfs session must name the nfs capacity prefix: {}",
        resp.human_summary
    );
    assert!(
        !restore_tmp.exists(),
        "the failed restore must remove its temp"
    );
}

/// #368 residue-idempotency pin (local backend): a re-driven create
/// re-executes the SAME stord calls against the residue of a
/// terminally-failed create — a provisioned volume file on disk whose
/// session the create unwind closed. Against the real
/// `LocalFileBackend`:
///
/// - a re-open carrying the original provisioning hints (size + seed)
///   must NOT re-provision: `LocalFileBackend::open` skips seeding and
///   resizing when the path already exists, so the residue volume's
///   content and size survive the re-drive;
/// - re-attach is path-based and idempotent (no AlreadyExists).
///
/// This pin is LOCAL-backend only. ceph/iscsi/lvm have no equivalent
/// test (unpinned — see the #368 design doc's residual-risk note: an
/// explicit attach-idempotency pin for non-local backends is follow-up
/// scope before enabling re-drives against them).
#[tokio::test]
async fn create_redrive_residue_is_idempotent_against_the_local_backend() {
    let (dir, _socket, mut client) = setup_server().await;

    // The seed image the original create provisioned from.
    let seed = dir.path().join("seed.img");
    let mut seed_file = std::fs::File::create(&seed).unwrap();
    seed_file.write_all(&[0xAA; 4096]).unwrap();
    drop(seed_file);

    // 1. The original create's open: provisions the volume from the seed
    //    (copies 4096 bytes, then expands to the requested size).
    let mut options = std::collections::HashMap::new();
    options.insert("size_bytes".to_string(), "8192".to_string());
    options.insert("seed_from".to_string(), seed.to_string_lossy().to_string());
    let open_req = OpenVolumeRequest {
        meta: None,
        volume_id: "vol-redrive".to_string(),
        backend: Some(BackendLocator {
            backend_class: "local".to_string(),
            locator: "vol-redrive.img".to_string(),
            options,
        }),
        policy: None,
        lease: None,
        standby: false,
        attachment_id: String::new(),
    };
    let open_resp = client
        .open_volume(open_req.clone())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(open_resp.result.as_ref().unwrap().status, "OK");
    let handle = open_resp.attachment_handle;

    // 2. The failed create's unwind closes the session — the volume file
    //    is the residue left on disk.
    let close_resp = client
        .close_volume(CloseVolumeRequest {
            meta: None,
            volume_id: "vol-redrive".to_string(),
            attachment_handle: handle,
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(close_resp.status, "OK");

    // Residue state: data written into the provisioned volume after
    // seeding — anything a re-drive must never clobber.
    let volume_path = dir.path().join("vol-redrive.img");
    let mut volume = std::fs::OpenOptions::new()
        .write(true)
        .open(&volume_path)
        .unwrap();
    volume
        .write_all(b"RESIDUE-THAT-MUST-SURVIVE-THE-RE-DRIVE")
        .unwrap();
    volume.flush().unwrap();
    drop(volume);

    // 3. The re-driven create re-opens with the SAME provisioning hints.
    let reopen_resp = client.open_volume(open_req).await.unwrap().into_inner();
    assert_eq!(
        reopen_resp.result.as_ref().unwrap().status,
        "OK",
        "re-open of the residue volume must succeed"
    );
    let rehandle = reopen_resp.attachment_handle;

    // The residue content survived: re-open did not re-seed or resize.
    let content = std::fs::read(&volume_path).unwrap();
    assert!(
        content.starts_with(b"RESIDUE-THAT-MUST-SURVIVE-THE-RE-DRIVE"),
        "re-open must not re-seed an already-provisioned volume"
    );
    assert_eq!(content.len(), 8192, "re-open must not resize the volume");

    // 4. Re-attach is idempotent (path-based local attach).
    for attempt in 1..=2 {
        let attach_resp = client
            .attach_volume_to_vm(AttachVolumeToVmRequest {
                meta: None,
                volume_id: "vol-redrive".to_string(),
                vm_id: "vm-redrive".to_string(),
                attachment_handle: rehandle.clone(),
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(
            attach_resp.result.as_ref().unwrap().status,
            "OK",
            "attach (attempt {attempt}) of the residue volume must succeed"
        );
    }
}

/// #953: an explicit `size_bytes` smaller than the seed's materialized length
/// is refused as a terminal `INVALID_ARGUMENT` at the stord RPC boundary, and
/// the refusal leaves neither a volume artifact nor an open session behind.
#[tokio::test]
async fn open_refuses_seed_larger_than_requested_size_without_artifact_or_session() {
    let (dir, _socket, mut client) = setup_server().await;
    let seed = dir.path().join("seed.img");
    std::fs::write(&seed, vec![9u8; 8192]).unwrap();

    let mut options = std::collections::HashMap::new();
    options.insert("seed_from".to_string(), seed.to_string_lossy().to_string());
    options.insert("size_bytes".to_string(), "4096".to_string());

    let open_resp = client
        .open_volume(OpenVolumeRequest {
            meta: None,
            volume_id: "vol-undersized".to_string(),
            backend: Some(BackendLocator {
                backend_class: "local".to_string(),
                locator: "vol-undersized.img".to_string(),
                options,
            }),
            policy: None,
            lease: None,
            standby: false,
            attachment_id: String::new(),
        })
        .await
        .unwrap()
        .into_inner();

    let result = open_resp
        .result
        .as_ref()
        .expect("open must return an in-band result");
    assert_eq!(result.status, "error");
    assert_eq!(result.error_code, chv_errors::ErrorCode::INVALID_ARGUMENT);
    assert!(
        result.human_summary.contains("4096") && result.human_summary.contains("8192"),
        "the refusal must name both sizes: {}",
        result.human_summary
    );

    assert!(
        !dir.path().join("vol-undersized.img").exists(),
        "no volume artifact may be left"
    );
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name != "seed.img" && name != "stord.sock")
        .collect();
    assert!(
        leftovers.is_empty(),
        "no temp/.part/final artifact may be left: {leftovers:?}"
    );

    let sessions = client
        .list_volume_sessions(ListVolumeSessionsRequest {})
        .await
        .unwrap()
        .into_inner();
    assert!(
        sessions.sessions.is_empty(),
        "a refused open must not create a session"
    );
}

async fn setup_core_server() -> (
    tempfile::TempDir,
    PathBuf,
    PathBuf,
    StorageServiceClient<tonic::transport::Channel>,
) {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("stord-core.sock");
    let db_path = dir.path().join("stord-core.db");
    let backend = LocalFileBackend::new(dir.path().to_path_buf());
    let store = SessionStore::new(&db_path).unwrap();
    let server = StorageServer::new(
        backend,
        dir.path().to_path_buf(),
        Metrics::new(),
        vec!["local".to_string()],
        vec![],
        vec![],
        vec![],
        None,
        None,
        MigrationReceiverAuthorization::DenyAll,
        MigrationLimits::default(),
        Some(store),
    );
    let socket_clone = socket.clone();
    let db_path_clone = db_path.clone();
    tokio::spawn(async move {
        server.serve(&socket_clone, Some(&db_path_clone)).await.ok();
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let client = make_client(socket.clone()).await;
    (dir, socket, db_path, client)
}

fn core_resize_request(
    operation_id: &str,
    volume_id: &str,
    old_size: u64,
    new_size: u64,
) -> ResizeVolumeRequest {
    let mut options = std::collections::HashMap::new();
    options.insert("image_type".to_string(), "raw".to_string());
    options.insert("migratable".to_string(), "true".to_string());
    ResizeVolumeRequest {
        meta: Some(chv_stord_api::chv_stord_api::Meta {
            operation_id: operation_id.to_string(),
            request_unix_ms: 0,
        }),
        volume_id: volume_id.to_string(),
        new_size_bytes: new_size,
        backend: Some(BackendLocator {
            backend_class: "local".to_string(),
            locator: format!("{volume_id}.img"),
            options,
        }),
        expected_old_size_bytes: old_size,
        expected_generation: 1,
        owner_id: "u-operator".to_string(),
        volume_kind: "data".to_string(),
        image_type: "raw".to_string(),
        attached_vm_id: String::new(),
        attachment_id: String::new(),
        online: false,
    }
}

fn core_resize_parameter_digest(
    volume_id: &str,
    locator: &BackendLocator,
    expected_old_size_bytes: u64,
    new_size_bytes: u64,
) -> String {
    core_resize_parameter_digest_with_attached(
        volume_id,
        None,
        locator,
        expected_old_size_bytes,
        new_size_bytes,
    )
}

fn core_resize_parameter_digest_with_attached(
    volume_id: &str,
    attached_vm_id: Option<&str>,
    locator: &BackendLocator,
    expected_old_size_bytes: u64,
    new_size_bytes: u64,
) -> String {
    core_resize_parameter_digest_with_binding(
        volume_id,
        attached_vm_id,
        locator,
        expected_old_size_bytes,
        new_size_bytes,
        false,
        None,
    )
}

fn core_resize_parameter_digest_with_binding(
    volume_id: &str,
    attached_vm_id: Option<&str>,
    locator: &BackendLocator,
    expected_old_size_bytes: u64,
    new_size_bytes: u64,
    online: bool,
    attachment_id: Option<&str>,
) -> String {
    use sha2::{Digest as _, Sha256};
    fn feed(hasher: &mut Sha256, bytes: &[u8]) {
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    let mut hasher = Sha256::new();
    feed(&mut hasher, b"resize");
    feed(&mut hasher, volume_id.as_bytes());
    if let Some(attached_vm_id) = attached_vm_id.filter(|id| !id.is_empty()) {
        feed(&mut hasher, b"attached_vm_id");
        feed(&mut hasher, attached_vm_id.as_bytes());
    }
    if online {
        feed(&mut hasher, b"online");
        feed(&mut hasher, b"true");
        feed(&mut hasher, b"attachment_id");
        feed(&mut hasher, attachment_id.unwrap_or_default().as_bytes());
    }
    feed(&mut hasher, locator.backend_class.as_bytes());
    feed(&mut hasher, locator.locator.as_bytes());
    feed(&mut hasher, &expected_old_size_bytes.to_le_bytes());
    feed(&mut hasher, &new_size_bytes.to_le_bytes());
    let mut options: Vec<_> = locator.options.iter().collect();
    options.sort_by_key(|(left, _)| *left);
    for (key, value) in options {
        feed(&mut hasher, key.as_bytes());
        feed(&mut hasher, value.as_bytes());
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Row 16: Core-managed detached local raw resize succeeds, is idempotent by
/// operation + parameter digest, refuses parameter/old-size conflicts and
/// never opens a session.
#[tokio::test]
async fn core_resize_volume_detached_local_and_replay() {
    let (dir, _socket, db_path, mut client) = setup_core_server().await;
    let volume_id = "vol-core-resize";
    let path = dir.path().join(format!("{volume_id}.img"));
    std::fs::write(&path, vec![0u8; 4096]).unwrap();

    let resp = client
        .resize_volume(core_resize_request("op-resize-1", volume_id, 4096, 8192))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(resp.status, "OK", "{resp:?}");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 8192);

    let sessions = client
        .list_volume_sessions(ListVolumeSessionsRequest {})
        .await
        .unwrap()
        .into_inner();
    assert!(
        sessions.sessions.is_empty(),
        "detached Core resize must not create a session"
    );

    // Exact replay after commit is idempotent and does not mutate again.
    let replay = client
        .resize_volume(core_resize_request("op-resize-1", volume_id, 4096, 8192))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(replay.status, "OK", "{replay:?}");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 8192);

    // Same operation with different parameters must conflict.
    let conflict = client
        .resize_volume(core_resize_request("op-resize-1", volume_id, 4096, 16384))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(conflict.status, "error");
    assert_eq!(conflict.error_code, "CONFLICT");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 8192);

    // A new operation with stale expected_old_size conflicts before mutation.
    let stale = client
        .resize_volume(core_resize_request("op-resize-2", volume_id, 4096, 16384))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(stale.status, "error");
    assert_eq!(stale.error_code, "CONFLICT");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 8192);

    // Fresh exact old size grows again.
    let next = client
        .resize_volume(core_resize_request("op-resize-3", volume_id, 8192, 12288))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(next.status, "OK", "{next:?}");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 12288);

    let store = SessionStore::new(&db_path).unwrap();
    let claim = store
        .probe_volume_mutation(
            "op-resize-1",
            volume_id,
            chv_stord_core::store::VOLUME_MUTATION_RESIZE,
            &core_resize_parameter_digest(
                volume_id,
                core_resize_request("op-resize-1", volume_id, 4096, 8192)
                    .backend
                    .as_ref()
                    .unwrap(),
                4096,
                8192,
            ),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        claim.state,
        chv_stord_core::store::VolumeMutationBegin::Committed
    );
}

/// B3: stopped-attached local raw resize succeeds through stord (which never
/// verifies VM ownership or hot-plugs), is idempotent by operation + attached
/// owner digest, and refuses an attached-owner mismatch on replay.
#[tokio::test]
async fn core_resize_volume_attached_stopped_local_and_replay() {
    let (dir, _socket, db_path, mut client) = setup_core_server().await;
    let volume_id = "vol-core-resize-att";
    let path = dir.path().join(format!("{volume_id}.img"));
    std::fs::write(&path, vec![0u8; 4096]).unwrap();
    let request = || {
        let mut request = core_resize_request("op-resize-att", volume_id, 4096, 8192);
        request.attached_vm_id = "vm-attached".to_string();
        request
    };

    let resp = client.resize_volume(request()).await.unwrap().into_inner();
    assert_eq!(resp.status, "OK", "{resp:?}");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 8192);
    let sessions = client
        .list_volume_sessions(ListVolumeSessionsRequest {})
        .await
        .unwrap()
        .into_inner();
    assert!(
        sessions.sessions.is_empty(),
        "stopped-attached resize must not open a stord session"
    );

    let replay = client.resize_volume(request()).await.unwrap().into_inner();
    assert_eq!(replay.status, "OK", "{replay:?}");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 8192);

    let mut mismatched = request();
    mismatched.attached_vm_id = "vm-other".to_string();
    let conflict = client.resize_volume(mismatched).await.unwrap().into_inner();
    assert_eq!(conflict.status, "error");
    assert_eq!(conflict.error_code, "CONFLICT");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 8192);

    let store = SessionStore::new(&db_path).unwrap();
    let claim = store
        .probe_volume_mutation(
            "op-resize-att",
            volume_id,
            chv_stord_core::store::VOLUME_MUTATION_RESIZE,
            &core_resize_parameter_digest_with_attached(
                volume_id,
                Some("vm-attached"),
                request().backend.as_ref().unwrap(),
                4096,
                8192,
            ),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        claim.state,
        chv_stord_core::store::VolumeMutationBegin::Committed
    );
}

/// ADR-053 O2a: online resize grows only the canonical local raw carrier,
/// binds online intent + attached VM id + attachment id into the durable
/// claim, keeps the matching live session open, and revalidates exact size
/// and session on committed replay.
#[tokio::test]
async fn core_resize_volume_online_local_grows_keeps_session_and_replays() {
    let (dir, _socket, db_path, mut client) = setup_core_server().await;
    let volume_id = "vol-core-online";
    let path = dir.path().join(format!("{volume_id}.img"));
    std::fs::write(&path, vec![0u8; 4096]).unwrap();

    let open = client
        .open_volume(OpenVolumeRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            backend: Some(BackendLocator {
                backend_class: "local".to_string(),
                locator: format!("{volume_id}.img"),
                options: Default::default(),
            }),
            policy: None,
            lease: None,
            standby: false,
            attachment_id: String::new(),
        })
        .await
        .unwrap()
        .into_inner();
    let handle = open.attachment_handle;
    client
        .attach_volume_to_vm(AttachVolumeToVmRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            vm_id: "vm-online".to_string(),
            attachment_handle: handle.clone(),
        })
        .await
        .unwrap()
        .into_inner();
    let request = || {
        let mut request = core_resize_request("op-online-grow", volume_id, 4096, 8192);
        request.attached_vm_id = "vm-online".to_string();
        request.attachment_id = handle.clone();
        request.online = true;
        request
    };

    let resp = client.resize_volume(request()).await.unwrap().into_inner();
    assert_eq!(resp.status, "OK", "{resp:?}");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 8192);

    let sessions = client
        .list_volume_sessions(ListVolumeSessionsRequest {})
        .await
        .unwrap()
        .into_inner();
    assert_eq!(sessions.sessions.len(), 1);
    assert_eq!(sessions.sessions[0].attachment_handle, handle);
    assert_eq!(sessions.sessions[0].vm_id, "vm-online");
    assert_eq!(sessions.sessions[0].runtime_status, "attached");

    let store = SessionStore::new(&db_path).unwrap();
    let digest = core_resize_parameter_digest_with_binding(
        volume_id,
        Some("vm-online"),
        request().backend.as_ref().unwrap(),
        4096,
        8192,
        true,
        Some(&handle),
    );
    let claim = store
        .probe_volume_mutation(
            "op-online-grow",
            volume_id,
            chv_stord_core::store::VOLUME_MUTATION_RESIZE,
            &digest,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        claim.state,
        chv_stord_core::store::VolumeMutationBegin::Committed
    );

    let replay = client.resize_volume(request()).await.unwrap().into_inner();
    assert_eq!(replay.status, "OK", "{replay:?}");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 8192);
    assert_eq!(
        client
            .list_volume_sessions(ListVolumeSessionsRequest {})
            .await
            .unwrap()
            .into_inner()
            .sessions
            .len(),
        1,
        "online grow/replay must keep the matching session open"
    );

    // Committed online replay revalidates exact new size and absence of .part.
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(4096)
        .unwrap();
    let wrong_size = client.resize_volume(request()).await.unwrap().into_inner();
    assert_eq!(wrong_size.status, "error");
    assert_eq!(wrong_size.error_code, "CONFLICT");
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(8192)
        .unwrap();
    let part = dir.path().join(format!(".{volume_id}.img.7.part"));
    std::fs::write(&part, b"part").unwrap();
    let part_conflict = client.resize_volume(request()).await.unwrap().into_inner();
    assert_eq!(part_conflict.status, "error");
    assert_eq!(part_conflict.error_code, "CONFLICT");
    std::fs::remove_file(&part).unwrap();

    // Changing online binding under the same operation id is a conflict
    // because the durable digest binds attached_vm_id + attachment_id.
    let mut changed_attachment = request();
    changed_attachment.attachment_id = "other-handle".to_string();
    let binding_conflict = client
        .resize_volume(changed_attachment)
        .await
        .unwrap()
        .into_inner();
    assert_eq!(binding_conflict.status, "error");
    assert_eq!(binding_conflict.error_code, "CONFLICT");
    let mut changed_vm = request();
    changed_vm.attached_vm_id = "vm-other".to_string();
    let vm_conflict = client.resize_volume(changed_vm).await.unwrap().into_inner();
    assert_eq!(vm_conflict.status, "error");
    assert_eq!(vm_conflict.error_code, "CONFLICT");

    // Offline and online digests are distinct: an offline replay using the
    // same operation id conflicts rather than silently accepting online intent.
    let mut offline = request();
    offline.online = false;
    offline.attachment_id = String::new();
    let mode_conflict = client.resize_volume(offline).await.unwrap().into_inner();
    assert_eq!(mode_conflict.status, "error");
    assert_eq!(mode_conflict.error_code, "CONFLICT");
}

/// ADR-053 O2a: online resize refuses missing/mismatched/unbound/inactive
/// sessions and malformed partial online fields before any claim or mutation.
#[tokio::test]
async fn core_resize_volume_online_refuses_unbound_missing_and_partial_fields() {
    let (dir, _socket, db_path, mut client) = setup_core_server().await;
    let volume_id = "vol-core-online-refuse";
    let path = dir.path().join(format!("{volume_id}.img"));
    std::fs::write(&path, vec![0u8; 4096]).unwrap();
    let store = SessionStore::new(&db_path).unwrap();

    let mut online = core_resize_request("op-online-refuse", volume_id, 4096, 8192);
    online.attached_vm_id = "vm-online".to_string();
    online.attachment_id = "handle-online".to_string();
    online.online = true;

    let missing_session = client
        .resize_volume(online.clone())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(missing_session.status, "error");
    assert_eq!(missing_session.error_code, "CONFLICT");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 4096);

    let open = client
        .open_volume(OpenVolumeRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            backend: Some(BackendLocator {
                backend_class: "local".to_string(),
                locator: format!("{volume_id}.img"),
                options: Default::default(),
            }),
            policy: None,
            lease: None,
            standby: false,
            attachment_id: String::new(),
        })
        .await
        .unwrap()
        .into_inner();
    let handle = open.attachment_handle;

    let mut wrong_handle = online.clone();
    wrong_handle.attachment_id = "different-handle".to_string();
    let refused_handle = client
        .resize_volume(wrong_handle)
        .await
        .unwrap()
        .into_inner();
    assert_eq!(refused_handle.status, "error");
    assert_eq!(refused_handle.error_code, "CONFLICT");

    // Open-but-unbound session has no vm_id owner.
    let mut matching_handle = online.clone();
    matching_handle.attachment_id = handle.clone();
    let unbound = client
        .resize_volume(matching_handle.clone())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(unbound.status, "error");
    assert_eq!(unbound.error_code, "CONFLICT");

    client
        .attach_volume_to_vm(AttachVolumeToVmRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            vm_id: "vm-other".to_string(),
            attachment_handle: handle.clone(),
        })
        .await
        .unwrap()
        .into_inner();
    let wrong_owner = client
        .resize_volume(matching_handle.clone())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(wrong_owner.status, "error");
    assert_eq!(wrong_owner.error_code, "CONFLICT");

    client
        .detach_volume_from_vm(DetachVolumeFromVmRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            vm_id: "vm-other".to_string(),
            force: false,
        })
        .await
        .unwrap()
        .into_inner();
    let detached = client
        .resize_volume(matching_handle.clone())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(detached.status, "error");
    assert_eq!(detached.error_code, "CONFLICT");

    // Partial/unsafe online field combinations fail closed.
    let mut partial_empty_attachment = online.clone();
    partial_empty_attachment.attachment_id = String::new();
    let empty_attachment = client
        .resize_volume(partial_empty_attachment)
        .await
        .unwrap()
        .into_inner();
    assert_eq!(empty_attachment.status, "error");
    assert_eq!(empty_attachment.error_code, "INVALID_ARGUMENT");
    let mut partial_empty_vm = matching_handle.clone();
    partial_empty_vm.attached_vm_id = String::new();
    let empty_vm = client
        .resize_volume(partial_empty_vm)
        .await
        .unwrap()
        .into_inner();
    assert_eq!(empty_vm.status, "error");
    assert_eq!(empty_vm.error_code, "INVALID_ARGUMENT");
    let mut unsafe_attachment = matching_handle.clone();
    unsafe_attachment.attachment_id = "../bad".to_string();
    let unsafe_id = client
        .resize_volume(unsafe_attachment)
        .await
        .unwrap()
        .into_inner();
    assert_eq!(unsafe_id.status, "error");
    assert_eq!(unsafe_id.error_code, "INVALID_ARGUMENT");
    let mut offline_with_attachment = core_resize_request("op-offline-att", volume_id, 4096, 8192);
    offline_with_attachment.attached_vm_id = "vm-online".to_string();
    offline_with_attachment.attachment_id = handle.clone();
    let offline_att = client
        .resize_volume(offline_with_attachment)
        .await
        .unwrap()
        .into_inner();
    assert_eq!(offline_att.status, "error");
    assert_eq!(offline_att.error_code, "INVALID_ARGUMENT");

    let digest = core_resize_parameter_digest_with_binding(
        volume_id,
        Some("vm-online"),
        matching_handle.backend.as_ref().unwrap(),
        4096,
        8192,
        true,
        Some(&handle),
    );
    assert!(
        store
            .probe_volume_mutation(
                "op-online-refuse",
                volume_id,
                chv_stord_core::store::VOLUME_MUTATION_RESIZE,
                &digest,
            )
            .await
            .unwrap()
            .is_none(),
        "refused online requests must leave no durable claim"
    );
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 4096);
}

/// ADR-053 O2a: pending online recovery commits only on exact new carrier size
/// with no `.part`, requires the live matching session (never closing it), and
/// refuses a conflicting pending claim for another operation.
#[tokio::test]
async fn core_resize_volume_online_recovery_and_conflicting_claim() {
    let (dir, _socket, db_path, mut client) = setup_core_server().await;
    let volume_id = "vol-core-online-pending";
    let path = dir.path().join(format!("{volume_id}.img"));
    std::fs::write(&path, vec![0u8; 4096]).unwrap();
    let open = client
        .open_volume(OpenVolumeRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            backend: Some(BackendLocator {
                backend_class: "local".to_string(),
                locator: format!("{volume_id}.img"),
                options: Default::default(),
            }),
            policy: None,
            lease: None,
            standby: false,
            attachment_id: String::new(),
        })
        .await
        .unwrap()
        .into_inner();
    let handle = open.attachment_handle;
    client
        .attach_volume_to_vm(AttachVolumeToVmRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            vm_id: "vm-online".to_string(),
            attachment_handle: handle.clone(),
        })
        .await
        .unwrap()
        .into_inner();
    let request = || {
        let mut request = core_resize_request("op-online-pending", volume_id, 4096, 8192);
        request.attached_vm_id = "vm-online".to_string();
        request.attachment_id = handle.clone();
        request.online = true;
        request
    };
    let store = SessionStore::new(&db_path).unwrap();
    let digest = core_resize_parameter_digest_with_binding(
        volume_id,
        Some("vm-online"),
        request().backend.as_ref().unwrap(),
        4096,
        8192,
        true,
        Some(&handle),
    );
    store
        .begin_volume_mutation(
            "op-online-pending",
            volume_id,
            chv_stord_core::store::VOLUME_MUTATION_RESIZE,
            &digest,
            8192,
        )
        .await
        .unwrap();

    // Yet another pending resize claim for this volume refuses before mutation.
    let other_request = {
        let mut request = core_resize_request("op-online-other", volume_id, 4096, 12288);
        request.attached_vm_id = "vm-online".to_string();
        request.attachment_id = handle.clone();
        request.online = true;
        request
    };
    let conflicting = client
        .resize_volume(other_request)
        .await
        .unwrap()
        .into_inner();
    assert_eq!(conflicting.status, "error");
    assert_eq!(conflicting.error_code, "CONFLICT");

    // Old size is ambiguous pending evidence: fail closed, do not mutate again.
    let ambiguous = client.resize_volume(request()).await.unwrap().into_inner();
    assert_eq!(ambiguous.status, "error");
    assert_eq!(ambiguous.error_code, "CONFLICT");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 4096);

    // Exact new size plus a stray part still fails closed.
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(8192)
        .unwrap();
    let part = dir.path().join(format!(".{volume_id}.img.3.part"));
    std::fs::write(&part, b"part").unwrap();
    let with_part = client.resize_volume(request()).await.unwrap().into_inner();
    assert_eq!(with_part.status, "error");
    assert_eq!(with_part.error_code, "CONFLICT");
    std::fs::remove_file(&part).unwrap();

    // Exact new size and no part, with live matching session: commit and keep
    // the session open.
    let recovered = client.resize_volume(request()).await.unwrap().into_inner();
    assert_eq!(recovered.status, "OK", "{recovered:?}");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 8192);
    let sessions = client
        .list_volume_sessions(ListVolumeSessionsRequest {})
        .await
        .unwrap()
        .into_inner();
    assert_eq!(sessions.sessions.len(), 1);
    assert_eq!(sessions.sessions[0].attachment_handle, handle);
    assert_eq!(sessions.sessions[0].runtime_status, "attached");
    let claim = store
        .probe_volume_mutation(
            "op-online-pending",
            volume_id,
            chv_stord_core::store::VOLUME_MUTATION_RESIZE,
            &digest,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        claim.state,
        chv_stord_core::store::VolumeMutationBegin::Committed
    );
}

/// ADR-053 O2a: if recording the committed claim fails after an online
/// carrier growth, stord must return an ambiguous outcome and retain the
/// pending claim (not a terminal/raw failure). A same-operation retry proves
/// the exact carrier size and finalizes without resizing twice.
#[tokio::test]
async fn core_resize_volume_online_post_growth_commit_failure_is_ambiguous_and_retryable() {
    let (dir, _socket, db_path, mut client) = setup_core_server().await;
    let volume_id = "vol-core-online-commit-grow";
    let path = dir.path().join(format!("{volume_id}.img"));
    std::fs::write(&path, vec![0u8; 4096]).unwrap();
    let open = client
        .open_volume(OpenVolumeRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            backend: Some(BackendLocator {
                backend_class: "local".to_string(),
                locator: format!("{volume_id}.img"),
                options: Default::default(),
            }),
            policy: None,
            lease: None,
            standby: false,
            attachment_id: String::new(),
        })
        .await
        .unwrap()
        .into_inner();
    let handle = open.attachment_handle;
    client
        .attach_volume_to_vm(AttachVolumeToVmRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            vm_id: "vm-online".to_string(),
            attachment_handle: handle.clone(),
        })
        .await
        .unwrap()
        .into_inner();
    let request = || {
        let mut request = core_resize_request("op-online-commit-grow", volume_id, 4096, 8192);
        request.attached_vm_id = "vm-online".to_string();
        request.attachment_id = handle.clone();
        request.online = true;
        request
    };
    let digest = core_resize_parameter_digest_with_binding(
        volume_id,
        Some("vm-online"),
        request().backend.as_ref().unwrap(),
        4096,
        8192,
        true,
        Some(&handle),
    );
    let injector = rusqlite::Connection::open(&db_path).unwrap();
    injector
        .execute_batch(
            "CREATE TRIGGER inject_online_commit_failure \
             BEFORE UPDATE ON volume_mutation_claims \
             WHEN NEW.state = 'committed' \
             BEGIN SELECT RAISE(ABORT, 'injected commit failure'); END;",
        )
        .unwrap();
    let failed = client.resize_volume(request()).await.unwrap().into_inner();
    assert_eq!(failed.status, "error");
    assert_eq!(
        failed.error_code, "OUTCOME_UNKNOWN",
        "post-growth commit failure must be ambiguous, not terminal: {failed:?}"
    );
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 8192);
    let store = SessionStore::new(&db_path).unwrap();
    let claim = store
        .probe_volume_mutation(
            "op-online-commit-grow",
            volume_id,
            chv_stord_core::store::VOLUME_MUTATION_RESIZE,
            &digest,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        claim.state,
        chv_stord_core::store::VolumeMutationBegin::Pending,
        "failed commit must leave the pending claim for inspection/recovery"
    );

    injector
        .execute_batch("DROP TRIGGER inject_online_commit_failure")
        .unwrap();
    let recovered = client.resize_volume(request()).await.unwrap().into_inner();
    assert_eq!(recovered.status, "OK", "{recovered:?}");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 8192);
    let claim = store
        .probe_volume_mutation(
            "op-online-commit-grow",
            volume_id,
            chv_stord_core::store::VOLUME_MUTATION_RESIZE,
            &digest,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        claim.state,
        chv_stord_core::store::VolumeMutationBegin::Committed
    );
}

/// ADR-053 O2a: the pending-recovery commit path (carrier already at the exact
/// requested new size) has the same ambiguous-on-commit-failure contract for
/// online resizes: retain the claim, return OUTCOME_UNKNOWN, then finalize on
/// same-operation retry.
#[tokio::test]
async fn core_resize_volume_online_pending_recovery_commit_failure_is_ambiguous_and_retryable() {
    let (dir, _socket, db_path, mut client) = setup_core_server().await;
    let volume_id = "vol-core-online-commit-recover";
    let path = dir.path().join(format!("{volume_id}.img"));
    std::fs::write(&path, vec![0u8; 4096]).unwrap();
    let open = client
        .open_volume(OpenVolumeRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            backend: Some(BackendLocator {
                backend_class: "local".to_string(),
                locator: format!("{volume_id}.img"),
                options: Default::default(),
            }),
            policy: None,
            lease: None,
            standby: false,
            attachment_id: String::new(),
        })
        .await
        .unwrap()
        .into_inner();
    let handle = open.attachment_handle;
    client
        .attach_volume_to_vm(AttachVolumeToVmRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            vm_id: "vm-online".to_string(),
            attachment_handle: handle.clone(),
        })
        .await
        .unwrap()
        .into_inner();
    let request = || {
        let mut request = core_resize_request("op-online-commit-recover", volume_id, 4096, 8192);
        request.attached_vm_id = "vm-online".to_string();
        request.attachment_id = handle.clone();
        request.online = true;
        request
    };
    let digest = core_resize_parameter_digest_with_binding(
        volume_id,
        Some("vm-online"),
        request().backend.as_ref().unwrap(),
        4096,
        8192,
        true,
        Some(&handle),
    );
    let store = SessionStore::new(&db_path).unwrap();
    store
        .begin_volume_mutation(
            "op-online-commit-recover",
            volume_id,
            chv_stord_core::store::VOLUME_MUTATION_RESIZE,
            &digest,
            8192,
        )
        .await
        .unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(8192)
        .unwrap();
    let injector = rusqlite::Connection::open(&db_path).unwrap();
    injector
        .execute_batch(
            "CREATE TRIGGER inject_online_recovery_commit_failure \
             BEFORE UPDATE ON volume_mutation_claims \
             WHEN NEW.state = 'committed' \
             BEGIN SELECT RAISE(ABORT, 'injected commit failure'); END;",
        )
        .unwrap();
    let failed = client.resize_volume(request()).await.unwrap().into_inner();
    assert_eq!(failed.status, "error");
    assert_eq!(
        failed.error_code, "OUTCOME_UNKNOWN",
        "pending-recovery commit failure must be ambiguous: {failed:?}"
    );
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 8192);
    let claim = store
        .probe_volume_mutation(
            "op-online-commit-recover",
            volume_id,
            chv_stord_core::store::VOLUME_MUTATION_RESIZE,
            &digest,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        claim.state,
        chv_stord_core::store::VolumeMutationBegin::Pending
    );

    injector
        .execute_batch("DROP TRIGGER inject_online_recovery_commit_failure")
        .unwrap();
    let recovered = client.resize_volume(request()).await.unwrap().into_inner();
    assert_eq!(recovered.status, "OK", "{recovered:?}");
    let claim = store
        .probe_volume_mutation(
            "op-online-commit-recover",
            volume_id,
            chv_stord_core::store::VOLUME_MUTATION_RESIZE,
            &digest,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        claim.state,
        chv_stord_core::store::VolumeMutationBegin::Committed
    );
}

/// Offline commit failures keep their historical raw error (no ambiguous
/// online rewrite) while still retaining the pending claim for recovery.
#[tokio::test]
async fn core_resize_volume_offline_commit_failure_keeps_raw_error() {
    let (dir, _socket, db_path, mut client) = setup_core_server().await;
    let volume_id = "vol-core-offline-commit";
    let path = dir.path().join(format!("{volume_id}.img"));
    std::fs::write(&path, vec![0u8; 4096]).unwrap();
    let injector = rusqlite::Connection::open(&db_path).unwrap();
    injector
        .execute_batch(
            "CREATE TRIGGER inject_offline_commit_failure \
             BEFORE UPDATE ON volume_mutation_claims \
             WHEN NEW.state = 'committed' \
             BEGIN SELECT RAISE(ABORT, 'injected commit failure'); END;",
        )
        .unwrap();
    let failed = client
        .resize_volume(core_resize_request(
            "op-offline-commit",
            volume_id,
            4096,
            8192,
        ))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(failed.status, "error");
    assert_eq!(failed.error_code, "INTERNAL_ERROR");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 8192);
}

/// B3: an active stord handle/session still fails closed for an attached
/// resize request; after close, a backend failure aborts the pending claim
/// and the same attached operation retries fresh and succeeds.
#[tokio::test]
async fn core_resize_volume_attached_refuses_active_handle_and_retries_after_failure() {
    let (dir, _socket, db_path, mut client) = setup_core_server().await;
    let volume_id = "vol-core-att-handle";
    let path = dir.path().join(format!("{volume_id}.img"));
    std::fs::write(&path, vec![0u8; 4096]).unwrap();
    let request = || {
        let mut request = core_resize_request("op-att-handle", volume_id, 4096, 8192);
        request.attached_vm_id = "vm-attached".to_string();
        request
    };
    let open = client
        .open_volume(OpenVolumeRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            backend: Some(BackendLocator {
                backend_class: "local".to_string(),
                locator: format!("{volume_id}.img"),
                options: Default::default(),
            }),
            policy: None,
            lease: None,
            standby: false,
            attachment_id: String::new(),
        })
        .await
        .unwrap()
        .into_inner();
    let refusal = client.resize_volume(request()).await.unwrap().into_inner();
    assert_eq!(refusal.status, "error");
    assert_eq!(refusal.error_code, "VOLUME_IN_USE");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 4096);
    client
        .close_volume(CloseVolumeRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            attachment_handle: open.attachment_handle,
        })
        .await
        .unwrap()
        .into_inner();

    // A non-raw carrier makes the backend resize fail after the pending claim
    // is written; that failure must abort the claim so a retry succeeds.
    let mut qcow = vec![0u8; 4096];
    qcow[..4].copy_from_slice(b"QFI\xfb");
    std::fs::write(&path, qcow).unwrap();
    let failed = client.resize_volume(request()).await.unwrap().into_inner();
    assert_eq!(failed.status, "error");
    assert_eq!(failed.error_code, "INVALID_ARGUMENT");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 4096);
    let store = SessionStore::new(&db_path).unwrap();
    let digest = core_resize_parameter_digest_with_attached(
        volume_id,
        Some("vm-attached"),
        request().backend.as_ref().unwrap(),
        4096,
        8192,
    );
    assert!(
        store
            .probe_volume_mutation(
                "op-att-handle",
                volume_id,
                chv_stord_core::store::VOLUME_MUTATION_RESIZE,
                &digest,
            )
            .await
            .unwrap()
            .is_none(),
        "reported backend failure must abort the pending claim"
    );
    std::fs::write(&path, vec![0u8; 4096]).unwrap();
    let retried = client.resize_volume(request()).await.unwrap().into_inner();
    assert_eq!(retried.status, "OK", "{retried:?}");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 8192);
}

/// Row 16: open/attached sessions fail closed on the Core path, and only the
/// session-first legacy path (all additive fields absent) can resize an
/// attached volume.
#[tokio::test]
async fn core_resize_volume_refuses_open_session_but_legacy_path_still_works() {
    let (dir, _socket, _db_path, mut client) = setup_core_server().await;
    let volume_id = "vol-core-open";
    let path = dir.path().join(format!("{volume_id}.img"));
    std::fs::write(&path, vec![0u8; 4096]).unwrap();
    let open = client
        .open_volume(OpenVolumeRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            backend: Some(BackendLocator {
                backend_class: "local".to_string(),
                locator: format!("{volume_id}.img"),
                options: Default::default(),
            }),
            policy: None,
            lease: None,
            standby: false,
            attachment_id: String::new(),
        })
        .await
        .unwrap()
        .into_inner();
    let refusal = client
        .resize_volume(core_resize_request("op-core-open", volume_id, 4096, 8192))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(refusal.status, "error");
    assert_eq!(refusal.error_code, "VOLUME_IN_USE");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 4096);

    // Legacy fieldless request still uses the session-first path.
    let legacy = client
        .resize_volume(ResizeVolumeRequest {
            meta: Some(chv_stord_api::chv_stord_api::Meta {
                operation_id: "op-legacy-open".to_string(),
                request_unix_ms: 0,
            }),
            volume_id: volume_id.to_string(),
            new_size_bytes: 8192,
            backend: None,
            expected_old_size_bytes: 0,
            expected_generation: 0,
            owner_id: String::new(),
            volume_kind: String::new(),
            image_type: String::new(),
            attached_vm_id: String::new(),
            attachment_id: String::new(),
            online: false,
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(legacy.status, "OK", "{legacy:?}");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 8192);

    client
        .close_volume(CloseVolumeRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            attachment_handle: open.attachment_handle,
        })
        .await
        .unwrap()
        .into_inner();
}

/// Row 16: Core resize validates provenance/qualification before creating a
/// durable claim or mutating the carrier.
#[tokio::test]
async fn core_resize_volume_refuses_unqualified_requests_without_side_effects() {
    let (dir, _socket, db_path, mut client) = setup_core_server().await;
    let volume_id = "vol-core-bad";
    let path = dir.path().join(format!("{volume_id}.img"));
    std::fs::write(&path, vec![0u8; 4096]).unwrap();
    const MAX_PLUS_ONE: u64 = chv_hypervisor_api::resources::MAX_VOLUME_BYTES as u64 + 1;
    let mut cases: Vec<(&str, ResizeVolumeRequest)> = Vec::new();
    let base = || core_resize_request("op-bad", volume_id, 4096, 8192);
    let mut push = |label: &'static str, mutate: fn(&mut ResizeVolumeRequest)| {
        let mut request = base();
        mutate(&mut request);
        cases.push((label, request));
    };
    push("unsafe id", |r| r.volume_id = "../bad".into());
    push("empty operation id", |r| {
        r.meta.as_mut().unwrap().operation_id = String::new()
    });
    push("zero generation", |r| r.expected_generation = 0);
    push("bad owner", |r| r.owner_id = "../owner".into());
    push("unsafe attached vm", |r| r.attached_vm_id = "../vm".into());
    push("non-data kind", |r| r.volume_kind = "root".into());
    push("non-local class", |r| {
        r.backend.as_mut().unwrap().backend_class = "lvm".into()
    });
    push("non-canonical locator", |r| {
        r.backend.as_mut().unwrap().locator = "other.img".into()
    });
    push("nfs option", |r| {
        r.backend
            .as_mut()
            .unwrap()
            .options
            .insert("nfs_mount_path".into(), "/mnt/x".into());
    });
    push("unknown option", |r| {
        r.backend
            .as_mut()
            .unwrap()
            .options
            .insert("unexpected".into(), "1".into());
    });
    push("declared qcow2", |r| {
        r.image_type = "qcow2".into();
        r.backend
            .as_mut()
            .unwrap()
            .options
            .insert("image_type".into(), "qcow2".into());
    });
    push("zero old", |r| r.expected_old_size_bytes = 0);
    push("shrink", |r| r.new_size_bytes = 2048);
    push("equal", |r| r.new_size_bytes = 4096);
    push("oversized", |r| r.new_size_bytes = MAX_PLUS_ONE);

    for (label, request) in cases {
        let resp = client.resize_volume(request).await.unwrap().into_inner();
        assert_eq!(resp.status, "error", "{label} must be refused: {resp:?}");
        let expected_code = if label == "non-local class" {
            "BACKEND_UNAVAILABLE"
        } else {
            "INVALID_ARGUMENT"
        };
        assert_eq!(
            resp.error_code, expected_code,
            "{label} error code: {resp:?}"
        );
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            4096,
            "{label} must not mutate"
        );
    }

    let missing = client
        .resize_volume(core_resize_request("op-missing", "vol-missing", 4096, 8192))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(missing.status, "error");
    assert_eq!(missing.error_code, "NOT_FOUND");

    let store = SessionStore::new(&db_path).unwrap();
    assert!(
        store
            .probe_volume_mutation(
                "op-bad",
                volume_id,
                chv_stord_core::store::VOLUME_MUTATION_RESIZE,
                &core_resize_parameter_digest(
                    volume_id,
                    base().backend.as_ref().unwrap(),
                    4096,
                    8192
                ),
            )
            .await
            .unwrap()
            .is_none(),
        "refused requests must not leave a durable claim"
    );
}

/// Row 16: pending crash recovery commits only on the exact new size with no
/// in-flight `.part` sibling; the unchanged old size and a stray part sibling
/// fail closed.
#[tokio::test]
async fn core_resize_volume_pending_recovery_requires_exact_new_size() {
    let (dir, _socket, db_path, mut client) = setup_core_server().await;
    let volume_id = "vol-core-pending";
    let path = dir.path().join(format!("{volume_id}.img"));
    std::fs::write(&path, vec![0u8; 4096]).unwrap();
    let store = SessionStore::new(&db_path).unwrap();

    let request = core_resize_request("op-pending", volume_id, 4096, 8192);
    let digest =
        core_resize_parameter_digest(volume_id, request.backend.as_ref().unwrap(), 4096, 8192);
    store
        .begin_volume_mutation(
            "op-pending",
            volume_id,
            chv_stord_core::store::VOLUME_MUTATION_RESIZE,
            &digest,
            8192,
        )
        .await
        .unwrap();

    // Unchanged old size is ambiguous: fail closed, do not mutate again.
    let ambiguous = client
        .resize_volume(request.clone())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ambiguous.status, "error");
    assert_eq!(ambiguous.error_code, "CONFLICT");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 4096);

    // Exact new size plus a stray in-flight part still fails closed.
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(8192)
        .unwrap();
    let part = dir.path().join(".vol-core-pending.img.1234.part");
    std::fs::write(&part, b"part").unwrap();
    let with_part = client
        .resize_volume(request.clone())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(with_part.status, "error");
    assert_eq!(with_part.error_code, "CONFLICT");
    std::fs::remove_file(&part).unwrap();

    // Exact new size and no part proves the side effect: commit and return OK.
    let recovered = client.resize_volume(request).await.unwrap().into_inner();
    assert_eq!(recovered.status, "OK", "{recovered:?}");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 8192);
    let claim = store
        .probe_volume_mutation(
            "op-pending",
            volume_id,
            chv_stord_core::store::VOLUME_MUTATION_RESIZE,
            &digest,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        claim.state,
        chv_stord_core::store::VolumeMutationBegin::Committed
    );
}

/// Row 16: a reported backend resize failure aborts the pending claim so a
/// replay cannot observe a later unrelated file size and report false success.
#[tokio::test]
async fn core_resize_volume_backend_failure_aborts_pending_claim() {
    let (dir, _socket, db_path, mut client) = setup_core_server().await;
    let volume_id = "vol-core-fail";
    let path = dir.path().join(format!("{volume_id}.img"));
    let mut qcow = vec![0u8; 4096];
    qcow[..4].copy_from_slice(b"QFI\xfb");
    std::fs::write(&path, qcow).unwrap();
    let request = core_resize_request("op-core-fail", volume_id, 4096, 8192);
    let digest =
        core_resize_parameter_digest(volume_id, request.backend.as_ref().unwrap(), 4096, 8192);

    let failed = client
        .resize_volume(request.clone())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(failed.status, "error");
    assert_eq!(failed.error_code, "INVALID_ARGUMENT");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 4096);
    let store = SessionStore::new(&db_path).unwrap();
    assert!(
        store
            .probe_volume_mutation(
                "op-core-fail",
                volume_id,
                chv_stord_core::store::VOLUME_MUTATION_RESIZE,
                &digest,
            )
            .await
            .unwrap()
            .is_none(),
        "reported backend failure must abort the pending claim"
    );

    // After the operator restores a genuine raw carrier, the same operation
    // can be retried fresh instead of being promoted from ambiguous pending
    // state.
    std::fs::write(&path, vec![0u8; 4096]).unwrap();
    let retried = client.resize_volume(request).await.unwrap().into_inner();
    assert_eq!(retried.status, "OK", "{retried:?}");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 8192);
}

/// Row 16: the durable parameter digest binds operation + volume + locator +
/// old/new size + canonical options, so a replay with different options or a
/// different volume conflicts even after the first claim committed.
#[tokio::test]
async fn core_resize_volume_digest_binds_options_volume_and_operation() {
    let (dir, _socket, db_path, mut client) = setup_core_server().await;
    let volume_id = "vol-core-digest";
    let other_volume_id = "vol-core-digest-other";
    let path = dir.path().join(format!("{volume_id}.img"));
    let other_path = dir.path().join(format!("{other_volume_id}.img"));
    std::fs::write(&path, vec![0u8; 4096]).unwrap();
    std::fs::write(&other_path, vec![0u8; 4096]).unwrap();

    let first = client
        .resize_volume(core_resize_request("op-digest", volume_id, 4096, 8192))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(first.status, "OK", "{first:?}");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 8192);

    let mut changed_options = core_resize_request("op-digest", volume_id, 4096, 8192);
    changed_options
        .backend
        .as_mut()
        .unwrap()
        .options
        .insert("migratable".to_string(), "false".to_string());
    let option_conflict = client
        .resize_volume(changed_options)
        .await
        .unwrap()
        .into_inner();
    assert_eq!(option_conflict.status, "error");
    assert_eq!(option_conflict.error_code, "CONFLICT");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 8192);

    let volume_conflict = client
        .resize_volume(core_resize_request(
            "op-digest",
            other_volume_id,
            4096,
            8192,
        ))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(volume_conflict.status, "error");
    assert_eq!(volume_conflict.error_code, "CONFLICT");
    assert_eq!(other_path.metadata().unwrap().len(), 4096);

    let store = SessionStore::new(&db_path).unwrap();
    let claim = store
        .probe_volume_mutation(
            "op-digest",
            volume_id,
            chv_stord_core::store::VOLUME_MUTATION_RESIZE,
            &core_resize_parameter_digest(
                volume_id,
                core_resize_request("op-digest", volume_id, 4096, 8192)
                    .backend
                    .as_ref()
                    .unwrap(),
                4096,
                8192,
            ),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        claim.state,
        chv_stord_core::store::VolumeMutationBegin::Committed
    );
}

/// Row 16: concurrent Core resizes on the same volume serialize through the
/// per-volume mutation gate; the loser observes the winner's new size and
/// fails its exact-old-size probe instead of double-resizing.
#[tokio::test]
async fn core_resize_volume_concurrent_operations_serialize_per_volume() {
    let (dir, _socket, db_path, mut client) = setup_core_server().await;
    let volume_id = "vol-core-race";
    let path = dir.path().join(format!("{volume_id}.img"));
    std::fs::write(&path, vec![0u8; 4096]).unwrap();
    let mut first_client = client.clone();
    let mut second_client = client.clone();

    let (first_response, second_response) = tokio::join!(
        first_client.resize_volume(core_resize_request("op-race-a", volume_id, 4096, 8192)),
        second_client.resize_volume(core_resize_request("op-race-b", volume_id, 4096, 12288)),
    );
    let first_response = first_response.unwrap().into_inner();
    let second_response = second_response.unwrap().into_inner();
    let winners = [
        (&first_response, "op-race-a", 8192u64),
        (&second_response, "op-race-b", 12288u64),
    ];
    let successful: Vec<_> = winners
        .iter()
        .filter(|(response, _, _)| response.status == "OK")
        .collect();
    let refused: Vec<_> = winners
        .iter()
        .filter(|(response, _, _)| response.status == "error")
        .collect();
    assert_eq!(
        successful.len(),
        1,
        "exactly one concurrent resize must win: first={first_response:?} second={second_response:?}"
    );
    assert_eq!(
        refused.len(),
        1,
        "the loser must be refused: first={first_response:?} second={second_response:?}"
    );
    assert_eq!(
        refused[0].0.error_code, "CONFLICT",
        "loser must fail its exact-old-size probe: {:?}",
        refused[0].0
    );
    let (_, winner_op, winner_size) = successful[0];
    assert_eq!(std::fs::metadata(&path).unwrap().len(), *winner_size);
    let sessions = client
        .list_volume_sessions(ListVolumeSessionsRequest {})
        .await
        .unwrap()
        .into_inner();
    assert!(sessions.sessions.is_empty());

    let store = SessionStore::new(&db_path).unwrap();
    let winner_request = core_resize_request(winner_op, volume_id, 4096, *winner_size);
    let winner_claim = store
        .probe_volume_mutation(
            winner_op,
            volume_id,
            chv_stord_core::store::VOLUME_MUTATION_RESIZE,
            &core_resize_parameter_digest(
                volume_id,
                winner_request.backend.as_ref().unwrap(),
                4096,
                *winner_size,
            ),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        winner_claim.state,
        chv_stord_core::store::VolumeMutationBegin::Committed
    );
    let loser_op = if *winner_op == "op-race-a" {
        "op-race-b"
    } else {
        "op-race-a"
    };
    assert!(
        store
            .probe_volume_mutation(
                loser_op,
                volume_id,
                chv_stord_core::store::VOLUME_MUTATION_RESIZE,
                &core_resize_parameter_digest(
                    volume_id,
                    core_resize_request(loser_op, volume_id, 4096, 8192)
                        .backend
                        .as_ref()
                        .unwrap(),
                    4096,
                    8192,
                ),
            )
            .await
            .unwrap()
            .is_none(),
        "the loser must not leave a durable claim"
    );
}

/// Row 16: a fresh request refuses an in-flight `.part` sibling, and pending
/// recovery keeps failing closed while any session is open even when the
/// carrier already has the exact new size.
#[tokio::test]
async fn core_resize_volume_part_and_pending_open_session_fail_closed() {
    let (dir, _socket, db_path, mut client) = setup_core_server().await;
    let volume_id = "vol-core-part-session";
    let path = dir.path().join(format!("{volume_id}.img"));
    std::fs::write(&path, vec![0u8; 4096]).unwrap();
    let store = SessionStore::new(&db_path).unwrap();

    let part = dir.path().join(format!(".{volume_id}.img.99.part"));
    std::fs::write(&part, b"in-flight").unwrap();
    let request = core_resize_request("op-part", volume_id, 4096, 8192);
    let refused_part = client
        .resize_volume(request.clone())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(refused_part.status, "error");
    assert_eq!(refused_part.error_code, "CONFLICT");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 4096);
    let digest =
        core_resize_parameter_digest(volume_id, request.backend.as_ref().unwrap(), 4096, 8192);
    assert!(
        store
            .probe_volume_mutation(
                "op-part",
                volume_id,
                chv_stord_core::store::VOLUME_MUTATION_RESIZE,
                &digest,
            )
            .await
            .unwrap()
            .is_none(),
        "a part-in-flight refusal must not leave a claim"
    );
    std::fs::remove_file(&part).unwrap();

    let pending_request = core_resize_request("op-pending-session", volume_id, 4096, 8192);
    let pending_digest = core_resize_parameter_digest(
        volume_id,
        pending_request.backend.as_ref().unwrap(),
        4096,
        8192,
    );
    store
        .begin_volume_mutation(
            "op-pending-session",
            volume_id,
            chv_stord_core::store::VOLUME_MUTATION_RESIZE,
            &pending_digest,
            8192,
        )
        .await
        .unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(8192)
        .unwrap();
    let open = client
        .open_volume(OpenVolumeRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            backend: Some(BackendLocator {
                backend_class: "local".to_string(),
                locator: format!("{volume_id}.img"),
                options: Default::default(),
            }),
            policy: None,
            lease: None,
            standby: false,
            attachment_id: String::new(),
        })
        .await
        .unwrap()
        .into_inner();
    let blocked = client
        .resize_volume(pending_request.clone())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(blocked.status, "error");
    assert_eq!(blocked.error_code, "VOLUME_IN_USE");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 8192);
    let still_pending = store
        .probe_volume_mutation(
            "op-pending-session",
            volume_id,
            chv_stord_core::store::VOLUME_MUTATION_RESIZE,
            &pending_digest,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        still_pending.state,
        chv_stord_core::store::VolumeMutationBegin::Pending,
        "open session must not commit pending recovery"
    );

    client
        .close_volume(CloseVolumeRequest {
            meta: None,
            volume_id: volume_id.to_string(),
            attachment_handle: open.attachment_handle,
        })
        .await
        .unwrap()
        .into_inner();
    let recovered = client
        .resize_volume(pending_request)
        .await
        .unwrap()
        .into_inner();
    assert_eq!(recovered.status, "OK", "{recovered:?}");
    let committed = store
        .probe_volume_mutation(
            "op-pending-session",
            volume_id,
            chv_stord_core::store::VOLUME_MUTATION_RESIZE,
            &pending_digest,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        committed.state,
        chv_stord_core::store::VolumeMutationBegin::Committed
    );
}

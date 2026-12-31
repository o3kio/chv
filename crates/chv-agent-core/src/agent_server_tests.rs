use super::*;
use chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter;
use std::sync::Arc;

fn test_server() -> AgentServer {
    test_server_with_runtime_dir(std::path::PathBuf::from("/var/lib/chv/agent"))
}

/// Seed a paired VM fragment/generation fixture. #1203: generation entries
/// on fragment-backed axes never exist without the matching fragment.
fn seed_vm_fragment_generation(cache: &mut NodeCache, vm_id: &str, generation: &str) {
    cache.store_fragment(
        "vm",
        vm_id,
        crate::cache::DesiredStateFragment {
            id: vm_id.to_string(),
            kind: "vm".to_string(),
            generation: generation.to_string(),
            spec_json: Vec::new(),
            policy_json: Vec::new(),
            updated_at: String::new(),
            updated_by: String::new(),
        },
    );
}

struct TestMigrationTlsMaterializer {
    root: std::path::PathBuf,
}

impl TestMigrationTlsMaterializer {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self { root: dir.keep() }
    }
}

#[async_trait::async_trait]
impl chv_agent_runtime_ch::migration_tls::MigrationTlsMaterializer
    for TestMigrationTlsMaterializer
{
    async fn materialize(
        &self,
        vm_id: &str,
        migration_id: &str,
        role: &str,
        _expected_ca_sha256: &str,
    ) -> Result<std::path::PathBuf, ChvError> {
        let dir = self
            .root
            .join("migration-tls")
            .join(vm_id)
            .join(migration_id)
            .join(role);
        std::fs::create_dir_all(&dir).unwrap();
        Ok(dir)
    }

    async fn cleanup(&self, _tls_dir: &std::path::Path, _role: &str) {}
}

/// A server over a retained mock runtime so a test can inspect the
/// `AddDiskParams` the handler built (#985). The temp dir keeps the
/// runtime/stord paths inside the test's lifetime; no stord connection is
/// made by `add_disk`.
pub(super) fn test_server_with_mock_runtime() -> (
    AgentServer,
    Arc<MockCloudHypervisorAdapter>,
    tempfile::TempDir,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let mock = Arc::new(MockCloudHypervisorAdapter::default());
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(mock.clone()),
        dir.path().join("stord.sock"),
        dir.path().join("nwd.sock"),
        None,
        dir.path().to_path_buf(),
    );
    (server, mock, dir)
}

fn add_disk_request(image_type: Option<&str>) -> proto::AddDiskRequest {
    proto::AddDiskRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        disk_path: "/var/lib/chv/agent/vol-1.img".to_string(),
        read_only: false,
        disk_id: "vol-1".to_string(),
        image_type: image_type.map(str::to_string),
    }
}

/// ADR-053 O2c: an old/legacy agent path must fail closed on explicit
/// online NIC intent rather than reaching legacy `add_net`, while absent
/// online intent keeps the historical unimplemented legacy behavior.
#[tokio::test]
async fn attach_network_online_refuses_on_legacy_agent_path() {
    let (server, mock, _dir) = test_server_with_mock_runtime();
    let request = proto::AttachNetworkRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        attachment: Some(proto::NetworkAttachmentSpec {
            attachment_id: "nic-online-legacy-refuse".to_string(),
            network_ref: "net-online-legacy-refuse".to_string(),
            mac_address: Some("02:00:00:00:00:11".to_string()),
            addressing: Some(proto::NicAddressingSpec {
                ip_address: "10.60.0.11".to_string(),
                cidr: "10.60.0.0/24".to_string(),
                gateway: "10.60.0.1".to_string(),
            }),
            firewall_policy_json: None,
            l2: None,
        }),
        online: true,
    };
    let response = proto::lifecycle_service_server::LifecycleService::attach_network(
        &server,
        Request::new(request.clone()),
    )
    .await
    .expect("online refusal on the legacy path is an in-band typed refusal");
    let result = response
        .get_ref()
        .result
        .as_ref()
        .expect("typed refusal result");
    assert_eq!(result.status, chv_common::ACK_STATUS_FAILED);
    assert_eq!(result.error_code, chv_errors::ErrorCode::INVALID_ARGUMENT);
    assert!(
        result.human_summary.contains("legacy path"),
        "{}",
        result.human_summary
    );
    assert!(
        mock.add_net_calls.lock().unwrap().is_empty(),
        "legacy online refusal must not call legacy AddNet/live add_net"
    );

    let mut offline = request;
    offline.online = false;
    let error = proto::lifecycle_service_server::LifecycleService::attach_network(
        &server,
        Request::new(offline),
    )
    .await
    .expect_err("absent online intent keeps legacy attach_network unimplemented");
    assert_eq!(error.code(), tonic::Code::Unimplemented);
}

fn legacy_add_net_request(vm_id: &str, net_id: &str, tap_name: &str) -> proto::AddNetRequest {
    proto::AddNetRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: vm_id.to_string(),
        tap_name: tap_name.to_string(),
        mac_address: "02:00:00:00:00:21".to_string(),
        net_id: net_id.to_string(),
    }
}

async fn store_network_fragment(server: &AgentServer, id: &str, spec_json: &str) {
    let mut cache = server.cache.lock().await;
    cache.store_fragment(
        "network",
        id,
        crate::cache::DesiredStateFragment {
            id: id.to_string(),
            kind: "network".to_string(),
            generation: "1".to_string(),
            spec_json: spec_json.as_bytes().to_vec(),
            policy_json: vec![],
            updated_at: String::new(),
            updated_by: String::new(),
        },
    );
}

#[tokio::test]
async fn legacy_add_net_resolves_cached_network_mtu_and_omits_default() {
    let (server, mock, _dir) = test_server_with_mock_runtime();
    store_network_fragment(&server, "net-mtu-1400", r#"{"mtu":1400}"#).await;
    store_network_fragment(&server, "net-mtu-default", r#"{"cidr":"10.0.0.0/24"}"#).await;
    store_network_fragment(&server, "net-mtu-malformed", "not-json").await;

    proto::lifecycle_service_server::LifecycleService::add_net(
        &server,
        Request::new(legacy_add_net_request("vm-1", "net-mtu-1400", "tap-1")),
    )
    .await
    .expect("add_net with a valid cached MTU must succeed");
    {
        let calls = mock.add_net_calls.lock().unwrap();
        assert_eq!(calls.last().unwrap().1.mtu, Some(1400));
    }

    // No MTU in the fragment / malformed / missing fragment all keep the
    // canonical default omitted (None).
    for (net_id, tap) in [
        ("net-mtu-default", "tap-2"),
        ("net-mtu-malformed", "tap-3"),
        ("net-missing", "tap-4"),
    ] {
        proto::lifecycle_service_server::LifecycleService::add_net(
            &server,
            Request::new(legacy_add_net_request("vm-1", net_id, tap)),
        )
        .await
        .expect("missing/default/malformed fragment must keep the default");
        let calls = mock.add_net_calls.lock().unwrap();
        assert_eq!(
            calls.last().unwrap().1.mtu,
            None,
            "{net_id} must omit the default MTU"
        );
    }
}

#[tokio::test]
async fn legacy_add_net_refuses_out_of_range_cached_mtu_before_runtime() {
    let (server, mock, _dir) = test_server_with_mock_runtime();
    store_network_fragment(&server, "net-mtu-bad", r#"{"mtu":9001}"#).await;

    let error = proto::lifecycle_service_server::LifecycleService::add_net(
        &server,
        Request::new(legacy_add_net_request(
            "vm-bad-mtu",
            "net-mtu-bad",
            "tap-bad",
        )),
    )
    .await
    .expect_err("out-of-range cached MTU must fail closed");
    assert_eq!(error.code(), tonic::Code::InvalidArgument, "{error}");
    assert!(error.message().contains("9001"), "{error}");
    assert!(
        mock.add_net_calls.lock().unwrap().is_empty(),
        "invalid cached MTU must not reach the runtime"
    );
}

#[tokio::test]
async fn legacy_add_net_refuses_truncated_or_non_integer_mtu_before_runtime() {
    let (server, mock, _dir) = test_server_with_mock_runtime();
    for (index, raw_mtu) in ["4294968696", "\"1400\""].into_iter().enumerate() {
        let net_id = format!("net-mtu-malformed-{index}");
        store_network_fragment(&server, &net_id, &format!(r#"{{"mtu":{raw_mtu}}}"#)).await;
        let error = proto::lifecycle_service_server::LifecycleService::add_net(
            &server,
            Request::new(legacy_add_net_request(
                "vm-bad-mtu",
                &net_id,
                &format!("tap-bad-{index}"),
            )),
        )
        .await
        .expect_err("malformed cached MTU must fail closed");
        assert_eq!(error.code(), tonic::Code::InvalidArgument, "{error}");
        assert!(error.message().contains("network.mtu"), "{error}");
        assert!(
            mock.add_net_calls.lock().unwrap().is_empty(),
            "malformed cached MTU must not reach the runtime"
        );
    }
}

/// #985: the declared `image_type` reaches `AddDiskParams`, so a
/// hot-added qcow2 disk is not re-inferred from its `.img` extension.
#[tokio::test]
async fn add_disk_carries_a_declared_qcow2_image_type() {
    let (server, mock, _dir) = test_server_with_mock_runtime();
    let response = proto::lifecycle_service_server::LifecycleService::add_disk(
        &server,
        Request::new(add_disk_request(Some("qcow2"))),
    )
    .await
    .expect("add_disk must accept the declared type");
    assert_eq!(
        response
            .get_ref()
            .result
            .as_ref()
            .map(|r| r.status.as_str()),
        Some("ok")
    );
    let params = mock.added_disk_params.lock().unwrap();
    assert_eq!(
        params.last().and_then(|p| p.image_type.as_deref()),
        Some("qcow2"),
        "the declared type must survive into AddDiskParams: {params:?}"
    );
    assert_eq!(
        params.last().and_then(|p| p.serial.as_deref()),
        Some(
            chv_hypervisor_api::virtio_blk_serial_for_volume_id("vol-1")
                .unwrap()
                .as_str()
        ),
        "the durable disk_id must derive the same deterministic serial as create: {params:?}"
    );
}

/// #985: an absent declaration keeps `None` so Cloud Hypervisor keeps
/// autodetecting (old CP/old agent shape).
#[tokio::test]
async fn add_disk_absent_image_type_keeps_autodetect() {
    let (server, mock, _dir) = test_server_with_mock_runtime();
    proto::lifecycle_service_server::LifecycleService::add_disk(
        &server,
        Request::new(add_disk_request(None)),
    )
    .await
    .expect("add_disk must accept the old shape");
    let params = mock.added_disk_params.lock().unwrap();
    assert_eq!(params.last().and_then(|p| p.image_type.as_deref()), None);
    assert_eq!(
        params.last().and_then(|p| p.serial.as_deref()),
        Some(
            chv_hypervisor_api::virtio_blk_serial_for_volume_id("vol-1")
                .unwrap()
                .as_str()
        ),
        "the legacy disk_id fallback derives a serial even without image_type"
    );
}

/// #985: an unknown declaration is a typed invalid-argument refusal and
/// never reaches the runtime.
#[tokio::test]
async fn add_disk_refuses_an_unknown_image_type() {
    let (server, mock, _dir) = test_server_with_mock_runtime();
    let error = proto::lifecycle_service_server::LifecycleService::add_disk(
        &server,
        Request::new(add_disk_request(Some("vmdk"))),
    )
    .await
    .expect_err("an unknown declared type must be refused");
    assert_eq!(error.code(), tonic::Code::InvalidArgument);
    assert!(error.message().contains("vmdk"), "{}", error.message());
    assert!(
        mock.added_disk_params.lock().unwrap().is_empty(),
        "a refused declaration must not hot-add a disk"
    );
}

/// #1251: the legacy AddDisk contract has no separate volume-id field, so
/// its `disk_id` is the durable fallback. Empty or unsafe ids are refused
/// before any runtime side effect rather than ambiguously truncated.
#[tokio::test]
async fn add_disk_refuses_empty_and_unsafe_disk_ids() {
    for bad in ["", "vol/1", "../vol-1", "vol 1", "vol-é"] {
        let (server, mock, _dir) = test_server_with_mock_runtime();
        let mut request = add_disk_request(None);
        request.disk_id = bad.to_string();
        let error = proto::lifecycle_service_server::LifecycleService::add_disk(
            &server,
            Request::new(request),
        )
        .await
        .expect_err("empty/unsafe disk_id must be refused");
        assert_eq!(
            error.code(),
            tonic::Code::InvalidArgument,
            "bad disk_id {bad:?}: {error}"
        );
        assert!(
            mock.added_disk_params.lock().unwrap().is_empty(),
            "refused disk_id {bad:?} must not reach the runtime"
        );
    }
}

/// Same cache/runtime as [`test_server`], but with a caller-owned runtime
/// root so a test can plant artifacts/dirs for the #1005 preflight and
/// delete evidence checks.
fn test_server_with_runtime_dir(runtime_dir: std::path::PathBuf) -> AgentServer {
    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
        std::path::PathBuf::from("/run/chv/stord/api.sock"),
        std::path::PathBuf::from("/run/chv/nwd/api.sock"),
        None,
        runtime_dir,
    )
}

/// `cancel_migration` returns false when the op_id is unknown — proves
/// the public API doesn't accidentally swallow operator errors.
#[tokio::test]
async fn cancel_migration_returns_false_for_unknown_op_id() {
    let server = test_server();
    assert!(!server.cancel_migration("op-does-not-exist"));
    assert_eq!(server.migration_tasks.len(), 0);
}

/// `shutdown_migrations` is a no-op on an empty registry — proves the
/// graceful-shutdown entry point is safe to call unconditionally.
#[tokio::test]
async fn shutdown_migrations_on_empty_registry_is_noop() {
    let server = test_server();
    server.shutdown_migrations();
    assert_eq!(server.migration_tasks.len(), 0);
}

/// #876 review: legacy telemetry reads the `VmRuntime` record while the
/// drift check reads the cache. Under out-of-order completion (gen 9
/// then 8) both must stay at 9, or the CP would accept an older
/// generation from one of them.
#[tokio::test]
async fn applied_generation_does_not_regress_runtime_or_cache() {
    let server = test_server();
    server
        .vm_runtime
        .record_adopted("vm-a", "9".to_string(), 1, 1024, "Running")
        .await;
    {
        let mut cache = server.cache.lock().await;
        seed_vm_fragment_generation(&mut cache, "vm-a", "9");
    }

    server.record_applied_vm_generation("vm-a", "9").await;
    server.record_applied_vm_generation("vm-a", "8").await;

    assert_eq!(
        server
            .cache
            .lock()
            .await
            .get_generation("vm", "vm-a")
            .cloned(),
        Some("9".to_string()),
        "the cache must keep the newer generation"
    );
    assert_eq!(
        server
            .vm_runtime
            .get("vm-a")
            .await
            .unwrap()
            .observed_generation,
        "9",
        "the runtime record telemetry reads must agree with the cache"
    );
}

pub(super) fn test_meta(desired_state_version: &str) -> proto::RequestMeta {
    proto::RequestMeta {
        operation_id: "op-1".to_string(),
        requested_by: "cp".to_string(),
        target_node_id: "node-1".to_string(),
        desired_state_version: desired_state_version.to_string(),
        request_unix_ms: 0,
    }
}

// ---------------------------------------------------------------------
// #662: control-plane → agent authentication over the Unix socket.
// ---------------------------------------------------------------------

const TEST_AGENT_TOKEN: &str = "agent-token-0123456789abcdef0123456789";

async fn spawn_agent_with_auth(auth: AgentAuth) -> (tempfile::TempDir, std::path::PathBuf) {
    let (dir, socket, _server) = spawn_agent_with_auth_and_server(auth).await;
    (dir, socket)
}

/// Same as [`spawn_agent_with_auth`], but also returns a handle to the
/// served `AgentServer` so a test can seed the migration task registry.
async fn spawn_agent_with_auth_and_server(
    auth: AgentAuth,
) -> (tempfile::TempDir, std::path::PathBuf, AgentServer) {
    spawn_agent_with_auth_and_server_in_mode(auth, AgentAuthorityMode::default()).await
}

async fn spawn_agent_with_auth_and_server_in_mode(
    auth: AgentAuth,
    mode: AgentAuthorityMode,
) -> (tempfile::TempDir, std::path::PathBuf, AgentServer) {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("agent.sock");
    let server = test_server()
        .with_authority_mode(mode)
        .with_agent_auth(auth);
    let serving = server.clone();
    let server_socket = socket.clone();
    tokio::spawn(async move {
        let _ = serving.serve(&server_socket).await;
    });
    for _ in 0..100 {
        if socket.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(socket.exists(), "agent socket was not bound");
    (dir, socket, server)
}

async fn connect_migration_control(
    socket: &std::path::Path,
) -> proto::migration_control_service_client::MigrationControlServiceClient<tonic::transport::Channel>
{
    let path = socket.to_path_buf();
    let channel = tonic::transport::Endpoint::try_from("http://[::]:50051")
        .expect("endpoint")
        .connect_with_connector(tower::service_fn(move |_| {
            let path = path.clone();
            async move {
                tokio::net::UnixStream::connect(path)
                    .await
                    .map(hyper_util::rt::TokioIo::new)
            }
        }))
        .await
        .expect("connect to agent");
    proto::migration_control_service_client::MigrationControlServiceClient::new(channel)
}

fn cancel_request(op_id: &str, node_id: &str) -> proto::CancelMigrationRequest {
    proto::CancelMigrationRequest {
        meta: Some(test_meta("1")),
        node_id: node_id.to_string(),
        operation_id: op_id.to_string(),
        migration_id: format!("mig-{op_id}"),
        ..Default::default()
    }
}

/// The served cancel RPC aborts a tracked task and reports `not_tracked`
/// (still success) once the registry entry is gone.
#[tokio::test]
async fn migration_control_service_cancels_tracked_task_over_uds() {
    let (_dir, socket, server) = spawn_agent_with_auth_and_server_in_mode(
        AgentAuth::new(
            TEST_AGENT_TOKEN,
            false,
            vec![nix::unistd::geteuid().as_raw()],
        ),
        AgentAuthorityMode::Legacy,
    )
    .await;

    // Keep the test fast while still exercising the cooperative-grace
    // path; the production value is 2 s.
    server
        .migration_tasks
        .set_cancel_grace(Duration::from_millis(50));

    let cancel_token = CancellationToken::new();
    let task = tokio::spawn(std::future::pending::<()>());
    server.migration_tasks.insert(
        "op-live".to_string(),
        task.abort_handle(),
        cancel_token.clone(),
    );

    // Model the production completion reaper: the registry entry is
    // removed only after the future resolves. `CancelMigration` waits for
    // that, so `cancelled=true` means the task actually exited.
    let registry = server.migration_tasks.clone();
    let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let result = task.await;
        registry.remove("op-live");
        let _ = finished_tx.send(result);
    });

    let mut client = connect_migration_control(&socket).await;
    let response = client
        .cancel_migration(with_token(
            cancel_request("op-live", "node-1"),
            TEST_AGENT_TOKEN,
        ))
        .await
        .expect("cancel should be served")
        .into_inner();
    assert!(response.cancelled);
    assert_eq!(response.outcome, "cancelled");
    assert!(cancel_token.is_cancelled());
    assert!(finished_rx
        .await
        .expect("completion reaper")
        .expect_err("tracked task must be aborted")
        .is_cancelled());

    // A retry must be a benign `not_tracked`, not an error (the agent
    // restart case: the task is already gone).
    let response = client
        .cancel_migration(with_token(
            cancel_request("op-live", "node-1"),
            TEST_AGENT_TOKEN,
        ))
        .await
        .expect("unknown op is idempotent success")
        .into_inner();
    assert!(!response.cancelled);
    assert_eq!(response.outcome, "not_tracked");
}

/// A cancel that cannot stop the task must not be reported as confirmed:
/// the control plane keeps the durable cancel queued and retries rather
/// than auto-resuming a source VM under a live sender.
#[tokio::test]
async fn migration_control_returns_unavailable_when_task_keeps_running() {
    let server = test_server().with_authority_mode(AgentAuthorityMode::Legacy);
    // Prevent the delayed hard abort so the task is still tracked when
    // the confirmation deadline expires.
    server
        .migration_tasks
        .set_cancel_grace(Duration::from_secs(60));
    let task = tokio::spawn(std::future::pending::<()>());
    server.migration_tasks.insert(
        "op-wedged".to_string(),
        task.abort_handle(),
        CancellationToken::new(),
    );

    let err = proto::migration_control_service_server::MigrationControlService::cancel_migration(
        &server,
        Request::new(cancel_request("op-wedged", "node-1")),
    )
    .await
    .expect_err("an unresponsive task must not be reported as cancelled");
    assert_eq!(err.code(), tonic::Code::Unavailable);
    assert!(
        server.migration_tasks.contains("op-wedged"),
        "the task must still be tracked; the retry queue owns it"
    );

    task.abort();
    let _ = task.await;
    server.migration_tasks.remove("op-wedged");
}

/// A cancel during an in-flight Cloud Hypervisor transfer must not be
/// confirmed: dropping the future does not stop the transfer, and the
/// control plane would resume the source VM while the destination still
/// receives memory. It must stay tracked and report `Unavailable`.
#[tokio::test]
async fn migration_control_refuses_cancel_during_vmm_transfer() {
    let server = test_server().with_authority_mode(AgentAuthorityMode::Legacy);
    server
        .migration_tasks
        .set_cancel_grace(Duration::from_secs(60));
    let transfer = Arc::new(TransferWindow::default());
    assert!(transfer.try_begin());
    let task = tokio::spawn(std::future::pending::<()>());
    server.migration_tasks.insert_with_transfer_window(
        "op-transfer".to_string(),
        task.abort_handle(),
        CancellationToken::new(),
        transfer.clone(),
        Instant::now(),
    );

    let err = proto::migration_control_service_server::MigrationControlService::cancel_migration(
        &server,
        Request::new(cancel_request("op-transfer", "node-1")),
    )
    .await
    .expect_err("a transfer must not be reported as cancelled");
    assert_eq!(err.code(), tonic::Code::Unavailable);
    assert!(
        server.migration_tasks.contains("op-transfer"),
        "the task must stay tracked while the VMM transfer runs"
    );

    task.abort();
    let _ = task.await;
    server.migration_tasks.remove("op-transfer");
}

/// A cancel naming another node, or missing the operation id, is refused
/// before it can touch this agent's registry.
#[tokio::test]
async fn migration_control_rejects_misrouted_cancel() {
    let server = test_server().with_authority_mode(AgentAuthorityMode::Legacy);

    let err = proto::migration_control_service_server::MigrationControlService::cancel_migration(
        &server,
        Request::new(cancel_request("op-live", "node-2")),
    )
    .await
    .expect_err("cancel for another node must be rejected");
    assert_eq!(err.code(), tonic::Code::PermissionDenied);
    assert!(
        err.message().contains("does not match this agent"),
        "the refusal must use the stable node-binding wording: {}",
        err.message()
    );
    assert!(
        !err.message().contains("node-2") && !err.message().contains("node-1"),
        "the refusal must not echo node ids: {}",
        err.message()
    );

    let err = proto::migration_control_service_server::MigrationControlService::cancel_migration(
        &server,
        Request::new(cancel_request("   ", "node-1")),
    )
    .await
    .expect_err("empty operation id must be rejected");
    assert_eq!(err.code(), tonic::Code::InvalidArgument);
}

/// Core-managed mode with no attached Core authority must fail closed as
/// the compatibility-matrix `FEATURE_UNAVAILABLE` capability refusal —
/// never silently downgrade to the legacy task registry.
#[tokio::test]
async fn migration_control_core_managed_without_authority_fails_closed() {
    let server = test_server();

    let err = proto::migration_control_service_server::MigrationControlService::cancel_migration(
        &server,
        Request::new(cancel_request("op-live", "node-1")),
    )
    .await
    .expect_err("core-managed cancel without authority must be refused");
    assert_eq!(err.code(), tonic::Code::Unimplemented);
    assert!(err.message().contains("FEATURE_UNAVAILABLE"));
    assert_eq!(
        err.metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .and_then(|value| value.to_str().ok()),
        Some("FEATURE_UNAVAILABLE")
    );
}

/// The new service is registered behind the same auth interceptor as the
/// existing services; a missing token must never reach the handler.
#[tokio::test]
async fn migration_control_rejects_missing_token_over_uds() {
    let (_dir, socket) = spawn_agent_with_auth(AgentAuth::new(
        TEST_AGENT_TOKEN,
        false,
        vec![nix::unistd::geteuid().as_raw()],
    ))
    .await;
    let mut client = connect_migration_control(&socket).await;
    let status = client
        .cancel_migration(cancel_request("op-live", "node-1"))
        .await
        .expect_err("missing token must be rejected");
    assert_eq!(status.code(), tonic::Code::Unauthenticated);
}

async fn connect_reconcile(
    socket: &std::path::Path,
) -> proto::reconcile_service_client::ReconcileServiceClient<tonic::transport::Channel> {
    let path = socket.to_path_buf();
    let channel = tonic::transport::Endpoint::try_from("http://[::]:50051")
        .expect("endpoint")
        .connect_with_connector(tower::service_fn(move |_| {
            let path = path.clone();
            async move {
                tokio::net::UnixStream::connect(path)
                    .await
                    .map(hyper_util::rt::TokioIo::new)
            }
        }))
        .await
        .expect("connect to agent");
    proto::reconcile_service_client::ReconcileServiceClient::new(channel)
}

fn node_desired_state_request() -> proto::ApplyNodeDesiredStateRequest {
    proto::ApplyNodeDesiredStateRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        fragment: None,
    }
}

fn with_token<T>(req: T, token: &str) -> Request<T> {
    let mut request = Request::new(req);
    request.metadata_mut().insert(
        chv_common::NODE_AUTH_METADATA_KEY,
        tonic::metadata::MetadataValue::try_from(token).expect("metadata value"),
    );
    request
}

#[tokio::test]
async fn agent_rejects_missing_token_over_uds() {
    let (_dir, socket) = spawn_agent_with_auth(AgentAuth::new(
        TEST_AGENT_TOKEN,
        false,
        vec![nix::unistd::geteuid().as_raw()],
    ))
    .await;
    let mut client = connect_reconcile(&socket).await;
    let status = client
        .apply_node_desired_state(node_desired_state_request())
        .await
        .expect_err("missing token must be rejected");
    assert_eq!(status.code(), tonic::Code::Unauthenticated);
    assert!(status.message().contains("missing"));
}

#[tokio::test]
async fn agent_rejects_wrong_token_over_uds() {
    let (_dir, socket) = spawn_agent_with_auth(AgentAuth::new(
        TEST_AGENT_TOKEN,
        false,
        vec![nix::unistd::geteuid().as_raw()],
    ))
    .await;
    let mut client = connect_reconcile(&socket).await;
    let status = client
        .apply_node_desired_state(with_token(
            node_desired_state_request(),
            "wrong-token-0123456789abcdef0123456789",
        ))
        .await
        .expect_err("wrong token must be rejected");
    assert_eq!(status.code(), tonic::Code::Unauthenticated);
}

#[tokio::test]
async fn agent_accepts_authorized_control_plane_token() {
    let (_dir, socket) = spawn_agent_with_auth(AgentAuth::new(
        TEST_AGENT_TOKEN,
        false,
        vec![nix::unistd::geteuid().as_raw()],
    ))
    .await;
    let mut client = connect_reconcile(&socket).await;
    let response = client
        .apply_node_desired_state(with_token(node_desired_state_request(), TEST_AGENT_TOKEN))
        .await
        .expect("authorized token must reach the handler");
    assert_eq!(
        response.into_inner().result.expect("result meta").status,
        "ok"
    );
}

fn test_node_credential(
    node_id: &str,
    credential_id: &str,
    secret: &str,
    epoch: u64,
) -> chv_common::NodeAgentCredential {
    chv_common::NodeAgentCredential {
        credential_id: credential_id.to_string(),
        secret: secret.to_string(),
        node_id: node_id.to_string(),
        audience: chv_common::node_agent_audience(node_id),
        epoch,
    }
}

fn with_node_credential<T>(req: T, credential: &chv_common::NodeAgentCredential) -> Request<T> {
    let mut request = Request::new(req);
    let metadata = request.metadata_mut();
    metadata.insert(
        chv_common::NODE_CREDENTIAL_ID_METADATA_KEY,
        credential
            .credential_id
            .parse()
            .expect("credential id metadata"),
    );
    metadata.insert(
        chv_common::NODE_CREDENTIAL_SECRET_METADATA_KEY,
        credential
            .secret
            .parse()
            .expect("credential secret metadata"),
    );
    metadata.insert(
        chv_common::NODE_CREDENTIAL_NODE_METADATA_KEY,
        credential
            .node_id
            .parse()
            .expect("credential node metadata"),
    );
    metadata.insert(
        chv_common::NODE_CREDENTIAL_AUDIENCE_METADATA_KEY,
        credential
            .audience
            .parse()
            .expect("credential audience metadata"),
    );
    metadata.insert(
        chv_common::NODE_CREDENTIAL_EPOCH_METADATA_KEY,
        credential
            .epoch
            .to_string()
            .parse()
            .expect("credential epoch metadata"),
    );
    request
}

#[test]
fn per_node_credential_is_bound_to_its_node_and_audience() {
    let credential_b = test_node_credential("node-b", "chv-cred-b", "secret-b", 7);
    let mut auth = AgentAuth::with_node_credential(
        TEST_AGENT_TOKEN,
        credential_b.clone(),
        false,
        false,
        Vec::new(),
    );

    // Matching node B credential is accepted.
    tonic::service::Interceptor::call(&mut auth, with_node_credential((), &credential_b))
        .expect("node B credential must authenticate node B");

    // A credential issued to node A (even with a valid shape and secret)
    // is rejected by node B, as are tampered fields and a legacy token.
    let credential_a = test_node_credential("node-a", "chv-cred-a", "secret-a", 1);
    for (label, request) in [
        ("node A credential", with_node_credential((), &credential_a)),
        (
            "wrong secret",
            with_node_credential(
                (),
                &test_node_credential("node-b", "chv-cred-b", "wrong-secret", 7),
            ),
        ),
        (
            "wrong credential id",
            with_node_credential(
                (),
                &test_node_credential("node-b", "chv-cred-other", "secret-b", 7),
            ),
        ),
        (
            "wrong node",
            with_node_credential(
                (),
                &test_node_credential("node-c", "chv-cred-b", "secret-b", 7),
            ),
        ),
        (
            "stale epoch",
            with_node_credential(
                (),
                &test_node_credential("node-b", "chv-cred-b", "secret-b", 6),
            ),
        ),
    ] {
        let err = tonic::service::Interceptor::call(&mut auth, request).expect_err(label);
        assert_eq!(err.code(), tonic::Code::Unauthenticated, "{label}");
    }

    // The legacy shared token is never accepted as a downgrade once a
    // per-node credential is configured, even if allow_legacy_token is set.
    let mut compat = AgentAuth::with_node_credential(
        TEST_AGENT_TOKEN,
        credential_b.clone(),
        true,
        false,
        Vec::new(),
    );
    for label in ["legacy token", "missing credential"] {
        let request = if label == "legacy token" {
            with_token((), TEST_AGENT_TOKEN)
        } else {
            Request::new(())
        };
        let err = tonic::service::Interceptor::call(&mut compat, request).expect_err(label);
        assert_eq!(err.code(), tonic::Code::Unauthenticated, "{label}");
    }

    // A missing field in an otherwise matching credential is incomplete.
    let mut missing = with_node_credential((), &credential_b);
    missing
        .metadata_mut()
        .remove(chv_common::NODE_CREDENTIAL_AUDIENCE_METADATA_KEY);
    let err = tonic::service::Interceptor::call(&mut auth, missing)
        .expect_err("incomplete credential metadata");
    assert_eq!(err.code(), tonic::Code::Unauthenticated);
}

#[test]
fn legacy_shared_token_is_single_host_compatibility_only() {
    let token_request = || with_token((), TEST_AGENT_TOKEN);
    let mut legacy = AgentAuth::new(TEST_AGENT_TOKEN, false, Vec::new());
    tonic::service::Interceptor::call(&mut legacy, token_request())
        .expect("single-host legacy shared token remains compatible");

    // Multi-host/no-legacy deployment with no per-node credential fails closed.
    let mut denied = AgentAuth::deny_all();
    let err = tonic::service::Interceptor::call(&mut denied, token_request())
        .expect_err("legacy token must fail closed when disabled");
    assert_eq!(err.code(), tonic::Code::Unauthenticated);

    // Clearing the per-node credential on a rotation/compat state also
    // fails closed rather than silently reopening the shared token, even
    // in single-host mode where legacy was originally allowed.
    let credential = test_node_credential("node-b", "chv-cred-b", "secret-b", 2);
    for allow_legacy in [false, true] {
        let mut auth = AgentAuth::with_node_credential(
            TEST_AGENT_TOKEN,
            credential.clone(),
            allow_legacy,
            false,
            Vec::new(),
        );
        let err = tonic::service::Interceptor::call(&mut auth, token_request())
            .expect_err("legacy token disabled while per-node credential is configured");
        assert_eq!(err.code(), tonic::Code::Unauthenticated);
        auth.set_node_credential(None).expect("clear credential");
        let err = tonic::service::Interceptor::call(&mut auth, token_request())
            .expect_err("cleared credential must fail closed without downgrading");
        assert_eq!(err.code(), tonic::Code::Unauthenticated);

        // fail_closed also retires the credential itself and never
        // reopens legacy afterwards.
        let mut auth = AgentAuth::with_node_credential(
            TEST_AGENT_TOKEN,
            credential.clone(),
            allow_legacy,
            false,
            Vec::new(),
        );
        auth.fail_closed().expect("fail closed");
        let err =
            tonic::service::Interceptor::call(&mut auth, with_node_credential((), &credential))
                .expect_err("fail_closed must reject the previous per-node credential");
        assert_eq!(err.code(), tonic::Code::Unauthenticated);
        let err = tonic::service::Interceptor::call(&mut auth, token_request())
            .expect_err("fail_closed must reject the legacy token");
        assert_eq!(err.code(), tonic::Code::Unauthenticated);
    }
}

#[test]
fn duplicate_per_node_credential_metadata_headers_are_rejected() {
    let credential = test_node_credential("node-b", "chv-cred-b", "secret-b", 7);
    let mut auth = AgentAuth::with_node_credential(
        TEST_AGENT_TOKEN,
        credential.clone(),
        false,
        false,
        Vec::new(),
    );

    // Duplicate identical header value.
    let mut duplicated = with_node_credential((), &credential);
    let value: tonic::metadata::MetadataValue<tonic::metadata::Ascii> =
        credential.secret.parse().unwrap();
    duplicated.metadata_mut().append(
        chv_common::NODE_CREDENTIAL_SECRET_METADATA_KEY,
        value.clone(),
    );
    let err = tonic::service::Interceptor::call(&mut auth, duplicated)
        .expect_err("duplicate credential header must be rejected");
    assert_eq!(err.code(), tonic::Code::Unauthenticated);

    // Conflicting duplicate header value for the credential id.
    let mut conflicting = with_node_credential((), &credential);
    let other_id: tonic::metadata::MetadataValue<tonic::metadata::Ascii> =
        "chv-cred-other".parse().unwrap();
    conflicting
        .metadata_mut()
        .append(chv_common::NODE_CREDENTIAL_ID_METADATA_KEY, other_id);
    let err = tonic::service::Interceptor::call(&mut auth, conflicting)
        .expect_err("conflicting duplicate credential header must be rejected");
    assert_eq!(err.code(), tonic::Code::Unauthenticated);

    // The unduplicated credential still works.
    tonic::service::Interceptor::call(&mut auth, with_node_credential((), &credential))
        .expect("valid single-valued credential must still authenticate");
}

#[test]
fn legacy_token_metadata_duplicates_and_mixed_credential_headers_are_rejected() {
    let credential = test_node_credential("node-b", "chv-cred-b", "secret-b", 8);
    let token_value: tonic::metadata::MetadataValue<tonic::metadata::Ascii> =
        TEST_AGENT_TOKEN.parse().unwrap();

    // Duplicate identical NODE_AUTH_METADATA_KEY on a legacy-only request.
    let mut legacy = AgentAuth::new(TEST_AGENT_TOKEN, false, Vec::new());
    let mut duplicated = with_token((), TEST_AGENT_TOKEN);
    duplicated
        .metadata_mut()
        .append(chv_common::NODE_AUTH_METADATA_KEY, token_value.clone());
    let err = tonic::service::Interceptor::call(&mut legacy, duplicated)
        .expect_err("duplicate legacy token header must be rejected");
    assert_eq!(err.code(), tonic::Code::Unauthenticated);

    // Conflicting duplicate NODE_AUTH_METADATA_KEY on a legacy-only request.
    let mut conflicting = with_token((), TEST_AGENT_TOKEN);
    conflicting.metadata_mut().append(
        chv_common::NODE_AUTH_METADATA_KEY,
        "wrong-token-0123456789abcdef0123456789".parse().unwrap(),
    );
    let err = tonic::service::Interceptor::call(&mut legacy, conflicting)
        .expect_err("conflicting legacy token header must be rejected");
    assert_eq!(err.code(), tonic::Code::Unauthenticated);

    // Any credential header selects credential authentication; a valid
    // legacy token cannot rescue a credential-only legacy auth config.
    let mut credential_header_with_legacy = with_token((), TEST_AGENT_TOKEN);
    credential_header_with_legacy.metadata_mut().insert(
        chv_common::NODE_CREDENTIAL_SECRET_METADATA_KEY,
        "secret-b".parse().unwrap(),
    );
    let err = tonic::service::Interceptor::call(&mut legacy, credential_header_with_legacy)
        .expect_err("credential header alongside valid legacy token must fail closed");
    assert_eq!(err.code(), tonic::Code::Unauthenticated);
    tonic::service::Interceptor::call(&mut legacy, with_token((), TEST_AGENT_TOKEN))
        .expect("valid single-valued legacy request still authenticates");

    // With a per-node credential configured and legacy compatibility
    // enabled, invalid credential metadata is never rescued by the valid
    // legacy token.
    let mut compat = AgentAuth::with_node_credential(
        TEST_AGENT_TOKEN,
        credential.clone(),
        true,
        false,
        Vec::new(),
    );
    let attach_legacy_token = |request: &mut Request<()>, token: &str| {
        let value: tonic::metadata::MetadataValue<tonic::metadata::Ascii> =
            token.parse().expect("legacy token metadata value");
        request
            .metadata_mut()
            .insert(chv_common::NODE_AUTH_METADATA_KEY, value);
    };
    let invalid_credential = test_node_credential("node-b", "chv-cred-b", "wrong-secret", 8);
    let mut wrong_secret = with_node_credential((), &invalid_credential);
    attach_legacy_token(&mut wrong_secret, TEST_AGENT_TOKEN);
    let mut incomplete = Request::new(());
    incomplete.metadata_mut().insert(
        chv_common::NODE_CREDENTIAL_ID_METADATA_KEY,
        "chv-cred-b".parse().unwrap(),
    );
    attach_legacy_token(&mut incomplete, TEST_AGENT_TOKEN);
    for (label, request) in [
        (
            "wrong credential secret with valid legacy token",
            wrong_secret,
        ),
        ("incomplete credential with valid legacy token", incomplete),
    ] {
        let err = tonic::service::Interceptor::call(&mut compat, request).expect_err(label);
        assert_eq!(err.code(), tonic::Code::Unauthenticated, "{label}");
    }

    // A valid credential alongside the valid legacy token succeeds via
    // credential authentication; an invalid legacy token alongside the
    // valid credential is ignored because the credential path decides.
    let mut both_valid = with_node_credential((), &credential);
    attach_legacy_token(&mut both_valid, TEST_AGENT_TOKEN);
    tonic::service::Interceptor::call(&mut compat, both_valid)
        .expect("valid credential alongside legacy token must authenticate");
    let mut valid_credential_wrong_legacy = with_node_credential((), &credential);
    attach_legacy_token(
        &mut valid_credential_wrong_legacy,
        "wrong-token-0123456789abcdef0123456789",
    );
    tonic::service::Interceptor::call(&mut compat, valid_credential_wrong_legacy)
        .expect("valid credential must authenticate without consulting the legacy token");
}

#[test]
fn rotating_the_per_node_credential_retires_the_previous_one() {
    let old = test_node_credential("node-b", "chv-cred-old", "secret-old", 1);
    let new = test_node_credential("node-b", "chv-cred-new", "secret-new", 2);
    let mut auth =
        AgentAuth::with_node_credential(TEST_AGENT_TOKEN, old.clone(), false, false, Vec::new());
    let shared = auth.clone();
    auth.set_node_credential(Some(new.clone()))
        .expect("rotate credential");

    let err = tonic::service::Interceptor::call(&mut auth, with_node_credential((), &old))
        .expect_err("previous credential must be retired after rotation");
    assert_eq!(err.code(), tonic::Code::Unauthenticated);
    // Every clone shares the state, so the running server switches too.
    let mut shared_clone = shared;
    tonic::service::Interceptor::call(&mut shared_clone, with_node_credential((), &new))
        .expect("new credential must be accepted by running server clones");
}

#[tokio::test]
async fn agent_b_rejects_node_a_credential_and_accepts_its_own_over_uds() {
    let credential_a = test_node_credential("node-a", "chv-cred-a", "secret-a", 1);
    let credential_b = test_node_credential("node-b", "chv-cred-b", "secret-b", 2);
    let (_dir, socket) = spawn_agent_with_auth(AgentAuth::with_node_credential(
        TEST_AGENT_TOKEN,
        credential_b.clone(),
        false,
        false,
        vec![nix::unistd::geteuid().as_raw()],
    ))
    .await;
    let mut client = connect_reconcile(&socket).await;

    let status = client
        .apply_node_desired_state(with_node_credential(
            node_desired_state_request(),
            &credential_a,
        ))
        .await
        .expect_err("node A credential must be rejected by node B");
    assert_eq!(status.code(), tonic::Code::Unauthenticated);

    let response = client
        .apply_node_desired_state(with_node_credential(
            node_desired_state_request(),
            &credential_b,
        ))
        .await
        .expect("node B credential must authenticate node B");
    assert_eq!(
        response.into_inner().result.expect("result meta").status,
        "ok"
    );
}

#[test]
fn agent_auth_deny_all_rejects_every_token() {
    let mut auth = AgentAuth::deny_all();
    let err = tonic::service::Interceptor::call(&mut auth, with_token((), TEST_AGENT_TOKEN))
        .expect_err("deny-all must reject");
    assert_eq!(err.code(), tonic::Code::Unauthenticated);
}

/// Minimal per-thread WARN counter: enough to prove the token-rejection
/// warning is rate-limited without duplicating the full field-capture
/// subscriber used by the console/supervisor tests.
#[derive(Clone, Default)]
struct WarnCounter(Arc<std::sync::atomic::AtomicUsize>);

impl tracing::Subscriber for WarnCounter {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() == tracing::Level::WARN
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        if *event.metadata().level() == tracing::Level::WARN {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

#[test]
fn agent_token_rejections_warn_at_most_once_per_interval() {
    let counter = WarnCounter::default();
    let _guard = tracing::subscriber::set_default(counter.clone());
    let mut auth = AgentAuth::new(TEST_AGENT_TOKEN, false, Vec::new());

    for _ in 0..3 {
        let err = tonic::service::Interceptor::call(&mut auth, Request::new(()))
            .expect_err("missing token must be rejected");
        assert_eq!(err.code(), tonic::Code::Unauthenticated);
    }

    assert_eq!(
        counter.0.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "only the first rejection in the interval may warn"
    );
}

#[test]
fn agent_peer_uid_gate_defaults_to_own_euid() {
    let auth = AgentAuth::new(TEST_AGENT_TOKEN, false, Vec::new());
    let own = nix::unistd::geteuid().as_raw();
    assert!(auth.peer_uid_allowed(own));
    assert!(!auth.peer_uid_allowed(own.wrapping_add(1)));
}

#[test]
fn insecure_agent_auth_bypasses_token_and_peer_checks() {
    let mut auth = AgentAuth::new(TEST_AGENT_TOKEN, true, Vec::new());
    assert!(auth.peer_uid_allowed(12345));
    assert!(tonic::service::Interceptor::call(&mut auth, Request::new(()),).is_ok());
}

/// Issue #663 follow-up (N-2): the control plane's explicit tokenless
/// marker is never honored by an agent whose own development gate is
/// off — even before any volume or stord call is considered.
#[tokio::test]
async fn migrate_vm_refuses_cp_tokenless_marker_without_agent_gate() {
    let server = test_server().with_authority_mode(AgentAuthorityMode::Legacy);
    assert!(
        !server.allow_insecure_migration_dispatch,
        "the test server must model a production agent"
    );

    let req = proto::MigrateVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        source_node_id: "node-1".to_string(),
        destination_node_id: "node-2".to_string(),
        config: Some(proto::MigrationConfig {
            allow_insecure_unauthenticated: true,
            ..Default::default()
        }),
        ..Default::default()
    };
    let err =
        proto::lifecycle_service_server::LifecycleService::migrate_vm(&server, Request::new(req))
            .await
            .expect_err("a production agent must refuse a tokenless CP dispatch");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert!(
        err.message().contains("allow_insecure_migration_dispatch"),
        "the refusal must name the agent gate: {}",
        err.message()
    );
}

/// The destination `migrate_vm` handler must register the spawned task
/// with the exact `TransferWindow` the task uses. A fresh default window
/// would let `CancelMigration` confirm and force-drop a live VMM receive.
#[tokio::test]
async fn migrate_vm_destination_shares_transfer_window_and_retains_sealed_task() {
    let mock = Arc::new(MockCloudHypervisorAdapter::default());
    *mock.migration_timeout.lock().unwrap() = true;
    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(mock),
        std::path::PathBuf::from("/run/chv/stord/api.sock"),
        std::path::PathBuf::from("/run/chv/nwd/api.sock"),
        None,
        std::path::PathBuf::from("/var/lib/chv/agent"),
    )
    .with_authority_mode(AgentAuthorityMode::Legacy)
    .with_migration_advertise_addr(Some(std::net::Ipv4Addr::LOCALHOST))
    .with_migration_tls_materializer(Arc::new(TestMigrationTlsMaterializer::new()));

    let req = proto::MigrateVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        source_node_id: "node-2".to_string(),
        destination_node_id: "node-1".to_string(),
        config: Some(proto::MigrationConfig {
            stream_security: chv_common::migration_tls::MIGRATION_STREAM_SECURITY_TLS_REQUIRED,
            migration_tls_ca_sha256: "a".repeat(64),
            ..Default::default()
        }),
        ..Default::default()
    };
    let ack =
        proto::lifecycle_service_server::LifecycleService::migrate_vm(&server, Request::new(req))
            .await
            .expect("the destination must ACK the migration");

    let result = ack
        .into_inner()
        .result
        .expect("the destination ack must carry result metadata");
    assert!(
        result.receiver_url.starts_with("tcp://127.0.0.1:"),
        "the destination ack must carry its exact advertised bind address, got {:?}",
        result.receiver_url
    );
    assert!(
        !result.receiver_url.contains("0.0.0.0"),
        "the receiver must never advertise a wildcard"
    );

    assert!(
        server.migration_tasks.contains("op-1"),
        "the destination task must be registered before the ACK"
    );

    // The mock receive call returns a timeout, which seals the task's
    // window. The registry entry only observes that state if it shares
    // the same `TransferWindow`; wait for the task to reach it.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while !server.migration_tasks.transfer_in_progress("op-1") {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the registry must observe the task's sealed transfer window"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    // The completion reaper's remove must retain a sealed task, so a
    // later cancel keeps failing closed instead of reporting not_tracked.
    server.migration_tasks.remove("op-1");
    assert!(
        server.migration_tasks.contains("op-1"),
        "a sealed destination task must stay tracked after remove"
    );
    assert!(server.migration_tasks.transfer_in_progress("op-1"));
}

/// E09 §5.7/§5.4 check 9: without `[migration] advertise_address` the
/// destination role must refuse before binding anything. Falling back to
/// `0.0.0.0` (or a guessed interface address) would leak the plaintext
/// memory stream outside the exclusive migration segment.
#[tokio::test]
async fn migrate_vm_destination_without_advertise_address_fails_closed() {
    let mock = Arc::new(MockCloudHypervisorAdapter::default());
    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(mock),
        std::path::PathBuf::from("/run/chv/stord/api.sock"),
        std::path::PathBuf::from("/run/chv/nwd/api.sock"),
        None,
        std::path::PathBuf::from("/var/lib/chv/agent"),
    )
    .with_authority_mode(AgentAuthorityMode::Legacy);
    assert!(
        server.migration_advertise_addr.is_none(),
        "default construction must not invent a migration address"
    );

    let req = proto::MigrateVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        source_node_id: "node-2".to_string(),
        destination_node_id: "node-1".to_string(),
        config: None,
        ..Default::default()
    };
    let status =
        proto::lifecycle_service_server::LifecycleService::migrate_vm(&server, Request::new(req))
            .await
            .expect_err("the destination must refuse without an advertised address");

    assert_eq!(status.code(), tonic::Code::FailedPrecondition);
    let message = status.message();
    assert!(
        message.contains("MIGRATION_NETWORK_UNISOLATED"),
        "the refusal must name the typed migration-network code: {message}"
    );
    assert!(
        message.contains("[migration] advertise_address"),
        "the refusal must name the missing key: {message}"
    );
    assert!(
        !server.migration_tasks.contains("op-1"),
        "a refused destination must not register a migration task"
    );
}

/// E09 B1: a destination dispatch must not receive into a guest this node is
/// still sending. Clearing the source intent unconditionally would turn this
/// node into the second writer the handoff exists to prevent.
#[tokio::test]
async fn migrate_vm_destination_refuses_a_guest_still_sending_here() {
    let server = test_server().with_authority_mode(AgentAuthorityMode::Legacy);
    server
        .cache
        .lock()
        .await
        .record_migration_intent("vm-1", "op-source", "node-2", 1_000);
    let task = tokio::spawn(std::future::pending::<()>());
    server.migration_tasks.insert(
        "op-source".to_string(),
        task.abort_handle(),
        CancellationToken::new(),
    );

    let req = proto::MigrateVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        source_node_id: "node-2".to_string(),
        destination_node_id: "node-1".to_string(),
        config: None,
        ..Default::default()
    };
    let status =
        proto::lifecycle_service_server::LifecycleService::migrate_vm(&server, Request::new(req))
            .await
            .expect_err("a node still sending the guest must not receive it");
    assert_eq!(status.code(), tonic::Code::FailedPrecondition);
    assert!(
        status.message().contains("MIGRATION_IN_PROGRESS"),
        "{}",
        status.message()
    );
    assert!(
        server.cache.lock().await.migration_intent("vm-1").is_some(),
        "the source intent must survive the refusal"
    );

    task.abort();
    let _ = task.await;
}

/// The source `migrate_vm` handler must register the spawned disk+memory
/// task with the exact `TransferWindow` the task uses. A fresh default
/// window would let `CancelMigration` confirm and force-drop a source still
/// sending after its memory phase sealed as outcome-unknown.
#[tokio::test]
async fn migrate_vm_source_shares_transfer_window_and_retains_sealed_task() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("stord.sock");
    {
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        MockStord::default(),
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    let mock = Arc::new(MockCloudHypervisorAdapter::default());
    *mock.migration_timeout.lock().unwrap() = true;
    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(mock),
        socket,
        std::path::PathBuf::from("/run/chv/nwd/api.sock"),
        None,
        dir.path().to_path_buf(),
    )
    .with_authority_mode(AgentAuthorityMode::Legacy)
    .with_migration_tls_materializer(Arc::new(TestMigrationTlsMaterializer::new()));

    let req = proto::MigrateVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        source_node_id: "node-1".to_string(),
        destination_node_id: "node-2".to_string(),
        config: Some(proto::MigrationConfig {
            receiver_url: "tcp://10.0.0.2:49152".to_string(),
            stream_security: chv_common::migration_tls::MIGRATION_STREAM_SECURITY_TLS_REQUIRED,
            migration_tls_ca_sha256: "a".repeat(64),
            ..Default::default()
        }),
        ..Default::default()
    };
    proto::lifecycle_service_server::LifecycleService::migrate_vm(&server, Request::new(req))
        .await
        .expect("the source must ACK the migration");

    assert!(
        server.migration_tasks.contains("op-1"),
        "the source task must be registered before the ACK"
    );

    // No attached volumes: the disk phase skips stord triggers and goes
    // straight to the memory phase, where the mock timeout seals the
    // transfer window. The registry entry only observes that state if it
    // shares the same `TransferWindow`.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while !server.migration_tasks.transfer_in_progress("op-1") {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the registry must observe the task's sealed transfer window"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    server.migration_tasks.remove("op-1");
    assert!(
        server.migration_tasks.contains("op-1"),
        "a sealed source task must stay tracked after remove"
    );
    assert!(server.migration_tasks.transfer_in_progress("op-1"));
}

#[tokio::test]
async fn apply_vm_desired_state_updates_generation_and_fragment() {
    let server = test_server();
    let req = proto::ApplyVmDesiredStateRequest {
        meta: Some(test_meta("5")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        fragment: Some(proto::DesiredStateFragment {
            id: "vm-1".to_string(),
            kind: "vm".to_string(),
            generation: "5".to_string(),
            spec_json: vec![],
            policy_json: vec![],
            updated_at: "".to_string(),
            updated_by: "".to_string(),
        }),
    };
    let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(req),
    )
    .await;
    assert!(resp.is_ok());
    let cache = server.cache.lock().await;
    assert_eq!(cache.get_generation("vm", "vm-1"), Some(&"5".to_string()));
    assert!(cache.get_fragment("vm", "vm-1").is_some());
}

/// ADR-055 slice 2: the legacy direct desired-state path has no Core
/// reservation authority and advertises no `hugepage-accounting` token.
/// A hugepage create or update must refuse with the contract's
/// `FEATURE_UNAVAILABLE` code before journaling a fragment, advancing the
/// observed generation, or leaving a refusal tombstone.
#[tokio::test]
async fn legacy_apply_vm_desired_state_refuses_hugepages_before_persistence() {
    let server = test_server();
    let cases = [
        (
            "1",
            "op-hp-create",
            serde_json::json!({
                "name": "vm-hp-create",
                "cpus": 1,
                "memory_bytes": 16 * 1024 * 1024,
                "kernel_path": "/dev/null",
                "disks": [],
                "nics": [],
                "hypervisor_overrides": {
                    "memory_hugepages": true,
                    "memory_hugepage_size_bytes": 2_097_152u64,
                },
            }),
        ),
        (
            "2",
            "op-hp-update",
            serde_json::json!({
                "name": "vm-hp-update",
                "cpus": 1,
                "memory_bytes": 16 * 1024 * 1024,
                "kernel_path": "/dev/null",
                "disks": [],
                "nics": [],
                "hypervisor_overrides": {"memory_hugepages": true},
            }),
        ),
    ];
    for (generation, operation_id, spec) in cases {
        let vm_id = spec["name"].as_str().unwrap().to_string();
        let before_observed = server.cache.lock().await.observed_generation.clone();
        let req = proto::ApplyVmDesiredStateRequest {
            meta: Some(lifecycle_meta(operation_id, generation)),
            node_id: "node-1".to_string(),
            vm_id: vm_id.clone(),
            fragment: Some(proto::DesiredStateFragment {
                id: vm_id.clone(),
                kind: "vm".to_string(),
                generation: generation.to_string(),
                spec_json: spec.to_string().into_bytes(),
                policy_json: Vec::new(),
                updated_at: "1".to_string(),
                updated_by: "cp".to_string(),
            }),
        };
        let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(req),
        )
        .await
        .expect("a hugepage refusal is an in-band terminal ack");
        let meta = resp
            .into_inner()
            .result
            .expect("refusal carries result meta");
        assert_eq!(meta.status, chv_common::ACK_STATUS_FAILED);
        assert_eq!(meta.error_code, "FEATURE_UNAVAILABLE");
        assert!(
            meta.human_summary.contains("hugepage-accounting"),
            "refusal must name the missing capability: {}",
            meta.human_summary
        );

        let cache = server.cache.lock().await;
        assert_eq!(
            cache.observed_generation, before_observed,
            "a refused hugepage desired state must not advance the cache"
        );
        assert!(
            cache.get_generation("vm", &vm_id).is_none(),
            "a refused hugepage fragment must not record a generation"
        );
        assert!(
            cache.get_fragment("vm", &vm_id).is_none(),
            "a refused hugepage fragment must not be persisted"
        );
        assert!(
            !cache.local_vm_tombstones.contains_key(&vm_id),
            "refusal must precede refusal-tombstone persistence"
        );
    }
}

/// #1249: legacy `apply_vm_desired_state` seeds desired power evidence
/// from the accepted fragment while preserving any previously observed
/// evidence. A fresh accept has no observed state yet (so NMI fails closed
/// as unobserved); an update over a Running observation changes desired
/// only, and NMI then refuses as non-running without touching the adapter.
#[tokio::test]
async fn legacy_apply_desired_state_seeds_desired_and_preserves_observed_evidence() {
    let (server, mock, _dir) = test_server_with_mock_runtime();
    let apply = |operation_id: &str, vm_id: &str, generation: &str, desired: &str| {
        let spec = serde_json::json!({
            "name": vm_id,
            "cpus": 1,
            "memory_bytes": 1024,
            "kernel_path": "/dev/null",
            "disks": [],
            "nics": [],
            "desired_state": desired,
        });
        proto::ApplyVmDesiredStateRequest {
            meta: Some(lifecycle_meta(operation_id, generation)),
            node_id: "node-1".to_string(),
            vm_id: vm_id.to_string(),
            fragment: Some(proto::DesiredStateFragment {
                id: vm_id.to_string(),
                kind: "vm".to_string(),
                generation: generation.to_string(),
                spec_json: spec.to_string().into_bytes(),
                policy_json: Vec::new(),
                updated_at: "1".to_string(),
                updated_by: "cp".to_string(),
            }),
        }
    };
    let nmi_request =
        |operation_id: &str, vm_id: &str, generation: &str| proto::InjectNmiVmRequest {
            meta: Some(lifecycle_meta(operation_id, generation)),
            node_id: "node-1".to_string(),
            vm_id: vm_id.to_string(),
        };
    let refusal_code = |status: &tonic::Status| -> String {
        status
            .metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .expect("typed refusal code metadata")
            .to_str()
            .unwrap()
            .to_string()
    };

    // Fresh accepted fragment: desired Running is seeded, observed stays
    // unobserved rather than being invented.
    let fresh_id = "vm-apply-fresh";
    proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(apply("op-apply-fresh", fresh_id, "1", "Running")),
    )
    .await
    .expect("fresh desired state accepted");
    {
        let cache = server.cache.lock().await;
        let evidence = cache
            .vm_power_state_evidence(fresh_id)
            .expect("accepted fragment seeds desired evidence");
        assert_eq!(evidence.desired_power_state, "running");
        assert_eq!(
            evidence.observed_power_state, "",
            "accept must not invent an observed state"
        );
        assert!(cache.get_fragment("vm", fresh_id).is_some());
    }
    let unobserved = proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
        &server,
        Request::new(nmi_request("op-nmi-apply-fresh", fresh_id, "1")),
    )
    .await
    .expect_err("fresh accepted VM has no observed proof");
    assert_eq!(refusal_code(&unobserved), "INJECT_NMI_VM_STATE_UNOBSERVED");

    // Existing Running observation + desired update to Stopped: desired is
    // updated from the accepted fragment, observed evidence is preserved.
    let existing_id = "vm-apply-preserve";
    seed_legacy_running_vm(&server, &mock, existing_id).await;
    proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(apply("op-apply-preserve", existing_id, "2", "Stopped")),
    )
    .await
    .expect("desired update accepted");
    {
        let cache = server.cache.lock().await;
        let evidence = cache
            .vm_power_state_evidence(existing_id)
            .expect("desired update keeps evidence");
        assert_eq!(evidence.desired_power_state, "stopped");
        assert_eq!(
            evidence.observed_power_state, "running",
            "accepted desired state must preserve the cached observation"
        );
    }
    let refusal = proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
        &server,
        Request::new(nmi_request("op-nmi-apply-preserve", existing_id, "2")),
    )
    .await
    .expect_err("non-Running desired state must refuse NMI");
    assert_eq!(refusal_code(&refusal), "INJECT_NMI_VM_NOT_RUNNING");
    assert!(
        mock.nmi_calls.lock().unwrap().is_empty(),
        "refused desired-state NMI cases must make zero adapter calls"
    );
}

/// #1005: a generation-1 legacy create whose declared boot capacity is
/// smaller than the seed is refused in-band as a terminal
/// `Failed/INVALID_ARGUMENT` ack. Nothing is journaled and the cache is
/// not mutated, so the CP cannot advertise the VM as Running and no
/// reconcile tick has a fragment to converge.
#[tokio::test]
async fn apply_vm_desired_state_refuses_an_undersized_disk_before_ack() {
    let dir = tempfile::tempdir().unwrap();
    let seed = dir.path().join("oversized-seed.img");
    std::fs::write(&seed, vec![7u8; 8192]).unwrap();
    let spec_json = format!(
        r#"{{"name":"vm-1","cpus":2,"memory_bytes":1024,"kernel_path":"/dev/null","disk_seed_path":{},"disks":[{{"volume_id":"vol-boot","size_bytes":4096}}],"nics":[]}}"#,
        serde_json::to_string(&seed.to_string_lossy()).unwrap()
    );

    let server = test_server();
    let before_observed = server.cache.lock().await.observed_generation.clone();
    let req = proto::ApplyVmDesiredStateRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        fragment: Some(proto::DesiredStateFragment {
            id: "vm-1".to_string(),
            kind: "vm".to_string(),
            generation: "1".to_string(),
            spec_json: spec_json.into_bytes(),
            policy_json: vec![],
            updated_at: "".to_string(),
            updated_by: "".to_string(),
        }),
    };
    let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(req),
    )
    .await
    .expect("a deterministic refusal is an in-band ack, not a transport error");
    let meta = resp
        .into_inner()
        .result
        .expect("refusal carries result meta");
    assert_eq!(meta.status, chv_common::ACK_STATUS_FAILED);
    assert_eq!(meta.error_code, "INVALID_ARGUMENT");
    assert!(
        meta.human_summary.contains("4096") && meta.human_summary.contains("8192"),
        "the refusal must name the requested and seed sizes: {}",
        meta.human_summary
    );

    let cache = server.cache.lock().await;
    assert_eq!(
        cache.observed_generation, before_observed,
        "a refused create must not advance the cache"
    );
    assert!(
        cache.get_generation("vm", "vm-1").is_none(),
        "no desired generation may be journaled"
    );
    assert!(
        cache.get_fragment("vm", "vm-1").is_none(),
        "no guest fragment may be journaled, so no reconcile tick is armed"
    );
    assert_eq!(
        cache
            .local_vm_tombstones
            .get("vm-1")
            .map(|t| t.reason.as_str()),
        Some("create_refused"),
        "the refusal must leave local evidence so a later delete converges"
    );
}

/// #1005 companion: a seed that fits the declared capacity keeps the
/// existing accept path — `ok` plus the journaled fragment.
#[tokio::test]
async fn apply_vm_desired_state_accepts_a_sufficient_disk() {
    let dir = tempfile::tempdir().unwrap();
    let seed = dir.path().join("fitting-seed.img");
    std::fs::write(&seed, vec![7u8; 4096]).unwrap();
    let spec_json = format!(
        r#"{{"name":"vm-1","cpus":2,"memory_bytes":1024,"kernel_path":"/dev/null","disk_seed_path":{},"disks":[{{"volume_id":"vol-boot","size_bytes":8192}}],"nics":[]}}"#,
        serde_json::to_string(&seed.to_string_lossy()).unwrap()
    );

    let server = test_server();
    let req = proto::ApplyVmDesiredStateRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        fragment: Some(proto::DesiredStateFragment {
            id: "vm-1".to_string(),
            kind: "vm".to_string(),
            generation: "1".to_string(),
            spec_json: spec_json.into_bytes(),
            policy_json: vec![],
            updated_at: "".to_string(),
            updated_by: "".to_string(),
        }),
    };
    let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(req),
    )
    .await
    .expect("a sufficient seed is accepted");
    assert_eq!(resp.into_inner().result.expect("result meta").status, "ok");
    let cache = server.cache.lock().await;
    assert_eq!(cache.get_generation("vm", "vm-1"), Some(&"1".to_string()));
    assert!(cache.get_fragment("vm", "vm-1").is_some());
}

/// #1005 review: stord applies its seed guard only when the destination
/// artifact is absent (`LocalFileBackend::open` seeds only `!path_exists`).
/// An already-materialized volume — for example a data disk attached while
/// a retrying create awaits dispatch — must not be compared against the VM
/// seed, or a create the backend would complete is refused.
#[tokio::test]
async fn apply_vm_desired_state_skips_the_seed_guard_for_an_existing_artifact() {
    let dir = tempfile::tempdir().unwrap();
    let seed = dir.path().join("seed.img");
    std::fs::write(&seed, vec![7u8; 8192]).unwrap();
    let spec_json = format!(
        r#"{{"name":"vm-1","cpus":2,"memory_bytes":1024,"kernel_path":"/dev/null","disk_seed_path":{},"disks":[{{"volume_id":"vol-boot","size_bytes":16384}},{{"volume_id":"vol-data","size_bytes":1024}}],"nics":[]}}"#,
        serde_json::to_string(&seed.to_string_lossy()).unwrap()
    );
    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
        std::path::PathBuf::from("/run/chv/stord/api.sock"),
        std::path::PathBuf::from("/run/chv/nwd/api.sock"),
        None,
        dir.path().to_path_buf(),
    );
    let request = || proto::ApplyVmDesiredStateRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        fragment: Some(proto::DesiredStateFragment {
            id: "vm-1".to_string(),
            kind: "vm".to_string(),
            generation: "1".to_string(),
            spec_json: spec_json.clone().into_bytes(),
            policy_json: vec![],
            updated_at: "".to_string(),
            updated_by: "".to_string(),
        }),
    };

    // The data artifact is absent, so stord would seed it: 1 KiB < 8 KiB
    // seed is a real future materialisation failure and is refused.
    let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(request()),
    )
    .await
    .expect("a deterministic refusal is an in-band ack");
    let meta = resp.into_inner().result.expect("result meta");
    assert_eq!(meta.status, chv_common::ACK_STATUS_FAILED);
    assert_eq!(meta.error_code, "INVALID_ARGUMENT");
    assert!(meta.human_summary.contains("1024") && meta.human_summary.contains("8192"));
    assert!(
        server
            .cache
            .lock()
            .await
            .get_fragment("vm", "vm-1")
            .is_none(),
        "a refused create must not journal the fragment"
    );

    // The same data volume now has an artifact: stord leaves it untouched,
    // so the create must be accepted even though 1 KiB < seed.
    let vm_dir = dir.path().join("vms").join("vm-1");
    std::fs::create_dir_all(&vm_dir).unwrap();
    std::fs::write(vm_dir.join("vol-data.img"), b"existing-data").unwrap();
    let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(request()),
    )
    .await
    .expect("an existing artifact keeps the seed guard out of the way");
    assert_eq!(resp.into_inner().result.expect("result meta").status, "ok");
    let cache = server.cache.lock().await;
    assert_eq!(cache.get_generation("vm", "vm-1"), Some(&"1".to_string()));
    assert!(cache.get_fragment("vm", "vm-1").is_some());
}

/// #1005 review: when every destination already exists, stord never reads
/// the seed, so an unreadable qcow2 seed must not abort a create the
/// backend would complete.
#[tokio::test]
async fn seed_preflight_skips_an_unreadable_seed_when_nothing_is_materialised() {
    let dir = tempfile::tempdir().unwrap();
    let seed = dir.path().join("broken.qcow2");
    // qcow2 magic with a body `qemu-img` cannot parse; if qemu-img is not
    // installed the probe fails the same way. Either way, no inspection
    // may happen because no destination needs seeding.
    std::fs::write(&seed, b"QFI\xfbnot-a-qcow2").unwrap();
    let spec_json = format!(
        r#"{{"name":"vm-1","cpus":2,"memory_bytes":1024,"kernel_path":"/dev/null","disk_seed_path":{},"disks":[{{"volume_id":"vol-boot","size_bytes":4096}}],"nics":[]}}"#,
        serde_json::to_string(&seed.to_string_lossy()).unwrap()
    );
    let vm_dir = dir.path().join("vms").join("vm-1");
    std::fs::create_dir_all(&vm_dir).unwrap();
    std::fs::write(vm_dir.join("vol-boot.img"), b"already-materialized").unwrap();

    let server = test_server_with_runtime_dir(dir.path().to_path_buf());
    let req = proto::ApplyVmDesiredStateRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        fragment: Some(proto::DesiredStateFragment {
            id: "vm-1".to_string(),
            kind: "vm".to_string(),
            generation: "1".to_string(),
            spec_json: spec_json.into_bytes(),
            policy_json: vec![],
            updated_at: "".to_string(),
            updated_by: "".to_string(),
        }),
    };
    let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(req),
    )
    .await
    .expect("an existing artifact needs no seed inspection");
    assert_eq!(resp.into_inner().result.expect("result meta").status, "ok");
    assert!(
        server
            .cache
            .lock()
            .await
            .get_fragment("vm", "vm-1")
            .is_some(),
        "the create still journals normally"
    );
}

/// #1005 review: a create refused by the seed preflight journals no
/// fragment, so the tombstone is the only local evidence — a delete must
/// still converge, and a duplicate delete (lost ack) must converge again.
#[tokio::test]
async fn delete_vm_converges_after_a_refused_create_and_a_retry() {
    let dir = tempfile::tempdir().unwrap();
    let seed = dir.path().join("oversized-seed.img");
    std::fs::write(&seed, vec![7u8; 8192]).unwrap();
    let spec_json = format!(
        r#"{{"name":"vm-1","cpus":2,"memory_bytes":1024,"kernel_path":"/dev/null","disk_seed_path":{},"disks":[{{"volume_id":"vol-boot","size_bytes":4096}}],"nics":[]}}"#,
        serde_json::to_string(&seed.to_string_lossy()).unwrap()
    );
    let server = test_server_with_runtime_dir(dir.path().to_path_buf());
    let apply = proto::ApplyVmDesiredStateRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        fragment: Some(proto::DesiredStateFragment {
            id: "vm-1".to_string(),
            kind: "vm".to_string(),
            generation: "1".to_string(),
            spec_json: spec_json.into_bytes(),
            policy_json: vec![],
            updated_at: "".to_string(),
            updated_by: "".to_string(),
        }),
    };
    let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(apply),
    )
    .await
    .expect("the undersized create is refused in-band");
    assert_eq!(
        resp.into_inner().result.expect("result meta").error_code,
        "INVALID_ARGUMENT"
    );
    assert!(
        !dir.path().join("vms").join("vm-1").exists(),
        "a refused create leaves no runtime dir"
    );

    let delete = || proto::DeleteVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        force: false,
    };
    let resp = proto::lifecycle_service_server::LifecycleService::delete_vm(
        &server,
        Request::new(delete()),
    )
    .await
    .expect("a refused create must still be deletable");
    assert_eq!(resp.into_inner().result.expect("result meta").status, "ok");
    {
        let cache = server.cache.lock().await;
        assert_eq!(
            cache
                .local_vm_tombstones
                .get("vm-1")
                .map(|t| t.reason.as_str()),
            Some("deleted")
        );
    }
    let resp = proto::lifecycle_service_server::LifecycleService::delete_vm(
        &server,
        Request::new(delete()),
    )
    .await
    .expect("a duplicate delete must converge");
    assert_eq!(resp.into_inner().result.expect("result meta").status, "ok");
}

/// #1005 review: a delete that succeeds before the first reconcile has
/// only the fragment as evidence; the success clears it, so the retry
/// after a lost ack needs the tombstone.
#[tokio::test]
async fn delete_vm_retry_after_a_fragment_only_success_converges() {
    let dir = tempfile::tempdir().unwrap();
    let server = test_server_with_runtime_dir(dir.path().to_path_buf());
    {
        let mut cache = server.cache.lock().await;
        cache.observe_generation("vm", "vm-1", "1");
        cache.store_fragment(
            "vm",
            "vm-1",
            crate::cache::DesiredStateFragment {
                id: "vm-1".to_string(),
                kind: "vm".to_string(),
                generation: "1".to_string(),
                spec_json: vec![],
                policy_json: vec![],
                updated_at: String::new(),
                updated_by: String::new(),
            },
        );
    }
    let delete = || proto::DeleteVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        force: false,
    };
    proto::lifecycle_service_server::LifecycleService::delete_vm(&server, Request::new(delete()))
        .await
        .expect("the fragment is local evidence");
    {
        let cache = server.cache.lock().await;
        assert!(
            cache.get_fragment("vm", "vm-1").is_none(),
            "the success clears the fragment"
        );
        assert!(
            !dir.path().join("vms").join("vm-1").exists(),
            "no runtime dir was ever created"
        );
    }
    proto::lifecycle_service_server::LifecycleService::delete_vm(&server, Request::new(delete()))
        .await
        .expect("the tombstone keeps the duplicate delete converging");
}

/// #1005 review: a preflight that lost the race to a newer accepted create
/// must not resurrect a cleared tombstone on the old node.
#[tokio::test]
async fn refused_create_tombstone_is_gated_on_the_current_generation_and_absent_fragment() {
    let server = test_server();
    let meta = test_meta("1");
    // A newer generation already landed: this dispatch is stale.
    {
        let mut cache = server.cache.lock().await;
        seed_vm_fragment_generation(&mut cache, "vm-1", "2");
    }
    let err = server
        .record_refused_tombstone_if_current(&meta, "vm-1")
        .await
        .expect_err("a stale dispatch must not write local evidence");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert!(
        !server.cache.lock().await.has_local_vm_tombstone("vm-1"),
        "the newer create's clear must stand"
    );

    // Same generation, but an accepted fragment already exists (a retry
    // whose seed changed under it): the fragment is evidence enough.
    let mut cache = server.cache.lock().await;
    cache.remove_vm_state("vm-1");
    cache.observe_generation("vm", "vm-1", "1");
    cache.store_fragment(
        "vm",
        "vm-1",
        crate::cache::DesiredStateFragment {
            id: "vm-1".to_string(),
            kind: "vm".to_string(),
            generation: "1".to_string(),
            spec_json: vec![],
            policy_json: vec![],
            updated_at: String::new(),
            updated_by: String::new(),
        },
    );
    drop(cache);
    server
        .record_refused_tombstone_if_current(&meta, "vm-1")
        .await
        .expect("a current dispatch is accepted");
    assert!(
        !server.cache.lock().await.has_local_vm_tombstone("vm-1"),
        "an accepted fragment needs no tombstone"
    );

    // No fragment, current generation: the refusal is the only evidence.
    let mut cache = server.cache.lock().await;
    cache.remove_vm_state("vm-1");
    cache.observe_generation("vm", "vm-1", "1");
    drop(cache);
    server
        .record_refused_tombstone_if_current(&meta, "vm-1")
        .await
        .expect("a current refusal records evidence");
    assert_eq!(
        server
            .cache
            .lock()
            .await
            .local_vm_tombstones
            .get("vm-1")
            .map(|t| t.reason.as_str()),
        Some("create_refused")
    );
}

/// #1005 review: a traversal-shaped id must be refused before it can make
/// `vm_runtime_dir` resolve to an existing parent and look locally known.
#[tokio::test]
async fn delete_vm_refuses_a_traversal_vm_id() {
    let server = test_server();
    let req = proto::DeleteVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "..".to_string(),
        force: false,
    };
    let err =
        proto::lifecycle_service_server::LifecycleService::delete_vm(&server, Request::new(req))
            .await
            .expect_err("an unsafe id is never an idempotent delete");
    assert_eq!(err.code(), tonic::Code::InvalidArgument);
}

/// #1005: deleting a VM the runtime never created is the idempotent end
/// state, not a retryable rejection. Cleanup tolerates the absent
/// artifacts and the cache row is still removed.
#[tokio::test]
async fn delete_vm_treats_absent_runtime_as_success() {
    let server = test_server();
    {
        let mut cache = server.cache.lock().await;
        cache.observe_generation("vm", "vm-1", "1");
        cache.store_fragment(
            "vm",
            "vm-1",
            crate::cache::DesiredStateFragment {
                id: "vm-1".to_string(),
                kind: "vm".to_string(),
                generation: "1".to_string(),
                spec_json: vec![],
                policy_json: vec![],
                updated_at: String::new(),
                updated_by: String::new(),
            },
        );
    }
    assert!(
        server.vm_runtime.get("vm-1").await.is_none(),
        "the runtime has no entry for this VM"
    );

    let req = proto::DeleteVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        force: false,
    };
    let resp =
        proto::lifecycle_service_server::LifecycleService::delete_vm(&server, Request::new(req))
            .await
            .expect("an absent runtime is an idempotent delete success");
    assert_eq!(resp.into_inner().result.expect("result meta").status, "ok");
    let cache = server.cache.lock().await;
    assert!(
        cache.get_generation("vm", "vm-1").is_none(),
        "the absent-runtime success must still clear the cache row"
    );
    assert!(cache.get_fragment("vm", "vm-1").is_none());
}

/// #1005 review: absorbing `NotFound` is only safe when this node has
/// local evidence it accepted the VM. A delete misrouted to a node with
/// neither a journaled fragment nor a runtime dir must surface, never ack
/// `ok` while the guest runs elsewhere.
#[tokio::test]
async fn delete_vm_does_not_absorb_not_found_without_local_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
        std::path::PathBuf::from("/run/chv/stord/api.sock"),
        std::path::PathBuf::from("/run/chv/nwd/api.sock"),
        None,
        dir.path().to_path_buf(),
    );
    assert!(
        !dir.path().join("vms").join("vm-1").exists(),
        "this node has no runtime dir for the VM"
    );

    let req = proto::DeleteVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        force: false,
    };
    let err =
        proto::lifecycle_service_server::LifecycleService::delete_vm(&server, Request::new(req))
            .await
            .expect_err("a delete for an unknown VM must not silently succeed");
    assert_eq!(err.code(), tonic::Code::NotFound);
    assert!(
        err.message().contains("not found"),
        "the runtime NotFound must ride the status: {}",
        err.message()
    );
}

/// #1005 companion: every other runtime delete error keeps failing (only
/// `NotFound { resource: "vm" }` converges).
#[tokio::test]
async fn delete_vm_keeps_a_non_not_found_runtime_error() {
    let adapter = MockCloudHypervisorAdapter::default();
    *adapter.fail_delete.lock().unwrap() = true;
    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    seed_vm_fragment_generation(&mut cache, "vm-1", "1");
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(Arc::new(adapter)),
        std::path::PathBuf::from("/run/chv/stord/api.sock"),
        std::path::PathBuf::from("/run/chv/nwd/api.sock"),
        None,
        std::path::PathBuf::from("/var/lib/chv/agent"),
    );

    let req = proto::DeleteVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        force: false,
    };
    let err =
        proto::lifecycle_service_server::LifecycleService::delete_vm(&server, Request::new(req))
            .await
            .expect_err("a kill/delete refusal must stay a failure");
    assert_eq!(err.code(), tonic::Code::NotFound);
    assert!(
        err.message().contains("forced delete failure"),
        "the underlying runtime error rides the status: {}",
        err.message()
    );
    assert!(
        server
            .cache
            .lock()
            .await
            .get_generation("vm", "vm-1")
            .is_some(),
        "a failed delete must not clear the cache row"
    );
}

#[tokio::test]
async fn reconcile_refuses_a_foreign_node_id_before_writing() {
    let server = test_server();
    let foreign = proto::ApplyNodeDesiredStateRequest {
        meta: Some(test_meta("2")),
        node_id: "node-2".to_string(),
        fragment: Some(proto::DesiredStateFragment {
            id: "node-2".to_string(),
            kind: "node".to_string(),
            generation: "2".to_string(),
            ..Default::default()
        }),
    };
    let before_generation = server.cache.lock().await.observed_generation.clone();
    let err = proto::reconcile_service_server::ReconcileService::apply_node_desired_state(
        &server,
        Request::new(foreign),
    )
    .await
    .expect_err("a request for another node must be rejected");
    assert_eq!(err.code(), tonic::Code::PermissionDenied);
    assert!(
        err.message().contains("does not match this agent"),
        "{}",
        err.message()
    );
    assert_eq!(
        server.cache.lock().await.observed_generation,
        before_generation,
        "a foreign request must not advance the cache"
    );

    // The agent's own node id still works: this is a binding check, not a
    // blanket refusal.
    let own = node_desired_state_request();
    let response = proto::reconcile_service_server::ReconcileService::apply_node_desired_state(
        &server,
        Request::new(own),
    )
    .await
    .expect("the enrolled node id is accepted");
    assert_eq!(
        response.into_inner().result.expect("result meta").status,
        "ok"
    );
}

#[tokio::test]
async fn lifecycle_refuses_a_foreign_node_id_before_side_effects() {
    let server = test_server();
    let foreign = proto::StartVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-2".to_string(),
        vm_id: "vm-foreign".to_string(),
    };
    let err =
        proto::lifecycle_service_server::LifecycleService::start_vm(&server, Request::new(foreign))
            .await
            .expect_err("a lifecycle request for another node must be rejected");
    assert_eq!(err.code(), tonic::Code::PermissionDenied);
    assert!(
        err.message().contains("does not match this agent"),
        "{}",
        err.message()
    );
    assert!(
        server.vm_runtime.get("vm-foreign").await.is_none(),
        "the refused request must not reach the VM runtime"
    );
}

#[tokio::test]
async fn create_vm_lifecycle_flow() {
    let server = test_server();
    let vm_spec_json = r#"{"name":"vm-1","cpus":2,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
    let create_req = proto::CreateVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm: Some(proto::VmMutationSpec {
            vm_id: "vm-1".to_string(),
            vm_spec_json: vm_spec_json.as_bytes().to_vec(),
        }),
    };
    let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
        &server,
        Request::new(create_req),
    )
    .await;
    assert!(resp.is_ok());

    let start_req = proto::StartVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
    };
    let resp = proto::lifecycle_service_server::LifecycleService::start_vm(
        &server,
        Request::new(start_req),
    )
    .await;
    assert!(resp.is_ok());
    assert_eq!(
        server.vm_runtime.get("vm-1").await.unwrap().runtime_status,
        "Running"
    );

    let stop_req = proto::StopVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        force: false,
    };
    let resp =
        proto::lifecycle_service_server::LifecycleService::stop_vm(&server, Request::new(stop_req))
            .await;
    assert!(resp.is_ok());
    assert_eq!(
        server.vm_runtime.get("vm-1").await.unwrap().runtime_status,
        "Stopped"
    );
}

fn create_vm_request(vm_id: &str, desired_state: &str) -> proto::CreateVmRequest {
    let spec = serde_json::json!({
        "name": vm_id,
        "cpus": 2,
        "memory_bytes": 1024,
        "kernel_path": "/dev/null",
        "disks": [],
        "nics": [],
        "desired_state": desired_state,
    });
    proto::CreateVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm: Some(proto::VmMutationSpec {
            vm_id: vm_id.to_string(),
            vm_spec_json: spec.to_string().into_bytes(),
        }),
    }
}

async fn create_vm_nic_mtu_test_server() -> (
    AgentServer,
    Arc<MockCloudHypervisorAdapter>,
    CleanupTracker,
    tempfile::TempDir,
) {
    let dir = tempfile::tempdir().unwrap();
    let nwd_socket = dir.path().join("nwd.sock");
    let tracker = CleanupTracker::default();
    {
        let tracker = tracker.clone();
        let uds = tokio::net::UnixListener::bind(&nwd_socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                        MockCleanupNwd {
                            tracker,
                            fail_attach: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }
    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let mock = Arc::new(MockCloudHypervisorAdapter::default());
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(mock.clone()),
        dir.path().join("stord.sock"),
        nwd_socket,
        None,
        dir.path().to_path_buf(),
    );
    (server, mock, tracker, dir)
}

fn create_vm_request_with_nic_mtu(vm_id: &str, mtu: Option<u32>) -> proto::CreateVmRequest {
    let mut nic = serde_json::json!({
        "network_id": "net-1",
        "mac_address": "02:00:00:00:00:31",
        "ip_address": "10.0.0.31",
    });
    if let Some(mtu) = mtu {
        nic["mtu"] = serde_json::json!(mtu);
    }
    let spec = serde_json::json!({
        "name": vm_id,
        "cpus": 1,
        "memory_bytes": 1024,
        "kernel_path": "/dev/null",
        "disks": [],
        "nics": [nic],
        "desired_state": "Stopped",
    });
    proto::CreateVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm: Some(proto::VmMutationSpec {
            vm_id: vm_id.to_string(),
            vm_spec_json: spec.to_string().into_bytes(),
        }),
    }
}

#[tokio::test]
async fn create_vm_propagates_nic_mtu_to_adapter_config_and_nwd_topology() {
    let (server, mock, tracker, _dir) = create_vm_nic_mtu_test_server().await;

    for (vm_id, mtu) in [
        ("vm-nic-mtu-1400", Some(1400)),
        ("vm-nic-mtu-default", Some(1500)),
        ("vm-nic-mtu-omitted", None),
    ] {
        let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
            &server,
            Request::new(create_vm_request_with_nic_mtu(vm_id, mtu)),
        )
        .await;
        assert!(
            resp.is_ok(),
            "{vm_id} create must succeed: {:?}",
            resp.err()
        );
    }

    {
        let vms = mock.vms.lock().unwrap();
        let nondefault = vms.get("vm-nic-mtu-1400").expect("1400 config");
        assert_eq!(nondefault.nics.len(), 1);
        assert_eq!(nondefault.nics[0].mtu, Some(1400));
        let default = vms.get("vm-nic-mtu-default").expect("default config");
        assert_eq!(
            default.nics[0].mtu, None,
            "explicit default 1500 must canonicalize to omitted"
        );
        let omitted = vms.get("vm-nic-mtu-omitted").expect("omitted config");
        assert_eq!(omitted.nics[0].mtu, None);
    }
    assert_eq!(
        tracker.topology_mtus.lock().unwrap().as_slice(),
        [
            ("net-1".to_string(), 1400),
            ("net-1".to_string(), 0),
            ("net-1".to_string(), 0),
        ],
        "non-default MTU must reach TopologySpec.mtu; default/omitted stays unspecified 0"
    );
}

#[tokio::test]
async fn create_vm_invalid_nic_mtu_fails_closed_before_nwd_or_adapter_side_effects() {
    let (server, mock, tracker, _dir) = create_vm_nic_mtu_test_server().await;
    let error = proto::lifecycle_service_server::LifecycleService::create_vm(
        &server,
        Request::new(create_vm_request_with_nic_mtu("vm-nic-mtu-bad", Some(9001))),
    )
    .await
    .expect_err("out-of-range NIC MTU must fail closed");
    assert_eq!(error.code(), tonic::Code::InvalidArgument, "{error}");
    assert!(error.message().contains("9001"), "{error}");
    assert!(
        tracker.topology_mtus.lock().unwrap().is_empty(),
        "invalid MTU must not ensure topology"
    );
    assert!(
        mock.vms.lock().unwrap().is_empty(),
        "invalid MTU must not create a VM"
    );
    assert!(mock.start_calls.lock().unwrap().is_empty());
}

/// #1036: the legacy create path must boot a VM whose spec requests
/// `Running`, so `runtime_status` is not left at `Created` behind an API
/// that already reports Running.
#[tokio::test]
async fn create_vm_with_desired_running_boots_on_create() {
    let (server, mock, _dir) = test_server_with_mock_runtime();
    let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
        &server,
        Request::new(create_vm_request("vm-boot", "Running")),
    )
    .await
    .expect("create must succeed");
    assert_eq!(
        resp.get_ref().result.as_ref().map(|r| r.status.as_str()),
        Some("ok")
    );
    assert_eq!(
        server
            .vm_runtime
            .get("vm-boot")
            .await
            .expect("runtime record")
            .runtime_status,
        "Running",
        "a Running create must leave the runtime record Running"
    );
    assert_eq!(
        mock.start_calls.lock().unwrap().as_slice(),
        ["vm-boot"],
        "the create must issue exactly one boot"
    );
}

/// #1036: `Stopped` create is create-only and must not boot.
#[tokio::test]
async fn create_vm_with_desired_stopped_does_not_boot() {
    let (server, mock, _dir) = test_server_with_mock_runtime();
    proto::lifecycle_service_server::LifecycleService::create_vm(
        &server,
        Request::new(create_vm_request("vm-stopped", "Stopped")),
    )
    .await
    .expect("Stopped create must succeed");
    assert_eq!(
        server
            .vm_runtime
            .get("vm-stopped")
            .await
            .expect("runtime record")
            .runtime_status,
        "Created"
    );
    assert!(
        mock.start_calls.lock().unwrap().is_empty(),
        "a Stopped create must not issue a boot"
    );
}

#[tokio::test]
async fn legacy_create_propagates_cpu_placement_and_refuses_invalid_profile() {
    let (server, mock, _dir) = test_server_with_mock_runtime();
    let topology = serde_json::json!({
        "threads_per_core": 2,
        "cores_per_die": 2,
        "dies_per_package": 1,
        "packages": 1
    });
    let spec = serde_json::json!({
        "name": "vm-placement-legacy",
        "cpus": 4,
        "memory_bytes": 1024,
        "kernel_path": "/dev/null",
        "disks": [],
        "nics": [],
        "desired_state": "Stopped",
        "topology": topology,
        "core_scheduling": "Vcpu"
    });
    proto::lifecycle_service_server::LifecycleService::create_vm(
        &server,
        Request::new(proto::CreateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: "vm-placement-legacy".to_string(),
                vm_spec_json: serde_json::to_vec(&spec).unwrap(),
            }),
        }),
    )
    .await
    .expect("legacy create with placement must succeed");
    {
        let vms = mock.vms.lock().unwrap();
        let config = vms.get("vm-placement-legacy").expect("created config");
        assert_eq!(
            config.topology,
            Some(chv_common::hypervisor::CpuTopology {
                threads_per_core: 2,
                cores_per_die: 2,
                dies_per_package: 1,
                packages: 1,
            })
        );
        assert_eq!(
            config.core_scheduling,
            Some(chv_common::hypervisor::CoreScheduling::Vcpu)
        );
    }

    // Named profiles resolve at the boundary; unsupported profiles fail
    // before any adapter/VMM side effect.
    let mut standard = spec.clone();
    standard["profile"] = serde_json::json!("standard");
    standard.as_object_mut().unwrap().remove("topology");
    standard.as_object_mut().unwrap().remove("core_scheduling");
    proto::lifecycle_service_server::LifecycleService::create_vm(
        &server,
        Request::new(proto::CreateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: "vm-standard-legacy".to_string(),
                vm_spec_json: serde_json::to_vec(&standard).unwrap(),
            }),
        }),
    )
    .await
    .expect("standard profile create must succeed");
    {
        let vms = mock.vms.lock().unwrap();
        let config = vms.get("vm-standard-legacy").expect("standard config");
        assert_eq!(config.topology, None);
        assert_eq!(config.core_scheduling, None);
    }
    let mut dedicated = spec.clone();
    dedicated["profile"] = serde_json::json!("dedicated");
    dedicated.as_object_mut().unwrap().remove("topology");
    dedicated.as_object_mut().unwrap().remove("core_scheduling");
    let error = proto::lifecycle_service_server::LifecycleService::create_vm(
        &server,
        Request::new(proto::CreateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: "vm-dedicated-refused".to_string(),
                vm_spec_json: serde_json::to_vec(&dedicated).unwrap(),
            }),
        }),
    )
    .await
    .expect_err("dedicated profile must fail closed in slice 1");
    assert_eq!(error.code(), tonic::Code::Unimplemented, "{error}");
    assert!(
        mock.vms
            .lock()
            .unwrap()
            .get("vm-dedicated-refused")
            .is_none(),
        "refused profile must not produce a VM config"
    );
}

/// #1249: legacy direct create seeds the desired-state fragment and
/// power evidence under the per-VM lifecycle lock. A Running create boots
/// and becomes NMI-admissible; a Stopped create records desired Stopped /
/// observed Created so NMI fails closed without touching the adapter.
#[tokio::test]
async fn legacy_create_records_desired_observed_power_evidence() {
    let (server, mock, _dir) = test_server_with_mock_runtime();
    let running_id = "vm-create-evidence-running";
    proto::lifecycle_service_server::LifecycleService::create_vm(
        &server,
        Request::new(create_vm_request(running_id, "Running")),
    )
    .await
    .expect("Running create succeeds");
    {
        let cache = server.cache.lock().await;
        let evidence = cache
            .vm_power_state_evidence(running_id)
            .expect("Running create seeds power evidence");
        assert_eq!(evidence.desired_power_state, "running");
        assert_eq!(evidence.observed_power_state, "running");
        assert!(
            cache.get_fragment("vm", running_id).is_some(),
            "Running create stores the desired-state fragment"
        );
    }
    let nmi_request = |operation_id: &str, vm_id: &str| proto::InjectNmiVmRequest {
        meta: Some(lifecycle_meta(operation_id, "1")),
        node_id: "node-1".to_string(),
        vm_id: vm_id.to_string(),
    };
    proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
        &server,
        Request::new(nmi_request("op-nmi-create-running", running_id)),
    )
    .await
    .expect("a created-and-running VM is NMI-admissible");
    assert_eq!(
        mock.nmi_calls.lock().unwrap().as_slice(),
        &[running_id.to_string()]
    );

    let stopped_id = "vm-create-evidence-stopped";
    proto::lifecycle_service_server::LifecycleService::create_vm(
        &server,
        Request::new(create_vm_request(stopped_id, "Stopped")),
    )
    .await
    .expect("Stopped create succeeds");
    {
        let cache = server.cache.lock().await;
        let evidence = cache
            .vm_power_state_evidence(stopped_id)
            .expect("Stopped create seeds power evidence");
        assert_eq!(evidence.desired_power_state, "stopped");
        assert_eq!(evidence.observed_power_state, "created");
        assert!(cache.get_fragment("vm", stopped_id).is_some());
    }
    let refusal = proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
        &server,
        Request::new(nmi_request("op-nmi-create-stopped", stopped_id)),
    )
    .await
    .expect_err("a Stopped/Created VM must refuse NMI");
    assert_eq!(refusal.code(), tonic::Code::FailedPrecondition);
    assert_eq!(
        refusal
            .metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .unwrap()
            .to_str()
            .unwrap(),
        "INJECT_NMI_VM_NOT_RUNNING"
    );
    assert_eq!(
        mock.nmi_calls.lock().unwrap().as_slice(),
        &[running_id.to_string()],
        "a refused create-evidence NMI must not reach the adapter"
    );
}

struct BootFailureHarness {
    _dir: tempfile::TempDir,
    server: AgentServer,
    adapter: Arc<MockCloudHypervisorAdapter>,
    tracker: CleanupTracker,
    opens: StordOpenLog,
    authority: Arc<MockLeaseAuthority>,
}

/// Build the legacy create handler with real mock stord/nwd servers, an
/// NFS boot disk, and a NIC, configured so the create-time boot fails.
async fn boot_failure_harness(fail_delete: bool) -> BootFailureHarness {
    let dir = tempfile::tempdir().unwrap();
    let stord_socket = dir.path().join("stord.sock");
    let nwd_socket = dir.path().join("nwd.sock");
    let opens = StordOpenLog::default();
    {
        let opens = opens.clone();
        let uds = tokio::net::UnixListener::bind(&stord_socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        MockStord {
                            opens,
                            ..Default::default()
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }
    let tracker = CleanupTracker::default();
    {
        let tracker = tracker.clone();
        let uds = tokio::net::UnixListener::bind(&nwd_socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                        MockCleanupNwd {
                            tracker,
                            fail_attach: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let cache = Arc::new(tokio::sync::Mutex::new(cache));
    let authority = MockLeaseAuthority::granting(5);
    let manager = crate::volume_lease_client::VolumeLeaseManager::new(
        authority.clone(),
        Arc::new(crate::volume_lease_client::StordLeaseWitness::new(
            stord_socket.clone(),
        )),
        "node-1",
        cache.clone(),
        None,
    );
    let adapter = Arc::new(MockCloudHypervisorAdapter::default());
    *adapter.fail_start.lock().unwrap() = true;
    *adapter.fail_delete.lock().unwrap() = fail_delete;
    let server = AgentServer::new(
        cache,
        VmRuntime::new(adapter.clone()),
        stord_socket,
        nwd_socket,
        None,
        dir.path().to_path_buf(),
    )
    .with_volume_leases(manager);
    BootFailureHarness {
        _dir: dir,
        server,
        adapter,
        tracker,
        opens,
        authority,
    }
}

fn running_boot_failure_request() -> proto::CreateVmRequest {
    let spec_json = r#"{"name":"vm-boot-fail","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","desired_state":"Running","disks":[{"volume_id":"vol-boot","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}],"nics":[{"network_id":"net-1","mac_address":"00:00:00:00:00:01","ip_address":"10.0.0.2"}]}"#;
    proto::CreateVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm: Some(proto::VmMutationSpec {
            vm_id: "vm-boot-fail".to_string(),
            vm_spec_json: spec_json.as_bytes().to_vec(),
        }),
    }
}

/// Minimal WARN collector so the fail-delete branch can prove the cleanup
/// error is logged rather than swallowed. Captures every field as text.
#[derive(Clone, Default)]
struct BootWarningLog(Arc<std::sync::Mutex<Vec<String>>>);

struct BootWarningVisitor(Vec<String>);

impl tracing::field::Visit for BootWarningVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push(format!("{}={value:?}", field.name()));
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.push(format!("{}={value}", field.name()));
    }

    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        self.0.push(format!("{}={value}", field.name()));
    }

    fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
        self.0.push(format!("{}={value}", field.name()));
    }
}

impl tracing::Subscriber for BootWarningLog {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() == tracing::Level::WARN
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut visitor = BootWarningVisitor(Vec::new());
        event.record(&mut visitor);
        self.0.lock().unwrap().push(visitor.0.join(" "));
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

/// #1036/#1015 review: the legacy handler answers with a tonic `Status`,
/// which cannot carry the Core typed `BOOT_DID_NOT_EXECUTE` code, so the
/// control plane terminalises the create as a generic failure and releases
/// the still-`Pending`, unobserved boot volume. The create path must
/// therefore compensate on a boot failure: delete the VMM and unwind the
/// prepared disk/NIC so no legacy VM or handle outlives the volume row the
/// CP just detached. (The production create path is Core-managed and
/// carries the typed code; this is the non-production legacy lane.)
#[tokio::test]
async fn create_vm_boot_failure_compensates_and_leaves_no_vm_or_handles() {
    let dir = tempfile::tempdir().unwrap();
    let stord_socket = dir.path().join("stord.sock");
    let nwd_socket = dir.path().join("nwd.sock");
    let opens = StordOpenLog::default();
    {
        let opens = opens.clone();
        let uds = tokio::net::UnixListener::bind(&stord_socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        MockStord {
                            opens,
                            ..Default::default()
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }
    let tracker = CleanupTracker::default();
    {
        let tracker = tracker.clone();
        let uds = tokio::net::UnixListener::bind(&nwd_socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                        MockCleanupNwd {
                            tracker,
                            fail_attach: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let cache = Arc::new(tokio::sync::Mutex::new(cache));
    let authority = MockLeaseAuthority::granting(5);
    let manager = crate::volume_lease_client::VolumeLeaseManager::new(
        authority.clone(),
        Arc::new(crate::volume_lease_client::StordLeaseWitness::new(
            stord_socket.clone(),
        )),
        "node-1",
        cache.clone(),
        None,
    );
    let adapter = Arc::new(MockCloudHypervisorAdapter::default());
    *adapter.boot_did_not_execute.lock().unwrap() = true;
    let server = AgentServer::new(
        cache.clone(),
        VmRuntime::new(adapter.clone()),
        stord_socket,
        nwd_socket,
        None,
        dir.path().to_path_buf(),
    )
    .with_volume_leases(manager);

    let spec_json = r#"{"name":"vm-boot-fail","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","desired_state":"Running","disks":[{"volume_id":"vol-boot","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}],"nics":[{"network_id":"net-1","mac_address":"00:00:00:00:00:01","ip_address":"10.0.0.2"}]}"#;
    let error = proto::lifecycle_service_server::LifecycleService::create_vm(
        &server,
        Request::new(proto::CreateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: "vm-boot-fail".to_string(),
                vm_spec_json: spec_json.as_bytes().to_vec(),
            }),
        }),
    )
    .await
    .expect_err("a failed boot must fail the create");
    assert_eq!(error.code(), tonic::Code::Internal);
    assert!(
        error.message().contains("boot failed"),
        "the failure must name the boot step: {}",
        error.message()
    );
    assert!(
        error
            .message()
            .contains("BOOT_DID_NOT_EXECUTE: guest execution was not observed"),
        "the tonic status must carry the stable typed code and wording: {}",
        error.message()
    );
    assert_eq!(
        adapter.start_calls.lock().unwrap().as_slice(),
        ["vm-boot-fail"],
        "the create must have attempted the boot"
    );

    assert!(
        server.vm_runtime.list().await.is_empty(),
        "the failed boot must not leave a runtime VM record"
    );
    assert!(
        !adapter.vms.lock().unwrap().contains_key("vm-boot-fail"),
        "the compensating delete must remove the adapter VM"
    );
    assert_eq!(
        tracker.detached_nics.lock().unwrap().as_slice(),
        ["vm-boot-fail-net-1::net-1".to_string()],
        "the attached NIC must be detached"
    );
    assert_eq!(
        opens.detaches.lock().unwrap().as_slice(),
        [("vol-boot".to_string(), "vm-boot-fail".to_string())],
        "the attached disk must be detached"
    );
    assert_eq!(
        opens.closes.lock().unwrap().as_slice(),
        [("vol-boot".to_string(), "handle-1".to_string())],
        "its session must be closed"
    );
    assert_eq!(
        authority.releases.lock().unwrap().as_slice(),
        [("vol-boot".to_string(), 5, "vm_delete".to_string())],
        "the lease is released after the confirmed close"
    );
    let cache = cache.lock().await;
    assert!(cache.volume_handles.is_empty());
    assert!(cache.vm_attachment_state("vm-boot-fail").is_none());
    assert!(
        cache.get_fragment("vm", "vm-boot-fail").is_none(),
        "compensated create must drop the fragment"
    );
    assert!(
        cache.vm_power_state_evidence("vm-boot-fail").is_none(),
        "compensated create must not leave power evidence"
    );
}

/// #1036/#1015 review: when the compensating VMM delete fails, the VMM may
/// still be alive. Detaching its storage or releasing its lease would be
/// unsafe, so the create retains the prepared resources for explicit
/// cleanup and logs BOTH the boot and cleanup errors. The original boot
/// failure remains the RPC error (the cleanup error is never substituted or
/// swallowed).
#[tokio::test]
async fn create_vm_boot_failure_retains_resources_when_compensating_delete_fails() {
    let h = boot_failure_harness(true).await;
    let warnings = BootWarningLog::default();
    let _guard = tracing::subscriber::set_default(warnings.clone());
    // Parallel tests install/remove thread-local subscribers; rebuild the
    // callsite interest cache so the first WARN at a shared callsite is not
    // left disabled by a racing rebuild.
    tracing::callsite::rebuild_interest_cache();

    let error = proto::lifecycle_service_server::LifecycleService::create_vm(
        &h.server,
        Request::new(running_boot_failure_request()),
    )
    .await
    .expect_err("a failed boot must fail the create");
    assert_eq!(error.code(), tonic::Code::Internal);
    assert!(
        error.message().contains("boot failed"),
        "the RPC error must be the original boot failure: {}",
        error.message()
    );
    assert_eq!(
        h.adapter.start_calls.lock().unwrap().as_slice(),
        ["vm-boot-fail"],
        "the create must have attempted the boot"
    );
    assert!(
        h.adapter.vms.lock().unwrap().contains_key("vm-boot-fail"),
        "a failed compensating delete must leave the VMM for explicit cleanup"
    );

    // Nothing may be detached/released while the VMM's liveness is
    // unproven.
    assert!(
        h.tracker.detached_nics.lock().unwrap().is_empty(),
        "no NIC may be detached from a possibly-live VMM"
    );
    assert!(
        h.opens.detaches.lock().unwrap().is_empty(),
        "no disk may be detached from a possibly-live VMM"
    );
    assert!(
        h.opens.closes.lock().unwrap().is_empty(),
        "no stord session may be closed while the VMM may own it"
    );
    assert!(
        h.authority.releases.lock().unwrap().is_empty(),
        "no lease may be released while the VMM may still write the volume"
    );
    let cache = h.server.cache.lock().await;
    assert!(
        !cache.volume_handles.is_empty(),
        "the retained attachment must still be recorded"
    );
    assert!(
        cache.vm_attachment_state("vm-boot-fail").is_some(),
        "the retained VM attachment must stay visible for cleanup"
    );
    let evidence = cache
        .vm_power_state_evidence("vm-boot-fail")
        .expect("retained failed create keeps power evidence");
    assert_eq!(evidence.desired_power_state, "running");
    assert_eq!(
        evidence.observed_power_state, "failed",
        "a failed boot must fail closed at the NMI gate"
    );
    drop(cache);

    let logs = warnings.0.lock().unwrap().clone();
    // The shared "vm created but boot failed" callsite can be left
    // disabled by another parallel test's interest-cache rebuild, so the
    // retention warning (unique to this path) is the reliable witness:
    // it carries both the boot error and the cleanup error.
    assert!(
        logs.iter()
            .any(|line| line.contains("could not delete the VMM")
                && line.contains("boot_error=")
                && line.contains("forced start failure (fail_start knob)")
                && line.contains("forced delete failure (fail_delete knob)")),
        "the boot and cleanup errors must be logged distinctly, not swallowed: {logs:?}"
    );
}

#[tokio::test]
async fn lifecycle_stale_generation_rejected() {
    let server = test_server();
    let mut cache = server.cache.lock().await;
    seed_vm_fragment_generation(&mut cache, "vm-1", "10");
    drop(cache);

    let req = proto::StartVmRequest {
        meta: Some(test_meta("9")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
    };
    let resp =
        proto::lifecycle_service_server::LifecycleService::start_vm(&server, Request::new(req))
            .await;
    assert_eq!(resp.unwrap_err().code(), tonic::Code::FailedPrecondition);
}

#[tokio::test]
async fn reboot_vm_success() {
    let server = test_server();
    let vm_spec_json = r#"{"name":"vm-1","cpus":2,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
    let create_req = proto::CreateVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm: Some(proto::VmMutationSpec {
            vm_id: "vm-1".to_string(),
            vm_spec_json: vm_spec_json.as_bytes().to_vec(),
        }),
    };
    let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
        &server,
        Request::new(create_req),
    )
    .await;
    assert!(resp.is_ok());

    let reboot_req = proto::RebootVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        force: false,
    };
    let resp = proto::lifecycle_service_server::LifecycleService::reboot_vm(
        &server,
        Request::new(reboot_req),
    )
    .await;
    assert!(resp.is_ok());
    assert_eq!(
        server.vm_runtime.get("vm-1").await.unwrap().runtime_status,
        "Running"
    );
}

#[tokio::test]
async fn acknowledge_generation_matches() {
    let server = test_server();
    let mut cache = server.cache.lock().await;
    seed_vm_fragment_generation(&mut cache, "vm-1", "5");
    drop(cache);

    let req = proto::AcknowledgeDesiredStateVersionRequest {
        meta: Some(test_meta("5")),
        node_id: "node-1".to_string(),
        fragment_kind: "vm".to_string(),
        fragment_id: "vm-1".to_string(),
        observed_generation: "5".to_string(),
        apply_status: "ok".to_string(),
    };
    let resp =
        proto::reconcile_service_server::ReconcileService::acknowledge_desired_state_version(
            &server,
            Request::new(req),
        )
        .await;
    assert!(resp.is_ok());
}

#[tokio::test]
async fn acknowledge_generation_mismatch() {
    let server = test_server();
    let mut cache = server.cache.lock().await;
    cache.observe_generation("vm", "vm-1", "5");
    drop(cache);

    let req = proto::AcknowledgeDesiredStateVersionRequest {
        meta: Some(test_meta("4")),
        node_id: "node-1".to_string(),
        fragment_kind: "vm".to_string(),
        fragment_id: "vm-1".to_string(),
        observed_generation: "4".to_string(),
        apply_status: "ok".to_string(),
    };
    let resp =
        proto::reconcile_service_server::ReconcileService::acknowledge_desired_state_version(
            &server,
            Request::new(req),
        )
        .await;
    assert_eq!(resp.unwrap_err().code(), tonic::Code::FailedPrecondition);
}

/// Shared log of the `open_volume` RPCs the mock stord received:
/// `(volume_id, backend_class, locator)` per call, in call order — so
/// tests can pin the backend class and locator the agent threads into
/// its opens (#379 PR 1; the locator joins in PR 2 to pin that
/// populating the class does NOT change the locator default).
/// `open_options` records each call's options map at the same index
/// (#513 PR 1: the create handler's sized open — `size_bytes` — is
/// pinned there). #522 PR 1 adds the delete-carrier pins:
/// `closes`/`destroys` record the `close_volume`/`destroy_volume`
/// calls, and `events` records the interleaved order of opens,
/// closes, and destroys so the close→destroy sequence of the
/// `delete_volume` handler can be pinned. #540 adds `clones`: the
/// `prepare_clone` calls as `(source_volume_id, clone_name)` — the
/// clone target id the agent threads (the whole basis of the
/// carrier-locator dest) — plus its `prepare_clone:{id}` event.
#[derive(Clone, Default)]
struct StordOpenLog {
    opens: Arc<std::sync::Mutex<Vec<(String, String, String)>>>,
    /// E07.3: the lease grant on each `open_volume` call, index-aligned
    /// with `opens`. `None` is the historical no-lease open every
    /// non-`nfs` class must keep sending.
    open_leases: Arc<std::sync::Mutex<Vec<Option<chv_stord_api::chv_stord_api::VolumeLeaseGrant>>>>,
    /// E07.3: the export-witness releases the agent issued, in call order.
    lease_releases:
        Arc<std::sync::Mutex<Vec<chv_stord_api::chv_stord_api::ReleaseVolumeLeaseRequest>>>,
    open_options: Arc<std::sync::Mutex<Vec<std::collections::HashMap<String, String>>>>,
    /// E09: the `standby` flag on each `open_volume` call, index-aligned
    /// with `opens`, so a test can pin that a prepared disk never asks
    /// stord for a write open (and an ordinary disk never asks for
    /// standby).
    open_standby: Arc<std::sync::Mutex<Vec<bool>>>,
    closes: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    destroys: Arc<std::sync::Mutex<Vec<(String, String, String)>>>,
    /// E07.2c: the options map on each `destroy_volume` call,
    /// index-aligned with `destroys`, so the delete carrier's export
    /// identity (and the empty map every other class sends) can be
    /// pinned.
    destroy_options: Arc<std::sync::Mutex<Vec<std::collections::HashMap<String, String>>>>,
    clones: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    /// #990: `stat_volume` calls as `(volume_id, backend_class, locator)`.
    stats: Arc<std::sync::Mutex<Vec<(String, String, String)>>>,
    /// #990: the facts the next `stat_volume` reports. Default absent.
    stat_response: Arc<std::sync::Mutex<(bool, bool, u64)>>,
    /// #990: when set, `stat_volume` answers a retryable transport error
    /// so the agent-level mapping can be pinned.
    stat_transport_error: Arc<std::sync::atomic::AtomicBool>,
    events: Arc<std::sync::Mutex<Vec<String>>>,
    /// When set, `attach_volume_to_vm` answers RPC-OK with an in-band
    /// error, the way stord reports a backend attach failure (#711).
    fail_attach: Arc<std::sync::atomic::AtomicBool>,
    /// Durable session rows `list_volume_sessions` reports. Empty by
    /// default; a test seeds an orphan to pin the volume-delete sweep.
    sessions: Arc<std::sync::Mutex<Vec<chv_stord_api::chv_stord_api::VolumeSession>>>,
    /// Unwind coverage: detaches the agent issued, as
    /// `(volume_id, vm_id)`.
    detaches: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    /// When set, `open_volume` for this volume id answers RPC-OK with an
    /// in-band error, modelling a backend open failure after the CP grant
    /// committed.
    fail_open: Arc<std::sync::Mutex<Option<String>>>,
    /// When set, the next `close_volume` answers an in-band error with
    /// this code and leaves the session row in place. Consumed on use, so
    /// a retry sees stord's normal success.
    fail_next_close: Arc<std::sync::Mutex<Option<String>>>,
    /// #978: when set, the next `prepare_snapshot` answers RPC-OK with
    /// this in-band `(error_code, human_summary)` refusal instead of
    /// success. Consumed on use, so one test can play a refusal then the
    /// normal success.
    prepare_snapshot_refusal: Arc<std::sync::Mutex<Option<(String, String)>>>,
    /// #978: same shape for `prepare_clone`.
    prepare_clone_refusal: Arc<std::sync::Mutex<Option<(String, String)>>>,
    /// #980: same shape for `restore_snapshot`, so a test can pin that a
    /// refused rollback is not acked `ok`.
    restore_snapshot_refusal: Arc<std::sync::Mutex<Option<(String, String)>>>,
    /// #980: same shape for `delete_snapshot`.
    delete_snapshot_refusal: Arc<std::sync::Mutex<Option<(String, String)>>>,
    /// #959: invocation counters for the copy RPCs, so replay tests can
    /// prove a duplicate dispatch never reaches stord.
    prepare_snapshot_calls: Arc<std::sync::atomic::AtomicUsize>,
    prepare_clone_calls: Arc<std::sync::atomic::AtomicUsize>,
    restore_snapshot_calls: Arc<std::sync::atomic::AtomicUsize>,
    /// #959: test gate held by a copy RPC so a test can observe a genuinely
    /// live handler and then release it or drop the handler future.
    copy_gate: Arc<CopyGate>,
}

/// #959: coordinates the mock copy RPCs with the replay tests. Zero
/// initial permits: `started` is incremented by a copy RPC and consumed by
/// the test; `release` is incremented by the test to let the copy finish.
struct CopyGate {
    block: std::sync::atomic::AtomicBool,
    started: tokio::sync::Semaphore,
    release: tokio::sync::Semaphore,
}

impl Default for CopyGate {
    fn default() -> Self {
        Self {
            block: std::sync::atomic::AtomicBool::new(false),
            started: tokio::sync::Semaphore::new(0),
            release: tokio::sync::Semaphore::new(0),
        }
    }
}

#[derive(Default)]
struct MockStord {
    opens: StordOpenLog,
    /// #1208: when true, import_image drains the stream and returns a
    /// permissive success so agent-side trailing-message rejection can be
    /// pinned even with an over-permissive stord peer.
    image_upload_permissive: Arc<std::sync::atomic::AtomicBool>,
    image_upload_observed: Arc<std::sync::Mutex<Vec<String>>>,
}

impl MockStord {
    /// #959: optionally hold the copy RPC open so a test can observe a
    /// live handler and then release it (or abort the handler future).
    async fn hold_copy_gate(&self) {
        if self
            .opens
            .copy_gate
            .block
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            self.opens.copy_gate.started.add_permits(1);
            let permit = self
                .opens
                .copy_gate
                .release
                .acquire()
                .await
                .expect("the copy-release semaphore is never closed");
            permit.forget();
        }
    }
}

#[tonic::async_trait]
impl chv_stord_api::chv_stord_api::storage_service_server::StorageService for MockStord {
    async fn import_image(
        &self,
        req: Request<tonic::Streaming<chv_stord_api::chv_stord_api::ImportImageRequest>>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::ImportImageResponse>, Status> {
        let mut stream = req.into_inner();
        let mut observed = Vec::new();
        while let Some(message) = stream.message().await? {
            let tag = match message.payload {
                Some(chv_stord_api::chv_stord_api::import_image_request::Payload::Start(_)) => {
                    "start"
                }
                Some(chv_stord_api::chv_stord_api::import_image_request::Payload::Chunk(_)) => {
                    "chunk"
                }
                Some(chv_stord_api::chv_stord_api::import_image_request::Payload::Finish(_)) => {
                    "finish"
                }
                None => "none",
            };
            observed.push(tag.to_string());
        }
        *self
            .image_upload_observed
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = observed;
        if !self
            .image_upload_permissive
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(Status::unimplemented(""));
        }
        Ok(Response::new(
            chv_stord_api::chv_stord_api::ImportImageResponse {
                result: Some(chv_stord_api::chv_stord_api::Result {
                    status: "ok".to_string(),
                    error_code: String::new(),
                    human_summary: "ok".to_string(),
                }),
                image_id: "img-1".to_string(),
                format: "qcow2".to_string(),
                size_bytes: 64,
                sha256: format!("sha256:{}", "a".repeat(64)),
                absolute_path: "/tmp/img-1.qcow2".to_string(),
                replayed: false,
            },
        ))
    }

    async fn delete_image(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::DeleteImageRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::DeleteImageResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    // E08: the offline copy RPCs are not exercised by these mocks; the
    // agent carrier has its own suite.
    async fn copy_volume(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::CopyVolumeRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::CopyVolumeResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn get_volume_copy_status(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::GetVolumeCopyStatusRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::GetVolumeCopyStatusResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn cancel_volume_copy(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::CancelVolumeCopyRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn commit_volume_copy(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::CommitVolumeCopyRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::CommitVolumeCopyResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn destroy_volume_copy(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::DestroyVolumeCopyRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn list_volume_sessions(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::ListVolumeSessionsRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::ListVolumeSessionsResponse>, Status> {
        Ok(Response::new(
            chv_stord_api::chv_stord_api::ListVolumeSessionsResponse {
                sessions: self.opens.sessions.lock().unwrap().clone(),
            },
        ))
    }

    async fn open_volume(
        &self,
        req: Request<chv_stord_api::chv_stord_api::OpenVolumeRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::OpenVolumeResponse>, Status> {
        let inner = req.into_inner();
        // #379 PR 1: record the backend class the agent threaded into
        // this open so the class-plumbing tests can pin it; PR 2 adds
        // the locator for the same reason. #513 PR 1 adds the options
        // map (index-aligned with `opens`) so the create handler's
        // sized open can be pinned.
        if self
            .opens
            .fail_open
            .lock()
            .unwrap()
            .as_deref()
            .is_some_and(|volume_id| volume_id == inner.volume_id)
        {
            return Ok(Response::new(
                chv_stord_api::chv_stord_api::OpenVolumeResponse {
                    result: Some(chv_stord_api::chv_stord_api::Result {
                        status: "error".to_string(),
                        error_code: "open_failed".to_string(),
                        human_summary: "simulated backend open failure".to_string(),
                    }),
                    volume_id: inner.volume_id,
                    attachment_handle: String::new(),
                    export_kind: String::new(),
                    export_path: String::new(),
                },
            ));
        }
        self.opens
            .open_leases
            .lock()
            .unwrap()
            .push(inner.lease.clone());
        self.opens.open_options.lock().unwrap().push(
            inner
                .backend
                .as_ref()
                .map(|b| b.options.clone())
                .unwrap_or_default(),
        );
        self.opens.open_standby.lock().unwrap().push(inner.standby);
        self.opens.opens.lock().unwrap().push((
            inner.volume_id.clone(),
            inner
                .backend
                .as_ref()
                .map(|b| b.backend_class.clone())
                .unwrap_or_default(),
            inner
                .backend
                .as_ref()
                .map(|b| b.locator.clone())
                .unwrap_or_default(),
        ));
        self.opens
            .events
            .lock()
            .unwrap()
            .push(format!("open:{}", inner.volume_id));
        Ok(Response::new(
            chv_stord_api::chv_stord_api::OpenVolumeResponse {
                result: Some(chv_stord_api::chv_stord_api::Result {
                    status: "ok".to_string(),
                    error_code: "".to_string(),
                    human_summary: "".to_string(),
                }),
                volume_id: inner.volume_id,
                attachment_handle: "handle-1".to_string(),
                export_kind: "".to_string(),
                export_path: "".to_string(),
            },
        ))
    }

    async fn attach_volume_to_vm(
        &self,
        req: Request<chv_stord_api::chv_stord_api::AttachVolumeToVmRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::AttachVolumeToVmResponse>, Status> {
        let inner = req.into_inner();
        if self
            .opens
            .fail_attach
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Ok(Response::new(
                chv_stord_api::chv_stord_api::AttachVolumeToVmResponse {
                    result: Some(chv_stord_api::chv_stord_api::Result {
                        status: "error".to_string(),
                        error_code: "attach_failed".to_string(),
                        human_summary: "simulated backend attach failure".to_string(),
                    }),
                    volume_id: inner.volume_id,
                    vm_id: inner.vm_id,
                    export_kind: "".to_string(),
                    export_path: "".to_string(),
                },
            ));
        }
        Ok(Response::new(
            chv_stord_api::chv_stord_api::AttachVolumeToVmResponse {
                result: Some(chv_stord_api::chv_stord_api::Result {
                    status: "ok".to_string(),
                    error_code: "".to_string(),
                    human_summary: "".to_string(),
                }),
                volume_id: inner.volume_id,
                vm_id: inner.vm_id,
                export_kind: "".to_string(),
                export_path: "".to_string(),
            },
        ))
    }

    async fn create_volume(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::CreateVolumeRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::CreateVolumeResponse>, Status> {
        Err(Status::unimplemented(""))
    }
    async fn close_volume(
        &self,
        req: Request<chv_stord_api::chv_stord_api::CloseVolumeRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        // #522 PR 1: record the close so the delete-carrier tests
        // can pin the close→destroy ordering and the handle the
        // agent threaded (the cached handle, not a fabricated one).
        let inner = req.into_inner();
        self.opens
            .closes
            .lock()
            .unwrap()
            .push((inner.volume_id.clone(), inner.attachment_handle.clone()));
        if let Some(code) = self.opens.fail_next_close.lock().unwrap().take() {
            return Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "error".to_string(),
                error_code: code,
                human_summary: "simulated close failure".to_string(),
            }));
        }
        self.opens.sessions.lock().unwrap().retain(|s| {
            !(s.volume_id == inner.volume_id && s.attachment_handle == inner.attachment_handle)
        });
        self.opens
            .events
            .lock()
            .unwrap()
            .push(format!("close:{}", inner.volume_id));
        Ok(Response::new(chv_stord_api::chv_stord_api::Result {
            status: "ok".to_string(),
            error_code: "".to_string(),
            human_summary: "".to_string(),
        }))
    }

    // E07.3: record the witness release so tests can pin that the agent
    // releases it only after the CP row and with the cached epoch.
    async fn release_volume_lease(
        &self,
        req: Request<chv_stord_api::chv_stord_api::ReleaseVolumeLeaseRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        self.opens
            .lease_releases
            .lock()
            .unwrap()
            .push(req.into_inner());
        Ok(Response::new(chv_stord_api::chv_stord_api::Result {
            status: "ok".to_string(),
            error_code: "".to_string(),
            human_summary: "".to_string(),
        }))
    }
    async fn destroy_volume(
        &self,
        req: Request<chv_stord_api::chv_stord_api::DestroyVolumeRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        // #522 PR 1: record the destroy so the delete-carrier tests
        // can pin the DP4 carrier locator and class the agent
        // threaded, and the close→destroy ordering.
        let inner = req.into_inner();
        let (class, locator) = inner
            .backend
            .as_ref()
            .map(|b| (b.backend_class.clone(), b.locator.clone()))
            .unwrap_or_default();
        self.opens.destroy_options.lock().unwrap().push(
            inner
                .backend
                .as_ref()
                .map(|b| b.options.clone())
                .unwrap_or_default(),
        );
        self.opens.destroys.lock().unwrap().push((
            inner.volume_id.clone(),
            class.clone(),
            locator.clone(),
        ));
        self.opens
            .events
            .lock()
            .unwrap()
            .push(format!("destroy:{}", inner.volume_id));
        Ok(Response::new(chv_stord_api::chv_stord_api::Result {
            status: "ok".to_string(),
            error_code: "".to_string(),
            human_summary: "".to_string(),
        }))
    }

    async fn stat_volume(
        &self,
        req: Request<chv_stord_api::chv_stord_api::StatVolumeRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::StatVolumeResponse>, Status> {
        let inner = req.into_inner();
        self.opens.stats.lock().unwrap().push((
            inner.volume_id.clone(),
            inner.backend_class.clone(),
            inner.locator.clone(),
        ));
        if self
            .opens
            .stat_transport_error
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(Status::unavailable("simulated stord transport failure"));
        }
        let (exists, part_in_flight, size_bytes) = *self.opens.stat_response.lock().unwrap();
        Ok(Response::new(
            chv_stord_api::chv_stord_api::StatVolumeResponse {
                result: Some(chv_stord_api::chv_stord_api::Result {
                    status: "ok".to_string(),
                    error_code: "".to_string(),
                    human_summary: "".to_string(),
                }),
                exists,
                part_in_flight,
                size_bytes,
            },
        ))
    }

    async fn get_volume_health(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::VolumeHealthRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::VolumeHealthResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn detach_volume_from_vm(
        &self,
        req: Request<chv_stord_api::chv_stord_api::DetachVolumeFromVmRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        // #533: ok (not unimplemented) so the attach→detach→delete
        // lifecycle test can drive the detach between the open and
        // the destroy — recorded in the event log to pin the
        // interleaving.
        let inner = req.into_inner();
        self.opens
            .detaches
            .lock()
            .unwrap()
            .push((inner.volume_id.clone(), inner.vm_id.clone()));
        self.opens
            .events
            .lock()
            .unwrap()
            .push(format!("detach:{}", inner.volume_id));
        Ok(Response::new(chv_stord_api::chv_stord_api::Result {
            status: "ok".to_string(),
            error_code: "".to_string(),
            human_summary: "".to_string(),
        }))
    }

    async fn resize_volume(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::ResizeVolumeRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn prepare_snapshot(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::PrepareSnapshotRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        self.opens
            .prepare_snapshot_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.hold_copy_gate().await;
        if let Some((error_code, human_summary)) =
            self.opens.prepare_snapshot_refusal.lock().unwrap().take()
        {
            return Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "error".to_string(),
                error_code,
                human_summary,
            }));
        }
        Ok(Response::new(chv_stord_api::chv_stord_api::Result {
            status: "ok".to_string(),
            error_code: "".to_string(),
            human_summary: "".to_string(),
        }))
    }

    async fn prepare_clone(
        &self,
        req: Request<chv_stord_api::chv_stord_api::PrepareCloneRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        self.opens
            .prepare_clone_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.hold_copy_gate().await;
        if let Some((error_code, human_summary)) =
            self.opens.prepare_clone_refusal.lock().unwrap().take()
        {
            return Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "error".to_string(),
                error_code,
                human_summary,
            }));
        }
        // #540: record the clone so the clone lifecycle test can pin
        // the (source, target) pair the agent threaded — the target
        // id IS the clone name stord materializes the carrier
        // locator `{clone_id}.img` for.
        let inner = req.into_inner();
        self.opens
            .clones
            .lock()
            .unwrap()
            .push((inner.volume_id.clone(), inner.clone_name.clone()));
        self.opens
            .events
            .lock()
            .unwrap()
            .push(format!("prepare_clone:{}", inner.clone_name));
        Ok(Response::new(chv_stord_api::chv_stord_api::Result {
            status: "ok".to_string(),
            error_code: "".to_string(),
            human_summary: "".to_string(),
        }))
    }

    async fn restore_snapshot(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::RestoreSnapshotRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        self.opens
            .restore_snapshot_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.hold_copy_gate().await;
        if let Some((error_code, human_summary)) =
            self.opens.restore_snapshot_refusal.lock().unwrap().take()
        {
            return Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "error".to_string(),
                error_code,
                human_summary,
            }));
        }
        Ok(Response::new(chv_stord_api::chv_stord_api::Result {
            status: "ok".to_string(),
            error_code: "".to_string(),
            human_summary: "".to_string(),
        }))
    }

    async fn delete_snapshot(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::DeleteSnapshotRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        if let Some((error_code, human_summary)) =
            self.opens.delete_snapshot_refusal.lock().unwrap().take()
        {
            return Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "error".to_string(),
                error_code,
                human_summary,
            }));
        }
        Ok(Response::new(chv_stord_api::chv_stord_api::Result {
            status: "ok".to_string(),
            error_code: "".to_string(),
            human_summary: "".to_string(),
        }))
    }

    async fn stat_snapshot(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::StatSnapshotRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::StatSnapshotResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn set_device_policy(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::SetDevicePolicyRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }
    async fn trigger_disk_migration(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::TriggerDiskMigrationRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::TriggerDiskMigrationResponse>, Status> {
        Err(Status::unimplemented(""))
    }
    async fn get_disk_migration_status(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::GetDiskMigrationStatusRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::GetDiskMigrationStatusResponse>, Status>
    {
        Err(Status::unimplemented(""))
    }
    async fn resume_disk_migration(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::ResumeDiskMigrationRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::ResumeDiskMigrationResponse>, Status> {
        Err(Status::unimplemented(""))
    }
}

#[derive(Clone, Default)]
struct CleanupTracker {
    detached_volumes: Arc<std::sync::Mutex<Vec<String>>>,
    closed_volumes: Arc<std::sync::Mutex<Vec<String>>>,
    detached_nics: Arc<std::sync::Mutex<Vec<String>>>,
    /// `(network_id, mtu)` for every ensured topology request.
    topology_mtus: Arc<std::sync::Mutex<Vec<(String, u32)>>>,
}

struct MockCleanupStord {
    tracker: CleanupTracker,
}

#[tonic::async_trait]
impl chv_stord_api::chv_stord_api::storage_service_server::StorageService for MockCleanupStord {
    async fn import_image(
        &self,
        _req: Request<tonic::Streaming<chv_stord_api::chv_stord_api::ImportImageRequest>>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::ImportImageResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn delete_image(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::DeleteImageRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::DeleteImageResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    // E08: the offline copy RPCs are not exercised by these mocks; the
    // agent carrier has its own suite.
    async fn copy_volume(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::CopyVolumeRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::CopyVolumeResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn get_volume_copy_status(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::GetVolumeCopyStatusRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::GetVolumeCopyStatusResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn cancel_volume_copy(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::CancelVolumeCopyRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn commit_volume_copy(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::CommitVolumeCopyRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::CommitVolumeCopyResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn destroy_volume_copy(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::DestroyVolumeCopyRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn list_volume_sessions(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::ListVolumeSessionsRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::ListVolumeSessionsResponse>, Status> {
        Ok(Response::new(
            chv_stord_api::chv_stord_api::ListVolumeSessionsResponse { sessions: vec![] },
        ))
    }

    async fn open_volume(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::OpenVolumeRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::OpenVolumeResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn attach_volume_to_vm(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::AttachVolumeToVmRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::AttachVolumeToVmResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn create_volume(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::CreateVolumeRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::CreateVolumeResponse>, Status> {
        Err(Status::unimplemented(""))
    }
    async fn close_volume(
        &self,
        req: Request<chv_stord_api::chv_stord_api::CloseVolumeRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        self.tracker
            .closed_volumes
            .lock()
            .unwrap()
            .push(req.into_inner().volume_id);
        Ok(Response::new(chv_stord_api::chv_stord_api::Result {
            status: "ok".to_string(),
            error_code: "".to_string(),
            human_summary: "".to_string(),
        }))
    }

    // No cleanup test installs a volume lease manager, so the agent's
    // explicit release path never reaches this mock. A call here would
    // mean the VM-delete cleanup started releasing authority it never
    // acquired.
    async fn release_volume_lease(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::ReleaseVolumeLeaseRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }
    // #522 PR 1: not driven by the cleanup tests (VM delete stops
    // at close, by design — the reclaim primitive is the
    // delete-volume carrier's, not the VM-delete path's).
    async fn destroy_volume(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::DestroyVolumeRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn stat_volume(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::StatVolumeRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::StatVolumeResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn get_volume_health(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::VolumeHealthRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::VolumeHealthResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn detach_volume_from_vm(
        &self,
        req: Request<chv_stord_api::chv_stord_api::DetachVolumeFromVmRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        self.tracker
            .detached_volumes
            .lock()
            .unwrap()
            .push(req.into_inner().volume_id);
        Ok(Response::new(chv_stord_api::chv_stord_api::Result {
            status: "ok".to_string(),
            error_code: "".to_string(),
            human_summary: "".to_string(),
        }))
    }

    async fn resize_volume(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::ResizeVolumeRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn prepare_snapshot(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::PrepareSnapshotRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn prepare_clone(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::PrepareCloneRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn restore_snapshot(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::RestoreSnapshotRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn delete_snapshot(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::DeleteSnapshotRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn stat_snapshot(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::StatSnapshotRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::StatSnapshotResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn set_device_policy(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::SetDevicePolicyRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }
    async fn trigger_disk_migration(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::TriggerDiskMigrationRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::TriggerDiskMigrationResponse>, Status> {
        Err(Status::unimplemented(""))
    }
    async fn get_disk_migration_status(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::GetDiskMigrationStatusRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::GetDiskMigrationStatusResponse>, Status>
    {
        Err(Status::unimplemented(""))
    }
    async fn resume_disk_migration(
        &self,
        _req: Request<chv_stord_api::chv_stord_api::ResumeDiskMigrationRequest>,
    ) -> Result<Response<chv_stord_api::chv_stord_api::ResumeDiskMigrationResponse>, Status> {
        Err(Status::unimplemented(""))
    }
}

struct MockCleanupNwd {
    tracker: CleanupTracker,
    /// When true, `attach_vm_nic` answers an in-band error; a create
    /// test uses this to drive the shared unwind after the disk phase.
    fail_attach: Arc<std::sync::atomic::AtomicBool>,
}

#[tonic::async_trait]
impl chv_nwd_api::chv_nwd_api::network_service_server::NetworkService for MockCleanupNwd {
    async fn list_namespace_state(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::ListNamespaceStateRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::ListNamespaceStateResponse>, Status> {
        Ok(Response::new(
            chv_nwd_api::chv_nwd_api::ListNamespaceStateResponse { items: vec![] },
        ))
    }

    async fn ensure_network_topology(
        &self,
        req: Request<chv_nwd_api::chv_nwd_api::EnsureNetworkTopologyRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
        let inner = req.into_inner();
        if let Some(topology) = inner.topology {
            self.tracker
                .topology_mtus
                .lock()
                .unwrap()
                .push((topology.network_id, topology.mtu));
        }
        Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
            status: "ok".to_string(),
            error_code: String::new(),
            human_summary: String::new(),
        }))
    }

    async fn delete_network_topology(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::DeleteNetworkTopologyRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn get_network_health(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::NetworkHealthRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::NetworkHealthResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn attach_vm_nic(
        &self,
        req: Request<chv_nwd_api::chv_nwd_api::AttachVmNicRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::AttachVmNicResponse>, Status> {
        if self.fail_attach.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(Response::new(
                chv_nwd_api::chv_nwd_api::AttachVmNicResponse {
                    result: Some(chv_nwd_api::chv_nwd_api::Result {
                        status: "error".to_string(),
                        error_code: "attach_failed".to_string(),
                        human_summary: "simulated NIC attach failure".to_string(),
                    }),
                    namespace_handle: String::new(),
                    tap_handle: String::new(),
                    tap_created: false,
                },
            ));
        }
        let network_id = req
            .into_inner()
            .nic
            .map(|nic| nic.network_id)
            .unwrap_or_default();
        Ok(Response::new(
            chv_nwd_api::chv_nwd_api::AttachVmNicResponse {
                result: Some(chv_nwd_api::chv_nwd_api::Result {
                    status: "ok".to_string(),
                    error_code: "".to_string(),
                    human_summary: "".to_string(),
                }),
                namespace_handle: format!("ns-{network_id}"),
                tap_handle: format!("tap-{network_id}"),
                tap_created: true,
            },
        ))
    }

    async fn detach_vm_nic(
        &self,
        req: Request<chv_nwd_api::chv_nwd_api::DetachVmNicRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
        let nic_id = req.into_inner().nic_id;
        self.tracker.detached_nics.lock().unwrap().push(nic_id);
        Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
            status: "ok".to_string(),
            error_code: "".to_string(),
            human_summary: "".to_string(),
        }))
    }

    async fn set_firewall_policy(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::SetFirewallPolicyRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn set_nat_policy(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::SetNatPolicyRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn ensure_dhcp_scope(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::EnsureDhcpScopeRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn ensure_dns_scope(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::EnsureDnsScopeRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn expose_service(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::ExposeServiceRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn withdraw_service_exposure(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::WithdrawServiceExposureRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn update_overlay(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::UpdateOverlayRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::UpdateOverlayResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn update_security_policy(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::SecurityPolicy>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::UpdateSecurityPolicyResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn update_rate_limit(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::RateLimitPolicy>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::UpdateRateLimitResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn get_overlay_status(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::GetOverlayStatusRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::OverlayStatus>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn get_fabric_identity(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::GetFabricIdentityRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::FabricIdentityResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn send_gratuitous_arp(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::SendGratuitousArpRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::SendGratuitousArpResponse>, Status> {
        Err(Status::unimplemented(""))
    }
}

#[tokio::test]
async fn delete_vm_cleans_up_storage_and_network_resources() {
    let dir = tempfile::tempdir().unwrap();
    let stord_socket = dir.path().join("cleanup-stord.sock");
    let nwd_socket = dir.path().join("cleanup-nwd.sock");
    let tracker = CleanupTracker::default();

    {
        let tracker = tracker.clone();
        let uds = tokio::net::UnixListener::bind(&stord_socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        MockCleanupStord { tracker },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    {
        let tracker = tracker.clone();
        let uds = tokio::net::UnixListener::bind(&nwd_socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                        MockCleanupNwd {
                            tracker,
                            fail_attach: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    // No startup race: the Unix listener is bound (listen() done)
    // before the server task is spawned, so connect() succeeds via
    // the kernel backlog even before the task accepts.

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    cache.observe_generation("vm", "vm-1", "1");
    cache.observe_vm_attachment(
        "vm-1",
        &["vol-1".to_string()],
        &[VmNicAttachment {
            nic_id: "vm-1-net-1".to_string(),
            network_id: "net-1".to_string(),
            mac_address: String::new(),
        }],
    );
    cache
        .volume_handles
        .insert("vol-1".to_string(), "handle-1".to_string());

    let runtime = VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default()));
    let config = VmConfig {
        max_vcpus: None,
        max_memory_bytes: None,
        memory_hotplug_method: None,
        balloon: None,
        vm_id: "vm-1".to_string(),
        cpus: 1,
        memory_bytes: 1024,
        topology: None,
        core_scheduling: None,
        kernel_path: std::path::PathBuf::from("/dev/null"),
        firmware_path: None,
        disks: vec![],
        nics: vec![],
        api_socket_path: dir.path().join("vms/vm-1/vm.sock"),
        cloud_init_userdata: None,
        hypervisor_overrides: None,
        vsock: None,
        platform_identity: None,

        boot_mode: None,
        initramfs_path: None,
        cmdline: None,
        boot_identity: None,
    };
    runtime
        .create_vm("vm-1", "1", &config, Some("op-1"))
        .await
        .unwrap();

    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        runtime,
        stord_socket,
        nwd_socket,
        None,
        dir.path().to_path_buf(),
    );

    let req = proto::DeleteVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        force: false,
    };
    let resp =
        proto::lifecycle_service_server::LifecycleService::delete_vm(&server, Request::new(req))
            .await;
    assert!(resp.is_ok());

    assert_eq!(
        tracker.detached_volumes.lock().unwrap().as_slice(),
        ["vol-1"]
    );
    assert_eq!(tracker.closed_volumes.lock().unwrap().as_slice(), ["vol-1"]);
    assert_eq!(
        tracker.detached_nics.lock().unwrap().as_slice(),
        ["vm-1-net-1"]
    );
    assert!(server.vm_runtime.get("vm-1").await.is_none());
    assert!(!server
        .cache
        .lock()
        .await
        .volume_handles
        .contains_key("vol-1"));
}

#[tokio::test]
async fn delete_vm_removes_cached_desired_state() {
    let server = test_server();
    {
        let mut cache = server.cache.lock().await;
        cache.observe_generation("vm", "vm-1", "1");
        cache.store_fragment(
            "vm",
            "vm-1",
            crate::cache::DesiredStateFragment {
                id: "vm-1".to_string(),
                kind: "vm".to_string(),
                generation: "1".to_string(),
                spec_json: vec![],
                policy_json: vec![],
                updated_at: String::new(),
                updated_by: String::new(),
            },
        );
    }

    let config = VmConfig {
        max_vcpus: None,
        max_memory_bytes: None,
        memory_hotplug_method: None,
        balloon: None,
        vm_id: "vm-1".to_string(),
        cpus: 1,
        memory_bytes: 1024,
        topology: None,
        core_scheduling: None,
        kernel_path: std::path::PathBuf::from("/dev/null"),
        firmware_path: None,
        disks: vec![],
        nics: vec![],
        api_socket_path: std::path::PathBuf::from("/var/lib/chv/agent/vms/vm-1/vm.sock"),
        cloud_init_userdata: None,
        hypervisor_overrides: None,
        vsock: None,
        platform_identity: None,

        boot_mode: None,
        initramfs_path: None,
        cmdline: None,
        boot_identity: None,
    };
    server
        .vm_runtime
        .create_vm("vm-1", "1", &config, Some("op-1"))
        .await
        .unwrap();

    let req = proto::DeleteVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        force: false,
    };
    let resp =
        proto::lifecycle_service_server::LifecycleService::delete_vm(&server, Request::new(req))
            .await;
    assert!(resp.is_ok());

    let cache = server.cache.lock().await;
    assert!(cache.get_generation("vm", "vm-1").is_none());
    assert!(cache.get_fragment("vm", "vm-1").is_none());
    assert!(cache.vm_attachment_state("vm-1").is_none());
}

#[tokio::test]
async fn apply_volume_desired_state_attaches_to_vm() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("stord.sock");

    let uds = tokio::net::UnixListener::bind(&socket).unwrap();
    tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(
                chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                    MockStord::default(),
                ),
            )
            .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
            .await
            .ok();
    });

    // No startup race: the Unix listener is bound (listen() done)
    // before the server task is spawned, so connect() succeeds via
    // the kernel backlog even before the task accepts.

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
        socket,
        std::path::PathBuf::from("/run/chv/nwd/api.sock"),
        None,
        dir.path().to_path_buf(),
    );

    let req = proto::ApplyVolumeDesiredStateRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        volume_id: "vol-1".to_string(),
        fragment: Some(proto::DesiredStateFragment {
            id: "vol-1".to_string(),
            kind: "volume".to_string(),
            generation: "1".to_string(),
            spec_json: r#"{"vm_id":"vm-1","backend_class":"local","locator":"vol-1.img"}"#
                .as_bytes()
                .to_vec(),
            policy_json: vec![],
            updated_at: "".to_string(),
            updated_by: "".to_string(),
        }),
    };
    let resp = proto::reconcile_service_server::ReconcileService::apply_volume_desired_state(
        &server,
        Request::new(req),
    )
    .await;
    assert!(resp.is_ok());
    let cache = server.cache.lock().await;
    assert_eq!(
        cache.volume_handles.get("vol-1"),
        Some(&"handle-1".to_string())
    );
}

#[tokio::test]
async fn apply_volume_desired_state_threads_backend_class_to_stord_open() {
    // #379 PR 1 pin (A4/B5 — the parser/default seam): the attach
    // handler's `open_and_attach_volume` threads the spec_json's
    // `backend_class` into the stord open and defaults to "local"
    // when the key is absent. (The handler already parsed the field;
    // this pins that the parsed value actually reaches stord, which
    // no pre-#379 test observed.)
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("stord.sock");
    let opens = StordOpenLog::default();

    {
        let opens = opens.clone();
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        MockStord {
                            opens,
                            ..Default::default()
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
        socket,
        std::path::PathBuf::from("/run/chv/nwd/api.sock"),
        None,
        dir.path().to_path_buf(),
    );

    let req = proto::ApplyVolumeDesiredStateRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        volume_id: "vol-cls-a".to_string(),
        fragment: Some(proto::DesiredStateFragment {
            id: "vol-cls-a".to_string(),
            kind: "volume".to_string(),
            generation: "1".to_string(),
            spec_json: r#"{"vm_id":"vm-1","backend_class":"lvm","locator":"vol-cls-a.img"}"#
                .as_bytes()
                .to_vec(),
            policy_json: vec![],
            updated_at: "".to_string(),
            updated_by: "".to_string(),
        }),
    };
    let resp = proto::reconcile_service_server::ReconcileService::apply_volume_desired_state(
        &server,
        Request::new(req),
    )
    .await;
    assert!(resp.is_ok());

    let req = proto::ApplyVolumeDesiredStateRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        volume_id: "vol-cls-b".to_string(),
        fragment: Some(proto::DesiredStateFragment {
            id: "vol-cls-b".to_string(),
            kind: "volume".to_string(),
            generation: "1".to_string(),
            // No backend_class key: the B5 absent-field default.
            spec_json: r#"{"vm_id":"vm-1"}"#.as_bytes().to_vec(),
            policy_json: vec![],
            updated_at: "".to_string(),
            updated_by: "".to_string(),
        }),
    };
    let resp = proto::reconcile_service_server::ReconcileService::apply_volume_desired_state(
        &server,
        Request::new(req),
    )
    .await;
    assert!(resp.is_ok());

    assert_eq!(
        opens.opens.lock().unwrap().as_slice(),
        [
            (
                "vol-cls-a".to_string(),
                "lvm".to_string(),
                "vol-cls-a.img".to_string(),
            ),
            (
                "vol-cls-b".to_string(),
                "local".to_string(),
                "vol-cls-b".to_string(),
            ),
        ],
        "A4 must thread the spec_json backend_class, defaulting to local when absent"
    );
}

#[tokio::test]
async fn attach_volume_rpc_parses_the_cp_spec_json_shape() {
    // #379 PR 2 contract pair (agent half; the CP half is pinned in
    // chv-controlplane-service — `volume_attach_spec_json` produces
    // exactly `{"backend_class":"lvm"}`, nothing else). This pins
    // that the AttachVolume RPC's consumer (A4's parser behind the
    // A8 dispatch) reads that shape to the same class — and that
    // populating ONLY the class does NOT change the locator
    // behavior: with no `locator` key the parser's default (the
    // bare volume id) applies, the same default the fragment path
    // has always exercised.
    //
    // #1004: the same test now covers a standalone nfs attach, which
    // requires a lease authority, so use the lease-backed harness. Every
    // non-nfs leg below still opens with no lease and no locator options
    // (pinned after the legs).
    let (server, opens, _dir) =
        create_volume_test_server_with_leases(MockLeaseAuthority::granting(3)).await;

    let attach = |volume_id: &str, spec_json: &[u8]| proto::AttachVolumeRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        volume: Some(proto::VolumeMutationSpec {
            volume_id: volume_id.to_string(),
            vm_id: "vm-1".to_string(),
            volume_spec_json: spec_json.to_vec(),
        }),

        attachment_id: String::new(),
        online: false,
    };

    // The CP producer's exact bytes for a class-carrying volume.
    let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
        &server,
        Request::new(attach("vol-att-cls", br#"{"backend_class":"lvm"}"#)),
    )
    .await;
    assert!(resp.is_ok(), "attach must succeed: {:?}", resp.err());

    // A spec_json with no class key: the B5 default.
    let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
        &server,
        Request::new(attach("vol-att-bare", br#"{}"#)),
    )
    .await;
    assert!(resp.is_ok(), "attach must succeed: {:?}", resp.err());

    assert_eq!(
        opens.opens.lock().unwrap().as_slice(),
        [
            (
                "vol-att-cls".to_string(),
                "lvm".to_string(),
                // #379 DP5: no `locator` key in the CP payload → the
                // parser's class-dependent default: an LVM-class open
                // carries the dm-path locator convention (VG from the
                // node's stord backend info; default chv-vg here) so
                // the standard device_allowlist admits it.
                "/dev/mapper/chv-vg-vol-att-cls".to_string(),
            ),
            (
                "vol-att-bare".to_string(),
                "local".to_string(),
                "vol-att-bare".to_string(),
            ),
        ],
        "A4 must parse the CP-produced spec_json to the same class, shaping the LVM locator default"
    );

    // The CP producer's exact bytes for a NULL-class volume are `{}`
    // (pinned CP-side: `volume_attach_spec_json(None) == b"{}"`) — a
    // parseable empty object whose absent keys take the A4 defaults
    // (local class, bare-id locator), so the attach RPC path now
    // WORKS for class-less volumes. HISTORY (the PR 2 pin this leg
    // replaces): the pre-#379 dispatch sent EMPTY bytes, which fail
    // `serde_json::from_slice` with an EOF error the handler maps to
    // invalid_argument — every NULL-class attach errored. PR 2
    // preserved that byte-exactly and left the fix to PR 3's
    // DP5/locator pass (design §5 DP5, "the carried {}-vs-[]
    // question"); this PR changes the producer to `{}` — a disclosed
    // behavior change (see the CHANGELOG) — so the same RPC now
    // opens with the defaults instead of failing. A local-class open
    // happens for the NULL volume (the third StordOpenLog entry).
    let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
        &server,
        Request::new(attach("vol-att-null", b"{}")),
    )
    .await;
    assert!(
        resp.is_ok(),
        "the CP producer's NULL-class bytes must parse and take the defaults: {:?}",
        resp.err()
    );
    assert_eq!(
        opens.opens.lock().unwrap().as_slice(),
        [
            (
                "vol-att-cls".to_string(),
                "lvm".to_string(),
                "/dev/mapper/chv-vg-vol-att-cls".to_string(),
            ),
            (
                "vol-att-bare".to_string(),
                "local".to_string(),
                "vol-att-bare".to_string(),
            ),
            (
                "vol-att-null".to_string(),
                "local".to_string(),
                "vol-att-null".to_string(),
            ),
        ],
        "the NULL-class empty-object payload must open with the local defaults, not error"
    );

    // #533 (the #513 design's DP2 locator guard): the CP producer's
    // exact bytes for a STANDALONE volume (`volume_kind = 'data'`,
    // NULL class) are `{"locator":"{volume_id}.img"}` — the create
    // carrier's relative locator. The A4 parser must thread it to
    // the stord open so the attach lands on the file the #513
    // create carrier minted, NOT a create-on-open second file at
    // the bare-id default (`vol-att-std`) — the stray the #522
    // delete's DP4 destroy deliberately never chases. Red/green:
    // reverting the producer (or the parser's explicit-locator arm)
    // fails this leg with the bare `vol-att-std` locator.
    let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
        &server,
        Request::new(attach("vol-att-std", br#"{"locator":"vol-att-std.img"}"#)),
    )
    .await;
    assert!(
        resp.is_ok(),
        "the CP producer's standalone bytes must parse and open at the carrier locator: {:?}",
        resp.err()
    );
    assert_eq!(
        opens.opens.lock().unwrap().as_slice(),
        [
            (
                "vol-att-cls".to_string(),
                "lvm".to_string(),
                "/dev/mapper/chv-vg-vol-att-cls".to_string(),
            ),
            (
                "vol-att-bare".to_string(),
                "local".to_string(),
                "vol-att-bare".to_string(),
            ),
            (
                "vol-att-null".to_string(),
                "local".to_string(),
                "vol-att-null".to_string(),
            ),
            (
                "vol-att-std".to_string(),
                "local".to_string(),
                "vol-att-std.img".to_string(),
            ),
        ],
        "a standalone volume's attach must open at the create carrier's `{{volume_id}}.img` locator, never the bare-id default"
    );

    // #1004 scope pin: every non-nfs attach above keeps the historical
    // option-less open. The client always stamps `volume_id`, so "empty"
    // means that key alone — no nfs export identity.
    assert!(
        opens
            .open_options
            .lock()
            .unwrap()
            .iter()
            .all(|options| { options.len() == 1 && options.contains_key("volume_id") }),
        "a non-nfs attach must never gain locator options: {:?}",
        opens.open_options.lock().unwrap()
    );

    // #984: a non-nfs attach that declares its format must forward the
    // declaration to stord, or a declared-qcow2 volume with no artifact
    // is still sparse-created raw there instead of being refused.
    let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
        &server,
        Request::new(attach("vol-att-qcow2", br#"{"image_type":"qcow2"}"#)),
    )
    .await;
    assert!(
        resp.is_ok(),
        "a declared non-nfs attach must open with its declaration: {:?}",
        resp.err()
    );
    {
        let declared_options = opens.open_options.lock().unwrap();
        assert_eq!(
            declared_options
                .last()
                .expect("one declared attach open")
                .get("image_type")
                .map(String::as_str),
            Some("qcow2"),
            "the generic declaration must reach stord, not be dropped before the open"
        );
    }

    // #1004: the CP attach carrier's exact bytes for a standalone nfs
    // volume. Before the fix the agent parsed the `nfs` block but opened
    // with empty options and the carrier's relative `{volume_id}.img`
    // locator, so stord refused the class-nfs open and the release
    // witness logged a relative path.
    let nfs_spec = br#"{"backend_class":"nfs","locator":"vol-att-nfs.img","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true},"direct":true}"#;
    let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
        &server,
        Request::new(attach("vol-att-nfs", nfs_spec)),
    )
    .await;
    assert!(
        resp.is_ok(),
        "a CP-produced nfs attach spec must open: {:?}",
        resp.err()
    );
    assert_eq!(
        opens.opens.lock().unwrap().last().cloned(),
        Some((
            "vol-att-nfs".to_string(),
            "nfs".to_string(),
            "/mnt/chv-shared/vol-att-nfs.img".to_string(),
        )),
        "an nfs attach must open at the absolute export locator, not the carrier's relative one"
    );
    let options = opens.open_options.lock().unwrap();
    let options = options.last().expect("one nfs attach open");
    assert_eq!(
        options.get("nfs_mount_path").map(String::as_str),
        Some("/mnt/chv-shared")
    );
    assert_eq!(
        options.get("nfs_fsid").map(String::as_str),
        Some("00000000000000ab")
    );
    assert_eq!(options.get("image_type").map(String::as_str), Some("raw"));
    assert_eq!(options.get("migratable").map(String::as_str), Some("true"));
}

/// #1004: spec-level nfs attach problems are deterministic refusals, so
/// the RPC must ack them in-band (`Failed`/`INVALID_ARGUMENT`) for the CP
/// to terminalise on the first dispatch — never return a tonic status
/// that the generic dispatch arm retries as `AGENT_REJECTED` before
/// ending `DISPATCH_FAILED`. The class-`nfs` missing-block case is the
/// canonical one; the same path covers malformed/partial/relative blocks,
/// an export block on a non-nfs class, and invalid lease/spec JSON.
#[tokio::test]
async fn attach_volume_acks_spec_refusals_as_terminal_failures() {
    let (server, opens, _dir) =
        create_volume_test_server_with_leases(MockLeaseAuthority::granting(3)).await;

    let attach = |volume_id: &str, spec_json: &[u8]| proto::AttachVolumeRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        volume: Some(proto::VolumeMutationSpec {
            volume_id: volume_id.to_string(),
            vm_id: "vm-1".to_string(),
            volume_spec_json: spec_json.to_vec(),
        }),

        attachment_id: String::new(),
        online: false,
    };

    for (label, volume_id, spec_json, expected) in [
        (
            "missing block",
            "vol-nfs-none",
            br#"{"backend_class":"nfs"}"# as &[u8],
            "requires the nfs export block",
        ),
        (
            "missing fields",
            "vol-nfs-partial",
            br#"{"backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared"}}"#,
            "invalid nfs export block",
        ),
        (
            "empty mount_path",
            "vol-nfs-empty",
            br#"{"backend_class":"nfs","nfs":{"mount_path":"","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#,
            "must not be empty",
        ),
        (
            "relative mount_path",
            "vol-nfs-rel",
            br#"{"backend_class":"nfs","nfs":{"mount_path":"mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#,
            "must be an absolute path",
        ),
        (
            "export block on a local class",
            "vol-nfs-cross",
            br#"{"backend_class":"local","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#,
            "must not carry the nfs export identity",
        ),
        (
            "invalid spec_json",
            "vol-nfs-json",
            b"not-json",
            "invalid volume spec_json",
        ),
        (
            "non-string lease_purpose",
            "vol-nfs-lease",
            br#"{"backend_class":"nfs","lease_purpose":7}"#,
            "lease_purpose must be a string",
        ),
        (
            "unknown lease_purpose",
            "vol-nfs-lease2",
            br#"{"backend_class":"nfs","lease_purpose":"standby"}"#,
            "unknown disk lease_purpose",
        ),
    ] {
        let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
            &server,
            Request::new(attach(volume_id, spec_json)),
        )
        .await
        .unwrap_or_else(|e| {
            panic!("{label} must be an in-band terminal ack, not a tonic error: {e}")
        });
        let meta = resp
            .into_inner()
            .result
            .unwrap_or_else(|| panic!("{label} ack must carry ResultMeta"));
        assert_eq!(meta.status, "failed", "{label} must be terminal");
        assert_eq!(
            meta.error_code, "INVALID_ARGUMENT",
            "{label} must carry the typed refusal code"
        );
        assert!(
            meta.human_summary.contains(expected),
            "{label} must name the cause ({expected:?}): {}",
            meta.human_summary
        );
    }
    assert!(
        opens.opens.lock().unwrap().is_empty(),
        "a refused attach must be refused before any stord open"
    );
    assert!(
        opens.lease_releases.lock().unwrap().is_empty(),
        "a refused attach must not acquire (or release) a lease"
    );
}

/// #1004: when stord refuses an nfs open after the CP grant committed,
/// the unwind must release the lease with the same absolute locator it
/// opened with — otherwise the export witness is left behind a refusal
/// naming a relative path.
#[tokio::test]
async fn attach_volume_failed_nfs_open_releases_the_absolute_locator() {
    let authority = MockLeaseAuthority::granting(3);
    let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;
    *opens.fail_open.lock().unwrap() = Some("vol-nfs-fail".to_string());

    let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
        &server,
        Request::new(proto::AttachVolumeRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            volume: Some(proto::VolumeMutationSpec {
                volume_id: "vol-nfs-fail".to_string(),
                vm_id: "vm-1".to_string(),
                volume_spec_json: br#"{"backend_class":"nfs","locator":"vol-nfs-fail.img","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#.to_vec(),
            }),
            attachment_id: String::new(),
            online: false,
        }),
    )
    .await;
    let error = resp.expect_err("the failed nfs open must surface");
    assert_eq!(
        error.code(),
        tonic::Code::Internal,
        "a stord open failure stays a transport status (retryable dispatch), not an in-band refusal: {error}"
    );

    assert_eq!(
        authority
            .releases
            .lock()
            .unwrap()
            .iter()
            .map(|(volume, _epoch, reason)| (volume.as_str(), reason.as_str()))
            .collect::<Vec<_>>(),
        [("vol-nfs-fail", REASON_VM_DELETE)],
        "the committed grant is released after the failed open"
    );
    let releases = opens.lease_releases.lock().unwrap();
    let release = releases.first().expect("one witness release");
    assert_eq!(
        release
            .backend
            .as_ref()
            .map(|backend| backend.locator.as_str()),
        Some("/mnt/chv-shared/vol-nfs-fail.img"),
        "the witness release must use the absolute locator, not the carrier's relative one"
    );
}

/// #711 review: `open_and_attach_volume` must not strand the session it
/// just opened when the in-band attach fails. A stranded `open` row is
/// deliberately spared by the detached-session sweep and makes
/// `destroy_volume` refuse forever, so the handler closes it before
/// returning the error.
#[tokio::test]
async fn attach_volume_closes_the_session_when_attach_fails_in_band() {
    let (server, opens, _dir) = create_volume_test_server().await;
    opens
        .fail_attach
        .store(true, std::sync::atomic::Ordering::SeqCst);

    let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
        &server,
        Request::new(proto::AttachVolumeRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            volume: Some(proto::VolumeMutationSpec {
                volume_id: "vol-att-fail".to_string(),
                vm_id: "vm-1".to_string(),
                volume_spec_json: br#"{}"#.to_vec(),
            }),

            attachment_id: String::new(),
            online: false,
        }),
    )
    .await;
    assert!(resp.is_err(), "the in-band attach error must surface");

    assert_eq!(
        opens.closes.lock().unwrap().as_slice(),
        [("vol-att-fail".to_string(), "handle-1".to_string())],
        "the opened session must be closed after the failed attach"
    );
    assert!(
        !server
            .cache
            .lock()
            .await
            .volume_handles
            .contains_key("vol-att-fail"),
        "a failed attach must not cache the handle"
    );
}

/// Shared harness for the #513 create-volume handler tests: an
/// `AgentServer` whose stord socket is the recording `MockStord`,
/// with the cache in the TenantReady/Connected state the RPC paths
/// expect. Returns `(server, opens, dir)` — the tempdir must outlive
/// the test body (it owns the mock's UDS path).
async fn create_volume_test_server() -> (AgentServer, StordOpenLog, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("stord.sock");
    let opens = StordOpenLog::default();

    {
        let opens = opens.clone();
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        MockStord {
                            opens,
                            ..Default::default()
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
        socket,
        std::path::PathBuf::from("/run/chv/nwd/api.sock"),
        None,
        dir.path().to_path_buf(),
    );
    (server, opens, dir)
}

/// #990: the probe forwards the target's class/locator to stord and
/// writes no cache/generation observation.
#[tokio::test]
async fn probe_volume_artifact_forwards_class_and_locator_without_cache_write() {
    let (server, opens, _dir) = create_volume_test_server().await;
    *opens.stat_response.lock().unwrap() = (false, true, 1234);
    let before = server.cache.lock().await.observed_generation.clone();

    let resp = proto::lifecycle_service_server::LifecycleService::probe_volume_artifact(
        &server,
        Request::new(proto::ProbeVolumeArtifactRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            volume_id: "vol-probe".to_string(),
            locator: "vol-probe.img".to_string(),
            backend_class: "local".to_string(),
        }),
    )
    .await
    .expect("the probe must succeed")
    .into_inner();

    assert!(!resp.exists);
    assert!(resp.part_in_flight);
    assert_eq!(resp.size_bytes, 1234);
    assert_eq!(
        opens.stats.lock().unwrap().as_slice(),
        [(
            "vol-probe".to_string(),
            "local".to_string(),
            "vol-probe.img".to_string()
        )],
        "the class and locator must reach stord verbatim"
    );
    assert_eq!(
        server.cache.lock().await.observed_generation,
        before,
        "the read-only probe must not write an observation/generation"
    );
}

/// #990: a stord transport failure surfaces as a retryable status, never
/// as a fabricated `exists=false`.
#[tokio::test]
async fn probe_volume_artifact_maps_transport_failure_to_unavailable() {
    let (server, opens, _dir) = create_volume_test_server().await;
    opens
        .stat_transport_error
        .store(true, std::sync::atomic::Ordering::SeqCst);

    let err = proto::lifecycle_service_server::LifecycleService::probe_volume_artifact(
        &server,
        Request::new(proto::ProbeVolumeArtifactRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            volume_id: "vol-probe".to_string(),
            locator: "vol-probe.img".to_string(),
            backend_class: "local".to_string(),
        }),
    )
    .await
    .expect_err("a transport failure must not become an absent observation");

    assert_eq!(err.code(), tonic::Code::Unavailable);
    assert!(
        err.message().contains("simulated stord transport failure"),
        "the retryable status must preserve the transport cause: {}",
        err.message()
    );
}

fn snapshot_calls(opens: &StordOpenLog) -> usize {
    opens
        .prepare_snapshot_calls
        .load(std::sync::atomic::Ordering::SeqCst)
}

fn clone_calls(opens: &StordOpenLog) -> usize {
    opens
        .prepare_clone_calls
        .load(std::sync::atomic::Ordering::SeqCst)
}

fn restore_calls(opens: &StordOpenLog) -> usize {
    opens
        .restore_snapshot_calls
        .load(std::sync::atomic::Ordering::SeqCst)
}

/// Build a legacy-copy request, optionally carrying the post-#959 replay
/// negotiation marker.
fn copy_request<T>(payload: T, replay_marker: bool) -> Request<T> {
    let mut request = Request::new(payload);
    if replay_marker {
        request.metadata_mut().insert(
            chv_common::LEGACY_COPY_REPLAY_METADATA_KEY,
            "1".parse().expect("static ASCII"),
        );
    }
    request
}

/// Wait until the mock stord has entered a blocked copy RPC.
async fn wait_for_stord_copy_start(opens: &StordOpenLog) {
    let permit = tokio::time::timeout(Duration::from_secs(5), opens.copy_gate.started.acquire())
        .await
        .expect("the copy handler must reach stord")
        .expect("the copy-start semaphore is never closed");
    permit.forget();
}

fn snapshot_request() -> proto::SnapshotVolumeRequest {
    proto::SnapshotVolumeRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        volume_id: "vol-replay".to_string(),
        snapshot_name: "snap-replay".to_string(),
    }
}

/// #959: a re-dispatch while the legacy snapshot copy is live observes it
/// (`in_progress`, no second stord call); a marker-carrying replay after
/// completion returns the cached success; the same replay *without* the
/// marker keeps the pre-#959 behaviour and copies again.
#[tokio::test]
async fn legacy_snapshot_replay_is_fenced_while_running_and_after_success() {
    let (server, opens, _dir) = create_volume_test_server().await;
    opens
        .copy_gate
        .block
        .store(true, std::sync::atomic::Ordering::SeqCst);

    // Old-style first dispatch: no negotiation marker, copy runs normally.
    let first = {
        let server = server.clone();
        tokio::spawn(async move {
            proto::lifecycle_service_server::LifecycleService::snapshot_volume(
                &server,
                copy_request(snapshot_request(), false),
            )
            .await
        })
    };
    wait_for_stord_copy_start(&opens).await;
    assert_eq!(snapshot_calls(&opens), 1);

    let replay = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
        &server,
        copy_request(snapshot_request(), true),
    )
    .await
    .expect("a live replay is an ack, not an RPC error")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(
        replay.status,
        chv_common::ACK_STATUS_IN_PROGRESS,
        "a live duplicate must be observed, never copied"
    );
    assert_eq!(
        snapshot_calls(&opens),
        1,
        "the replay must not invoke stord again"
    );

    opens.copy_gate.release.add_permits(1);
    let first_ack = first
        .await
        .expect("the first handler joins")
        .expect("the first copy succeeds")
        .into_inner()
        .result
        .expect("ack result");
    assert_eq!(first_ack.status, chv_common::ACK_STATUS_OK);

    // Marker present after completion: the recorded ack is replayed.
    let cached = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
        &server,
        copy_request(snapshot_request(), true),
    )
    .await
    .expect("a completed replay is an ack")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(cached, first_ack);
    assert_eq!(snapshot_calls(&opens), 1);

    // Marker absent after completion: pre-#959 behaviour, a fresh copy.
    opens
        .copy_gate
        .block
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let old_style = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
        &server,
        copy_request(snapshot_request(), false),
    )
    .await
    .expect("the old-style dispatch must still copy")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(old_style.status, chv_common::ACK_STATUS_OK);
    assert_eq!(
        snapshot_calls(&opens),
        2,
        "without the marker a completed operation keeps the historical \
         re-copy behaviour"
    );
}

/// #959: a typed stord refusal is cached, so a marker-carrying replay
/// returns the same refusal and never retries the copy.
#[tokio::test]
async fn legacy_snapshot_replay_of_a_typed_refusal_is_verbatim() {
    let (server, opens, _dir) = create_volume_test_server().await;
    *opens.prepare_snapshot_refusal.lock().unwrap() = Some((
        chv_errors::ErrorCode::SNAPSHOT_IN_USE.to_string(),
        "source is attached".to_string(),
    ));

    let first = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
        &server,
        copy_request(snapshot_request(), true),
    )
    .await
    .expect("the refusal is an ack")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(first.status, chv_common::ACK_STATUS_FAILED);
    assert_eq!(first.error_code, chv_errors::ErrorCode::SNAPSHOT_IN_USE);

    let replay = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
        &server,
        copy_request(snapshot_request(), true),
    )
    .await
    .expect("the cached refusal is an ack")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(replay, first);
    assert_eq!(
        snapshot_calls(&opens),
        1,
        "a terminal refusal must replay instead of retrying stord"
    );
}

/// #959: with the replay marker a live restore is observed as
/// `in_progress` and a completed restore replays its cached ack.
#[tokio::test]
async fn legacy_restore_with_marker_is_fenced_while_running_and_after_success() {
    let (server, opens, _dir) = create_volume_test_server().await;
    opens
        .copy_gate
        .block
        .store(true, std::sync::atomic::Ordering::SeqCst);

    let request = || proto::RestoreVolumeRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        volume_id: "vol-restore-replay".to_string(),
        snapshot_name: "snap-restore-replay".to_string(),
        expected_generation: 0,
        backend_class: String::new(),
        volume_spec_json: Vec::new(),
        owner_id: String::new(),
        volume_kind: String::new(),
    };
    // The first dispatch must also carry the marker: only a marker-carrying
    // dispatch engages the restore fence (old CPs keep pre-#959 behaviour).
    let first = {
        let server = server.clone();
        tokio::spawn(async move {
            proto::lifecycle_service_server::LifecycleService::restore_volume(
                &server,
                copy_request(request(), true),
            )
            .await
        })
    };
    wait_for_stord_copy_start(&opens).await;
    assert_eq!(restore_calls(&opens), 1);

    let replay = proto::lifecycle_service_server::LifecycleService::restore_volume(
        &server,
        copy_request(request(), true),
    )
    .await
    .expect("a live replay is an ack")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(replay.status, chv_common::ACK_STATUS_IN_PROGRESS);
    assert_eq!(restore_calls(&opens), 1);

    opens.copy_gate.release.add_permits(1);
    let first_ack = first
        .await
        .expect("the first handler joins")
        .expect("the first restore succeeds")
        .into_inner()
        .result
        .expect("ack result");
    assert_eq!(first_ack.status, chv_common::ACK_STATUS_OK);

    let cached = proto::lifecycle_service_server::LifecycleService::restore_volume(
        &server,
        copy_request(request(), true),
    )
    .await
    .expect("a completed replay is an ack")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(cached, first_ack);
    assert_eq!(restore_calls(&opens), 1);
}

/// #959 PR 2: without the marker a duplicate restore keeps the exact
/// pre-#959 behaviour — it starts the copy again rather than returning
/// `in_progress`, because an old CP would terminalise that ack while the
/// original copy is still live.
#[tokio::test]
async fn legacy_restore_without_marker_keeps_pre_959_recopy() {
    let (server, opens, _dir) = create_volume_test_server().await;
    let request = || proto::RestoreVolumeRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        volume_id: "vol-restore-old-cp".to_string(),
        snapshot_name: "snap-restore-old-cp".to_string(),
        expected_generation: 0,
        backend_class: String::new(),
        volume_spec_json: Vec::new(),
        owner_id: String::new(),
        volume_kind: String::new(),
    };

    let first = proto::lifecycle_service_server::LifecycleService::restore_volume(
        &server,
        copy_request(request(), false),
    )
    .await
    .expect("the first old-style restore succeeds")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(first.status, chv_common::ACK_STATUS_OK);
    assert_eq!(restore_calls(&opens), 1);

    let second = proto::lifecycle_service_server::LifecycleService::restore_volume(
        &server,
        copy_request(request(), false),
    )
    .await
    .expect("the duplicate old-style restore succeeds")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(
        second.status,
        chv_common::ACK_STATUS_OK,
        "an old CP must never see a non-ok restore ack"
    );
    assert_eq!(
        restore_calls(&opens),
        2,
        "without the marker the duplicate still runs the copy, as before"
    );
    assert_eq!(
        server.legacy_copy_replay.live_len(),
        0,
        "the old-style restore must not touch the fence"
    );
    assert_eq!(server.legacy_copy_replay.completed_len(), 0);
}

/// #959 PR 2: without the marker a second restore arriving while the first
/// copy is still live also starts its own copy. An old CP sees only `ok`
/// acks and the fence is never engaged.
#[tokio::test]
async fn legacy_restore_without_marker_does_not_suppress_a_live_duplicate() {
    let (server, opens, _dir) = create_volume_test_server().await;
    opens
        .copy_gate
        .block
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let request = || proto::RestoreVolumeRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        volume_id: "vol-restore-old-cp-live".to_string(),
        snapshot_name: "snap-restore-old-cp-live".to_string(),
        expected_generation: 0,
        backend_class: String::new(),
        volume_spec_json: Vec::new(),
        owner_id: String::new(),
        volume_kind: String::new(),
    };

    let first = {
        let server = server.clone();
        tokio::spawn(async move {
            proto::lifecycle_service_server::LifecycleService::restore_volume(
                &server,
                copy_request(request(), false),
            )
            .await
        })
    };
    wait_for_stord_copy_start(&opens).await;
    assert_eq!(restore_calls(&opens), 1);

    // The duplicate arrives while the first stord call is still blocked.
    let second = {
        let server = server.clone();
        tokio::spawn(async move {
            proto::lifecycle_service_server::LifecycleService::restore_volume(
                &server,
                copy_request(request(), false),
            )
            .await
        })
    };
    wait_for_stord_copy_start(&opens).await;
    assert_eq!(
        restore_calls(&opens),
        2,
        "without the marker a live duplicate must start its own copy"
    );

    opens.copy_gate.release.add_permits(2);
    let first_ack = first
        .await
        .expect("the first handler joins")
        .expect("the first restore succeeds")
        .into_inner()
        .result
        .expect("ack result");
    let second_ack = second
        .await
        .expect("the duplicate handler joins")
        .expect("the duplicate restore succeeds")
        .into_inner()
        .result
        .expect("ack result");
    assert_eq!(first_ack.status, chv_common::ACK_STATUS_OK);
    assert_eq!(second_ack.status, chv_common::ACK_STATUS_OK);
    assert_ne!(
        second_ack.status,
        chv_common::ACK_STATUS_IN_PROGRESS,
        "an old CP must never see an in_progress restore ack"
    );
    assert_eq!(restore_calls(&opens), 2);
    assert_eq!(
        server.legacy_copy_replay.live_len(),
        0,
        "the old-style live duplicate must not touch the fence"
    );
    assert_eq!(server.legacy_copy_replay.completed_len(), 0);
}
/// `in_progress` and never starts a second copy (reversed pair shown here;
/// the registry tests cover `A→B` vs `B→C`/`C→B`).
#[tokio::test]
async fn legacy_clone_conflict_on_a_shared_endpoint_is_in_progress() {
    let (server, opens, _dir) = create_volume_test_server().await;
    opens
        .copy_gate
        .block
        .store(true, std::sync::atomic::Ordering::SeqCst);

    let request = |operation_id: &str, source: &str, target: &str| {
        let mut meta = test_meta("1");
        meta.operation_id = operation_id.to_string();
        proto::CloneVolumeRequest {
            meta: Some(meta),
            node_id: "node-1".to_string(),
            source_volume_id: source.to_string(),
            target_volume_id: target.to_string(),
        }
    };

    let first = {
        let server = server.clone();
        tokio::spawn(async move {
            proto::lifecycle_service_server::LifecycleService::clone_volume(
                &server,
                copy_request(request("op-clone-a", "vol-a", "vol-b"), false),
            )
            .await
        })
    };
    wait_for_stord_copy_start(&opens).await;
    assert_eq!(clone_calls(&opens), 1);

    // Reversed pair, different operation: same resource, no second copy.
    let conflict = proto::lifecycle_service_server::LifecycleService::clone_volume(
        &server,
        copy_request(request("op-clone-b", "vol-b", "vol-a"), true),
    )
    .await
    .expect("a resource conflict is an ack")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(conflict.status, chv_common::ACK_STATUS_IN_PROGRESS);
    assert_eq!(clone_calls(&opens), 1);

    opens.copy_gate.release.add_permits(1);
    let first_ack = first
        .await
        .expect("the first handler joins")
        .expect("the first clone succeeds")
        .into_inner()
        .result
        .expect("ack result");
    assert_eq!(first_ack.status, chv_common::ACK_STATUS_OK);

    // Once the pair is released the other operation may copy.
    opens
        .copy_gate
        .block
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let second = proto::lifecycle_service_server::LifecycleService::clone_volume(
        &server,
        copy_request(request("op-clone-b", "vol-b", "vol-a"), true),
    )
    .await
    .expect("the released pair accepts the other operation")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(second.status, chv_common::ACK_STATUS_OK);
    assert_eq!(clone_calls(&opens), 2);
}

/// #959: cancellation/timeout drops the handler future, which drops the
/// guard, releases the operation and resource, and lets a later attempt
/// start.
#[tokio::test]
async fn dropping_a_legacy_copy_handler_releases_the_fence() {
    let (server, opens, _dir) = create_volume_test_server().await;
    opens
        .copy_gate
        .block
        .store(true, std::sync::atomic::Ordering::SeqCst);

    let handler = {
        let server = server.clone();
        tokio::spawn(async move {
            proto::lifecycle_service_server::LifecycleService::snapshot_volume(
                &server,
                copy_request(snapshot_request(), false),
            )
            .await
        })
    };
    wait_for_stord_copy_start(&opens).await;
    assert_eq!(server.legacy_copy_replay.live_len(), 1);

    handler.abort();
    let _ = handler.await;
    assert_eq!(
        server.legacy_copy_replay.live_len(),
        0,
        "dropping the handler future must release the live entry"
    );

    opens
        .copy_gate
        .block
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let retry = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
        &server,
        copy_request(snapshot_request(), false),
    )
    .await
    .expect("the released operation must be startable again")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(retry.status, chv_common::ACK_STATUS_OK);
    assert_eq!(snapshot_calls(&opens), 2);
}

/// #959: Core-managed handlers journal and never touch the legacy fence.
#[tokio::test]
async fn core_managed_copies_bypass_the_legacy_replay_fence() {
    let (server, authority, _dir, join) = shim_server().await;
    let snapshot = proto::SnapshotVolumeRequest {
        meta: Some(lifecycle_meta("op-fence-core-snapshot", "3")),
        node_id: "node-1".to_string(),
        volume_id: "vol-fence-core".to_string(),
        snapshot_name: "snap-fence-core".to_string(),
    };
    let clone = proto::CloneVolumeRequest {
        meta: Some(lifecycle_meta("op-fence-core-clone", "4")),
        node_id: "node-1".to_string(),
        source_volume_id: "vol-fence-core-src".to_string(),
        target_volume_id: "vol-fence-core-dst".to_string(),
    };

    // A stale/mixed-version control plane can still send the legacy
    // replay marker. Core-managed handlers must route to Core authority
    // before replay-fence admission, so the marker cannot reintroduce
    // legacy single-flight/replay state.
    for _ in 0..2 {
        proto::lifecycle_service_server::LifecycleService::snapshot_volume(
            &server,
            copy_request(snapshot.clone(), true),
        )
        .await
        .expect("core-managed snapshot is accepted");
        proto::lifecycle_service_server::LifecycleService::clone_volume(
            &server,
            copy_request(clone.clone(), true),
        )
        .await
        .expect("core-managed clone is accepted");
    }

    assert_eq!(server.legacy_copy_replay.live_len(), 0);
    assert_eq!(server.legacy_copy_replay.completed_len(), 0);

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// #978: the legacy snapshot/clone handlers must not ack `ok` when stord
/// refused the copy in-band. The mock answers RPC-OK with a typed refusal
/// (as stord does), so this pins the handler's refusal→`ResultMeta`
/// mapping end to end: a non-ok status and the contract error code, not a
/// hardcoded success.
#[tokio::test]
async fn legacy_snapshot_and_clone_acks_report_stord_refusal() {
    let (server, opens, _dir) = create_volume_test_server().await;

    *opens.prepare_snapshot_refusal.lock().unwrap() = Some((
        chv_errors::ErrorCode::SNAPSHOT_UNSUPPORTED_BACKEND.to_string(),
        "qcow2 source is not supported".to_string(),
    ));
    let snapshot = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
        &server,
        Request::new(proto::SnapshotVolumeRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            volume_id: "vol-snap-refused".to_string(),
            snapshot_name: "snap-refused".to_string(),
        }),
    )
    .await
    .expect("an in-band refusal is an ack, not a gRPC transport error")
    .into_inner()
    .result
    .expect("ack must carry result meta");
    assert_eq!(
        snapshot.status,
        chv_common::ACK_STATUS_FAILED,
        "a refused snapshot must never be acked ok"
    );
    assert_eq!(
        snapshot.error_code,
        chv_errors::ErrorCode::SNAPSHOT_UNSUPPORTED_BACKEND
    );
    assert!(
        snapshot.human_summary.contains("snapshot"),
        "the summary must name the failure: {}",
        snapshot.human_summary
    );

    *opens.prepare_clone_refusal.lock().unwrap() = Some((
        chv_errors::ErrorCode::CLONE_CAPACITY.to_string(),
        "destination is full".to_string(),
    ));
    let clone = proto::lifecycle_service_server::LifecycleService::clone_volume(
        &server,
        Request::new(proto::CloneVolumeRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            source_volume_id: "vol-clone-src".to_string(),
            target_volume_id: "vol-clone-refused".to_string(),
        }),
    )
    .await
    .expect("an in-band refusal is an ack, not a gRPC transport error")
    .into_inner()
    .result
    .expect("ack must carry result meta");
    assert_eq!(
        clone.status,
        chv_common::ACK_STATUS_FAILED,
        "a refused clone must never be acked ok"
    );
    assert_eq!(clone.error_code, chv_errors::ErrorCode::CLONE_CAPACITY);
    assert!(
        clone.human_summary.contains("clone"),
        "the summary must name the failure: {}",
        clone.human_summary
    );
}

/// ADR-053 O2a: a post-side-effect `OUTCOME_UNKNOWN` on a shared legacy
/// copy wrapper is ambiguous, not a terminal refusal. The handler keeps a
/// gRPC status, drops its replay guard so a retry can start, and the
/// retry succeeds once stord answers normally (no cached terminal ack).
#[tokio::test]
async fn legacy_snapshot_outcome_unknown_stays_non_terminal_and_retryable() {
    let (server, opens, _dir) = create_volume_test_server().await;
    *opens.prepare_snapshot_refusal.lock().unwrap() = Some((
        chv_errors::ErrorCode::OUTCOME_UNKNOWN.to_string(),
        "carrier grew before claim commit".to_string(),
    ));

    let error = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
        &server,
        copy_request(snapshot_request(), true),
    )
    .await
    .expect_err("ambiguous OUTCOME_UNKNOWN must not become a terminal ack");
    assert_eq!(error.code(), tonic::Code::Internal);
    assert!(
        error.message().contains("OUTCOME_UNKNOWN"),
        "the gRPC status must preserve the ambiguous stord cause: {}",
        error.message()
    );
    assert_eq!(
        server.legacy_copy_replay.live_len(),
        0,
        "the ambiguous attempt must release its live guard for retry"
    );
    assert_eq!(
        server.legacy_copy_replay.completed_len(),
        0,
        "ambiguity must not be cached as a terminal refusal"
    );
    assert_eq!(snapshot_calls(&opens), 1);

    let retry = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
        &server,
        copy_request(snapshot_request(), true),
    )
    .await
    .expect("the retry after ambiguity must be an ack")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(retry.status, chv_common::ACK_STATUS_OK);
    assert_eq!(
        snapshot_calls(&opens),
        2,
        "the retry must reach stord instead of replaying a terminal refusal"
    );
}

/// #980: the legacy restore/delete handlers must not ack `ok` when stord
/// refused in-band (same defect class #978 fixed for snapshot/clone). The
/// mock answers RPC-OK with a typed refusal, so this pins the handler's
/// refusal→`ResultMeta` mapping end to end.
#[tokio::test]
async fn legacy_restore_and_delete_acks_report_stord_refusal() {
    let (server, opens, _dir) = create_volume_test_server().await;

    *opens.restore_snapshot_refusal.lock().unwrap() = Some((
        chv_errors::ErrorCode::RESOURCE_EXHAUSTED.to_string(),
        "snapshot rollback ran out of space".to_string(),
    ));
    let restore = proto::lifecycle_service_server::LifecycleService::restore_volume(
        &server,
        Request::new(proto::RestoreVolumeRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            volume_id: "vol-restore-refused".to_string(),
            snapshot_name: "snap-restore-refused".to_string(),
            expected_generation: 0,
            backend_class: String::new(),
            volume_spec_json: Vec::new(),
            owner_id: String::new(),
            volume_kind: String::new(),
        }),
    )
    .await
    .expect("an in-band refusal is an ack, not a gRPC transport error")
    .into_inner()
    .result
    .expect("ack must carry result meta");
    assert_eq!(
        restore.status,
        chv_common::ACK_STATUS_FAILED,
        "a refused restore must never be acked ok"
    );
    assert_eq!(
        restore.error_code,
        chv_errors::ErrorCode::RESOURCE_EXHAUSTED
    );
    assert!(
        restore.human_summary.contains("restore_snapshot"),
        "the summary must name the failure: {}",
        restore.human_summary
    );

    let delete_refusal = chv_errors::ChvError::NotFound {
        resource: "session".to_string(),
        id: "vol-delete-refused".to_string(),
    };
    *opens.delete_snapshot_refusal.lock().unwrap() = Some((
        chv_errors::ErrorCode::NOT_FOUND.to_string(),
        delete_refusal.to_string(),
    ));
    let delete = proto::lifecycle_service_server::LifecycleService::delete_volume_snapshot(
        &server,
        Request::new(proto::DeleteVolumeSnapshotRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            volume_id: "vol-delete-refused".to_string(),
            snapshot_name: "snap-delete-refused".to_string(),
            expected_generation: 1,
            backend_class: "local".to_string(),
            volume_spec_json: Vec::new(),
            owner_id: "u-operator".to_string(),
            volume_kind: "data".to_string(),
        }),
    )
    .await
    .expect("an in-band refusal is an ack, not a gRPC transport error")
    .into_inner()
    .result
    .expect("ack must carry result meta");
    assert_eq!(
        delete.status,
        chv_common::ACK_STATUS_FAILED,
        "a refused delete must never be acked ok"
    );
    assert_eq!(delete.error_code, chv_errors::ErrorCode::NOT_FOUND);
    assert_eq!(
        delete.human_summary,
        delete_refusal.to_string(),
        "the ack must carry exactly the missing-session identity, not the volume"
    );
}

/// #978: only a typed refusal becomes an in-band ack. A transport/RPC
/// failure has no trustworthy typed refusal to report, so the handler
/// keeps today's gRPC status for the control plane to retry.
#[test]
fn typed_refusal_meta_keeps_transport_failures_as_statuses() {
    let refusal = ChvError::SnapshotUnsupportedBackend {
        volume_id: "vol-a".to_string(),
        backend: "stord".to_string(),
        reason: "qcow2 source is not supported".to_string(),
    };
    let meta = typed_refusal_meta("op-1", "7".to_string(), &refusal)
        .expect("a typed refusal is an in-band ack");
    assert_eq!(meta.status, chv_common::ACK_STATUS_FAILED);
    assert_eq!(
        meta.error_code,
        chv_errors::ErrorCode::SNAPSHOT_UNSUPPORTED_BACKEND
    );
    assert_eq!(meta.operation_id, "op-1");
    assert_eq!(meta.node_observed_generation, "7");

    let transport = ChvError::BackendUnavailable {
        backend: "stord".to_string(),
        reason: "transport error".to_string(),
    };
    assert!(
        typed_refusal_meta("op-1", "7".to_string(), &transport).is_none(),
        "a transport failure must stay a gRPC status"
    );

    // OUTCOME_UNKNOWN is post-side-effect ambiguity, not a terminal
    // caller refusal: keep it a gRPC status so the dispatch remains
    // non-terminal instead of acking Failed with a definitive code.
    let ambiguous = ChvError::OutcomeUnknown {
        operation: "stord prepare_snapshot".to_string(),
        reason: "side effects may have been applied".to_string(),
    };
    assert!(
        typed_refusal_meta("op-1", "7".to_string(), &ambiguous).is_none(),
        "post-side-effect ambiguity must not become a terminal ack"
    );

    // #981: an unmapped stord code is mapped to a typed InvalidArgument
    // (fail closed toward terminal). This must become an in-band Failed
    // ack carrying the raw code, so the CP writes a terminal row instead
    // of re-dispatching forever.
    let unmapped = ChvError::InvalidArgument {
        field: "stord prepare_clone".to_string(),
        reason: "unmapped stord code NEW_CODE: backend said no".to_string(),
    };
    let meta = typed_refusal_meta("op-1", "7".to_string(), &unmapped)
        .expect("an unmapped-code refusal is an in-band ack");
    assert_eq!(meta.status, chv_common::ACK_STATUS_FAILED);
    assert_eq!(meta.error_code, chv_errors::ErrorCode::INVALID_ARGUMENT);
    assert!(
        meta.human_summary.contains("NEW_CODE"),
        "the in-band ack must carry the raw stord code: {}",
        meta.human_summary
    );
}

/// E07.3: test CP authority for the agent-level lease wiring. The real
/// authority is the lazy mTLS client; these tests pin the agent's
/// acquire-before-open / release-after-close behavior, so the mock only
/// needs to return a committed lease or a contract refusal.
#[derive(Default)]
struct MockLeaseAuthority {
    next_epoch: std::sync::atomic::AtomicU64,
    acquire_error: std::sync::Mutex<Option<chv_errors::ChvError>>,
    release_error: std::sync::Mutex<Option<chv_errors::ChvError>>,
    releases: std::sync::Mutex<Vec<(String, u64, String)>>,
    acquires: std::sync::atomic::AtomicUsize,
    /// Row returned by `get` (consumed once), used by the explicit
    /// start/reboot authority verification.
    get_result: std::sync::Mutex<Option<Option<proto::VolumeLease>>>,
    /// Fail-closed CP error surfaced by `get`.
    get_error: std::sync::Mutex<Option<chv_errors::ChvError>>,
    /// E09: `(volume_id, purpose)` for every acquire, so a test can pin
    /// that a prepared disk acquired the `handoff_prepare` ticket rather
    /// than a write lease.
    requests: std::sync::Mutex<Vec<(String, i32)>>,
}

impl MockLeaseAuthority {
    fn granting(epoch: u64) -> Arc<Self> {
        let authority = Arc::new(Self::default());
        authority
            .next_epoch
            .store(epoch, std::sync::atomic::Ordering::SeqCst);
        authority
    }
}

#[async_trait::async_trait]
impl crate::volume_lease_client::VolumeLeaseAuthority for MockLeaseAuthority {
    async fn acquire(
        &self,
        node_id: &str,
        volume_id: &str,
        operation_id: &str,
        purpose: proto::VolumeLeasePurpose,
    ) -> Result<proto::VolumeLease, chv_errors::ChvError> {
        self.acquires
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.requests
            .lock()
            .unwrap()
            .push((volume_id.to_string(), purpose as i32));
        if let Some(error) = self.acquire_error.lock().unwrap().take() {
            return Err(error);
        }
        if purpose == proto::VolumeLeasePurpose::HandoffPrepare {
            // E09: the CP hands a destination a non-writable ticket at
            // E+1 owned by the still-live source. The destination's open
            // must not present it as a write grant.
            let handoff_epoch = self.next_epoch.load(std::sync::atomic::Ordering::SeqCst);
            return Ok(proto::VolumeLease {
                volume_id: volume_id.to_string(),
                owner_node_id: "node-source".to_string(),
                epoch: handoff_epoch.saturating_sub(1),
                state: proto::VolumeLeaseState::HandoffPrepared as i32,
                operation_id: operation_id.to_string(),
                purpose: proto::VolumeLeasePurpose::HandoffPrepare as i32,
                acquired_unix_ms: 1,
                renewed_unix_ms: 1,
                expires_unix_ms: 1_700_000_030_000,
                handoff_destination_node_id: Some(node_id.to_string()),
                handoff_epoch: Some(handoff_epoch),
                violation_reason: None,
            });
        }
        Ok(proto::VolumeLease {
            volume_id: volume_id.to_string(),
            owner_node_id: node_id.to_string(),
            epoch: self.next_epoch.load(std::sync::atomic::Ordering::SeqCst),
            state: proto::VolumeLeaseState::Held as i32,
            operation_id: operation_id.to_string(),
            purpose: proto::VolumeLeasePurpose::Write as i32,
            acquired_unix_ms: 1,
            renewed_unix_ms: 1,
            expires_unix_ms: 1_700_000_030_000,
            handoff_destination_node_id: None,
            handoff_epoch: None,
            violation_reason: None,
        })
    }

    async fn renew(
        &self,
        node_id: &str,
        volume_id: &str,
        epoch: u64,
    ) -> Result<proto::VolumeLease, chv_errors::ChvError> {
        Ok(proto::VolumeLease {
            volume_id: volume_id.to_string(),
            owner_node_id: node_id.to_string(),
            epoch,
            state: proto::VolumeLeaseState::Held as i32,
            operation_id: "op".to_string(),
            purpose: proto::VolumeLeasePurpose::Write as i32,
            acquired_unix_ms: 1,
            renewed_unix_ms: 1,
            expires_unix_ms: 1_700_000_030_000,
            handoff_destination_node_id: None,
            handoff_epoch: None,
            violation_reason: None,
        })
    }

    async fn release(
        &self,
        _node_id: &str,
        volume_id: &str,
        epoch: u64,
        reason: &str,
    ) -> Result<(), chv_errors::ChvError> {
        self.releases
            .lock()
            .unwrap()
            .push((volume_id.to_string(), epoch, reason.to_string()));
        match self.release_error.lock().unwrap().take() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    async fn get(
        &self,
        _volume_id: &str,
    ) -> Result<Option<proto::VolumeLease>, chv_errors::ChvError> {
        if let Some(error) = self.get_error.lock().unwrap().take() {
            return Err(error);
        }
        Ok(self.get_result.lock().unwrap().take().flatten())
    }

    async fn report_volume_lease_violation(
        &self,
        _node_id: &str,
        _volume_id: &str,
        _epoch: u64,
        _kind: &str,
        _reason: &str,
    ) -> Result<bool, chv_errors::ChvError> {
        Ok(true)
    }
}

/// Like [`create_volume_test_server`], plus a class-`nfs` lease manager
/// backed by the mock CP authority and the same recording stord. Returns
/// the authority so a test can seed a refusal and inspect releases.
async fn create_volume_test_server_with_leases(
    authority: Arc<MockLeaseAuthority>,
) -> (AgentServer, StordOpenLog, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("stord.sock");
    let opens = StordOpenLog::default();

    {
        let opens = opens.clone();
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        MockStord {
                            opens,
                            ..Default::default()
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let cache = Arc::new(tokio::sync::Mutex::new(cache));
    let manager = crate::volume_lease_client::VolumeLeaseManager::new(
        authority,
        Arc::new(crate::volume_lease_client::StordLeaseWitness::new(
            socket.clone(),
        )),
        "node-1",
        cache.clone(),
        None,
    );
    let server = AgentServer::new(
        cache,
        VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
        socket,
        std::path::PathBuf::from("/run/chv/nwd/api.sock"),
        None,
        dir.path().to_path_buf(),
    )
    .with_volume_leases(manager);
    (server, opens, dir)
}

fn create_volume_request(volume_id: &str, spec_json: &[u8]) -> proto::CreateVolumeRequest {
    proto::CreateVolumeRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        volume: Some(proto::VolumeMutationSpec {
            volume_id: volume_id.to_string(),
            vm_id: String::new(),
            volume_spec_json: spec_json.to_vec(),
        }),
        owner_id: "u-operator".to_string(),
        volume_kind: "data".to_string(),
    }
}

fn core_create_volume_request(
    operation_id: &str,
    volume_id: &str,
    spec_json: &[u8],
    owner_id: &str,
    volume_kind: &str,
) -> proto::CreateVolumeRequest {
    proto::CreateVolumeRequest {
        meta: Some(proto::RequestMeta {
            operation_id: operation_id.to_string(),
            requested_by: "cp".to_string(),
            target_node_id: "node-1".to_string(),
            desired_state_version: "1".to_string(),
            request_unix_ms: 1,
        }),
        node_id: "node-1".to_string(),
        volume: Some(proto::VolumeMutationSpec {
            volume_id: volume_id.to_string(),
            vm_id: String::new(),
            volume_spec_json: spec_json.to_vec(),
        }),
        owner_id: owner_id.to_string(),
        volume_kind: volume_kind.to_string(),
    }
}

#[tokio::test]
async fn core_managed_create_volume_journals_local_data_create_and_replays() {
    let (server, authority, _dir, join) = shim_server().await;
    let request = || {
        core_create_volume_request(
            "op-core-create-local",
            "vol-core-create-local",
            br#"{"backend_class":"local","size_bytes":4096,"image_type":"raw","migratable":true}"#,
            "u-operator",
            "data",
        )
    };
    let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("qualified core-managed create must be accepted");
    let ack = resp.into_inner().result.expect("ack result");
    assert_eq!(
        ack.status,
        chv_common::ACK_STATUS_IN_PROGRESS,
        "a journaled-but-unexecuted create is in progress, never ok"
    );

    let operations = authority.operations().await.unwrap();
    let entries: Vec<_> = operations
        .iter()
        .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::CreateVolume)
        .collect();
    assert_eq!(entries.len(), 1, "exactly one create row journaled");
    let entry = entries[0];
    assert_eq!(
        entry.operation.subject,
        cellhv_core_types::OperationSubject::Volume(
            cellhv_core_types::VolumeId::new("vol-core-create-local").unwrap()
        )
    );
    let command: cellhv_core_operations::MutationCommand =
        serde_json::from_value(entry.request["command"].clone()).expect("command decodes");
    let cellhv_core_operations::MutationCommand::CreateVolume {
        volume_id,
        source_generation,
        backend_class,
        size_bytes,
        image_type,
        migratable,
        nfs_mount_path,
        nfs_fsid,
        owner_id,
        volume_kind,
    } = command
    else {
        panic!("expected CreateVolume command");
    };
    assert_eq!(volume_id.as_str(), "vol-core-create-local");
    assert_eq!(source_generation, cellhv_core_types::ResourceVersion::ONE);
    assert_eq!(backend_class, "local");
    assert_eq!(size_bytes, 4096);
    assert_eq!(image_type.as_deref(), Some("raw"));
    assert_eq!(migratable, Some(true));
    assert_eq!(nfs_mount_path, None);
    assert_eq!(nfs_fsid, None);
    assert_eq!(owner_id, "u-operator");
    assert_eq!(volume_kind, "data");

    // GetOperationStatus maps CreateVolume to its volume subject and kind.
    let observation = observed_operation(
        observe_core_status(
            &server,
            core_status_request(
                "op-core-create-local",
                proto::CoreOperationKind::CreateVolume,
                "vol-core-create-local",
                1,
            ),
        )
        .await
        .expect("create status readable"),
    );
    assert_eq!(
        observation.state,
        proto::CoreOperationState::Accepted as i32
    );
    assert_eq!(
        observation.kind,
        proto::CoreOperationKind::CreateVolume as i32
    );
    assert_eq!(observation.subject_id, "vol-core-create-local");

    // Replay returns the accepted/in-progress ack, then terminal ok once
    // the executor finishes, without journaling a duplicate row.
    let replay = proto::lifecycle_service_server::LifecycleService::create_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("in-progress replay ack");
    assert_eq!(
        replay.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS
    );
    let operation_id = entry.operation.id.clone();
    let token = cellhv_core_operations::AttemptToken::new("core-create-attempt").unwrap();
    authority
        .execution_handle()
        .claim_attempt(operation_id.clone(), token.clone())
        .await
        .expect("claim create");
    authority
        .execution_handle()
        .finish(
            operation_id,
            token,
            cellhv_core_operations::TerminalOutcome::Succeeded(None),
        )
        .await
        .expect("finish create");
    let replay = proto::lifecycle_service_server::LifecycleService::create_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("terminal replay ack");
    let ack = replay.into_inner().result.unwrap();
    assert_eq!(ack.status, chv_common::ACK_STATUS_OK);

    // Reusing the external operation id with different parameters is
    // refused and never creates a second journal row.
    let conflict = proto::lifecycle_service_server::LifecycleService::create_volume(
        &server,
        Request::new(core_create_volume_request(
            "op-core-create-local",
            "vol-core-create-local",
            br#"{"backend_class":"local","size_bytes":8192,"image_type":"raw","migratable":true}"#,
            "u-operator",
            "data",
        )),
    )
    .await
    .expect_err("different parameters must not replay as success");
    assert!(
        matches!(
            conflict.code(),
            tonic::Code::AlreadyExists | tonic::Code::InvalidArgument
        ),
        "unexpected conflict code: {}",
        conflict.code()
    );
    let after = authority.operations().await.unwrap();
    assert_eq!(
        after
            .iter()
            .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::CreateVolume)
            .count(),
        1
    );

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn core_managed_create_volume_refuses_unqualified_requests_before_journal() {
    let (server, authority, _dir, join) = shim_server().await;
    let max_plus_one = chv_hypervisor_api::resources::MAX_VOLUME_BYTES as u64 + 1;
    let oversized = format!(r#"{{"size_bytes":{max_plus_one}}}"#);
    let cases: Vec<(&str, String, Vec<u8>, String, String)> = vec![
        (
            "unsafe id",
            "../vol".to_string(),
            br#"{"size_bytes":4096}"#.to_vec(),
            "u-operator".to_string(),
            "data".to_string(),
        ),
        (
            "non-local class",
            "vol-bad".to_string(),
            br#"{"backend_class":"lvm","size_bytes":4096}"#.to_vec(),
            "u-operator".to_string(),
            "data".to_string(),
        ),
        (
            "nfs export block",
            "vol-bad".to_string(),
            br#"{"size_bytes":4096,"nfs":{"mount_path":"/mnt/x","fsid":"0x1","image_type":"raw","migratable":true}}"#.to_vec(),
            "u-operator".to_string(),
            "data".to_string(),
        ),
        (
            "nfs field",
            "vol-bad".to_string(),
            br#"{"size_bytes":4096,"nfs_fsid":"0x1"}"#.to_vec(),
            "u-operator".to_string(),
            "data".to_string(),
        ),
        (
            "declared qcow2",
            "vol-bad".to_string(),
            br#"{"backend_class":"local","size_bytes":4096,"image_type":"qcow2"}"#.to_vec(),
            "u-operator".to_string(),
            "data".to_string(),
        ),
        (
            "zero size",
            "vol-bad".to_string(),
            br#"{"size_bytes":0}"#.to_vec(),
            "u-operator".to_string(),
            "data".to_string(),
        ),
        (
            "oversized",
            "vol-bad".to_string(),
            oversized.into_bytes(),
            "u-operator".to_string(),
            "data".to_string(),
        ),
        (
            "empty owner",
            "vol-bad".to_string(),
            br#"{"size_bytes":4096}"#.to_vec(),
            "".to_string(),
            "data".to_string(),
        ),
        (
            "path-like owner",
            "vol-bad".to_string(),
            br#"{"size_bytes":4096}"#.to_vec(),
            "../owner".to_string(),
            "data".to_string(),
        ),
        (
            "non-data kind",
            "vol-bad".to_string(),
            br#"{"size_bytes":4096}"#.to_vec(),
            "u-operator".to_string(),
            "root".to_string(),
        ),
        (
            "vm-attached create",
            "vol-bad".to_string(),
            br#"{"size_bytes":4096}"#.to_vec(),
            "u-operator".to_string(),
            "data".to_string(),
        ),
    ];
    for (index, (label, volume_id, spec, owner, kind)) in cases.into_iter().enumerate() {
        let mut request = core_create_volume_request(
            &format!("op-core-bad-{index}"),
            &volume_id,
            &spec,
            &owner,
            &kind,
        );
        if label == "vm-attached create" {
            request.volume.as_mut().unwrap().vm_id = "vm-1".to_string();
        }
        let error = proto::lifecycle_service_server::LifecycleService::create_volume(
            &server,
            Request::new(request),
        )
        .await
        .expect_err(label);
        assert_eq!(
            error.code(),
            tonic::Code::InvalidArgument,
            "{label} must be invalid_argument: {error}"
        );
    }
    assert!(
        authority
            .operations()
            .await
            .unwrap()
            .iter()
            .all(|entry| entry.operation.kind != cellhv_core_types::OperationKind::CreateVolume),
        "refused requests must journal nothing"
    );
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[allow(clippy::too_many_arguments)] // mirrors the proto resize request fields
fn core_resize_volume_request(
    operation_id: &str,
    volume_id: &str,
    new_size_bytes: u64,
    current_size_bytes: u64,
    expected_generation: u64,
    backend_class: &str,
    spec_json: &[u8],
    owner_id: &str,
    volume_kind: &str,
) -> proto::ResizeVolumeRequest {
    proto::ResizeVolumeRequest {
        meta: Some(proto::RequestMeta {
            operation_id: operation_id.to_string(),
            requested_by: "cp".to_string(),
            target_node_id: "node-1".to_string(),
            desired_state_version: "1".to_string(),
            request_unix_ms: 1,
        }),
        node_id: "node-1".to_string(),
        volume_id: volume_id.to_string(),
        new_size_bytes,
        expected_generation,
        backend_class: backend_class.to_string(),
        volume_spec_json: spec_json.to_vec(),
        owner_id: owner_id.to_string(),
        volume_kind: volume_kind.to_string(),
        current_size_bytes,
        attached_vm_id: String::new(),
        attachment_id: String::new(),
        online: false,
    }
}

#[tokio::test]
async fn core_managed_resize_volume_journals_local_detached_resize_and_replays() {
    let (server, authority, _dir, join) = shim_server().await;
    let request = || {
        core_resize_volume_request(
            "op-core-resize-local",
            "vol-core-resize-local",
            8192,
            4096,
            1,
            "local",
            br#"{"image_type":"raw","migratable":true}"#,
            "u-operator",
            "data",
        )
    };
    let resp = proto::lifecycle_service_server::LifecycleService::resize_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("qualified core-managed resize must be accepted");
    let ack = resp.into_inner().result.expect("ack result");
    assert_eq!(
        ack.status,
        chv_common::ACK_STATUS_IN_PROGRESS,
        "a journaled-but-unexecuted resize is in progress, never ok"
    );

    let operations = authority.operations().await.unwrap();
    let entries: Vec<_> = operations
        .iter()
        .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::ResizeVolume)
        .collect();
    assert_eq!(entries.len(), 1, "exactly one resize row journaled");
    let entry = entries[0];
    assert_eq!(
        entry.operation.subject,
        cellhv_core_types::OperationSubject::Volume(
            cellhv_core_types::VolumeId::new("vol-core-resize-local").unwrap()
        )
    );
    let command: cellhv_core_operations::MutationCommand =
        serde_json::from_value(entry.request["command"].clone()).expect("command decodes");
    let cellhv_core_operations::MutationCommand::ResizeVolume {
        volume_id,
        source_generation,
        expected_generation,
        backend_class,
        size_bytes,
        current_size_bytes,
        image_type,
        migratable,
        nfs_mount_path,
        nfs_fsid,
        owner_id,
        volume_kind,
        attached_vm_id,
        online,
        attachment_id,
    } = command
    else {
        panic!("expected ResizeVolume command");
    };
    assert!(attached_vm_id.is_none());
    assert!(!online);
    assert!(attachment_id.is_none());
    assert_eq!(volume_id.as_str(), "vol-core-resize-local");
    assert_eq!(source_generation, cellhv_core_types::ResourceVersion::ONE);
    assert_eq!(expected_generation, cellhv_core_types::ResourceVersion::ONE);
    assert_eq!(backend_class, "local");
    assert_eq!(size_bytes, 8192);
    assert_eq!(current_size_bytes, 4096);
    assert_eq!(image_type.as_deref(), Some("raw"));
    assert_eq!(migratable, Some(true));
    assert_eq!(nfs_mount_path, None);
    assert_eq!(nfs_fsid, None);
    assert_eq!(owner_id, "u-operator");
    assert_eq!(volume_kind, "data");

    // GetOperationStatus maps ResizeVolume to its volume subject and kind.
    let observation = observed_operation(
        observe_core_status(
            &server,
            core_status_request(
                "op-core-resize-local",
                proto::CoreOperationKind::ResizeVolume,
                "vol-core-resize-local",
                1,
            ),
        )
        .await
        .expect("resize status readable"),
    );
    assert_eq!(
        observation.state,
        proto::CoreOperationState::Accepted as i32
    );
    assert_eq!(
        observation.kind,
        proto::CoreOperationKind::ResizeVolume as i32
    );
    assert_eq!(observation.subject_id, "vol-core-resize-local");

    // Replay returns the accepted/in-progress ack, then terminal ok once
    // the executor finishes, without journaling a duplicate row.
    let replay = proto::lifecycle_service_server::LifecycleService::resize_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("in-progress replay ack");
    assert_eq!(
        replay.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS
    );
    let operation_id = entry.operation.id.clone();
    let token = cellhv_core_operations::AttemptToken::new("core-resize-attempt").unwrap();
    authority
        .execution_handle()
        .claim_attempt(operation_id.clone(), token.clone())
        .await
        .expect("claim resize");
    authority
        .execution_handle()
        .finish(
            operation_id,
            token,
            cellhv_core_operations::TerminalOutcome::Succeeded(None),
        )
        .await
        .expect("finish resize");
    let replay = proto::lifecycle_service_server::LifecycleService::resize_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("terminal replay ack");
    let ack = replay.into_inner().result.unwrap();
    assert_eq!(ack.status, chv_common::ACK_STATUS_OK);

    // Reusing the external operation id with different parameters is
    // refused and never creates a second journal row.
    let conflict = proto::lifecycle_service_server::LifecycleService::resize_volume(
        &server,
        Request::new(core_resize_volume_request(
            "op-core-resize-local",
            "vol-core-resize-local",
            16384,
            4096,
            1,
            "local",
            br#"{"image_type":"raw","migratable":true}"#,
            "u-operator",
            "data",
        )),
    )
    .await
    .expect_err("different parameters must not replay as success");
    assert!(
        matches!(
            conflict.code(),
            tonic::Code::AlreadyExists | tonic::Code::InvalidArgument
        ),
        "unexpected conflict code: {}",
        conflict.code()
    );
    let after = authority.operations().await.unwrap();
    assert_eq!(
        after
            .iter()
            .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::ResizeVolume)
            .count(),
        1
    );

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn core_managed_resize_volume_refuses_unqualified_requests_before_journal() {
    let (server, authority, _dir, join) = shim_server().await;
    const MAX_PLUS_ONE: u64 = chv_hypervisor_api::resources::MAX_VOLUME_BYTES as u64 + 1;
    let base = || {
        core_resize_volume_request(
            "op-core-resize-bad",
            "vol-bad",
            8192,
            4096,
            1,
            "local",
            br#"{"image_type":"raw","migratable":true}"#,
            "u-operator",
            "data",
        )
    };
    let mut cases: Vec<(&'static str, proto::ResizeVolumeRequest)> = Vec::new();
    let mut push = |label: &'static str, mutate: fn(&mut proto::ResizeVolumeRequest)| {
        let mut request = base();
        mutate(&mut request);
        cases.push((label, request));
    };
    push("unsafe volume id", |r| r.volume_id = "../vol".to_string());
    push("unsafe owner", |r| r.owner_id = "../owner".to_string());
    push("non-data kind", |r| r.volume_kind = "root".to_string());
    push("zero expected generation", |r| r.expected_generation = 0);
    push("non-local class", |r| r.backend_class = "lvm".to_string());
    push("zero old size", |r| r.current_size_bytes = 0);
    push("equal size", |r| r.new_size_bytes = 4096);
    push("shrink", |r| r.new_size_bytes = 2048);
    push("oversized", |r| r.new_size_bytes = MAX_PLUS_ONE);
    push("declared qcow2", |r| {
        r.volume_spec_json = br#"{"image_type":"qcow2"}"#.to_vec()
    });
    push("nfs block", |r| {
        r.volume_spec_json =
            br#"{"nfs":{"mount_path":"/mnt/x","fsid":"0x1","image_type":"raw","migratable":true}}"#
                .to_vec()
    });
    push("unknown spec key", |r| {
        r.volume_spec_json = br#"{"image_type":"raw","export_ref":"x"}"#.to_vec()
    });
    push("target node mismatch", |r| {
        r.meta.as_mut().unwrap().target_node_id = "node-2".to_string()
    });

    for (label, request) in cases {
        let error = proto::lifecycle_service_server::LifecycleService::resize_volume(
            &server,
            Request::new(request),
        )
        .await
        .expect_err(label);
        assert_eq!(
            error.code(),
            tonic::Code::InvalidArgument,
            "{label} must be invalid_argument: {error}"
        );
    }
    assert!(
        authority
            .operations()
            .await
            .unwrap()
            .iter()
            .all(|entry| entry.operation.kind != cellhv_core_types::OperationKind::ResizeVolume),
        "refused requests must journal nothing"
    );
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

async fn seed_core_online_resize_authority(
    authority: &cellhv_core_operations::AuthorityHandle,
    vm_id_text: &str,
    volume_id_text: &str,
    attachment_id: &str,
) {
    let vm_id = cellhv_core_types::VmId::new(vm_id_text).unwrap();
    let mut create = cellhv_core_operations::SubmitMutation {
        operation_id: cellhv_core_types::OperationId::new(format!(
            "online-seed-create-{vm_id_text}"
        ))
        .unwrap(),
        idempotency_scope: "online-resize-agent-tests".to_owned(),
        idempotency_key: cellhv_core_types::IdempotencyKey::new(format!(
            "online-seed-create-{vm_id_text}"
        ))
        .unwrap(),
        expected_vm_version: Some(cellhv_core_types::ResourceVersion::ONE),
        metadata: cellhv_core_types::OperationRequestMetadata {
            requested_by: "test-requester".to_owned(),
            external_operation_id: format!("online-seed-create-ext-{vm_id_text}"),
            request_unix_ms: 1,
            legacy_generation: None,
        },
        command: cellhv_core_operations::MutationCommand::CreateVm {
            definition: cellhv_core_types::VmDefinition {
                balloon: None,
                id: vm_id.clone(),
                display_name: None,
                description: None,
                labels: std::collections::BTreeMap::new(),
                name: format!("vm-{vm_id_text}"),
                boot: cellhv_core_types::BootSpec::new("/kernel").unwrap(),
                compute: cellhv_core_types::ComputeSpec::new(2, 1024).unwrap(),
                storage: vec![],
                networks: vec![],
                requested_power_state: cellhv_core_types::RequestedPowerState::Stopped,
                observed_power_state: cellhv_core_types::ObservedPowerState::Unknown,
                resource_version: cellhv_core_types::ResourceVersion::ONE,
                cloud_init_userdata: None,
                hypervisor_tuning: None,
                vsock: None,
                platform: None,
                media: Vec::new(),
                boot_order: Vec::new(),
            },
        },
    };
    create.metadata.legacy_generation = None;
    assert_eq!(
        authority.submit(create).await.unwrap().disposition,
        cellhv_core_operations::Acceptance::Accepted
    );
    authority
        .persist_observed_vm_state(
            vm_id.clone(),
            cellhv_core_types::ObservedPowerState::Stopped,
        )
        .await
        .unwrap();
    let version_now = authority.vm(vm_id.clone()).await.unwrap().resource_version;
    assert_eq!(
        authority
            .submit(cellhv_core_operations::SubmitMutation {
                operation_id: cellhv_core_types::OperationId::new(format!(
                    "online-seed-attach-{vm_id_text}"
                ))
                .unwrap(),
                idempotency_scope: "online-resize-agent-tests".to_owned(),
                idempotency_key: cellhv_core_types::IdempotencyKey::new(format!(
                    "online-seed-attach-{vm_id_text}"
                ))
                .unwrap(),
                expected_vm_version: Some(version_now),
                metadata: cellhv_core_types::OperationRequestMetadata {
                    requested_by: "test-requester".to_owned(),
                    external_operation_id: format!("online-seed-attach-ext-{vm_id_text}"),
                    request_unix_ms: 1,
                    legacy_generation: None,
                },
                command: cellhv_core_operations::MutationCommand::AttachVolume {
                    vm_id: vm_id.clone(),
                    attachment: cellhv_core_types::StorageAttachmentRef {
                        attachment_id: attachment_id.to_owned(),
                        storage_ref: volume_id_text.to_owned(),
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
            })
            .await
            .unwrap()
            .disposition,
        cellhv_core_operations::Acceptance::Accepted
    );
    let after_attach = authority.vm(vm_id.clone()).await.unwrap().resource_version;
    assert_eq!(
        authority
            .submit(cellhv_core_operations::SubmitMutation {
                operation_id: cellhv_core_types::OperationId::new(format!(
                    "online-seed-start-{vm_id_text}"
                ))
                .unwrap(),
                idempotency_scope: "online-resize-agent-tests".to_owned(),
                idempotency_key: cellhv_core_types::IdempotencyKey::new(format!(
                    "online-seed-start-{vm_id_text}"
                ))
                .unwrap(),
                expected_vm_version: Some(after_attach),
                metadata: cellhv_core_types::OperationRequestMetadata {
                    requested_by: "test-requester".to_owned(),
                    external_operation_id: format!("online-seed-start-ext-{vm_id_text}"),
                    request_unix_ms: 1,
                    legacy_generation: None,
                },
                command: cellhv_core_operations::MutationCommand::StartVm {
                    vm_id: vm_id.clone(),
                },
            })
            .await
            .unwrap()
            .disposition,
        cellhv_core_operations::Acceptance::Accepted
    );
    authority
        .persist_observed_vm_state(vm_id, cellhv_core_types::ObservedPowerState::Running)
        .await
        .unwrap();
}

fn core_online_resize_volume_request(
    operation_id: &str,
    volume_id: &str,
    attached_vm_id: &str,
    attachment_id: &str,
) -> proto::ResizeVolumeRequest {
    let mut request = core_resize_volume_request(
        operation_id,
        volume_id,
        8192,
        4096,
        1,
        "local",
        br#"{"image_type":"raw","migratable":true}"#,
        "u-operator",
        "data",
    );
    request.attached_vm_id = attached_vm_id.to_string();
    request.attachment_id = attachment_id.to_string();
    request.online = true;
    request
}

#[tokio::test]
async fn core_managed_online_resize_accepts_exact_attachment_and_replays() {
    let (server, authority, _dir, join) = shim_server().await;
    seed_core_online_resize_authority(&authority, "vm-online", "vol-online", "disk-online").await;
    let request = || {
        core_online_resize_volume_request(
            "op-online-resize",
            "vol-online",
            "vm-online",
            "disk-online",
        )
    };
    let resp = proto::lifecycle_service_server::LifecycleService::resize_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("qualified online resize must be accepted");
    let ack = resp.into_inner().result.expect("ack result");
    assert_eq!(ack.status, chv_common::ACK_STATUS_IN_PROGRESS);

    let operations = authority.operations().await.unwrap();
    let entries: Vec<_> = operations
        .iter()
        .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::ResizeVolume)
        .collect();
    assert_eq!(entries.len(), 1, "exactly one online resize row journaled");
    let entry = entries[0];
    let command: cellhv_core_operations::MutationCommand =
        serde_json::from_value(entry.request["command"].clone()).expect("command decodes");
    let cellhv_core_operations::MutationCommand::ResizeVolume {
        volume_id,
        attached_vm_id,
        online,
        attachment_id,
        size_bytes,
        current_size_bytes,
        ..
    } = command
    else {
        panic!("expected ResizeVolume command");
    };
    assert_eq!(volume_id.as_str(), "vol-online");
    assert_eq!(
        attached_vm_id.as_ref().map(|vm| vm.as_str()),
        Some("vm-online")
    );
    assert!(online);
    assert_eq!(attachment_id.as_deref(), Some("disk-online"));
    assert_eq!(size_bytes, 8192);
    assert_eq!(current_size_bytes, 4096);

    let observation = observed_operation(
        observe_core_status(
            &server,
            core_status_request(
                "op-online-resize",
                proto::CoreOperationKind::ResizeVolume,
                "vol-online",
                1,
            ),
        )
        .await
        .expect("online resize status readable"),
    );
    assert_eq!(
        observation.state,
        proto::CoreOperationState::Accepted as i32
    );

    let replay = proto::lifecycle_service_server::LifecycleService::resize_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("in-progress online replay ack");
    assert_eq!(
        replay.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS
    );
    let operation_id = entry.operation.id.clone();
    let token = cellhv_core_operations::AttemptToken::new("online-resize-attempt").unwrap();
    assert!(matches!(
        authority
            .execution_handle()
            .claim_attempt(operation_id.clone(), token.clone())
            .await
            .unwrap(),
        cellhv_core_operations::ClaimResult::Acquired(_)
    ));
    authority
        .execution_handle()
        .finish(
            operation_id.clone(),
            token,
            cellhv_core_operations::TerminalOutcome::Succeeded(Some(serde_json::json!({
                "capacity_exposed": true,
                "guest_grown": false,
            }))),
        )
        .await
        .unwrap();
    let replay = proto::lifecycle_service_server::LifecycleService::resize_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("terminal online replay ack");
    let ack = replay.into_inner().result.unwrap();
    assert_eq!(ack.status, chv_common::ACK_STATUS_OK);

    let observation = observed_operation(
        observe_core_status(
            &server,
            core_status_request(
                "op-online-resize",
                proto::CoreOperationKind::ResizeVolume,
                "vol-online",
                1,
            ),
        )
        .await
        .expect("succeeded online status readable"),
    );
    assert_eq!(
        observation.state,
        proto::CoreOperationState::Succeeded as i32
    );

    let conflict = proto::lifecycle_service_server::LifecycleService::resize_volume(
        &server,
        Request::new(core_online_resize_volume_request(
            "op-online-resize",
            "vol-online",
            "vm-online",
            "disk-other",
        )),
    )
    .await
    .expect_err("online attachment drift must not replay as success");
    assert!(matches!(
        conflict.code(),
        tonic::Code::AlreadyExists | tonic::Code::InvalidArgument
    ));
    assert_eq!(
        authority
            .operations()
            .await
            .unwrap()
            .iter()
            .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::ResizeVolume)
            .count(),
        1
    );
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn core_managed_online_resize_refuses_malformed_and_unqualified_before_journal() {
    let (server, authority, _dir, join) = shim_server().await;
    seed_core_online_resize_authority(&authority, "vm-online", "vol-online", "disk-online").await;
    let base = || {
        core_online_resize_volume_request("op-online-bad", "vol-online", "vm-online", "disk-online")
    };
    let mut cases: Vec<(&'static str, proto::ResizeVolumeRequest)> = Vec::new();
    let mut push = |label: &'static str, mutate: fn(&mut proto::ResizeVolumeRequest)| {
        let mut request = base();
        mutate(&mut request);
        cases.push((label, request));
    };
    push("online missing attachment_id", |r| r.attachment_id.clear());
    push("online unsafe attachment_id", |r| {
        r.attachment_id = "../disk".to_string()
    });
    push("online missing attached_vm_id", |r| {
        r.attached_vm_id.clear()
    });
    push("online wrong attachment_id", |r| {
        r.attachment_id = "disk-other".to_string()
    });
    push("online wrong attached_vm_id", |r| {
        r.attached_vm_id = "vm-other".to_string()
    });
    push("offline with attachment_id", |r| {
        r.online = false;
    });
    push("online missing attachment field but offline false", |r| {
        r.online = false;
        r.attachment_id.clear();
        r.attached_vm_id.clear();
    });
    push("online declared qcow2", |r| {
        r.volume_spec_json = br#"{"image_type":"qcow2"}"#.to_vec()
    });
    push("online nfs spec", |r| {
        r.volume_spec_json =
            br#"{"nfs":{"mount_path":"/mnt/x","fsid":"0x1","image_type":"raw","migratable":true}}"#
                .to_vec()
    });

    for (label, request) in cases {
        let error = proto::lifecycle_service_server::LifecycleService::resize_volume(
            &server,
            Request::new(request),
        )
        .await
        .expect_err(label);
        assert!(
            matches!(
                error.code(),
                tonic::Code::InvalidArgument | tonic::Code::FailedPrecondition
            ),
            "{label} must fail closed: {error}"
        );
        if label == "online wrong attachment_id" {
            assert!(
                error.message().contains("RESIZE_ATTACHMENT_ID_MISMATCH"),
                "{label}: {}",
                error.message()
            );
        }
    }
    assert!(
        authority
            .operations()
            .await
            .unwrap()
            .iter()
            .all(|entry| entry.operation.kind != cellhv_core_types::OperationKind::ResizeVolume),
        "refused online requests must journal nothing"
    );
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn core_managed_online_resize_partial_rearms_status_and_restart_requires_inspection() {
    let (server, authority, _dir, join) = shim_server().await;
    seed_core_online_resize_authority(&authority, "vm-online", "vol-online", "disk-online").await;
    let request = || {
        core_online_resize_volume_request(
            "op-online-partial",
            "vol-online",
            "vm-online",
            "disk-online",
        )
    };
    proto::lifecycle_service_server::LifecycleService::resize_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("online resize accepted");
    let operation_id = authority
        .operations()
        .await
        .unwrap()
        .into_iter()
        .find(|entry| entry.operation.kind == cellhv_core_types::OperationKind::ResizeVolume)
        .expect("online resize row")
        .operation
        .id;
    let token = cellhv_core_operations::AttemptToken::new("online-partial-attempt").unwrap();
    assert!(matches!(
        authority
            .execution_handle()
            .claim_attempt(operation_id.clone(), token.clone())
            .await
            .unwrap(),
        cellhv_core_operations::ClaimResult::Acquired(_)
    ));
    authority
        .execution_handle()
        .finish(
            operation_id.clone(),
            token,
            cellhv_core_operations::TerminalOutcome::Failed(serde_json::json!({
                "code": "RESIZE_STORAGE_GROWN_DEVICE_PENDING",
                "reason": "storage grown; device resize pending",
                "partial": true,
                "storage_grown": true,
                "device_pending": true,
            })),
        )
        .await
        .unwrap();

    let partial = observed_operation(
        observe_core_status(
            &server,
            core_status_request(
                "op-online-partial",
                proto::CoreOperationKind::ResizeVolume,
                "vol-online",
                1,
            ),
        )
        .await
        .expect("partial online status readable"),
    );
    assert_eq!(partial.state, proto::CoreOperationState::Failed as i32);
    assert_eq!(partial.error_code, "RESIZE_STORAGE_GROWN_DEVICE_PENDING");
    assert!(partial.error_message.contains("device resize pending"));

    // Retrying the same operation id re-arms the partial row and preserves
    // the durable journal identity; it is never a plain success or a new row.
    let rearmed = proto::lifecycle_service_server::LifecycleService::resize_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("same-op partial retry must rearm");
    assert_eq!(
        rearmed.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS
    );
    let rows: Vec<_> = authority
        .operations()
        .await
        .unwrap()
        .into_iter()
        .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::ResizeVolume)
        .collect();
    assert_eq!(rows.len(), 1, "rearm preserves the single resize row");
    assert_eq!(rows[0].operation.id, operation_id);
    assert_eq!(
        rows[0].operation.status,
        cellhv_core_types::OperationStatus::Accepted
    );
    let retry_token =
        cellhv_core_operations::AttemptToken::new("online-partial-retry-attempt").unwrap();
    assert!(matches!(
        authority
            .execution_handle()
            .claim_attempt(operation_id.clone(), retry_token.clone())
            .await
            .unwrap(),
        cellhv_core_operations::ClaimResult::Acquired(_)
    ));
    authority
        .execution_handle()
        .finish(
            operation_id.clone(),
            retry_token,
            cellhv_core_operations::TerminalOutcome::Succeeded(Some(serde_json::json!({
                "capacity_exposed": true,
                "guest_grown": false,
            }))),
        )
        .await
        .unwrap();
    let replay = proto::lifecycle_service_server::LifecycleService::resize_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("retried online replay ack");
    assert_eq!(
        replay.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_OK
    );
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();

    // Restart classifies an in-flight online resize as InspectRequired and
    // never schedules an automatic retry.
    let (server, authority, _dir, join) = shim_server().await;
    seed_core_online_resize_authority(
        &authority,
        "vm-online-restart",
        "vol-online-restart",
        "disk-online",
    )
    .await;
    let request = || {
        core_online_resize_volume_request(
            "op-online-restart",
            "vol-online-restart",
            "vm-online-restart",
            "disk-online",
        )
    };
    proto::lifecycle_service_server::LifecycleService::resize_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("online resize accepted before restart");
    let operation_id = authority
        .operations()
        .await
        .unwrap()
        .into_iter()
        .find(|entry| entry.operation.kind == cellhv_core_types::OperationKind::ResizeVolume)
        .expect("online resize row before restart")
        .operation
        .id;
    let token = cellhv_core_operations::AttemptToken::new("online-restart-attempt").unwrap();
    assert!(matches!(
        authority
            .execution_handle()
            .claim_attempt(operation_id.clone(), token.clone())
            .await
            .unwrap(),
        cellhv_core_operations::ClaimResult::Acquired(_)
    ));
    authority
        .execution_handle()
        .mark_operation_abandoned(operation_id.clone(), "AMBIGUOUS".to_string())
        .await
        .unwrap();
    let interrupted = observed_operation(
        observe_core_status(
            &server,
            core_status_request(
                "op-online-restart",
                proto::CoreOperationKind::ResizeVolume,
                "vol-online-restart",
                1,
            ),
        )
        .await
        .expect("interrupted online status readable"),
    );
    assert_eq!(
        interrupted.state,
        proto::CoreOperationState::InspectRequired as i32,
        "restart-interrupted in-flight online resize must require inspection"
    );
    assert!(interrupted.recovery_assessment.contains("classification="));
    let after = authority
        .operations()
        .await
        .unwrap()
        .into_iter()
        .find(|entry| entry.operation.id == operation_id)
        .expect("interrupted row retained");
    assert_eq!(
        after.operation.status,
        cellhv_core_types::OperationStatus::Running
    );
    assert!(
        after.recovery_assessment.is_some(),
        "status read retains the restart interruption marker"
    );
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn legacy_resize_volume_refuses_online_intent_without_core_authority() {
    let server = test_server();
    let mut online = core_online_resize_volume_request(
        "op-legacy-online-refused",
        "vol-online",
        "vm-online",
        "disk-online",
    );
    let error = proto::lifecycle_service_server::LifecycleService::resize_volume(
        &server,
        Request::new(online.clone()),
    )
    .await
    .expect_err("legacy authority must refuse online resize");
    assert_eq!(error.code(), tonic::Code::FailedPrecondition);
    assert!(
        error.message().contains("Core-managed authority"),
        "refusal must name the missing Core authority: {}",
        error.message()
    );

    online.online = false;
    let error = proto::lifecycle_service_server::LifecycleService::resize_volume(
        &server,
        Request::new(online),
    )
    .await
    .expect_err("legacy authority must refuse attachment_id without online");
    assert_eq!(error.code(), tonic::Code::FailedPrecondition);
}

#[allow(clippy::too_many_arguments)] // mirrors the proto restore request fields
fn core_restore_volume_request(
    operation_id: &str,
    volume_id: &str,
    snapshot_name: &str,
    expected_generation: u64,
    backend_class: &str,
    spec_json: &[u8],
    owner_id: &str,
    volume_kind: &str,
) -> proto::RestoreVolumeRequest {
    proto::RestoreVolumeRequest {
        meta: Some(proto::RequestMeta {
            operation_id: operation_id.to_string(),
            requested_by: "cp".to_string(),
            target_node_id: "node-1".to_string(),
            desired_state_version: "1".to_string(),
            request_unix_ms: 1,
        }),
        node_id: "node-1".to_string(),
        volume_id: volume_id.to_string(),
        snapshot_name: snapshot_name.to_string(),
        expected_generation,
        backend_class: backend_class.to_string(),
        volume_spec_json: spec_json.to_vec(),
        owner_id: owner_id.to_string(),
        volume_kind: volume_kind.to_string(),
    }
}

#[tokio::test]
async fn core_managed_restore_volume_journals_local_detached_restore_and_replays() {
    let (server, authority, _dir, join) = shim_server().await;
    let request = || {
        core_restore_volume_request(
            "op-core-restore-local",
            "vol-core-restore-local",
            "snap-1",
            1,
            "local",
            br#"{"image_type":"raw","migratable":true}"#,
            "u-operator",
            "data",
        )
    };
    let resp = proto::lifecycle_service_server::LifecycleService::restore_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("qualified core-managed restore must be accepted");
    let ack = resp.into_inner().result.expect("ack result");
    assert_eq!(
        ack.status,
        chv_common::ACK_STATUS_IN_PROGRESS,
        "a journaled-but-unexecuted restore is in progress, never ok"
    );

    let operations = authority.operations().await.unwrap();
    let entries: Vec<_> = operations
        .iter()
        .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::RestoreVolume)
        .collect();
    assert_eq!(entries.len(), 1, "exactly one restore row journaled");
    let entry = entries[0];
    assert_eq!(
        entry.operation.subject,
        cellhv_core_types::OperationSubject::Volume(
            cellhv_core_types::VolumeId::new("vol-core-restore-local").unwrap()
        )
    );
    let command: cellhv_core_operations::MutationCommand =
        serde_json::from_value(entry.request["command"].clone()).expect("command decodes");
    let cellhv_core_operations::MutationCommand::RestoreVolume {
        volume_id,
        snapshot_name,
        source_generation,
        expected_generation,
        backend_class,
        volume_spec_json,
        owner_id,
        volume_kind,
    } = command
    else {
        panic!("expected RestoreVolume command");
    };
    assert_eq!(volume_id.as_str(), "vol-core-restore-local");
    assert_eq!(snapshot_name, "snap-1");
    assert_eq!(source_generation, cellhv_core_types::ResourceVersion::ONE);
    assert_eq!(expected_generation, cellhv_core_types::ResourceVersion::ONE);
    assert_eq!(backend_class, "local");
    assert_eq!(
        volume_spec_json,
        br#"{"image_type":"raw","migratable":true}"#.to_vec()
    );
    assert_eq!(owner_id, "u-operator");
    assert_eq!(volume_kind, "data");

    // GetOperationStatus maps RestoreVolume to its volume subject and kind.
    let observation = observed_operation(
        observe_core_status(
            &server,
            core_status_request(
                "op-core-restore-local",
                proto::CoreOperationKind::RestoreVolume,
                "vol-core-restore-local",
                1,
            ),
        )
        .await
        .expect("restore status readable"),
    );
    assert_eq!(
        observation.state,
        proto::CoreOperationState::Accepted as i32
    );
    assert_eq!(
        observation.kind,
        proto::CoreOperationKind::RestoreVolume as i32
    );
    assert_eq!(observation.subject_id, "vol-core-restore-local");

    // Replay returns the accepted/in-progress ack, then terminal ok once
    // the executor finishes, without journaling a duplicate row.
    let replay = proto::lifecycle_service_server::LifecycleService::restore_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("in-progress replay ack");
    assert_eq!(
        replay.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS
    );
    let operation_id = entry.operation.id.clone();
    let token = cellhv_core_operations::AttemptToken::new("core-restore-attempt").unwrap();
    authority
        .execution_handle()
        .claim_attempt(operation_id.clone(), token.clone())
        .await
        .expect("claim restore");
    authority
        .execution_handle()
        .finish(
            operation_id,
            token,
            cellhv_core_operations::TerminalOutcome::Succeeded(None),
        )
        .await
        .expect("finish restore");
    let replay = proto::lifecycle_service_server::LifecycleService::restore_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("terminal replay ack");
    let ack = replay.into_inner().result.unwrap();
    assert_eq!(ack.status, chv_common::ACK_STATUS_OK);

    // Reusing the external operation id with different parameters is
    // refused and never creates a second journal row.
    let conflict = proto::lifecycle_service_server::LifecycleService::restore_volume(
        &server,
        Request::new(core_restore_volume_request(
            "op-core-restore-local",
            "vol-core-restore-local",
            "snap-2",
            1,
            "local",
            br#"{"image_type":"raw","migratable":true}"#,
            "u-operator",
            "data",
        )),
    )
    .await
    .expect_err("different parameters must not replay as success");
    assert!(
        matches!(
            conflict.code(),
            tonic::Code::AlreadyExists | tonic::Code::InvalidArgument
        ),
        "unexpected conflict code: {}",
        conflict.code()
    );
    let after = authority.operations().await.unwrap();
    assert_eq!(
        after
            .iter()
            .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::RestoreVolume)
            .count(),
        1
    );

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn core_managed_restore_volume_refuses_unqualified_requests_before_journal() {
    let (server, authority, _dir, join) = shim_server().await;
    let base = || {
        core_restore_volume_request(
            "op-core-restore-bad",
            "vol-bad",
            "snap-1",
            1,
            "local",
            br#"{"image_type":"raw","migratable":true}"#,
            "u-operator",
            "data",
        )
    };
    let mut cases: Vec<(&'static str, proto::RestoreVolumeRequest)> = Vec::new();
    let mut push = |label: &'static str, mutate: fn(&mut proto::RestoreVolumeRequest)| {
        let mut request = base();
        mutate(&mut request);
        cases.push((label, request));
    };
    push("unsafe volume id", |r| r.volume_id = "../vol".to_string());
    push("empty snapshot name", |r| r.snapshot_name = String::new());
    push("unsafe snapshot name", |r| {
        r.snapshot_name = "../snap".to_string()
    });
    push("whitespace snapshot name", |r| {
        r.snapshot_name = " snap-1".to_string()
    });
    push("prefixed snapshot name", |r| {
        r.snapshot_name = "snapshot_name=snap-1".to_string()
    });
    push("zero expected generation", |r| r.expected_generation = 0);
    push("unsafe owner", |r| r.owner_id = "../owner".to_string());
    push("empty owner", |r| r.owner_id = String::new());
    push("non-data kind", |r| r.volume_kind = "root".to_string());
    push("non-local class", |r| r.backend_class = "lvm".to_string());
    push("nfs class", |r| r.backend_class = "nfs".to_string());
    push("unknown class", |r| r.backend_class = "bogus".to_string());
    push("declared qcow2", |r| {
        r.volume_spec_json = br#"{"image_type":"qcow2"}"#.to_vec()
    });
    push("nfs block", |r| {
        r.volume_spec_json =
            br#"{"nfs":{"mount_path":"/mnt/x","fsid":"0x1","image_type":"raw","migratable":true}}"#
                .to_vec()
    });
    push("unknown spec key", |r| {
        r.volume_spec_json = br#"{"image_type":"raw","export_ref":"x"}"#.to_vec()
    });
    push("target node mismatch", |r| {
        r.meta.as_mut().unwrap().target_node_id = "node-2".to_string()
    });
    push("request node mismatch", |r| {
        r.node_id = "node-2".to_string()
    });

    for (label, request) in cases {
        let error = proto::lifecycle_service_server::LifecycleService::restore_volume(
            &server,
            Request::new(request),
        )
        .await
        .expect_err(label);
        let expected = if label == "request node mismatch" {
            tonic::Code::PermissionDenied
        } else {
            tonic::Code::InvalidArgument
        };
        assert_eq!(
            error.code(),
            expected,
            "{label} must be refused with {expected:?}: {error}"
        );
    }
    assert!(
        authority
            .operations()
            .await
            .unwrap()
            .iter()
            .all(|entry| entry.operation.kind != cellhv_core_types::OperationKind::RestoreVolume),
        "refused requests must journal nothing"
    );
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn create_volume_opens_with_size_class_and_dp5_locator() {
    // #513 PR 1 pin (DP2/DP5 — the load-bearing open-with-size): the
    // create handler opens the volume WITH the requested capacity in
    // the options map (NOT the attach path's option-less open — a
    // sizeless open cannot provision: the local backend's
    // create-on-open only fires on a sized open, and an absent LVM
    // LV without a size is refused), threads the spec_json's
    // `backend_class` (absent → local, the #510 B5 seam), and shapes
    // the DP5 locator per class: LVM carries the
    // /dev/mapper/{vg}-{vid} dm-path token; local keeps the legacy
    // CreateVm branch's `{volume_id}.img` default. The CP producer's
    // exact bytes (pinned CP-side by `volume_create_spec_json`) are
    // fed verbatim — the agent half of the contract pair.
    let (server, opens, _dir) = create_volume_test_server().await;

    // The CP producer's exact bytes for a class-carrying volume.
    let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
        &server,
        Request::new(create_volume_request(
            "vol-cr-lvm",
            br#"{"backend_class":"lvm","size_bytes":1073741824}"#,
        )),
    )
    .await;
    assert!(resp.is_ok(), "create must succeed: {:?}", resp.err());

    // The CP producer's exact bytes for a NULL-class volume: the
    // size-only payload (no backend_class key, no materialized
    // "local" — the agent's B5 default resolves it).
    let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
        &server,
        Request::new(create_volume_request(
            "vol-cr-bare",
            br#"{"size_bytes":536870912}"#,
        )),
    )
    .await;
    assert!(resp.is_ok(), "create must succeed: {:?}", resp.err());

    assert_eq!(
        opens.opens.lock().unwrap().as_slice(),
        [
            (
                "vol-cr-lvm".to_string(),
                "lvm".to_string(),
                "/dev/mapper/chv-vg-vol-cr-lvm".to_string(),
            ),
            (
                "vol-cr-bare".to_string(),
                "local".to_string(),
                "vol-cr-bare.img".to_string(),
            ),
        ],
        "the create open threads the class and shapes the DP5 locator"
    );
    let options = opens.open_options.lock().unwrap().clone();
    assert_eq!(
        options.len(),
        2,
        "every create open carries an options map: {options:?}"
    );
    assert_eq!(
        options[0].get("size_bytes").map(String::as_str),
        Some("1073741824"),
        "the LVM-class create open carries the requested capacity"
    );
    assert_eq!(
        options[1].get("size_bytes").map(String::as_str),
        Some("536870912"),
        "the NULL-class create open carries the requested capacity — the option the attach path's open never sends"
    );

    // A standalone create closes its provisioning session and never
    // caches the handle it just closed (B4): storing it would make a
    // later close/destroy target a dead session.
    let cache = server.cache.lock().await;
    assert!(!cache.volume_handles.contains_key("vol-cr-lvm"));
    assert!(!cache.volume_handles.contains_key("vol-cr-bare"));
    drop(cache);
    assert_eq!(
        opens.closes.lock().unwrap().as_slice(),
        [
            ("vol-cr-lvm".to_string(), "handle-1".to_string()),
            ("vol-cr-bare".to_string(), "handle-1".to_string()),
        ],
        "every successful create closes the session it opened"
    );
}

/// E07 round-4: a failed provisioning-session close keeps the handle and
/// `live_opens == 1`. Retrying the same create must repair that leftover
/// session, not open a second one (stord would be idempotent and still
/// have one session, so the retry's close would decrement 2→1 and release
/// nothing — the agent would renew the lease forever while reporting
/// success).
#[tokio::test]
async fn retried_create_repairs_the_leftover_provisioning_session_without_a_second_open() {
    let authority = MockLeaseAuthority::granting(3);
    let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;
    let spec = br#"{"backend_class":"nfs","size_bytes":1073741824,"nfs":{"fsid":"00000000000000ab","image_type":"raw","migratable":true,"mount_path":"/mnt/chv-shared"}}"#;

    // Attempt 1: the open succeeds, the provisioning close fails. The
    // handler keeps the handle and the lease and returns an error.
    *opens.fail_next_close.lock().unwrap() = Some("CLOSE_FAILED".to_string());
    let err = proto::lifecycle_service_server::LifecycleService::create_volume(
        &server,
        Request::new(create_volume_request("vol-retry-nfs", spec)),
    )
    .await
    .expect_err("the first create fails when the provisioning close fails");
    assert!(
        err.message().contains("could not be closed"),
        "attempt 1 keeps the documented close failure: {err}"
    );
    let manager = server.volume_leases.as_ref().expect("lease manager");
    assert!(manager.has_live_open("vol-retry-nfs"));
    assert!(!manager.is_attached_to_any("vol-retry-nfs"));
    assert!(
        server
            .cache
            .lock()
            .await
            .volume_handles
            .contains_key("vol-retry-nfs"),
        "attempt 1 caches the handle it could not close"
    );
    assert_eq!(opens.opens.lock().unwrap().len(), 1);

    // Attempt 2 repairs the leftover: it closes the cached handle and
    // releases the lease without calling open_volume again.
    let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
        &server,
        Request::new(create_volume_request("vol-retry-nfs", spec)),
    )
    .await;
    assert!(
        resp.is_ok(),
        "the retry must complete the create after repairing the session: {:?}",
        resp.err()
    );

    assert_eq!(
        opens.opens.lock().unwrap().len(),
        1,
        "the retry must never open a second provisioning session"
    );
    assert_eq!(
        opens.closes.lock().unwrap().as_slice(),
        [
            ("vol-retry-nfs".to_string(), "handle-1".to_string()),
            ("vol-retry-nfs".to_string(), "handle-1".to_string()),
        ],
        "attempt 1 failed its close; attempt 2 closes the same cached handle"
    );
    assert_eq!(
        authority.releases.lock().unwrap().as_slice(),
        [(
            "vol-retry-nfs".to_string(),
            3,
            REASON_CREATE_PROVISIONING_REPAIR.to_string()
        )],
        "the repaired close releases the lease exactly once, under the repair reason"
    );
    assert!(
        !manager.has_live_open("vol-retry-nfs"),
        "the stranded live open is gone after the retry"
    );
    assert!(
        !server
            .cache
            .lock()
            .await
            .volume_handles
            .contains_key("vol-retry-nfs"),
        "the repaired handle is evicted"
    );
}

/// E07 round-4: an in-band `NOT_FOUND` close is "already gone", matching
/// the destroy path and reconcile's attachment repair. There is no session
/// left to close, so the lease is still released and the create succeeds.
#[tokio::test]
async fn retried_create_treats_a_not_found_close_as_already_gone() {
    let authority = MockLeaseAuthority::granting(3);
    let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;
    let spec = br#"{"backend_class":"nfs","size_bytes":1073741824,"nfs":{"fsid":"00000000000000ab","image_type":"raw","migratable":true,"mount_path":"/mnt/chv-shared"}}"#;

    *opens.fail_next_close.lock().unwrap() = Some("CLOSE_FAILED".to_string());
    proto::lifecycle_service_server::LifecycleService::create_volume(
        &server,
        Request::new(create_volume_request("vol-retry-gone", spec)),
    )
    .await
    .expect_err("attempt 1 fails");

    *opens.fail_next_close.lock().unwrap() = Some("NOT_FOUND".to_string());
    let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
        &server,
        Request::new(create_volume_request("vol-retry-gone", spec)),
    )
    .await;
    assert!(
        resp.is_ok(),
        "a NOT_FOUND close means the session is already gone: {:?}",
        resp.err()
    );
    assert_eq!(opens.opens.lock().unwrap().len(), 1);
    assert_eq!(
        authority.releases.lock().unwrap().len(),
        1,
        "the lease is still released when the session is already gone"
    );
    assert!(!server
        .volume_leases
        .as_ref()
        .expect("lease manager")
        .has_live_open("vol-retry-gone"));
}

#[tokio::test]
async fn create_volume_threads_the_nfs_export_identity_into_locator_options() {
    // E07.2b: the standalone create spec_json is a map, so the same
    // `nfs` object is parsed and validated through the same seam as a
    // DiskSpec, then merged beside `size_bytes`.
    let (server, opens, _dir) =
        create_volume_test_server_with_leases(MockLeaseAuthority::granting(3)).await;

    let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
        &server,
        Request::new(create_volume_request(
            "vol-cr-nfs",
            br#"{"backend_class":"nfs","size_bytes":1073741824,"nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#,
        )),
    )
    .await;
    assert!(resp.is_ok(), "create must succeed: {:?}", resp.err());

    assert_eq!(
        opens.opens.lock().unwrap().as_slice(),
        [(
            "vol-cr-nfs".to_string(),
            "nfs".to_string(),
            "/mnt/chv-shared/vol-cr-nfs.img".to_string(),
        )]
    );
    let options = opens.open_options.lock().unwrap();
    let options = options.first().expect("one create open");
    assert_eq!(
        options.get("size_bytes").map(String::as_str),
        Some("1073741824")
    );
    assert_eq!(
        options.get("nfs_mount_path").map(String::as_str),
        Some("/mnt/chv-shared")
    );
    assert_eq!(
        options.get("nfs_fsid").map(String::as_str),
        Some("00000000000000ab")
    );
    assert_eq!(options.get("image_type").map(String::as_str), Some("raw"));
    assert_eq!(options.get("migratable").map(String::as_str), Some("true"));
}

#[tokio::test]
async fn create_volume_nfs_with_an_unpersistable_hint_never_reaches_stord() {
    // A committed grant whose hint cannot survive a restart must be
    // rolled back and refused before the stord open, not handed on.
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("stord.sock");
    let opens = StordOpenLog::default();
    {
        let opens = opens.clone();
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        MockStord {
                            opens,
                            ..Default::default()
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }
    let blocker = dir.path().join("blocked");
    std::fs::write(&blocker, b"not a directory").unwrap();
    let cache_path = blocker.join("cache.json");

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let cache = Arc::new(tokio::sync::Mutex::new(cache));
    let authority = MockLeaseAuthority::granting(3);
    let manager = crate::volume_lease_client::VolumeLeaseManager::new(
        authority.clone(),
        Arc::new(crate::volume_lease_client::StordLeaseWitness::new(
            socket.clone(),
        )),
        "node-1",
        cache.clone(),
        Some(cache_path),
    );
    let server = AgentServer::new(
        cache.clone(),
        VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
        socket,
        std::path::PathBuf::from("/run/chv/nwd/api.sock"),
        None,
        dir.path().to_path_buf(),
    )
    .with_volume_leases(manager);

    let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
        &server,
        Request::new(create_volume_request(
            "vol-cr-nfs",
            br#"{"backend_class":"nfs","size_bytes":1073741824,"nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#,
        )),
    )
    .await;
    let error = resp.expect_err("an unpersistable hint must refuse the create");
    assert!(
        error.message().contains("NFS_LEASE_HINT_UNPERSISTED:"),
        "{error}"
    );
    assert!(error.message().contains("vol-cr-nfs"), "{error}");
    assert!(
        opens.events.lock().unwrap().is_empty(),
        "no stord open may happen after the hint persistence failure"
    );
    assert_eq!(
        authority
            .releases
            .lock()
            .unwrap()
            .iter()
            .map(|(volume, epoch, reason)| (volume.as_str(), *epoch, reason.as_str()))
            .collect::<Vec<_>>(),
        [("vol-cr-nfs", 3, "lease_hint_persist_failed")],
        "the committed grant is rolled back"
    );
    assert!(cache.lock().await.volume_leases.is_empty());
}

#[tokio::test]
async fn create_volume_refuses_nfs_identity_errors_before_opening() {
    let (server, opens, _dir) = create_volume_test_server().await;

    for spec_json in [
        // nfs without the export identity.
        br#"{"backend_class":"nfs","size_bytes":1073741824}"# as &[u8],
        // non-nfs class carrying the identity must not be silently ignored.
        br#"{"backend_class":"local","size_bytes":1073741824,"nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":false}}"#,
    ] {
        let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
            &server,
            Request::new(create_volume_request("vol-cr-bad", spec_json)),
        )
        .await;
        assert_eq!(
            resp.unwrap_err().code(),
            tonic::Code::InvalidArgument,
            "spec must be refused before any stord open"
        );
    }
    assert!(opens.opens.lock().unwrap().is_empty());
}

#[tokio::test]
async fn create_volume_requires_a_positive_size_bytes() {
    // #513 PR 1 pin (the DP2 contract's hard edge): a spec_json with
    // no size (or a non-positive one) is rejected with
    // invalid_argument BEFORE any stord open — a sizeless create
    // would mint a volume the attach path can never materialize
    // (journal-only is not viable, design §2.4). The attach RPC's
    // option-less open is exactly what this handler must not do.
    let (server, opens, _dir) = create_volume_test_server().await;

    for (label, spec_json) in [
        ("no size key", b"{}" as &[u8]),
        ("zero size", br#"{"size_bytes":0}"#),
    ] {
        let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
            &server,
            Request::new(create_volume_request("vol-cr-nosize", spec_json)),
        )
        .await;
        let err = resp
            .err()
            .unwrap_or_else(|| panic!("{label} must be rejected"));
        assert_eq!(
            err.code(),
            tonic::Code::InvalidArgument,
            "{label} must be an invalid_argument: {err}"
        );
    }
    assert!(
        opens.opens.lock().unwrap().is_empty(),
        "no stord open may happen for a sizeless create"
    );
}

#[tokio::test]
async fn create_volume_rejects_unsafe_volume_ids() {
    // The volume id becomes a path component of the stord locator
    // (`{volume_id}.img`); a traversal id is rejected at the node
    // boundary (the prepare_vm_resources discipline) before any
    // open. E07.2b also rejects it at the nfs locator seam.
    let (server, opens, _dir) = create_volume_test_server().await;

    for (volume_id, spec_json) in [
        ("../../escape", br#"{"size_bytes":1024}"# as &[u8]),
        (
            "../escape-nfs",
            br#"{"backend_class":"nfs","size_bytes":1024,"nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#,
        ),
    ] {
        let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
            &server,
            Request::new(create_volume_request(volume_id, spec_json)),
        )
        .await;
        assert_eq!(
            resp.expect_err("traversal id must be rejected").code(),
            tonic::Code::InvalidArgument,
            "unsafe volume id {volume_id:?} must be refused"
        );
    }
    assert!(
        opens.opens.lock().unwrap().is_empty(),
        "no stord open may happen for an unsafe volume id"
    );
}

#[tokio::test]
async fn create_volume_nfs_open_carries_the_exact_committed_grant() {
    // E07.3: the CP commit happens BEFORE stord is contacted, and the
    // grant stord receives is exactly the committed lease (epoch, holder,
    // operation, expiry) — not a locally invented one.
    let authority = MockLeaseAuthority::granting(7);
    let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;

    let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
        &server,
        Request::new(create_volume_request(
            "vol-cr-grant",
            br#"{"backend_class":"nfs","size_bytes":1073741824,"nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#,
        )),
    )
    .await;
    assert!(resp.is_ok(), "create must succeed: {:?}", resp.err());
    assert_eq!(
        authority.acquires.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "a class nfs open must acquire exactly one grant"
    );
    assert_eq!(
        opens.open_leases.lock().unwrap().as_slice(),
        [Some(chv_stord_api::chv_stord_api::VolumeLeaseGrant {
            lease_epoch: 7,
            lease_holder_node_id: "node-1".to_string(),
            lease_operation_id: "op-1".to_string(),
            lease_expires_unix_ms: 1_700_000_030_000,
        })],
        "stord must receive the exact committed grant"
    );
    assert_eq!(
        authority.releases.lock().unwrap().as_slice(),
        [(
            "vol-cr-grant".to_string(),
            7,
            REASON_CREATE_PROVISIONING_COMPLETE.to_string()
        )],
        "a standalone create must release its provisioning lease after closing, \
         and must not label that release as a destroy (E07 review D4)"
    );
    assert!(
        !server
            .cache
            .lock()
            .await
            .volume_leases
            .contains_key("vol-cr-grant"),
        "a create must not leave a live lease hint behind"
    );
}

#[tokio::test]
async fn standalone_nfs_create_attach_detach_returns_authority_to_the_cluster() {
    // B4 (contract §4 rule 10): a standalone create must not keep the
    // provisioning session open, and it must not retain the lease. A later
    // attach re-opens and re-acquires; a detach closes and releases again,
    // leaving no local claim that would keep another node out.
    let authority = MockLeaseAuthority::granting(7);
    let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;
    let spec = br#"{"backend_class":"nfs","size_bytes":1073741824,"nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#;
    let volume_id = "vol-nfs-cycle";

    proto::lifecycle_service_server::LifecycleService::create_volume(
        &server,
        Request::new(create_volume_request(volume_id, spec)),
    )
    .await
    .expect("create");

    assert!(
        opens
            .closes
            .lock()
            .unwrap()
            .iter()
            .any(|(closed, _)| closed == volume_id),
        "the create must close its provisioning session"
    );
    {
        let cache = server.cache.lock().await;
        assert!(
            !cache.volume_handles.contains_key(volume_id),
            "the create must not cache the handle it just closed"
        );
        assert!(
            !cache.volume_leases.contains_key(volume_id),
            "the create must not leave a lease hint behind"
        );
    }
    let manager = server.volume_leases.as_ref().expect("lease manager");
    assert!(
        !manager.has_live_open(volume_id),
        "the create must not leave a live open accounted"
    );

    proto::lifecycle_service_server::LifecycleService::attach_volume(
        &server,
        Request::new(proto::AttachVolumeRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            volume: Some(proto::VolumeMutationSpec {
                volume_id: volume_id.to_string(),
                vm_id: "vm-1".to_string(),
                volume_spec_json: spec.to_vec(),
            }),

            attachment_id: String::new(),
            online: false,
        }),
    )
    .await
    .expect("attach");
    assert_eq!(
        authority.acquires.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "attach must acquire again because the create released"
    );
    assert!(manager.has_live_open(volume_id));

    proto::lifecycle_service_server::LifecycleService::detach_volume(
        &server,
        Request::new(proto::DetachVolumeRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            volume_id: volume_id.to_string(),
            force: false,
        }),
    )
    .await
    .expect("detach");

    assert_eq!(
        authority.releases.lock().unwrap().as_slice(),
        [
            (
                volume_id.to_string(),
                7,
                REASON_CREATE_PROVISIONING_COMPLETE.to_string()
            ),
            (volume_id.to_string(), 7, REASON_VM_STOP.to_string()),
        ],
        "both the create and the detach must release the CP grant"
    );
    assert!(!manager.has_live_open(volume_id));
    {
        let cache = server.cache.lock().await;
        assert!(!cache.volume_handles.contains_key(volume_id));
        assert!(
            !cache.volume_leases.contains_key(volume_id),
            "a detached volume must leave no lease hint for a later re-acquire"
        );
    }
}

#[tokio::test]
async fn create_volume_nfs_refusal_never_reaches_stord() {
    // A CP `NFS_LEASE_HELD` refusal is not a reason to open (or create)
    // the volume: no stord RPC may happen, and the contract code must
    // survive into the gRPC status.
    let authority = MockLeaseAuthority::granting(7);
    *authority.acquire_error.lock().unwrap() = Some(chv_errors::ChvError::LeaseRefused {
        code: "NFS_LEASE_HELD".to_string(),
        volume_id: "vol-cr-held".to_string(),
        message: "held by node-b at epoch 3".to_string(),
    });
    let (server, opens, _dir) = create_volume_test_server_with_leases(authority).await;

    let error = proto::lifecycle_service_server::LifecycleService::create_volume(
        &server,
        Request::new(create_volume_request(
            "vol-cr-held",
            br#"{"backend_class":"nfs","size_bytes":1073741824,"nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#,
        )),
    )
    .await
    .expect_err("a held lease must refuse the create");

    assert_eq!(error.code(), tonic::Code::AlreadyExists);
    assert!(error.message().contains("NFS_LEASE_HELD"), "{error}");
    assert!(
        opens.events.lock().unwrap().is_empty(),
        "no stord open may happen after a refused acquire"
    );
    assert!(server.cache.lock().await.volume_leases.is_empty());
}

#[tokio::test]
async fn create_volume_nfs_with_an_unreachable_cp_never_reaches_stord() {
    // Fail closed: an unreachable CP is not permission to open an `nfs`
    // volume. The error is `unavailable` (retryable), never a success.
    let authority = MockLeaseAuthority::granting(7);
    *authority.acquire_error.lock().unwrap() =
        Some(chv_errors::ChvError::ControlPlaneUnavailable {
            reason: "connection refused".to_string(),
        });
    let (server, opens, _dir) = create_volume_test_server_with_leases(authority).await;

    let error = proto::lifecycle_service_server::LifecycleService::create_volume(
        &server,
        Request::new(create_volume_request(
            "vol-cr-offline",
            br#"{"backend_class":"nfs","size_bytes":1073741824,"nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#,
        )),
    )
    .await
    .expect_err("an unreachable CP must refuse the create");

    assert_eq!(error.code(), tonic::Code::Unavailable);
    assert!(
        opens.events.lock().unwrap().is_empty(),
        "no stord open may happen while the CP is unreachable"
    );
}

#[tokio::test]
async fn create_volume_non_nfs_open_carries_no_lease() {
    // The historical bytes for every non-`nfs` class: `lease: None` and
    // no CP contact at all.
    let authority = MockLeaseAuthority::granting(7);
    let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;

    let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
        &server,
        Request::new(create_volume_request(
            "vol-cr-local",
            br#"{"size_bytes":1073741824}"#,
        )),
    )
    .await;
    assert!(resp.is_ok(), "local create must succeed: {:?}", resp.err());
    assert_eq!(
        authority.acquires.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "a non-nfs open must never contact the CP for a lease"
    );
    assert_eq!(
        opens.open_leases.lock().unwrap().as_slice(),
        [None],
        "a non-nfs open must stay byte-identical to the pre-E07 shape"
    );
}

#[tokio::test]
async fn delete_vm_with_a_stale_lease_release_keeps_the_hint_and_succeeds() {
    // Authority loss must never block a stop/delete. A stale CP release
    // is a warn + keep-the-hint; the delete still succeeds so the node
    // can make progress (the next retry uses the same epoch).
    let authority = MockLeaseAuthority::granting(11);
    let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;

    let spec_json = r#"{"name":"vm-nfs-del","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-nfs-del","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}],"nics":[]}"#;
    let create = proto::CreateVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm: Some(proto::VmMutationSpec {
            vm_id: "vm-nfs-del".to_string(),
            vm_spec_json: spec_json.as_bytes().to_vec(),
        }),
    };
    proto::lifecycle_service_server::LifecycleService::create_vm(&server, Request::new(create))
        .await
        .expect("nfs vm create");

    *authority.release_error.lock().unwrap() = Some(chv_errors::ChvError::LeaseRefused {
        code: "NFS_LEASE_STALE".to_string(),
        volume_id: "vol-nfs-del".to_string(),
        message: "epoch 11 is behind current 12".to_string(),
    });

    let delete = proto::DeleteVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-nfs-del".to_string(),
        force: false,
    };
    let resp =
        proto::lifecycle_service_server::LifecycleService::delete_vm(&server, Request::new(delete))
            .await;
    assert!(
        resp.is_ok(),
        "a stale lease release must not block the delete: {:?}",
        resp.err()
    );
    assert_eq!(
        authority.releases.lock().unwrap().as_slice(),
        [(
            "vol-nfs-del".to_string(),
            11,
            crate::volume_lease_client::REASON_VM_DELETE.to_string(),
        )],
        "cleanup releases the CP row with the cached epoch"
    );
    assert_eq!(
        server
            .cache
            .lock()
            .await
            .volume_leases
            .get("vol-nfs-del")
            .map(|hint| hint.epoch),
        Some(11),
        "a stale release must keep the hint for the next retry"
    );
    assert!(
        opens.lease_releases.lock().unwrap().is_empty(),
        "the witness is only released after the CP accepts the release"
    );
}

/// Seed the volume generation the delete handler requires to match the
/// caller's `expected_generation` (contract §4 rule 10).
async fn seed_volume_generation(server: &AgentServer, volume_id: &str, generation: &str) {
    server
        .cache
        .lock()
        .await
        .observe_generation("volume", volume_id, generation);
}

fn delete_volume_request(volume_id: &str, backend_class: &str) -> proto::DeleteVolumeRequest {
    delete_volume_request_with_spec(volume_id, backend_class, &[])
}

fn delete_volume_request_with_spec(
    volume_id: &str,
    backend_class: &str,
    volume_spec_json: &[u8],
) -> proto::DeleteVolumeRequest {
    proto::DeleteVolumeRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        volume_id: volume_id.to_string(),
        backend_class: backend_class.to_string(),
        volume_spec_json: volume_spec_json.to_vec(),
        expected_generation: 1,
        owner_id: "u-operator".to_string(),
        volume_kind: "data".to_string(),
        create_reclaim_operation_id: None,
        create_reclaim_vm_id: None,
    }
}

#[tokio::test]
async fn delete_volume_closes_destroys_and_evicts() {
    // #522 PR 1 pin (DP2/DP3/DP4): the delete handler's contract
    // sequence is close → destroy → evict. The cached handle is
    // closed FIRST (stord's destroy refuses while a session is
    // open — the agent is the cooperative caller); the destroy
    // carries the DP4 CARRIER locator byte-identical to the create
    // handler's shaping (the relative `{volume_id}.img` for local,
    // the `/dev/mapper/{vg}-{vid}` dm-path token for LVM — a
    // revert to the attach path's bare-id default must fail this
    // test, the #379 PR 1 red/green discipline); the cache entry
    // is evicted and the ack carries the observed generation.
    let (server, opens, _dir) = create_volume_test_server().await;

    // Seed cached handles exactly the create handler would have
    // (the A10 discipline), then delete both volumes.
    {
        let mut cache = server.cache.lock().await;
        cache
            .volume_handles
            .insert("vol-del-lvm".to_string(), "handle-lvm".to_string());
        cache
            .volume_handles
            .insert("vol-del-bare".to_string(), "handle-bare".to_string());
        cache.observe_generation("volume", "vol-del-lvm", "1");
        cache.observe_generation("volume", "vol-del-bare", "1");
    }
    for (vid, class) in [("vol-del-lvm", "lvm"), ("vol-del-bare", "")] {
        let resp = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(delete_volume_request(vid, class)),
        )
        .await;
        assert!(
            resp.is_ok(),
            "delete of {vid} must succeed: {:?}",
            resp.err()
        );
    }

    // The interleaved order: every close precedes its destroy.
    assert_eq!(
        opens.events.lock().unwrap().as_slice(),
        [
            "close:vol-del-lvm".to_string(),
            "destroy:vol-del-lvm".to_string(),
            "close:vol-del-bare".to_string(),
            "destroy:vol-del-bare".to_string(),
        ],
        "the handler must close the cached handle before destroying"
    );
    // The closes thread the CACHED handles (not fabricated ones).
    assert_eq!(
        opens.closes.lock().unwrap().as_slice(),
        [
            ("vol-del-lvm".to_string(), "handle-lvm".to_string()),
            ("vol-del-bare".to_string(), "handle-bare".to_string()),
        ]
    );
    // The destroys carry the DP4 carrier locators: the LVM-class
    // delete the dm-path token (default VG), the NULL-class delete
    // the relative `{volume_id}.img` — never the attach path's
    // bare `{volume_id}` (#533).
    assert_eq!(
        opens.destroys.lock().unwrap().as_slice(),
        [
            (
                "vol-del-lvm".to_string(),
                "lvm".to_string(),
                "/dev/mapper/chv-vg-vol-del-lvm".to_string(),
            ),
            (
                "vol-del-bare".to_string(),
                "local".to_string(),
                "vol-del-bare.img".to_string(),
            ),
        ],
        "the destroy locator must be byte-identical to the create carrier's"
    );
    // E07.2c: every non-nfs delete sends EMPTY options — the stord
    // request is byte-identical to the pre-E07 shape.
    {
        let destroy_options = opens.destroy_options.lock().unwrap();
        assert_eq!(destroy_options.len(), 2);
        assert!(
            destroy_options.iter().all(|options| options.is_empty()),
            "a non-nfs destroy must send empty options: {destroy_options:?}"
        );
    }
    // The cache entries are evicted (a stale handle must never
    // outlive the backing store it names).
    let cache = server.cache.lock().await;
    assert!(!cache.volume_handles.contains_key("vol-del-lvm"));
    assert!(!cache.volume_handles.contains_key("vol-del-bare"));
}

#[tokio::test]
async fn legacy_delete_volume_typed_refuses_create_reclaim_without_stord_fallback() {
    let (server, opens, _dir) = create_volume_test_server().await;
    seed_volume_generation(&server, "vol-legacy-boot", "1").await;

    let mut reclaim = delete_volume_request("vol-legacy-boot", "local");
    reclaim.volume_kind = "boot".to_string();
    reclaim.create_reclaim_operation_id = Some("op-create-974".to_string());
    reclaim.create_reclaim_vm_id = Some("vm-974".to_string());

    let mut half = delete_volume_request("vol-legacy-boot", "local");
    half.volume_kind = "boot".to_string();
    half.create_reclaim_operation_id = Some("op-create-974".to_string());

    for (label, request) in [
        ("full create-reclaim identity", reclaim),
        ("half create-reclaim identity", half),
    ] {
        let status = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(request),
        )
        .await
        .expect_err(label);
        assert_eq!(status.code(), tonic::Code::FailedPrecondition, "{label}");
        assert!(
            status
                .message()
                .contains("CREATE_RECLAIM_CORE_AUTHORITY_REQUIRED"),
            "{label}: expected typed legacy authority refusal, got {}",
            status.message()
        );
    }
    assert!(
        opens.destroys.lock().unwrap().is_empty(),
        "legacy authority must never fall back to a direct-stord boot delete"
    );
    assert!(
        opens.events.lock().unwrap().is_empty(),
        "typed legacy refusal must not open/close/destroy any carrier"
    );
}

#[tokio::test]
async fn delete_volume_requires_the_expected_generation_to_match() {
    // Contract §4 rule 10: the caller states the generation it observed;
    // the agent requires equality with the generation it last observed.
    // A mismatch (or no observation at all) refuses before any close or
    // destroy — this node has no proof the destroy targets the state the
    // caller saw.
    let (server, opens, _dir) = create_volume_test_server().await;

    seed_volume_generation(&server, "vol-gen-mismatch", "1").await;
    let mut stale = delete_volume_request("vol-gen-mismatch", "");
    stale.expected_generation = 2;
    let error = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(stale),
    )
    .await
    .expect_err("a stale expected_generation must refuse the destroy");
    assert_eq!(error.code(), tonic::Code::FailedPrecondition);
    assert!(
        error.message().contains("NFS_DESTROY_GENERATION_MISMATCH"),
        "the refusal must carry the typed code: {error}"
    );

    let error = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(delete_volume_request("vol-gen-unknown", "")),
    )
    .await
    .expect_err("an unobserved volume must fail closed");
    assert_eq!(error.code(), tonic::Code::FailedPrecondition);
    assert!(
        error.message().contains("no generation"),
        "the refusal must say the node has no observation: {error}"
    );

    // A misdirected meta target, wrong node, or zero expected_generation
    // must refuse before any close/destroy side effect.
    let mut misdirected = delete_volume_request("vol-gen-mismatch", "");
    misdirected.expected_generation = 1;
    misdirected.meta.as_mut().unwrap().target_node_id = "node-2".to_string();
    let error = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(misdirected),
    )
    .await
    .expect_err("a misdirected meta target must be refused");
    assert_eq!(error.code(), tonic::Code::InvalidArgument);

    let mut wrong_node = delete_volume_request("vol-gen-mismatch", "");
    wrong_node.expected_generation = 1;
    wrong_node.node_id = "node-2".to_string();
    let error = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(wrong_node),
    )
    .await
    .expect_err("a delete addressed to another node must be refused");
    assert_eq!(error.code(), tonic::Code::PermissionDenied);

    let mut zero_expected = delete_volume_request("vol-gen-mismatch", "");
    zero_expected.expected_generation = 0;
    let error = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(zero_expected),
    )
    .await
    .expect_err("zero expected_generation must fail closed");
    assert_eq!(error.code(), tonic::Code::FailedPrecondition);

    assert!(
        opens.events.lock().unwrap().is_empty(),
        "a refused generation check must not close or destroy anything"
    );
}

/// #1080 F1: ObserveVolumeGeneration validates node/meta targeting and
/// unsafe/zero inputs, seeds only the node-bound authoritative map on a
/// core-managed node (preserving the volume_generations/fragments
/// invariant), is monotonic, and is invalidated by a node identity switch.
#[tokio::test]
async fn observe_volume_generation_gates_targeting_and_seeds_core_authority() {
    let (mut server, _opens, _dir) = create_volume_test_server().await;
    server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());

    let request = |node: &str, target: &str, volume: &str, generation: u64| {
        proto::ObserveVolumeGenerationRequest {
            meta: Some(proto::RequestMeta {
                target_node_id: target.to_string(),
                ..test_meta(&generation.to_string())
            }),
            node_id: node.to_string(),
            volume_id: volume.to_string(),
            generation,
        }
    };
    let call = |request| {
        let server = &server;
        async move {
            proto::reconcile_service_server::ReconcileService::observe_volume_generation(
                server,
                Request::new(request),
            )
            .await
        }
    };

    let error = call(request("node-2", "node-2", "vol-obs", 7))
        .await
        .expect_err("wrong node_id must be refused");
    assert_eq!(error.code(), tonic::Code::PermissionDenied);
    let error = call(request("node-1", "node-2", "vol-obs", 7))
        .await
        .expect_err("misdirected meta target must be refused");
    assert_eq!(error.code(), tonic::Code::InvalidArgument);
    let error = call(request("node-1", "node-1", "vol-obs", 0))
        .await
        .expect_err("zero generation must be refused");
    assert_eq!(error.code(), tonic::Code::InvalidArgument);
    let error = call(request("node-1", "node-1", "../vol", 7))
        .await
        .expect_err("unsafe volume id must be refused");
    assert_eq!(error.code(), tonic::Code::InvalidArgument);
    {
        let cache = server.cache.lock().await;
        assert_eq!(cache.observed_volume_generation("vol-obs"), None);
        assert_eq!(cache.get_generation("volume", "vol-obs"), None);
    }

    call(request("node-1", "node-1", "vol-obs", 7))
        .await
        .expect("valid backfill must succeed");
    call(request("node-1", "node-1", "vol-obs", 5))
        .await
        .expect("older backfill is a monotonic no-op");
    {
        let cache = server.cache.lock().await;
        assert_eq!(cache.observed_volume_generation("vol-obs"), Some("7"));
        assert_eq!(
            cache.get_generation("volume", "vol-obs"),
            None,
            "core-managed backfill must not create a fragment-less volume_generations entry"
        );
    }
    call(request("node-1", "node-1", "vol-obs", 9))
        .await
        .expect("newer observation advances");
    assert_eq!(
        server
            .cache
            .lock()
            .await
            .observed_volume_generation("vol-obs"),
        Some("9")
    );

    server.cache.lock().await.set_node_id("node-2");
    let cache = server.cache.lock().await;
    assert_eq!(
        cache.observed_volume_generation("vol-obs"),
        None,
        "node identity switch must clear the old node's observations"
    );
}

/// Legacy (non-core-managed) backfill records the node-bound observation,
/// never a fragment-less `volume_generations` orphan, and the direct-stord
/// delete equality reads that observation through the stale check.
#[tokio::test]
async fn observe_volume_generation_legacy_records_observed_without_orphan() {
    let (server, _opens, _dir) = create_volume_test_server().await;
    let request = |generation: u64| proto::ObserveVolumeGenerationRequest {
        meta: Some(test_meta(&generation.to_string())),
        node_id: "node-1".to_string(),
        volume_id: "vol-legacy-obs".to_string(),
        generation,
    };
    for generation in [7, 5, 7, 9] {
        proto::reconcile_service_server::ReconcileService::observe_volume_generation(
            &server,
            Request::new(request(generation)),
        )
        .await
        .expect("legacy backfill");
    }
    let cache = server.cache.lock().await;
    assert_eq!(
        cache
            .get_generation("volume", "vol-legacy-obs")
            .map(String::as_str),
        None,
        "legacy backfill must not create a fragment-less volume_generations orphan"
    );
    assert_eq!(
        cache.observed_volume_generation("vol-legacy-obs"),
        Some("9")
    );
    assert!(
        cache.is_stale("volume", "vol-legacy-obs", "8").unwrap(),
        "the legacy delete/stale gate still reads the observed generation"
    );
    assert!(!cache.is_stale("volume", "vol-legacy-obs", "9").unwrap());
}

/// Review R2-2: a volume created or attached before the agent recorded
/// volume generations has no local observation. The delete equality check
/// must still fail closed for it, but the control plane's backfill RPC
/// establishes the journaled caller generation before the destroy, so the
/// upgraded node can delete it. The RPC is side-effect-free, idempotent,
/// and monotonic.
#[tokio::test]
async fn pre_upgrade_volume_is_backfilled_before_delete() {
    let (server, opens, _dir) = create_volume_test_server().await;
    // Pre-fix attach behaviour: a live handle exists, but nothing ever
    // recorded `volume_generations` for the volume.
    server
        .cache
        .lock()
        .await
        .volume_handles
        .insert("vol-upgrade".to_string(), "handle-upgrade".to_string());
    assert!(
        server
            .cache
            .lock()
            .await
            .get_generation("volume", "vol-upgrade")
            .is_none(),
        "the fixture must model a pre-upgrade volume with no observation"
    );

    let request = |generation: u64| {
        let mut request = delete_volume_request("vol-upgrade", "");
        // The CP dispatches the post-bump desired generation in the meta;
        // the caller's pre-bump value rides `expected_generation`.
        request.meta = Some(test_meta("8"));
        request.expected_generation = generation;
        request
    };
    let error = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(request(7)),
    )
    .await
    .expect_err("an unobserved volume must still fail closed before backfill");
    assert!(error.message().contains("no generation"), "{error}");
    assert!(
        opens.events.lock().unwrap().is_empty(),
        "the failed check must not close or destroy anything"
    );

    let seed = |generation: u64| proto::ObserveVolumeGenerationRequest {
        meta: Some(test_meta("7")),
        node_id: "node-1".to_string(),
        volume_id: "vol-upgrade".to_string(),
        generation,
    };
    proto::reconcile_service_server::ReconcileService::observe_volume_generation(
        &server,
        Request::new(seed(7)),
    )
    .await
    .expect("the control plane backfill must succeed");
    // Idempotent replay and a stale (older) seed are both no-ops.
    proto::reconcile_service_server::ReconcileService::observe_volume_generation(
        &server,
        Request::new(seed(7)),
    )
    .await
    .expect("idempotent backfill");
    proto::reconcile_service_server::ReconcileService::observe_volume_generation(
        &server,
        Request::new(seed(5)),
    )
    .await
    .expect("older backfill");
    {
        let cache = server.cache.lock().await;
        assert_eq!(
            cache
                .get_generation("volume", "vol-upgrade")
                .map(String::as_str),
            None,
            "backfill must not create a fragment-less volume_generations orphan"
        );
        assert_eq!(
            cache.observed_volume_generation("vol-upgrade"),
            Some("7"),
            "backfill is monotonic and idempotent in the observed evidence map"
        );
    }

    proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(request(7)),
    )
    .await
    .expect("the backfilled volume must delete");
    assert_eq!(
        opens.destroys.lock().unwrap().as_slice(),
        [(
            "vol-upgrade".to_string(),
            "local".to_string(),
            "vol-upgrade.img".to_string(),
        )],
        "the delete must reach destroy after the backfill"
    );
}

/// E07.2c: an `nfs` delete carries the create-side export identity
/// through the new `volume_spec_json` carrier, shapes the ABSOLUTE
/// locator under the mount, and sends the full locator option map —
/// the destroy can never fall back to a relative `{volume_id}.img`
/// (which would resolve under stord's runtime dir).
#[tokio::test]
async fn delete_volume_threads_the_nfs_export_identity_into_destroy() {
    let (server, opens, _dir) = create_volume_test_server().await;
    seed_volume_generation(&server, "vol-del-nfs", "1").await;

    let resp = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(delete_volume_request_with_spec(
            "vol-del-nfs",
            "nfs",
            br#"{"nfs":{"fsid":"00000000000000ab","image_type":"raw","migratable":true,"mount_path":"/mnt/chv-shared"}}"#,
        )),
    )
    .await;
    assert!(resp.is_ok(), "nfs delete must succeed: {:?}", resp.err());

    assert_eq!(
        opens.destroys.lock().unwrap().as_slice(),
        [(
            "vol-del-nfs".to_string(),
            "nfs".to_string(),
            "/mnt/chv-shared/vol-del-nfs.img".to_string(),
        )],
        "the nfs destroy must name the absolute locator under the mount"
    );
    let destroy_options = opens.destroy_options.lock().unwrap();
    let options = destroy_options.first().expect("one destroy");
    assert_eq!(
        options.get("nfs_mount_path").map(String::as_str),
        Some("/mnt/chv-shared")
    );
    assert_eq!(
        options.get("nfs_fsid").map(String::as_str),
        Some("00000000000000ab")
    );
    assert_eq!(options.get("image_type").map(String::as_str), Some("raw"));
    assert_eq!(options.get("migratable").map(String::as_str), Some("true"));
}

/// E07 destroy gate (contract §4 rule 10): the agent is the last line of
/// defense. If its own cached lease cannot be released, the backing store
/// must not be unlinked — an unreleased claim means this node (or another)
/// may still hold the export open. The refusal is retryable UNAVAILABLE and
/// names the contract family plus the volume; no stord destroy is issued.
#[tokio::test]
async fn delete_volume_refuses_destroy_when_the_lease_release_is_unconfirmed() {
    let authority = MockLeaseAuthority::granting(1);
    *authority.release_error.lock().unwrap() = Some(chv_errors::ChvError::LeaseRefused {
        code: "NFS_LEASE_FENCED".to_string(),
        volume_id: "vol-del-lease".to_string(),
        message: "fenced by the test".to_string(),
    });
    let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;
    seed_volume_generation(&server, "vol-del-lease", "1").await;
    {
        let mut cache = server.cache.lock().await;
        cache.volume_leases.insert(
            "vol-del-lease".to_string(),
            crate::cache::LeaseRecordHint {
                node_id: "node-1".to_string(),
                epoch: 1,
                operation_id: "op-del-lease".to_string(),
                expires_unix_ms: 1_700_000_030_000,
                backend_class: "nfs".to_string(),
                locator: "/mnt/chv-shared/vol-del-lease.img".to_string(),
                options: Default::default(),
                purpose: String::new(),
                handed_off: false,
            },
        );
    }

    let err = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(delete_volume_request_with_spec(
            "vol-del-lease",
            "nfs",
            br#"{"nfs":{"fsid":"00000000000000ab","image_type":"raw","migratable":true,"mount_path":"/mnt/chv-shared"}}"#,
        )),
    )
    .await
    .expect_err("an unconfirmed lease release must refuse the destroy");

    assert_eq!(err.code(), tonic::Code::Unavailable);
    assert!(
        err.message().contains("NFS_LEASE"),
        "the refusal must name the contract family: {err}"
    );
    assert!(
        err.message().contains("vol-del-lease"),
        "the refusal must name the volume: {err}"
    );
    assert!(
        err.message().contains("NFS_LEASE_FENCED"),
        "the underlying contract code must survive: {err}"
    );
    assert!(
        opens.destroys.lock().unwrap().is_empty(),
        "destroy_volume must never run after an unconfirmed release"
    );
    assert_eq!(
        authority.releases.lock().unwrap().as_slice(),
        [(
            "vol-del-lease".to_string(),
            1,
            REASON_VOLUME_DELETE.to_string()
        )],
        "the handler must attempt the release before refusing"
    );
}

/// The positive half: a confirmed release (a cached hint exists and the CP
/// accepts the release) lets the destroy run, and the hint is removed.
#[tokio::test]
async fn delete_volume_destroys_after_a_confirmed_lease_release() {
    let authority = MockLeaseAuthority::granting(1);
    let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;
    seed_volume_generation(&server, "vol-del-lease-ok", "1").await;
    {
        let mut cache = server.cache.lock().await;
        cache.volume_leases.insert(
            "vol-del-lease-ok".to_string(),
            crate::cache::LeaseRecordHint {
                node_id: "node-1".to_string(),
                epoch: 1,
                operation_id: "op-del-lease-ok".to_string(),
                expires_unix_ms: 1_700_000_030_000,
                backend_class: "nfs".to_string(),
                locator: "/mnt/chv-shared/vol-del-lease-ok.img".to_string(),
                options: Default::default(),
                purpose: String::new(),
                handed_off: false,
            },
        );
    }

    let resp = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(delete_volume_request_with_spec(
            "vol-del-lease-ok",
            "nfs",
            br#"{"nfs":{"fsid":"00000000000000ab","image_type":"raw","migratable":true,"mount_path":"/mnt/chv-shared"}}"#,
        )),
    )
    .await;
    assert!(
        resp.is_ok(),
        "a confirmed release must let the destroy run: {:?}",
        resp.err()
    );

    assert_eq!(
        authority.releases.lock().unwrap().as_slice(),
        [(
            "vol-del-lease-ok".to_string(),
            1,
            REASON_VOLUME_DELETE.to_string()
        )]
    );
    assert_eq!(
        opens.destroys.lock().unwrap().as_slice(),
        [(
            "vol-del-lease-ok".to_string(),
            "nfs".to_string(),
            "/mnt/chv-shared/vol-del-lease-ok.img".to_string()
        )]
    );
    assert!(
        !server
            .cache
            .lock()
            .await
            .volume_leases
            .contains_key("vol-del-lease-ok"),
        "a confirmed release must remove the cached hint"
    );
}

/// E07 destroy gate (contract §4 rule 10), review H1: `release()` is
/// best-effort and returns `Ok` after decrementing one of several
/// same-epoch live opens. The delete handler must not treat that as a
/// confirmed release: a local writer still holding the epoch keeps the
/// destroy refused.
#[tokio::test]
async fn delete_volume_refuses_destroy_while_a_same_epoch_local_live_open_remains() {
    let authority = MockLeaseAuthority::granting(1);
    let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;
    seed_volume_generation(&server, "vol-del-live-open", "1").await;
    let manager = server.volume_leases.as_ref().expect("lease manager");
    for operation in ["op-open-1", "op-open-2"] {
        manager
            .grant_for_open(
                "vol-del-live-open",
                "nfs",
                "/mnt/chv-shared/vol-del-live-open.img",
                operation,
                false,
            )
            .await
            .expect("grant")
            .expect("class nfs grant");
    }
    assert!(manager.has_live_open("vol-del-live-open"));
    assert_eq!(manager.cached_epoch("vol-del-live-open").await, Some(1));
    // The delete closes this cached stord session first; the second
    // same-epoch open still holds the lease.
    server.cache.lock().await.volume_handles.insert(
        "vol-del-live-open".to_string(),
        "handle-live-open".to_string(),
    );

    let err = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(delete_volume_request_with_spec(
            "vol-del-live-open",
            "nfs",
            br#"{"nfs":{"fsid":"00000000000000ab","image_type":"raw","migratable":true,"mount_path":"/mnt/chv-shared"}}"#,
        )),
    )
    .await
    .expect_err("a remaining local live open must refuse the destroy");

    assert_eq!(err.code(), tonic::Code::Unavailable);
    assert!(
        err.message().contains("NFS_LEASE_RELEASE_UNCONFIRMED"),
        "the refusal must carry the typed code: {err}"
    );
    assert!(
        err.message().contains("live open"),
        "the refusal must name the remaining live open: {err}"
    );
    assert!(
        opens.destroys.lock().unwrap().is_empty(),
        "destroy_volume must never run while a local live open remains"
    );
    assert!(
        authority.releases.lock().unwrap().is_empty(),
        "the handler must not tell the CP the lease is released while another open remains"
    );
    assert!(
        opens
            .closes
            .lock()
            .unwrap()
            .iter()
            .any(|(volume, handle)| volume == "vol-del-live-open" && handle == "handle-live-open"),
        "the cached stord session is still closed before the release decision"
    );
    assert!(manager.has_live_open("vol-del-live-open"));
    assert_eq!(manager.cached_epoch("vol-del-live-open").await, Some(1));
}

/// The positive half of review H1: when the delete handler closes the
/// last local live open, its release reaches the CP, the hint is removed,
/// and the destroy runs exactly once.
#[tokio::test]
async fn delete_volume_destroys_after_the_last_local_live_open_closes() {
    let authority = MockLeaseAuthority::granting(1);
    let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;
    seed_volume_generation(&server, "vol-del-live-last", "1").await;
    let manager = server.volume_leases.as_ref().expect("lease manager");
    manager
        .grant_for_open(
            "vol-del-live-last",
            "nfs",
            "/mnt/chv-shared/vol-del-live-last.img",
            "op-open-1",
            false,
        )
        .await
        .expect("grant")
        .expect("class nfs grant");
    assert!(manager.has_live_open("vol-del-live-last"));

    let resp = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(delete_volume_request_with_spec(
            "vol-del-live-last",
            "nfs",
            br#"{"nfs":{"fsid":"00000000000000ab","image_type":"raw","migratable":true,"mount_path":"/mnt/chv-shared"}}"#,
        )),
    )
    .await;
    assert!(
        resp.is_ok(),
        "the last live close must let the destroy run: {:?}",
        resp.err()
    );

    assert_eq!(
        authority.releases.lock().unwrap().as_slice(),
        [(
            "vol-del-live-last".to_string(),
            1,
            REASON_VOLUME_DELETE.to_string()
        )]
    );
    assert_eq!(
        opens.destroys.lock().unwrap().as_slice(),
        [(
            "vol-del-live-last".to_string(),
            "nfs".to_string(),
            "/mnt/chv-shared/vol-del-live-last.img".to_string()
        )]
    );
    assert!(!manager.has_live_open("vol-del-live-last"));
    assert_eq!(manager.cached_epoch("vol-del-live-last").await, None);
}

/// E07.2c: an `nfs` delete with NO export-identity block is refused
/// before any stord call — the handler must never guess a relative
/// locator for the class.
#[tokio::test]
async fn delete_volume_refuses_nfs_without_the_export_identity() {
    let (server, opens, _dir) = create_volume_test_server().await;
    seed_volume_generation(&server, "vol-del-nfs-noblock", "1").await;

    let err = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(delete_volume_request("vol-del-nfs-noblock", "nfs")),
    )
    .await
    .expect_err("nfs delete without the export identity must be refused");

    assert_eq!(err.code(), tonic::Code::InvalidArgument);
    assert!(
        err.message().contains("requires the export identity"),
        "the refusal must name the missing identity: {err}"
    );
    assert!(
        opens.destroys.lock().unwrap().is_empty(),
        "no stord destroy may happen without the export identity"
    );
    assert!(
        opens.events.lock().unwrap().is_empty(),
        "no stord RPC may happen at all for a refused nfs delete"
    );
}

/// E07.2c: a block with a non-`nfs` class is the existing
/// `locator_options` refusal (the create-path rule), not a new error.
#[tokio::test]
async fn delete_volume_refuses_an_export_block_on_a_non_nfs_class() {
    let (server, opens, _dir) = create_volume_test_server().await;
    seed_volume_generation(&server, "vol-del-local-block", "1").await;

    let err = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(delete_volume_request_with_spec(
            "vol-del-local-block",
            "",
            br#"{"nfs":{"fsid":"00000000000000ab","image_type":"raw","migratable":false,"mount_path":"/mnt/chv-shared"}}"#,
        )),
    )
    .await
    .expect_err("a local delete carrying an nfs block must be refused");

    assert_eq!(err.code(), tonic::Code::InvalidArgument);
    assert!(
        err.message()
            .contains("must not carry the nfs export identity"),
        "the create-path refusal must be reused: {err}"
    );
    assert!(opens.destroys.lock().unwrap().is_empty());
}

/// #533 end-to-end (the #522 DP4 interaction): create → attach →
/// detach → delete of ONE standalone volume, asserting every open
/// and the destroy name the SAME carrier locator — the relative
/// `{volume_id}.img`. The attach's spec_json is the CP producer's
/// exact standalone bytes (`{"locator":"{volume_id}.img"}`), so the
/// attach open lands on the file the create carrier minted; the
/// #522 delete's destroy then reclaims exactly that file — no
/// bare-id second file is ever minted at any step (the pre-#533
/// attach opened at the bare `vol-e2e`, double-minting and leaving
/// the stray the destroy deliberately never chases). Red/green:
/// reverting the CP producer or the parser's explicit-locator arm
/// fails the opens assertion with the bare-id locator.
///
/// Scope note (review): this test drives the REAL agent handlers
/// against the recording mock stord with a hard-coded CP-shaped
/// attach spec — the CP producer that emits those bytes is not in
/// this test's loop (its bytes are pinned separately at the
/// producer/orchestrator/BFF tiers; the coverage composes). The
/// assertion tier is the agent→stord RPC boundary, not the
/// filesystem.
#[tokio::test]
async fn standalone_volume_attach_then_detach_then_delete_reclaims_one_file() {
    let (server, opens, _dir) = create_volume_test_server().await;

    // 1. The #513 create carrier mints the backing file at the
    //    relative `{volume_id}.img` (a sized open).
    let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
        &server,
        Request::new(create_volume_request(
            "vol-e2e",
            br#"{"size_bytes":1073741824}"#,
        )),
    )
    .await;
    assert!(resp.is_ok(), "create must succeed: {:?}", resp.err());

    // 2. The attach (the CP dispatch's standalone spec bytes) must
    //    open the SAME file — the carrier locator, not the bare id.
    let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
        &server,
        Request::new(proto::AttachVolumeRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            volume: Some(proto::VolumeMutationSpec {
                volume_id: "vol-e2e".to_string(),
                vm_id: "vm-e2e".to_string(),
                volume_spec_json: br#"{"locator":"vol-e2e.img"}"#.to_vec(),
            }),

            attachment_id: String::new(),
            online: false,
        }),
    )
    .await;
    assert!(resp.is_ok(), "attach must succeed: {:?}", resp.err());

    // 3. Detach (no re-open — the cached handle is closed).
    let resp = proto::lifecycle_service_server::LifecycleService::detach_volume(
        &server,
        Request::new(proto::DetachVolumeRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-e2e".to_string(),
            volume_id: "vol-e2e".to_string(),
            force: false,
        }),
    )
    .await;
    assert!(resp.is_ok(), "detach must succeed: {:?}", resp.err());

    // 4. The #522 delete destroys at the carrier locator.
    seed_volume_generation(&server, "vol-e2e", "1").await;
    let resp = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(delete_volume_request("vol-e2e", "")),
    )
    .await;
    assert!(resp.is_ok(), "delete must succeed: {:?}", resp.err());

    // Every open (the create's sized open AND the attach's
    // option-less open) names the carrier locator — the attach
    // never mints the bare-id second file.
    assert_eq!(
        opens.opens.lock().unwrap().as_slice(),
        [
            (
                "vol-e2e".to_string(),
                "local".to_string(),
                "vol-e2e.img".to_string(),
            ),
            (
                "vol-e2e".to_string(),
                "local".to_string(),
                "vol-e2e.img".to_string(),
            ),
        ],
        "the create and the attach must open the SAME carrier-locator file — never the bare-id default"
    );
    // The destroy targets that same carrier locator: exactly one
    // file named, one file reclaimed.
    assert_eq!(
        opens.destroys.lock().unwrap().as_slice(),
        [(
            "vol-e2e".to_string(),
            "local".to_string(),
            "vol-e2e.img".to_string(),
        )],
        "the delete must destroy the carrier locator the opens used — the reclaim is clean"
    );
    // The full interleaving: create-open, create-close (B4 — a
    // standalone create does not keep its provisioning session),
    // attach-open, detach, close, destroy.
    assert_eq!(
        opens.events.lock().unwrap().as_slice(),
        [
            "open:vol-e2e".to_string(),
            "close:vol-e2e".to_string(),
            "open:vol-e2e".to_string(),
            "detach:vol-e2e".to_string(),
            "close:vol-e2e".to_string(),
            "destroy:vol-e2e".to_string(),
        ],
        "the attached-then-detached lifecycle must interleave open→close→open→detach→close→destroy"
    );
}

/// #876 review: a confirmed detach must remove the attachment from the
/// agent's cache before it acks. Otherwise the next telemetry tick keeps
/// reporting the volume as `Attached` at the detach generation, which is
/// exactly the "observed" generation the control plane stamped — a false
/// convergence hiding a detach the agent never applied.
#[tokio::test]
async fn detach_drops_the_attachment_before_ack_and_telemetry_reports_available() {
    let (server, _opens, _dir) = create_volume_test_server().await;

    let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
        &server,
        Request::new(create_volume_request(
            "vol-detach",
            br#"{"size_bytes":1073741824}"#,
        )),
    )
    .await;
    assert!(resp.is_ok(), "create must succeed: {:?}", resp.err());

    let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
        &server,
        Request::new(proto::AttachVolumeRequest {
            meta: Some(test_meta("2")),
            node_id: "node-1".to_string(),
            volume: Some(proto::VolumeMutationSpec {
                volume_id: "vol-detach".to_string(),
                vm_id: "vm-detach".to_string(),
                volume_spec_json: br#"{"locator":"vol-detach.img"}"#.to_vec(),
            }),

            attachment_id: String::new(),
            online: false,
        }),
    )
    .await;
    assert!(resp.is_ok(), "attach must succeed: {:?}", resp.err());

    {
        let cache = server.cache.lock().await;
        let states = crate::telemetry::volume_states_for_tick_from_cache(&cache);
        let state = states.get("vol-detach").expect("attached volume report");
        assert_eq!(state.runtime_status, "Attached");
        assert_eq!(state.observed_generation, "2");
    }

    let resp = proto::lifecycle_service_server::LifecycleService::detach_volume(
        &server,
        Request::new(proto::DetachVolumeRequest {
            meta: Some(test_meta("3")),
            node_id: "node-1".to_string(),
            vm_id: "vm-detach".to_string(),
            volume_id: "vol-detach".to_string(),
            force: false,
        }),
    )
    .await;
    assert!(resp.is_ok(), "detach must succeed: {:?}", resp.err());

    let cache = server.cache.lock().await;
    assert!(
        cache.vm_attachment_state("vm-detach").is_none(),
        "the detach must remove the volume from the VM's attachment before acking"
    );
    assert!(
        !cache.volume_handles.contains_key("vol-detach"),
        "the detached volume's handle must be evicted"
    );
    let states = crate::telemetry::volume_states_for_tick_from_cache(&cache);
    let state = states
        .get("vol-detach")
        .expect("a detached but undeleted volume stays reported");
    assert_eq!(state.runtime_status, "Available");
    assert_eq!(
        state.observed_generation, "3",
        "the report must carry the detach generation, not the stale attach one"
    );
}

/// #540 end-to-end (the #539 pattern extended over the clone): a
/// standalone volume is cloned, the CLONE is attached, detached,
/// and deleted — and every name in the chain is the clone's
/// carrier locator `{clone_id}.img`. The agent's clone handler
/// threads `target_volume_id` as the clone name, so stord's
/// `prepare_clone` materializes the clone's real data at
/// `{clone_id}.img` (pinned at the backend tier by
/// `local_backend_prepare_clone_raw_file`); the attach (the CP
/// dispatch's standalone spec bytes, the #539 producer shape)
/// opens that SAME file instead of create-on-opening a fresh
/// empty one; the #522 delete's destroy then reclaims exactly
/// that file — the clone's real data, the #539-disclosed gap
/// closed. Red/green: reverting the local backend's clone dest to
/// the pre-#540 `{source}-{clone}.img` fails the backend-tier pin
/// (the attach open and the destroy still name `{clone_id}.img`,
/// so the composition is load-bearing); reverting the agent's
/// target-id threading fails the `clones` assertion.
///
/// Scope note (the #539 test's discipline): this test drives the
/// REAL agent handlers against the recording mock stord with a
/// hard-coded CP-shaped attach spec — the CP producer's bytes are
/// pinned at the producer/orchestrator/BFF tiers, and the
/// filesystem-level "byte-identical to the source" claim is
/// pinned at the backend tier; the coverage composes. Embedded
/// (NULL-kind) clone targets are deliberately not driven here:
/// their attach still does not navigate the carrier locator (the
/// A1/A4 pre-existing breakage #540 discloses as residue).
#[tokio::test]
async fn standalone_clone_attach_then_detach_then_delete_reclaims_the_clones_real_file() {
    let (server, opens, _dir) = create_volume_test_server().await;

    // 1. The #513 create carrier mints the SOURCE's backing file
    //    at the relative `{volume_id}.img` (a sized open).
    let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
        &server,
        Request::new(create_volume_request(
            "vol-cl-src",
            br#"{"size_bytes":1073741824}"#,
        )),
    )
    .await;
    assert!(resp.is_ok(), "create must succeed: {:?}", resp.err());

    // 2. The clone: the agent threads the TARGET id as the clone
    //    name — the id stord materializes `{clone_id}.img` for.
    let resp = proto::lifecycle_service_server::LifecycleService::clone_volume(
        &server,
        Request::new(proto::CloneVolumeRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            source_volume_id: "vol-cl-src".to_string(),
            target_volume_id: "vol-cl-tgt".to_string(),
        }),
    )
    .await;
    assert!(resp.is_ok(), "clone must succeed: {:?}", resp.err());

    // 3. Attach the CLONE (the CP dispatch's standalone spec
    //    bytes): the open must land on the clone's carrier
    //    locator — the file prepare_clone materialized, never a
    //    fresh empty create-on-open at a foreign name.
    let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
        &server,
        Request::new(proto::AttachVolumeRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            volume: Some(proto::VolumeMutationSpec {
                volume_id: "vol-cl-tgt".to_string(),
                vm_id: "vm-cl".to_string(),
                volume_spec_json: br#"{"locator":"vol-cl-tgt.img"}"#.to_vec(),
            }),

            attachment_id: String::new(),
            online: false,
        }),
    )
    .await;
    assert!(resp.is_ok(), "attach must succeed: {:?}", resp.err());

    // 4. Detach (no re-open — the cached handle is closed).
    let resp = proto::lifecycle_service_server::LifecycleService::detach_volume(
        &server,
        Request::new(proto::DetachVolumeRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-cl".to_string(),
            volume_id: "vol-cl-tgt".to_string(),
            force: false,
        }),
    )
    .await;
    assert!(resp.is_ok(), "detach must succeed: {:?}", resp.err());

    // 5. The #522 delete destroys the CLONE at its carrier
    //    locator — the clone's real data file.
    seed_volume_generation(&server, "vol-cl-tgt", "1").await;
    let resp = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(delete_volume_request("vol-cl-tgt", "")),
    )
    .await;
    assert!(resp.is_ok(), "delete must succeed: {:?}", resp.err());

    // The clone dispatch threaded the target id as the clone name
    // (the whole basis of the carrier-locator dest).
    assert_eq!(
        opens.clones.lock().unwrap().as_slice(),
        [("vol-cl-src".to_string(), "vol-cl-tgt".to_string())],
        "the clone must dispatch prepare_clone(source, target) — the target id is the name stord materializes"
    );
    // The clone target's attach open names its carrier locator —
    // the same file prepare_clone wrote, not a fresh empty file.
    assert_eq!(
        opens.opens.lock().unwrap().as_slice(),
        [
            (
                "vol-cl-src".to_string(),
                "local".to_string(),
                "vol-cl-src.img".to_string(),
            ),
            (
                "vol-cl-tgt".to_string(),
                "local".to_string(),
                "vol-cl-tgt.img".to_string(),
            ),
        ],
        "the clone's attach must open the CLONE's carrier-locator file"
    );
    // The destroy reclaims exactly that file: one destroy, the
    // clone's real data, never the source's.
    assert_eq!(
        opens.destroys.lock().unwrap().as_slice(),
        [(
            "vol-cl-tgt".to_string(),
            "local".to_string(),
            "vol-cl-tgt.img".to_string(),
        )],
        "the delete must destroy the clone's carrier locator — the clone's real data"
    );
    // The full interleaving: the source's create open is closed
    // before the clone materialization (B4), the clone target's
    // attach open follows, and the source is never destroyed by
    // the clone's lifecycle.
    assert_eq!(
        opens.events.lock().unwrap().as_slice(),
        [
            "open:vol-cl-src".to_string(),
            "close:vol-cl-src".to_string(),
            "prepare_clone:vol-cl-tgt".to_string(),
            "open:vol-cl-tgt".to_string(),
            "detach:vol-cl-tgt".to_string(),
            "close:vol-cl-tgt".to_string(),
            "destroy:vol-cl-tgt".to_string(),
        ],
        "the clone lifecycle must interleave open→close→prepare_clone→open→detach→close→destroy"
    );
}

#[tokio::test]
async fn delete_volume_without_a_cached_handle_skips_the_close() {
    // A volume whose open's ack was lost (or whose create dispatch
    // never landed) has no cached handle: the close is skipped —
    // stord's own session table is the authority — and the destroy
    // still runs (idempotent by contract, so a redriven delete of
    // an already-gone volume re-acks).
    let (server, opens, _dir) = create_volume_test_server().await;
    seed_volume_generation(&server, "vol-uncached", "1").await;

    let resp = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(delete_volume_request("vol-uncached", "")),
    )
    .await;
    assert!(
        resp.is_ok(),
        "an uncached delete must succeed: {:?}",
        resp.err()
    );
    assert_eq!(
        opens.events.lock().unwrap().as_slice(),
        ["destroy:vol-uncached".to_string()],
        "no close may happen without a cached handle"
    );
}

#[tokio::test]
async fn delete_volume_closes_an_orphaned_open_session_before_destroy() {
    // A crash between open and attach (or a pre-#711 detach) leaves
    // `runtime_status = "open"` with an empty vm_id and no cached
    // handle. stord refuses destroy while that row exists, so the
    // delete path must close it first (#711 review).
    let (server, opens, _dir) = create_volume_test_server().await;
    seed_volume_generation(&server, "vol-orphan", "1").await;
    opens
        .sessions
        .lock()
        .unwrap()
        .push(chv_stord_api::chv_stord_api::VolumeSession {
            volume_id: "vol-orphan".to_string(),
            vm_id: String::new(),
            attachment_handle: "handle-orphan".to_string(),
            export_kind: "local".to_string(),
            export_path: "/tmp/vol-orphan.img".to_string(),
            runtime_status: "open".to_string(),
        });

    let resp = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(delete_volume_request("vol-orphan", "")),
    )
    .await;
    assert!(
        resp.is_ok(),
        "an orphaned open session must not block the delete: {:?}",
        resp.err()
    );
    assert_eq!(
        opens.closes.lock().unwrap().as_slice(),
        [("vol-orphan".to_string(), "handle-orphan".to_string())],
        "the unattached session must be closed"
    );
    assert_eq!(
        opens.events.lock().unwrap().as_slice(),
        [
            "close:vol-orphan".to_string(),
            "destroy:vol-orphan".to_string()
        ],
        "close must precede destroy"
    );
    assert!(
        opens.sessions.lock().unwrap().is_empty(),
        "the orphaned session row must be gone"
    );
}

#[tokio::test]
async fn delete_volume_does_not_close_a_session_attached_to_a_vm() {
    // The safety half of the sweep: a session that still names a VM is
    // never closed here; stord's destroy refusal must stand.
    let (server, opens, _dir) = create_volume_test_server().await;
    seed_volume_generation(&server, "vol-live", "1").await;
    opens
        .sessions
        .lock()
        .unwrap()
        .push(chv_stord_api::chv_stord_api::VolumeSession {
            volume_id: "vol-live".to_string(),
            vm_id: "vm-live".to_string(),
            attachment_handle: "handle-live".to_string(),
            export_kind: "local".to_string(),
            export_path: "/tmp/vol-live.img".to_string(),
            runtime_status: "attached".to_string(),
        });

    let resp = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(delete_volume_request("vol-live", "")),
    )
    .await;
    assert!(resp.is_ok(), "the mock destroy succeeds: {:?}", resp.err());
    assert!(
        opens.closes.lock().unwrap().is_empty(),
        "a session attached to a VM must not be closed by the delete sweep"
    );
    assert_eq!(
        opens.sessions.lock().unwrap().len(),
        1,
        "the attached session must survive"
    );
}

#[tokio::test]
async fn delete_volume_rejects_unsafe_volume_ids() {
    // The volume id becomes a path component of the destroy
    // locator; a traversal id is a REMOVAL traversal — rejected at
    // the node boundary before any stord RPC. E07.2c pins the `nfs`
    // shape too: the absolute locator would embed the same id.
    let (server, opens, _dir) = create_volume_test_server().await;

    for (volume_id, class, spec) in [
        ("../../escape", "", &b""[..]),
        (
            "../../escape-nfs",
            "nfs",
            &br#"{"nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#[..],
        ),
    ] {
        let resp = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(delete_volume_request_with_spec(volume_id, class, spec)),
        )
        .await;
        assert_eq!(
            resp.expect_err("traversal id must be rejected").code(),
            tonic::Code::InvalidArgument,
            "unsafe volume id {volume_id:?} must be refused"
        );
    }
    assert!(
        opens.events.lock().unwrap().is_empty(),
        "no stord RPC may happen for an unsafe volume id"
    );
}

#[tokio::test]
async fn create_volume_parses_the_cp_spec_json_shape() {
    // #513 PR 1 contract pair (agent half; the CP half is
    // `volume_create_spec_json` in chv-controlplane-service — it
    // produces exactly `{"backend_class":"lvm","size_bytes":N}` /
    // `{"size_bytes":N}`, nothing else). Feeding those exact bytes
    // pins that the handler's parser reads the same keys the
    // producer writes: class AND size, with the absent class key
    // taking the local default.
    let (server, opens, _dir) = create_volume_test_server().await;

    let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
        &server,
        Request::new(create_volume_request(
            "vol-cr-contract",
            br#"{"backend_class":"lvm","size_bytes":2048}"#,
        )),
    )
    .await;
    assert!(
        resp.is_ok(),
        "the CP producer's bytes must parse: {:?}",
        resp.err()
    );
    assert_eq!(
        opens.opens.lock().unwrap().as_slice(),
        [(
            "vol-cr-contract".to_string(),
            "lvm".to_string(),
            "/dev/mapper/chv-vg-vol-cr-contract".to_string(),
        )],
        "the CP-produced spec_json must drive the class and the DP5 LVM locator"
    );
    assert_eq!(
        opens.open_options.lock().unwrap()[0]
            .get("size_bytes")
            .map(String::as_str),
        Some("2048"),
        "the CP-produced spec_json must drive the sized open"
    );
}

#[tokio::test]
async fn create_vm_legacy_branch_threads_disk_backend_class_to_stord() {
    // #379 PR 1 pin (A10): the legacy create_vm RPC branch opens every
    // disk with the class from the disk spec instead of the "local"
    // literal — vol-cls-1's spec value must arrive at stord verbatim,
    // and vol-cls-2 (no field) must get the historical "local"
    // default. Red/green: reverting the A10 site to the literal fails
    // the vol-cls-1 assertion.
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("stord.sock");
    let opens = StordOpenLog::default();

    {
        let opens = opens.clone();
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        MockStord {
                            opens,
                            ..Default::default()
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
        socket,
        std::path::PathBuf::from("/run/chv/nwd/api.sock"),
        None,
        dir.path().to_path_buf(),
    );

    let spec_json = r#"{"name":"vm-cls","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-cls-1","backend_class":"lvm"},{"volume_id":"vol-cls-2"}],"nics":[]}"#;
    let req = proto::CreateVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm: Some(proto::VmMutationSpec {
            vm_id: "vm-cls".to_string(),
            vm_spec_json: spec_json.as_bytes().to_vec(),
        }),
    };
    let resp =
        proto::lifecycle_service_server::LifecycleService::create_vm(&server, Request::new(req))
            .await;
    assert!(resp.is_ok(), "create_vm must succeed: {:?}", resp.err());

    assert_eq!(
        opens.opens.lock().unwrap().as_slice(),
        [
            (
                "vol-cls-1".to_string(),
                "lvm".to_string(),
                // #379 DP5: an LVM-class disk opens against the
                // dm-path locator convention (VG from the node's
                // stord backend info — the default chv-vg when no
                // operator config names one).
                "/dev/mapper/chv-vg-vol-cls-1".to_string(),
            ),
            (
                "vol-cls-2".to_string(),
                "local".to_string(),
                "vol-cls-2.img".to_string(),
            ),
        ],
        "A10 must thread the disk spec's backend_class, defaulting to local when absent"
    );
}

fn test_fence() -> crate::cache::LeaseFence {
    crate::cache::LeaseFence {
        volume_id: "vol-1".to_string(),
        epoch: 7,
        action: crate::cache::LeaseFenceAction::Paused,
        at_unix_ms: 1_700_000_000_000,
        authorized_operation_id: None,
        resume_authorized_operation_id: None,
    }
}

fn current_test_lease(volume_id: &str, owner_node_id: &str, epoch: u64) -> proto::VolumeLease {
    proto::VolumeLease {
        volume_id: volume_id.to_string(),
        owner_node_id: owner_node_id.to_string(),
        epoch,
        state: proto::VolumeLeaseState::Held as i32,
        operation_id: "op-open".to_string(),
        purpose: proto::VolumeLeasePurpose::Write as i32,
        acquired_unix_ms: 1,
        renewed_unix_ms: 1,
        expires_unix_ms: chv_common::now_unix_ms() + 30_000,
        handoff_destination_node_id: None,
        handoff_epoch: None,
        violation_reason: None,
    }
}

fn insert_start_hint(cache: &mut NodeCache, volume_id: &str, epoch: u64) {
    cache.volume_leases.insert(
        volume_id.to_string(),
        crate::cache::LeaseRecordHint {
            node_id: "node-1".to_string(),
            epoch,
            operation_id: "op-open".to_string(),
            expires_unix_ms: chv_common::now_unix_ms() + 30_000,
            backend_class: "nfs".to_string(),
            locator: format!("/mnt/chv-shared/{volume_id}.img"),
            options: Default::default(),
            purpose: String::new(),
            handed_off: false,
        },
    );
}

/// A legacy-mode server whose `vm-1` is fenced and attached to `vol-1`.
/// `seed_cache` runs before the manager is constructed, so a test can add
/// (or omit) the lease hint and the disk spec.
async fn fenced_start_server(
    dir: &std::path::Path,
    authority: Arc<MockLeaseAuthority>,
    seed_cache: impl FnOnce(&mut NodeCache),
) -> (
    AgentServer,
    Arc<tokio::sync::Mutex<NodeCache>>,
    Arc<MockCloudHypervisorAdapter>,
    std::path::PathBuf,
) {
    let adapter = Arc::new(MockCloudHypervisorAdapter::default());
    let runtime = seeded_runtime(dir, adapter.clone()).await;
    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    cache.observe_vm_attachment("vm-1", &["vol-1".to_string()], &[]);
    cache.record_lease_fence("vm-1", test_fence());
    seed_cache(&mut cache);
    // Persist the seeded state first: the refusal tests reload this file to
    // prove a refused start does not persist a fence clear.
    let cache_path = dir.join("cache.json");
    cache.save(&cache_path).await.expect("seed cache");
    let cache = Arc::new(tokio::sync::Mutex::new(cache));
    let manager = crate::volume_lease_client::VolumeLeaseManager::new(
        authority,
        Arc::new(crate::volume_lease_client::StordLeaseWitness::new(
            dir.join("stord.sock"),
        )),
        "node-1",
        cache.clone(),
        Some(cache_path.clone()),
    );
    let server = AgentServer::new(
        cache.clone(),
        runtime,
        dir.join("stord.sock"),
        dir.join("nwd.sock"),
        Some(cache_path.clone()),
        dir.to_path_buf(),
    )
    .with_volume_leases(manager);
    (server, cache, adapter, cache_path)
}

async fn assert_start_refused_and_fence_survived(
    server: &AgentServer,
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
    cache_path: &std::path::Path,
    needle: &str,
) {
    let req = proto::StartVmRequest {
        meta: Some(test_meta("2")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
    };
    let error =
        proto::lifecycle_service_server::LifecycleService::start_vm(server, Request::new(req))
            .await
            .expect_err("the start must be refused before the runtime");
    assert_eq!(error.code(), tonic::Code::FailedPrecondition);
    assert!(
        error.message().contains("NFS_LEASE_FENCED"),
        "the refusal must carry the contract marker: {error}"
    );
    assert!(
        error.message().contains(needle),
        "the refusal must name {needle:?}: {error}"
    );
    let cache = cache.lock().await;
    assert_eq!(
        cache.lease_fence("vm-1").map(|fence| fence.action),
        Some(crate::cache::LeaseFenceAction::Paused),
        "a refused start keeps the fence"
    );
    assert!(
        cache
            .lease_fence("vm-1")
            .is_some_and(|fence| fence.authorized_operation_id.is_none()),
        "a refused start records no Core authorization"
    );
    drop(cache);
    let reloaded = NodeCache::load(cache_path).await.expect("reload cache");
    assert!(
        reloaded.lease_fence("vm-1").is_some(),
        "a refused start must not persist a fence clear"
    );
}

/// A `VmRuntime` that actually owns `vm-1` (so the lifecycle handlers can
/// find it) in the `Stopped` state.
async fn seeded_runtime(
    dir: &std::path::Path,
    adapter: Arc<MockCloudHypervisorAdapter>,
) -> VmRuntime {
    let runtime = VmRuntime::new(adapter);
    let config = VmConfig {
        max_vcpus: None,
        max_memory_bytes: None,
        memory_hotplug_method: None,
        balloon: None,
        vm_id: "vm-1".to_string(),
        cpus: 1,
        memory_bytes: 1024,
        topology: None,
        core_scheduling: None,
        kernel_path: std::path::PathBuf::from("/dev/null"),
        firmware_path: None,
        disks: vec![],
        nics: vec![],
        api_socket_path: dir.join("vms/vm-1/vm.sock"),
        cloud_init_userdata: None,
        hypervisor_overrides: None,
        vsock: None,
        platform_identity: None,

        boot_mode: None,
        initramfs_path: None,
        cmdline: None,
        boot_identity: None,
    };
    runtime.create_vm("vm-1", "1", &config, None).await.unwrap();
    runtime.stop_vm("vm-1", false, None).await.unwrap();
    runtime
}

/// A durable lease fence blocks automatic reconcile runs, so the only way
/// out is an explicit, successful operator lifecycle action. A successful
/// `StartVm` must clear it **and persist the clear**, otherwise a restart
/// would re-fence a VM the operator already resumed.
#[tokio::test]
async fn successful_start_vm_clears_and_persists_the_lease_fence() {
    // Round-4: a fenced VM may only boot under the current epoch held by
    // this node, so the successful path needs a real (mock) authority
    // that returns the live held row matching the cached hint.
    let dir = tempfile::tempdir().unwrap();
    let authority = MockLeaseAuthority::granting(7);
    *authority.get_result.lock().unwrap() = Some(Some(current_test_lease("vol-1", "node-1", 7)));
    let (server, cache, _adapter, cache_path) =
        fenced_start_server(dir.path(), authority, |cache| {
            insert_start_hint(cache, "vol-1", 7)
        })
        .await;
    let cache_ref = cache.clone();

    let req = proto::StartVmRequest {
        meta: Some(test_meta("2")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
    };
    proto::lifecycle_service_server::LifecycleService::start_vm(&server, Request::new(req))
        .await
        .expect("explicit operator start succeeds");

    let cache = cache_ref.lock().await;
    assert!(
        cache.lease_fence("vm-1").is_none(),
        "a successful StartVm lifts the fence in memory"
    );
    drop(cache);
    let reloaded = NodeCache::load(&cache_path).await.expect("reload cache");
    assert!(
        reloaded.lease_fence("vm-1").is_none(),
        "the cleared fence must be persisted before the handler returns"
    );
}

#[tokio::test]
async fn fenced_start_refuses_if_authority_is_owned_by_another_node() {
    let dir = tempfile::tempdir().unwrap();
    let authority = MockLeaseAuthority::granting(7);
    *authority.get_result.lock().unwrap() = Some(Some(current_test_lease("vol-1", "node-2", 7)));
    let (server, cache, adapter, cache_path) =
        fenced_start_server(dir.path(), authority, |cache| {
            insert_start_hint(cache, "vol-1", 7)
        })
        .await;

    assert_start_refused_and_fence_survived(&server, &cache, &cache_path, "another node").await;
    assert_eq!(
        adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-1")
            .map(String::as_str),
        Some("Stopped"),
        "the runtime start must never be called"
    );
}

#[tokio::test]
async fn fenced_start_refuses_a_newer_epoch() {
    let dir = tempfile::tempdir().unwrap();
    let authority = MockLeaseAuthority::granting(8);
    *authority.get_result.lock().unwrap() = Some(Some(current_test_lease("vol-1", "node-1", 8)));
    let (server, cache, adapter, cache_path) =
        fenced_start_server(dir.path(), authority, |cache| {
            insert_start_hint(cache, "vol-1", 7)
        })
        .await;

    assert_start_refused_and_fence_survived(&server, &cache, &cache_path, "epoch moved").await;
    assert_eq!(
        adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-1")
            .map(String::as_str),
        Some("Stopped")
    );
}

#[tokio::test]
async fn fenced_start_refuses_handoff_prepared() {
    let dir = tempfile::tempdir().unwrap();
    let authority = MockLeaseAuthority::granting(7);
    let mut row = current_test_lease("vol-1", "node-1", 7);
    row.state = proto::VolumeLeaseState::HandoffPrepared as i32;
    *authority.get_result.lock().unwrap() = Some(Some(row));
    let (server, cache, adapter, cache_path) =
        fenced_start_server(dir.path(), authority, |cache| {
            insert_start_hint(cache, "vol-1", 7)
        })
        .await;

    assert_start_refused_and_fence_survived(&server, &cache, &cache_path, "HANDOFF_PREPARED").await;
    assert_eq!(
        adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-1")
            .map(String::as_str),
        Some("Stopped")
    );
}

#[tokio::test]
async fn fenced_start_refuses_an_expired_lease() {
    let dir = tempfile::tempdir().unwrap();
    let authority = MockLeaseAuthority::granting(7);
    let mut row = current_test_lease("vol-1", "node-1", 7);
    row.expires_unix_ms = chv_common::now_unix_ms() - 1;
    *authority.get_result.lock().unwrap() = Some(Some(row));
    let (server, cache, adapter, cache_path) =
        fenced_start_server(dir.path(), authority, |cache| {
            insert_start_hint(cache, "vol-1", 7)
        })
        .await;

    assert_start_refused_and_fence_survived(&server, &cache, &cache_path, "expired").await;
    assert_eq!(
        adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-1")
            .map(String::as_str),
        Some("Stopped")
    );
}

#[tokio::test]
async fn fenced_start_fails_closed_when_the_cp_is_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let authority = MockLeaseAuthority::granting(7);
    *authority.get_error.lock().unwrap() = Some(chv_errors::ChvError::ControlPlaneUnavailable {
        reason: "dial tcp: connection refused".to_string(),
    });
    let (server, cache, adapter, cache_path) =
        fenced_start_server(dir.path(), authority, |cache| {
            insert_start_hint(cache, "vol-1", 7)
        })
        .await;

    assert_start_refused_and_fence_survived(&server, &cache, &cache_path, "unavailable").await;
    assert_eq!(
        adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-1")
            .map(String::as_str),
        Some("Stopped")
    );
}

#[tokio::test]
async fn fenced_start_refuses_a_missing_hint() {
    let dir = tempfile::tempdir().unwrap();
    let authority = MockLeaseAuthority::granting(7);
    *authority.get_result.lock().unwrap() = Some(Some(current_test_lease("vol-1", "node-1", 7)));
    let (server, cache, adapter, cache_path) =
        fenced_start_server(dir.path(), authority, |cache| {
            // No lease hint; the desired-state disk spec proves class nfs.
            let spec_json = br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-1","backend_class":"nfs"}],"nics":[]}"#.to_vec();
            cache.store_fragment(
                "vm",
                "vm-1",
                crate::cache::DesiredStateFragment {
                    id: "vm-1".to_string(),
                    kind: "vm".to_string(),
                    generation: "1".to_string(),
                    spec_json,
                    policy_json: vec![],
                    updated_at: String::new(),
                    updated_by: String::new(),
                },
            );
        })
        .await;

    assert_start_refused_and_fence_survived(&server, &cache, &cache_path, "no cached lease hint")
        .await;
    assert_eq!(
        adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-1")
            .map(String::as_str),
        Some("Stopped")
    );
}

#[tokio::test]
async fn fenced_reboot_refuses_without_current_authority() {
    let dir = tempfile::tempdir().unwrap();
    let authority = MockLeaseAuthority::granting(7);
    *authority.get_result.lock().unwrap() = Some(Some(current_test_lease("vol-1", "node-2", 7)));
    let (server, cache, _adapter, cache_path) =
        fenced_start_server(dir.path(), authority, |cache| {
            insert_start_hint(cache, "vol-1", 7)
        })
        .await;

    let req = proto::RebootVmRequest {
        meta: Some(test_meta("2")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        force: false,
    };
    let error =
        proto::lifecycle_service_server::LifecycleService::reboot_vm(&server, Request::new(req))
            .await
            .expect_err("the reboot must be refused before the runtime");
    assert_eq!(error.code(), tonic::Code::FailedPrecondition);
    assert!(error.message().contains("NFS_LEASE_FENCED"), "{error}");
    assert!(
        cache.lock().await.lease_fence("vm-1").is_some(),
        "a refused reboot keeps the fence"
    );
    let reloaded = NodeCache::load(&cache_path).await.expect("reload cache");
    assert!(reloaded.lease_fence("vm-1").is_some());
}

fn resume_request() -> proto::ResumeVmRequest {
    proto::ResumeVmRequest {
        meta: Some(test_meta("2")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
    }
}

fn set_vm_paused(adapter: &MockCloudHypervisorAdapter) {
    adapter
        .vm_states
        .lock()
        .unwrap()
        .insert("vm-1".to_string(), "Paused".to_string());
}

async fn assert_resume_refused(
    server: &AgentServer,
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
    adapter: &Arc<MockCloudHypervisorAdapter>,
    cache_path: &std::path::Path,
    needle: &str,
) {
    set_vm_paused(adapter);
    let error = proto::lifecycle_service_server::LifecycleService::resume_vm(
        server,
        Request::new(resume_request()),
    )
    .await
    .expect_err("the resume must be refused before the runtime");
    assert_eq!(error.code(), tonic::Code::FailedPrecondition);
    assert!(
        error.message().contains("NFS_LEASE_FENCED"),
        "the refusal must carry the contract marker: {error}"
    );
    assert!(
        error.message().contains(needle),
        "the refusal must name {needle:?}: {error}"
    );
    assert_eq!(
        adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-1")
            .map(String::as_str),
        Some("Paused"),
        "a refused resume must not call the runtime"
    );
    let cache = cache.lock().await;
    assert_eq!(
        cache.lease_fence("vm-1").map(|fence| fence.action),
        Some(crate::cache::LeaseFenceAction::Paused),
        "a refused resume keeps the fence"
    );
    assert!(
        cache
            .lease_fence("vm-1")
            .is_some_and(|fence| fence.authorized_operation_id.is_none()),
        "a resume never mints a Core start authorization"
    );
    drop(cache);
    let reloaded = NodeCache::load(cache_path).await.expect("reload cache");
    assert!(
        reloaded.lease_fence("vm-1").is_some(),
        "a refused resume must not persist a fence clear"
    );
}

#[tokio::test]
async fn fenced_resume_refuses_authority_owned_by_another_node() {
    let dir = tempfile::tempdir().unwrap();
    let authority = MockLeaseAuthority::granting(7);
    *authority.get_result.lock().unwrap() = Some(Some(current_test_lease("vol-1", "node-2", 7)));
    let (server, cache, adapter, cache_path) =
        fenced_start_server(dir.path(), authority, |cache| {
            insert_start_hint(cache, "vol-1", 7)
        })
        .await;

    assert_resume_refused(&server, &cache, &adapter, &cache_path, "another node").await;
}

#[tokio::test]
async fn fenced_resume_refuses_a_newer_epoch() {
    let dir = tempfile::tempdir().unwrap();
    let authority = MockLeaseAuthority::granting(8);
    *authority.get_result.lock().unwrap() = Some(Some(current_test_lease("vol-1", "node-1", 8)));
    let (server, cache, adapter, cache_path) =
        fenced_start_server(dir.path(), authority, |cache| {
            insert_start_hint(cache, "vol-1", 7)
        })
        .await;

    assert_resume_refused(&server, &cache, &adapter, &cache_path, "epoch moved").await;
}

#[tokio::test]
async fn fenced_resume_refuses_an_expired_lease() {
    let dir = tempfile::tempdir().unwrap();
    let authority = MockLeaseAuthority::granting(7);
    let mut row = current_test_lease("vol-1", "node-1", 7);
    row.expires_unix_ms = chv_common::now_unix_ms() - 1;
    *authority.get_result.lock().unwrap() = Some(Some(row));
    let (server, cache, adapter, cache_path) =
        fenced_start_server(dir.path(), authority, |cache| {
            insert_start_hint(cache, "vol-1", 7)
        })
        .await;

    assert_resume_refused(&server, &cache, &adapter, &cache_path, "expired").await;
}

#[tokio::test]
async fn fenced_resume_refuses_a_missing_hint() {
    let dir = tempfile::tempdir().unwrap();
    let authority = MockLeaseAuthority::granting(7);
    *authority.get_result.lock().unwrap() = Some(Some(current_test_lease("vol-1", "node-1", 7)));
    let (server, cache, adapter, cache_path) =
        fenced_start_server(dir.path(), authority, |cache| {
            // No lease hint; the desired-state disk spec proves class nfs.
            let spec_json = br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-1","backend_class":"nfs"}],"nics":[]}"#.to_vec();
            cache.store_fragment(
                "vm",
                "vm-1",
                crate::cache::DesiredStateFragment {
                    id: "vm-1".to_string(),
                    kind: "vm".to_string(),
                    generation: "1".to_string(),
                    spec_json,
                    policy_json: vec![],
                    updated_at: String::new(),
                    updated_by: String::new(),
                },
            );
        })
        .await;

    assert_resume_refused(
        &server,
        &cache,
        &adapter,
        &cache_path,
        "no cached lease hint",
    )
    .await;
}

#[tokio::test]
async fn fenced_resume_fails_closed_when_the_cp_is_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let authority = MockLeaseAuthority::granting(7);
    *authority.get_error.lock().unwrap() = Some(chv_errors::ChvError::ControlPlaneUnavailable {
        reason: "dial tcp: connection refused".to_string(),
    });
    let (server, cache, adapter, cache_path) =
        fenced_start_server(dir.path(), authority, |cache| {
            insert_start_hint(cache, "vol-1", 7)
        })
        .await;

    assert_resume_refused(&server, &cache, &adapter, &cache_path, "unavailable").await;
}

/// Issue #1395 HIGH: a stale historical association / handed-off source hint
/// for a disk no longer in the VM's live attachment projection must not
/// refuse an explicit start of the re-projected VM.
#[tokio::test]
async fn stale_handed_off_association_does_not_refuse_start_of_live_projection() {
    let dir = tempfile::tempdir().unwrap();
    let authority = MockLeaseAuthority::granting(7);
    *authority.get_result.lock().unwrap() = Some(Some(current_test_lease("vol-1", "node-1", 7)));
    let (server, cache, _adapter, _cache_path) =
        fenced_start_server(dir.path(), authority, |cache| {
            insert_start_hint(cache, "vol-1", 7);
            insert_start_hint(cache, "vol-old", 7);
            cache
                .volume_leases
                .get_mut("vol-old")
                .expect("old hint")
                .handed_off = true;
            cache
                .vm_volume_associations
                .entry("vm-1".to_string())
                .or_default()
                .insert("vol-old".to_string());
            cache.source_migration_volume_reminders.insert(
                "vm-1".to_string(),
                std::collections::BTreeSet::from(["vol-old".to_string()]),
            );
        })
        .await;
    let req = proto::StartVmRequest {
        meta: Some(test_meta("2")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
    };
    proto::lifecycle_service_server::LifecycleService::start_vm(&server, Request::new(req))
        .await
        .expect("stale historical association must not suppress a projected VM's start");
    let cache = cache.lock().await;
    assert!(cache.lease_fence("vm-1").is_none());
    assert!(
        cache
            .volume_leases
            .get("vol-old")
            .expect("old hint retained")
            .handed_off,
        "only the live projection's volumes participate in the start gate"
    );
}

/// A resume is epoch-gated but is not a fence-lifting operation: contract
/// §4 rule 8 names only a successful explicit StartVm/RebootVm or a delete.
#[tokio::test]
async fn fenced_resume_admits_the_current_held_epoch_and_keeps_the_fence() {
    let dir = tempfile::tempdir().unwrap();
    let authority = MockLeaseAuthority::granting(7);
    *authority.get_result.lock().unwrap() = Some(Some(current_test_lease("vol-1", "node-1", 7)));
    let (server, cache, adapter, cache_path) =
        fenced_start_server(dir.path(), authority, |cache| {
            insert_start_hint(cache, "vol-1", 7)
        })
        .await;
    set_vm_paused(&adapter);

    proto::lifecycle_service_server::LifecycleService::resume_vm(
        &server,
        Request::new(resume_request()),
    )
    .await
    .expect("the current epoch held by this node admits the resume");

    assert_eq!(
        adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-1")
            .map(String::as_str),
        Some("Running"),
        "the admitted resume reaches the runtime"
    );
    let cache = cache.lock().await;
    assert_eq!(
        cache.lease_fence("vm-1").map(|fence| fence.action),
        Some(crate::cache::LeaseFenceAction::Paused),
        "a successful resume does not lift the fence"
    );
    assert!(cache
        .lease_fence("vm-1")
        .is_some_and(|fence| fence.authorized_operation_id.is_none()));
    drop(cache);
    let reloaded = NodeCache::load(&cache_path).await.expect("reload cache");
    assert!(
        reloaded.lease_fence("vm-1").is_some(),
        "the retained fence stays durable"
    );
}

#[tokio::test]
async fn unfenced_resume_skips_the_volume_lease_authority() {
    let dir = tempfile::tempdir().unwrap();
    let authority = MockLeaseAuthority::granting(7);
    // If the unfenced path touched the CP at all, this error would surface.
    *authority.get_error.lock().unwrap() = Some(chv_errors::ChvError::ControlPlaneUnavailable {
        reason: "must not be called".to_string(),
    });
    let (server, cache, adapter, _cache_path) =
        fenced_start_server(dir.path(), authority, |cache| {
            insert_start_hint(cache, "vol-1", 7)
        })
        .await;
    set_vm_paused(&adapter);
    {
        let mut cache = cache.lock().await;
        assert!(cache.clear_lease_fence("vm-1"), "seed an unfenced VM");
    }

    proto::lifecycle_service_server::LifecycleService::resume_vm(
        &server,
        Request::new(resume_request()),
    )
    .await
    .expect("an unfenced VM resumes exactly as before");

    assert_eq!(
        adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-1")
            .map(String::as_str),
        Some("Running")
    );
}

/// A *failed* explicit start must not lift the fence: the VM may still be
/// executing on a volume whose authority is gone.
#[tokio::test]
async fn failed_start_vm_keeps_the_lease_fence() {
    let dir = tempfile::tempdir().unwrap();
    let authority = MockLeaseAuthority::granting(7);
    *authority.get_result.lock().unwrap() = Some(Some(current_test_lease("vol-1", "node-1", 7)));
    let (server, cache, adapter, cache_path) =
        fenced_start_server(dir.path(), authority, |cache| {
            insert_start_hint(cache, "vol-1", 7)
        })
        .await;
    *adapter.fail_start.lock().unwrap() = true;

    let req = proto::StartVmRequest {
        meta: Some(test_meta("2")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
    };
    let result =
        proto::lifecycle_service_server::LifecycleService::start_vm(&server, Request::new(req))
            .await;
    assert!(result.is_err(), "the injected start failure propagates");

    assert_eq!(
        cache
            .lock()
            .await
            .lease_fence("vm-1")
            .map(|fence| fence.action),
        Some(crate::cache::LeaseFenceAction::Paused),
        "a failed start keeps the fence in memory"
    );
    let reloaded = NodeCache::load(&cache_path).await.expect("reload cache");
    assert!(
        reloaded.lease_fence("vm-1").is_some(),
        "a failed start must not persist a fence clear either"
    );
}

/// #1032: an explicit legacy StartVm whose boot liveness times out must
/// report `Running` + `Unhealthy` + the exact typed code (the VMM is left
/// running), and the gRPC status must carry `{code}: {display}`.
#[tokio::test]
async fn start_vm_boot_liveness_timeout_reports_running_unhealthy_and_typed_code() {
    let dir = tempfile::tempdir().unwrap();
    let adapter = Arc::new(MockCloudHypervisorAdapter::default());
    let runtime = seeded_runtime(dir.path(), adapter.clone()).await;
    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        runtime.clone(),
        dir.path().join("stord.sock"),
        dir.path().join("nwd.sock"),
        None,
        dir.path().to_path_buf(),
    );
    *adapter.boot_did_not_execute.lock().unwrap() = true;
    // The liveness timeout happens after the VMM accepted the boot: the
    // adapter reports the VM Running even though the guest never
    // executed. Failure bookkeeping derives status from that observation.
    adapter
        .vm_states
        .lock()
        .unwrap()
        .insert("vm-1".to_string(), "Running".to_string());

    let req = proto::StartVmRequest {
        meta: Some(test_meta("2")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
    };
    let error =
        proto::lifecycle_service_server::LifecycleService::start_vm(&server, Request::new(req))
            .await
            .expect_err("a boot-liveness timeout must fail the start");
    assert_eq!(error.code(), tonic::Code::Internal);
    assert!(
        error
            .message()
            .starts_with("BOOT_DID_NOT_EXECUTE: guest execution was not observed"),
        "the tonic status must carry the stable code prefix: {}",
        error.message()
    );

    let record = runtime.get("vm-1").await.expect("runtime record");
    assert_eq!(
        record.runtime_status, "Running",
        "the VMM is left running after a liveness timeout"
    );
    assert_eq!(record.health_status, "Unhealthy");
    assert_eq!(record.last_error.as_deref(), Some("BOOT_DID_NOT_EXECUTE"));
}

/// A delete ends the VM, so its fence is removed with the VM state.
#[tokio::test]
async fn delete_vm_removes_the_lease_fence() {
    let dir = tempfile::tempdir().unwrap();
    let adapter = Arc::new(MockCloudHypervisorAdapter::default());
    let runtime = seeded_runtime(dir.path(), adapter).await;
    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    cache.record_lease_fence("vm-1", test_fence());
    let cache = Arc::new(tokio::sync::Mutex::new(cache));
    let server = AgentServer::new(
        cache.clone(),
        runtime,
        dir.path().join("stord.sock"),
        dir.path().join("nwd.sock"),
        None,
        dir.path().to_path_buf(),
    );

    let req = proto::DeleteVmRequest {
        meta: Some(test_meta("2")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        force: false,
    };
    proto::lifecycle_service_server::LifecycleService::delete_vm(&server, Request::new(req))
        .await
        .expect("delete succeeds");

    assert!(
        cache.lock().await.lease_fence("vm-1").is_none(),
        "a deleted VM has nothing left for its fence to protect"
    );
}

#[tokio::test]
async fn create_vm_threads_the_nfs_export_identity_into_locator_options() {
    // E07.2b: a class-`nfs` disk carries its operator-validated export
    // identity into stord's locator options, and opens an absolute path
    // under that mount (E07.2a refuses a relative nfs locator).
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("stord.sock");
    let opens = StordOpenLog::default();

    {
        let opens = opens.clone();
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        MockStord {
                            opens,
                            ..Default::default()
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let cache = Arc::new(tokio::sync::Mutex::new(cache));
    let manager = crate::volume_lease_client::VolumeLeaseManager::new(
        MockLeaseAuthority::granting(5),
        Arc::new(crate::volume_lease_client::StordLeaseWitness::new(
            socket.clone(),
        )),
        "node-1",
        cache.clone(),
        None,
    );
    let mock = Arc::new(MockCloudHypervisorAdapter::default());
    let server = AgentServer::new(
        cache,
        VmRuntime::new(mock.clone()),
        socket,
        std::path::PathBuf::from("/run/chv/nwd/api.sock"),
        None,
        dir.path().to_path_buf(),
    )
    .with_volume_leases(manager);

    let spec_json = r#"{"name":"vm-nfs","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-nfs","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}],"nics":[]}"#;
    let req = proto::CreateVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm: Some(proto::VmMutationSpec {
            vm_id: "vm-nfs".to_string(),
            vm_spec_json: spec_json.as_bytes().to_vec(),
        }),
    };
    let resp =
        proto::lifecycle_service_server::LifecycleService::create_vm(&server, Request::new(req))
            .await;
    assert!(resp.is_ok(), "create_vm must succeed: {:?}", resp.err());

    assert_eq!(
        opens.opens.lock().unwrap().as_slice(),
        [(
            "vol-nfs".to_string(),
            "nfs".to_string(),
            "/mnt/chv-shared/vol-nfs.img".to_string(),
        )]
    );
    let options = opens.open_options.lock().unwrap();
    let options = options.first().expect("one open");
    assert_eq!(
        options.get("nfs_mount_path").map(String::as_str),
        Some("/mnt/chv-shared")
    );
    assert_eq!(
        options.get("nfs_fsid").map(String::as_str),
        Some("00000000000000ab")
    );
    assert_eq!(options.get("image_type").map(String::as_str), Some("raw"));
    assert_eq!(options.get("migratable").map(String::as_str), Some("true"));

    // #961: the declared type must reach Cloud Hypervisor, not be
    // re-inferred from the `.img` locator.
    let vms = mock.vms.lock().unwrap();
    let config = vms.get("vm-nfs").expect("created VM config");
    assert_eq!(
        config.disks[0].image_type.as_deref(),
        Some("raw"),
        "the declared raw type must ride into the VM disk config: {:?}",
        config.disks[0]
    );
}

/// Retained-mock variant of [`create_volume_test_server_with_leases`]
/// for the #961 create tests, which must inspect the `VmConfig` Cloud
/// Hypervisor received. `with_leases = false` leaves the server without
/// a class-`nfs` lease authority (local disks only).
async fn create_vm_test_server(
    with_leases: bool,
) -> (
    AgentServer,
    StordOpenLog,
    Arc<MockCloudHypervisorAdapter>,
    tempfile::TempDir,
) {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("stord.sock");
    let opens = StordOpenLog::default();

    {
        let opens = opens.clone();
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        MockStord {
                            opens,
                            ..Default::default()
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let cache = Arc::new(tokio::sync::Mutex::new(cache));
    let mock = Arc::new(MockCloudHypervisorAdapter::default());
    let server = AgentServer::new(
        cache.clone(),
        VmRuntime::new(mock.clone()),
        socket.clone(),
        std::path::PathBuf::from("/run/chv/nwd/api.sock"),
        None,
        dir.path().to_path_buf(),
    );
    let server = if with_leases {
        let manager = crate::volume_lease_client::VolumeLeaseManager::new(
            MockLeaseAuthority::granting(3),
            Arc::new(crate::volume_lease_client::StordLeaseWitness::new(socket)),
            "node-1",
            cache,
            None,
        );
        server.with_volume_leases(manager)
    } else {
        server
    };
    (server, opens, mock, dir)
}

/// #961: a legacy create of a declared qcow2 `nfs` volume must open
/// stord as qcow2 AND hand Cloud Hypervisor `qcow2`; the `.img` locator
/// must not re-infer `Raw` and corrupt the guest view.
#[tokio::test]
async fn create_vm_nfs_qcow2_carries_declared_image_type_into_vm_config() {
    let (server, opens, mock, _dir) = create_vm_test_server(true).await;

    let spec_json = r#"{"name":"vm-qcow2","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-qcow2","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"qcow2","migratable":false}}],"nics":[]}"#;
    let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
        &server,
        Request::new(proto::CreateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: "vm-qcow2".to_string(),
                vm_spec_json: spec_json.as_bytes().to_vec(),
            }),
        }),
    )
    .await;
    assert!(resp.is_ok(), "create_vm must succeed: {:?}", resp.err());

    let options = opens.open_options.lock().unwrap();
    let options = options.first().expect("one open");
    assert_eq!(
        options.get("image_type").map(String::as_str),
        Some("qcow2"),
        "stord must open the volume as its declared type: {options:?}"
    );

    let vms = mock.vms.lock().unwrap();
    let config = vms.get("vm-qcow2").expect("created VM config");
    assert_eq!(
        config.disks[0].image_type.as_deref(),
        Some("qcow2"),
        "the declared qcow2 type must reach Cloud Hypervisor, got {:?}",
        config.disks[0].image_type
    );
}

/// ADR-055 slice 2: legacy direct `create_vm` cannot consult Core
/// reservation state and must refuse hugepage policy before opening
/// volumes, touching the network, or creating a VMM.
#[tokio::test]
async fn legacy_create_vm_refuses_hugepages_before_stord_or_vmm_effects() {
    let (server, opens, mock, _dir) = create_vm_test_server(false).await;
    let spec_json = r#"{"name":"vm-hp","cpus":1,"memory_bytes":16777216,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-hp"}],"nics":[],"hypervisor_overrides":{"memory_hugepages":true,"memory_hugepage_size_bytes":2097152}}"#;
    let err = proto::lifecycle_service_server::LifecycleService::create_vm(
        &server,
        Request::new(proto::CreateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: "vm-hp".to_string(),
                vm_spec_json: spec_json.as_bytes().to_vec(),
            }),
        }),
    )
    .await
    .expect_err("legacy direct create must refuse hugepages");
    assert_eq!(err.code(), tonic::Code::Unimplemented);
    assert_eq!(
        err.metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .expect("typed FEATURE_UNAVAILABLE metadata")
            .to_str()
            .unwrap(),
        "FEATURE_UNAVAILABLE"
    );
    assert!(
        err.message().contains("FEATURE_UNAVAILABLE")
            && err.message().contains("hugepage-accounting"),
        "refusal must carry stable code and capability: {}",
        err.message()
    );
    assert!(
        opens.open_options.lock().unwrap().is_empty(),
        "refused create must not contact stord"
    );
    assert!(
        mock.vms.lock().unwrap().is_empty(),
        "refused create must not create a VMM"
    );
    assert!(
        server.vm_runtime.get("vm-hp").await.is_none(),
        "refused create must not record a runtime VM"
    );
}

/// #961: a local disk has no declared type, so Cloud Hypervisor keeps
/// the historical extension autodetect (`None`, not an inferred `raw`).
#[tokio::test]
async fn create_vm_without_declared_image_type_keeps_none_in_vm_config() {
    let (server, _opens, mock, _dir) = create_vm_test_server(false).await;

    let spec_json = r#"{"name":"vm-local","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-local"}],"nics":[]}"#;
    let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
        &server,
        Request::new(proto::CreateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: "vm-local".to_string(),
                vm_spec_json: spec_json.as_bytes().to_vec(),
            }),
        }),
    )
    .await;
    assert!(resp.is_ok(), "create_vm must succeed: {:?}", resp.err());

    let vms = mock.vms.lock().unwrap();
    let config = vms.get("vm-local").expect("created VM config");
    assert_eq!(
        config.disks[0].image_type, None,
        "an undeclared local disk must keep the historical autodetect"
    );
    assert_eq!(
        config.disks[0].serial.as_deref(),
        Some(
            chv_hypervisor_api::virtio_blk_serial_for_volume_id("vol-local")
                .unwrap()
                .as_str()
        ),
        "legacy create must derive the serial from the durable volume id"
    );
}

/// Finding 2 (legacy create): when a later disk's open fails, the disk
/// already opened+attached is detached, closed and its lease released;
/// the failed disk's committed grant is released too (no session exists
/// for it).
#[tokio::test]
async fn create_vm_unwinds_the_first_disk_when_a_later_open_fails() {
    let authority = MockLeaseAuthority::granting(5);
    let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;
    opens.fail_open.lock().unwrap().replace("vol-b".to_string());

    let spec_json = r#"{"name":"vm-unwind","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-a","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}},{"volume_id":"vol-b","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}],"nics":[]}"#;
    let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
        &server,
        Request::new(proto::CreateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: "vm-unwind".to_string(),
                vm_spec_json: spec_json.as_bytes().to_vec(),
            }),
        }),
    )
    .await;
    assert!(resp.is_err(), "the failed open must fail the create");

    assert_eq!(
        opens.detaches.lock().unwrap().as_slice(),
        [("vol-a".to_string(), "vm-unwind".to_string())],
        "the already-attached first disk must be detached"
    );
    assert_eq!(
        opens.closes.lock().unwrap().as_slice(),
        [("vol-a".to_string(), "handle-1".to_string())],
        "its session must be closed before the failure propagates"
    );
    let mut releases = authority.releases.lock().unwrap().clone();
    releases.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        releases,
        [
            ("vol-a".to_string(), 5, "vm_delete".to_string()),
            ("vol-b".to_string(), 5, "vm_delete".to_string()),
        ],
        "the closed disk's lease and the failed disk's grant are both released"
    );
    assert!(
        server.vm_runtime.list().await.is_empty(),
        "no VM may be recorded from half-prepared resources"
    );
}

/// Finding 2 (legacy create): a NIC attach failure unwinds the disks the
/// path already opened instead of leaking their sessions.
#[tokio::test]
async fn create_vm_unwinds_opened_disks_when_a_nic_attach_fails() {
    let dir = tempfile::tempdir().unwrap();
    let stord_socket = dir.path().join("stord.sock");
    let nwd_socket = dir.path().join("nwd.sock");
    let opens = StordOpenLog::default();
    {
        let opens = opens.clone();
        let uds = tokio::net::UnixListener::bind(&stord_socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        MockStord {
                            opens,
                            ..Default::default()
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }
    let tracker = CleanupTracker::default();
    {
        let tracker = tracker.clone();
        let uds = tokio::net::UnixListener::bind(&nwd_socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                        MockCleanupNwd {
                            tracker,
                            fail_attach: Arc::new(std::sync::atomic::AtomicBool::new(true)),
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
        stord_socket,
        nwd_socket,
        None,
        dir.path().to_path_buf(),
    );

    let spec_json = r#"{"name":"vm-nic","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-nic"}],"nics":[{"network_id":"net-1","mac_address":"00:00:00:00:00:01","ip_address":"10.0.0.2"}]}"#;
    let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
        &server,
        Request::new(proto::CreateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: "vm-nic".to_string(),
                vm_spec_json: spec_json.as_bytes().to_vec(),
            }),
        }),
    )
    .await;
    assert!(resp.is_err(), "the NIC failure must fail the create");

    assert_eq!(
        opens.detaches.lock().unwrap().as_slice(),
        [("vol-nic".to_string(), "vm-nic".to_string())],
        "the attached disk must be detached"
    );
    assert_eq!(
        opens.closes.lock().unwrap().as_slice(),
        [("vol-nic".to_string(), "handle-1".to_string())],
        "its session must be closed"
    );
    assert!(
        server.vm_runtime.list().await.is_empty(),
        "no VM may be recorded"
    );
}

/// Finding 2 (legacy create): a runtime create failure after a successful
/// prepare detaches the NIC, closes the disk, releases its lease and
/// drops the cached handle.
#[tokio::test]
async fn create_vm_unwinds_prepared_resources_when_the_runtime_create_fails() {
    let dir = tempfile::tempdir().unwrap();
    let stord_socket = dir.path().join("stord.sock");
    let nwd_socket = dir.path().join("nwd.sock");
    let opens = StordOpenLog::default();
    {
        let opens = opens.clone();
        let uds = tokio::net::UnixListener::bind(&stord_socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        MockStord {
                            opens,
                            ..Default::default()
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }
    let tracker = CleanupTracker::default();
    {
        let tracker = tracker.clone();
        let uds = tokio::net::UnixListener::bind(&nwd_socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                        MockCleanupNwd {
                            tracker,
                            fail_attach: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let cache = Arc::new(tokio::sync::Mutex::new(cache));
    let authority = MockLeaseAuthority::granting(5);
    let manager = crate::volume_lease_client::VolumeLeaseManager::new(
        authority.clone(),
        Arc::new(crate::volume_lease_client::StordLeaseWitness::new(
            stord_socket.clone(),
        )),
        "node-1",
        cache.clone(),
        None,
    );
    let adapter = Arc::new(MockCloudHypervisorAdapter::default());
    adapter.fail_next_create_with(ChvError::BootArtifactMissingEsp {
        detail: "fixture: raw image proves no ESP".to_string(),
    });
    let server = AgentServer::new(
        cache.clone(),
        VmRuntime::new(adapter),
        stord_socket,
        nwd_socket,
        None,
        dir.path().to_path_buf(),
    )
    .with_volume_leases(manager);

    let spec_json = r#"{"name":"vm-rt","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-rt","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}],"nics":[{"network_id":"net-1","mac_address":"00:00:00:00:00:01","ip_address":"10.0.0.2"}]}"#;
    let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
        &server,
        Request::new(proto::CreateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: "vm-rt".to_string(),
                vm_spec_json: spec_json.as_bytes().to_vec(),
            }),
        }),
    )
    .await;
    assert!(
        resp.is_err(),
        "the runtime create failure must fail the call"
    );
    let status = resp.expect_err("the refusal status");
    assert_eq!(status.code(), tonic::Code::FailedPrecondition);
    assert!(
        status.message().starts_with("BOOT_ARTIFACT_MISSING_ESP: "),
        "the legacy status text must lead with the stable code: {:?}",
        status.message()
    );

    assert_eq!(
        tracker.detached_nics.lock().unwrap().as_slice(),
        ["vm-rt-net-1::net-1".to_string()],
        "the attached NIC must be detached"
    );
    assert_eq!(
        opens.closes.lock().unwrap().as_slice(),
        [("vol-rt".to_string(), "handle-1".to_string())],
        "the disk session must be closed"
    );
    assert_eq!(
        authority.releases.lock().unwrap().as_slice(),
        [("vol-rt".to_string(), 5, "vm_delete".to_string())],
        "the lease is released after the confirmed close"
    );
    let cache = cache.lock().await;
    assert!(cache.volume_handles.is_empty());
    assert!(cache.vm_attachment_state("vm-rt").is_none());
}

#[tokio::test]
async fn create_vm_refuses_a_read_only_nfs_disk_before_acquiring_or_opening() {
    // E07.3 defence in depth: v1 has no shared read-only `nfs` mode, so
    // a read-only nfs disk must be refused before the CP grant (taking
    // one would fence the real writer) and before any stord open.
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("stord.sock");
    let opens = StordOpenLog::default();

    {
        let opens = opens.clone();
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        MockStord {
                            opens,
                            ..Default::default()
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let cache = Arc::new(tokio::sync::Mutex::new(cache));
    let authority = MockLeaseAuthority::granting(5);
    let manager = crate::volume_lease_client::VolumeLeaseManager::new(
        authority.clone(),
        Arc::new(crate::volume_lease_client::StordLeaseWitness::new(
            socket.clone(),
        )),
        "node-1",
        cache.clone(),
        None,
    );
    let server = AgentServer::new(
        cache,
        VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
        socket,
        std::path::PathBuf::from("/run/chv/nwd/api.sock"),
        None,
        dir.path().to_path_buf(),
    )
    .with_volume_leases(manager);

    let spec_json = r#"{"name":"vm-nfs-ro","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-nfs-ro","read_only":true,"backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}],"nics":[]}"#;
    let req = proto::CreateVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm: Some(proto::VmMutationSpec {
            vm_id: "vm-nfs-ro".to_string(),
            vm_spec_json: spec_json.as_bytes().to_vec(),
        }),
    };
    let error =
        proto::lifecycle_service_server::LifecycleService::create_vm(&server, Request::new(req))
            .await
            .expect_err("a read-only nfs disk must refuse the create");

    assert_eq!(error.code(), tonic::Code::InvalidArgument);
    assert!(
        error.message().contains("NFS_READ_ONLY_UNSUPPORTED:"),
        "{error}"
    );
    assert!(error.message().contains("vol-nfs-ro"), "{error}");
    assert_eq!(
        authority.acquires.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the CP must not be asked for a write grant"
    );
    assert!(
        opens.events.lock().unwrap().is_empty(),
        "no stord open may happen for a read-only nfs disk"
    );
}

#[tokio::test]
async fn create_vm_refuses_an_nfs_disk_without_the_export_identity() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("stord.sock");
    let opens = StordOpenLog::default();

    {
        let opens = opens.clone();
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        MockStord {
                            opens,
                            ..Default::default()
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
        socket,
        std::path::PathBuf::from("/run/chv/nwd/api.sock"),
        None,
        dir.path().to_path_buf(),
    );

    let spec_json = r#"{"name":"vm-nfs","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-nfs","backend_class":"nfs"}],"nics":[]}"#;
    let req = proto::CreateVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm: Some(proto::VmMutationSpec {
            vm_id: "vm-nfs".to_string(),
            vm_spec_json: spec_json.as_bytes().to_vec(),
        }),
    };
    let resp =
        proto::lifecycle_service_server::LifecycleService::create_vm(&server, Request::new(req))
            .await;
    assert_eq!(resp.unwrap_err().code(), tonic::Code::InvalidArgument);
    assert!(opens.opens.lock().unwrap().is_empty());
}

#[tokio::test]
async fn create_vm_refuses_an_unsafe_nfs_volume_id() {
    // E07.2b: a `..`/slash-bearing volume id must never be joined into
    // the export mount. VmSpec::validate rejects it before any open; the
    // nfs locator seam re-checks the same invariant.
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("stord.sock");
    let opens = StordOpenLog::default();

    {
        let opens = opens.clone();
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        MockStord {
                            opens,
                            ..Default::default()
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
        socket,
        std::path::PathBuf::from("/run/chv/nwd/api.sock"),
        None,
        dir.path().to_path_buf(),
    );

    for volume_id in ["../escape", "/abs", "a/b"] {
        let spec_json = format!(
            r#"{{"name":"vm-nfs","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{{"volume_id":"{volume_id}","backend_class":"nfs","nfs":{{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}}}],"nics":[]}}"#
        );
        let req = proto::CreateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: "vm-nfs".to_string(),
                vm_spec_json: spec_json.into_bytes(),
            }),
        };
        let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
            &server,
            Request::new(req),
        )
        .await;
        assert_eq!(
            resp.expect_err("unsafe volume id must be refused").code(),
            tonic::Code::InvalidArgument,
            "volume id {volume_id:?} must be refused"
        );
    }
    assert!(opens.opens.lock().unwrap().is_empty());
}

#[tokio::test]
async fn create_vm_legacy_branch_shapes_lvm_locator_from_stord_backend() {
    // #379 DP5 (A10 locator): the dm-path locator's VG comes from the
    // server's stord backend info — an operator-configured
    // lvm_volume_group shapes the locator, not the hardcoded default.
    // The locator is an allowlist token the LVM backend ignores, but
    // it must carry the node's real VG so the standard
    // device_allowlist posture stays meaningful (see the
    // lvm_locator pins in chv-hypervisor-api).
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("stord.sock");
    let opens = StordOpenLog::default();

    {
        let opens = opens.clone();
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        MockStord {
                            opens,
                            ..Default::default()
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
        socket,
        std::path::PathBuf::from("/run/chv/nwd/api.sock"),
        None,
        dir.path().to_path_buf(),
    )
    .with_stord_backend(crate::stord_backend::StordBackendInfo {
        backend_class: "lvm".to_string(),
        lvm_volume_group: Some("qual-vg".to_string()),
    });

    let spec_json = r#"{"name":"vm-cls-vg","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-vg-1","backend_class":"lvm"}],"nics":[]}"#;
    let req = proto::CreateVmRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm: Some(proto::VmMutationSpec {
            vm_id: "vm-cls-vg".to_string(),
            vm_spec_json: spec_json.as_bytes().to_vec(),
        }),
    };
    let resp =
        proto::lifecycle_service_server::LifecycleService::create_vm(&server, Request::new(req))
            .await;
    assert!(resp.is_ok(), "create_vm must succeed: {:?}", resp.err());

    assert_eq!(
        opens.opens.lock().unwrap().as_slice(),
        [(
            "vol-vg-1".to_string(),
            "lvm".to_string(),
            "/dev/mapper/qual-vg-vol-vg-1".to_string(),
        )],
        "the LVM locator must carry the configured volume group"
    );
}

#[tokio::test]
async fn apply_volume_desired_state_rejects_stale() {
    let server = test_server();
    let mut cache = server.cache.lock().await;
    cache.observe_generation("volume", "vol-1", "10");
    drop(cache);

    let req = proto::ApplyVolumeDesiredStateRequest {
        meta: Some(test_meta("9")),
        node_id: "node-1".to_string(),
        volume_id: "vol-1".to_string(),
        fragment: Some(proto::DesiredStateFragment {
            id: "vol-1".to_string(),
            kind: "volume".to_string(),
            generation: "9".to_string(),
            spec_json: vec![],
            policy_json: vec![],
            updated_at: "".to_string(),
            updated_by: "".to_string(),
        }),
    };
    let resp = proto::reconcile_service_server::ReconcileService::apply_volume_desired_state(
        &server,
        Request::new(req),
    )
    .await;
    assert_eq!(resp.unwrap_err().code(), tonic::Code::FailedPrecondition);
}

/// #1203 review: a desired-only volume fragment (valid with no vm_id, or the
/// malformed-spec refusal path) is not observed evidence. It must not produce
/// Available telemetry or satisfy the direct-stord delete equality gate.
#[tokio::test]
async fn desired_only_volume_fragment_is_not_observed_telemetry_or_delete_evidence() {
    let (server, opens, _dir) = create_volume_test_server().await;
    let apply = |volume_id: &'static str, generation: &'static str, spec_json: Vec<u8>| {
        let server = &server;
        async move {
            let req = proto::ApplyVolumeDesiredStateRequest {
                meta: Some(test_meta(generation)),
                node_id: "node-1".to_string(),
                volume_id: volume_id.to_string(),
                fragment: Some(proto::DesiredStateFragment {
                    id: volume_id.to_string(),
                    kind: "volume".to_string(),
                    generation: generation.to_string(),
                    spec_json,
                    policy_json: vec![],
                    updated_at: "".to_string(),
                    updated_by: "cp".to_string(),
                }),
            };
            proto::reconcile_service_server::ReconcileService::apply_volume_desired_state(
                server,
                Request::new(req),
            )
            .await
            .expect("desired-state RPC must answer")
            .into_inner()
            .result
            .expect("ack must carry result meta")
        }
    };

    // Valid desired-only fragment (no vm_id): desired pair exists, no
    // observation/attachment/handle.
    let result = apply(
        "vol-desired-only",
        "7",
        br#"{"backend_class":"local","locator":"vol-desired-only.img"}"#.to_vec(),
    )
    .await;
    assert_eq!(result.status, "ok");
    {
        let cache = server.cache.lock().await;
        assert_eq!(
            cache
                .get_generation("volume", "vol-desired-only")
                .map(String::as_str),
            Some("7"),
            "fragment/generation pair invariant still holds"
        );
        assert_eq!(
            cache
                .get_fragment("volume", "vol-desired-only")
                .unwrap()
                .generation,
            "7"
        );
        assert_eq!(
            cache.observed_volume_generation("vol-desired-only"),
            None,
            "desired-only state must not be recorded as observed"
        );
        assert_eq!(cache.observed_delete_generation("vol-desired-only"), None);
        assert!(
            !crate::telemetry::volume_states_for_tick_from_cache(&cache)
                .contains_key("vol-desired-only"),
            "desired-only fragment must not emit Available telemetry"
        );
        cache.validate_projection_invariants().unwrap();
    }

    // The paired desired generation 7 must not satisfy delete equality.
    let mut delete = delete_volume_request("vol-desired-only", "");
    delete.meta = Some(test_meta("8"));
    delete.expected_generation = 7;
    let error = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(delete),
    )
    .await
    .expect_err("desired-only volume must not authorize a destroy");
    assert_eq!(error.code(), tonic::Code::FailedPrecondition);
    assert!(error.message().contains("NFS_DESTROY_GENERATION_MISMATCH"));
    assert!(error.message().contains("no generation"), "{error}");

    // Malformed spec refusal path persists only desired evidence too.
    let result = apply("vol-desired-malformed", "4", b"{not-json".to_vec()).await;
    assert_eq!(result.status, "failed");
    assert_eq!(result.error_code, "INVALID_ARGUMENT");
    {
        let cache = server.cache.lock().await;
        assert_eq!(
            cache
                .get_generation("volume", "vol-desired-malformed")
                .map(String::as_str),
            Some("4")
        );
        assert_eq!(
            cache.observed_volume_generation("vol-desired-malformed"),
            None
        );
        assert_eq!(
            cache.observed_delete_generation("vol-desired-malformed"),
            None
        );
        assert!(
            !crate::telemetry::volume_states_for_tick_from_cache(&cache)
                .contains_key("vol-desired-malformed"),
            "malformed desired-only fragment must not emit Available telemetry"
        );
        cache.validate_projection_invariants().unwrap();
    }
    let mut delete = delete_volume_request("vol-desired-malformed", "");
    delete.meta = Some(test_meta("5"));
    delete.expected_generation = 4;
    let error = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(delete),
    )
    .await
    .expect_err("malformed desired-only volume must not authorize a destroy");
    assert_eq!(error.code(), tonic::Code::FailedPrecondition);
    assert!(error.message().contains("NFS_DESTROY_GENERATION_MISMATCH"));
    assert!(error.message().contains("no generation"), "{error}");
    assert!(
        opens.events.lock().unwrap().is_empty(),
        "refused deletes must not close or destroy anything"
    );
}

/// #1203 review: a paired desired-only generation newer than the node's
/// observation must not override observation evidence for telemetry or delete.
#[tokio::test]
async fn paired_desired_volume_generation_does_not_override_observed_evidence() {
    let (server, opens, _dir) = create_volume_test_server().await;
    {
        let mut cache = server.cache.lock().await;
        cache.store_fragment(
            "volume",
            "vol-split",
            crate::cache::DesiredStateFragment {
                id: "vol-split".to_string(),
                kind: "volume".to_string(),
                generation: "9".to_string(),
                spec_json: b"{}".to_vec(),
                policy_json: Vec::new(),
                updated_at: String::new(),
                updated_by: "cp".to_string(),
            },
        );
        cache.record_observed_volume_generation("vol-split", "5");
        cache.validate_projection_invariants().unwrap();
        let reports = crate::telemetry::volume_states_for_tick_from_cache(&cache);
        let state = reports
            .get("vol-split")
            .expect("observed volume is reported Available");
        assert_eq!(state.runtime_status, "Available");
        assert_eq!(
            state.observed_generation, "5",
            "telemetry must use observed evidence, not the newer desired pair"
        );
        assert_eq!(
            cache
                .latest_known_generation("volume", "vol-split")
                .map(String::as_str),
            Some("9"),
            "desired-state ordering still sees the newer desired pair"
        );
        assert_eq!(cache.observed_delete_generation("vol-split"), Some("5"));
    }

    let mut wrong = delete_volume_request("vol-split", "");
    wrong.meta = Some(test_meta("10"));
    wrong.expected_generation = 9;
    let error = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(wrong),
    )
    .await
    .expect_err("paired desired generation must not satisfy delete equality");
    assert_eq!(error.code(), tonic::Code::FailedPrecondition);
    assert!(error.message().contains("NFS_DESTROY_GENERATION_MISMATCH"));
    assert!(error.message().contains("\"5\""), "{error}");
    assert!(opens.events.lock().unwrap().is_empty());

    let mut right = delete_volume_request("vol-split", "");
    right.meta = Some(test_meta("10"));
    right.expected_generation = 5;
    let resp = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(right),
    )
    .await;
    assert!(
        resp.is_ok(),
        "delete matching observed evidence must succeed: {:?}",
        resp.err()
    );
    assert_eq!(
        opens.destroys.lock().unwrap().as_slice(),
        [(
            "vol-split".to_string(),
            "local".to_string(),
            "vol-split.img".to_string(),
        )]
    );
}

/// One dispatched `set_firewall_policy` RPC: `(network_id, policy_json)`.
type FirewallCall = (String, Vec<u8>);

/// Records what the legacy network-apply path actually dispatched to
/// nwd: every ensured topology plus every `set_firewall_policy` RPC.
/// The ensure log lets firewall-skip tests prove the request reached
/// nwd and passed the topology step, so an empty `firewall_calls` can
/// never pass vacuously.
#[derive(Clone, Default)]
struct NetworkPolicyTracker {
    ensured_networks: Arc<std::sync::Mutex<Vec<String>>>,
    topology_mtus: Arc<std::sync::Mutex<Vec<(String, u32)>>>,
    dhcp_mtus: Arc<std::sync::Mutex<Vec<(String, u32)>>>,
    firewall_calls: Arc<std::sync::Mutex<Vec<FirewallCall>>>,
}

struct MockNetworkPolicyNwd {
    tracker: NetworkPolicyTracker,
    /// #355 PR 1 review fold: when set, `set_firewall_policy`
    /// answers the nwd semantic-failure shape — a gRPC `Ok`
    /// wrapping an `err_result` — so tests can pin that the
    /// carrier surfaces the refusal instead of acking a false
    /// success. PR 3: ONE-SHOT (taken on first fire) so a test
    /// can pin recovery behavior — a refused apply followed by a
    /// successful one.
    firewall_failure: Arc<std::sync::Mutex<Option<(String, String)>>>,
}

#[tonic::async_trait]
impl chv_nwd_api::chv_nwd_api::network_service_server::NetworkService for MockNetworkPolicyNwd {
    async fn list_namespace_state(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::ListNamespaceStateRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::ListNamespaceStateResponse>, Status> {
        Ok(Response::new(
            chv_nwd_api::chv_nwd_api::ListNamespaceStateResponse { items: vec![] },
        ))
    }

    async fn ensure_network_topology(
        &self,
        req: Request<chv_nwd_api::chv_nwd_api::EnsureNetworkTopologyRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
        let inner = req.into_inner();
        let (network_id, mtu) = inner
            .topology
            .map(|t| (t.network_id, t.mtu))
            .unwrap_or_default();
        self.tracker
            .topology_mtus
            .lock()
            .unwrap()
            .push((network_id.clone(), mtu));
        self.tracker
            .ensured_networks
            .lock()
            .unwrap()
            .push(network_id);
        Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
            status: "ok".to_string(),
            error_code: "".to_string(),
            human_summary: "".to_string(),
        }))
    }

    async fn delete_network_topology(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::DeleteNetworkTopologyRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn get_network_health(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::NetworkHealthRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::NetworkHealthResponse>, Status> {
        Ok(Response::new(
            chv_nwd_api::chv_nwd_api::NetworkHealthResponse {
                result: Some(chv_nwd_api::chv_nwd_api::Result {
                    status: "ok".to_string(),
                    error_code: "".to_string(),
                    human_summary: "".to_string(),
                }),
                network_id: "".to_string(),
                health_status: "healthy".to_string(),
                last_error: "".to_string(),
            },
        ))
    }

    async fn attach_vm_nic(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::AttachVmNicRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::AttachVmNicResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn detach_vm_nic(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::DetachVmNicRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn set_firewall_policy(
        &self,
        req: Request<chv_nwd_api::chv_nwd_api::SetFirewallPolicyRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
        let inner = req.into_inner();
        let policy_json = inner.policy.map(|p| p.policy_json).unwrap_or_default();
        self.tracker
            .firewall_calls
            .lock()
            .unwrap()
            .push((inner.network_id, policy_json));
        if let Some((error_code, human_summary)) = self.firewall_failure.lock().unwrap().take() {
            return Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
                status: "error".to_string(),
                error_code,
                human_summary,
            }));
        }
        Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
            status: "ok".to_string(),
            error_code: "".to_string(),
            human_summary: "".to_string(),
        }))
    }

    async fn set_nat_policy(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::SetNatPolicyRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn ensure_dhcp_scope(
        &self,
        req: Request<chv_nwd_api::chv_nwd_api::EnsureDhcpScopeRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
        let inner = req.into_inner();
        if let Some(scope) = inner.scope {
            self.tracker
                .dhcp_mtus
                .lock()
                .unwrap()
                .push((scope.network_id, scope.mtu));
        }
        Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
            status: "ok".to_string(),
            error_code: "".to_string(),
            human_summary: "".to_string(),
        }))
    }

    async fn ensure_dns_scope(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::EnsureDnsScopeRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn expose_service(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::ExposeServiceRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn withdraw_service_exposure(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::WithdrawServiceExposureRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn update_overlay(
        &self,
        req: Request<chv_nwd_api::chv_nwd_api::UpdateOverlayRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::UpdateOverlayResponse>, Status> {
        let inner = req.into_inner();
        let effective_tenant_mtu = inner
            .fabric
            .as_ref()
            .map(|plan| {
                if plan.tenant_mtu == 0 {
                    1380
                } else {
                    plan.tenant_mtu
                }
            })
            .unwrap_or(0);
        Ok(Response::new(
            chv_nwd_api::chv_nwd_api::UpdateOverlayResponse {
                result: Some(chv_nwd_api::chv_nwd_api::Result {
                    status: "ok".to_string(),
                    error_code: "".to_string(),
                    human_summary: "".to_string(),
                }),
                effective_tenant_mtu,
            },
        ))
    }

    async fn update_security_policy(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::SecurityPolicy>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::UpdateSecurityPolicyResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn update_rate_limit(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::RateLimitPolicy>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::UpdateRateLimitResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn get_overlay_status(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::GetOverlayStatusRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::OverlayStatus>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn get_fabric_identity(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::GetFabricIdentityRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::FabricIdentityResponse>, Status> {
        Err(Status::unimplemented(""))
    }

    async fn send_gratuitous_arp(
        &self,
        _req: Request<chv_nwd_api::chv_nwd_api::SendGratuitousArpRequest>,
    ) -> Result<Response<chv_nwd_api::chv_nwd_api::SendGratuitousArpResponse>, Status> {
        Err(Status::unimplemented(""))
    }
}

/// Drives `apply_network_desired_state` (the legacy-mode RPC; it fails
/// closed in core-managed mode) against a recording mock nwd and returns
/// what was dispatched, keyed by the spec's `firewall_rules` JSON.
async fn apply_network_with_rules(firewall_rules: &str) -> (NetworkPolicyTracker, bool) {
    let spec_json = format!(r#"{{"cidr":"10.0.0.0/24","firewall_rules":{firewall_rules}}}"#);
    apply_network_with_spec(&spec_json).await
}

async fn apply_network_with_spec(spec_json: &str) -> (NetworkPolicyTracker, bool) {
    let (tracker, resp) = apply_network_with_spec_result(spec_json).await;
    (tracker, resp.is_ok())
}

async fn apply_network_with_spec_result(
    spec_json: &str,
) -> (
    NetworkPolicyTracker,
    Result<Response<proto::AckResponse>, Status>,
) {
    let dir = tempfile::tempdir().unwrap();
    let nwd_socket = dir.path().join("nwd.sock");
    let tracker = NetworkPolicyTracker::default();

    {
        let tracker = tracker.clone();
        let uds = tokio::net::UnixListener::bind(&nwd_socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                        MockNetworkPolicyNwd {
                            tracker,
                            firewall_failure: Arc::new(std::sync::Mutex::new(None)),
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    // No startup race: the Unix listener is bound (listen() done)
    // before the server task is spawned, so connect() succeeds via
    // the kernel backlog even before the task accepts.

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
        std::path::PathBuf::from("/run/chv/stord/api.sock"),
        nwd_socket,
        None,
        dir.path().to_path_buf(),
    );

    let req = proto::ApplyNetworkDesiredStateRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        network_id: "net-1".to_string(),
        fragment: Some(proto::DesiredStateFragment {
            id: "net-1".to_string(),
            kind: "network".to_string(),
            generation: "1".to_string(),
            spec_json: spec_json.as_bytes().to_vec(),
            policy_json: vec![],
            updated_at: "".to_string(),
            updated_by: "".to_string(),
        }),
    };
    let resp = proto::reconcile_service_server::ReconcileService::apply_network_desired_state(
        &server,
        Request::new(req),
    )
    .await;
    (tracker, resp)
}

fn assert_no_network_policy_side_effects(tracker: &NetworkPolicyTracker) {
    assert!(
        tracker.ensured_networks.lock().unwrap().is_empty(),
        "malformed MTU must not call nwd ensure_network_topology"
    );
    assert!(
        tracker.topology_mtus.lock().unwrap().is_empty(),
        "malformed MTU must not reach topology MTU propagation"
    );
    assert!(
        tracker.dhcp_mtus.lock().unwrap().is_empty(),
        "malformed MTU must not call nwd ensure_dhcp_scope"
    );
    assert!(
        tracker.firewall_calls.lock().unwrap().is_empty(),
        "malformed MTU must not dispatch network policies"
    );
}

#[tokio::test]
async fn apply_network_desired_state_does_not_dispatch_empty_firewall_ruleset() {
    // #360 pin: a semantically empty firewall_rules in the legacy
    // apply_network_desired_state path must NOT reach nwd's
    // set_firewall_policy — nwd's engine engages default-deny even for
    // an empty ruleset, which would cut the network's guests off
    // entirely (including DHCP). The topology ensure is asserted
    // alongside so the skip can never pass vacuously (e.g. because the
    // RPC aborted before reaching nwd).
    let (tracker, acked) = apply_network_with_rules("[]").await;
    assert!(acked);
    // The RPC reached nwd and ensured net-1's topology...
    assert_eq!(
        tracker.ensured_networks.lock().unwrap().as_slice(),
        ["net-1"]
    );
    // ...but no firewall policy was dispatched for it.
    assert!(
        tracker.firewall_calls.lock().unwrap().is_empty(),
        "an empty ruleset must never be dispatched to nwd's set_firewall_policy"
    );
}

#[tokio::test]
async fn apply_network_desired_state_still_dispatches_non_empty_firewall_ruleset() {
    // The #360 guard must not over-fire: a real ruleset keeps flowing
    // to nwd byte-identically (same network, same serialized policy).
    let rules = r#"[{"direction":"ingress","action":"accept","protocol":"icmp"}]"#;
    let (tracker, acked) = apply_network_with_rules(rules).await;
    assert!(acked);
    assert_eq!(
        tracker.ensured_networks.lock().unwrap().as_slice(),
        ["net-1"]
    );
    let firewall_calls = tracker.firewall_calls.lock().unwrap();
    assert_eq!(
        firewall_calls.len(),
        1,
        "a non-empty ruleset must still be dispatched exactly once"
    );
    assert_eq!(firewall_calls[0].0, "net-1");
    assert_eq!(
        firewall_calls[0].1,
        serde_json::to_vec(&serde_json::json!([{
            "direction": "ingress",
            "action": "accept",
            "protocol": "icmp"
        }]))
        .unwrap()
    );
}

#[tokio::test]
async fn apply_network_desired_state_propagates_fragment_mtu_to_topology_and_dhcp() {
    let spec = r#"{
        "cidr":"10.0.0.0/24",
        "mtu":1400,
        "dhcp_enabled":true,
        "dhcp_scope":{
            "range_start":"10.0.0.50",
            "range_end":"10.0.0.100",
            "dns_servers":["1.1.1.1"]
        }
    }"#;
    let (tracker, acked) = apply_network_with_spec(spec).await;
    assert!(acked);
    assert_eq!(
        tracker.topology_mtus.lock().unwrap().as_slice(),
        [("net-1".to_string(), 1400)],
        "TopologySpec.mtu must carry the fragment network MTU"
    );
    assert_eq!(
        tracker.dhcp_mtus.lock().unwrap().as_slice(),
        [("net-1".to_string(), 1400)],
        "DhcpScope.mtu must carry the effective network MTU, not 0"
    );

    // A fragment without an explicit MTU leaves both the topology and
    // DHCP scope unspecified on the wire (0) so nwd resolves the same
    // effective MTU (default 1500, or the fabric tenant MTU).
    let spec = r#"{
        "cidr":"10.0.0.0/24",
        "dhcp_enabled":true,
        "dhcp_scope":{
            "range_start":"10.0.0.50",
            "range_end":"10.0.0.100",
            "dns_servers":["1.1.1.1"]
        }
    }"#;
    let (tracker, acked) = apply_network_with_spec(spec).await;
    assert!(acked);
    assert_eq!(
        tracker.topology_mtus.lock().unwrap().as_slice(),
        [("net-1".to_string(), 0)]
    );
    assert_eq!(
        tracker.dhcp_mtus.lock().unwrap().as_slice(),
        [("net-1".to_string(), 0)],
        "unspecified fragment MTU must let nwd resolve the effective MTU"
    );
}

#[tokio::test]
async fn apply_network_desired_state_rejects_malformed_fragment_mtu_before_nwd() {
    for raw_mtu in ["4294968696", "\"1400\""] {
        let spec = format!(
            r#"{{"cidr":"10.0.0.0/24","mtu":{raw_mtu},"dhcp_enabled":true,"dhcp_scope":{{"range_start":"10.0.0.50","range_end":"10.0.0.100","dns_servers":["1.1.1.1"]}}}}"#
        );
        let (tracker, result) = apply_network_with_spec_result(&spec).await;
        let error = result.expect_err("malformed fragment MTU must fail closed");
        assert_eq!(error.code(), tonic::Code::InvalidArgument, "{error}");
        assert!(error.message().contains("network.mtu"), "{error}");
        assert_no_network_policy_side_effects(&tracker);
    }
}

#[tokio::test]
async fn start_and_restart_network_reject_malformed_fragment_mtu_before_nwd() {
    for raw_mtu in ["4294968696", "\"1400\""] {
        let spec = format!(
            r#"{{"cidr":"10.0.0.0/24","mtu":{raw_mtu},"dhcp_enabled":true,"dhcp_scope":{{"range_start":"10.0.0.50","range_end":"10.0.0.100","dns_servers":["1.1.1.1"]}}}}"#
        );
        let (_dir, tracker, server) = policy_carrier_harness(false, None).await;
        store_network_fragment(&server, "net-1", &spec).await;

        let error = proto::lifecycle_service_server::LifecycleService::start_network(
            &server,
            Request::new(proto::StartNetworkRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                network_id: "net-1".to_string(),
            }),
        )
        .await
        .expect_err("start_network must refuse a malformed fragment MTU");
        assert_eq!(error.code(), tonic::Code::InvalidArgument, "{error}");
        assert!(error.message().contains("network.mtu"), "{error}");
        assert_no_network_policy_side_effects(&tracker);

        let error = proto::lifecycle_service_server::LifecycleService::restart_network(
            &server,
            Request::new(proto::RestartNetworkRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                network_id: "net-1".to_string(),
            }),
        )
        .await
        .expect_err("restart_network must refuse a malformed fragment MTU");
        assert_eq!(error.code(), tonic::Code::InvalidArgument, "{error}");
        assert!(error.message().contains("network.mtu"), "{error}");
        assert_no_network_policy_side_effects(&tracker);
    }
}

#[tokio::test]
async fn update_overlay_default_tenant_mtu_feeds_legacy_network_dhcp_as_1380() {
    let dir = tempfile::tempdir().unwrap();
    let nwd_socket = dir.path().join("nwd.sock");
    let tracker = NetworkPolicyTracker::default();
    {
        let tracker = tracker.clone();
        let uds = tokio::net::UnixListener::bind(&nwd_socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                        MockNetworkPolicyNwd {
                            tracker,
                            firewall_failure: Arc::new(std::sync::Mutex::new(None)),
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    cache.store_fragment(
        "network",
        "net-1",
        crate::cache::DesiredStateFragment {
            id: "net-1".to_string(),
            kind: "network".to_string(),
            generation: "1".to_string(),
            spec_json: br#"{"cidr":"10.0.0.0/24","dhcp_enabled":true,"dhcp_scope":{"range_start":"10.0.0.50","range_end":"10.0.0.100","dns_servers":["1.1.1.1"]}}"#.to_vec(),
            policy_json: Vec::new(),
            updated_at: String::new(),
            updated_by: String::new(),
        },
    );
    cache.store_fragment(
        "vm",
        "vm-1",
        crate::cache::DesiredStateFragment {
            id: "vm-1".to_string(),
            kind: "vm".to_string(),
            generation: "1".to_string(),
            spec_json: br#"{"name":"vm-1","nics":[{"network_id":"net-1","mac_address":"02:00:00:00:00:01","ip_address":"10.0.0.10"}]}"#.to_vec(),
            policy_json: Vec::new(),
            updated_at: String::new(),
            updated_by: String::new(),
        },
    );
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
        std::path::PathBuf::from("/run/chv/stord/api.sock"),
        nwd_socket,
        None,
        dir.path().to_path_buf(),
    );

    let resp = proto::lifecycle_service_server::LifecycleService::update_overlay(
        &server,
        Request::new(proto::UpdateOverlayRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            network_id: "net-1".to_string(),
            vni: 42,
            vtep_endpoints: vec![],
            fdb_entries: vec![],
            fabric: Some(proto::FabricPlan {
                fabric_domain_id: "fabric-1".to_string(),
                local_host_id: "node-1".to_string(),
                local_fabric_ip: "100.100.0.1".to_string(),
                tenant_mtu: 0,
                fabric_mtu: 1440,
                binding_generation: 1,
                plan_generation: 1,
                peers: vec![],
            }),
        }),
    )
    .await;
    assert!(resp.is_ok(), "{resp:?}");

    let updated_spec = {
        let cache = server.cache.lock().await;
        let fragment = cache.get_fragment("network", "net-1").unwrap();
        let network: serde_json::Value = serde_json::from_slice(&fragment.spec_json).unwrap();
        assert_eq!(network["mtu"], serde_json::json!(1380), "{network}");
        fragment.spec_json.clone()
    };
    let apply = proto::reconcile_service_server::ReconcileService::apply_network_desired_state(
        &server,
        Request::new(proto::ApplyNetworkDesiredStateRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            network_id: "net-1".to_string(),
            fragment: Some(proto::DesiredStateFragment {
                id: "net-1".to_string(),
                kind: "network".to_string(),
                generation: "1".to_string(),
                spec_json: updated_spec,
                policy_json: vec![],
                updated_at: "".to_string(),
                updated_by: "".to_string(),
            }),
        }),
    )
    .await;
    assert!(apply.is_ok(), "{apply:?}");
    assert_eq!(
        tracker.topology_mtus.lock().unwrap().as_slice(),
        [("net-1".to_string(), 1380)],
        "legacy apply must carry the resolved nwd default, not stale 0/1500"
    );
    assert_eq!(
        tracker.dhcp_mtus.lock().unwrap().as_slice(),
        [("net-1".to_string(), 1380)],
        "legacy DHCP scope must advertise the same 1380 MTU as the datapath"
    );
}

/// Drives the #355 carrier (`apply_network_policy`) against a
/// recording mock nwd and returns the tracker plus the raw tonic
/// result, so tests can pin both the applied bytes and the
/// boundary failures. `core_managed` constructs the server with a
/// (disconnected) core authority — the M2.2b carve-out pin: unlike
/// every sibling nwd-side-effect RPC, the policy carrier must NOT
/// refuse in core-managed mode.
async fn apply_network_policy_with_rules(
    firewall_rules: &[u8],
    core_managed: bool,
    nwd_rejects_with: Option<(String, String)>,
) -> (
    NetworkPolicyTracker,
    Result<Response<proto::AckResponse>, Status>,
) {
    let (_dir, tracker, server) = policy_carrier_harness(core_managed, nwd_rejects_with).await;
    let result = drive_apply_network_policy(&server, firewall_rules, "7").await;
    (tracker, result)
}

/// Builds the #355 PR 3 carrier harness: a recording mock nwd on a
/// temp socket plus an AgentServer wired to it. The DP7 fence tests
/// reuse the SAME server across multiple requests — the fence is
/// server state. The returned `TempDir` owns the socket; bind it
/// (`_dir`) for the test's duration.
async fn policy_carrier_harness(
    core_managed: bool,
    nwd_rejects_with: Option<(String, String)>,
) -> (tempfile::TempDir, NetworkPolicyTracker, AgentServer) {
    let dir = tempfile::tempdir().unwrap();
    let nwd_socket = dir.path().join("nwd.sock");
    let tracker = NetworkPolicyTracker::default();

    {
        let tracker = tracker.clone();
        let uds = tokio::net::UnixListener::bind(&nwd_socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                        MockNetworkPolicyNwd {
                            tracker,
                            firewall_failure: Arc::new(std::sync::Mutex::new(nwd_rejects_with)),
                        },
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let mut server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
        std::path::PathBuf::from("/run/chv/stord/api.sock"),
        nwd_socket,
        None,
        dir.path().to_path_buf(),
    );
    if core_managed {
        server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
    }
    (dir, tracker, server)
}

/// One `apply_network_policy` request against `server`, with a
/// controllable DP7 generation (`desired_state_version`).
async fn drive_apply_network_policy(
    server: &AgentServer,
    firewall_rules: &[u8],
    generation: &str,
) -> Result<Response<proto::AckResponse>, Status> {
    let req = proto::ApplyNetworkPolicyRequest {
        meta: Some(test_meta(generation)),
        node_id: "node-1".to_string(),
        network_id: "net-1".to_string(),
        policy_json: firewall_rules.to_vec(),
    };
    proto::lifecycle_service_server::LifecycleService::apply_network_policy(
        server,
        Request::new(req),
    )
    .await
}

#[tokio::test]
async fn apply_network_policy_applies_non_empty_ruleset() {
    // #355 PR 1 pin: the carrier threads the stored ruleset to
    // nwd's set_firewall_policy byte-identically, on the network
    // the request names.
    let rules = br#"[{"direction":"ingress","action":"accept","protocol":"icmp"}]"#;
    let (tracker, result) = apply_network_policy_with_rules(rules, false, None).await;
    let resp = result.expect("a valid ruleset must ack");
    let result_meta = resp.into_inner().result.expect("ack carries result meta");
    assert_eq!(result_meta.status, "ok");
    assert_eq!(result_meta.human_summary, "network policy applied");
    let firewall_calls = tracker.firewall_calls.lock().unwrap();
    assert_eq!(firewall_calls.len(), 1);
    assert_eq!(firewall_calls[0].0, "net-1");
    assert_eq!(firewall_calls[0].1, rules.to_vec());
}

#[tokio::test]
async fn apply_network_policy_applies_the_dp4_baseline_for_empty_rulesets() {
    // DP4 (ruled 2026-10-08, #355 PR 3): `[]` is no longer a skip —
    // it means "no user rules" and the shared BASELINE (DHCP
    // UDP 67/68, DNS UDP/TCP 53) applies on top of default-deny,
    // replacing the #360 never-apply cutoff. The applied bytes are
    // the shared module's baseline verbatim, so every producer
    // (orchestrator arm, direct RPC caller) feeds nwd the same
    // policy.
    let (tracker, result) = apply_network_policy_with_rules(b"[]", false, None).await;
    let resp = result.expect("an empty ruleset must still ack ok (baseline, not a failure)");
    let result_meta = resp.into_inner().result.expect("ack carries result meta");
    assert_eq!(result_meta.status, "ok");
    assert_eq!(result_meta.human_summary, "network policy applied");
    let baseline = chv_common::firewall::baseline_policy_json();
    let firewall_calls = tracker.firewall_calls.lock().unwrap();
    assert_eq!(
        firewall_calls.len(),
        1,
        "an empty ruleset dispatches the baseline to nwd"
    );
    assert_eq!(firewall_calls[0].0, "net-1");
    assert_eq!(
        firewall_calls[0].1,
        baseline.into_bytes(),
        "the applied bytes are the shared DP4 baseline verbatim"
    );
}

#[tokio::test]
async fn apply_network_policy_noops_stale_generations() {
    // DP7 (#355 PR 3): a dispatch whose generation is BELOW the
    // last applied generation for the network is an idempotent
    // no-op — an out-of-order fan-out result or an older
    // operation's retry must never regress a newer policy. The
    // generation is compared NUMERICALLY (never string-wise).
    let (_dir, tracker, server) = policy_carrier_harness(false, None).await;
    let rules = br#"[{"direction":"inbound","action":"accept","protocol":"icmp"}]"#;

    // Generation 10 applies (fresh fence).
    let resp = drive_apply_network_policy(&server, rules, "10")
        .await
        .expect("generation 10 must apply");
    assert_eq!(
        resp.into_inner().result.unwrap().human_summary,
        "network policy applied"
    );

    // Generation 9 — numerically lower, LEXICOGRAPHICALLY higher
    // ("9" > "10" as a string) — must no-op without touching nwd.
    let resp = drive_apply_network_policy(&server, rules, "9")
        .await
        .expect("a stale dispatch acks ok (idempotent no-op, not a failure)");
    let meta = resp.into_inner().result.unwrap();
    assert_eq!(meta.status, "ok");
    assert!(
        meta.human_summary.contains("stale"),
        "the ack names the fence: {}",
        meta.human_summary
    );

    // Generation 10 again (equal) re-applies idempotently (nwd's
    // apply is idempotent; the fence only blocks REGRESSION).
    let resp = drive_apply_network_policy(&server, rules, "10")
        .await
        .expect("an equal generation re-applies");
    assert_eq!(
        resp.into_inner().result.unwrap().human_summary,
        "network policy applied"
    );

    // Generation 11 applies (advance).
    let resp = drive_apply_network_policy(&server, rules, "11")
        .await
        .expect("a newer generation applies");
    assert_eq!(
        resp.into_inner().result.unwrap().human_summary,
        "network policy applied"
    );

    let firewall_calls = tracker.firewall_calls.lock().unwrap();
    assert_eq!(
        firewall_calls.len(),
        3,
        "exactly the non-stale dispatches reached nwd (10, 10, 11): {firewall_calls:?}"
    );
}

#[tokio::test]
async fn apply_network_policy_concurrent_dispatches_cannot_regress_the_fence() {
    // The round-1 fold's raison d'être, pinned: two concurrent
    // dispatches to the SAME network both read the old fence mark
    // (the guard lock is dropped across the awaited nwd apply), so
    // a plain insert would let whichever apply finishes LAST —
    // possibly the older generation — rewrite the high-water mark.
    // The advance is monotonic (strictly-bigger only): whichever
    // order the applies complete in, the fence ends at the max.
    let (_dir, tracker, server) = policy_carrier_harness(false, None).await;
    let rules = br#"[{"direction":"inbound","action":"accept","protocol":"icmp"}]"#;

    let (newer, older) = tokio::join!(
        drive_apply_network_policy(&server, rules, "8"),
        drive_apply_network_policy(&server, rules, "7"),
    );
    newer.expect("the newer generation applies");
    older.expect("the concurrent older dispatch acks (applies or no-ops, never fails)");

    // Whichever landed, a subsequent stale dispatch must no-op:
    // the fence must read 8, never 7.
    let resp = drive_apply_network_policy(&server, rules, "7")
        .await
        .expect("the stale re-dispatch acks ok");
    let meta = resp.into_inner().result.unwrap();
    assert_eq!(meta.status, "ok");
    assert!(
        meta.human_summary.contains("stale"),
        "generation 7 must be fenced out (the high-water mark is 8, not 7): {}",
        meta.human_summary
    );
    assert!(
        tracker.firewall_calls.lock().unwrap().len() <= 3,
        "sanity: at most the two concurrent applies plus the fenced no-op's zero"
    );
}

#[tokio::test]
async fn apply_network_policy_failed_apply_does_not_advance_the_fence() {
    // DP7's failure half: the fence advances ONLY on a successful
    // nwd apply. A refused generation 10 must not block a
    // subsequent generation 9 (which still matches the last
    // applied state) — the refusal surfaces, the fence stays.
    let (_dir, tracker, server) = policy_carrier_harness(
        false,
        Some((
            "policy_engine_failure".to_string(),
            "engine refused".to_string(),
        )),
    )
    .await;
    let rules = br#"[{"direction":"inbound","action":"accept","protocol":"icmp"}]"#;

    let err = drive_apply_network_policy(&server, rules, "10")
        .await
        .expect_err("the nwd refusal must surface (never a false ack)");
    assert_eq!(err.code(), tonic::Code::Internal);

    // Generation 9 still applies: the failed 10 never became the
    // fence.
    let resp = drive_apply_network_policy(&server, rules, "9")
        .await
        .expect("generation 9 applies after 10's refusal");
    assert_eq!(
        resp.into_inner().result.unwrap().human_summary,
        "network policy applied"
    );
    // Both calls reached nwd (the mock records the refused one
    // too); the pin is the FENCE behavior, not the call count.
    assert_eq!(
        tracker.firewall_calls.lock().unwrap().len(),
        2,
        "the refused generation-10 apply and the successful generation-9 apply"
    );
}

#[tokio::test]
async fn apply_network_policy_rejects_non_numeric_generation() {
    // DP7 fail-closed: `desired_state_version` must parse as a
    // numeric generation — the carrier sends the NDS generation.
    // A non-numeric version is a buggy peer and gets an
    // invalid_argument BEFORE any nwd call (never a string
    // comparison, never a silent apply).
    let (_dir, tracker, server) = policy_carrier_harness(false, None).await;
    let err = drive_apply_network_policy(&server, b"[]", "policy-abc")
        .await
        .expect_err("a non-numeric generation must fail closed");
    assert_eq!(err.code(), tonic::Code::InvalidArgument);
    assert!(
        tracker.firewall_calls.lock().unwrap().is_empty(),
        "a rejected generation must never reach nwd"
    );
}

#[tokio::test]
async fn apply_network_policy_rejects_unsafe_network_ids() {
    // The network id becomes the nft table name: a non-safe id must
    // fail closed at the node boundary before any nwd call.
    let dir = tempfile::tempdir().unwrap();
    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
        std::path::PathBuf::from("/run/chv/stord/api.sock"),
        std::path::PathBuf::from("/nonexistent/nwd.sock"),
        None,
        dir.path().to_path_buf(),
    );
    let req = proto::ApplyNetworkPolicyRequest {
        meta: Some(test_meta("7")),
        node_id: "node-1".to_string(),
        network_id: "../../escape".to_string(),
        policy_json: b"[]".to_vec(),
    };
    let err = proto::lifecycle_service_server::LifecycleService::apply_network_policy(
        &server,
        Request::new(req),
    )
    .await
    .expect_err("an unsafe network id must be rejected");
    assert_eq!(err.code(), tonic::Code::InvalidArgument);
}

#[tokio::test]
async fn apply_network_policy_rejects_malformed_policy_json() {
    // Fail closed BEFORE nwd (the M4.4 N7 class): malformed bytes
    // get an invalid_argument, never a silent drop or a pass-through.
    let (tracker, result) = apply_network_policy_with_rules(b"not json at all", false, None).await;
    let err = result.expect_err("malformed policy_json must fail closed");
    assert_eq!(err.code(), tonic::Code::InvalidArgument);
    assert!(
        tracker.firewall_calls.lock().unwrap().is_empty(),
        "malformed policy bytes must never reach nwd"
    );
}

#[tokio::test]
async fn apply_network_policy_accepted_in_core_managed_mode() {
    // THE #355 M2.2b carve-out pin: with a core authority attached,
    // the policy carrier still applies — unlike every sibling
    // nwd-side-effect RPC (apply_network_desired_state,
    // create/delete_volume), which refuse with `unimplemented`.
    // Policy application already runs behind Core at VM attach; if
    // this test ever fails with `unsupported in core-managed mode`,
    // the deployed-mode dispatch leg is dead.
    let rules = br#"[{"direction":"ingress","action":"accept","protocol":"icmp"}]"#;
    let (tracker, result) = apply_network_policy_with_rules(rules, true, None).await;
    let resp = result.expect(
        "apply_network_policy must NOT refuse in core-managed mode (the #355 M2.2b carve-out)",
    );
    let result_meta = resp.into_inner().result.expect("ack carries result meta");
    assert_eq!(result_meta.status, "ok");
    let firewall_calls = tracker.firewall_calls.lock().unwrap();
    assert_eq!(firewall_calls.len(), 1);
    assert_eq!(firewall_calls[0].1, rules.to_vec());
}

#[tokio::test]
async fn apply_network_policy_surfaces_nwd_rejection() {
    // #355 PR 1 review fold (the MUST-FIX): nwd reports semantic
    // refusals as a gRPC Ok wrapping an err_result — the
    // unreachable-topology `NotFound` shape here, exactly what a
    // stale target-set resolution (a VM placed but never
    // materialized, a topology torn down at last-detach) produces.
    // The carrier must FAIL the operation with the refusal
    // surfaced, never ack a false success — the #355 lie in task
    // form. The tracker proves the call reached nwd, so this
    // cannot pass vacuously.
    let rules = br#"[{"direction":"ingress","action":"accept","protocol":"icmp"}]"#;
    let (tracker, result) = apply_network_policy_with_rules(
        rules,
        false,
        Some((
            "NotFound".to_string(),
            "no topology for network net-1".to_string(),
        )),
    )
    .await;
    let err = result.expect_err("an nwd err_result must fail the carrier, not ack ok");
    assert_eq!(err.code(), tonic::Code::Internal);
    assert!(
        err.message().contains("NotFound"),
        "the nwd error code must ride the failure: {}",
        err.message()
    );
    assert!(
        err.message().contains("no topology for network net-1"),
        "the nwd human summary must ride the failure: {}",
        err.message()
    );
    // The apply reached nwd (the refusal is nwd's, not a
    // pre-flight abort)...
    let firewall_calls = tracker.firewall_calls.lock().unwrap();
    assert_eq!(firewall_calls.len(), 1);
    assert_eq!(firewall_calls[0].1, rules.to_vec());
}

#[tokio::test]
async fn pause_and_resume_node_scheduling() {
    let server = test_server();
    let pause_req = proto::PauseNodeSchedulingRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
    };
    let resp = proto::lifecycle_service_server::LifecycleService::pause_node_scheduling(
        &server,
        Request::new(pause_req),
    )
    .await;
    assert!(resp.is_ok());
    assert_eq!(server.cache.lock().await.node_state, "Degraded");

    let resume_req = proto::ResumeNodeSchedulingRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
    };
    let resp = proto::lifecycle_service_server::LifecycleService::resume_node_scheduling(
        &server,
        Request::new(resume_req),
    )
    .await;
    assert!(resp.is_ok());
    assert_eq!(server.cache.lock().await.node_state, "TenantReady");
}

#[tokio::test]
async fn drain_node_transitions_state() {
    let server = test_server();
    let req = proto::DrainNodeRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        allow_workload_stop: false,
    };
    let resp =
        proto::lifecycle_service_server::LifecycleService::drain_node(&server, Request::new(req))
            .await;
    assert!(resp.is_ok());
    assert_eq!(server.cache.lock().await.node_state, "Draining");
}

#[tokio::test]
async fn enter_and_exit_maintenance() {
    let server = test_server();
    let enter_req = proto::EnterMaintenanceRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        reason: "".to_string(),
        force: false,
    };
    let resp = proto::lifecycle_service_server::LifecycleService::enter_maintenance(
        &server,
        Request::new(enter_req),
    )
    .await;
    assert!(resp.is_ok());
    assert_eq!(server.cache.lock().await.node_state, "Maintenance");

    let exit_req = proto::ExitMaintenanceRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
    };
    let resp = proto::lifecycle_service_server::LifecycleService::exit_maintenance(
        &server,
        Request::new(exit_req),
    )
    .await;
    assert!(resp.is_ok());
    assert_eq!(server.cache.lock().await.node_state, "Bootstrapping");
}

/// Disposition classes for the Row 8/9 legacy-authority retirement audit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EffectorClass {
    FailClosedLegacyOnly,
    CoreRouted,
    SharedCarveOut,
    CoreExecutorUnsupported,
    CoreOnlyInverseGate,
    ObservationSurface,
    ControlPlaneOnly,
}

const FAIL_CLOSED_DECISION: &str = "fail closed gRPC unimplemented in core-managed; legacy handler retained pending Core replacement or explicit unsupported caller retirement";
const FAIL_CLOSED_EVIDENCE: &str = "core_managed_legacy_effectors_fail_closed";
const CORE_ROUTED_DECISION: &str =
    "core-routed in core-managed for its qualified slice; legacy implementation retained";
const CORE_ROUTED_EVIDENCE: &str = "core_managed_routed_lifecycle_is_not_unimplemented";

/// One executable source of truth for the Row 8/9 disposition matrix
/// mirrored in `docs/specs/ops/legacy-authority-retirement.md`. Adding an
/// agent-served RPC requires classifying it here (or adding it to the
/// explicit out-of-scope allowlist in the completeness test) and in
/// `invoke`; the tests below fail on duplicate/missing metadata, a changed
/// class count, an unclassified proto RPC, or a missing evidence test.
macro_rules! row89_effectors {
    ($( $variant:ident => ($name:expr, $row:expr, $surface:expr, $class:ident, $decision:expr, $evidence:expr) ),* $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum Row89Effector {
            $($variant,)*
        }

        impl Row89Effector {
            const ALL: &'static [Self] = &[$(Self::$variant,)*];

            const fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)*
                }
            }

            const fn row(self) -> &'static str {
                match self {
                    $(Self::$variant => $row,)*
                }
            }

            const fn surface(self) -> &'static str {
                match self {
                    $(Self::$variant => $surface,)*
                }
            }

            const fn class(self) -> EffectorClass {
                match self {
                    $(Self::$variant => EffectorClass::$class,)*
                }
            }

            const fn decision(self) -> &'static str {
                match self {
                    $(Self::$variant => $decision,)*
                }
            }

            const fn evidence(self) -> &'static str {
                match self {
                    $(Self::$variant => $evidence,)*
                }
            }
        }
    };
}

row89_effectors! {
    // Row 8/9 legacy-only gRPC effectors (14): fail closed in core-managed.
    ApplyNodeDesiredState => ("apply_node_desired_state", "9", "grpc-reconcile", FailClosedLegacyOnly, FAIL_CLOSED_DECISION, FAIL_CLOSED_EVIDENCE),
    ApplyVolumeDesiredState => ("apply_volume_desired_state", "9", "grpc-reconcile", FailClosedLegacyOnly, FAIL_CLOSED_DECISION, FAIL_CLOSED_EVIDENCE),
    ApplyNetworkDesiredState => ("apply_network_desired_state", "8", "grpc-reconcile", FailClosedLegacyOnly, FAIL_CLOSED_DECISION, FAIL_CLOSED_EVIDENCE),
    PowerButtonVm => ("power_button_vm", "9", "grpc-lifecycle", FailClosedLegacyOnly, FAIL_CLOSED_DECISION, FAIL_CLOSED_EVIDENCE),
    AddDisk => ("add_disk", "9", "grpc-lifecycle", FailClosedLegacyOnly, FAIL_CLOSED_DECISION, FAIL_CLOSED_EVIDENCE),
    RemoveDevice => ("remove_device", "8", "grpc-lifecycle", FailClosedLegacyOnly, FAIL_CLOSED_DECISION, FAIL_CLOSED_EVIDENCE),
    AddNet => ("add_net", "8", "grpc-lifecycle", FailClosedLegacyOnly, FAIL_CLOSED_DECISION, FAIL_CLOSED_EVIDENCE),
    ResizeDisk => ("resize_disk", "9", "grpc-lifecycle", FailClosedLegacyOnly, FAIL_CLOSED_DECISION, FAIL_CLOSED_EVIDENCE),
    CoredumpVm => ("coredump_vm", "9", "grpc-lifecycle", FailClosedLegacyOnly, FAIL_CLOSED_DECISION, FAIL_CLOSED_EVIDENCE),
    StartNetwork => ("start_network", "8", "grpc-lifecycle", FailClosedLegacyOnly, FAIL_CLOSED_DECISION, FAIL_CLOSED_EVIDENCE),
    StopNetwork => ("stop_network", "8", "grpc-lifecycle", FailClosedLegacyOnly, FAIL_CLOSED_DECISION, FAIL_CLOSED_EVIDENCE),
    RestartNetwork => ("restart_network", "8", "grpc-lifecycle", FailClosedLegacyOnly, FAIL_CLOSED_DECISION, FAIL_CLOSED_EVIDENCE),
    UpdateOverlay => ("update_overlay", "9", "grpc-lifecycle", FailClosedLegacyOnly, FAIL_CLOSED_DECISION, FAIL_CLOSED_EVIDENCE),
    SendGratuitousArp => ("send_gratuitous_arp", "9", "grpc-lifecycle", FailClosedLegacyOnly, FAIL_CLOSED_DECISION, FAIL_CLOSED_EVIDENCE),

    // Core-routed compatibility handlers (29), including Row 9 pause/resume
    // and the P7-4 shared-storage migration/cancel lanes.
    MigrateVm => ("migrate_vm", "5", "grpc-lifecycle", CoreRouted, "core-routed in core-managed for shared-storage memory migration (P7-4); destination ACK waits for durable receiver_ready_at, replays the durable URL, and fails closed on refused/rolled-back/NeedsAttention records; missing authority/unknown mode fail closed, explicit legacy mode retained", "core_managed_migrate_vm_routes_source_and_destination_to_core"),
    CancelMigration => ("cancel_migration", "9", "grpc-migration-control", CoreRouted, "core-routed in core-managed as journaled cancellation control (P7-4); not_tracked for absent/terminal targets, bounded stop-confirmed cancelled only pre-send, UNAVAILABLE post-boundary/timeout without false confirmation; never signals the legacy task registry; missing authority fails closed, explicit legacy mode retained", "core_managed_cancel_migration_journals_control_without_legacy_registry"),
    ApplyVmDesiredState => ("apply_vm_desired_state", "baseline/7", "grpc-reconcile", CoreRouted, "core-routed in core-managed: generation 1 is baseline VM create, generation ≥ 2 is Row 7 UpdateVm (compute and/or operator metadata); legacy implementation retained", CORE_ROUTED_EVIDENCE),
    CreateVm => ("create_vm", "baseline", "grpc-lifecycle", CoreRouted, CORE_ROUTED_DECISION, CORE_ROUTED_EVIDENCE),
    CreateVolume => ("create_volume", "1", "grpc-lifecycle", CoreRouted, CORE_ROUTED_DECISION, CORE_ROUTED_EVIDENCE),
    DeleteVolume => ("delete_volume", "2", "grpc-lifecycle", CoreRouted, CORE_ROUTED_DECISION, CORE_ROUTED_EVIDENCE),
    StartVm => ("start_vm", "baseline", "grpc-lifecycle", CoreRouted, CORE_ROUTED_DECISION, CORE_ROUTED_EVIDENCE),
    StopVm => ("stop_vm", "baseline", "grpc-lifecycle", CoreRouted, CORE_ROUTED_DECISION, CORE_ROUTED_EVIDENCE),
    RebootVm => ("reboot_vm", "baseline", "grpc-lifecycle", CoreRouted, CORE_ROUTED_DECISION, CORE_ROUTED_EVIDENCE),
    DeleteVm => ("delete_vm", "baseline", "grpc-lifecycle", CoreRouted, CORE_ROUTED_DECISION, CORE_ROUTED_EVIDENCE),
    ResizeVm => ("resize_vm", "7", "grpc-lifecycle", CoreRouted, CORE_ROUTED_DECISION, CORE_ROUTED_EVIDENCE),
    PauseVm => ("pause_vm", "9", "grpc-lifecycle", CoreRouted, "Core-journaled PauseVm via additive migration 0014; execution-acked replay; no GetOperationStatus kind mapping; legacy handler retained", "core_managed_pause_and_resume_ack_wait_for_terminal_outcome"),
    ResumeVm => ("resume_vm", "9", "grpc-lifecycle", CoreRouted, "Core-journaled ResumeVm via additive migration 0014 with non-clearing resume fence authorization; execution-acked replay; no GetOperationStatus kind mapping; legacy handler retained", "core_managed_pause_and_resume_ack_wait_for_terminal_outcome"),
    AttachVolume => ("attach_volume", "E07", "grpc-lifecycle", CoreRouted, CORE_ROUTED_DECISION, CORE_ROUTED_EVIDENCE),
    DetachVolume => ("detach_volume", "E07", "grpc-lifecycle", CoreRouted, CORE_ROUTED_DECISION, CORE_ROUTED_EVIDENCE),
    ResizeVolume => ("resize_volume", "16", "grpc-lifecycle", CoreRouted, CORE_ROUTED_DECISION, CORE_ROUTED_EVIDENCE),
    SnapshotVolume => ("snapshot_volume", "E04", "grpc-lifecycle", CoreRouted, CORE_ROUTED_DECISION, CORE_ROUTED_EVIDENCE),
    RestoreVolume => ("restore_volume", "3", "grpc-lifecycle", CoreRouted, "core-routed for the qualified local detached raw slice (row 3); unqualified cases fail closed before side effects; legacy handler retained", CORE_ROUTED_EVIDENCE),
    DeleteVolumeSnapshot => ("delete_volume_snapshot", "17", "grpc-lifecycle", CoreRouted, CORE_ROUTED_DECISION, CORE_ROUTED_EVIDENCE),
    CloneVolume => ("clone_volume", "E04", "grpc-lifecycle", CoreRouted, CORE_ROUTED_DECISION, CORE_ROUTED_EVIDENCE),
    SnapshotVm => ("snapshot_vm", "E04", "grpc-lifecycle", CoreRouted, CORE_ROUTED_DECISION, CORE_ROUTED_EVIDENCE),
    RestoreSnapshot => ("restore_snapshot", "4", "grpc-lifecycle", CoreRouted, "core-routed for the narrow stopped-VM artifact slice (row 4); unqualified cases fail closed before side effects; legacy handler retained", CORE_ROUTED_EVIDENCE),
    InjectNmiVm => ("inject_nmi_vm", "9", "grpc-lifecycle", CoreRouted, "Core-journaled InjectNmiVm via additive Core migration 0019; journal-only diagnostic with strict durable desired+observed running refusal codes and GetOperationStatus kind mapping; legacy handler retained with per-VM serialized NodeCache power-evidence gate and typed non-retryable refusals", "core_managed_inject_nmi_vm_routes_to_core_and_waits_for_terminal_outcome"),

    // B1 (#1201): Core-routed stopped-VM network attachment operations.
    AttachNetwork => ("attach_network", "8", "grpc-lifecycle", CoreRouted, "core-routed in core-managed: journaled AttachNetwork executed only for a stopped VM (runtime refuses running with typed Unsupported); legacy AddNet retained", "stopped_vm_network_attach_writes_config_and_nwd_port"),
    DetachNetwork => ("detach_network", "8", "grpc-lifecycle", CoreRouted, "core-routed in core-managed: journaled DetachNetwork executed only for a stopped VM and idempotent when already detached; legacy RemoveDevice retained", "stopped_vm_network_detach_removes_nwd_port_and_config_idempotently"),
    ReplaceNetworkAttachment => ("replace_network_attachment", "8", "grpc-lifecycle", CoreRouted, "core-routed in core-managed: atomic journaled ReplaceNetworkAttachment executed only for a stopped VM; legacy path has no replace carrier", "stopped_vm_network_replace_creates_new_port_before_removing_old"),
    AttachIsoMedia => ("attach_iso_media", "1213", "grpc-lifecycle", CoreRouted, "core-routed in core-managed: stopped-only ISO media (read-only raw disk) attach; legacy path fails closed", "iso_media_and_boot_order_runtime_persist_next_boot_across_restart_without_legacy_calls"),
    DetachIsoMedia => ("detach_iso_media", "1213", "grpc-lifecycle", CoreRouted, "core-routed in core-managed: stopped-only ISO media detach; legacy path fails closed", "iso_media_and_boot_order_runtime_persist_next_boot_across_restart_without_legacy_calls"),
    UpdateBootOrder => ("update_boot_order", "1213", "grpc-lifecycle", CoreRouted, "core-routed in core-managed: stopped-only firmware boot-order hint update; legacy path fails closed", "boot_order_runtime_refuses_non_empty_direct_kernel_but_allows_clear"),

    // Shared carve-outs, inverse gate, observation surface, and control-plane-only action.
    ApplyNetworkPolicy => ("apply_network_policy", "8", "grpc-lifecycle", SharedCarveOut, "accepted in core-managed as shared firewall-policy carrier (#355 M2.2b carve-out); retain", "apply_network_policy_accepted_in_core_managed_mode"),
    // E08 (6): core-managed CP-journaled storage carriers. The CP owns the
    // MigrateVolume operation + volume_migrations journal and volume_lease;
    // the agent relays stord copy/commit/close/reap under that lease and
    // Core models no byte-copy operation kind. NFS is core-managed-only
    // (storage.nfs.enabled is fenced on legacy), so these RPCs must remain
    // reachable in core-managed mode, like the network-policy carrier.
    MigrateVolume => ("migrate_volume", "E08", "grpc-lifecycle", SharedCarveOut, "accepted in core-managed as the CP-journaled offline local->nfs storage carrier (D-E08-1); CP owns the operation row, volume_migrations journal and volume_lease; legacy byte-copy body retained", "core_managed_e08_volume_migration_carrier_is_reachable"),
    GetVolumeMigrationStatus => ("get_volume_migration_status", "E08", "grpc-lifecycle", SharedCarveOut, "accepted in core-managed as the read-only status/progress carrier for the CP-journaled migration; legacy body retained", "core_managed_e08_volume_migration_carrier_is_reachable"),
    CancelVolumeMigration => ("cancel_volume_migration", "E08", "grpc-lifecycle", SharedCarveOut, "accepted in core-managed as the CP-orchestrated copy-cancel carrier; legacy body retained", "core_managed_e08_volume_migration_carrier_is_reachable"),
    CommitVolumeMigration => ("commit_volume_migration", "E08", "grpc-lifecycle", SharedCarveOut, "accepted in core-managed as the CP-orchestrated verified-rename carrier (CP compares digests first); legacy body retained", "core_managed_e08_volume_migration_carrier_is_reachable"),
    CloseVolumeMigration => ("close_volume_migration", "E08", "grpc-lifecycle", SharedCarveOut, "accepted in core-managed as the CP-orchestrated copy-session close carrier; legacy body retained", "core_managed_e08_volume_migration_carrier_is_reachable"),
    DestroyVolumeMigration => ("destroy_volume_migration", "E08", "grpc-lifecycle", SharedCarveOut, "accepted in core-managed as the CP-reaper temp-destroy carrier; legacy body retained", "core_managed_e08_volume_migration_carrier_is_reachable"),
    ResolveInspectRequiredOperation => ("resolve_inspect_required_operation", "gate", "grpc-lifecycle", CoreOnlyInverseGate, "core-managed only; legacy fails closed gRPC unimplemented", "legacy_mode_resolve_inspect_required_fails_closed"),
    GetOperationStatus => ("get_operation_status", "gate", "grpc-lifecycle", ObservationSurface, "legacy succeeds with typed ObservationUnsupported; core reads journal read-only; never gRPC unimplemented", "core_operation_status_legacy_mode_reports_observation_unsupported"),
    RemoveNode => ("remove_node", "gate", "grpc-lifecycle", ControlPlaneOnly, "control-plane lifecycle action; agent always refuses gRPC unimplemented in both modes", "remove_node_is_control_plane_only_in_both_authority_modes"),
}

impl Row89Effector {
    /// Invoke the handler with a degenerate node-targeted request. Every
    /// fail-closed gate runs before request-body effects, so a missing
    /// meta is enough to prove fail-closed routing; for Core-routed
    /// handlers it only proves that request-entry validation is reached
    /// rather than a gate. Dedicated slice tests exercise qualified
    /// payloads and Core submission.
    async fn invoke(self, server: &AgentServer) -> Result<(), Status> {
        macro_rules! request {
            ($req:path) => {{
                let mut request = <$req>::default();
                request.node_id = "node-1".to_string();
                Request::new(request)
            }};
        }
        macro_rules! reconcile {
            ($method:ident, $req:path) => {
                proto::reconcile_service_server::ReconcileService::$method(server, request!($req))
                    .await
                    .map(|_| ())
            };
        }
        macro_rules! lifecycle {
            ($method:ident, $req:path) => {
                proto::lifecycle_service_server::LifecycleService::$method(server, request!($req))
                    .await
                    .map(|_| ())
            };
        }
        match self {
            Self::ApplyNodeDesiredState => reconcile!(
                apply_node_desired_state,
                proto::ApplyNodeDesiredStateRequest
            ),
            Self::ApplyVolumeDesiredState => reconcile!(
                apply_volume_desired_state,
                proto::ApplyVolumeDesiredStateRequest
            ),
            Self::ApplyNetworkDesiredState => reconcile!(
                apply_network_desired_state,
                proto::ApplyNetworkDesiredStateRequest
            ),
            Self::ApplyVmDesiredState => {
                reconcile!(apply_vm_desired_state, proto::ApplyVmDesiredStateRequest)
            }
            Self::PowerButtonVm => lifecycle!(power_button_vm, proto::PowerButtonVmRequest),
            Self::AddDisk => lifecycle!(add_disk, proto::AddDiskRequest),
            Self::RemoveDevice => lifecycle!(remove_device, proto::RemoveDeviceRequest),
            Self::AddNet => lifecycle!(add_net, proto::AddNetRequest),
            Self::AttachNetwork => {
                lifecycle!(attach_network, proto::AttachNetworkRequest)
            }
            Self::DetachNetwork => {
                lifecycle!(detach_network, proto::DetachNetworkRequest)
            }
            Self::ReplaceNetworkAttachment => lifecycle!(
                replace_network_attachment,
                proto::ReplaceNetworkAttachmentRequest
            ),
            Self::ResizeDisk => lifecycle!(resize_disk, proto::ResizeDiskRequest),
            Self::CoredumpVm => lifecycle!(coredump_vm, proto::CoredumpVmRequest),
            Self::StartNetwork => lifecycle!(start_network, proto::StartNetworkRequest),
            Self::StopNetwork => lifecycle!(stop_network, proto::StopNetworkRequest),
            Self::RestartNetwork => lifecycle!(restart_network, proto::RestartNetworkRequest),
            Self::MigrateVm => lifecycle!(migrate_vm, proto::MigrateVmRequest),
            Self::UpdateOverlay => lifecycle!(update_overlay, proto::UpdateOverlayRequest),
            Self::SendGratuitousArp => {
                lifecycle!(send_gratuitous_arp, proto::SendGratuitousArpRequest)
            }
            Self::CancelMigration => {
                proto::migration_control_service_server::MigrationControlService::cancel_migration(
                    server,
                    Request::new(proto::CancelMigrationRequest {
                        node_id: "node-1".to_string(),
                        ..Default::default()
                    }),
                )
                .await
                .map(|_| ())
            }
            Self::MigrateVolume => lifecycle!(migrate_volume, proto::MigrateVolumeRequest),
            Self::GetVolumeMigrationStatus => lifecycle!(
                get_volume_migration_status,
                proto::GetVolumeMigrationStatusRequest
            ),
            Self::CancelVolumeMigration => lifecycle!(
                cancel_volume_migration,
                proto::CancelVolumeMigrationRequest
            ),
            Self::CommitVolumeMigration => lifecycle!(
                commit_volume_migration,
                proto::CommitVolumeMigrationRequest
            ),
            Self::CloseVolumeMigration => lifecycle!(
                close_volume_migration,
                proto::CloseVolumeMigrationRequest
            ),
            Self::DestroyVolumeMigration => lifecycle!(
                destroy_volume_migration,
                proto::DestroyVolumeMigrationRequest
            ),
            Self::CreateVm => lifecycle!(create_vm, proto::CreateVmRequest),
            Self::CreateVolume => lifecycle!(create_volume, proto::CreateVolumeRequest),
            Self::DeleteVolume => lifecycle!(delete_volume, proto::DeleteVolumeRequest),
            Self::StartVm => lifecycle!(start_vm, proto::StartVmRequest),
            Self::StopVm => lifecycle!(stop_vm, proto::StopVmRequest),
            Self::RebootVm => lifecycle!(reboot_vm, proto::RebootVmRequest),
            Self::DeleteVm => lifecycle!(delete_vm, proto::DeleteVmRequest),
            Self::ResizeVm => lifecycle!(resize_vm, proto::ResizeVmRequest),
            Self::PauseVm => lifecycle!(pause_vm, proto::PauseVmRequest),
            Self::ResumeVm => lifecycle!(resume_vm, proto::ResumeVmRequest),
            Self::AttachVolume => lifecycle!(attach_volume, proto::AttachVolumeRequest),
            Self::DetachVolume => lifecycle!(detach_volume, proto::DetachVolumeRequest),
            Self::ResizeVolume => lifecycle!(resize_volume, proto::ResizeVolumeRequest),
            Self::SnapshotVolume => lifecycle!(snapshot_volume, proto::SnapshotVolumeRequest),
            Self::RestoreVolume => lifecycle!(restore_volume, proto::RestoreVolumeRequest),
            Self::DeleteVolumeSnapshot => {
                lifecycle!(delete_volume_snapshot, proto::DeleteVolumeSnapshotRequest)
            }
            Self::CloneVolume => lifecycle!(clone_volume, proto::CloneVolumeRequest),
            Self::SnapshotVm => lifecycle!(snapshot_vm, proto::SnapshotVmRequest),
            Self::RestoreSnapshot => lifecycle!(restore_snapshot, proto::RestoreSnapshotRequest),
            Self::InjectNmiVm => lifecycle!(inject_nmi_vm, proto::InjectNmiVmRequest),
            Self::AttachIsoMedia => {
                lifecycle!(attach_iso_media, proto::AttachIsoMediaRequest)
            }
            Self::DetachIsoMedia => {
                lifecycle!(detach_iso_media, proto::DetachIsoMediaRequest)
            }
            Self::UpdateBootOrder => {
                lifecycle!(update_boot_order, proto::UpdateBootOrderRequest)
            }
            Self::ApplyNetworkPolicy => {
                lifecycle!(apply_network_policy, proto::ApplyNetworkPolicyRequest)
            }
            Self::ResolveInspectRequiredOperation => {
                proto::lifecycle_service_server::LifecycleService::resolve_inspect_required_operation(
                    server,
                    Request::new(proto::ResolveInspectRequiredOperationRequest::default()),
                )
                .await
                .map(|_| ())
            }
            Self::GetOperationStatus => {
                proto::lifecycle_service_server::LifecycleService::get_operation_status(
                    server,
                    Request::new(core_status_request(
                        "op-row-8-9",
                        proto::CoreOperationKind::SnapshotVm,
                        "vm-row-8-9",
                        3,
                    )),
                )
                .await
                .map(|_| ())
            }
            Self::RemoveNode => lifecycle!(remove_node, proto::RemoveNodeRequest),
        }
    }
}

/// Agent-served RPCs intentionally outside the Row 8/9 effector table:
/// read-only/backfill observation and node scheduling/maintenance controls.
/// The completeness test parses the proto service RPC list, so a new
/// agent-served RPC must be either classified in `Row89Effector` or
/// explicitly added here.
const OUT_OF_SCOPE_AGENT_RPCS: &[(&str, &str)] = &[
    (
        "acknowledge_desired_state_version",
        "read-only desired-state version acknowledgement",
    ),
    (
        "observe_volume_generation",
        "storage-side-effect-free generation backfill observation (agent cache only)",
    ),
    (
        "observe_vm_core_state",
        "read-only Core VM state observation for P7-5 migration preflight (no journal/VM/runtime mutation)",
    ),
    ("stat_volume_snapshot", "read-only snapshot existence probe"),
    ("probe_volume_artifact", "read-only volume artifact probe"),
    ("ping_vmm", "read-only VMM liveness probe"),
    (
        "pause_node_scheduling",
        "node scheduling control, not a Row 8/9 VM/storage/network effector",
    ),
    (
        "resume_node_scheduling",
        "node scheduling control, not a Row 8/9 VM/storage/network effector",
    ),
    (
        "drain_node",
        "node scheduling control, not a Row 8/9 VM/storage/network effector",
    ),
    (
        "enter_maintenance",
        "node lifecycle control, not a Row 8/9 VM/storage/network effector",
    ),
    (
        "exit_maintenance",
        "node lifecycle control, not a Row 8/9 VM/storage/network effector",
    ),
];

const AGENT_PROTO_SOURCE: &str =
    include_str!("../../../proto/controlplane/control-plane-node.proto");
const AGENT_SERVER_SOURCE: &str = include_str!("agent_server.rs");
const AGENT_SERVER_TEST_SOURCE: &str = include_str!("agent_server_tests.rs");
const RUNTIME_TEST_SOURCE: &str =
    include_str!("../../chv-agent-runtime-ch/tests/core_runtime_test.rs");

/// Convert an agent proto RPC name (`PingVmm`) to its handler/RPC snake
/// case (`ping_vmm`) for matching the table's surface names.
fn rpc_name_to_snake(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    for (index, ch) in name.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if index != 0 {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

/// Parse the RPC names of the three services `AgentServer` implements from
/// the authoritative proto. Only service blocks are scanned, and nested
/// message braces are absent inside these blocks.
fn agent_service_rpc_names() -> std::collections::BTreeSet<String> {
    let mut names = std::collections::BTreeSet::new();
    let mut service: Option<&str> = None;
    for raw_line in AGENT_PROTO_SOURCE.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("service ") {
            service = rest
                .split_whitespace()
                .next()
                .map(|name| name.trim_end_matches('{'));
            continue;
        }
        if line == "}" {
            service = None;
            continue;
        }
        let Some(service_name) = service else {
            continue;
        };
        if !matches!(
            service_name,
            "ReconcileService" | "LifecycleService" | "MigrationControlService"
        ) {
            continue;
        }
        let Some(rest) = line.strip_prefix("rpc ") else {
            continue;
        };
        let rpc = rest.split(['(', ' ']).next().unwrap_or("").trim();
        assert!(
            !rpc.is_empty(),
            "could not parse rpc declaration in {service_name}: {raw_line}"
        );
        names.insert(rpc_name_to_snake(rpc));
    }
    names
}

/// Every Row 8/9 effector has exactly one explicit disposition, with a
/// complete metadata record, pinned class counts, full coverage of the
/// agent-served proto RPCs (table + explicit out-of-scope allowlist), and
/// evidence test names that exist in the agent-core/runtime test sources.
/// This is the executable mirror of the retirement checklist's disposition
/// matrix.
#[test]
fn row_8_9_effector_disposition_table_is_complete() {
    let mut names = std::collections::BTreeSet::new();
    let mut table_grpc_names = std::collections::BTreeSet::new();
    for &effector in Row89Effector::ALL {
        assert!(
            names.insert(effector.name()),
            "duplicate disposition for {}",
            effector.name()
        );
        if effector.surface() != "core-executor" {
            assert!(
                table_grpc_names.insert(effector.name()),
                "duplicate gRPC disposition for {}",
                effector.name()
            );
        }
        assert!(
            !effector.row().is_empty(),
            "{} needs an owner row",
            effector.name()
        );
        assert!(
            !effector.surface().is_empty(),
            "{} needs a surface",
            effector.name()
        );
        assert!(
            !effector.decision().is_empty(),
            "{} needs a Core/retirement decision",
            effector.name()
        );
        assert!(
            !effector.evidence().is_empty(),
            "{} needs an evidence test name",
            effector.name()
        );
        let evidence_fn = format!("fn {}(", effector.evidence());
        assert!(
            AGENT_SERVER_SOURCE.contains(&evidence_fn)
                || AGENT_SERVER_TEST_SOURCE.contains(&evidence_fn)
                || RUNTIME_TEST_SOURCE.contains(&evidence_fn),
            "{} evidence test `{}` was not found in agent_server.rs, agent_server_tests.rs, or core_runtime_test.rs",
            effector.name(),
            effector.evidence()
        );
    }
    let count = |class: EffectorClass| {
        Row89Effector::ALL
            .iter()
            .filter(|effector| effector.class() == class)
            .count()
    };
    assert_eq!(count(EffectorClass::FailClosedLegacyOnly), 14);
    assert_eq!(count(EffectorClass::CoreRouted), 29);
    assert_eq!(count(EffectorClass::CoreExecutorUnsupported), 0);
    assert_eq!(count(EffectorClass::SharedCarveOut), 7);
    assert_eq!(count(EffectorClass::CoreOnlyInverseGate), 1);
    assert_eq!(count(EffectorClass::ObservationSurface), 1);
    assert_eq!(count(EffectorClass::ControlPlaneOnly), 1);
    assert_eq!(Row89Effector::ALL.len(), 53);
    assert_eq!(table_grpc_names.len(), 53);

    let out_of_scope: std::collections::BTreeSet<&str> = OUT_OF_SCOPE_AGENT_RPCS
        .iter()
        .map(|(name, _)| *name)
        .collect();
    assert_eq!(out_of_scope.len(), OUT_OF_SCOPE_AGENT_RPCS.len());
    for &(name, _) in OUT_OF_SCOPE_AGENT_RPCS {
        assert!(
            !table_grpc_names.contains(name),
            "out-of-scope RPC {name} is also classified in the table"
        );
    }
    let proto_rpcs = agent_service_rpc_names();
    for rpc in &proto_rpcs {
        assert!(
            table_grpc_names.contains(rpc.as_str()) || out_of_scope.contains(rpc.as_str()),
            "agent-served proto RPC `{rpc}` is neither classified in Row89Effector nor in OUT_OF_SCOPE_AGENT_RPCS"
        );
    }
    for name in &table_grpc_names {
        assert!(
            proto_rpcs.contains(*name),
            "table gRPC surface `{name}` does not exist in the agent services proto"
        );
    }
    assert_eq!(
        proto_rpcs.len(),
        table_grpc_names.len() + out_of_scope.len(),
        "every agent-served proto RPC must be classified exactly once"
    );
}

/// Core-managed single-writer enforcement: every remaining legacy
/// VM/storage/network effector and desired-state write fails closed with
/// `Unimplemented` when a Core authority is attached. The gate runs before
/// the request body is inspected (after target-node validation), so a
/// node-targeted degenerate request proves both the code and the exact
/// handler-specific refusal message.
#[tokio::test]
async fn core_managed_legacy_effectors_fail_closed() {
    let mut server = test_server();
    server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());

    let mut checked = 0;
    for &effector in Row89Effector::ALL {
        if effector.class() != EffectorClass::FailClosedLegacyOnly {
            continue;
        }
        checked += 1;
        let err = effector
            .invoke(&server)
            .await
            .expect_err("a legacy-only effector must fail closed in core-managed mode");
        assert_eq!(
            err.code(),
            tonic::Code::Unimplemented,
            "{} must fail closed in core-managed mode",
            effector.name()
        );
        assert_eq!(
            err.message(),
            format!("{} is unsupported in core-managed mode", effector.name()),
            "{} must return its handler-specific refusal",
            effector.name()
        );
    }
    assert_eq!(
        checked, 14,
        "all fail-closed Row 8/9 effectors must be exercised"
    );
}

/// The same degenerate requests reach the legacy handler validation in
/// legacy mode (never `Unimplemented`), proving the legacy implementations
/// were retained behind the core-managed gate.
#[tokio::test]
async fn legacy_only_effectors_remain_reachable_in_legacy_mode() {
    let server = test_server();
    for &effector in Row89Effector::ALL {
        if effector.class() != EffectorClass::FailClosedLegacyOnly {
            continue;
        }
        let err = effector
            .invoke(&server)
            .await
            .expect_err("a degenerate request must still fail request validation");
        assert_eq!(
            err.code(),
            tonic::Code::InvalidArgument,
            "{} must reach legacy validation, not a core-managed gate",
            effector.name()
        );
    }
}

/// The CP→nwd fabric plan mapping is the update_overlay relay's core:
/// every field of a two-peer sample plan must survive the translation
/// from `chv.controlplane.node.v1` to `chv.node.nwd.v1` (ADR-021 plan
/// carriage).
#[test]
fn fabric_plan_mapping_preserves_all_fields() {
    let plan = proto::FabricPlan {
        fabric_domain_id: "fabric-domain-1".to_string(),
        local_host_id: "node-1".to_string(),
        local_fabric_ip: "100.100.0.1".to_string(),
        tenant_mtu: 1380,
        fabric_mtu: 1440,
        binding_generation: 3,
        plan_generation: 7,
        peers: vec![
            proto::FabricPeer {
                node_id: "node-2".to_string(),
                public_key: "wg-pub-node-2".to_string(),
                underlay_endpoint: "10.0.0.2:65001".to_string(),
                fabric_ip: "100.100.0.2".to_string(),
            },
            proto::FabricPeer {
                node_id: "node-3".to_string(),
                public_key: "wg-pub-node-3".to_string(),
                underlay_endpoint: "10.0.0.3:65001".to_string(),
                fabric_ip: "100.100.0.3".to_string(),
            },
        ],
    };
    let mapped = fabric_plan_to_nwd(&plan);
    assert_eq!(mapped.fabric_domain_id, "fabric-domain-1");
    assert_eq!(mapped.local_host_id, "node-1");
    assert_eq!(mapped.local_fabric_ip, "100.100.0.1");
    assert_eq!(mapped.tenant_mtu, 1380);
    assert_eq!(mapped.fabric_mtu, 1440);
    assert_eq!(mapped.binding_generation, 3);
    assert_eq!(mapped.plan_generation, 7);
    assert_eq!(mapped.peers.len(), 2);
    assert_eq!(mapped.peers[0].node_id, "node-2");
    assert_eq!(mapped.peers[0].public_key, "wg-pub-node-2");
    assert_eq!(mapped.peers[0].underlay_endpoint, "10.0.0.2:65001");
    assert_eq!(mapped.peers[0].fabric_ip, "100.100.0.2");
    assert_eq!(mapped.peers[1].node_id, "node-3");
    assert_eq!(mapped.peers[1].public_key, "wg-pub-node-3");
    assert_eq!(mapped.peers[1].underlay_endpoint, "10.0.0.3:65001");
    assert_eq!(mapped.peers[1].fabric_ip, "100.100.0.3");
}

/// Positive-path update_overlay relay (legacy mode): the CP fabric plan
/// must reach nwd field-by-field, including the full peer set, and the
/// agent must acknowledge the operation.
#[tokio::test]
async fn update_overlay_relays_fabric_plan_to_nwd() {
    use crate::daemon_clients::fabric_test_support::{FabricNwdCalls, MockFabricNwd};

    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nwd.sock");

    let calls = std::sync::Arc::new(FabricNwdCalls::default());
    {
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        let service = MockFabricNwd {
            calls: calls.clone(),
            public_key: String::new(),
            underlay_mtu: 0,
            identity_error: false,
        };
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                        service,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
        std::path::PathBuf::from("/run/chv/stord/api.sock"),
        socket,
        None,
        dir.path().to_path_buf(),
    );

    let req = proto::UpdateOverlayRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        network_id: "net-1".to_string(),
        vni: 42,
        vtep_endpoints: vec![],
        fdb_entries: vec![],
        fabric: Some(proto::FabricPlan {
            fabric_domain_id: "fabric-domain-1".to_string(),
            local_host_id: "node-1".to_string(),
            local_fabric_ip: "100.100.0.1".to_string(),
            tenant_mtu: 1380,
            fabric_mtu: 1440,
            binding_generation: 3,
            plan_generation: 7,
            peers: vec![
                proto::FabricPeer {
                    node_id: "node-2".to_string(),
                    public_key: "wg-pub-node-2".to_string(),
                    underlay_endpoint: "10.0.0.2:65001".to_string(),
                    fabric_ip: "100.100.0.2".to_string(),
                },
                proto::FabricPeer {
                    node_id: "node-3".to_string(),
                    public_key: "wg-pub-node-3".to_string(),
                    underlay_endpoint: "10.0.0.3:65001".to_string(),
                    fabric_ip: "100.100.0.3".to_string(),
                },
            ],
        }),
    };
    let resp = proto::lifecycle_service_server::LifecycleService::update_overlay(
        &server,
        Request::new(req),
    )
    .await;
    assert!(resp.is_ok());

    let recorded = calls.overlay_fabrics.lock().unwrap();
    assert_eq!(recorded.len(), 1, "nwd must receive exactly one plan");
    let plan = &recorded[0];
    assert_eq!(plan.fabric_domain_id, "fabric-domain-1");
    assert_eq!(plan.local_host_id, "node-1");
    assert_eq!(plan.local_fabric_ip, "100.100.0.1");
    assert_eq!(plan.tenant_mtu, 1380);
    assert_eq!(plan.fabric_mtu, 1440);
    assert_eq!(plan.binding_generation, 3);
    assert_eq!(plan.plan_generation, 7);
    assert_eq!(plan.peers.len(), 2);
    assert_eq!(plan.peers[0].node_id, "node-2");
    assert_eq!(plan.peers[0].public_key, "wg-pub-node-2");
    assert_eq!(plan.peers[0].underlay_endpoint, "10.0.0.2:65001");
    assert_eq!(plan.peers[0].fabric_ip, "100.100.0.2");
    assert_eq!(plan.peers[1].node_id, "node-3");
    assert_eq!(plan.peers[1].public_key, "wg-pub-node-3");
    assert_eq!(plan.peers[1].underlay_endpoint, "10.0.0.3:65001");
    assert_eq!(plan.peers[1].fabric_ip, "100.100.0.3");
}

/// #1252b Finding 1: after nwd applies a fabric plan, the agent must
/// propagate the applied tenant MTU into its cached network and VM
/// fragments so later reconcile/hot-add/restore projections agree with
/// nwd's datapath and DHCP option 26. Default 1500 clears the cached MTU;
/// malformed MTUs fail closed before nwd.
#[tokio::test]
async fn update_overlay_propagates_fabric_mtu_to_cached_fragments() {
    use crate::cache::DesiredStateFragment;
    use crate::daemon_clients::fabric_test_support::{FabricNwdCalls, MockFabricNwd};

    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nwd.sock");
    let calls = std::sync::Arc::new(FabricNwdCalls::default());
    {
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        let service = MockFabricNwd {
            calls: calls.clone(),
            public_key: String::new(),
            underlay_mtu: 0,
            identity_error: false,
        };
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                        service,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    cache.store_fragment(
        "network",
        "net-1",
        DesiredStateFragment {
            id: "net-1".to_string(),
            kind: "network".to_string(),
            generation: "1".to_string(),
            spec_json: br#"{"network_id":"net-1","mtu":1400}"#.to_vec(),
            policy_json: Vec::new(),
            updated_at: String::new(),
            updated_by: String::new(),
        },
    );
    cache.store_fragment(
        "vm",
        "vm-1",
        DesiredStateFragment {
            id: "vm-1".to_string(),
            kind: "vm".to_string(),
            generation: "1".to_string(),
            spec_json: br#"{"name":"vm-1","nics":[{"network_id":"net-1","mac_address":"02:00:00:00:00:01","ip_address":"10.0.50.10"},{"network_id":"net-2","mac_address":"02:00:00:00:00:02","ip_address":"10.0.60.10"}]}"#.to_vec(),
            policy_json: Vec::new(),
            updated_at: String::new(),
            updated_by: String::new(),
        },
    );
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
        std::path::PathBuf::from("/run/chv/stord/api.sock"),
        socket,
        None,
        dir.path().to_path_buf(),
    );
    let overlay_request = |generation: u64, tenant_mtu: u32| proto::UpdateOverlayRequest {
        meta: Some(test_meta(&generation.to_string())),
        node_id: "node-1".to_string(),
        network_id: "net-1".to_string(),
        vni: 42,
        vtep_endpoints: vec![],
        fdb_entries: vec![],
        fabric: Some(proto::FabricPlan {
            fabric_domain_id: "fabric-1".to_string(),
            local_host_id: "node-1".to_string(),
            local_fabric_ip: "100.100.0.1".to_string(),
            tenant_mtu,
            fabric_mtu: 1440,
            binding_generation: 1,
            plan_generation: generation,
            peers: vec![],
        }),
    };

    // Non-default fabric tenant MTU updates the matching network fragment
    // and only the VM NIC attached to that network.
    let resp = proto::lifecycle_service_server::LifecycleService::update_overlay(
        &server,
        Request::new(overlay_request(1, 1380)),
    )
    .await;
    assert!(resp.is_ok());
    {
        let cache = server.cache.lock().await;
        let network = cache.get_fragment("network", "net-1").unwrap();
        let network: serde_json::Value = serde_json::from_slice(&network.spec_json).unwrap();
        assert_eq!(network["mtu"], serde_json::json!(1380), "{network}");
        let vm = cache.get_fragment("vm", "vm-1").unwrap();
        let vm: serde_json::Value = serde_json::from_slice(&vm.spec_json).unwrap();
        assert_eq!(vm["nics"][0]["mtu"], serde_json::json!(1380), "{vm}");
        assert!(
            vm["nics"][1].get("mtu").is_none(),
            "an unrelated network NIC must keep its own MTU: {vm}"
        );
    }

    // Default 1500 canonicalizes to absent on the next propagation.
    let resp = proto::lifecycle_service_server::LifecycleService::update_overlay(
        &server,
        Request::new(overlay_request(2, 1500)),
    )
    .await;
    assert!(resp.is_ok());
    {
        let cache = server.cache.lock().await;
        let network = cache.get_fragment("network", "net-1").unwrap();
        let network: serde_json::Value = serde_json::from_slice(&network.spec_json).unwrap();
        assert!(network.get("mtu").is_none(), "{network}");
        let vm = cache.get_fragment("vm", "vm-1").unwrap();
        let vm: serde_json::Value = serde_json::from_slice(&vm.spec_json).unwrap();
        assert!(vm["nics"][0].get("mtu").is_none(), "{vm}");
    }

    // Plan tenant_mtu 0 resolves to nwd's daemon default (1380 in the
    // mock). The applied value must be propagated to fragments so legacy
    // reconcile/DHCP does not later send a contradictory 1500.
    let resp = proto::lifecycle_service_server::LifecycleService::update_overlay(
        &server,
        Request::new(overlay_request(3, 0)),
    )
    .await;
    assert!(resp.is_ok());
    {
        let cache = server.cache.lock().await;
        let network = cache.get_fragment("network", "net-1").unwrap();
        let network: serde_json::Value = serde_json::from_slice(&network.spec_json).unwrap();
        assert_eq!(network["mtu"], serde_json::json!(1380), "{network}");
        let vm = cache.get_fragment("vm", "vm-1").unwrap();
        let vm: serde_json::Value = serde_json::from_slice(&vm.spec_json).unwrap();
        assert_eq!(vm["nics"][0]["mtu"], serde_json::json!(1380), "{vm}");
        assert!(
            vm["nics"][1].get("mtu").is_none(),
            "an unrelated network NIC must keep its own MTU: {vm}"
        );
    }

    // A missing (0), conflicting, or invalid effective MTU reported by
    // nwd must fail closed rather than propagating an ambiguous value.
    for (generation, override_mtu) in [(4, 0), (5, 1420), (6, 1000)] {
        *calls.effective_tenant_mtu_override.lock().unwrap() = Some(override_mtu);
        let resp = proto::lifecycle_service_server::LifecycleService::update_overlay(
            &server,
            Request::new(overlay_request(generation, 1400)),
        )
        .await;
        assert!(
            matches!(resp, Err(ref status) if status.code() == tonic::Code::Internal),
            "nwd effective MTU {override_mtu} must fail closed: {resp:?}"
        );
        let cache = server.cache.lock().await;
        let network = cache.get_fragment("network", "net-1").unwrap();
        let network: serde_json::Value = serde_json::from_slice(&network.spec_json).unwrap();
        assert_eq!(
            network["mtu"],
            serde_json::json!(1380),
            "failed propagation must leave the cached MTU untouched: {network}"
        );
        let vm = cache.get_fragment("vm", "vm-1").unwrap();
        let vm: serde_json::Value = serde_json::from_slice(&vm.spec_json).unwrap();
        assert_eq!(vm["nics"][0]["mtu"], serde_json::json!(1380), "{vm}");
    }
    *calls.effective_tenant_mtu_override.lock().unwrap() = None;

    // An out-of-range tenant MTU fails closed before reaching nwd and
    // leaves the fragments untouched.
    let resp = proto::lifecycle_service_server::LifecycleService::update_overlay(
        &server,
        Request::new(overlay_request(7, 1000)),
    )
    .await;
    assert!(matches!(resp, Err(ref status) if status.code() == tonic::Code::InvalidArgument));
    assert_eq!(
        calls.overlay_fabrics.lock().unwrap().len(),
        6,
        "invalid request tenant MTU must not reach nwd"
    );
}

/// #1252b Finding 1: the core-managed fail-closed gate for update_overlay
/// must still reject before validating/relaying a fabric plan or mutating
/// cached fragments (Core M1 does not model this legacy side effect).
#[tokio::test]
async fn core_managed_update_overlay_fails_closed_without_mutating_fragments() {
    let mut server = test_server();
    server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
    let req = proto::UpdateOverlayRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        network_id: "net-1".to_string(),
        vni: 42,
        vtep_endpoints: vec![],
        fdb_entries: vec![],
        fabric: Some(proto::FabricPlan {
            fabric_domain_id: "fabric-1".to_string(),
            local_host_id: "node-1".to_string(),
            local_fabric_ip: "100.100.0.1".to_string(),
            tenant_mtu: 1380,
            fabric_mtu: 1440,
            binding_generation: 1,
            plan_generation: 1,
            peers: vec![],
        }),
    };
    let resp = proto::lifecycle_service_server::LifecycleService::update_overlay(
        &server,
        Request::new(req),
    )
    .await;
    assert!(
        matches!(resp, Err(ref status) if status.code() == tonic::Code::Unimplemented),
        "core-managed update_overlay must fail closed: {resp:?}"
    );
}

/// An overlay update without a fabric plan relays `fabric: None` —
/// legacy VXLAN-only updates keep taking the non-fabric nwd path.
#[tokio::test]
async fn update_overlay_without_fabric_relays_none() {
    use crate::daemon_clients::fabric_test_support::{FabricNwdCalls, MockFabricNwd};

    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nwd.sock");

    let calls = std::sync::Arc::new(FabricNwdCalls::default());
    {
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        let service = MockFabricNwd {
            calls: calls.clone(),
            public_key: String::new(),
            underlay_mtu: 0,
            identity_error: false,
        };
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                        service,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
        std::path::PathBuf::from("/run/chv/stord/api.sock"),
        socket,
        None,
        dir.path().to_path_buf(),
    );

    let req = proto::UpdateOverlayRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        network_id: "net-1".to_string(),
        vni: 42,
        vtep_endpoints: vec![proto::VtepEndpoint {
            node_id: "node-2".to_string(),
            vtep_ip: "10.0.0.2".to_string(),
            vtep_port: 4789,
        }],
        fdb_entries: vec![],
        fabric: None,
    };
    let resp = proto::lifecycle_service_server::LifecycleService::update_overlay(
        &server,
        Request::new(req),
    )
    .await;
    assert!(resp.is_ok());

    let recorded = calls.overlay_fabrics.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0], chv_nwd_api::chv_nwd_api::FabricPlan::default());
}

/// Every Core-routed compatibility handler (including Row 9
/// `pause_vm`/`resume_vm` and Row 3 `restore_volume`) is NOT gated at
/// request entry: with an authority attached a degenerate node-targeted
/// payload proceeds to request validation (`InvalidArgument`), never
/// `Unimplemented`. This pins gate placement only; qualified payloads and
/// actual Core submission are outside this generic test and are exercised
/// by each slice's own tests.
#[tokio::test]
async fn core_managed_routed_lifecycle_is_not_unimplemented() {
    let mut server = test_server();
    server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());

    let mut checked = 0;
    for &effector in Row89Effector::ALL {
        if effector.class() != EffectorClass::CoreRouted {
            continue;
        }
        checked += 1;
        let err = effector
            .invoke(&server)
            .await
            .expect_err("a degenerate request must reach request validation");
        assert_ne!(
            err.code(),
            tonic::Code::Unimplemented,
            "{} must stay core-routed (not gated) in core-managed mode",
            effector.name()
        );
        assert_eq!(
            err.code(),
            tonic::Code::InvalidArgument,
            "{} must fail request validation, not a routing gate",
            effector.name()
        );
    }
    assert_eq!(checked, 29, "all Core-routed handlers must be exercised");
}

/// Shared carve-out and gate surfaces keep their explicit contracts:
/// `apply_network_policy` is not gated in core-managed (accepted valid
/// requests are pinned by `apply_network_policy_accepted_in_core_managed_mode`),
/// the inspect-resolution egress is core-only, and journal observation is a
/// typed legacy response (not `Unimplemented`) and an `Unavailable` read on
/// a disconnected authority.
#[tokio::test]
async fn row_8_9_shared_and_gate_surfaces_keep_explicit_contracts() {
    let legacy = test_server();
    let mut core = test_server();
    core.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());

    let err = Row89Effector::ApplyNetworkPolicy
        .invoke(&core)
        .await
        .expect_err("a degenerate policy request still fails request validation");
    assert_eq!(
        err.code(),
        tonic::Code::InvalidArgument,
        "apply_network_policy must pass the core-managed gate into request validation"
    );
    assert_eq!(err.message(), "missing meta");

    let err = Row89Effector::ResolveInspectRequiredOperation
        .invoke(&legacy)
        .await
        .expect_err("resolve_inspect_required_operation is core-managed only");
    assert_eq!(err.code(), tonic::Code::Unimplemented);
    assert_eq!(
        err.message(),
        "resolve_inspect_required_operation is only available in core-managed mode"
    );
    let err = Row89Effector::ResolveInspectRequiredOperation
        .invoke(&core)
        .await
        .expect_err("default request passes the gate and fails post-gate validation");
    assert_eq!(
        err.code(),
        tonic::Code::InvalidArgument,
        "resolve_inspect_required_operation must pass the gate in core-managed mode"
    );
    assert_eq!(err.message(), "missing meta");

    Row89Effector::GetOperationStatus
        .invoke(&legacy)
        .await
        .expect("legacy observation is a successful typed response, not an RPC error");
    let err = Row89Effector::GetOperationStatus
        .invoke(&core)
        .await
        .expect_err("disconnected authority is a read failure");
    assert_eq!(err.code(), tonic::Code::Unavailable);
    assert_ne!(err.code(), tonic::Code::Unimplemented);
}

/// E08 is a shared core-managed carrier, not a core-managed-refused
/// legacy effector: `storage.nfs.enabled` is fenced on legacy, so the CP
/// can only reach these six RPCs on a core-managed node. With an
/// authority attached each handler must pass the gate into request
/// validation (`InvalidArgument`), never `Unimplemented`.
#[tokio::test]
async fn core_managed_e08_volume_migration_carrier_is_reachable() {
    let mut core = test_server();
    core.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
    let e08 = [
        Row89Effector::MigrateVolume,
        Row89Effector::GetVolumeMigrationStatus,
        Row89Effector::CancelVolumeMigration,
        Row89Effector::CommitVolumeMigration,
        Row89Effector::CloseVolumeMigration,
        Row89Effector::DestroyVolumeMigration,
    ];
    for effector in e08 {
        assert_eq!(effector.class(), EffectorClass::SharedCarveOut);
        let err = effector
            .invoke(&core)
            .await
            .expect_err("a degenerate request reaches request validation");
        assert_eq!(
            err.code(),
            tonic::Code::InvalidArgument,
            "{} must stay reachable in core-managed mode",
            effector.name()
        );
        assert_ne!(
            err.code(),
            tonic::Code::Unimplemented,
            "{} must not be gated in core-managed mode",
            effector.name()
        );
    }
}

/// `remove_node` is a control-plane lifecycle action, never an agent
/// effector: both authority modes refuse it with the same typed error.
#[tokio::test]
async fn remove_node_is_control_plane_only_in_both_authority_modes() {
    let legacy = test_server();
    let mut core = test_server();
    core.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
    for server in [&legacy, &core] {
        let err = Row89Effector::RemoveNode
            .invoke(server)
            .await
            .expect_err("remove_node is never an agent action");
        assert_eq!(err.code(), tonic::Code::Unimplemented);
        assert_eq!(
            err.message(),
            "remove_node is a control-plane lifecycle action"
        );
    }
}

/// The inspect-required resolution egress is the inverse gate: it only
/// exists in core-managed mode and must fail closed (`Unimplemented`) for
/// legacy-only agents.
#[tokio::test]
async fn legacy_mode_resolve_inspect_required_fails_closed() {
    let server = test_server();
    let resp =
        proto::lifecycle_service_server::LifecycleService::resolve_inspect_required_operation(
            &server,
            Request::new(proto::ResolveInspectRequiredOperationRequest::default()),
        )
        .await;
    assert_eq!(
        resp.unwrap_err().code(),
        tonic::Code::Unimplemented,
        "resolve_inspect_required_operation must fail closed in legacy-only mode"
    );
}

/// The resolution egress parses its payload strictly before touching the
/// authority: unknown dispositions, empty notes, and empty identifiers
/// are `InvalidArgument`, never a guessed resolution. A well-formed
/// request reaches the authority instead of being rejected locally.
#[tokio::test]
async fn resolve_inspect_required_validates_payload_strictly() {
    let mut server = test_server();
    server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
    let request = |vm_id: &str, operation_id: &str, disposition: &str, note: &str| {
        proto::ResolveInspectRequiredOperationRequest {
            meta: Some(test_meta("9")),
            vm_id: vm_id.to_string(),
            operation_id: operation_id.to_string(),
            disposition: disposition.to_string(),
            note: note.to_string(),
        }
    };
    for (label, req) in [
        (
            "unknown disposition",
            request("vm-1", "op-1", "maybe", "operator inspected"),
        ),
        ("empty note", request("vm-1", "op-1", "succeeded", "   ")),
        (
            "oversized note",
            request("vm-1", "op-1", "succeeded", &"a".repeat(8_001)),
        ),
        (
            "control characters in note",
            request(
                "vm-1",
                "op-1",
                "succeeded",
                "operator inspected\nsecond line",
            ),
        ),
        (
            "control characters in vm_id",
            request("vm-1\nforged", "op-1", "succeeded", "operator inspected"),
        ),
        (
            "empty operation_id",
            request("vm-1", "", "failed", "operator inspected"),
        ),
    ] {
        let resp =
            proto::lifecycle_service_server::LifecycleService::resolve_inspect_required_operation(
                &server,
                Request::new(req),
            )
            .await;
        assert_eq!(
            resp.unwrap_err().code(),
            tonic::Code::InvalidArgument,
            "{label} must be rejected before the authority is touched"
        );
    }
    let resp =
        proto::lifecycle_service_server::LifecycleService::resolve_inspect_required_operation(
            &server,
            Request::new(request("vm-1", "op-1", "failed", "operator inspected")),
        )
        .await;
    let err = resp.unwrap_err();
    assert_ne!(
        err.code(),
        tonic::Code::InvalidArgument,
        "well-formed resolve requests must reach the authority"
    );
    assert_ne!(
        err.code(),
        tonic::Code::Unimplemented,
        "resolve must stay core-routed in core-managed mode"
    );
    // `vm_id` is informational and volume-subject operations have no VM
    // identity, so emptiness is not a local parse error; the subject
    // check is what binds a VM operation to its id.
    let resp =
        proto::lifecycle_service_server::LifecycleService::resolve_inspect_required_operation(
            &server,
            Request::new(request("", "op-1", "failed", "operator inspected")),
        )
        .await;
    let err = resp.unwrap_err();
    assert_ne!(
        err.code(),
        tonic::Code::InvalidArgument,
        "an empty informational vm_id must not be rejected locally"
    );
}

/// A volume-subject operation has no VM identity, but the operator must
/// still be able to resolve it: `operation_id` is authoritative and the
/// proto marks `vm_id` informational. Refusing volume subjects would
/// strand the operation (and the source/target volume locks) forever.
#[tokio::test]
async fn resolve_inspect_required_accepts_volume_subject() {
    let (server, authority, _dir, join) = shim_server().await;
    let operation_id = cellhv_core_types::OperationId::new("op-volume-resolve").unwrap();
    authority
        .submit(cellhv_core_operations::SubmitMutation {
            operation_id: operation_id.clone(),
            idempotency_scope: "resolve-tests".to_owned(),
            idempotency_key: cellhv_core_types::IdempotencyKey::new("volume-resolve").unwrap(),
            expected_vm_version: None,
            metadata: cellhv_core_types::OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "external-resolve".to_owned(),
                request_unix_ms: 1,
                legacy_generation: None,
            },
            command: cellhv_core_operations::MutationCommand::CloneVolume {
                source_volume_id: cellhv_core_types::VolumeId::new("vol-source").unwrap(),
                target_volume_id: cellhv_core_types::VolumeId::new("vol-target").unwrap(),
                snapshot_name: "snap-resolve".to_owned(),
                source_generation: cellhv_core_types::ResourceVersion::ONE,
            },
        })
        .await
        .unwrap();
    let token = cellhv_core_operations::AttemptToken::new("attempt-volume-resolve").unwrap();
    let execution = authority.execution_handle();
    assert!(matches!(
        execution
            .claim_attempt(operation_id.clone(), token)
            .await
            .unwrap(),
        cellhv_core_operations::ClaimResult::Acquired(_)
    ));
    execution
        .mark_operation_abandoned(operation_id.clone(), "ambiguous".to_owned())
        .await
        .unwrap();

    let resp =
        proto::lifecycle_service_server::LifecycleService::resolve_inspect_required_operation(
            &server,
            Request::new(proto::ResolveInspectRequiredOperationRequest {
                meta: Some(test_meta("9")),
                // No VM identity: the subject is the clone's volumes.
                vm_id: String::new(),
                operation_id: operation_id.as_str().to_string(),
                disposition: "failed".to_string(),
                note: "operator verified the clone never started".to_string(),
            }),
        )
        .await
        .expect("a volume-subject operation must be resolvable by operation id");
    assert_eq!(resp.into_inner().result.unwrap().status, "ok");
    assert_eq!(
        authority
            .operation(operation_id)
            .await
            .unwrap()
            .operation
            .status,
        cellhv_core_types::OperationStatus::Failed
    );

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// A VM-subject operation still requires the matching identity: an empty
/// or mismatched `vm_id` is `InvalidArgument`, even though emptiness is
/// accepted for volume subjects. `operation_id` is authoritative, but a
/// wrong VM id is an anti-misattribution guard, not a wildcard.
#[tokio::test]
async fn resolve_inspect_required_rejects_wrong_vm_id_for_vm_subject() {
    let (server, authority, _dir, join) = shim_server().await;
    let vm_id = cellhv_core_types::VmId::new("vm-resolve-subject").unwrap();
    let operation_id = cellhv_core_types::OperationId::new("op-vm-resolve").unwrap();
    authority
        .submit(cellhv_core_operations::SubmitMutation {
            operation_id: operation_id.clone(),
            idempotency_scope: "resolve-tests".to_owned(),
            idempotency_key: cellhv_core_types::IdempotencyKey::new("vm-resolve").unwrap(),
            expected_vm_version: Some(cellhv_core_types::ResourceVersion::ONE),
            metadata: cellhv_core_types::OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "external-resolve".to_owned(),
                request_unix_ms: 1,
                legacy_generation: None,
            },
            command: cellhv_core_operations::MutationCommand::CreateVm {
                definition: cellhv_core_types::VmDefinition {
                    balloon: None,
                    id: vm_id.clone(),

                    display_name: None,
                    description: None,
                    labels: std::collections::BTreeMap::new(),
                    name: "vm-resolve-subject".to_owned(),
                    boot: cellhv_core_types::BootSpec::new("/kernel").unwrap(),
                    compute: cellhv_core_types::ComputeSpec::new(2, 1024).unwrap(),
                    storage: vec![],
                    networks: vec![],
                    requested_power_state: cellhv_core_types::RequestedPowerState::Stopped,
                    observed_power_state: cellhv_core_types::ObservedPowerState::Unknown,
                    resource_version: cellhv_core_types::ResourceVersion::ONE,
                    cloud_init_userdata: None,
                    hypervisor_tuning: None,
                    vsock: None,
                    platform: None,
                    media: Vec::new(),
                    boot_order: Vec::new(),
                },
            },
        })
        .await
        .unwrap();
    let token = cellhv_core_operations::AttemptToken::new("attempt-vm-resolve").unwrap();
    let execution = authority.execution_handle();
    assert!(matches!(
        execution
            .claim_attempt(operation_id.clone(), token)
            .await
            .unwrap(),
        cellhv_core_operations::ClaimResult::Acquired(_)
    ));
    execution
        .mark_operation_abandoned(operation_id.clone(), "ambiguous".to_owned())
        .await
        .unwrap();

    for (label, wrong_vm_id) in [("empty", ""), ("mismatched", "vm-other")] {
        let resp =
            proto::lifecycle_service_server::LifecycleService::resolve_inspect_required_operation(
                &server,
                Request::new(proto::ResolveInspectRequiredOperationRequest {
                    meta: Some(test_meta("9")),
                    vm_id: wrong_vm_id.to_string(),
                    operation_id: operation_id.as_str().to_string(),
                    disposition: "failed".to_string(),
                    note: "operator verified the VM never started".to_string(),
                }),
            )
            .await;
        assert_eq!(
            resp.unwrap_err().code(),
            tonic::Code::InvalidArgument,
            "{label} vm_id must be rejected for a VM-subject operation"
        );
    }

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// The audit identity is payload too: a resolution without a
/// `requested_by` identity — blank, or carrying control characters that
/// could inject into the single-line audit record — must be rejected
/// before the authority is touched.
#[tokio::test]
async fn resolve_inspect_required_requires_audit_identity() {
    let mut server = test_server();
    server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
    let base = || proto::ResolveInspectRequiredOperationRequest {
        meta: Some(test_meta("9")),
        vm_id: "vm-1".to_string(),
        operation_id: "op-1".to_string(),
        disposition: "succeeded".to_string(),
        note: "operator inspected".to_string(),
    };
    for (label, requested_by) in [
        ("blank requested_by", "   "),
        ("control characters", "cp\ninjected"),
    ] {
        let mut req = base();
        req.meta.as_mut().unwrap().requested_by = requested_by.to_string();
        let resp =
            proto::lifecycle_service_server::LifecycleService::resolve_inspect_required_operation(
                &server,
                Request::new(req),
            )
            .await;
        assert_eq!(
            resp.unwrap_err().code(),
            tonic::Code::InvalidArgument,
            "{label} must be rejected before the authority is touched"
        );
    }
}

/// End-to-end with a real authority over a real journal: the
/// core-routed lifecycle handlers must surface a VM unknown to the core
/// journal as `not_found` — the expected-version probe must never guess
/// version 1 for a phantom VM.
#[tokio::test]
async fn core_routed_lifecycle_maps_unknown_vm_to_not_found() {
    let dir = tempfile::tempdir().unwrap();
    // The store requires the fresh Core parent to be an euid-owned 0700
    // directory; tempdir's mode depends on the host umask, so pin it
    // explicitly (same pattern as the cellhv-core-store test suite).
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let host = cellhv_core_types::HostIdentity {
        id: cellhv_core_types::HostId::new("agent-server-test-host").unwrap(),
        resource_version: cellhv_core_types::ResourceVersion::ONE,
    };
    let service =
        cellhv_core_operations::OperationService::create_new(&dir.path().join("core.db"), &host)
            .unwrap();
    let (authority, join) = cellhv_core_operations::AuthorityActor::spawn(service, 16).unwrap();
    let mut server = test_server();
    server.core_authority = Some(authority.clone());
    let resp = proto::lifecycle_service_server::LifecycleService::start_vm(
        &server,
        Request::new(proto::StartVmRequest {
            meta: Some(test_meta("9")),
            node_id: "node-1".to_string(),
            vm_id: "vm-unknown".to_string(),
        }),
    )
    .await;
    assert_eq!(
        resp.unwrap_err().code(),
        tonic::Code::NotFound,
        "unknown VM must surface as not_found, never a guessed version-1 CAS"
    );
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// E04: in core-managed mode the three snapshot/clone RPCs journal Core
/// commands (volume-subject for volume snapshot/clone, VM-subject for a
/// VM snapshot) instead of running a legacy side channel. No stord or
/// hypervisor call happens in the handler — the executor owns it.
#[tokio::test]
async fn core_routed_snapshot_and_clone_journal_core_commands() {
    let (server, authority, _dir, join) = shim_server().await;

    let snapshot = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
        &server,
        Request::new(proto::SnapshotVolumeRequest {
            meta: Some(lifecycle_meta("op-e04-snapshot", "3")),
            node_id: "node-1".to_string(),
            volume_id: "vol-e04".to_string(),
            snapshot_name: "snap-1".to_string(),
        }),
    )
    .await
    .expect("core-managed volume snapshot must be accepted");
    assert_eq!(
        snapshot.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS,
        "a journaled-but-unexecuted snapshot is in progress, never ok"
    );

    let clone = proto::lifecycle_service_server::LifecycleService::clone_volume(
        &server,
        Request::new(proto::CloneVolumeRequest {
            meta: Some(lifecycle_meta("op-e04-clone", "4")),
            node_id: "node-1".to_string(),
            source_volume_id: "vol-e04-src".to_string(),
            target_volume_id: "vol-e04-dst".to_string(),
        }),
    )
    .await
    .expect("core-managed clone must be accepted");
    assert_eq!(
        clone.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS,
        "a journaled-but-unexecuted clone is in progress, never ok"
    );

    let vm_id = cellhv_core_types::VmId::new("vm-e04-snapshot").unwrap();
    authority
        .submit(cellhv_core_operations::SubmitMutation {
            operation_id: cellhv_core_types::OperationId::new("op-e04-create").unwrap(),
            idempotency_scope: "e04-handler-tests".to_owned(),
            idempotency_key: cellhv_core_types::IdempotencyKey::new("e04-create").unwrap(),
            expected_vm_version: Some(cellhv_core_types::ResourceVersion::ONE),
            metadata: cellhv_core_types::OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "e04-create".to_owned(),
                request_unix_ms: 1,
                legacy_generation: None,
            },
            command: cellhv_core_operations::MutationCommand::CreateVm {
                definition: cellhv_core_types::VmDefinition {
                    balloon: None,
                    id: vm_id.clone(),

                    display_name: None,
                    description: None,
                    labels: std::collections::BTreeMap::new(),
                    name: "vm-e04-snapshot".to_owned(),
                    boot: cellhv_core_types::BootSpec::new("/kernel").unwrap(),
                    compute: cellhv_core_types::ComputeSpec::new(2, 1024).unwrap(),
                    storage: vec![],
                    networks: vec![],
                    requested_power_state: cellhv_core_types::RequestedPowerState::Stopped,
                    observed_power_state: cellhv_core_types::ObservedPowerState::Unknown,
                    resource_version: cellhv_core_types::ResourceVersion::ONE,
                    cloud_init_userdata: None,
                    hypervisor_tuning: None,
                    vsock: None,
                    platform: None,
                    media: Vec::new(),
                    boot_order: Vec::new(),
                },
            },
        })
        .await
        .expect("VM create must journal");

    let vm_snapshot = proto::lifecycle_service_server::LifecycleService::snapshot_vm(
        &server,
        Request::new(proto::SnapshotVmRequest {
            meta: Some(lifecycle_meta("op-e04-vm-snapshot", "1")),
            node_id: "node-1".to_string(),
            vm_id: vm_id.as_str().to_string(),
            destination: "/var/lib/chv/snapshots/vm-e04-snapshot".to_string(),
        }),
    )
    .await
    .expect("core-managed VM snapshot must be accepted");
    assert_eq!(
        vm_snapshot.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS,
        "a journaled-but-unexecuted VM snapshot is in progress, never ok"
    );

    let operations = authority.operations().await.unwrap();
    // The journal identity is derived from (node, subject, caller
    // operation id); the caller's own id rides as external metadata.
    let snapshot_id = crate::legacy_core_adapter::legacy_volume_operation_id(
        "node-1",
        &cellhv_core_types::VolumeId::new("vol-e04").unwrap(),
        "op-e04-snapshot",
    )
    .unwrap();
    let snapshot_entry = operations
        .iter()
        .find(|entry| entry.operation.id == snapshot_id)
        .expect("volume snapshot operation must be journaled");
    assert_eq!(
        snapshot_entry.operation.kind,
        cellhv_core_types::OperationKind::SnapshotVolume
    );
    assert_eq!(
        snapshot_entry.operation.subject,
        cellhv_core_types::OperationSubject::Volume(
            cellhv_core_types::VolumeId::new("vol-e04").unwrap()
        )
    );
    assert_eq!(
        snapshot_entry
            .request_metadata
            .as_ref()
            .expect("request metadata")
            .external_operation_id,
        "op-e04-snapshot"
    );
    let clone_id = crate::legacy_core_adapter::legacy_volume_operation_id(
        "node-1",
        &cellhv_core_types::VolumeId::new("vol-e04-dst").unwrap(),
        "op-e04-clone",
    )
    .unwrap();
    let clone_entry = operations
        .iter()
        .find(|entry| entry.operation.id == clone_id)
        .expect("clone operation must be journaled");
    assert_eq!(
        clone_entry.operation.kind,
        cellhv_core_types::OperationKind::CloneVolume
    );
    assert_eq!(
        clone_entry.operation.subject,
        cellhv_core_types::OperationSubject::Volume(
            cellhv_core_types::VolumeId::new("vol-e04-dst").unwrap()
        ),
        "a clone journals against its target volume"
    );
    let vm_snapshot_id =
        crate::legacy_core_adapter::legacy_operation_id("node-1", &vm_id, "op-e04-vm-snapshot")
            .unwrap();
    let vm_entry = operations
        .iter()
        .find(|entry| entry.operation.id == vm_snapshot_id)
        .expect("VM snapshot operation must be journaled");
    assert_eq!(
        vm_entry.operation.kind,
        cellhv_core_types::OperationKind::SnapshotVm
    );
    assert_eq!(
        vm_entry.operation.subject,
        cellhv_core_types::OperationSubject::Vm(vm_id.clone())
    );

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// E04 P5-C3: core-managed snapshot_vm validates the destination at the
/// handler/adapter boundary before journaling. Invalid shapes return
/// InvalidArgument and leave no SnapshotVm row; a safe absolute path with
/// a safe leaf still journals as in-progress.
#[tokio::test]
async fn core_managed_snapshot_vm_refuses_invalid_destination_before_journaling() {
    let (server, authority, _dir, join) = shim_server().await;
    let vm_id = "vm-core-snap-invalid";
    submit_restore_test_vm(&authority, vm_id).await;

    for (index, destination) in [
        "",
        "../escape",
        "a/b",
        ".",
        "..",
        "bad\\name",
        "/var//snap",
        "/var/./snap",
        "bad name",
    ]
    .into_iter()
    .enumerate()
    {
        let operation_id = format!("op-invalid-snap-{index}");
        let error = proto::lifecycle_service_server::LifecycleService::snapshot_vm(
            &server,
            Request::new(proto::SnapshotVmRequest {
                meta: Some(lifecycle_meta(&operation_id, "1")),
                node_id: "node-1".to_string(),
                vm_id: vm_id.to_string(),
                destination: destination.to_string(),
            }),
        )
        .await
        .expect_err("invalid snapshot destination must be refused");
        assert_eq!(
            error.code(),
            tonic::Code::InvalidArgument,
            "{destination:?} must be InvalidArgument, got {error}"
        );
    }
    assert!(
        authority
            .operations()
            .await
            .unwrap()
            .iter()
            .all(|entry| entry.operation.kind != cellhv_core_types::OperationKind::SnapshotVm),
        "refused snapshot destinations must journal nothing"
    );

    let accepted = proto::lifecycle_service_server::LifecycleService::snapshot_vm(
        &server,
        Request::new(proto::SnapshotVmRequest {
            meta: Some(lifecycle_meta("op-valid-snap", "1")),
            node_id: "node-1".to_string(),
            vm_id: vm_id.to_string(),
            destination: format!("/var/lib/chv/vms/{vm_id}/snapshots/snap-valid"),
        }),
    )
    .await
    .expect("a structurally valid absolute destination must journal");
    assert_eq!(
        accepted.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS
    );
    assert!(authority
        .operations()
        .await
        .unwrap()
        .iter()
        .any(|entry| entry.operation.kind == cellhv_core_types::OperationKind::SnapshotVm));

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

async fn submit_restore_test_vm(authority: &cellhv_core_operations::AuthorityHandle, vm_id: &str) {
    let id = cellhv_core_types::VmId::new(vm_id).unwrap();
    authority
        .submit(cellhv_core_operations::SubmitMutation {
            operation_id: cellhv_core_types::OperationId::new(format!(
                "op-create-for-restore-{vm_id}"
            ))
            .unwrap(),
            idempotency_scope: format!("row4-restore-tests-{vm_id}"),
            idempotency_key: cellhv_core_types::IdempotencyKey::new(format!(
                "create-for-restore-{vm_id}"
            ))
            .unwrap(),
            expected_vm_version: Some(cellhv_core_types::ResourceVersion::ONE),
            metadata: cellhv_core_types::OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: format!("create-for-restore-{vm_id}"),
                request_unix_ms: 1,
                legacy_generation: None,
            },
            command: cellhv_core_operations::MutationCommand::CreateVm {
                definition: cellhv_core_types::VmDefinition {
                    balloon: None,
                    id,

                    display_name: None,
                    description: None,
                    labels: std::collections::BTreeMap::new(),
                    name: vm_id.to_owned(),
                    boot: cellhv_core_types::BootSpec::new("/kernel").unwrap(),
                    compute: cellhv_core_types::ComputeSpec::new(2, 1024).unwrap(),
                    storage: vec![],
                    networks: vec![],
                    requested_power_state: cellhv_core_types::RequestedPowerState::Stopped,
                    observed_power_state: cellhv_core_types::ObservedPowerState::Unknown,
                    resource_version: cellhv_core_types::ResourceVersion::ONE,
                    cloud_init_userdata: None,
                    hypervisor_tuning: None,
                    vsock: None,
                    platform: None,
                    media: Vec::new(),
                    boot_order: Vec::new(),
                },
            },
        })
        .await
        .expect("restore test VM create must journal");
}

/// Advance a restore-test VM's Core resource version by journaling a
/// journal-only-compatible `StopVm` (requested power is already Stopped), so
/// replay tests can observe the journaled Core CAS version rather than the
/// live one.
async fn advance_restore_test_vm_version(
    authority: &cellhv_core_operations::AuthorityHandle,
    vm_id: &str,
) {
    let id = cellhv_core_types::VmId::new(vm_id).unwrap();
    let before = authority.vm(id.clone()).await.unwrap().resource_version;
    let operation_id = format!("op-bump-restore-{vm_id}");
    authority
        .submit(cellhv_core_operations::SubmitMutation {
            operation_id: cellhv_core_types::OperationId::new(operation_id.clone()).unwrap(),
            idempotency_scope: format!("row4-restore-tests-{vm_id}"),
            idempotency_key: cellhv_core_types::IdempotencyKey::new(format!(
                "bump-for-restore-{vm_id}"
            ))
            .unwrap(),
            expected_vm_version: Some(before),
            metadata: cellhv_core_types::OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: operation_id,
                request_unix_ms: 1,
                legacy_generation: None,
            },
            command: cellhv_core_operations::MutationCommand::StopVm { vm_id: id.clone() },
        })
        .await
        .expect("restore test VM version bump must journal");
    let after = authority.vm(id).await.unwrap().resource_version;
    assert_eq!(
        after.get(),
        before.get() + 1,
        "restore test VM version must advance by one"
    );
}

fn core_restore_snapshot_request(
    operation_id: &str,
    vm_id: &str,
    source: &str,
    expected_generation: u64,
) -> proto::RestoreSnapshotRequest {
    proto::RestoreSnapshotRequest {
        meta: Some(lifecycle_meta(operation_id, "1")),
        node_id: "node-1".to_string(),
        vm_id: vm_id.to_string(),
        source: source.to_string(),
        expected_generation,
        prefault: None,
        memory_restore_mode: 0,
    }
}

/// Row 4: a Core-managed VM snapshot restore journals a VM-subject
/// journal-only command, replays without duplicating the row, and reports
/// through the read-only operation-status surface. The caller-observed CP
/// desired generation E is timestamp-shaped and distinct from the Core VM CAS
/// version V; both are preserved independently.
#[tokio::test]
async fn core_managed_restore_snapshot_journals_replays_and_observes_status() {
    let (server, authority, _dir, join) = shim_server().await;
    submit_restore_test_vm(&authority, "vm-core-restore").await;
    let timestamp_e = 1_798_454_372_505_u64;
    assert_ne!(timestamp_e, 1, "E must differ from the Core VM version V=1");
    let request = || {
        core_restore_snapshot_request(
            "op-core-restore-snapshot",
            "vm-core-restore",
            "snap-1",
            timestamp_e,
        )
    };
    let resp = proto::lifecycle_service_server::LifecycleService::restore_snapshot(
        &server,
        Request::new(request()),
    )
    .await
    .expect("qualified core-managed snapshot restore must be accepted");
    let ack = resp.into_inner().result.expect("ack result");
    assert_eq!(
        ack.status,
        chv_common::ACK_STATUS_IN_PROGRESS,
        "a journaled-but-unexecuted restore is in progress, never ok"
    );

    let vmid = cellhv_core_types::VmId::new("vm-core-restore").unwrap();
    let operations = authority.operations().await.unwrap();
    let entries: Vec<_> = operations
        .iter()
        .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::RestoreSnapshot)
        .collect();
    assert_eq!(entries.len(), 1, "exactly one restore row journaled");
    let entry = entries[0];
    assert_eq!(
        entry.operation.subject,
        cellhv_core_types::OperationSubject::Vm(vmid.clone())
    );
    assert_eq!(
        entry
            .request_metadata
            .as_ref()
            .expect("request metadata")
            .external_operation_id,
        "op-core-restore-snapshot"
    );
    assert_eq!(
        entry
            .request
            .get("expected_vm_version")
            .and_then(|v| v.as_u64()),
        Some(1),
        "the envelope keeps the Core CAS version V=1"
    );
    let command: cellhv_core_operations::MutationCommand =
        serde_json::from_value(entry.request["command"].clone()).expect("command decodes");
    let cellhv_core_operations::MutationCommand::RestoreSnapshot {
        vm_id: command_vm,
        snapshot_path,
        expected_generation,
        restore_options,
    } = command
    else {
        panic!("expected RestoreSnapshot command");
    };
    assert_eq!(command_vm, vmid);
    assert_eq!(snapshot_path, "snap-1");
    assert_eq!(
        expected_generation,
        cellhv_core_types::ResourceVersion::new(timestamp_e).unwrap(),
        "the journaled command keeps the caller-observed CP desired generation E"
    );
    assert_eq!(
        restore_options,
        chv_common::restore_options::RestoreOptions::default()
    );
    assert_eq!(
        authority.vm(vmid.clone()).await.unwrap().resource_version,
        cellhv_core_types::ResourceVersion::ONE,
        "journal-only restore must leave the VM Core version V unchanged"
    );

    let observation = observed_operation(
        observe_core_status(
            &server,
            core_status_request(
                "op-core-restore-snapshot",
                proto::CoreOperationKind::RestoreSnapshot,
                "vm-core-restore",
                1,
            ),
        )
        .await
        .expect("restore status readable"),
    );
    assert_eq!(
        observation.state,
        proto::CoreOperationState::Accepted as i32
    );
    assert_eq!(
        observation.kind,
        proto::CoreOperationKind::RestoreSnapshot as i32
    );
    assert_eq!(observation.subject_id, "vm-core-restore");

    // Replay while accepted is in progress and does not journal a second row.
    let replay = proto::lifecycle_service_server::LifecycleService::restore_snapshot(
        &server,
        Request::new(request()),
    )
    .await
    .expect("in-progress replay ack");
    assert_eq!(
        replay.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS
    );
    let operation_id = entry.operation.id.clone();
    let token = claim_status_row(&authority, &operation_id, "attempt-restore").await;
    finish_status_row(
        &authority,
        &operation_id,
        token,
        cellhv_core_operations::TerminalOutcome::Succeeded(None),
    )
    .await;
    let replay = proto::lifecycle_service_server::LifecycleService::restore_snapshot(
        &server,
        Request::new(request()),
    )
    .await
    .expect("terminal replay ack");
    let ack = replay.into_inner().result.unwrap();
    assert_eq!(ack.status, chv_common::ACK_STATUS_OK);
    assert_eq!(ack.error_code, "");

    // Reusing the external operation id with different parameters is
    // refused and never creates a second journal row.
    let conflict = proto::lifecycle_service_server::LifecycleService::restore_snapshot(
        &server,
        Request::new(core_restore_snapshot_request(
            "op-core-restore-snapshot",
            "vm-core-restore",
            "snap-2",
            timestamp_e,
        )),
    )
    .await
    .expect_err("different parameters must not replay as success");
    assert!(
        matches!(
            conflict.code(),
            tonic::Code::AlreadyExists | tonic::Code::InvalidArgument
        ),
        "unexpected conflict code: {}",
        conflict.code()
    );
    let after = authority.operations().await.unwrap();
    assert_eq!(
        after
            .iter()
            .filter(
                |entry| entry.operation.kind == cellhv_core_types::OperationKind::RestoreSnapshot
            )
            .count(),
        1
    );
    assert_eq!(
        authority.vm(vmid).await.unwrap().resource_version,
        cellhv_core_types::ResourceVersion::ONE,
        "replays and conflicts must not bump the VM Core version"
    );

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// Row 4 review fix: the agent-level replay identity binds the caller's
/// positive `expected_generation` E (the CP desired generation), while the
/// Core CAS target resolves from the journaled envelope version on replay. A
/// retry with the same operation id, source, and desired generation G but a
/// different E is refused without journaling a second row, while the exact
/// same E replays even after the live Core VM version advances.
#[tokio::test]
async fn core_managed_restore_snapshot_replay_binds_expected_generation() {
    let (server, authority, _dir, join) = shim_server().await;
    submit_restore_test_vm(&authority, "vm-core-restore-e").await;
    let timestamp_e = 1_798_454_372_505_u64;
    assert_ne!(timestamp_e, 1, "E must differ from the Core VM version V=1");
    let request = |expected_generation: u64| {
        core_restore_snapshot_request(
            "op-core-restore-snapshot-e",
            "vm-core-restore-e",
            "snap-1",
            expected_generation,
        )
    };

    let first = proto::lifecycle_service_server::LifecycleService::restore_snapshot(
        &server,
        Request::new(request(timestamp_e)),
    )
    .await
    .expect("first timestamp-E restore must be accepted");
    assert_eq!(
        first.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS
    );

    let vmid = cellhv_core_types::VmId::new("vm-core-restore-e").unwrap();
    let operations = authority.operations().await.unwrap();
    let entries: Vec<_> = operations
        .iter()
        .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::RestoreSnapshot)
        .collect();
    assert_eq!(entries.len(), 1, "exactly one restore row journaled");
    let entry = entries[0];
    assert_eq!(
        entry.request["expected_vm_version"].as_u64(),
        Some(1),
        "the journaled envelope holds Core V=1"
    );
    let command: cellhv_core_operations::MutationCommand =
        serde_json::from_value(entry.request["command"].clone()).expect("command decodes");
    let cellhv_core_operations::MutationCommand::RestoreSnapshot {
        expected_generation,
        ..
    } = command
    else {
        panic!("expected RestoreSnapshot command");
    };
    assert_eq!(
        expected_generation,
        cellhv_core_types::ResourceVersion::new(timestamp_e).unwrap(),
        "the journaled command must carry E"
    );

    // Advance the live Core VM version V from 1 to 2 after journaling the
    // restore with V=1.
    advance_restore_test_vm_version(&authority, "vm-core-restore-e").await;
    assert_eq!(
        authority.vm(vmid.clone()).await.unwrap().resource_version,
        cellhv_core_types::ResourceVersion::new(2).unwrap()
    );

    // Same op/source/G with a different positive E is refused, not replayed,
    // even though the live Core V is now 2 and the journaled V is 1.
    let conflict = proto::lifecycle_service_server::LifecycleService::restore_snapshot(
        &server,
        Request::new(request(timestamp_e + 1)),
    )
    .await
    .expect_err("same operation id with changed E must not replay");
    assert!(
        matches!(
            conflict.code(),
            tonic::Code::AlreadyExists | tonic::Code::InvalidArgument
        ),
        "unexpected conflict code: {}",
        conflict.code()
    );

    // Exact same E resolves the journaled Core version V=1 (not the live V=2)
    // and replays without a second journal row.
    let replay = proto::lifecycle_service_server::LifecycleService::restore_snapshot(
        &server,
        Request::new(request(timestamp_e)),
    )
    .await
    .expect("exact same E replay must succeed after V advanced");
    assert_eq!(
        replay.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS
    );

    let after = authority.operations().await.unwrap();
    let restore_rows: Vec<_> = after
        .iter()
        .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::RestoreSnapshot)
        .collect();
    assert_eq!(restore_rows.len(), 1);
    assert_eq!(
        restore_rows[0].request["expected_vm_version"],
        serde_json::json!(1),
        "replay preserves the journaled Core CAS version V=1"
    );

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn core_managed_restore_snapshot_refuses_unqualified_requests_before_journal() {
    let (server, authority, _dir, join) = shim_server().await;
    submit_restore_test_vm(&authority, "vm-core-restore-bad").await;
    let base =
        || core_restore_snapshot_request("op-core-restore-bad", "vm-core-restore-bad", "snap-1", 1);
    let mut cases: Vec<(&'static str, proto::RestoreSnapshotRequest)> = Vec::new();
    let mut push = |label: &'static str, mutate: fn(&mut proto::RestoreSnapshotRequest)| {
        let mut request = base();
        mutate(&mut request);
        cases.push((label, request));
    };
    push("missing meta", |r| r.meta = None);
    push("target node mismatch", |r| {
        r.meta.as_mut().unwrap().target_node_id = "node-2".to_string()
    });
    push("request node mismatch", |r| {
        r.node_id = "node-2".to_string()
    });
    push("zero expected generation", |r| r.expected_generation = 0);
    push("overflow expected generation", |r| {
        r.expected_generation = (i64::MAX as u64) + 1
    });
    push("u64 max expected generation", |r| {
        r.expected_generation = u64::MAX
    });
    push("unsafe vm id traversal", |r| r.vm_id = "../vm".to_string());
    push("unsafe vm id slash", |r| r.vm_id = "vm/other".to_string());
    push("unsafe vm id whitespace", |r| {
        r.vm_id = "vm bad".to_string()
    });
    push("empty vm id", |r| r.vm_id = String::new());
    push("empty snapshot path", |r| r.source = String::new());
    push("dot snapshot path", |r| r.source = ".".to_string());
    push("dotdot snapshot path", |r| r.source = "..".to_string());
    push("relative multi component", |r| r.source = "a/b".to_string());
    push("trailing slash", |r| r.source = "snap-1/".to_string());
    push("double slash", |r| r.source = "/var//snap".to_string());
    push("dot segment", |r| r.source = "/var/./snap".to_string());
    push("parent traversal", |r| {
        r.source = "/var/../snap".to_string()
    });
    push("root only", |r| r.source = "/".to_string());
    push("nul byte", |r| r.source = "snap\0-1".to_string());
    push("unsafe final filename", |r| {
        r.source = "/var/snap name".to_string()
    });
    push("double dot final filename", |r| {
        r.source = "/var/snap..1".to_string()
    });
    push("too long path", |r| {
        r.source = format!("/{}", "a".repeat(4096))
    });

    for (label, request) in cases {
        let error = proto::lifecycle_service_server::LifecycleService::restore_snapshot(
            &server,
            Request::new(request),
        )
        .await
        .expect_err(label);
        let expected = if label == "request node mismatch" {
            tonic::Code::PermissionDenied
        } else {
            tonic::Code::InvalidArgument
        };
        assert_eq!(
            error.code(),
            expected,
            "{label} must be refused with {expected:?}: {error}"
        );
    }

    // A safe, structurally valid restore for an unknown VM fails before
    // journaling as not_found rather than guessing a version.
    let missing = proto::lifecycle_service_server::LifecycleService::restore_snapshot(
        &server,
        Request::new(core_restore_snapshot_request(
            "op-core-restore-unknown",
            "vm-core-restore-missing",
            "snap-1",
            1,
        )),
    )
    .await
    .expect_err("unknown VM must fail before journaling");
    assert_eq!(missing.code(), tonic::Code::NotFound, "{missing}");

    assert!(
        authority
            .operations()
            .await
            .unwrap()
            .iter()
            .all(|entry| entry.operation.kind != cellhv_core_types::OperationKind::RestoreSnapshot),
        "refused requests must journal nothing"
    );

    // A timestamp-shaped E != Core V is not a refusal: it is accepted and
    // journaled with command E and envelope expected_vm_version V, leaving the
    // journal-only VM version unchanged.
    let timestamp_e = 1_798_454_372_505_u64;
    let accepted = proto::lifecycle_service_server::LifecycleService::restore_snapshot(
        &server,
        Request::new(core_restore_snapshot_request(
            "op-core-restore-timestamp-e",
            "vm-core-restore-bad",
            "snap-1",
            timestamp_e,
        )),
    )
    .await
    .expect("timestamp E != Core V must be accepted");
    assert_eq!(
        accepted.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS
    );
    let after = authority.operations().await.unwrap();
    let restore_rows: Vec<_> = after
        .iter()
        .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::RestoreSnapshot)
        .collect();
    assert_eq!(restore_rows.len(), 1, "exactly one restore row journaled");
    let entry = restore_rows[0];
    assert_eq!(
        entry.request["expected_vm_version"].as_u64(),
        Some(1),
        "the envelope keeps Core V=1"
    );
    let command: cellhv_core_operations::MutationCommand =
        serde_json::from_value(entry.request["command"].clone()).expect("command decodes");
    let cellhv_core_operations::MutationCommand::RestoreSnapshot {
        expected_generation,
        ..
    } = command
    else {
        panic!("expected RestoreSnapshot command");
    };
    assert_eq!(
        expected_generation,
        cellhv_core_types::ResourceVersion::new(timestamp_e).unwrap(),
        "the journaled command keeps timestamp E"
    );
    assert_eq!(
        authority
            .vm(cellhv_core_types::VmId::new("vm-core-restore-bad").unwrap())
            .await
            .unwrap()
            .resource_version,
        cellhv_core_types::ResourceVersion::ONE,
        "journal-only restore must not bump the VM Core version"
    );

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// Legacy (non-core-managed) restore_snapshot keeps the direct runtime
/// path, ignores the additive expected_generation field, and performs the
/// stale-generation check; snapshot_vm is unchanged alongside it.
#[tokio::test]
async fn legacy_restore_snapshot_path_ignores_expected_generation_and_stays_non_core() {
    let (server, mock, _dir) = test_server_with_mock_runtime();
    let response = proto::lifecycle_service_server::LifecycleService::restore_snapshot(
        &server,
        Request::new(proto::RestoreSnapshotRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            source: "snap-legacy".to_string(),
            expected_generation: 0,
            prefault: None,
            memory_restore_mode: 0,
        }),
    )
    .await
    .expect("legacy restore snapshot must keep working with generation 0");
    let ack = response.into_inner().result.expect("ack result");
    assert_eq!(ack.status, chv_common::ACK_STATUS_OK);
    assert_eq!(ack.error_code, "");
    assert_eq!(ack.human_summary, "snapshot restored");

    // Stale observed generation still fails the legacy precondition check.
    {
        let mut cache = server.cache.lock().await;
        seed_vm_fragment_generation(&mut cache, "vm-stale-restore", "5");
    }
    let stale = proto::lifecycle_service_server::LifecycleService::restore_snapshot(
        &server,
        Request::new(proto::RestoreSnapshotRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-stale-restore".to_string(),
            source: "snap-legacy".to_string(),
            expected_generation: 0,
            prefault: None,
            memory_restore_mode: 0,
        }),
    )
    .await
    .expect_err("stale generation must still fail the legacy restore");
    assert_eq!(stale.code(), tonic::Code::FailedPrecondition);

    let snapshot = proto::lifecycle_service_server::LifecycleService::snapshot_vm(
        &server,
        Request::new(proto::SnapshotVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            destination: "/tmp/snap-legacy".to_string(),
        }),
    )
    .await
    .expect("legacy snapshot_vm must remain unchanged");
    let snapshot_ack = snapshot.into_inner().result.expect("ack result");
    assert_eq!(snapshot_ack.status, chv_common::ACK_STATUS_OK);
    assert_eq!(
        mock.snapshot_calls.lock().unwrap().as_slice(),
        [("vm-1".to_string(), "/tmp/snap-legacy".to_string())]
    );
}

/// #1259: explicit restore options are validated before journaling and
/// preserved in the Core RestoreSnapshot command.
#[tokio::test]
async fn core_managed_restore_snapshot_forwards_options_and_refuses_invalid_before_journal() {
    use chv_common::restore_options::{MemoryRestoreMode, RestoreOptions};

    let (server, authority, _dir, join) = shim_server().await;
    submit_restore_test_vm(&authority, "vm-core-restore-opts").await;
    let options = RestoreOptions {
        prefault: Some(false),
        memory_restore_mode: Some(MemoryRestoreMode::OnDemand),
    };
    let timestamp_e = 1_798_454_372_505_u64;
    let mut request = core_restore_snapshot_request(
        "op-core-restore-opts",
        "vm-core-restore-opts",
        "snap-1",
        timestamp_e,
    );
    request.prefault = options.prefault;
    request.memory_restore_mode = proto::MemoryRestoreMode::Ondemand as i32;
    let response = proto::lifecycle_service_server::LifecycleService::restore_snapshot(
        &server,
        Request::new(request),
    )
    .await
    .expect("valid explicit restore options must journal");
    assert_eq!(
        response.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS
    );
    let operations = authority.operations().await.unwrap();
    let entries: Vec<_> = operations
        .iter()
        .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::RestoreSnapshot)
        .collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].request["expected_vm_version"].as_u64(),
        Some(1),
        "the envelope keeps Core V=1"
    );
    let command: cellhv_core_operations::MutationCommand =
        serde_json::from_value(entries[0].request["command"].clone()).expect("command decodes");
    match command {
        cellhv_core_operations::MutationCommand::RestoreSnapshot {
            expected_generation,
            restore_options,
            ..
        } => {
            assert_eq!(
                expected_generation,
                cellhv_core_types::ResourceVersion::new(timestamp_e).unwrap(),
                "options must not disturb timestamp E binding"
            );
            assert_eq!(restore_options, options);
        }
        other => panic!("expected RestoreSnapshot command, got {other:?}"),
    }
    assert_eq!(
        authority
            .vm(cellhv_core_types::VmId::new("vm-core-restore-opts").unwrap())
            .await
            .unwrap()
            .resource_version,
        cellhv_core_types::ResourceVersion::ONE,
        "journal-only restore must not bump the VM Core version"
    );

    for (label, prefault, mode, expected) in [
        (
            "prefault + OnDemand",
            Some(true),
            proto::MemoryRestoreMode::Ondemand as i32,
            "'prefault' cannot be combined with 'memory_restore_mode=ondemand'",
        ),
        (
            "unknown enum",
            None,
            99,
            "unknown memory_restore_mode enum value 99",
        ),
    ] {
        let mut invalid = core_restore_snapshot_request(
            &format!("op-core-restore-opts-invalid-{label}"),
            "vm-core-restore-opts",
            "snap-1",
            timestamp_e,
        );
        invalid.prefault = prefault;
        invalid.memory_restore_mode = mode;
        let error = proto::lifecycle_service_server::LifecycleService::restore_snapshot(
            &server,
            Request::new(invalid),
        )
        .await
        .expect_err(label);
        assert_eq!(
            error.code(),
            tonic::Code::InvalidArgument,
            "{label}: {error}"
        );
        assert!(
            error.message().contains(expected),
            "{label}: expected {expected:?}, got {}",
            error.message()
        );
    }
    let after = authority.operations().await.unwrap();
    assert_eq!(
        after
            .iter()
            .filter(
                |entry| entry.operation.kind == cellhv_core_types::OperationKind::RestoreSnapshot
            )
            .count(),
        1,
        "refused options must not journal another restore row"
    );
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// #1259: the legacy direct-runtime restore validates options before any
/// side effect and forwards validated options to the runtime seam.
#[tokio::test]
async fn legacy_restore_snapshot_forwards_options_and_refuses_invalid_before_runtime() {
    use chv_common::restore_options::{MemoryRestoreMode, RestoreOptions};

    let (server, mock, _dir) = test_server_with_mock_runtime();
    let options = RestoreOptions {
        prefault: Some(true),
        memory_restore_mode: Some(MemoryRestoreMode::Copy),
    };
    let response = proto::lifecycle_service_server::LifecycleService::restore_snapshot(
        &server,
        Request::new(proto::RestoreSnapshotRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            source: "snap-legacy-opts".to_string(),
            expected_generation: 0,
            prefault: options.prefault,
            memory_restore_mode: proto::MemoryRestoreMode::Copy as i32,
        }),
    )
    .await
    .expect("legacy explicit options must forward");
    assert_eq!(
        response.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_OK
    );
    assert_eq!(
        mock.restore_snapshot_options.lock().unwrap().as_slice(),
        &[options],
        "legacy runtime must receive the exact validated options"
    );

    for (label, prefault, mode, expected) in [
        (
            "prefault + OnDemand",
            Some(true),
            proto::MemoryRestoreMode::Ondemand as i32,
            "'prefault' cannot be combined with 'memory_restore_mode=ondemand'",
        ),
        (
            "unknown enum",
            None,
            42,
            "unknown memory_restore_mode enum value 42",
        ),
    ] {
        let error = proto::lifecycle_service_server::LifecycleService::restore_snapshot(
            &server,
            Request::new(proto::RestoreSnapshotRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                vm_id: "vm-1".to_string(),
                source: "snap-legacy-opts".to_string(),
                expected_generation: 0,
                prefault,
                memory_restore_mode: mode,
            }),
        )
        .await
        .expect_err(label);
        assert_eq!(
            error.code(),
            tonic::Code::InvalidArgument,
            "{label}: {error}"
        );
        assert!(
            error.message().contains(expected),
            "{label}: expected {expected:?}, got {}",
            error.message()
        );
    }
    assert_eq!(
        mock.restore_snapshot_options.lock().unwrap().len(),
        1,
        "invalid options must not reach the runtime"
    );
}

/// #1080: on a core-managed node a standalone data-volume delete is
/// journaled as a volume-subject `DeleteVolume` Core operation carrying
/// durable owner/kind/class provenance. The first ack is in progress, the
/// read-only status RPC binds the same identity, and a replay after the
/// executor terminalizes the row Succeeded is the only ack that reports ok.
#[tokio::test]
async fn core_routed_delete_volume_journals_with_provenance_and_replays_terminal_success() {
    let (server, authority, _dir, join) = shim_server().await;
    let request = || proto::DeleteVolumeRequest {
        meta: Some(lifecycle_meta("op-1080-delete", "8")),
        node_id: "node-1".to_string(),
        volume_id: "vol-1080-delete".to_string(),
        backend_class: "local".to_string(),
        volume_spec_json: Vec::new(),
        expected_generation: 7,
        owner_id: "u-operator".to_string(),
        volume_kind: "data".to_string(),
        create_reclaim_operation_id: None,
        create_reclaim_vm_id: None,
    };

    let first = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("core-managed volume delete must be accepted for journaling");
    assert_eq!(
        first.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS,
        "submit alone is not success"
    );

    let operations = authority.operations().await.unwrap();
    let entry = operations
        .iter()
        .find(|entry| entry.operation.kind == cellhv_core_types::OperationKind::DeleteVolume)
        .expect("delete_volume must be journaled");
    assert_eq!(
        entry.operation.subject,
        cellhv_core_types::OperationSubject::Volume(
            cellhv_core_types::VolumeId::new("vol-1080-delete").unwrap()
        )
    );
    assert_eq!(
        entry
            .request_metadata
            .as_ref()
            .expect("request metadata")
            .external_operation_id,
        "op-1080-delete"
    );
    // F1: caller expected_generation (7) and dispatch target
    // meta.desired_state_version (8) are carried separately.
    let envelope = cellhv_core_operations::CanonicalRequest::try_from_value(&entry.request)
        .expect("canonical request parse")
        .expect("canonical envelope");
    assert_eq!(
        envelope.command,
        cellhv_core_operations::MutationCommand::DeleteVolume {
            volume_id: cellhv_core_types::VolumeId::new("vol-1080-delete").unwrap(),
            source_generation: cellhv_core_types::ResourceVersion::new(8).unwrap(),
            expected_generation: cellhv_core_types::ResourceVersion::new(7).unwrap(),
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
    );
    let operation_id = entry.operation.id.clone();

    let status = observe_core_status(
        &server,
        core_status_request(
            "op-1080-delete",
            proto::CoreOperationKind::DeleteVolume,
            "vol-1080-delete",
            8,
        ),
    )
    .await
    .expect("delete status is readable");
    let observation = observed_operation(status);
    assert_eq!(
        observation.state,
        proto::CoreOperationState::Accepted as i32
    );
    assert_eq!(
        observation.kind,
        proto::CoreOperationKind::DeleteVolume as i32
    );
    assert_eq!(observation.subject_id, "vol-1080-delete");

    let execution = authority.execution_handle();
    let token = cellhv_core_operations::AttemptToken::new("delete-success-attempt").unwrap();
    execution
        .claim_attempt(operation_id.clone(), token.clone())
        .await
        .expect("claim the accepted delete");
    execution
        .finish(
            operation_id,
            token,
            cellhv_core_operations::TerminalOutcome::Succeeded(None),
        )
        .await
        .expect("terminalize the delete as succeeded");

    let replay = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("replay must return an ack, not an RPC error");
    let ack = replay.into_inner().result.expect("ack result");
    assert_eq!(ack.status, chv_common::ACK_STATUS_OK);
    assert_eq!(ack.error_code, "");

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// #1080: core-managed delete refuses unsafe provenance, unbounded class
/// identity, and misrouted requests before any journal row is written.
#[tokio::test]
async fn core_routed_delete_volume_refuses_unsafe_provenance_and_wrong_node() {
    let (server, authority, _dir, join) = shim_server().await;
    let base = || proto::DeleteVolumeRequest {
        meta: Some(lifecycle_meta("op-1080-refuse", "4")),
        node_id: "node-1".to_string(),
        volume_id: "vol-1080-refuse".to_string(),
        backend_class: "local".to_string(),
        volume_spec_json: Vec::new(),
        expected_generation: 4,
        owner_id: "u-operator".to_string(),
        volume_kind: "data".to_string(),
        create_reclaim_operation_id: None,
        create_reclaim_vm_id: None,
    };

    let mut missing_owner = base();
    missing_owner.owner_id.clear();
    let mut unsafe_owner = base();
    unsafe_owner.owner_id = "../u-operator".to_string();
    let mut non_data = base();
    non_data.volume_kind = "root".to_string();
    let mut malformed_nfs = base();
    malformed_nfs.backend_class = "nfs".to_string();
    let mut wrong_node = base();
    wrong_node.node_id = "node-2".to_string();
    let mut zero_expected = base();
    zero_expected.expected_generation = 0;
    let mut misdirected_meta = base();
    misdirected_meta.meta.as_mut().unwrap().target_node_id = "node-2".to_string();

    for (label, request) in [
        ("missing owner", missing_owner),
        ("unsafe owner", unsafe_owner),
        ("non-data kind", non_data),
        ("malformed nfs identity", malformed_nfs),
        ("zero expected generation", zero_expected),
        ("misdirected meta target", misdirected_meta),
    ] {
        let status = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(request),
        )
        .await
        .expect_err(label);
        assert_eq!(
            status.code(),
            tonic::Code::InvalidArgument,
            "{label} must be refused before journaling"
        );
    }
    let status = proto::lifecycle_service_server::LifecycleService::delete_volume(
        &server,
        Request::new(wrong_node),
    )
    .await
    .expect_err("wrong node must be refused");
    assert_eq!(status.code(), tonic::Code::PermissionDenied);
    assert!(
        authority.operations().await.unwrap().is_empty(),
        "refused delete requests must not journal a Core operation"
    );

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// M6a/#938: an idempotent replay of a snapshot operation whose Core
/// journal entry is terminally FAILED must not be acked `"ok"`. The first
/// submission only journals the command (`"in_progress"`), and a replay
/// while the executor holds it is still `"in_progress"`; after the
/// executor terminalizes the Core operation, re-dispatching the same
/// operation id returns the existing journal row, and the handler must
/// surface that failure (with its journaled code) so the CP does not
/// record a false success.
#[tokio::test]
async fn core_routed_snapshot_replay_of_terminal_failure_is_not_acked_ok() {
    let (server, authority, _dir, join) = shim_server().await;
    let request = || proto::SnapshotVolumeRequest {
        meta: Some(lifecycle_meta("op-e04-replay", "3")),
        node_id: "node-1".to_string(),
        volume_id: "vol-e04-replay".to_string(),
        snapshot_name: "snap-replay".to_string(),
    };

    let first = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("first core-managed snapshot must be accepted");
    assert_eq!(
        first.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS,
        "submit alone is not success"
    );

    let entry = authority
        .operations()
        .await
        .unwrap()
        .into_iter()
        .find(|entry| entry.operation.kind == cellhv_core_types::OperationKind::SnapshotVolume)
        .expect("snapshot operation must be journaled");
    let operation_id = entry.operation.id.clone();
    let execution = authority.execution_handle();
    let token = cellhv_core_operations::AttemptToken::new("terminal-replay-attempt").unwrap();
    execution
        .claim_attempt(operation_id.clone(), token.clone())
        .await
        .expect("claim the accepted snapshot");

    // Running is still not success: the executor has not finished.
    let running = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("a replay while running must return an ack");
    assert_eq!(
        running.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS,
        "a Running journal row is in progress"
    );

    execution
        .finish(
            operation_id,
            token,
            cellhv_core_operations::TerminalOutcome::Failed(serde_json::json!({
                "code": "SNAPSHOT_IN_USE",
                "reason": "source attached to vm-live",
            })),
        )
        .await
        .expect("terminalize the snapshot as failed");

    let replay = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("replay must return an ack, not an RPC error");
    let ack = replay.into_inner().result.expect("ack result");
    assert_eq!(
        ack.status,
        chv_common::ACK_STATUS_FAILED,
        "a terminal Core failure is not an ok ack"
    );
    assert_eq!(ack.error_code, "SNAPSHOT_IN_USE");
    assert!(
        ack.human_summary.contains("terminally"),
        "the ack must name the journaled terminal state: {}",
        ack.human_summary
    );

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// #938: a snapshot replayed after the executor terminalized it
/// `Succeeded` is the only journal state that acks `"ok"`.
#[tokio::test]
async fn core_routed_snapshot_replay_of_terminal_success_is_acked_ok() {
    let (server, authority, _dir, join) = shim_server().await;
    let request = || proto::SnapshotVolumeRequest {
        meta: Some(lifecycle_meta("op-e04-success", "3")),
        node_id: "node-1".to_string(),
        volume_id: "vol-e04-success".to_string(),
        snapshot_name: "snap-success".to_string(),
    };

    let first = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("first core-managed snapshot must be accepted");
    assert_eq!(
        first.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS,
        "submit alone is not success"
    );

    let entry = authority
        .operations()
        .await
        .unwrap()
        .into_iter()
        .find(|entry| entry.operation.kind == cellhv_core_types::OperationKind::SnapshotVolume)
        .expect("snapshot operation must be journaled");
    let operation_id = entry.operation.id.clone();
    let execution = authority.execution_handle();
    let token = cellhv_core_operations::AttemptToken::new("terminal-success-attempt").unwrap();
    execution
        .claim_attempt(operation_id.clone(), token.clone())
        .await
        .expect("claim the accepted snapshot");
    execution
        .finish(
            operation_id,
            token,
            cellhv_core_operations::TerminalOutcome::Succeeded(None),
        )
        .await
        .expect("terminalize the snapshot as succeeded");

    let replay = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
        &server,
        Request::new(request()),
    )
    .await
    .expect("replay must return an ack, not an RPC error");
    let ack = replay.into_inner().result.expect("ack result");
    assert_eq!(
        ack.status,
        chv_common::ACK_STATUS_OK,
        "only a Succeeded journal row may ack ok"
    );
    assert_eq!(ack.error_code, "");

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// Shared fixture for the desired-state shim tests: a real authority over
/// a real Core journal (execution is not driven — submit-time behavior is
/// what the shim owns). The returned guards keep the journal directory
/// and actor alive for the test's duration; dropping them shuts the
/// actor down gracefully.
async fn shim_server() -> (
    AgentServer,
    cellhv_core_operations::AuthorityHandle,
    tempfile::TempDir,
    cellhv_core_operations::AuthorityActorJoin,
) {
    let dir = tempfile::tempdir().unwrap();
    // The store requires the fresh Core parent to be an euid-owned 0700
    // directory; tempdir's mode depends on the host umask, so pin it
    // explicitly (same pattern as the cellhv-core-store test suite).
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let host = cellhv_core_types::HostIdentity {
        id: cellhv_core_types::HostId::new("agent-server-test-host").unwrap(),
        resource_version: cellhv_core_types::ResourceVersion::ONE,
    };
    let service =
        cellhv_core_operations::OperationService::create_new(&dir.path().join("core.db"), &host)
            .unwrap();
    let (authority, join) = cellhv_core_operations::AuthorityActor::spawn(service, 16).unwrap();
    let mut server = test_server();
    server.core_authority = Some(authority.clone());
    (server, authority, dir, join)
}

// ---------------------------------------------------------------------
// #947: read-only Core journal status observation
// ---------------------------------------------------------------------

fn core_status_request(
    operation_id: &str,
    kind: proto::CoreOperationKind,
    subject_id: &str,
    generation: u64,
) -> proto::GetOperationStatusRequest {
    proto::GetOperationStatusRequest {
        meta: Some(lifecycle_meta(operation_id, &generation.to_string())),
        kind: kind as i32,
        subject_id: subject_id.to_string(),
        generation,
        ..Default::default()
    }
}

fn core_migration_status_request(
    operation_id: &str,
    kind: proto::CoreOperationKind,
    subject_id: &str,
    generation: u64,
    migration_id: &str,
    role: proto::MigrationRole,
) -> proto::GetOperationStatusRequest {
    let mut request = core_status_request(operation_id, kind, subject_id, generation);
    request.migration_id = migration_id.to_string();
    request.role = role as i32;
    request
}

async fn observe_core_status(
    server: &AgentServer,
    request: proto::GetOperationStatusRequest,
) -> Result<proto::GetOperationStatusResponse, Status> {
    proto::lifecycle_service_server::LifecycleService::get_operation_status(
        server,
        Request::new(request),
    )
    .await
    .map(tonic::Response::into_inner)
}

fn status_volume(volume_id: &str) -> cellhv_core_types::VolumeId {
    cellhv_core_types::VolumeId::new(volume_id).unwrap()
}

/// Seed one VM in the Core store for migration status fixtures. Source
/// roles need observed+requested Running; destination/cancel fixtures
/// accept a stopped VM. Returns the current VM resource version.
async fn ensure_status_vm(
    authority: &cellhv_core_operations::AuthorityHandle,
    vm_id_text: &str,
    running: bool,
) -> cellhv_core_types::ResourceVersion {
    let vm_id = cellhv_core_types::VmId::new(vm_id_text).unwrap();
    match authority.vm(vm_id.clone()).await {
        Ok(vm) => return vm.resource_version,
        Err(cellhv_core_operations::AuthorityActorError::Service(error))
            if error.class() == cellhv_core_operations::ErrorClass::NotFound => {}
        Err(error) => panic!("status fixture vm read failed: {error}"),
    }
    let create_id =
        cellhv_core_types::OperationId::new(format!("status-create-{vm_id_text}")).unwrap();
    authority
        .submit(cellhv_core_operations::SubmitMutation {
            operation_id: create_id,
            idempotency_scope: format!("status-tests/{vm_id_text}"),
            idempotency_key: cellhv_core_types::IdempotencyKey::new(format!(
                "status-create-{vm_id_text}"
            ))
            .unwrap(),
            expected_vm_version: Some(cellhv_core_types::ResourceVersion::ONE),
            metadata: cellhv_core_types::OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: format!("status-create-ext-{vm_id_text}"),
                request_unix_ms: 1,
                legacy_generation: None,
            },
            command: cellhv_core_operations::MutationCommand::CreateVm {
                definition: cellhv_core_types::VmDefinition {
                    balloon: None,
                    id: vm_id.clone(),

                    display_name: None,
                    description: None,
                    labels: std::collections::BTreeMap::new(),
                    name: format!("vm-{vm_id_text}"),
                    boot: cellhv_core_types::BootSpec::new("/kernel").unwrap(),
                    compute: cellhv_core_types::ComputeSpec::new(2, 1024).unwrap(),
                    storage: vec![],
                    networks: vec![],
                    requested_power_state: if running {
                        cellhv_core_types::RequestedPowerState::Running
                    } else {
                        cellhv_core_types::RequestedPowerState::Stopped
                    },
                    observed_power_state: cellhv_core_types::ObservedPowerState::Unknown,
                    resource_version: cellhv_core_types::ResourceVersion::ONE,
                    cloud_init_userdata: None,
                    hypervisor_tuning: None,
                    vsock: None,
                    platform: None,
                    media: Vec::new(),
                    boot_order: Vec::new(),
                },
            },
        })
        .await
        .unwrap();
    authority
        .persist_observed_vm_state(
            vm_id.clone(),
            if running {
                cellhv_core_types::ObservedPowerState::Running
            } else {
                cellhv_core_types::ObservedPowerState::Stopped
            },
        )
        .await
        .unwrap();
    if running {
        let expected = authority.vm(vm_id.clone()).await.unwrap().resource_version;
        authority
            .submit(cellhv_core_operations::SubmitMutation {
                operation_id: cellhv_core_types::OperationId::new(format!(
                    "status-start-{vm_id_text}"
                ))
                .unwrap(),
                idempotency_scope: format!("status-tests/{vm_id_text}/start"),
                idempotency_key: cellhv_core_types::IdempotencyKey::new(format!(
                    "status-start-{vm_id_text}"
                ))
                .unwrap(),
                expected_vm_version: Some(expected),
                metadata: cellhv_core_types::OperationRequestMetadata {
                    requested_by: "test-requester".to_owned(),
                    external_operation_id: format!("status-start-ext-{vm_id_text}"),
                    request_unix_ms: 1,
                    legacy_generation: None,
                },
                command: cellhv_core_operations::MutationCommand::StartVm {
                    vm_id: vm_id.clone(),
                },
            })
            .await
            .unwrap();
    }
    authority.vm(vm_id).await.unwrap().resource_version
}

/// Submit a migration journal row whose deterministic operation id,
/// subject, external operation id, and legacy generation match the
/// migration status request identity.
#[allow(clippy::too_many_arguments)]
async fn submit_migration_status_row(
    authority: &cellhv_core_operations::AuthorityHandle,
    node_id: &str,
    kind: proto::CoreOperationKind,
    subject_id: &str,
    external_operation_id: &str,
    generation: u64,
    migration_id: &str,
    role: proto::MigrationRole,
    expected_vm_version: cellhv_core_types::ResourceVersion,
) -> cellhv_core_types::OperationId {
    let _ = node_id;
    let migration_id_value = cellhv_core_types::MigrationId::new(migration_id).unwrap();
    let vm_id = cellhv_core_types::VmId::new(subject_id).unwrap();
    let (operation_id, command) = match kind {
        proto::CoreOperationKind::MigrateVmSource
        | proto::CoreOperationKind::MigrateVmDestination => {
            let migration_role = match role {
                proto::MigrationRole::Source => cellhv_core_types::MigrationRole::Source,
                proto::MigrationRole::Destination => cellhv_core_types::MigrationRole::Destination,
                proto::MigrationRole::Unspecified => {
                    panic!("migration status fixture needs an explicit role")
                }
            };
            (
                cellhv_core_types::migration_operation_id(&migration_id_value, migration_role)
                    .unwrap(),
                cellhv_core_operations::MutationCommand::MigrateVm {
                    migration_id: migration_id_value.clone(),
                    vm_id,
                    role: migration_role,
                    peer_node_id: cellhv_core_types::HostId::new("peer-node-2").unwrap(),
                    mode: cellhv_core_types::MigrationMode::SharedStorageMemory,
                    expected_placement_generation: cellhv_core_types::ResourceVersion::new(3)
                        .unwrap(),
                    handoff_epoch: cellhv_core_types::ResourceVersion::new(4).unwrap(),
                    receiver_url: "tcp://10.0.0.2:49152".to_owned(),
                    destination_vm_definition: None,
                    downtime_ms: None,
                    timeout_s: None,
                    timeout_strategy: None,
                    connections: None,
                    stream_security: 0,
                    migration_tls_ca_sha256: String::new(),
                },
            )
        }
        proto::CoreOperationKind::CancelMigration => {
            let target_role = match role {
                proto::MigrationRole::Source => cellhv_core_types::MigrationRole::Source,
                proto::MigrationRole::Destination => cellhv_core_types::MigrationRole::Destination,
                proto::MigrationRole::Unspecified => {
                    panic!("cancel status fixture needs an explicit target role")
                }
            };
            (
                cellhv_core_types::migration_cancel_operation_id(&migration_id_value, target_role)
                    .unwrap(),
                cellhv_core_operations::MutationCommand::CancelMigration {
                    migration_id: migration_id_value.clone(),
                    vm_id,
                    target_role,
                    target_operation_id: cellhv_core_types::migration_operation_id(
                        &migration_id_value,
                        target_role,
                    )
                    .unwrap(),
                    expected_placement_generation: cellhv_core_types::ResourceVersion::new(3)
                        .unwrap(),
                    handoff_epoch: cellhv_core_types::ResourceVersion::new(4).unwrap(),
                },
            )
        }
        other => panic!("expected a migration status kind, got {other:?}"),
    };
    submit_status_row_raw(
        authority,
        operation_id.clone(),
        command,
        Some(expected_vm_version),
        external_operation_id,
        Some(generation),
        &format!("{external_operation_id}-{migration_id}"),
    )
    .await;
    operation_id
}

/// Submit a journal row whose derived Core id, external operation id,
/// subject, and legacy generation are exactly the identity the status
/// read must bind to.
async fn submit_status_row(
    authority: &cellhv_core_operations::AuthorityHandle,
    node_id: &str,
    kind: proto::CoreOperationKind,
    subject_id: &str,
    external_operation_id: &str,
    generation: u64,
) -> cellhv_core_types::OperationId {
    let mut expected_vm_version = None;
    if matches!(
        kind,
        proto::CoreOperationKind::MigrateVmSource
            | proto::CoreOperationKind::MigrateVmDestination
            | proto::CoreOperationKind::CancelMigration
    ) {
        let migration_id = format!("mig-status-{subject_id}");
        let (role, running) = match kind {
            proto::CoreOperationKind::MigrateVmSource => (proto::MigrationRole::Source, true),
            proto::CoreOperationKind::MigrateVmDestination => {
                (proto::MigrationRole::Destination, false)
            }
            proto::CoreOperationKind::CancelMigration => (proto::MigrationRole::Source, true),
            _ => unreachable!(),
        };
        let expected_vm_version = ensure_status_vm(authority, subject_id, running).await;
        return submit_migration_status_row(
            authority,
            node_id,
            kind,
            subject_id,
            external_operation_id,
            generation,
            &migration_id,
            role,
            expected_vm_version,
        )
        .await;
    }
    let (operation_id, command) = match kind {
        proto::CoreOperationKind::SnapshotVolume => {
            let volume_id = status_volume(subject_id);
            (
                crate::legacy_core_adapter::legacy_volume_operation_id(
                    node_id,
                    &volume_id,
                    external_operation_id,
                )
                .unwrap(),
                cellhv_core_operations::MutationCommand::SnapshotVolume {
                    volume_id,
                    snapshot_name: "snap-status".to_owned(),
                    source_generation: cellhv_core_types::ResourceVersion::ONE,
                },
            )
        }
        proto::CoreOperationKind::CloneVolume => {
            let target_volume_id = status_volume(subject_id);
            (
                crate::legacy_core_adapter::legacy_volume_operation_id(
                    node_id,
                    &target_volume_id,
                    external_operation_id,
                )
                .unwrap(),
                cellhv_core_operations::MutationCommand::CloneVolume {
                    source_volume_id: status_volume("vol-status-clone-source"),
                    target_volume_id,
                    snapshot_name: "clone-status".to_owned(),
                    source_generation: cellhv_core_types::ResourceVersion::ONE,
                },
            )
        }
        proto::CoreOperationKind::CreateVolume => {
            let volume_id = status_volume(subject_id);
            (
                crate::legacy_core_adapter::legacy_volume_operation_id(
                    node_id,
                    &volume_id,
                    external_operation_id,
                )
                .unwrap(),
                cellhv_core_operations::MutationCommand::CreateVolume {
                    volume_id,
                    source_generation: cellhv_core_types::ResourceVersion::ONE,
                    backend_class: "local".to_owned(),
                    size_bytes: 1024,
                    image_type: None,
                    migratable: None,
                    nfs_mount_path: None,
                    nfs_fsid: None,
                    owner_id: "u-operator".to_owned(),
                    volume_kind: "data".to_owned(),
                },
            )
        }
        proto::CoreOperationKind::ResizeVolume => {
            let volume_id = status_volume(subject_id);
            (
                crate::legacy_core_adapter::legacy_volume_operation_id(
                    node_id,
                    &volume_id,
                    external_operation_id,
                )
                .unwrap(),
                cellhv_core_operations::MutationCommand::ResizeVolume {
                    volume_id,
                    source_generation: cellhv_core_types::ResourceVersion::ONE,
                    expected_generation: cellhv_core_types::ResourceVersion::ONE,
                    backend_class: "local".to_owned(),
                    size_bytes: 2048,
                    current_size_bytes: 1024,
                    image_type: Some("raw".to_owned()),
                    migratable: Some(true),
                    nfs_mount_path: None,
                    nfs_fsid: None,
                    owner_id: "u-operator".to_owned(),
                    volume_kind: "data".to_owned(),
                    attached_vm_id: None,
                    online: false,
                    attachment_id: None,
                },
            )
        }
        proto::CoreOperationKind::DeleteVolume => {
            let volume_id = status_volume(subject_id);
            (
                crate::legacy_core_adapter::legacy_volume_operation_id(
                    node_id,
                    &volume_id,
                    external_operation_id,
                )
                .unwrap(),
                cellhv_core_operations::MutationCommand::DeleteVolume {
                    volume_id,
                    source_generation: cellhv_core_types::ResourceVersion::ONE,
                    expected_generation: cellhv_core_types::ResourceVersion::ONE,
                    backend_class: "local".to_owned(),
                    nfs_mount_path: None,
                    nfs_fsid: None,
                    image_type: None,
                    migratable: None,
                    owner_id: "u-operator".to_owned(),
                    volume_kind: "data".to_owned(),
                    create_reclaim_operation_id: None,
                    create_reclaim_vm_id: None,
                },
            )
        }
        proto::CoreOperationKind::DeleteVolumeSnapshot => {
            let volume_id = status_volume(subject_id);
            (
                crate::legacy_core_adapter::legacy_volume_operation_id(
                    node_id,
                    &volume_id,
                    external_operation_id,
                )
                .unwrap(),
                cellhv_core_operations::MutationCommand::DeleteVolumeSnapshot {
                    volume_id,
                    snapshot_name: "snap-status".to_owned(),
                    source_generation: cellhv_core_types::ResourceVersion::ONE,
                    expected_generation: cellhv_core_types::ResourceVersion::ONE,
                    backend_class: "local".to_owned(),
                    volume_spec_json: Vec::new(),
                    owner_id: "u-status".to_owned(),
                    volume_kind: "data".to_owned(),
                },
            )
        }
        proto::CoreOperationKind::RestoreVolume => {
            let volume_id = status_volume(subject_id);
            (
                crate::legacy_core_adapter::legacy_volume_operation_id(
                    node_id,
                    &volume_id,
                    external_operation_id,
                )
                .unwrap(),
                cellhv_core_operations::MutationCommand::RestoreVolume {
                    volume_id,
                    snapshot_name: "snap-status".to_owned(),
                    source_generation: cellhv_core_types::ResourceVersion::ONE,
                    expected_generation: cellhv_core_types::ResourceVersion::ONE,
                    backend_class: "local".to_owned(),
                    volume_spec_json: Vec::new(),
                    owner_id: "u-status".to_owned(),
                    volume_kind: "data".to_owned(),
                },
            )
        }
        proto::CoreOperationKind::RestoreSnapshot => {
            let vm_id = cellhv_core_types::VmId::new(subject_id).unwrap();
            (
                crate::legacy_core_adapter::legacy_operation_id(
                    node_id,
                    &vm_id,
                    external_operation_id,
                )
                .unwrap(),
                cellhv_core_operations::MutationCommand::RestoreSnapshot {
                    vm_id,
                    snapshot_path: "vm-restore-snapshot-status".to_owned(),
                    expected_generation: cellhv_core_types::ResourceVersion::ONE,
                    restore_options: Default::default(),
                },
            )
        }
        proto::CoreOperationKind::SnapshotVm => {
            let vm_id = cellhv_core_types::VmId::new(subject_id).unwrap();
            (
                crate::legacy_core_adapter::legacy_operation_id(
                    node_id,
                    &vm_id,
                    external_operation_id,
                )
                .unwrap(),
                cellhv_core_operations::MutationCommand::SnapshotVm {
                    vm_id,
                    snapshot_name: "vm-snap-status".to_owned(),
                },
            )
        }
        proto::CoreOperationKind::InjectNmiVm => {
            let vm_id = cellhv_core_types::VmId::new(subject_id).unwrap();
            // InjectNmiVm is journal-only but still requires an expected
            // VM version matching a durable strict-running VM.
            expected_vm_version = Some(ensure_status_vm(authority, subject_id, true).await);
            (
                crate::legacy_core_adapter::legacy_operation_id(
                    node_id,
                    &vm_id,
                    external_operation_id,
                )
                .unwrap(),
                cellhv_core_operations::MutationCommand::InjectNmiVm { vm_id },
            )
        }
        proto::CoreOperationKind::StartVm => {
            let vm_id = cellhv_core_types::VmId::new(subject_id).unwrap();
            expected_vm_version = Some(ensure_status_vm(authority, subject_id, false).await);
            (
                crate::legacy_core_adapter::legacy_operation_id(
                    node_id,
                    &vm_id,
                    external_operation_id,
                )
                .unwrap(),
                cellhv_core_operations::MutationCommand::StartVm { vm_id },
            )
        }
        proto::CoreOperationKind::AttachIsoMedia => {
            let vm_id = cellhv_core_types::VmId::new(subject_id).unwrap();
            (
                crate::legacy_core_adapter::legacy_operation_id(
                    node_id,
                    &vm_id,
                    external_operation_id,
                )
                .unwrap(),
                cellhv_core_operations::MutationCommand::AttachIsoMedia {
                    vm_id: vm_id.clone(),
                    attachment: cellhv_core_types::IsoMediaAttachmentRef {
                        attachment_id: "media-status".to_owned(),
                        source_path: "/var/lib/chv/media/status.iso".to_owned(),
                    },
                },
            )
        }
        proto::CoreOperationKind::DetachIsoMedia => {
            let vm_id = cellhv_core_types::VmId::new(subject_id).unwrap();
            (
                crate::legacy_core_adapter::legacy_operation_id(
                    node_id,
                    &vm_id,
                    external_operation_id,
                )
                .unwrap(),
                cellhv_core_operations::MutationCommand::DetachIsoMedia {
                    vm_id: vm_id.clone(),
                    attachment_id: "media-status".to_owned(),
                },
            )
        }
        proto::CoreOperationKind::UpdateBootOrder => {
            let vm_id = cellhv_core_types::VmId::new(subject_id).unwrap();
            (
                crate::legacy_core_adapter::legacy_operation_id(
                    node_id,
                    &vm_id,
                    external_operation_id,
                )
                .unwrap(),
                cellhv_core_operations::MutationCommand::UpdateBootOrder {
                    vm_id: vm_id.clone(),
                    ordered_attachment_ids: Vec::new(),
                },
            )
        }
        proto::CoreOperationKind::UpdateVm => {
            let vm_id = cellhv_core_types::VmId::new(subject_id).unwrap();
            (
                crate::legacy_core_adapter::legacy_operation_id(
                    node_id,
                    &vm_id,
                    external_operation_id,
                )
                .unwrap(),
                cellhv_core_operations::MutationCommand::UpdateVm {
                    definition: cellhv_core_types::VmDefinition {
                        balloon: None,
                        id: vm_id,

                        display_name: None,
                        description: None,
                        labels: std::collections::BTreeMap::new(),
                        name: "vm-update-status".to_owned(),
                        boot: cellhv_core_types::BootSpec::new("/kernel").unwrap(),
                        compute: cellhv_core_types::ComputeSpec::new(2, 1024).unwrap(),
                        storage: vec![],
                        networks: vec![],
                        requested_power_state: cellhv_core_types::RequestedPowerState::Running,
                        observed_power_state: cellhv_core_types::ObservedPowerState::Unknown,
                        resource_version: cellhv_core_types::ResourceVersion::new(2).unwrap(),
                        cloud_init_userdata: None,
                        hypervisor_tuning: None,
                        vsock: None,
                        platform: None,
                        media: Vec::new(),
                        boot_order: Vec::new(),
                    },
                },
            )
        }
        proto::CoreOperationKind::MigrateVmSource
        | proto::CoreOperationKind::MigrateVmDestination
        | proto::CoreOperationKind::CancelMigration => {
            unreachable!("migration status kinds are handled above")
        }
        proto::CoreOperationKind::Unspecified => {
            panic!("the test helper needs a concrete core operation kind")
        }
    };
    submit_status_row_raw(
        authority,
        operation_id.clone(),
        command,
        expected_vm_version,
        external_operation_id,
        Some(generation),
        external_operation_id,
    )
    .await;
    operation_id
}

/// Submit a journal row with independently chosen identity inputs, so a
/// test can make one identity component disagree with the rest (the
/// anti-misattribution probes).
async fn submit_status_row_raw(
    authority: &cellhv_core_operations::AuthorityHandle,
    operation_id: cellhv_core_types::OperationId,
    command: cellhv_core_operations::MutationCommand,
    expected_vm_version: Option<cellhv_core_types::ResourceVersion>,
    external_operation_id: &str,
    legacy_generation: Option<u64>,
    scope: &str,
) {
    authority
        .submit(cellhv_core_operations::SubmitMutation {
            operation_id,
            idempotency_scope: format!("status-tests/{scope}"),
            idempotency_key: cellhv_core_types::IdempotencyKey::new(format!(
                "status-tests-{scope}"
            ))
            .unwrap(),
            expected_vm_version,
            metadata: cellhv_core_types::OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: external_operation_id.to_owned(),
                request_unix_ms: 1,
                legacy_generation,
            },
            command,
        })
        .await
        .unwrap();
}

async fn claim_status_row(
    authority: &cellhv_core_operations::AuthorityHandle,
    operation_id: &cellhv_core_types::OperationId,
    token: &str,
) -> cellhv_core_operations::AttemptToken {
    let token = cellhv_core_operations::AttemptToken::new(token).unwrap();
    assert!(matches!(
        authority
            .execution_handle()
            .claim_attempt(operation_id.clone(), token.clone())
            .await
            .unwrap(),
        cellhv_core_operations::ClaimResult::Acquired(_)
    ));
    token
}

async fn finish_status_row(
    authority: &cellhv_core_operations::AuthorityHandle,
    operation_id: &cellhv_core_types::OperationId,
    token: cellhv_core_operations::AttemptToken,
    outcome: cellhv_core_operations::TerminalOutcome,
) {
    authority
        .execution_handle()
        .finish(operation_id.clone(), token, outcome)
        .await
        .unwrap();
}

fn observed_operation(
    response: proto::GetOperationStatusResponse,
) -> proto::CoreOperationObservation {
    response
        .operation
        .expect("status response carries an observation")
}

/// #947: the read-only status RPC reports every reachable Core journal
/// state, with the journal identity echoed for the control plane to
/// re-bind. Terminal failure details use the same extraction/fallback as
/// the terminal ack path, so a malformed body still yields the
/// deterministic `CORE_OPERATION_FAILED` / "core operation is terminal".
///
/// `Running` plus the durable restart-interruption marker is
/// `INSPECT_REQUIRED` (never terminal), while `Running` without it is in
/// flight. The handler must not mutate the journal: the full journal and
/// event stream are compared before and after every read below.
#[tokio::test]
async fn core_operation_status_maps_every_journal_state() {
    let (server, authority, _dir, join) = shim_server().await;
    let node = "node-1";

    submit_status_row(
        &authority,
        node,
        proto::CoreOperationKind::SnapshotVolume,
        "vol-status-accepted",
        "op-status-accepted",
        3,
    )
    .await;

    let running = submit_status_row(
        &authority,
        node,
        proto::CoreOperationKind::SnapshotVolume,
        "vol-status-running",
        "op-status-running",
        3,
    )
    .await;
    claim_status_row(&authority, &running, "attempt-status-running").await;

    let interrupted = submit_status_row(
        &authority,
        node,
        proto::CoreOperationKind::SnapshotVolume,
        "vol-status-interrupted",
        "op-status-interrupted",
        3,
    )
    .await;
    claim_status_row(&authority, &interrupted, "attempt-status-interrupted").await;
    authority
        .execution_handle()
        .mark_operation_abandoned(interrupted.clone(), "ambiguous".to_owned())
        .await
        .unwrap();

    let succeeded = submit_status_row(
        &authority,
        node,
        proto::CoreOperationKind::SnapshotVolume,
        "vol-status-succeeded",
        "op-status-succeeded",
        3,
    )
    .await;
    let token = claim_status_row(&authority, &succeeded, "attempt-status-succeeded").await;
    finish_status_row(
        &authority,
        &succeeded,
        token,
        cellhv_core_operations::TerminalOutcome::Succeeded(None),
    )
    .await;

    let failed = submit_status_row(
        &authority,
        node,
        proto::CoreOperationKind::SnapshotVolume,
        "vol-status-failed",
        "op-status-failed",
        3,
    )
    .await;
    let token = claim_status_row(&authority, &failed, "attempt-status-failed").await;
    finish_status_row(
        &authority,
        &failed,
        token,
        cellhv_core_operations::TerminalOutcome::Failed(serde_json::json!({
            "code": "SNAPSHOT_IN_USE",
            "reason": "source volume is attached to vm-live",
        })),
    )
    .await;

    let unsupported = submit_status_row(
        &authority,
        node,
        proto::CoreOperationKind::SnapshotVolume,
        "vol-status-unsupported",
        "op-status-unsupported",
        3,
    )
    .await;
    let token = claim_status_row(&authority, &unsupported, "attempt-status-unsupported").await;
    finish_status_row(
        &authority,
        &unsupported,
        token,
        cellhv_core_operations::TerminalOutcome::Unsupported(serde_json::json!({
            "code": "SNAPSHOT_UNSUPPORTED",
            "reason": "backend cannot snapshot this volume",
        })),
    )
    .await;

    let malformed = submit_status_row(
        &authority,
        node,
        proto::CoreOperationKind::SnapshotVolume,
        "vol-status-malformed",
        "op-status-malformed",
        3,
    )
    .await;
    let token = claim_status_row(&authority, &malformed, "attempt-status-malformed").await;
    finish_status_row(
        &authority,
        &malformed,
        token,
        cellhv_core_operations::TerminalOutcome::Failed(serde_json::json!({})),
    )
    .await;

    // Read-only proof: capture the journal and its event stream only
    // after every state has been produced, then compare after all reads.
    let journal_before = authority.operations().await.unwrap();
    let events_before = authority.events_after(0, 1_000).await.unwrap();

    let accepted_obs = observed_operation(
        observe_core_status(
            &server,
            core_status_request(
                "op-status-accepted",
                proto::CoreOperationKind::SnapshotVolume,
                "vol-status-accepted",
                3,
            ),
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        accepted_obs.state,
        proto::CoreOperationState::Accepted as i32,
        "an unclaimed journal row is accepted"
    );

    let running_obs = observed_operation(
        observe_core_status(
            &server,
            core_status_request(
                "op-status-running",
                proto::CoreOperationKind::SnapshotVolume,
                "vol-status-running",
                3,
            ),
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        running_obs.state,
        proto::CoreOperationState::Running as i32,
        "a claimed row without the interruption marker is running"
    );
    assert!(
        running_obs.recovery_assessment.is_empty(),
        "a live executor has no recovery assessment"
    );

    let interrupted_response = observe_core_status(
        &server,
        core_status_request(
            "op-status-interrupted",
            proto::CoreOperationKind::SnapshotVolume,
            "vol-status-interrupted",
            3,
        ),
    )
    .await
    .unwrap();
    assert_eq!(interrupted_response.node_id, node);
    let interrupted_obs = observed_operation(interrupted_response);
    assert_eq!(
        interrupted_obs.state,
        proto::CoreOperationState::InspectRequired as i32,
        "running plus the durable marker is inspect-required, never terminal"
    );
    assert!(
        !interrupted_obs.recovery_assessment.is_empty(),
        "the diagnostic recovery assessment is surfaced"
    );

    let succeeded_obs = observed_operation(
        observe_core_status(
            &server,
            core_status_request(
                "op-status-succeeded",
                proto::CoreOperationKind::SnapshotVolume,
                "vol-status-succeeded",
                3,
            ),
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        succeeded_obs.state,
        proto::CoreOperationState::Succeeded as i32
    );

    let failed_obs = observed_operation(
        observe_core_status(
            &server,
            core_status_request(
                "op-status-failed",
                proto::CoreOperationKind::SnapshotVolume,
                "vol-status-failed",
                3,
            ),
        )
        .await
        .unwrap(),
    );
    assert_eq!(failed_obs.state, proto::CoreOperationState::Failed as i32);
    assert_eq!(failed_obs.error_code, "SNAPSHOT_IN_USE");
    assert_eq!(
        failed_obs.error_message,
        "source volume is attached to vm-live"
    );

    let unsupported_obs = observed_operation(
        observe_core_status(
            &server,
            core_status_request(
                "op-status-unsupported",
                proto::CoreOperationKind::SnapshotVolume,
                "vol-status-unsupported",
                3,
            ),
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        unsupported_obs.state,
        proto::CoreOperationState::Unsupported as i32,
        "a terminal Core refusal is distinct from an observation refusal"
    );
    assert_eq!(unsupported_obs.error_code, "SNAPSHOT_UNSUPPORTED");

    let malformed_obs = observed_operation(
        observe_core_status(
            &server,
            core_status_request(
                "op-status-malformed",
                proto::CoreOperationKind::SnapshotVolume,
                "vol-status-malformed",
                3,
            ),
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        malformed_obs.state,
        proto::CoreOperationState::Failed as i32
    );
    assert_eq!(
        malformed_obs.error_code, "CORE_OPERATION_FAILED",
        "a malformed error body yields the deterministic ack-path fallback"
    );
    assert_eq!(malformed_obs.error_message, "core operation is terminal");

    // Echoed identity: the caller can re-bind the answer without ever
    // supplying the Core operation id itself.
    assert_eq!(accepted_obs.external_operation_id, "op-status-accepted");
    assert!(!accepted_obs.core_operation_id.is_empty());
    assert_eq!(
        accepted_obs.kind,
        proto::CoreOperationKind::SnapshotVolume as i32
    );
    assert_eq!(accepted_obs.subject_id, "vol-status-accepted");
    assert_eq!(accepted_obs.generation, 3);

    assert_eq!(
        authority.operations().await.unwrap(),
        journal_before,
        "GetOperationStatus must not mutate the journal"
    );
    assert_eq!(
        authority.events_after(0, 1_000).await.unwrap(),
        events_before,
        "GetOperationStatus must not append journal events"
    );

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// #947: `UNSPECIFIED` is a defensive wire value, not a stored state. The
/// mapping is total over the Core status enum, so no journal row can
/// produce it, and only the three terminal Core outcomes are terminal.
#[test]
fn core_operation_state_mapping_is_total_and_never_unspecified() {
    use cellhv_core_types::OperationStatus;
    use proto::CoreOperationState;

    assert_eq!(
        core_operation_state_for(OperationStatus::Accepted, false),
        CoreOperationState::Accepted
    );
    assert_eq!(
        core_operation_state_for(OperationStatus::Running, false),
        CoreOperationState::Running
    );
    assert_eq!(
        core_operation_state_for(OperationStatus::Running, true),
        CoreOperationState::InspectRequired
    );
    assert_eq!(
        core_operation_state_for(OperationStatus::Succeeded, false),
        CoreOperationState::Succeeded
    );
    assert_eq!(
        core_operation_state_for(OperationStatus::Failed, false),
        CoreOperationState::Failed
    );
    assert_eq!(
        core_operation_state_for(OperationStatus::Unsupported, false),
        CoreOperationState::Unsupported
    );
    for status in [
        OperationStatus::Accepted,
        OperationStatus::Running,
        OperationStatus::Succeeded,
        OperationStatus::Failed,
        OperationStatus::Unsupported,
    ] {
        for interrupted in [false, true] {
            assert_ne!(
                core_operation_state_for(status, interrupted),
                CoreOperationState::Unspecified,
                "a stored {status:?} row must never be reported as unspecified"
            );
        }
    }
}

/// #947: the Core operation id is derived exactly as the dispatch derives
/// it, and a clone's journal subject is the TARGET volume. Reading a
/// clone against its source is therefore `NOT_FOUND`, never the target's
/// state.
#[tokio::test]
async fn core_operation_status_clone_derives_against_the_target_volume() {
    let (server, authority, _dir, join) = shim_server().await;
    let accepted = proto::lifecycle_service_server::LifecycleService::clone_volume(
        &server,
        Request::new(proto::CloneVolumeRequest {
            meta: Some(lifecycle_meta("op-status-clone", "4")),
            node_id: "node-1".to_string(),
            source_volume_id: "vol-status-clone-source".to_string(),
            target_volume_id: "vol-status-clone-target".to_string(),
        }),
    )
    .await
    .expect("a core-managed clone is accepted for journaling");
    assert_eq!(
        accepted.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS
    );

    let target_obs = observed_operation(
        observe_core_status(
            &server,
            core_status_request(
                "op-status-clone",
                proto::CoreOperationKind::CloneVolume,
                "vol-status-clone-target",
                4,
            ),
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        target_obs.state,
        proto::CoreOperationState::Accepted as i32,
        "the dispatch journals the clone against its target"
    );

    let source_obs = observed_operation(
        observe_core_status(
            &server,
            core_status_request(
                "op-status-clone",
                proto::CoreOperationKind::CloneVolume,
                "vol-status-clone-source",
                4,
            ),
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        source_obs.state,
        proto::CoreOperationState::NotFound as i32,
        "the clone source is never the journal subject"
    );

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// #947: a row whose identity disagrees with the request — external
/// operation id, kind, subject, or generation — is `IDENTITY_MISMATCH`,
/// even when the row is terminal, so a stale or mis-journaled row can
/// never terminalise a different operation.
#[tokio::test]
async fn core_operation_status_binds_the_journal_identity() {
    let (server, authority, _dir, join) = shim_server().await;
    let node = "node-1";

    // External operation id disagrees with the row's metadata.
    let external_id = crate::legacy_core_adapter::legacy_volume_operation_id(
        node,
        &status_volume("vol-status-ext"),
        "op-status-ext",
    )
    .unwrap();
    submit_status_row_raw(
        &authority,
        external_id,
        cellhv_core_operations::MutationCommand::SnapshotVolume {
            volume_id: status_volume("vol-status-ext"),
            snapshot_name: "snap-status-ext".to_owned(),
            source_generation: cellhv_core_types::ResourceVersion::ONE,
        },
        None,
        "external-different",
        Some(3),
        "external",
    )
    .await;

    // Kind disagrees: a SnapshotVolume row probed as a CloneVolume keeps
    // the same volume-derived journal id.
    let fixture_command =
        |volume_id: &str| cellhv_core_operations::MutationCommand::SnapshotVolume {
            volume_id: status_volume(volume_id),
            snapshot_name: "snap-status-kind".to_owned(),
            source_generation: cellhv_core_types::ResourceVersion::ONE,
        };
    let kind_id = crate::legacy_core_adapter::legacy_volume_operation_id(
        node,
        &status_volume("vol-status-kind"),
        "op-status-kind",
    )
    .unwrap();
    submit_status_row_raw(
        &authority,
        kind_id,
        fixture_command("vol-status-kind"),
        None,
        "op-status-kind",
        Some(3),
        "kind",
    )
    .await;

    // Subject disagrees: the id is derived from volume A, the journaled
    // subject is volume B.
    let subject_id = crate::legacy_core_adapter::legacy_volume_operation_id(
        node,
        &status_volume("vol-status-subject-a"),
        "op-status-subject",
    )
    .unwrap();
    submit_status_row_raw(
        &authority,
        subject_id,
        fixture_command("vol-status-subject-b"),
        None,
        "op-status-subject",
        Some(3),
        "subject",
    )
    .await;

    // Generation disagrees, and the row is TERMINAL: a terminal row at
    // another generation must not terminalise this request.
    let generation_row = submit_status_row(
        &authority,
        node,
        proto::CoreOperationKind::SnapshotVolume,
        "vol-status-generation",
        "op-status-generation",
        2,
    )
    .await;
    let token = claim_status_row(&authority, &generation_row, "attempt-status-generation").await;
    finish_status_row(
        &authority,
        &generation_row,
        token,
        cellhv_core_operations::TerminalOutcome::Succeeded(None),
    )
    .await;

    for (label, request) in [
        (
            "external operation id",
            core_status_request(
                "op-status-ext",
                proto::CoreOperationKind::SnapshotVolume,
                "vol-status-ext",
                3,
            ),
        ),
        (
            "kind",
            core_status_request(
                "op-status-kind",
                proto::CoreOperationKind::CloneVolume,
                "vol-status-kind",
                3,
            ),
        ),
        (
            "subject",
            core_status_request(
                "op-status-subject",
                proto::CoreOperationKind::SnapshotVolume,
                "vol-status-subject-a",
                3,
            ),
        ),
        (
            "generation",
            core_status_request(
                "op-status-generation",
                proto::CoreOperationKind::SnapshotVolume,
                "vol-status-generation",
                3,
            ),
        ),
    ] {
        let observation = observed_operation(observe_core_status(&server, request).await.unwrap());
        assert_eq!(
            observation.state,
            proto::CoreOperationState::IdentityMismatch as i32,
            "{label} disagreement must be an identity mismatch, not a state"
        );
    }

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// #947: payload and targeting are validated before the authority is
/// touched. An unknown/unspecified kind, an empty subject, or a zero
/// generation is `INVALID_ARGUMENT`; a request addressed to another node
/// keeps the existing misrouting refusal (`PERMISSION_DENIED`).
#[tokio::test]
async fn core_operation_status_validates_payload_and_node_target() {
    let mut server = test_server();
    server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
    let base = || {
        core_status_request(
            "op-status-validate",
            proto::CoreOperationKind::SnapshotVolume,
            "vol-status-validate",
            3,
        )
    };

    for (label, request) in [
        (
            "unknown kind",
            proto::GetOperationStatusRequest { kind: 99, ..base() },
        ),
        (
            "unspecified kind",
            proto::GetOperationStatusRequest {
                kind: proto::CoreOperationKind::Unspecified as i32,
                ..base()
            },
        ),
        (
            "empty subject",
            proto::GetOperationStatusRequest {
                subject_id: String::new(),
                ..base()
            },
        ),
        (
            "zero generation",
            proto::GetOperationStatusRequest {
                generation: 0,
                ..base()
            },
        ),
        (
            "missing meta",
            proto::GetOperationStatusRequest {
                meta: None,
                ..base()
            },
        ),
    ] {
        let status = observe_core_status(&server, request)
            .await
            .expect_err(label);
        assert_eq!(status.code(), tonic::Code::InvalidArgument, "{label}");
    }

    let mut misrouted = base();
    misrouted.meta.as_mut().unwrap().target_node_id = "node-2".to_string();
    let status = observe_core_status(&server, misrouted)
        .await
        .expect_err("a misrouted status read must be refused");
    assert_eq!(
        status.code(),
        tonic::Code::PermissionDenied,
        "the node identity guard keeps its existing refusal"
    );
}

/// #947: a journal read failure says nothing about the operation — it is
/// gRPC `UNAVAILABLE`, never a terminal observation, so the control plane
/// keeps polling.
#[tokio::test]
async fn core_operation_status_read_failure_is_unavailable_not_terminal() {
    let mut server = test_server();
    server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
    let status = observe_core_status(
        &server,
        core_status_request(
            "op-status-disconnected",
            proto::CoreOperationKind::SnapshotVolume,
            "vol-status-disconnected",
            3,
        ),
    )
    .await
    .expect_err("a disconnected authority is a read failure");
    assert_eq!(status.code(), tonic::Code::Unavailable);
}

/// #947: a legacy-only agent implements the RPC but has no Core journal.
/// It answers the typed `OBSERVATION_UNSUPPORTED` (a successful response),
/// which stays distinct from gRPC `UNIMPLEMENTED` (an agent that predates
/// the RPC). This deliberately differs from the core-only resolve
/// mutation's fail-closed `UNIMPLEMENTED`; both are non-terminal to the
/// control plane.
#[tokio::test]
async fn core_operation_status_legacy_mode_reports_observation_unsupported() {
    let server = test_server();
    let response = observe_core_status(
        &server,
        core_status_request(
            "op-status-legacy",
            proto::CoreOperationKind::SnapshotVolume,
            "vol-status-legacy",
            3,
        ),
    )
    .await
    .expect("the RPC exists; only the journal is unavailable");
    let observation = observed_operation(response);
    assert_eq!(
        observation.state,
        proto::CoreOperationState::ObservationUnsupported as i32
    );
    assert!(observation.error_code.is_empty());
    assert!(observation.recovery_assessment.is_empty());
}

fn desired_state_request(
    meta: proto::RequestMeta,
    vm_id: &str,
    fragment_id: &str,
    spec_json: &str,
) -> proto::ApplyVmDesiredStateRequest {
    // The control plane's node client sets the fragment generation from
    // the same accept-time task generation as the request meta; the
    // fixture mirrors that invariant (the divergence test below breaks
    // it deliberately).
    let generation = meta.desired_state_version.clone();
    proto::ApplyVmDesiredStateRequest {
        meta: Some(meta),
        node_id: "node-1".to_string(),
        vm_id: vm_id.to_string(),
        fragment: Some(proto::DesiredStateFragment {
            id: fragment_id.to_string(),
            kind: "vm".to_string(),
            generation,
            spec_json: spec_json.as_bytes().to_vec(),
            policy_json: vec![],
            updated_at: "2026-09-28T00:00:00Z".to_string(),
            updated_by: "cp".to_string(),
        }),
    }
}

/// Like [`test_meta`] but with a real timestamp: submissions (unlike
/// version probes) validate request metadata, which requires
/// `request_unix_ms > 0`.
fn submit_meta(desired_state_version: &str) -> proto::RequestMeta {
    proto::RequestMeta {
        request_unix_ms: 1_759_000_000_000,
        ..test_meta(desired_state_version)
    }
}

/// [`submit_meta`] with a distinct control-plane operation id, so one
/// test can journal several independent lifecycle tasks.
fn lifecycle_meta(operation_id: &str, desired_state_version: &str) -> proto::RequestMeta {
    proto::RequestMeta {
        operation_id: operation_id.to_string(),
        ..submit_meta(desired_state_version)
    }
}

/// #1079: a core-managed stop ack must report the executor's actual outcome.
/// `authority.submit` only journals the stop, so the first ack is
/// `in_progress` even though the request was accepted; replaying the same
/// operation id after the journal reaches a terminal state returns the
/// terminal success or typed failure without re-executing the mutation.
#[tokio::test]
async fn core_managed_stop_ack_waits_for_terminal_outcome() {
    let (server, authority, _dir, _join) = shim_server().await;
    let vm_id = "vm-stop-ack";
    let spec = format!(
        r#"{{"name":"{vm_id}","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}}"#
    );
    proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(submit_meta("1"), vm_id, vm_id, &spec)),
    )
    .await
    .expect("generation-1 create must be accepted");

    let stop_request = |operation_id: &str, generation: &str| proto::StopVmRequest {
        meta: Some(lifecycle_meta(operation_id, generation)),
        node_id: "node-1".to_string(),
        vm_id: vm_id.to_string(),
        force: false,
    };

    // Accepted/running: the control plane must keep polling.
    let accepted = proto::lifecycle_service_server::LifecycleService::stop_vm(
        &server,
        Request::new(stop_request("op-stop-ok", "9")),
    )
    .await
    .expect("stop accepted")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(
        accepted.status,
        chv_common::ACK_STATUS_IN_PROGRESS,
        "a merely journaled stop is not a successful stop"
    );

    // Terminal success: the same id replays the journaled outcome.
    let vm = cellhv_core_types::VmId::new(vm_id).unwrap();
    let core_id =
        crate::legacy_core_adapter::legacy_operation_id("node-1", &vm, "op-stop-ok").unwrap();
    let token = claim_status_row(&authority, &core_id, "attempt-stop-ok").await;
    finish_status_row(
        &authority,
        &core_id,
        token,
        cellhv_core_operations::TerminalOutcome::Succeeded(None),
    )
    .await;
    let succeeded = proto::lifecycle_service_server::LifecycleService::stop_vm(
        &server,
        Request::new(stop_request("op-stop-ok", "9")),
    )
    .await
    .expect("terminal replay")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(succeeded.status, chv_common::ACK_STATUS_OK);

    // Terminal failure: the typed journal code reaches the ack unchanged.
    let failed = proto::lifecycle_service_server::LifecycleService::stop_vm(
        &server,
        Request::new(stop_request("op-stop-fail", "10")),
    )
    .await
    .expect("second stop accepted")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(failed.status, chv_common::ACK_STATUS_IN_PROGRESS);
    let failed_id =
        crate::legacy_core_adapter::legacy_operation_id("node-1", &vm, "op-stop-fail").unwrap();
    let token = claim_status_row(&authority, &failed_id, "attempt-stop-fail").await;
    finish_status_row(
        &authority,
        &failed_id,
        token,
        cellhv_core_operations::TerminalOutcome::Failed(serde_json::json!({
            "code": "VMM_STOP_FAILED",
            "reason": "VMM survived the verified kill",
        })),
    )
    .await;
    let failed = proto::lifecycle_service_server::LifecycleService::stop_vm(
        &server,
        Request::new(stop_request("op-stop-fail", "10")),
    )
    .await
    .expect("terminal failure replay")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(failed.status, chv_common::ACK_STATUS_FAILED);
    assert_eq!(failed.error_code, "VMM_STOP_FAILED");
    assert!(
        failed.human_summary.contains("VMM survived"),
        "the journaled failure reason must survive: {}",
        failed.human_summary
    );
}

/// Row 9: core-managed pause/resume acks report the executor's actual
/// outcome. A fresh submit is `in_progress`; replaying the same operation
/// id after the journal reaches a terminal state returns success or the
/// typed failure without re-executing the mutation.
#[tokio::test]
async fn core_managed_pause_and_resume_ack_wait_for_terminal_outcome() {
    let (server, authority, _dir, join) = shim_server().await;
    let vm_id = "vm-pause-ack";
    let spec = format!(
        r#"{{"name":"{vm_id}","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}}"#
    );
    proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(submit_meta("1"), vm_id, vm_id, &spec)),
    )
    .await
    .expect("generation-1 create must be accepted");

    let pause_request = |operation_id: &str, generation: &str| proto::PauseVmRequest {
        meta: Some(lifecycle_meta(operation_id, generation)),
        node_id: "node-1".to_string(),
        vm_id: vm_id.to_string(),
    };
    let resume_request = |operation_id: &str, generation: &str| proto::ResumeVmRequest {
        meta: Some(lifecycle_meta(operation_id, generation)),
        node_id: "node-1".to_string(),
        vm_id: vm_id.to_string(),
    };
    let vm = cellhv_core_types::VmId::new(vm_id).unwrap();

    let accepted = proto::lifecycle_service_server::LifecycleService::pause_vm(
        &server,
        Request::new(pause_request("op-pause-ok", "9")),
    )
    .await
    .expect("pause accepted")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(
        accepted.status,
        chv_common::ACK_STATUS_IN_PROGRESS,
        "a merely journaled pause is not a successful pause"
    );
    let pause_id =
        crate::legacy_core_adapter::legacy_operation_id("node-1", &vm, "op-pause-ok").unwrap();
    let entry = authority.operation(pause_id.clone()).await.unwrap();
    assert_eq!(
        entry.operation.kind,
        cellhv_core_types::OperationKind::PauseVm
    );
    assert_eq!(
        authority
            .vm(vm.clone())
            .await
            .unwrap()
            .requested_power_state,
        cellhv_core_types::RequestedPowerState::Paused
    );
    let token = claim_status_row(&authority, &pause_id, "attempt-pause-ok").await;
    finish_status_row(
        &authority,
        &pause_id,
        token,
        cellhv_core_operations::TerminalOutcome::Succeeded(None),
    )
    .await;
    let succeeded = proto::lifecycle_service_server::LifecycleService::pause_vm(
        &server,
        Request::new(pause_request("op-pause-ok", "9")),
    )
    .await
    .expect("terminal pause replay")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(succeeded.status, chv_common::ACK_STATUS_OK);

    let accepted = proto::lifecycle_service_server::LifecycleService::resume_vm(
        &server,
        Request::new(resume_request("op-resume-ok", "10")),
    )
    .await
    .expect("resume accepted")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(
        accepted.status,
        chv_common::ACK_STATUS_IN_PROGRESS,
        "a merely journaled resume is not a successful resume"
    );
    let resume_id =
        crate::legacy_core_adapter::legacy_operation_id("node-1", &vm, "op-resume-ok").unwrap();
    let entry = authority.operation(resume_id.clone()).await.unwrap();
    assert_eq!(
        entry.operation.kind,
        cellhv_core_types::OperationKind::ResumeVm
    );
    assert_eq!(
        authority
            .vm(vm.clone())
            .await
            .unwrap()
            .requested_power_state,
        cellhv_core_types::RequestedPowerState::Running
    );
    let token = claim_status_row(&authority, &resume_id, "attempt-resume-ok").await;
    finish_status_row(
        &authority,
        &resume_id,
        token,
        cellhv_core_operations::TerminalOutcome::Succeeded(None),
    )
    .await;
    let succeeded = proto::lifecycle_service_server::LifecycleService::resume_vm(
        &server,
        Request::new(resume_request("op-resume-ok", "10")),
    )
    .await
    .expect("terminal resume replay")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(succeeded.status, chv_common::ACK_STATUS_OK);

    // Terminal failure: the typed journal code reaches the ack unchanged.
    let failed = proto::lifecycle_service_server::LifecycleService::pause_vm(
        &server,
        Request::new(pause_request("op-pause-fail", "11")),
    )
    .await
    .expect("second pause accepted")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(failed.status, chv_common::ACK_STATUS_IN_PROGRESS);
    let failed_id =
        crate::legacy_core_adapter::legacy_operation_id("node-1", &vm, "op-pause-fail").unwrap();
    let token = claim_status_row(&authority, &failed_id, "attempt-pause-fail").await;
    finish_status_row(
        &authority,
        &failed_id,
        token,
        cellhv_core_operations::TerminalOutcome::Failed(serde_json::json!({
            "code": "VMM_PAUSE_FAILED",
            "reason": "VMM rejected the pause request",
        })),
    )
    .await;
    let failed = proto::lifecycle_service_server::LifecycleService::pause_vm(
        &server,
        Request::new(pause_request("op-pause-fail", "11")),
    )
    .await
    .expect("terminal failure replay")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(failed.status, chv_common::ACK_STATUS_FAILED);
    assert_eq!(failed.error_code, "VMM_PAUSE_FAILED");
    assert!(
        failed.human_summary.contains("VMM rejected"),
        "the journaled failure reason must survive: {}",
        failed.human_summary
    );

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// #1256: a core-managed start ack must report the executor's actual outcome.
/// `authority.submit` only journals the start, so the first ack is
/// `in_progress`; replaying the same operation id after the journal reaches a
/// terminal state returns the terminal success or the journaled typed failure
/// without re-executing or creating a second row.
#[tokio::test]
async fn core_managed_start_ack_waits_for_terminal_outcome() {
    let (server, authority, _dir, join) = shim_server().await;

    async fn seed_stopped_vm(server: &AgentServer, vm_id: &str) {
        let spec = format!(
            r#"{{"name":"{vm_id}","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}}"#
        );
        proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            server,
            Request::new(desired_state_request(submit_meta("1"), vm_id, vm_id, &spec)),
        )
        .await
        .expect("create must be accepted");
    }

    let start_request = |operation_id: &str, vm_id: &str| proto::StartVmRequest {
        meta: Some(lifecycle_meta(operation_id, "2")),
        node_id: "node-1".to_string(),
        vm_id: vm_id.to_string(),
    };

    // In-progress acknowledgement, replay, then terminal success replay.
    let ok_vm = "vm-start-ack-ok";
    seed_stopped_vm(&server, ok_vm).await;
    let accepted = proto::lifecycle_service_server::LifecycleService::start_vm(
        &server,
        Request::new(start_request("op-start-ok", ok_vm)),
    )
    .await
    .expect("start accepted")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(
        accepted.status,
        chv_common::ACK_STATUS_IN_PROGRESS,
        "a merely journaled start is not a successful start"
    );
    let vm = cellhv_core_types::VmId::new(ok_vm).unwrap();
    let start_id =
        crate::legacy_core_adapter::legacy_operation_id("node-1", &vm, "op-start-ok").unwrap();
    let entry = authority.operation(start_id.clone()).await.unwrap();
    assert_eq!(
        entry.operation.kind,
        cellhv_core_types::OperationKind::StartVm
    );
    assert_eq!(
        authority
            .vm(vm.clone())
            .await
            .unwrap()
            .requested_power_state,
        cellhv_core_types::RequestedPowerState::Running
    );
    let operations_after_accept = authority.operations().await.unwrap().len();

    let replay = proto::lifecycle_service_server::LifecycleService::start_vm(
        &server,
        Request::new(start_request("op-start-ok", ok_vm)),
    )
    .await
    .expect("in-progress replay accepted")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(replay.status, chv_common::ACK_STATUS_IN_PROGRESS);
    assert_eq!(
        authority.operations().await.unwrap().len(),
        operations_after_accept,
        "replay must not journal a second start operation"
    );

    let token = claim_status_row(&authority, &start_id, "attempt-start-ok").await;
    finish_status_row(
        &authority,
        &start_id,
        token,
        cellhv_core_operations::TerminalOutcome::Succeeded(None),
    )
    .await;
    let succeeded = proto::lifecycle_service_server::LifecycleService::start_vm(
        &server,
        Request::new(start_request("op-start-ok", ok_vm)),
    )
    .await
    .expect("terminal start replay")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(succeeded.status, chv_common::ACK_STATUS_OK);
    assert_eq!(succeeded.error_code, "");
    assert_eq!(
        authority.operations().await.unwrap().len(),
        operations_after_accept,
        "terminal replay must not journal a second start operation"
    );

    // Terminal failure: the journaled typed code and reason reach the ack
    // unchanged and the replay never reports success.
    let failed_vm = "vm-start-ack-failed";
    seed_stopped_vm(&server, failed_vm).await;
    let accepted = proto::lifecycle_service_server::LifecycleService::start_vm(
        &server,
        Request::new(start_request("op-start-failed", failed_vm)),
    )
    .await
    .expect("start accepted")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(accepted.status, chv_common::ACK_STATUS_IN_PROGRESS);
    let vm = cellhv_core_types::VmId::new(failed_vm).unwrap();
    let failed_id =
        crate::legacy_core_adapter::legacy_operation_id("node-1", &vm, "op-start-failed").unwrap();
    let token = claim_status_row(&authority, &failed_id, "attempt-start-failed").await;
    finish_status_row(
        &authority,
        &failed_id,
        token,
        cellhv_core_operations::TerminalOutcome::Failed(serde_json::json!({
            "code": "HUGE_PAGE_CAPACITY_EXHAUSTED",
            "reason": "host hugepage pool has no free 2 MiB pages",
        })),
    )
    .await;
    let failed = proto::lifecycle_service_server::LifecycleService::start_vm(
        &server,
        Request::new(start_request("op-start-failed", failed_vm)),
    )
    .await
    .expect("terminal failure replay")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(failed.status, chv_common::ACK_STATUS_FAILED);
    assert_eq!(failed.error_code, "HUGE_PAGE_CAPACITY_EXHAUSTED");
    assert!(
        failed
            .human_summary
            .contains("host hugepage pool has no free"),
        "the journaled failure reason must survive: {}",
        failed.human_summary
    );
    let failed_entry = authority.operation(failed_id.clone()).await.unwrap();
    assert_eq!(
        failed_entry.operation.kind,
        cellhv_core_types::OperationKind::StartVm
    );
    assert_eq!(
        failed_entry.operation.status,
        cellhv_core_types::OperationStatus::Failed
    );

    // Unsupported terminal outcome is also a truthful failure, not success.
    let unsupported_vm = "vm-start-ack-unsupported";
    seed_stopped_vm(&server, unsupported_vm).await;
    let accepted = proto::lifecycle_service_server::LifecycleService::start_vm(
        &server,
        Request::new(start_request("op-start-unsupported", unsupported_vm)),
    )
    .await
    .expect("start accepted")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(accepted.status, chv_common::ACK_STATUS_IN_PROGRESS);
    let vm = cellhv_core_types::VmId::new(unsupported_vm).unwrap();
    let unsupported_id =
        crate::legacy_core_adapter::legacy_operation_id("node-1", &vm, "op-start-unsupported")
            .unwrap();
    let token = claim_status_row(&authority, &unsupported_id, "attempt-start-unsupported").await;
    finish_status_row(
        &authority,
        &unsupported_id,
        token,
        cellhv_core_operations::TerminalOutcome::Unsupported(serde_json::json!({
            "code": "START_VM_UNSUPPORTED",
            "reason": "hypervisor cannot start this VM configuration",
        })),
    )
    .await;
    let unsupported = proto::lifecycle_service_server::LifecycleService::start_vm(
        &server,
        Request::new(start_request("op-start-unsupported", unsupported_vm)),
    )
    .await
    .expect("terminal unsupported replay")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(unsupported.status, chv_common::ACK_STATUS_FAILED);
    assert_eq!(unsupported.error_code, "START_VM_UNSUPPORTED");
    assert!(
        unsupported
            .human_summary
            .contains("hypervisor cannot start this VM configuration"),
        "the journaled unsupported reason must survive: {}",
        unsupported.human_summary
    );
    let unsupported_entry = authority.operation(unsupported_id).await.unwrap();
    assert_eq!(
        unsupported_entry.operation.kind,
        cellhv_core_types::OperationKind::StartVm
    );
    assert_eq!(
        unsupported_entry.operation.status,
        cellhv_core_types::OperationStatus::Unsupported
    );

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// Core-managed NMI routes through the Core journal (`InjectNmiVm`),
/// waits for the terminal outcome, preserves journaled typed failure
/// codes, and never mutates the VM definition/version.
#[tokio::test]
async fn core_managed_inject_nmi_vm_routes_to_core_and_waits_for_terminal_outcome() {
    let (server, authority, _dir, join) = shim_server().await;
    let vm_id_text = "vm-nmi-core";
    let expected_version = ensure_status_vm(&authority, vm_id_text, true).await;
    let vm_id = cellhv_core_types::VmId::new(vm_id_text).unwrap();
    let before = authority.vm(vm_id.clone()).await.unwrap();

    let nmi_request = |operation_id: &str, generation: &str| proto::InjectNmiVmRequest {
        meta: Some(lifecycle_meta(operation_id, generation)),
        node_id: "node-1".to_string(),
        vm_id: vm_id_text.to_string(),
    };

    let accepted = proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
        &server,
        Request::new(nmi_request("op-nmi-ok", "1")),
    )
    .await
    .expect("running VM NMI must be accepted")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(
        accepted.status,
        chv_common::ACK_STATUS_IN_PROGRESS,
        "a journaled but unexecuted NMI is in progress, never ok"
    );
    let core_id =
        crate::legacy_core_adapter::legacy_operation_id("node-1", &vm_id, "op-nmi-ok").unwrap();
    let entry = authority.operation(core_id.clone()).await.unwrap();
    assert_eq!(
        entry.operation.kind,
        cellhv_core_types::OperationKind::InjectNmiVm
    );
    assert_eq!(
        entry.operation.subject,
        cellhv_core_types::OperationSubject::Vm(vm_id.clone())
    );
    assert_eq!(
        entry
            .request_metadata
            .as_ref()
            .unwrap()
            .external_operation_id,
        "op-nmi-ok"
    );
    let after = authority.vm(vm_id.clone()).await.unwrap();
    assert_eq!(
        after.resource_version, expected_version,
        "NMI must not bump the VM version"
    );
    assert_eq!(after, before, "NMI must not mutate durable VM state");

    // Terminal success replay.
    let token = claim_status_row(&authority, &core_id, "attempt-nmi-ok").await;
    finish_status_row(
        &authority,
        &core_id,
        token,
        cellhv_core_operations::TerminalOutcome::Succeeded(None),
    )
    .await;
    let succeeded = proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
        &server,
        Request::new(nmi_request("op-nmi-ok", "1")),
    )
    .await
    .expect("terminal NMI replay")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(succeeded.status, chv_common::ACK_STATUS_OK);

    // Terminal failure: the typed journal code reaches the ack unchanged.
    let failed = proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
        &server,
        Request::new(nmi_request("op-nmi-fail", "2")),
    )
    .await
    .expect("second NMI accepted")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(failed.status, chv_common::ACK_STATUS_IN_PROGRESS);
    let failed_id =
        crate::legacy_core_adapter::legacy_operation_id("node-1", &vm_id, "op-nmi-fail").unwrap();
    let token = claim_status_row(&authority, &failed_id, "attempt-nmi-fail").await;
    finish_status_row(
        &authority,
        &failed_id,
        token,
        cellhv_core_operations::TerminalOutcome::Failed(serde_json::json!({
            "code": "INJECT_NMI_VM_NOT_RUNNING",
            "reason": "VM stopped before NMI injection",
        })),
    )
    .await;
    let failed = proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
        &server,
        Request::new(nmi_request("op-nmi-fail", "2")),
    )
    .await
    .expect("terminal failure replay")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(failed.status, chv_common::ACK_STATUS_FAILED);
    assert_eq!(failed.error_code, "INJECT_NMI_VM_NOT_RUNNING");
    assert!(
        failed.human_summary.contains("VM stopped"),
        "the journaled failure reason must survive: {}",
        failed.human_summary
    );

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// #1249 review: a missing VM on a core-managed node is a marked terminal
/// NMI refusal (`INJECT_NMI_VM_NOT_FOUND`), not a bare `NOT_FOUND` the
/// control plane could mistake for an ambiguous dispatch failure. Both the
/// pre-submit version lookup and a submit-time race preserve the marker.
#[tokio::test]
async fn core_managed_inject_nmi_vm_missing_vm_is_marked_refusal() {
    let (server, authority, _dir, join) = shim_server().await;
    let request = |operation_id: &str| proto::InjectNmiVmRequest {
        meta: Some(lifecycle_meta(operation_id, "1")),
        node_id: "node-1".to_string(),
        vm_id: "vm-nmi-missing-core".to_string(),
    };
    let error = proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
        &server,
        Request::new(request("op-nmi-missing-core")),
    )
    .await
    .expect_err("missing core VM must be refused");
    assert_eq!(error.code(), tonic::Code::FailedPrecondition);
    assert_eq!(
        error
            .metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .expect("typed refusal metadata")
            .to_str()
            .unwrap(),
        "INJECT_NMI_VM_NOT_FOUND"
    );
    assert!(
        error.message().contains("INJECT_NMI_VM_NOT_FOUND"),
        "refusal message should carry the stable code: {}",
        error.message()
    );
    let derived = crate::legacy_core_adapter::legacy_operation_id(
        "node-1",
        &cellhv_core_types::VmId::new("vm-nmi-missing-core").unwrap(),
        "op-nmi-missing-core",
    )
    .unwrap();
    assert!(
        authority.operation(derived).await.is_err(),
        "missing-VM refusal must not journal an operation"
    );

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// `GetOperationStatus` binds `CORE_OPERATION_KIND_INJECT_NMI_VM` to the
/// VM-subject `InjectNmiVm` journal row and its derived operation id.
#[tokio::test]
async fn core_operation_status_observes_inject_nmi_vm_kind_and_subject() {
    let (server, authority, _dir, join) = shim_server().await;
    let operation_id = submit_status_row(
        &authority,
        "node-1",
        proto::CoreOperationKind::InjectNmiVm,
        "vm-nmi-status",
        "op-nmi-status",
        3,
    )
    .await;
    let observation = observed_operation(
        observe_core_status(
            &server,
            core_status_request(
                "op-nmi-status",
                proto::CoreOperationKind::InjectNmiVm,
                "vm-nmi-status",
                3,
            ),
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        observation.state,
        proto::CoreOperationState::Accepted as i32
    );
    assert_eq!(
        observation.kind,
        proto::CoreOperationKind::InjectNmiVm as i32
    );
    assert_eq!(observation.subject_id, "vm-nmi-status");
    assert_eq!(observation.generation, 3);
    assert_eq!(observation.core_operation_id, operation_id.as_str());
    assert_eq!(observation.external_operation_id, "op-nmi-status");

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// `GetOperationStatus` binds `CORE_OPERATION_KIND_START_VM` to the
/// VM-subject `StartVm` journal row and its derived operation id, including
/// terminal failure details and identity-mismatch fail-closed behavior.
#[tokio::test]
async fn core_operation_status_observes_start_vm_kind_and_subject() {
    let (server, authority, _dir, join) = shim_server().await;
    let operation_id = submit_status_row(
        &authority,
        "node-1",
        proto::CoreOperationKind::StartVm,
        "vm-start-status",
        "op-start-status",
        3,
    )
    .await;
    let observation = observed_operation(
        observe_core_status(
            &server,
            core_status_request(
                "op-start-status",
                proto::CoreOperationKind::StartVm,
                "vm-start-status",
                3,
            ),
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        observation.state,
        proto::CoreOperationState::Accepted as i32
    );
    assert_eq!(observation.kind, proto::CoreOperationKind::StartVm as i32);
    assert_eq!(observation.subject_id, "vm-start-status");
    assert_eq!(observation.generation, 3);
    assert_eq!(observation.core_operation_id, operation_id.as_str());
    assert_eq!(observation.external_operation_id, "op-start-status");

    let token = claim_status_row(&authority, &operation_id, "attempt-start-status").await;
    finish_status_row(
        &authority,
        &operation_id,
        token,
        cellhv_core_operations::TerminalOutcome::Failed(serde_json::json!({
            "code": "HUGE_PAGE_CAPACITY_EXHAUSTED",
            "reason": "host hugepage pool exhausted",
        })),
    )
    .await;
    let failed = observed_operation(
        observe_core_status(
            &server,
            core_status_request(
                "op-start-status",
                proto::CoreOperationKind::StartVm,
                "vm-start-status",
                3,
            ),
        )
        .await
        .unwrap(),
    );
    assert_eq!(failed.state, proto::CoreOperationState::Failed as i32);
    assert_eq!(failed.kind, proto::CoreOperationKind::StartVm as i32);
    assert_eq!(failed.error_code, "HUGE_PAGE_CAPACITY_EXHAUSTED");
    assert!(
        failed
            .error_message
            .contains("host hugepage pool exhausted"),
        "the journaled failure reason must survive: {}",
        failed.error_message
    );

    // A different subject derives a different Core id: no row exists under
    // the requested identity, so the read must stay fail-closed NotFound.
    let not_found = observed_operation(
        observe_core_status(
            &server,
            core_status_request(
                "op-start-status",
                proto::CoreOperationKind::StartVm,
                "vm-other-subject",
                3,
            ),
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        not_found.state,
        proto::CoreOperationState::NotFound as i32,
        "a different subject must not resolve another VM's row"
    );
    assert!(not_found.error_code.is_empty());

    // The same derived id (node + VM + external id) with a disagreeing kind
    // or generation must not report the terminal StartVm row.
    for (label, request) in [
        (
            "kind",
            core_status_request(
                "op-start-status",
                proto::CoreOperationKind::SnapshotVm,
                "vm-start-status",
                3,
            ),
        ),
        (
            "generation",
            core_status_request(
                "op-start-status",
                proto::CoreOperationKind::StartVm,
                "vm-start-status",
                4,
            ),
        ),
    ] {
        let mismatch = observed_operation(observe_core_status(&server, request).await.unwrap());
        assert_eq!(
            mismatch.state,
            proto::CoreOperationState::IdentityMismatch as i32,
            "{label} disagreement must not terminalise the request"
        );
        assert!(mismatch.error_code.is_empty(), "{label}");
    }

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// Legacy NMI requires strict desired+observed Running evidence from the
/// NodeCache power-state map before any adapter call. Missing/unobserved/
/// non-running VMs refuse with typed `failed_precondition` codes, zero
/// adapter calls, and no cache generation/power mutation; only proven
/// running calls the adapter once.
#[tokio::test]
async fn legacy_inject_nmi_vm_requires_strict_running_evidence() {
    let (server, mock, _dir) = test_server_with_mock_runtime();
    let vm_id = "vm-nmi-legacy";
    let request = |operation_id: &str, id: &str| proto::InjectNmiVmRequest {
        meta: Some(lifecycle_meta(operation_id, "1")),
        node_id: "node-1".to_string(),
        vm_id: id.to_string(),
    };
    let refusal_code = |status: &tonic::Status| -> String {
        status
            .metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .expect("typed refusal code metadata")
            .to_str()
            .unwrap()
            .to_string()
    };

    // Missing VM (no cache fragment): NOT_FOUND, zero adapter calls.
    let missing = proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
        &server,
        Request::new(request("op-nmi-missing", "vm-missing")),
    )
    .await
    .expect_err("missing VM must be refused");
    assert_eq!(missing.code(), tonic::Code::FailedPrecondition);
    assert_eq!(refusal_code(&missing), "INJECT_NMI_VM_NOT_FOUND");
    assert!(mock.nmi_calls.lock().unwrap().is_empty());

    {
        let mut cache = server.cache.lock().await;
        cache.store_fragment(
            "vm",
            vm_id,
            crate::cache::DesiredStateFragment {
                id: vm_id.to_string(),
                kind: "vm".to_string(),
                generation: "1".to_string(),
                spec_json: Vec::new(),
                policy_json: Vec::new(),
                updated_at: "1".to_string(),
                updated_by: "test".to_string(),
            },
        );
    }

    // Fragment exists but power-state evidence is absent: UNOBSERVED.
    let unobserved = proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
        &server,
        Request::new(request("op-nmi-unobserved", vm_id)),
    )
    .await
    .expect_err("missing evidence must be refused");
    assert_eq!(unobserved.code(), tonic::Code::FailedPrecondition);
    assert_eq!(refusal_code(&unobserved), "INJECT_NMI_VM_STATE_UNOBSERVED");

    for (index, (desired, observed)) in [
        ("running", "unknown"),
        ("running", ""),
        ("unknown", "running"),
        ("unknown", "stopped"),
        ("stopped", "running"),
        ("paused", "running"),
        ("running", "stopped"),
        ("running", "paused"),
        ("running", "created"),
        ("running", "failed"),
    ]
    .into_iter()
    .enumerate()
    {
        {
            let mut cache = server.cache.lock().await;
            cache.vm_power_states.insert(
                vm_id.to_string(),
                crate::cache::VmPowerStateEvidence {
                    desired_power_state: desired.to_string(),
                    observed_power_state: observed.to_string(),
                },
            );
        }
        let error = proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
            &server,
            Request::new(request(&format!("op-nmi-refuse-{index}"), vm_id)),
        )
        .await
        .expect_err("non-running/unobserved evidence must be refused");
        assert_eq!(error.code(), tonic::Code::FailedPrecondition);
        let code = refusal_code(&error);
        let expected = if observed.is_empty()
            || observed == "unknown"
            || desired.is_empty()
            || desired == "unknown"
        {
            "INJECT_NMI_VM_STATE_UNOBSERVED"
        } else {
            "INJECT_NMI_VM_NOT_RUNNING"
        };
        assert_eq!(
            code, expected,
            "desired={desired:?} observed={observed:?} must map to {expected}"
        );
    }
    assert!(
        mock.nmi_calls.lock().unwrap().is_empty(),
        "every refusal must make zero adapter/CH calls"
    );

    {
        let mut cache = server.cache.lock().await;
        cache.vm_power_states.insert(
            vm_id.to_string(),
            crate::cache::VmPowerStateEvidence {
                desired_power_state: "running".to_string(),
                observed_power_state: "running".to_string(),
            },
        );
    }
    // #1249 review: the legacy handler now re-proves the live adapter state
    // atomically under the per-VM lifecycle lock before sending NMI.
    mock.seed_vm(vm_id, "Running");
    let observed_generation_before = server.cache.lock().await.observed_generation.clone();
    let accepted = proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
        &server,
        Request::new(request("op-nmi-ok", vm_id)),
    )
    .await
    .expect("strictly running VM must inject")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(accepted.status, "ok");
    assert_eq!(
        mock.nmi_calls.lock().unwrap().as_slice(),
        &[vm_id.to_string()]
    );
    let cache = server.cache.lock().await;
    assert_eq!(
        cache.observed_generation, observed_generation_before,
        "NMI must not advance the observed generation"
    );
    assert_eq!(
        cache.get_generation("vm", vm_id).map(String::as_str),
        Some("1"),
        "NMI must not clear or advance the paired VM generation"
    );
    assert_eq!(
        cache
            .vm_power_state_evidence(vm_id)
            .unwrap()
            .observed_power_state,
        "running",
        "NMI must not mutate power-state evidence"
    );
}

/// #1249: seed a legacy VM that is durably and observably Running in both
/// the mock adapter and the NodeCache power evidence.
async fn seed_legacy_running_vm(
    server: &AgentServer,
    mock: &MockCloudHypervisorAdapter,
    vm_id: &str,
) {
    mock.seed_vm(vm_id, "Running");
    let mut cache = server.cache.lock().await;
    cache.store_fragment(
        "vm",
        vm_id,
        crate::cache::DesiredStateFragment {
            id: vm_id.to_string(),
            kind: "vm".to_string(),
            generation: "1".to_string(),
            spec_json: format!(
                r#"{{"name":"{vm_id}","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[],"desired_state":"Running"}}"#
            )
            .into_bytes(),
            policy_json: Vec::new(),
            updated_at: "1".to_string(),
            updated_by: "test".to_string(),
        },
    );
    cache.vm_power_states.insert(
        vm_id.to_string(),
        crate::cache::VmPowerStateEvidence {
            desired_power_state: "running".to_string(),
            observed_power_state: "running".to_string(),
        },
    );
}

/// #1249: legacy direct stop and delete update/remove power evidence under
/// the per-VM lifecycle lock. Successful stop records desired/observed
/// Stopped; successful delete removes fragment+evidence; a failed delete
/// records non-running observed evidence so stale Running cannot authorize
/// NMI.
#[tokio::test]
async fn legacy_stop_and_delete_update_or_remove_power_evidence() {
    let (server, mock, _dir) = test_server_with_mock_runtime();
    let stopped_id = "vm-stop-evidence";
    seed_legacy_running_vm(&server, &mock, stopped_id).await;
    proto::lifecycle_service_server::LifecycleService::stop_vm(
        &server,
        Request::new(proto::StopVmRequest {
            meta: Some(lifecycle_meta("op-stop-evidence", "1")),
            node_id: "node-1".to_string(),
            vm_id: stopped_id.to_string(),
            force: false,
        }),
    )
    .await
    .expect("stop succeeds");
    {
        let cache = server.cache.lock().await;
        let evidence = cache
            .vm_power_state_evidence(stopped_id)
            .expect("stop keeps power evidence");
        assert_eq!(evidence.desired_power_state, "stopped");
        assert_eq!(evidence.observed_power_state, "stopped");
    }
    let nmi_request = |operation_id: &str, vm_id: &str| proto::InjectNmiVmRequest {
        meta: Some(lifecycle_meta(operation_id, "1")),
        node_id: "node-1".to_string(),
        vm_id: vm_id.to_string(),
    };
    let refusal = proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
        &server,
        Request::new(nmi_request("op-nmi-after-stop", stopped_id)),
    )
    .await
    .expect_err("stopped VM must refuse NMI");
    assert_eq!(refusal.code(), tonic::Code::FailedPrecondition);
    assert_eq!(
        refusal
            .metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .unwrap()
            .to_str()
            .unwrap(),
        "INJECT_NMI_VM_NOT_RUNNING"
    );

    let deleted_id = "vm-delete-evidence";
    seed_legacy_running_vm(&server, &mock, deleted_id).await;
    proto::lifecycle_service_server::LifecycleService::delete_vm(
        &server,
        Request::new(proto::DeleteVmRequest {
            meta: Some(lifecycle_meta("op-delete-evidence", "1")),
            node_id: "node-1".to_string(),
            vm_id: deleted_id.to_string(),
            force: false,
        }),
    )
    .await
    .expect("delete succeeds");
    {
        let cache = server.cache.lock().await;
        assert!(cache.get_fragment("vm", deleted_id).is_none());
        assert!(
            cache.vm_power_state_evidence(deleted_id).is_none(),
            "delete must remove power evidence with the VM state"
        );
    }
    let missing = proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
        &server,
        Request::new(nmi_request("op-nmi-after-delete", deleted_id)),
    )
    .await
    .expect_err("deleted VM must refuse NMI");
    assert_eq!(
        missing
            .metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .unwrap()
            .to_str()
            .unwrap(),
        "INJECT_NMI_VM_NOT_FOUND"
    );

    // Failed delete: explicit non-running evidence, fragment retained for
    // retry, and NMI refuses based on observed Failed rather than stale Running.
    let (fail_server, fail_mock, _fail_dir) = test_server_with_mock_runtime();
    let failed_id = "vm-delete-fail-evidence";
    seed_legacy_running_vm(&fail_server, &fail_mock, failed_id).await;
    *fail_mock.fail_delete.lock().unwrap() = true;
    proto::lifecycle_service_server::LifecycleService::delete_vm(
        &fail_server,
        Request::new(proto::DeleteVmRequest {
            meta: Some(lifecycle_meta("op-delete-fail", "1")),
            node_id: "node-1".to_string(),
            vm_id: failed_id.to_string(),
            force: false,
        }),
    )
    .await
    .expect_err("forced delete failure must fail the RPC");
    {
        let cache = fail_server.cache.lock().await;
        let evidence = cache
            .vm_power_state_evidence(failed_id)
            .expect("failed delete keeps power evidence");
        assert_eq!(evidence.desired_power_state, "running");
        assert_eq!(evidence.observed_power_state, "failed");
    }
    let refusal = proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
        &fail_server,
        Request::new(nmi_request("op-nmi-after-delete-fail", failed_id)),
    )
    .await
    .expect_err("failed-delete VM must refuse NMI");
    assert_eq!(
        refusal
            .metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .unwrap()
            .to_str()
            .unwrap(),
        "INJECT_NMI_VM_NOT_RUNNING"
    );
    assert!(
        fail_mock.nmi_calls.lock().unwrap().is_empty(),
        "refused stop/delete NVMs must make zero adapter NMI calls"
    );
    assert!(
        mock.nmi_calls.lock().unwrap().is_empty(),
        "refused stop/delete VMs must make zero adapter NMI calls"
    );
}

/// #1249 review: snapshot/restore observed-power refresh must fail closed
/// when `vm.info` is unavailable instead of leaving stale Running cache
/// evidence that would authorize NMI.
#[tokio::test]
async fn legacy_refresh_probe_failure_clears_running_evidence_fail_closed() {
    let (server, mock, _dir) = test_server_with_mock_runtime();
    let vm_id = "vm-nmi-refresh-fail";
    seed_legacy_running_vm(&server, &mock, vm_id).await;
    mock.fail_next_vm_info_with(ChvError::Internal {
        reason: "probe unavailable".to_string(),
    });
    server
        .refresh_legacy_observed_power_from_adapter(vm_id)
        .await;
    {
        let cache = server.cache.lock().await;
        let evidence = cache.vm_power_state_evidence(vm_id).expect("evidence");
        assert_eq!(
            evidence.observed_power_state, "unknown",
            "failed refresh probe must clear prior Running evidence"
        );
        assert_eq!(evidence.desired_power_state, "running");
    }
    let refusal = proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
        &server,
        Request::new(proto::InjectNmiVmRequest {
            meta: Some(lifecycle_meta("op-nmi-after-refresh-fail", "1")),
            node_id: "node-1".to_string(),
            vm_id: vm_id.to_string(),
        }),
    )
    .await
    .expect_err("unknown observed evidence must refuse NMI");
    assert_eq!(
        refusal
            .metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .unwrap()
            .to_str()
            .unwrap(),
        "INJECT_NMI_VM_STATE_UNOBSERVED"
    );
    assert!(
        mock.nmi_calls.lock().unwrap().is_empty(),
        "fail-closed refresh must make zero adapter NMI calls"
    );
}

/// #1249 review: legacy NMI adapter failures must preserve truthful,
/// non-retryable classification instead of collapsing to `Status::internal`
/// (or silent success). Ambiguous `OutcomeUnknown`/`Timeout` become
/// `INJECT_NMI_VM_OUTCOME_UNKNOWN`, `NotFound` becomes
/// `INJECT_NMI_VM_NOT_FOUND`, typed preconditions keep their code, and
/// deterministic adapter failures keep their stable code.
#[tokio::test]
async fn legacy_inject_nmi_adapter_errors_map_to_typed_non_internal_refusals() {
    let (server, mock, _dir) = test_server_with_mock_runtime();
    let vm_id = "vm-nmi-errors";
    seed_legacy_running_vm(&server, &mock, vm_id).await;
    let request = |operation_id: &str| proto::InjectNmiVmRequest {
        meta: Some(lifecycle_meta(operation_id, "1")),
        node_id: "node-1".to_string(),
        vm_id: vm_id.to_string(),
    };
    let refusal_code = |status: &tonic::Status| -> String {
        status
            .metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .expect("typed refusal code metadata")
            .to_str()
            .unwrap()
            .to_string()
    };

    let cases = [
        (
            "outcome-unknown",
            ChvError::OutcomeUnknown {
                operation: "inject_nmi".to_string(),
                reason: "reply lost".to_string(),
            },
            Some(chv_errors::ErrorCode::INJECT_NMI_VM_OUTCOME_UNKNOWN),
        ),
        (
            "timeout",
            ChvError::Timeout {
                operation: "inject_nmi".to_string(),
                secs: 2,
            },
            Some(chv_errors::ErrorCode::INJECT_NMI_VM_OUTCOME_UNKNOWN),
        ),
        (
            "not-found",
            ChvError::NotFound {
                resource: "vm".to_string(),
                id: vm_id.to_string(),
            },
            Some("INJECT_NMI_VM_NOT_FOUND"),
        ),
        (
            "precondition",
            ChvError::Precondition {
                code: "INJECT_NMI_VM_NOT_RUNNING".to_string(),
                reason: "guest stopped".to_string(),
            },
            Some("INJECT_NMI_VM_NOT_RUNNING"),
        ),
        (
            "invalid-argument",
            ChvError::InvalidArgument {
                field: "vm_id".to_string(),
                reason: "bad vm".to_string(),
            },
            Some(chv_errors::ErrorCode::INVALID_ARGUMENT),
        ),
        (
            "internal",
            ChvError::Internal {
                reason: "deterministic adapter failure".to_string(),
            },
            Some(chv_errors::ErrorCode::INTERNAL),
        ),
    ];

    for (index, (label, error, expected_code)) in cases.into_iter().enumerate() {
        mock.fail_next_nmi_with(error);
        let status = proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
            &server,
            Request::new(request(&format!("op-nmi-error-{label}"))),
        )
        .await
        .expect_err("adapter failure must never become silent success");
        assert_eq!(
            status.code(),
            tonic::Code::FailedPrecondition,
            "{label}: must be a typed non-retryable refusal, got {status:?}"
        );
        assert_eq!(
            refusal_code(&status),
            expected_code.expect("typed code"),
            "{label}: refusal code must be preserved"
        );
        assert_eq!(
            mock.nmi_calls.lock().unwrap().len(),
            index + 1,
            "{label}: exactly one adapter attempt"
        );
    }

    // Adapter Unimplemented keeps its fast-fail status class so the
    // control plane can terminalise it as UNSUPPORTED_BY_AGENT.
    mock.fail_next_nmi_with(ChvError::Unimplemented {
        reason: "nmi unsupported by pinned hypervisor".to_string(),
    });
    let status = proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
        &server,
        Request::new(request("op-nmi-error-unimplemented")),
    )
    .await
    .expect_err("unimplemented adapter must not become success");
    assert_eq!(status.code(), tonic::Code::Unimplemented);
}

/// #1249 review: legacy NMI state proof + adapter call is serialized with
/// legacy pause/stop transitions via the per-VM lifecycle lock. A pause
/// already in flight (parked inside the adapter before it mutates state)
/// blocks a queued NMI; once pause finishes and records `paused` observed
/// evidence, the NMI refuses with `INJECT_NMI_VM_NOT_RUNNING` and makes
/// zero adapter NMI calls.
#[tokio::test]
async fn legacy_inject_nmi_queued_behind_pause_refuses_without_adapter_call() {
    let (server, mock, _dir) = test_server_with_mock_runtime();
    let vm_id = "vm-nmi-pause-race";
    seed_legacy_running_vm(&server, &mock, vm_id).await;
    mock.park_next_pause();

    let pause_server = server.clone();
    let pause_vm_id = vm_id.to_string();
    let pause_task = tokio::spawn(async move {
        let req = proto::PauseVmRequest {
            meta: Some(lifecycle_meta("op-pause-race", "1")),
            node_id: "node-1".to_string(),
            vm_id: pause_vm_id,
        };
        proto::lifecycle_service_server::LifecycleService::pause_vm(
            &pause_server,
            Request::new(req),
        )
        .await
    });
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        mock.pause_started.notified(),
    )
    .await
    .expect("pause should enter the adapter and park");

    let nmi_server = server.clone();
    let nmi_vm_id = vm_id.to_string();
    let nmi_task = tokio::spawn(async move {
        let req = proto::InjectNmiVmRequest {
            meta: Some(lifecycle_meta("op-nmi-pause-race", "1")),
            node_id: "node-1".to_string(),
            vm_id: nmi_vm_id,
        };
        proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
            &nmi_server,
            Request::new(req),
        )
        .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(
        mock.nmi_calls.lock().unwrap().is_empty(),
        "a paused-race NMI must wait for the in-flight pause lock, not call the adapter"
    );

    mock.pause_release.notify_one();
    pause_task
        .await
        .expect("pause task joins")
        .expect("pause succeeds");
    let refusal = nmi_task
        .await
        .expect("nmi task joins")
        .expect_err("queued NMI must be refused after pause");
    assert_eq!(refusal.code(), tonic::Code::FailedPrecondition);
    assert_eq!(
        refusal
            .metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .unwrap()
            .to_str()
            .unwrap(),
        "INJECT_NMI_VM_NOT_RUNNING"
    );
    assert!(
        mock.nmi_calls.lock().unwrap().is_empty(),
        "refused NMI must make zero adapter/CH NMI calls"
    );
    let cache = server.cache.lock().await;
    let evidence = cache.vm_power_state_evidence(vm_id).expect("evidence");
    assert_eq!(evidence.observed_power_state, "paused");
    assert_eq!(
        evidence.desired_power_state, "running",
        "observed update must preserve the control-plane-owned desired state"
    );
}

/// #1249 review: the same serialization holds for a legacy stop in
/// flight; a queued NMI waits for stop's observed evidence update, then
/// refuses without touching the adapter.
#[tokio::test]
async fn legacy_inject_nmi_queued_behind_stop_refuses_without_adapter_call() {
    let (server, mock, _dir) = test_server_with_mock_runtime();
    let vm_id = "vm-nmi-stop-race";
    seed_legacy_running_vm(&server, &mock, vm_id).await;
    mock.park_next_stop();

    let stop_server = server.clone();
    let stop_vm_id = vm_id.to_string();
    let stop_task = tokio::spawn(async move {
        let req = proto::StopVmRequest {
            meta: Some(lifecycle_meta("op-stop-race", "1")),
            node_id: "node-1".to_string(),
            vm_id: stop_vm_id,
            force: false,
        };
        proto::lifecycle_service_server::LifecycleService::stop_vm(&stop_server, Request::new(req))
            .await
    });
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        mock.stop_started.notified(),
    )
    .await
    .expect("stop should enter the adapter and park");

    let nmi_server = server.clone();
    let nmi_vm_id = vm_id.to_string();
    let nmi_task = tokio::spawn(async move {
        let req = proto::InjectNmiVmRequest {
            meta: Some(lifecycle_meta("op-nmi-stop-race", "1")),
            node_id: "node-1".to_string(),
            vm_id: nmi_vm_id,
        };
        proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
            &nmi_server,
            Request::new(req),
        )
        .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(mock.nmi_calls.lock().unwrap().is_empty());

    mock.stop_release.notify_one();
    stop_task
        .await
        .expect("stop task joins")
        .expect("stop succeeds");
    let refusal = nmi_task
        .await
        .expect("nmi task joins")
        .expect_err("queued NMI must be refused after stop");
    assert_eq!(refusal.code(), tonic::Code::FailedPrecondition);
    assert_eq!(
        refusal
            .metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .unwrap()
            .to_str()
            .unwrap(),
        "INJECT_NMI_VM_NOT_RUNNING"
    );
    assert!(mock.nmi_calls.lock().unwrap().is_empty());
    let cache = server.cache.lock().await;
    let evidence = cache.vm_power_state_evidence(vm_id).expect("evidence");
    assert_eq!(evidence.observed_power_state, "stopped");
    assert_eq!(evidence.desired_power_state, "stopped");
}

/// #1249 review: even when a pause/stop does not go through the legacy
/// per-VM lock (for example a lease-loss or raw-adapter path), the NMI
/// handler's adapter call re-proves Running under the adapter's own
/// lifecycle lock. A pause/stop that wins that adapter lock changes the
/// live state before the under-lock probe, so the legacy NMI refuses with
/// zero adapter NMI calls and leaves cache evidence unchanged.
#[tokio::test]
async fn legacy_inject_nmi_waits_for_adapter_lock_and_refuses_when_pause_or_stop_wins() {
    use chv_hypervisor_api::HypervisorAdapter;
    for state in ["Paused", "Stopped"] {
        let (server, mock, _dir) = test_server_with_mock_runtime();
        let vm_id = format!("vm-nmi-adapter-race-{}", state.to_ascii_lowercase());
        seed_legacy_running_vm(&server, &mock, &vm_id).await;

        let direct_mock = mock.clone();
        let direct_vm_id = vm_id.clone();
        let lifecycle_task = if state == "Paused" {
            mock.park_next_pause();
            tokio::spawn(async move {
                direct_mock
                    .pause_vm(&direct_vm_id, Some("op-direct-pause"))
                    .await
            })
        } else {
            mock.park_next_stop();
            tokio::spawn(async move {
                direct_mock
                    .stop_vm(&direct_vm_id, false, Some("op-direct-stop"))
                    .await
            })
        };
        if state == "Paused" {
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                mock.pause_started.notified(),
            )
            .await
            .expect("direct pause holds adapter lifecycle lock");
        } else {
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                mock.stop_started.notified(),
            )
            .await
            .expect("direct stop holds adapter lifecycle lock");
        }

        let nmi_server = server.clone();
        let nmi_vm_id = vm_id.clone();
        let nmi_task = tokio::spawn(async move {
            let req = proto::InjectNmiVmRequest {
                meta: Some(lifecycle_meta("op-nmi-adapter-race", "1")),
                node_id: "node-1".to_string(),
                vm_id: nmi_vm_id,
            };
            proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
                &nmi_server,
                Request::new(req),
            )
            .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(
            mock.nmi_calls.lock().unwrap().is_empty(),
            "{state}: queued NMI must not send while adapter lifecycle lock is held"
        );

        if state == "Paused" {
            mock.pause_release.notify_one();
        } else {
            mock.stop_release.notify_one();
        }
        lifecycle_task
            .await
            .expect("lifecycle task joins")
            .expect("direct pause/stop completes");
        let refusal = nmi_task
            .await
            .expect("nmi task joins")
            .expect_err("NMI after pause/stop must be refused");
        assert_eq!(refusal.code(), tonic::Code::FailedPrecondition);
        assert_eq!(
            refusal
                .metadata()
                .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
                .unwrap()
                .to_str()
                .unwrap(),
            "INJECT_NMI_VM_NOT_RUNNING",
            "{state}: under-lock probe must refuse non-Running"
        );
        assert!(
            mock.nmi_calls.lock().unwrap().is_empty(),
            "{state}: refused NMI must make zero adapter NMI calls"
        );
    }
}

/// #1249 review: NMI-before-pause is also serialized: while the NMI holds
/// the per-VM lock inside the adapter, a concurrent pause cannot reach the
/// adapter. Once NMI completes, pause runs and records the paused evidence.
#[tokio::test]
async fn legacy_inject_nmi_before_pause_serializes_then_pause_transitions() {
    let (server, mock, _dir) = test_server_with_mock_runtime();
    let vm_id = "vm-nmi-before-pause";
    seed_legacy_running_vm(&server, &mock, vm_id).await;
    mock.park_next_nmi();

    let nmi_server = server.clone();
    let nmi_vm_id = vm_id.to_string();
    let nmi_task = tokio::spawn(async move {
        let req = proto::InjectNmiVmRequest {
            meta: Some(lifecycle_meta("op-nmi-before-pause", "1")),
            node_id: "node-1".to_string(),
            vm_id: nmi_vm_id,
        };
        proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
            &nmi_server,
            Request::new(req),
        )
        .await
    });
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        mock.nmi_started.notified(),
    )
    .await
    .expect("NMI should enter the adapter and park");

    let pause_server = server.clone();
    let pause_vm_id = vm_id.to_string();
    let pause_task = tokio::spawn(async move {
        let req = proto::PauseVmRequest {
            meta: Some(lifecycle_meta("op-pause-after-nmi", "1")),
            node_id: "node-1".to_string(),
            vm_id: pause_vm_id,
        };
        proto::lifecycle_service_server::LifecycleService::pause_vm(
            &pause_server,
            Request::new(req),
        )
        .await
    });
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(50),
            mock.pause_started.notified()
        )
        .await
        .is_err(),
        "pause must not reach the adapter while NMI holds the per-VM lock"
    );

    mock.nmi_release.notify_one();
    let nmi_response = nmi_task
        .await
        .expect("nmi task joins")
        .expect("NMI succeeds before pause")
        .into_inner()
        .result
        .expect("ack result");
    assert_eq!(nmi_response.status, "ok");
    pause_task
        .await
        .expect("pause task joins")
        .expect("pause succeeds after NMI");
    assert_eq!(
        mock.nmi_calls.lock().unwrap().as_slice(),
        &[vm_id.to_string()]
    );
    assert_eq!(
        mock.pause_calls.lock().unwrap().as_slice(),
        &[vm_id.to_string()]
    );
    let cache = server.cache.lock().await;
    assert_eq!(
        cache
            .vm_power_state_evidence(vm_id)
            .unwrap()
            .observed_power_state,
        "paused"
    );
}

/// Build a core-managed server whose `vm-1` is lease-fenced and attached
/// to `vol-1`, with a journaled Core VM at version 1 so pause/resume can
/// submit against it.
async fn core_fenced_lifecycle_server(
    agent_dir: &std::path::Path,
    core_dir: &std::path::Path,
    lease_authority: Arc<MockLeaseAuthority>,
    seed_cache: impl FnOnce(&mut NodeCache),
) -> (
    AgentServer,
    cellhv_core_operations::AuthorityHandle,
    Arc<tokio::sync::Mutex<NodeCache>>,
    Arc<MockCloudHypervisorAdapter>,
    std::path::PathBuf,
    cellhv_core_operations::AuthorityActorJoin,
) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(core_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let host = cellhv_core_types::HostIdentity {
        id: cellhv_core_types::HostId::new("agent-server-test-host").unwrap(),
        resource_version: cellhv_core_types::ResourceVersion::ONE,
    };
    let service =
        cellhv_core_operations::OperationService::create_new(&core_dir.join("core.db"), &host)
            .unwrap();
    let (core_authority, join) =
        cellhv_core_operations::AuthorityActor::spawn(service, 16).unwrap();

    let adapter = Arc::new(MockCloudHypervisorAdapter::default());
    let runtime = seeded_runtime(agent_dir, adapter.clone()).await;
    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    cache.observe_vm_attachment("vm-1", &["vol-1".to_string()], &[]);
    cache.record_lease_fence("vm-1", test_fence());
    seed_cache(&mut cache);
    let cache_path = agent_dir.join("cache.json");
    cache.save(&cache_path).await.expect("seed cache");
    let cache = Arc::new(tokio::sync::Mutex::new(cache));
    let manager = crate::volume_lease_client::VolumeLeaseManager::new(
        lease_authority,
        Arc::new(crate::volume_lease_client::StordLeaseWitness::new(
            agent_dir.join("stord.sock"),
        )),
        "node-1",
        cache.clone(),
        Some(cache_path.clone()),
    );
    let mut server = AgentServer::new(
        cache.clone(),
        runtime,
        agent_dir.join("stord.sock"),
        agent_dir.join("nwd.sock"),
        Some(cache_path.clone()),
        agent_dir.to_path_buf(),
    )
    .with_volume_leases(manager);
    server.core_authority = Some(core_authority.clone());
    let spec = r#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
    proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(
            submit_meta("1"),
            "vm-1",
            "vm-1",
            spec,
        )),
    )
    .await
    .expect("seed the Core VM row");
    (server, core_authority, cache, adapter, cache_path, join)
}

/// Row 9: the start handler authorizes the fence under the derived Core
/// operation id (the id the executor passes to `start_refusal`), not the
/// legacy request id. The fence stays until the executor's successful
/// adapter start clears it.
#[tokio::test]
async fn core_managed_fenced_start_authorizes_derived_core_operation_id() {
    let agent_dir = tempfile::tempdir().unwrap();
    let core_dir = tempfile::tempdir().unwrap();
    let lease_authority = MockLeaseAuthority::granting(7);
    *lease_authority.get_result.lock().unwrap() =
        Some(Some(current_test_lease("vol-1", "node-1", 7)));
    let (server, core_authority, cache, _adapter, cache_path, join) = core_fenced_lifecycle_server(
        agent_dir.path(),
        core_dir.path(),
        lease_authority,
        |cache| insert_start_hint(cache, "vol-1", 7),
    )
    .await;
    let req = proto::StartVmRequest {
        meta: Some(lifecycle_meta("op-start-fenced", "2")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
    };
    let ack =
        proto::lifecycle_service_server::LifecycleService::start_vm(&server, Request::new(req))
            .await
            .expect("current epoch start accepted")
            .into_inner()
            .result
            .expect("ack result");
    assert_eq!(
        ack.status,
        chv_common::ACK_STATUS_IN_PROGRESS,
        "a merely journaled start is not a successful start"
    );
    let vm = cellhv_core_types::VmId::new("vm-1").unwrap();
    let core_id =
        crate::legacy_core_adapter::legacy_operation_id("node-1", &vm, "op-start-fenced").unwrap();
    let entry = core_authority.operation(core_id.clone()).await.unwrap();
    assert_eq!(
        entry.operation.kind,
        cellhv_core_types::OperationKind::StartVm
    );
    {
        let cache = cache.lock().await;
        let fence = cache
            .lease_fence("vm-1")
            .expect("the handler keeps the fence for the executor");
        assert_eq!(
            fence.authorized_operation_id.as_deref(),
            Some(core_id.as_str()),
            "start authorization must use the derived Core operation id the executor sees"
        );
        assert_ne!(
            fence.authorized_operation_id.as_deref(),
            Some("op-start-fenced"),
            "the legacy request id must not be recorded as the Core operation id"
        );
        assert!(fence.resume_authorized_operation_id.is_none());
    }
    let reloaded = NodeCache::load(&cache_path).await.expect("reload cache");
    let fence = reloaded
        .lease_fence("vm-1")
        .expect("the authorized fence stays durable until executor success");
    assert_eq!(
        fence.authorized_operation_id.as_deref(),
        Some(core_id.as_str())
    );

    core_authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// #1256 Wave 8 L3: a terminal Failed/Unsupported Core-managed start keeps
/// the lease fence (and never replays an adapter effect). The replay returns
/// the journaled truthful failure with no second Core operation row, and the
/// durable fence survives both the failed execution and the terminal replay.
#[tokio::test]
async fn core_managed_failed_or_unsupported_start_keeps_fence_and_no_second_effect() {
    struct Case {
        label: &'static str,
        outcome: fn() -> cellhv_core_operations::TerminalOutcome,
        expected_code: &'static str,
        expected_reason: &'static str,
        expected_core_status: cellhv_core_types::OperationStatus,
    }
    let cases = [
        Case {
            label: "failed",
            outcome: || {
                cellhv_core_operations::TerminalOutcome::Failed(serde_json::json!({
                    "code": "HUGE_PAGE_CAPACITY_EXHAUSTED",
                    "reason": "host hugepage pool has no free pages",
                }))
            },
            expected_code: "HUGE_PAGE_CAPACITY_EXHAUSTED",
            expected_reason: "host hugepage pool has no free pages",
            expected_core_status: cellhv_core_types::OperationStatus::Failed,
        },
        Case {
            label: "unsupported",
            outcome: || {
                cellhv_core_operations::TerminalOutcome::Unsupported(serde_json::json!({
                    "code": "START_VM_UNSUPPORTED",
                    "reason": "hypervisor cannot start this configuration",
                }))
            },
            expected_code: "START_VM_UNSUPPORTED",
            expected_reason: "hypervisor cannot start this configuration",
            expected_core_status: cellhv_core_types::OperationStatus::Unsupported,
        },
    ];

    for case in cases {
        let agent_dir = tempfile::tempdir().unwrap();
        let core_dir = tempfile::tempdir().unwrap();
        let lease_authority = MockLeaseAuthority::granting(7);
        *lease_authority.get_result.lock().unwrap() =
            Some(Some(current_test_lease("vol-1", "node-1", 7)));
        let (server, core_authority, cache, adapter, cache_path, join) =
            core_fenced_lifecycle_server(
                agent_dir.path(),
                core_dir.path(),
                lease_authority.clone(),
                |cache| insert_start_hint(cache, "vol-1", 7),
            )
            .await;
        let request = || proto::StartVmRequest {
            meta: Some(lifecycle_meta("op-start-terminal-failure", "2")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
        };
        let accepted = proto::lifecycle_service_server::LifecycleService::start_vm(
            &server,
            Request::new(request()),
        )
        .await
        .expect("current epoch start accepted")
        .into_inner()
        .result
        .expect("ack result");
        assert_eq!(
            accepted.status,
            chv_common::ACK_STATUS_IN_PROGRESS,
            "{}: merely journaled start is not success",
            case.label
        );
        let vm = cellhv_core_types::VmId::new("vm-1").unwrap();
        let core_id = crate::legacy_core_adapter::legacy_operation_id(
            "node-1",
            &vm,
            "op-start-terminal-failure",
        )
        .unwrap();
        let operations_after_accept = core_authority.operations().await.unwrap().len();
        let token = claim_status_row(&core_authority, &core_id, "attempt-start-failure").await;
        finish_status_row(&core_authority, &core_id, token, (case.outcome)()).await;

        let entry = core_authority.operation(core_id.clone()).await.unwrap();
        assert_eq!(
            entry.operation.status, case.expected_core_status,
            "{}",
            case.label
        );
        assert!(
            adapter.start_calls.lock().unwrap().is_empty(),
            "{}: a terminal journal outcome must not execute an adapter start",
            case.label
        );
        {
            let cache = cache.lock().await;
            let fence = cache
                .lease_fence("vm-1")
                .expect("a failed or unsupported start keeps the lease fence");
            assert_eq!(
                fence.volume_id, "vol-1",
                "{}: the fenced volume is preserved",
                case.label
            );
            assert_eq!(
                fence.epoch, 7,
                "{}: the fenced epoch is preserved",
                case.label
            );
            assert_eq!(
                fence.action,
                crate::cache::LeaseFenceAction::Paused,
                "{}",
                case.label
            );
            assert_eq!(
                fence.authorized_operation_id.as_deref(),
                Some(core_id.as_str()),
                "{}: the terminal start never clears or rewrites the authorization",
                case.label
            );
        }
        let reloaded = NodeCache::load(&cache_path).await.expect("reload cache");
        assert!(
            reloaded.lease_fence("vm-1").is_some(),
            "{}: the fence remains durable after the failure",
            case.label
        );

        // Re-arm the current-lease row for the replay handler's authority
        // verification. Replaying the same operation id returns the journaled
        // terminal failure and must not create a second row or adapter effect.
        *lease_authority.get_result.lock().unwrap() =
            Some(Some(current_test_lease("vol-1", "node-1", 7)));
        let replay = proto::lifecycle_service_server::LifecycleService::start_vm(
            &server,
            Request::new(request()),
        )
        .await
        .expect("terminal failure replay")
        .into_inner()
        .result
        .expect("ack result");
        assert_eq!(
            replay.status,
            chv_common::ACK_STATUS_FAILED,
            "{}",
            case.label
        );
        assert_eq!(replay.error_code, case.expected_code, "{}", case.label);
        assert!(
            replay.human_summary.contains(case.expected_reason),
            "{}: journaled reason must survive: {}",
            case.label,
            replay.human_summary
        );
        assert_eq!(
            core_authority.operations().await.unwrap().len(),
            operations_after_accept,
            "{}: replay must not journal a second start operation",
            case.label
        );
        assert!(
            adapter.start_calls.lock().unwrap().is_empty(),
            "{}: replay of a terminal failure must not execute an adapter start",
            case.label
        );
        assert!(
            lease_authority.releases.lock().unwrap().is_empty(),
            "{}: a failed start must not release the volume lease",
            case.label
        );
        {
            let cache = cache.lock().await;
            let fence = cache
                .lease_fence("vm-1")
                .expect("terminal failure replay keeps the lease fence");
            assert_eq!(
                fence.action,
                crate::cache::LeaseFenceAction::Paused,
                "{}",
                case.label
            );
        }
        let reloaded = NodeCache::load(&cache_path).await.expect("reload cache");
        assert!(
            reloaded.lease_fence("vm-1").is_some(),
            "{}: replay must not persist a fence clear",
            case.label
        );

        core_authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }
}

/// Row 9: an authorization write must refuse if the fence changed (or first
/// appeared) between the CP current-epoch check and the cache lock. This
/// closes the TOCTOU where an enforcement rewrite could otherwise inherit
/// an authorization minted for the previously verified fence.
#[tokio::test]
async fn authorize_verified_lease_fence_refuses_a_changed_or_new_fence_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let authority = MockLeaseAuthority::granting(7);
    let (server, cache, _adapter, cache_path) =
        fenced_start_server(dir.path(), authority, |cache| {
            insert_start_hint(cache, "vol-1", 7)
        })
        .await;
    let verified = cache.lock().await.lease_fence("vm-1").cloned().unwrap();

    // Enforcement rewrites the fence after the handler verified the old one.
    let rewritten = crate::cache::LeaseFence {
        action: crate::cache::LeaseFenceAction::Stopped,
        at_unix_ms: verified.at_unix_ms + 1,
        ..verified.clone()
    };
    cache
        .lock()
        .await
        .record_lease_fence("vm-1", rewritten.clone());
    let error = server
        .authorize_verified_lease_fence("vm-1", Some(&verified), "core-resume-op", "resume", true)
        .await
        .expect_err("a rewritten fence must refuse the stale snapshot");
    assert_eq!(error.code(), tonic::Code::FailedPrecondition);
    assert!(error.message().contains("NFS_LEASE_FENCED"), "{error}");
    {
        let cache = cache.lock().await;
        let fence = cache.lease_fence("vm-1").unwrap();
        assert_eq!(fence, &rewritten);
        assert!(
            fence.resume_authorized_operation_id.is_none(),
            "the rewritten fence must not inherit the stale authorization"
        );
    }

    // An unfenced snapshot must not authorize a fence that appeared later.
    cache.lock().await.clear_lease_fence("vm-1");
    cache.lock().await.record_lease_fence(
        "vm-1",
        crate::cache::LeaseFence {
            resume_authorized_operation_id: None,
            ..verified.clone()
        },
    );
    let error = server
        .authorize_verified_lease_fence("vm-1", None, "core-resume-op", "resume", true)
        .await
        .expect_err("a newly appeared fence must not be authorized without verification");
    assert_eq!(error.code(), tonic::Code::FailedPrecondition);
    let reloaded = NodeCache::load(&cache_path).await.expect("reload cache");
    assert!(
        reloaded
            .lease_fence("vm-1")
            .is_some_and(|fence| fence.resume_authorized_operation_id.is_none()),
        "no authorization for the new fence may be persisted"
    );
}

#[tokio::test]
async fn core_managed_fenced_resume_refuses_wrong_epoch_before_core_submission() {
    let agent_dir = tempfile::tempdir().unwrap();
    let core_dir = tempfile::tempdir().unwrap();
    let lease_authority = MockLeaseAuthority::granting(7);
    *lease_authority.get_result.lock().unwrap() =
        Some(Some(current_test_lease("vol-1", "node-2", 7)));
    let (server, core_authority, cache, adapter, cache_path, join) = core_fenced_lifecycle_server(
        agent_dir.path(),
        core_dir.path(),
        lease_authority,
        |cache| insert_start_hint(cache, "vol-1", 7),
    )
    .await;
    set_vm_paused(&adapter);
    let before = core_authority.operations().await.unwrap().len();

    let req = proto::ResumeVmRequest {
        meta: Some(lifecycle_meta("op-resume-refused", "2")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
    };
    let error =
        proto::lifecycle_service_server::LifecycleService::resume_vm(&server, Request::new(req))
            .await
            .expect_err("the wrong-epoch resume must be refused before Core submission");
    assert_eq!(error.code(), tonic::Code::FailedPrecondition);
    assert!(error.message().contains("NFS_LEASE_FENCED"), "{error}");
    assert!(error.message().contains("another node"), "{error}");
    assert_eq!(
        adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-1")
            .map(String::as_str),
        Some("Paused"),
        "a refused core-managed resume must not call the runtime"
    );
    let cache = cache.lock().await;
    assert_eq!(
        cache.lease_fence("vm-1").map(|fence| fence.action),
        Some(crate::cache::LeaseFenceAction::Paused)
    );
    assert!(cache.lease_fence("vm-1").is_some_and(|fence| {
        fence.authorized_operation_id.is_none() && fence.resume_authorized_operation_id.is_none()
    }));
    drop(cache);
    let reloaded = NodeCache::load(&cache_path).await.expect("reload cache");
    assert!(reloaded.lease_fence("vm-1").is_some());
    assert_eq!(
        core_authority.operations().await.unwrap().len(),
        before,
        "a fenced refusal must not journal a Core resume operation"
    );

    core_authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn core_managed_fenced_resume_admits_current_epoch_and_keeps_fence() {
    let agent_dir = tempfile::tempdir().unwrap();
    let core_dir = tempfile::tempdir().unwrap();
    let lease_authority = MockLeaseAuthority::granting(7);
    *lease_authority.get_result.lock().unwrap() =
        Some(Some(current_test_lease("vol-1", "node-1", 7)));
    let (server, core_authority, cache, adapter, cache_path, join) = core_fenced_lifecycle_server(
        agent_dir.path(),
        core_dir.path(),
        lease_authority.clone(),
        |cache| insert_start_hint(cache, "vol-1", 7),
    )
    .await;
    set_vm_paused(&adapter);
    let resume_request = |operation_id: &str| proto::ResumeVmRequest {
        meta: Some(lifecycle_meta(operation_id, "2")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
    };

    let accepted = proto::lifecycle_service_server::LifecycleService::resume_vm(
        &server,
        Request::new(resume_request("op-resume-fenced")),
    )
    .await
    .expect("the current epoch held by this node admits the resume")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(
        accepted.status,
        chv_common::ACK_STATUS_IN_PROGRESS,
        "the journaled resume waits for executor completion"
    );
    let vm = cellhv_core_types::VmId::new("vm-1").unwrap();
    let core_id =
        crate::legacy_core_adapter::legacy_operation_id("node-1", &vm, "op-resume-fenced").unwrap();
    let entry = core_authority.operation(core_id.clone()).await.unwrap();
    assert_eq!(
        entry.operation.kind,
        cellhv_core_types::OperationKind::ResumeVm
    );
    assert_eq!(
        core_authority
            .vm(vm.clone())
            .await
            .unwrap()
            .requested_power_state,
        cellhv_core_types::RequestedPowerState::Running
    );
    {
        let cache = cache.lock().await;
        let fence = cache
            .lease_fence("vm-1")
            .expect("a successful resume does not lift the fence");
        assert_eq!(fence.action, crate::cache::LeaseFenceAction::Paused);
        assert!(
            fence.authorized_operation_id.is_none(),
            "resume must not mint a start authorization"
        );
        assert_eq!(
            fence.resume_authorized_operation_id.as_deref(),
            Some(core_id.as_str()),
            "the handler must persist a non-clearing resume authorization for the derived Core operation id"
        );
    }
    let reloaded = NodeCache::load(&cache_path).await.expect("reload cache");
    let fence = reloaded
        .lease_fence("vm-1")
        .expect("the retained fence stays durable");
    assert_eq!(
        fence.resume_authorized_operation_id.as_deref(),
        Some(core_id.as_str()),
        "the resume authorization must be durable before submission"
    );
    assert_eq!(
        adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-1")
            .map(String::as_str),
        Some("Paused"),
        "the handler journals the mutation; it never resumes the runtime inline"
    );

    let token = claim_status_row(&core_authority, &core_id, "attempt-resume-fenced").await;
    finish_status_row(
        &core_authority,
        &core_id,
        token,
        cellhv_core_operations::TerminalOutcome::Succeeded(None),
    )
    .await;
    // The mock lease authority serves each `get` row once; re-arm the
    // current held row for the replay handler's authority check.
    *lease_authority.get_result.lock().unwrap() =
        Some(Some(current_test_lease("vol-1", "node-1", 7)));
    let succeeded = proto::lifecycle_service_server::LifecycleService::resume_vm(
        &server,
        Request::new(resume_request("op-resume-fenced")),
    )
    .await
    .expect("terminal resume replay")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(succeeded.status, chv_common::ACK_STATUS_OK);
    {
        let cache = cache.lock().await;
        let fence = cache
            .lease_fence("vm-1")
            .expect("terminal replay must not lift the fence");
        assert_eq!(fence.action, crate::cache::LeaseFenceAction::Paused);
        assert!(fence.authorized_operation_id.is_none());
        assert!(
            fence.resume_authorized_operation_id.is_none(),
            "terminal replay must withdraw the transient resume authorization"
        );
    }
    let reloaded = NodeCache::load(&cache_path).await.expect("reload cache");
    let fence = reloaded
        .lease_fence("vm-1")
        .expect("the retained fence stays durable");
    assert!(
        fence.resume_authorized_operation_id.is_none(),
        "the withdrawn resume authorization must be persisted"
    );

    core_authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// #801 acceptance: the older RPC is held at the agent past the newer
/// mutation's acceptance. Its arrival-time version probe therefore sees
/// the post-newer version and the version CAS alone would let it apply
/// last; the journaled-generation fence must refuse it so the newer
/// desired state survives.
///
/// "Held" is modeled by simply issuing the older handler call after the
/// newer mutation is accepted: the probe runs inside that call, exactly
/// as it does for an RPC that was delayed in flight.
#[tokio::test]
async fn late_older_lifecycle_rpc_cannot_regress_a_newer_accepted_mutation() {
    let (server, authority, _dir, _join) = shim_server().await;
    let vm_id = "vm-race";
    let spec = format!(
        r#"{{"name":"{vm_id}","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}}"#
    );

    // Generation 1 create through the desired-state shim.
    proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(submit_meta("1"), vm_id, vm_id, &spec)),
    )
    .await
    .expect("generation-1 create must be accepted");

    // The newer accepted mutation: stop at generation 9.
    let newer = proto::lifecycle_service_server::LifecycleService::stop_vm(
        &server,
        Request::new(proto::StopVmRequest {
            meta: Some(lifecycle_meta("op-stop", "9")),
            node_id: "node-1".to_string(),
            vm_id: vm_id.to_string(),
            ..Default::default()
        }),
    )
    .await;
    assert!(newer.is_ok(), "newer stop must be accepted: {newer:?}");

    // The older StartVm (generation 7) was in flight when the stop was
    // accepted; it is released only now, so its probe reads version 2.
    let late = proto::lifecycle_service_server::LifecycleService::start_vm(
        &server,
        Request::new(proto::StartVmRequest {
            meta: Some(lifecycle_meta("op-start", "7")),
            node_id: "node-1".to_string(),
            vm_id: vm_id.to_string(),
        }),
    )
    .await;
    let late = late.unwrap_err();
    assert_eq!(
        late.code(),
        tonic::Code::FailedPrecondition,
        "the superseded start must be refused, not applied last"
    );
    assert!(
        late.message().contains("stale generation"),
        "the refusal must come from the generation fence, not a version CAS: {late:?}"
    );
    // #801: the refusal is machine-readable, so the control plane can
    // terminalise the operation instead of re-deriving the condition
    // from its own journal (or matching this message text). The marker
    // must be present on the fence refusal only — the retryable
    // preconditions stay unmarked.
    assert_eq!(
        late.metadata()
            .get(chv_errors::REFUSAL_REASON_METADATA_KEY)
            .expect("the fence refusal must carry the refusal marker")
            .to_str()
            .unwrap(),
        chv_errors::STALE_GENERATION_REFUSAL
    );

    // The newer intent survives: nothing regressed it back to Running.
    let live = authority
        .vm(cellhv_core_types::VmId::new(vm_id).unwrap())
        .await
        .expect("VM must still be journaled");
    assert_eq!(
        live.requested_power_state,
        cellhv_core_types::RequestedPowerState::Stopped,
        "desired state must remain the newer stop"
    );
}

/// Claim and terminally fail the VM's latest journaled create through
/// the execution capability — the #368 fixture shape (a transient
/// effector failure with a public-safe code).
async fn terminally_fail_latest_create(
    authority: &cellhv_core_operations::AuthorityHandle,
    vm_id: &str,
) {
    let latest = authority
        .latest_create_state(cellhv_core_types::VmId::new(vm_id).unwrap())
        .await
        .unwrap()
        .expect("fixture requires a journaled create");
    let execution = authority.execution_handle();
    let token = cellhv_core_operations::AttemptToken::new("attempt-shim-fail").unwrap();
    let operation_id = latest.operation_id.clone();
    assert!(matches!(
        execution
            .claim_attempt(operation_id.clone(), token.clone())
            .await
            .unwrap(),
        cellhv_core_operations::ClaimResult::Acquired(_)
    ));
    execution
        .finish(
            operation_id,
            token,
            cellhv_core_operations::TerminalOutcome::Failed(
                serde_json::json!({"code": "RUNTIME_UNAVAILABLE"}),
            ),
        )
        .await
        .unwrap();
}

/// B1: a core-managed attach must not report `"ok"` merely because the
/// mutation was accepted. Here the executor terminally fails the
/// hot-plug (`RUNTIME_UNAVAILABLE`); the ack must surface that failure
/// and its journaled code instead of a success the guest never got.
#[tokio::test]
async fn core_managed_attach_reports_the_executors_terminal_failure() {
    struct FailingAttachRuntime {
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl cellhv_core_executor::CoreVmRuntime for FailingAttachRuntime {
        async fn execute(
            &self,
            operation: cellhv_core_operations::OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, cellhv_core_executor::RuntimeFailure>
        {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(
                operation.operation.kind,
                cellhv_core_types::OperationKind::AttachVolume
            );
            Err(cellhv_core_executor::RuntimeFailure::AttachDiskBufferedIo)
        }
    }

    let (server, authority, _dir, _join) = shim_server().await;
    let spec = r#"{"name":"vm-attach","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
    proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(
            submit_meta("1"),
            "vm-attach",
            "vm-attach",
            spec,
        )),
    )
    .await
    .expect("generation-1 create must be accepted");

    // Converge the create so the attach is admitted against a live VM.
    let execution = authority.execution_handle();
    let latest = authority
        .latest_create_state(cellhv_core_types::VmId::new("vm-attach").unwrap())
        .await
        .unwrap()
        .unwrap();
    let token = cellhv_core_operations::AttemptToken::new("attempt-create-ok").unwrap();
    let create_id = latest.operation_id.clone();
    assert!(matches!(
        execution
            .claim_attempt(create_id.clone(), token.clone())
            .await
            .unwrap(),
        cellhv_core_operations::ClaimResult::Acquired(_)
    ));
    execution
        .finish(
            create_id,
            token,
            cellhv_core_operations::TerminalOutcome::Succeeded(Some(
                serde_json::json!({"runtime": "created"}),
            )),
        )
        .await
        .unwrap();

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let executor = cellhv_core_executor::JournalExecutor::start(
        authority.execution_handle(),
        Arc::new(FailingAttachRuntime {
            calls: calls.clone(),
        }),
        1,
        4,
    )
    .unwrap();

    let attach = tokio::spawn({
        let server = server.clone();
        async move {
            proto::lifecycle_service_server::LifecycleService::attach_volume(
                &server,
                Request::new(proto::AttachVolumeRequest {
                    meta: Some(lifecycle_meta("op-attach-fail", "2")),
                    node_id: "node-1".to_string(),
                    volume: Some(proto::VolumeMutationSpec {
                        volume_id: "vol-fail".to_string(),
                        vm_id: "vm-attach".to_string(),
                        volume_spec_json: br#"{"backend_class":"local"}"#.to_vec(),
                    }),

                    attachment_id: String::new(),
                    online: false,
                }),
            )
            .await
        }
    });

    // The handler submits and then waits; drive the executor once the
    // AttachVolume operation is journaled.
    let attach_id = loop {
        let ready = authority
            .operations()
            .await
            .unwrap()
            .into_iter()
            .find(|entry| entry.operation.kind == cellhv_core_types::OperationKind::AttachVolume);
        if let Some(entry) = ready {
            break entry.operation.id;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    let scanned = executor.scan_ready().await.unwrap();
    assert_eq!(
        scanned.scheduled,
        vec![attach_id.clone()],
        "the executor must pick up the journaled attach"
    );

    let resp = attach
        .await
        .expect("the RPC must return an ack, not a transport error")
        .expect("a terminal executor failure is an ack, not an RPC error");
    let result = resp.into_inner().result.expect("ack result meta");
    assert_eq!(result.operation_id, "op-attach-fail");
    assert_ne!(
        result.status.to_ascii_lowercase(),
        "ok",
        "an accepted-then-failed attach must never ack as ok"
    );
    assert_eq!(
        result.status, "failed",
        "the terminal journal state decides the ack status"
    );
    assert_eq!(
        result.error_code, "ATTACH_DISK_BUFFERED_IO",
        "the typed journaled attach-disk cause must survive into the ack"
    );
    assert!(
        result.human_summary.contains("ATTACH_DISK_BUFFERED_IO"),
        "the summary names the cause: {:?}",
        result.human_summary
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the failure came from the executor, not a submit-time refusal"
    );

    let journaled = authority
        .operation(attach_id)
        .await
        .expect("the attach row stays journaled");
    assert_eq!(
        journaled.operation.status,
        cellhv_core_types::OperationStatus::Failed
    );
    executor.shutdown().await.unwrap();
}

/// #951: when the bounded wait expires while the Core journal row is
/// still `Accepted`/`Running`, the agent must report the distinct
/// `CORE_OPERATION_PENDING` class (marked `FAILED_PRECONDITION`), never a
/// plain `unavailable` that the CP flattens into `Internal` and later
/// mislabels `AGENT_REJECTED`. The Core operation here is deliberately
/// never driven to terminal by an executor.
#[tokio::test(start_paused = true)]
async fn core_managed_topology_pending_at_deadline_is_not_a_rejection() {
    let (server, authority, _dir, _join) = shim_server().await;
    let spec = r#"{"name":"vm-pending","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
    proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(
            submit_meta("1"),
            "vm-pending",
            "vm-pending",
            spec,
        )),
    )
    .await
    .expect("generation-1 create must be accepted");

    let latest = authority
        .latest_create_state(cellhv_core_types::VmId::new("vm-pending").unwrap())
        .await
        .unwrap()
        .expect("the create row must be journaled");
    let operation_id = latest.operation_id;
    let journaled = authority
        .operation(operation_id.clone())
        .await
        .expect("the create row must be readable");
    assert_eq!(
        journaled.operation.status,
        cellhv_core_types::OperationStatus::Accepted,
        "the fixture must leave the operation non-terminal"
    );

    let status = await_core_topology_outcome(&authority, &operation_id)
        .await
        .err()
        .expect("a non-terminal operation must not ack success or failure");

    assert_eq!(status.code(), tonic::Code::FailedPrecondition);
    assert_eq!(
        status
            .metadata()
            .get(chv_errors::REFUSAL_REASON_METADATA_KEY)
            .expect("the pending class must carry the refusal marker")
            .to_str()
            .unwrap(),
        chv_errors::CORE_OPERATION_PENDING_MARKER
    );
    assert_eq!(
        status
            .metadata()
            .get(chv_errors::CORE_OPERATION_ID_METADATA_KEY)
            .expect("the pending class must carry the operation id")
            .to_str()
            .unwrap(),
        operation_id.as_str()
    );
    assert!(
        status.message().contains(operation_id.as_str()),
        "the message must name the pending Core operation: {}",
        status.message()
    );

    let journaled = authority
        .operation(operation_id)
        .await
        .expect("the pending row stays journaled");
    assert!(
        matches!(
            journaled.operation.status,
            cellhv_core_types::OperationStatus::Accepted
                | cellhv_core_types::OperationStatus::Running
        ),
        "the deadline must not change the journal state: {:?}",
        journaled.operation.status
    );
}

/// B1 replay: after a first attach accept bumps the VM version, a
/// redispatch of the same legacy operation id must replay the journaled
/// request instead of re-reading the (now higher) live version, which
/// would change the idempotency fingerprint and conflict.
#[tokio::test]
async fn core_managed_attach_redispatch_replays_instead_of_conflicting() {
    struct SucceedingAttachRuntime {
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl cellhv_core_executor::CoreVmRuntime for SucceedingAttachRuntime {
        async fn execute(
            &self,
            operation: cellhv_core_operations::OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, cellhv_core_executor::RuntimeFailure>
        {
            assert_eq!(
                operation.operation.kind,
                cellhv_core_types::OperationKind::AttachVolume
            );
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(None)
        }
    }

    let (server, authority, _dir, _join) = shim_server().await;
    let spec = r#"{"name":"vm-replay","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
    proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(
            submit_meta("1"),
            "vm-replay",
            "vm-replay",
            spec,
        )),
    )
    .await
    .expect("generation-1 create must be accepted");

    // Converge the create so the attach is admitted against a live VM.
    let execution = authority.execution_handle();
    let latest = authority
        .latest_create_state(cellhv_core_types::VmId::new("vm-replay").unwrap())
        .await
        .unwrap()
        .unwrap();
    let token = cellhv_core_operations::AttemptToken::new("attempt-create-replay").unwrap();
    let create_id = latest.operation_id.clone();
    assert!(matches!(
        execution
            .claim_attempt(create_id.clone(), token.clone())
            .await
            .unwrap(),
        cellhv_core_operations::ClaimResult::Acquired(_)
    ));
    execution
        .finish(
            create_id,
            token,
            cellhv_core_operations::TerminalOutcome::Succeeded(Some(
                serde_json::json!({"runtime": "created"}),
            )),
        )
        .await
        .unwrap();

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let executor = cellhv_core_executor::JournalExecutor::start(
        authority.execution_handle(),
        Arc::new(SucceedingAttachRuntime {
            calls: calls.clone(),
        }),
        1,
        4,
    )
    .unwrap();

    let make_request = || proto::AttachVolumeRequest {
        meta: Some(lifecycle_meta("op-attach-replay", "2")),
        node_id: "node-1".to_string(),
        volume: Some(proto::VolumeMutationSpec {
            volume_id: "vol-replay".to_string(),
            vm_id: "vm-replay".to_string(),
            volume_spec_json: br#"{"backend_class":"local"}"#.to_vec(),
        }),

        attachment_id: String::new(),
        online: false,
    };

    // First dispatch: accepted, executed, acked ok.
    let first = tokio::spawn({
        let server = server.clone();
        let request = make_request();
        async move {
            proto::lifecycle_service_server::LifecycleService::attach_volume(
                &server,
                Request::new(request),
            )
            .await
        }
    });
    let attach_id = loop {
        let ready = authority
            .operations()
            .await
            .unwrap()
            .into_iter()
            .find(|entry| entry.operation.kind == cellhv_core_types::OperationKind::AttachVolume);
        if let Some(entry) = ready {
            break entry.operation.id;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    executor.scan_ready().await.unwrap();
    let first = first
        .await
        .expect("the RPC must return an ack")
        .expect("the first attach must succeed");
    assert_eq!(first.into_inner().result.expect("ack result").status, "ok");

    let bumped = authority
        .vm(cellhv_core_types::VmId::new("vm-replay").unwrap())
        .await
        .unwrap();
    assert_eq!(
        bumped.resource_version.get(),
        2,
        "the first accept advances the VM version"
    );

    // Redispatch the SAME legacy operation id/generation. The live version
    // is now 2; the handler must replay the journaled request rather than
    // build a fingerprint with the bumped version (which conflicts).
    let second = proto::lifecycle_service_server::LifecycleService::attach_volume(
        &server,
        Request::new(make_request()),
    )
    .await
    .expect("a redispatch of the same operation must replay, not conflict")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(second.status, "ok", "the replayed terminal success acks ok");
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the replay must not re-execute the attach"
    );
    let journaled = authority
        .operation(attach_id)
        .await
        .expect("the attach row stays journaled");
    assert_eq!(
        journaled.operation.status,
        cellhv_core_types::OperationStatus::Succeeded
    );
    executor.shutdown().await.unwrap();
}

fn legacy_journal_test_entry(
    operation_id: &cellhv_core_types::OperationId,
    command: cellhv_core_operations::MutationCommand,
    external_operation_id: &str,
    expected_vm_version: serde_json::Value,
) -> cellhv_core_operations::OperationJournalEntry {
    let request = serde_json::json!({
        "command": serde_json::to_value(&command).unwrap(),
        "expected_vm_version": expected_vm_version,
    });
    let kind = command.kind();
    let subject = command.subject();
    cellhv_core_operations::OperationJournalEntry {
        operation: cellhv_core_types::Operation {
            id: operation_id.clone(),
            kind,
            subject,
            status: cellhv_core_types::OperationStatus::Accepted,
            request_fingerprint: "legacy-test-fingerprint".to_owned(),
            attempt_count: 0,
            max_attempts: 1,
        },
        request,
        result: None,
        error: None,
        request_metadata: Some(cellhv_core_types::OperationRequestMetadata {
            requested_by: "cp".to_owned(),
            external_operation_id: external_operation_id.to_owned(),
            request_unix_ms: 1_759_000_000_000,
            legacy_generation: Some(1),
        }),
        recovery_assessment: None,
        update_vm_effect: None,
        update_vm_platform_assigned: None,
    }
}

#[test]
fn legacy_expected_version_binds_journal_entry_identity() {
    let vm_id = cellhv_core_types::VmId::new("vm-bind").unwrap();
    let other_vm = cellhv_core_types::VmId::new("vm-bind-other").unwrap();
    let derived =
        crate::legacy_core_adapter::legacy_operation_id("node-1", &vm_id, "op-bind").unwrap();
    let command = cellhv_core_operations::MutationCommand::StartVm {
        vm_id: vm_id.clone(),
    };
    let entry = legacy_journal_test_entry(&derived, command, "op-bind", serde_json::json!(7));

    let bound = legacy_expected_version_from_journal_entry(&entry, &derived, &vm_id, "op-bind")
        .expect("matching identity must be accepted");
    assert_eq!(
        bound,
        Some(cellhv_core_types::ResourceVersion::new(7).unwrap())
    );

    // The derived id must match the row's own operation id.
    let other_id =
        crate::legacy_core_adapter::legacy_operation_id("node-1", &vm_id, "op-other").unwrap();
    let wrong_id = legacy_expected_version_from_journal_entry(&entry, &other_id, &vm_id, "op-bind")
        .expect_err("mismatched operation id must fail closed");
    assert_eq!(wrong_id.code(), tonic::Code::FailedPrecondition);
    assert!(wrong_id.message().contains("different Core operation"));

    // The journal subject must name the requested VM.
    let mut wrong_subject = entry.clone();
    wrong_subject.operation.subject = cellhv_core_types::OperationSubject::Vm(other_vm.clone());
    let wrong_subject =
        legacy_expected_version_from_journal_entry(&wrong_subject, &derived, &vm_id, "op-bind")
            .expect_err("mismatched subject must fail closed");
    assert_eq!(wrong_subject.code(), tonic::Code::FailedPrecondition);
    assert!(wrong_subject.message().contains("different Core operation"));

    // The external operation id must match the legacy caller's id.
    let wrong_external =
        legacy_expected_version_from_journal_entry(&entry, &derived, &vm_id, "op-other")
            .expect_err("mismatched external operation id must fail closed");
    assert_eq!(wrong_external.code(), tonic::Code::FailedPrecondition);
    assert!(wrong_external
        .message()
        .contains("different legacy identity"));

    // The canonical command must target the requested VM, even when the
    // row's native subject and external id agree.
    let mut wrong_command = entry.clone();
    wrong_command.request = serde_json::json!({
        "command": serde_json::to_value(
            cellhv_core_operations::MutationCommand::StartVm {
                vm_id: other_vm,
            }
        )
        .unwrap(),
        "expected_vm_version": 7,
    });
    let wrong_command =
        legacy_expected_version_from_journal_entry(&wrong_command, &derived, &vm_id, "op-bind")
            .expect_err("mismatched canonical VM must fail closed");
    assert_eq!(wrong_command.code(), tonic::Code::FailedPrecondition);
    assert!(wrong_command.message().contains("different Core VM"));

    // Missing metadata and malformed/non-envelope requests fail closed.
    let mut missing_metadata = entry.clone();
    missing_metadata.request_metadata = None;
    let missing_metadata =
        legacy_expected_version_from_journal_entry(&missing_metadata, &derived, &vm_id, "op-bind")
            .expect_err("missing metadata must fail closed");
    assert_eq!(missing_metadata.code(), tonic::Code::Internal);

    let mut malformed = entry.clone();
    malformed.request = serde_json::json!({"bogus": 1});
    let malformed =
        legacy_expected_version_from_journal_entry(&malformed, &derived, &vm_id, "op-bind")
            .expect_err("malformed request must fail closed");
    assert_eq!(malformed.code(), tonic::Code::Internal);

    let mut not_envelope = entry.clone();
    not_envelope.request = serde_json::json!("not-an-object");
    let not_envelope =
        legacy_expected_version_from_journal_entry(&not_envelope, &derived, &vm_id, "op-bind")
            .expect_err("non-envelope request must fail closed");
    assert_eq!(not_envelope.code(), tonic::Code::Internal);

    // A valid identity without a usable recorded version returns None so
    // the caller can read the live VM version.
    let mut no_version = entry;
    no_version.request = serde_json::json!({
        "command": serde_json::to_value(
            cellhv_core_operations::MutationCommand::StartVm {
                vm_id: cellhv_core_types::VmId::new("vm-bind").unwrap(),
            }
        )
        .unwrap(),
        "expected_vm_version": null,
    });
    assert_eq!(
        legacy_expected_version_from_journal_entry(&no_version, &derived, &vm_id, "op-bind")
            .expect("valid identity without recorded version is not an error"),
        None
    );
}

#[tokio::test]
async fn legacy_expected_core_version_propagates_lookup_errors() {
    let authority = cellhv_core_operations::AuthorityHandle::disconnected();
    let vm_id = cellhv_core_types::VmId::new("vm-lookup-error").unwrap();
    let error = legacy_expected_core_version(&authority, "node-1", &vm_id, "op-lookup")
        .await
        .expect_err("non-NotFound lookup errors must propagate");
    assert_eq!(error.code(), tonic::Code::Unavailable);
    assert!(
        error.message().contains("core authority"),
        "unexpected lookup error message: {}",
        error.message()
    );
}

#[tokio::test]
async fn legacy_expected_core_version_rejects_forged_journal_identity() {
    let (_server, authority, _dir, _join) = shim_server().await;
    let definition = |vm_id: &str| cellhv_core_types::VmDefinition {
        balloon: None,
        id: cellhv_core_types::VmId::new(vm_id).unwrap(),

        display_name: None,
        description: None,
        labels: std::collections::BTreeMap::new(),
        name: vm_id.to_owned(),
        boot: cellhv_core_types::BootSpec::new("/kernel").unwrap(),
        compute: cellhv_core_types::ComputeSpec::new(2, 1024).unwrap(),
        storage: vec![],
        networks: vec![],
        requested_power_state: cellhv_core_types::RequestedPowerState::Stopped,
        observed_power_state: cellhv_core_types::ObservedPowerState::Unknown,
        resource_version: cellhv_core_types::ResourceVersion::ONE,
        cloud_init_userdata: None,
        hypervisor_tuning: None,
        vsock: None,
        platform: None,
        media: Vec::new(),
        boot_order: Vec::new(),
    };
    let metadata = |external_operation_id: &str| cellhv_core_types::OperationRequestMetadata {
        requested_by: "cp".to_owned(),
        external_operation_id: external_operation_id.to_owned(),
        request_unix_ms: 1_759_000_000_000,
        legacy_generation: Some(1),
    };

    // The row under the derived id targets a different VM subject.
    let target_vm = cellhv_core_types::VmId::new("vm-forged-target").unwrap();
    let subject_id =
        crate::legacy_core_adapter::legacy_operation_id("node-1", &target_vm, "op-forged-subject")
            .unwrap();
    authority
        .submit(cellhv_core_operations::SubmitMutation {
            operation_id: subject_id,
            idempotency_scope: "forged-identity-tests".to_owned(),
            idempotency_key: cellhv_core_types::IdempotencyKey::new("forged-subject").unwrap(),
            expected_vm_version: Some(cellhv_core_types::ResourceVersion::ONE),
            metadata: metadata("op-forged-subject"),
            command: cellhv_core_operations::MutationCommand::CreateVm {
                definition: definition("vm-forged-other"),
            },
        })
        .await
        .expect("forged subject row must journal");
    let subject_error =
        legacy_expected_core_version(&authority, "node-1", &target_vm, "op-forged-subject")
            .await
            .expect_err("a journal row with another VM subject must fail closed");
    assert_eq!(subject_error.code(), tonic::Code::FailedPrecondition);
    assert!(
        subject_error.message().contains("different Core operation"),
        "unexpected subject error: {}",
        subject_error.message()
    );

    // The row's subject matches but its legacy external id does not.
    let meta_vm = cellhv_core_types::VmId::new("vm-forged-meta").unwrap();
    let meta_id =
        crate::legacy_core_adapter::legacy_operation_id("node-1", &meta_vm, "op-forged-meta")
            .unwrap();
    authority
        .submit(cellhv_core_operations::SubmitMutation {
            operation_id: meta_id,
            idempotency_scope: "forged-identity-tests".to_owned(),
            idempotency_key: cellhv_core_types::IdempotencyKey::new("forged-meta").unwrap(),
            expected_vm_version: Some(cellhv_core_types::ResourceVersion::ONE),
            metadata: metadata("op-forged-other-external"),
            command: cellhv_core_operations::MutationCommand::CreateVm {
                definition: definition("vm-forged-meta"),
            },
        })
        .await
        .expect("forged metadata row must journal");
    let meta_error = legacy_expected_core_version(&authority, "node-1", &meta_vm, "op-forged-meta")
        .await
        .expect_err("a journal row with another external id must fail closed");
    assert_eq!(meta_error.code(), tonic::Code::FailedPrecondition);
    assert!(
        meta_error.message().contains("different legacy identity"),
        "unexpected metadata error: {}",
        meta_error.message()
    );

    authority.shutdown().await.unwrap();
}

/// The M2.5 dispatch shim: a generation-1 desired-state dispatch (the
/// control plane's create) routes through the Core authority. The VM
/// lands in the Core journal at version 1, the NodeCache VM axis is
/// NOT written directly (it stays a projection of Core execution), and
/// a verbatim retry of the same operation replays idempotently instead
/// of double-creating.
#[tokio::test]
async fn core_managed_desired_state_create_routes_through_core() {
    let (server, authority, _dir, _join) = shim_server().await;
    let spec = r#"{"name":"vm-new","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
    let make_request = || desired_state_request(submit_meta("1"), "vm-new", "vm-new", spec);

    let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(make_request()),
    )
    .await
    .expect("generation-1 create dispatch must be accepted");
    let result = resp.into_inner().result.unwrap();
    assert_eq!(result.status, "ok");
    assert!(result.human_summary.contains("Accepted"));

    // The authority journal holds the VM at version 1.
    let vm = authority
        .vm(cellhv_core_types::VmId::new("vm-new").unwrap())
        .await
        .expect("VM must exist in the Core journal");
    assert_eq!(vm.resource_version.get(), 1);

    // The NodeCache was not written: the VM axis is projection-only in
    // core-managed mode.
    assert!(
        server
            .cache
            .lock()
            .await
            .get_fragment("vm", "vm-new")
            .is_none(),
        "the shim must never write the cache directly"
    );

    // A verbatim retry (same operation id and generation — the control
    // plane retries the same row) replays instead of double-creating.
    let replay = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(make_request()),
    )
    .await
    .expect("create retry must replay, not fail");
    let replay_result = replay.into_inner().result.unwrap();
    assert_eq!(replay_result.status, "ok");
    assert!(
        replay_result.human_summary.contains("Replay"),
        "retry must surface the replay disposition, got {:?}",
        replay_result.human_summary
    );
    let vm_after = authority
        .vm(cellhv_core_types::VmId::new("vm-new").unwrap())
        .await
        .unwrap();
    assert_eq!(vm_after.resource_version.get(), 1);
}

/// #368 C1: a generation-1 re-drive task (a NEW control-plane operation
/// id for a VM whose journaled create terminally failed) routes through
/// the Core requeue primitive — a NEW CreateVm operation is journaled
/// for the residue-idempotent effector, the failed original stays
/// terminal, and a verbatim retry of the re-drive task converges on the
/// one requeued operation.
#[tokio::test]
async fn core_managed_create_redrive_routes_through_the_requeue_primitive() {
    let (server, authority, _dir, _join) = shim_server().await;
    let spec = r#"{"name":"vm-new","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;

    // The original create task, then its terminal effector failure.
    let create_meta = proto::RequestMeta {
        operation_id: "cp-create-1".to_owned(),
        ..submit_meta("1")
    };
    proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(create_meta, "vm-new", "vm-new", spec)),
    )
    .await
    .expect("original create dispatch must be accepted");
    terminally_fail_latest_create(&authority, "vm-new").await;
    let failed = authority
        .latest_create_state(cellhv_core_types::VmId::new("vm-new").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        failed.status,
        cellhv_core_types::OperationStatus::Failed,
        "fixture: the create must be terminally failed before the re-drive"
    );

    // The re-drive task: same generation, FRESH operation id (what the
    // orchestrator's re-drive pass issues).
    let redrive_meta = proto::RequestMeta {
        operation_id: "cp-redrive-1".to_owned(),
        ..submit_meta("1")
    };
    let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(
            redrive_meta.clone(),
            "vm-new",
            "vm-new",
            spec,
        )),
    )
    .await
    .expect("re-drive dispatch must be accepted");
    let result = resp.into_inner().result.unwrap();
    assert_eq!(result.status, "ok");
    assert!(result.human_summary.contains("Accepted"));

    // The journal now holds TWO create operations for the VM: the
    // failed original (untouched, still terminal) and the requeued
    // re-drive (accepted, claimable). The live row was never rewritten.
    let operations = authority.operations().await.unwrap();
    let creates = operations
        .iter()
        .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::CreateVm)
        .count();
    assert_eq!(creates, 2);
    let latest = authority
        .latest_create_state(cellhv_core_types::VmId::new("vm-new").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(latest.status, cellhv_core_types::OperationStatus::Accepted);
    assert_eq!(
        authority
            .vm(cellhv_core_types::VmId::new("vm-new").unwrap())
            .await
            .unwrap()
            .resource_version
            .get(),
        1,
        "the requeue must never rewrite the vms row"
    );

    // A verbatim retry of the re-drive task (the control plane retries
    // the same operation row) converges on the one requeued operation.
    let replay = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(
            redrive_meta,
            "vm-new",
            "vm-new",
            spec,
        )),
    )
    .await
    .expect("re-drive retry must replay, not fail");
    let replay_result = replay.into_inner().result.unwrap();
    assert_eq!(replay_result.status, "ok");
    assert!(replay_result.human_summary.contains("Replay"));
    let operations = authority.operations().await.unwrap();
    let creates = operations
        .iter()
        .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::CreateVm)
        .count();
    assert_eq!(creates, 2, "the retry must not insert a third create");
}

/// #368 C1 fence cooperation: while the latest create is incomplete
/// (in flight or inspect-required), a re-drive dispatch is refused with
/// FailedPrecondition — never a concurrent second create.
#[tokio::test]
async fn core_managed_create_redrive_refuses_an_incomplete_create() {
    let (server, authority, _dir, _join) = shim_server().await;
    let spec = r#"{"name":"vm-new","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
    let create_meta = proto::RequestMeta {
        operation_id: "cp-create-1".to_owned(),
        ..submit_meta("1")
    };
    proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(create_meta, "vm-new", "vm-new", spec)),
    )
    .await
    .unwrap();
    // Leave the create claimed (running) — the in-flight shape.
    let execution = authority.execution_handle();
    let latest = authority
        .latest_create_state(cellhv_core_types::VmId::new("vm-new").unwrap())
        .await
        .unwrap()
        .unwrap();
    let token = cellhv_core_operations::AttemptToken::new("attempt-shim-1").unwrap();
    assert!(matches!(
        execution
            .claim_attempt(latest.operation_id, token)
            .await
            .unwrap(),
        cellhv_core_operations::ClaimResult::Acquired(_)
    ));

    let redrive_meta = proto::RequestMeta {
        operation_id: "cp-redrive-1".to_owned(),
        ..submit_meta("1")
    };
    let error = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(
            redrive_meta,
            "vm-new",
            "vm-new",
            spec,
        )),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), tonic::Code::FailedPrecondition);
    // No second create was journaled.
    let operations = authority.operations().await.unwrap();
    assert_eq!(operations.len(), 1);
}

/// #368 review round 2 — joins the two separately-pinned halves of the
/// crash-recovery loop on the agent side: a re-drive claimed by the
/// executor and interrupted by a process crash surfaces as
/// InspectRequired after the restart classification; the operator
/// resolves it as Failed through the REAL resolve RPC, and P1's
/// `apply_core_create_states` then reports the VM as
/// `runtime_status="Failed"` with the resolution code — the exact
/// telemetry state the control plane's `redrive_failed_creates` pass
/// keys on. The CP half of the join is pinned in
/// chv-controlplane-service
/// (`redrive_rearms_after_operator_resolves_inspect_required`), which
/// consumes this exact report shape through the real telemetry
/// ingestion.
#[tokio::test]
async fn resolve_inspect_required_as_failed_reports_failed_state_for_redrive() {
    let (server, authority, dir, join) = shim_server().await;
    let spec = r#"{"name":"vm-new","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;

    // The #368 shape: the original create terminally fails, then the
    // re-drive dispatch requeues a fresh journaled create.
    let create_meta = proto::RequestMeta {
        operation_id: "cp-create-1".to_owned(),
        ..submit_meta("1")
    };
    proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(create_meta, "vm-new", "vm-new", spec)),
    )
    .await
    .expect("original create dispatch must be accepted");
    terminally_fail_latest_create(&authority, "vm-new").await;

    let redrive_meta = proto::RequestMeta {
        operation_id: "cp-redrive-1".to_owned(),
        ..submit_meta("1")
    };
    proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(
            redrive_meta,
            "vm-new",
            "vm-new",
            spec,
        )),
    )
    .await
    .expect("re-drive dispatch must be accepted");

    // The agent claims the requeued create, then the process dies
    // mid-run (the crash-during-re-drive window).
    let latest = authority
        .latest_create_state(cellhv_core_types::VmId::new("vm-new").unwrap())
        .await
        .unwrap()
        .expect("requeued create");
    let execution = authority.execution_handle();
    let token = cellhv_core_operations::AttemptToken::new("attempt-crash").unwrap();
    assert!(matches!(
        execution
            .claim_attempt(latest.operation_id.clone(), token)
            .await
            .unwrap(),
        cellhv_core_operations::ClaimResult::Acquired(_)
    ));
    // Crash + restart: shut the actor down, reopen the journal, and
    // run the restart classification (the existing M2.4 machinery).
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
    let service =
        cellhv_core_operations::OperationService::open_existing(&dir.path().join("core.db"))
            .unwrap();
    let (authority, join) = cellhv_core_operations::AuthorityActor::spawn(service, 16).unwrap();
    let classified = authority
        .execution_handle()
        .classify_restart_interrupted()
        .await
        .unwrap();
    assert_eq!(
        classified.len(),
        1,
        "the interrupted re-drive must be classified for operator resolution"
    );

    // While the re-drive is inspect-required, P1 must NOT report the
    // VM Failed: a rebuild-seeded fragment (reported as its desired
    // state) is flipped to Pending by the latest-create merge — the
    // signal that holds the CP's re-drive selection closed.
    let pre_resolve = crate::reconcile::apply_core_create_states(
        vec![crate::vm_runtime::VmRecord {
            vm_id: "vm-new".to_owned(),
            observed_generation: "1".to_owned(),
            runtime_status: "Running".to_owned(),
            health_status: "Unknown".to_owned(),
            last_error: None,
            consecutive_failures: 0,
            cpus: 1,
            memory_bytes: 1024,
            balloon: None,
            balloon_target_verified: false,
        }],
        authority.latest_create_states().await.unwrap(),
    );
    assert_eq!(pre_resolve.len(), 1, "one record reported: {pre_resolve:?}");
    assert_eq!(
        pre_resolve[0].runtime_status, "Pending",
        "an inspect-required create must report Pending, never Failed nor the desired phantom"
    );

    // The operator resolves the inspect-required re-drive as Failed
    // through the real RPC surface (the agent-shim resolve seam).
    let latest = authority
        .latest_create_state(cellhv_core_types::VmId::new("vm-new").unwrap())
        .await
        .unwrap()
        .expect("requeued create");
    let mut resolved_server = test_server();
    resolved_server.core_authority = Some(authority.clone());
    let resp =
        proto::lifecycle_service_server::LifecycleService::resolve_inspect_required_operation(
            &resolved_server,
            Request::new(proto::ResolveInspectRequiredOperationRequest {
                meta: Some(submit_meta("1")),
                vm_id: "vm-new".to_string(),
                operation_id: latest.operation_id.as_str().to_string(),
                disposition: "failed".to_string(),
                note: "operator verified the backend did not recover".to_string(),
            }),
        )
        .await
        .expect("resolve must succeed against the real authority");
    assert_eq!(resp.into_inner().result.unwrap().status, "ok");

    // P1: the merged report now carries the Failed state with the
    // resolution code — the exact VmStateReport payload
    // (runtime_status="Failed", last_error="OPERATOR_RESOLUTION",
    // observed_generation="0") the CP-side counterpart test consumes.
    let merged = crate::reconcile::apply_core_create_states(
        Vec::new(),
        authority.latest_create_states().await.unwrap(),
    );
    assert_eq!(
        merged.len(),
        1,
        "the failed create must be reported: {merged:?}"
    );
    assert_eq!(merged[0].vm_id, "vm-new");
    assert_eq!(merged[0].runtime_status, "Failed");
    assert_eq!(
        merged[0].last_error.as_deref(),
        Some("OPERATOR_RESOLUTION"),
        "the public-safe resolution code must ride the report"
    );
    assert_eq!(merged[0].observed_generation, "0");

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// #368 C1: a duplicate create dispatch after the create converged is
/// an idempotent success — no new operation, no requeue.
#[tokio::test]
async fn core_managed_create_dispatch_after_success_acks_idempotently() {
    let (server, authority, _dir, _join) = shim_server().await;
    let spec = r#"{"name":"vm-new","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
    let create_meta = proto::RequestMeta {
        operation_id: "cp-create-1".to_owned(),
        ..submit_meta("1")
    };
    proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(create_meta, "vm-new", "vm-new", spec)),
    )
    .await
    .unwrap();
    // The create succeeds.
    let execution = authority.execution_handle();
    let latest = authority
        .latest_create_state(cellhv_core_types::VmId::new("vm-new").unwrap())
        .await
        .unwrap()
        .unwrap();
    let token = cellhv_core_operations::AttemptToken::new("attempt-shim-1").unwrap();
    let succeeded_id = latest.operation_id.clone();
    execution
        .claim_attempt(succeeded_id.clone(), token.clone())
        .await
        .unwrap();
    execution
        .finish(
            succeeded_id,
            token,
            cellhv_core_operations::TerminalOutcome::Succeeded(Some(
                serde_json::json!({"runtime": "created"}),
            )),
        )
        .await
        .unwrap();

    // A NEW generation-1 task for the converged VM acks ok without
    // journaling anything.
    let duplicate_meta = proto::RequestMeta {
        operation_id: "cp-other-1".to_owned(),
        ..submit_meta("1")
    };
    let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(
            duplicate_meta,
            "vm-new",
            "vm-new",
            spec,
        )),
    )
    .await
    .expect("duplicate dispatch after convergence must ack ok");
    let result = resp.into_inner().result.unwrap();
    assert_eq!(result.status, "ok");
    assert_eq!(authority.operations().await.unwrap().len(), 1);
}

/// Converge a just-accepted create row so an update is admitted against
/// a live, settled VM (the real control-plane ordering).
async fn converge_latest_create(
    authority: &cellhv_core_operations::AuthorityHandle,
    vm_id: &str,
    token: &str,
) {
    let latest = authority
        .latest_create_state(cellhv_core_types::VmId::new(vm_id).unwrap())
        .await
        .unwrap()
        .expect("create row must be journaled");
    let token = cellhv_core_operations::AttemptToken::new(token).unwrap();
    let operation_id = latest.operation_id.clone();
    assert!(matches!(
        authority
            .execution_handle()
            .claim_attempt(operation_id.clone(), token.clone())
            .await
            .unwrap(),
        cellhv_core_operations::ClaimResult::Acquired(_)
    ));
    authority
        .execution_handle()
        .finish(
            operation_id,
            token,
            cellhv_core_operations::TerminalOutcome::Succeeded(Some(
                serde_json::json!({"runtime": "created"}),
            )),
        )
        .await
        .unwrap();
}

/// A generation-2 desired-state dispatch (resize carries the next
/// generation) routes through the Core `UpdateVm` contract:
/// the journaled target is accepted, the ack waits for the executor's
/// terminal state, the retry replays identically, and the status surface
/// observes the same identity.
#[tokio::test]
async fn core_managed_desired_state_update_routes_through_core() {
    let (server, authority, _dir, _join) = shim_server().await;
    let vm_id = "vm-update";
    let create_spec = format!(
        r#"{{"name":"{vm_id}","cpus":2,"memory_bytes":2048,"kernel_path":"/dev/null","disks":[],"nics":[]}}"#
    );
    let create_meta = lifecycle_meta("cp-create-update", "1");
    proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(
            create_meta,
            vm_id,
            vm_id,
            &create_spec,
        )),
    )
    .await
    .expect("generation-1 create must be accepted");
    converge_latest_create(&authority, vm_id, "attempt-create-update").await;

    let update_spec = format!(
        r#"{{"name":"{vm_id}","cpus":4,"memory_bytes":4096,"kernel_path":"/dev/null","disks":[],"nics":[]}}"#
    );
    let update_meta = lifecycle_meta("cp-update-1", "2");
    let make_request = || desired_state_request(update_meta.clone(), vm_id, vm_id, &update_spec);
    let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(make_request()),
    )
    .await
    .expect("generation-2 update must be accepted");
    let result = resp.into_inner().result.unwrap();
    assert_eq!(
        result.status,
        chv_common::ACK_STATUS_IN_PROGRESS,
        "an accepted update is not success until the executor reaches terminal"
    );

    let vm = authority
        .vm(cellhv_core_types::VmId::new(vm_id).unwrap())
        .await
        .unwrap();
    assert_eq!((vm.compute.vcpus, vm.compute.memory_bytes), (4, 4096));
    assert_eq!(vm.resource_version.get(), 2);
    assert_eq!(
        vm.requested_power_state,
        cellhv_core_types::RequestedPowerState::Running
    );

    let derived = crate::legacy_core_adapter::legacy_operation_id(
        "node-1",
        &cellhv_core_types::VmId::new(vm_id).unwrap(),
        "cp-update-1",
    )
    .unwrap();
    let entry = authority.operation(derived.clone()).await.unwrap();
    assert_eq!(
        entry.operation.kind,
        cellhv_core_types::OperationKind::UpdateVm
    );
    assert_eq!(
        entry.request_metadata.as_ref().unwrap().legacy_generation,
        Some(2)
    );

    // The status surface observes the same journaled identity.
    let observed = observed_operation(
        observe_core_status(
            &server,
            core_status_request("cp-update-1", proto::CoreOperationKind::UpdateVm, vm_id, 2),
        )
        .await
        .unwrap(),
    );
    assert_eq!(observed.state, proto::CoreOperationState::Accepted as i32);

    // A verbatim retry replays the journal without a second operation.
    let replay = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(make_request()),
    )
    .await
    .expect("verbatim retry must replay");
    assert_eq!(
        replay.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS
    );
    assert_eq!(
        authority
            .operations()
            .await
            .unwrap()
            .iter()
            .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::UpdateVm)
            .count(),
        1
    );

    // A changed payload under the same operation id is refused rather
    // than silently treated as a replay of the journaled target.
    let changed_spec = format!(
        r#"{{"name":"{vm_id}","cpus":8,"memory_bytes":4096,"kernel_path":"/dev/null","disks":[],"nics":[]}}"#
    );
    let changed = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(
            update_meta.clone(),
            vm_id,
            vm_id,
            &changed_spec,
        )),
    )
    .await
    .unwrap_err();
    assert_eq!(changed.code(), tonic::Code::InvalidArgument);
    assert_eq!(
        authority
            .vm(cellhv_core_types::VmId::new(vm_id).unwrap())
            .await
            .unwrap()
            .compute
            .vcpus,
        4,
        "a refused retry must not mutate the target"
    );

    // Converge the update; the retry now reports the terminal success and
    // the status surface reports Succeeded.
    let claim_token = cellhv_core_operations::AttemptToken::new("attempt-update-1").unwrap();
    assert!(matches!(
        authority
            .execution_handle()
            .claim_attempt(derived.clone(), claim_token.clone())
            .await
            .unwrap(),
        cellhv_core_operations::ClaimResult::Acquired(_)
    ));
    authority
        .execution_handle()
        .finish(
            derived.clone(),
            claim_token,
            cellhv_core_operations::TerminalOutcome::Succeeded(None),
        )
        .await
        .unwrap();
    let done = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(make_request()),
    )
    .await
    .expect("terminal retry must replay");
    let done = done.into_inner().result.unwrap();
    assert_eq!(done.status, chv_common::ACK_STATUS_OK);
    let observed = observed_operation(
        observe_core_status(
            &server,
            core_status_request("cp-update-1", proto::CoreOperationKind::UpdateVm, vm_id, 2),
        )
        .await
        .unwrap(),
    );
    assert_eq!(observed.state, proto::CoreOperationState::Succeeded as i32);

    // A terminal Unsupported outcome (e.g. running live resize refused
    // before any VMM side effect) replays as failed with its typed code.
    let unsupported_spec = format!(
        r#"{{"name":"{vm_id}","cpus":4,"memory_bytes":8192,"kernel_path":"/dev/null","disks":[],"nics":[]}}"#
    );
    let unsupported_meta = lifecycle_meta("cp-update-2", "3");
    let accepted = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(
            unsupported_meta.clone(),
            vm_id,
            vm_id,
            &unsupported_spec,
        )),
    )
    .await
    .expect("update must be accepted");
    assert_eq!(
        accepted.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS
    );
    let unsupported_id = crate::legacy_core_adapter::legacy_operation_id(
        "node-1",
        &cellhv_core_types::VmId::new(vm_id).unwrap(),
        "cp-update-2",
    )
    .unwrap();
    let token = cellhv_core_operations::AttemptToken::new("attempt-update-2").unwrap();
    assert!(matches!(
        authority
            .execution_handle()
            .claim_attempt(unsupported_id.clone(), token.clone())
            .await
            .unwrap(),
        cellhv_core_operations::ClaimResult::Acquired(_)
    ));
    authority
        .execution_handle()
        .finish(
            unsupported_id,
            token,
            cellhv_core_operations::TerminalOutcome::Unsupported(serde_json::json!({
                "code": "RESIZE_UNSUPPORTED",
                "reason": "running live resize is unsupported",
            })),
        )
        .await
        .unwrap();
    let failed = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(
            unsupported_meta,
            vm_id,
            vm_id,
            &unsupported_spec,
        )),
    )
    .await
    .expect("terminal failure must replay as a failed ack");
    let failed = failed.into_inner().result.unwrap();
    assert_eq!(failed.status, chv_common::ACK_STATUS_FAILED);
    assert_eq!(failed.error_code, "RESIZE_UNSUPPORTED");
}

/// Immutable legacy spec fields disagreeing with the current Core
/// definition are rejected at the shim BEFORE Core journals or persists
/// anything; only compute may change.
#[tokio::test]
async fn core_managed_desired_state_update_rejects_immutable_fields_before_core_reservation() {
    let (server, authority, _dir, _join) = shim_server().await;
    let vm_id = "vm-update-immutable";
    let create_spec = format!(
        r#"{{"name":"{vm_id}","cpus":2,"memory_bytes":2048,"kernel_path":"/dev/null","disks":[],"nics":[]}}"#
    );
    proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(
            lifecycle_meta("cp-create-immutable", "1"),
            vm_id,
            vm_id,
            &create_spec,
        )),
    )
    .await
    .expect("generation-1 create must be accepted");
    converge_latest_create(&authority, vm_id, "attempt-create-immutable").await;

    let cases: Vec<(&str, String)> = vec![
        (
            "name",
            r#"{"name":"other","cpus":4,"memory_bytes":4096,"kernel_path":"/dev/null","disks":[],"nics":[]}"#
                .to_string(),
        ),
        (
            "boot",
            format!(
                r#"{{"name":"{vm_id}","cpus":4,"memory_bytes":4096,"kernel_path":"/other-kernel","disks":[],"nics":[]}}"#
            ),
        ),
        (
            "requested_power_state",
            format!(
                r#"{{"name":"{vm_id}","cpus":4,"memory_bytes":4096,"kernel_path":"/dev/null","desired_state":"Stopped","disks":[],"nics":[]}}"#
            ),
        ),
        (
            "cloud_init_userdata",
            format!(
                r##"{{"name":"{vm_id}","cpus":4,"memory_bytes":4096,"kernel_path":"/dev/null","cloud_init_userdata":"#cloud-config","disks":[],"nics":[]}}"##
            ),
        ),
        (
            "storage",
            format!(
                r#"{{"name":"{vm_id}","cpus":4,"memory_bytes":4096,"kernel_path":"/dev/null","disks":[{{"volume_id":"vol-immutable"}}],"nics":[]}}"#
            ),
        ),
    ];
    for (index, (label, spec)) in cases.into_iter().enumerate() {
        let meta = lifecycle_meta(&format!("cp-update-immutable-{index}"), "2");
        let error = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(meta, vm_id, vm_id, &spec)),
        )
        .await
        .expect_err(label);
        assert_eq!(
            error.code(),
            tonic::Code::InvalidArgument,
            "{label} must be rejected before Core reservation"
        );
    }

    let vm = authority
        .vm(cellhv_core_types::VmId::new(vm_id).unwrap())
        .await
        .unwrap();
    assert_eq!(vm.resource_version.get(), 1, "no update may be journaled");
    assert_eq!((vm.compute.vcpus, vm.compute.memory_bytes), (2, 2048));
    assert_eq!(
        authority
            .operations()
            .await
            .unwrap()
            .iter()
            .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::UpdateVm)
            .count(),
        0
    );
}

/// A delayed update carrying an older control-plane generation is
/// rejected by the Core generation fence before its definition can
/// overwrite a newer accepted target.
#[tokio::test]
async fn core_managed_desired_state_update_stale_generation_is_fenced() {
    let (server, authority, _dir, _join) = shim_server().await;
    let vm_id = "vm-update-stale";
    let spec = |cpus: u32| {
        format!(
            r#"{{"name":"{vm_id}","cpus":{cpus},"memory_bytes":2048,"kernel_path":"/dev/null","disks":[],"nics":[]}}"#
        )
    };
    proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(
            lifecycle_meta("cp-create-stale", "1"),
            vm_id,
            vm_id,
            &spec(2),
        )),
    )
    .await
    .expect("generation-1 create must be accepted");
    converge_latest_create(&authority, vm_id, "attempt-create-stale").await;

    let newer = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(
            lifecycle_meta("cp-update-newer", "3"),
            vm_id,
            vm_id,
            &spec(6),
        )),
    )
    .await
    .expect("newer update must be accepted");
    assert_eq!(
        newer.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS
    );

    let stale = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(
            lifecycle_meta("cp-update-older", "2"),
            vm_id,
            vm_id,
            &spec(3),
        )),
    )
    .await
    .expect_err("older new operation must be fenced");
    assert_eq!(stale.code(), tonic::Code::FailedPrecondition);

    let vm = authority
        .vm(cellhv_core_types::VmId::new(vm_id).unwrap())
        .await
        .unwrap();
    assert_eq!((vm.compute.vcpus, vm.compute.memory_bytes), (6, 2048));
    assert_eq!(vm.resource_version.get(), 2);
}

/// Direct `resize_vm` in core-managed mode routes through the same
/// `UpdateVm` contract and waits for the executor's terminal
/// journal outcome rather than acking success at accept time.
#[tokio::test]
async fn core_managed_direct_resize_routes_through_core_update() {
    let (server, authority, _dir, _join) = shim_server().await;
    let vm_id = "vm-direct-resize";
    let create_spec = format!(
        r#"{{"name":"{vm_id}","cpus":2,"memory_bytes":2048,"kernel_path":"/dev/null","disks":[],"nics":[]}}"#
    );
    proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(
            lifecycle_meta("cp-create-resize", "1"),
            vm_id,
            vm_id,
            &create_spec,
        )),
    )
    .await
    .expect("generation-1 create must be accepted");
    converge_latest_create(&authority, vm_id, "attempt-create-resize").await;

    let request = || proto::ResizeVmRequest {
        expected_generation: None,
        meta: Some(lifecycle_meta("cp-direct-resize", "2")),
        node_id: "node-1".to_string(),
        vm_id: vm_id.to_string(),
        desired_vcpus: Some(4),
        desired_memory_bytes: None,
        desired_balloon_bytes: None,
    };
    let resp = proto::lifecycle_service_server::LifecycleService::resize_vm(
        &server,
        Request::new(request()),
    )
    .await
    .expect("direct resize must be accepted");
    assert_eq!(
        resp.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS
    );

    let vm = authority
        .vm(cellhv_core_types::VmId::new(vm_id).unwrap())
        .await
        .unwrap();
    assert_eq!(
        (vm.compute.vcpus, vm.compute.memory_bytes),
        (4, 2048),
        "absent resize fields keep the current compute value"
    );
    let derived = crate::legacy_core_adapter::legacy_operation_id(
        "node-1",
        &cellhv_core_types::VmId::new(vm_id).unwrap(),
        "cp-direct-resize",
    )
    .unwrap();
    let entry = authority.operation(derived.clone()).await.unwrap();
    assert_eq!(
        entry.operation.kind,
        cellhv_core_types::OperationKind::UpdateVm
    );

    let replay = proto::lifecycle_service_server::LifecycleService::resize_vm(
        &server,
        Request::new(request()),
    )
    .await
    .expect("retry must replay");
    assert_eq!(
        replay.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS
    );

    let token = cellhv_core_operations::AttemptToken::new("attempt-direct-resize").unwrap();
    assert!(matches!(
        authority
            .execution_handle()
            .claim_attempt(derived.clone(), token.clone())
            .await
            .unwrap(),
        cellhv_core_operations::ClaimResult::Acquired(_)
    ));
    authority
        .execution_handle()
        .finish(
            derived,
            token,
            cellhv_core_operations::TerminalOutcome::Succeeded(None),
        )
        .await
        .unwrap();
    let done = proto::lifecycle_service_server::LifecycleService::resize_vm(
        &server,
        Request::new(request()),
    )
    .await
    .expect("terminal retry must replay");
    assert_eq!(
        done.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_OK
    );
}

/// #1204 B4.2: additive `ResizeVmRequest.expected_generation` CAS is enforced
/// for core-managed stopped compatibility when present, missing CAS refuses
/// live running compute resizes, invalid/stale values journal nothing, and
/// exact replay preserves the predecessor version check.
#[tokio::test]
async fn core_managed_resize_expected_generation_cas_is_enforced() {
    let (server, authority, _dir, _join) = shim_server().await;
    let vm_id = "vm-resize-cas";
    let create_spec = format!(
        r#"{{"name":"{vm_id}","cpus":2,"memory_bytes":2048,"kernel_path":"/dev/null","disks":[],"nics":[]}}"#
    );
    proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(
            lifecycle_meta("cp-create-resize-cas", "1"),
            vm_id,
            vm_id,
            &create_spec,
        )),
    )
    .await
    .expect("create must be accepted");
    converge_latest_create(&authority, vm_id, "attempt-create-resize-cas").await;
    let core_vm_id = cellhv_core_types::VmId::new(vm_id).unwrap();
    assert_eq!(
        authority
            .vm(core_vm_id.clone())
            .await
            .unwrap()
            .resource_version
            .get(),
        1
    );

    let resize = |operation_id: &str, expected: Option<u64>, cpus: u32| proto::ResizeVmRequest {
        expected_generation: expected,
        meta: Some(lifecycle_meta(operation_id, "2")),
        node_id: "node-1".to_string(),
        vm_id: vm_id.to_string(),
        desired_vcpus: Some(cpus),
        desired_memory_bytes: None,
        desired_balloon_bytes: None,
    };
    let count_updates = || async {
        authority
            .operations()
            .await
            .unwrap()
            .iter()
            .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::UpdateVm)
            .count()
    };

    // Zero and out-of-signed-64-range values are invalid before journaling.
    for expected in [0, i64::MAX as u64 + 1] {
        let error = proto::lifecycle_service_server::LifecycleService::resize_vm(
            &server,
            Request::new(resize(&format!("op-invalid-{expected}"), Some(expected), 4)),
        )
        .await
        .expect_err("invalid expected_generation must fail");
        assert_eq!(error.code(), tonic::Code::InvalidArgument);
        assert!(error.message().contains("expected_generation"));
    }
    // Stale expected_generation fails precondition before journaling.
    let stale = proto::lifecycle_service_server::LifecycleService::resize_vm(
        &server,
        Request::new(resize("op-stale-resize", Some(99), 4)),
    )
    .await
    .expect_err("stale expected_generation must fail");
    assert_eq!(stale.code(), tonic::Code::FailedPrecondition);
    assert!(stale.message().contains("stale expected_generation"));
    assert_eq!(
        count_updates().await,
        0,
        "refusals must journal no UpdateVm"
    );
    let vm = authority.vm(core_vm_id.clone()).await.unwrap();
    assert_eq!(vm.compute.vcpus, 2);
    assert_eq!(vm.resource_version.get(), 1);

    // Positive matching expected_generation succeeds for stopped compatibility.
    let accepted = proto::lifecycle_service_server::LifecycleService::resize_vm(
        &server,
        Request::new(resize("op-matching-resize", Some(1), 4)),
    )
    .await
    .expect("matching expected_generation must be accepted");
    assert_eq!(
        accepted.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS
    );
    let vm = authority.vm(core_vm_id.clone()).await.unwrap();
    assert_eq!(vm.compute.vcpus, 4);
    assert_eq!(vm.resource_version.get(), 2);
    assert_eq!(count_updates().await, 1);

    // Exact replay with the same CAS returns the journaled operation; a
    // conflicting expected_generation on replay fails closed.
    let replay = proto::lifecycle_service_server::LifecycleService::resize_vm(
        &server,
        Request::new(resize("op-matching-resize", Some(1), 4)),
    )
    .await
    .expect("exact replay must succeed");
    assert_eq!(
        replay.into_inner().result.unwrap().status,
        chv_common::ACK_STATUS_IN_PROGRESS
    );
    let conflicting_replay = proto::lifecycle_service_server::LifecycleService::resize_vm(
        &server,
        Request::new(resize("op-matching-resize", Some(2), 4)),
    )
    .await
    .expect_err("replay with mismatched expected_generation must fail");
    assert_eq!(conflicting_replay.code(), tonic::Code::InvalidArgument);
    assert_eq!(count_updates().await, 1);

    // A running compute resize requires positive expected_generation and
    // refuses before journaling.
    authority
        .persist_observed_vm_state(
            core_vm_id.clone(),
            cellhv_core_types::ObservedPowerState::Running,
        )
        .await
        .unwrap();
    let missing_cas = proto::lifecycle_service_server::LifecycleService::resize_vm(
        &server,
        Request::new(resize("op-running-missing-cas", None, 6)),
    )
    .await
    .expect_err("running compute resize without CAS must fail");
    assert_eq!(missing_cas.code(), tonic::Code::FailedPrecondition);
    assert!(missing_cas.message().contains("expected_generation"));
    assert_eq!(count_updates().await, 1, "missing CAS journals no UpdateVm");
    let vm = authority.vm(core_vm_id).await.unwrap();
    assert_eq!(vm.compute.vcpus, 4);
}

/// Legacy (non-core-authority) `resize_vm` must not flatten a post-send
/// `OutcomeUnknown` into an opaque internal status: its error code stays
/// legible and it remains a non-terminal dispatch failure for retry.
#[tokio::test]
async fn legacy_resize_preserves_outcome_unknown_status() {
    let (server, mock, _dir) = test_server_with_mock_runtime();
    mock.fail_next_resize_with(ChvError::OutcomeUnknown {
        operation: "vm.resize for vm vm-legacy-resize".to_string(),
        reason: "reply lost after send".to_string(),
    });
    let error = proto::lifecycle_service_server::LifecycleService::resize_vm(
        &server,
        Request::new(proto::ResizeVmRequest {
            expected_generation: None,
            meta: Some(test_meta("2")),
            node_id: "node-1".to_string(),
            vm_id: "vm-legacy-resize".to_string(),
            desired_vcpus: Some(4),
            desired_memory_bytes: None,
            desired_balloon_bytes: None,
        }),
    )
    .await
    .expect_err("OutcomeUnknown must stay a gRPC error for retry");
    assert_eq!(error.code(), tonic::Code::Internal);
    assert!(
        error
            .message()
            .contains("OUTCOME_UNKNOWN: outcome unknown for"),
        "typed outcome-unknown code must survive the legacy handler: {:?}",
        error.message()
    );
}

/// The routing decision must never guess: every non-canonical
/// generation — non-numeric, empty, zero, leading zeros, signed
/// forms, surrounding whitespace, or out of i64 range — is rejected
/// as InvalidArgument BEFORE the stale gate and the authority. The
/// cache is seeded so the VM is already in the projection: the code
/// must not depend on projection state (a malformed generation is
/// InvalidArgument whether or not a projection entry exists, never
/// a stale-gate FailedPrecondition).
#[tokio::test]
async fn core_managed_desired_state_rejects_unparseable_generation() {
    let mut server = test_server();
    server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
    // Seed the projection so the stale-gate branch is live for this VM:
    // the malformed-generation rejection must fire before it.
    {
        let mut cache = server.cache.lock().await;
        cache.observe_generation("vm", "vm-x", "1");
    }
    let spec = r#"{"name":"vm-x","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
    for malformed in [
        "not-a-number",
        "",
        "0",
        "00",
        "01",
        "+1",
        "-1",
        " 1",
        "1 ",
        // i64::MAX + 1 and u64::MAX: generations are control-plane
        // i64 sequence values; anything larger is out of range, not
        // an update task.
        "9223372036854775808",
        "18446744073709551615",
    ] {
        let error = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(
                test_meta(malformed),
                "vm-x",
                "vm-x",
                spec,
            )),
        )
        .await
        .unwrap_err();
        assert_eq!(
            error.code(),
            tonic::Code::InvalidArgument,
            "generation {malformed:?} must be rejected as invalid argument"
        );
    }
}

/// The fragment's generation must agree with the task's: a divergence
/// is malformed dispatch data (the control plane sets both from the
/// same accept-time value), rejected before any authority access.
#[tokio::test]
async fn core_managed_desired_state_rejects_fragment_generation_divergence() {
    let mut server = test_server();
    server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
    let spec = r#"{"name":"vm-x","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
    let mut request = desired_state_request(test_meta("1"), "vm-x", "vm-x", spec);
    request.fragment.as_mut().unwrap().generation = "5".to_string();
    let error = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(request),
    )
    .await
    .unwrap_err();
    assert_eq!(
        error.code(),
        tonic::Code::InvalidArgument,
        "a fragment/meta generation divergence must never be arbitrated or guessed"
    );
}

/// A fragment whose identity disagrees with the request's VM id is
/// malformed dispatch data, rejected before any authority access.
#[tokio::test]
async fn core_managed_desired_state_rejects_fragment_identity_mismatch() {
    let mut server = test_server();
    server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
    let spec = r#"{"name":"vm-x","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
    let error = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(
            test_meta("1"),
            "vm-x",
            "some-other-vm",
            spec,
        )),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), tonic::Code::InvalidArgument);
}

/// The same stale-generation gate as the legacy branch: a dispatch
/// older than the last projected outcome is rejected before Core sees
/// it (the disconnected handle would surface as Unavailable if the
/// submission were attempted).
#[tokio::test]
async fn core_managed_desired_state_rejects_stale_generation() {
    let mut server = test_server();
    server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
    {
        let mut cache = server.cache.lock().await;
        seed_vm_fragment_generation(&mut cache, "vm-old", "5");
    }
    let spec = r#"{"name":"vm-old","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
    let error = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(
            test_meta("3"),
            "vm-old",
            "vm-old",
            spec,
        )),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), tonic::Code::FailedPrecondition);
}

/// Node-operator state transitions (drain/maintenance/scheduling) are not
/// lifecycle effectors: they must keep working in core-managed mode so
/// operators can still drain or maintain a node.
#[tokio::test]
async fn core_managed_operator_node_state_remains_available() {
    let mut server = test_server();
    server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
    let resp = proto::lifecycle_service_server::LifecycleService::drain_node(
        &server,
        Request::new(proto::DrainNodeRequest {
            meta: Some(test_meta("5")),
            node_id: "node-1".to_string(),
            ..Default::default()
        }),
    )
    .await;
    assert!(resp.is_ok());
    assert_eq!(server.cache.lock().await.node_state, "Draining");
}

// -----------------------------------------------------------------
// ADR-029 §1–§3: agent TCP mTLS listener (E01.2b).
// -----------------------------------------------------------------

struct TcpTestCa {
    params: rcgen::CertificateParams,
    key: rcgen::KeyPair,
    cert_pem: Vec<u8>,
    cert_der: Vec<u8>,
}

impl TcpTestCa {
    fn new(common_name: &str) -> Self {
        let key = rcgen::KeyPair::generate().expect("CA keypair");
        let mut params = rcgen::CertificateParams::default();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        params.key_usages = vec![
            rcgen::KeyUsagePurpose::KeyCertSign,
            rcgen::KeyUsagePurpose::CrlSign,
            rcgen::KeyUsagePurpose::DigitalSignature,
        ];
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, common_name);
        let cert = params.self_signed(&key).expect("CA certificate");
        Self {
            params,
            key,
            cert_pem: cert.pem().into_bytes(),
            cert_der: cert.der().to_vec(),
        }
    }

    fn issue(&self, common_name: &str, server: bool) -> (Vec<u8>, Vec<u8>) {
        use rcgen::string::Ia5String;

        let key = rcgen::KeyPair::generate().expect("leaf keypair");
        let mut params = rcgen::CertificateParams::default();
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, common_name);
        params.is_ca = rcgen::IsCa::NoCa;
        params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![if server {
            rcgen::ExtendedKeyUsagePurpose::ServerAuth
        } else {
            rcgen::ExtendedKeyUsagePurpose::ClientAuth
        }];
        if server {
            params.subject_alt_names.push(rcgen::SanType::DnsName(
                Ia5String::try_from("localhost").expect("DNS SAN"),
            ));
            params.subject_alt_names.push(rcgen::SanType::IpAddress(
                std::net::Ipv4Addr::LOCALHOST.into(),
            ));
        }
        let issuer = rcgen::Issuer::from_params(&self.params, &self.key);
        let cert = params.signed_by(&key, &issuer).expect("leaf certificate");
        (cert.pem().into_bytes(), key.serialize_pem().into_bytes())
    }
}

struct TcpTestPki {
    server_ca: TcpTestCa,
    client_ca: TcpTestCa,
    server_cert: Vec<u8>,
    server_key: Vec<u8>,
}

impl TcpTestPki {
    fn new() -> Self {
        // ring is the workspace-wide rustls provider. Process-level
        // installation is required before any TLS handshake in tests.
        static INSTALL: std::sync::Once = std::sync::Once::new();
        INSTALL.call_once(|| {
            #[allow(deprecated)]
            let _ = rustls::crypto::ring::default_provider().install_default();
        });
        let server_ca = TcpTestCa::new("agent-server-ca");
        let client_ca = TcpTestCa::new("control-plane-client-ca");
        let (server_cert, server_key) = server_ca.issue("node-1", true);
        Self {
            server_ca,
            client_ca,
            server_cert,
            server_key,
        }
    }

    fn listener_config(&self, allowed_client_identity: &str) -> TcpListenerConfig {
        TcpListenerConfig::from_pem(
            self.server_cert.clone(),
            self.server_key.clone(),
            self.client_ca.cert_pem.clone(),
            allowed_client_identity,
        )
        .expect("valid TCP listener config")
    }

    fn client_tls(
        &self,
        client_cert: Vec<u8>,
        client_key: Vec<u8>,
    ) -> tonic::transport::ClientTlsConfig {
        tonic::transport::ClientTlsConfig::new()
            .ca_certificate(Certificate::from_pem(self.server_ca.cert_pem.clone()))
            .identity(Identity::from_pem(client_cert, client_key))
            .domain_name("localhost")
    }
}

async fn spawn_tcp_agent(
    pki: &TcpTestPki,
    auth: AgentAuth,
    allowed_client_identity: &str,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral TCP port");
    let addr = listener.local_addr().expect("listener addr");
    let tls = pki.listener_config(allowed_client_identity);
    let server = test_server().with_agent_auth(auth);
    let handle = tokio::spawn(async move {
        let _ = server.serve_tcp_listener(listener, tls).await;
    });
    (addr, handle)
}

async fn connect_tcp_reconcile(
    addr: SocketAddr,
    tls: tonic::transport::ClientTlsConfig,
) -> proto::reconcile_service_client::ReconcileServiceClient<tonic::transport::Channel> {
    let channel =
        tonic::transport::Endpoint::try_from(format!("https://localhost:{}", addr.port()))
            .expect("endpoint")
            .tls_config(tls)
            .expect("client TLS config")
            .connect()
            .await
            .expect("mTLS connect");
    proto::reconcile_service_client::ReconcileServiceClient::new(channel)
}

fn tcp_test_auth() -> AgentAuth {
    AgentAuth::new(TEST_AGENT_TOKEN, false, Vec::new())
}

/// Complete a real mTLS handshake and return the DER of the certificate
/// the listener presented. Used by the reload test: a tonic client hides
/// the peer chain, and the assertion is specifically about which leaf
/// serial is on the wire.
async fn presented_server_certificate(
    addr: SocketAddr,
    pki: &TcpTestPki,
) -> Result<Vec<u8>, String> {
    use rustls::pki_types::pem::PemObject;

    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(rustls::pki_types::CertificateDer::from(
            pki.server_ca.cert_der.clone(),
        ))
        .map_err(|e| format!("cannot add the test server CA: {e}"))?;

    let (client_cert, client_key) = pki.client_ca.issue("chv-controlplane-client", false);
    let cert_chain = vec![
        rustls::pki_types::CertificateDer::from_pem_slice(&client_cert)
            .map_err(|e| format!("cannot parse the test client certificate: {e}"))?,
    ];
    let key = rustls::pki_types::PrivateKeyDer::from_pem_slice(&client_key)
        .map_err(|e| format!("cannot parse the test client key: {e}"))?;

    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("cannot build the test TLS versions: {e}"))?
        .with_root_certificates(roots)
        .with_client_auth_cert(cert_chain, key)
        .map_err(|e| format!("cannot build the test client identity: {e}"))?;

    let tcp = tokio::net::TcpStream::connect(addr)
        .await
        .map_err(|e| format!("cannot connect to the agent listener: {e}"))?;
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let server_name = rustls::pki_types::ServerName::try_from("localhost")
        .map_err(|e| format!("invalid test server name: {e}"))?
        .to_owned();
    let stream = connector
        .connect(server_name, tcp)
        .await
        .map_err(|e| format!("the mTLS handshake failed: {e}"))?;
    let (_, session) = stream.get_ref();
    session
        .peer_certificates()
        .and_then(|certs| certs.first())
        .map(|cert| cert.as_ref().to_vec())
        .ok_or_else(|| "the listener presented no certificate".to_string())
}

fn leaf_serial(der: &[u8]) -> String {
    x509_parser::parse_x509_certificate(der)
        .expect("parse the presented leaf certificate")
        .1
        .tbs_certificate
        .raw_serial_as_string()
}

fn leaf_serial_from_pem(pem: &[u8]) -> String {
    use rustls::pki_types::pem::PemObject;
    let der = rustls::pki_types::CertificateDer::from_pem_slice(pem)
        .expect("parse the test leaf certificate PEM");
    leaf_serial(der.as_ref())
}

/// tonic's `Endpoint::connect` can be lazy, so a refused mTLS handshake
/// may only surface on the first RPC. Treat either outcome as a refusal;
/// a successful RPC is the only failure.
async fn assert_tcp_handshake_refused(addr: SocketAddr, tls: tonic::transport::ClientTlsConfig) {
    let endpoint =
        tonic::transport::Endpoint::try_from(format!("https://localhost:{}", addr.port()))
            .expect("endpoint")
            .tls_config(tls)
            .expect("client TLS config");
    let refused = match endpoint.connect().await {
        Err(_) => true,
        Ok(channel) => {
            let mut client = proto::reconcile_service_client::ReconcileServiceClient::new(channel);
            tokio::time::timeout(
                Duration::from_secs(5),
                client.apply_node_desired_state(with_token(
                    node_desired_state_request(),
                    TEST_AGENT_TOKEN,
                )),
            )
            .await
            .map(|result| result.is_err())
            .unwrap_or(true)
        }
    };
    assert!(
        refused,
        "the mTLS handshake must be refused before any RPC can succeed"
    );
}

#[tokio::test]
async fn tcp_listener_accepts_the_control_plane_identity_over_mtls() {
    let pki = TcpTestPki::new();
    let (client_cert, client_key) = pki.client_ca.issue("chv-controlplane-client", false);
    let (addr, handle) = spawn_tcp_agent(&pki, tcp_test_auth(), "chv-controlplane-client").await;

    let mut client = connect_tcp_reconcile(addr, pki.client_tls(client_cert, client_key)).await;
    let ack = client
        .apply_node_desired_state(with_token(node_desired_state_request(), TEST_AGENT_TOKEN))
        .await
        .expect("authorized control-plane client must reach the handler");
    assert_eq!(ack.into_inner().result.expect("result").status, "ok");
    handle.abort();
}

#[tokio::test]
async fn tcp_listener_reload_presents_the_rotated_serial_without_restart() {
    let pki = TcpTestPki::new();
    // Same CA, same CN: exactly the shape a node-server rotation issues.
    let (leaf_a, key_a) = pki.server_ca.issue("node-1", true);
    let (leaf_b, key_b) = pki.server_ca.issue("node-1", true);
    let expected_a = leaf_serial_from_pem(&leaf_a);
    let expected_b = leaf_serial_from_pem(&leaf_b);
    assert_ne!(expected_a, expected_b, "test identities must differ");

    let dir = tempfile::tempdir().expect("tempdir");
    let cert_path = dir.path().join("agent-server.crt");
    let key_path = dir.path().join("agent-server.key");
    let client_ca_path = dir.path().join("cp-client-ca.crt");
    std::fs::write(&cert_path, &leaf_a).expect("write initial certificate");
    std::fs::write(&key_path, &key_a).expect("write initial key");
    std::fs::write(&client_ca_path, &pki.client_ca.cert_pem).expect("write client CA");

    let initial = TcpListenerConfig::from_files(
        &cert_path,
        &key_path,
        &client_ca_path,
        "chv-controlplane-client",
    )
    .await
    .expect("initial listener material");

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener
        .set_nonblocking(true)
        .expect("non-blocking listener");
    let addr = listener.local_addr().expect("listener addr");
    let (reload_tx, reload_rx) = tokio::sync::watch::channel(initial.clone());
    let handle = tokio::spawn(async move {
        test_server()
            .with_agent_auth(tcp_test_auth())
            .serve_tcp_with_reload(listener, initial, reload_rx)
            .await
    });

    let presented = presented_server_certificate(addr, &pki)
        .await
        .expect("first handshake");
    assert_eq!(leaf_serial(&presented), expected_a);

    // A malformed replacement is rejected before it can be signalled.
    // The listener must keep serving A: a bad rotation file is an
    // operator error, never an agent crash.
    std::fs::write(&cert_path, b"not a certificate").expect("write malformed certificate");
    let malformed = TcpListenerConfig::from_files(
        &cert_path,
        &key_path,
        &client_ca_path,
        "chv-controlplane-client",
    )
    .await;
    assert!(
        malformed.is_err(),
        "an unparseable rotated certificate must fail before reload"
    );
    let presented = presented_server_certificate(addr, &pki)
        .await
        .expect("handshake after the rejected reload");
    assert_eq!(
        leaf_serial(&presented),
        expected_a,
        "a rejected reload must not change the served identity"
    );

    // A validated replacement on the same socket is signalled and must
    // be presented on the next handshake, with no process restart.
    std::fs::write(&cert_path, &leaf_b).expect("write rotated certificate");
    std::fs::write(&key_path, &key_b).expect("write rotated key");
    let rotated = TcpListenerConfig::from_files(
        &cert_path,
        &key_path,
        &client_ca_path,
        "chv-controlplane-client",
    )
    .await
    .expect("rotated listener material");
    reload_tx
        .send(rotated)
        .expect("listener reload receiver alive");

    let mut observed = String::new();
    for _ in 0..100 {
        // The previous serve iteration is torn down mid-handshake, so a
        // failed attempt is retried until the reload has taken effect.
        if let Ok(cert) = presented_server_certificate(addr, &pki).await {
            observed = leaf_serial(&cert);
            if observed == expected_b {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        observed, expected_b,
        "the live listener must present the rotated node-server serial without a restart"
    );
    handle.abort();
}

#[tokio::test]
async fn tcp_listener_refuses_a_client_without_a_certificate() {
    let pki = TcpTestPki::new();
    let (addr, handle) = spawn_tcp_agent(&pki, tcp_test_auth(), "chv-controlplane-client").await;

    // Same server CA, but no client identity: rustls must reject the
    // handshake because `client_ca_root` makes client auth mandatory.
    let no_identity = tonic::transport::ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(pki.server_ca.cert_pem.clone()))
        .domain_name("localhost");
    assert_tcp_handshake_refused(addr, no_identity).await;
    handle.abort();
}

#[tokio::test]
async fn tcp_listener_refuses_a_certificate_from_another_ca() {
    let pki = TcpTestPki::new();
    let other_ca = TcpTestCa::new("untrusted-ca");
    let (client_cert, client_key) = other_ca.issue("chv-controlplane-client", false);
    let (addr, handle) = spawn_tcp_agent(&pki, tcp_test_auth(), "chv-controlplane-client").await;

    let tls = pki.client_tls(client_cert, client_key);
    assert_tcp_handshake_refused(addr, tls).await;
    handle.abort();
}

#[tokio::test]
async fn tcp_listener_refuses_a_non_control_plane_cn() {
    let pki = TcpTestPki::new();
    let (client_cert, client_key) = pki.client_ca.issue("chv-node", false);
    let (addr, handle) = spawn_tcp_agent(&pki, tcp_test_auth(), "chv-controlplane-client").await;

    let mut client = connect_tcp_reconcile(addr, pki.client_tls(client_cert, client_key)).await;
    let status = client
        .apply_node_desired_state(with_token(node_desired_state_request(), TEST_AGENT_TOKEN))
        .await
        .expect_err("a node CN must not be accepted as the control plane");
    assert_eq!(status.code(), tonic::Code::Unauthenticated);
    handle.abort();
}

#[tokio::test]
async fn tcp_listener_still_requires_the_agent_bearer_token() {
    let pki = TcpTestPki::new();
    let (client_cert, client_key) = pki.client_ca.issue("chv-controlplane-client", false);
    let (addr, handle) = spawn_tcp_agent(&pki, tcp_test_auth(), "chv-controlplane-client").await;
    let mut client = connect_tcp_reconcile(addr, pki.client_tls(client_cert, client_key)).await;

    let missing = client
        .apply_node_desired_state(node_desired_state_request())
        .await
        .expect_err("missing bearer token must be rejected on TCP too");
    assert_eq!(missing.code(), tonic::Code::Unauthenticated);

    let wrong = client
        .apply_node_desired_state(with_token(
            node_desired_state_request(),
            "wrong-agent-token-0123456789abcdef",
        ))
        .await
        .expect_err("wrong bearer token must be rejected on TCP too");
    assert_eq!(wrong.code(), tonic::Code::Unauthenticated);
    handle.abort();
}

#[tokio::test]
async fn unix_and_tcp_listeners_serve_concurrently() {
    let pki = TcpTestPki::new();
    let (client_cert, client_key) = pki.client_ca.issue("chv-controlplane-client", false);
    let auth = AgentAuth::new(
        TEST_AGENT_TOKEN,
        false,
        vec![nix::unistd::geteuid().as_raw()],
    );
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral TCP port");
    let addr = listener.local_addr().expect("listener addr");
    let tls = pki.listener_config("chv-controlplane-client");

    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("agent.sock");
    let server = test_server().with_agent_auth(auth);
    let tcp_server = server.clone();
    let tcp_handle = tokio::spawn(async move {
        let _ = tcp_server.serve_tcp_listener(listener, tls).await;
    });
    let unix_server = server.clone();
    let unix_socket = socket.clone();
    let unix_handle = tokio::spawn(async move {
        let _ = unix_server.serve_unix(&unix_socket).await;
    });
    for _ in 0..100 {
        if socket.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(socket.exists(), "Unix socket was not bound");

    let mut unix_client = connect_reconcile(&socket).await;
    let mut tcp_client = connect_tcp_reconcile(addr, pki.client_tls(client_cert, client_key)).await;
    let (unix_ack, tcp_ack) = tokio::join!(
        unix_client
            .apply_node_desired_state(with_token(node_desired_state_request(), TEST_AGENT_TOKEN,)),
        tcp_client
            .apply_node_desired_state(with_token(node_desired_state_request(), TEST_AGENT_TOKEN,)),
    );
    assert!(unix_ack.is_ok(), "Unix listener must keep serving");
    assert!(tcp_ack.is_ok(), "TCP listener must serve concurrently");
    tcp_handle.abort();
    unix_handle.abort();
}

#[tokio::test]
async fn tcp_listener_refuses_plaintext_clients() {
    let pki = TcpTestPki::new();
    let (addr, handle) = spawn_tcp_agent(&pki, tcp_test_auth(), "chv-controlplane-client").await;

    let endpoint =
        tonic::transport::Endpoint::try_from(format!("http://127.0.0.1:{}", addr.port()))
            .expect("plaintext endpoint");
    let refused = match endpoint.connect().await {
        Err(_) => true,
        Ok(channel) => {
            let mut client = proto::reconcile_service_client::ReconcileServiceClient::new(channel);
            tokio::time::timeout(
                Duration::from_secs(5),
                client.apply_node_desired_state(with_token(
                    node_desired_state_request(),
                    TEST_AGENT_TOKEN,
                )),
            )
            .await
            .map(|result| result.is_err())
            .unwrap_or(true)
        }
    };
    assert!(
        refused,
        "a plaintext client must never complete an RPC against the mTLS port"
    );
    handle.abort();
}

#[tokio::test]
async fn tcp_listener_refuses_empty_or_unparseable_tls_material() {
    let pki = TcpTestPki::new();
    assert!(
        TcpListenerConfig::from_pem(
            pki.server_cert.clone(),
            pki.server_key.clone(),
            Vec::new(),
            "chv-controlplane-client",
        )
        .is_err(),
        "an empty client CA must be refused"
    );
    assert!(
        TcpListenerConfig::from_pem(
            Vec::new(),
            pki.server_key.clone(),
            pki.client_ca.cert_pem.clone(),
            "chv-controlplane-client",
        )
        .is_err(),
        "an empty certificate must be refused"
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let bad_cert = TcpListenerConfig::from_pem(
        b"not a certificate".to_vec(),
        pki.server_key.clone(),
        pki.client_ca.cert_pem.clone(),
        "chv-controlplane-client",
    )
    .expect("non-empty config");
    assert!(
        test_server()
            .serve_tcp_listener(listener, bad_cert)
            .await
            .is_err(),
        "an unparseable server certificate must refuse to serve"
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let bad_key = TcpListenerConfig::from_pem(
        pki.server_cert.clone(),
        b"not a key".to_vec(),
        pki.client_ca.cert_pem.clone(),
        "chv-controlplane-client",
    )
    .expect("non-empty config");
    assert!(
        test_server()
            .serve_tcp_listener(listener, bad_key)
            .await
            .is_err(),
        "an unparseable server key must refuse to serve"
    );
}

#[tokio::test]
async fn unix_only_serve_refuses_when_multi_host_requires_tcp() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("agent.sock");
    let err = test_server()
        .with_require_tcp(true)
        .serve(&socket)
        .await
        .expect_err("multi-host without a TCP listener must refuse to start");
    assert!(matches!(err, ChvError::TopologyMismatch { .. }));
    assert!(
        !socket.exists(),
        "the refused Unix listener must not bind a socket"
    );
}

#[tokio::test]
async fn tcp_listener_refuses_an_already_bound_port() {
    let pki = TcpTestPki::new();
    let occupied = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = occupied.local_addr().expect("listener addr");
    let err = test_server()
        .serve_tcp(addr, pki.listener_config("chv-controlplane-client"))
        .await
        .expect_err("binding an in-use port must fail, never fall back to Unix-only");
    assert!(
        matches!(err, ChvError::Io { .. }),
        "unexpected error: {err}"
    );
}

/// E09 (contract §4 rule 3, spec §5.6 item 1): a migration destination's
/// attach acquires only the prepared ticket and opens stord standby with
/// no `VolumeLeaseGrant` — presenting E+1 as write authority would fence
/// the still-live source.
#[tokio::test]
async fn attach_with_handoff_prepare_opens_standby_without_a_grant() {
    let authority = MockLeaseAuthority::granting(8);
    let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;
    let spec_json = br#"{"backend_class":"nfs","lease_purpose":"handoff_prepare","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#;

    let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
        &server,
        Request::new(proto::AttachVolumeRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            volume: Some(proto::VolumeMutationSpec {
                volume_id: "vol-standby".to_string(),
                vm_id: "vm-standby".to_string(),
                volume_spec_json: spec_json.to_vec(),
            }),

            attachment_id: String::new(),
            online: false,
        }),
    )
    .await;
    assert!(
        resp.is_ok(),
        "standby attach must succeed: {:?}",
        resp.err()
    );

    assert_eq!(
        opens.open_standby.lock().unwrap().as_slice(),
        [true],
        "stord must be told this open is standby"
    );
    assert_eq!(
        opens.open_leases.lock().unwrap().as_slice(),
        [None],
        "a standby open must not carry a write grant"
    );
    assert_eq!(
        authority.requests.lock().unwrap().as_slice(),
        [(
            "vol-standby".to_string(),
            proto::VolumeLeasePurpose::HandoffPrepare as i32,
        )],
        "the destination must acquire the handoff_prepare ticket, not a write lease"
    );
    let hint = server
        .cache
        .lock()
        .await
        .volume_leases
        .get("vol-standby")
        .cloned()
        .expect("the ticket is cached for a later release/promotion");
    assert!(hint.is_prepared());
    assert_eq!(hint.epoch, 8, "the hint names the ticket epoch E+1");
    let manager = server.volume_leases.as_ref().expect("lease manager");
    assert_eq!(
        manager.current_open_epoch("vol-standby"),
        None,
        "a prepared hint must never become write authority"
    );
    assert_eq!(manager.prepared_open_count("vol-standby"), 1);
}

/// E09: the create path takes the same prepared route for a disk whose
/// spec carries `lease_purpose = "handoff_prepare"`.
#[tokio::test]
async fn create_with_a_handoff_prepare_disk_opens_standby() {
    let authority = MockLeaseAuthority::granting(8);
    let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;
    let spec_json = r#"{"name":"vm-standby","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-standby","backend_class":"nfs","lease_purpose":"handoff_prepare","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}],"nics":[]}"#;

    let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
        &server,
        Request::new(proto::CreateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: "vm-standby".to_string(),
                vm_spec_json: spec_json.as_bytes().to_vec(),
            }),
        }),
    )
    .await;
    assert!(
        resp.is_ok(),
        "standby create must succeed: {:?}",
        resp.err()
    );

    assert_eq!(opens.open_standby.lock().unwrap().as_slice(), [true]);
    assert_eq!(opens.open_leases.lock().unwrap().as_slice(), [None]);
    assert_eq!(
        authority.requests.lock().unwrap().as_slice(),
        [(
            "vol-standby".to_string(),
            proto::VolumeLeasePurpose::HandoffPrepare as i32,
        )]
    );
    let hint = server
        .cache
        .lock()
        .await
        .volume_leases
        .get("vol-standby")
        .cloned()
        .expect("the prepared hint is recorded");
    assert!(hint.is_prepared());
    let manager = server.volume_leases.as_ref().expect("lease manager");
    assert_eq!(
        manager.current_open_epoch("vol-standby"),
        None,
        "record_grant must not pretend a write grant exists for a prepared disk"
    );
}

/// E09 (contract §4 rule 8): a VM attached to a volume whose only cached
/// authority is a prepared ticket is a standby destination. An explicit
/// start must be refused with the stable fence marker before any runtime
/// or CP call.
#[tokio::test]
async fn start_is_refused_while_a_prepared_hint_exists() {
    let dir = tempfile::tempdir().unwrap();
    let authority = MockLeaseAuthority::granting(8);
    // If the prepared short-circuit failed to run, `get` would consume
    // this row and the refusal would name the CP's answer instead.
    *authority.get_result.lock().unwrap() = Some(Some(current_test_lease("vol-1", "node-1", 8)));
    let (server, cache, adapter, cache_path) =
        fenced_start_server(dir.path(), authority.clone(), |cache| {
            insert_start_hint(cache, "vol-1", 8);
            cache
                .volume_leases
                .get_mut("vol-1")
                .expect("seed hint")
                .purpose = crate::cache::LEASE_HINT_PURPOSE_HANDOFF_PREPARE.to_string();
        })
        .await;

    assert_start_refused_and_fence_survived(
        &server,
        &cache,
        &cache_path,
        "prepared handoff ticket",
    )
    .await;
    assert_eq!(
        adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-1")
            .map(String::as_str),
        Some("Stopped"),
        "the runtime start must never be called"
    );
    assert!(
        authority.get_result.lock().unwrap().is_some(),
        "the prepared refusal must not fall through to a CP check"
    );
}

/// Issue #1395: a source VM whose lease hint was retired as handed off has
/// no fence (it never went through lease-loss enforcement) and its
/// compatibility projection was forgotten on migration success. The explicit
/// source reminder must still make the hint visible to the explicit lifecycle
/// gates, and the CP must never be consulted.
async fn handed_off_unfenced_forgotten_start_server(
    dir: &std::path::Path,
) -> (
    AgentServer,
    Arc<tokio::sync::Mutex<NodeCache>>,
    Arc<MockCloudHypervisorAdapter>,
    Arc<MockLeaseAuthority>,
) {
    let authority = MockLeaseAuthority::granting(7);
    *authority.get_result.lock().unwrap() = Some(Some(current_test_lease("vol-1", "node-1", 7)));
    let (server, cache, adapter, _cache_path) =
        fenced_start_server(dir, authority.clone(), |cache| {
            insert_start_hint(cache, "vol-1", 7);
            cache
                .volume_leases
                .get_mut("vol-1")
                .expect("seed hint")
                .handed_off = true;
            assert!(cache.clear_lease_fence("vm-1"));
            cache.forget_vm_projection("vm-1");
        })
        .await;
    assert!(
        cache.lock().await.vm_attachment_state("vm-1").is_none(),
        "the source projection is forgotten"
    );
    assert_eq!(
        cache.lock().await.vm_associated_volumes("vm-1"),
        vec!["vol-1".to_string()],
        "the explicit source reminder survives projection forgetting"
    );
    (server, cache, adapter, authority)
}

fn assert_handed_off_refusal(error: tonic::Status) {
    assert_eq!(error.code(), tonic::Code::FailedPrecondition);
    assert!(
        error.message().contains("NFS_LEASE_FENCED"),
        "the refusal must carry the contract marker: {error}"
    );
    assert!(
        error.message().contains("handed off"),
        "the refusal must name the handoff: {error}"
    );
}

#[tokio::test]
async fn start_refuses_handed_off_hint_without_fence_after_projection_forget() {
    let dir = tempfile::tempdir().unwrap();
    let (server, cache, adapter, authority) =
        handed_off_unfenced_forgotten_start_server(dir.path()).await;
    let req = proto::StartVmRequest {
        meta: Some(test_meta("2")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
    };
    let error =
        proto::lifecycle_service_server::LifecycleService::start_vm(&server, Request::new(req))
            .await
            .expect_err("a handed-off source VM must not start");
    assert_handed_off_refusal(error);
    assert_eq!(
        adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-1")
            .map(String::as_str),
        Some("Stopped"),
        "the runtime start must never be called"
    );
    assert!(
        authority.get_result.lock().unwrap().is_some(),
        "the handed-off refusal must not consult the CP"
    );
    assert!(cache.lock().await.lease_fence("vm-1").is_none());
}

#[tokio::test]
async fn reboot_refuses_handed_off_hint_without_fence_after_projection_forget() {
    let dir = tempfile::tempdir().unwrap();
    let (server, cache, adapter, authority) =
        handed_off_unfenced_forgotten_start_server(dir.path()).await;
    let req = proto::RebootVmRequest {
        meta: Some(test_meta("2")),
        node_id: "node-1".to_string(),
        vm_id: "vm-1".to_string(),
        force: false,
    };
    let error =
        proto::lifecycle_service_server::LifecycleService::reboot_vm(&server, Request::new(req))
            .await
            .expect_err("a handed-off source VM must not reboot");
    assert_handed_off_refusal(error);
    assert_eq!(
        adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-1")
            .map(String::as_str),
        Some("Stopped"),
        "the runtime reboot must never be called"
    );
    assert!(
        authority.get_result.lock().unwrap().is_some(),
        "the handed-off refusal must not consult the CP"
    );
    assert!(cache.lock().await.lease_fence("vm-1").is_none());
}

#[tokio::test]
async fn resume_refuses_handed_off_hint_without_fence_after_projection_forget() {
    let dir = tempfile::tempdir().unwrap();
    let (server, cache, adapter, authority) =
        handed_off_unfenced_forgotten_start_server(dir.path()).await;
    set_vm_paused(&adapter);
    let error = proto::lifecycle_service_server::LifecycleService::resume_vm(
        &server,
        Request::new(resume_request()),
    )
    .await
    .expect_err("a handed-off source VM must not resume");
    assert_handed_off_refusal(error);
    assert_eq!(
        adapter
            .vm_states
            .lock()
            .unwrap()
            .get("vm-1")
            .map(String::as_str),
        Some("Paused"),
        "the runtime resume must never be called"
    );
    assert!(
        authority.get_result.lock().unwrap().is_some(),
        "the handed-off refusal must not consult the CP"
    );
    assert!(cache.lock().await.lease_fence("vm-1").is_none());
}

/// E09 (spec §5.5/§5.6): shared-storage mode moves memory only. The
/// destination already holds standby opens, so the source dispatch must
/// carry no disk volumes, authorizations, destination stord endpoint, or
/// pause-first. Local pre-copy keeps every field exactly as before.
#[test]
fn shared_storage_mode_source_dispatches_zero_disk_volumes() {
    let volumes = vec![crate::migration::MigrationVolume {
        volume_id: "vol-1".to_string(),
        attachment_handle: "handle-1".to_string(),
    }];
    let authorizations = vec![proto::MigrationVolumeAuthorization {
        volume_id: "vol-1".to_string(),
        token: "token-1".to_string(),
    }];
    let shared = proto::MigrationConfig {
        mode: proto::MigrationMode::SharedStorageMemory as i32,
        pause_first: true,
        volume_authorizations: authorizations.clone(),
        ..Default::default()
    };
    let built = build_source_disk_config(
        Some(&shared),
        volumes.clone(),
        "10.0.0.2",
        std::path::PathBuf::from("/run/chv/stord/api.sock"),
        true,
        chv_common::migration_tuning::MigrationSendOptions::default(),
    );
    assert!(
        built.volumes.is_empty(),
        "shared-storage mode must not dispatch a disk migration"
    );
    assert!(built.volume_authorizations.is_empty());
    assert!(built.dest_stord_endpoint.is_empty());
    assert!(!built.pause_first);
    assert!(built.allow_insecure_unauthenticated);
    assert_eq!(
        built.stord_socket,
        std::path::PathBuf::from("/run/chv/stord/api.sock")
    );

    let local = proto::MigrationConfig {
        mode: proto::MigrationMode::LocalPrecopy as i32,
        pause_first: true,
        volume_authorizations: authorizations,
        ..Default::default()
    };
    let built = build_source_disk_config(
        Some(&local),
        volumes,
        "10.0.0.2",
        std::path::PathBuf::from("/run/chv/stord/api.sock"),
        false,
        chv_common::migration_tuning::MigrationSendOptions::default(),
    );
    assert_eq!(built.volumes.len(), 1);
    assert_eq!(built.volume_authorizations.len(), 1);
    assert_eq!(built.dest_stord_endpoint, "https://10.0.0.2:50052");
    assert!(built.pause_first);
}
// ---------------------------------------------------------------------
// P7-4: Core-managed live-migration handler parity
// ---------------------------------------------------------------------

fn core_migrate_request(
    operation_id: &str,
    migration_id: &str,
    vm_id: &str,
    source_node_id: &str,
    destination_node_id: &str,
    role: proto::MigrationRole,
    expected_vm_version: u64,
) -> proto::MigrateVmRequest {
    proto::MigrateVmRequest {
        meta: Some(lifecycle_meta(operation_id, "3")),
        node_id: "node-1".to_string(),
        vm_id: vm_id.to_string(),
        source_node_id: source_node_id.to_string(),
        destination_node_id: destination_node_id.to_string(),
        config: Some(proto::MigrationConfig {
            mode: proto::MigrationMode::SharedStorageMemory as i32,
            receiver_url: if role == proto::MigrationRole::Source {
                "tcp://10.0.0.2:49152".to_string()
            } else {
                String::new()
            },
            stream_security: chv_common::migration_tls::MIGRATION_STREAM_SECURITY_TLS_REQUIRED,
            migration_tls_ca_sha256: "a".repeat(64),
            ..Default::default()
        }),
        migration_id: migration_id.to_string(),
        expected_placement_generation: 3,
        handoff_epoch: 4,
        expected_vm_version,
        role: role as i32,
        destination_vm_definition_json: Vec::new(),
    }
}

fn core_cancel_request(
    operation_id: &str,
    original_operation_id: &str,
    migration_id: &str,
    vm_id: &str,
    target_role: proto::MigrationRole,
    expected_vm_version: u64,
) -> proto::CancelMigrationRequest {
    proto::CancelMigrationRequest {
        meta: Some(lifecycle_meta(operation_id, "3")),
        node_id: "node-1".to_string(),
        operation_id: original_operation_id.to_string(),
        migration_id: migration_id.to_string(),
        vm_id: vm_id.to_string(),
        target_role: target_role as i32,
        expected_placement_generation: 3,
        handoff_epoch: 4,
        expected_vm_version,
    }
}

fn install_core_destination_binder(
    server: &mut AgentServer,
) -> (
    Arc<std::sync::atomic::AtomicUsize>,
    Arc<std::sync::Mutex<Option<u16>>>,
) {
    server.migration_advertise_addr = Some(std::net::Ipv4Addr::new(192, 0, 2, 10));
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let port = Arc::new(std::sync::Mutex::new(None));
    let calls_for_binder = calls.clone();
    let port_for_binder = port.clone();
    server.migration_receiver_test_binder = Some(Arc::new(move |_addr| {
        calls_for_binder.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        for candidate in 49152u16..=49200 {
            if let Ok(listener) =
                std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, candidate))
            {
                *port_for_binder.lock().unwrap() = Some(candidate);
                return Ok((candidate, listener));
            }
        }
        Err("no free migration receiver port in the approved range".to_string())
    }));
    (calls, port)
}

async fn wait_for_core_migration_record(
    authority: &cellhv_core_operations::AuthorityHandle,
    migration_id: &str,
    role: cellhv_core_types::MigrationRole,
) -> cellhv_core_operations::MigrationRecord {
    let deadline = Instant::now() + Duration::from_secs(2);
    let migration_id = cellhv_core_types::MigrationId::new(migration_id).unwrap();
    loop {
        if let Some(record) = authority
            .migration_record(migration_id.clone(), role)
            .await
            .unwrap()
        {
            return record;
        }
        assert!(
            Instant::now() < deadline,
            "migration record {migration_id} ({role:?}) was not journaled in time"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_for_core_migration_cancellation(
    authority: &cellhv_core_operations::AuthorityHandle,
    cancel_operation_id: &str,
) -> cellhv_core_operations::MigrationCancellation {
    let deadline = Instant::now() + Duration::from_secs(2);
    let cancel_operation_id = cellhv_core_types::OperationId::new(cancel_operation_id).unwrap();
    loop {
        if let Some(cancellation) = authority
            .migration_cancellation(cancel_operation_id.clone())
            .await
            .unwrap()
        {
            return cancellation;
        }
        assert!(
            Instant::now() < deadline,
            "migration cancellation marker {cancel_operation_id} was not journaled in time"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn spawn_core_destination_migrate(
    server: &Arc<AgentServer>,
    request: proto::MigrateVmRequest,
) -> tokio::task::JoinHandle<Result<Response<proto::AckResponse>, Status>> {
    let server = Arc::clone(server);
    tokio::spawn(async move {
        proto::lifecycle_service_server::LifecycleService::migrate_vm(
            &*server,
            Request::new(request),
        )
        .await
    })
}

fn spawn_core_cancel_migration(
    server: &Arc<AgentServer>,
    request: proto::CancelMigrationRequest,
) -> tokio::task::JoinHandle<Result<Response<proto::CancelMigrationResponse>, Status>> {
    let server = Arc::clone(server);
    tokio::spawn(async move {
        proto::migration_control_service_server::MigrationControlService::cancel_migration(
            &*server,
            Request::new(request),
        )
        .await
    })
}

#[tokio::test]
async fn core_managed_migrate_vm_routes_source_and_destination_to_core() {
    // Source role: journaled as the deterministic source role operation.
    let (server, authority, _dir, join) = shim_server().await;
    let vm_version = ensure_status_vm(&authority, "vm-core-src", true)
        .await
        .get();
    let request = core_migrate_request(
        "op-core-src",
        "mig-core-src",
        "vm-core-src",
        "node-1",
        "node-2",
        proto::MigrationRole::Source,
        vm_version,
    );
    let ack = proto::lifecycle_service_server::LifecycleService::migrate_vm(
        &server,
        Request::new(request.clone()),
    )
    .await
    .expect("source migration must be routed to Core")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(ack.status, chv_common::ACK_STATUS_IN_PROGRESS);
    assert_eq!(ack.error_code, "");
    assert_eq!(ack.receiver_url, "");
    let record = authority
        .migration_record(
            cellhv_core_types::MigrationId::new("mig-core-src").unwrap(),
            cellhv_core_types::MigrationRole::Source,
        )
        .await
        .unwrap()
        .expect("source migration record");
    assert_eq!(
        record.operation_id.as_str(),
        "migration:mig-core-src:source"
    );
    assert_eq!(record.receiver_url, "tcp://10.0.0.2:49152");
    assert_eq!(record.vm_id.as_str(), "vm-core-src");
    assert!(server.migration_tasks.is_empty());
    // Exact replay returns the same journaled operation without duplicating
    // the durable migration record.
    let replay = proto::lifecycle_service_server::LifecycleService::migrate_vm(
        &server,
        Request::new(request),
    )
    .await
    .expect("exact source replay")
    .into_inner()
    .result
    .expect("replay ack");
    assert_eq!(replay.status, chv_common::ACK_STATUS_IN_PROGRESS);
    assert_eq!(authority.migration_records().await.unwrap().len(), 1);
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();

    // Destination role: allocates on the advertised address, releases the
    // probe listener, journals the durable URL, and returns it only after
    // the durable receiver-ready marker exists.
    let (mut server, authority, _dir, join) = shim_server().await;
    let vm_version = ensure_status_vm(&authority, "vm-core-dst", false)
        .await
        .get();
    let (binder_calls, binder_port) = install_core_destination_binder(&mut server);
    server.core_migration_ready_ack_timeout = Duration::from_secs(2);
    let server = Arc::new(server);
    let request = core_migrate_request(
        "op-core-dst",
        "mig-core-dst",
        "vm-core-dst",
        "node-2",
        "node-1",
        proto::MigrationRole::Destination,
        vm_version,
    );
    let task = spawn_core_destination_migrate(&server, request);
    let record = wait_for_core_migration_record(
        &authority,
        "mig-core-dst",
        cellhv_core_types::MigrationRole::Destination,
    )
    .await;
    assert!(
        !task.is_finished(),
        "destination must not ACK before durable receiver readiness"
    );
    let target_op = record.operation_id.clone();
    let token = claim_status_row(&authority, &target_op, "attempt-core-dst").await;
    authority
        .record_migration_receiver_ready(
            cellhv_core_types::MigrationId::new("mig-core-dst").unwrap(),
            target_op.clone(),
            Some(token),
        )
        .await
        .unwrap();
    let ack = task
        .await
        .unwrap()
        .expect("destination migration must be routed to Core")
        .into_inner()
        .result
        .expect("ack result");
    assert_eq!(ack.status, chv_common::ACK_STATUS_IN_PROGRESS);
    let bound_port = binder_port.lock().unwrap().expect("binder recorded a port");
    assert_eq!(ack.receiver_url, format!("tcp://192.0.2.10:{bound_port}"));
    assert_eq!(binder_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    // The destination probe reservation must be released before Core
    // submission so the spawned receiver can bind the exact port.
    std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, bound_port))
        .expect("probe listener must be dropped before the handler returns");
    let record = authority
        .migration_record(
            cellhv_core_types::MigrationId::new("mig-core-dst").unwrap(),
            cellhv_core_types::MigrationRole::Destination,
        )
        .await
        .unwrap()
        .expect("destination migration record");
    assert_eq!(
        record.operation_id.as_str(),
        "migration:mig-core-dst:destination"
    );
    assert!(record.receiver_ready_at.is_some());
    assert_eq!(record.receiver_url, ack.receiver_url);
    assert!(server.migration_tasks.is_empty());
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn core_managed_migrate_vm_destination_replay_reuses_durable_receiver_url() {
    let (mut server, authority, _dir, join) = shim_server().await;
    let vm_version = ensure_status_vm(&authority, "vm-core-replay", false)
        .await
        .get();
    let (binder_calls, _) = install_core_destination_binder(&mut server);
    server.core_migration_ready_ack_timeout = Duration::from_secs(2);
    let server = Arc::new(server);
    let request = core_migrate_request(
        "op-core-replay",
        "mig-core-replay",
        "vm-core-replay",
        "node-2",
        "node-1",
        proto::MigrationRole::Destination,
        vm_version,
    );
    let task = spawn_core_destination_migrate(&server, request.clone());
    let record = wait_for_core_migration_record(
        &authority,
        "mig-core-replay",
        cellhv_core_types::MigrationRole::Destination,
    )
    .await;
    let target_op = record.operation_id.clone();
    let token = claim_status_row(&authority, &target_op, "attempt-core-replay").await;
    authority
        .record_migration_receiver_ready(
            cellhv_core_types::MigrationId::new("mig-core-replay").unwrap(),
            target_op,
            Some(token),
        )
        .await
        .unwrap();
    let first = task
        .await
        .unwrap()
        .expect("fresh destination migration")
        .into_inner()
        .result
        .expect("ack result");
    assert_eq!(binder_calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    // Exact replay must reuse the durable receiver URL without binding a
    // second listener, and sees the durable ready marker immediately.
    let replay = proto::lifecycle_service_server::LifecycleService::migrate_vm(
        &*server,
        Request::new(request.clone()),
    )
    .await
    .expect("exact destination replay")
    .into_inner()
    .result
    .expect("replay ack");
    assert_eq!(replay.receiver_url, first.receiver_url);
    assert_eq!(replay.status, chv_common::ACK_STATUS_IN_PROGRESS);
    assert_eq!(binder_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(authority.migration_records().await.unwrap().len(), 1);

    // A changed payload under the same operation/idempotency identity is a
    // conflict, never a silent overwrite of the durable receiver endpoint.
    let mut changed = request;
    changed.expected_placement_generation = 4;
    let err = proto::lifecycle_service_server::LifecycleService::migrate_vm(
        &*server,
        Request::new(changed),
    )
    .await
    .expect_err("changed payload under the same key must conflict");
    assert_eq!(err.code(), tonic::Code::AlreadyExists);
    let record = authority
        .migration_record(
            cellhv_core_types::MigrationId::new("mig-core-replay").unwrap(),
            cellhv_core_types::MigrationRole::Destination,
        )
        .await
        .unwrap()
        .expect("record survives conflict");
    assert_eq!(record.receiver_url, first.receiver_url);
    assert_eq!(record.placement_generation.get(), 3);
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn core_managed_migrate_vm_destination_refuses_caller_receiver_url_and_unadvertised_bind() {
    let (mut server, authority, _dir, join) = shim_server().await;
    let vm_version = ensure_status_vm(&authority, "vm-core-dst-refuse", false)
        .await
        .get();
    let (binder_calls, _) = install_core_destination_binder(&mut server);

    let mut caller_url = core_migrate_request(
        "op-core-dst-caller",
        "mig-core-dst-caller",
        "vm-core-dst-refuse",
        "node-2",
        "node-1",
        proto::MigrationRole::Destination,
        vm_version,
    );
    caller_url.config.as_mut().unwrap().receiver_url = "tcp://10.0.0.9:49152".to_string();
    let err = proto::lifecycle_service_server::LifecycleService::migrate_vm(
        &server,
        Request::new(caller_url),
    )
    .await
    .expect_err("destination must refuse a caller-supplied receiver URL");
    assert_eq!(err.code(), tonic::Code::InvalidArgument);
    assert_eq!(binder_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(authority.migration_records().await.unwrap().is_empty());

    server.migration_advertise_addr = None;
    let request = core_migrate_request(
        "op-core-dst-unadvertised",
        "mig-core-dst-unadvertised",
        "vm-core-dst-refuse",
        "node-2",
        "node-1",
        proto::MigrationRole::Destination,
        vm_version,
    );
    let err = proto::lifecycle_service_server::LifecycleService::migrate_vm(
        &server,
        Request::new(request),
    )
    .await
    .expect_err("destination must refuse without an advertised address");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert!(err.message().contains("MIGRATION_NETWORK_UNISOLATED"));
    assert_eq!(
        err.metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .and_then(|value| value.to_str().ok()),
        Some("MIGRATION_NETWORK_UNISOLATED")
    );
    assert_eq!(binder_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(authority.migration_records().await.unwrap().is_empty());
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn core_managed_migrate_vm_without_authority_fails_closed() {
    let server = test_server();
    let request = core_migrate_request(
        "op-core-no-authority",
        "mig-core-no-authority",
        "vm-core-no-authority",
        "node-1",
        "node-2",
        proto::MigrationRole::Source,
        2,
    );
    let err = proto::lifecycle_service_server::LifecycleService::migrate_vm(
        &server,
        Request::new(request),
    )
    .await
    .expect_err("Core-managed migrate without an authority must fail closed");
    assert_eq!(err.code(), tonic::Code::Unimplemented);
    assert!(err.message().contains("FEATURE_UNAVAILABLE"));
    assert_eq!(
        err.metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .and_then(|value| value.to_str().ok()),
        Some("FEATURE_UNAVAILABLE")
    );
    assert!(server.migration_tasks.is_empty());
}

#[tokio::test]
async fn legacy_mode_with_attached_authority_refuses_migration_authority_mismatch() {
    let server = test_server()
        .with_authority_mode(AgentAuthorityMode::Legacy)
        .with_core_authority(cellhv_core_operations::AuthorityHandle::disconnected());
    let migrate = core_migrate_request(
        "op-core-mismatch",
        "mig-core-mismatch",
        "vm-core-mismatch",
        "node-1",
        "node-2",
        proto::MigrationRole::Source,
        2,
    );
    let err = proto::lifecycle_service_server::LifecycleService::migrate_vm(
        &server,
        Request::new(migrate),
    )
    .await
    .expect_err("Legacy mode behind an attached Core authority must fail closed");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert_eq!(
        err.metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .and_then(|value| value.to_str().ok()),
        Some("MIGRATION_PRECONDITION_FAILED")
    );
    let cancel = core_cancel_request(
        "op-core-mismatch-cancel",
        "op-core-mismatch",
        "mig-core-mismatch",
        "vm-core-mismatch",
        proto::MigrationRole::Source,
        2,
    );
    let err = proto::migration_control_service_server::MigrationControlService::cancel_migration(
        &server,
        Request::new(cancel),
    )
    .await
    .expect_err("Legacy cancel behind an attached Core authority must fail closed");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert_eq!(
        err.metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .and_then(|value| value.to_str().ok()),
        Some("MIGRATION_PRECONDITION_FAILED")
    );
    assert!(server.migration_tasks.is_empty());
}

#[tokio::test]
async fn core_managed_migrate_vm_rejects_unsupported_modes_before_journaling() {
    let (server, authority, _dir, join) = shim_server().await;
    let base = || {
        core_migrate_request(
            "op-core-mode",
            "mig-core-mode",
            "vm-core-mode",
            "node-1",
            "node-2",
            proto::MigrationRole::Source,
            2,
        )
    };

    let mut absent = base();
    absent.config = None;
    let mut unspecified = base();
    unspecified.config.as_mut().unwrap().mode = proto::MigrationMode::Unspecified as i32;
    let mut local_precopy = base();
    local_precopy.config.as_mut().unwrap().mode = proto::MigrationMode::LocalPrecopy as i32;
    let mut unknown = base();
    unknown.config.as_mut().unwrap().mode = 99;
    for (label, request) in [
        ("absent config", absent),
        ("unspecified mode", unspecified),
        ("local_precopy", local_precopy),
        ("unknown mode", unknown),
    ] {
        let err = proto::lifecycle_service_server::LifecycleService::migrate_vm(
            &server,
            Request::new(request),
        )
        .await
        .expect_err(label);
        assert_eq!(
            err.code(),
            tonic::Code::InvalidArgument,
            "{label}: {}",
            err.message()
        );
    }

    let mut pause_first = base();
    pause_first.config.as_mut().unwrap().pause_first = true;
    let err = proto::lifecycle_service_server::LifecycleService::migrate_vm(
        &server,
        Request::new(pause_first),
    )
    .await
    .expect_err("pause_first shared migration is unsupported");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert!(err.message().contains("MIGRATION_PAUSE_FIRST_UNSUPPORTED"));
    assert_eq!(
        err.metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .and_then(|value| value.to_str().ok()),
        Some("MIGRATION_PAUSE_FIRST_UNSUPPORTED")
    );

    let mut volume_auths = base();
    volume_auths
        .config
        .as_mut()
        .unwrap()
        .volume_authorizations
        .push(proto::MigrationVolumeAuthorization {
            volume_id: "vol-1".to_string(),
            token: "token".to_string(),
        });
    let err = proto::lifecycle_service_server::LifecycleService::migrate_vm(
        &server,
        Request::new(volume_auths),
    )
    .await
    .expect_err("shared storage mode must not carry per-volume auths");
    assert_eq!(err.code(), tonic::Code::InvalidArgument);

    let mut missing_receiver = base();
    missing_receiver
        .config
        .as_mut()
        .unwrap()
        .receiver_url
        .clear();
    let err = proto::lifecycle_service_server::LifecycleService::migrate_vm(
        &server,
        Request::new(missing_receiver),
    )
    .await
    .expect_err("source must carry the validated receiver URL");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert_eq!(
        err.metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .and_then(|value| value.to_str().ok()),
        Some("MIGRATION_NETWORK_UNISOLATED")
    );

    assert!(authority.migration_records().await.unwrap().is_empty());
    assert!(authority.operations().await.unwrap().is_empty());
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn core_managed_migrate_vm_preflight_refusals_carry_contract_codes() {
    // Source on a non-running VM: MIGRATION_VM_UNHEALTHY.
    let (server, authority, _dir, join) = shim_server().await;
    let vm_version = ensure_status_vm(&authority, "vm-preflight-stopped", false)
        .await
        .get();
    let request = core_migrate_request(
        "op-core-unhealthy",
        "mig-core-unhealthy",
        "vm-preflight-stopped",
        "node-1",
        "node-2",
        proto::MigrationRole::Source,
        vm_version,
    );
    let err = proto::lifecycle_service_server::LifecycleService::migrate_vm(
        &server,
        Request::new(request),
    )
    .await
    .expect_err("source migration requires a running VM");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert_eq!(
        err.metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .and_then(|value| value.to_str().ok()),
        Some("MIGRATION_VM_UNHEALTHY")
    );
    assert!(authority.migration_records().await.unwrap().is_empty());
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();

    // Destination onto an already-live VM: MIGRATION_DEST_CONFLICT.
    let (mut server, authority, _dir, join) = shim_server().await;
    let vm_version = ensure_status_vm(&authority, "vm-preflight-running", true)
        .await
        .get();
    let _ = install_core_destination_binder(&mut server);
    let request = core_migrate_request(
        "op-core-conflict",
        "mig-core-conflict",
        "vm-preflight-running",
        "node-2",
        "node-1",
        proto::MigrationRole::Destination,
        vm_version,
    );
    let err = proto::lifecycle_service_server::LifecycleService::migrate_vm(
        &server,
        Request::new(request),
    )
    .await
    .expect_err("destination migration requires a non-live VM");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert_eq!(
        err.metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .and_then(|value| value.to_str().ok()),
        Some("MIGRATION_DEST_CONFLICT")
    );
    assert!(authority.migration_records().await.unwrap().is_empty());
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn core_managed_cancel_migration_journals_control_without_legacy_registry() {
    let (server, authority, _dir, join) = shim_server().await;
    let vm_version = ensure_status_vm(&authority, "vm-core-cancel", false)
        .await
        .get();

    // A legacy task with the same original operation id must not be
    // signalled by a Core-routed cancel.
    let legacy_token = CancellationToken::new();
    let legacy_task = tokio::spawn(std::future::pending::<()>());
    server.migration_tasks.insert(
        "op-original-cancel".to_string(),
        legacy_task.abort_handle(),
        legacy_token.clone(),
    );

    let mut request = core_cancel_request(
        "op-cancel-control",
        "op-original-cancel",
        "mig-core-cancel",
        "vm-core-cancel",
        proto::MigrationRole::Source,
        vm_version,
    );
    request.meta.as_mut().unwrap().desired_state_version = "9000".to_string();
    request.expected_placement_generation = 7;
    let response =
        proto::migration_control_service_server::MigrationControlService::cancel_migration(
            &server,
            Request::new(request.clone()),
        )
        .await
        .expect("Core-routed cancel must be journaled")
        .into_inner();
    assert!(
        !response.cancelled,
        "no tracked target task may report cancelled=true"
    );
    assert_eq!(response.outcome, "not_tracked");
    assert!(!legacy_token.is_cancelled());
    assert!(server.migration_tasks.contains("op-original-cancel"));

    let cancel_id =
        cellhv_core_types::OperationId::new("migration:mig-core-cancel:cancel:source").unwrap();
    let marker = authority
        .migration_cancellation(cancel_id.clone())
        .await
        .unwrap()
        .expect("durable cancellation marker");
    assert_eq!(marker.migration_id.as_str(), "mig-core-cancel");
    assert_eq!(marker.vm_id.as_str(), "vm-core-cancel");
    assert_eq!(marker.target_role, cellhv_core_types::MigrationRole::Source);
    assert_eq!(
        marker.target_operation_id.as_str(),
        "migration:mig-core-cancel:source"
    );
    let entry = authority.operation(cancel_id).await.unwrap();
    assert_eq!(
        entry.operation.kind,
        cellhv_core_types::OperationKind::CancelMigration
    );
    assert_eq!(
        entry
            .request_metadata
            .as_ref()
            .and_then(|metadata| metadata.legacy_generation),
        Some(9000),
        "agent cancel operation must journal the global migration generation"
    );

    // Exact replay is idempotent and still never touches the legacy task.
    let replay =
        proto::migration_control_service_server::MigrationControlService::cancel_migration(
            &server,
            Request::new(request),
        )
        .await
        .expect("cancel replay")
        .into_inner();
    assert!(!replay.cancelled);
    assert_eq!(replay.outcome, "not_tracked");
    assert!(!legacy_token.is_cancelled());

    legacy_task.abort();
    let _ = legacy_task.await;
    server.migration_tasks.remove("op-original-cancel");
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn core_destination_absent_cancel_reports_not_tracked_without_journaling() {
    let (server, authority, _dir, join) = shim_server().await;
    let vm_id = "vm-core-dest-absent-cancel";
    let request = core_cancel_request(
        "op-cancel-dest-absent",
        "op-orig-dest-absent",
        "mig-core-dest-absent",
        vm_id,
        proto::MigrationRole::Destination,
        1,
    );
    let response =
        proto::migration_control_service_server::MigrationControlService::cancel_migration(
            &server,
            Request::new(request.clone()),
        )
        .await
        .expect("absent destination cancel must return a truthful outcome")
        .into_inner();
    assert!(!response.cancelled);
    assert_eq!(response.outcome, "not_tracked");

    // No operation, marker, migration record, or VM row was created.
    let cancel_id =
        cellhv_core_types::OperationId::new("migration:mig-core-dest-absent:cancel:destination")
            .unwrap();
    let operation = authority
        .operation(cancel_id.clone())
        .await
        .expect_err("absent destination cancel must not journal an operation");
    assert!(
        matches!(
            operation,
            cellhv_core_operations::AuthorityActorError::Service(ref error)
                if error.class() == cellhv_core_operations::ErrorClass::NotFound
        ),
        "{operation:?}"
    );
    assert!(authority
        .migration_cancellation(cancel_id.clone())
        .await
        .unwrap()
        .is_none());
    assert!(authority.migration_records().await.unwrap().is_empty());
    let vm = authority
        .vm(cellhv_core_types::VmId::new(vm_id).unwrap())
        .await
        .expect_err("absent destination cancel must not create a VM");
    assert!(matches!(
        vm,
        cellhv_core_operations::AuthorityActorError::Service(ref error)
            if error.class() == cellhv_core_operations::ErrorClass::NotFound
    ));

    // Retry remains no-side-effect not_tracked.
    let replay =
        proto::migration_control_service_server::MigrationControlService::cancel_migration(
            &server,
            Request::new(request),
        )
        .await
        .expect("absent destination cancel retry")
        .into_inner();
    assert!(!replay.cancelled);
    assert_eq!(replay.outcome, "not_tracked");
    assert!(authority.operation(cancel_id).await.is_err());

    // Source-absent cancellation is still refused as not found, never
    // converted into a not_tracked success.
    let source_request = core_cancel_request(
        "op-cancel-source-absent",
        "op-orig-source-absent",
        "mig-core-source-absent",
        vm_id,
        proto::MigrationRole::Source,
        1,
    );
    let source_err =
        proto::migration_control_service_server::MigrationControlService::cancel_migration(
            &server,
            Request::new(source_request),
        )
        .await
        .expect_err("source-absent cancel must be refused");
    assert_eq!(source_err.code(), tonic::Code::NotFound);

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn core_managed_cancel_migration_accepts_generation_9000_with_placement_7() {
    let (server, authority, _dir, join) = shim_server().await;
    let vm_version = ensure_status_vm(&authority, "vm-cancel-global-gen", true)
        .await
        .get();
    let mut migrate = core_migrate_request(
        "op-orig-global-gen",
        "mig-cancel-global-gen",
        "vm-cancel-global-gen",
        "node-1",
        "node-2",
        proto::MigrationRole::Source,
        vm_version,
    );
    migrate.meta.as_mut().unwrap().desired_state_version = "9000".to_string();
    migrate.expected_placement_generation = 7;
    let ack = proto::lifecycle_service_server::LifecycleService::migrate_vm(
        &server,
        Request::new(migrate),
    )
    .await
    .expect("source migration at global generation 9000 accepted")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(ack.status, chv_common::ACK_STATUS_IN_PROGRESS);
    let record = wait_for_core_migration_record(
        &authority,
        "mig-cancel-global-gen",
        cellhv_core_types::MigrationRole::Source,
    )
    .await;
    assert_eq!(record.placement_generation.get(), 7);
    let migrate_entry = authority
        .operation(record.operation_id.clone())
        .await
        .unwrap();
    assert_eq!(
        migrate_entry
            .request_metadata
            .as_ref()
            .and_then(|metadata| metadata.legacy_generation),
        Some(9000)
    );

    // Stamping placement generation 7 as cancel lifecycle metadata must be
    // fenced as stale against the journaled migration generation 9000.
    let mut stale_cancel = core_cancel_request(
        "op-cancel-global-gen-stale",
        "op-orig-global-gen",
        "mig-cancel-global-gen",
        "vm-cancel-global-gen",
        proto::MigrationRole::Source,
        vm_version,
    );
    stale_cancel.meta.as_mut().unwrap().desired_state_version = "7".to_string();
    stale_cancel.expected_placement_generation = 7;
    let err = proto::migration_control_service_server::MigrationControlService::cancel_migration(
        &server,
        Request::new(stale_cancel),
    )
    .await
    .expect_err("placement generation must not be accepted as cancel lifecycle metadata");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert_eq!(
        err.metadata()
            .get(chv_errors::REFUSAL_REASON_METADATA_KEY)
            .and_then(|value| value.to_str().ok()),
        Some(chv_errors::STALE_GENERATION_REFUSAL)
    );
    // Changing the placement fence while using the valid lifecycle
    // generation 9000 must still fail the identity/authority fence.
    let mut placement_change = core_cancel_request(
        "op-cancel-global-gen-placement",
        "op-orig-global-gen",
        "mig-cancel-global-gen",
        "vm-cancel-global-gen",
        proto::MigrationRole::Source,
        vm_version,
    );
    placement_change
        .meta
        .as_mut()
        .unwrap()
        .desired_state_version = "9000".to_string();
    placement_change.expected_placement_generation = 8;
    let err = proto::migration_control_service_server::MigrationControlService::cancel_migration(
        &server,
        Request::new(placement_change),
    )
    .await
    .expect_err("changed placement generation must still be refused");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert_eq!(
        err.metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .and_then(|value| value.to_str().ok()),
        Some("MIGRATION_PRECONDITION_FAILED")
    );
    let cancel_op =
        cellhv_core_types::OperationId::new("migration:mig-cancel-global-gen:cancel:source")
            .unwrap();
    assert!(authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .is_none());

    // The production cancel request carries placement fence 7 and lifecycle
    // generation 9000 and is journaled/accepted.
    let target_op = record.operation_id.clone();
    let token = claim_status_row(&authority, &target_op, "attempt-cancel-global-gen").await;
    let server = Arc::new(server);
    let mut cancel = core_cancel_request(
        "op-cancel-global-gen",
        "op-orig-global-gen",
        "mig-cancel-global-gen",
        "vm-cancel-global-gen",
        proto::MigrationRole::Source,
        vm_version,
    );
    cancel.meta.as_mut().unwrap().desired_state_version = "9000".to_string();
    cancel.expected_placement_generation = 7;
    let task = spawn_core_cancel_migration(&server, cancel);
    let marker = wait_for_core_migration_cancellation(
        &authority,
        "migration:mig-cancel-global-gen:cancel:source",
    )
    .await;
    assert!(marker.consumed_at.is_none());
    let cancel_entry = authority
        .operation(
            cellhv_core_types::OperationId::new("migration:mig-cancel-global-gen:cancel:source")
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        cancel_entry
            .request_metadata
            .as_ref()
            .and_then(|metadata| metadata.legacy_generation),
        Some(9000)
    );
    authority
        .record_migration_rolled_back(
            cellhv_core_types::MigrationId::new("mig-cancel-global-gen").unwrap(),
            cellhv_core_types::MigrationRole::Source,
            target_op.clone(),
            "cancelled_pre_send".to_string(),
        )
        .await
        .unwrap();
    let response = task
        .await
        .unwrap()
        .expect("tracked pre-send cancel at generation 9000 confirms after rollback")
        .into_inner();
    assert!(response.cancelled);
    assert_eq!(response.outcome, "cancelled");
    finish_status_row(
        &authority,
        &target_op,
        token,
        cellhv_core_operations::TerminalOutcome::Failed(serde_json::json!({
            "code": "MIGRATION_PRECONDITION_FAILED",
        })),
    )
    .await;
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn core_managed_cancel_migration_refusal_carries_code_metadata() {
    let (server, authority, _dir, join) = shim_server().await;
    let vm_version = ensure_status_vm(&authority, "vm-core-cancel-refuse", true)
        .await
        .get();
    let migrate = core_migrate_request(
        "op-cancel-refuse-src",
        "mig-cancel-refuse",
        "vm-core-cancel-refuse",
        "node-1",
        "node-2",
        proto::MigrationRole::Source,
        vm_version,
    );
    proto::lifecycle_service_server::LifecycleService::migrate_vm(&server, Request::new(migrate))
        .await
        .expect("source migration accepted");

    let mut cancel = core_cancel_request(
        "op-cancel-refuse-control",
        "op-cancel-refuse-src",
        "mig-cancel-refuse",
        "vm-core-cancel-refuse",
        proto::MigrationRole::Source,
        vm_version,
    );
    cancel.handoff_epoch = 9;
    let err = proto::migration_control_service_server::MigrationControlService::cancel_migration(
        &server,
        Request::new(cancel),
    )
    .await
    .expect_err("cancel authority mismatch must be refused");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert_eq!(
        err.metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .and_then(|value| value.to_str().ok()),
        Some("MIGRATION_PRECONDITION_FAILED")
    );
    let cancel_id =
        cellhv_core_types::OperationId::new("migration:mig-cancel-refuse:cancel:source").unwrap();
    assert!(
        authority
            .migration_cancellation(cancel_id)
            .await
            .unwrap()
            .is_none(),
        "a refused cancel must not leave a durable marker"
    );
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn core_managed_migrate_vm_destination_ack_times_out_until_durable_receiver_ready() {
    let (mut server, authority, _dir, join) = shim_server().await;
    let vm_version = ensure_status_vm(&authority, "vm-core-dst-timeout", false)
        .await
        .get();
    let (binder_calls, _) = install_core_destination_binder(&mut server);
    server.core_migration_ready_ack_timeout = Duration::from_millis(60);
    let request = core_migrate_request(
        "op-core-dst-timeout",
        "mig-core-dst-timeout",
        "vm-core-dst-timeout",
        "node-2",
        "node-1",
        proto::MigrationRole::Destination,
        vm_version,
    );
    let err = proto::lifecycle_service_server::LifecycleService::migrate_vm(
        &server,
        Request::new(request.clone()),
    )
    .await
    .expect_err("unready destination must not ACK with a receiver URL");
    assert_eq!(err.code(), tonic::Code::Unavailable);
    assert!(err
        .message()
        .contains("receiver did not become durably ready"));
    let record = wait_for_core_migration_record(
        &authority,
        "mig-core-dst-timeout",
        cellhv_core_types::MigrationRole::Destination,
    )
    .await;
    assert!(record.receiver_ready_at.is_none());
    assert_eq!(binder_calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    // Once the durable readiness marker exists, replaying the same request
    // reuses the durable URL without allocating a second receiver.
    let target_op = record.operation_id.clone();
    let token = claim_status_row(&authority, &target_op, "attempt-core-dst-timeout").await;
    authority
        .record_migration_receiver_ready(
            cellhv_core_types::MigrationId::new("mig-core-dst-timeout").unwrap(),
            target_op,
            Some(token),
        )
        .await
        .unwrap();
    server.core_migration_ready_ack_timeout = Duration::from_secs(2);
    let replay = proto::lifecycle_service_server::LifecycleService::migrate_vm(
        &server,
        Request::new(request),
    )
    .await
    .expect("ready destination replay")
    .into_inner()
    .result
    .expect("replay ack");
    assert_eq!(replay.status, chv_common::ACK_STATUS_IN_PROGRESS);
    assert_eq!(replay.receiver_url, record.receiver_url);
    assert_eq!(binder_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn core_managed_migrate_vm_destination_terminal_failure_returns_journaled_code() {
    // Journaled record refusal code/reason is preferred in the failed ack.
    let (mut server, authority, _dir, join) = shim_server().await;
    let vm_version = ensure_status_vm(&authority, "vm-core-dst-refusal", false)
        .await
        .get();
    let _ = install_core_destination_binder(&mut server);
    server.core_migration_ready_ack_timeout = Duration::from_secs(2);
    let server = Arc::new(server);
    let request = core_migrate_request(
        "op-core-dst-refusal",
        "mig-core-dst-refusal",
        "vm-core-dst-refusal",
        "node-2",
        "node-1",
        proto::MigrationRole::Destination,
        vm_version,
    );
    let task = spawn_core_destination_migrate(&server, request);
    let record = wait_for_core_migration_record(
        &authority,
        "mig-core-dst-refusal",
        cellhv_core_types::MigrationRole::Destination,
    )
    .await;
    let target_op = record.operation_id.clone();
    let token = claim_status_row(&authority, &target_op, "attempt-core-dst-refusal").await;
    authority
        .record_migration_refused(
            cellhv_core_types::MigrationId::new("mig-core-dst-refusal").unwrap(),
            cellhv_core_types::MigrationRole::Destination,
            target_op.clone(),
            "MIGRATION_DEST_CONFLICT".to_string(),
            "destination standby VM already exists".to_string(),
        )
        .await
        .unwrap();
    finish_status_row(
        &authority,
        &target_op,
        token,
        cellhv_core_operations::TerminalOutcome::Failed(serde_json::json!({
            "code": "MIGRATION_DEST_CONFLICT",
        })),
    )
    .await;
    let ack = task
        .await
        .unwrap()
        .expect("terminal pre-ready failure returns an ack, not an RPC timeout")
        .into_inner()
        .result
        .expect("ack result");
    assert_eq!(ack.status, chv_common::ACK_STATUS_FAILED);
    assert_eq!(ack.error_code, "MIGRATION_DEST_CONFLICT");
    assert!(ack
        .human_summary
        .contains("destination standby VM already exists"));
    assert!(
        ack.receiver_url.is_empty(),
        "a failed destination ack must not advertise a receiver URL"
    );
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();

    // A rolled-back record has no refusal columns; the journaled operation
    // error supplies the failed ack code/reason fallback.
    let (mut server, authority, _dir, join) = shim_server().await;
    let vm_version = ensure_status_vm(&authority, "vm-core-dst-rollback", false)
        .await
        .get();
    let _ = install_core_destination_binder(&mut server);
    server.core_migration_ready_ack_timeout = Duration::from_secs(2);
    let server = Arc::new(server);
    let request = core_migrate_request(
        "op-core-dst-rollback",
        "mig-core-dst-rollback",
        "vm-core-dst-rollback",
        "node-2",
        "node-1",
        proto::MigrationRole::Destination,
        vm_version,
    );
    let task = spawn_core_destination_migrate(&server, request);
    let record = wait_for_core_migration_record(
        &authority,
        "mig-core-dst-rollback",
        cellhv_core_types::MigrationRole::Destination,
    )
    .await;
    let target_op = record.operation_id.clone();
    let token = claim_status_row(&authority, &target_op, "attempt-core-dst-rollback").await;
    authority
        .record_migration_rolled_back(
            cellhv_core_types::MigrationId::new("mig-core-dst-rollback").unwrap(),
            cellhv_core_types::MigrationRole::Destination,
            target_op.clone(),
            "cancelled_pre_send".to_string(),
        )
        .await
        .unwrap();
    finish_status_row(
        &authority,
        &target_op,
        token,
        cellhv_core_operations::TerminalOutcome::Failed(serde_json::json!({
            "code": "MIGRATION_PRECONDITION_FAILED",
            "reason": "cancelled before receiver dispatch",
        })),
    )
    .await;
    let ack = task
        .await
        .unwrap()
        .expect("rolled-back destination returns a failed ack")
        .into_inner()
        .result
        .expect("ack result");
    assert_eq!(ack.status, chv_common::ACK_STATUS_FAILED);
    assert_eq!(ack.error_code, "MIGRATION_PRECONDITION_FAILED");
    assert!(ack
        .human_summary
        .contains("cancelled before receiver dispatch"));
    assert!(ack.receiver_url.is_empty());
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn core_managed_migrate_vm_destination_needs_attention_fails_closed_on_replay() {
    let (mut server, authority, _dir, join) = shim_server().await;
    let vm_version = ensure_status_vm(&authority, "vm-core-dst-attention", false)
        .await
        .get();
    let (binder_calls, _) = install_core_destination_binder(&mut server);
    server.core_migration_ready_ack_timeout = Duration::from_secs(2);
    let server = Arc::new(server);
    let request = core_migrate_request(
        "op-core-dst-attention",
        "mig-core-dst-attention",
        "vm-core-dst-attention",
        "node-2",
        "node-1",
        proto::MigrationRole::Destination,
        vm_version,
    );
    let task = spawn_core_destination_migrate(&server, request.clone());
    let record = wait_for_core_migration_record(
        &authority,
        "mig-core-dst-attention",
        cellhv_core_types::MigrationRole::Destination,
    )
    .await;
    let target_op = record.operation_id.clone();
    let token = claim_status_row(&authority, &target_op, "attempt-core-dst-attention").await;
    let migration_id = cellhv_core_types::MigrationId::new("mig-core-dst-attention").unwrap();
    authority
        .record_migration_receiver_ready(migration_id.clone(), target_op.clone(), Some(token))
        .await
        .unwrap();
    authority
        .record_migration_needs_attention(
            migration_id,
            cellhv_core_types::MigrationRole::Destination,
            target_op.clone(),
            Some("MIGRATION_CUTOVER_UNKNOWN".to_string()),
            "cancellation after receiver readiness requires inspection".to_string(),
        )
        .await
        .unwrap();
    let ack = task
        .await
        .unwrap()
        .expect("needs-attention destination returns a failed ack")
        .into_inner()
        .result
        .expect("ack result");
    assert_eq!(ack.status, chv_common::ACK_STATUS_FAILED);
    assert_eq!(ack.error_code, "MIGRATION_CUTOVER_UNKNOWN");
    assert!(ack
        .human_summary
        .contains("cancellation after receiver readiness requires inspection"));
    assert!(
        ack.receiver_url.is_empty(),
        "a quarantined destination must not advertise its receiver endpoint"
    );

    // Replay fails closed too, reuses no new receiver reservation, and
    // leaves the operation non-terminal for inspection/forward completion.
    let replay = proto::lifecycle_service_server::LifecycleService::migrate_vm(
        &*server,
        Request::new(request),
    )
    .await
    .expect("needs-attention destination replay returns an ack")
    .into_inner()
    .result
    .expect("replay ack");
    assert_eq!(replay.status, chv_common::ACK_STATUS_FAILED);
    assert_eq!(replay.error_code, "MIGRATION_CUTOVER_UNKNOWN");
    assert!(replay.receiver_url.is_empty());
    assert_eq!(binder_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        authority
            .operation(target_op)
            .await
            .unwrap()
            .operation
            .status,
        cellhv_core_types::OperationStatus::Running
    );
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn core_managed_cancel_migration_confirms_tracked_pre_send_rollback() {
    let (server, authority, _dir, join) = shim_server().await;
    let vm_version = ensure_status_vm(&authority, "vm-cancel-tracked", true)
        .await
        .get();
    let migrate = core_migrate_request(
        "op-orig-tracked",
        "mig-cancel-tracked",
        "vm-cancel-tracked",
        "node-1",
        "node-2",
        proto::MigrationRole::Source,
        vm_version,
    );
    let ack = proto::lifecycle_service_server::LifecycleService::migrate_vm(
        &server,
        Request::new(migrate),
    )
    .await
    .expect("source migration accepted")
    .into_inner()
    .result
    .expect("ack result");
    assert_eq!(ack.status, chv_common::ACK_STATUS_IN_PROGRESS);
    let record = wait_for_core_migration_record(
        &authority,
        "mig-cancel-tracked",
        cellhv_core_types::MigrationRole::Source,
    )
    .await;
    let target_op = record.operation_id.clone();
    let token = claim_status_row(&authority, &target_op, "attempt-cancel-tracked").await;

    let server = Arc::new(server);
    let cancel = core_cancel_request(
        "op-cancel-tracked",
        "op-orig-tracked",
        "mig-cancel-tracked",
        "vm-cancel-tracked",
        proto::MigrationRole::Source,
        vm_version,
    );
    let task = spawn_core_cancel_migration(&server, cancel.clone());
    let marker = wait_for_core_migration_cancellation(
        &authority,
        "migration:mig-cancel-tracked:cancel:source",
    )
    .await;
    assert!(marker.consumed_at.is_none());
    assert!(
        !task.is_finished(),
        "cancel must wait for bounded stop confirmation of a tracked task"
    );

    authority
        .record_migration_rolled_back(
            cellhv_core_types::MigrationId::new("mig-cancel-tracked").unwrap(),
            cellhv_core_types::MigrationRole::Source,
            target_op.clone(),
            "cancelled_pre_send".to_string(),
        )
        .await
        .unwrap();
    let response = task
        .await
        .unwrap()
        .expect("tracked pre-send cancel confirms after durable rollback")
        .into_inner();
    assert!(response.cancelled);
    assert_eq!(response.outcome, "cancelled");
    assert!(server.migration_tasks.is_empty());
    assert!(authority
        .migration_cancellation(
            cellhv_core_types::OperationId::new("migration:mig-cancel-tracked:cancel:source")
                .unwrap()
        )
        .await
        .unwrap()
        .expect("marker remains durable")
        .consumed_at
        .is_none());

    finish_status_row(
        &authority,
        &target_op,
        token,
        cellhv_core_operations::TerminalOutcome::Failed(serde_json::json!({
            "code": "MIGRATION_PRECONDITION_FAILED",
        })),
    )
    .await;

    // Replay after the target task is terminal is an idempotent
    // not-tracked success and does not create a second durable marker.
    let replay =
        proto::migration_control_service_server::MigrationControlService::cancel_migration(
            &*server,
            Request::new(cancel),
        )
        .await
        .expect("cancel replay")
        .into_inner();
    assert!(!replay.cancelled);
    assert_eq!(replay.outcome, "not_tracked");
    assert_eq!(
        authority
            .migration_cancellations_for_target(target_op)
            .await
            .unwrap()
            .len(),
        1
    );
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn core_managed_cancel_migration_refuses_false_confirmation_after_send_or_receiver_ready() {
    // Source send marker is durable: an active target operation is past the
    // pre-send boundary and must never be falsely confirmed as cancelled.
    let (server, authority, _dir, join) = shim_server().await;
    let vm_version = ensure_status_vm(&authority, "vm-cancel-sent", true)
        .await
        .get();
    let migrate = core_migrate_request(
        "op-orig-sent",
        "mig-cancel-sent",
        "vm-cancel-sent",
        "node-1",
        "node-2",
        proto::MigrationRole::Source,
        vm_version,
    );
    proto::lifecycle_service_server::LifecycleService::migrate_vm(&server, Request::new(migrate))
        .await
        .expect("source migration accepted");
    let record = wait_for_core_migration_record(
        &authority,
        "mig-cancel-sent",
        cellhv_core_types::MigrationRole::Source,
    )
    .await;
    let target_op = record.operation_id.clone();
    let token = claim_status_row(&authority, &target_op, "attempt-cancel-sent").await;
    let migration_id = cellhv_core_types::MigrationId::new("mig-cancel-sent").unwrap();
    authority
        .record_migration_source_intent(
            migration_id.clone(),
            target_op.clone(),
            Some(token.clone()),
        )
        .await
        .unwrap();
    authority
        .record_migration_send_invoked(migration_id, target_op.clone(), Some(token.clone()))
        .await
        .unwrap();
    let cancel = core_cancel_request(
        "op-cancel-sent",
        "op-orig-sent",
        "mig-cancel-sent",
        "vm-cancel-sent",
        proto::MigrationRole::Source,
        vm_version,
    );
    let err = proto::migration_control_service_server::MigrationControlService::cancel_migration(
        &server,
        Request::new(cancel.clone()),
    )
    .await
    .expect_err("post-send active migration must not confirm cancel");
    assert_eq!(err.code(), tonic::Code::Unavailable);
    assert!(err.message().contains("not confirmed"));
    let cancel_op =
        cellhv_core_types::OperationId::new("migration:mig-cancel-sent:cancel:source").unwrap();
    assert!(authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .expect("cancel marker queued")
        .consumed_at
        .is_none());
    assert_eq!(
        authority
            .operation(target_op.clone())
            .await
            .unwrap()
            .operation
            .status,
        cellhv_core_types::OperationStatus::Running
    );
    let err = proto::migration_control_service_server::MigrationControlService::cancel_migration(
        &server,
        Request::new(cancel.clone()),
    )
    .await
    .expect_err("cancel replay stays unconfirmed post-send");
    assert_eq!(err.code(), tonic::Code::Unavailable);
    assert_eq!(
        authority
            .migration_cancellations_for_target(target_op.clone())
            .await
            .unwrap()
            .len(),
        1,
        "replay must not duplicate the durable cancellation marker"
    );

    // Even after the target operation turns terminally Failed post-send
    // (for example an ambiguous source-resume failure), the durable
    // boundary still forbids confirming the queued cancellation.
    finish_status_row(
        &authority,
        &target_op,
        token,
        cellhv_core_operations::TerminalOutcome::Failed(serde_json::json!({
            "code": "MIGRATION_CUTOVER_UNKNOWN",
        })),
    )
    .await;
    let err = proto::migration_control_service_server::MigrationControlService::cancel_migration(
        &server,
        Request::new(cancel),
    )
    .await
    .expect_err("terminal post-send failure must not confirm cancel");
    assert_eq!(err.code(), tonic::Code::Unavailable);
    assert!(err.message().contains("not confirmed"));
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();

    // Destination durable receiver_ready_at: even before receive_started_at
    // the ACK boundary already authorizes source dispatch, so cancel must
    // return UNAVAILABLE and leave the marker queued.
    let (mut server, authority, _dir, join) = shim_server().await;
    let vm_version = ensure_status_vm(&authority, "vm-cancel-ready", false)
        .await
        .get();
    let _ = install_core_destination_binder(&mut server);
    server.core_migration_ready_ack_timeout = Duration::from_secs(2);
    let server = Arc::new(server);
    let migrate = core_migrate_request(
        "op-orig-ready",
        "mig-cancel-ready",
        "vm-cancel-ready",
        "node-2",
        "node-1",
        proto::MigrationRole::Destination,
        vm_version,
    );
    let task = spawn_core_destination_migrate(&server, migrate);
    let record = wait_for_core_migration_record(
        &authority,
        "mig-cancel-ready",
        cellhv_core_types::MigrationRole::Destination,
    )
    .await;
    let target_op = record.operation_id.clone();
    let token = claim_status_row(&authority, &target_op, "attempt-cancel-ready").await;
    authority
        .record_migration_receiver_ready(
            cellhv_core_types::MigrationId::new("mig-cancel-ready").unwrap(),
            target_op.clone(),
            Some(token),
        )
        .await
        .unwrap();
    let ack = task
        .await
        .unwrap()
        .expect("destination receiver ready ack")
        .into_inner()
        .result
        .expect("ack result");
    assert_eq!(ack.receiver_url, record.receiver_url);
    let cancel = core_cancel_request(
        "op-cancel-ready",
        "op-orig-ready",
        "mig-cancel-ready",
        "vm-cancel-ready",
        proto::MigrationRole::Destination,
        vm_version,
    );
    let err = proto::migration_control_service_server::MigrationControlService::cancel_migration(
        &*server,
        Request::new(cancel),
    )
    .await
    .expect_err("post-receiver-ready destination must not confirm cancel");
    assert_eq!(err.code(), tonic::Code::Unavailable);
    let cancel_op =
        cellhv_core_types::OperationId::new("migration:mig-cancel-ready:cancel:destination")
            .unwrap();
    assert!(authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .expect("cancel marker queued")
        .consumed_at
        .is_none());
    assert_eq!(
        authority
            .operation(target_op)
            .await
            .unwrap()
            .operation
            .status,
        cellhv_core_types::OperationStatus::Running
    );
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn core_managed_cancel_migration_timeout_keeps_request_queued() {
    let (mut server, authority, _dir, join) = shim_server().await;
    server.core_migration_cancel_confirm_timeout = Duration::from_millis(60);
    let vm_version = ensure_status_vm(&authority, "vm-cancel-timeout", true)
        .await
        .get();
    let migrate = core_migrate_request(
        "op-orig-timeout",
        "mig-cancel-timeout",
        "vm-cancel-timeout",
        "node-1",
        "node-2",
        proto::MigrationRole::Source,
        vm_version,
    );
    proto::lifecycle_service_server::LifecycleService::migrate_vm(&server, Request::new(migrate))
        .await
        .expect("source migration accepted");
    let record = wait_for_core_migration_record(
        &authority,
        "mig-cancel-timeout",
        cellhv_core_types::MigrationRole::Source,
    )
    .await;
    let target_op = record.operation_id.clone();
    let _token = claim_status_row(&authority, &target_op, "attempt-cancel-timeout").await;

    let cancel = core_cancel_request(
        "op-cancel-timeout",
        "op-orig-timeout",
        "mig-cancel-timeout",
        "vm-cancel-timeout",
        proto::MigrationRole::Source,
        vm_version,
    );
    let err = proto::migration_control_service_server::MigrationControlService::cancel_migration(
        &server,
        Request::new(cancel),
    )
    .await
    .expect_err("unconfirmed stop must time out as UNAVAILABLE");
    assert_eq!(err.code(), tonic::Code::Unavailable);
    assert!(err.message().contains("did not stop within"));
    let cancel_op =
        cellhv_core_types::OperationId::new("migration:mig-cancel-timeout:cancel:source").unwrap();
    assert!(authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .expect("cancel marker remains queued")
        .consumed_at
        .is_none());
    assert_eq!(
        authority
            .operation(target_op)
            .await
            .unwrap()
            .operation
            .status,
        cellhv_core_types::OperationStatus::Running
    );
    assert!(server.migration_tasks.is_empty());
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn core_operation_status_observes_migration_role_and_cancel_kinds() {
    let (server, authority, _dir, join) = shim_server().await;
    let node = "node-1";

    // Source role: deterministic source operation id, identity-bound.
    let source_version = ensure_status_vm(&authority, "vm-status-mig-src", true).await;
    let source_id = submit_migration_status_row(
        &authority,
        node,
        proto::CoreOperationKind::MigrateVmSource,
        "vm-status-mig-src",
        "op-status-mig-src",
        3,
        "mig-status-src",
        proto::MigrationRole::Source,
        source_version,
    )
    .await;
    let source_obs = observed_operation(
        observe_core_status(
            &server,
            core_migration_status_request(
                "op-status-mig-src",
                proto::CoreOperationKind::MigrateVmSource,
                "vm-status-mig-src",
                3,
                "mig-status-src",
                proto::MigrationRole::Source,
            ),
        )
        .await
        .unwrap(),
    );
    assert_eq!(source_obs.state, proto::CoreOperationState::Accepted as i32);
    assert_eq!(
        source_obs.core_operation_id,
        "migration:mig-status-src:source"
    );
    assert_eq!(source_obs.external_operation_id, "op-status-mig-src");
    assert_eq!(
        source_obs.kind,
        proto::CoreOperationKind::MigrateVmSource as i32
    );
    assert_eq!(source_obs.subject_id, "vm-status-mig-src");
    assert_eq!(source_obs.generation, 3);

    // Restart-interrupted running row -> InspectRequired; terminal failure
    // still carries the journaled failure code.
    let token = claim_status_row(&authority, &source_id, "attempt-mig-status-src").await;
    authority
        .execution_handle()
        .mark_operation_abandoned(source_id.clone(), "ambiguous".to_owned())
        .await
        .unwrap();
    let inspect_obs = observed_operation(
        observe_core_status(
            &server,
            core_migration_status_request(
                "op-status-mig-src",
                proto::CoreOperationKind::MigrateVmSource,
                "vm-status-mig-src",
                3,
                "mig-status-src",
                proto::MigrationRole::Source,
            ),
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        inspect_obs.state,
        proto::CoreOperationState::InspectRequired as i32
    );
    finish_status_row(
        &authority,
        &source_id,
        token,
        cellhv_core_operations::TerminalOutcome::Failed(serde_json::json!({
            "code": "MIGRATION_ACTIVATION_FAILED",
            "reason": "activation proof absent",
        })),
    )
    .await;
    let failed_obs = observed_operation(
        observe_core_status(
            &server,
            core_migration_status_request(
                "op-status-mig-src",
                proto::CoreOperationKind::MigrateVmSource,
                "vm-status-mig-src",
                3,
                "mig-status-src",
                proto::MigrationRole::Source,
            ),
        )
        .await
        .unwrap(),
    );
    assert_eq!(failed_obs.state, proto::CoreOperationState::Failed as i32);
    assert_eq!(failed_obs.error_code, "MIGRATION_ACTIVATION_FAILED");
    assert!(failed_obs.error_message.contains("activation proof absent"));

    // Destination role.
    let dest_version = ensure_status_vm(&authority, "vm-status-mig-dst", false).await;
    let _dest_id = submit_migration_status_row(
        &authority,
        node,
        proto::CoreOperationKind::MigrateVmDestination,
        "vm-status-mig-dst",
        "op-status-mig-dst",
        3,
        "mig-status-dst",
        proto::MigrationRole::Destination,
        dest_version,
    )
    .await;
    let dest_obs = observed_operation(
        observe_core_status(
            &server,
            core_migration_status_request(
                "op-status-mig-dst",
                proto::CoreOperationKind::MigrateVmDestination,
                "vm-status-mig-dst",
                3,
                "mig-status-dst",
                proto::MigrationRole::Destination,
            ),
        )
        .await
        .unwrap(),
    );
    assert_eq!(dest_obs.state, proto::CoreOperationState::Accepted as i32);
    assert_eq!(
        dest_obs.core_operation_id,
        "migration:mig-status-dst:destination"
    );
    assert_eq!(
        dest_obs.kind,
        proto::CoreOperationKind::MigrateVmDestination as i32
    );

    // Cancel control kind bound to the target role.
    let cancel_version = ensure_status_vm(&authority, "vm-status-cancel", false).await;
    let _cancel_id = submit_migration_status_row(
        &authority,
        node,
        proto::CoreOperationKind::CancelMigration,
        "vm-status-cancel",
        "op-status-cancel",
        3,
        "mig-status-cancel",
        proto::MigrationRole::Destination,
        cancel_version,
    )
    .await;
    let cancel_obs = observed_operation(
        observe_core_status(
            &server,
            core_migration_status_request(
                "op-status-cancel",
                proto::CoreOperationKind::CancelMigration,
                "vm-status-cancel",
                3,
                "mig-status-cancel",
                proto::MigrationRole::Destination,
            ),
        )
        .await
        .unwrap(),
    );
    assert_eq!(cancel_obs.state, proto::CoreOperationState::Accepted as i32);
    assert_eq!(
        cancel_obs.core_operation_id,
        "migration:mig-status-cancel:cancel:destination"
    );
    assert_eq!(
        cancel_obs.kind,
        proto::CoreOperationKind::CancelMigration as i32
    );

    // Anti-misattribution: wrong subject external id, or generation is an
    // IdentityMismatch; missing/mismatched migration identity is InvalidArgument.
    for (label, request) in [
        (
            "wrong external id",
            core_migration_status_request(
                "op-status-wrong-external",
                proto::CoreOperationKind::MigrateVmDestination,
                "vm-status-mig-dst",
                3,
                "mig-status-dst",
                proto::MigrationRole::Destination,
            ),
        ),
        (
            "wrong subject",
            core_migration_status_request(
                "op-status-mig-dst",
                proto::CoreOperationKind::MigrateVmDestination,
                "vm-status-cancel",
                3,
                "mig-status-dst",
                proto::MigrationRole::Destination,
            ),
        ),
        (
            "wrong generation",
            core_migration_status_request(
                "op-status-mig-dst",
                proto::CoreOperationKind::MigrateVmDestination,
                "vm-status-mig-dst",
                4,
                "mig-status-dst",
                proto::MigrationRole::Destination,
            ),
        ),
    ] {
        let obs = observed_operation(observe_core_status(&server, request).await.unwrap());
        assert_eq!(
            obs.state,
            proto::CoreOperationState::IdentityMismatch as i32,
            "{label}"
        );
    }
    for (label, request) in [
        (
            "missing migration id",
            core_migration_status_request(
                "op-status-mig-dst",
                proto::CoreOperationKind::MigrateVmDestination,
                "vm-status-mig-dst",
                3,
                "",
                proto::MigrationRole::Destination,
            ),
        ),
        (
            "role mismatch",
            core_migration_status_request(
                "op-status-mig-dst",
                proto::CoreOperationKind::MigrateVmDestination,
                "vm-status-mig-dst",
                3,
                "mig-status-dst",
                proto::MigrationRole::Source,
            ),
        ),
        (
            "unspecified role",
            core_migration_status_request(
                "op-status-mig-dst",
                proto::CoreOperationKind::MigrateVmDestination,
                "vm-status-mig-dst",
                3,
                "mig-status-dst",
                proto::MigrationRole::Unspecified,
            ),
        ),
    ] {
        let err = observe_core_status(&server, request)
            .await
            .expect_err(label);
        assert_eq!(err.code(), tonic::Code::InvalidArgument, "{label}");
    }

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}
/// ADR-053 O2b: on a legacy/non-Core node the attach RPC refuses online
/// intent (and an attachment_id without online intent) as an in-band
/// typed terminal refusal before any stord open or lease fallback.
#[tokio::test]
async fn legacy_attach_volume_refuses_online_and_partial_attachment_intent() {
    let (server, opens, _dir) =
        create_volume_test_server_with_leases(MockLeaseAuthority::granting(3)).await;
    let request =
        |operation_id: &str, attachment_id: &str, online: bool| proto::AttachVolumeRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                ..test_meta("1")
            }),
            node_id: "node-1".to_string(),
            volume: Some(proto::VolumeMutationSpec {
                volume_id: "vol-legacy-online".to_string(),
                vm_id: "vm-legacy-online".to_string(),
                volume_spec_json: br#"{"backend_class":"local","locator":"vol-legacy-online.img"}"#
                    .to_vec(),
            }),
            attachment_id: attachment_id.to_string(),
            online,
        };
    for (operation_id, attachment_id, online, expected_needle) in [
        (
            "op-legacy-online-attach",
            "disk-legacy-online",
            true,
            "Core authority",
        ),
        (
            "op-legacy-partial-attachment",
            "disk-legacy-online",
            false,
            "unless online",
        ),
    ] {
        let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
            &server,
            Request::new(request(operation_id, attachment_id, online)),
        )
        .await
        .unwrap_or_else(|error| {
            panic!("{operation_id} must be an in-band refusal, got transport error: {error}")
        });
        let meta = resp
            .into_inner()
            .result
            .expect("in-band refusal must carry result meta");
        assert_eq!(meta.status, chv_common::ACK_STATUS_FAILED, "{operation_id}");
        assert_eq!(meta.error_code, "INVALID_ARGUMENT", "{operation_id}");
        assert!(
            meta.human_summary.contains(expected_needle),
            "{operation_id} must name the refusal ({expected_needle}): {}",
            meta.human_summary
        );
    }
    assert!(
        opens.opens.lock().unwrap().is_empty(),
        "refused online/partial attach must never open stord"
    );
    assert!(
        opens.lease_releases.lock().unwrap().is_empty(),
        "refused online/partial attach must never acquire or release a lease"
    );
}

/// ADR-053 O2b: the Core-managed attach RPC forwards explicit online
/// intent and attachment identity to the durable adapter. A stopped VM
/// therefore fails Core's strict Running qualification before journaling
/// (an offline attach would have been accepted), and malformed/partial
/// online fields fail conversion without journaling anything.
#[tokio::test]
async fn core_managed_attach_forwards_online_intent_and_refuses_unqualified_before_journal() {
    let (server, authority, _dir, join) = shim_server().await;
    let spec = r#"{"name":"vm-online-attach","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
    proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
        &server,
        Request::new(desired_state_request(
            submit_meta("1"),
            "vm-online-attach",
            "vm-online-attach",
            spec,
        )),
    )
    .await
    .expect("generation-1 create must be accepted");

    let attach = |operation_id: &str,
                  volume_id: &str,
                  attachment_id: &str,
                  spec_json: &[u8],
                  online: bool| {
        proto::AttachVolumeRequest {
            meta: Some(lifecycle_meta(operation_id, "2")),
            node_id: "node-1".to_string(),
            volume: Some(proto::VolumeMutationSpec {
                volume_id: volume_id.to_string(),
                vm_id: "vm-online-attach".to_string(),
                volume_spec_json: spec_json.to_vec(),
            }),
            attachment_id: attachment_id.to_string(),
            online,
        }
    };
    let canonical = br#"{"backend_class":"local","locator":"vol-online-attach.img"}"#;

    // A stopped VM fails Core's strict online Running qualification. This
    // proves the handler forwarded online=true + exact attachment identity.
    let stopped = proto::lifecycle_service_server::LifecycleService::attach_volume(
        &server,
        Request::new(attach(
            "op-online-attach-stopped",
            "vol-online-attach",
            "disk-online-attach",
            canonical,
            true,
        )),
    )
    .await
    .expect_err("stopped VM must not accept online attach");
    assert_eq!(stopped.code(), tonic::Code::InvalidArgument);
    assert!(
        stopped.message().contains("desired+observed Running"),
        "the refusal must be Core's online Running gate: {}",
        stopped.message()
    );

    // Offline intent with an attachment_id is refused in-band before
    // adaptation/submission.
    let offline = proto::lifecycle_service_server::LifecycleService::attach_volume(
        &server,
        Request::new(attach(
            "op-offline-with-attachment-id",
            "vol-offline-id",
            "disk-offline-id",
            br#"{"backend_class":"local"}"#,
            false,
        )),
    )
    .await
    .expect("partial offline attachment id is an in-band terminal refusal");
    let offline_meta = offline
        .into_inner()
        .result
        .expect("partial offline refusal meta");
    assert_eq!(offline_meta.status, chv_common::ACK_STATUS_FAILED);
    assert_eq!(offline_meta.error_code, "INVALID_ARGUMENT");
    assert!(
        offline_meta.human_summary.contains("unless online"),
        "partial offline refusal must name the cause: {}",
        offline_meta.human_summary
    );

    // Online intent without an id or with unknown fields fails adapter
    // conversion before submission.
    for (operation_id, request, expected_needle) in [
        (
            "op-online-missing-attachment-id",
            attach(
                "op-online-missing-attachment-id",
                "vol-online-missing-id",
                "",
                canonical,
                true,
            ),
            "attachment_id",
        ),
        (
            "op-online-unknown-field",
            attach(
                "op-online-unknown-field",
                "vol-online-unknown",
                "disk-online-unknown",
                br#"{"backend_class":"local","locator":"vol-online-unknown.img","size_bytes":4096}"#,
                true,
            ),
            "size_bytes",
        ),
    ] {
        let error = proto::lifecycle_service_server::LifecycleService::attach_volume(
            &server,
            Request::new(request),
        )
        .await
        .expect_err(operation_id);
        assert_eq!(error.code(), tonic::Code::InvalidArgument, "{operation_id}");
        assert!(
            error.message().contains(expected_needle),
            "{operation_id} must name the cause ({expected_needle}): {}",
            error.message()
        );
    }
    assert!(
        authority
            .operations()
            .await
            .unwrap()
            .iter()
            .all(|entry| entry.operation.kind != cellhv_core_types::OperationKind::AttachVolume),
        "refused online/partial/malformed attach must journal nothing"
    );
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

fn observe_core_state_request(
    node_id: &str,
    vm_id: &str,
    target_node_id: &str,
) -> proto::ObserveVmCoreStateRequest {
    let mut meta = lifecycle_meta("op-observe-core-state", "1");
    meta.target_node_id = target_node_id.to_owned();
    proto::ObserveVmCoreStateRequest {
        meta: Some(meta),
        node_id: node_id.to_owned(),
        vm_id: vm_id.to_owned(),
        staging_migration_id: String::new(),
        staging_operation_id: String::new(),
        staging_role: proto::MigrationRole::Unspecified as i32,
    }
}

fn observe_core_state_scoped_request(
    node_id: &str,
    vm_id: &str,
    target_node_id: &str,
    migration_id: &str,
    operation_id: &str,
    role: proto::MigrationRole,
) -> proto::ObserveVmCoreStateRequest {
    let mut request = observe_core_state_request(node_id, vm_id, target_node_id);
    request.staging_migration_id = migration_id.to_owned();
    request.staging_operation_id = operation_id.to_owned();
    request.staging_role = role as i32;
    request
}

async fn observe_core_state(
    server: &AgentServer,
    request: proto::ObserveVmCoreStateRequest,
) -> Result<proto::ObserveVmCoreStateResponse, Status> {
    proto::lifecycle_service_server::LifecycleService::observe_vm_core_state(
        server,
        Request::new(request),
    )
    .await
    .map(tonic::Response::into_inner)
}

fn staged_destination_definition(vm_id: &str) -> cellhv_core_types::VmDefinition {
    cellhv_core_types::VmDefinition {
        balloon: None,
        id: cellhv_core_types::VmId::new(vm_id).unwrap(),
        display_name: None,
        description: None,
        labels: std::collections::BTreeMap::new(),
        name: format!("{vm_id}-guest"),
        boot: cellhv_core_types::BootSpec::new("/kernel").unwrap(),
        compute: cellhv_core_types::ComputeSpec::new(2, 1024).unwrap(),
        storage: vec![cellhv_core_types::StorageAttachmentRef {
            attachment_id: "vol-0".to_owned(),
            storage_ref: "vol-0".to_owned(),
            read_only: false,
            size_bytes: None,
            seed_from: None,
            backend_class: Some("nfs".to_owned()),
            nfs_mount_path: Some("/mnt/chv-shared".to_owned()),
            nfs_fsid: Some("0x5f3a1c2b0000000a".to_owned()),
            image_type: Some("raw".to_owned()),
            migratable: Some(true),
            direct: Some(true),
            locator: None,
            qos: None,
        }],
        networks: vec![],
        requested_power_state: cellhv_core_types::RequestedPowerState::Stopped,
        observed_power_state: cellhv_core_types::ObservedPowerState::Unknown,
        resource_version: cellhv_core_types::ResourceVersion::ONE,
        cloud_init_userdata: None,
        hypervisor_tuning: Some(cellhv_core_types::HypervisorTuning {
            memory_shared: Some(true),
            ..cellhv_core_types::HypervisorTuning::default()
        }),
        vsock: None,
        platform: None,
        media: Vec::new(),
        boot_order: Vec::new(),
    }
}

#[tokio::test]
async fn observe_vm_core_state_is_identity_bound_read_only_and_reports_typed_states() {
    let (server, authority, _dir, join) = shim_server().await;

    // Identity binding precedes payload parsing: a misaddressed request with
    // an unsafe vm_id is IDENTITY_MISMATCH, not InvalidArgument.
    let wrong_node = observe_core_state(
        &server,
        observe_core_state_request("node-2", "bad/vm id", "node-2"),
    )
    .await
    .unwrap();
    assert_eq!(
        wrong_node.status,
        proto::ObserveVmCoreStateStatus::IdentityMismatch as i32
    );
    assert_eq!(wrong_node.node_id, "node-1");
    assert_eq!(wrong_node.resource_version, 0);
    assert!(wrong_node.observed_at_ms > 0);
    let wrong_target = observe_core_state(
        &server,
        observe_core_state_request("node-1", "vm-observe-wrong-target", "node-2"),
    )
    .await
    .unwrap();
    assert_eq!(
        wrong_target.status,
        proto::ObserveVmCoreStateStatus::IdentityMismatch as i32
    );

    // Absent VM: typed ABSENT with zero version and no power state.
    let absent = observe_core_state(
        &server,
        observe_core_state_request("node-1", "vm-observe-absent", "node-1"),
    )
    .await
    .unwrap();
    assert_eq!(absent.meta.as_ref().unwrap().status, "ok");
    assert_eq!(
        absent.meta.as_ref().unwrap().operation_id,
        "op-observe-core-state"
    );
    assert_eq!(absent.vm_id, "vm-observe-absent");
    assert_eq!(
        absent.status,
        proto::ObserveVmCoreStateStatus::Absent as i32
    );
    assert_eq!(absent.resource_version, 0);
    assert!(absent.requested_power_state.is_empty());
    assert!(absent.observed_power_state.is_empty());
    assert!(absent.observed_at_ms > 0);

    // Found live VM: positive resource version, requested/observed power,
    // and no definition payload or secrets in the wire response.
    let found_version = ensure_status_vm(&authority, "vm-observe-found", true).await;
    let vm_id = cellhv_core_types::VmId::new("vm-observe-found").unwrap();
    let before = authority.vm(vm_id.clone()).await.unwrap();
    let found = observe_core_state(
        &server,
        observe_core_state_request("node-1", "vm-observe-found", "node-1"),
    )
    .await
    .unwrap();
    assert_eq!(found.status, proto::ObserveVmCoreStateStatus::Found as i32);
    assert_eq!(found.resource_version, found_version.get());
    assert_eq!(found.requested_power_state, "running");
    assert_eq!(found.observed_power_state, "running");
    let after = authority.vm(vm_id).await.unwrap();
    assert_eq!(before, after, "observation must not mutate the VM row");

    // Staged destination cleanup leaves a clean staging tombstone: positive
    // version for CLEAN_STAGING_TOMBSTONE, never a live FOUND row.
    let tomb_vm = "vm-observe-tombstone";
    let tomb_vm_id = cellhv_core_types::VmId::new(tomb_vm).unwrap();
    let migration_id = cellhv_core_types::MigrationId::new("mig-observe-tomb").unwrap();
    let op_id = cellhv_core_types::migration_operation_id(
        &migration_id,
        cellhv_core_types::MigrationRole::Destination,
    )
    .unwrap();
    authority
        .submit(cellhv_core_operations::SubmitMutation {
            operation_id: op_id.clone(),
            idempotency_scope: format!("observe-tests/{tomb_vm}"),
            idempotency_key: cellhv_core_types::IdempotencyKey::new(format!(
                "observe-tomb-{tomb_vm}"
            ))
            .unwrap(),
            expected_vm_version: Some(cellhv_core_types::ResourceVersion::ONE),
            metadata: cellhv_core_types::OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "op-observe-tombstone-migrate".to_owned(),
                request_unix_ms: 1,
                legacy_generation: None,
            },
            command: cellhv_core_operations::MutationCommand::MigrateVm {
                migration_id: migration_id.clone(),
                vm_id: tomb_vm_id.clone(),
                role: cellhv_core_types::MigrationRole::Destination,
                peer_node_id: cellhv_core_types::HostId::new("peer-node-2").unwrap(),
                mode: cellhv_core_types::MigrationMode::SharedStorageMemory,
                expected_placement_generation: cellhv_core_types::ResourceVersion::new(3).unwrap(),
                handoff_epoch: cellhv_core_types::ResourceVersion::new(4).unwrap(),
                receiver_url: "tcp://10.0.0.2:49152".to_owned(),
                destination_vm_definition: Some(staged_destination_definition(tomb_vm)),
                downtime_ms: None,
                timeout_s: None,
                timeout_strategy: None,
                connections: None,
                stream_security: 0,
                migration_tls_ca_sha256: String::new(),
            },
        })
        .await
        .unwrap();
    let _token = claim_status_row(&authority, &op_id, "attempt-observe-tomb").await;
    authority
        .cleanup_migration_destination_staging(migration_id.clone(), op_id.clone())
        .await
        .unwrap();
    let unscoped_tombstone = observe_core_state(
        &server,
        observe_core_state_request("node-1", tomb_vm, "node-1"),
    )
    .await
    .unwrap();
    assert_eq!(
        unscoped_tombstone.status,
        proto::ObserveVmCoreStateStatus::Found as i32,
        "missing tombstone provenance must never certify a clean staging tombstone"
    );
    assert!(unscoped_tombstone.staging_migration_id.is_empty());
    assert!(unscoped_tombstone.staging_operation_id.is_empty());
    assert_eq!(
        unscoped_tombstone.staging_role,
        proto::MigrationRole::Unspecified as i32
    );

    let exact = observe_core_state(
        &server,
        observe_core_state_scoped_request(
            "node-1",
            tomb_vm,
            "node-1",
            migration_id.as_str(),
            op_id.as_str(),
            proto::MigrationRole::Destination,
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        exact.status,
        proto::ObserveVmCoreStateStatus::CleanStagingTombstone as i32
    );
    assert_eq!(exact.resource_version, 2);
    assert_eq!(exact.staging_migration_id, migration_id.as_str());
    assert_eq!(exact.staging_operation_id, op_id.as_str());
    assert_eq!(exact.staging_role, proto::MigrationRole::Destination as i32);

    let foreign_migration =
        cellhv_core_types::MigrationId::new("mig-observe-tomb-foreign").unwrap();
    let foreign_op = cellhv_core_types::migration_operation_id(
        &foreign_migration,
        cellhv_core_types::MigrationRole::Destination,
    )
    .unwrap();
    let foreign = observe_core_state(
        &server,
        observe_core_state_scoped_request(
            "node-1",
            tomb_vm,
            "node-1",
            foreign_migration.as_str(),
            foreign_op.as_str(),
            proto::MigrationRole::Destination,
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        foreign.status,
        proto::ObserveVmCoreStateStatus::Found as i32,
        "a tombstone owned by another migration must be reported as ordinary Found"
    );
    assert!(foreign.staging_migration_id.is_empty());
    assert!(foreign.staging_operation_id.is_empty());

    let wrong_operation = cellhv_core_types::migration_operation_id(
        &migration_id,
        cellhv_core_types::MigrationRole::Source,
    )
    .unwrap();
    let mismatched_operation = observe_core_state(
        &server,
        observe_core_state_scoped_request(
            "node-1",
            tomb_vm,
            "node-1",
            migration_id.as_str(),
            wrong_operation.as_str(),
            proto::MigrationRole::Destination,
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        mismatched_operation.status,
        proto::ObserveVmCoreStateStatus::Found as i32
    );
    let mismatched_role = observe_core_state(
        &server,
        observe_core_state_scoped_request(
            "node-1",
            tomb_vm,
            "node-1",
            migration_id.as_str(),
            op_id.as_str(),
            proto::MigrationRole::Source,
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        mismatched_role.status,
        proto::ObserveVmCoreStateStatus::Found as i32
    );

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn observe_vm_core_state_reports_observation_unsupported_without_authority() {
    let legacy_no_authority = test_server().with_authority_mode(AgentAuthorityMode::Legacy);
    let response = observe_core_state(
        &legacy_no_authority,
        observe_core_state_request("node-1", "vm-legacy", "node-1"),
    )
    .await
    .unwrap();
    assert_eq!(
        response.status,
        proto::ObserveVmCoreStateStatus::ObservationUnsupported as i32
    );
    assert_eq!(response.resource_version, 0);
    assert!(response
        .meta
        .as_ref()
        .is_some_and(|meta| meta.status == "ok"));

    let core_without_authority = test_server();
    let response = observe_core_state(
        &core_without_authority,
        observe_core_state_request("node-1", "vm-bootstrap", "node-1"),
    )
    .await
    .unwrap();
    assert_eq!(
        response.status,
        proto::ObserveVmCoreStateStatus::ObservationUnsupported as i32
    );

    let (legacy_with_authority, authority, _dir, join) = shim_server().await;
    let legacy_with_authority =
        legacy_with_authority.with_authority_mode(AgentAuthorityMode::Legacy);
    let error = observe_core_state(
        &legacy_with_authority,
        observe_core_state_request("node-1", "vm-mismatch-mode", "node-1"),
    )
    .await
    .expect_err("legacy routing with attached Core authority must fail closed");
    assert_eq!(error.code(), tonic::Code::FailedPrecondition);
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

#[tokio::test]
async fn migration_status_observation_is_identity_bound_and_exposes_durable_markers() {
    let (server, authority, _dir, join) = shim_server().await;
    let node = "node-1";
    let source_version = ensure_status_vm(&authority, "vm-mig-obs", true).await;
    let op_id = submit_migration_status_row(
        &authority,
        node,
        proto::CoreOperationKind::MigrateVmSource,
        "vm-mig-obs",
        "op-mig-obs",
        3,
        "mig-obs",
        proto::MigrationRole::Source,
        source_version,
    )
    .await;
    let token = claim_status_row(&authority, &op_id, "attempt-mig-obs").await;
    let migration_id = cellhv_core_types::MigrationId::new("mig-obs").unwrap();
    authority
        .record_migration_source_intent(migration_id.clone(), op_id.clone(), Some(token))
        .await
        .unwrap();
    let cancel_id = cellhv_core_types::migration_cancel_operation_id(
        &migration_id,
        cellhv_core_types::MigrationRole::Source,
    )
    .unwrap();
    submit_status_row_raw(
        &authority,
        cancel_id,
        cellhv_core_operations::MutationCommand::CancelMigration {
            migration_id: migration_id.clone(),
            vm_id: cellhv_core_types::VmId::new("vm-mig-obs").unwrap(),
            target_role: cellhv_core_types::MigrationRole::Source,
            target_operation_id: op_id.clone(),
            expected_placement_generation: cellhv_core_types::ResourceVersion::new(3).unwrap(),
            handoff_epoch: cellhv_core_types::ResourceVersion::new(4).unwrap(),
        },
        Some(source_version),
        "op-mig-obs-cancel",
        Some(5),
        "mig-obs-cancel",
    )
    .await;

    let response = observe_core_status(
        &server,
        core_migration_status_request(
            "op-mig-obs",
            proto::CoreOperationKind::MigrateVmSource,
            "vm-mig-obs",
            3,
            "mig-obs",
            proto::MigrationRole::Source,
        ),
    )
    .await
    .unwrap();
    let migration = response.migration.as_ref().expect("migration observation");
    assert_eq!(
        migration.state,
        proto::MigrationObservationState::Available as i32
    );
    assert_eq!(migration.migration_id, "mig-obs");
    assert_eq!(migration.role, proto::MigrationRole::Source as i32);
    assert_eq!(migration.core_operation_id, "migration:mig-obs:source");
    assert_eq!(migration.vm_id, "vm-mig-obs");
    assert!(migration.active);
    assert!(!migration.terminal);
    assert!(!migration.intent_recorded_at.is_empty());
    assert_eq!(migration.cancellations.len(), 1);
    assert_eq!(
        migration.cancellations[0].target_role,
        proto::MigrationRole::Source as i32
    );
    assert_eq!(
        migration.cancellations[0].target_operation_id,
        "migration:mig-obs:source"
    );
    assert!(migration.cancellations[0].consumed_at.is_empty());
    let fence = migration.start_fence.as_ref().expect("start fence");
    assert_eq!(fence.migration_id, "mig-obs");
    assert_eq!(fence.role, proto::MigrationRole::Source as i32);
    assert_eq!(fence.operation_id, "migration:mig-obs:source");

    // Missing durable migration record is NOT_FOUND, distinct from an
    // available record and never a transport failure.
    let missing = observe_core_status(
        &server,
        core_migration_status_request(
            "op-mig-missing",
            proto::CoreOperationKind::MigrateVmSource,
            "vm-mig-obs",
            3,
            "mig-missing",
            proto::MigrationRole::Source,
        ),
    )
    .await
    .unwrap();
    let missing_migration = missing.migration.expect("migration observation");
    assert_eq!(
        missing_migration.state,
        proto::MigrationObservationState::NotFound as i32
    );

    // Wrong subject identity strips durable markers and reports
    // IDENTITY_MISMATCH on both views.
    let subject_mismatch = observe_core_status(
        &server,
        core_migration_status_request(
            "op-mig-obs",
            proto::CoreOperationKind::MigrateVmSource,
            "vm-other",
            3,
            "mig-obs",
            proto::MigrationRole::Source,
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        observed_operation(subject_mismatch.clone()).state,
        proto::CoreOperationState::IdentityMismatch as i32
    );
    let mismatch = subject_mismatch.migration.expect("migration observation");
    assert_eq!(
        mismatch.state,
        proto::MigrationObservationState::IdentityMismatch as i32
    );
    assert!(mismatch.local_phase.is_empty());
    assert!(mismatch.cancellations.is_empty());
    assert!(mismatch.start_fence.is_none());

    // Cancel status for the source target role observes the same durable
    // source record and its cancellation marker.
    let cancel_status = observe_core_status(
        &server,
        core_migration_status_request(
            "op-mig-obs-cancel",
            proto::CoreOperationKind::CancelMigration,
            "vm-mig-obs",
            5,
            "mig-obs",
            proto::MigrationRole::Source,
        ),
    )
    .await
    .unwrap();
    let cancel_observation = cancel_status.migration.expect("migration observation");
    assert_eq!(
        cancel_observation.state,
        proto::MigrationObservationState::Available as i32
    );
    assert_eq!(cancel_observation.cancellations.len(), 1);

    // A role with no durable migration record is NOT_FOUND.
    let absent_role = observe_core_status(
        &server,
        core_migration_status_request(
            "op-mig-obs-dst",
            proto::CoreOperationKind::MigrateVmDestination,
            "vm-mig-obs",
            3,
            "mig-obs",
            proto::MigrationRole::Destination,
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        absent_role.migration.expect("migration observation").state,
        proto::MigrationObservationState::NotFound as i32
    );

    authority.shutdown().await.unwrap();
    join.join().await.unwrap();

    // A node without Core authority answers typed LEGACY_UNSUPPORTED, not
    // a transport error, for migration status observation.
    let legacy = test_server().with_authority_mode(AgentAuthorityMode::Legacy);
    let legacy_response = observe_core_status(
        &legacy,
        core_migration_status_request(
            "op-mig-obs",
            proto::CoreOperationKind::MigrateVmSource,
            "vm-mig-obs",
            3,
            "mig-obs",
            proto::MigrationRole::Source,
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        legacy_response
            .migration
            .expect("migration observation")
            .state,
        proto::MigrationObservationState::LegacyUnsupported as i32
    );
}

// #1208: agent ImageService relay validation and truthful failures.
// ---------------------------------------------------------------------

struct QueuedImageDecoder {
    messages: std::collections::VecDeque<Result<proto::ImageUploadRequest, Status>>,
}

impl tonic::codec::Decoder for QueuedImageDecoder {
    type Item = proto::ImageUploadRequest;
    type Error = Status;

    fn decode(
        &mut self,
        _src: &mut tonic::codec::DecodeBuf<'_>,
    ) -> Result<Option<Self::Item>, Self::Error> {
        match self.messages.pop_front() {
            Some(Ok(message)) => Ok(Some(message)),
            Some(Err(status)) => Err(status),
            None => Ok(None),
        }
    }
}

fn inbound_image_stream_results(
    messages: Vec<Result<proto::ImageUploadRequest, Status>>,
) -> tonic::Streaming<proto::ImageUploadRequest> {
    let mut framed = Vec::new();
    for _ in &messages {
        framed.extend_from_slice(&[0u8; 5]);
    }
    tonic::Streaming::new_request(
        QueuedImageDecoder {
            messages: messages.into(),
        },
        http_body_util::Full::new(tonic::codegen::Bytes::from(framed)),
        None,
        None,
    )
}

fn inbound_image_stream(
    messages: Vec<proto::ImageUploadRequest>,
) -> tonic::Streaming<proto::ImageUploadRequest> {
    inbound_image_stream_results(messages.into_iter().map(Ok).collect())
}

fn image_upload_start(
    target_node_id: &str,
    node_id: &str,
    format: &str,
) -> proto::ImageUploadRequest {
    proto::ImageUploadRequest {
        payload: Some(proto::image_upload_request::Payload::Start(
            proto::ImageUploadStart {
                meta: Some(proto::RequestMeta {
                    operation_id: "op-image-1".to_string(),
                    requested_by: "cp".to_string(),
                    target_node_id: target_node_id.to_string(),
                    desired_state_version: String::new(),
                    request_unix_ms: 0,
                }),
                node_id: node_id.to_string(),
                image_id: "img-1".to_string(),
                format: format.to_string(),
                expected_size_bytes: 64,
                expected_sha256: String::new(),
            },
        )),
    }
}

#[tokio::test]
async fn image_import_rejects_wrong_message_wrong_node_and_target_mismatch() {
    let server = test_server();

    let err = proto::image_service_server::ImageService::import_image(
        &server,
        Request::new(inbound_image_stream(vec![proto::ImageUploadRequest {
            payload: Some(proto::image_upload_request::Payload::Chunk(vec![1, 2])),
        }])),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code(), tonic::Code::InvalidArgument);

    let err = proto::image_service_server::ImageService::import_image(
        &server,
        Request::new(inbound_image_stream(vec![image_upload_start(
            "node-1", "node-1", "qcow2",
        )])),
    )
    .await;
    // valid local request proceeds to stord connect; no stord socket in
    // test -> in-band/tranport failure, never a false success.
    match err {
        Ok(response) => assert_ne!(
            response.into_inner().result.unwrap().status,
            chv_common::ACK_STATUS_OK
        ),
        Err(status) => assert_eq!(status.code(), tonic::Code::Unavailable),
    }

    // node_id / meta.target_node_id mismatch is rejected structurally.
    let err = proto::image_service_server::ImageService::import_image(
        &server,
        Request::new(inbound_image_stream(vec![image_upload_start(
            "node-2", "node-1", "qcow2",
        )])),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code(), tonic::Code::InvalidArgument);

    // A structurally matched request addressed to another node is an
    // authorization refusal, caught before any stord connection.
    let err = proto::image_service_server::ImageService::import_image(
        &server,
        Request::new(inbound_image_stream(vec![image_upload_start(
            "node-2", "node-2", "qcow2",
        )])),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code(), tonic::Code::PermissionDenied);
}

#[tokio::test]
async fn image_import_and_delete_refuse_non_local_backend_and_bad_format_in_band() {
    let mut server = test_server();
    server.stord_backend.backend_class = "ceph".to_string();
    let response = proto::image_service_server::ImageService::import_image(
        &server,
        Request::new(inbound_image_stream(vec![image_upload_start(
            "node-1", "node-1", "qcow2",
        )])),
    )
    .await
    .unwrap()
    .into_inner();
    let result = response.result.expect("result meta");
    assert_eq!(result.status, chv_common::ACK_STATUS_FAILED);
    assert_eq!(result.error_code, "IMAGE_LOCAL_BACKEND_REQUIRED");

    let delete_response = proto::image_service_server::ImageService::delete_image(
        &server,
        Request::new(proto::ImageDeleteRequest {
            meta: Some(proto::RequestMeta {
                operation_id: "op-del-1".into(),
                requested_by: "cp".into(),
                target_node_id: "node-1".into(),
                desired_state_version: String::new(),
                request_unix_ms: 0,
            }),
            node_id: "node-1".into(),
            image_id: "img-1".into(),
        }),
    )
    .await
    .unwrap()
    .into_inner();
    assert_eq!(
        delete_response.result.unwrap().error_code,
        "IMAGE_LOCAL_BACKEND_REQUIRED"
    );

    let server = test_server();
    let response = proto::image_service_server::ImageService::import_image(
        &server,
        Request::new(inbound_image_stream(vec![image_upload_start(
            "node-1", "node-1", "raw",
        )])),
    )
    .await
    .unwrap()
    .into_inner();
    let result = response.result.expect("result meta");
    assert_eq!(result.status, chv_common::ACK_STATUS_FAILED);
    assert!(result.human_summary.contains("qcow2"), "{result:?}");
    let err = proto::image_service_server::ImageService::import_image(
        &server,
        Request::new(inbound_image_stream(vec![proto::ImageUploadRequest {
            payload: Some(proto::image_upload_request::Payload::Start(
                proto::ImageUploadStart {
                    meta: None,
                    node_id: "node-1".into(),
                    image_id: "img-1".into(),
                    format: "qcow2".into(),
                    expected_size_bytes: 64,
                    expected_sha256: String::new(),
                },
            )),
        }])),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code(), tonic::Code::InvalidArgument);
}

async fn image_upload_test_server_with_permissive_stord() -> (
    AgentServer,
    Arc<std::sync::Mutex<Vec<String>>>,
    tempfile::TempDir,
) {
    let dir = tempfile::tempdir().unwrap();
    let stord_socket = dir.path().join("stord.sock");
    let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mock = MockStord {
        image_upload_permissive: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        image_upload_observed: observed.clone(),
        ..Default::default()
    };
    let uds = tokio::net::UnixListener::bind(&stord_socket).unwrap();
    tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(
                chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                    mock,
                ),
            )
            .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
            .await
            .ok();
    });
    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let mock_ch = Arc::new(MockCloudHypervisorAdapter::default());
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        VmRuntime::new(mock_ch),
        stord_socket,
        dir.path().join("nwd.sock"),
        None,
        dir.path().to_path_buf(),
    );
    (server, observed, dir)
}

fn image_chunk(bytes: &[u8]) -> proto::ImageUploadRequest {
    proto::ImageUploadRequest {
        payload: Some(proto::image_upload_request::Payload::Chunk(bytes.to_vec())),
    }
}

fn image_finish(total: u64) -> proto::ImageUploadRequest {
    proto::ImageUploadRequest {
        payload: Some(proto::image_upload_request::Payload::Finish(
            proto::ImageUploadFinish {
                total_size_bytes: total,
            },
        )),
    }
}

#[tokio::test]
async fn image_import_relay_drains_after_finish_and_rejects_trailing_messages() {
    let (server, observed, _dir) = image_upload_test_server_with_permissive_stord().await;

    // Baseline well-formed stream succeeds through the permissive peer.
    let ok = proto::image_service_server::ImageService::import_image(
        &server,
        Request::new(inbound_image_stream(vec![
            image_upload_start("node-1", "node-1", "qcow2"),
            image_chunk(b"QFI\xfb"),
            image_finish(64),
        ])),
    )
    .await
    .expect("well-formed stream should not fail")
    .into_inner();
    assert_eq!(
        ok.result.expect("result meta").status,
        chv_common::ACK_STATUS_OK
    );
    assert_eq!(
        observed.lock().unwrap().as_slice(),
        &["start", "chunk", "finish"]
    );

    let cases: Vec<(&str, Vec<Result<proto::ImageUploadRequest, Status>>)> = vec![
        (
            "trailing chunk",
            vec![
                Ok(image_upload_start("node-1", "node-1", "qcow2")),
                Ok(image_chunk(b"QFI\xfb")),
                Ok(image_finish(64)),
                Ok(image_chunk(b"x")),
            ],
        ),
        (
            "duplicate finish",
            vec![
                Ok(image_upload_start("node-1", "node-1", "qcow2")),
                Ok(image_chunk(b"QFI\xfb")),
                Ok(image_finish(64)),
                Ok(image_finish(64)),
            ],
        ),
        (
            "trailing start",
            vec![
                Ok(image_upload_start("node-1", "node-1", "qcow2")),
                Ok(image_chunk(b"QFI\xfb")),
                Ok(image_finish(64)),
                Ok(image_upload_start("node-1", "node-1", "qcow2")),
            ],
        ),
        (
            "stream error after finish",
            vec![
                Ok(image_upload_start("node-1", "node-1", "qcow2")),
                Ok(image_chunk(b"QFI\xfb")),
                Ok(image_finish(64)),
                Err(Status::cancelled("upstream broke after finish")),
            ],
        ),
    ];
    for (name, messages) in cases {
        let response = proto::image_service_server::ImageService::import_image(
            &server,
            Request::new(inbound_image_stream_results(messages)),
        )
        .await;
        let failed = match response {
            Ok(resp) => {
                let result = resp.into_inner().result.expect("result meta");
                assert_ne!(
                    result.status,
                    chv_common::ACK_STATUS_OK,
                    "{name}: over-permissive stord success must be rejected"
                );
                assert!(!result.error_code.is_empty(), "{name}: typed error code");
                true
            }
            Err(status) => {
                assert_eq!(status.code(), tonic::Code::InvalidArgument, "{name}");
                true
            }
        };
        assert!(failed, "{name} must be rejected");
    }
}

#[tokio::test]
async fn image_delete_rejects_target_mismatch_and_wrong_node() {
    let server = test_server();
    let meta = |target: &str| {
        Some(proto::RequestMeta {
            operation_id: "op-del-1".into(),
            requested_by: "cp".into(),
            target_node_id: target.into(),
            desired_state_version: String::new(),
            request_unix_ms: 0,
        })
    };
    let err = proto::image_service_server::ImageService::delete_image(
        &server,
        Request::new(proto::ImageDeleteRequest {
            meta: meta("node-2"),
            node_id: "node-1".into(),
            image_id: "img-1".into(),
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code(), tonic::Code::InvalidArgument);

    let err = proto::image_service_server::ImageService::delete_image(
        &server,
        Request::new(proto::ImageDeleteRequest {
            meta: meta("node-2"),
            node_id: "node-2".into(),
            image_id: "img-1".into(),
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code(), tonic::Code::PermissionDenied);

    let err = proto::image_service_server::ImageService::delete_image(
        &server,
        Request::new(proto::ImageDeleteRequest {
            meta: None,
            node_id: "node-1".into(),
            image_id: "img-1".into(),
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code(), tonic::Code::InvalidArgument);
}

// -----------------------------------------------------------------
// #1348: gRPC ConsoleService over the existing UDS/mTLS listener.
// -----------------------------------------------------------------

const TEST_CONSOLE_SECRET: &str = "test-console-secret-0123456789abcdef";

fn console_test_auth() -> AgentAuth {
    AgentAuth::new(
        TEST_AGENT_TOKEN,
        false,
        vec![nix::unistd::geteuid().as_raw()],
    )
}

fn console_test_verifier() -> chv_common::ConsoleTicketVerifier {
    chv_common::ConsoleTicketVerifier::legacy_hs256(TEST_CONSOLE_SECRET, "node-1")
        .expect("valid test verifier")
}

fn console_test_signer() -> chv_common::ConsoleTicketSigner {
    chv_common::ConsoleTicketSigner::legacy_hs256(TEST_CONSOLE_SECRET).expect("valid test signer")
}

fn console_test_server(
    adapter: Arc<dyn chv_agent_runtime_ch::CloudHypervisorAdapter>,
    runtime_dir: std::path::PathBuf,
) -> AgentServer {
    let mut cache = NodeCache::new("node-1");
    cache.node_state = crate::state_machine::NodeState::TenantReady
        .as_str()
        .to_string();
    cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
    let vm_runtime = VmRuntime::new(adapter);
    let console = crate::console_server::ConsoleServer::new(
        vm_runtime.clone(),
        console_test_verifier(),
        runtime_dir.clone(),
    );
    AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(cache)),
        vm_runtime,
        std::path::PathBuf::from("/run/chv/stord/api.sock"),
        std::path::PathBuf::from("/run/chv/nwd/api.sock"),
        None,
        runtime_dir,
    )
    .with_agent_auth(console_test_auth())
    .with_console_server(console)
}

async fn connect_console_uds(
    socket: &std::path::Path,
) -> proto::console_service_client::ConsoleServiceClient<tonic::transport::Channel> {
    let path = socket.to_path_buf();
    let channel = tonic::transport::Endpoint::try_from("http://[::]:50051")
        .expect("endpoint")
        .connect_with_connector(tower::service_fn(move |_| {
            let path = path.clone();
            async move {
                tokio::net::UnixStream::connect(path)
                    .await
                    .map(hyper_util::rt::TokioIo::new)
            }
        }))
        .await
        .expect("connect console client to agent");
    proto::console_service_client::ConsoleServiceClient::new(channel)
}

async fn connect_console_tcp(
    addr: SocketAddr,
    tls: tonic::transport::ClientTlsConfig,
) -> proto::console_service_client::ConsoleServiceClient<tonic::transport::Channel> {
    let channel =
        tonic::transport::Endpoint::try_from(format!("https://localhost:{}", addr.port()))
            .expect("endpoint")
            .tls_config(tls)
            .expect("client TLS config")
            .connect()
            .await
            .expect("mTLS connect");
    proto::console_service_client::ConsoleServiceClient::new(channel)
}

fn console_log_request(vm_id: &str, ticket: &str) -> proto::ReadBootLogRequest {
    proto::ReadBootLogRequest {
        meta: Some(test_meta("1")),
        node_id: "node-1".to_string(),
        vm_id: vm_id.to_string(),
        ticket: ticket.to_string(),
        max_bytes: 0,
        max_lines: 0,
    }
}

fn refusal_code_of(status: &tonic::Status) -> Option<&str> {
    status
        .metadata()
        .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
        .and_then(|value| value.to_str().ok())
}

async fn spawn_console_uds_server(server: AgentServer) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("agent.sock");
    let serving = server;
    let server_socket = socket.clone();
    tokio::spawn(async move {
        let _ = serving.serve_unix(&server_socket).await;
    });
    for _ in 0..100 {
        if socket.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(socket.exists(), "agent socket was not bound");
    (dir, socket)
}

fn write_test_boot_log(runtime_dir: &std::path::Path, vm_id: &str, content: &str) {
    let vm_dir = runtime_dir.join("vms").join(vm_id);
    std::fs::create_dir_all(&vm_dir).expect("create vm dir");
    std::fs::write(vm_dir.join("console.log"), content).expect("write boot log");
}

async fn exercise_read_boot_log(
    client: &mut proto::console_service_client::ConsoleServiceClient<tonic::transport::Channel>,
) {
    let signer = console_test_signer();
    let ticket = signer
        .mint("vm-1", "admin", "node-1", chv_common::CONSOLE_LOG_AUDIENCE)
        .expect("mint log ticket");
    let response = client
        .read_boot_log(with_token(
            console_log_request("vm-1", &ticket),
            TEST_AGENT_TOKEN,
        ))
        .await
        .expect("boot-log read over console service")
        .into_inner();
    assert_eq!(response.vm_id, "vm-1");
    assert_eq!(response.content, "line-1\nline-2\nline-3");
    assert_eq!(response.lines, 3);
    assert!(response.log_present);
    assert!(!response.truncated_bytes && !response.truncated_lines);

    // Replay of the same single-use ticket fails closed.
    let replay = client
        .read_boot_log(with_token(
            console_log_request("vm-1", &ticket),
            TEST_AGENT_TOKEN,
        ))
        .await
        .expect_err("replayed log ticket must be refused");
    assert_eq!(replay.code(), tonic::Code::Unauthenticated);
    assert_eq!(refusal_code_of(&replay), Some("CONSOLE_TICKET_REPLAYED"));

    // Interactive console audience cannot read boot logs.
    let interactive = signer
        .mint("vm-1", "admin", "node-1", chv_common::CONSOLE_AUDIENCE)
        .expect("mint interactive ticket");
    let wrong_aud = client
        .read_boot_log(with_token(
            console_log_request("vm-1", &interactive),
            TEST_AGENT_TOKEN,
        ))
        .await
        .expect_err("interactive audience must not read boot logs");
    assert_eq!(wrong_aud.code(), tonic::Code::Unauthenticated);
    assert_eq!(refusal_code_of(&wrong_aud), Some("CONSOLE_TICKET_INVALID"));

    // Subject binding is enforced by the agent.
    let subject = signer
        .mint("vm-2", "admin", "node-1", chv_common::CONSOLE_LOG_AUDIENCE)
        .expect("mint subject ticket");
    let wrong_subject = client
        .read_boot_log(with_token(
            console_log_request("vm-1", &subject),
            TEST_AGENT_TOKEN,
        ))
        .await
        .expect_err("subject mismatch must be refused");
    assert_eq!(wrong_subject.code(), tonic::Code::Unauthenticated);

    // Node-bound tickets from another node are refused before IO.
    let cross_node = signer
        .mint("vm-1", "admin", "node-2", chv_common::CONSOLE_LOG_AUDIENCE)
        .expect("mint cross-node ticket");
    let wrong_node = client
        .read_boot_log(with_token(
            console_log_request("vm-1", &cross_node),
            TEST_AGENT_TOKEN,
        ))
        .await
        .expect_err("cross-node ticket must be refused");
    assert_eq!(wrong_node.code(), tonic::Code::Unauthenticated);

    // Request meta target mismatch and capped tail options are typed errors.
    let mut bad_meta = console_log_request(
        "vm-1",
        &signer
            .mint("vm-1", "admin", "node-1", chv_common::CONSOLE_LOG_AUDIENCE)
            .expect("mint meta ticket"),
    );
    bad_meta.meta.as_mut().expect("meta").target_node_id = "node-2".to_string();
    let meta_err = client
        .read_boot_log(with_token(bad_meta, TEST_AGENT_TOKEN))
        .await
        .expect_err("meta target mismatch must fail");
    assert_eq!(meta_err.code(), tonic::Code::InvalidArgument);

    let capped = signer
        .mint("vm-1", "admin", "node-1", chv_common::CONSOLE_LOG_AUDIENCE)
        .expect("mint cap ticket");
    let mut oversized = console_log_request("vm-1", &capped);
    oversized.max_bytes = 256 * 1024 + 1;
    let cap_err = client
        .read_boot_log(with_token(oversized, TEST_AGENT_TOKEN))
        .await
        .expect_err("oversized tail must be refused");
    assert_eq!(cap_err.code(), tonic::Code::InvalidArgument);
    assert_eq!(refusal_code_of(&cap_err), Some("CONSOLE_INVALID_ARGUMENT"));

    // Missing log returns the historic empty-body shape, not an error.
    let missing = signer
        .mint(
            "vm-missing",
            "admin",
            "node-1",
            chv_common::CONSOLE_LOG_AUDIENCE,
        )
        .expect("mint missing ticket");
    let missing_resp = client
        .read_boot_log(with_token(
            console_log_request("vm-missing", &missing),
            TEST_AGENT_TOKEN,
        ))
        .await
        .expect("missing log is empty, not an error")
        .into_inner();
    assert_eq!(missing_resp.vm_id, "vm-missing");
    assert!(missing_resp.content.is_empty());
    assert_eq!(missing_resp.lines, 0);
    assert!(!missing_resp.log_present);

    // The RPC still sits behind the node auth interceptor.
    let no_auth = client
        .read_boot_log(Request::new(console_log_request(
            "vm-1",
            &signer
                .mint("vm-1", "admin", "node-1", chv_common::CONSOLE_LOG_AUDIENCE)
                .expect("mint no-auth ticket"),
        )))
        .await
        .expect_err("missing node token must be rejected");
    assert_eq!(no_auth.code(), tonic::Code::Unauthenticated);
}

#[tokio::test]
async fn console_rpc_without_installed_console_server_is_typed_unavailable() {
    let runtime_dir = tempfile::tempdir().expect("tempdir");
    let vm_runtime = VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default()));
    let server = AgentServer::new(
        Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1"))),
        vm_runtime,
        std::path::PathBuf::from("/run/chv/stord/api.sock"),
        std::path::PathBuf::from("/run/chv/nwd/api.sock"),
        None,
        runtime_dir.path().to_path_buf(),
    );
    let status = <AgentServer as proto::console_service_server::ConsoleService>::read_boot_log(
        &server,
        Request::new(console_log_request("vm-1", "ticket")),
    )
    .await
    .expect_err("console RPC must fail closed without an installed console server");
    assert_eq!(
        refusal_code_of(&status),
        Some("CONSOLE_UNAVAILABLE"),
        "missing console service must return typed CONSOLE_UNAVAILABLE"
    );
}

#[tokio::test]
async fn console_rpc_read_boot_log_parity_over_uds_and_mtls() {
    let runtime_dir = tempfile::tempdir().expect("tempdir");
    write_test_boot_log(runtime_dir.path(), "vm-1", "line-1\nline-2\nline-3");
    let server = console_test_server(
        Arc::new(MockCloudHypervisorAdapter::default()),
        runtime_dir.path().to_path_buf(),
    );

    let (_uds_dir, socket) = spawn_console_uds_server(server.clone()).await;
    let mut uds_client = connect_console_uds(&socket).await;

    let pki = TcpTestPki::new();
    let (client_cert, client_key) = pki.client_ca.issue("chv-controlplane-client", false);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral TCP port");
    let addr = listener.local_addr().expect("listener addr");
    let tls = pki.listener_config("chv-controlplane-client");
    let tcp_server = server;
    let tcp_handle = tokio::spawn(async move {
        let _ = tcp_server.serve_tcp_listener(listener, tls).await;
    });
    let mut tcp_client = connect_console_tcp(addr, pki.client_tls(client_cert, client_key)).await;

    exercise_read_boot_log(&mut uds_client).await;
    exercise_read_boot_log(&mut tcp_client).await;
    tcp_handle.abort();
}

struct ConsoleAttachHarness {
    server: AgentServer,
    live_tx: tokio::sync::broadcast::Sender<Vec<u8>>,
    subscribed: Arc<tokio::sync::Notify>,
    _runtime_dir: tempfile::TempDir,
}

fn console_attach_harness() -> ConsoleAttachHarness {
    let runtime_dir = tempfile::tempdir().expect("tempdir");
    let (live_tx, _) = tokio::sync::broadcast::channel(8);
    let subscribed = Arc::new(tokio::sync::Notify::new());
    let adapter = Arc::new(crate::console_server::test_support::LagPtyAdapter::new(
        live_tx.clone(),
        subscribed.clone(),
    ));
    let server = console_test_server(adapter, runtime_dir.path().to_path_buf());
    ConsoleAttachHarness {
        server,
        live_tx,
        subscribed,
        _runtime_dir: runtime_dir,
    }
}

fn attach_frame(vm_id: &str, ticket: &str, cols: u32, rows: u32) -> proto::ConsoleClientFrame {
    proto::ConsoleClientFrame {
        frame: Some(proto::console_client_frame::Frame::Attach(
            proto::ConsoleAttach {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                vm_id: vm_id.to_string(),
                ticket: ticket.to_string(),
                cols,
                rows,
            },
        )),
    }
}

async fn exercise_attach_bridge(
    mut client: proto::console_service_client::ConsoleServiceClient<tonic::transport::Channel>,
    harness: &ConsoleAttachHarness,
) {
    let signer = console_test_signer();
    let ticket = signer
        .mint("vm-1", "admin", "node-1", chv_common::CONSOLE_AUDIENCE)
        .expect("mint attach ticket");
    let (input_tx, input_rx) = tokio::sync::mpsc::channel::<proto::ConsoleClientFrame>(8);
    input_tx
        .send(attach_frame("vm-1", &ticket, 80, 24))
        .await
        .expect("queue attach frame");
    let response = client
        .attach_console(with_token(
            tokio_stream::wrappers::ReceiverStream::new(input_rx),
            TEST_AGENT_TOKEN,
        ))
        .await
        .expect("attach stream must be accepted");
    let mut stream = response.into_inner();
    tokio::time::timeout(Duration::from_secs(5), harness.subscribed.notified())
        .await
        .expect("agent subscribed to live PTY feed");

    harness
        .live_tx
        .send(b"hello-console".to_vec())
        .expect("send live PTY output");
    let output = tokio::time::timeout(Duration::from_secs(5), stream.message())
        .await
        .expect("timed out waiting for output")
        .expect("stream transport error")
        .expect("stream ended before output");
    match output.frame {
        Some(proto::console_server_frame::Frame::Output(output)) => {
            assert_eq!(output.data, b"hello-console");
        }
        other => panic!("expected output frame, got {other:?}"),
    }

    input_tx
        .send(proto::ConsoleClientFrame {
            frame: Some(proto::console_client_frame::Frame::Resize(
                proto::ConsoleResize {
                    cols: 120,
                    rows: 40,
                },
            )),
        })
        .await
        .expect("queue resize");
    input_tx
        .send(proto::ConsoleClientFrame {
            frame: Some(proto::console_client_frame::Frame::Input(b"id\n".to_vec())),
        })
        .await
        .expect("queue input");
    drop(input_tx);

    let closed = loop {
        let frame = tokio::time::timeout(Duration::from_secs(5), stream.message())
            .await
            .expect("timed out waiting for close")
            .expect("stream transport error")
            .expect("stream ended without close frame");
        if let Some(proto::console_server_frame::Frame::Closed(closed)) = frame.frame {
            break closed;
        }
    };
    assert_eq!(closed.code, "CLIENT_CLOSED");

    // A fresh ticket on the same VM is refused by the per-VM attach rate
    // limiter while the cooldown window is open.
    let fresh = signer
        .mint("vm-1", "admin", "node-1", chv_common::CONSOLE_AUDIENCE)
        .expect("mint fresh ticket");
    let (tx2, rx2) = tokio::sync::mpsc::channel::<proto::ConsoleClientFrame>(8);
    tx2.send(attach_frame("vm-1", &fresh, 0, 0))
        .await
        .expect("queue second attach");
    let limited = client
        .attach_console(with_token(
            tokio_stream::wrappers::ReceiverStream::new(rx2),
            TEST_AGENT_TOKEN,
        ))
        .await
        .expect_err("immediate reattach must be rate limited");
    assert_eq!(limited.code(), tonic::Code::ResourceExhausted);
    assert_eq!(refusal_code_of(&limited), Some("CONSOLE_RATE_LIMITED"));

    // Frame cap is enforced by the shared session core over gRPC.
    let oversized_ticket = signer
        .mint("vm-2", "admin", "node-1", chv_common::CONSOLE_AUDIENCE)
        .expect("mint vm-2 ticket");
    let (tx3, rx3) = tokio::sync::mpsc::channel::<proto::ConsoleClientFrame>(8);
    tx3.send(attach_frame("vm-2", &oversized_ticket, 0, 0))
        .await
        .expect("queue vm-2 attach");
    let mut oversized_stream = client
        .attach_console(with_token(
            tokio_stream::wrappers::ReceiverStream::new(rx3),
            TEST_AGENT_TOKEN,
        ))
        .await
        .expect("vm-2 attach must be accepted")
        .into_inner();
    tx3.send(proto::ConsoleClientFrame {
        frame: Some(proto::console_client_frame::Frame::Input(vec![
            b'x';
            crate::console_server::CONSOLE_MAX_FRAME_BYTES
                + 1
        ])),
    })
    .await
    .expect("queue oversized input");
    let closed = loop {
        let frame = tokio::time::timeout(Duration::from_secs(5), oversized_stream.message())
            .await
            .expect("timed out waiting for oversized close")
            .expect("stream transport error")
            .expect("stream ended without oversized close");
        if let Some(proto::console_server_frame::Frame::Closed(closed)) = frame.frame {
            break closed;
        }
    };
    assert_eq!(closed.code, "FRAME_TOO_LARGE");
}

async fn wait_console_cleanup(
    server: &AgentServer,
    live_tx: &tokio::sync::broadcast::Sender<Vec<u8>>,
) {
    let console = server.console_server().expect("console server").clone();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if console.active_session_count() == 0 && live_tx.receiver_count() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("console session tasks must stop and release their lease");
    assert_eq!(console.active_session_count(), 0);
    assert_eq!(live_tx.receiver_count(), 0);
}

#[tokio::test]
async fn console_rpc_attach_stream_drop_cleans_up_tasks_and_releases_lease() {
    let harness = console_attach_harness();
    let server = harness.server.clone();
    let console = server.console_server().expect("console server").clone();
    let (_uds_dir, socket) = spawn_console_uds_server(server.clone()).await;
    let mut client = connect_console_uds(&socket).await;
    let signer = console_test_signer();
    let ticket = signer
        .mint("vm-1", "admin", "node-1", chv_common::CONSOLE_AUDIENCE)
        .expect("mint attach ticket");
    let (input_tx, input_rx) = tokio::sync::mpsc::channel::<proto::ConsoleClientFrame>(8);
    input_tx
        .send(attach_frame("vm-1", &ticket, 80, 24))
        .await
        .expect("queue attach frame");
    let response = client
        .attach_console(with_token(
            tokio_stream::wrappers::ReceiverStream::new(input_rx),
            TEST_AGENT_TOKEN,
        ))
        .await
        .expect("attach stream must be accepted");
    let stream = response.into_inner();
    tokio::time::timeout(Duration::from_secs(5), harness.subscribed.notified())
        .await
        .expect("agent subscribed to live PTY feed");
    assert_eq!(console.active_session_count(), 1);
    assert_eq!(harness.live_tx.receiver_count(), 1);

    // Drop the response stream mid-session (and the request half, as a
    // vanished client does) so the server's response send fails; the agent
    // must cancel the session and its inner read/write tasks plus the
    // upstream input pump, then release the session lease.
    drop(stream);
    drop(input_tx);
    wait_console_cleanup(&server, &harness.live_tx).await;
}

#[tokio::test]
async fn console_rpc_rejects_invalid_resize_with_typed_code_without_cleanup_leak() {
    for (cols, rows) in [
        (0u32, 24u32),
        (80u32, 0u32),
        (1001u32, 24u32),
        (80u32, 65_535u32),
    ] {
        let harness = console_attach_harness();
        let server = harness.server.clone();
        let console = server.console_server().expect("console server").clone();
        let (_uds_dir, socket) = spawn_console_uds_server(server.clone()).await;
        let mut client = connect_console_uds(&socket).await;
        let signer = console_test_signer();
        let ticket = signer
            .mint("vm-1", "admin", "node-1", chv_common::CONSOLE_AUDIENCE)
            .expect("mint attach ticket");
        let (input_tx, input_rx) = tokio::sync::mpsc::channel::<proto::ConsoleClientFrame>(8);
        input_tx
            .send(attach_frame("vm-1", &ticket, 80, 24))
            .await
            .expect("queue attach frame");
        let mut stream = client
            .attach_console(with_token(
                tokio_stream::wrappers::ReceiverStream::new(input_rx),
                TEST_AGENT_TOKEN,
            ))
            .await
            .expect("attach stream must be accepted")
            .into_inner();
        tokio::time::timeout(Duration::from_secs(5), harness.subscribed.notified())
            .await
            .expect("agent subscribed to live PTY feed");
        input_tx
            .send(proto::ConsoleClientFrame {
                frame: Some(proto::console_client_frame::Frame::Resize(
                    proto::ConsoleResize { cols, rows },
                )),
            })
            .await
            .expect("queue invalid resize");
        let status = tokio::time::timeout(Duration::from_secs(5), stream.message())
            .await
            .expect("timed out waiting for resize refusal")
            .expect_err("invalid resize must terminate the stream with a typed status");
        assert_eq!(
            status.code(),
            tonic::Code::InvalidArgument,
            "cols={cols} rows={rows} status={status:?}"
        );
        assert_eq!(
            refusal_code_of(&status),
            Some("CONSOLE_INVALID_ARGUMENT"),
            "cols={cols} rows={rows} status={status:?}"
        );
        assert!(
            status
                .message()
                .contains("resize dimensions must be 1..=1000"),
            "status={status:?}"
        );
        wait_console_cleanup(&server, &harness.live_tx).await;
        assert_eq!(console.active_session_count(), 0);
        drop(input_tx);
    }
}

#[tokio::test]
async fn console_rpc_attach_bridge_parity_over_uds_and_mtls() {
    let uds_harness = console_attach_harness();
    let server = uds_harness.server.clone();
    let (_uds_dir, socket) = spawn_console_uds_server(server).await;
    let uds_client = connect_console_uds(&socket).await;
    exercise_attach_bridge(uds_client, &uds_harness).await;

    let tcp_harness = console_attach_harness();
    let pki = TcpTestPki::new();
    let (client_cert, client_key) = pki.client_ca.issue("chv-controlplane-client", false);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral TCP port");
    let addr = listener.local_addr().expect("listener addr");
    let tls = pki.listener_config("chv-controlplane-client");
    let tcp_server = tcp_harness.server.clone();
    let tcp_handle = tokio::spawn(async move {
        let _ = tcp_server.serve_tcp_listener(listener, tls).await;
    });
    let tcp_client = connect_console_tcp(addr, pki.client_tls(client_cert, client_key)).await;
    exercise_attach_bridge(tcp_client, &tcp_harness).await;
    tcp_handle.abort();
}

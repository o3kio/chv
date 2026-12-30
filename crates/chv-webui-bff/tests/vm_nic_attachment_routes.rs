#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! Route-level contract tests for B1 (#1201) network attachment mutations:
//! `POST /v1/vms/nics/attach`, `/detach`, and `/replace`.
//!
//! Pins operator/admin authorization, VM ownership, payload validation,
//! truthful accepted task responses, audit recording with resource
//! `"vm"`/id, and typed relay of `Unsupported` as HTTP 501.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use chv_common::SystemClock;
use chv_controlplane_store::{
    AlertRepository, AlertRuleRepository, ApplyRunRepository, BackupRepository,
    DesiredStateRepository, DriftReportRepository, EventRepository, ImageRepository,
    NetworkRepository, NodeRepository, NotificationOutboxRepository, ObservedStateRepository,
    OperationRepository, TopologyRepository,
};
use chv_webui_bff::mutations::{MutationService, VmNicAttachmentRequest};
use chv_webui_bff::{AppState, BffError};
use sqlx::sqlite::SqlitePoolOptions;
use tower::ServiceExt;

#[derive(Clone)]
enum StubOutcome {
    Ok,
    Unsupported,
    BadRequest,
    Conflict,
    /// Simulate another BFF/control-plane allocator winning an id race: the
    /// current request's attachment id is persisted and this dispatch still
    /// returns typed `Conflict`, forcing the bounded re-allocation path.
    ConflictClaimed,
}

struct AttachGate {
    calls: AtomicUsize,
    first_entered: tokio::sync::Notify,
    second_entered: tokio::sync::Notify,
    release_first: tokio::sync::Notify,
}

impl AttachGate {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            first_entered: tokio::sync::Notify::new(),
            second_entered: tokio::sync::Notify::new(),
            release_first: tokio::sync::Notify::new(),
        }
    }
}

struct RecordingMutations {
    calls: Mutex<Vec<String>>,
    outcome: Mutex<StubOutcome>,
    outcome_sequence: Mutex<Vec<StubOutcome>>,
    attach_gate: Mutex<Option<Arc<AttachGate>>>,
    persist_pool: Mutex<Option<sqlx::SqlitePool>>,
}

impl RecordingMutations {
    fn new(outcome: StubOutcome) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            outcome: Mutex::new(outcome),
            outcome_sequence: Mutex::new(Vec::new()),
            attach_gate: Mutex::new(None),
            persist_pool: Mutex::new(None),
        }
    }

    fn set_outcome(&self, outcome: StubOutcome) {
        *self.outcome.lock().unwrap() = outcome;
    }

    fn set_outcome_sequence(&self, outcomes: Vec<StubOutcome>) {
        *self.outcome_sequence.lock().unwrap() = outcomes;
    }

    fn set_persist_pool(&self, pool: sqlx::SqlitePool) {
        *self.persist_pool.lock().unwrap() = Some(pool);
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn configure_attach_persistence(&self, gate: Arc<AttachGate>, pool: sqlx::SqlitePool) {
        *self.attach_gate.lock().unwrap() = Some(gate);
        *self.persist_pool.lock().unwrap() = Some(pool);
    }

    async fn record(
        &self,
        verb: &str,
        request: VmNicAttachmentRequest,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        let vm_id = request.vm_id.clone();
        let attachment_id = request.attachment_id.clone();
        let network_id = request.network_id.clone().unwrap_or_default();
        let mac = request.mac_address.clone().unwrap_or_default();
        let ip = request
            .addressing
            .as_ref()
            .map(|addressing| addressing.ip_address.as_str())
            .unwrap_or_default();
        let cidr = request
            .addressing
            .as_ref()
            .map(|addressing| addressing.cidr.as_str())
            .unwrap_or_default();
        let gateway = request
            .addressing
            .as_ref()
            .map(|addressing| addressing.gateway.as_str())
            .unwrap_or_default();
        let audit_flag = audit.is_some();
        if verb == "attach" {
            let gate = self.attach_gate.lock().unwrap().clone();
            if let Some(gate) = gate {
                if gate.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    gate.first_entered.notify_one();
                    gate.release_first.notified().await;
                } else {
                    gate.second_entered.notify_one();
                }
            }
            let pool = self.persist_pool.lock().unwrap().clone();
            if let Some(pool) = pool {
                let vm_id = request.vm_id.clone();
                let attachment_id = request.attachment_id.clone();
                let network_id = request.network_id.clone().unwrap_or_default();
                let mac = request.mac_address.clone().unwrap_or_default();
                let ip = request
                    .addressing
                    .as_ref()
                    .map(|addressing| addressing.ip_address.clone())
                    .unwrap_or_default();
                sqlx::query(
                    "INSERT INTO vm_nic_desired_state \
                     (nic_id, vm_id, network_id, mac_address, ip_address, nic_model) \
                     VALUES (?, ?, ?, ?, ?, 'virtio') \
                     ON CONFLICT(nic_id) DO UPDATE SET \
                       vm_id = excluded.vm_id, network_id = excluded.network_id, \
                       mac_address = excluded.mac_address, ip_address = excluded.ip_address",
                )
                .bind(&attachment_id)
                .bind(&vm_id)
                .bind(&network_id)
                .bind(&mac)
                .bind(&ip)
                .execute(&pool)
                .await
                .map_err(|e| BffError::Internal(format!("persist test nic: {e}")))?;
            }
        }
        let online_suffix = if request.online { ":online=true" } else { "" };
        self.calls.lock().unwrap().push(format!(
            "{verb}:{vm_id}:{attachment_id}:{network_id}:{mac}:{ip}:{cidr}:{gateway}:{requested_by}:audit={audit_flag}{online_suffix}"
        ));
        let outcome = {
            let mut sequence = self.outcome_sequence.lock().unwrap();
            if sequence.is_empty() {
                self.outcome.lock().unwrap().clone()
            } else {
                sequence.remove(0)
            }
        };
        match outcome {
            StubOutcome::Ok => Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse {
                accepted: true,
                task_id: format!("{verb}-task-1"),
                vm_id: request.vm_id,
                summary: "attachment mutation accepted".into(),
            }),
            StubOutcome::Unsupported => Err(BffError::NotImplemented(
                "stop the VM or wait for live NIC hot-plug".into(),
            )),
            StubOutcome::BadRequest => Err(BffError::BadRequest("network does not exist".into())),
            StubOutcome::Conflict => Err(BffError::Conflict(
                "MAC address 02:00:00:00:00:01 is already used by another network attachment"
                    .into(),
            )),
            StubOutcome::ConflictClaimed => Err(BffError::Conflict(
                "attachment id was claimed by another concurrent allocator".into(),
            )),
        }
    }
}

#[async_trait]
impl MutationService for RecordingMutations {
    async fn mutate_vm(
        &self,
        _vm_id: String,
        _action: String,
        _force: bool,
        _requested_by: String,
        _audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        unreachable!("no VM lifecycle mutations in these tests")
    }
    async fn migrate_vm(
        &self,
        _vm_id: String,
        _target_node_id: String,
        _pause_first: bool,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        unreachable!("no VM migrations in these tests")
    }
    async fn snapshot_vm(
        &self,
        _vm_id: String,
        _destination: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        unreachable!("no VM snapshots in these tests")
    }
    async fn restore_snapshot(
        &self,
        _vm_id: String,
        _source: String,
        _expected_generation: Option<u64>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        unreachable!("no VM snapshot restores in these tests")
    }
    async fn mutate_node(
        &self,
        _node_id: String,
        _action: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse, BffError> {
        unreachable!("no node mutations in these tests")
    }
    async fn mutate_volume(
        &self,
        _volume_id: String,
        _action: String,
        _force: bool,
        _resize_bytes: Option<u64>,
        _expected_generation: Option<u64>,
        _vm_id: Option<String>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!("no volume mutations in these tests")
    }
    async fn snapshot_volume(
        &self,
        _volume_id: String,
        _snapshot_name: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!("no volume snapshots in these tests")
    }
    async fn restore_volume_snapshot(
        &self,
        _volume_id: String,
        _snapshot_name: String,
        _expected_generation: Option<u64>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!("no volume snapshot restores in these tests")
    }
    async fn delete_volume_snapshot(
        &self,
        _volume_id: String,
        _snapshot_name: String,
        _expected_generation: u64,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!("no volume snapshot deletes in these tests")
    }
    async fn clone_volume(
        &self,
        _source_volume_id: String,
        _target_volume_id: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!("no volume clones in these tests")
    }
    async fn mutate_network(
        &self,
        _network_id: String,
        _action: String,
        _force: bool,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNetworkResponse, BffError> {
        unreachable!("no network mutations in these tests")
    }

    async fn attach_vm_nic(
        &self,
        request: VmNicAttachmentRequest,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.record("attach", request, requested_by, audit).await
    }

    async fn detach_vm_nic(
        &self,
        request: VmNicAttachmentRequest,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.record("detach", request, requested_by, audit).await
    }

    async fn replace_vm_nic(
        &self,
        request: VmNicAttachmentRequest,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.record("replace", request, requested_by, audit).await
    }
}

async fn build_state(mutations: Arc<RecordingMutations>) -> AppState {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("connect in-memory sqlite");
    chv_controlplane_store::run_migrations(&pool, None)
        .await
        .expect("run migrations");
    chv_controlplane_store::test_util::seed_test_firmware_artifact(&pool).await;

    AppState {
        network_vlan_enabled: false,
        pool: pool.clone(),
        node_repo: NodeRepository::new(pool.clone()),
        operation_repo: OperationRepository::new(pool.clone()),
        event_repo: EventRepository::new(pool.clone()),
        alert_repo: AlertRepository::new(pool.clone()),
        alert_rules: Arc::new(AlertRuleRepository::new(pool.clone())),
        notification_outbox: Arc::new(NotificationOutboxRepository::new(pool.clone())),
        alerting_max_rules: 200,
        notification_channels: chv_webui_bff::NotificationChannels {
            webhook: false,
            slack: false,
        },
        desired_state_repo: DesiredStateRepository::new(pool.clone()),
        observed_state_repo: ObservedStateRepository::new(pool.clone()),
        backup_repo: BackupRepository::new(pool.clone()),
        topology_repo: TopologyRepository::new(pool.clone()),
        network_repo: NetworkRepository::new(pool.clone()),
        image_repo: ImageRepository::new(pool.clone()),
        apply_runs: Arc::new(ApplyRunRepository::new(pool.clone())),
        drift_reports: Arc::new(DriftReportRepository::new(pool.clone())),
        netbox_config: Arc::new(
            chv_controlplane_store::NetboxProjectionConfigRepository::new(pool.clone()),
        ),
        netbox_runs: Arc::new(chv_controlplane_store::NetboxProjectionRunRepository::new(
            pool.clone(),
        )),
        mutations,
        jwt_secret: "test-secret".to_string(),
        console_jwt_secret: "test-secret".to_string(),
        console_ticket_signer: None,
        console_transport: None,
        console_legacy_direct_enabled: false,
        monitoring: None,
        monitoring_health: chv_webui_bff::MonitoringHealth::new(),
        agent_runtime_dir: std::path::PathBuf::from("/var/lib/chv/agent"),
        cache: chv_webui_bff::BffCache::new(5),
        clock: Arc::new(SystemClock),
    }
}

async fn seed_jwt_as_user(state: &AppState, user_id: &str, role: &str) -> String {
    sqlx::query(
        "INSERT INTO users (user_id, username, password_hash, role, must_change_password) \
         VALUES (?, ?, 'x', ?, 0)",
    )
    .bind(user_id)
    .bind(user_id)
    .bind(role)
    .execute(&state.pool)
    .await
    .expect("seed user");

    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    let claims = chv_webui_bff::auth::Claims {
        sub: user_id.to_string(),
        username: user_id.to_string(),
        role: role.to_string(),
        exp,
        must_change_password: false,
        aud: None,
        token_version: None,
    };
    let header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256);
    jsonwebtoken::encode(
        &header,
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(state.jwt_secret.as_bytes())
            .expect("test secret is non-empty"),
    )
    .expect("encode test token")
}

async fn seed_vm(state: &AppState) -> String {
    let token = seed_jwt_as_user(state, "u-operator", "operator").await;
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('n-1', 'h-1', 'Node 1')",
    )
    .execute(&state.pool)
    .await
    .expect("seed node");
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('vm-nic-1', 'n-1', 'vm-nic-1', 'u-operator')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");
    token
}

async fn seed_network(state: &AppState, network_id: &str, cidr: &str, gateway: &str) {
    sqlx::query("INSERT INTO networks (network_id, node_id, display_name) VALUES (?, 'n-1', ?)")
        .bind(network_id)
        .bind(network_id)
        .execute(&state.pool)
        .await
        .expect("seed network");
    sqlx::query(
        "INSERT INTO network_desired_state \
         (network_id, desired_generation, desired_status, cidr, gateway) \
         VALUES (?, 1, 'Ready', ?, ?)",
    )
    .bind(network_id)
    .bind(cidr)
    .bind(gateway)
    .execute(&state.pool)
    .await
    .expect("seed network desired state");
}

async fn post_json(
    state: AppState,
    path: &str,
    token: Option<&str>,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state);
    let mut builder = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let req = builder
        .body(Body::from(body.to_string()))
        .expect("request builds");
    let resp = app.oneshot(req).await.expect("router responds");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body readable");
    let body = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
    };
    (status, body)
}

#[tokio::test]
async fn vm_nic_routes_dispatch_truthful_tasks_and_record_resource_audit() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let token = seed_vm(&state).await;
    seed_network(&state, "net-1", "10.43.0.0/24", "10.43.0.1").await;

    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/nics/attach",
        Some(&token),
        serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["accepted"], serde_json::json!(true));
    assert_eq!(response["task_id"], serde_json::json!("attach-task-1"));
    assert_eq!(
        response["attachment_id"],
        serde_json::json!("vm-nic-1-net-1")
    );
    assert_eq!(response["nic_id"], serde_json::json!("vm-nic-1-net-1"));
    assert_eq!(response["network_id"], serde_json::json!("net-1"));
    assert_eq!(
        response["next_refresh_path"],
        serde_json::json!("/v1/tasks/attach-task-1")
    );
    let calls = mutations.calls();
    assert_eq!(calls.len(), 1);
    let expected_mac =
        chv_common::default_attach_mac_address("vm-nic-1", "net-1", "vm-nic-1-net-1");
    let expected_ip = chv_common::default_attach_ipv4_address(
        "vm-nic-1",
        "net-1",
        "vm-nic-1-net-1",
        "10.43.0.0/24",
    )
    .expect("valid IPAM");
    assert_eq!(
        calls[0],
        format!(
            "attach:vm-nic-1:vm-nic-1-net-1:net-1:{expected_mac}:{expected_ip}:10.43.0.0/24:10.43.0.1:u-operator:audit=true"
        ),
        "attach must derive the default attachment id, MAC, and strict IPAM addressing"
    );

    let audit_rows = sqlx::query_as::<_, (String, String, Option<String>, Option<String>)>(
        "SELECT action, method, resource_kind, resource_id FROM audit_log \
         WHERE path = '/v1/vms/nics/attach'",
    )
    .fetch_all(&state.pool)
    .await
    .expect("audit rows query");
    assert_eq!(
        audit_rows,
        vec![(
            "vm.nic_attach".to_string(),
            "POST".to_string(),
            Some("vm".to_string()),
            Some("vm-nic-1".to_string())
        )]
    );
}

#[tokio::test]
async fn vm_nic_routes_forward_detach_and_replace_payloads() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let token = seed_vm(&state).await;
    seed_network(&state, "net-2", "10.48.0.0/24", "10.48.0.1").await;

    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/nics/detach",
        Some(&token),
        serde_json::json!({"vm_id": "vm-nic-1", "attachment_id": "nic-a"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["task_id"], serde_json::json!("detach-task-1"));

    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/nics/replace",
        Some(&token),
        serde_json::json!({
            "vm_id": "vm-nic-1",
            "attachment_id": "nic-a",
            "network_id": "net-2",
            "mac_address": "02:00:00:00:00:AA"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["task_id"], serde_json::json!("replace-task-1"));
    assert_eq!(response["network_id"], serde_json::json!("net-2"));

    assert_eq!(
        mutations.calls(),
        vec![
            "detach:vm-nic-1:nic-a::::::u-operator:audit=true".to_string(),
            format!(
                "replace:vm-nic-1:nic-a:net-2:02:00:00:00:00:aa:{}:10.48.0.0/24:10.48.0.1:u-operator:audit=true",
                chv_common::default_attach_ipv4_address("vm-nic-1", "net-2", "nic-a", "10.48.0.0/24")
                    .expect("valid IPAM")
            ),
        ]
    );
}

#[tokio::test]
async fn vm_nic_routes_deny_viewer_and_non_owner_before_dispatch() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let owner_token = seed_vm(&state).await;
    let viewer_token = seed_jwt_as_user(&state, "u-viewer-nic", "viewer").await;
    let other_token = seed_jwt_as_user(&state, "u-other-nic", "operator").await;
    let admin_token = seed_jwt_as_user(&state, "u-admin-nic", "admin").await;
    let body = serde_json::json!({"vm_id": "vm-nic-1", "attachment_id": "nic-a"});

    for (token, expected, label) in [
        (None, StatusCode::UNAUTHORIZED, "anonymous"),
        (Some(viewer_token.as_str()), StatusCode::FORBIDDEN, "viewer"),
        (
            Some(other_token.as_str()),
            StatusCode::FORBIDDEN,
            "non-owner operator",
        ),
    ] {
        let (status, response) =
            post_json(state.clone(), "/v1/vms/nics/detach", token, body.clone()).await;
        assert_eq!(status, expected, "{label}: {response}");
    }
    assert!(
        mutations.calls().is_empty(),
        "denied detach callers must not dispatch"
    );

    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/nics/detach",
        Some(&owner_token),
        body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    mutations.calls.lock().unwrap().clear();

    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/nics/detach",
        Some(&admin_token),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(
        mutations.calls(),
        vec!["detach:vm-nic-1:nic-a::::::u-admin-nic:audit=true".to_string()]
    );
}

#[tokio::test]
async fn vm_nic_routes_validate_payloads_before_dispatch() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let token = seed_vm(&state).await;

    let cases = [
        (
            "/v1/vms/nics/attach",
            serde_json::json!({"vm_id": "vm-nic-1"}),
            "network_id",
        ),
        (
            "/v1/vms/nics/attach",
            serde_json::json!({"vm_id": "vm-nic-1", "network_id": "../escape"}),
            "network_id",
        ),
        (
            "/v1/vms/nics/attach",
            serde_json::json!({
                "vm_id": "vm-nic-1",
                "network_id": "net-1",
                "mac_address": "not-a-mac"
            }),
            "mac_address",
        ),
        (
            "/v1/vms/nics/detach",
            serde_json::json!({"vm_id": "vm-nic-1"}),
            "attachment_id",
        ),
        (
            "/v1/vms/nics/replace",
            serde_json::json!({"vm_id": "vm-nic-1", "attachment_id": "nic-a"}),
            "network_id",
        ),
        (
            "/v1/vms/nics/attach",
            serde_json::json!({
                "vm_id": "vm-nic-1",
                "network_id": "net-1",
                "attachment_id": "nic,1"
            }),
            "attachment_id",
        ),
        (
            "/v1/vms/nics/attach",
            serde_json::json!({
                "vm_id": "vm-nic-1",
                "network_id": "net-1",
                "attachment_id": "a".repeat(129)
            }),
            "attachment_id",
        ),
        (
            "/v1/vms/nics/attach",
            serde_json::json!({
                "vm_id": "vm-nic-1",
                "network_id": "net-1",
                "attachment_id": "nic\n1"
            }),
            "attachment_id",
        ),
        (
            "/v1/vms/nics/attach",
            serde_json::json!({
                "vm_id": "vm-nic-1",
                "network_id": "net-1",
                "attachment_id": "nic\u{e9}"
            }),
            "attachment_id",
        ),
        (
            "/v1/vms/nics/attach",
            serde_json::json!({
                "vm_id": "vm-nic-1",
                "network_id": "net:1"
            }),
            "network_id",
        ),
        (
            "/v1/vms/nics/attach",
            serde_json::json!({
                "vm_id": "vm,nic-1",
                "network_id": "net-1"
            }),
            "vm_id",
        ),
        (
            "/v1/vms/nics/detach",
            serde_json::json!({"vm_id": "vm-nic-1", "attachment_id": ".."}),
            "attachment_id",
        ),
        (
            "/v1/vms/nics/detach",
            serde_json::json!({"vm_id": "vm-nic-1", "attachment_id": "nic\\1"}),
            "attachment_id",
        ),
        (
            "/v1/vms/nics/replace",
            serde_json::json!({
                "vm_id": "vm-nic-1",
                "attachment_id": "nic:1",
                "network_id": "net-1"
            }),
            "attachment_id",
        ),
    ];
    for (path, body, field) in cases {
        let (status, response) = post_json(state.clone(), path, Some(&token), body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {response}");
        assert!(
            response["message"]
                .as_str()
                .unwrap_or_default()
                .contains(field),
            "{path}: rejection must name {field}: {response}"
        );
    }
    assert!(mutations.calls().is_empty());
}

#[tokio::test]
async fn vm_nic_routes_relay_typed_unsupported_as_501() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Unsupported));
    let state = build_state(mutations.clone()).await;
    let token = seed_vm(&state).await;
    seed_network(&state, "net-1", "10.43.0.0/24", "10.43.0.1").await;

    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/nics/attach",
        Some(&token),
        serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{response}");
    assert_eq!(response["code"], serde_json::json!("NOT_IMPLEMENTED"));
    assert_eq!(
        response["message"],
        serde_json::json!("stop the VM or wait for live NIC hot-plug")
    );

    mutations.set_outcome(StubOutcome::BadRequest);
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/nics/attach",
        Some(&token),
        serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    assert_eq!(response["code"], serde_json::json!("BAD_REQUEST"));
    assert!(response["message"]
        .as_str()
        .unwrap_or_default()
        .contains("network does not exist"));

    mutations.set_outcome(StubOutcome::Conflict);
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/nics/attach",
        Some(&token),
        serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert_eq!(response["code"], serde_json::json!("CONFLICT"));
    assert!(response["message"]
        .as_str()
        .unwrap_or_default()
        .contains("already used"));
}

#[tokio::test]
async fn vm_nic_routes_synthesize_deterministic_mac_and_ipam_addressing() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let token = seed_vm(&state).await;
    seed_network(&state, "net-cidr", "10.44.0.0/24", "10.44.0.1").await;

    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/nics/attach",
        Some(&token),
        serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-cidr"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let expected_mac =
        chv_common::default_attach_mac_address("vm-nic-1", "net-cidr", "vm-nic-1-net-cidr");
    let expected_ip = chv_common::generate_ipv4_address("vm-nic-1", "net-cidr", "10.44.0.0/24")
        .expect("valid IPAM");
    assert!(expected_mac.starts_with("02:"));
    assert!(expected_ip.starts_with("10.44.0."));
    let calls = mutations.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0],
        format!(
            "attach:vm-nic-1:vm-nic-1-net-cidr:net-cidr:{expected_mac}:{expected_ip}:10.44.0.0/24:10.44.0.1:u-operator:audit=true"
        )
    );

    let (status, response) = post_json(
        state,
        "/v1/vms/nics/replace",
        Some(&token),
        serde_json::json!({
            "vm_id": "vm-nic-1",
            "attachment_id": "nic-a",
            "network_id": "net-cidr"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let expected_replace_mac =
        chv_common::default_attach_mac_address("vm-nic-1", "net-cidr", "nic-a");
    let expected_replace_ip =
        chv_common::default_attach_ipv4_address("vm-nic-1", "net-cidr", "nic-a", "10.44.0.0/24")
            .expect("valid IPAM");
    assert_eq!(
        mutations.calls()[1],
        format!(
            "replace:vm-nic-1:nic-a:net-cidr:{expected_replace_mac}:{expected_replace_ip}:10.44.0.0/24:10.44.0.1:u-operator:audit=true"
        )
    );
}

#[tokio::test]
async fn vm_nic_routes_generate_unique_attachment_ids_and_scoped_addressing_for_same_network() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let token = seed_vm(&state).await;
    seed_network(&state, "net-same", "10.45.0.0/24", "10.45.0.1").await;

    let (status, first) = post_json(
        state.clone(),
        "/v1/vms/nics/attach",
        Some(&token),
        serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-same"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(
        first["attachment_id"],
        serde_json::json!("vm-nic-1-net-same")
    );
    let first_id = "vm-nic-1-net-same";
    let first_mac = chv_common::default_attach_mac_address("vm-nic-1", "net-same", first_id);
    let first_ip =
        chv_common::default_attach_ipv4_address("vm-nic-1", "net-same", first_id, "10.45.0.0/24")
            .expect("valid IPAM");
    sqlx::query(
        "INSERT INTO vm_nic_desired_state \
         (nic_id, vm_id, network_id, mac_address, ip_address) \
         VALUES (?, 'vm-nic-1', 'net-same', ?, ?)",
    )
    .bind(first_id)
    .bind(&first_mac)
    .bind(&first_ip)
    .execute(&state.pool)
    .await
    .expect("persist first NIC row");

    let (status, second) = post_json(
        state.clone(),
        "/v1/vms/nics/attach",
        Some(&token),
        serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-same"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(
        second["attachment_id"],
        serde_json::json!("vm-nic-1-net-same-2")
    );
    let second_id = "vm-nic-1-net-same-2";
    let second_mac = chv_common::default_attach_mac_address("vm-nic-1", "net-same", second_id);
    let second_ip =
        chv_common::default_attach_ipv4_address("vm-nic-1", "net-same", second_id, "10.45.0.0/24")
            .expect("valid IPAM");
    assert_ne!(first_id, second_id);
    assert_ne!(first_mac, second_mac);
    assert_ne!(first_ip, second_ip);
    let calls = mutations.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0],
        format!(
            "attach:vm-nic-1:{first_id}:net-same:{first_mac}:{first_ip}:10.45.0.0/24:10.45.0.1:u-operator:audit=true"
        )
    );
    assert_eq!(
        calls[1],
        format!(
            "attach:vm-nic-1:{second_id}:net-same:{second_mac}:{second_ip}:10.45.0.0/24:10.45.0.1:u-operator:audit=true"
        )
    );
}

#[tokio::test]
async fn vm_nic_routes_check_ownership_before_network_lookup_and_require_live_network_state() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let owner_token = seed_vm(&state).await;
    let other_token = seed_jwt_as_user(&state, "u-other-oracle", "operator").await;
    seed_network(&state, "net-deleting", "10.46.0.0/24", "10.46.0.1").await;
    sqlx::query("UPDATE network_desired_state SET desired_status = 'Deleting' WHERE network_id = 'net-deleting'")
        .execute(&state.pool)
        .await
        .expect("tombstone network");
    // Physical network row exists but its desired-state row is missing.
    seed_network(&state, "net-no-desired", "10.47.0.0/24", "10.47.0.1").await;
    sqlx::query("DELETE FROM network_desired_state WHERE network_id = 'net-no-desired'")
        .execute(&state.pool)
        .await
        .expect("remove desired-state row");
    seed_network(&state, "net-empty-cidr", "", "").await;

    for (path, body) in [
        (
            "/v1/vms/nics/attach",
            serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-deleting"}),
        ),
        (
            "/v1/vms/nics/attach",
            serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-missing"}),
        ),
        (
            "/v1/vms/nics/attach",
            serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-no-desired"}),
        ),
        (
            "/v1/vms/nics/replace",
            serde_json::json!({
                "vm_id": "vm-nic-1",
                "attachment_id": "nic-a",
                "network_id": "net-deleting"
            }),
        ),
    ] {
        let (status, response) =
            post_json(state.clone(), path, Some(&other_token), body.clone()).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "non-owner must be refused before network lookup ({path}): {response}"
        );
        assert!(
            !response["message"]
                .as_str()
                .unwrap_or_default()
                .contains("net-deleting"),
            "non-owner refusal must not disclose network state: {response}"
        );
    }
    assert!(
        mutations.calls().is_empty(),
        "non-owner requests must not dispatch"
    );

    for (path, body, expected_fragment) in [
        (
            "/v1/vms/nics/attach",
            serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-deleting"}),
            "being deleted",
        ),
        (
            "/v1/vms/nics/replace",
            serde_json::json!({
                "vm_id": "vm-nic-1",
                "attachment_id": "nic-a",
                "network_id": "net-deleting"
            }),
            "being deleted",
        ),
        (
            "/v1/vms/nics/attach",
            serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-missing"}),
            "not found",
        ),
        (
            "/v1/vms/nics/replace",
            serde_json::json!({
                "vm_id": "vm-nic-1",
                "attachment_id": "nic-a",
                "network_id": "net-missing"
            }),
            "not found",
        ),
        (
            "/v1/vms/nics/attach",
            serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-no-desired"}),
            "not found",
        ),
        (
            "/v1/vms/nics/replace",
            serde_json::json!({
                "vm_id": "vm-nic-1",
                "attachment_id": "nic-a",
                "network_id": "net-no-desired"
            }),
            "not found",
        ),
    ] {
        let (status, response) = post_json(state.clone(), path, Some(&owner_token), body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {response}");
        assert_eq!(response["code"], serde_json::json!("NOT_FOUND"));
        assert!(
            response["message"]
                .as_str()
                .unwrap_or_default()
                .contains(expected_fragment),
            "missing/tombstoned network refusal must be truthful: {response}"
        );
    }
    assert!(
        mutations.calls().is_empty(),
        "missing/deleting-network refusals must not dispatch"
    );

    for path in ["/v1/vms/nics/attach", "/v1/vms/nics/replace"] {
        let body = if path.ends_with("attach") {
            serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-empty-cidr"})
        } else {
            serde_json::json!({
                "vm_id": "vm-nic-1",
                "attachment_id": "nic-a",
                "network_id": "net-empty-cidr"
            })
        };
        let (status, response) = post_json(state.clone(), path, Some(&owner_token), body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {response}");
        assert_eq!(response["code"], serde_json::json!("BAD_REQUEST"));
        assert!(
            response["message"]
                .as_str()
                .unwrap_or_default()
                .contains("no IPv4 CIDR"),
            "empty-CIDR refusal must not fabricate an address: {response}"
        );
    }
    assert!(
        mutations.calls().is_empty(),
        "empty-CIDR refusals must not dispatch"
    );
}

#[tokio::test]
async fn vm_nic_routes_reject_stored_network_malformed_cidr_and_gateway() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let token = seed_vm(&state).await;

    let cases = [
        ("net-noncanonical", "10.50.0.5/24", "10.50.0.1"),
        ("net-malformed", "not-a-cidr", "10.50.0.1"),
        ("net-slash-31", "10.50.0.0/31", "10.50.0.1"),
        ("net-slash-32", "10.50.0.1/32", "10.50.0.1"),
        ("net-gateway-outside", "10.50.0.0/24", "10.51.0.1"),
        ("net-gateway-network", "10.50.0.0/24", "10.50.0.0"),
        ("net-gateway-broadcast", "10.50.0.0/24", "10.50.0.255"),
        ("net-gateway-reserved", "10.50.0.0/24", "0.0.0.0"),
        ("net-gateway-malformed", "10.50.0.0/24", "10.50.0.300"),
    ];
    for (network_id, cidr, gateway) in cases {
        seed_network(&state, network_id, cidr, gateway).await;
        for (path, body) in [
            (
                "/v1/vms/nics/attach",
                serde_json::json!({"vm_id": "vm-nic-1", "network_id": network_id}),
            ),
            (
                "/v1/vms/nics/replace",
                serde_json::json!({
                    "vm_id": "vm-nic-1",
                    "attachment_id": "nic-a",
                    "network_id": network_id
                }),
            ),
        ] {
            let (status, response) = post_json(state.clone(), path, Some(&token), body).await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "{network_id} ({cidr}/{gateway}) via {path}: {response}"
            );
            assert_eq!(response["code"], serde_json::json!("BAD_REQUEST"));
        }
    }
    assert!(
        mutations.calls().is_empty(),
        "invalid stored network addressing must not dispatch: {:?}",
        mutations.calls()
    );
}

#[tokio::test]
async fn vm_nic_routes_reject_malformed_mac_addresses_before_dispatch() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let token = seed_vm(&state).await;
    let malformed = [
        "not-a-mac",
        "02:00:00:00:00",
        "02:00:00:00:00:00:01",
        "02:00:00:00:00:0g",
        "02-00-00-00-00-01",
        " 02:00:00:00:00:01",
        "02:00:00:00:00:01 ",
        "02:00:00:00:00:01\n",
        "02:00:00:00:00:0\t",
        "02:00:00:00:00:0\u{1}",
    ];
    for mac in malformed {
        let (status, response) = post_json(
            state.clone(),
            "/v1/vms/nics/attach",
            Some(&token),
            serde_json::json!({
                "vm_id": "vm-nic-1",
                "network_id": "net-1",
                "mac_address": mac
            }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "attach MAC {mac:?}: {response}"
        );
        assert!(
            response["message"]
                .as_str()
                .unwrap_or_default()
                .contains("mac_address"),
            "attach MAC {mac:?} rejection must name mac_address: {response}"
        );

        let (status, response) = post_json(
            state.clone(),
            "/v1/vms/nics/replace",
            Some(&token),
            serde_json::json!({
                "vm_id": "vm-nic-1",
                "attachment_id": "nic-a",
                "network_id": "net-1",
                "mac_address": mac
            }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "replace MAC {mac:?}: {response}"
        );
        assert!(
            response["message"]
                .as_str()
                .unwrap_or_default()
                .contains("mac_address"),
            "replace MAC {mac:?} rejection must name mac_address: {response}"
        );
    }
    assert!(
        mutations.calls().is_empty(),
        "malformed MAC requests must not reach the mutation service: {:?}",
        mutations.calls()
    );
}

#[tokio::test]
async fn vm_nic_routes_concurrent_default_attaches_get_distinct_attachment_ids() {
    let gate = Arc::new(AttachGate::new());
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    mutations.configure_attach_persistence(gate.clone(), state.pool.clone());
    let token = seed_vm(&state).await;
    seed_network(&state, "net-race", "10.49.0.0/24", "10.49.0.1").await;

    let first_state = state.clone();
    let first_token = token.clone();
    let first = tokio::spawn(async move {
        post_json(
            first_state,
            "/v1/vms/nics/attach",
            Some(&first_token),
            serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-race"}),
        )
        .await
    });
    gate.first_entered.notified().await;

    let second_state = state.clone();
    let second_token = token.clone();
    let second = tokio::spawn(async move {
        post_json(
            second_state,
            "/v1/vms/nics/attach",
            Some(&second_token),
            serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-race"}),
        )
        .await
    });
    // With the allocation lock the second request blocks before entering the
    // mutation; without it the second enters immediately and both derive the
    // same candidate. The bounded wait only shortcuts the buggy path.
    let _ = tokio::time::timeout(
        std::time::Duration::from_millis(200),
        gate.second_entered.notified(),
    )
    .await;
    gate.release_first.notify_one();

    let (first_result, second_result) = tokio::join!(first, second);
    let (first_status, first_body) = first_result.expect("first request joins");
    let (second_status, second_body) = second_result.expect("second request joins");
    assert_eq!(first_status, StatusCode::OK, "{first_body}");
    assert_eq!(second_status, StatusCode::OK, "{second_body}");
    let first_id = first_body["attachment_id"]
        .as_str()
        .expect("first attachment id")
        .to_string();
    let second_id = second_body["attachment_id"]
        .as_str()
        .expect("second attachment id")
        .to_string();
    assert_ne!(
        first_id, second_id,
        "concurrent default attaches must allocate distinct attachment ids"
    );
    let mut ids = [first_id.clone(), second_id.clone()];
    ids.sort();
    assert_eq!(
        ids,
        [
            "vm-nic-1-net-race".to_string(),
            "vm-nic-1-net-race-2".to_string()
        ],
        "default derivation must claim base and -2 exactly once"
    );

    let rows: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT nic_id, mac_address, ip_address FROM vm_nic_desired_state \
         WHERE vm_id = 'vm-nic-1' AND network_id = 'net-race' ORDER BY nic_id",
    )
    .fetch_all(&state.pool)
    .await
    .expect("read persisted nic rows");
    assert_eq!(rows.len(), 2, "both attachments must be persisted");
    assert_eq!(rows[0].0, "vm-nic-1-net-race");
    assert_eq!(rows[1].0, "vm-nic-1-net-race-2");
    assert_ne!(rows[0].1, rows[1].1, "each attachment gets its own MAC");
    assert_ne!(rows[0].2, rows[1].2, "each attachment gets its own IP");
}

#[tokio::test]
async fn vm_nic_routes_concurrent_explicit_attach_does_not_wait_for_default_allocation_lock() {
    let gate = Arc::new(AttachGate::new());
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    mutations.configure_attach_persistence(gate.clone(), state.pool.clone());
    let token = seed_vm(&state).await;
    seed_network(&state, "net-lock-scope", "10.51.0.0/24", "10.51.0.1").await;

    let default_state = state.clone();
    let default_token = token.clone();
    let default_task = tokio::spawn(async move {
        post_json(
            default_state,
            "/v1/vms/nics/attach",
            Some(&default_token),
            serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-lock-scope"}),
        )
        .await
    });
    gate.first_entered.notified().await;

    let explicit_state = state.clone();
    let explicit_token = token.clone();
    let explicit_task = tokio::spawn(async move {
        post_json(
            explicit_state,
            "/v1/vms/nics/attach",
            Some(&explicit_token),
            serde_json::json!({
                "vm_id": "vm-nic-1",
                "network_id": "net-lock-scope",
                "attachment_id": "explicit-nic"
            }),
        )
        .await
    });
    let explicit_entered = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        gate.second_entered.notified(),
    )
    .await;
    assert!(
        explicit_entered.is_ok(),
        "explicit-id attach must not wait on the deterministic allocation lock"
    );
    let (explicit_status, explicit_body) =
        tokio::time::timeout(std::time::Duration::from_secs(1), explicit_task)
            .await
            .expect("explicit attach completes while default allocation is blocked")
            .expect("explicit request joins");
    assert_eq!(explicit_status, StatusCode::OK, "{explicit_body}");
    assert_eq!(
        explicit_body["attachment_id"],
        serde_json::json!("explicit-nic")
    );

    gate.release_first.notify_one();
    let (default_status, default_body) = default_task.await.expect("default request joins");
    assert_eq!(default_status, StatusCode::OK, "{default_body}");
    assert_eq!(
        default_body["attachment_id"],
        serde_json::json!("vm-nic-1-net-lock-scope")
    );
    let calls = mutations.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(
        calls.iter().any(|call| call.contains(":explicit-nic:")),
        "explicit attachment must dispatch: {calls:?}"
    );
    assert!(
        calls
            .iter()
            .any(|call| call.contains(":vm-nic-1-net-lock-scope:")),
        "default attachment must dispatch: {calls:?}"
    );
}

#[tokio::test]
async fn vm_nic_routes_concurrent_replace_does_not_wait_for_default_allocation_lock() {
    let gate = Arc::new(AttachGate::new());
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    mutations.configure_attach_persistence(gate.clone(), state.pool.clone());
    let token = seed_vm(&state).await;
    seed_network(&state, "net-replace-scope", "10.52.0.0/24", "10.52.0.1").await;

    let attach_state = state.clone();
    let attach_token = token.clone();
    let attach_task = tokio::spawn(async move {
        post_json(
            attach_state,
            "/v1/vms/nics/attach",
            Some(&attach_token),
            serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-replace-scope"}),
        )
        .await
    });
    gate.first_entered.notified().await;

    let replace_state = state.clone();
    let replace_token = token.clone();
    let replace_task = tokio::spawn(async move {
        post_json(
            replace_state,
            "/v1/vms/nics/replace",
            Some(&replace_token),
            serde_json::json!({
                "vm_id": "vm-nic-1",
                "attachment_id": "nic-existing",
                "network_id": "net-replace-scope"
            }),
        )
        .await
    });
    let (replace_status, replace_body) =
        tokio::time::timeout(std::time::Duration::from_secs(1), replace_task)
            .await
            .expect("replace must not wait behind the attach allocation lock")
            .expect("replace request joins");
    assert_eq!(replace_status, StatusCode::OK, "{replace_body}");
    assert_eq!(
        replace_body["attachment_id"],
        serde_json::json!("nic-existing")
    );

    gate.release_first.notify_one();
    let (attach_status, attach_body) = attach_task.await.expect("attach request joins");
    assert_eq!(attach_status, StatusCode::OK, "{attach_body}");
    assert_eq!(
        attach_body["attachment_id"],
        serde_json::json!("vm-nic-1-net-replace-scope")
    );
    let calls = mutations.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(
        calls[0].starts_with("replace:vm-nic-1:nic-existing:"),
        "{calls:?}"
    );
    assert!(
        calls[1].starts_with("attach:vm-nic-1:vm-nic-1-net-replace-scope:"),
        "{calls:?}"
    );
}

#[tokio::test]
async fn vm_nic_routes_explicit_attachment_id_retry_is_stable_after_lost_response() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let token = seed_vm(&state).await;
    seed_network(&state, "net-retry-stable", "10.53.0.0/24", "10.53.0.1").await;
    let body = serde_json::json!({
        "vm_id": "vm-nic-1",
        "network_id": "net-retry-stable",
        "attachment_id": "stable-nic"
    });

    let (first_status, first_body) = post_json(
        state.clone(),
        "/v1/vms/nics/attach",
        Some(&token),
        body.clone(),
    )
    .await;
    assert_eq!(first_status, StatusCode::OK, "{first_body}");
    assert_eq!(first_body["attachment_id"], serde_json::json!("stable-nic"));
    // Simulate the control plane persisting the accepted NIC before the
    // response was lost on the wire.
    let first_call = mutations.calls().remove(0);
    let expected_mac =
        chv_common::default_attach_mac_address("vm-nic-1", "net-retry-stable", "stable-nic");
    let expected_ip = chv_common::default_attach_ipv4_address(
        "vm-nic-1",
        "net-retry-stable",
        "stable-nic",
        "10.53.0.0/24",
    )
    .expect("valid IPAM");
    sqlx::query(
        "INSERT INTO vm_nic_desired_state \
         (nic_id, vm_id, network_id, mac_address, ip_address) \
         VALUES ('stable-nic', 'vm-nic-1', 'net-retry-stable', ?, ?)",
    )
    .bind(&expected_mac)
    .bind(&expected_ip)
    .execute(&state.pool)
    .await
    .expect("persist simulated accepted NIC");

    let (retry_status, retry_body) =
        post_json(state.clone(), "/v1/vms/nics/attach", Some(&token), body).await;
    assert_eq!(retry_status, StatusCode::OK, "{retry_body}");
    assert_eq!(
        retry_body["attachment_id"],
        serde_json::json!("stable-nic"),
        "explicit attachment id must remain stable across a lost-response retry"
    );
    let calls = mutations.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(
        calls[0], calls[1],
        "retry must forward the same explicit id, MAC, and IPAM addressing"
    );
    assert_eq!(calls[0], first_call);
}

#[tokio::test]
async fn vm_nic_routes_default_attachment_id_omission_is_one_shot_on_lost_response_retry() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let token = seed_vm(&state).await;
    seed_network(&state, "net-retry-default", "10.54.0.0/24", "10.54.0.1").await;

    let (first_status, first_body) = post_json(
        state.clone(),
        "/v1/vms/nics/attach",
        Some(&token),
        serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-retry-default"}),
    )
    .await;
    assert_eq!(first_status, StatusCode::OK, "{first_body}");
    assert_eq!(
        first_body["attachment_id"],
        serde_json::json!("vm-nic-1-net-retry-default")
    );
    // The control plane persisted the first allocation before the response was
    // lost. Without an explicit attachment id, the identical retry is
    // intentionally a new allocation (documented one-shot limitation).
    let base_id = "vm-nic-1-net-retry-default";
    let base_mac = chv_common::default_attach_mac_address("vm-nic-1", "net-retry-default", base_id);
    let base_ip = chv_common::default_attach_ipv4_address(
        "vm-nic-1",
        "net-retry-default",
        base_id,
        "10.54.0.0/24",
    )
    .expect("valid IPAM");
    sqlx::query(
        "INSERT INTO vm_nic_desired_state \
         (nic_id, vm_id, network_id, mac_address, ip_address) \
         VALUES (?, 'vm-nic-1', 'net-retry-default', ?, ?)",
    )
    .bind(base_id)
    .bind(&base_mac)
    .bind(&base_ip)
    .execute(&state.pool)
    .await
    .expect("persist first default allocation");

    let (retry_status, retry_body) = post_json(
        state.clone(),
        "/v1/vms/nics/attach",
        Some(&token),
        serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-retry-default"}),
    )
    .await;
    assert_eq!(retry_status, StatusCode::OK, "{retry_body}");
    assert_eq!(
        retry_body["attachment_id"],
        serde_json::json!("vm-nic-1-net-retry-default-2"),
        "omitted attachment_id allocates a new suffix after a lost response"
    );
}

#[tokio::test]
async fn vm_nic_routes_derived_attachment_conflict_reallocates_boundedly_and_returns_typed_conflict(
) {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    mutations.set_persist_pool(state.pool.clone());
    let token = seed_vm(&state).await;
    seed_network(&state, "net-race-conflict", "10.55.0.0/24", "10.55.0.1").await;

    // Cross-process race: another allocator persisted the base id first and
    // returned typed Conflict; the BFF re-derives the next free candidate.
    mutations.set_outcome_sequence(vec![StubOutcome::ConflictClaimed, StubOutcome::Ok]);
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/nics/attach",
        Some(&token),
        serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-race-conflict"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(
        response["attachment_id"],
        serde_json::json!("vm-nic-1-net-race-conflict-2"),
        "claimed derived id must retry with the next free suffix"
    );
    let calls = mutations.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls[0].contains(":vm-nic-1-net-race-conflict:"));
    assert!(calls[1].contains(":vm-nic-1-net-race-conflict-2:"));

    // Persistent Conflict stays bounded (no unbounded retry) and preserves
    // the typed HTTP 409/message.
    mutations.calls.lock().unwrap().clear();
    mutations.set_outcome_sequence(vec![
        StubOutcome::Conflict,
        StubOutcome::Conflict,
        StubOutcome::Conflict,
        StubOutcome::Ok,
    ]);
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/nics/attach",
        Some(&token),
        serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-race-conflict"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert_eq!(response["code"], serde_json::json!("CONFLICT"));
    assert!(response["message"]
        .as_str()
        .unwrap_or_default()
        .contains("already used"));
    assert_eq!(
        mutations.calls().len(),
        3,
        "derived-ID conflict retries must be bounded to three attempts"
    );
}

#[tokio::test]
async fn vm_nic_routes_derive_bounded_valid_ids_for_long_vm_and_network_ids() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let token = seed_jwt_as_user(&state, "u-operator", "operator").await;
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('n-1', 'h-1', 'Node 1')",
    )
    .execute(&state.pool)
    .await
    .expect("seed node");
    let vm_id = "v".repeat(100);
    let network_id = "n".repeat(100);
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) VALUES (?, 'n-1', 'long', 'u-operator')",
    )
    .bind(&vm_id)
    .execute(&state.pool)
    .await
    .expect("seed long vm");
    seed_network(&state, &network_id, "10.46.0.0/24", "10.46.0.1").await;

    let (status, first) = post_json(
        state.clone(),
        "/v1/vms/nics/attach",
        Some(&token),
        serde_json::json!({"vm_id": vm_id, "network_id": network_id}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let first_id = first["attachment_id"].as_str().expect("attachment id");
    assert_eq!(first_id.len(), 128, "{first_id}");
    assert!(chv_common::is_safe_id(first_id), "{first_id}");
    assert_eq!(
        first_id,
        chv_common::derived_attachment_id_candidate(&vm_id, &network_id, None)
    );

    sqlx::query(
        "INSERT INTO vm_nic_desired_state \
         (nic_id, vm_id, network_id, mac_address, ip_address) \
         VALUES (?, ?, ?, '02:00:00:00:00:01', '10.46.0.10')",
    )
    .bind(first_id)
    .bind(&vm_id)
    .bind(&network_id)
    .execute(&state.pool)
    .await
    .expect("persist first long id");

    let (status, second) = post_json(
        state.clone(),
        "/v1/vms/nics/attach",
        Some(&token),
        serde_json::json!({"vm_id": vm_id, "network_id": network_id}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    let second_id = second["attachment_id"].as_str().expect("second id");
    assert_eq!(second_id.len(), 128, "{second_id}");
    assert!(chv_common::is_safe_id(second_id), "{second_id}");
    assert_ne!(first_id, second_id);
    assert_eq!(
        second_id,
        chv_common::derived_attachment_id_candidate(&vm_id, &network_id, Some(2))
    );
}

#[tokio::test]
async fn vm_nic_routes_report_derived_id_exhaustion_and_accept_explicit_id_recovery() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let token = seed_vm(&state).await;
    seed_network(&state, "net-exhausted", "10.47.0.0/24", "10.47.0.1").await;

    let mut tx = state.pool.begin().await.expect("begin seed tx");
    for suffix in
        std::iter::once(None).chain((2..=chv_common::MAX_DERIVED_ATTACHMENT_SUFFIX).map(Some))
    {
        let candidate =
            chv_common::derived_attachment_id_candidate("vm-nic-1", "net-exhausted", suffix);
        sqlx::query(
            "INSERT INTO vm_nic_desired_state \
             (nic_id, vm_id, network_id, mac_address, ip_address) \
             VALUES (?, 'vm-nic-1', 'net-exhausted', NULL, NULL)",
        )
        .bind(candidate)
        .execute(&mut *tx)
        .await
        .expect("seed candidate");
    }
    tx.commit().await.expect("commit candidates");
    mutations.calls.lock().unwrap().clear();

    let (status, exhausted) = post_json(
        state.clone(),
        "/v1/vms/nics/attach",
        Some(&token),
        serde_json::json!({"vm_id": "vm-nic-1", "network_id": "net-exhausted"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{exhausted}");
    assert!(
        exhausted["message"]
            .as_str()
            .unwrap_or_default()
            .contains("supply attachment_id explicitly"),
        "{exhausted}"
    );
    assert!(mutations.calls().is_empty());

    let (status, recovered) = post_json(
        state.clone(),
        "/v1/vms/nics/attach",
        Some(&token),
        serde_json::json!({
            "vm_id": "vm-nic-1",
            "network_id": "net-exhausted",
            "attachment_id": "explicit-recovery-id"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{recovered}");
    assert_eq!(
        recovered["attachment_id"],
        serde_json::json!("explicit-recovery-id")
    );
}

// ── ADR-053 O2c: BFF HTTP ingress for the additive online NIC carrier ──

#[tokio::test]
async fn vm_nic_routes_online_attach_requires_explicit_canonical_identity_and_preserves_offline_defaults(
) {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let token = seed_vm(&state).await;
    seed_network(&state, "net-online", "10.56.0.0/24", "10.56.0.1").await;

    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/nics/attach",
        Some(&token),
        serde_json::json!({
            "vm_id": "vm-nic-1",
            "network_id": "net-online",
            "attachment_id": "nic-online-1",
            "mac_address": "02:00:00:00:00:ab",
            "addressing": {
                "ip_address": "10.56.0.10",
                "cidr": "10.56.0.0/24",
                "gateway": "10.56.0.1"
            },
            "online": true
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["accepted"], serde_json::json!(true));
    assert_eq!(response["task_id"], serde_json::json!("attach-task-1"));
    assert_eq!(response["attachment_id"], serde_json::json!("nic-online-1"));
    assert_eq!(response["network_id"], serde_json::json!("net-online"));
    assert_eq!(
        mutations.calls(),
        vec![
            "attach:vm-nic-1:nic-online-1:net-online:02:00:00:00:00:ab:10.56.0.10:10.56.0.0/24:10.56.0.1:u-operator:audit=true:online=true"
                .to_string()
        ],
        "online ingress must forward the exact explicit values and online intent"
    );

    // Explicit online=false and absent online keep the historical offline
    // derived-ID/synthesized-MAC/IPAM path byte-for-byte.
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/nics/attach",
        Some(&token),
        serde_json::json!({
            "vm_id": "vm-nic-1",
            "network_id": "net-online",
            "online": false
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(
        response["attachment_id"],
        serde_json::json!("vm-nic-1-net-online")
    );
    let offline_mac =
        chv_common::default_attach_mac_address("vm-nic-1", "net-online", "vm-nic-1-net-online");
    let offline_ip = chv_common::default_attach_ipv4_address(
        "vm-nic-1",
        "net-online",
        "vm-nic-1-net-online",
        "10.56.0.0/24",
    )
    .expect("valid IPAM");
    let calls = mutations.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(
        calls[1],
        format!(
            "attach:vm-nic-1:vm-nic-1-net-online:net-online:{offline_mac}:{offline_ip}:10.56.0.0/24:10.56.0.1:u-operator:audit=true"
        ),
        "online=false must not carry online intent or require explicit fields"
    );
    let audit_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE path = '/v1/vms/nics/attach'")
            .fetch_one(&state.pool)
            .await
            .expect("audit count");
    assert_eq!(
        audit_rows, 2,
        "accepted online/offline attaches audit once each"
    );
}

#[tokio::test]
async fn vm_nic_routes_online_attach_rejects_malformed_partial_unknown_and_derived_fields_before_mutation(
) {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let token = seed_vm(&state).await;
    seed_network(&state, "net-online-bad", "10.57.0.0/24", "10.57.0.1").await;
    let valid = serde_json::json!({
        "vm_id": "vm-nic-1",
        "network_id": "net-online-bad",
        "attachment_id": "nic-online-bad",
        "mac_address": "02:00:00:00:00:bc",
        "addressing": {
            "ip_address": "10.57.0.10",
            "cidr": "10.57.0.0/24",
            "gateway": "10.57.0.1"
        },
        "online": true
    });
    let with = |mutate: &dyn Fn(&mut serde_json::Value)| {
        let mut body = valid.clone();
        mutate(&mut body);
        body
    };
    let cases: Vec<(String, serde_json::Value, &str)> = vec![
        (
            "online non-boolean string".into(),
            with(&|b| b["online"] = serde_json::json!("true")),
            "online must be a boolean",
        ),
        (
            "online null".into(),
            with(&|b| b["online"] = serde_json::Value::Null),
            "online must be a boolean",
        ),
        (
            "unknown attach field".into(),
            with(&|b| b["synthesize"] = serde_json::json!(true)),
            "unknown field 'synthesize'",
        ),
        (
            "missing attachment_id".into(),
            with(&|b| {
                b.as_object_mut().unwrap().remove("attachment_id");
            }),
            "missing attachment_id",
        ),
        (
            "derived attachment_id".into(),
            with(&|b| b["attachment_id"] = serde_json::json!("vm-nic-1-net-online-bad")),
            "not derived from vm/network identity",
        ),
        (
            "attachment_id equals network".into(),
            with(&|b| b["attachment_id"] = serde_json::json!("net-online-bad")),
            "not derived from vm/network identity",
        ),
        (
            "attachment_id equals vm".into(),
            with(&|b| b["attachment_id"] = serde_json::json!("vm-nic-1")),
            "not derived from vm/network identity",
        ),
        (
            "missing mac_address".into(),
            with(&|b| {
                b.as_object_mut().unwrap().remove("mac_address");
            }),
            "explicit canonical mac_address",
        ),
        (
            "empty mac_address".into(),
            with(&|b| b["mac_address"] = serde_json::json!("")),
            "non-empty canonical mac_address",
        ),
        (
            "uppercase non-canonical mac_address".into(),
            with(&|b| b["mac_address"] = serde_json::json!("02:00:00:00:00:BC")),
            "lowercase canonical",
        ),
        (
            "hyphenated mac_address".into(),
            with(&|b| b["mac_address"] = serde_json::json!("02-00-00-00-00-bc")),
            "mac_address",
        ),
        (
            "missing addressing".into(),
            with(&|b| {
                b.as_object_mut().unwrap().remove("addressing");
            }),
            "explicit addressing",
        ),
        (
            "null addressing".into(),
            with(&|b| b["addressing"] = serde_json::Value::Null),
            "explicit addressing",
        ),
        (
            "addressing not object".into(),
            with(&|b| b["addressing"] = serde_json::json!("10.57.0.10/24")),
            "addressing must be an object",
        ),
        (
            "unknown addressing field".into(),
            with(&|b| b["addressing"]["dns"] = serde_json::json!("10.57.0.2")),
            "unknown field 'dns' in addressing",
        ),
        (
            "missing addressing ip".into(),
            with(&|b| {
                b["addressing"]
                    .as_object_mut()
                    .unwrap()
                    .remove("ip_address");
            }),
            "explicit addressing.ip_address",
        ),
        (
            "missing addressing cidr".into(),
            with(&|b| {
                b["addressing"].as_object_mut().unwrap().remove("cidr");
            }),
            "explicit addressing.cidr",
        ),
        (
            "empty addressing gateway".into(),
            with(&|b| b["addressing"]["gateway"] = serde_json::json!("")),
            "non-empty addressing.gateway",
        ),
        (
            "non-string addressing ip".into(),
            with(&|b| b["addressing"]["ip_address"] = serde_json::json!(10)),
            "addressing.ip_address must be a string",
        ),
        (
            "invalid ip outside cidr".into(),
            with(&|b| b["addressing"]["ip_address"] = serde_json::json!("10.58.0.10")),
            "addressing is invalid for online NIC attach",
        ),
        (
            "invalid gateway".into(),
            with(&|b| b["addressing"]["gateway"] = serde_json::json!("10.57.0.255")),
            "addressing is invalid for online NIC attach",
        ),
    ];
    for (label, body, needle) in cases {
        let (status, response) =
            post_json(state.clone(), "/v1/vms/nics/attach", Some(&token), body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {response}");
        assert_eq!(
            response["code"],
            serde_json::json!("BAD_REQUEST"),
            "{label}"
        );
        assert!(
            response["message"]
                .as_str()
                .unwrap_or_default()
                .contains(needle),
            "{label}: expected {needle:?} in {response}"
        );
    }
    assert!(
        mutations.calls().is_empty(),
        "online ingress refusals must never dispatch: {:?}",
        mutations.calls()
    );
    let audit_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_log WHERE path LIKE '/v1/vms/nics/%' AND outcome = 'success'",
    )
    .fetch_one(&state.pool)
    .await
    .expect("audit count");
    assert_eq!(
        audit_rows, 0,
        "malformed online ingress must fail before any successful mutation audit"
    );
    let outbox_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&state.pool)
        .await
        .expect("audit outbox count");
    assert_eq!(
        outbox_rows, 0,
        "malformed online ingress must not commit audit outbox"
    );
}

#[tokio::test]
async fn vm_nic_routes_refuse_online_detach_and_replace_before_mutation_or_audit() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let token = seed_vm(&state).await;
    seed_network(&state, "net-online-refuse", "10.58.0.0/24", "10.58.0.1").await;

    let cases = [
        (
            "/v1/vms/nics/detach",
            serde_json::json!({
                "vm_id": "vm-nic-1",
                "attachment_id": "nic-a",
                "online": true
            }),
            "online NIC detach is not supported; detach remains stopped-only",
        ),
        (
            "/v1/vms/nics/replace",
            serde_json::json!({
                "vm_id": "vm-nic-1",
                "attachment_id": "nic-a",
                "network_id": "net-online-refuse",
                "online": true
            }),
            "online NIC replace is not supported; replace remains stopped-only",
        ),
        (
            "/v1/vms/nics/detach",
            serde_json::json!({
                "vm_id": "vm-nic-1",
                "attachment_id": "nic-a",
                "online": "true"
            }),
            "online must be a boolean",
        ),
        (
            "/v1/vms/nics/replace",
            serde_json::json!({
                "vm_id": "vm-nic-1",
                "attachment_id": "nic-a",
                "network_id": "net-online-refuse",
                "online": 1
            }),
            "online must be a boolean",
        ),
    ];
    for (path, body, needle) in cases {
        let (status, response) = post_json(state.clone(), path, Some(&token), body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {response}");
        assert_eq!(response["code"], serde_json::json!("BAD_REQUEST"), "{path}");
        assert!(
            response["message"]
                .as_str()
                .unwrap_or_default()
                .contains(needle),
            "{path}: expected {needle:?} in {response}"
        );
    }
    assert!(
        mutations.calls().is_empty(),
        "online detach/replace refusals must never dispatch: {:?}",
        mutations.calls()
    );
    let audit_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_log WHERE path LIKE '/v1/vms/nics/%' AND outcome = 'success'",
    )
    .fetch_one(&state.pool)
    .await
    .expect("audit count");
    assert_eq!(
        audit_rows, 0,
        "online detach/replace refusals must not record a successful audit mutation"
    );
    let outbox_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&state.pool)
        .await
        .expect("audit outbox count");
    assert_eq!(
        outbox_rows, 0,
        "online detach/replace refusals must not commit audit outbox"
    );
}

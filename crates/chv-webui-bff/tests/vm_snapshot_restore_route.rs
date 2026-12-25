#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! Route-level contract tests for `POST /v1/vms/snapshots/restore` and
//! `POST /v1/vms/snapshots/create`.
//!
//! Pins optional `expected_generation` parsing/forwarding, rejection of
//! malformed or unrepresentable generations before dispatch, typed
//! mutation-service error propagation (`Conflict` -> 409, `BadRequest` -> 400
//! rather than being masked as a 500), and server-side derivation of snapshot
//! memory metadata from VM state.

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
use chv_webui_bff::mutations::MutationService;
use chv_webui_bff::{AppState, BffError};
use sqlx::sqlite::SqlitePoolOptions;
use tower::ServiceExt;

const SNAPSHOT_PATH: &str = "/var/lib/chv/agent/vms/vm-snap-1/snapshots/snap-1";

#[derive(Clone, Copy)]
enum StubOutcome {
    Ok,
    Conflict,
    BadRequest,
}

struct RecordingMutations {
    calls: Mutex<Vec<String>>,
    outcome: StubOutcome,
}

impl RecordingMutations {
    fn new(outcome: StubOutcome) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            outcome,
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

fn restore_response(vm_id: &str) -> chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse {
    chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse {
        accepted: true,
        task_id: "restore-vm-snap-1".to_string(),
        vm_id: vm_id.to_string(),
        summary: "restore accepted".to_string(),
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
        vm_id: String,
        destination: String,
        requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("snapshot:{vm_id}:{destination}:{requested_by}"));
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse {
            accepted: true,
            task_id: "snapshot-vm".to_string(),
            vm_id,
            summary: "snapshot accepted".to_string(),
        })
    }
    async fn restore_snapshot(
        &self,
        vm_id: String,
        source: String,
        expected_generation: Option<u64>,
        requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        let generation = expected_generation
            .map(|g| g.to_string())
            .unwrap_or_else(|| "none".to_string());
        self.calls
            .lock()
            .unwrap()
            .push(format!("{vm_id}:{source}:{generation}:{requested_by}"));
        match self.outcome {
            StubOutcome::Ok => Ok(restore_response(&vm_id)),
            StubOutcome::Conflict => Err(BffError::Conflict(
                "snapshot restore conflicts with the current VM generation".into(),
            )),
            StubOutcome::BadRequest => Err(BffError::BadRequest(
                "snapshot restore is not permitted for this VM".into(),
            )),
        }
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

async fn seed_jwt_as(state: &AppState, role: &str) -> String {
    seed_jwt_as_user(state, &format!("u-{role}"), role).await
}

/// Seed a stopped VM owned by the operator plus one restore-ready snapshot.
async fn seed_snapshot(state: &AppState) -> String {
    let token = seed_jwt_as(state, "operator").await;
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('n-1', 'h-1', 'Node 1')",
    )
    .execute(&state.pool)
    .await
    .expect("seed node");
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('vm-snap-1', 'n-1', 'vm-snap-1', 'u-operator')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");
    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, health_status) \
         VALUES ('vm-snap-1', 1, 'Stopped', 'Healthy')",
    )
    .execute(&state.pool)
    .await
    .expect("seed observed state");
    sqlx::query(
        "INSERT INTO vm_snapshots \
         (snapshot_id, vm_id, name, description, snapshot_path, status) \
         VALUES ('snap-1', 'vm-snap-1', 'snap-1', 'seeded snapshot', ?, 'ready')",
    )
    .bind(SNAPSHOT_PATH)
    .execute(&state.pool)
    .await
    .expect("seed snapshot");
    token
}

/// Seed a VM with a hex id (the create route validates vm_id as hex) owned by
/// the operator, with the given observed power state.
async fn seed_creatable_vm(
    state: &AppState,
    runtime_status: &str,
    health_status: Option<&str>,
    observed_power_state: Option<&str>,
) -> String {
    let token = seed_jwt_as(state, "operator").await;
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('n-1', 'h-1', 'Node 1')",
    )
    .execute(&state.pool)
    .await
    .expect("seed node");
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abc123', 'n-1', 'abc123', 'u-operator')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");
    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, health_status, observed_power_state) \
         VALUES ('abc123', 1, ?, ?, ?)",
    )
    .bind(runtime_status)
    .bind(health_status)
    .bind(observed_power_state)
    .execute(&state.pool)
    .await
    .expect("seed observed state");
    token
}

async fn post_json(
    state: AppState,
    uri: &str,
    token: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state);
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
    };
    (status, body)
}

async fn post_restore(
    state: AppState,
    token: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    post_json(state, "/v1/vms/snapshots/restore", token, body).await
}

async fn post_create(
    state: AppState,
    token: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    post_json(state, "/v1/vms/snapshots/create", token, body).await
}

#[tokio::test]
async fn vm_snapshot_create_derives_memory_metadata_from_vm_state() {
    for (
        runtime_status,
        health_status,
        observed_power,
        client_includes_memory,
        expected_includes_memory,
    ) in [
        ("Running", Some("Healthy"), None, false, 1_i64),
        ("Paused", Some("Healthy"), None, false, 1_i64),
        ("Stopped", Some("Healthy"), Some("Paused"), false, 1_i64),
        ("Stopped", Some("Healthy"), Some("Running"), false, 1_i64),
        ("Stopped", Some("Healthy"), Some("Stopped"), true, 0_i64),
        ("Failed", Some("Healthy"), Some("Running"), true, 0_i64),
        ("Pending", Some("Healthy"), Some("Paused"), true, 0_i64),
        ("Stopped", Some("Unknown"), None, false, 1_i64),
    ] {
        let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
        let state = build_state(mutations.clone()).await;
        let token = seed_creatable_vm(&state, runtime_status, health_status, observed_power).await;

        let (status, response) = post_create(
            state.clone(),
            &token,
            serde_json::json!({
                "vm_id": "abc123",
                "name": "checkpoint",
                "description": "before upgrade",
                "includes_memory": client_includes_memory
            }),
        )
        .await;

        assert_eq!(
            status,
            StatusCode::OK,
            "{runtime_status}/{health_status:?}/{observed_power:?}: {response}"
        );
        assert_eq!(response["accepted"], serde_json::json!(true));
        assert!(
            response["warning"].is_null(),
            "server must not emit a memory-exclusion warning: {response}"
        );
        let snapshot_id = response["snapshot_id"]
            .as_str()
            .expect("snapshot create returns minted snapshot_id");
        let (description, includes_memory): (String, i64) = sqlx::query_as(
            "SELECT description, includes_memory FROM vm_snapshots WHERE snapshot_id = ?",
        )
        .bind(snapshot_id)
        .fetch_one(&state.pool)
        .await
        .expect("snapshot row exists");
        assert_eq!(description, "before upgrade");
        assert_eq!(
            includes_memory, expected_includes_memory,
            "{runtime_status}/{health_status:?}/{observed_power:?}: includes_memory must come from VM state, not the client payload"
        );
        assert_eq!(
            mutations.calls().len(),
            1,
            "{runtime_status}/{health_status:?}/{observed_power:?}: snapshot must dispatch once"
        );
        assert!(
            mutations.calls()[0].starts_with("snapshot:abc123:"),
            "unexpected mutation call: {:?}",
            mutations.calls()
        );
    }
}

#[tokio::test]
async fn vm_snapshot_list_returns_description() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations).await;
    let token = seed_snapshot(&state).await;

    let (status, response) = post_json(
        state,
        "/v1/vms/snapshots",
        &token,
        serde_json::json!({ "vm_id": "vm-snap-1" }),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{response}");
    let items = response["items"]
        .as_array()
        .expect("snapshot list returns items array");
    assert_eq!(items.len(), 1, "{response}");
    assert_eq!(items[0]["snapshot_id"], serde_json::json!("snap-1"));
    assert_eq!(
        items[0]["description"],
        serde_json::json!("seeded snapshot"),
        "list response must include the snapshot description: {response}"
    );
}

#[tokio::test]
async fn vm_snapshot_restore_forwards_optional_expected_generation() {
    for (suffix, generation_json, expected) in [
        ("absent", "", "none"),
        ("null", r#","expected_generation":null"#, "none"),
        ("zero", r#","expected_generation":0"#, "0"),
        ("positive", r#","expected_generation":7"#, "7"),
    ] {
        let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
        let state = build_state(mutations.clone()).await;
        let token = seed_snapshot(&state).await;
        let body: serde_json::Value =
            serde_json::from_str(&format!(r#"{{"snapshot_id":"snap-1"{generation_json}}}"#))
                .expect("valid test payload");

        let (status, response) = post_restore(state, &token, body).await;
        assert_eq!(status, StatusCode::OK, "{suffix}: {response}");
        assert_eq!(response["accepted"], serde_json::json!(true));
        assert_eq!(
            mutations.calls(),
            vec![format!("vm-snap-1:{SNAPSHOT_PATH}:{expected}:u-operator")],
            "{suffix}: mutation service must receive the parsed generation"
        );
    }
}

#[tokio::test]
async fn vm_snapshot_restore_rejects_malformed_expected_generation() {
    for malformed in [r#""7""#, "-1", "1.5", "true", "{}", "18446744073709551616"] {
        let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
        let state = build_state(mutations.clone()).await;
        let token = seed_snapshot(&state).await;
        let body: serde_json::Value = serde_json::from_str(&format!(
            r#"{{"snapshot_id":"snap-1","expected_generation":{malformed}}}"#
        ))
        .expect("valid malformed-generation payload");

        let (status, response) = post_restore(state, &token, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{malformed}: {response}");
        assert!(
            response["message"]
                .as_str()
                .unwrap_or_default()
                .contains("expected_generation"),
            "{malformed}: rejection must name the field: {response}"
        );
        assert!(
            mutations.calls().is_empty(),
            "{malformed}: malformed generation must not dispatch"
        );
    }
}

#[tokio::test]
async fn vm_snapshot_restore_rejects_out_of_i64_range_expected_generation() {
    for too_large in ["9223372036854775808", "18446744073709551615"] {
        let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
        let state = build_state(mutations.clone()).await;
        let token = seed_snapshot(&state).await;
        let body: serde_json::Value = serde_json::from_str(&format!(
            r#"{{"snapshot_id":"snap-1","expected_generation":{too_large}}}"#
        ))
        .expect("valid out-of-range payload");

        let (status, response) = post_restore(state, &token, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{too_large}: {response}");
        assert!(
            response["message"]
                .as_str()
                .unwrap_or_default()
                .contains("expected_generation")
                && response["message"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("signed 64-bit"),
            "{too_large}: rejection must explain signed 64-bit range: {response}"
        );
        assert!(
            mutations.calls().is_empty(),
            "{too_large}: out-of-range generation must not dispatch"
        );
    }
}

#[tokio::test]
async fn vm_snapshot_restore_rejects_corrupt_stored_path_as_internal() {
    let malformed_paths = [
        format!("{SNAPSHOT_PATH}/"),
        format!("{SNAPSHOT_PATH}\\evil"),
        SNAPSHOT_PATH.replace("/snapshots/", "/snapshots/./"),
        format!("{SNAPSHOT_PATH}\0"),
        format!("{SNAPSHOT_PATH}/{}", "a".repeat(4097)),
    ];
    for malformed in malformed_paths {
        let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
        let state = build_state(mutations.clone()).await;
        let token = seed_snapshot(&state).await;
        sqlx::query("UPDATE vm_snapshots SET snapshot_path = ? WHERE snapshot_id = 'snap-1'")
            .bind(&malformed)
            .execute(&state.pool)
            .await
            .expect("corrupt stored snapshot path");

        let (status, response) =
            post_restore(state, &token, serde_json::json!({"snapshot_id": "snap-1"})).await;
        assert_eq!(
            status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "malformed stored path [{}]: {response}",
            malformed.escape_debug()
        );
        assert_eq!(response["code"], serde_json::json!("INTERNAL_ERROR"));
        assert!(
            mutations.calls().is_empty(),
            "corrupt stored path must fail before dispatch: {}",
            malformed.escape_debug()
        );
    }
}

#[tokio::test]
async fn vm_snapshot_restore_preserves_typed_mutation_errors() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Conflict));
    let state = build_state(mutations.clone()).await;
    let token = seed_snapshot(&state).await;
    let (status, response) = post_restore(
        state,
        &token,
        serde_json::json!({"snapshot_id": "snap-1", "expected_generation": 7}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert_eq!(response["code"], serde_json::json!("CONFLICT"));
    assert!(
        response["message"]
            .as_str()
            .unwrap_or_default()
            .contains("current VM generation"),
        "conflict message must be preserved: {response}"
    );
    assert_eq!(
        mutations.calls(),
        vec![format!("vm-snap-1:{SNAPSHOT_PATH}:7:u-operator")]
    );

    let mutations = Arc::new(RecordingMutations::new(StubOutcome::BadRequest));
    let state = build_state(mutations.clone()).await;
    let token = seed_snapshot(&state).await;
    let (status, response) =
        post_restore(state, &token, serde_json::json!({"snapshot_id": "snap-1"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    assert_eq!(response["code"], serde_json::json!("BAD_REQUEST"));
    assert!(
        response["message"]
            .as_str()
            .unwrap_or_default()
            .contains("not permitted for this VM"),
        "bad-request message must be preserved: {response}"
    );
    assert_eq!(
        mutations.calls(),
        vec![format!("vm-snap-1:{SNAPSHOT_PATH}:none:u-operator")]
    );
}

/// P5-L4: restore remains operator/admin-gated and owner-scoped. Anonymous,
/// viewer, and non-owner operator callers are refused before any dispatch;
/// an admin can restore another owner's snapshot. The caller's positive
/// expected_generation is forwarded unchanged.
#[tokio::test]
async fn vm_snapshot_restore_enforces_auth_ownership_and_forwards_admin_generation() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let owner_token = seed_snapshot(&state).await;
    let viewer_token = seed_jwt_as_user(&state, "u-viewer-restore", "viewer").await;
    let other_operator_token =
        seed_jwt_as_user(&state, "u-other-operator-restore", "operator").await;
    let admin_token = seed_jwt_as_user(&state, "u-admin-restore", "admin").await;
    let body = serde_json::json!({"snapshot_id": "snap-1", "expected_generation": 1});

    // No bearer token -> 401, nothing dispatched.
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
    let req = Request::builder()
        .method("POST")
        .uri("/v1/vms/snapshots/restore")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert!(mutations.calls().is_empty());

    // Viewer and a different operator are refused before dispatch.
    for (role, token) in [
        ("viewer", &viewer_token),
        ("non-owner operator", &other_operator_token),
    ] {
        let (status, response) = post_restore(state.clone(), token, body.clone()).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{role} restore must be refused: {response}"
        );
        assert!(
            mutations.calls().is_empty(),
            "{role} refusal must not dispatch restore"
        );
    }

    // Owner operator succeeds and forwards the observed generation.
    let (status, response) = post_restore(state.clone(), &owner_token, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(
        mutations.calls(),
        vec![format!("vm-snap-1:{SNAPSHOT_PATH}:1:u-operator")]
    );
    mutations.calls.lock().unwrap().clear();

    // Admin bypasses the owner check and forwards the observed generation.
    let (status, response) = post_restore(state, &admin_token, body).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(
        mutations.calls(),
        vec![format!("vm-snap-1:{SNAPSHOT_PATH}:1:u-admin-restore")]
    );
}

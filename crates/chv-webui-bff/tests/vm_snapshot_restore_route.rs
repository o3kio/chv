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

use std::path::{Path, PathBuf};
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedRestore {
    vm_id: String,
    source: String,
    expected_generation: Option<u64>,
    restore_options: chv_common::restore_options::RestoreOptions,
    requested_by: String,
    has_audit_ticket: bool,
}

struct RecordingMutations {
    calls: Mutex<Vec<String>>,
    restore_calls: Mutex<Vec<RecordedRestore>>,
    outcome: StubOutcome,
}

impl RecordingMutations {
    fn new(outcome: StubOutcome) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            restore_calls: Mutex::new(Vec::new()),
            outcome,
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn restore_calls(&self) -> Vec<RecordedRestore> {
        self.restore_calls.lock().unwrap().clone()
    }

    fn record_restore(
        &self,
        vm_id: String,
        source: String,
        expected_generation: Option<u64>,
        restore_options: chv_common::restore_options::RestoreOptions,
        requested_by: String,
        has_audit_ticket: bool,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        let generation = expected_generation
            .map(|g| g.to_string())
            .unwrap_or_else(|| "none".to_string());
        self.calls
            .lock()
            .unwrap()
            .push(format!("{vm_id}:{source}:{generation}:{requested_by}"));
        self.restore_calls.lock().unwrap().push(RecordedRestore {
            vm_id: vm_id.clone(),
            source,
            expected_generation,
            restore_options,
            requested_by,
            has_audit_ticket,
        });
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
        self.record_restore(
            vm_id,
            source,
            expected_generation,
            chv_common::restore_options::RestoreOptions::default(),
            requested_by,
            false,
        )
    }

    async fn restore_snapshot_with_options_and_audit(
        &self,
        vm_id: String,
        source: String,
        expected_generation: Option<u64>,
        restore_options: chv_common::restore_options::RestoreOptions,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.record_restore(
            vm_id,
            source,
            expected_generation,
            restore_options,
            requested_by,
            audit.is_some(),
        )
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
    build_state_with_runtime_dir(mutations, PathBuf::from("/var/lib/chv/agent")).await
}

async fn build_state_with_runtime_dir(
    mutations: Arc<RecordingMutations>,
    agent_runtime_dir: PathBuf,
) -> AppState {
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
        agent_runtime_dir,
        cache: chv_webui_bff::BffCache::new(5),
        clock: Arc::new(SystemClock),
    }
}

async fn seed_snapshot_with_path(state: &AppState, snapshot_path: &Path) -> String {
    let token = seed_snapshot(state).await;
    sqlx::query("UPDATE vm_snapshots SET snapshot_path = ? WHERE snapshot_id = 'snap-1'")
        .bind(snapshot_path.to_string_lossy().to_string())
        .execute(&state.pool)
        .await
        .expect("update snapshot path");
    token
}

fn seed_snapshot_artifact(snapshot_path: &Path) {
    std::fs::create_dir_all(snapshot_path).expect("snapshot artifact dir");
    std::fs::write(snapshot_path.join("config.json"), b"{}").expect("config artifact");
    std::fs::write(snapshot_path.join("state.json"), b"{}").expect("state artifact");
    std::fs::write(snapshot_path.join("memory-ranges"), b"").expect("memory-ranges artifact");
}

fn valid_restore_pin(canonical_snapshot_path: &Path) -> chv_common::restore_pin::RestorePin {
    let canonical_snapshot_path = canonical_snapshot_path.to_string_lossy().to_string();
    chv_common::restore_pin::RestorePin {
        schema_version: chv_common::restore_pin::RESTORE_PIN_SCHEMA_VERSION,
        memory_restore_mode: chv_common::restore_options::MemoryRestoreMode::OnDemand,
        canonical_snapshot_path,
        staging_snapshot_path: None,
        canonical_artifacts: chv_common::restore_pin::PIN_SNAPSHOT_ARTIFACTS
            .iter()
            .map(|name| chv_common::restore_pin::SnapshotFileFingerprint {
                name: (*name).to_string(),
                size: 0,
                sha256: "0".repeat(64),
            })
            .collect(),
        staging_artifacts: Vec::new(),
    }
}

fn write_restore_pin(
    runtime_dir: &Path,
    vm_id: &str,
    pin: &chv_common::restore_pin::RestorePin,
) -> PathBuf {
    let vm_dir = runtime_dir.join("vms").join(vm_id);
    std::fs::create_dir_all(&vm_dir).expect("vm runtime dir");
    let path = vm_dir.join(chv_common::restore_pin::RESTORE_PIN_FILE);
    std::fs::write(&path, serde_json::to_vec(pin).expect("serialize pin")).expect("write pin");
    path
}

async fn snapshot_row_count(state: &AppState, snapshot_id: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM vm_snapshots WHERE snapshot_id = ?")
        .bind(snapshot_id)
        .fetch_one(&state.pool)
        .await
        .expect("count snapshot rows")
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
        let (
            description,
            includes_memory,
            row_status,
            operation_id,
            snapshot_path,
            dispatch_correlation_id,
        ): (String, i64, String, Option<String>, String, Option<String>) = sqlx::query_as(
            "SELECT description, includes_memory, status, operation_id, snapshot_path, \
                    dispatch_correlation_id \
             FROM vm_snapshots WHERE snapshot_id = ?",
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
        assert_eq!(row_status, "creating");
        assert_eq!(
            operation_id.as_deref(),
            Some(response["task_id"].as_str().unwrap_or_default()),
            "{runtime_status}/{health_status:?}/{observed_power:?}: accepted dispatch must durably link the row to its task"
        );
        assert_eq!(
            dispatch_correlation_id.as_deref(),
            Some(snapshot_path.as_str()),
            "{runtime_status}/{health_status:?}/{observed_power:?}: creating row must durably carry its dispatch correlation"
        );
        assert_eq!(
            snapshot_path,
            format!("/var/lib/chv/agent/vms/abc123/snapshots/{snapshot_id}"),
            "dispatch correlation must equal the unique snapshot destination sent to the control plane"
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
async fn vm_snapshot_restore_accepts_explicit_observed_stopped_after_clean_stop() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let token = seed_snapshot(&state).await;
    // Core-managed shape after a producer-side proven clean stop: health is
    // Unknown (not measured) but the explicit observed power is Stopped.
    sqlx::query(
        "UPDATE vm_observed_state SET runtime_status = 'Stopped', \
         health_status = 'Unknown', observed_power_state = 'Stopped' \
         WHERE vm_id = 'vm-snap-1'",
    )
    .execute(&state.pool)
    .await
    .expect("seed explicit observed Stopped");

    let (status, response) =
        post_restore(state, &token, serde_json::json!({"snapshot_id": "snap-1"})).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["accepted"], serde_json::json!(true));
    assert_eq!(
        mutations.calls().len(),
        1,
        "explicit observed Stopped must pass the power gate and dispatch restore"
    );
}

#[tokio::test]
async fn vm_snapshot_restore_still_refuses_unknown_observed_power() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let token = seed_snapshot(&state).await;
    // Desired/runtime Stopped with no explicit observation and unknown
    // health must remain fail-closed: desired state is never proof. This is
    // also the immediate post-`StopVm` window before the next telemetry tick
    // persists the producer-side proven `Stopped` observation.
    sqlx::query(
        "UPDATE vm_observed_state SET runtime_status = 'Stopped', \
         health_status = 'Unknown', observed_power_state = NULL \
         WHERE vm_id = 'vm-snap-1'",
    )
    .execute(&state.pool)
    .await
    .expect("seed unknown observed power");

    let (status, response) =
        post_restore(state, &token, serde_json::json!({"snapshot_id": "snap-1"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    assert!(
        response["message"]
            .as_str()
            .unwrap_or_default()
            .contains("unknown (core-managed)"),
        "{response}"
    );
    assert!(
        mutations.calls().is_empty(),
        "unknown observed power must never dispatch restore"
    );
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

#[tokio::test]
async fn vm_snapshot_restore_forwards_restore_options_and_warns_for_ondemand() {
    use chv_common::restore_options::{MemoryRestoreMode, RestoreOptions};

    let cases = [
        (
            "omitted",
            serde_json::json!({}),
            RestoreOptions::default(),
            false,
        ),
        (
            "explicit defaults",
            serde_json::json!({"prefault": false, "memory_restore_mode": "Copy"}),
            RestoreOptions {
                prefault: Some(false),
                memory_restore_mode: Some(MemoryRestoreMode::Copy),
            },
            false,
        ),
        (
            "prefault override",
            serde_json::json!({"prefault": true}),
            RestoreOptions {
                prefault: Some(true),
                memory_restore_mode: None,
            },
            false,
        ),
        (
            "prefault null plus canonicalized copy",
            serde_json::json!({"prefault": null, "memory_restore_mode": "copy"}),
            RestoreOptions {
                prefault: None,
                memory_restore_mode: Some(MemoryRestoreMode::Copy),
            },
            false,
        ),
        (
            "ondemand case-insensitive alias",
            serde_json::json!({"memory_restore_mode": "on_demand"}),
            RestoreOptions {
                prefault: None,
                memory_restore_mode: Some(MemoryRestoreMode::OnDemand),
            },
            true,
        ),
        (
            "ondemand canonical",
            serde_json::json!({"prefault": false, "memory_restore_mode": "OnDemand"}),
            RestoreOptions {
                prefault: Some(false),
                memory_restore_mode: Some(MemoryRestoreMode::OnDemand),
            },
            true,
        ),
    ];

    for (label, fields, expected_options, expect_warning) in cases {
        let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
        let state = build_state(mutations.clone()).await;
        let token = seed_snapshot(&state).await;
        let mut body = serde_json::json!({"snapshot_id": "snap-1"});
        if let Some(object) = fields.as_object() {
            for (key, value) in object {
                body[key] = value.clone();
            }
        }

        let (status, response) = post_restore(state, &token, body).await;
        assert_eq!(status, StatusCode::OK, "{label}: {response}");
        assert_eq!(response["accepted"], serde_json::json!(true), "{label}");
        if expect_warning {
            let warning = response["warning"]
                .as_str()
                .unwrap_or_else(|| panic!("{label}: expected OnDemand warning: {response}"));
            assert!(warning.contains("OnDemand"), "{label}: {warning}");
            assert!(warning.contains("snap-1"), "{label}: {warning}");
            assert!(warning.contains("refused"), "{label}: {warning}");
        } else {
            assert!(
                response.get("warning").is_none(),
                "{label}: omitted/default restore must not add warning: {response}"
            );
        }

        let recorded = mutations.restore_calls();
        assert_eq!(recorded.len(), 1, "{label}: one dispatch");
        assert_eq!(recorded[0].vm_id, "vm-snap-1", "{label}");
        assert_eq!(recorded[0].source, SNAPSHOT_PATH, "{label}");
        assert_eq!(recorded[0].expected_generation, None, "{label}");
        assert_eq!(recorded[0].restore_options, expected_options, "{label}");
        assert_eq!(recorded[0].requested_by, "u-operator", "{label}");
        assert!(
            recorded[0].has_audit_ticket,
            "{label}: audit ticket must reach adapter"
        );
    }
}

#[tokio::test]
async fn vm_snapshot_restore_rejects_invalid_restore_options_before_lookup_or_dispatch() {
    let invalid_cases: [(&str, serde_json::Value, &str); 6] = [
        (
            "prefault string",
            serde_json::json!({"prefault": "true"}),
            "prefault must be a JSON boolean",
        ),
        (
            "prefault number",
            serde_json::json!({"prefault": 1}),
            "prefault must be a JSON boolean",
        ),
        (
            "mode number",
            serde_json::json!({"memory_restore_mode": 1}),
            "memory_restore_mode must be a string",
        ),
        (
            "unknown mode",
            serde_json::json!({"memory_restore_mode": "Bogus"}),
            "memory_restore_mode must be 'Copy' or 'OnDemand'",
        ),
        (
            "empty mode",
            serde_json::json!({"memory_restore_mode": ""}),
            "memory_restore_mode must be 'Copy' or 'OnDemand'",
        ),
        (
            "prefault plus ondemand",
            serde_json::json!({"prefault": true, "memory_restore_mode": "OnDemand"}),
            "'prefault' cannot be combined with 'memory_restore_mode=ondemand'",
        ),
    ];

    for (label, fields, expected_message) in invalid_cases {
        let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
        let state = build_state(mutations.clone()).await;
        let token = seed_snapshot(&state).await;
        let mut body = serde_json::json!({"snapshot_id": "snap-1"});
        if let Some(object) = fields.as_object() {
            for (key, value) in object {
                body[key] = value.clone();
            }
        }

        let (status, response) = post_restore(state, &token, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {response}");
        let message = response["message"].as_str().unwrap_or_default();
        assert!(
            message.contains(expected_message),
            "{label}: rejection must explain {expected_message:?}: {response}"
        );
        assert!(
            mutations.restore_calls().is_empty(),
            "{label}: invalid restore options must not dispatch"
        );
    }

    // Validation precedes snapshot lookup: an invalid options payload with an
    // unknown snapshot id is still a 400, not a 404.
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let token = seed_jwt_as(&state, "operator").await;
    let (status, response) = post_restore(
        state,
        &token,
        serde_json::json!({
            "snapshot_id": "snap-missing",
            "prefault": true,
            "memory_restore_mode": "OnDemand"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    assert!(
        response["message"]
            .as_str()
            .unwrap_or_default()
            .contains("'prefault' cannot be combined with 'memory_restore_mode=ondemand'"),
        "{response}"
    );
    assert!(mutations.restore_calls().is_empty());
}

#[tokio::test]
async fn vm_snapshot_restore_explicit_options_enforce_auth_and_ownership() {
    use chv_common::restore_options::{MemoryRestoreMode, RestoreOptions};

    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let owner_token = seed_snapshot(&state).await;
    let viewer_token = seed_jwt_as_user(&state, "u-viewer-options", "viewer").await;
    let other_operator_token = seed_jwt_as_user(&state, "u-other-options", "operator").await;
    let admin_token = seed_jwt_as_user(&state, "u-admin-options", "admin").await;
    let body = serde_json::json!({
        "snapshot_id": "snap-1",
        "prefault": true,
        "memory_restore_mode": "Copy"
    });
    let expected_options = RestoreOptions {
        prefault: Some(true),
        memory_restore_mode: Some(MemoryRestoreMode::Copy),
    };

    for (role, token) in [
        ("viewer", &viewer_token),
        ("non-owner operator", &other_operator_token),
    ] {
        let (status, response) = post_restore(state.clone(), token, body.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{role}: {response}");
        assert!(
            mutations.restore_calls().is_empty(),
            "{role}: refusal must not dispatch explicit restore options"
        );
    }

    let (status, response) = post_restore(state.clone(), &owner_token, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(
        mutations.restore_calls()[0].restore_options,
        expected_options
    );
    assert_eq!(mutations.restore_calls()[0].requested_by, "u-operator");
    mutations.calls.lock().unwrap().clear();
    mutations.restore_calls.lock().unwrap().clear();

    let (status, response) = post_restore(state, &admin_token, body).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(
        mutations.restore_calls()[0].restore_options,
        expected_options
    );
    assert_eq!(mutations.restore_calls()[0].requested_by, "u-admin-options");
}

#[tokio::test]
async fn vm_snapshot_delete_refuses_while_ondemand_pin_protects_snapshot() {
    let temp = tempfile::tempdir().expect("runtime tempdir");
    let runtime_dir = temp.path().to_path_buf();
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state_with_runtime_dir(mutations.clone(), runtime_dir.clone()).await;
    let snapshot_path = runtime_dir.join("vms/vm-snap-1/snapshots/snap-1");
    let token = seed_snapshot_with_path(&state, &snapshot_path).await;
    seed_snapshot_artifact(&snapshot_path);
    let pin = valid_restore_pin(&snapshot_path);
    let pin_path = write_restore_pin(&runtime_dir, "vm-snap-1", &pin);

    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/snapshots/delete",
        &token,
        serde_json::json!({"snapshot_id": "snap-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert_eq!(
        response["code"],
        serde_json::json!("SNAPSHOT_IN_USE_BY_ONDEMAND_RESTORE"),
        "{response}"
    );
    let message = response["message"].as_str().unwrap_or_default();
    assert!(message.contains("OnDemand"), "{response}");
    assert!(message.contains("snap-1"), "{response}");
    assert!(message.contains("stop or delete"), "{response}");
    assert_eq!(
        snapshot_row_count(&state, "snap-1").await,
        1,
        "refused delete must keep the snapshot row"
    );
    assert!(
        snapshot_path.join("state.json").exists(),
        "refused delete must keep the snapshot artifacts"
    );
    assert!(pin_path.exists(), "refused delete must not clear the pin");
    assert!(mutations.calls().is_empty());
}

#[tokio::test]
async fn vm_snapshot_delete_fails_closed_on_invalid_or_unsafe_pin() {
    #[derive(Clone, Copy)]
    enum BadPin {
        Malformed,
        Symlink,
        Oversized,
    }

    for (label, kind) in [
        ("malformed JSON", BadPin::Malformed),
        ("symlink", BadPin::Symlink),
        ("oversized", BadPin::Oversized),
    ] {
        let temp = tempfile::tempdir().expect("runtime tempdir");
        let runtime_dir = temp.path().to_path_buf();
        let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
        let state = build_state_with_runtime_dir(mutations.clone(), runtime_dir.clone()).await;
        let snapshot_path = runtime_dir.join("vms/vm-snap-1/snapshots/snap-1");
        let token = seed_snapshot_with_path(&state, &snapshot_path).await;
        seed_snapshot_artifact(&snapshot_path);
        let vm_dir = runtime_dir.join("vms/vm-snap-1");
        std::fs::create_dir_all(&vm_dir).expect("vm dir");
        let pin_path = vm_dir.join(chv_common::restore_pin::RESTORE_PIN_FILE);
        match kind {
            BadPin::Malformed => {
                std::fs::write(&pin_path, b"{not-json").expect("write malformed pin");
            }
            BadPin::Symlink => {
                let external = runtime_dir.join("external-pin.json");
                std::fs::write(
                    &external,
                    serde_json::to_vec(&valid_restore_pin(&snapshot_path)).expect("pin json"),
                )
                .expect("write external pin");
                std::os::unix::fs::symlink(&external, &pin_path).expect("symlink pin");
            }
            BadPin::Oversized => {
                let oversized = vec![
                    b'a';
                    usize::try_from(chv_common::restore_pin::MAX_RESTORE_PIN_BYTES)
                        .unwrap()
                        + 1
                ];
                std::fs::write(&pin_path, oversized).expect("write oversized pin");
            }
        }

        let (status, response) = post_json(
            state.clone(),
            "/v1/vms/snapshots/delete",
            &token,
            serde_json::json!({"snapshot_id": "snap-1"}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{label}: {response}");
        assert_eq!(
            response["code"],
            serde_json::json!("SNAPSHOT_RESTORE_GUARD_INVALID"),
            "{label}: {response}"
        );
        assert!(
            response["message"]
                .as_str()
                .unwrap_or_default()
                .contains("refusing snapshot delete"),
            "{label}: {response}"
        );
        assert_eq!(
            snapshot_row_count(&state, "snap-1").await,
            1,
            "{label}: invalid pin state must keep the snapshot row"
        );
        assert!(
            snapshot_path.join("state.json").exists(),
            "{label}: invalid pin state must keep snapshot artifacts"
        );
        assert!(mutations.calls().is_empty());
    }
}

#[tokio::test]
async fn vm_snapshot_delete_waits_for_shared_restore_guard_and_then_refuses_pin() {
    let temp = tempfile::tempdir().expect("runtime tempdir");
    let runtime_dir = temp.path().to_path_buf();
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state_with_runtime_dir(mutations.clone(), runtime_dir.clone()).await;
    let snapshot_path = runtime_dir.join("vms/vm-snap-1/snapshots/snap-1");
    let token = seed_snapshot_with_path(&state, &snapshot_path).await;
    seed_snapshot_artifact(&snapshot_path);
    let vm_dir = runtime_dir.join("vms/vm-snap-1");
    std::fs::create_dir_all(&vm_dir).expect("vm dir");

    // Simulate a runtime restore critical section: hold the shared lock from
    // before pin creation, then publish the durable pin before releasing it.
    let guard = chv_common::restore_pin::acquire_restore_guard_lock_at_vm_dir(&vm_dir)
        .expect("acquire shared restore guard");
    let delete_state = state.clone();
    let delete_token = token.clone();
    let mut delete = tokio::spawn(async move {
        post_json(
            delete_state,
            "/v1/vms/snapshots/delete",
            &delete_token,
            serde_json::json!({"snapshot_id": "snap-1"}),
        )
        .await
    });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(250), &mut delete)
            .await
            .is_err(),
        "snapshot delete must block while the shared restore guard is held"
    );
    let pin = valid_restore_pin(&snapshot_path);
    write_restore_pin(&runtime_dir, "vm-snap-1", &pin);
    drop(guard);

    let (status, response) = delete.await.expect("delete task");
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert_eq!(
        response["code"],
        serde_json::json!("SNAPSHOT_IN_USE_BY_ONDEMAND_RESTORE"),
        "{response}"
    );
    assert_eq!(snapshot_row_count(&state, "snap-1").await, 1);
    assert!(snapshot_path.join("state.json").is_file());
    assert!(mutations.calls().is_empty());
}

#[tokio::test]
async fn vm_snapshot_delete_without_matching_pin_is_unchanged() {
    let temp = tempfile::tempdir().expect("runtime tempdir");
    let runtime_dir = temp.path().to_path_buf();
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state_with_runtime_dir(mutations.clone(), runtime_dir.clone()).await;
    let snapshot_path = runtime_dir.join("vms/vm-snap-1/snapshots/snap-1");
    let token = seed_snapshot_with_path(&state, &snapshot_path).await;
    seed_snapshot_artifact(&snapshot_path);

    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/snapshots/delete",
        &token,
        serde_json::json!({"snapshot_id": "snap-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["accepted"], serde_json::json!(true));
    assert_eq!(snapshot_row_count(&state, "snap-1").await, 0);
    assert!(
        !snapshot_path.exists(),
        "default delete must still remove the snapshot artifact"
    );

    // A pin protecting a different snapshot of the same VM must not block
    // deleting this snapshot.
    let state = build_state_with_runtime_dir(mutations, runtime_dir.clone()).await;
    let snapshot_path = runtime_dir.join("vms/vm-snap-1/snapshots/snap-1");
    let token = seed_snapshot_with_path(&state, &snapshot_path).await;
    seed_snapshot_artifact(&snapshot_path);
    let other_path = runtime_dir.join("vms/vm-snap-1/snapshots/snap-2");
    let pin = valid_restore_pin(&other_path);
    write_restore_pin(&runtime_dir, "vm-snap-1", &pin);
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/snapshots/delete",
        &token,
        serde_json::json!({"snapshot_id": "snap-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(snapshot_row_count(&state, "snap-1").await, 0);
    assert!(!snapshot_path.exists());
}

async fn seed_snapshot_operation(
    state: &AppState,
    operation_id: &str,
    status: &str,
    resource_id: Option<&str>,
    error_code: Option<&str>,
    error_message: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
              status, error_code, error_message) \
         VALUES (?, ?, 'vm', ?, 'SnapshotVm', ?, ?, ?)",
    )
    .bind(operation_id)
    .bind(format!("idem-{operation_id}"))
    .bind(resource_id)
    .bind(status)
    .bind(error_code)
    .bind(error_message)
    .execute(&state.pool)
    .await
    .expect("seed snapshot operation");
}

async fn insert_snapshot_row(
    state: &AppState,
    snapshot_id: &str,
    vm_id: &str,
    status: &str,
    operation_id: Option<&str>,
    snapshot_path: &str,
) {
    sqlx::query(
        "INSERT INTO vm_snapshots \
             (snapshot_id, vm_id, name, description, snapshot_path, status, operation_id) \
         VALUES (?, ?, ?, 'test snapshot', ?, ?, ?)",
    )
    .bind(snapshot_id)
    .bind(vm_id)
    .bind(snapshot_id)
    .bind(snapshot_path)
    .bind(status)
    .bind(operation_id)
    .execute(&state.pool)
    .await
    .expect("seed snapshot row");
}

async fn insert_unlinked_correlated_snapshot_row(
    state: &AppState,
    snapshot_id: &str,
    vm_id: &str,
    snapshot_path: &str,
) {
    sqlx::query(
        "INSERT INTO vm_snapshots \
             (snapshot_id, vm_id, name, description, snapshot_path, status, \
              dispatch_correlation_id) \
         VALUES (?, ?, ?, 'test snapshot', ?, 'creating', ?)",
    )
    .bind(snapshot_id)
    .bind(vm_id)
    .bind(snapshot_id)
    .bind(snapshot_path)
    .bind(snapshot_path)
    .execute(&state.pool)
    .await
    .expect("seed unlinked correlated snapshot row");
}

async fn seed_snapshot_operation_with_correlation(
    state: &AppState,
    operation_id: &str,
    status: &str,
    resource_id: Option<&str>,
    error_code: Option<&str>,
    error_message: Option<&str>,
    correlation_id: &str,
) {
    sqlx::query(
        "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
              status, error_code, error_message, correlation_id) \
         VALUES (?, ?, 'vm', ?, 'SnapshotVm', ?, ?, ?, ?)",
    )
    .bind(operation_id)
    .bind(format!("idem-{operation_id}"))
    .bind(resource_id)
    .bind(status)
    .bind(error_code)
    .bind(error_message)
    .bind(correlation_id)
    .execute(&state.pool)
    .await
    .expect("seed correlated snapshot operation");
}

async fn snapshot_row(
    state: &AppState,
    snapshot_id: &str,
) -> (String, Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT status, error_code, error_message FROM vm_snapshots WHERE snapshot_id = ?",
    )
    .bind(snapshot_id)
    .fetch_one(&state.pool)
    .await
    .expect("snapshot row status")
}

#[tokio::test]
async fn vm_snapshot_list_reconciles_terminal_operations_and_fails_closed() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations).await;
    let token = seed_snapshot(&state).await;

    // Turn the seeded ready row back into a linked creating row whose
    // SnapshotVm operation is terminal Succeeded.
    sqlx::query(
        "UPDATE vm_snapshots SET status = 'creating', operation_id = 'op-succeed' \
         WHERE snapshot_id = 'snap-1'",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    seed_snapshot_operation(
        &state,
        "op-succeed",
        "Succeeded",
        Some("vm-snap-1"),
        None,
        None,
    )
    .await;
    seed_snapshot_operation(
        &state,
        "op-fail",
        "Failed",
        Some("vm-snap-1"),
        Some("CH_SNAPSHOT_FAILED"),
        Some("Cloud Hypervisor destination is not a directory"),
    )
    .await;
    seed_snapshot_operation(
        &state,
        "op-running",
        "Running",
        Some("vm-snap-1"),
        None,
        None,
    )
    .await;
    seed_snapshot_operation(
        &state,
        "op-wrong-vm",
        "Succeeded",
        Some("vm-other"),
        None,
        None,
    )
    .await;
    for (id, status, operation) in [
        ("snap-fail", "creating", Some("op-fail")),
        ("snap-running", "creating", Some("op-running")),
        ("snap-missing", "creating", Some("op-missing")),
        ("snap-wrong-vm", "creating", Some("op-wrong-vm")),
        ("snap-legacy", "creating", None),
    ] {
        let path = format!("/var/lib/chv/vms/vm-snap-1/snapshots/{id}");
        insert_snapshot_row(&state, id, "vm-snap-1", status, operation, &path).await;
    }

    for pass in 0..2 {
        let (status, response) = post_json(
            state.clone(),
            "/v1/vms/snapshots",
            &token,
            serde_json::json!({ "vm_id": "vm-snap-1" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "pass {pass}: {response}");
        let items = response["items"].as_array().expect("items");
        let by_id = |id: &str| {
            items
                .iter()
                .find(|item| item["snapshot_id"] == serde_json::json!(id))
                .unwrap_or_else(|| panic!("pass {pass}: missing {id}: {response}"))
        };
        assert_eq!(by_id("snap-1")["status"], "ready", "pass {pass}");
        assert_eq!(by_id("snap-fail")["status"], "failed", "pass {pass}");
        assert_eq!(
            by_id("snap-fail")["error_code"],
            serde_json::json!("CH_SNAPSHOT_FAILED"),
            "pass {pass}"
        );
        assert_eq!(
            by_id("snap-fail")["error_message"],
            serde_json::json!("Cloud Hypervisor destination is not a directory"),
            "pass {pass}"
        );
        for id in [
            "snap-running",
            "snap-missing",
            "snap-wrong-vm",
            "snap-legacy",
        ] {
            assert_eq!(
                by_id(id)["status"],
                "creating",
                "pass {pass}: {id} must fail closed as creating"
            );
        }
    }
    assert_eq!(snapshot_row(&state, "snap-1").await.0, "ready");
    assert_eq!(snapshot_row(&state, "snap-fail").await.0, "failed");
    assert_eq!(snapshot_row(&state, "snap-legacy").await.0, "creating");
}

#[tokio::test]
async fn vm_snapshot_list_recovers_accepted_crash_and_fails_rejected_crash_only_after_dispatch() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let token = seed_snapshot(&state).await;
    let accepted_path = "/var/lib/chv/agent/vms/vm-snap-1/snapshots/snap-unlinked-accept";
    let rejected_path = "/var/lib/chv/agent/vms/vm-snap-1/snapshots/snap-unlinked-reject";
    let ambiguous_path = "/var/lib/chv/agent/vms/vm-snap-1/snapshots/snap-unlinked-ambiguous";

    // Crash after control-plane accept but before the BFF link UPDATE: the
    // durable correlation recovers the exact Succeeded operation.
    insert_unlinked_correlated_snapshot_row(
        &state,
        "snap-unlinked-accept",
        "vm-snap-1",
        accepted_path,
    )
    .await;
    seed_snapshot_operation_with_correlation(
        &state,
        "op-unlinked-accept",
        "Succeeded",
        Some("vm-snap-1"),
        None,
        None,
        accepted_path,
    )
    .await;

    // Crash after control-plane rejection (or before acceptance) with no
    // operation row and no active in-process dispatch: fail-secure cleanup.
    insert_unlinked_correlated_snapshot_row(
        &state,
        "snap-unlinked-reject",
        "vm-snap-1",
        rejected_path,
    )
    .await;

    // Ambiguous duplicate operations sharing one correlation stay creating.
    insert_unlinked_correlated_snapshot_row(
        &state,
        "snap-unlinked-ambiguous",
        "vm-snap-1",
        ambiguous_path,
    )
    .await;
    for operation_id in ["op-ambiguous-a", "op-ambiguous-b"] {
        seed_snapshot_operation_with_correlation(
            &state,
            operation_id,
            "Succeeded",
            Some("vm-snap-1"),
            None,
            None,
            ambiguous_path,
        )
        .await;
    }

    for pass in 0..2 {
        let (status, response) = post_json(
            state.clone(),
            "/v1/vms/snapshots",
            &token,
            serde_json::json!({ "vm_id": "vm-snap-1" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "pass {pass}: {response}");
        let items = response["items"].as_array().expect("items");
        let by_id = |id: &str| {
            items
                .iter()
                .find(|item| item["snapshot_id"] == serde_json::json!(id))
                .unwrap_or_else(|| panic!("pass {pass}: missing {id}: {response}"))
        };

        let accepted = by_id("snap-unlinked-accept");
        assert_eq!(accepted["status"], "ready", "pass {pass}: {accepted}");
        assert_eq!(
            accepted["operation_id"],
            serde_json::json!("op-unlinked-accept"),
            "pass {pass}: {accepted}"
        );
        assert_eq!(accepted["size_bytes"], serde_json::json!(0));

        let rejected = by_id("snap-unlinked-reject");
        assert_eq!(rejected["status"], "failed", "pass {pass}: {rejected}");
        assert_eq!(
            rejected["error_code"],
            serde_json::json!("DISPATCH_UNLINKED"),
            "pass {pass}: {rejected}"
        );
        assert!(rejected["operation_id"].is_null());
        assert_eq!(rejected["size_bytes"], serde_json::json!(0));

        let ambiguous = by_id("snap-unlinked-ambiguous");
        assert_eq!(ambiguous["status"], "creating", "pass {pass}: {ambiguous}");
        assert!(ambiguous["operation_id"].is_null());
    }

    // The recovered accepted row restores; the failed rejected row refuses
    // restore and never dispatches.
    let (status, response) = post_restore(
        state.clone(),
        &token,
        serde_json::json!({"snapshot_id": "snap-unlinked-accept"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(mutations.calls().len(), 1);
    let (status, response) = post_restore(
        state.clone(),
        &token,
        serde_json::json!({"snapshot_id": "snap-unlinked-reject"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert_eq!(
        mutations.calls().len(),
        1,
        "failed rejected row must not dispatch restore"
    );
}

#[tokio::test]
async fn vm_snapshot_restore_reconciles_and_refuses_non_ready_rows() {
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state(mutations.clone()).await;
    let token = seed_snapshot(&state).await;

    // Legacy unlinked creating row fails closed.
    sqlx::query("UPDATE vm_snapshots SET status = 'creating', operation_id = NULL WHERE snapshot_id = 'snap-1'")
        .execute(&state.pool)
        .await
        .unwrap();
    let (status, response) = post_restore(
        state.clone(),
        &token,
        serde_json::json!({"snapshot_id": "snap-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert!(
        response["message"]
            .as_str()
            .unwrap_or_default()
            .contains("creating"),
        "{response}"
    );
    assert!(mutations.calls().is_empty());

    // Linked terminal failure converges to failed and refuses restore with
    // the bounded error detail, never dispatching.
    sqlx::query("UPDATE vm_snapshots SET operation_id = 'op-fail' WHERE snapshot_id = 'snap-1'")
        .execute(&state.pool)
        .await
        .unwrap();
    seed_snapshot_operation(
        &state,
        "op-fail",
        "Failed",
        Some("vm-snap-1"),
        Some("CH_SNAPSHOT_FAILED"),
        Some("destination failed"),
    )
    .await;
    let (status, response) = post_restore(
        state.clone(),
        &token,
        serde_json::json!({"snapshot_id": "snap-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    let message = response["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("failed") && message.contains("CH_SNAPSHOT_FAILED"),
        "{response}"
    );
    assert!(mutations.calls().is_empty());
    assert_eq!(snapshot_row(&state, "snap-1").await.0, "failed");

    // Linked Succeeded converges to ready and then restores normally.
    sqlx::query(
        "UPDATE vm_snapshots SET status = 'creating', error_code = NULL, error_message = NULL, \
         operation_id = 'op-succeed' WHERE snapshot_id = 'snap-1'",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    seed_snapshot_operation(
        &state,
        "op-succeed",
        "Succeeded",
        Some("vm-snap-1"),
        None,
        None,
    )
    .await;
    let (status, response) = post_restore(
        state.clone(),
        &token,
        serde_json::json!({"snapshot_id": "snap-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(mutations.calls().len(), 1);
    assert_eq!(snapshot_row(&state, "snap-1").await.0, "ready");
}

#[tokio::test]
async fn vm_snapshot_delete_refuses_creating_and_cleans_failed_rows() {
    let temp = tempfile::tempdir().expect("runtime tempdir");
    let runtime_dir = temp.path().to_path_buf();
    let mutations = Arc::new(RecordingMutations::new(StubOutcome::Ok));
    let state = build_state_with_runtime_dir(mutations.clone(), runtime_dir.clone()).await;
    let snapshot_path = runtime_dir.join("vms/vm-snap-1/snapshots/snap-1");
    let token = seed_snapshot_with_path(&state, &snapshot_path).await;
    seed_snapshot_artifact(&snapshot_path);

    // Creating (in-flight or legacy) refuses delete and keeps row/artifact.
    for operation_id in [None, Some("op-running")] {
        sqlx::query("UPDATE vm_snapshots SET status = 'creating', operation_id = ? WHERE snapshot_id = 'snap-1'")
            .bind(operation_id)
            .execute(&state.pool)
            .await
            .unwrap();
        let (status, response) = post_json(
            state.clone(),
            "/v1/vms/snapshots/delete",
            &token,
            serde_json::json!({"snapshot_id": "snap-1"}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{operation_id:?}: {response}");
        assert_eq!(snapshot_row_count(&state, "snap-1").await, 1);
        assert!(snapshot_path.join("state.json").exists());
    }
    seed_snapshot_operation(
        &state,
        "op-running",
        "Running",
        Some("vm-snap-1"),
        None,
        None,
    )
    .await;
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/snapshots/delete",
        &token,
        serde_json::json!({"snapshot_id": "snap-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert_eq!(snapshot_row_count(&state, "snap-1").await, 1);
    assert!(snapshot_path.join("state.json").exists());

    // Unrecognized status also fails closed.
    sqlx::query("UPDATE vm_snapshots SET status = 'bogus', operation_id = NULL WHERE snapshot_id = 'snap-1'")
        .execute(&state.pool)
        .await
        .unwrap();
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/snapshots/delete",
        &token,
        serde_json::json!({"snapshot_id": "snap-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert_eq!(snapshot_row_count(&state, "snap-1").await, 1);

    // Failed rows are the cleanup path: delete removes row and artifact.
    sqlx::query("UPDATE vm_snapshots SET status = 'failed' WHERE snapshot_id = 'snap-1'")
        .execute(&state.pool)
        .await
        .unwrap();
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/snapshots/delete",
        &token,
        serde_json::json!({"snapshot_id": "snap-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(snapshot_row_count(&state, "snap-1").await, 0);
    assert!(!snapshot_path.exists());
    assert!(mutations.calls().is_empty());

    // A linked Succeeded creating row converges to ready and then deletes.
    insert_snapshot_row(
        &state,
        "snap-1",
        "vm-snap-1",
        "creating",
        Some("op-succeed"),
        &snapshot_path.to_string_lossy(),
    )
    .await;
    seed_snapshot_artifact(&snapshot_path);
    seed_snapshot_operation(
        &state,
        "op-succeed",
        "Succeeded",
        Some("vm-snap-1"),
        None,
        None,
    )
    .await;
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/snapshots/delete",
        &token,
        serde_json::json!({"snapshot_id": "snap-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(snapshot_row_count(&state, "snap-1").await, 0);
    assert!(!snapshot_path.exists());
}

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! Integration tests for the #799 qualified VM power-state fields.
//!
//! Issue kubedoio/chv#799: the VM list/detail `power_state` is the control
//! plane's desired-state projection, so the API could not distinguish
//! "running" from "desired running". The BFF now also returns
//! `desired_power_state`, `observed_power_state` (only when health is a real
//! observation, or the Core journal says `Failed`), and
//! `power_state_source`.
//!
//! Contract asserted on BOTH `/v1/vms` and `/v1/vms/get`:
//! - healthy observed Running → observed field + `observed` source;
//! - unknown-health Running → no observed field, `desired` source;
//! - unknown-health Failed → Failed observed field + `authority` source;
//! - no observed row → no observed field, `desired` source.

use std::sync::Arc;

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

struct NoopMutations;

#[async_trait]
impl MutationService for NoopMutations {
    async fn mutate_vm(
        &self,
        _vm_id: String,
        _action: String,
        _force: bool,
        _requested_by: String,
        _audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        unreachable!()
    }
    async fn migrate_vm(
        &self,
        _vm_id: String,
        _target_node_id: String,
        _pause_first: bool,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        unreachable!()
    }
    async fn snapshot_vm(
        &self,
        _vm_id: String,
        _destination: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        unreachable!()
    }
    async fn restore_snapshot(
        &self,
        _vm_id: String,
        _source: String,
        _expected_generation: Option<u64>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        unreachable!()
    }
    async fn mutate_node(
        &self,
        _node_id: String,
        _action: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse, BffError> {
        unreachable!()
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
        unreachable!()
    }
    async fn snapshot_volume(
        &self,
        _volume_id: String,
        _snapshot_name: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!()
    }
    async fn restore_volume_snapshot(
        &self,
        _vm_id: String,
        _snapshot_name: String,
        _expected_generation: Option<u64>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!()
    }
    async fn delete_volume_snapshot(
        &self,
        _vm_id: String,
        _snapshot_name: String,
        _expected_generation: u64,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!()
    }
    async fn clone_volume(
        &self,
        _source_volume_id: String,
        _target_volume_id: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!()
    }
    async fn mutate_network(
        &self,
        _network_id: String,
        _action: String,
        _force: bool,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNetworkResponse, BffError> {
        unreachable!()
    }
}

async fn build_state() -> AppState {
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
        alert_rules: std::sync::Arc::new(AlertRuleRepository::new(pool.clone())),
        notification_outbox: std::sync::Arc::new(NotificationOutboxRepository::new(pool.clone())),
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
        mutations: Arc::new(NoopMutations),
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

/// Seed a JWT for an arbitrary user/role (the read routes only require
/// authentication, so every role can read).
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

/// Seed a viewer JWT (the read routes only require authentication).
async fn seed_jwt(state: &AppState) -> String {
    seed_jwt_as_user(state, "u-viewer", "viewer").await
}

async fn post_with_token(
    state: AppState,
    path: &str,
    token: &str,
    body: &str,
) -> (StatusCode, serde_json::Value) {
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state);
    let req = Request::builder()
        .method("POST")
        .uri(path)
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

async fn post_anonymous(
    state: AppState,
    path: &str,
    body: &str,
) -> (StatusCode, serde_json::Value) {
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state);
    let req = Request::builder()
        .method("POST")
        .uri(path)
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

async fn seed_node(state: &AppState) {
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('n-1', 'h-1', 'Node 1')",
    )
    .execute(&state.pool)
    .await
    .expect("seed node");
}

async fn seed_vm(state: &AppState, vm_id: &str, desired_power_state: &str) {
    sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?, 'n-1', ?)")
        .bind(vm_id)
        .bind(format!("VM {vm_id}"))
        .execute(&state.pool)
        .await
        .expect("seed vm");
    sqlx::query(
        "INSERT INTO vm_desired_state \
         (vm_id, desired_generation, desired_status, desired_power_state, target_node_id, \
          cpu_count, memory_bytes) \
         VALUES (?, 1, 'Active', ?, 'n-1', 2, 2147483648)",
    )
    .bind(vm_id)
    .bind(desired_power_state)
    .execute(&state.pool)
    .await
    .expect("seed vm_desired_state");
}

async fn seed_observed_state(
    state: &AppState,
    vm_id: &str,
    runtime_status: &str,
    health_status: &str,
    last_error: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, node_id, last_error, health_status) \
         VALUES (?, 0, ?, 'n-1', ?, ?)",
    )
    .bind(vm_id)
    .bind(runtime_status)
    .bind(last_error)
    .bind(health_status)
    .execute(&state.pool)
    .await
    .expect("seed vm_observed_state");
}

/// Seed an observed row with an explicit node-observed power state.
async fn seed_observed_state_with_power(
    state: &AppState,
    vm_id: &str,
    runtime_status: &str,
    health_status: &str,
    observed_power_state: &str,
) {
    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, node_id, last_error, health_status, \
          observed_power_state) \
         VALUES (?, 0, ?, 'n-1', NULL, ?, ?)",
    )
    .bind(vm_id)
    .bind(runtime_status)
    .bind(health_status)
    .bind(observed_power_state)
    .execute(&state.pool)
    .await
    .expect("seed vm_observed_state with observed_power_state");
}

/// Seed an observed row whose `health_status` is SQL `NULL`.
async fn seed_observed_state_null_health(state: &AppState, vm_id: &str, runtime_status: &str) {
    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, node_id, last_error, health_status) \
         VALUES (?, 0, ?, 'n-1', NULL, NULL)",
    )
    .bind(vm_id)
    .bind(runtime_status)
    .execute(&state.pool)
    .await
    .expect("seed vm_observed_state (null health)");
}

/// Seed a `vms` row with neither a desired nor an observed state.
async fn seed_vm_bare(state: &AppState, vm_id: &str) {
    sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?, 'n-1', ?)")
        .bind(vm_id)
        .bind(format!("VM {vm_id}"))
        .execute(&state.pool)
        .await
        .expect("seed vm");
}

/// Assert the four #799 field combinations on one rendered VM object.
fn assert_fields(
    vm: &serde_json::Value,
    expected_power: &str,
    expected_desired: &str,
    expected_observed: Option<&str>,
    expected_source: &str,
) {
    assert_eq!(
        vm["power_state"], expected_power,
        "power_state mismatch: {vm:?}"
    );
    assert_eq!(
        vm["desired_power_state"], expected_desired,
        "desired_power_state mismatch: {vm:?}"
    );
    match expected_observed {
        Some(observed) => assert_eq!(
            vm["observed_power_state"], observed,
            "observed_power_state mismatch: {vm:?}"
        ),
        None => assert!(
            vm["observed_power_state"].is_null(),
            "observed_power_state must serialize as null when unobserved: {vm:?}"
        ),
    }
    assert_eq!(
        vm["power_state_source"], expected_source,
        "power_state_source mismatch: {vm:?}"
    );
}

async fn seed_fixture(state: &AppState) {
    seed_node(state).await;

    // healthy observation: the only real observed Running state.
    seed_vm(state, "vm-healthy", "Running").await;
    seed_observed_state(state, "vm-healthy", "Running", "healthy", None).await;

    // core-managed projection: desired Running, but no observation.
    seed_vm(state, "vm-unknown", "Running").await;
    seed_observed_state(state, "vm-unknown", "Running", "unknown", None).await;

    // Core journal authority: a Failed runtime always wins (even with
    // unknown health) and keeps its reported cause.
    seed_vm(state, "vm-failed", "Running").await;
    seed_observed_state(
        state,
        "vm-failed",
        "Failed",
        "unknown",
        Some("STORD_ATTACH_FAILED"),
    )
    .await;

    // no observed row at all: desired-only.
    seed_vm(state, "vm-desired-only", "Stopped").await;
    seed_vm(state, "vm-desired-running-only", "Running").await;

    // #1256 Wave 8 L3: the final desired fallback is fail-closed. A present
    // runtime_* truth that differs from desired (or is literally unknown)
    // must surface truthfully instead of the desired projection, with source
    // `unknown` and no fabricated observation.
    seed_vm(state, "vm-runtime-stopped", "Running").await;
    seed_observed_state(state, "vm-runtime-stopped", "Stopped", "unknown", None).await;
    seed_vm(state, "vm-runtime-stopped-null-health", "Running").await;
    seed_observed_state_null_health(state, "vm-runtime-stopped-null-health", "Stopped").await;
    seed_vm(state, "vm-runtime-unknown", "Running").await;
    seed_observed_state(state, "vm-runtime-unknown", "unknown", "unknown", None).await;
    seed_vm(state, "vm-runtime-paused", "Running").await;
    seed_observed_state(state, "vm-runtime-paused", "Paused", "unknown", None).await;

    // Control: desired and runtime agree, so the projection remains desired.
    seed_vm(state, "vm-runtime-equals-desired", "Stopped").await;
    seed_observed_state(
        state,
        "vm-runtime-equals-desired",
        "Stopped",
        "unknown",
        None,
    )
    .await;

    // legacy agents report `Healthy` (capital H): still a real observation.
    seed_vm(state, "vm-uppercase", "Running").await;
    seed_observed_state(state, "vm-uppercase", "Running", "Healthy", None).await;

    // NULL health is "not observed" — must not be presented as observed.
    seed_vm(state, "vm-null-health", "Running").await;
    seed_observed_state_null_health(state, "vm-null-health", "Running").await;

    // neither desired nor observed state: source must be `unknown`.
    seed_vm_bare(state, "vm-bare").await;

    // Core-managed real observation: explicit observed power is independent
    // of health (which remains honestly Unknown when unmeasured).
    seed_vm(state, "vm-explicit-running", "Stopped").await;
    seed_observed_state_with_power(
        state,
        "vm-explicit-running",
        "Running",
        "unknown",
        "Running",
    )
    .await;
    seed_vm(state, "vm-explicit-stopped", "Running").await;
    seed_observed_state_with_power(
        state,
        "vm-explicit-stopped",
        "Running",
        "unknown",
        "Stopped",
    )
    .await;

    // Empty/`unknown` explicit observations are absence, not an observed
    // state: fall back to a real legacy health observation or desired.
    seed_vm(state, "vm-explicit-unknown", "Running").await;
    seed_observed_state_with_power(
        state,
        "vm-explicit-unknown",
        "Running",
        "unknown",
        "unknown",
    )
    .await;
    seed_vm(state, "vm-explicit-empty-healthy", "Running").await;
    seed_observed_state_with_power(state, "vm-explicit-empty-healthy", "Running", "healthy", "")
        .await;

    // Authority Failed/Pending wins over stale explicit observed power.
    seed_vm(state, "vm-failed-stale-observed", "Running").await;
    seed_observed_state_with_power(
        state,
        "vm-failed-stale-observed",
        "Failed",
        "unknown",
        "Running",
    )
    .await;
    seed_vm(state, "vm-pending-stale-observed", "Running").await;
    seed_observed_state_with_power(
        state,
        "vm-pending-stale-observed",
        "Pending",
        "unknown",
        "Running",
    )
    .await;
}

fn assert_vm(vm_id: &str, vm: &serde_json::Value) {
    let expected_generation = if vm_id == "vm-bare" { 0 } else { 1 };
    assert_eq!(
        vm["desired_generation"], expected_generation,
        "{vm_id}: desired_generation must be exposed as a JSON number: {vm:?}"
    );
    match vm_id {
        "vm-healthy" => assert_fields(vm, "Running", "Running", Some("Running"), "observed"),
        "vm-unknown" => assert_fields(vm, "Running", "Running", None, "desired"),
        "vm-failed" => {
            assert_fields(vm, "Failed", "Running", Some("Failed"), "authority");
            assert_eq!(
                vm["last_error"], "STORD_ATTACH_FAILED",
                "the Core failure cause must be surfaced: {vm:?}"
            );
        }
        "vm-desired-only" => assert_fields(vm, "Stopped", "Stopped", None, "desired"),
        "vm-desired-running-only" => assert_fields(vm, "Running", "Running", None, "desired"),
        "vm-runtime-stopped" | "vm-runtime-stopped-null-health" => {
            assert_fields(vm, "Stopped", "Running", None, "unknown")
        }
        "vm-runtime-unknown" => assert_fields(vm, "Unknown", "Running", None, "unknown"),
        "vm-runtime-paused" => assert_fields(vm, "Paused", "Running", None, "unknown"),
        "vm-runtime-equals-desired" => assert_fields(vm, "Stopped", "Stopped", None, "desired"),
        "vm-uppercase" => assert_fields(vm, "Running", "Running", Some("Running"), "observed"),
        "vm-null-health" => assert_fields(vm, "Running", "Running", None, "desired"),
        "vm-bare" => assert_fields(vm, "Unknown", "Unknown", None, "unknown"),
        "vm-explicit-running" => {
            assert_fields(vm, "Running", "Stopped", Some("Running"), "observed")
        }
        "vm-explicit-stopped" => {
            assert_fields(vm, "Stopped", "Running", Some("Stopped"), "observed")
        }
        "vm-explicit-unknown" => assert_fields(vm, "Running", "Running", None, "desired"),
        "vm-explicit-empty-healthy" => {
            assert_fields(vm, "Running", "Running", Some("Running"), "observed")
        }
        "vm-failed-stale-observed" => {
            assert_fields(vm, "Failed", "Running", Some("Failed"), "authority")
        }
        "vm-pending-stale-observed" => {
            assert_fields(vm, "Pending", "Running", Some("Pending"), "authority")
        }
        other => panic!("unexpected VM fixture {other}: {vm:?}"),
    }
    let (expected_runtime, expected_explicit) = match vm_id {
        "vm-desired-only" | "vm-bare" | "vm-desired-running-only" => (None, None),
        "vm-runtime-stopped" | "vm-runtime-stopped-null-health" => (Some("Stopped"), None),
        "vm-runtime-unknown" => (Some("unknown"), None),
        "vm-runtime-paused" => (Some("Paused"), None),
        "vm-runtime-equals-desired" => (Some("Stopped"), None),
        "vm-healthy" | "vm-unknown" | "vm-uppercase" | "vm-null-health" => (Some("Running"), None),
        "vm-failed" => (Some("Failed"), None),
        "vm-explicit-running" => (Some("Running"), Some("Running")),
        "vm-explicit-stopped" => (Some("Running"), Some("Stopped")),
        "vm-explicit-unknown" => (Some("Running"), Some("unknown")),
        "vm-explicit-empty-healthy" => (Some("Running"), Some("")),
        "vm-failed-stale-observed" => (Some("Failed"), Some("Running")),
        "vm-pending-stale-observed" => (Some("Pending"), Some("Running")),
        other => panic!("unexpected VM fixture {other}: {vm:?}"),
    };
    match expected_runtime {
        Some(runtime) => assert_eq!(
            vm["runtime_status"], runtime,
            "{vm_id}: runtime_status must expose the raw runtime fallback: {vm:?}"
        ),
        None => assert!(
            vm["runtime_status"].is_null(),
            "{vm_id}: missing observed row must expose null runtime_status: {vm:?}"
        ),
    }
    match expected_explicit {
        Some(power) => assert_eq!(
            vm["explicit_observed_power_state"], power,
            "{vm_id}: explicit_observed_power_state must stay raw before #799 qualification: {vm:?}"
        ),
        None => assert!(
            vm["explicit_observed_power_state"].is_null(),
            "{vm_id}: absent explicit power must expose null: {vm:?}"
        ),
    }
}

const VM_FIXTURE_IDS: &[&str] = &[
    "vm-healthy",
    "vm-unknown",
    "vm-failed",
    "vm-desired-only",
    "vm-desired-running-only",
    "vm-runtime-stopped",
    "vm-runtime-stopped-null-health",
    "vm-runtime-unknown",
    "vm-runtime-paused",
    "vm-runtime-equals-desired",
    "vm-uppercase",
    "vm-null-health",
    "vm-bare",
    "vm-explicit-running",
    "vm-explicit-stopped",
    "vm-explicit-unknown",
    "vm-explicit-empty-healthy",
    "vm-failed-stale-observed",
    "vm-pending-stale-observed",
];

#[tokio::test]
async fn vm_list_qualifies_desired_and_observed_power_state() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_fixture(&state).await;

    let (status, body) = post_with_token(
        state.clone(),
        "/v1/vms",
        &token,
        r#"{"page":1,"page_size":50}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vm list body: {body}");

    let items = body["items"].as_array().expect("items array");
    for vm_id in VM_FIXTURE_IDS {
        let vm_id = *vm_id;
        let vm = items
            .iter()
            .find(|vm| vm["vm_id"] == vm_id)
            .unwrap_or_else(|| panic!("VM {vm_id} missing: {items:?}"));
        assert_vm(vm_id, vm);
    }
}

#[tokio::test]
async fn vm_detail_qualifies_desired_and_observed_power_state() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_fixture(&state).await;

    for vm_id in VM_FIXTURE_IDS {
        let vm_id = *vm_id;
        let (status, body) = post_with_token(
            state.clone(),
            "/v1/vms/get",
            &token,
            &format!(r#"{{"vm_id":"{vm_id}"}}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "vm detail body for {vm_id}: {body}");
        assert_eq!(
            body["summary"]["vm_id"], vm_id,
            "detail returned the wrong VM: {body}"
        );
        assert_vm(vm_id, &body["summary"]);
    }
}

/// P5-L4: VM generation exposure is additive on both list and detail, reads
/// the desired-state row's generation as a JSON number, reports 0 when no
/// desired-state row exists, keeps anonymous callers at 401, allows every
/// authenticated viewer-tier role, and does not leak ownership/internal
/// columns.
#[tokio::test]
async fn vm_generation_exposure_is_authorized_redacted_and_zero_when_missing() {
    let state = build_state().await;
    seed_node(&state).await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('vm-gen-42', 'n-1', 'VM gen 42', 'u-owner')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");
    sqlx::query(
        "INSERT INTO vm_desired_state \
         (vm_id, desired_generation, desired_status, desired_power_state, target_node_id, \
          cpu_count, memory_bytes, requested_by) \
         VALUES ('vm-gen-42', 42, 'Active', 'Stopped', 'n-1', 2, 2147483648, 'u-owner')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm desired state");
    seed_vm_bare(&state, "vm-no-desired").await;

    // Anonymous callers cannot read either route.
    for (path, body) in [
        ("/v1/vms", r#"{"page":1,"page_size":50}"#),
        ("/v1/vms/get", r#"{"vm_id":"vm-gen-42"}"#),
    ] {
        let (status, response) = post_anonymous(state.clone(), path, body).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{path} must require authentication: {response}"
        );
        assert!(
            response.get("desired_generation").is_none()
                && response.pointer("/summary/desired_generation").is_none(),
            "{path}: anonymous refusal must not expose generation: {response}"
        );
    }

    for role in ["viewer", "operator", "admin"] {
        let token = seed_jwt_as_user(&state, &format!("u-read-{role}"), role).await;
        let (status, list) = post_with_token(
            state.clone(),
            "/v1/vms",
            &token,
            r#"{"page":1,"page_size":50}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{role} list: {list}");
        let items = list["items"].as_array().expect("items array");
        let generated = items
            .iter()
            .find(|vm| vm["vm_id"] == "vm-gen-42")
            .unwrap_or_else(|| panic!("vm-gen-42 missing: {items:?}"));
        assert_eq!(
            generated["desired_generation"], 42,
            "{role} list: {generated}"
        );
        let missing = items
            .iter()
            .find(|vm| vm["vm_id"] == "vm-no-desired")
            .unwrap_or_else(|| panic!("vm-no-desired missing: {items:?}"));
        assert_eq!(
            missing["desired_generation"], 0,
            "{role}: missing desired-state row must read as 0: {missing}"
        );

        for (vm_id, expected) in [("vm-gen-42", 42), ("vm-no-desired", 0)] {
            let (status, detail) = post_with_token(
                state.clone(),
                "/v1/vms/get",
                &token,
                &format!(r#"{{"vm_id":"{vm_id}"}}"#),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{role} detail {vm_id}: {detail}");
            let summary = &detail["summary"];
            assert_eq!(
                summary["desired_generation"], expected,
                "{role} detail {vm_id}: {summary}"
            );
            for forbidden in [
                "owner_id",
                "requested_by",
                "updated_by",
                "password_hash",
                "snapshot_path",
            ] {
                assert!(
                    summary.get(forbidden).is_none(),
                    "{role} detail {vm_id}: must not leak {forbidden}: {summary}"
                );
            }
        }
        for item in items {
            for forbidden in [
                "owner_id",
                "requested_by",
                "updated_by",
                "password_hash",
                "snapshot_path",
            ] {
                assert!(
                    item.get(forbidden).is_none(),
                    "{role} list: must not leak {forbidden}: {item}"
                );
            }
        }
    }
}

/// #1256 Wave 8 L3: `sort=power_state` uses the same fail-closed expression as
/// the displayed field, so a VM desired Running but runtime Stopped sorts as
/// Stopped rather than as the old desired Running projection.
#[tokio::test]
async fn vm_sort_power_state_uses_fail_closed_fallback() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    // Alphabetical ids invert the old desired-projection tie order:
    // old: a-stopped and z-running both rendered Running -> a-stopped first.
    // new: z-running Running < a-stopped Stopped -> z-running first.
    seed_vm(&state, "vm-sort-a-stopped", "Running").await;
    seed_observed_state(&state, "vm-sort-a-stopped", "Stopped", "unknown", None).await;
    seed_vm(&state, "vm-sort-z-running", "Running").await;
    seed_observed_state(&state, "vm-sort-z-running", "Running", "unknown", None).await;

    let (status, body) = post_with_token(
        state.clone(),
        "/v1/vms",
        &token,
        r#"{"page":1,"page_size":50,"sort":{"field":"power_state","direction":"asc"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vm sort body: {body}");
    let ids: Vec<&str> = body["items"]
        .as_array()
        .expect("items array")
        .iter()
        .map(|vm| vm["vm_id"].as_str().expect("vm_id"))
        .collect();
    assert_eq!(
        ids,
        vec!["vm-sort-z-running", "vm-sort-a-stopped"],
        "sort must use the corrected power_state: {body}"
    );
    let stopped = &body["items"][1];
    assert_fields(stopped, "Stopped", "Running", None, "unknown");
}

/// #1256 Wave 9 L4a: immediate BFF projection after the Core-managed
/// parallel-start winner converges. The winner row is stamped Running at the
/// accepted generation (health stays unknown/honest); the refused VM keeps
/// its stale non-Running observation; a genuinely unknown runtime observation
/// remains fail-closed Unknown.
#[tokio::test]
async fn vm_projection_shows_immediate_start_winner_running_and_keeps_refused_unknown_fail_closed()
{
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    for (vm_id, observed_generation, runtime_status, health_status, observed_power) in [
        (
            "vm-immediate-winner",
            42_i64,
            "Running",
            None,
            Some("Running"),
        ),
        (
            "vm-immediate-refused",
            41_i64,
            "Stopped",
            Some("Unknown"),
            Some("Stopped"),
        ),
        (
            "vm-immediate-unknown",
            41_i64,
            "unknown",
            Some("Unknown"),
            None,
        ),
    ] {
        seed_vm(&state, vm_id, "Running").await;
        sqlx::query("UPDATE vm_desired_state SET desired_generation = 42 WHERE vm_id = ?")
            .bind(vm_id)
            .execute(&state.pool)
            .await
            .expect("bump desired generation");
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status, health_status, node_id, \
              observed_power_state) \
             VALUES (?, ?, ?, ?, 'n-1', ?)",
        )
        .bind(vm_id)
        .bind(observed_generation)
        .bind(runtime_status)
        .bind(health_status)
        .bind(observed_power)
        .execute(&state.pool)
        .await
        .expect("seed observed row");
    }

    let (status, list) = post_with_token(
        state.clone(),
        "/v1/vms",
        &token,
        r#"{"page":1,"page_size":50}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vm list body: {list}");
    let items = list["items"].as_array().expect("items array");
    let find = |vm_id: &str| {
        items
            .iter()
            .find(|vm| vm["vm_id"] == vm_id)
            .unwrap_or_else(|| panic!("VM {vm_id} missing: {items:?}"))
    };

    let winner = find("vm-immediate-winner");
    assert_fields(winner, "Running", "Running", Some("Running"), "observed");
    assert_eq!(winner["runtime_status"], "Running");
    assert_eq!(winner["desired_generation"], 42);

    let refused = find("vm-immediate-refused");
    assert_fields(refused, "Stopped", "Running", Some("Stopped"), "observed");
    assert_eq!(refused["runtime_status"], "Stopped");

    let unknown = find("vm-immediate-unknown");
    assert_fields(unknown, "Unknown", "Running", None, "unknown");
    assert_eq!(unknown["runtime_status"], "unknown");

    let (status, detail) = post_with_token(
        state.clone(),
        "/v1/vms/get",
        &token,
        r#"{"vm_id":"vm-immediate-winner"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vm detail body: {detail}");
    assert_fields(
        &detail["summary"],
        "Running",
        "Running",
        Some("Running"),
        "observed",
    );
}

async fn seed_network_with_nic_row(state: &AppState, network_id: &str) {
    sqlx::query(
        "INSERT INTO networks \
         (network_id, node_id, display_name, network_class, owner_id, created_at, updated_at) \
         VALUES (?, NULL, 'Attached Net', 'bridge', 'u-viewer', \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(network_id)
    .execute(&state.pool)
    .await
    .expect("seed network");
    sqlx::query(
        "INSERT INTO network_desired_state \
         (network_id, desired_generation, desired_status, cidr, gateway, dhcp_enabled, \
          ipam_mode, is_default, requested_at, updated_at) \
         VALUES (?, 1, 'Active', '10.90.0.0/24', '10.90.0.1', 1, 'internal', 0, \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(network_id)
    .execute(&state.pool)
    .await
    .expect("seed network_desired_state");
}

async fn seed_vm_nic(state: &AppState, vm_id: &str, network_id: &str) {
    sqlx::query(
        "INSERT INTO vm_nic_desired_state \
         (nic_id, vm_id, network_id, mac_address, ip_address, nic_model) \
         VALUES (?, ?, ?, '02:00:00:00:00:01', '10.90.0.10', 'virtio')",
    )
    .bind(format!("nic-{vm_id}"))
    .bind(vm_id)
    .bind(network_id)
    .execute(&state.pool)
    .await
    .expect("seed vm_nic_desired_state");
}

/// #1256 Wave 8 L3: the network detail attached-VM copy uses the same
/// fail-closed fallback and precedence as list/detail/node hosted rows.
#[tokio::test]
async fn network_attached_vms_use_fail_closed_power_fallback() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let network_id = "net-attached";
    seed_network_with_nic_row(&state, network_id).await;

    seed_vm(&state, "vm-net-stopped", "Running").await;
    seed_observed_state(&state, "vm-net-stopped", "Stopped", "unknown", None).await;
    seed_vm(&state, "vm-net-null-health-stopped", "Running").await;
    seed_observed_state_null_health(&state, "vm-net-null-health-stopped", "Stopped").await;
    seed_vm(&state, "vm-net-unknown-runtime", "Running").await;
    seed_observed_state(&state, "vm-net-unknown-runtime", "unknown", "unknown", None).await;
    seed_vm(&state, "vm-net-equal", "Running").await;
    seed_observed_state(&state, "vm-net-equal", "Running", "unknown", None).await;
    seed_vm(&state, "vm-net-explicit-stopped", "Running").await;
    seed_observed_state_with_power(
        &state,
        "vm-net-explicit-stopped",
        "Running",
        "unknown",
        "Stopped",
    )
    .await;
    seed_vm(&state, "vm-net-authority-failed", "Running").await;
    seed_observed_state_with_power(
        &state,
        "vm-net-authority-failed",
        "Failed",
        "unknown",
        "Running",
    )
    .await;
    seed_vm(&state, "vm-net-unobserved", "Running").await;

    for vm_id in [
        "vm-net-stopped",
        "vm-net-null-health-stopped",
        "vm-net-unknown-runtime",
        "vm-net-equal",
        "vm-net-explicit-stopped",
        "vm-net-authority-failed",
        "vm-net-unobserved",
    ] {
        seed_vm_nic(&state, vm_id, network_id).await;
    }

    let (status, body) = post_with_token(
        state.clone(),
        "/v1/networks/get",
        &token,
        &format!(r#"{{"network_id":"{network_id}"}}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "network detail body: {body}");
    let attached = body["detail"]["attached_vms"]
        .as_array()
        .expect("attached_vms array");
    let find = |vm_id: &str| {
        attached
            .iter()
            .find(|vm| vm["vm_id"].as_str() == Some(vm_id))
            .unwrap_or_else(|| panic!("attached VM {vm_id} missing: {attached:?}"))
    };
    for (vm_id, expected) in [
        ("vm-net-stopped", "Stopped"),
        ("vm-net-null-health-stopped", "Stopped"),
        ("vm-net-unknown-runtime", "Unknown"),
        ("vm-net-equal", "Running"),
        ("vm-net-explicit-stopped", "Stopped"),
        ("vm-net-authority-failed", "Failed"),
        ("vm-net-unobserved", "Running"),
    ] {
        assert_eq!(
            find(vm_id)["runtime_status"].as_str(),
            Some(expected),
            "{vm_id}: attached runtime_status must match the fail-closed projection: {attached:?}"
        );
    }
}

/// #1246: after migration completion converges observed state onto the
/// destination node at the bumped placement generation, the VM list renders
/// the destination node / Running observation, and a delayed source report at
/// the old generation cannot make the BFF project the source node again.
#[tokio::test]
async fn vm_list_converges_migrated_vm_to_destination_and_fences_stale_source() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('n-2', 'h-2', 'Node 2')",
    )
    .execute(&state.pool)
    .await
    .expect("seed destination node");
    seed_vm(&state, "vm-migrated-bff", "Running").await;
    sqlx::query("UPDATE vms SET placement_generation = 7 WHERE vm_id = 'vm-migrated-bff'")
        .execute(&state.pool)
        .await
        .expect("seed placement generation");
    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, node_id, health_status, \
          observed_power_state) \
         VALUES ('vm-migrated-bff', 7, 'Running', 'n-1', 'Unknown', 'Running')",
    )
    .execute(&state.pool)
    .await
    .expect("seed source observation");

    // Mirror migration completion: move placement and converge observed state
    // onto the destination at the bumped generation.
    sqlx::query(
        "UPDATE vms SET node_id = 'n-2', placement_generation = 8 \
         WHERE vm_id = 'vm-migrated-bff'",
    )
    .execute(&state.pool)
    .await
    .expect("move placement");
    sqlx::query(
        "UPDATE vm_desired_state SET target_node_id = 'n-2' \
         WHERE vm_id = 'vm-migrated-bff'",
    )
    .execute(&state.pool)
    .await
    .expect("move desired target");
    let mut conn = state.pool.acquire().await.expect("acquire connection");
    assert!(
        ObservedStateRepository::converge_migrated_vm_observed_state_on(
            &mut conn,
            "vm-migrated-bff",
            "n-2",
            chv_controlplane_types::domain::Generation::new(8),
            chv_controlplane_types::domain::Generation::new(7),
        )
        .await
        .expect("converge observed state"),
        "completion convergence must write the destination observation"
    );
    drop(conn);

    state.cache.invalidate("vms:list:").await;
    let (status, body) = post_with_token(
        state.clone(),
        "/v1/vms",
        &token,
        r#"{"page":1,"page_size":50}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vm list body: {body}");
    let vm = body["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|vm| vm["vm_id"] == "vm-migrated-bff")
        .expect("migrated VM present");
    assert_eq!(
        vm["node_id"], "n-2",
        "list must project the destination node"
    );
    assert_eq!(vm["power_state"], "Running");
    assert_eq!(vm["observed_power_state"], "Running");
    assert_eq!(vm["power_state_source"], "observed");

    // A delayed source telemetry report at the old placement generation is
    // fenced by the converged row and must not move the list back to n-1.
    state
        .observed_state_repo
        .upsert_vm(&chv_controlplane_store::VmObservedStateInput {
            vm_id: chv_controlplane_types::domain::ResourceId::new("vm-migrated-bff").unwrap(),
            observed_generation: chv_controlplane_types::domain::Generation::new(7),
            runtime_status: "Running".into(),
            health_status: Some("healthy".into()),
            observed_power_state: Some("Running".into()),
            memory_actual_bytes: Some(1024),
            node_id: Some(chv_controlplane_types::domain::NodeId::new("n-1").unwrap()),
            cloud_hypervisor_pid: None,
            api_socket_path: None,
            last_error: Some("stale source error".into()),
            last_transition_unix_ms: None,
            observed_unix_ms: 1_000,
        })
        .await
        .expect("stale source report is accepted as a no-op");

    state.cache.invalidate("vms:list:").await;
    let (status, body) = post_with_token(
        state.clone(),
        "/v1/vms",
        &token,
        r#"{"page":1,"page_size":50}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vm list body: {body}");
    let vm = body["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|vm| vm["vm_id"] == "vm-migrated-bff")
        .expect("migrated VM present");
    assert_eq!(
        vm["node_id"], "n-2",
        "stale source telemetry must not move the projected node back"
    );
    assert_eq!(vm["last_error"], "", "stale source error must not surface");
}

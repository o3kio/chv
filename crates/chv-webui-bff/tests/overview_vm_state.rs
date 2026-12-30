#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! Integration tests for the #799 desired-vs-observed overview split.
//!
//! Issue kubedoio/chv#799: on a core-managed deployment every agent reports
//! `runtime_status='Running'` with `health_status='Unknown'` (the Core/desired
//! projection, not an observation), so the old `vms_running` predicate
//! (`health_status != 'Unknown'`) could never be true and `/v1/overview`
//! always claimed zero running workloads.
//!
//! Contract asserted:
//! - `vms_desired_running` counts the control-plane projection;
//! - `vms_observed_running` counts only observed-known Running VMs, and the
//!   compatibility field `vms_running` stays equal to it;
//! - `vms_observed_known` counts VMs with a real health value, and
//!   `vms_observed_unknown` is the remainder of `vms_total`.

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

/// Seed a viewer JWT (the read routes only require authentication).
async fn seed_jwt(state: &AppState) -> String {
    sqlx::query(
        "INSERT INTO users (user_id, username, password_hash, role, must_change_password) \
         VALUES ('u-viewer', 'viewer', 'x', 'viewer', 0)",
    )
    .execute(&state.pool)
    .await
    .expect("seed user");

    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    let claims = chv_webui_bff::auth::Claims {
        sub: "u-viewer".to_string(),
        username: "viewer".to_string(),
        role: "viewer".to_string(),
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

async fn seed_node(state: &AppState) {
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('n-1', 'h-1', 'Node 1')",
    )
    .execute(&state.pool)
    .await
    .expect("seed node");
}

/// Seed a live VM with its desired and observed state.
async fn seed_vm(
    state: &AppState,
    vm_id: &str,
    desired_power_state: &str,
    observed_runtime_status: &str,
    observed_health: &str,
) {
    seed_vm_rows(state, vm_id, desired_power_state).await;
    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, node_id, last_error, health_status) \
         VALUES (?, 0, ?, 'n-1', NULL, ?)",
    )
    .bind(vm_id)
    .bind(observed_runtime_status)
    .bind(observed_health)
    .execute(&state.pool)
    .await
    .expect("seed vm_observed_state");
}

/// Seed a live VM with an explicit observed power state.
async fn seed_vm_with_power(
    state: &AppState,
    vm_id: &str,
    desired_power_state: &str,
    observed_runtime_status: &str,
    observed_health: &str,
    observed_power_state: &str,
) {
    seed_vm_rows(state, vm_id, desired_power_state).await;
    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, node_id, last_error, health_status, \
          observed_power_state) \
         VALUES (?, 0, ?, 'n-1', NULL, ?, ?)",
    )
    .bind(vm_id)
    .bind(observed_runtime_status)
    .bind(observed_health)
    .bind(observed_power_state)
    .execute(&state.pool)
    .await
    .expect("seed vm_observed_state with observed_power_state");
}

/// Seed a live VM whose observed `health_status` is SQL `NULL`.
async fn seed_vm_null_health(
    state: &AppState,
    vm_id: &str,
    desired_power_state: &str,
    observed_runtime_status: &str,
) {
    seed_vm_rows(state, vm_id, desired_power_state).await;
    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, node_id, last_error, health_status) \
         VALUES (?, 0, ?, 'n-1', NULL, NULL)",
    )
    .bind(vm_id)
    .bind(observed_runtime_status)
    .execute(&state.pool)
    .await
    .expect("seed vm_observed_state (null health)");
}

async fn seed_vm_rows(state: &AppState, vm_id: &str, desired_power_state: &str) {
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

/// Mark a VM's delete operation terminal-succeeded so `live_vms` excludes it.
async fn seed_delete_tombstone(state: &AppState, vm_id: &str) {
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status) \
         VALUES (?, ?, 'vm', ?, 'DeleteVm', 'Succeeded')",
    )
    .bind(format!("op-delete-{vm_id}"))
    .bind(format!("idem-delete-{vm_id}"))
    .bind(vm_id)
    .execute(&state.pool)
    .await
    .expect("seed delete operation");
}

#[tokio::test]
async fn overview_separates_desired_and_observed_running() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;

    // vm-a: observed-known Running — the only *observed* running workload.
    seed_vm(&state, "vm-a", "Running", "Running", "healthy").await;
    // vm-b: core-managed projection (health Unknown) — desired-running only.
    seed_vm(&state, "vm-b", "Running", "Running", "unknown").await;
    // vm-c: observed-known but Stopped — not running.
    seed_vm(&state, "vm-c", "Stopped", "Stopped", "healthy").await;
    // vm-d: legacy agents report `Healthy` (capital H) — case-insensitive.
    seed_vm(&state, "vm-d", "Running", "Running", "Healthy").await;
    // vm-e: NULL health is "not observed", never running/healthy.
    seed_vm_null_health(&state, "vm-e", "Running", "Running").await;
    // vm-f: Core-journal Failed is real authority state even with unknown
    // health — it is known, but not running.
    seed_vm(&state, "vm-f", "Running", "Failed", "unknown").await;
    // vm-tomb: deleted (tombstoned) VM with a stale live observed row must
    // not count in any overview total.
    seed_vm(&state, "vm-tomb", "Running", "Running", "healthy").await;
    seed_delete_tombstone(&state, "vm-tomb").await;

    let (status, body) = post_with_token(state.clone(), "/v1/overview", &token, "{}").await;
    assert_eq!(status, StatusCode::OK, "overview body: {body}");

    assert_eq!(body["vms_total"].as_i64(), Some(6), "body: {body}");
    assert_eq!(
        body["vms_desired_running"].as_i64(),
        Some(5),
        "desired-running must count the projection: {body}"
    );
    assert_eq!(
        body["vms_observed_running"].as_i64(),
        Some(2),
        "observed-running must require a real observation (a + capital-H d): {body}"
    );
    assert_eq!(
        body["vms_running"].as_i64(),
        Some(2),
        "compatibility field must stay observed-known: {body}"
    );
    assert_eq!(
        body["vms_observed_known"].as_i64(),
        Some(4),
        "observed-known must include Failed authority and exclude Unknown/NULL/empty: {body}"
    );
    assert_eq!(
        body["vms_observed_unknown"].as_i64(),
        Some(2),
        "observed-unknown is total minus known: {body}"
    );
}

#[tokio::test]
async fn overview_uses_explicit_observed_power_and_authority_precedence() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;

    // Explicit observed Running with honestly-Unknown health is a real
    // observed running VM (core-managed).
    seed_vm_with_power(
        &state,
        "vm-explicit-running",
        "Running",
        "Running",
        "unknown",
        "Running",
    )
    .await;
    // Explicit observed Stopped overrides desired Running.
    seed_vm_with_power(
        &state,
        "vm-explicit-stopped",
        "Running",
        "Running",
        "unknown",
        "Stopped",
    )
    .await;
    // Stale explicit Running cannot hide authority Failed/Pending.
    seed_vm_with_power(
        &state,
        "vm-failed-stale",
        "Running",
        "Failed",
        "unknown",
        "Running",
    )
    .await;
    seed_vm_with_power(
        &state,
        "vm-pending-stale",
        "Running",
        "Pending",
        "unknown",
        "Running",
    )
    .await;
    // Legacy real-health Running remains observed when explicit power is
    // absent/unknown.
    seed_vm_with_power(
        &state,
        "vm-legacy-health",
        "Running",
        "Running",
        "healthy",
        "unknown",
    )
    .await;
    // Desired-only projection with no explicit/health observation.
    seed_vm_with_power(
        &state,
        "vm-desired-only",
        "Running",
        "Running",
        "unknown",
        "unknown",
    )
    .await;

    let (status, body) = post_with_token(state.clone(), "/v1/overview", &token, "{}").await;
    assert_eq!(status, StatusCode::OK, "overview body: {body}");
    assert_eq!(body["vms_total"].as_i64(), Some(6), "body: {body}");
    assert_eq!(
        body["vms_observed_running"].as_i64(),
        Some(2),
        "only explicit-running and legacy-health-running are observed running: {body}"
    );
    assert_eq!(
        body["vms_running"].as_i64(),
        Some(2),
        "compatibility field must stay observed-known: {body}"
    );
    assert_eq!(
        body["vms_observed_known"].as_i64(),
        Some(5),
        "explicit observed + authority states are known; desired-only is unknown: {body}"
    );
    assert_eq!(
        body["vms_observed_unknown"].as_i64(),
        Some(1),
        "body: {body}"
    );
}

/// `/v1/metrics` uses the same explicit-observed-power qualification as the
/// VM views: explicit running/stopped wins over legacy health, authority
/// Failed/Pending excludes stale explicit observation, and desired-only
/// projections never count as running.
#[tokio::test]
async fn metrics_uses_explicit_observed_power_and_authority_precedence() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    seed_vm_with_power(
        &state,
        "vm-explicit-running",
        "Running",
        "Running",
        "unknown",
        "Running",
    )
    .await;
    seed_vm_with_power(
        &state,
        "vm-explicit-stopped",
        "Running",
        "Running",
        "healthy",
        "Stopped",
    )
    .await;
    seed_vm_with_power(
        &state,
        "vm-failed-stale",
        "Running",
        "Failed",
        "healthy",
        "Running",
    )
    .await;
    seed_vm_with_power(
        &state,
        "vm-pending-stale",
        "Running",
        "Pending",
        "healthy",
        "Running",
    )
    .await;
    seed_vm_with_power(
        &state,
        "vm-legacy-health",
        "Running",
        "Running",
        "healthy",
        "unknown",
    )
    .await;
    seed_vm_with_power(
        &state,
        "vm-desired-only",
        "Running",
        "Running",
        "unknown",
        "unknown",
    )
    .await;
    sqlx::query(
        "INSERT INTO vm_metrics \
             (vm_id, collected_at, cpu_percent, memory_bytes_used, memory_bytes_total) VALUES \
         ('vm-explicit-running', '2026-01-01T00:00:00Z', 10.0, 1073741824, 8589934592), \
         ('vm-explicit-stopped', '2026-01-01T00:00:00Z', 20.0, 2147483648, 8589934592), \
         ('vm-failed-stale', '2026-01-01T00:00:00Z', 30.0, 3221225472, 8589934592), \
         ('vm-pending-stale', '2026-01-01T00:00:00Z', 30.0, 3221225472, 8589934592), \
         ('vm-legacy-health', '2026-01-01T00:00:00Z', 40.0, 4294967296, 8589934592), \
         ('vm-desired-only', '2026-01-01T00:00:00Z', 50.0, 5368709120, 8589934592)",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm_metrics");

    let (status, body) = post_with_token(state.clone(), "/v1/metrics", &token, "{}").await;
    assert_eq!(status, StatusCode::OK, "metrics body: {body}");
    assert_eq!(body["vms"]["total"].as_i64(), Some(6), "body: {body}");
    assert_eq!(
        body["vms"]["running"].as_i64(),
        Some(2),
        "only explicit-running and legacy-health-running are running: {body}"
    );
    assert_eq!(
        body["vms"]["stopped"].as_i64(),
        Some(1),
        "explicit observed Stopped wins over legacy health: {body}"
    );
    let top = body["top_consumers"].as_array().expect("top_consumers");
    let top_ids: Vec<&str> = top
        .iter()
        .map(|row| row["vm_id"].as_str().expect("vm_id"))
        .collect();
    assert_eq!(
        top_ids,
        vec!["vm-legacy-health", "vm-explicit-running"],
        "top consumers must exclude authority and non-explicit non-legacy rows: {body}"
    );
}

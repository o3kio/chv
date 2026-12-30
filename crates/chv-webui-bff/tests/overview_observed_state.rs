#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! Integration tests for the overview counts derived from observed state
//! (#794 review): node/network health values written by agents are
//! case-insensitive (`Healthy` from legacy paths, `healthy` from the new nwd
//! topology path), and a core-managed network with generation 0 must still
//! count as healthy.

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
use serde_json::Value;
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
        _destination: String,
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
        _volume_id: String,
        _snapshot_name: String,
        _expected_generation: Option<u64>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!()
    }
    async fn delete_volume_snapshot(
        &self,
        _volume_id: String,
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
        agent_runtime_dir: std::path::PathBuf::from("/var/lib/chv/agent"),
        cache: chv_webui_bff::BffCache::new(5),
        clock: Arc::new(SystemClock),
        monitoring: None,
        monitoring_health: chv_monitoring_store::MonitoringHealth::new(),
    }
}

async fn seed_jwt_as(state: &AppState, role: &str) -> String {
    sqlx::query(
        "INSERT INTO users (user_id, username, password_hash, role, must_change_password) \
         VALUES (?, ?, 'x', ?, 0)",
    )
    .bind(format!("u-{role}"))
    .bind(role)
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
        sub: format!("u-{role}"),
        username: role.to_string(),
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

async fn post_overview(state: &AppState, token: &str) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri("/v1/overview")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let response = chv_webui_bff::bff_router(state.clone())
        .with_state(state.clone())
        .oneshot(req)
        .await
        .expect("route request");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

async fn seed_node(pool: &sqlx::SqlitePool, node_id: &str, health: &str) {
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
        .bind(node_id)
        .bind(node_id)
        .bind(node_id)
        .execute(pool)
        .await
        .expect("seed node");
    sqlx::query(
        "INSERT INTO node_observed_state \
         (node_id, observed_generation, observed_state, health_status) \
         VALUES (?, 1, 'TenantReady', ?)",
    )
    .bind(node_id)
    .bind(health)
    .execute(pool)
    .await
    .expect("seed node observed state");
}

async fn seed_network(
    pool: &sqlx::SqlitePool,
    network_id: &str,
    desired_status: &str,
    observed_generation: i64,
    runtime_status: &str,
    health: &str,
) {
    sqlx::query("INSERT INTO networks (network_id, display_name) VALUES (?, ?)")
        .bind(network_id)
        .bind(network_id)
        .execute(pool)
        .await
        .expect("seed network");
    sqlx::query(
        "INSERT INTO network_desired_state (network_id, desired_generation, desired_status) \
         VALUES (?, 1, ?)",
    )
    .bind(network_id)
    .bind(desired_status)
    .execute(pool)
    .await
    .expect("seed network desired state");
    sqlx::query(
        "INSERT INTO network_observed_state \
         (network_id, observed_generation, runtime_status, health_status) \
         VALUES (?, ?, ?, ?)",
    )
    .bind(network_id)
    .bind(observed_generation)
    .bind(runtime_status)
    .bind(health)
    .execute(pool)
    .await
    .expect("seed network observed state");
}

#[tokio::test]
async fn overview_counts_network_and_node_health_case_insensitively() {
    let state = build_state().await;
    let token = seed_jwt_as(&state, "viewer").await;

    seed_node(&state.pool, "node-degraded", "Degraded").await;
    seed_node(&state.pool, "node-healthy", "Healthy").await;

    // Counts: lowercase healthy, uppercase Healthy, and the core-managed
    // shape (generation 0 + Ready) all count. `degraded` and the Deleting
    // tombstone do not.
    seed_network(&state.pool, "net-healthy", "Ready", 3, "Ready", "healthy").await;
    seed_network(&state.pool, "net-legacy", "Ready", 5, "Ready", "Healthy").await;
    seed_network(&state.pool, "net-core", "Ready", 0, "Ready", "healthy").await;
    seed_network(
        &state.pool,
        "net-degraded",
        "Ready",
        2,
        "Pending",
        "degraded",
    )
    .await;
    seed_network(
        &state.pool,
        "net-deleting",
        "Deleting",
        4,
        "Ready",
        "healthy",
    )
    .await;

    let (status, body) = post_overview(&state, &token).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["networks_total"], 4);
    assert_eq!(body["networks_healthy"], 3);
    assert_eq!(body["nodes_total"], 2);
    assert_eq!(body["nodes_degraded"], 1);
}

#[tokio::test]
async fn overview_alerts_expose_id_source_and_target_for_merged_triage() {
    let state = build_state().await;
    let token = seed_jwt_as(&state, "viewer").await;

    for (alert_id, source, status, severity, kind, resource_id, message) in [
        (
            "op-cert-1",
            "operational",
            "open",
            "Warning",
            "node",
            "node-1",
            "Certificate expires in 2 days",
        ),
        (
            "mon-cpu-1",
            "monitoring",
            "firing",
            "Critical",
            "vm",
            "vm-1",
            "Instance CPU pressure",
        ),
        (
            "mon-pending-1",
            "monitoring",
            "pending",
            "Warning",
            "vm",
            "vm-2",
            "Pending CPU pressure",
        ),
        (
            "op-resolved-1",
            "operational",
            "resolved",
            "Warning",
            "node",
            "node-1",
            "Resolved certificate issue",
        ),
    ] {
        sqlx::query(
            "INSERT INTO alerts \
             (alert_id, alert_type, severity, resource_kind, resource_id, status, message, source) \
             VALUES (?, 'test', ?, ?, ?, ?, ?, ?)",
        )
        .bind(alert_id)
        .bind(severity)
        .bind(kind)
        .bind(resource_id)
        .bind(status)
        .bind(message)
        .bind(source)
        .execute(&state.pool)
        .await
        .expect("seed alert");
    }

    let (status, body) = post_overview(&state, &token).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["unresolved_alerts"], 2);

    let alerts = body["alerts"].as_array().expect("alerts array");
    assert_eq!(
        alerts.len(),
        2,
        "pending and resolved rows are excluded: {body}"
    );
    let operational = alerts
        .iter()
        .find(|alert| alert["alert_id"] == "op-cert-1")
        .expect("operational alert present");
    assert_eq!(operational["source"], "operational");
    assert_eq!(operational["target_kind"], "node");
    assert_eq!(operational["target_id"], "node-1");
    assert_eq!(operational["summary"], "Certificate expires in 2 days");
    assert_eq!(operational["scope"], "Cluster");
    assert_eq!(operational["severity"], "warning");

    let monitoring = alerts
        .iter()
        .find(|alert| alert["alert_id"] == "mon-cpu-1")
        .expect("monitoring alert present");
    assert_eq!(monitoring["source"], "monitoring");
    assert_eq!(monitoring["target_kind"], "vm");
    assert_eq!(monitoring["target_id"], "vm-1");
    assert_eq!(monitoring["severity"], "critical");
}

#[tokio::test]
async fn overview_counts_retry_pending_and_awaiting_operator_input_as_active_tasks() {
    let state = build_state().await;
    let token = seed_jwt_as(&state, "viewer").await;

    for (operation_id, status) in [
        ("op-pending", "Pending"),
        ("op-accepted", "Accepted"),
        ("op-running", "Running"),
        ("op-retry", "RetryPending"),
        ("op-await", "AwaitingOperatorInput"),
        ("op-succeeded", "Succeeded"),
        ("op-failed", "Failed"),
        ("op-rejected", "Rejected"),
        ("op-cancelled", "Cancelled"),
        ("op-stale", "Stale"),
        ("op-conflict", "Conflict"),
    ] {
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status) \
             VALUES (?, ?, 'vm', 'vm-1', 'StartVm', ?)",
        )
        .bind(operation_id)
        .bind(format!("idem-{operation_id}"))
        .bind(status)
        .execute(&state.pool)
        .await
        .expect("seed operation");
    }

    let (status, body) = post_overview(&state, &token).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(
        body["active_tasks"].as_i64(),
        Some(5),
        "Pending/Accepted/Running/RetryPending/AwaitingOperatorInput are the active set: {body}"
    );
}

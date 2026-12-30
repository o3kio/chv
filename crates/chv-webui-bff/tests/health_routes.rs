#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! Integration tests for the operator health routes (`chvctl health ...`).
//!
//! Issue #320: `chvctl health check | cluster | report <id>` issue GET
//! requests to `/v1/health`, `/v1/cluster/health`, and
//! `/v1/nodes/{node_id}/health`, which previously hit no route at all
//! (404/501 on every healthy deployment). These tests boot the real
//! `bff_router` and assert the read-only contract end-to-end:
//!
//! - authentication is required (anonymous request -> 401);
//! - `/v1/health` reports database reachability;
//! - `/v1/cluster/health` aggregates `node_observed_state` with a stable
//!   shape and an overall status;
//! - `/v1/nodes/{id}/health` returns the per-node observed health and 404s
//!   on unknown node ids.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use chv_common::SystemClock;
use chv_controlplane_store::{
    AlertRepository, AlertRuleRepository, ApplyRunRepository, AuditLogFilter, AuditLogRepository,
    BackupRepository, DesiredStateRepository, DriftReportRepository, EventRepository,
    ImageRepository, NetworkRepository, NodeRepository, NotificationOutboxRepository,
    ObservedStateRepository, OperationRepository, TopologyRepository,
};
use chv_webui_bff::console::{
    BootLogRequest, BootLogResponse, ConsoleAttachRequest, ConsoleSession, ConsoleTransport,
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
        monitoring: None,
        monitoring_health: chv_webui_bff::MonitoringHealth::new(),
        agent_runtime_dir: std::path::PathBuf::from("/var/lib/chv/agent"),
        cache: chv_webui_bff::BffCache::new(5),
        clock: Arc::new(SystemClock),
    }
}

/// Seed a user with the given role and return a usable JWT bearer token.
async fn seed_jwt_with_role(state: &AppState, user_id: &str, username: &str, role: &str) -> String {
    sqlx::query(
        "INSERT INTO users (user_id, username, password_hash, role, must_change_password) \
         VALUES (?, ?, 'x', ?, 0)",
    )
    .bind(user_id)
    .bind(username)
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
        username: username.to_string(),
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

/// Seed an operator user and return a usable JWT bearer token.
async fn seed_jwt(state: &AppState) -> String {
    seed_jwt_with_role(state, "u-ops", "ops", "operator").await
}

const TEST_ED_PRIVATE_PEM: &[u8] = b"-----BEGIN PRIVATE KEY-----\n\
MC4CAQAwBQYDK2VwBCIEIDjqRHI5R6Itt2l90bJz3pcTRtmRoMCjoYgrJJ01eXz+\n\
-----END PRIVATE KEY-----\n";

#[derive(Clone)]
enum FakeBootLog {
    Ok(BootLogResponse),
    Err(u16, String, String),
}

struct FakeConsoleTransport {
    boot_log: FakeBootLog,
    requests: Mutex<Vec<BootLogRequest>>,
}

#[async_trait]
impl ConsoleTransport for FakeConsoleTransport {
    async fn attach_console(
        &self,
        _request: ConsoleAttachRequest,
    ) -> Result<ConsoleSession, BffError> {
        Err(BffError::ClusterApi {
            status: 503,
            code: "CONSOLE_ROUTE_UNAVAILABLE".into(),
            message: "test transport has no console session".into(),
        })
    }

    async fn read_boot_log(&self, request: BootLogRequest) -> Result<BootLogResponse, BffError> {
        self.requests.lock().unwrap().push(request);
        match &self.boot_log {
            FakeBootLog::Ok(response) => Ok(response.clone()),
            FakeBootLog::Err(status, code, message) => Err(BffError::ClusterApi {
                status: *status,
                code: code.clone(),
                message: message.clone(),
            }),
        }
    }
}

fn hardened_signer() -> Arc<chv_common::ConsoleTicketSigner> {
    Arc::new(
        chv_common::ConsoleTicketSigner::from_ed25519_pem(TEST_ED_PRIVATE_PEM)
            .expect("valid test signing key"),
    )
}

fn enable_managed_console<T: ConsoleTransport + 'static>(state: &mut AppState, transport: Arc<T>) {
    state.console_ticket_signer = Some(hardened_signer());
    state.console_transport = Some(transport);
}

async fn advertise_console_rpc(state: &AppState, node_id: &str) {
    sqlx::query(
        "INSERT OR REPLACE INTO node_feature_capabilities (node_id, capabilities_json) \
         VALUES (?, ?)",
    )
    .bind(node_id)
    .bind(format!(
        "[\"{}\"]",
        chv_common::console_ticket::CONSOLE_RPC_CAPABILITY
    ))
    .execute(&state.pool)
    .await
    .expect("advertise console.rpc-v1");
}

/// Seed one node with the given observed health status and the schema's
/// default `observed_at` (now).
async fn seed_node(state: &AppState, node_id: &str, health: Option<&str>) {
    seed_node_with_observation(state, node_id, health, None).await;
}

/// Seed fresh inventory. Health is capacity-bounded: a node without an
/// inventory report is `degraded` (fail closed), so every "healthy" fixture
/// carries one.
async fn seed_inventory(state: &AppState, node_id: &str, reported_at: &str) {
    sqlx::query(
        "INSERT INTO node_inventory \
         (node_id, architecture, cpu_count, memory_bytes, last_reported_at) \
         VALUES (?, 'x86_64', 8, 8589934592, ?)",
    )
    .bind(node_id)
    .bind(reported_at)
    .execute(&state.pool)
    .await
    .expect("seed inventory");
}

/// Seed one node, optionally pinning the evidence timestamp. `None` keeps the
/// column default (`now`), i.e. fresh evidence.
async fn seed_node_with_observation(
    state: &AppState,
    node_id: &str,
    health: Option<&str>,
    observed_at: Option<&str>,
) {
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
        .bind(node_id)
        .bind(format!("host-{node_id}"))
        .bind(format!("Node {node_id}"))
        .execute(&state.pool)
        .await
        .expect("seed node");

    match observed_at {
        Some(observed_at) => {
            // Tests that pin evidence also pin the CP receipt time to the same
            // instant, because freshness is judged by receipt time.
            sqlx::query(
                "INSERT INTO node_observed_state (node_id, observed_generation, observed_state, \
                 health_status, runtime_status, observed_at, last_seen_at) \
                 VALUES (?, 1, 'TenantReady', ?, 'Running', ?, ?)",
            )
            .bind(node_id)
            .bind(health)
            .bind(observed_at)
            .bind(observed_at)
            .execute(&state.pool)
            .await
            .expect("seed observed state");
        }
        None => {
            sqlx::query(
                "INSERT INTO node_observed_state (node_id, observed_generation, observed_state, \
                 health_status, runtime_status, last_seen_at) \
                 VALUES (?, 1, 'TenantReady', ?, 'Running', \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
            )
            .bind(node_id)
            .bind(health)
            .execute(&state.pool)
            .await
            .expect("seed observed state");
        }
    }

    seed_inventory(state, node_id, &observed_seconds_ago(1)).await;
}

/// Seed a node whose agent-supplied observation time and CP receipt time
/// differ, to prove freshness uses receipt time only.
async fn seed_node_with_times(
    state: &AppState,
    node_id: &str,
    health: Option<&str>,
    observed_at: &str,
    received_at: &str,
) {
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
        .bind(node_id)
        .bind(format!("host-{node_id}"))
        .bind(format!("Node {node_id}"))
        .execute(&state.pool)
        .await
        .expect("seed node");
    sqlx::query(
        "INSERT INTO node_observed_state (node_id, observed_generation, observed_state, \
         health_status, runtime_status, observed_at, last_seen_at) \
         VALUES (?, 1, 'TenantReady', ?, 'Running', ?, ?)",
    )
    .bind(node_id)
    .bind(health)
    .bind(observed_at)
    .bind(received_at)
    .execute(&state.pool)
    .await
    .expect("seed observed state");

    seed_inventory(state, node_id, &observed_seconds_ago(1)).await;
}

fn observed_seconds_ago(seconds: i64) -> String {
    chv_common::datetime::format_rfc3339_seconds(
        time::OffsetDateTime::now_utc() - time::Duration::seconds(seconds),
    )
}

async fn get_with_token(
    state: AppState,
    path: &str,
    token: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state);
    let mut builder = Request::builder().method("GET").uri(path);
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let req = builder.body(Body::empty()).unwrap();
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

// ---------------------------------------------------------------------------
// /v1/health
// ---------------------------------------------------------------------------

#[tokio::test]
async fn health_requires_authentication() {
    let state = build_state().await;
    let (status, _) = get_with_token(state, "/v1/health", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn health_reports_database_reachable() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    let (status, body) = get_with_token(state, "/v1/health", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
    assert_eq!(body["database"], "reachable");
}

// ---------------------------------------------------------------------------
// /v1/cluster/health
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cluster_health_aggregates_node_states() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state, "n-1", Some("healthy")).await;
    seed_node(&state, "n-2", Some("healthy")).await;
    seed_node(&state, "n-3", Some("degraded")).await;

    let (status, body) = get_with_token(state, "/v1/cluster/health", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "degraded");
    assert_eq!(body["total_nodes"], 3);
    assert_eq!(body["healthy"], 2);
    assert_eq!(body["degraded"], 1);
    assert_eq!(body["critical"], 0);
    assert_eq!(body["warning"], 0);
    assert_eq!(body["unknown"], 0);
}

#[tokio::test]
async fn cluster_health_stale_evidence_is_unreachable_with_age() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state, "fresh", Some("healthy")).await;
    seed_node_with_observation(
        &state,
        "stale",
        Some("healthy"),
        Some(&observed_seconds_ago(300)),
    )
    .await;

    let (status, body) = get_with_token(state, "/v1/cluster/health", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    // A node whose heartbeat stopped is not healthy evidence: it is
    // `unreachable` (D-CL3, >30 s) and the fleet is degraded.
    assert_eq!(body["status"], "degraded");
    assert_eq!(body["cluster"], "Degraded");
    assert_eq!(body["total_nodes"], 2);
    assert_eq!(body["healthy"], 1);
    assert_eq!(body["unreachable"], 1);
    assert_eq!(body["unknown"], 0);
    assert_eq!(body["stale_nodes"], 1);
    assert!(
        body["age_seconds"].as_i64().unwrap_or(0) >= 290,
        "age_seconds must expose the oldest evidence: {body}"
    );
    assert_eq!(body["dimensions"]["control_plane"]["status"], "Healthy");
    assert_eq!(body["dimensions"]["nodes"]["status"], "Degraded");
    assert_eq!(body["dimensions"]["nodes"]["healthy"], 1);
    assert_eq!(body["dimensions"]["nodes"]["total"], 2);
    assert_eq!(body["dimensions"]["storage"]["status"], "Unknown");
    assert_eq!(body["dimensions"]["network"]["status"], "Unknown");
    assert_eq!(body["dimensions"]["migrations"]["status"], "Unknown");
    assert_eq!(body["quorum"]["status"], "NotApplicable");
}

#[tokio::test]
async fn cluster_health_heartbeat_suspect_window_is_degraded() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    // 20 s: past the 15 s suspect bound, inside the 30 s unreachable bound.
    seed_node_with_observation(
        &state,
        "suspect",
        Some("healthy"),
        Some(&observed_seconds_ago(20)),
    )
    .await;

    let (status, body) = get_with_token(state, "/v1/cluster/health", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["degraded"], 1);
    assert_eq!(body["unreachable"], 0);
    assert_eq!(body["status"], "degraded");
    assert_eq!(body["cluster"], "Degraded");
    // 20 s is inside the 45 s placement freshness bound, so it is not "stale"
    // in the capacity sense even though the heartbeat is suspect.
    assert_eq!(body["stale_nodes"], 0);
}

#[tokio::test]
async fn cluster_health_freshness_uses_control_plane_receipt_time() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;

    // Agent clock is an hour behind, but the CP received a report a second
    // ago: the node is fresh and healthy.
    seed_node_with_times(
        &state,
        "agent-behind",
        Some("healthy"),
        &observed_seconds_ago(3600),
        &observed_seconds_ago(1),
    )
    .await;
    // Agent clock is an hour ahead, but the CP has not heard from the node for
    // 300 s: it is stale, never blessable as fresh by its own clock.
    seed_node_with_times(
        &state,
        "agent-ahead",
        Some("healthy"),
        &observed_seconds_ago(-3600),
        &observed_seconds_ago(300),
    )
    .await;

    let (status, body) =
        get_with_token(state.clone(), "/v1/nodes/agent-behind/health", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["health"], "healthy");
    assert_eq!(body["stale"], false);
    assert!(
        body["age_seconds"].as_i64().unwrap_or(i64::MAX) <= 5,
        "receipt-based age must be small: {body}"
    );

    let (status, body) =
        get_with_token(state.clone(), "/v1/nodes/agent-ahead/health", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["health"], "unreachable");
    assert_eq!(body["health_raw"], "healthy");
    assert_eq!(body["stale"], true);
    assert!(
        body["age_seconds"].as_i64().unwrap_or(0) >= 290,
        "receipt-based age must expose the stale gap: {body}"
    );

    let (status, body) = get_with_token(state, "/v1/cluster/health", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["stale_nodes"], 1);
    assert_eq!(body["healthy"], 1);
    assert_eq!(body["unreachable"], 1);
    assert_eq!(body["unknown"], 0);
}

#[tokio::test]
async fn cluster_health_keeps_unobserved_dimensions_unknown() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state, "n-1", Some("healthy")).await;

    let (status, body) = get_with_token(state, "/v1/cluster/health", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["dimensions"]["nodes"]["status"], "Healthy");
    for dimension in ["storage", "network", "migrations"] {
        assert_eq!(
            body["dimensions"][dimension]["status"], "Unknown",
            "{dimension} must be explicitly Unknown, not omitted"
        );
        assert!(
            body["dimensions"][dimension]["age_seconds"].is_null(),
            "{dimension} must carry an explicit null age"
        );
    }
    // A healthy node fleet does not make an unobserved cluster Healthy.
    assert_eq!(body["cluster"], "Unknown");
}

#[tokio::test]
async fn cluster_health_critical_dominates_and_empty_fleet_is_unknown() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;

    let (status, body) = get_with_token(state, "/v1/cluster/health", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "unknown");
    assert_eq!(body["total_nodes"], 0);

    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state, "n-1", Some("critical")).await;
    seed_node(&state, "n-2", None).await;
    let (status, body) = get_with_token(state, "/v1/cluster/health", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "critical");
    assert_eq!(body["unknown"], 1);
    assert_eq!(body["critical"], 1);
}

// ---------------------------------------------------------------------------
// /v1/nodes/{node_id}/health
// ---------------------------------------------------------------------------

#[tokio::test]
async fn node_health_returns_observed_state() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state, "n-1", Some("healthy")).await;

    let (status, body) = get_with_token(state, "/v1/nodes/n-1/health", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["node_id"], "n-1");
    assert_eq!(body["hostname"], "host-n-1");
    assert_eq!(body["state"], "TenantReady");
    assert_eq!(body["health"], "healthy");
    assert_eq!(body["runtime_status"], "Running");
}

#[tokio::test]
async fn node_health_stale_evidence_is_unreachable() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node_with_observation(
        &state,
        "n-1",
        Some("healthy"),
        Some(&observed_seconds_ago(300)),
    )
    .await;

    let (status, body) = get_with_token(state, "/v1/nodes/n-1/health", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["health"], "unreachable");
    assert_eq!(body["health_raw"], "healthy");
    assert_eq!(body["stale"], true);
    assert!(
        body["age_seconds"].as_i64().unwrap_or(0) >= 290,
        "age_seconds must expose the evidence age: {body}"
    );
}

#[tokio::test]
async fn node_health_unknown_node_is_404() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    let (status, _) = get_with_token(state, "/v1/nodes/nope/health", Some(&token)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn removed_node_is_hidden_from_health_surfaces() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state, "live", Some("healthy")).await;
    seed_node(&state, "retired", Some("healthy")).await;
    sqlx::query(
        "UPDATE nodes SET removed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
         membership_state = 'removed' WHERE node_id = 'retired'",
    )
    .execute(&state.pool)
    .await
    .expect("tombstone node");

    let (status, body) = get_with_token(state.clone(), "/v1/cluster/health", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total_nodes"], 1);
    assert_eq!(body["healthy"], 1);

    let (status, _) = get_with_token(state, "/v1/nodes/retired/health", Some(&token)).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a removed node has no live health surface"
    );
}

async fn post_with_token(
    state: AppState,
    path: &str,
    body: serde_json::Value,
    token: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state);
    let mut builder = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json");
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let req = builder.body(Body::from(body.to_string())).unwrap();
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

#[tokio::test]
async fn removed_node_is_absent_from_list_and_get() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state, "live", Some("healthy")).await;
    seed_node(&state, "retired", Some("healthy")).await;
    sqlx::query(
        "UPDATE nodes SET removed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
         membership_state = 'removed' WHERE node_id = 'retired'",
    )
    .execute(&state.pool)
    .await
    .expect("tombstone node");

    let (status, body) = post_with_token(
        state.clone(),
        "/v1/nodes",
        serde_json::json!({ "page": 1, "page_size": 50 }),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["page"]["total_items"], 1);
    assert_eq!(body["items"].as_array().unwrap().len(), 1);
    assert_eq!(body["items"][0]["node_id"], "live");

    let (status, _) = post_with_token(
        state,
        "/v1/nodes/get",
        serde_json::json!({ "node_id": "retired" }),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn removed_node_console_url_is_typed_unavailable() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state, "retired", Some("healthy")).await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abc123', 'retired', 'VM on retired', 'u-ops')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");
    sqlx::query(
        "UPDATE nodes SET removed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
         membership_state = 'removed', agent_ws_address = NULL WHERE node_id = 'retired'",
    )
    .execute(&state.pool)
    .await
    .expect("tombstone node");

    let (status, body) = get_with_token(state, "/v1/vms/abc123/console-url", Some(&token)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body: {body}");
    assert_eq!(body["code"], "CONSOLE_ROUTE_UNAVAILABLE");
}

#[tokio::test]
async fn proxied_console_url_defaults_for_node_without_ws_address() {
    let mut state = build_state().await;
    let token = seed_jwt(&state).await;
    let transport = Arc::new(FakeConsoleTransport {
        boot_log: FakeBootLog::Err(503, "CONSOLE_ROUTE_UNAVAILABLE".into(), "unused".into()),
        requests: Mutex::new(Vec::new()),
    });
    enable_managed_console(&mut state, transport);
    seed_node(&state, "remote", Some("healthy")).await;
    advertise_console_rpc(&state, "remote").await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abcdef', 'remote', 'Proxied VM', 'u-ops')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");

    let (status, body) = get_with_token(state, "/v1/vms/abcdef/console-url", Some(&token)).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["node_id"], "remote");
    assert_eq!(body["url"], "/ws/vms/remote/abcdef/console");
    assert!(
        body["token"]
            .as_str()
            .is_some_and(|token| !token.is_empty()),
        "body: {body}"
    );
}

#[tokio::test]
async fn remote_console_log_is_fetched_from_owning_agent_via_transport() {
    let mut state = build_state().await;
    let token = seed_jwt(&state).await;
    let transport = Arc::new(FakeConsoleTransport {
        boot_log: FakeBootLog::Ok(BootLogResponse {
            vm_id: "abcdef".into(),
            content: "remote boot\n".into(),
            lines: 1,
            truncated_bytes: false,
            truncated_lines: false,
            log_present: true,
        }),
        requests: Mutex::new(Vec::new()),
    });
    enable_managed_console(&mut state, transport.clone());
    seed_node(&state, "remote", Some("healthy")).await;
    advertise_console_rpc(&state, "remote").await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abcdef', 'remote', 'Remote VM', 'u-ops')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");

    let (status, body) = post_with_token(
        state,
        "/v1/vms/console",
        serde_json::json!({ "vm_id": "abcdef" }),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["vm_id"], "abcdef");
    assert_eq!(body["content"], "remote boot\n");
    assert_eq!(body["lines"], 1);

    let requests = transport.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.node_id, "remote");
    assert_eq!(request.vm_id, "abcdef");
    assert_eq!(request.max_bytes, 0);
    assert_eq!(request.max_lines, 0);
    let verifier = hardened_signer().verifier("remote").expect("verifier");
    let claims = verifier
        .validate(&request.ticket, chv_common::CONSOLE_LOG_AUDIENCE)
        .expect("BFF must send a valid hardened boot-log ticket");
    assert_eq!(claims.sub, "abcdef");
    assert_eq!(claims.node_id, "remote");
    assert_eq!(claims.username, "ops");
    assert!(!claims.jti.is_empty());
    assert!(
        verifier
            .validate(&request.ticket, chv_common::CONSOLE_AUDIENCE)
            .is_err(),
        "boot-log ticket must not be valid for interactive console"
    );
}

async fn audit_rows_for_vm_action(
    state: &AppState,
    action: &str,
    vm_id: &str,
) -> Vec<chv_controlplane_store::AuditLogRow> {
    let filter = AuditLogFilter {
        action: Some(action.to_string()),
        resource_id: Some(vm_id.to_string()),
        ..Default::default()
    };
    let (rows, _total) = AuditLogRepository::new(state.pool.clone())
        .query(&filter, 100, 0)
        .await
        .expect("query console audit rows");
    rows
}

#[tokio::test]
async fn console_issue_and_boot_log_emit_body_free_audit_rows() {
    const BOOT_LOG_SECRET: &str = "BOOT_LOG_CONTENT_MUST_NOT_BE_AUDITED";

    let mut state = build_state().await;
    let token = seed_jwt(&state).await;
    let transport = Arc::new(FakeConsoleTransport {
        boot_log: FakeBootLog::Ok(BootLogResponse {
            vm_id: "abcdef".into(),
            content: format!("{BOOT_LOG_SECRET}\n"),
            lines: 1,
            truncated_bytes: false,
            truncated_lines: false,
            log_present: true,
        }),
        requests: Mutex::new(Vec::new()),
    });
    enable_managed_console(&mut state, transport);
    seed_node(&state, "remote", Some("healthy")).await;
    advertise_console_rpc(&state, "remote").await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abcdef', 'remote', 'Audited VM', 'u-ops')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");

    let (status, issue_body) =
        get_with_token(state.clone(), "/v1/vms/abcdef/console-url", Some(&token)).await;
    assert_eq!(status, StatusCode::OK, "body: {issue_body}");
    let issued_ticket = issue_body["token"]
        .as_str()
        .expect("issued console ticket")
        .to_string();
    let issue_claims = hardened_signer()
        .verifier("remote".to_string())
        .expect("verifier")
        .validate(&issued_ticket, chv_common::CONSOLE_AUDIENCE)
        .expect("valid issued ticket");

    let (status, boot_body) = post_with_token(
        state.clone(),
        "/v1/vms/console",
        serde_json::json!({ "vm_id": "abcdef" }),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {boot_body}");
    assert_eq!(boot_body["content"], format!("{BOOT_LOG_SECRET}\n"));

    let issue_rows = audit_rows_for_vm_action(&state, "console.issue", "abcdef").await;
    assert_eq!(issue_rows.len(), 1, "one issuance row");
    let issue_row = &issue_rows[0];
    assert_eq!(issue_row.method, "GET");
    assert_eq!(issue_row.path, "/v1/vms/:vm_id/console-url");
    assert_eq!(issue_row.resource_kind.as_deref(), Some("vm"));
    assert_eq!(issue_row.outcome, "success");
    assert_eq!(issue_row.status_code, 200);
    let issue_meta: serde_json::Value =
        serde_json::from_str(&issue_row.metadata).expect("issue metadata");
    assert_eq!(
        issue_meta["ticket_jti"].as_str(),
        Some(issue_claims.jti.as_str()),
        "metadata carries only the non-credential ticket jti"
    );
    assert_eq!(issue_meta["mode"], "proxied");
    assert_eq!(issue_meta["node_id"], "remote");
    assert_eq!(issue_meta["transport"], "bff-http");
    assert_eq!(issue_meta["result"], "success");
    assert!(
        !issue_row.metadata.contains(&issued_ticket),
        "ticket bytes must never enter audit metadata"
    );

    let boot_rows = audit_rows_for_vm_action(&state, "console.boot_log_read", "abcdef").await;
    assert_eq!(boot_rows.len(), 1, "one boot-log read row");
    let boot_row = &boot_rows[0];
    assert_eq!(boot_row.method, "POST");
    assert_eq!(boot_row.path, "/v1/vms/console");
    assert_eq!(boot_row.resource_kind.as_deref(), Some("vm"));
    assert_eq!(boot_row.outcome, "success");
    assert_eq!(boot_row.status_code, 200);
    let boot_meta: serde_json::Value =
        serde_json::from_str(&boot_row.metadata).expect("boot-log metadata");
    assert_eq!(boot_meta["node_id"], "remote");
    assert_eq!(boot_meta["transport"], "bff-http");
    assert_eq!(boot_meta["result"], "success");
    assert!(!boot_row.metadata.contains(BOOT_LOG_SECRET));
    assert!(!boot_row.metadata.contains(&issued_ticket));
}

#[tokio::test]
async fn remote_console_log_sequential_requests_mint_unique_tickets() {
    let mut state = build_state().await;
    let token = seed_jwt(&state).await;
    let transport = Arc::new(FakeConsoleTransport {
        boot_log: FakeBootLog::Ok(BootLogResponse {
            vm_id: "abcdef".into(),
            content: "remote boot\n".into(),
            lines: 1,
            truncated_bytes: false,
            truncated_lines: false,
            log_present: true,
        }),
        requests: Mutex::new(Vec::new()),
    });
    enable_managed_console(&mut state, transport.clone());
    seed_node(&state, "remote", Some("healthy")).await;
    advertise_console_rpc(&state, "remote").await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abcdef', 'remote', 'Remote VM', 'u-ops')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");

    for _ in 0..2 {
        let (status, body) = post_with_token(
            state.clone(),
            "/v1/vms/console",
            serde_json::json!({ "vm_id": "abcdef" }),
            Some(&token),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
        assert_eq!(body["content"], "remote boot\n");
    }

    let requests = transport.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_ne!(requests[0].ticket, requests[1].ticket);
    let verifier = hardened_signer().verifier("remote").expect("verifier");
    let first = verifier
        .validate(&requests[0].ticket, chv_common::CONSOLE_LOG_AUDIENCE)
        .expect("first ticket verifies");
    let second = verifier
        .validate(&requests[1].ticket, chv_common::CONSOLE_LOG_AUDIENCE)
        .expect("second ticket verifies");
    assert_ne!(first.jti, second.jti);
}

#[tokio::test]
async fn unreachable_node_console_log_is_typed_unavailable() {
    let mut state = build_state().await;
    let token = seed_jwt(&state).await;
    let transport = Arc::new(FakeConsoleTransport {
        boot_log: FakeBootLog::Err(
            503,
            "CONSOLE_ROUTE_UNAVAILABLE".into(),
            "agent is unreachable".into(),
        ),
        requests: Mutex::new(Vec::new()),
    });
    enable_managed_console(&mut state, transport);
    seed_node(&state, "remote", Some("healthy")).await;
    advertise_console_rpc(&state, "remote").await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abcdef', 'remote', 'Remote VM', 'u-ops')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");

    let (status, body) = post_with_token(
        state,
        "/v1/vms/console",
        serde_json::json!({ "vm_id": "abcdef" }),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body: {body}");
    assert_eq!(body["code"], "CONSOLE_ROUTE_UNAVAILABLE");
}

#[tokio::test]
async fn removed_node_console_log_is_typed_unavailable_and_never_local() {
    let mut state = build_state().await;
    let runtime_dir = tempfile::tempdir().expect("temp runtime dir");
    let log_dir = runtime_dir.path().join("vms").join("abcdef");
    std::fs::create_dir_all(&log_dir).expect("stale log dir");
    std::fs::write(log_dir.join("console.log"), "STALE_LOCAL_BOOT_LOG\n").expect("stale log");
    state.agent_runtime_dir = runtime_dir.path().to_path_buf();
    let transport = Arc::new(FakeConsoleTransport {
        boot_log: FakeBootLog::Ok(BootLogResponse {
            vm_id: "abcdef".into(),
            content: "MUST_NOT_BE_CALLED".into(),
            lines: 1,
            truncated_bytes: false,
            truncated_lines: false,
            log_present: true,
        }),
        requests: Mutex::new(Vec::new()),
    });
    enable_managed_console(&mut state, transport);
    let token = seed_jwt(&state).await;
    seed_node(&state, "retired", Some("healthy")).await;
    advertise_console_rpc(&state, "retired").await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abcdef', 'retired', 'VM on retired', 'u-ops')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");
    sqlx::query(
        "UPDATE nodes SET removed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
         membership_state = 'removed', agent_ws_address = '127.0.0.1:9' WHERE node_id = 'retired'",
    )
    .execute(&state.pool)
    .await
    .expect("tombstone node");

    let (status, body) = post_with_token(
        state,
        "/v1/vms/console",
        serde_json::json!({ "vm_id": "abcdef" }),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body: {body}");
    assert_eq!(body["code"], "CONSOLE_ROUTE_UNAVAILABLE");
    assert!(
        !body.to_string().contains("STALE_LOCAL_BOOT_LOG"),
        "removed node must never fall back to a stale local log: {body}"
    );
}

#[tokio::test]
async fn missing_owning_node_console_log_is_not_found_and_never_local() {
    let mut state = build_state().await;
    let runtime_dir = tempfile::tempdir().expect("temp runtime dir");
    let log_dir = runtime_dir.path().join("vms").join("abcdef");
    std::fs::create_dir_all(&log_dir).expect("stale log dir");
    std::fs::write(log_dir.join("console.log"), "STALE_LOCAL_BOOT_LOG\n").expect("stale log");
    state.agent_runtime_dir = runtime_dir.path().to_path_buf();
    let transport = Arc::new(FakeConsoleTransport {
        boot_log: FakeBootLog::Ok(BootLogResponse {
            vm_id: "abcdef".into(),
            content: "MUST_NOT_BE_CALLED".into(),
            lines: 1,
            truncated_bytes: false,
            truncated_lines: false,
            log_present: true,
        }),
        requests: Mutex::new(Vec::new()),
    });
    enable_managed_console(&mut state, transport);
    let admin_token = seed_jwt_with_role(&state, "u-admin", "admin", "admin").await;
    let owner_token = seed_jwt(&state).await;

    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&state.pool)
        .await
        .expect("disable foreign keys for dangling node fixture");
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abcdef', 'missing-node', 'VM on missing node', 'u-ops')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm with dangling node");
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&state.pool)
        .await
        .expect("re-enable foreign keys");
    let node_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM nodes WHERE node_id = 'missing-node'")
            .fetch_one(&state.pool)
            .await
            .expect("count missing node rows");
    assert_eq!(node_count, 0, "fixture node row must be absent");

    for token in [&admin_token, &owner_token] {
        let (status, body) = post_with_token(
            state.clone(),
            "/v1/vms/console",
            serde_json::json!({ "vm_id": "abcdef" }),
            Some(token),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "body: {body}");
        assert!(
            !body.to_string().contains("STALE_LOCAL_BOOT_LOG"),
            "missing owning node must never fall back to a stale local log: {body}"
        );
    }
}

#[tokio::test]
async fn missing_or_deleted_vm_console_log_is_not_found() {
    let mut state = build_state().await;
    let transport = Arc::new(FakeConsoleTransport {
        boot_log: FakeBootLog::Ok(BootLogResponse {
            vm_id: "abcdef".into(),
            content: "MUST_NOT_BE_CALLED".into(),
            lines: 1,
            truncated_bytes: false,
            truncated_lines: false,
            log_present: true,
        }),
        requests: Mutex::new(Vec::new()),
    });
    enable_managed_console(&mut state, transport);
    let admin_token = seed_jwt_with_role(&state, "u-admin", "admin", "admin").await;
    let (status, body) = post_with_token(
        state.clone(),
        "/v1/vms/console",
        serde_json::json!({ "vm_id": "abcdef" }),
        Some(&admin_token),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "body: {body}");

    let token = seed_jwt(&state).await;
    seed_node(&state, "remote", Some("healthy")).await;
    advertise_console_rpc(&state, "remote").await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abcdef', 'remote', 'Deleted VM', 'u-ops')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status) \
         VALUES ('op-delete-abcdef', 'idem-delete-abcdef', 'vm', 'abcdef', 'DeleteVm', 'Succeeded')",
    )
    .execute(&state.pool)
    .await
    .expect("seed delete tombstone");

    let (status, body) = post_with_token(
        state,
        "/v1/vms/console",
        serde_json::json!({ "vm_id": "abcdef" }),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "body: {body}");
}

#[tokio::test]
async fn addressless_live_node_console_log_never_reads_local_file() {
    let mut state = build_state().await;
    let runtime_dir = tempfile::tempdir().expect("temp runtime dir");
    let log_dir = runtime_dir.path().join("vms").join("abcdef");
    std::fs::create_dir_all(&log_dir).expect("log dir");
    std::fs::write(log_dir.join("console.log"), "STALE_LOCAL_BOOT_LOG\n").expect("local log");
    state.agent_runtime_dir = runtime_dir.path().to_path_buf();
    let transport = Arc::new(FakeConsoleTransport {
        boot_log: FakeBootLog::Ok(BootLogResponse {
            vm_id: "abcdef".into(),
            content: "MUST_NOT_BE_CALLED".into(),
            lines: 1,
            truncated_bytes: false,
            truncated_lines: false,
            log_present: true,
        }),
        requests: Mutex::new(Vec::new()),
    });
    enable_managed_console(&mut state, transport);
    let token = seed_jwt(&state).await;
    seed_node(&state, "addressless", Some("healthy")).await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abcdef', 'addressless', 'Local VM', 'u-ops')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");

    // The live node does not advertise console.rpc-v1: fail closed with a
    // typed route error instead of reading the CP-local runtime directory.
    let (status, body) = post_with_token(
        state,
        "/v1/vms/console",
        serde_json::json!({ "vm_id": "abcdef" }),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body: {body}");
    assert_eq!(body["code"], "CONSOLE_ROUTE_UNAVAILABLE");
    assert!(!body.to_string().contains("STALE_LOCAL_BOOT_LOG"));
}

#[tokio::test]
async fn non_owner_console_log_is_forbidden_before_not_found() {
    let state = build_state().await;
    seed_node(&state, "remote", Some("healthy")).await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abcdef', 'remote', 'Owned VM', 'u-ops')",
    )
    .execute(&state.pool)
    .await
    .expect("seed owned vm");
    let other_token = seed_jwt_with_role(&state, "u-other", "other", "operator").await;

    let (status, body) = post_with_token(
        state.clone(),
        "/v1/vms/console",
        serde_json::json!({ "vm_id": "abcdef" }),
        Some(&other_token),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body: {body}");

    let (status, body) = post_with_token(
        state,
        "/v1/vms/console",
        serde_json::json!({ "vm_id": "deadbeef" }),
        Some(&other_token),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body: {body}");
}

#[tokio::test]
async fn console_log_gate_off_is_typed_unavailable_without_local_fallback() {
    let mut state = build_state().await;
    let runtime_dir = tempfile::tempdir().expect("temp runtime dir");
    let log_dir = runtime_dir.path().join("vms").join("abcdef");
    std::fs::create_dir_all(&log_dir).expect("stale log dir");
    std::fs::write(log_dir.join("console.log"), "STALE_LOCAL_BOOT_LOG\n").expect("stale log");
    state.agent_runtime_dir = runtime_dir.path().to_path_buf();
    let token = seed_jwt(&state).await;
    seed_node(&state, "remote", Some("healthy")).await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abcdef', 'remote', 'Remote VM', 'u-ops')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");

    let (status, body) = post_with_token(
        state,
        "/v1/vms/console",
        serde_json::json!({ "vm_id": "abcdef" }),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body: {body}");
    assert_eq!(body["code"], "CONSOLE_ROUTE_UNAVAILABLE");
    assert!(!body.to_string().contains("STALE_LOCAL_BOOT_LOG"));
}

#[tokio::test]
async fn managed_console_url_defaults_to_bff_and_direct_is_explicit_legacy() {
    let mut state = build_state().await;
    let token = seed_jwt(&state).await;
    let transport = Arc::new(FakeConsoleTransport {
        boot_log: FakeBootLog::Err(503, "CONSOLE_ROUTE_UNAVAILABLE".into(), "unused".into()),
        requests: Mutex::new(Vec::new()),
    });
    enable_managed_console(&mut state, transport);
    seed_node(&state, "remote", Some("healthy")).await;
    advertise_console_rpc(&state, "remote").await;
    sqlx::query(
        "UPDATE nodes SET agent_ws_address = 'wss://node.example:9444' \
         WHERE node_id = 'remote'",
    )
    .execute(&state.pool)
    .await
    .expect("set legacy address");
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abcdef', 'remote', 'Remote VM', 'u-ops')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");

    let (status, body) =
        get_with_token(state.clone(), "/v1/vms/abcdef/console-url", Some(&token)).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["url"], "/ws/vms/remote/abcdef/console");

    // Direct legacy URLs require the explicit default-off operator opt-in.
    let (status, body) = get_with_token(
        state.clone(),
        "/v1/vms/abcdef/console-url?proxied=false",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body: {body}");
    assert_eq!(body["code"], "CONSOLE_ROUTE_UNAVAILABLE");

    state.console_legacy_direct_enabled = true;
    let (status, body) = get_with_token(
        state,
        "/v1/vms/abcdef/console-url?proxied=false",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["url"], "wss://node.example:9444/vms/abcdef/console");
}

#[tokio::test]
async fn invalid_legacy_agent_ws_address_is_typed_refusal_not_fallback() {
    let mut state = build_state().await;
    let token = seed_jwt(&state).await;
    let transport = Arc::new(FakeConsoleTransport {
        boot_log: FakeBootLog::Err(503, "CONSOLE_ROUTE_UNAVAILABLE".into(), "unused".into()),
        requests: Mutex::new(Vec::new()),
    });
    enable_managed_console(&mut state, transport);
    state.console_legacy_direct_enabled = true;
    seed_node(&state, "remote", Some("healthy")).await;
    // No console.rpc-v1 capability: the managed gate is closed, so legacy
    // direct mode is the only candidate and must refuse an invalid address.
    sqlx::query(
        "UPDATE nodes SET agent_ws_address = 'not a valid host:port' \
         WHERE node_id = 'remote'",
    )
    .execute(&state.pool)
    .await
    .expect("set invalid legacy address");
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abcdef', 'remote', 'Remote VM', 'u-ops')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");

    // An explicit legacy request and the default URL path both refuse an
    // invalid configured address typed; neither silently falls back.
    for path in [
        "/v1/vms/abcdef/console-url?proxied=false",
        "/v1/vms/abcdef/console-url",
    ] {
        let (status, body) = get_with_token(state.clone(), path, Some(&token)).await;
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{path} body: {body}"
        );
        assert_eq!(body["code"], "CONSOLE_ROUTE_UNAVAILABLE");
        assert!(
            body["message"]
                .as_str()
                .is_some_and(|message| message.contains("invalid legacy agent_ws_address")),
            "{path}: invalid legacy address must be a typed refusal: {body}"
        );
    }
}

#[tokio::test]
async fn managed_console_url_requires_node_capability_gate() {
    let mut state = build_state().await;
    let token = seed_jwt(&state).await;
    let transport = Arc::new(FakeConsoleTransport {
        boot_log: FakeBootLog::Err(503, "CONSOLE_ROUTE_UNAVAILABLE".into(), "unused".into()),
        requests: Mutex::new(Vec::new()),
    });
    enable_managed_console(&mut state, transport);
    seed_node(&state, "remote", Some("healthy")).await;
    sqlx::query(
        "UPDATE nodes SET agent_ws_address = 'wss://node.example:9444' \
         WHERE node_id = 'remote'",
    )
    .execute(&state.pool)
    .await
    .expect("set legacy address");
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abcdef', 'remote', 'Remote VM', 'u-ops')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");

    // Without the advertised capability (old agent) the default path fails
    // closed with a typed route error and never selects the direct :8444 URL.
    let (status, body) =
        get_with_token(state.clone(), "/v1/vms/abcdef/console-url", Some(&token)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body: {body}");
    assert_eq!(body["code"], "CONSOLE_ROUTE_UNAVAILABLE");

    // An explicit operator opt-in enables legacy direct mode; ?proxied=false
    // selects the configured direct URL even though the managed gate is off.
    state.console_legacy_direct_enabled = true;
    let (status, body) = get_with_token(
        state.clone(),
        "/v1/vms/abcdef/console-url?proxied=false",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["url"], "wss://node.example:9444/vms/abcdef/console");
}

#[tokio::test]
async fn scheme_prefixed_agent_ws_address_console_url_is_normalized() {
    let mut state = build_state().await;
    state.console_legacy_direct_enabled = true;
    let token = seed_jwt(&state).await;
    seed_node(&state, "remote", Some("healthy")).await;
    sqlx::query(
        "UPDATE nodes SET agent_ws_address = 'wss://node.example:9444/path/' \
         WHERE node_id = 'remote'",
    )
    .execute(&state.pool)
    .await
    .expect("set scheme-prefixed agent ws address");
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abcdef', 'remote', 'Remote VM', 'u-ops')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");

    let (status, body) = get_with_token(
        state,
        "/v1/vms/abcdef/console-url?proxied=false",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["url"], "wss://node.example:9444/vms/abcdef/console");
    let token = body["token"].as_str().expect("console token present");
    let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::HS256);
    validation.set_audience(&[chv_common::CONSOLE_AUDIENCE]);
    validation.set_required_spec_claims(&["exp", "aud", "sub"]);
    let decoded = jsonwebtoken::decode::<serde_json::Value>(
        token,
        &jsonwebtoken::DecodingKey::from_secret(b"test-secret").expect("test secret is non-empty"),
        &validation,
    )
    .expect("console-url token remains an interactive chv:console ticket");
    assert_eq!(decoded.claims["sub"], "abcdef");
    assert_eq!(decoded.claims["aud"], chv_common::CONSOLE_AUDIENCE);
}

// ---------------------------------------------------------------------------
// #1348: managed same-origin console WebSocket bridge.
// ---------------------------------------------------------------------------

use chv_webui_bff::console::{ConsoleClientFrame, ConsoleServerFrame, ConsoleSink, ConsoleSource};

struct BridgeTransport {
    requests: Mutex<Vec<ConsoleAttachRequest>>,
    input_tx: Mutex<Option<tokio::sync::mpsc::Sender<ConsoleClientFrame>>>,
    source_rx: Mutex<Option<tokio::sync::mpsc::Receiver<Result<ConsoleServerFrame, BffError>>>>,
}

struct BridgeSink {
    tx: tokio::sync::mpsc::Sender<ConsoleClientFrame>,
}

#[async_trait]
impl ConsoleSink for BridgeSink {
    async fn send(&mut self, frame: ConsoleClientFrame) -> Result<(), BffError> {
        self.tx.send(frame).await.map_err(|_| BffError::ClusterApi {
            status: 503,
            code: "CONSOLE_ROUTE_UNAVAILABLE".into(),
            message: "test bridge sink closed".into(),
        })
    }
}

struct BridgeSource {
    rx: tokio::sync::mpsc::Receiver<Result<ConsoleServerFrame, BffError>>,
}

#[async_trait]
impl ConsoleSource for BridgeSource {
    async fn next(&mut self) -> Result<Option<ConsoleServerFrame>, BffError> {
        match self.rx.recv().await {
            Some(item) => item.map(Some),
            None => Ok(None),
        }
    }
}

impl BridgeTransport {
    fn new() -> (
        Arc<Self>,
        tokio::sync::mpsc::Receiver<ConsoleClientFrame>,
        tokio::sync::mpsc::Sender<Result<ConsoleServerFrame, BffError>>,
    ) {
        let (input_tx, input_rx) = tokio::sync::mpsc::channel(16);
        let (source_tx, source_rx) = tokio::sync::mpsc::channel(16);
        let transport = Arc::new(Self {
            requests: Mutex::new(Vec::new()),
            input_tx: Mutex::new(Some(input_tx)),
            source_rx: Mutex::new(Some(source_rx)),
        });
        (transport, input_rx, source_tx)
    }
}

#[async_trait]
impl ConsoleTransport for BridgeTransport {
    async fn attach_console(
        &self,
        request: ConsoleAttachRequest,
    ) -> Result<ConsoleSession, BffError> {
        self.requests.lock().unwrap().push(request);
        let input_tx =
            self.input_tx
                .lock()
                .unwrap()
                .clone()
                .ok_or_else(|| BffError::ClusterApi {
                    status: 503,
                    code: "CONSOLE_ROUTE_UNAVAILABLE".into(),
                    message: "test bridge was already consumed".into(),
                })?;
        let source_rx =
            self.source_rx
                .lock()
                .unwrap()
                .take()
                .ok_or_else(|| BffError::ClusterApi {
                    status: 503,
                    code: "CONSOLE_ROUTE_UNAVAILABLE".into(),
                    message: "test bridge source was already consumed".into(),
                })?;
        Ok(ConsoleSession {
            sink: Box::new(BridgeSink { tx: input_tx }),
            source: Box::new(BridgeSource { rx: source_rx }),
        })
    }

    async fn read_boot_log(&self, _request: BootLogRequest) -> Result<BootLogResponse, BffError> {
        Err(BffError::ClusterApi {
            status: 503,
            code: "CONSOLE_ROUTE_UNAVAILABLE".into(),
            message: "test bridge has no boot-log".into(),
        })
    }
}

async fn ws_preflight(
    state: AppState,
    path: &str,
    protocols: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::HeaderValue;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test BFF");
    let addr = listener.local_addr().expect("addr");
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let mut request = format!("ws://{addr}{path}")
        .into_client_request()
        .expect("client request");
    if let Some(protocols) = protocols {
        request.headers_mut().insert(
            "sec-websocket-protocol",
            HeaderValue::from_str(protocols).expect("header value"),
        );
    }
    let result = tokio_tungstenite::connect_async(request).await;
    server.abort();
    match result {
        Ok((mut ws, _)) => {
            let _ = ws.close(None).await;
            (StatusCode::SWITCHING_PROTOCOLS, serde_json::Value::Null)
        }
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            let status = response.status();
            let body = response.body().clone().unwrap_or_default();
            let json = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
            (status, json)
        }
        Err(error) => panic!("unexpected websocket connect error: {error}"),
    }
}

async fn seed_console_fixture(
    state: &AppState,
    node_id: &str,
    vm_id: &str,
    user_id: &str,
    username: &str,
    owner_id: &str,
) {
    sqlx::query(
        "INSERT INTO users (user_id, username, password_hash, role, must_change_password) \
         VALUES (?, ?, 'x', 'operator', 0)",
    )
    .bind(user_id)
    .bind(username)
    .execute(&state.pool)
    .await
    .expect("seed console user");
    seed_node(state, node_id, Some("healthy")).await;
    advertise_console_rpc(state, node_id).await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES (?, ?, 'Console VM', ?)",
    )
    .bind(vm_id)
    .bind(node_id)
    .bind(owner_id)
    .execute(&state.pool)
    .await
    .expect("seed console vm");
}

fn mint_console_ticket(vm_id: &str, username: &str, node_id: &str) -> String {
    hardened_signer()
        .mint(vm_id, username, node_id, chv_common::CONSOLE_AUDIENCE)
        .expect("mint console ticket")
}

#[tokio::test]
async fn console_ws_preflight_rejects_missing_wrong_audience_and_legacy_tickets() {
    let mut state = build_state().await;
    let (transport, _input_rx, _source_tx) = BridgeTransport::new();
    enable_managed_console(&mut state, transport.clone());
    seed_console_fixture(&state, "node-ws-01", "a00001", "u-ws1", "wsuser1", "u-ws1").await;

    let (status, body) =
        ws_preflight(state.clone(), "/ws/vms/node-ws-01/a00001/console", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body}");
    assert_eq!(body["code"], "CONSOLE_TICKET_INVALID");

    // Wrong audience: a boot-log ticket cannot open the interactive socket.
    let log_ticket = hardened_signer()
        .mint(
            "a00001",
            "wsuser1",
            "node-ws-01",
            chv_common::CONSOLE_LOG_AUDIENCE,
        )
        .expect("mint log ticket");
    let (status, body) = ws_preflight(
        state.clone(),
        "/ws/vms/node-ws-01/a00001/console",
        Some(&log_ticket),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body}");
    assert_eq!(body["code"], "CONSOLE_TICKET_INVALID");

    // Legacy HS256 tickets are refused once the hardened signer is active.
    let legacy = chv_common::ConsoleTicketSigner::legacy_hs256("test-secret")
        .expect("legacy signer")
        .mint(
            "a00001",
            "wsuser1",
            "node-ws-01",
            chv_common::CONSOLE_AUDIENCE,
        )
        .expect("legacy ticket");
    let (status, body) = ws_preflight(
        state.clone(),
        "/ws/vms/node-ws-01/a00001/console",
        Some(&legacy),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body}");
    assert_eq!(body["code"], "CONSOLE_TICKET_INVALID");

    assert!(transport.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn console_ws_rejects_path_binding_mismatch_and_non_owner_before_attach() {
    let mut state = build_state().await;
    let (transport, _input_rx, _source_tx) = BridgeTransport::new();
    enable_managed_console(&mut state, transport.clone());
    seed_console_fixture(&state, "node-ws-02", "a00002", "u-ws2", "wsuser2", "u-ws2").await;
    // A second node exists and advertises the RPC, but the VM lives on node-ws-02.
    seed_node(&state, "node-ws-02b", Some("healthy")).await;
    advertise_console_rpc(&state, "node-ws-02b").await;
    sqlx::query(
        "INSERT INTO users (user_id, username, password_hash, role, must_change_password) \
         VALUES ('u-ws2other', 'wsuser2other', 'x', 'operator', 0)",
    )
    .execute(&state.pool)
    .await
    .expect("seed other user");

    // Ticket node matches the path node but not the VM's live_vms owner node.
    let wrong_node_ticket = mint_console_ticket("a00002", "wsuser2", "node-ws-02b");
    let (status, body) = ws_preflight(
        state.clone(),
        "/ws/vms/node-ws-02b/a00002/console",
        Some(&wrong_node_ticket),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body: {body}");
    assert_eq!(body["code"], "CONSOLE_ROUTE_UNAVAILABLE");
    assert!(body
        .to_string()
        .contains("not hosted on the requested node"));
    assert!(transport.requests.lock().unwrap().is_empty());

    // Ticket path node binding mismatch is an auth refusal, not a route probe.
    let wrong_path_ticket = mint_console_ticket("a00002", "wsuser2", "node-ws-02b");
    let (status, body) = ws_preflight(
        state.clone(),
        "/ws/vms/node-ws-02/a00002/console",
        Some(&wrong_path_ticket),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body}");
    assert_eq!(body["code"], "CONSOLE_TICKET_INVALID");

    // A valid node-bound ticket for a non-owner is forbidden.
    let non_owner_ticket = mint_console_ticket("a00002", "wsuser2other", "node-ws-02");
    let (status, body) = ws_preflight(
        state.clone(),
        "/ws/vms/node-ws-02/a00002/console",
        Some(&non_owner_ticket),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body: {body}");
    assert_eq!(body["code"], "FORBIDDEN");

    // A ticket for a deleted user is a ticket auth failure.
    let deleted_user_ticket = mint_console_ticket("a00002", "ghostuser", "node-ws-02");
    let (status, body) = ws_preflight(
        state,
        "/ws/vms/node-ws-02/a00002/console",
        Some(&deleted_user_ticket),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body}");
    assert_eq!(body["code"], "CONSOLE_TICKET_INVALID");
    assert!(transport.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn console_ws_refuses_gate_off_removed_node_and_missing_capability() {
    // Gate off: legacy signer or missing transport is typed unavailable.
    let mut state = build_state().await;
    let (transport, _input_rx, _source_tx) = BridgeTransport::new();
    seed_console_fixture(&state, "node-ws-03", "a00003", "u-ws3", "wsuser3", "u-ws3").await;
    let ticket = mint_console_ticket("a00003", "wsuser3", "node-ws-03");
    let (status, body) = ws_preflight(
        state.clone(),
        "/ws/vms/node-ws-03/a00003/console",
        Some(&ticket),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body: {body}");
    assert_eq!(body["code"], "CONSOLE_ROUTE_UNAVAILABLE");

    state.console_ticket_signer = Some(Arc::new(
        chv_common::ConsoleTicketSigner::legacy_hs256("test-secret").expect("legacy signer"),
    ));
    state.console_transport = Some(transport.clone());
    let (status, body) = ws_preflight(
        state.clone(),
        "/ws/vms/node-ws-03/a00003/console",
        Some(&ticket),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body: {body}");
    assert_eq!(body["code"], "CONSOLE_ROUTE_UNAVAILABLE");

    // Hardened signer + transport, but the node has not advertised capability.
    state.console_ticket_signer = Some(hardened_signer());
    sqlx::query("DELETE FROM node_feature_capabilities WHERE node_id = 'node-ws-03'")
        .execute(&state.pool)
        .await
        .expect("clear capability");
    let (status, body) = ws_preflight(
        state.clone(),
        "/ws/vms/node-ws-03/a00003/console",
        Some(&ticket),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body: {body}");
    assert_eq!(body["code"], "CONSOLE_ROUTE_UNAVAILABLE");

    // Node removed after issuance fails closed too.
    advertise_console_rpc(&state, "node-ws-03").await;
    sqlx::query("UPDATE nodes SET removed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE node_id = 'node-ws-03'")
        .execute(&state.pool)
        .await
        .expect("mark node removed");
    let (status, body) =
        ws_preflight(state, "/ws/vms/node-ws-03/a00003/console", Some(&ticket)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body: {body}");
    assert_eq!(body["code"], "CONSOLE_ROUTE_UNAVAILABLE");
    assert!(transport.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn console_ws_bridges_binary_text_resize_and_close_and_forwards_original_ticket() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::HeaderValue;
    use tokio_tungstenite::tungstenite::Message;

    let mut state = build_state().await;
    let (transport, mut input_rx, source_tx) = BridgeTransport::new();
    enable_managed_console(&mut state, transport.clone());
    seed_console_fixture(&state, "node-ws-04", "a00004", "u-ws4", "wsuser4", "u-ws4").await;
    let ticket = mint_console_ticket("a00004", "wsuser4", "node-ws-04");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test BFF");
    let addr = listener.local_addr().expect("addr");
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut request = format!("ws://{addr}/ws/vms/node-ws-04/a00004/console")
        .into_client_request()
        .expect("client request");
    request.headers_mut().insert(
        "sec-websocket-protocol",
        HeaderValue::from_str(&ticket).expect("header value"),
    );
    let (mut ws, response) = tokio_tungstenite::connect_async(request)
        .await
        .expect("upgrade to managed console");
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
    assert_eq!(
        response
            .headers()
            .get("sec-websocket-protocol")
            .and_then(|v| v.to_str().ok()),
        Some(ticket.as_str()),
        "server must echo the accepted ticket subprotocol"
    );

    // The original browser ticket is validated and forwarded unchanged.
    let attached = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(request) = transport.requests.lock().unwrap().first().cloned() {
                break request;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("attach reached transport");
    assert_eq!(attached.node_id, "node-ws-04");
    assert_eq!(attached.vm_id, "a00004");
    assert_eq!(attached.ticket, ticket);
    assert_eq!((attached.cols, attached.rows), (0, 0));

    // Binary browser frame -> Input.
    ws.send(Message::Binary(b"ls -la\n".to_vec().into()))
        .await
        .expect("send binary input");
    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), input_rx.recv())
        .await
        .expect("input forwarded")
        .expect("input channel");
    assert_eq!(frame, ConsoleClientFrame::Input(b"ls -la\n".to_vec()));

    // JSON resize text frame -> Resize, not guest input.
    ws.send(Message::Text(
        r#"{"type":"resize","cols":120,"rows":40}"#.to_string().into(),
    ))
    .await
    .expect("send resize");
    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), input_rx.recv())
        .await
        .expect("resize forwarded")
        .expect("resize channel");
    assert_eq!(
        frame,
        ConsoleClientFrame::Resize {
            cols: 120,
            rows: 40
        }
    );

    // Non-resize text frame is forwarded literally as console input.
    ws.send(Message::Text("echo hi\n".to_string().into()))
        .await
        .expect("send text input");
    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), input_rx.recv())
        .await
        .expect("text forwarded")
        .expect("text channel");
    assert_eq!(frame, ConsoleClientFrame::Input(b"echo hi\n".to_vec()));

    // Agent output -> browser binary frame.
    source_tx
        .send(Ok(ConsoleServerFrame::Output(b"guest output\n".to_vec())))
        .await
        .expect("send output");
    let message = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
        .await
        .expect("browser receives output")
        .expect("ws frame")
        .expect("valid ws message");
    match message {
        Message::Binary(bytes) => assert_eq!(bytes.as_ref(), b"guest output\n"),
        other => panic!("expected binary output, got {other:?}"),
    }

    // Agent close frame terminates the browser socket with a close frame.
    source_tx
        .send(Ok(ConsoleServerFrame::Closed {
            code: "VM_STOPPED".into(),
            message: "VM stopped or console closed".into(),
        }))
        .await
        .expect("send close");
    let mut saw_close = false;
    for _ in 0..5 {
        match tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
            .await
            .expect("close frame arrives")
        {
            Some(Ok(Message::Close(_))) | None => {
                saw_close = true;
                break;
            }
            Some(Ok(_)) => continue,
            Some(Err(_)) => break,
        }
    }
    assert!(saw_close, "bridge must close the browser socket");
    drop(ws);
    server.abort();

    let attach_rows = audit_rows_for_vm_action(&state, "console.attach", "a00004").await;
    assert_eq!(attach_rows.len(), 1, "one attach row");
    let attach_row = &attach_rows[0];
    assert_eq!(attach_row.method, "GET");
    assert_eq!(attach_row.path, "/ws/vms/:node_id/:vm_id/console");
    assert_eq!(attach_row.outcome, "success");
    assert_eq!(attach_row.status_code, 101);
    let attach_meta: serde_json::Value =
        serde_json::from_str(&attach_row.metadata).expect("attach metadata");
    assert_eq!(attach_meta["transport"], "bff-websocket");
    assert_eq!(attach_meta["result"], "success");
    assert_eq!(attach_meta["node_id"], "node-ws-04");
    assert!(attach_meta["ticket_jti"]
        .as_str()
        .is_some_and(|jti| !jti.is_empty()));
    assert!(!attach_row.metadata.contains(&ticket));
    assert!(!attach_row.metadata.contains("guest output"));
    assert!(!attach_row.metadata.contains("ls -la"));

    let mut close_rows = Vec::new();
    for _ in 0..50 {
        close_rows = audit_rows_for_vm_action(&state, "console.close", "a00004").await;
        if !close_rows.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(close_rows.len(), 1, "one close row");
    let close_row = &close_rows[0];
    assert_eq!(close_row.outcome, "success");
    assert_eq!(close_row.status_code, 101);
    let close_meta: serde_json::Value =
        serde_json::from_str(&close_row.metadata).expect("close metadata");
    assert_eq!(close_meta["transport"], "bff-websocket");
    assert_eq!(close_meta["node_id"], "node-ws-04");
    assert_eq!(close_meta["result"], "vm_stopped");
    assert!(!close_row.metadata.contains(&ticket));
    assert!(!close_row.metadata.contains("guest output"));
    assert!(!close_row.metadata.contains("ls -la"));
}

async fn wait_console_close_row(
    state: &AppState,
    vm_id: &str,
) -> chv_controlplane_store::AuditLogRow {
    for _ in 0..100 {
        let rows = audit_rows_for_vm_action(state, "console.close", vm_id).await;
        if !rows.is_empty() {
            assert_eq!(rows.len(), 1, "exactly one close row for {vm_id}");
            return rows.into_iter().next().expect("close row");
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for console.close audit row for {vm_id}");
}

async fn open_console_ws(
    addr: std::net::SocketAddr,
    node_id: &str,
    vm_id: &str,
    ticket: &str,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::HeaderValue;

    let mut request = format!("ws://{addr}/ws/vms/{node_id}/{vm_id}/console")
        .into_client_request()
        .expect("client request");
    request.headers_mut().insert(
        "sec-websocket-protocol",
        HeaderValue::from_str(ticket).expect("header value"),
    );
    let (ws, response) = tokio_tungstenite::connect_async(request)
        .await
        .expect("upgrade to managed console");
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
    ws
}

#[tokio::test]
async fn console_ws_browser_close_records_browser_closed_audit_row() {
    let mut state = build_state().await;
    let (transport, _input_rx, _source_tx) = BridgeTransport::new();
    enable_managed_console(&mut state, transport.clone());
    seed_console_fixture(&state, "node-ws-06", "a00006", "u-ws6", "wsuser6", "u-ws6").await;
    let ticket = mint_console_ticket("a00006", "wsuser6", "node-ws-06");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test BFF");
    let addr = listener.local_addr().expect("addr");
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut ws = open_console_ws(addr, "node-ws-06", "a00006", &ticket).await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while transport.requests.lock().unwrap().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("attach reached transport");

    ws.close(None).await.expect("browser close handshake");
    let close_row = wait_console_close_row(&state, "a00006").await;
    assert_eq!(close_row.outcome, "success");
    let close_meta: serde_json::Value =
        serde_json::from_str(&close_row.metadata).expect("close metadata");
    assert_eq!(close_meta["result"], "browser_closed");
    server.abort();
}

#[tokio::test]
async fn console_ws_browser_disconnect_records_browser_disconnected_audit_row() {
    let mut state = build_state().await;
    let (transport, _input_rx, _source_tx) = BridgeTransport::new();
    enable_managed_console(&mut state, transport.clone());
    seed_console_fixture(&state, "node-ws-09", "a00009", "u-ws9", "wsuser9", "u-ws9").await;
    let ticket = mint_console_ticket("a00009", "wsuser9", "node-ws-09");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test BFF");
    let addr = listener.local_addr().expect("addr");
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let ws = open_console_ws(addr, "node-ws-09", "a00009", &ticket).await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while transport.requests.lock().unwrap().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("attach reached transport");

    // Drop TCP without a WebSocket close handshake.
    drop(ws);
    let close_row = wait_console_close_row(&state, "a00009").await;
    let close_meta: serde_json::Value =
        serde_json::from_str(&close_row.metadata).expect("close metadata");
    assert_eq!(close_meta["result"], "browser_disconnected");
    server.abort();
}

#[tokio::test]
async fn console_ws_oversized_browser_frame_records_frame_limit_audit_row() {
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::Message;

    let mut state = build_state().await;
    let (transport, _input_rx, _source_tx) = BridgeTransport::new();
    enable_managed_console(&mut state, transport.clone());
    seed_console_fixture(&state, "node-ws-07", "a00007", "u-ws7", "wsuser7", "u-ws7").await;
    let ticket = mint_console_ticket("a00007", "wsuser7", "node-ws-07");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test BFF");
    let addr = listener.local_addr().expect("addr");
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut ws = open_console_ws(addr, "node-ws-07", "a00007", &ticket).await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while transport.requests.lock().unwrap().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("attach reached transport");

    let _ = ws
        .send(Message::Binary(vec![b'x'; 64 * 1024 + 1].into()))
        .await;
    let close_row = wait_console_close_row(&state, "a00007").await;
    let close_meta: serde_json::Value =
        serde_json::from_str(&close_row.metadata).expect("close metadata");
    assert_eq!(close_meta["result"], "frame_limit");
    server.abort();
}

#[tokio::test]
async fn console_ws_agent_frame_too_large_maps_to_frame_limit_audit_row() {
    use futures_util::StreamExt;

    let mut state = build_state().await;
    let (transport, _input_rx, source_tx) = BridgeTransport::new();
    enable_managed_console(&mut state, transport.clone());
    seed_console_fixture(&state, "node-ws-08", "a00008", "u-ws8", "wsuser8", "u-ws8").await;
    let ticket = mint_console_ticket("a00008", "wsuser8", "node-ws-08");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test BFF");
    let addr = listener.local_addr().expect("addr");
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut ws = open_console_ws(addr, "node-ws-08", "a00008", &ticket).await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while transport.requests.lock().unwrap().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("attach reached transport");

    source_tx
        .send(Ok(ConsoleServerFrame::Closed {
            code: "FRAME_TOO_LARGE".into(),
            message: "console frame exceeds 64 KiB limit".into(),
        }))
        .await
        .expect("send agent frame-too-large close");
    let close_row = wait_console_close_row(&state, "a00008").await;
    let close_meta: serde_json::Value =
        serde_json::from_str(&close_row.metadata).expect("close metadata");
    assert_eq!(close_meta["result"], "frame_limit");

    // Drain the browser close frame so the server task can finish cleanly.
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next()).await;
    server.abort();
}

#[tokio::test]
async fn console_ws_managed_invalid_resize_records_agent_stream_error_audit_row() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let mut state = build_state().await;
    let (transport, mut input_rx, source_tx) = BridgeTransport::new();
    enable_managed_console(&mut state, transport.clone());
    seed_console_fixture(
        &state,
        "node-ws-10",
        "a00010",
        "u-ws10",
        "wsuser10",
        "u-ws10",
    )
    .await;
    let ticket = mint_console_ticket("a00010", "wsuser10", "node-ws-10");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test BFF");
    let addr = listener.local_addr().expect("addr");
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut ws = open_console_ws(addr, "node-ws-10", "a00010", &ticket).await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while transport.requests.lock().unwrap().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("attach reached transport");

    // The bridge forwards the resize to the agent stream; the agent's gRPC
    // boundary rejects zero dimensions with a typed CONSOLE_INVALID_ARGUMENT
    // status, which surfaces to the BFF source as a stream error.
    ws.send(Message::Text(
        r#"{"type":"resize","cols":0,"rows":40}"#.to_string().into(),
    ))
    .await
    .expect("send invalid resize");
    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), input_rx.recv())
        .await
        .expect("invalid resize forwarded")
        .expect("resize channel");
    assert_eq!(frame, ConsoleClientFrame::Resize { cols: 0, rows: 40 });
    source_tx
        .send(Err(BffError::ClusterApi {
            status: 400,
            code: "CONSOLE_INVALID_ARGUMENT".into(),
            message: "CONSOLE_INVALID_ARGUMENT: resize dimensions must be 1..=1000 on both axes"
                .into(),
        }))
        .await
        .expect("send typed agent stream error");

    let close_row = wait_console_close_row(&state, "a00010").await;
    assert_eq!(close_row.outcome, "failed");
    let close_meta: serde_json::Value =
        serde_json::from_str(&close_row.metadata).expect("close metadata");
    assert_eq!(close_meta["result"], "agent_stream_error");

    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next()).await;
    server.abort();
}

#[tokio::test]
async fn console_ws_per_vm_cap_refuses_second_session_before_consuming_ticket() {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::HeaderValue;

    let mut state = build_state().await;
    let (transport, _input_rx, source_tx) = BridgeTransport::new();
    enable_managed_console(&mut state, transport.clone());
    seed_console_fixture(&state, "node-ws-05", "a00005", "u-ws5", "wsuser5", "u-ws5").await;
    let ticket = mint_console_ticket("a00005", "wsuser5", "node-ws-05");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test BFF");
    let addr = listener.local_addr().expect("addr");
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut request = format!("ws://{addr}/ws/vms/node-ws-05/a00005/console")
        .into_client_request()
        .expect("client request");
    request.headers_mut().insert(
        "sec-websocket-protocol",
        HeaderValue::from_str(&ticket).expect("header value"),
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("first session upgraded");
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while transport.requests.lock().unwrap().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("first attach reached transport");

    let second_ticket = mint_console_ticket("a00005", "wsuser5", "node-ws-05");
    let (status, body) = ws_preflight(
        state,
        "/ws/vms/node-ws-05/a00005/console",
        Some(&second_ticket),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body: {body}");
    assert_eq!(body["code"], "CONSOLE_CAPACITY_EXCEEDED");
    assert_eq!(
        transport.requests.lock().unwrap().len(),
        1,
        "capacity refusal must happen before attaching a second stream"
    );

    // Close the active session so the lease is released.
    let _ = source_tx
        .send(Ok(ConsoleServerFrame::Closed {
            code: "CLIENT_CLOSED".into(),
            message: "test done".into(),
        }))
        .await;
    let _ = ws.close(None).await;
    server.abort();
}

#![allow(
    clippy::expect_used,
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

/// Read one HTTP/1.1 request head, looping until the terminating blank line.
/// Bounded to 64 KiB and 5 seconds so a malformed or stalled fake-agent peer
/// cannot hang the test or bypass the size bound with a terminator in the
/// same chunk.
async fn read_request_head(stream: &mut tokio::net::TcpStream) -> String {
    use tokio::io::AsyncReadExt;

    const MAX_HEAD_BYTES: usize = 64 * 1024;
    const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

    let read = async {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            let n = stream
                .read(&mut chunk)
                .await
                .expect("read fake agent request");
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            assert!(
                buf.len() <= MAX_HEAD_BYTES,
                "fake agent request head exceeded {MAX_HEAD_BYTES} byte bound"
            );
            if buf.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        buf
    };

    let buf = tokio::time::timeout(READ_TIMEOUT, read)
        .await
        .expect("timed out reading fake agent request head after 5s");
    String::from_utf8_lossy(&buf).into_owned()
}

/// Serve one raw HTTP response from a one-shot local TCP listener and return
/// the address plus a receiver for the captured request head.
async fn spawn_fake_agent_raw(
    response: Vec<u8>,
) -> (String, tokio::sync::oneshot::Receiver<String>) {
    use tokio::io::AsyncWriteExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake agent console listener");
    let addr = listener.local_addr().expect("fake agent addr");
    let (request_tx, request_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept log request");
        let head = read_request_head(&mut stream).await;
        let _ = stream.write_all(&response).await;
        let _ = request_tx.send(head);
    });
    (addr.to_string(), request_rx)
}

fn json_http_response(status_line: &str, body: &[u8]) -> Vec<u8> {
    let mut response = format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    response.extend_from_slice(body);
    response
}

async fn seed_remote_vm_with_agent(state: &AppState, node_id: &str, vm_id: &str, address: &str) {
    seed_node(state, node_id, Some("healthy")).await;
    sqlx::query("UPDATE nodes SET agent_ws_address = ? WHERE node_id = ?")
        .bind(address)
        .bind(node_id)
        .execute(&state.pool)
        .await
        .expect("set agent ws address");
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) VALUES (?, ?, ?, 'u-ops')",
    )
    .bind(vm_id)
    .bind(node_id)
    .bind(format!("VM {vm_id}"))
    .execute(&state.pool)
    .await
    .expect("seed vm");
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
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state, "remote", Some("healthy")).await;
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
async fn remote_console_log_is_fetched_from_owning_agent() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    let response_body = br#"{"vm_id":"abcdef","content":"remote boot\n","lines":1}"#;
    let (addr, request_rx) =
        spawn_fake_agent_raw(json_http_response("200 OK", response_body)).await;
    seed_remote_vm_with_agent(&state, "remote", "abcdef", &addr).await;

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

    let request = request_rx.await.expect("captured request head");
    assert!(
        request.starts_with("GET /vms/abcdef/console-log HTTP/1.1"),
        "request: {request}"
    );
    let authorization = request
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("authorization")
                .then(|| value.trim())
        })
        .expect("authorization header present");
    let bearer = authorization
        .strip_prefix("Bearer ")
        .unwrap_or_else(|| panic!("expected Bearer auth, got {authorization:?}"));
    let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::HS256);
    validation.set_audience(&[chv_common::CONSOLE_LOG_AUDIENCE]);
    validation.set_required_spec_claims(&["exp", "aud", "sub"]);
    let decoded = jsonwebtoken::decode::<serde_json::Value>(
        bearer,
        &jsonwebtoken::DecodingKey::from_secret(b"test-secret").expect("test secret is non-empty"),
        &validation,
    )
    .expect("BFF must send a valid HS256 boot-log JWT signed with the console secret");
    assert_eq!(decoded.header.alg, jsonwebtoken::Algorithm::HS256);
    assert_eq!(decoded.claims["sub"], "abcdef");
    assert_eq!(decoded.claims["aud"], chv_common::CONSOLE_LOG_AUDIENCE);
    assert!(
        decoded.claims["jti"]
            .as_str()
            .is_some_and(|jti| !jti.is_empty()),
        "boot-log ticket must carry a non-empty unique jti: {:?}",
        decoded.claims
    );
}

#[tokio::test]
async fn remote_console_log_sequential_requests_mint_unique_tokens() {
    use tokio::io::AsyncWriteExt;

    let state = build_state().await;
    let token = seed_jwt(&state).await;
    let response_body = br#"{"vm_id":"abcdef","content":"remote boot\n","lines":1}"#;
    let response = json_http_response("200 OK", response_body);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake agent console listener");
    let addr = listener.local_addr().expect("fake agent addr");
    let (request_tx, mut request_rx) = tokio::sync::mpsc::unbounded_channel();
    let agent_task = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().await.expect("accept log request");
            let head = read_request_head(&mut stream).await;
            let _ = stream.write_all(&response).await;
            let _ = request_tx.send(head);
        }
    });
    seed_remote_vm_with_agent(&state, "remote", "abcdef", &addr.to_string()).await;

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

    let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::HS256);
    validation.set_audience(&[chv_common::CONSOLE_LOG_AUDIENCE]);
    validation.set_required_spec_claims(&["exp", "aud", "sub"]);
    let key =
        jsonwebtoken::DecodingKey::from_secret(b"test-secret").expect("test secret is non-empty");
    let mut tokens = Vec::new();
    let mut jtis = Vec::new();
    for _ in 0..2 {
        let request = request_rx.recv().await.expect("captured request head");
        let authorization = request
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("authorization")
                    .then(|| value.trim())
            })
            .expect("authorization header present");
        let bearer = authorization
            .strip_prefix("Bearer ")
            .unwrap_or_else(|| panic!("expected Bearer auth, got {authorization:?}"));
        let segments: Vec<&str> = bearer.split('.').collect();
        assert_eq!(
            segments.len(),
            3,
            "expected a three-segment JWT: {bearer:?}"
        );
        assert!(
            segments.iter().all(|segment| !segment.is_empty()),
            "JWT segments must be non-empty: {bearer:?}"
        );
        let decoded = jsonwebtoken::decode::<serde_json::Value>(bearer, &key, &validation)
            .expect("sequential remote request must carry a valid boot-log JWT");
        assert_eq!(decoded.claims["aud"], chv_common::CONSOLE_LOG_AUDIENCE);
        let jti = decoded.claims["jti"]
            .as_str()
            .expect("jti claim is a string")
            .to_string();
        assert!(!jti.is_empty());
        tokens.push(bearer.to_string());
        jtis.push(jti);
    }
    agent_task.await.expect("fake agent task");
    assert_ne!(tokens[0], tokens[1], "sequential tokens must differ");
    assert_ne!(jtis[0], jtis[1], "sequential jti values must differ");
}

#[tokio::test]
async fn unreachable_node_console_log_is_typed_unavailable() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state, "remote", Some("healthy")).await;

    // Deterministic connection failure: a live one-shot listener accepts and
    // immediately closes the connection, so there is no bind/drop TOCTOU
    // window in which the port could be reused by another test.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind one-shot close listener");
    let closed_addr = listener.local_addr().expect("listener addr");
    let accept_task = tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            drop(stream);
        }
    });
    sqlx::query("UPDATE nodes SET agent_ws_address = ? WHERE node_id = 'remote'")
        .bind(closed_addr.to_string())
        .execute(&state.pool)
        .await
        .expect("set closed agent address");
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
    accept_task.await.expect("one-shot listener task");
}

#[tokio::test]
async fn removed_node_console_log_is_typed_unavailable_and_never_local() {
    let mut state = build_state().await;
    let runtime_dir = tempfile::tempdir().expect("temp runtime dir");
    let log_dir = runtime_dir.path().join("vms").join("abcdef");
    std::fs::create_dir_all(&log_dir).expect("stale log dir");
    std::fs::write(log_dir.join("console.log"), "STALE_LOCAL_BOOT_LOG\n").expect("stale log");
    state.agent_runtime_dir = runtime_dir.path().to_path_buf();
    let token = seed_jwt(&state).await;
    seed_node(&state, "retired", Some("healthy")).await;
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
    let admin_token = seed_jwt_with_role(&state, "u-admin", "admin", "admin").await;
    let owner_token = seed_jwt(&state).await;

    // `vms.node_id` normally references `nodes` with ON DELETE SET NULL, so a
    // dangling owning node requires an explicit FK-off fixture to exercise the
    // missing-node route branch rather than the node-less local fallback.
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
    let state = build_state().await;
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
async fn addressless_live_node_console_log_uses_local_fallback() {
    let mut state = build_state().await;
    let runtime_dir = tempfile::tempdir().expect("temp runtime dir");
    let log_dir = runtime_dir.path().join("vms").join("abcdef");
    std::fs::create_dir_all(&log_dir).expect("log dir");
    std::fs::write(log_dir.join("console.log"), "local boot\n").expect("local log");
    state.agent_runtime_dir = runtime_dir.path().to_path_buf();
    let token = seed_jwt(&state).await;
    seed_node(&state, "addressless", Some("healthy")).await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abcdef', 'addressless', 'Local VM', 'u-ops')",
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
    assert_eq!(body["content"], "local boot\n");
    assert_eq!(body["lines"], 1);
}

#[tokio::test]
async fn addressless_explicit_unix_node_console_log_uses_local_fallback() {
    let mut state = build_state().await;
    let runtime_dir = tempfile::tempdir().expect("temp runtime dir");
    let log_dir = runtime_dir.path().join("vms").join("abcdef");
    std::fs::create_dir_all(&log_dir).expect("log dir");
    std::fs::write(log_dir.join("console.log"), "unix local boot\n").expect("local log");
    state.agent_runtime_dir = runtime_dir.path().to_path_buf();
    let token = seed_jwt(&state).await;
    seed_node(&state, "addressless", Some("healthy")).await;
    sqlx::query("UPDATE nodes SET agent_transport = 'unix' WHERE node_id = 'addressless'")
        .execute(&state.pool)
        .await
        .expect("pin unix transport");
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abcdef', 'addressless', 'Local VM', 'u-ops')",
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
    assert_eq!(body["content"], "unix local boot\n");
    assert_eq!(body["lines"], 1);
}

#[tokio::test]
async fn invalid_endpoint_on_unix_node_fails_closed_without_local_fallback() {
    let mut state = build_state().await;
    let runtime_dir = tempfile::tempdir().expect("temp runtime dir");
    let log_dir = runtime_dir.path().join("vms").join("abcdef");
    std::fs::create_dir_all(&log_dir).expect("stale log dir");
    std::fs::write(log_dir.join("console.log"), "STALE_LOCAL_BOOT_LOG\n").expect("stale log");
    state.agent_runtime_dir = runtime_dir.path().to_path_buf();
    let token = seed_jwt(&state).await;
    seed_node(&state, "remote", Some("healthy")).await;
    sqlx::query(
        "UPDATE nodes SET agent_transport = 'unix', agent_ws_address = 'ftp://bad' \
         WHERE node_id = 'remote'",
    )
    .execute(&state.pool)
    .await
    .expect("set invalid endpoint");
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abcdef', 'remote', 'VM on unix node', 'u-ops')",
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
    assert!(
        !body.to_string().contains("STALE_LOCAL_BOOT_LOG"),
        "invalid endpoint must not fall back to a stale local log: {body}"
    );
}

#[tokio::test]
async fn tcp_or_unknown_transport_without_endpoint_fails_closed() {
    for (transport, ws_address) in [("tcp", None), ("tcp", Some("ftp://bad")), ("ram", None)] {
        let mut state = build_state().await;
        let runtime_dir = tempfile::tempdir().expect("temp runtime dir");
        let log_dir = runtime_dir.path().join("vms").join("abcdef");
        std::fs::create_dir_all(&log_dir).expect("stale log dir");
        std::fs::write(log_dir.join("console.log"), "STALE_LOCAL_BOOT_LOG\n").expect("stale log");
        state.agent_runtime_dir = runtime_dir.path().to_path_buf();
        let token = seed_jwt(&state).await;
        seed_node(&state, "remote", Some("healthy")).await;
        sqlx::query(
            "UPDATE nodes SET agent_transport = ?, agent_ws_address = ?, \
             agent_advertise_addr = NULL, agent_grpc_address = NULL \
             WHERE node_id = 'remote'",
        )
        .bind(transport)
        .bind(ws_address)
        .execute(&state.pool)
        .await
        .expect("set node transport/endpoint");
        sqlx::query(
            "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
             VALUES ('abcdef', 'remote', 'VM on non-unix node', 'u-ops')",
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
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "transport={transport} ws={ws_address:?}: body: {body}"
        );
        assert_eq!(body["code"], "CONSOLE_ROUTE_UNAVAILABLE");
        assert!(
            !body.to_string().contains("STALE_LOCAL_BOOT_LOG"),
            "transport={transport} must not fall back to a stale local log: {body}"
        );
    }
}

#[tokio::test]
async fn local_console_log_fallback_caps_tail_at_256_kib() {
    let mut state = build_state().await;
    let runtime_dir = tempfile::tempdir().expect("temp runtime dir");
    let log_dir = runtime_dir.path().join("vms").join("abcdef");
    std::fs::create_dir_all(&log_dir).expect("log dir");
    let line = "x".repeat(4096);
    let mut contents = String::from("OLDEST_MARKER\n");
    for _ in 0..100 {
        contents.push_str(&line);
        contents.push('\n');
    }
    contents.push_str("NEWEST_MARKER\n");
    assert!(contents.len() > 256 * 1024);
    std::fs::write(log_dir.join("console.log"), contents).expect("large local log");
    state.agent_runtime_dir = runtime_dir.path().to_path_buf();
    let token = seed_jwt(&state).await;
    seed_node(&state, "addressless", Some("healthy")).await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abcdef', 'addressless', 'Local VM', 'u-ops')",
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
    let content = body["content"].as_str().expect("content string");
    assert!(
        content.len() <= 256 * 1024,
        "content len {} exceeded 256 KiB",
        content.len()
    );
    assert!(!content.contains("OLDEST_MARKER"));
    assert!(content.contains("NEWEST_MARKER"));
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
async fn remote_console_log_agent_non_success_is_typed_unavailable() {
    for status_line in [
        "404 Not Found",
        "401 Unauthorized",
        "403 Forbidden",
        "500 Internal Server Error",
    ] {
        let state = build_state().await;
        let token = seed_jwt(&state).await;
        let (addr, _rx) =
            spawn_fake_agent_raw(json_http_response(status_line, br#"{"error":"nope"}"#)).await;
        seed_remote_vm_with_agent(&state, "remote", "abcdef", &addr).await;

        let (status, body) = post_with_token(
            state,
            "/v1/vms/console",
            serde_json::json!({ "vm_id": "abcdef" }),
            Some(&token),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{status_line}: body: {body}"
        );
        assert_eq!(body["code"], "CONSOLE_ROUTE_UNAVAILABLE");
    }
}

#[tokio::test]
async fn remote_console_log_invalid_json_is_typed_unavailable() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    let (addr, _rx) = spawn_fake_agent_raw(json_http_response("200 OK", b"not-json")).await;
    seed_remote_vm_with_agent(&state, "remote", "abcdef", &addr).await;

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
async fn remote_console_log_missing_fields_is_typed_unavailable() {
    for response_body in [
        r#"{"content":"x","lines":1}"#.as_bytes(),
        r#"{"vm_id":"othervm","content":"x","lines":1}"#.as_bytes(),
        r#"{"vm_id":"abcdef","content":"x"}"#.as_bytes(),
        r#"{"vm_id":"abcdef","lines":1}"#.as_bytes(),
    ] {
        let state = build_state().await;
        let token = seed_jwt(&state).await;
        let (addr, _rx) = spawn_fake_agent_raw(json_http_response("200 OK", response_body)).await;
        seed_remote_vm_with_agent(&state, "remote", "abcdef", &addr).await;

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
}

#[tokio::test]
async fn remote_console_log_oversized_response_is_typed_unavailable() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    let mut response =
        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n".to_vec();
    response.extend_from_slice(&vec![b' '; 2 * 1024 * 1024 + 1]);
    let (addr, _rx) = spawn_fake_agent_raw(response).await;
    seed_remote_vm_with_agent(&state, "remote", "abcdef", &addr).await;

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
async fn remote_console_log_declared_oversized_content_length_is_typed_unavailable() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    let body = b"{}";
    let mut response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        2 * 1024 * 1024 + 1
    )
    .into_bytes();
    response.extend_from_slice(body);
    let (addr, _rx) = spawn_fake_agent_raw(response).await;
    seed_remote_vm_with_agent(&state, "remote", "abcdef", &addr).await;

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
async fn remote_console_log_accepts_escaped_control_bytes_over_one_mib() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    let content = "\u{0001}".repeat(200_000);
    let response_body = serde_json::to_vec(&serde_json::json!({
        "vm_id": "abcdef",
        "content": content,
        "lines": 1,
    }))
    .expect("serialize fake agent response");
    assert!(
        response_body.len() > 1024 * 1024 && response_body.len() < 2 * 1024 * 1024,
        "fixture must exceed the old 1 MiB cap but stay under the new 2 MiB cap (was {})",
        response_body.len()
    );
    let (addr, _rx) = spawn_fake_agent_raw(json_http_response("200 OK", &response_body)).await;
    seed_remote_vm_with_agent(&state, "remote", "abcdef", &addr).await;

    let (status, body) = post_with_token(
        state,
        "/v1/vms/console",
        serde_json::json!({ "vm_id": "abcdef" }),
        Some(&token),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "body length: {}",
        body.to_string().len()
    );
    assert_eq!(body["content"].as_str().map(str::len), Some(200_000));
    assert_eq!(body["lines"], 1);
}

#[tokio::test]
async fn scheme_prefixed_agent_ws_address_console_url_is_normalized() {
    let state = build_state().await;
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

    let (status, body) = get_with_token(state, "/v1/vms/abcdef/console-url", Some(&token)).await;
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

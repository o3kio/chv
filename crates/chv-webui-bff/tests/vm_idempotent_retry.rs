#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! Integration tests for per-VM idempotency-key retries in the BFF
//! (`POST /v1/vms/delete`, `POST /v1/vms/resize`).
//!
//! Issue kubedoio/chv#406 (found live by the M4.7 fault-matrix run 1,
//! F7): the BFF derives per-VM idempotency keys
//! (`delete-vm-<vm_id>`, `resize-vm-<vm_id>`, ...) and recorded them as
//! plain UNIQUE INSERTs into the shared `operations` table. The M2.5
//! authority-side retention keeps the `vms`/`vm_desired_state` rows
//! after a delete, so a retried operation re-entered the handler with
//! the same key, collided on the UNIQUE constraint, and surfaced as
//! `HTTP 500 INTERNAL_ERROR` (request_id 4d5f9556) instead of a clean
//! idempotent replay.
//!
//! Fixed contract asserted here:
//! - a retried `vm delete` of a retained VM returns the recorded
//!   original outcome (200, same `task_id`) — never a 500 — and does
//!   NOT re-execute the delete (no second operation row, no extra
//!   desired_generation bump);
//! - a retried `vm resize` behaves the same way (same mechanic, same
//!   key class), including a retry with different parameters: the
//!   recorded operation is replayed, the desired state is not touched;
//! - first-operation semantics are unchanged: deleting a VM that never
//!   existed still returns 404 on every attempt (no key is recorded
//!   for a rejected first attempt).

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
    build_state_with_pool(pool).await
}

/// A temp-file, WAL-backed state whose pool holds several real connections.
/// Concurrency tests need this: an in-memory sqlite pool is effectively a
/// single connection, so two requests can never contend for the write lock.
async fn build_file_state() -> (tempfile::TempDir, AppState) {
    use std::str::FromStr as _;
    let dir = tempfile::tempdir().expect("tempdir");
    let url = format!("sqlite://{}", dir.path().join("bff.db").display());
    let opts = sqlx::sqlite::SqliteConnectOptions::from_str(&url)
        .expect("sqlite url")
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
        .busy_timeout(std::time::Duration::from_secs(5));
    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect_with(opts)
        .await
        .expect("connect file-backed sqlite");
    chv_controlplane_store::run_migrations(&pool, None)
        .await
        .expect("run migrations");
    chv_controlplane_store::test_util::seed_test_firmware_artifact(&pool).await;
    (dir, build_state_with_pool(pool).await)
}

async fn build_state_with_pool(pool: chv_controlplane_store::StorePool) -> AppState {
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

/// Seed a user with the given role ('operator'/'admin') and return a
/// usable JWT bearer token.
async fn seed_jwt_as(state: &AppState, role: &str) -> String {
    let user_id = format!("u-{role}");
    sqlx::query(
        "INSERT INTO users (user_id, username, password_hash, role, must_change_password) \
         VALUES (?, ?, 'x', ?, 0)",
    )
    .bind(&user_id)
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
        sub: user_id,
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

async fn seed_jwt(state: &AppState) -> String {
    seed_jwt_as(state, "operator").await
}

/// Seed one enrolled, schedulable node so create_vm has a placement target.
async fn seed_node(state: &AppState) {
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('n-1', 'h-1', 'Node 1')",
    )
    .execute(&state.pool)
    .await
    .expect("seed node");
    sqlx::query(
        "INSERT INTO node_observed_state \
         (node_id, observed_generation, observed_state, health_status, runtime_status, last_seen_at) \
         VALUES ('n-1', 1, 'TenantReady', 'healthy', 'Running', strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .execute(&state.pool)
    .await
    .expect("seed node observed state");
    sqlx::query(
        "INSERT INTO node_inventory \
         (node_id, architecture, cpu_count, memory_bytes, network_capabilities, last_reported_at) \
         VALUES ('n-1', 'x86_64', 8, 17179869184, '[\"bridge\",\"vlan-access\"]', strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .execute(&state.pool)
    .await
    .expect("seed node inventory");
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

/// Create an operator network; return its generated network_id.
async fn create_network(state: &AppState, token: &str, name: &str, cidr: &str) -> String {
    let (status, body) = post_with_token(
        state.clone(),
        "/v1/networks/create",
        token,
        &format!(r#"{{"name":"{name}","cidr":"{cidr}"}}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "network create body: {body}");
    body["network_id"]
        .as_str()
        .expect("network_id in response")
        .to_string()
}

/// Create a VM attached to the given network; return its generated vm_id.
async fn create_vm_on_network(state: &AppState, token: &str, network_id: &str) -> String {
    let (status, body) = post_with_token(
        state.clone(),
        "/v1/vms/create",
        token,
        &format!(r#"{{"name":"vm-x","image_ref":"/tmp/x.img","network_id":"{network_id}"}}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vm create body: {body}");
    body["vm_id"].as_str().expect("vm_id").to_string()
}

async fn delete_vm(state: &AppState, token: &str, vm_id: &str) -> (StatusCode, serde_json::Value) {
    post_with_token(
        state.clone(),
        "/v1/vms/delete",
        token,
        &format!(r#"{{"vm_id":"{vm_id}"}}"#),
    )
    .await
}

async fn delete_vm_with_operation_id(
    state: &AppState,
    token: &str,
    vm_id: &str,
    operation_id: &str,
) -> (StatusCode, serde_json::Value) {
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
    let req = Request::builder()
        .method("POST")
        .uri("/v1/vms/delete")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("x-operation-id", operation_id)
        .body(Body::from(format!(r#"{{"vm_id":"{vm_id}"}}"#)))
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

async fn terminalize(state: &AppState, operation_id: &str) {
    sqlx::query(
        "UPDATE operations SET status = 'Stale', error_code = 'STALE_GENERATION', \
         completed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE operation_id = ?",
    )
    .bind(operation_id)
    .execute(&state.pool)
    .await
    .expect("mark operation terminal");
}

async fn resize_vm(
    state: &AppState,
    token: &str,
    vm_id: &str,
    cpu_count: i64,
    memory_mb: i64,
) -> (StatusCode, serde_json::Value) {
    post_with_token(
        state.clone(),
        "/v1/vms/resize",
        token,
        &format!(r#"{{"vm_id":"{vm_id}","cpu_count":{cpu_count},"memory_mb":{memory_mb}}}"#),
    )
    .await
}

async fn desired_generation(state: &AppState, vm_id: &str) -> i64 {
    sqlx::query_scalar("SELECT desired_generation FROM vm_desired_state WHERE vm_id = ?")
        .bind(vm_id)
        .fetch_one(&state.pool)
        .await
        .expect("read desired_generation")
}

async fn operation_rows(state: &AppState, idempotency_key: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE idempotency_key = ?")
        .bind(idempotency_key)
        .fetch_one(&state.pool)
        .await
        .expect("count operation rows")
}

/// Row 7: compute resize is gated on the VM being stopped. The BFF creates
/// VMs with desired power state `Running`, so accepted-resize tests first
/// mark both the desired and observed state as stopped.
async fn mark_vm_stopped(state: &AppState, vm_id: &str) {
    sqlx::query("UPDATE vm_desired_state SET desired_power_state = 'Stopped' WHERE vm_id = ?")
        .bind(vm_id)
        .execute(&state.pool)
        .await
        .expect("mark vm desired power state stopped");
    sqlx::query(
        r#"
        INSERT INTO vm_observed_state
            (vm_id, observed_generation, runtime_status, last_transition_at)
        VALUES (?, 1, 'Stopped', strftime('%Y-%m-%dT%H:%M:%SZ','now'))
        ON CONFLICT(vm_id) DO UPDATE SET
            runtime_status = 'Stopped',
            last_transition_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
        "#,
    )
    .bind(vm_id)
    .execute(&state.pool)
    .await
    .expect("mark vm observed runtime status stopped");
}

/// #1001: the persisted `(cpu_count, memory_bytes)` pair a partial resize
/// must leave untouched on the dimension it did not name.
async fn desired_resources(state: &AppState, vm_id: &str) -> (i64, i64) {
    let (cpu, memory): (Option<i64>, Option<i64>) =
        sqlx::query_as("SELECT cpu_count, memory_bytes FROM vm_desired_state WHERE vm_id = ?")
            .bind(vm_id)
            .fetch_one(&state.pool)
            .await
            .expect("read desired resources");
    (cpu.unwrap_or(0), memory.unwrap_or(0))
}

/// #1001: the args-hashed key the handler recorded for an accepted resize.
async fn operation_key(state: &AppState, operation_id: &str) -> String {
    sqlx::query_scalar("SELECT idempotency_key FROM operations WHERE operation_id = ?")
        .bind(operation_id)
        .fetch_one(&state.pool)
        .await
        .expect("read operation key")
}

/// #792: the orchestrator's terminal write is not reachable from a BFF test,
/// so drive it directly on the operation row the delete handler journaled.
async fn mark_delete_status(state: &AppState, vm_id: &str, status: &str) {
    sqlx::query(
        "UPDATE operations SET status = ? \
         WHERE resource_kind = 'vm' AND resource_id = ? AND operation_type = 'DeleteVm'",
    )
    .bind(status)
    .bind(vm_id)
    .execute(&state.pool)
    .await
    .expect("mark delete status");
    // A real convergence update would age out the BFF's short-lived caches;
    // the test writes the row directly, so drop the cached list/overview.
    state.cache.invalidate("vms:").await;
    state.cache.invalidate("overview").await;
}

async fn get_vm(state: &AppState, token: &str, vm_id: &str) -> (StatusCode, serde_json::Value) {
    post_with_token(
        state.clone(),
        "/v1/vms/get",
        token,
        &format!(r#"{{"vm_id":"{vm_id}"}}"#),
    )
    .await
}

async fn list_vm_ids(state: &AppState, token: &str) -> Vec<String> {
    let (status, body) = post_with_token(state.clone(), "/v1/vms", token, "{}").await;
    assert_eq!(status, StatusCode::OK, "list vms body: {body}");
    body["items"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| v["vm_id"].as_str().map(str::to_string))
        .collect()
}

/// #792: once a `DeleteVm` reaches terminal `Succeeded`, the VM disappears
/// from `GET /v1/vms/get`, the VM list, the overview count, and the metrics
/// count — while the physical `vms` row is retained as an idempotency/audit
/// tombstone. A delete retried after success replays 200, never 500.
#[tokio::test]
async fn resize_on_a_removed_node_is_refused_and_journals_nothing() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let net_id = create_network(&state, &token, "net-gone", "10.98.0.0/24").await;
    let vm_id = create_vm_on_network(&state, &token, &net_id).await;
    mark_vm_stopped(&state, &vm_id).await;

    sqlx::query("UPDATE nodes SET removed_at = '2026-01-01T00:00:00Z' WHERE node_id = 'n-1'")
        .execute(&state.pool)
        .await
        .expect("tombstone node");
    let generation_before = desired_generation(&state, &vm_id).await;
    let key = format!("resize-vm-{vm_id}");

    let (status, body) = resize_vm(&state, &token, &vm_id, 4, 2048).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a resize on a removed node must fail closed: {body}"
    );
    assert_eq!(body["code"], "NODE_NOT_FOUND");
    assert_eq!(
        operation_rows(&state, &key).await,
        0,
        "the refused resize must journal no operation"
    );
    assert_eq!(
        desired_generation(&state, &vm_id).await,
        generation_before,
        "the refused resize must not bump the desired generation"
    );
}

/// Placement precedence: dispatch resolves a VM's node target-first
/// (`COALESCE(vm_desired_state.target_node_id, vms.node_id)`). The
/// tombstone admission check must use that same precedence. If a VM's
/// recorded placement and desired target ever diverge, a vms-first check
/// could admit a resize for a node the dispatch path will never claim.
#[tokio::test]
async fn resize_checks_the_dispatch_target_not_the_recorded_placement() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('n-2', 'h-2', 'Node 2')",
    )
    .execute(&state.pool)
    .await
    .expect("seed second node");
    let net_id = create_network(&state, &token, "net-target", "10.96.0.0/24").await;
    let vm_id = create_vm_on_network(&state, &token, &net_id).await;
    mark_vm_stopped(&state, &vm_id).await;

    // The recorded placement says n-2 (live), but the desired target — the
    // node the orchestrator dispatches to — is n-1 (removed).
    sqlx::query("UPDATE vms SET node_id = 'n-2' WHERE vm_id = ?")
        .bind(&vm_id)
        .execute(&state.pool)
        .await
        .expect("diverge recorded placement");
    sqlx::query("UPDATE nodes SET removed_at = '2026-01-01T00:00:00Z' WHERE node_id = 'n-1'")
        .execute(&state.pool)
        .await
        .expect("tombstone target node");
    let generation_before = desired_generation(&state, &vm_id).await;
    let key = format!("resize-vm-{vm_id}");

    let (status, body) = resize_vm(&state, &token, &vm_id, 4, 2048).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a resize targeting a removed node must fail closed: {body}"
    );
    assert_eq!(body["code"], "NODE_NOT_FOUND");
    assert_eq!(
        operation_rows(&state, &key).await,
        0,
        "the refused resize must journal no operation"
    );
    assert_eq!(
        desired_generation(&state, &vm_id).await,
        generation_before,
        "the refused resize must not bump the desired generation"
    );
}

#[tokio::test]
async fn succeeded_delete_hides_vm_from_get_list_and_counts() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let net_id = create_network(&state, &token, "net-tomb", "10.99.0.0/24").await;
    let vm_id = create_vm_on_network(&state, &token, &net_id).await;

    // Visible before any delete converges.
    assert!(
        list_vm_ids(&state, &token).await.contains(&vm_id),
        "a live VM is listed"
    );
    assert_eq!(
        get_vm(&state, &token, &vm_id).await.0,
        StatusCode::OK,
        "a live VM is fetchable"
    );

    let (status, body) = delete_vm(&state, &token, &vm_id).await;
    assert_eq!(status, StatusCode::OK, "delete body: {body}");
    let task_id = body["task_id"].as_str().expect("task_id").to_string();

    // In flight (`Deleting`) the VM stays visible so the operator can watch
    // the task — only terminal Succeeded hides it.
    assert!(
        list_vm_ids(&state, &token).await.contains(&vm_id),
        "an in-flight delete stays visible as Deleting"
    );

    // Simulate the orchestrator's terminal write.
    mark_delete_status(&state, &vm_id, "Succeeded").await;

    let (status, body) = get_vm(&state, &token, &vm_id).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a succeeded delete must 404 on get; body: {body}"
    );

    assert!(
        !list_vm_ids(&state, &token).await.contains(&vm_id),
        "a succeeded delete must be hidden from the list"
    );

    let (status, body) = post_with_token(state.clone(), "/v1/overview", &token, "{}").await;
    assert_eq!(status, StatusCode::OK, "overview body: {body}");
    assert_eq!(
        body["vms_total"].as_i64(),
        Some(0),
        "overview must exclude the tombstone: {body}"
    );

    let (status, body) = post_with_token(state.clone(), "/v1/metrics", &token, "{}").await;
    assert_eq!(status, StatusCode::OK, "metrics body: {body}");
    assert_eq!(
        body["vms"]["total"].as_i64(),
        Some(0),
        "metrics must exclude the tombstone: {body}"
    );

    // The physical row survives as the tombstone anchor.
    let retained: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vms WHERE vm_id = ?")
        .bind(&vm_id)
        .fetch_one(&state.pool)
        .await
        .expect("count retained vms");
    assert_eq!(retained, 1, "the vms tombstone row is retained");

    // A retried delete after success replays the recorded outcome (200, same
    // task_id) — the retained row is exactly what lets the handler find it.
    let (status, body) = delete_vm(&state, &token, &vm_id).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "retry after success must replay 200, never 500; body: {body}"
    );
    assert_eq!(body["task_id"].as_str(), Some(task_id.as_str()));
}

/// #792: a delete that terminally fails must NOT be hidden — the VM stays
/// visible (and fetchable) so the operator can see the failure and retry.
#[tokio::test]
async fn failed_delete_keeps_vm_visible() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let net_id = create_network(&state, &token, "net-fail", "10.99.1.0/24").await;
    let vm_id = create_vm_on_network(&state, &token, &net_id).await;

    let (status, body) = delete_vm(&state, &token, &vm_id).await;
    assert_eq!(status, StatusCode::OK, "delete body: {body}");

    mark_delete_status(&state, &vm_id, "Failed").await;

    let (status, body) = get_vm(&state, &token, &vm_id).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a failed delete must stay fetchable; body: {body}"
    );
    assert!(
        list_vm_ids(&state, &token).await.contains(&vm_id),
        "a failed delete must stay visible in the list"
    );

    let (status, body) = post_with_token(state.clone(), "/v1/metrics", &token, "{}").await;
    assert_eq!(status, StatusCode::OK, "metrics body: {body}");
    assert_eq!(
        body["vms"]["total"].as_i64(),
        Some(1),
        "a failed delete must still count as a VM: {body}"
    );
}

/// The exact #406 reproduction shape: first delete 200, second delete
/// of the same (retained) VM must replay the recorded outcome — 200
/// with the recorded task_id — instead of the pre-fix
/// `500 INTERNAL_ERROR`, and must not re-execute the delete.
#[tokio::test]
async fn retried_delete_of_retained_vm_replays_recorded_outcome_not_500() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let net_id = create_network(&state, &token, "net-a", "10.88.0.0/24").await;
    let vm_id = create_vm_on_network(&state, &token, &net_id).await;

    // First delete: accepted.
    let (status, body) = delete_vm(&state, &token, &vm_id).await;
    assert_eq!(status, StatusCode::OK, "first delete body: {body}");
    let first_task_id = body["task_id"].as_str().expect("task_id").to_string();
    assert_eq!(body["vm_id"].as_str(), Some(vm_id.as_str()));

    // M2.5 authority-side retention: the vms row must still exist —
    // that is what makes the retry re-enter the handler with the same
    // per-VM idempotency key.
    let retained: Option<String> = sqlx::query_scalar("SELECT vm_id FROM vms WHERE vm_id = ?")
        .bind(&vm_id)
        .fetch_optional(&state.pool)
        .await
        .expect("check retention");
    assert!(
        retained.is_some(),
        "authority-side retention must keep the vms row after delete"
    );

    let gen_after_first = desired_generation(&state, &vm_id).await;
    let nic_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM vm_nic_desired_state WHERE vm_id = ?")
            .bind(&vm_id)
            .fetch_one(&state.pool)
            .await
            .expect("count nic rows");
    assert_eq!(nic_rows, 0, "first delete removes the nic rows (#356)");

    // THE regression: the retried delete must not 500. It replays the
    // recorded outcome: 200 with the recorded task_id.
    let (status, body) = delete_vm(&state, &token, &vm_id).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "retried delete must replay 200, not 500; body: {body}"
    );
    assert_eq!(
        body["task_id"].as_str(),
        Some(first_task_id.as_str()),
        "retry must replay the recorded task_id"
    );
    assert_eq!(body["vm_id"].as_str(), Some(vm_id.as_str()));
    assert_eq!(body["accepted"].as_bool(), Some(true));

    // The retry must not re-execute: exactly one recorded delete
    // operation, no extra generation bump.
    assert_eq!(
        operation_rows(&state, &format!("delete-vm-{vm_id}")).await,
        1,
        "retry must not insert a second operation row"
    );
    assert_eq!(
        desired_generation(&state, &vm_id).await,
        gen_after_first,
        "retry must not bump desired_generation again"
    );
}

/// A retried resize shares the same per-VM key mechanic and must replay
/// the recorded outcome (200, recorded task_id) without re-running the
/// quota delta or the desired-state UPDATE — including when the retry
/// carries different parameters (the key is per-VM, not per-request).
#[tokio::test]
async fn retried_resize_replays_recorded_outcome_not_500() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let net_id = create_network(&state, &token, "net-b", "10.88.1.0/24").await;
    let vm_id = create_vm_on_network(&state, &token, &net_id).await;
    mark_vm_stopped(&state, &vm_id).await;

    // First resize: accepted.
    let (status, body) = resize_vm(&state, &token, &vm_id, 4, 2048).await;
    assert_eq!(status, StatusCode::OK, "first resize body: {body}");
    let first_task_id = body["task_id"].as_str().expect("task_id").to_string();
    let gen_after_first = desired_generation(&state, &vm_id).await;

    // Retried resize (same shape an operator or harness issues after a
    // timeout): must replay, not 500.
    let (status, body) = resize_vm(&state, &token, &vm_id, 4, 2048).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "retried resize must replay 200, not 500; body: {body}"
    );
    assert_eq!(
        body["task_id"].as_str(),
        Some(first_task_id.as_str()),
        "retry must replay the recorded task_id"
    );
    assert!(
        body["recorded_status"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "the replay must disclose the recorded operation's status (review round finding): {body}"
    );

    // A second resize with DIFFERENT parameters derives a DIFFERENT
    // args-hashed key (review round: a per-VM key silently swallowed a
    // genuinely different resize by replaying the first outcome): it
    // must execute as a FRESH operation — new task id, desired state
    // updated, generation bumped, and its own operation row.
    let (status, body) = resize_vm(&state, &token, &vm_id, 8, 4096).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "different-args resize must be a fresh accepted op, not 500; body: {body}"
    );
    let second_task_id = body["task_id"].as_str().expect("task_id").to_string();
    assert_ne!(
        second_task_id, first_task_id,
        "different-args resize must be a NEW operation, not a replay"
    );

    let (cpu, mem): (i64, i64) =
        sqlx::query_as("SELECT cpu_count, memory_bytes FROM vm_desired_state WHERE vm_id = ?")
            .bind(&vm_id)
            .fetch_one(&state.pool)
            .await
            .expect("read vm resources");
    assert_eq!(
        cpu, 8,
        "the fresh resize must update the desired state (cpu)"
    );
    assert_eq!(
        mem,
        4096 * 1024 * 1024,
        "the fresh resize must update the desired state (memory)"
    );
    assert!(
        desired_generation(&state, &vm_id).await > gen_after_first,
        "the fresh resize must bump desired_generation"
    );
    assert_eq!(
        operation_rows(
            &state,
            &format!("resize-vm-{vm_id}-8-{}", 4096i64 * 1024 * 1024)
        )
        .await,
        1,
        "the fresh resize must record its own operation row"
    );
    assert_eq!(
        operation_rows(
            &state,
            &format!("resize-vm-{vm_id}-4-{}", 2048i64 * 1024 * 1024)
        )
        .await,
        1,
        "the first resize's key still has exactly one row (the same-args retry did not add one)"
    );
}

/// #1001: a resize that names only one dimension must move only that
/// dimension. The absent one is resolved from the row INSIDE the handler's
/// `BEGIN IMMEDIATE` transaction instead of defaulting to 0 and demanding
/// both, so a cpu-only request is a real resize: the persisted row keeps its
/// memory, the idempotency key hashes the resolved pair (not a fabricated 0),
/// and the summary names only the dimension that moved.
#[tokio::test]
async fn partial_resize_cpu_only_keeps_memory_and_keys_on_resolved_values() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let net_id = create_network(&state, &token, "net-partial-cpu", "10.94.1.0/24").await;
    let vm_id = create_vm_on_network(&state, &token, &net_id).await;
    mark_vm_stopped(&state, &vm_id).await;
    let (old_cpu, old_memory) = desired_resources(&state, &vm_id).await;
    let new_cpu = old_cpu + 2;

    let (status, body) = post_with_token(
        state.clone(),
        "/v1/vms/resize",
        &token,
        &format!(r#"{{"vm_id":"{vm_id}","cpu_count":{new_cpu}}}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "cpu-only resize body: {body}");

    assert_eq!(
        body["summary"].as_str(),
        Some(format!("Resizing VM '{vm_id}' to {new_cpu} vCPU").as_str()),
        "the summary must not claim the memory it left alone"
    );
    let task_id = body["task_id"].as_str().expect("task_id");
    assert_eq!(
        operation_key(&state, task_id).await,
        format!("resize-vm-{vm_id}-{new_cpu}-{old_memory}"),
        "the key must hash the resolved memory value, not 0"
    );
    assert_eq!(
        desired_resources(&state, &vm_id).await,
        (new_cpu, old_memory),
        "only cpu_count may move"
    );
}

/// #1001: the memory-only twin — the cpu count is resolved from the row and
/// stays where it was.
#[tokio::test]
async fn partial_resize_memory_only_keeps_cpu_and_keys_on_resolved_values() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let net_id = create_network(&state, &token, "net-partial-mem", "10.94.2.0/24").await;
    let vm_id = create_vm_on_network(&state, &token, &net_id).await;
    mark_vm_stopped(&state, &vm_id).await;
    let (old_cpu, old_memory) = desired_resources(&state, &vm_id).await;
    let new_memory = old_memory + 512 * 1024 * 1024;

    let (status, body) = post_with_token(
        state.clone(),
        "/v1/vms/resize",
        &token,
        &format!(r#"{{"vm_id":"{vm_id}","memory_bytes":{new_memory}}}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "memory-only resize body: {body}");

    assert_eq!(
        body["summary"].as_str(),
        Some(format!("Resizing VM '{vm_id}' to {new_memory} bytes memory").as_str()),
        "the summary must not claim the cpu count it left alone"
    );
    let task_id = body["task_id"].as_str().expect("task_id");
    assert_eq!(
        operation_key(&state, task_id).await,
        format!("resize-vm-{vm_id}-{old_cpu}-{new_memory}"),
        "the key must hash the resolved cpu value, not 0"
    );
    assert_eq!(
        desired_resources(&state, &vm_id).await,
        (old_cpu, new_memory),
        "only memory_bytes may move"
    );
}

/// #1001: both dimensions supplied keeps the pre-existing full-resize shape,
/// and its summary names both.
#[tokio::test]
async fn full_resize_still_moves_both_dimensions_and_names_both() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let net_id = create_network(&state, &token, "net-full", "10.94.3.0/24").await;
    let vm_id = create_vm_on_network(&state, &token, &net_id).await;
    mark_vm_stopped(&state, &vm_id).await;
    let (old_cpu, old_memory) = desired_resources(&state, &vm_id).await;
    let new_cpu = old_cpu + 1;
    let new_memory = old_memory + 1024 * 1024 * 1024;

    let (status, body) = post_with_token(
        state.clone(),
        "/v1/vms/resize",
        &token,
        &format!(r#"{{"vm_id":"{vm_id}","cpu_count":{new_cpu},"memory_bytes":{new_memory}}}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "full resize body: {body}");

    assert_eq!(
        body["summary"].as_str(),
        Some(
            format!("Resizing VM '{vm_id}' to {new_cpu} vCPU, {new_memory} bytes memory").as_str()
        )
    );
    let task_id = body["task_id"].as_str().expect("task_id");
    assert_eq!(
        operation_key(&state, task_id).await,
        format!("resize-vm-{vm_id}-{new_cpu}-{new_memory}")
    );
    assert_eq!(
        desired_resources(&state, &vm_id).await,
        (new_cpu, new_memory)
    );
}

/// Row 7: a fresh create leaves the VM desired `Running` with no observed
/// state yet; compute resize must refuse it with 409 and mutate nothing.
#[tokio::test]
async fn resize_running_vm_is_refused_with_conflict_and_no_mutation() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let net_id = create_network(&state, &token, "net-resize-running", "10.94.5.0/24").await;
    let vm_id = create_vm_on_network(&state, &token, &net_id).await;
    let before = desired_resources(&state, &vm_id).await;
    let generation_before = desired_generation(&state, &vm_id).await;

    let (status, body) = resize_vm(&state, &token, &vm_id, 4, 2048).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a running VM resize must be refused: {body}"
    );
    assert_eq!(body["code"], "CONFLICT");
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|m| m.contains("must be stopped before resize")),
        "refusal must name the power-state precondition: {body}"
    );
    assert_eq!(
        desired_resources(&state, &vm_id).await,
        before,
        "a refused resize must not touch resources"
    );
    assert_eq!(
        desired_generation(&state, &vm_id).await,
        generation_before,
        "a refused resize must not bump the generation"
    );
    let operation_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE resource_id = ? AND operation_type = 'ResizeVm'",
    )
    .bind(&vm_id)
    .fetch_one(&state.pool)
    .await
    .expect("count resize operations");
    assert_eq!(
        operation_count, 0,
        "a refused resize must journal no operation"
    );
}

/// Row 7: an observed state that is not quiescent (Running) or is
/// unrecognized also fails closed with 409 and no mutation.
#[tokio::test]
async fn resize_refuses_observed_running_and_unknown_states() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let net_id = create_network(&state, &token, "net-resize-observed", "10.94.6.0/24").await;
    let vm_id = create_vm_on_network(&state, &token, &net_id).await;
    mark_vm_stopped(&state, &vm_id).await;
    let before = desired_resources(&state, &vm_id).await;
    let generation_before = desired_generation(&state, &vm_id).await;

    for runtime_status in ["Running", "Exploded"] {
        sqlx::query("UPDATE vm_observed_state SET runtime_status = ? WHERE vm_id = ?")
            .bind(runtime_status)
            .bind(&vm_id)
            .execute(&state.pool)
            .await
            .expect("set observed runtime status");
        let (status, body) = resize_vm(&state, &token, &vm_id, 4, 2048).await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "observed {runtime_status} must fail closed: {body}"
        );
        assert_eq!(body["code"], "CONFLICT");
        assert_eq!(desired_resources(&state, &vm_id).await, before);
        assert_eq!(desired_generation(&state, &vm_id).await, generation_before);
    }
    let operation_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE resource_id = ? AND operation_type = 'ResizeVm'",
    )
    .bind(&vm_id)
    .fetch_one(&state.pool)
    .await
    .expect("count resize operations");
    assert_eq!(operation_count, 0);
}

/// Shared precedence parity: authority Failed/Pending beats stale explicit
/// observed power, while explicit `unknown` is absent and falls back to the
/// legacy runtime status.
#[tokio::test]
async fn resize_uses_shared_authority_and_explicit_unknown_power_precedence() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let net_id = create_network(&state, &token, "net-resize-precedence", "10.94.8.0/24").await;
    let vm_id = create_vm_on_network(&state, &token, &net_id).await;
    mark_vm_stopped(&state, &vm_id).await;

    // Explicit unknown is treated as absent, so runtime_status Stopped admits.
    sqlx::query(
        "UPDATE vm_observed_state SET runtime_status = 'Stopped', \
         observed_power_state = ' UnKnOwN ' WHERE vm_id = ?",
    )
    .bind(&vm_id)
    .execute(&state.pool)
    .await
    .expect("seed explicit unknown observed power");
    let (status, body) = resize_vm(&state, &token, &vm_id, 4, 2048).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "explicit unknown must fall back to stopped runtime_status: {body}"
    );
    let operation_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE resource_id = ? AND operation_type = 'ResizeVm'",
    )
    .bind(&vm_id)
    .fetch_one(&state.pool)
    .await
    .expect("count resize operations");
    assert_eq!(operation_count, 1);

    let before = desired_resources(&state, &vm_id).await;
    let generation_before = desired_generation(&state, &vm_id).await;
    for (runtime_status, explicit_observed) in [
        ("Failed", "Stopped"),
        ("Pending", "Shutdown"),
        (" Failed ", "Stopped"),
    ] {
        sqlx::query(
            "UPDATE vm_observed_state SET runtime_status = ?, observed_power_state = ? \
             WHERE vm_id = ?",
        )
        .bind(runtime_status)
        .bind(explicit_observed)
        .bind(&vm_id)
        .execute(&state.pool)
        .await
        .expect("seed authority status with stale explicit observed power");
        let (status, body) = resize_vm(&state, &token, &vm_id, 6, 4096).await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "authority {runtime_status:?} must override explicit {explicit_observed:?}: {body}"
        );
        assert_eq!(body["code"], "CONFLICT");
        assert!(
            body["message"]
                .as_str()
                .is_some_and(|m| m.contains("must be stopped before resize")),
            "refusal must name the power-state precondition: {body}"
        );
        assert_eq!(desired_resources(&state, &vm_id).await, before);
        assert_eq!(desired_generation(&state, &vm_id).await, generation_before);
    }
    let operation_count_after: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE resource_id = ? AND operation_type = 'ResizeVm'",
    )
    .bind(&vm_id)
    .fetch_one(&state.pool)
    .await
    .expect("count resize operations");
    assert_eq!(
        operation_count_after, operation_count,
        "refused authority power states must journal no operation"
    );
}

/// Row 7: missing desired power state is not treated as stopped.
#[tokio::test]
async fn resize_refuses_missing_desired_power_state() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let net_id = create_network(&state, &token, "net-resize-missing", "10.94.7.0/24").await;
    let vm_id = create_vm_on_network(&state, &token, &net_id).await;
    mark_vm_stopped(&state, &vm_id).await;
    sqlx::query("UPDATE vm_desired_state SET desired_power_state = NULL WHERE vm_id = ?")
        .bind(&vm_id)
        .execute(&state.pool)
        .await
        .expect("clear desired power state");
    let before = desired_resources(&state, &vm_id).await;
    let generation_before = desired_generation(&state, &vm_id).await;

    let (status, body) = resize_vm(&state, &token, &vm_id, 4, 2048).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "missing desired power state must fail closed: {body}"
    );
    assert_eq!(body["code"], "CONFLICT");
    assert_eq!(desired_resources(&state, &vm_id).await, before);
    assert_eq!(desired_generation(&state, &vm_id).await, generation_before);
    let operation_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE resource_id = ? AND operation_type = 'ResizeVm'",
    )
    .bind(&vm_id)
    .fetch_one(&state.pool)
    .await
    .expect("count resize operations");
    assert_eq!(operation_count, 0);
}

/// #1001: a payload with neither dimension is a 400 before any transaction:
/// no row change, no generation bump, no operation row.
#[tokio::test]
async fn resize_without_any_dimension_is_bad_request_and_journals_nothing() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let net_id = create_network(&state, &token, "net-neither", "10.94.4.0/24").await;
    let vm_id = create_vm_on_network(&state, &token, &net_id).await;
    mark_vm_stopped(&state, &vm_id).await;
    let before = desired_resources(&state, &vm_id).await;
    let generation_before = desired_generation(&state, &vm_id).await;

    let (status, body) = post_with_token(
        state.clone(),
        "/v1/vms/resize",
        &token,
        &format!(r#"{{"vm_id":"{vm_id}"}}"#),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a resize without a dimension must be refused: {body}"
    );
    assert_eq!(body["code"], "BAD_REQUEST");
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|m| m.contains("at least one of cpu_count or memory_bytes is required")),
        "the refusal must name the missing dimensions: {body}"
    );
    assert_eq!(
        desired_resources(&state, &vm_id).await,
        before,
        "a refused resize must not touch the row"
    );
    assert_eq!(
        desired_generation(&state, &vm_id).await,
        generation_before,
        "a refused resize must not bump the generation"
    );
    let operation_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE resource_id = ? AND operation_type = 'ResizeVm'",
    )
    .bind(&vm_id)
    .fetch_one(&state.pool)
    .await
    .expect("count resize operations");
    assert_eq!(
        operation_count, 0,
        "a refused resize must journal no operation"
    );
}

/// First-operation semantics are unchanged: a delete of a VM that never
/// existed returns 404 on every attempt (a rejected first attempt
/// records no idempotency key, so the retry re-runs the check).
#[tokio::test]
async fn delete_of_unknown_vm_still_404_on_every_attempt() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;

    for attempt in 1..=2 {
        let (status, body) = delete_vm(&state, &token, "vm-never-existed").await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "attempt {attempt} must stay 404; body: {body}"
        );
    }
    assert_eq!(
        operation_rows(&state, "delete-vm-vm-never-existed").await,
        0,
        "a rejected first delete must not record an idempotency key"
    );
}

/// #970 defect 1: the delete generation must clear every generation the
/// control plane has recorded, including per-volume attach/detach
/// operations that the agent journals against the VM. The pre-fix
/// `desired_generation + 1` stayed below that high-water, so the agent
/// refused the delete `STALE_GENERATION` forever.
#[tokio::test]
async fn delete_generation_clears_attach_detach_high_water() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let net_id = create_network(&state, &token, "net-floor", "10.89.0.0/24").await;
    let vm_id = create_vm_on_network(&state, &token, &net_id).await;

    // Larger than wall-clock milliseconds: `max(now, floor + 1)` must pick
    // the floor, so the assertion is about the floor, not the clock.
    const JOURNALED: i64 = 4_000_000_000_000_000;
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, desired_generation) \
         VALUES ('DetachVolume-highwater', 'detach-volume-highwater', 'volume', 'vol-1', 'DetachVolume', 'Failed', ?)",
    )
    .bind(JOURNALED)
    .execute(&state.pool)
    .await
    .expect("seed an attach/detach operation at the journaled high-water");

    let (status, body) = delete_vm(&state, &token, &vm_id).await;
    assert_eq!(status, StatusCode::OK, "delete body: {body}");
    let task_id = body["task_id"].as_str().expect("task_id").to_string();

    let recorded: i64 =
        sqlx::query_scalar("SELECT desired_generation FROM operations WHERE operation_id = ?")
            .bind(&task_id)
            .fetch_one(&state.pool)
            .await
            .expect("read delete generation");
    assert!(
        recorded > JOURNALED,
        "delete generation {recorded} must exceed the journaled high-water {JOURNALED}"
    );
    assert!(
        desired_generation(&state, &vm_id).await > JOURNALED,
        "vm_desired_state must carry the same floor-aware generation"
    );
}

/// #970 defect 2: a recorded terminal-failed delete must not be replayed
/// as `accepted: true` forever. The retry retires the per-VM key, keeps
/// the failed row as history, and records a fresh DeleteVm; a later
/// retry replays the in-flight fresh operation instead of minting again.
#[tokio::test]
async fn retried_terminal_failure_mints_a_fresh_delete() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let net_id = create_network(&state, &token, "net-retry", "10.90.0.0/24").await;
    let vm_id = create_vm_on_network(&state, &token, &net_id).await;

    let (status, body) = delete_vm(&state, &token, &vm_id).await;
    assert_eq!(status, StatusCode::OK, "first delete body: {body}");
    let first_task = body["task_id"].as_str().expect("task_id").to_string();
    let first_generation: i64 =
        sqlx::query_scalar("SELECT desired_generation FROM operations WHERE operation_id = ?")
            .bind(&first_task)
            .fetch_one(&state.pool)
            .await
            .expect("read first generation");

    // What the agent's stale-generation refusal leaves behind.
    sqlx::query(
        "UPDATE operations SET status = 'Stale', error_code = 'STALE_GENERATION', \
         completed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE operation_id = ?",
    )
    .bind(&first_task)
    .execute(&state.pool)
    .await
    .expect("mark the delete terminal");

    let (status, body) = delete_vm(&state, &token, &vm_id).await;
    assert_eq!(status, StatusCode::OK, "retry body: {body}");
    let second_task = body["task_id"].as_str().expect("task_id").to_string();
    assert_ne!(
        second_task, first_task,
        "a terminal failure must be retried as a fresh operation, not replayed"
    );
    assert_eq!(
        body["retried_after"].as_str(),
        Some(first_task.as_str()),
        "the response must disclose which failed operation it superseded: {body}"
    );
    assert!(
        body.get("recorded_status").is_none(),
        "a fresh live operation is not a recorded replay: {body}"
    );

    let (old_status, old_key): (String, String) =
        sqlx::query_as("SELECT status, idempotency_key FROM operations WHERE operation_id = ?")
            .bind(&first_task)
            .fetch_one(&state.pool)
            .await
            .expect("read retired operation");
    assert_eq!(old_status, "Stale", "the failed row stays as history");
    assert_eq!(
        old_key,
        format!("delete-vm-{vm_id}:superseded:{first_task}"),
        "the failed row must leave the per-VM key"
    );

    let (new_status, new_key): (String, String) =
        sqlx::query_as("SELECT status, idempotency_key FROM operations WHERE operation_id = ?")
            .bind(&second_task)
            .fetch_one(&state.pool)
            .await
            .expect("read fresh operation");
    assert_eq!(new_status, "Accepted");
    assert_eq!(new_key, format!("delete-vm-{vm_id}"));
    let second_generation: i64 =
        sqlx::query_scalar("SELECT desired_generation FROM operations WHERE operation_id = ?")
            .bind(&second_task)
            .fetch_one(&state.pool)
            .await
            .expect("read fresh generation");
    assert!(
        second_generation > first_generation,
        "the retry must mint above the failed generation ({second_generation} vs {first_generation})"
    );

    // The fresh operation is live: another retry replays it instead of
    // creating a third row (idempotency is preserved for non-terminal rows).
    let (status, body) = delete_vm(&state, &token, &vm_id).await;
    assert_eq!(status, StatusCode::OK, "third delete body: {body}");
    assert_eq!(body["task_id"].as_str(), Some(second_task.as_str()));
    assert_eq!(body["recorded_status"].as_str(), Some("Accepted"));
    assert_eq!(
        operation_rows(&state, &format!("delete-vm-{vm_id}")).await,
        1,
        "exactly one live operation may hold the per-VM key"
    );
}

/// #970 review finding: a caller that repeats one `x-operation-id` across
/// repeated terminal failures must not collide on the retained operation
/// primary key. Every terminal-failure retry mints a fresh operation id;
/// the first attempt still honors the header.
#[tokio::test]
async fn repeated_terminal_failures_with_one_operation_id_do_not_collide() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let net_id = create_network(&state, &token, "net-opid", "10.91.0.0/24").await;
    let vm_id = create_vm_on_network(&state, &token, &net_id).await;
    let header_id = "caller-supplied-operation-id";

    let (status, body) = delete_vm_with_operation_id(&state, &token, &vm_id, header_id).await;
    assert_eq!(status, StatusCode::OK, "first delete body: {body}");
    assert_eq!(
        body["task_id"].as_str(),
        Some(header_id),
        "a first attempt must honor the caller's operation id"
    );
    terminalize(&state, header_id).await;

    // Retry 1: retires the header-owned row and mints a random op id.
    let (status, body) = delete_vm_with_operation_id(&state, &token, &vm_id, header_id).await;
    assert_eq!(status, StatusCode::OK, "retry 1 body: {body}");
    let second = body["task_id"].as_str().expect("task_id").to_string();
    assert_ne!(second, header_id);
    assert_eq!(body["retried_after"].as_str(), Some(header_id));
    terminalize(&state, &second).await;

    // Retry 2: the header is repeated again, but the retired ids are still
    // primary keys. This must not 500 on the operation-id collision.
    let (status, body) = delete_vm_with_operation_id(&state, &token, &vm_id, header_id).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "retry 2 must not collide with a retained operation id: {body}"
    );
    let third = body["task_id"].as_str().expect("task_id").to_string();
    assert_ne!(third, header_id);
    assert_ne!(third, second);
    assert_eq!(body["retried_after"].as_str(), Some(second.as_str()));

    // All three rows are retained, exactly one still holds the live key.
    assert_eq!(
        operation_rows(&state, &format!("delete-vm-{vm_id}")).await,
        1,
        "only the live operation may hold the per-VM key"
    );
}

/// #972: the BFF delete handler and the control-plane accept path reserve
/// from the same durable sequence. They used to mint independently — the
/// handler from `max(now, floor + 1)` and the control plane from a
/// process-local counter seeded by the same floor — so two concurrent
/// acceptances could journal the same generation. Whichever committed
/// second then sat *below* the first in the agent's #801 fence and was
/// refused `STALE_GENERATION`.
///
/// This runs the two real paths concurrently against one WAL database and
/// asserts every journaled generation is unique, so no later acceptance can
/// be ordered below an earlier one.
#[tokio::test]
async fn concurrent_handler_and_control_plane_mints_never_collide() {
    use chv_controlplane_store::{AutoOperationCreateInput, AutoOperationKey};
    use chv_controlplane_types::domain::{
        Generation, OperationId, OperationStatus, ResourceId, ResourceKind,
    };

    let (_dir, state) = build_file_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    // Room for every delete racer's VM on the single node.
    sqlx::query(
        "UPDATE node_inventory SET cpu_count = 128, memory_bytes = 274877906944 \
         WHERE node_id = 'n-1'",
    )
    .execute(&state.pool)
    .await
    .expect("grow node inventory");
    let net_id = create_network(&state, &token, "net-972", "10.88.0.0/24").await;

    // Future-dated high-water, like an attach/detach the agent journaled
    // against the VM (#970). Both pre-fix mint paths read this floor and
    // would produce `floor + 1` for a concurrent request.
    const HIGH_WATER: i64 = 4_000_000_000_000_000;
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, desired_generation) \
         VALUES ('op-972-highwater', 'op-972-highwater', 'volume', 'vol-972', 'DetachVolume', 'Failed', ?)",
    )
    .bind(HIGH_WATER)
    .execute(&state.pool)
    .await
    .expect("seed the journaled high-water");

    // One VM per delete: a retried delete replays, so mints need distinct VMs.
    const RACERS: usize = 8;
    let mut vm_ids = Vec::with_capacity(RACERS);
    for _ in 0..RACERS {
        vm_ids.push(create_vm_on_network(&state, &token, &net_id).await);
    }

    let mut tasks = Vec::new();
    for vm_id in vm_ids {
        let state = state.clone();
        let token = token.clone();
        tasks.push(tokio::spawn(async move {
            let (status, body) = delete_vm(&state, &token, &vm_id).await;
            assert_eq!(status, StatusCode::OK, "delete body: {body}");
            let task_id = body["task_id"].as_str().expect("task_id").to_string();
            let generation: i64 = sqlx::query_scalar(
                "SELECT desired_generation FROM operations WHERE operation_id = ?",
            )
            .bind(&task_id)
            .fetch_one(&state.pool)
            .await
            .expect("read delete generation");
            generation
        }));
    }
    for index in 0..RACERS {
        let state = state.clone();
        tasks.push(tokio::spawn(async move {
            let (_receipt, generation) = state
                .operation_repo
                .create_or_get_auto_generation(
                    &AutoOperationCreateInput {
                        operation_id: OperationId::new(format!("op-972-cp-{index}")).unwrap(),
                        resource_kind: ResourceKind::Vm,
                        resource_id: Some(ResourceId::new("vm-972-cp").unwrap()),
                        operation_type: "StartVm".into(),
                        status: OperationStatus::Pending,
                        requested_by: Some("test-user".into()),
                        updated_by: None,
                        observed_generation: None,
                        correlation_id: None,
                        requested_unix_ms: 1000,
                    },
                    AutoOperationKey::PerGeneration(Box::new(move |generation: Generation| {
                        format!("op-972-cp:{index}:{generation}")
                    })),
                )
                .await
                .expect("control-plane auto mint");
            i64::try_from(generation.get()).unwrap()
        }));
    }

    let mut generations = Vec::with_capacity(tasks.len());
    for task in tasks {
        generations.push(task.await.expect("mint task"));
    }
    generations.sort_unstable();

    assert_eq!(
        generations.len(),
        2 * RACERS,
        "every mint must be journaled"
    );
    for pair in generations.windows(2) {
        assert!(
            pair[0] < pair[1],
            "concurrent handler/control-plane mints must be unique: {generations:?}"
        );
    }
    assert!(
        generations[0] > HIGH_WATER,
        "every mint must clear the durable high-water {HIGH_WATER}: {generations:?}"
    );

    // The durable sequence is the authority, and the next acceptance is not
    // fenced behind any raced generation.
    let sequenced: i64 =
        sqlx::query_scalar("SELECT last_generation FROM generation_sequence WHERE singleton = 1")
            .fetch_one(&state.pool)
            .await
            .expect("read generation sequence");
    assert_eq!(
        sequenced,
        *generations.last().unwrap(),
        "the sequence must equal the highest journaled generation"
    );

    let (_receipt, next) = state
        .operation_repo
        .create_or_get_auto_generation(
            &AutoOperationCreateInput {
                operation_id: OperationId::new("op-972-cp-next").unwrap(),
                resource_kind: ResourceKind::Vm,
                resource_id: Some(ResourceId::new("vm-972-cp").unwrap()),
                operation_type: "StartVm".into(),
                status: OperationStatus::Pending,
                requested_by: Some("test-user".into()),
                updated_by: None,
                observed_generation: None,
                correlation_id: None,
                requested_unix_ms: 1000,
            },
            AutoOperationKey::Fixed("op-972-cp-next".into()),
        )
        .await
        .expect("post-race mint");
    assert!(
        i64::try_from(next.get()).unwrap() > *generations.last().unwrap(),
        "a later acceptance must not be fenced below the raced maximum"
    );
}

/// #972: VM resize is a lifecycle mint like delete, not a row-local bump.
/// It reserves from the same durable sequence: a CP acceptance before the
/// resize is outranked, and one after it outranks the resize.
#[tokio::test]
async fn resize_and_control_plane_reservations_share_one_sequence() {
    use chv_controlplane_store::{AutoOperationCreateInput, AutoOperationKey};
    use chv_controlplane_types::domain::{
        Generation, OperationId, OperationStatus, ResourceId, ResourceKind,
    };

    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let net_id = create_network(&state, &token, "net-mono", "10.88.2.0/24").await;
    let vm_id = create_vm_on_network(&state, &token, &net_id).await;
    mark_vm_stopped(&state, &vm_id).await;

    let (_receipt, before) = state
        .operation_repo
        .create_or_get_auto_generation(
            &AutoOperationCreateInput {
                operation_id: OperationId::new("op-resize-before").unwrap(),
                resource_kind: ResourceKind::Vm,
                resource_id: Some(ResourceId::new(&vm_id).unwrap()),
                operation_type: "StartVm".into(),
                status: OperationStatus::Pending,
                requested_by: Some("test-user".into()),
                updated_by: None,
                observed_generation: None,
                correlation_id: None,
                requested_unix_ms: 1000,
            },
            AutoOperationKey::PerGeneration(Box::new(|generation: Generation| {
                format!("start-vm-{generation}")
            })),
        )
        .await
        .expect("prior CP reservation");
    let before = i64::try_from(before.get()).unwrap();

    let (status, body) = resize_vm(&state, &token, &vm_id, 4, 2048).await;
    assert_eq!(status, StatusCode::OK, "resize body: {body}");
    let task_id = body["task_id"].as_str().expect("task_id");
    let resize_generation: i64 =
        sqlx::query_scalar("SELECT desired_generation FROM operations WHERE operation_id = ?")
            .bind(task_id)
            .fetch_one(&state.pool)
            .await
            .expect("resize operation generation");
    assert!(
        resize_generation > before,
        "the resize must reserve above the prior CP acceptance \
         ({resize_generation} <= {before})"
    );
    assert_eq!(
        desired_generation(&state, &vm_id).await,
        resize_generation,
        "vm_desired_state and the journalled operation share the reserved number"
    );

    let (_receipt, later) = state
        .operation_repo
        .create_or_get_auto_generation(
            &AutoOperationCreateInput {
                operation_id: OperationId::new("op-resize-after").unwrap(),
                resource_kind: ResourceKind::Vm,
                resource_id: Some(ResourceId::new(&vm_id).unwrap()),
                operation_type: "StopVm".into(),
                status: OperationStatus::Pending,
                requested_by: Some("test-user".into()),
                updated_by: None,
                observed_generation: None,
                correlation_id: None,
                requested_unix_ms: 2000,
            },
            AutoOperationKey::PerGeneration(Box::new(|generation: Generation| {
                format!("stop-vm-{generation}")
            })),
        )
        .await
        .expect("later CP reservation");
    assert!(
        i64::try_from(later.get()).unwrap() > resize_generation,
        "a later CP acceptance must reserve above the resize"
    );
}

/// Row 7: a resize response only acknowledges acceptance of the `ResizeVm`
/// operation. The operation remains `Accepted` (with no completion) until
/// the executor converges it, and a same-args retry replays that recorded
/// state without inserting a second operation or bumping the generation.
#[tokio::test]
async fn resize_does_not_succeed_before_executor_completion_and_retry_replays_acceptance() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let net_id = create_network(&state, &token, "net-row7-resize", "10.97.0.0/24").await;
    let vm_id = create_vm_on_network(&state, &token, &net_id).await;
    mark_vm_stopped(&state, &vm_id).await;

    let (status, body) = resize_vm(&state, &token, &vm_id, 4, 2048).await;
    assert_eq!(status, StatusCode::OK, "resize body: {body}");
    assert_eq!(body["accepted"], serde_json::json!(true));
    assert!(
        body["recorded_status"].is_null(),
        "fresh resize must not claim a recorded terminal outcome: {body}"
    );
    let task_id = body["task_id"].as_str().expect("task_id").to_string();
    let generation_after_first = desired_generation(&state, &vm_id).await;

    let (op_type, op_status, completed_at): (String, String, Option<String>) = sqlx::query_as(
        "SELECT operation_type, status, completed_at FROM operations WHERE operation_id = ?",
    )
    .bind(&task_id)
    .fetch_one(&state.pool)
    .await
    .expect("resize operation row");
    assert_eq!(op_type, "ResizeVm");
    assert_eq!(
        op_status, "Accepted",
        "accept must not mark the resize succeeded before the executor runs"
    );
    assert_eq!(completed_at, None);
    let operation_generation: i64 =
        sqlx::query_scalar("SELECT desired_generation FROM operations WHERE operation_id = ?")
            .bind(&task_id)
            .fetch_one(&state.pool)
            .await
            .expect("operation generation");
    assert_eq!(operation_generation, generation_after_first);

    // Retrying while the executor has not completed replays the recorded
    // Accepted outcome: no second row, no generation bump.
    let (status, body) = resize_vm(&state, &token, &vm_id, 4, 2048).await;
    assert_eq!(status, StatusCode::OK, "retry body: {body}");
    assert_eq!(body["task_id"].as_str(), Some(task_id.as_str()));
    assert_eq!(
        body["recorded_status"], "Accepted",
        "retry must disclose the still-nonterminal accepted state: {body}"
    );
    assert_eq!(
        desired_generation(&state, &vm_id).await,
        generation_after_first
    );
    let key = format!("resize-vm-{vm_id}-4-{}", 2048i64 * 1024 * 1024);
    assert_eq!(operation_rows(&state, &key).await, 1);

    // Once the executor completes the journaled operation, a retry replays
    // the terminal outcome without re-running the mutation.
    sqlx::query(
        "UPDATE operations SET status = 'Succeeded', \
         completed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE operation_id = ?",
    )
    .bind(&task_id)
    .execute(&state.pool)
    .await
    .expect("simulate executor completion");
    let (status, body) = resize_vm(&state, &token, &vm_id, 4, 2048).await;
    assert_eq!(status, StatusCode::OK, "completed retry body: {body}");
    assert_eq!(body["task_id"].as_str(), Some(task_id.as_str()));
    assert_eq!(body["recorded_status"], "Succeeded");
    assert_eq!(
        desired_generation(&state, &vm_id).await,
        generation_after_first
    );
    assert_eq!(operation_rows(&state, &key).await, 1);
}

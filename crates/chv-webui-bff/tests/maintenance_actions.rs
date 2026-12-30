#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    reason = "integration test code"
)]

//! #1210-A maintenance window read/mutation behavior and host-action
//! passthrough coverage at the BFF HTTP boundary.

use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::body::{to_bytes, Body};
use axum::http::{header, Request, StatusCode};
use chv_common::ManualClock;
use chv_controlplane_store::{
    AlertRepository, AlertRuleRepository, ApplyRunRepository, AuditLogRow, AuditOutboxRepository,
    BackupRepository, DesiredStateRepository, DriftReportRepository, EventRepository,
    ImageRepository, NetworkRepository, NodeRepository, NotificationOutboxRepository,
    ObservedStateRepository, OperationRepository, TopologyRepository,
};
use chv_webui_bff::audit::AuditOutboxTicket;
use chv_webui_bff::auth::Claims;
use chv_webui_bff::mutations::MutationService;
use chv_webui_bff::{AppState, BffError};
use serde_json::{json, Value};
use sqlx::sqlite::SqlitePoolOptions;
use time::macros::datetime;
use tower::ServiceExt;

fn now_t0() -> time::OffsetDateTime {
    datetime!(2026-12-24 10:00:00 UTC)
}

struct RecordingMutations {
    pool: chv_controlplane_store::StorePool,
    calls: Mutex<Vec<Value>>,
}

impl RecordingMutations {
    fn new(pool: chv_controlplane_store::StorePool) -> Self {
        Self {
            pool,
            calls: Mutex::new(Vec::new()),
        }
    }

    fn record(&self, value: Value) {
        self.calls.lock().unwrap().push(value);
    }

    fn calls(&self) -> Vec<Value> {
        self.calls.lock().unwrap().clone()
    }

    async fn commit_ticket(&self, audit: Option<&AuditOutboxTicket>) -> Result<(), BffError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE;")
            .await
            .map_err(|e| BffError::Internal(format!("begin: {e}")))?;
        sqlx::query("UPDATE users SET role = role WHERE user_id = 'u-admin'")
            .execute(&mut *tx)
            .await
            .map_err(|e| BffError::Internal(format!("state write: {e}")))?;
        chv_webui_bff::audit::commit_adopted_mutation(tx, audit).await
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
        _audit: Option<&AuditOutboxTicket>,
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

    async fn mutate_node_with_audit(
        &self,
        node_id: String,
        action: String,
        requested_by: String,
        audit: Option<&AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse, BffError> {
        self.record(json!({
            "kind": "mutate_node",
            "node_id": node_id,
            "action": action,
            "requested_by": requested_by,
        }));
        if action == "exit_maintenance" && node_id == "node-not-ready" {
            return Err(BffError::ClusterApi {
                status: 409,
                code: "NODE_NOT_SCHEDULABLE".into(),
                message: "node is not schedulable".into(),
            });
        }
        self.commit_ticket(audit).await?;
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse {
            accepted: true,
            task_id: format!("mutate-{node_id}-{action}"),
            node_id,
            summary: "node action accepted".into(),
        })
    }

    async fn drain_node_with_audit(
        &self,
        node_id: String,
        allow_workload_stop: bool,
        requested_by: String,
        audit: Option<&AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse, BffError> {
        self.record(json!({
            "kind": "drain_node",
            "node_id": node_id,
            "allow_workload_stop": allow_workload_stop,
            "requested_by": requested_by,
        }));
        if node_id == "node-blocked" && !allow_workload_stop {
            return Err(BffError::ClusterApi {
                status: 409,
                code: "DRAIN_BLOCKED".into(),
                message: "node still has workload(s) that may run".into(),
            });
        }
        self.commit_ticket(audit).await?;
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse {
            accepted: true,
            task_id: "drain-node".into(),
            node_id,
            summary: "drain accepted".into(),
        })
    }

    async fn enter_maintenance_with_audit(
        &self,
        node_id: String,
        reason: String,
        force: bool,
        requested_by: String,
        audit: Option<&AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse, BffError> {
        self.record(json!({
            "kind": "enter_maintenance",
            "node_id": node_id,
            "reason": reason,
            "force": force,
            "requested_by": requested_by,
        }));
        if force && reason.trim().is_empty() {
            return Err(BffError::BadRequest(
                "force entering maintenance requires a non-empty reason".into(),
            ));
        }
        if node_id == "node-blocked" && !force {
            return Err(BffError::ClusterApi {
                status: 409,
                code: "DRAIN_BLOCKED".into(),
                message: "node still has workload(s) that may run".into(),
            });
        }
        self.commit_ticket(audit).await?;
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse {
            accepted: true,
            task_id: "maintenance-node".into(),
            node_id,
            summary: "maintenance accepted".into(),
        })
    }

    async fn remove_node_with_audit(
        &self,
        node_id: String,
        allow_workload_stop: bool,
        reason: String,
        requested_by: String,
        audit: Option<&AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse, BffError> {
        self.record(json!({
            "kind": "remove_node",
            "node_id": node_id,
            "allow_workload_stop": allow_workload_stop,
            "reason": reason,
            "requested_by": requested_by,
        }));
        self.commit_ticket(audit).await?;
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse {
            accepted: true,
            task_id: "remove-node".into(),
            node_id,
            summary: "node removal accepted".into(),
        })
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
        _volume_id: String,
        _new_name: String,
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

struct TestState {
    state: AppState,
    clock: ManualClock,
    mutations: Arc<RecordingMutations>,
}

async fn build_state(t0: time::OffsetDateTime) -> TestState {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("connect in-memory sqlite");
    chv_controlplane_store::run_migrations(&pool, None)
        .await
        .expect("run migrations");
    chv_controlplane_store::test_util::seed_test_firmware_artifact(&pool).await;
    chv_controlplane_store::test_util::seed_test_users(&pool).await;

    let clock = ManualClock::new(t0);
    let mutations = Arc::new(RecordingMutations::new(pool.clone()));
    let state = AppState {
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
        mutations: mutations.clone(),
        jwt_secret: "test-secret".to_string(),
        console_jwt_secret: "test-console-secret".to_string(),
        console_ticket_signer: None,
        console_transport: None,
        console_legacy_direct_enabled: false,
        monitoring: None,
        monitoring_health: chv_webui_bff::MonitoringHealth::new(),
        agent_runtime_dir: std::path::PathBuf::from("/var/lib/chv/agent"),
        cache: chv_webui_bff::BffCache::new(5),
        clock: Arc::new(clock.clone()),
    };
    TestState {
        state,
        clock,
        mutations,
    }
}

fn token(state: &AppState, sub: &str, username: &str, role: &str) -> String {
    let exp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock")
        .as_secs()
        + 3600;
    let claims = Claims {
        sub: sub.to_string(),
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

fn post_json(path: &str, token: Option<&str>, body: Value) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    builder
        .body(Body::from(body.to_string()))
        .expect("build request")
}

async fn send(state: &AppState, request: Request<Body>) -> axum::response::Response {
    chv_webui_bff::bff_router(state.clone())
        .with_state(state.clone())
        .oneshot(request)
        .await
        .expect("router response")
}

async fn body_json(response: axum::response::Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("read response body");
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "response body was not JSON: {e}; body={}",
            String::from_utf8_lossy(&bytes)
        )
    });
    (status, json)
}

async fn audit_rows_for_path(state: &AppState, path: &str) -> Vec<AuditLogRow> {
    sqlx::query_as::<_, AuditLogRow>(
        "SELECT * FROM audit_log WHERE path = ? ORDER BY occurred_at_ms ASC, audit_id ASC",
    )
    .bind(path)
    .fetch_all(&state.pool)
    .await
    .expect("query audit rows")
}

async fn dispatch_outbox(state: &AppState) {
    let repo = AuditOutboxRepository::new(state.pool.clone());
    let now_ms = chv_common::now_unix_ms() + 1_000;
    let claimed = repo
        .claim_due(now_ms, 60_000, 128)
        .await
        .expect("claim due outbox rows");
    for row in claimed {
        assert!(repo
            .complete(&row.outbox_id, now_ms + 1)
            .await
            .expect("complete outbox row"));
    }
}

async fn scalar_count(state: &AppState, sql: &'static str) -> i64 {
    let (count,): (i64,) = sqlx::query_as(sql)
        .fetch_one(&state.pool)
        .await
        .expect("scalar count");
    count
}

async fn seed_node(state: &AppState, node_id: &str, display_name: &str) {
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'host', ?)")
        .bind(node_id)
        .bind(display_name)
        .execute(&state.pool)
        .await
        .expect("seed node");
}

async fn seed_removed_node(state: &AppState, node_id: &str) {
    seed_node(state, node_id, node_id).await;
    sqlx::query("UPDATE nodes SET removed_at = '2026-12-01T00:00:00Z' WHERE node_id = ?")
        .bind(node_id)
        .execute(&state.pool)
        .await
        .expect("mark node removed");
}

struct WindowSeed<'a> {
    id: &'a str,
    scope_kind: &'a str,
    scope_id: &'a str,
    status: &'a str,
    reason: &'a str,
    starts_at: &'a str,
    ends_at: &'a str,
    requested_by: Option<&'a str>,
    updated_by: Option<&'a str>,
    started_at: Option<&'a str>,
    ended_at: Option<&'a str>,
}

impl<'a> WindowSeed<'a> {
    fn basic(
        id: &'a str,
        scope_id: &'a str,
        status: &'a str,
        starts_at: &'a str,
        ends_at: &'a str,
    ) -> Self {
        Self {
            id,
            scope_kind: "node",
            scope_id,
            status,
            reason: "kernel upgrade",
            starts_at,
            ends_at,
            requested_by: Some("u-operator"),
            updated_by: Some("u-operator"),
            started_at: None,
            ended_at: None,
        }
    }
}

async fn seed_window(state: &AppState, window: WindowSeed<'_>) {
    sqlx::query(
        r#"
        INSERT INTO maintenance_windows (
            maintenance_window_id, scope_kind, scope_id, window_status,
            requested_by, updated_by, reason, starts_at, ends_at,
            started_at, ended_at, created_at, updated_at
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, '2026-12-20T00:00:00Z', '2026-12-20T00:00:00Z')
        "#,
    )
    .bind(window.id)
    .bind(window.scope_kind)
    .bind(window.scope_id)
    .bind(window.status)
    .bind(window.requested_by)
    .bind(window.updated_by)
    .bind(window.reason)
    .bind(window.starts_at)
    .bind(window.ends_at)
    .bind(window.started_at)
    .bind(window.ended_at)
    .execute(&state.pool)
    .await
    .expect("seed maintenance window");
}

#[tokio::test]
async fn read_projection_reports_stored_fields_derived_status_and_known_counts() {
    let fixture = build_state(now_t0()).await;
    let state = &fixture.state;
    seed_node(state, "node-live", "Live Host").await;
    seed_removed_node(state, "node-removed").await;

    seed_window(
        state,
        WindowSeed::basic(
            "w-sched",
            "node-live",
            "scheduled",
            "2026-12-24T11:00:00Z",
            "2026-12-24T12:00:00Z",
        ),
    )
    .await;
    seed_window(
        state,
        WindowSeed::basic(
            "w-active",
            "node-live",
            "scheduled",
            "2026-12-24T09:00:00Z",
            "2026-12-24T11:00:00Z",
        ),
    )
    .await;
    seed_window(
        state,
        WindowSeed::basic(
            "w-ended",
            "node-live",
            "scheduled",
            "2026-12-24T08:00:00Z",
            "2026-12-24T09:00:00Z",
        ),
    )
    .await;
    seed_window(
        state,
        WindowSeed {
            status: "cancelled",
            updated_by: Some("u-admin"),
            ended_at: Some("2026-12-24T09:30:00Z"),
            ..WindowSeed::basic(
                "w-cancelled",
                "node-live",
                "cancelled",
                "2026-12-24T09:00:00Z",
                "2026-12-24T11:00:00Z",
            )
        },
    )
    .await;
    seed_window(
        state,
        WindowSeed::basic(
            "w-completed",
            "node-live",
            "completed",
            "2026-12-24T09:00:00Z",
            "2026-12-24T11:00:00Z",
        ),
    )
    .await;
    seed_window(
        state,
        WindowSeed {
            scope_kind: "cluster",
            scope_id: "cluster-legacy",
            reason: "legacy cluster window",
            ..WindowSeed::basic(
                "w-legacy",
                "cluster-legacy",
                "active",
                "2026-12-24T09:00:00Z",
                "2026-12-24T11:00:00Z",
            )
        },
    )
    .await;
    seed_window(
        state,
        WindowSeed::basic(
            "w-removed",
            "node-removed",
            "scheduled",
            "2026-12-24T11:00:00Z",
            "2026-12-24T12:00:00Z",
        ),
    )
    .await;

    let viewer = token(state, "u-viewer", "viewer", "viewer");
    let (status, body) = body_json(
        send(
            state,
            post_json("/v1/maintenance", Some(&viewer), json!({})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let windows = body["windows"].as_array().expect("windows array");
    assert_eq!(windows.len(), 7, "terminal/ended rows stay visible");
    let by_id = |id: &str| {
        windows
            .iter()
            .find(|w| w["window_id"] == id)
            .unwrap_or_else(|| panic!("window {id} missing"))
    };

    let sched = by_id("w-sched");
    assert_eq!(sched["status"], "scheduled");
    assert_eq!(sched["scope_kind"], "node");
    assert_eq!(sched["scope_id"], "node-live");
    assert_eq!(sched["reason"], "kernel upgrade");
    assert_eq!(sched["name"], "kernel upgrade");
    assert_eq!(sched["cluster"], "", "must not relabel scope_id as cluster");
    assert_eq!(sched["requested_by"], "u-operator");
    assert_eq!(sched["updated_by"], "u-operator");
    assert_eq!(sched["start_time"], "2026-12-24T11:00:00Z");
    assert_eq!(sched["end_time"], "2026-12-24T12:00:00Z");
    assert_eq!(sched["created_at"], "2026-12-20T00:00:00Z");
    assert_eq!(sched["updated_at"], "2026-12-20T00:00:00Z");
    assert_eq!(sched["affected_nodes"], 1);
    assert_eq!(sched["affected_nodes_known"], true);

    assert_eq!(by_id("w-active")["status"], "active");
    assert_eq!(by_id("w-ended")["status"], "ended");
    assert_eq!(by_id("w-cancelled")["status"], "cancelled");
    assert_eq!(by_id("w-cancelled")["ended_at"], "2026-12-24T09:30:00Z");
    assert_eq!(by_id("w-completed")["status"], "completed");

    let legacy = by_id("w-legacy");
    assert_eq!(legacy["scope_kind"], "cluster");
    assert_eq!(legacy["scope_id"], "cluster-legacy");
    assert_eq!(legacy["reason"], "legacy cluster window");
    assert_eq!(legacy["cluster"], "");
    assert_eq!(legacy["affected_nodes"], Value::Null);
    assert_eq!(legacy["affected_nodes_known"], false);

    let removed = by_id("w-removed");
    assert_eq!(removed["affected_nodes"], 0);
    assert_eq!(removed["affected_nodes_known"], true);

    // Deterministic order: newest starts_at first, then id.
    let ids: Vec<&str> = windows
        .iter()
        .map(|w| w["window_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        vec![
            "w-removed",
            "w-sched",
            "w-active",
            "w-cancelled",
            "w-completed",
            "w-legacy",
            "w-ended"
        ]
    );

    // Advancing the clock changes only the derived projection; terminal rows
    // stay terminal and stored rows are never rewritten by reads.
    fixture.clock.set(datetime!(2026-12-25 00:00:00 UTC));
    let (status, body) = body_json(
        send(
            state,
            post_json("/v1/maintenance", Some(&viewer), json!({})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let windows = body["windows"].as_array().expect("windows array");
    let by_id = |id: &str| {
        windows
            .iter()
            .find(|w| w["window_id"] == id)
            .unwrap_or_else(|| panic!("window {id} missing"))
    };
    assert_eq!(by_id("w-sched")["status"], "ended");
    assert_eq!(by_id("w-active")["status"], "ended");
    assert_eq!(by_id("w-cancelled")["status"], "cancelled");
    assert_eq!(by_id("w-completed")["status"], "completed");
    assert_eq!(by_id("w-legacy")["status"], "ended");

    // Reading never mutates stored window status or host state.
    let stored: String = sqlx::query_scalar(
        "SELECT window_status FROM maintenance_windows WHERE maintenance_window_id = 'w-active'",
    )
    .fetch_one(&state.pool)
    .await
    .expect("stored status");
    assert_eq!(stored, "scheduled");
    assert_eq!(
        scalar_count(
            state,
            "SELECT COUNT(*) FROM node_desired_state WHERE node_id = 'node-live'"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn create_window_validates_authorizes_audits_and_only_inserts_window() {
    let fixture = build_state(now_t0()).await;
    let state = &fixture.state;
    seed_node(state, "node-a", "Host A").await;
    seed_removed_node(state, "node-removed").await;

    let viewer = token(state, "u-viewer", "viewer", "viewer");
    let operator = token(state, "u-ops", "ops", "operator");
    let admin = token(state, "u-admin", "admin", "admin");
    let valid = json!({
        "reason": "  kernel upgrade  ",
        "scope_kind": "node",
        "scope_id": "node-a",
        "starts_at": "2026-12-24T11:00:00Z",
        "ends_at": "2026-12-24T12:00:00Z"
    });

    // Viewer denied at the operator gate; denial is still audited.
    let (status, _) = body_json(
        send(
            state,
            post_json(
                "/v1/maintenance/windows/create",
                Some(&viewer),
                valid.clone(),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let denied = audit_rows_for_path(state, "/v1/maintenance/windows/create").await;
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0].action, "maintenance_window.create");
    assert_eq!(
        denied[0].resource_kind.as_deref(),
        Some("maintenance_window")
    );
    assert_eq!(denied[0].actor_username, "viewer");
    assert_eq!(denied[0].outcome, "denied");
    assert_eq!(denied[0].status_code, 403);
    assert_eq!(
        scalar_count(state, "SELECT COUNT(*) FROM maintenance_windows").await,
        0
    );

    // Operator creates a scheduled window.
    let (status, created) = body_json(
        send(
            state,
            post_json(
                "/v1/maintenance/windows/create",
                Some(&operator),
                valid.clone(),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "response: {created}");
    assert_eq!(created["accepted"], true);
    let window = &created["window"];
    let window_id = window["window_id"].as_str().expect("window id").to_string();
    assert_eq!(window["status"], "scheduled");
    assert_eq!(window["scope_kind"], "node");
    assert_eq!(window["scope_id"], "node-a");
    assert_eq!(window["reason"], "kernel upgrade");
    assert_eq!(window["requested_by"], "u-ops");
    assert_eq!(window["updated_by"], "u-ops");
    assert_eq!(window["start_time"], "2026-12-24T11:00:00Z");
    assert_eq!(window["end_time"], "2026-12-24T12:00:00Z");
    assert_eq!(window["created_at"], "2026-12-24T10:00:00Z");
    assert_eq!(window["updated_at"], "2026-12-24T10:00:00Z");
    assert_eq!(window["affected_nodes"], 1);
    assert_eq!(window["affected_nodes_known"], true);
    assert!(created["audit_id"].is_string());

    let row: (
        String,
        String,
        String,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        r#"SELECT scope_kind, scope_id, window_status, requested_by, updated_by, reason,
                      started_at, ended_at
               FROM maintenance_windows WHERE maintenance_window_id = ?"#,
    )
    .bind(&window_id)
    .fetch_one(&state.pool)
    .await
    .expect("stored window");
    assert_eq!(row.0, "node");
    assert_eq!(row.1, "node-a");
    assert_eq!(row.2, "scheduled");
    assert_eq!(row.3, "u-ops");
    assert_eq!(row.4, "u-ops");
    assert_eq!(row.5, "kernel upgrade");
    assert_eq!(row.6, None);
    assert_eq!(row.7, None);

    // Adopted mutation wrote one pending outbox row, no direct row yet.
    assert_eq!(
        scalar_count(
            state,
            "SELECT COUNT(*) FROM audit_outbox WHERE status = 'pending'"
        )
        .await,
        1
    );
    let direct = audit_rows_for_path(state, "/v1/maintenance/windows/create").await;
    assert_eq!(direct.len(), 1, "only the earlier viewer denial is direct");
    dispatch_outbox(state).await;
    let rows = audit_rows_for_path(state, "/v1/maintenance/windows/create").await;
    let success = rows
        .iter()
        .find(|row| row.outcome == "success")
        .expect("success audit row");
    assert_eq!(success.action, "maintenance_window.create");
    assert_eq!(success.resource_kind.as_deref(), Some("maintenance_window"));
    assert_eq!(success.resource_id.as_deref(), Some(window_id.as_str()));
    assert_eq!(success.actor_username, "ops");
    assert_eq!(success.actor_role, "operator");
    assert_eq!(success.status_code, 200);

    // Immediate window (starts in past, ends future) derives active from clock
    // while stored status remains scheduled.
    let immediate = json!({
        "reason": "urgent swap",
        "scope_kind": "node",
        "scope_id": "node-a",
        "starts_at": "2026-12-24T09:00:00Z",
        "ends_at": "2026-12-24T11:00:00Z"
    });
    let (status, response) = body_json(
        send(
            state,
            post_json("/v1/maintenance/windows/create", Some(&admin), immediate),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "response: {response}");
    assert_eq!(response["window"]["status"], "active");
    assert_eq!(response["window"]["requested_by"], "u-admin");
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT window_status FROM maintenance_windows WHERE maintenance_window_id = ?"
        )
        .bind(response["window"]["window_id"].as_str().unwrap())
        .fetch_one(&state.pool)
        .await
        .expect("stored immediate window"),
        "scheduled"
    );

    // Offset timestamps normalize to UTC seconds.
    let offset_body = json!({
        "reason": "offset window",
        "scope_kind": "node",
        "scope_id": "node-a",
        "starts_at": "2026-12-24T13:00:00+02:00",
        "ends_at": "2026-12-24T15:00:00+02:00"
    });
    let (status, response) = body_json(
        send(
            state,
            post_json(
                "/v1/maintenance/windows/create",
                Some(&operator),
                offset_body,
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "response: {response}");
    assert_eq!(response["window"]["start_time"], "2026-12-24T11:00:00Z");
    assert_eq!(response["window"]["end_time"], "2026-12-24T13:00:00Z");

    // No node/operation/VM state was touched by window creation.
    assert_eq!(
        scalar_count(state, "SELECT COUNT(*) FROM node_desired_state").await,
        0
    );
    assert_eq!(
        scalar_count(state, "SELECT COUNT(*) FROM node_observed_state").await,
        0
    );
    assert_eq!(
        scalar_count(state, "SELECT COUNT(*) FROM operations").await,
        0
    );
    assert_eq!(scalar_count(state, "SELECT COUNT(*) FROM vms").await, 0);

    // Validation failures leave no extra window rows.
    let windows_before = scalar_count(state, "SELECT COUNT(*) FROM maintenance_windows").await;
    let too_long = "x".repeat(1025);
    let invalid_cases = vec![
        (
            json!({"reason":"   ","scope_kind":"node","scope_id":"node-a","starts_at":"2026-12-24T11:00:00Z","ends_at":"2026-12-24T12:00:00Z"}),
            StatusCode::BAD_REQUEST,
            None,
        ),
        (
            json!({"reason":too_long,"scope_kind":"node","scope_id":"node-a","starts_at":"2026-12-24T11:00:00Z","ends_at":"2026-12-24T12:00:00Z"}),
            StatusCode::BAD_REQUEST,
            None,
        ),
        (
            json!({"reason":"x","scope_kind":"cluster","scope_id":"node-a","starts_at":"2026-12-24T11:00:00Z","ends_at":"2026-12-24T12:00:00Z"}),
            StatusCode::BAD_REQUEST,
            None,
        ),
        (
            json!({"reason":"x","scope_kind":"node","scope_id":"missing-node","starts_at":"2026-12-24T11:00:00Z","ends_at":"2026-12-24T12:00:00Z"}),
            StatusCode::NOT_FOUND,
            None,
        ),
        (
            json!({"reason":"x","scope_kind":"node","scope_id":"node-removed","starts_at":"2026-12-24T11:00:00Z","ends_at":"2026-12-24T12:00:00Z"}),
            StatusCode::NOT_FOUND,
            None,
        ),
        (
            json!({"reason":"x","scope_kind":"node","scope_id":"node-a","starts_at":"not-a-time","ends_at":"2026-12-24T12:00:00Z"}),
            StatusCode::BAD_REQUEST,
            None,
        ),
        (
            json!({"reason":"x","scope_kind":"node","scope_id":"node-a","starts_at":"2026-12-24T12:00:00Z","ends_at":"2026-12-24T12:00:00Z"}),
            StatusCode::BAD_REQUEST,
            Some("WINDOW_TIME_RANGE"),
        ),
        (
            json!({"reason":"x","scope_kind":"node","scope_id":"node-a","starts_at":"2026-12-24T13:00:00Z","ends_at":"2026-12-24T12:00:00Z"}),
            StatusCode::BAD_REQUEST,
            Some("WINDOW_TIME_RANGE"),
        ),
        (
            json!({"reason":"x","scope_kind":"node","scope_id":"node-a","starts_at":"2026-12-24T08:00:00Z","ends_at":"2026-12-24T09:00:00Z"}),
            StatusCode::CONFLICT,
            Some("WINDOW_IN_PAST"),
        ),
    ];
    for (body, expected_status, expected_code) in invalid_cases {
        let (status, response) = body_json(
            send(
                state,
                post_json(
                    "/v1/maintenance/windows/create",
                    Some(&operator),
                    body.clone(),
                ),
            )
            .await,
        )
        .await;
        assert_eq!(status, expected_status, "body={body} response={response}");
        if let Some(code) = expected_code {
            assert_eq!(response["code"], code, "body={body} response={response}");
        }
    }
    assert_eq!(
        scalar_count(state, "SELECT COUNT(*) FROM maintenance_windows").await,
        windows_before
    );
}

#[tokio::test]
async fn cancel_window_only_transitions_non_terminal_rows_and_audits() {
    let fixture = build_state(now_t0()).await;
    let state = &fixture.state;
    seed_node(state, "node-a", "Host A").await;
    seed_window(
        state,
        WindowSeed::basic(
            "w-sched",
            "node-a",
            "scheduled",
            "2026-12-24T11:00:00Z",
            "2026-12-24T12:00:00Z",
        ),
    )
    .await;
    seed_window(
        state,
        WindowSeed::basic(
            "w-active",
            "node-a",
            "scheduled",
            "2026-12-24T09:00:00Z",
            "2026-12-24T11:00:00Z",
        ),
    )
    .await;
    seed_window(
        state,
        WindowSeed {
            ended_at: Some("2026-12-24T08:30:00Z"),
            updated_by: Some("u-admin"),
            ..WindowSeed::basic(
                "w-completed",
                "node-a",
                "completed",
                "2026-12-24T07:00:00Z",
                "2026-12-24T08:00:00Z",
            )
        },
    )
    .await;
    seed_window(
        state,
        WindowSeed {
            ended_at: Some("2026-12-24T08:30:00Z"),
            updated_by: Some("u-admin"),
            ..WindowSeed::basic(
                "w-cancelled",
                "node-a",
                "cancelled",
                "2026-12-24T07:00:00Z",
                "2026-12-24T08:00:00Z",
            )
        },
    )
    .await;
    // Seed host state that cancellation must not touch.
    sqlx::query(
        "INSERT INTO node_desired_state \
         (node_id, desired_generation, desired_state, requested_at, updated_at, scheduling_paused) \
         VALUES ('node-a', 2, 'Maintenance', '2026-12-24T09:00:00Z', '2026-12-24T09:00:00Z', 1)",
    )
    .execute(&state.pool)
    .await
    .expect("seed desired state");
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status) \
         VALUES ('op-1', 'op-1', 'node', 'node-a', 'EnterMaintenance', 'Running')",
    )
    .execute(&state.pool)
    .await
    .expect("seed operation");
    sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-1', 'node-a', 'vm-1')")
        .execute(&state.pool)
        .await
        .expect("seed vm");

    let viewer = token(state, "u-viewer", "viewer", "viewer");
    let operator = token(state, "u-ops", "ops", "operator");
    let admin = token(state, "u-admin", "admin", "admin");

    let (status, _) = body_json(
        send(
            state,
            post_json(
                "/v1/maintenance/windows/cancel",
                Some(&viewer),
                json!({"window_id": "w-sched"}),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let denied = audit_rows_for_path(state, "/v1/maintenance/windows/cancel").await;
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0].action, "maintenance_window.cancel");
    assert_eq!(
        denied[0].resource_kind.as_deref(),
        Some("maintenance_window")
    );
    assert_eq!(denied[0].outcome, "denied");
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT window_status FROM maintenance_windows WHERE maintenance_window_id = 'w-sched'"
        )
        .fetch_one(&state.pool)
        .await
        .expect("stored status"),
        "scheduled"
    );

    // Operator cancels scheduled; admin cancels active.
    for (window_id, token_value) in [("w-sched", &operator), ("w-active", &admin)] {
        let (status, response) = body_json(
            send(
                state,
                post_json(
                    "/v1/maintenance/windows/cancel",
                    Some(token_value),
                    json!({"window_id": window_id}),
                ),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "response: {response}");
        assert_eq!(response["accepted"], true);
        assert_eq!(response["window"]["window_id"], window_id);
        assert_eq!(response["window"]["status"], "cancelled");
        assert_eq!(response["window"]["ended_at"], "2026-12-24T10:00:00Z");
        assert_eq!(response["window"]["updated_at"], "2026-12-24T10:00:00Z");
        let stored: (
            String,
            Option<String>,
            String,
            Option<String>,
            Option<String>,
        ) = sqlx::query_as(
            "SELECT window_status, updated_by, reason, ended_at, requested_by \
             FROM maintenance_windows WHERE maintenance_window_id = ?",
        )
        .bind(window_id)
        .fetch_one(&state.pool)
        .await
        .expect("stored cancelled window");
        assert_eq!(stored.0, "cancelled");
        assert!(matches!(
            stored.1.as_deref(),
            Some("u-ops") | Some("u-admin")
        ));
        assert_eq!(stored.2, "kernel upgrade");
        assert_eq!(stored.3.as_deref(), Some("2026-12-24T10:00:00Z"));
        assert_eq!(stored.4.as_deref(), Some("u-operator"));
    }

    // Unknown id is 404.
    let (status, response) = body_json(
        send(
            state,
            post_json(
                "/v1/maintenance/windows/cancel",
                Some(&operator),
                json!({"window_id": "missing-window"}),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "response: {response}");

    // Terminal rows are typed 409 and unchanged.
    for window_id in ["w-completed", "w-cancelled"] {
        let (status, response) = body_json(
            send(
                state,
                post_json(
                    "/v1/maintenance/windows/cancel",
                    Some(&operator),
                    json!({"window_id": window_id}),
                ),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "response: {response}");
        assert_eq!(response["code"], "WINDOW_NOT_CANCELLABLE");
        let stored: (String, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT window_status, updated_by, ended_at \
             FROM maintenance_windows WHERE maintenance_window_id = ?",
        )
        .bind(window_id)
        .fetch_one(&state.pool)
        .await
        .expect("terminal window row");
        assert_eq!(stored.0, window_id.strip_prefix("w-").unwrap());
        assert_eq!(stored.1.as_deref(), Some("u-admin"));
        assert_eq!(stored.2.as_deref(), Some("2026-12-24T08:30:00Z"));
    }

    // Cancellation never touched hosts, operations, or instances.
    let desired: (String, i64) = sqlx::query_as(
        "SELECT desired_state, scheduling_paused FROM node_desired_state WHERE node_id = 'node-a'",
    )
    .fetch_one(&state.pool)
    .await
    .expect("desired state unchanged");
    assert_eq!(desired.0, "Maintenance");
    assert_eq!(desired.1, 1);
    assert_eq!(
        scalar_count(state, "SELECT COUNT(*) FROM operations").await,
        1
    );
    assert_eq!(scalar_count(state, "SELECT COUNT(*) FROM vms").await, 1);

    // Successful cancellations adopted the audit ticket; dispatch proves rows.
    dispatch_outbox(state).await;
    let rows = audit_rows_for_path(state, "/v1/maintenance/windows/cancel").await;
    let success_rows: Vec<_> = rows.iter().filter(|row| row.outcome == "success").collect();
    assert_eq!(success_rows.len(), 2);
    for row in success_rows {
        assert_eq!(row.action, "maintenance_window.cancel");
        assert_eq!(row.resource_kind.as_deref(), Some("maintenance_window"));
        assert!(matches!(
            row.resource_id.as_deref(),
            Some("w-sched") | Some("w-active")
        ));
        assert_eq!(row.status_code, 200);
    }
}

#[tokio::test]
async fn host_action_passthrough_routes_carry_dialog_options_and_audit() {
    let fixture = build_state(now_t0()).await;
    let state = &fixture.state;
    let operator = token(state, "u-op", "operator", "operator");
    let admin = token(state, "u-admin", "admin", "admin");

    // Enter maintenance carries trimmed reason and force exactly.
    let (status, response) = body_json(
        send(
            state,
            post_json(
                "/v1/nodes/mutate",
                Some(&operator),
                json!({
                    "node_id": "node-a",
                    "action": "enter_maintenance",
                    "force": true,
                    "reason": "  kernel upgrade  "
                }),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "response: {response}");
    assert_eq!(response["accepted"], true);

    // Drain carries the explicit workload stop opt-in (both values).
    for (node_id, allow) in [("node-a", true), ("node-a", false)] {
        let (status, _) = body_json(
            send(
                state,
                post_json(
                    "/v1/nodes/mutate",
                    Some(&operator),
                    json!({
                        "node_id": node_id,
                        "action": "drain",
                        "allow_workload_stop": allow
                    }),
                ),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    // Exit/pause/resume route through the generic node mutation wrapper.
    for action in ["exit_maintenance", "pause_scheduling", "resume_scheduling"] {
        let (status, _) = body_json(
            send(
                state,
                post_json(
                    "/v1/nodes/mutate",
                    Some(&operator),
                    json!({"node_id": "node-a", "action": action}),
                ),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "action={action}");
    }

    // Operator cannot remove; no call reaches the mutation service.
    let (status, _) = body_json(
        send(
            state,
            post_json(
                "/v1/nodes/mutate",
                Some(&operator),
                json!({"node_id": "node-a", "action": "remove", "reason": "retired"}),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Admin remove carries reason and workload-stop opt-in.
    let (status, _) = body_json(
        send(
            state,
            post_json(
                "/v1/nodes/mutate",
                Some(&admin),
                json!({
                    "node_id": "node-a",
                    "action": "remove",
                    "reason": "  retired ",
                    "allow_workload_stop": true
                }),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Blocked drain surfaces the typed 409 contract error.
    let (status, blocked) = body_json(
        send(
            state,
            post_json(
                "/v1/nodes/mutate",
                Some(&operator),
                json!({"node_id": "node-blocked", "action": "drain"}),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(blocked["code"], "DRAIN_BLOCKED");

    // Exit without fresh evidence surfaces NODE_NOT_SCHEDULABLE.
    let (status, not_ready) = body_json(
        send(
            state,
            post_json(
                "/v1/nodes/mutate",
                Some(&operator),
                json!({"node_id": "node-not-ready", "action": "exit_maintenance"}),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(not_ready["code"], "NODE_NOT_SCHEDULABLE");

    let calls = fixture.mutations.calls();
    assert_eq!(
        calls[0],
        json!({
            "kind": "enter_maintenance",
            "node_id": "node-a",
            "reason": "kernel upgrade",
            "force": true,
            "requested_by": "u-op"
        })
    );
    assert_eq!(
        calls[1],
        json!({
            "kind": "drain_node",
            "node_id": "node-a",
            "allow_workload_stop": true,
            "requested_by": "u-op"
        })
    );
    assert_eq!(
        calls[2],
        json!({
            "kind": "drain_node",
            "node_id": "node-a",
            "allow_workload_stop": false,
            "requested_by": "u-op"
        })
    );
    assert_eq!(
        calls[3],
        json!({
            "kind": "mutate_node",
            "node_id": "node-a",
            "action": "exit_maintenance",
            "requested_by": "u-op"
        })
    );
    assert_eq!(calls[4]["action"], "pause_scheduling");
    assert_eq!(calls[5]["action"], "resume_scheduling");
    assert_eq!(
        calls[6],
        json!({
            "kind": "remove_node",
            "node_id": "node-a",
            "allow_workload_stop": true,
            "reason": "retired",
            "requested_by": "u-admin"
        })
    );
    assert_eq!(calls[7]["kind"], "drain_node");
    assert_eq!(calls[8]["kind"], "mutate_node");
    assert_eq!(calls.len(), 9, "operator removal must not dispatch");

    // Successful node actions are audited with full actor/status context.
    dispatch_outbox(state).await;
    let rows = audit_rows_for_path(state, "/v1/nodes/mutate").await;
    let success_rows: Vec<_> = rows.iter().filter(|row| row.outcome == "success").collect();
    assert_eq!(success_rows.len(), 7);
    for row in success_rows {
        assert_eq!(row.action, "node.mutate");
        assert_eq!(row.resource_kind.as_deref(), Some("node"));
        assert_eq!(row.resource_id.as_deref(), Some("node-a"));
        assert_eq!(row.status_code, 200);
    }
    assert!(rows
        .iter()
        .any(|row| row.outcome == "failed" && row.resource_id.as_deref() == Some("node-blocked")));
    assert!(
        rows.iter()
            .any(|row| row.outcome == "failed"
                && row.resource_id.as_deref() == Some("node-not-ready"))
    );
}

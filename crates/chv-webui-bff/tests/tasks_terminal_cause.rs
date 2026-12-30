#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! Integration tests for the #502 terminal-failure-cause surfacing —
//! `error_code`/`error_message` on every BFF response that carries
//! operation status.
//!
//! The fast-fail work (#498, #500) journals a genuine diagnostic to
//! `operations` on terminal failure (`error_code` ∈
//! {UNSUPPORTED_BY_AGENT, DISPATCH_FAILED, AGENT_REJECTED,
//! MIGRATION_FAILED, ...} plus the agents' verbatim refusal text in
//! `error_message`), but no BFF endpoint surfaced those columns — an
//! operator watching a failed op saw a bare `Failed` everywhere and
//! needed DB access or a log grep for the cause. The maintainer
//! adopted Option 1 (issue #502, 2026-10-06): surface the fields.
//!
//! These tests pin the contract on every operation-carrying arm:
//!
//! - `POST /v1/tasks` (list items) and `POST /v1/tasks/get` (detail) —
//!   the tasks endpoints;
//! - `GET /v1/tasks/stream` (the SSE items);
//! - the per-resource recent-task listings (`volumes/get`, `nodes/get`,
//!   `vms/get`) and `POST /v1/overview`'s recent-tasks panel.
//!
//! The pass-through discipline, pinned per arm: a FAILED op with a
//! recorded cause surfaces `error_code`/`error_message` verbatim; a
//! SUCCEEDED (or RUNNING) op surfaces both as NULL; a terminal op with
//! NO recorded cause surfaces NULL — never a fabricated placeholder
//! like `"UNKNOWN"`.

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
use tokio_stream::StreamExt as _;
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
        monitoring: None,
        monitoring_health: chv_webui_bff::MonitoringHealth::new(),
        agent_runtime_dir: std::path::PathBuf::from("/var/lib/chv/agent"),
        cache: chv_webui_bff::BffCache::new(5),
        clock: Arc::new(SystemClock),
    }
}

/// Seed an operator and return a usable JWT bearer token.
async fn seed_jwt(state: &AppState) -> String {
    sqlx::query(
        "INSERT INTO users (user_id, username, password_hash, role, must_change_password) \
         VALUES ('u-ops', 'ops', 'x', 'operator', 0)",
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
        sub: "u-ops".to_string(),
        username: "ops".to_string(),
        role: "operator".to_string(),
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

/// Seed one operation row. `cause` is the `(error_code, error_message)`
/// pair bound verbatim (None journals NULL) — the pass-through under
/// test.
async fn seed_operation(
    state: &AppState,
    operation_id: &str,
    resource_kind: &str,
    resource_id: &str,
    operation_type: &str,
    status: &str,
    cause: Option<(&str, &str)>,
) {
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
          requested_by, error_code, error_message, requested_at, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, 'u-ops', ?, ?, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .bind(operation_id)
    .bind(format!("terminal-cause-{operation_id}"))
    .bind(resource_kind)
    .bind(resource_id)
    .bind(operation_type)
    .bind(status)
    .bind(cause.map(|(code, _)| code))
    .bind(cause.map(|(_, message)| message))
    .execute(&state.pool)
    .await
    .expect("seed operation");
}

/// The #498/#500 fast-fail shape the surfacing exists for: a terminal
/// `Failed` row carrying `UNSUPPORTED_BY_AGENT` plus the agent's own
/// refusal text.
const REFUSAL_TEXT: &str = "snapshot_volume is unsupported in core-managed mode";

async fn post_json(
    state: AppState,
    path: &str,
    token: Option<&str>,
    body: &str,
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

/// The shared per-row assertions: a failed op with a recorded cause
/// surfaces it verbatim; non-terminal/succeeded ops and cause-less
/// terminal ops surface NULL — never a fabricated placeholder.
fn assert_cause_surfaced(item: &serde_json::Value) {
    assert_eq!(item["error_code"].as_str(), Some("UNSUPPORTED_BY_AGENT"));
    assert_eq!(item["error_message"].as_str(), Some(REFUSAL_TEXT));
}

fn assert_no_cause(item: &serde_json::Value, operation_id: &str) {
    assert!(
        item.get("error_code").is_some() && item["error_code"].is_null(),
        "{operation_id}: error_code key must be present and NULL, not absent or fabricated"
    );
    assert!(
        item.get("error_message").is_some() && item["error_message"].is_null(),
        "{operation_id}: error_message key must be present and NULL, not absent or fabricated"
    );
}

#[tokio::test]
async fn tasks_list_surfaces_the_terminal_cause() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    // The three shapes the pass-through must distinguish:
    // - a terminal Failed row WITH the recorded fast-fail diagnostic;
    // - a Succeeded row (the columns are NULL);
    // - a terminal Failed row with NO recorded cause (older writer) —
    //   the fields surface NULL, never "UNKNOWN" or any placeholder.
    seed_operation(
        &state,
        "op-failed",
        "vm",
        "vm-1",
        "SnapshotVm",
        "Failed",
        Some(("UNSUPPORTED_BY_AGENT", REFUSAL_TEXT)),
    )
    .await;
    seed_operation(&state, "op-ok", "vm", "vm-1", "CreateVm", "Succeeded", None).await;
    seed_operation(
        &state,
        "op-failed-no-cause",
        "vm",
        "vm-1",
        "DeleteVm",
        "Failed",
        None,
    )
    .await;

    let (status, body) = post_json(state, "/v1/tasks", Some(&token), "{}").await;
    assert_eq!(status, StatusCode::OK);
    let items = body["items"].as_array().expect("items array");
    assert_eq!(items.len(), 3);

    let by_id = |id: &str| {
        items
            .iter()
            .find(|i| i["task_id"].as_str() == Some(id))
            .unwrap_or_else(|| panic!("item {id} missing"))
    };
    assert_cause_surfaced(by_id("op-failed"));
    assert_no_cause(by_id("op-ok"), "op-ok");
    assert_no_cause(by_id("op-failed-no-cause"), "op-failed-no-cause");
    // A non-terminal row (the list's `active` window member) surfaces
    // neither field either — the running op has nothing recorded.
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_operation(
        &state,
        "op-running",
        "vm",
        "vm-1",
        "CreateVm",
        "Running",
        None,
    )
    .await;
    let (status, body) = post_json(state, "/v1/tasks", Some(&token), "{}").await;
    assert_eq!(status, StatusCode::OK);
    let item = &body["items"][0];
    assert_eq!(item["task_id"].as_str(), Some("op-running"));
    assert_no_cause(item, "op-running");
}

#[tokio::test]
async fn tasks_list_terminal_within_filters_recent_terminal_operations_only() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;

    // Recent terminal row: included.
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
          requested_by, requested_at, created_at, updated_at, completed_at) \
         VALUES ('op-recent-terminal', 'recent-terminal-op', 'vm', 'vm-1', 'CreateVm', 'Succeeded', \
                 'u-ops', \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-10 seconds'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-10 seconds'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-10 seconds'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-10 seconds'))",
    )
    .execute(&state.pool)
    .await
    .expect("seed recent terminal operation");

    // Old terminal row: excluded by the 60s completion window.
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
          requested_by, requested_at, created_at, updated_at, completed_at) \
         VALUES ('op-old-terminal-window', 'old-terminal-window-op', 'vm', 'vm-1', 'CreateVm', 'Succeeded', \
                 'u-ops', \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-120 seconds'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-120 seconds'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-120 seconds'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-120 seconds'))",
    )
    .execute(&state.pool)
    .await
    .expect("seed old terminal operation");

    // Recent and old non-terminal rows: excluded even when recently updated.
    for (operation_id, offset) in [
        ("op-recent-nonterminal-window", "-5 seconds"),
        ("op-old-nonterminal-window", "-120 seconds"),
    ] {
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              requested_by, requested_at, created_at, updated_at) \
             VALUES (?, ?, 'vm', 'vm-1', 'MigrateVm', 'Running', 'u-ops', \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now', ?), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now', ?), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now', ?))",
        )
        .bind(operation_id)
        .bind(format!("window-{operation_id}"))
        .bind(offset)
        .bind(offset)
        .bind(offset)
        .execute(&state.pool)
        .await
        .expect("seed non-terminal operation");
    }

    let (status, body) = post_json(
        state.clone(),
        "/v1/tasks",
        Some(&token),
        r#"{"sort":{"field":"finished_unix_ms","direction":"desc"},"filters":{"terminal_within":"60s"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["filters"]["applied"]["terminal_within"], "60s");
    assert_eq!(
        body["items"][0]["event_unix_ms"], body["items"][0]["finished_unix_ms"],
        "list event_unix_ms must use the completion/update/request timestamp chain"
    );
    let ids: Vec<&str> = body["items"]
        .as_array()
        .expect("items array")
        .iter()
        .filter_map(|item| item["task_id"].as_str())
        .collect();
    assert_eq!(
        ids,
        vec!["op-recent-terminal"],
        "only recent terminal operations may surface: {body}"
    );

    // The alias and bound duration parsing are canonicalized.
    let (status, alias_body) = post_json(
        state.clone(),
        "/v1/tasks",
        Some(&token),
        r#"{"filters":{"terminalwithin":" 30S "}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{alias_body}");
    assert_eq!(alias_body["filters"]["applied"]["terminal_within"], "30s");

    for malformed in ["", "abc", "0s", "-5s", "86401s", "60ms"] {
        let payload = serde_json::json!({"filters": {"terminal_within": malformed}});
        let (status, error_body) = post_json(
            state.clone(),
            "/v1/tasks",
            Some(&token),
            &payload.to_string(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "terminal_within {malformed:?} should be rejected: {error_body}"
        );
        assert_eq!(error_body["code"], "BAD_REQUEST");
        let message = error_body["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("terminal_within") && message.contains("60s"),
            "error must name the filter and expected example: {error_body}"
        );
    }
}

#[tokio::test]
async fn tasks_get_surfaces_the_terminal_cause() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_operation(
        &state,
        "op-failed",
        "vm",
        "vm-1",
        "SnapshotVm",
        "Failed",
        Some(("AGENT_REJECTED", "agent refused: volume is attached")),
    )
    .await;
    seed_operation(&state, "op-ok", "vm", "vm-1", "CreateVm", "Succeeded", None).await;

    let (status, body) = post_json(
        state,
        "/v1/tasks/get",
        Some(&token),
        r#"{"task_id":"op-failed"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let detail = &body["detail"];
    assert_eq!(detail["status"], "Failed");
    assert_eq!(detail["error_code"].as_str(), Some("AGENT_REJECTED"));
    assert_eq!(
        detail["error_message"].as_str(),
        Some("agent refused: volume is attached")
    );

    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_operation(&state, "op-ok", "vm", "vm-1", "CreateVm", "Succeeded", None).await;
    let (status, body) = post_json(
        state,
        "/v1/tasks/get",
        Some(&token),
        r#"{"task_id":"op-ok"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_cause(&body["detail"], "op-ok");
}

/// `GET /v1/tasks/stream` (SSE) — the first data frame carries the
/// same two keys on the same pass-through discipline. The stream's
/// window is the last 30 seconds, so the seeded row uses `now`.
#[tokio::test]
async fn tasks_stream_surfaces_the_terminal_cause() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
          requested_by, error_code, error_message, requested_at, created_at, updated_at) \
         VALUES ('op-sse', 'terminal-cause-op-sse', 'vm', 'vm-1', 'SnapshotVm', 'Failed', 'u-ops', \
                 'UNSUPPORTED_BY_AGENT', ?, \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(REFUSAL_TEXT)
    .execute(&state.pool)
    .await
    .expect("seed sse operation");

    let app = chv_webui_bff::bff_router(state.clone()).with_state(state);
    let req = Request::builder()
        .method("GET")
        .uri("/v1/tasks/stream")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // The tick interval's first fire is immediate, so the first data
    // frame is available without waiting a full tick.
    let mut stream = resp.into_body().into_data_stream();
    let frame = tokio::time::timeout(std::time::Duration::from_secs(15), stream.next())
        .await
        .expect("first SSE frame within 15s")
        .expect("stream produced a frame")
        .expect("frame is bytes");
    let text = String::from_utf8(frame.to_vec()).expect("utf8 frame");
    let payload = text
        .trim_start_matches("data:")
        .trim()
        .split('\n')
        .find_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .expect("first frame parses as a data payload");
    let item = &payload["items"][0];
    assert_eq!(item["task_id"].as_str(), Some("op-sse"));
    assert_cause_surfaced(item);
}

/// Read SSE events until the next JSON data payload arrives.
async fn next_sse_items<S, E>(stream: &mut S, buffer: &mut String) -> serde_json::Value
where
    S: tokio_stream::Stream<Item = Result<axum::body::Bytes, E>> + Unpin,
    E: std::fmt::Debug,
{
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        while let Some(index) = buffer.find("\n\n") {
            let frame: String = buffer.drain(..index + 2).collect();
            let payload = frame
                .lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .map(str::trim)
                .find_map(|data| serde_json::from_str::<serde_json::Value>(data).ok());
            if let Some(payload) = payload {
                return payload;
            }
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for an SSE data frame"
        );
        let chunk = tokio::time::timeout(remaining, stream.next())
            .await
            .expect("SSE data frame within 15s")
            .expect("stream produced a frame")
            .expect("frame is bytes");
        buffer.push_str(std::str::from_utf8(&chunk).expect("utf8 chunk"));
    }
}

/// A long-running operation whose request/update are older than the 30-second
/// recent-activity window must still be streamed while non-terminal; after it
/// transitions to a terminal status its updated_at enters the window and the
/// terminal frame is delivered. Even when 100 old stuck non-terminal rows
/// remain eligible, recency-of-update ordering keeps the target visible in the
/// first frame and its terminal transition in the next frame. An old terminal
/// operation stays excluded.
#[tokio::test]
async fn tasks_stream_keeps_long_running_operations_until_terminal() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;

    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
          requested_by, requested_at, created_at, updated_at) \
         VALUES ('op-long-running', 'long-running-op', 'vm', 'vm-1', 'MigrateVm', 'Running', \
                 'u-ops', \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-50 seconds'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-50 seconds'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-40 seconds'))",
    )
    .execute(&state.pool)
    .await
    .expect("seed long-running operation");

    // Enough old stuck non-terminal rows to fill the LIMIT 100 window on their
    // own. Recency-of-update ordering must not let them starve the target.
    for i in 0..100 {
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              requested_by, requested_at, created_at, updated_at) \
             VALUES (?, ?, 'vm', 'vm-1', 'CreateVm', 'Running', 'u-ops', \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now','-60 seconds'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now','-60 seconds'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now','-60 seconds'))",
        )
        .bind(format!("op-stuck-{i:03}"))
        .bind(format!("stuck-op-{i:03}"))
        .execute(&state.pool)
        .await
        .expect("seed stuck non-terminal operation");
    }

    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
          requested_by, requested_at, created_at, updated_at, completed_at) \
         VALUES ('op-old-terminal', 'old-terminal-op', 'vm', 'vm-1', 'CreateVm', 'Succeeded', \
                 'u-ops', \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-60 seconds'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-60 seconds'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-60 seconds'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-60 seconds'))",
    )
    .execute(&state.pool)
    .await
    .expect("seed old terminal operation");

    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
    let req = Request::builder()
        .method("GET")
        .uri("/v1/tasks/stream")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let mut stream = resp.into_body().into_data_stream();
    let mut buffer = String::new();
    let first = next_sse_items(&mut stream, &mut buffer).await;
    let first_items = first["items"].as_array().expect("items array");
    let first_ids: Vec<&str> = first_items
        .iter()
        .filter_map(|item| item["task_id"].as_str())
        .collect();
    assert_eq!(
        first_items.len(),
        100,
        "LIMIT 100 window is full with target plus stuck rows"
    );
    assert_eq!(
        first_ids.first().copied(),
        Some("op-long-running"),
        "newest-updated operation must lead the frame: {first_ids:?}"
    );
    assert!(
        !first_ids.contains(&"op-old-terminal"),
        "old terminal operation must be excluded: {first_ids:?}"
    );
    let running = first_items
        .iter()
        .find(|item| item["task_id"].as_str() == Some("op-long-running"))
        .expect("running item present");
    assert_eq!(running["status"].as_str(), Some("Running"));
    assert_no_cause(running, "op-long-running");

    sqlx::query(
        "UPDATE operations \
         SET status = 'Succeeded', \
             completed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
             updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
         WHERE operation_id = 'op-long-running'",
    )
    .execute(&state.pool)
    .await
    .expect("mark long-running operation succeeded");
    // Force an exact same-second updated_at tie between the target and all 100
    // stuck non-terminal rows. Without terminal-first tie ordering the target
    // (`op-long-running`, lexicographically smaller) would sort after every
    // `op-stuck-*` row by operation_id DESC and fall outside LIMIT 100.
    sqlx::query(
        "UPDATE operations \
         SET updated_at = (SELECT updated_at FROM operations WHERE operation_id = 'op-long-running') \
         WHERE operation_id LIKE 'op-stuck-%'",
    )
    .execute(&state.pool)
    .await
    .expect("tie stuck operation updated_at to target");

    let next = next_sse_items(&mut stream, &mut buffer).await;
    let next_items = next["items"].as_array().expect("items array");
    let next_ids: Vec<&str> = next_items
        .iter()
        .filter_map(|item| item["task_id"].as_str())
        .collect();
    assert_eq!(
        next_ids.first().copied(),
        Some("op-long-running"),
        "same-second terminal tie must lead and stay inside LIMIT 100: {next_ids:?}"
    );
    let completed = next_items
        .iter()
        .find(|item| item["task_id"].as_str() == Some("op-long-running"))
        .unwrap_or_else(|| panic!("terminal transition missing from frame: {next_items:?}"));
    assert_eq!(completed["status"].as_str(), Some("Succeeded"));
    assert_no_cause(completed, "op-long-running");
    let completed_event_ms = completed["event_unix_ms"]
        .as_i64()
        .expect("event_unix_ms present");
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    assert!(
        completed_event_ms > now_ms - 30_000,
        "terminal event timestamp must reflect completion/update time: {completed_event_ms} vs {now_ms}"
    );
    assert!(
        !next_items
            .iter()
            .any(|item| item["task_id"].as_str() == Some("op-old-terminal")),
        "old terminal operation must remain excluded"
    );
}

#[tokio::test]
async fn tasks_stream_orders_by_coalesced_updated_at_when_raw_updated_at_is_empty() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;

    // Recent terminal row whose raw updated_at is empty: WHERE eligibility and
    // ORDER BY must both use the coalesced update/event timestamp.
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
          requested_by, requested_at, created_at, updated_at, completed_at) \
         VALUES ('op-empty-updated', 'empty-updated-op', 'vm', 'vm-1', 'CreateVm', 'Succeeded', \
                 'u-ops', \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-60 seconds'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-60 seconds'), \
                 '', \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .execute(&state.pool)
    .await
    .expect("seed empty-updated operation");

    // Ordinary recent row whose non-empty raw updated_at is 10s older than the
    // empty-updated row's completed_at; raw ORDER BY updated_at DESC would put
    // the empty string last instead of first.
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
          requested_by, requested_at, created_at, updated_at, completed_at) \
         VALUES ('op-normal-updated', 'normal-updated-op', 'vm', 'vm-1', 'CreateVm', 'Succeeded', \
                 'u-ops', \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-60 seconds'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-60 seconds'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-10 seconds'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-10 seconds'))",
    )
    .execute(&state.pool)
    .await
    .expect("seed normal-updated operation");

    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
    let req = Request::builder()
        .method("GET")
        .uri("/v1/tasks/stream")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let mut stream = resp.into_body().into_data_stream();
    let mut buffer = String::new();
    let frame = next_sse_items(&mut stream, &mut buffer).await;
    let ids: Vec<&str> = frame["items"]
        .as_array()
        .expect("items array")
        .iter()
        .filter_map(|item| item["task_id"].as_str())
        .collect();
    assert_eq!(
        ids,
        vec!["op-empty-updated", "op-normal-updated"],
        "coalesced ORDER BY must use completed_at when raw updated_at is empty: {frame}"
    );
}

#[tokio::test]
async fn volume_detail_recent_tasks_surface_the_terminal_cause() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('n-1', 'h-1', 'Node 1')",
    )
    .execute(&state.pool)
    .await
    .expect("seed node");
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, owner_id, capacity_bytes, updated_at) \
         VALUES ('vol-1', 'n-1', 'disk-1', 'u-ops', 10737418240, '2026-01-01T00:00:00Z')",
    )
    .execute(&state.pool)
    .await
    .expect("seed volume");
    seed_operation(
        &state,
        "op-vol-failed",
        "volume",
        "vol-1",
        "SnapshotVolume",
        "Failed",
        Some(("UNSUPPORTED_BY_AGENT", REFUSAL_TEXT)),
    )
    .await;
    seed_operation(
        &state,
        "op-vol-ok",
        "volume",
        "vol-1",
        "CreateVolume",
        "Succeeded",
        None,
    )
    .await;

    let (status, body) = post_json(
        state,
        "/v1/volumes/get",
        Some(&token),
        r#"{"volume_id":"vol-1"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let tasks = body["summary"]["recent_tasks"]
        .as_array()
        .expect("recent_tasks array");
    assert_eq!(tasks.len(), 2);
    let by_id = |id: &str| {
        tasks
            .iter()
            .find(|t| t["task_id"].as_str() == Some(id))
            .unwrap_or_else(|| panic!("recent task {id} missing"))
    };
    assert_cause_surfaced(by_id("op-vol-failed"));
    assert_no_cause(by_id("op-vol-ok"), "op-vol-ok");
}

#[tokio::test]
async fn node_detail_recent_tasks_surface_the_terminal_cause() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('n-1', 'h-1', 'Node 1')",
    )
    .execute(&state.pool)
    .await
    .expect("seed node");
    seed_operation(
        &state,
        "op-node-failed",
        "node",
        "n-1",
        "UpdateOverlay",
        "Failed",
        Some((
            "DISPATCH_FAILED",
            "permanently failed after 3 retries: node unreachable",
        )),
    )
    .await;

    let (status, body) =
        post_json(state, "/v1/nodes/get", Some(&token), r#"{"node_id":"n-1"}"#).await;
    assert_eq!(status, StatusCode::OK);
    let tasks = body["recentTasks"].as_array().expect("recentTasks array");
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["error_code"].as_str(), Some("DISPATCH_FAILED"));
    assert_eq!(
        tasks[0]["error_message"].as_str(),
        Some("permanently failed after 3 retries: node unreachable")
    );
}

#[tokio::test]
async fn node_control_succeeded_tasks_project_without_active_task_count() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('n-ctl', 'h-ctl', 'Node Ctl')",
    )
    .execute(&state.pool)
    .await
    .expect("seed node");

    for (index, operation_type) in [
        "PauseNodeScheduling",
        "ResumeNodeScheduling",
        "DrainNode",
        "EnterMaintenance",
        "ExitMaintenance",
    ]
    .into_iter()
    .enumerate()
    {
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              requested_by, requested_at, created_at, updated_at, completed_at) \
             VALUES (?, ?, 'node', 'n-ctl', ?, 'Succeeded', 'u-ops', \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(format!("op-node-ctl-{index}"))
        .bind(format!("node-ctl-{index}"))
        .bind(operation_type)
        .execute(&state.pool)
        .await
        .expect("seed node control operation");
    }

    let (status, body) = post_json(
        state.clone(),
        "/v1/nodes/get",
        Some(&token),
        r#"{"node_id":"n-ctl"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let tasks = body["recentTasks"].as_array().expect("recentTasks array");
    assert_eq!(tasks.len(), 5, "all five terminal node controls surface");
    for task in tasks {
        assert_eq!(
            task["status"].as_str(),
            Some("Succeeded"),
            "node control operation status is truthful"
        );
        assert_no_cause(task, task["task_id"].as_str().expect("task id"));
    }

    let (status, body) = post_json(state, "/v1/nodes", Some(&token), "{}").await;
    assert_eq!(status, StatusCode::OK);
    let node = body["items"]
        .as_array()
        .expect("items array")
        .iter()
        .find(|item| item["node_id"].as_str() == Some("n-ctl"))
        .expect("n-ctl present");
    assert_eq!(
        node["active_tasks"].as_i64(),
        Some(0),
        "terminalized CP-only node controls must not count as active tasks"
    );
}

#[tokio::test]
async fn vm_detail_recent_tasks_surface_the_terminal_cause() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('n-1', 'h-1', 'Node 1')",
    )
    .execute(&state.pool)
    .await
    .expect("seed node");
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) VALUES ('vm-1', 'n-1', 'VM 1', 'u-ops')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");
    seed_operation(
        &state,
        "op-vm-failed",
        "vm",
        "vm-1",
        "MigrateVm",
        "Failed",
        Some((
            "MIGRATION_FAILED",
            "migration aborted: dirty block rate never converged",
        )),
    )
    .await;

    let (status, body) = post_json(state, "/v1/vms/get", Some(&token), r#"{"vm_id":"vm-1"}"#).await;
    assert_eq!(status, StatusCode::OK);
    let tasks = body["summary"]["recent_tasks"]
        .as_array()
        .expect("recent_tasks array");
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["error_code"].as_str(), Some("MIGRATION_FAILED"));
    assert_eq!(
        tasks[0]["error_message"].as_str(),
        Some("migration aborted: dirty block rate never converged")
    );
}

#[tokio::test]
async fn overview_recent_tasks_surface_the_terminal_cause() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_operation(
        &state,
        "op-ov-failed",
        "vm",
        "vm-1",
        "SnapshotVm",
        "Failed",
        Some(("UNSUPPORTED_BY_AGENT", REFUSAL_TEXT)),
    )
    .await;

    let (status, body) = post_json(state, "/v1/overview", Some(&token), "{}").await;
    assert_eq!(status, StatusCode::OK);
    let tasks = body["recent_tasks"].as_array().expect("recent_tasks array");
    assert_eq!(tasks.len(), 1);
    assert_cause_surfaced(&tasks[0]);
}

#[tokio::test]
async fn tasks_list_resource_kinds_filters_allowed_kinds_and_canonicalizes() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;

    for (operation_id, resource_kind, resource_id, operation_type) in [
        ("op-kind-vm", " VM ", "vm-1", "CreateVm"),
        ("op-kind-node", "node", "node-1", "DrainNode"),
        ("op-kind-volume", "volume", "vol-1", "CreateVolume"),
        ("op-kind-network", "network", "net-1", "CreateNetwork"),
    ] {
        seed_operation(
            &state,
            operation_id,
            resource_kind,
            resource_id,
            operation_type,
            "Running",
            None,
        )
        .await;
    }

    let (status, body) = post_json(
        state.clone(),
        "/v1/tasks",
        Some(&token),
        r#"{"filters":{"resource_kinds":"vm,node"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["filters"]["applied"]["resource_kinds"], "vm,node");
    let mut ids: Vec<&str> = body["items"]
        .as_array()
        .expect("items array")
        .iter()
        .filter_map(|item| item["task_id"].as_str())
        .collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        vec!["op-kind-node", "op-kind-vm"],
        "resource_kinds must include vm+node only: {body}"
    );

    // Single-kind filter uses the same LOWER(TRIM(resource_kind)) predicate,
    // matching the padded mixed-case vm row above.
    let (status, single_body) = post_json(
        state.clone(),
        "/v1/tasks",
        Some(&token),
        r#"{"filters":{"resource_kind":"vm"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{single_body}");
    assert_eq!(single_body["filters"]["applied"]["resource_kind"], "vm");
    let mut single_ids: Vec<&str> = single_body["items"]
        .as_array()
        .expect("items array")
        .iter()
        .filter_map(|item| item["task_id"].as_str())
        .collect();
    single_ids.sort_unstable();
    assert_eq!(
        single_ids,
        vec!["op-kind-vm"],
        "resource_kind must trim/lowercase stored kinds: {single_body}"
    );

    // Tokens are trimmed/lowercased, duplicates collapse preserving order,
    // and the alias echoes the canonical key.
    let (status, normalized_body) = post_json(
        state.clone(),
        "/v1/tasks",
        Some(&token),
        r#"{"filters":{"resourcekinds":" NODE , vm , node "}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{normalized_body}");
    assert_eq!(
        normalized_body["filters"]["applied"]["resource_kinds"],
        "node,vm"
    );

    for malformed in ["", " ", "vm,", "vm,,node", "vm,image", "all", "VM2"] {
        let payload = serde_json::json!({"filters": {"resource_kinds": malformed}});
        let (status, error_body) = post_json(
            state.clone(),
            "/v1/tasks",
            Some(&token),
            &payload.to_string(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "resource_kinds {malformed:?} should be rejected: {error_body}"
        );
        assert_eq!(error_body["code"], "BAD_REQUEST");
        let message = error_body["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("resource_kinds") && message.contains("vm, node, volume, network"),
            "error must name the filter and allowed kinds: {error_body}"
        );
    }
}

#[tokio::test]
async fn tasks_stream_resource_kinds_filter_is_normalized_and_case_insensitive() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;

    for (operation_id, resource_kind, resource_id, operation_type) in [
        ("op-stream-kind-vm", " VM ", "vm-1", "CreateVm"),
        ("op-stream-kind-node", "node", "node-1", "DrainNode"),
        ("op-stream-kind-volume", "volume", "vol-1", "CreateVolume"),
    ] {
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              requested_by, requested_at, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, 'Running', 'u-ops', \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now','-5 seconds'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now','-5 seconds'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now','-5 seconds'))",
        )
        .bind(operation_id)
        .bind(format!("stream-kind-{operation_id}"))
        .bind(resource_kind)
        .bind(resource_id)
        .bind(operation_type)
        .execute(&state.pool)
        .await
        .expect("seed stream kind operation");
    }

    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
    let req = Request::builder()
        .method("GET")
        .uri("/v1/tasks/stream?resource_kinds=%20VM%20%2C%20node%2Cvm%20")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let mut stream = resp.into_body().into_data_stream();
    let mut buffer = String::new();
    let frame = next_sse_items(&mut stream, &mut buffer).await;
    let mut ids: Vec<&str> = frame["items"]
        .as_array()
        .expect("items array")
        .iter()
        .filter_map(|item| item["task_id"].as_str())
        .collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        vec!["op-stream-kind-node", "op-stream-kind-vm"],
        "uppercase/whitespace/duplicate resource_kinds tokens must filter vm+node only: {frame}"
    );
}

/// #1256 Wave 8 L3: a failed Core-managed `StartVm` task exposes its typed
/// journaled failure code/reason, and an ambiguous still-observed start task
/// exposes the recorded observation error_message with no fabricated
/// error_code — on list, detail, and the VM recent-task panel.
#[tokio::test]
async fn failed_and_ambiguous_start_tasks_surface_recorded_cause() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('n-1', 'h-1', 'Node 1')",
    )
    .execute(&state.pool)
    .await
    .expect("seed node");
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) VALUES ('vm-start', 'n-1', 'VM start', 'u-ops')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");

    const FAILED_START_MESSAGE: &str =
        "core operation start is terminally Failed: host hugepage pool has no free 2 MiB pages";
    const AMBIGUOUS_START_MESSAGE: &str =
        "core-managed operation execution state is unknown after a dispatch error";
    seed_operation(
        &state,
        "op-start-failed",
        "vm",
        "vm-start",
        "StartVm",
        "Failed",
        Some(("HUGE_PAGE_CAPACITY_EXHAUSTED", FAILED_START_MESSAGE)),
    )
    .await;
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
          requested_by, error_code, error_message, requested_at, created_at, updated_at) \
         VALUES ('op-start-ambiguous', 'terminal-cause-op-start-ambiguous', 'vm', 'vm-start', \
                 'StartVm', 'RetryPending', 'u-ops', NULL, ?, \
                 '2026-01-01T00:00:01Z', '2026-01-01T00:00:01Z', '2026-01-01T00:00:01Z')",
    )
    .bind(AMBIGUOUS_START_MESSAGE)
    .execute(&state.pool)
    .await
    .expect("seed ambiguous start operation");

    let find = |items: &serde_json::Value, id: &str| {
        items
            .as_array()
            .expect("items array")
            .iter()
            .find(|item| item["task_id"].as_str() == Some(id))
            .unwrap_or_else(|| panic!("task {id} missing: {items}"))
            .clone()
    };

    let (status, body) = post_json(state.clone(), "/v1/tasks", Some(&token), "{}").await;
    assert_eq!(status, StatusCode::OK, "tasks list body: {body}");
    let failed = find(&body["items"], "op-start-failed");
    assert_eq!(failed["operation"].as_str(), Some("StartVm"));
    assert_eq!(
        failed["error_code"].as_str(),
        Some("HUGE_PAGE_CAPACITY_EXHAUSTED")
    );
    assert_eq!(failed["error_message"].as_str(), Some(FAILED_START_MESSAGE));
    let ambiguous = find(&body["items"], "op-start-ambiguous");
    assert_eq!(ambiguous["status"].as_str(), Some("RetryPending"));
    assert!(
        ambiguous["error_code"].is_null(),
        "no typed failure code is fabricated for an observed operation: {ambiguous}"
    );
    assert_eq!(
        ambiguous["error_message"].as_str(),
        Some(AMBIGUOUS_START_MESSAGE)
    );

    for (task_id, code, message) in [
        (
            "op-start-failed",
            Some("HUGE_PAGE_CAPACITY_EXHAUSTED"),
            FAILED_START_MESSAGE,
        ),
        ("op-start-ambiguous", None, AMBIGUOUS_START_MESSAGE),
    ] {
        let (status, body) = post_json(
            state.clone(),
            "/v1/tasks/get",
            Some(&token),
            &format!(r#"{{"task_id":"{task_id}"}}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "task detail body: {body}");
        assert_eq!(body["detail"]["error_code"].as_str(), code);
        assert_eq!(body["detail"]["error_message"].as_str(), Some(message));
    }

    let (status, body) = post_json(
        state,
        "/v1/vms/get",
        Some(&token),
        r#"{"vm_id":"vm-start"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vm detail body: {body}");
    let recent = &body["summary"]["recent_tasks"];
    let failed = find(recent, "op-start-failed");
    assert_eq!(
        failed["error_code"].as_str(),
        Some("HUGE_PAGE_CAPACITY_EXHAUSTED")
    );
    assert_eq!(failed["error_message"].as_str(), Some(FAILED_START_MESSAGE));
    let ambiguous = find(recent, "op-start-ambiguous");
    assert!(ambiguous["error_code"].is_null(), "{ambiguous}");
    assert_eq!(
        ambiguous["error_message"].as_str(),
        Some(AMBIGUOUS_START_MESSAGE)
    );
}

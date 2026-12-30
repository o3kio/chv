#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! #1202 BFF route tests for `POST /v1/vms/metadata` and metadata list/detail
//! projections: operator/admin authz, owner check, validation, expected
//! generation CAS, idempotent replay, audit outbox evidence, list/detail
//! fields, label filter, and query label matching.

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use chv_common::SystemClock;
use chv_controlplane_store::{
    is_terminal_phase, AlertRepository, AlertRuleRepository, ApplyRunRepository, BackupRepository,
    DesiredStateRepository, DriftReportRepository, EventRepository, ImageRepository,
    NetworkRepository, NodeRepository, NotificationOutboxRepository, ObservedStateRepository,
    OperationRepository, TopologyRepository, ALL_MIGRATION_PHASES,
};
use chv_controlplane_types::OperationStatus;
use chv_webui_bff::auth::Claims;
use chv_webui_bff::mutations::MutationService;
use chv_webui_bff::{AppState, BffError};
use serde_json::{json, Value};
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
    chv_controlplane_store::test_util::seed_test_users(&pool).await;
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
        apply_runs: std::sync::Arc::new(ApplyRunRepository::new(pool.clone())),
        drift_reports: std::sync::Arc::new(DriftReportRepository::new(pool.clone())),
        netbox_config: std::sync::Arc::new(
            chv_controlplane_store::NetboxProjectionConfigRepository::new(pool.clone()),
        ),
        netbox_runs: std::sync::Arc::new(
            chv_controlplane_store::NetboxProjectionRunRepository::new(pool.clone()),
        ),
        mutations: std::sync::Arc::new(NoopMutations),
        jwt_secret: "test-secret".to_string(),
        console_jwt_secret: "test-secret".to_string(),
        console_ticket_signer: None,
        console_transport: None,
        console_legacy_direct_enabled: false,
        monitoring: None,
        monitoring_health: chv_webui_bff::MonitoringHealth::new(),
        agent_runtime_dir: std::path::PathBuf::from("/var/lib/chv/agent"),
        cache: chv_webui_bff::BffCache::new(5),
        clock: std::sync::Arc::new(SystemClock),
    }
}

fn token_for(state: &AppState, sub: &str, role: &str) -> String {
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    let claims = Claims {
        sub: sub.to_string(),
        username: format!("user-{sub}"),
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

async fn seed_vm(state: &AppState, vm_id: &str, owner: &str) {
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('n-1', 'h-1', 'Node 1')",
    )
    .execute(&state.pool)
    .await
    .expect("seed node");
    sqlx::query("INSERT INTO vms (vm_id, display_name, owner_id, node_id) VALUES (?, ?, ?, 'n-1')")
        .bind(vm_id)
        .bind(format!("VM {vm_id}"))
        .bind(owner)
        .execute(&state.pool)
        .await
        .expect("seed vm");
    sqlx::query(
        "INSERT INTO vm_desired_state \
         (vm_id, desired_generation, desired_status, desired_power_state, requested_by, cpu_count, memory_bytes) \
         VALUES (?, 1, 'Running', 'Running', ?, 2, 2147483648)",
    )
    .bind(vm_id)
    .bind(owner)
    .execute(&state.pool)
    .await
    .expect("seed desired state");
}

async fn post(
    state: &AppState,
    path: &str,
    token: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
    let mut builder = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let req = builder.body(Body::from(body.to_string())).unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, body)
}

async fn operation_count(state: &AppState) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE operation_type = 'UpdateVmMetadata'")
        .fetch_one(&state.pool)
        .await
        .expect("count metadata operations")
}

#[tokio::test]
async fn metadata_update_journals_projects_round_trips_cas_and_audits() {
    let state = build_state().await;
    seed_vm(&state, "a10001", "u-operator").await;
    let token = token_for(&state, "u-operator", "operator");

    let body = json!({
        "vm_id": "a10001",
        "name": "Web Frontend",
        "description": "primary node",
        "labels": {"tier": "web", "env": "prod"},
        "expected_generation": 1
    });
    let (status, accepted) = post(&state, "/v1/vms/metadata", Some(&token), body.clone()).await;
    assert_eq!(status, StatusCode::OK, "metadata response: {accepted}");
    assert_eq!(accepted["accepted"], true);
    assert_eq!(accepted["vm_id"], "a10001");
    let task_id = accepted["task_id"].as_str().expect("task_id").to_string();
    assert!(!task_id.is_empty());
    assert_eq!(
        accepted["next_refresh_path"],
        format!("/api/v1/tasks/{task_id}")
    );

    let row: (String, Option<String>, String) =
        sqlx::query_as("SELECT display_name, description, labels FROM vms WHERE vm_id = 'a10001'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(row.0, "Web Frontend");
    assert_eq!(row.1.as_deref(), Some("primary node"));
    assert_eq!(
        serde_json::from_str::<Value>(&row.2).unwrap(),
        json!({"tier": "web", "env": "prod"})
    );

    let (generation, updated_by): (i64, Option<String>) = sqlx::query_as(
        "SELECT desired_generation, updated_by FROM vm_desired_state WHERE vm_id = 'a10001'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert!(generation > 1, "CAS reserves a newer generation");
    assert_eq!(updated_by.as_deref(), Some("u-operator"));

    let op: (String, String, String, i64) = sqlx::query_as(
        "SELECT operation_id, status, resource_id, desired_generation FROM operations \
         WHERE operation_id = ?",
    )
    .bind(&task_id)
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(op.0, task_id);
    assert_eq!(op.1, "Accepted");
    assert_eq!(op.2, "a10001");
    assert_eq!(op.3, generation);

    // Audit outbox row committed atomically with the projection.
    let payload: String = sqlx::query_scalar("SELECT payload FROM audit_outbox")
        .fetch_one(&state.pool)
        .await
        .expect("audit outbox row");
    let payload: Value = serde_json::from_str(&payload).expect("audit payload JSON");
    assert_eq!(payload["action"], "vm.update_metadata");
    assert_eq!(payload["resource_kind"], "vm");
    assert_eq!(payload["resource_id"], "a10001");

    // Idempotent retry returns the same task and writes no second operation
    // or generation bump.
    let (replay_status, replay) = post(&state, "/v1/vms/metadata", Some(&token), body).await;
    assert_eq!(replay_status, StatusCode::OK, "replay: {replay}");
    assert_eq!(replay["accepted"], true);
    assert_eq!(replay["task_id"], task_id.as_str());
    assert_eq!(replay["recorded_status"], "Accepted");
    assert_eq!(operation_count(&state).await, 1);
    let after_replay: i64 = sqlx::query_scalar(
        "SELECT desired_generation FROM vm_desired_state WHERE vm_id = 'a10001'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(after_replay, generation);

    // Detail and list return description + labels.
    let (detail_status, detail) = post(
        &state,
        "/v1/vms/get",
        Some(&token),
        json!({"vm_id": "a10001"}),
    )
    .await;
    assert_eq!(detail_status, StatusCode::OK);
    assert_eq!(detail["summary"]["name"], "Web Frontend");
    assert_eq!(detail["summary"]["description"], "primary node");
    assert_eq!(
        detail["summary"]["labels"],
        json!({"tier": "web", "env": "prod"})
    );

    // Label filter (key=value and key-only) and query label matching.
    for (filters, expect_count) in [
        (json!({"label": "tier=web"}), 1),
        (json!({"label": "env"}), 1),
        (json!({"label": "tier=db"}), 0),
        (json!({"query": "web"}), 1),
        (json!({"query": "tier"}), 1),
        (json!({"query": "env"}), 1),
    ] {
        let (list_status, list) =
            post(&state, "/v1/vms", Some(&token), json!({"filters": filters})).await;
        assert_eq!(list_status, StatusCode::OK, "filters {filters}: {list}");
        assert_eq!(
            list["items"].as_array().map(Vec::len),
            Some(expect_count),
            "filters {filters}: {list}"
        );
        if expect_count == 1 {
            assert_eq!(list["items"][0]["name"], "Web Frontend");
            assert_eq!(list["items"][0]["description"], "primary node");
            assert_eq!(
                list["items"][0]["labels"],
                json!({"tier": "web", "env": "prod"})
            );
        }
    }
}

#[tokio::test]
async fn metadata_update_enforces_authz_ownership_and_admin_override() {
    let state = build_state().await;
    seed_vm(&state, "a10002", "u-operator").await;
    let body = json!({"vm_id": "a10002", "name": "Renamed"});

    let (unauth_status, _) = post(&state, "/v1/vms/metadata", None, body.clone()).await;
    assert_eq!(unauth_status, StatusCode::UNAUTHORIZED);

    let viewer = token_for(&state, "u-viewer", "viewer");
    let (viewer_status, _) = post(&state, "/v1/vms/metadata", Some(&viewer), body.clone()).await;
    assert_eq!(viewer_status, StatusCode::FORBIDDEN);

    let other_operator = token_for(&state, "u-op", "operator");
    let (other_status, other_body) = post(
        &state,
        "/v1/vms/metadata",
        Some(&other_operator),
        body.clone(),
    )
    .await;
    assert_eq!(other_status, StatusCode::FORBIDDEN, "{other_body}");
    assert_eq!(operation_count(&state).await, 0);

    let admin = token_for(&state, "u-admin", "admin");
    let (admin_status, admin_body) = post(&state, "/v1/vms/metadata", Some(&admin), body).await;
    assert_eq!(admin_status, StatusCode::OK, "{admin_body}");
    assert_eq!(operation_count(&state).await, 1);
    let name: String = sqlx::query_scalar("SELECT display_name FROM vms WHERE vm_id = 'a10002'")
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(name, "Renamed");
}

#[tokio::test]
async fn metadata_update_validates_payload_and_cas_without_journaling_on_refusal() {
    let state = build_state().await;
    seed_vm(&state, "a10003", "u-operator").await;
    let token = token_for(&state, "u-operator", "operator");

    let invalid_payloads = [
        json!({"vm_id": "a10003"}),
        json!({"vm_id": "a10003", "name": "bad/name"}),
        json!({"vm_id": "a10003", "name": "x".repeat(65)}),
        json!({"vm_id": "a10003", "description": "line\nbreak"}),
        json!({"vm_id": "a10003", "labels": {"Bad Key": "ok"}}),
        json!({"vm_id": "a10003", "labels": {"tier": "bad\nvalue"}}),
        json!({"vm_id": "a10003", "labels": ["tier=web"]}),
        json!({"vm_id": "a10003", "name": "ok", "expected_generation": 0}),
        json!({"vm_id": "a10003", "name": "ok", "display_name": "other"}),
    ];
    for body in invalid_payloads {
        let (status, resp) = post(&state, "/v1/vms/metadata", Some(&token), body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "body {body}: {resp}");
    }
    assert_eq!(operation_count(&state).await, 0);

    // Stale expected_generation conflicts and does not change anything.
    let (conflict_status, conflict) = post(
        &state,
        "/v1/vms/metadata",
        Some(&token),
        json!({"vm_id": "a10003", "name": "Stale", "expected_generation": 99}),
    )
    .await;
    assert_eq!(conflict_status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(operation_count(&state).await, 0);
    let (name, generation): (String, i64) = sqlx::query_as(
        "SELECT v.display_name, vds.desired_generation FROM vms v \
         JOIN vm_desired_state vds ON vds.vm_id = v.vm_id WHERE v.vm_id = 'a10003'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(name, "VM a10003");
    assert_eq!(generation, 1);

    // Removed node fails closed with NODE_NOT_FOUND.
    sqlx::query(
        "UPDATE nodes SET removed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE node_id = 'n-1'",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    let (removed_status, removed) = post(
        &state,
        "/v1/vms/metadata",
        Some(&token),
        json!({"vm_id": "a10003", "name": "After Removal"}),
    )
    .await;
    assert_eq!(removed_status, StatusCode::NOT_FOUND);
    assert_eq!(removed["code"], "NODE_NOT_FOUND");
    assert_eq!(operation_count(&state).await, 0);
}

#[tokio::test]
async fn metadata_update_terminal_failure_retires_key_and_mints_fresh_operation() {
    // #970 mirrored for metadata: every terminal failure status must retire
    // the deterministic payload key and record a fresh UpdateVmMetadata on
    // retry instead of replaying accepted:true forever.
    for status_value in ["Failed", "Rejected", "Cancelled", "Stale", "Conflict"] {
        let state = build_state().await;
        let vm_id = format!("a1-{}", status_value.to_ascii_lowercase());
        seed_vm(&state, &vm_id, "u-operator").await;
        let token = token_for(&state, "u-operator", "operator");
        let body = json!({
            "vm_id": vm_id,
            "name": format!("Renamed {status_value}"),
            "description": format!("retry after {status_value}"),
        });

        let (first_status, first) =
            post(&state, "/v1/vms/metadata", Some(&token), body.clone()).await;
        assert_eq!(
            first_status,
            StatusCode::OK,
            "{status_value} first: {first}"
        );
        assert_eq!(first["accepted"], true);
        let first_task = first["task_id"].as_str().expect("task_id").to_string();
        let first_generation: i64 =
            sqlx::query_scalar("SELECT desired_generation FROM operations WHERE operation_id = ?")
                .bind(&first_task)
                .fetch_one(&state.pool)
                .await
                .unwrap();

        sqlx::query(
            "UPDATE operations SET status = ?, \
             completed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE operation_id = ?",
        )
        .bind(status_value)
        .bind(&first_task)
        .execute(&state.pool)
        .await
        .unwrap();

        let (retry_status, retry) =
            post(&state, "/v1/vms/metadata", Some(&token), body.clone()).await;
        assert_eq!(
            retry_status,
            StatusCode::OK,
            "{status_value} retry: {retry}"
        );
        assert_eq!(retry["accepted"], true);
        let second_task = retry["task_id"].as_str().expect("task_id").to_string();
        assert_ne!(
            second_task, first_task,
            "{status_value}: terminal failure must be retried as a fresh operation"
        );
        assert_eq!(
            retry["retried_after"].as_str(),
            Some(first_task.as_str()),
            "{status_value}: response must disclose the superseded operation: {retry}"
        );
        assert!(
            retry.get("recorded_status").is_none(),
            "{status_value}: fresh operation is not a replay: {retry}"
        );

        let (old_status, old_key): (String, String) =
            sqlx::query_as("SELECT status, idempotency_key FROM operations WHERE operation_id = ?")
                .bind(&first_task)
                .fetch_one(&state.pool)
                .await
                .unwrap();
        assert_eq!(old_status, status_value, "failed row stays as history");
        assert!(
            old_key.ends_with(&format!(":superseded:{first_task}")),
            "{status_value}: failed row must leave the live key, got {old_key}"
        );

        let (new_status, new_key, second_generation): (String, String, i64) = sqlx::query_as(
            "SELECT status, idempotency_key, desired_generation \
                 FROM operations WHERE operation_id = ?",
        )
        .bind(&second_task)
        .fetch_one(&state.pool)
        .await
        .unwrap();
        assert_eq!(new_status, "Accepted");
        assert!(new_key.starts_with("update-vm-metadata-"));
        assert_ne!(new_key, old_key);
        assert!(
            second_generation > first_generation,
            "{status_value}: retry generation {second_generation} must exceed {first_generation}"
        );
        assert_eq!(operation_count(&state).await, 2);

        // The fresh operation is live: another identical retry replays it
        // rather than minting a third row.
        let (replay_status, replay) = post(&state, "/v1/vms/metadata", Some(&token), body).await;
        assert_eq!(
            replay_status,
            StatusCode::OK,
            "{status_value} replay: {replay}"
        );
        assert_eq!(replay["task_id"], second_task.as_str());
        assert_eq!(replay["recorded_status"], "Accepted");
        assert_eq!(operation_count(&state).await, 2);
    }
}

async fn set_observed_stopped(state: &AppState, vm_id: &str) {
    sqlx::query(
        "INSERT OR REPLACE INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, observed_power_state) \
         VALUES (?, 1, 'Stopped', 'Stopped')",
    )
    .bind(vm_id)
    .execute(&state.pool)
    .await
    .expect("seed observed stopped state");
}

async fn finish_metadata_operations(state: &AppState, vm_id: &str) {
    sqlx::query(
        "UPDATE operations SET status = 'Succeeded' \
         WHERE resource_kind = 'vm' AND resource_id = ?",
    )
    .bind(vm_id)
    .execute(&state.pool)
    .await
    .expect("finish metadata operations");
}

async fn grant_hugepage_capability(state: &AppState) {
    sqlx::query(
        "INSERT OR REPLACE INTO node_feature_capabilities (node_id, capabilities_json) \
         VALUES ('n-1', '[\"hugepage-accounting\"]')",
    )
    .execute(&state.pool)
    .await
    .expect("grant hugepage capability");
}

#[tokio::test]
async fn metadata_update_hugepage_tristate_and_live_state_token_refusals() {
    let state = build_state().await;
    seed_vm(&state, "a10010", "u-operator").await;
    set_observed_stopped(&state, "a10010").await;
    let token = token_for(&state, "u-operator", "operator");

    // Validation and token absence refuse before any desired-state mutation.
    for payload in [
        json!({"vm_id": "a10010", "hypervisor_overrides": {"memory_hugepages": true, "memory_hugepage_size_bytes": 4194304u64}}),
        json!({"vm_id": "a10010", "hypervisor_overrides": {"memory_hugepages": false, "memory_hugepage_size_bytes": 2097152u64}}),
        json!({"vm_id": "a10010", "hypervisor_overrides": {"memory_hugepages": true, "memory_hugepage_size_bytes": 3145728u64}}),
        json!({"vm_id": "a10010", "hypervisor_overrides": {"cpu_nested": true}}),
    ] {
        let (status, body) = post(&state, "/v1/vms/metadata", Some(&token), payload).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
        assert_eq!(
            body["code"]
                .as_str()
                .or_else(|| body["error"]["code"].as_str()),
            Some("INVALID_ARGUMENT"),
            "body: {body}"
        );
        assert_eq!(operation_count(&state).await, 0);
    }

    let (status, body) = post(
        &state,
        "/v1/vms/metadata",
        Some(&token),
        json!({"vm_id": "a10010", "hypervisor_overrides": {"memory_hugepages": true, "memory_hugepage_size_bytes": 2097152u64}}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "body: {body}");
    assert_eq!(
        body["code"]
            .as_str()
            .or_else(|| body["error"]["code"].as_str()),
        Some("FEATURE_UNAVAILABLE"),
        "body: {body}"
    );
    let preserved: (Option<bool>, Option<i64>) = sqlx::query_as(
        "SELECT hv_memory_hugepages, hv_memory_hugepage_size_bytes FROM vms WHERE vm_id = 'a10010'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(preserved, (None, None));
    assert_eq!(operation_count(&state).await, 0);

    grant_hugepage_capability(&state).await;

    // Explicit true + integer records the coherent pair.
    let (status, body) = post(
        &state,
        "/v1/vms/metadata",
        Some(&token),
        json!({"vm_id": "a10010", "hypervisor_overrides": {"memory_hugepages": true, "memory_hugepage_size_bytes": 2097152u64}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let read = |expected: (Option<bool>, Option<i64>)| {
        let pool = state.pool.clone();
        async move {
            let row: (Option<bool>, Option<i64>) = sqlx::query_as(
                "SELECT hv_memory_hugepages, hv_memory_hugepage_size_bytes FROM vms WHERE vm_id = 'a10010'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(row, expected);
        }
    };
    read((Some(true), Some(2_097_152))).await;
    finish_metadata_operations(&state, "a10010").await;

    // Omitted size preserves the persisted integer while bool stays explicit.
    let (status, body) = post(
        &state,
        "/v1/vms/metadata",
        Some(&token),
        json!({"vm_id": "a10010", "hypervisor_overrides": {"memory_hugepages": true}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    read((Some(true), Some(2_097_152))).await;
    finish_metadata_operations(&state, "a10010").await;

    // Explicit null clears only the size.
    let (status, body) = post(
        &state,
        "/v1/vms/metadata",
        Some(&token),
        json!({"vm_id": "a10010", "hypervisor_overrides": {"memory_hugepage_size_bytes": null}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    read((Some(true), None)).await;
    finish_metadata_operations(&state, "a10010").await;

    // Setting false clears any size byte-exactly.
    let (status, body) = post(
        &state,
        "/v1/vms/metadata",
        Some(&token),
        json!({"vm_id": "a10010", "hypervisor_overrides": {"memory_hugepages": false}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    read((Some(false), None)).await;
    finish_metadata_operations(&state, "a10010").await;

    // A live running VM refuses typed before persistence or journaling.
    sqlx::query(
        "UPDATE vm_observed_state SET runtime_status = 'Running', observed_power_state = 'Running' \
         WHERE vm_id = 'a10010'",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    let operations_before = operation_count(&state).await;
    let generation_before: i64 = sqlx::query_scalar(
        "SELECT desired_generation FROM vm_desired_state WHERE vm_id = 'a10010'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    let (status, body) = post(
        &state,
        "/v1/vms/metadata",
        Some(&token),
        json!({"vm_id": "a10010", "hypervisor_overrides": {"memory_hugepages": true, "memory_hugepage_size_bytes": 1073741824u64}}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "body: {body}");
    assert_eq!(
        body["code"]
            .as_str()
            .or_else(|| body["error"]["code"].as_str()),
        Some("HUGE_PAGE_UPDATE_REQUIRES_STOPPED"),
        "body: {body}"
    );
    read((Some(false), None)).await;
    assert_eq!(operation_count(&state).await, operations_before);
    let generation_after: i64 = sqlx::query_scalar(
        "SELECT desired_generation FROM vm_desired_state WHERE vm_id = 'a10010'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(generation_after, generation_before);
}

async fn reset_policy_fixture(state: &AppState, vm_id: &str) {
    sqlx::query("DELETE FROM migrations")
        .execute(&state.pool)
        .await
        .expect("clear migrations");
    sqlx::query("DELETE FROM operations")
        .execute(&state.pool)
        .await
        .expect("clear operations");
    sqlx::query(
        "UPDATE vms SET hv_memory_hugepages = NULL, \
         hv_memory_hugepage_size_bytes = NULL WHERE vm_id = ?",
    )
    .bind(vm_id)
    .execute(&state.pool)
    .await
    .expect("reset VM hugepage policy");
}

async fn read_vm_hugepage_pair(state: &AppState, vm_id: &str) -> (Option<bool>, Option<i64>) {
    sqlx::query_as(
        "SELECT hv_memory_hugepages, hv_memory_hugepage_size_bytes \
         FROM vms WHERE vm_id = ?",
    )
    .bind(vm_id)
    .fetch_one(&state.pool)
    .await
    .expect("read VM hugepage pair")
}

fn metadata_error_code(body: &Value) -> Option<&str> {
    body["code"]
        .as_str()
        .or_else(|| body["error"]["code"].as_str())
}

#[tokio::test]
async fn metadata_update_classifies_all_operation_statuses_for_in_flight_blocking() {
    let state = build_state().await;
    let vm_id = "a10020";
    seed_vm(&state, vm_id, "u-operator").await;
    set_observed_stopped(&state, vm_id).await;
    grant_hugepage_capability(&state).await;
    let token = token_for(&state, "u-operator", "operator");
    let payload = json!({
        "vm_id": vm_id,
        "hypervisor_overrides": {
            "memory_hugepages": true,
            "memory_hugepage_size_bytes": 2097152u64
        }
    });

    for status in OperationStatus::ALL {
        reset_policy_fixture(&state, vm_id).await;
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status) \
             VALUES (?, ?, 'vm', ?, 'StartVm', ?)",
        )
        .bind(format!("seed-op-{}", status.as_str()))
        .bind(format!("seed-op-key-{}", status.as_str()))
        .bind(vm_id)
        .bind(status.as_str())
        .execute(&state.pool)
        .await
        .expect("seed lifecycle operation");

        let (status_code, body) =
            post(&state, "/v1/vms/metadata", Some(&token), payload.clone()).await;
        if status.is_terminal() {
            assert_eq!(
                status_code,
                StatusCode::OK,
                "terminal {:?} must not block: {body}",
                status
            );
            assert_eq!(
                read_vm_hugepage_pair(&state, vm_id).await,
                (Some(true), Some(2_097_152)),
                "terminal {:?}",
                status
            );
        } else {
            assert_eq!(
                status_code,
                StatusCode::CONFLICT,
                "nonterminal {:?} must block: {body}",
                status
            );
            assert_eq!(
                metadata_error_code(&body),
                Some("HUGE_PAGE_UPDATE_REQUIRES_STOPPED"),
                "nonterminal {:?}: {body}",
                status
            );
            assert_eq!(
                read_vm_hugepage_pair(&state, vm_id).await,
                (None, None),
                "nonterminal {:?} must not mutate",
                status
            );
        }
    }
}

#[tokio::test]
async fn metadata_update_classifies_all_migration_phases_for_active_blocking() {
    assert!(
        ALL_MIGRATION_PHASES.contains(&"NeedsAttention"),
        "terminal NeedsAttention must be in the shared migration vocabulary"
    );
    assert!(is_terminal_phase("NeedsAttention"));
    let state = build_state().await;
    let vm_id = "a10021";
    seed_vm(&state, vm_id, "u-operator").await;
    set_observed_stopped(&state, vm_id).await;
    grant_hugepage_capability(&state).await;
    let token = token_for(&state, "u-operator", "operator");
    let payload = json!({
        "vm_id": vm_id,
        "hypervisor_overrides": {
            "memory_hugepages": true,
            "memory_hugepage_size_bytes": 2097152u64
        }
    });

    for phase in ALL_MIGRATION_PHASES {
        reset_policy_fixture(&state, vm_id).await;
        let operation_id = format!("seed-mig-op-{phase}");
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status) \
             VALUES (?, ?, 'vm', ?, 'MigrateVm', 'Succeeded')",
        )
        .bind(&operation_id)
        .bind(format!("seed-mig-op-key-{phase}"))
        .bind(vm_id)
        .execute(&state.pool)
        .await
        .expect("seed migration operation");
        sqlx::query(
            r#"INSERT INTO migrations
               (migration_id, operation_id, vm_id, source_node_id, destination_node_id, phase)
               VALUES (?, ?, ?, 'n-1', 'n-2', ?)"#,
        )
        .bind(format!("mig-{phase}"))
        .bind(&operation_id)
        .bind(vm_id)
        .bind(*phase)
        .execute(&state.pool)
        .await
        .expect("seed migration phase");

        let (status_code, body) =
            post(&state, "/v1/vms/metadata", Some(&token), payload.clone()).await;
        if is_terminal_phase(phase) {
            assert_eq!(
                status_code,
                StatusCode::OK,
                "terminal migration phase {phase} must not block: {body}"
            );
            assert_eq!(
                read_vm_hugepage_pair(&state, vm_id).await,
                (Some(true), Some(2_097_152)),
                "terminal migration phase {phase}"
            );
        } else {
            assert_eq!(
                status_code,
                StatusCode::CONFLICT,
                "active migration phase {phase} must block: {body}"
            );
            assert_eq!(
                metadata_error_code(&body),
                Some("HUGE_PAGE_UPDATE_REQUIRES_STOPPED"),
                "active migration phase {phase}: {body}"
            );
            assert_eq!(
                read_vm_hugepage_pair(&state, vm_id).await,
                (None, None),
                "active migration phase {phase} must not mutate"
            );
        }
    }
}

#[tokio::test]
async fn metadata_update_enforces_hugepage_capability_for_global_default_and_withdrawal() {
    let state = build_state().await;
    let vm_id = "a10030";
    seed_vm(&state, vm_id, "u-operator").await;
    set_observed_stopped(&state, vm_id).await;
    let token = token_for(&state, "u-operator", "operator");
    sqlx::query("UPDATE hypervisor_settings SET memory_hugepages = 1 WHERE id = 1")
        .execute(&state.pool)
        .await
        .expect("enable global hugepages");

    // Metadata-only update inherits global memory_hugepages=true; absence of
    // the node capability refuses before mutating name/generation/journal.
    let (status, body) = post(
        &state,
        "/v1/vms/metadata",
        Some(&token),
        json!({"vm_id": vm_id, "name": "Blocked Inherited"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{body}");
    assert_eq!(metadata_error_code(&body), Some("FEATURE_UNAVAILABLE"));
    let (name, generation): (String, i64) = sqlx::query_as(
        "SELECT v.display_name, vds.desired_generation FROM vms v \
         JOIN vm_desired_state vds ON vds.vm_id = v.vm_id WHERE v.vm_id = ?",
    )
    .bind(vm_id)
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(name, "VM a10030");
    assert_eq!(generation, 1);
    assert_eq!(operation_count(&state).await, 0);
    assert_eq!(read_vm_hugepage_pair(&state, vm_id).await, (None, None));

    grant_hugepage_capability(&state).await;
    let (status, body) = post(
        &state,
        "/v1/vms/metadata",
        Some(&token),
        json!({"vm_id": vm_id, "name": "Allowed Inherited"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let name: String = sqlx::query_scalar("SELECT display_name FROM vms WHERE vm_id = ?")
        .bind(vm_id)
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(name, "Allowed Inherited");
    finish_metadata_operations(&state, vm_id).await;

    // Withdraw capability after accepted metadata: a subsequent metadata-only
    // update preserving inherited hugepages must fail closed before mutation.
    sqlx::query(
        "UPDATE node_feature_capabilities SET capabilities_json = '[]' WHERE node_id = 'n-1'",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    let before: (String, i64) = sqlx::query_as(
        "SELECT v.display_name, vds.desired_generation FROM vms v \
         JOIN vm_desired_state vds ON vds.vm_id = v.vm_id WHERE v.vm_id = ?",
    )
    .bind(vm_id)
    .fetch_one(&state.pool)
    .await
    .unwrap();
    let operations_before = operation_count(&state).await;
    let (status, body) = post(
        &state,
        "/v1/vms/metadata",
        Some(&token),
        json!({"vm_id": vm_id, "name": "Blocked Withdrawn"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{body}");
    assert_eq!(metadata_error_code(&body), Some("FEATURE_UNAVAILABLE"));
    let after: (String, i64) = sqlx::query_as(
        "SELECT v.display_name, vds.desired_generation FROM vms v \
         JOIN vm_desired_state vds ON vds.vm_id = v.vm_id WHERE v.vm_id = ?",
    )
    .bind(vm_id)
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(after, before);
    assert_eq!(operation_count(&state).await, operations_before);

    // Clearing hugepages to false overrides the global default and needs no
    // capability token.
    let (status, body) = post(
        &state,
        "/v1/vms/metadata",
        Some(&token),
        json!({"vm_id": vm_id, "hypervisor_overrides": {"memory_hugepages": false}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        read_vm_hugepage_pair(&state, vm_id).await,
        (Some(false), None)
    );
}

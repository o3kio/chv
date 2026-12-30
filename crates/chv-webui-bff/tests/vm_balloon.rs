#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! Integration tests for #1254 virtio-balloon BFF create/readback,
//! admin-only audited target mutation, and focused metrics counters.

use std::collections::HashMap;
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

type BalloonCall = (String, u64, Option<String>, String);

struct BalloonMutations {
    pool: chv_controlplane_store::StorePool,
    calls: Mutex<Vec<BalloonCall>>,
    operations: Mutex<HashMap<String, u64>>,
}

impl BalloonMutations {
    fn calls(&self) -> Vec<BalloonCall> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl MutationService for BalloonMutations {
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

    async fn set_vm_balloon_target(
        &self,
        vm_id: String,
        balloon_size_bytes: u64,
        operation_id: Option<String>,
        requested_by: String,
        _audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.calls.lock().unwrap().push((
            vm_id.clone(),
            balloon_size_bytes,
            operation_id.clone(),
            requested_by,
        ));
        if let Some(op) = operation_id.as_deref() {
            let mut operations = self.operations.lock().unwrap();
            if let Some(previous) = operations.get(op) {
                if *previous != balloon_size_bytes {
                    return Err(BffError::Conflict(format!(
                        "operation_id {op} was already used for balloon target {previous}"
                    )));
                }
                return Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse {
                    accepted: true,
                    task_id: op.to_string(),
                    vm_id,
                    summary: format!("balloon target replayed at {balloon_size_bytes} bytes"),
                });
            }
            operations.insert(op.to_string(), balloon_size_bytes);
        }
        sqlx::query(
            "UPDATE vm_desired_state SET balloon_size_bytes = ?, \
             desired_generation = desired_generation + 1 WHERE vm_id = ?",
        )
        .bind(balloon_size_bytes as i64)
        .bind(&vm_id)
        .execute(&self.pool)
        .await
        .map_err(|e| BffError::Internal(format!("update balloon target: {e}")))?;
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse {
            accepted: true,
            task_id: operation_id
                .unwrap_or_else(|| format!("balloon-{vm_id}-{balloon_size_bytes}")),
            vm_id,
            summary: format!("balloon target accepted at {balloon_size_bytes} bytes"),
        })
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
        _vm_id: String,
        _action: String,
        _force: bool,
        _resize_bytes: Option<u64>,
        _expected_generation: Option<u64>,
        _vm_id_param: Option<String>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!()
    }
    async fn snapshot_volume(
        &self,
        _vm_id: String,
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

struct TestState {
    state: AppState,
    mutations: Arc<BalloonMutations>,
}

async fn build_state() -> TestState {
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .connect("sqlite::memory:")
        .await
        .expect("connect in-memory sqlite");
    chv_controlplane_store::run_migrations(&pool, None)
        .await
        .expect("run migrations");
    chv_controlplane_store::test_util::seed_test_firmware_artifact(&pool).await;
    chv_controlplane_store::test_util::seed_test_users(&pool).await;
    let mutations = Arc::new(BalloonMutations {
        pool: pool.clone(),
        calls: Mutex::new(Vec::new()),
        operations: Mutex::new(HashMap::new()),
    });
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
        console_jwt_secret: "test-secret".to_string(),
        console_ticket_signer: None,
        console_transport: None,
        console_legacy_direct_enabled: false,
        monitoring: None,
        monitoring_health: chv_webui_bff::MonitoringHealth::new(),
        agent_runtime_dir: std::path::PathBuf::from("/var/lib/chv/agent"),
        cache: chv_webui_bff::BffCache::new(5),
        clock: Arc::new(SystemClock),
    };
    TestState { state, mutations }
}

fn token(state: &AppState, sub: &str, role: &str) -> String {
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    let claims = chv_webui_bff::auth::Claims {
        sub: sub.to_string(),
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
        &jsonwebtoken::EncodingKey::from_secret(state.jwt_secret.as_bytes()).unwrap(),
    )
    .unwrap()
}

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
         (node_id, architecture, cpu_count, memory_bytes, last_reported_at) \
         VALUES ('n-1', 'x86_64', 8, 17179869184, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .execute(&state.pool)
    .await
    .expect("seed node inventory");
}

async fn seed_vm(
    state: &AppState,
    vm_id: &str,
    memory_bytes: i64,
    balloon: Option<(i64, i64, i64)>,
) {
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES (?, 'n-1', ?, 'u-operator')",
    )
    .bind(vm_id)
    .bind(vm_id)
    .execute(&state.pool)
    .await
    .expect("seed vm");
    let (enabled, size, deflate, reporting) = match balloon {
        Some((size, deflate, reporting)) => {
            (Some(1i64), Some(size), Some(deflate), Some(reporting))
        }
        None => (None, None, None, None),
    };
    sqlx::query(
        "INSERT INTO vm_desired_state \
         (vm_id, desired_generation, desired_status, desired_power_state, target_node_id, \
          cpu_count, memory_bytes, balloon_enabled, balloon_size_bytes, \
          balloon_deflate_on_oom, balloon_free_page_reporting) \
         VALUES (?, 1, 'Active', 'Running', 'n-1', 2, ?, ?, ?, ?, ?)",
    )
    .bind(vm_id)
    .bind(memory_bytes)
    .bind(enabled)
    .bind(size)
    .bind(deflate)
    .bind(reporting)
    .execute(&state.pool)
    .await
    .expect("seed vm desired state");
    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, health_status, node_id, \
          observed_power_state) \
         VALUES (?, 1, 'Running', 'healthy', 'n-1', 'Running')",
    )
    .bind(vm_id)
    .execute(&state.pool)
    .await
    .expect("seed vm observed state");
}

async fn mark_vm_stopped(state: &AppState, vm_id: &str) {
    sqlx::query("UPDATE vm_desired_state SET desired_power_state = 'Stopped' WHERE vm_id = ?")
        .bind(vm_id)
        .execute(&state.pool)
        .await
        .expect("mark vm desired power state stopped");
    sqlx::query(
        "UPDATE vm_observed_state SET runtime_status = 'Stopped', observed_power_state = 'Stopped' \
         WHERE vm_id = ?",
    )
    .bind(vm_id)
    .execute(&state.pool)
    .await
    .expect("mark vm observed power state stopped");
}

async fn post(
    state: &AppState,
    path: &str,
    token: Option<&str>,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let req = builder.body(Body::from(body.to_string())).unwrap();
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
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

async fn balloon_columns(
    state: &AppState,
    display_name: &str,
) -> (Option<i64>, Option<i64>, Option<i64>, Option<i64>) {
    sqlx::query_as(
        "SELECT vds.balloon_enabled, vds.balloon_size_bytes, vds.balloon_deflate_on_oom, \
                vds.balloon_free_page_reporting \
         FROM vm_desired_state vds JOIN vms v ON v.vm_id = vds.vm_id \
         WHERE v.display_name = ?",
    )
    .bind(display_name)
    .fetch_one(&state.pool)
    .await
    .expect("balloon columns")
}

async fn journal_counts(state: &AppState) -> (i64, i64, i64) {
    let vms: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vms")
        .fetch_one(&state.pool)
        .await
        .unwrap();
    let desired: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vm_desired_state")
        .fetch_one(&state.pool)
        .await
        .unwrap();
    let ops: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&state.pool)
        .await
        .unwrap();
    (vms, desired, ops)
}

async fn audit_rows_for_mutate(state: &AppState) -> Vec<(String, Option<String>, String, i64)> {
    sqlx::query_as(
        "SELECT action, resource_id, outcome, status_code FROM audit_log \
         WHERE path = '/v1/vms/mutate' ORDER BY occurred_at_ms ASC, audit_id ASC",
    )
    .fetch_all(&state.pool)
    .await
    .expect("audit rows")
}

#[tokio::test]
async fn vm_create_balloon_absent_defaults_and_invalid_refusal() {
    let test = build_state().await;
    let state = &test.state;
    seed_node(state).await;
    let admin = token(state, "u-admin", "admin");

    // Absent: all four balloon columns stay NULL (pre-#1254 shape).
    let (status, body) = post(
        state,
        "/v1/vms/create",
        Some(&admin),
        serde_json::json!({
            "name": "vm-bare",
            "image_ref": "/tmp/bare.img",
            "memory_bytes": 4096
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        balloon_columns(state, "vm-bare").await,
        (None, None, None, None)
    );

    // Explicit object (including all defaults) is preserved verbatim.
    let (status, body) = post(
        state,
        "/v1/vms/create",
        Some(&admin),
        serde_json::json!({
            "name": "vm-defaults",
            "image_ref": "/tmp/defaults.img",
            "memory_bytes": 4096,
            "balloon": {
                "enabled": true,
                "size_bytes": 0,
                "deflate_on_oom": true,
                "free_page_reporting": true
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        balloon_columns(state, "vm-defaults").await,
        (Some(1), Some(0), Some(1), Some(1))
    );

    let (status, body) = post(
        state,
        "/v1/vms/create",
        Some(&admin),
        serde_json::json!({
            "name": "vm-custom",
            "image_ref": "/tmp/custom.img",
            "memory_bytes": 4096,
            "balloon": {
                "enabled": true,
                "size_bytes": 1024,
                "deflate_on_oom": false,
                "free_page_reporting": false
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        balloon_columns(state, "vm-custom").await,
        (Some(1), Some(1024), Some(0), Some(0))
    );

    // Invalid shape/bounds are refused before any transaction or journal row.
    let before = journal_counts(state).await;
    for (label, balloon) in [
        ("at-ram", serde_json::json!({"size_bytes": 4096})),
        ("over-ram", serde_json::json!({"size_bytes": 4097})),
        ("disabled", serde_json::json!({"enabled": false})),
        (
            "unknown-field",
            serde_json::json!({"size_bytes": 1, "mystery": true}),
        ),
        ("wrong-type", serde_json::json!({"size_bytes": "1024"})),
        ("negative", serde_json::json!({"size_bytes": -1})),
        (
            "signed-overflow",
            serde_json::json!({"size_bytes": 18446744073709551615u64}),
        ),
        ("not-object", serde_json::json!("yes")),
    ] {
        let (status, body) = post(
            state,
            "/v1/vms/create",
            Some(&admin),
            serde_json::json!({
                "name": format!("vm-bad-{label}"),
                "image_ref": "/tmp/bad.img",
                "memory_bytes": 4096,
                "balloon": balloon
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {body}");
        assert_eq!(
            journal_counts(state).await,
            before,
            "{label}: invalid balloon create must journal nothing"
        );
    }
}

#[tokio::test]
async fn vm_readback_projects_balloon_truthfully_and_null_when_absent() {
    let test = build_state().await;
    let state = &test.state;
    seed_node(state).await;
    let admin = token(state, "u-admin", "admin");

    let (status, created) = post(
        state,
        "/v1/vms/create",
        Some(&admin),
        serde_json::json!({
            "name": "vm-readback",
            "image_ref": "/tmp/readback.img",
            "memory_bytes": 4096,
            "balloon": {
                "enabled": true,
                "size_bytes": 512,
                "deflate_on_oom": false,
                "free_page_reporting": true
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let vm_id = created["vm_id"].as_str().expect("vm_id").to_string();

    let (status, detail) = post(
        state,
        "/v1/vms/get",
        Some(&admin),
        serde_json::json!({ "vm_id": vm_id }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let summary = &detail["summary"];
    assert_eq!(summary["configured_memory_bytes"], 4096);
    assert_eq!(summary["memory_actual_bytes"], serde_json::Value::Null);
    assert_eq!(
        summary["balloon"],
        serde_json::json!({
            "enabled": true,
            "size_bytes": 512,
            "target_size_bytes": 512,
            "deflate_on_oom": false,
            "free_page_reporting": true,
            "target_source": "desired",
            "actual_memory_bytes": null
        })
    );

    let (status, listed) = post(state, "/v1/vms", Some(&admin), serde_json::json!({})).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let item = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["vm_id"] == vm_id)
        .expect("created VM listed");
    assert_eq!(item["configured_memory_bytes"], 4096);
    assert_eq!(item["memory_actual_bytes"], serde_json::Value::Null);
    assert_eq!(item["balloon"], summary["balloon"]);

    let (status, plain) = post(
        state,
        "/v1/vms/create",
        Some(&admin),
        serde_json::json!({
            "name": "vm-plain",
            "image_ref": "/tmp/plain.img",
            "memory_bytes": 4096
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plain}");
    let plain_id = plain["vm_id"].as_str().expect("vm_id").to_string();
    let (status, detail) = post(
        state,
        "/v1/vms/get",
        Some(&admin),
        serde_json::json!({ "vm_id": plain_id }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["summary"]["balloon"], serde_json::Value::Null);
    assert_eq!(
        detail["summary"]["memory_actual_bytes"],
        serde_json::Value::Null
    );
}

#[tokio::test]
async fn readback_and_metrics_project_live_actual_memory_reported_and_absent() {
    let test = build_state().await;
    let state = &test.state;
    seed_node(state).await;
    seed_vm(state, "vm-reported", 4096, Some((512, 1, 1))).await;
    seed_vm(state, "vm-absent", 4096, Some((0, 1, 1))).await;
    sqlx::query(
        "UPDATE vm_observed_state SET memory_actual_bytes = 3072 WHERE vm_id = 'vm-reported'",
    )
    .execute(&state.pool)
    .await
    .expect("seed live actual memory");
    sqlx::query(
        "INSERT INTO vm_metrics \
         (vm_id, collected_at, cpu_percent, memory_bytes_used, memory_bytes_total, \
          memory_actual_bytes) VALUES \
         ('vm-reported', '2026-01-01T00:00:00Z', 10.0, 2048, 4096, 3072), \
         ('vm-absent', '2026-01-01T00:00:00Z', 5.0, 1024, 4096, NULL)",
    )
    .execute(&state.pool)
    .await
    .expect("seed metrics");

    let admin = token(state, "u-admin", "admin");
    let (status, detail) = post(
        state,
        "/v1/vms/get",
        Some(&admin),
        serde_json::json!({ "vm_id": "vm-reported" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let summary = &detail["summary"];
    assert_eq!(summary["configured_memory_bytes"], 4096);
    assert_eq!(summary["memory_actual_bytes"], 3072);
    assert_eq!(summary["balloon"]["target_size_bytes"], 512);
    assert_eq!(summary["balloon"]["actual_memory_bytes"], 3072);

    let (status, listed) = post(state, "/v1/vms", Some(&admin), serde_json::json!({})).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let reported = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["vm_id"] == "vm-reported")
        .expect("reported VM listed");
    assert_eq!(reported["memory_actual_bytes"], 3072);
    assert_eq!(reported["balloon"]["actual_memory_bytes"], 3072);
    let absent = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["vm_id"] == "vm-absent")
        .expect("absent VM listed");
    assert_eq!(absent["memory_actual_bytes"], serde_json::Value::Null);
    assert_eq!(
        absent["balloon"]["actual_memory_bytes"],
        serde_json::Value::Null,
        "absent actual memory is truthful null, never 0"
    );

    // Mutation readback keeps target and live actual separate.
    let (status, body) = post(
        state,
        "/v1/vms/mutate",
        Some(&admin),
        serde_json::json!({
            "vm_id": "vm-reported",
            "action": "balloon",
            "balloon_size_bytes": 1024
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["memory_actual_bytes"], 3072);
    assert_eq!(body["balloon"]["target_size_bytes"], 1024);
    assert_eq!(body["balloon"]["actual_memory_bytes"], 3072);

    let operator = token(state, "u-operator", "operator");
    let (status, metrics) =
        post(state, "/v1/metrics", Some(&operator), serde_json::json!({})).await;
    assert_eq!(status, StatusCode::OK, "{metrics}");
    let top = metrics["top_consumers"].as_array().expect("top_consumers");
    let reported_metric = top
        .iter()
        .find(|row| row["vm_id"] == "vm-reported")
        .expect("reported metric row");
    assert_eq!(reported_metric["memory_actual_bytes"], 3072);
    let absent_metric = top
        .iter()
        .find(|row| row["vm_id"] == "vm-absent")
        .expect("absent metric row");
    assert_eq!(
        absent_metric["memory_actual_bytes"],
        serde_json::Value::Null
    );
}

#[tokio::test]
async fn routed_balloon_mutation_is_admin_only_audited_and_rejects_non_admin() {
    for (sub, role) in [("u-operator", "operator"), ("u-viewer", "viewer")] {
        let test = build_state().await;
        let state = &test.state;
        seed_node(state).await;
        seed_vm(state, "vm-a", 4096, Some((0, 1, 1))).await;
        let denied = token(state, sub, role);

        let (status, body) = post(
            state,
            "/v1/vms/mutate",
            Some(&denied),
            serde_json::json!({
                "vm_id": "vm-a",
                "action": "balloon",
                "balloon_size_bytes": 1024
            }),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{role}: {body}");
        assert!(test.mutations.calls().is_empty(), "{role}");
        let rows = audit_rows_for_mutate(state).await;
        assert_eq!(rows.len(), 1, "{role}: denial audited once");
        assert_eq!(rows[0].2, "denied");
        assert_eq!(rows[0].3, 403);
        let stored: i64 = sqlx::query_scalar(
            "SELECT balloon_size_bytes FROM vm_desired_state WHERE vm_id = 'vm-a'",
        )
        .fetch_one(&state.pool)
        .await
        .unwrap();
        assert_eq!(stored, 0, "{role}: denied mutation leaves target intact");
    }
}

#[tokio::test]
async fn routed_balloon_mutation_validates_refuses_and_journals_nothing() {
    let test = build_state().await;
    let state = &test.state;
    seed_node(state).await;
    seed_vm(state, "vm-a", 4096, Some((0, 1, 1))).await;
    seed_vm(state, "vm-plain", 4096, None).await;
    let admin = token(state, "u-admin", "admin");

    let cases = [
        (
            "missing-target",
            serde_json::json!({"vm_id": "vm-a", "action": "balloon"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "negative",
            serde_json::json!({"vm_id": "vm-a", "action": "balloon", "balloon_size_bytes": -1}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "string",
            serde_json::json!({"vm_id": "vm-a", "action": "balloon", "balloon_size_bytes": "1024"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "float",
            serde_json::json!({"vm_id": "vm-a", "action": "balloon", "balloon_size_bytes": 1.5}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "too-large",
            serde_json::json!({"vm_id": "vm-a", "action": "balloon", "balloon_size_bytes": u64::MAX}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "at-ram",
            serde_json::json!({"vm_id": "vm-a", "action": "balloon", "balloon_size_bytes": 4096}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "over-ram",
            serde_json::json!({"vm_id": "vm-a", "action": "balloon", "balloon_size_bytes": 4097}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "field-on-other-action",
            serde_json::json!({
                "vm_id": "vm-a", "action": "start", "balloon_size_bytes": 1024
            }),
            StatusCode::BAD_REQUEST,
        ),
        (
            "lacks-balloon",
            serde_json::json!({
                "vm_id": "vm-plain", "action": "balloon", "balloon_size_bytes": 1024
            }),
            StatusCode::CONFLICT,
        ),
        (
            "unknown-vm",
            serde_json::json!({
                "vm_id": "vm-missing", "action": "balloon", "balloon_size_bytes": 1024
            }),
            StatusCode::NOT_FOUND,
        ),
    ];
    for (label, payload, expected) in cases {
        let (status, body) = post(state, "/v1/vms/mutate", Some(&admin), payload).await;
        assert_eq!(status, expected, "{label}: {body}");
    }
    assert!(
        test.mutations.calls().is_empty(),
        "invalid/refused requests must never reach the mutation adapter: {:?}",
        test.mutations.calls()
    );
    let staged: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM vm_desired_state WHERE vm_id IN ('vm-a', 'vm-plain') \
         AND desired_generation != 1",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(staged, 0, "refused requests must not bump generation");
}

#[tokio::test]
async fn routed_balloon_mutation_refuses_non_running_power_states() {
    let test = build_state().await;
    let state = &test.state;
    seed_node(state).await;
    seed_vm(state, "vm-a", 4096, Some((0, 1, 1))).await;
    let admin = token(state, "u-admin", "admin");

    for (label, desired, observed, expected_code) in [
        (
            "stopped",
            "Stopped",
            Some("Stopped"),
            "BALLOON_TARGET_VM_NOT_RUNNING",
        ),
        (
            "paused",
            "Running",
            Some("Paused"),
            "BALLOON_TARGET_VM_NOT_RUNNING",
        ),
        (
            "unknown",
            "Running",
            Some("Unknown"),
            "BALLOON_TARGET_VM_STATE_UNOBSERVED",
        ),
        (
            "desired-unknown",
            "Unknown",
            Some("Running"),
            "BALLOON_TARGET_VM_STATE_UNOBSERVED",
        ),
        (
            "missing-observed",
            "Running",
            None,
            "BALLOON_TARGET_VM_STATE_UNOBSERVED",
        ),
    ] {
        sqlx::query("UPDATE vm_desired_state SET desired_power_state = ? WHERE vm_id = 'vm-a'")
            .bind(desired)
            .execute(&state.pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM vm_observed_state WHERE vm_id = 'vm-a'")
            .execute(&state.pool)
            .await
            .unwrap();
        if let Some(observed) = observed {
            sqlx::query(
                "INSERT INTO vm_observed_state \
                 (vm_id, observed_generation, runtime_status, health_status, node_id, \
                  observed_power_state) \
                 VALUES ('vm-a', 1, 'Running', 'healthy', 'n-1', ?)",
            )
            .bind(observed)
            .execute(&state.pool)
            .await
            .unwrap();
        }
        let (status, body) = post(
            state,
            "/v1/vms/mutate",
            Some(&admin),
            serde_json::json!({
                "vm_id": "vm-a",
                "action": "balloon",
                "balloon_size_bytes": 1024
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{label}: {body}");
        assert_eq!(body["code"], expected_code, "{label}: {body}");
        let stored: i64 = sqlx::query_scalar(
            "SELECT balloon_size_bytes FROM vm_desired_state WHERE vm_id = 'vm-a'",
        )
        .fetch_one(&state.pool)
        .await
        .unwrap();
        assert_eq!(stored, 0, "{label}: target intact");
    }
    assert!(
        test.mutations.calls().is_empty(),
        "non-running refusals must never reach the mutation adapter: {:?}",
        test.mutations.calls()
    );
}

#[tokio::test]
async fn routed_balloon_mutation_accepts_replays_and_audits_truthful_readback() {
    let test = build_state().await;
    let state = &test.state;
    seed_node(state).await;
    seed_vm(state, "vm-a", 4096, Some((0, 1, 1))).await;
    let admin = token(state, "u-admin", "admin");
    let payload = serde_json::json!({
        "vm_id": "vm-a",
        "action": "balloon",
        "balloon_size_bytes": 1024,
        "operation_id": "balloon-op-1"
    });

    let (status, body) = post(state, "/v1/vms/mutate", Some(&admin), payload.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accepted"], true);
    assert_eq!(body["task_id"], "balloon-op-1");
    assert_eq!(body["vm_id"], "vm-a");
    assert_eq!(body["memory_actual_bytes"], serde_json::Value::Null);
    assert_eq!(
        body["balloon"],
        serde_json::json!({
            "enabled": true,
            "size_bytes": 1024,
            "target_size_bytes": 1024,
            "deflate_on_oom": true,
            "free_page_reporting": true,
            "target_source": "desired",
            "actual_memory_bytes": null,
            "configured_memory_bytes": 4096
        })
    );
    assert_eq!(
        test.mutations.calls(),
        vec![(
            "vm-a".to_string(),
            1024,
            Some("balloon-op-1".to_string()),
            "u-admin".to_string()
        )]
    );
    let rows = audit_rows_for_mutate(state).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "vm.mutate");
    assert_eq!(rows[0].1.as_deref(), Some("vm-a"));
    assert_eq!(rows[0].2, "success");
    assert_eq!(rows[0].3, 200);

    // Exact replay with the same operation id is idempotent at the adapter
    // and returns the same accepted task + target.
    let (status, replay) = post(state, "/v1/vms/mutate", Some(&admin), payload).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["task_id"], "balloon-op-1");
    assert_eq!(replay["balloon"]["target_size_bytes"], 1024);
    let stored: i64 =
        sqlx::query_scalar("SELECT balloon_size_bytes FROM vm_desired_state WHERE vm_id = 'vm-a'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(stored, 1024, "replay must not change the target");

    // Reusing the same operation id with a different target is a typed 409.
    let (status, conflict) = post(
        state,
        "/v1/vms/mutate",
        Some(&admin),
        serde_json::json!({
            "vm_id": "vm-a",
            "action": "balloon",
            "balloon_size_bytes": 2048,
            "operation_id": "balloon-op-1"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    let stored: i64 =
        sqlx::query_scalar("SELECT balloon_size_bytes FROM vm_desired_state WHERE vm_id = 'vm-a'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(stored, 1024, "conflicting replay must leave target intact");
}

#[tokio::test]
async fn metrics_expose_balloon_configured_and_targeted_counts() {
    let test = build_state().await;
    let state = &test.state;
    seed_node(state).await;
    seed_vm(state, "vm-zero", 4096, Some((0, 1, 1))).await;
    seed_vm(state, "vm-targeted", 4096, Some((512, 1, 1))).await;
    seed_vm(state, "vm-plain", 4096, None).await;
    let operator = token(state, "u-operator", "operator");

    let (status, body) = post(state, "/v1/metrics", Some(&operator), serde_json::json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["vms"]["total"], 3);
    assert_eq!(body["vms"]["balloon_configured"], 2);
    assert_eq!(body["vms"]["balloon_targeted"], 1);
}

#[tokio::test]
async fn routed_balloon_mutation_exact_replay_survives_stop_and_pause() {
    let test = build_state().await;
    let state = &test.state;
    seed_node(state).await;
    seed_vm(state, "vm-a", 4096, Some((0, 1, 1))).await;
    seed_vm(state, "vm-other", 4096, Some((0, 1, 1))).await;
    let admin = token(state, "u-admin", "admin");
    let payload = serde_json::json!({
        "vm_id": "vm-a",
        "action": "balloon",
        "balloon_size_bytes": 1024,
        "operation_id": "balloon-op-replay"
    });

    let (status, first) = post(state, "/v1/vms/mutate", Some(&admin), payload.clone()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["task_id"], "balloon-op-replay");
    // Seed the durable CP journal row for the accepted caller operation.
    sqlx::query(
        r#"INSERT INTO operations
           (operation_id, idempotency_key, resource_kind, resource_id,
            operation_type, status, correlation_id, requested_at)
       VALUES ('ResizeVm-balloon-op-replay', 'request:balloon-op-replay', 'vm', 'vm-a',
               'ResizeVm', 'Accepted', 'balloon_bytes=1024',
               strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
    )
    .execute(&state.pool)
    .await
    .expect("seed durable resize operation");
    sqlx::query(
        r#"INSERT INTO operations
           (operation_id, idempotency_key, resource_kind, resource_id,
            operation_type, status, correlation_id, requested_at)
       VALUES ('StopVm-balloon-wrong-type', 'request:balloon-op-wrong-type', 'vm', 'vm-a',
               'StopVm', 'Accepted', NULL,
               strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
    )
    .execute(&state.pool)
    .await
    .expect("seed unrelated operation for type-conflict check");
    let (generation_before, target_before): (i64, Option<i64>) = sqlx::query_as(
        "SELECT desired_generation, balloon_size_bytes \
     FROM vm_desired_state WHERE vm_id = 'vm-a'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(target_before, Some(1024));
    let operations_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(operations_before, 2);

    for (label, desired, observed) in [
        ("stopped", "Stopped", "Stopped"),
        ("paused", "Running", "Paused"),
    ] {
        sqlx::query("UPDATE vm_desired_state SET desired_power_state = ? WHERE vm_id = 'vm-a'")
            .bind(desired)
            .execute(&state.pool)
            .await
            .unwrap();
        sqlx::query("UPDATE vm_observed_state SET observed_power_state = ? WHERE vm_id = 'vm-a'")
            .bind(observed)
            .execute(&state.pool)
            .await
            .unwrap();

        let calls_before = test.mutations.calls().len();
        let (status, replay) = post(state, "/v1/vms/mutate", Some(&admin), payload.clone()).await;
        assert_eq!(status, StatusCode::OK, "{label}: {replay}");
        assert_eq!(replay["task_id"], "balloon-op-replay", "{label}");
        assert_eq!(
            test.mutations.calls().len(),
            calls_before + 1,
            "{label}: exact replay reaches the adapter (gate bypassed)"
        );
        let (generation_now, target_now): (i64, Option<i64>) = sqlx::query_as(
            "SELECT desired_generation, balloon_size_bytes \
         FROM vm_desired_state WHERE vm_id = 'vm-a'",
        )
        .fetch_one(&state.pool)
        .await
        .unwrap();
        assert_eq!(
            (generation_now, target_now),
            (generation_before, target_before),
            "{label}: replay leaves target/generation unchanged"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM operations")
                .fetch_one(&state.pool)
                .await
                .unwrap(),
            operations_before,
            "{label}: replay must not journal operations"
        );

        // Mismatched target, VM, and operation type conflict before adapter.
        let calls_before_conflicts = test.mutations.calls().len();
        for (conflict_label, body) in [
            (
                "target",
                serde_json::json!({
                    "vm_id": "vm-a",
                    "action": "balloon",
                    "balloon_size_bytes": 2048,
                    "operation_id": "balloon-op-replay"
                }),
            ),
            (
                "vm",
                serde_json::json!({
                    "vm_id": "vm-other",
                    "action": "balloon",
                    "balloon_size_bytes": 1024,
                    "operation_id": "balloon-op-replay"
                }),
            ),
            (
                "type",
                serde_json::json!({
                    "vm_id": "vm-a",
                    "action": "balloon",
                    "balloon_size_bytes": 1024,
                    "operation_id": "balloon-op-wrong-type"
                }),
            ),
        ] {
            let (status, response) = post(state, "/v1/vms/mutate", Some(&admin), body).await;
            assert_eq!(
                status,
                StatusCode::CONFLICT,
                "{label}/{conflict_label}: {response}"
            );
        }
        assert_eq!(
            test.mutations.calls().len(),
            calls_before_conflicts,
            "{label}: conflicts must not reach the adapter"
        );

        // Fresh stopped/paused operation id still refuses typed before adapter.
        let (status, refusal) = post(
            state,
            "/v1/vms/mutate",
            Some(&admin),
            serde_json::json!({
                "vm_id": "vm-a",
                "action": "balloon",
                "balloon_size_bytes": 1024,
                "operation_id": "balloon-op-fresh-non-running"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{label}: {refusal}");
        assert_eq!(
            refusal["code"], "BALLOON_TARGET_VM_NOT_RUNNING",
            "{label}: {refusal}"
        );
        assert_eq!(
            test.mutations.calls().len(),
            calls_before_conflicts,
            "{label}: fresh non-running refusal must not reach adapter"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM operations")
                .fetch_one(&state.pool)
                .await
                .unwrap(),
            operations_before,
            "{label}: refusal must not journal operations"
        );
        let (generation_after, target_after): (i64, Option<i64>) = sqlx::query_as(
            "SELECT desired_generation, balloon_size_bytes \
         FROM vm_desired_state WHERE vm_id = 'vm-a'",
        )
        .fetch_one(&state.pool)
        .await
        .unwrap();
        assert_eq!(
            (generation_after, target_after),
            (generation_before, target_before),
            "{label}: refusal leaves target/generation intact"
        );
    }
}

/// #1254 / ADR-054: compute resize must reject a memory target at or below the
/// persisted balloon target before any quota/operation/desired-state mutation,
/// while a growth above the balloon target is accepted.
#[tokio::test]
async fn routed_resize_vm_refuses_memory_at_or_below_balloon_before_mutation() {
    let test = build_state().await;
    let state = &test.state;
    seed_node(state).await;
    let mib = 1024 * 1024i64;
    let vm_id = "vm-balloon-resize";
    seed_vm(state, vm_id, 1024 * mib, Some((512 * mib, 1, 1))).await;
    mark_vm_stopped(state, vm_id).await;
    let admin = token(state, "u-admin", "admin");

    let before: (i64, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT desired_generation, memory_bytes, balloon_enabled, balloon_size_bytes \
         FROM vm_desired_state WHERE vm_id = ?",
    )
    .bind(vm_id)
    .fetch_one(&state.pool)
    .await
    .expect("read desired state before refusals");

    for (label, memory_mb) in [("equal", 512i64), ("below", 256i64)] {
        let (status, body) = post(
            state,
            "/v1/vms/resize",
            Some(&admin),
            serde_json::json!({ "vm_id": vm_id, "memory_mb": memory_mb }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {body}");
        assert_eq!(body["code"], "BAD_REQUEST", "{label}: {body}");
        assert!(
            body["message"]
                .as_str()
                .is_some_and(|message| message.contains("balloon")),
            "{label}: refusal must name the balloon bound: {body}"
        );
    }

    let after_refusals: (i64, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT desired_generation, memory_bytes, balloon_enabled, balloon_size_bytes \
         FROM vm_desired_state WHERE vm_id = ?",
    )
    .bind(vm_id)
    .fetch_one(&state.pool)
    .await
    .expect("read desired state after refusals");
    assert_eq!(
        after_refusals, before,
        "refused resize must not mutate desired state"
    );
    let opts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE resource_id = ?")
        .bind(vm_id)
        .fetch_one(&state.pool)
        .await
        .expect("count resize operations");
    assert_eq!(opts, 0, "refused resize must journal no operation");

    // Growth strictly above the balloon target is allowed and preserves the
    // configured balloon target.
    let (status, body) = post(
        state,
        "/v1/vms/resize",
        Some(&admin),
        serde_json::json!({ "vm_id": vm_id, "memory_mb": 2048 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "growth above balloon: {body}");
    let task_id = body["task_id"].as_str().expect("task_id").to_string();
    let after_growth: (Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT memory_bytes, balloon_size_bytes FROM vm_desired_state WHERE vm_id = ?",
    )
    .bind(vm_id)
    .fetch_one(&state.pool)
    .await
    .expect("read desired state after growth");
    assert_eq!(after_growth, (Some(2048 * mib), Some(512 * mib)));

    // #406 replay semantics: a same-args retry still replays the recorded
    // outcome even if the persisted balloon was later changed above the
    // requested memory; the invariant guard runs after the replay gate.
    sqlx::query("UPDATE vm_desired_state SET balloon_size_bytes = ? WHERE vm_id = ?")
        .bind(4096 * mib)
        .bind(vm_id)
        .execute(&state.pool)
        .await
        .expect("simulate later balloon reconfiguration");
    let (status, replay) = post(
        state,
        "/v1/vms/resize",
        Some(&admin),
        serde_json::json!({ "vm_id": vm_id, "memory_mb": 2048 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "same-args replay: {replay}");
    assert_eq!(replay["task_id"].as_str(), Some(task_id.as_str()));
}

/// #1254 / ADR-054: shrinking memory is allowed when the VM has no balloon
/// device (NULL/absent) or the persisted balloon is disabled.
#[tokio::test]
async fn routed_resize_vm_allows_shrink_without_enabled_balloon() {
    let test = build_state().await;
    let state = &test.state;
    seed_node(state).await;
    let mib = 1024 * 1024i64;
    seed_vm(state, "vm-bare-shrink", 1024 * mib, None).await;
    seed_vm(
        state,
        "vm-disabled-balloon-shrink",
        1024 * mib,
        Some((512 * mib, 1, 1)),
    )
    .await;
    sqlx::query(
        "UPDATE vm_desired_state SET balloon_enabled = 0 \
         WHERE vm_id = 'vm-disabled-balloon-shrink'",
    )
    .execute(&state.pool)
    .await
    .expect("disable persisted balloon");
    mark_vm_stopped(state, "vm-bare-shrink").await;
    mark_vm_stopped(state, "vm-disabled-balloon-shrink").await;
    let admin = token(state, "u-admin", "admin");

    for (vm_id, expected_enabled) in [
        ("vm-bare-shrink", None),
        ("vm-disabled-balloon-shrink", Some(0i64)),
    ] {
        let (status, body) = post(
            state,
            "/v1/vms/resize",
            Some(&admin),
            serde_json::json!({ "vm_id": vm_id, "memory_mb": 256 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{vm_id}: {body}");
        let stored: (Option<i64>, Option<i64>) = sqlx::query_as(
            "SELECT memory_bytes, balloon_enabled FROM vm_desired_state WHERE vm_id = ?",
        )
        .bind(vm_id)
        .fetch_one(&state.pool)
        .await
        .expect("read desired state after shrink");
        assert_eq!(stored, (Some(256 * mib), expected_enabled), "{vm_id}");
    }
}

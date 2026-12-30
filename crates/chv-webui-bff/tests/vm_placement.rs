#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! cluster-1.0 E05: placement on the production create surface.
//!
//! Pins the contract (docs/specs/contracts/chv-cluster-api-v1.md §3.6):
//! explicit placement when more than one node is schedulable, implicit
//! placement only when exactly one is, `least-allocated` with the
//! documented vCPU-then-memory-then-node-id tie-break, binding storage /
//! capacity / anti-affinity, typed refusals before journaling, and the
//! durable `placement_decisions` record.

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

async fn seed_jwt(state: &AppState) -> String {
    let user_id = "u-operator";
    sqlx::query(
        "INSERT INTO users (user_id, username, password_hash, role, must_change_password) \
         VALUES (?, 'operator', 'x', 'operator', 0)",
    )
    .bind(user_id)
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
        username: "operator".to_string(),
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

/// A schedulable node: fresh `TenantReady`/`healthy` evidence plus
/// inventory advertising `cpu`/`memory`.
async fn seed_node(state: &AppState, node_id: &str, cpu: i64, memory: i64) {
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
        .bind(node_id)
        .bind(node_id)
        .bind(node_id)
        .execute(&state.pool)
        .await
        .expect("seed node");
    sqlx::query(
        "INSERT INTO node_observed_state \
         (node_id, observed_generation, observed_state, health_status, runtime_status, last_seen_at) \
         VALUES (?, 1, 'TenantReady', 'healthy', 'Running', strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(node_id)
    .execute(&state.pool)
    .await
    .expect("seed node observed state");
    sqlx::query(
        "INSERT INTO node_inventory \
         (node_id, architecture, cpu_count, memory_bytes, last_reported_at) \
         VALUES (?, 'x86_64', ?, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(node_id)
    .bind(cpu)
    .bind(memory)
    .execute(&state.pool)
    .await
    .expect("seed node inventory");
}

/// A recorded VM consuming `cpu`/`memory` on `node_id` (committed
/// capacity input for least-allocated).
async fn seed_vm(state: &AppState, vm_id: &str, node_id: &str, cpu: i64, memory: i64) {
    sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?, ?, ?)")
        .bind(vm_id)
        .bind(node_id)
        .bind(vm_id)
        .execute(&state.pool)
        .await
        .expect("seed vm");
    sqlx::query(
        "INSERT INTO vm_desired_state \
         (vm_id, desired_generation, cpu_count, memory_bytes, target_node_id) \
         VALUES (?, 1, ?, ?, ?)",
    )
    .bind(vm_id)
    .bind(cpu)
    .bind(memory)
    .bind(node_id)
    .execute(&state.pool)
    .await
    .expect("seed desired state");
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
    let response = app.oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
    };
    (status, body)
}

async fn create_vm(state: &AppState, token: &str, body: &str) -> (StatusCode, serde_json::Value) {
    post_with_token(state.clone(), "/v1/vms/create", token, body).await
}

async fn count(state: &AppState, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
        .fetch_one(&state.pool)
        .await
        .unwrap()
}

async fn assert_create_journaled_nothing(state: &AppState) {
    for table in [
        "vms",
        "vm_desired_state",
        "volumes",
        "volume_desired_state",
        "operations",
        "placement_decisions",
    ] {
        assert_eq!(
            count(state, table).await,
            0,
            "a refused create must not journal {table}"
        );
    }
}

fn payload(name: &str, extra: &str) -> String {
    format!(r#"{{"name":"{name}","image_ref":"/tmp/x.img"{extra}}}"#)
}

#[tokio::test]
async fn multi_schedulable_without_node_is_invalid_argument() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state, "n-a", 8, 8 * 1024 * 1024 * 1024).await;
    seed_node(&state, "n-b", 8, 8 * 1024 * 1024 * 1024).await;

    let (status, body) = create_vm(&state, &token, &payload("vm-x", "")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "INVALID_ARGUMENT", "{body}");
    assert!(
        body["message"]
            .as_str()
            .unwrap_or_default()
            .contains("least-allocated"),
        "the refusal must teach the opt-in: {body}"
    );
    assert_create_journaled_nothing(&state).await;
}

#[tokio::test]
async fn single_schedulable_places_implicitly() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state, "n-only", 8, 8 * 1024 * 1024 * 1024).await;

    let (status, body) = create_vm(&state, &token, &payload("vm-only", "")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let vm_id = body["vm_id"].as_str().expect("vm_id");
    let (node_id, generation): (String, i64) =
        sqlx::query_as("SELECT node_id, placement_generation FROM vms WHERE vm_id = ?")
            .bind(vm_id)
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(node_id, "n-only");
    assert_eq!(generation, 1, "create is the first placement commit");

    let (chosen, policy): (String, String) =
        sqlx::query_as("SELECT chosen_node_id, policy FROM placement_decisions WHERE vm_id = ?")
            .bind(vm_id)
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(chosen, "n-only");
    assert_eq!(policy, "implicit");
}

#[tokio::test]
async fn least_allocated_picks_lowest_ratio_and_journals_the_decision() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state, "n-a", 8, 8 * 1024 * 1024 * 1024).await;
    seed_node(&state, "n-b", 8, 8 * 1024 * 1024 * 1024).await;
    // n-a is three-quarters committed; n-b is empty.
    seed_vm(&state, "vm-existing", "n-a", 6, 1024).await;

    let (status, body) = create_vm(
        &state,
        &token,
        &payload("vm-auto", r#","placement":{"policy":"least-allocated"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let vm_id = body["vm_id"].as_str().expect("vm_id");
    let node_id: String = sqlx::query_scalar("SELECT node_id FROM vms WHERE vm_id = ?")
        .bind(vm_id)
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(node_id, "n-b");

    let candidates: String =
        sqlx::query_scalar("SELECT candidate_nodes_json FROM placement_decisions WHERE vm_id = ?")
            .bind(vm_id)
            .fetch_one(&state.pool)
            .await
            .unwrap();
    let candidates: serde_json::Value = serde_json::from_str(&candidates).unwrap();
    assert_eq!(candidates.as_array().map(Vec::len), Some(2));
    let n_a = candidates
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["node_id"] == "n-a")
        .expect("n-a candidate");
    assert_eq!(n_a["committed_cpu"], 6);
    assert!(
        n_a["cpu_ratio"].as_f64().unwrap() > 0.7,
        "candidate ratios are audit evidence: {n_a}"
    );
}

async fn seed_template(state: &AppState) {
    sqlx::query(
        "INSERT INTO vm_templates (template_id, name, cpu_count, memory_bytes, disk_size_bytes) \
         VALUES ('tpl-1', 'tpl-one', 1, 536870912, 10737418240)",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm_template");
}

async fn clone_template(
    state: &AppState,
    token: &str,
    body: &str,
) -> (StatusCode, serde_json::Value) {
    post_with_token(state.clone(), "/v1/vm-templates/tpl-1/clone", token, body).await
}

#[tokio::test]
async fn template_instantiation_obeys_explicit_node_requirement() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state, "n-a", 8, 8 * 1024 * 1024 * 1024).await;
    seed_node(&state, "n-b", 8, 8 * 1024 * 1024 * 1024).await;
    seed_template(&state).await;

    let (status, body) = clone_template(&state, &token, r#"{"name":"inst-one"}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "INVALID_ARGUMENT", "{body}");
    assert_eq!(count(&state, "vms").await, 0, "a refusal journals nothing");
}

#[tokio::test]
async fn template_instantiation_refuses_a_draining_node_and_journals_the_decision() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state, "n-a", 8, 8 * 1024 * 1024 * 1024).await;
    seed_node(&state, "n-drain", 8, 8 * 1024 * 1024 * 1024).await;
    seed_template(&state).await;
    sqlx::query(
        "INSERT INTO node_desired_state \
         (node_id, desired_generation, desired_state, scheduling_paused) \
         VALUES ('n-drain', 1, 'Draining', 0)",
    )
    .execute(&state.pool)
    .await
    .expect("mark node draining");

    let (status, body) = clone_template(
        &state,
        &token,
        r#"{"name":"inst-drain","node_id":"n-drain"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "NODE_NOT_SCHEDULABLE", "{body}");

    let (status, body) = clone_template(
        &state,
        &token,
        r#"{"name":"inst-ok","placement":{"policy":"least-allocated"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let vm_id = body["vm_id"].as_str().expect("vm_id");
    let node_id: String = sqlx::query_scalar("SELECT node_id FROM vms WHERE vm_id = ?")
        .bind(vm_id)
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(node_id, "n-a");
    let (chosen, policy): (String, String) =
        sqlx::query_as("SELECT chosen_node_id, policy FROM placement_decisions WHERE vm_id = ?")
            .bind(vm_id)
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(chosen, "n-a");
    assert_eq!(policy, "least-allocated");
}

#[tokio::test]
async fn explicit_unschedulable_node_is_refused() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state, "n-a", 8, 8 * 1024 * 1024 * 1024).await;
    sqlx::query(
        "INSERT INTO node_desired_state \
         (node_id, desired_generation, desired_state, scheduling_paused) \
         VALUES ('n-a', 1, 'TenantReady', 1)",
    )
    .execute(&state.pool)
    .await
    .unwrap();

    let (status, body) =
        create_vm(&state, &token, &payload("vm-paused", r#","node_id":"n-a""#)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "NODE_NOT_SCHEDULABLE", "{body}");
    assert_create_journaled_nothing(&state).await;
}

#[tokio::test]
async fn capacity_refusal_is_placement_unsatisfiable() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state, "n-small", 2, 2 * 1024 * 1024 * 1024).await;

    let (status, body) = create_vm(
        &state,
        &token,
        &payload(
            "vm-big",
            r#","node_id":"n-small","cpu_count":4,"memory_bytes":1073741824"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "PLACEMENT_UNSATISFIABLE", "{body}");
    assert!(
        body["message"]
            .as_str()
            .unwrap_or_default()
            .contains("vCPU"),
        "{body}"
    );
    assert_create_journaled_nothing(&state).await;
}

#[tokio::test]
async fn anti_affinity_refuses_before_journaling_and_records_membership() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state, "n-a", 8, 8 * 1024 * 1024 * 1024).await;
    seed_node(&state, "n-b", 8, 8 * 1024 * 1024 * 1024).await;

    let (status, body) = create_vm(
        &state,
        &token,
        &payload(
            "vm-web-1",
            r#","node_id":"n-a","placement":{"anti_affinity_group":"web"}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let first = body["vm_id"].as_str().expect("vm_id");
    let group: String =
        sqlx::query_scalar("SELECT group_id FROM anti_affinity_members WHERE vm_id = ?")
            .bind(first)
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(group, "web", "group is created on first use");

    let (status, body) = create_vm(
        &state,
        &token,
        &payload(
            "vm-web-2",
            r#","node_id":"n-a","placement":{"anti_affinity_group":"web"}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "PLACEMENT_UNSATISFIABLE", "{body}");
    assert_eq!(count(&state, "vms").await, 1, "no second VM row");
    assert_eq!(count(&state, "placement_decisions").await, 1);

    // The other node is a legal placement for a second member.
    let (status, body) = create_vm(
        &state,
        &token,
        &payload(
            "vm-web-3",
            r#","node_id":"n-b","placement":{"anti_affinity_group":"web"}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn node_list_projects_schedulability_and_committed_capacity() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state, "n-a", 8, 8 * 1024 * 1024 * 1024).await;
    seed_vm(&state, "vm-existing", "n-a", 3, 1024).await;

    let (status, body) = post_with_token(
        state.clone(),
        "/v1/nodes",
        &token,
        r#"{"page":1,"page_size":50,"filters":{}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let node = &body["items"][0];
    assert_eq!(node["schedulable"], serde_json::json!(true));
    assert_eq!(node["placement"]["schedulable"], serde_json::json!(true));
    assert_eq!(node["placement"]["cpu_committed"], serde_json::json!(3));
    assert_eq!(node["placement"]["cpu_free"], serde_json::json!(5));
    assert_eq!(
        node["placement"]["derived_health"],
        serde_json::json!("healthy")
    );
}

#[tokio::test]
async fn node_list_health_is_derived_not_the_last_agent_declaration() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state, "n-stale", 8, 8 * 1024 * 1024 * 1024).await;
    // The agent still says healthy, but its last receipt is past t_unreachable.
    sqlx::query(
        "UPDATE node_observed_state \
         SET health_status = 'healthy', \
             last_seen_at = strftime('%Y-%m-%dT%H:%M:%SZ','now','-40 seconds') \
         WHERE node_id = 'n-stale'",
    )
    .execute(&state.pool)
    .await
    .expect("age the heartbeat");

    let (status, body) = post_with_token(
        state.clone(),
        "/v1/nodes",
        &token,
        r#"{"page":1,"page_size":50,"filters":{}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let node = &body["items"][0];
    assert_eq!(node["health"], serde_json::json!("unreachable"));
    assert_eq!(
        node["placement"]["derived_health"],
        serde_json::json!("unreachable")
    );
    assert_eq!(node["schedulable"], serde_json::json!(false));
}

#[tokio::test]
async fn fresh_agent_warning_renders_degraded() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state, "n-warn", 8, 8 * 1024 * 1024 * 1024).await;
    sqlx::query(
        "UPDATE node_observed_state SET health_status = 'warning' WHERE node_id = 'n-warn'",
    )
    .execute(&state.pool)
    .await
    .expect("set warning");

    let (status, body) = post_with_token(
        state.clone(),
        "/v1/nodes",
        &token,
        r#"{"page":1,"page_size":50,"filters":{}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let node = &body["items"][0];
    assert_eq!(node["health"], serde_json::json!("degraded"));
    assert_eq!(
        node["placement"]["derived_health"],
        serde_json::json!("suspect")
    );
    assert_eq!(node["schedulable"], serde_json::json!(false));
}

#[tokio::test]
async fn create_vm_rejects_reservation_fields_before_placement_or_journaling() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    // Deliberately seed no nodes: if a reservation key were ignored the
    // handler would fail placement with a different code instead of the
    // durable-carrier refusal.
    for extra in [
        r#","max_vcpus":4"#,
        r#","max_memory_bytes":4194304"#,
        r#","memory_hotplug_method":"acpi""#,
        r#","max_vcpus":null"#,
    ] {
        let (status, body) = create_vm(&state, &token, &payload("vm-res", extra)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{extra}: {body}");
        assert_eq!(
            body["code"], "COMPUTE_RESERVATION_DURABLE_CARRIER_UNAVAILABLE",
            "{extra}: {body}"
        );
        assert_create_journaled_nothing(&state).await;
    }
}

#[tokio::test]
async fn template_create_and_clone_reject_reservation_fields_before_write() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    let (status, body) = post_with_token(
        state.clone(),
        "/v1/vm-templates",
        &token,
        r#"{"name":"tpl-res","vcpu":1,"memory_mb":512,"max_vcpus":4}"#,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body["code"], "COMPUTE_RESERVATION_DURABLE_CARRIER_UNAVAILABLE",
        "{body}"
    );
    assert_eq!(count(&state, "vm_templates").await, 0);

    seed_node(&state, "n-a", 8, 8 * 1024 * 1024 * 1024).await;
    seed_template(&state).await;
    let (status, body) = clone_template(
        &state,
        &token,
        r#"{"name":"inst-res","max_memory_bytes":4194304}"#,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body["code"], "COMPUTE_RESERVATION_DURABLE_CARRIER_UNAVAILABLE",
        "{body}"
    );
    assert_create_journaled_nothing(&state).await;
}

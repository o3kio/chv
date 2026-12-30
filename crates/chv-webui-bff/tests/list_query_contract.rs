#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! Behavioral tests for the #1125 / UX08A full-dataset list query contract.
//!
//! The VM, node, and task list routes are exercised through the real BFF
//! router and SQLite database so these tests pin the observable contract:
//! full-dataset filters applied before LIMIT/OFFSET, deterministic allowlisted
//! sorting with numeric capacity ordering, stable tie-breaking across pages,
//! deliberate normalization/rejection of malformed query parameters, and
//! caller/query isolation of cached VM pages.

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
use serde_json::{json, Value};
use sqlx::sqlite::SqlitePoolOptions;
use tower::ServiceExt;

const GIB: i64 = 1024 * 1024 * 1024;
const RECORD_COUNT: usize = 125;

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
        cache: chv_webui_bff::BffCache::new(30),
        clock: Arc::new(SystemClock),
    }
}

async fn token_for(state: &AppState, user_id: &str, username: &str, role: &str) -> String {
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

async fn post_json(state: &AppState, token: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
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
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, body)
}

async fn fetch_all_pages(
    state: &AppState,
    token: &str,
    path: &str,
    base_body: Value,
    page_size: u32,
    expected_pages: u64,
) -> Vec<Value> {
    let mut all = Vec::new();
    for page in 1..=expected_pages {
        let mut body = base_body.clone();
        body["page"] = json!(page);
        body["page_size"] = json!(page_size);
        let (status, resp) = post_json(state, token, path, body).await;
        assert_eq!(status, StatusCode::OK, "page {page}: {resp}");
        assert_eq!(resp["page"]["page"], json!(page));
        assert_eq!(resp["page"]["page_size"], json!(page_size));
        assert_eq!(resp["page"]["total_items"], json!(RECORD_COUNT));
        assert_eq!(resp["page"]["total_pages"], json!(expected_pages));
        all.extend(resp["items"].as_array().expect("items array").clone());
    }
    all
}

fn capacity_for(index: usize, kind: &str) -> i64 {
    match (kind, index % 4) {
        ("memory", 0) | ("vm_memory", 0) => 8 * GIB,
        ("memory", 1) | ("vm_memory", 1) => 16 * GIB,
        ("memory", 2) | ("vm_memory", 2) => 2 * GIB,
        ("memory", _) | ("vm_memory", _) => 128 * GIB,
        ("vm_cpu", 0) | ("node_cpu", 0) => 8,
        ("vm_cpu", 1) | ("node_cpu", 1) => 16,
        ("vm_cpu", 2) | ("node_cpu", 2) => 2,
        ("vm_cpu", _) | ("node_cpu", _) => 32,
        ("storage", 0) => 16 * GIB,
        ("storage", 1) => 2 * GIB,
        ("storage", 2) => 128 * GIB,
        ("storage", _) => 8 * GIB,
        _ => unreachable!("unknown capacity kind"),
    }
}

fn expected_sorted_ids(prefix: &str, capacity_kind: &str, ascending: bool) -> Vec<String> {
    let mut rows: Vec<(i64, String)> = (0..RECORD_COUNT)
        .map(|i| (capacity_for(i, capacity_kind), format!("{prefix}-{i:03}")))
        .collect();
    rows.sort_by(|a, b| {
        let primary = if ascending {
            a.0.cmp(&b.0)
        } else {
            b.0.cmp(&a.0)
        };
        primary.then_with(|| a.1.cmp(&b.1))
    });
    rows.into_iter().map(|(_, id)| id).collect()
}

fn item_ids(items: &[Value], field: &str) -> Vec<String> {
    items
        .iter()
        .map(|item| item[field].as_str().expect("id string").to_string())
        .collect()
}

async fn seed_vm_nodes(state: &AppState) {
    for node_id in ["n-a", "n-b"] {
        sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
            .bind(node_id)
            .bind(node_id)
            .bind(node_id)
            .execute(&state.pool)
            .await
            .expect("seed vm host node");
    }
}

async fn seed_vms(state: &AppState) {
    let mut tx = state.pool.begin().await.expect("begin vm seed");
    for i in 0..RECORD_COUNT {
        let vm_id = format!("vm-{i:03}");
        let name = if i == 70 {
            "VM target-needle".to_string()
        } else {
            format!("VM {i:03}")
        };
        let node_id = if i % 2 == 0 { "n-a" } else { "n-b" };
        let desired_power = if i % 2 == 0 { "Running" } else { "Stopped" };
        let health = match i % 5 {
            0 => "critical",
            1 => "warning",
            _ => "healthy",
        };
        let owner = if i == 70 { Some("u-other-owner") } else { None };
        sqlx::query("INSERT INTO vms (vm_id, node_id, display_name, owner_id) VALUES (?, ?, ?, ?)")
            .bind(&vm_id)
            .bind(node_id)
            .bind(&name)
            .bind(owner)
            .execute(&mut *tx)
            .await
            .expect("seed vm row");
        sqlx::query(
            "INSERT INTO vm_desired_state \
             (vm_id, desired_generation, desired_status, desired_power_state, target_node_id, \
              cpu_count, memory_bytes) \
             VALUES (?, 1, 'Active', ?, ?, ?, ?)",
        )
        .bind(&vm_id)
        .bind(desired_power)
        .bind(node_id)
        .bind(capacity_for(i, "vm_cpu"))
        .bind(capacity_for(i, "vm_memory"))
        .execute(&mut *tx)
        .await
        .expect("seed vm desired state");
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status, health_status, node_id) \
             VALUES (?, 0, ?, ?, ?)",
        )
        .bind(&vm_id)
        .bind(desired_power)
        .bind(health)
        .bind(node_id)
        .execute(&mut *tx)
        .await
        .expect("seed vm observed state");
    }
    tx.commit().await.expect("commit vm seed");
}

async fn seed_nodes(state: &AppState) {
    let mut tx = state.pool.begin().await.expect("begin node seed");
    for i in 0..RECORD_COUNT {
        let node_id = format!("node-{i:03}");
        let name = if i == 70 {
            "Node target-needle".to_string()
        } else {
            format!("Node {i:03}")
        };
        let hostname = format!("host-{i:03}");
        let state_name = match i % 3 {
            0 => "TenantReady",
            1 => "HostReady",
            _ => "Unreachable",
        };
        let desired_state = if i % 7 == 0 {
            "Maintenance"
        } else {
            "TenantReady"
        };
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name, agent_version, certificate_serial) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(&node_id)
        .bind(&hostname)
        .bind(&name)
        .bind(format!("v{}", i % 4))
        .bind(Option::<String>::None)
        .execute(&mut *tx)
        .await
        .expect("seed node row");
        sqlx::query(
            "INSERT INTO node_observed_state \
             (node_id, observed_generation, observed_state, health_status, runtime_status, last_seen_at) \
             VALUES (?, 1, ?, 'healthy', 'Running', strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(&node_id)
        .bind(state_name)
        .execute(&mut *tx)
        .await
        .expect("seed node observed state");
        sqlx::query(
            "INSERT INTO node_desired_state (node_id, desired_generation, desired_state) \
             VALUES (?, 1, ?)",
        )
        .bind(&node_id)
        .bind(desired_state)
        .execute(&mut *tx)
        .await
        .expect("seed node desired state");
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, disk_bytes, last_reported_at) \
             VALUES (?, 'x86_64', ?, ?, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(&node_id)
        .bind(capacity_for(i, "node_cpu"))
        .bind(capacity_for(i, "memory"))
        .bind(capacity_for(i, "storage"))
        .execute(&mut *tx)
        .await
        .expect("seed node inventory");
    }
    tx.commit().await.expect("commit node seed");
}

fn timestamp_hours_ago(base: time::OffsetDateTime, hours: i64) -> String {
    let ts = base - time::Duration::hours(hours);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        ts.year(),
        u8::from(ts.month()),
        ts.day(),
        ts.hour(),
        ts.minute(),
        ts.second()
    )
}

async fn seed_tasks(state: &AppState) {
    let statuses = [
        "Pending",
        "Accepted",
        "Running",
        "Succeeded",
        "Failed",
        "Cancelled",
    ];
    let kinds = ["vm", "node", "volume", "network"];
    let operations = ["CreateVm", "StopVm", "AttachVolume", "ConfigureNetwork"];
    let base = time::OffsetDateTime::now_utc();
    let mut tx = state.pool.begin().await.expect("begin task seed");
    for i in 0..RECORD_COUNT {
        let operation_id = format!("op-{i:04}");
        let idempotency_key = format!("idem-{i:04}");
        let status = statuses[i % statuses.len()];
        let resource_kind = kinds[i % kinds.len()];
        let operation_type = operations[i % operations.len()];
        let actor = format!("actor-{}", i % 3);
        let resource_id = if i == 70 {
            "target-needle".to_string()
        } else {
            format!("res-{i:03}")
        };
        // Groups of three share a timestamp to exercise tie-breaking across
        // page boundaries; ages are spread past the 24h/7d/30d windows.
        let age_hours = ((i / 3) * 18) as i64;
        let requested_at = timestamp_hours_ago(base, age_hours);
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              requested_by, requested_at, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&operation_id)
        .bind(&idempotency_key)
        .bind(resource_kind)
        .bind(&resource_id)
        .bind(operation_type)
        .bind(status)
        .bind(&actor)
        .bind(&requested_at)
        .bind(&requested_at)
        .bind(&requested_at)
        .execute(&mut *tx)
        .await
        .expect("seed task row");
    }
    tx.commit().await.expect("commit task seed");
}

fn expected_task_ids(ascending: bool) -> Vec<String> {
    let mut rows: Vec<(usize, String)> = (0..RECORD_COUNT)
        .map(|i| (i / 3, format!("op-{i:04}")))
        .collect();
    rows.sort_by(|a, b| {
        // Group 0 is newest. Ascending start time lists oldest (largest
        // group) first; descending lists newest first. Ties break on
        // operation_id ascending in both directions.
        let primary = if ascending {
            b.0.cmp(&a.0)
        } else {
            a.0.cmp(&b.0)
        };
        primary.then_with(|| a.1.cmp(&b.1))
    });
    rows.into_iter().map(|(_, id)| id).collect()
}

#[tokio::test]
async fn vm_list_filters_sorts_paginates_and_sorts_capacities_numerically() {
    let state = build_state().await;
    let token = token_for(&state, "u-viewer", "viewer", "viewer").await;
    seed_vm_nodes(&state).await;
    seed_vms(&state).await;

    // 125 VMs across five 25-row pages; page 3 contains vm-070.
    let (status, page3) = post_json(
        &state,
        &token,
        "/v1/vms",
        json!({"page": 3, "page_size": 25, "filters": {}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page3}");
    assert_eq!(page3["page"]["total_items"], json!(125));
    assert_eq!(page3["page"]["total_pages"], json!(5));
    assert_eq!(page3["sort"]["field"], "vm_id");
    assert_eq!(page3["sort"]["direction"], "asc");
    let page3_ids = item_ids(page3["items"].as_array().unwrap(), "vm_id");
    assert_eq!(page3_ids.len(), 25);
    assert!(page3_ids.contains(&"vm-070".to_string()), "{page3_ids:?}");

    // Full-dataset query filter finds the page-3 record from page 1.
    let (status, filtered) = post_json(
        &state,
        &token,
        "/v1/vms",
        json!({
            "page": 1,
            "page_size": 25,
            "filters": {"query": "  target-needle  "}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{filtered}");
    assert_eq!(filtered["page"]["total_items"], json!(1));
    assert_eq!(filtered["page"]["total_pages"], json!(1));
    assert_eq!(filtered["filters"]["applied"]["query"], "target-needle");
    assert_eq!(filtered["items"][0]["vm_id"], "vm-070");

    // Combined structured filters are applied to the whole dataset.
    let (status, combined) = post_json(
        &state,
        &token,
        "/v1/vms",
        json!({
            "page": 1,
            "page_size": 50,
            "filters": {
                "query": "target-needle",
                "powerState": "running",
                "health": "critical",
                "nodeId": "n-a"
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{combined}");
    assert_eq!(combined["page"]["total_items"], json!(1));
    assert_eq!(combined["items"][0]["vm_id"], "vm-070");
    for (key, value) in [
        ("powerState", "running"),
        ("health", "critical"),
        ("nodeId", "n-a"),
    ] {
        assert_eq!(combined["filters"]["applied"][key], value);
    }

    // Individual filters count the full dataset, not just a loaded page.
    for (filters, expected_total) in [
        (json!({"health": "critical"}), 25),
        (json!({"powerState": "stopped"}), 62),
        (json!({"nodeId": "n-b"}), 62),
    ] {
        let (status, body) = post_json(
            &state,
            &token,
            "/v1/vms",
            json!({"page": 1, "page_size": 50, "filters": filters}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["page"]["total_items"], json!(expected_total));
    }

    // Empty result sets keep valid pagination metadata.
    let (status, empty) = post_json(
        &state,
        &token,
        "/v1/vms",
        json!({"page": 1, "page_size": 50, "filters": {"query": "no-such-vm"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{empty}");
    assert_eq!(empty["items"].as_array().unwrap().len(), 0);
    assert_eq!(empty["page"]["total_items"], json!(0));
    assert_eq!(empty["page"]["total_pages"], json!(0));

    // LIKE wildcards and SQL-looking text are treated as literal bound filter
    // values, not patterns or SQL syntax.
    for literal in ["%", "vm-070' OR '1'='1"] {
        let (status, body) = post_json(
            &state,
            &token,
            "/v1/vms",
            json!({"page": 1, "page_size": 50, "filters": {"query": literal}}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "literal {literal}: {body}");
        assert_eq!(body["page"]["total_items"], json!(0), "literal {literal}");
        assert_eq!(body["items"].as_array().unwrap().len(), 0);
    }

    // Malformed paging params normalize to page 1 / page_size 50 without
    // panicking or overflowing.
    let (status, malformed) = post_json(
        &state,
        &token,
        "/v1/vms",
        json!({"page": "nope", "page_size": -3, "filters": {}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{malformed}");
    assert_eq!(malformed["page"]["page"], json!(1));
    assert_eq!(malformed["page"]["page_size"], json!(50));
    assert_eq!(malformed["page"]["total_items"], json!(125));
    assert_eq!(malformed["page"]["total_pages"], json!(3));
    assert_eq!(malformed["items"].as_array().unwrap().len(), 50);

    let (status, zeroes) = post_json(
        &state,
        &token,
        "/v1/vms",
        json!({"page": 0, "page_size": 0, "filters": {}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{zeroes}");
    assert_eq!(zeroes["page"]["page"], json!(1));
    assert_eq!(zeroes["page"]["page_size"], json!(50));

    let (status, beyond) = post_json(
        &state,
        &token,
        "/v1/vms",
        json!({
            "page": 18446744073709551615u64,
            "page_size": 100000,
            "filters": {}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{beyond}");
    assert_eq!(beyond["page"]["page_size"], json!(200));
    assert_eq!(beyond["items"].as_array().unwrap().len(), 0);

    // Invalid filters/sorts are deliberately rejected.
    for payload in [
        json!({"filters": {"bogus": "x"}}),
        json!({"filters": {"powerState": "bogus"}}),
        json!({"filters": {"health": "bogus"}}),
        json!({"filters": {}, "sort": {"field": "bogus", "direction": "asc"}}),
        json!({"filters": {}, "sort": {"field": "name", "direction": "sideways"}}),
        json!({"filters": {}, "sort": {"field": "", "direction": "asc"}}),
    ] {
        let (status, body) = post_json(&state, &token, "/v1/vms", payload.clone()).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "payload {payload} should be rejected: {body}"
        );
        assert_eq!(body["code"], "BAD_REQUEST");
    }

    // Numeric capacity sorts work on underlying byte/count columns (not the
    // formatted "8.0 GiB"/"16.0 GiB" strings) and stay stable across pages
    // and ties in both directions.
    for ascending in [true, false] {
        let direction = if ascending { "asc" } else { "desc" };
        let body = json!({
            "filters": {},
            "sort": {"field": "memory", "direction": direction}
        });
        let items = fetch_all_pages(&state, &token, "/v1/vms", body, 40, 4).await;
        let ids = item_ids(&items, "vm_id");
        assert_eq!(
            ids,
            expected_sorted_ids("vm", "vm_memory", ascending),
            "vm memory {direction} order"
        );
        let body = json!({
            "filters": {},
            "sort": {"field": "cpu", "direction": direction}
        });
        let items = fetch_all_pages(&state, &token, "/v1/vms", body, 40, 4).await;
        let ids = item_ids(&items, "vm_id");
        assert_eq!(
            ids,
            expected_sorted_ids("vm", "vm_cpu", ascending),
            "vm cpu {direction} order"
        );
    }
}

#[tokio::test]
async fn vm_list_cache_is_isolated_by_query_caller_and_sort() {
    let state = build_state().await;
    let token_a = token_for(&state, "u-cache-a", "cache-a", "viewer").await;
    let token_b = token_for(&state, "u-cache-b", "cache-b", "operator").await;
    seed_vm_nodes(&state).await;
    for (vm_id, name) in [("vm-alpha-1", "Alpha One"), ("vm-beta-1", "Beta One")] {
        sqlx::query(
            "INSERT INTO vms (vm_id, node_id, display_name, owner_id) VALUES (?, 'n-a', ?, 'u-owner')",
        )
        .bind(vm_id)
        .bind(name)
        .execute(&state.pool)
        .await
        .expect("seed cache vm");
    }

    // User A caches the normalized "alpha" query.
    let (status, first) = post_json(
        &state,
        &token_a,
        "/v1/vms",
        json!({"page": 1, "page_size": 50, "filters": {"query": "  alpha  "}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["page"]["total_items"], json!(1));
    assert_eq!(first["filters"]["applied"]["query"], "alpha");

    // Add a second matching VM after the cache entry exists.
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) VALUES ('vm-alpha-2', 'n-a', 'Alpha Two', 'u-other')",
    )
    .execute(&state.pool)
    .await
    .expect("seed second alpha vm");

    // Same caller + same normalized query still serves the cached page.
    let (status, cached) = post_json(
        &state,
        &token_a,
        "/v1/vms",
        json!({"page": 1, "page_size": 50, "filters": {"query": "alpha"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cached}");
    assert_eq!(cached["page"]["total_items"], json!(1));

    // Same caller, different query must not reuse the alpha entry.
    let (status, beta) = post_json(
        &state,
        &token_a,
        "/v1/vms",
        json!({"page": 1, "page_size": 50, "filters": {"query": "beta"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{beta}");
    assert_eq!(beta["page"]["total_items"], json!(1));
    assert_eq!(beta["items"][0]["vm_id"], "vm-beta-1");

    // Same caller + query, different page builds a fresh entry and sees the
    // new row.
    let (status, page2) = post_json(
        &state,
        &token_a,
        "/v1/vms",
        json!({"page": 2, "page_size": 1, "filters": {"query": "alpha"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page2}");
    assert_eq!(page2["page"]["total_items"], json!(2));
    assert_eq!(page2["items"][0]["vm_id"], "vm-alpha-2");

    // Same caller + query + page, different sort builds a fresh entry.
    let (status, sorted) = post_json(
        &state,
        &token_a,
        "/v1/vms",
        json!({
            "page": 1,
            "page_size": 50,
            "filters": {"query": "alpha"},
            "sort": {"field": "name", "direction": "desc"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{sorted}");
    assert_eq!(sorted["page"]["total_items"], json!(2));

    // Different caller (different sub/role) asking the same query must not
    // receive user A's cached page.
    let (status, other_user) = post_json(
        &state,
        &token_b,
        "/v1/vms",
        json!({"page": 1, "page_size": 50, "filters": {"query": "alpha"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{other_user}");
    assert_eq!(other_user["page"]["total_items"], json!(2));
}

#[tokio::test]
async fn node_list_filters_sorts_paginates_and_sorts_capacities_numerically() {
    let state = build_state().await;
    let token = token_for(&state, "u-node-viewer", "node-viewer", "viewer").await;
    seed_nodes(&state).await;

    let (status, page3) = post_json(
        &state,
        &token,
        "/v1/nodes",
        json!({"page": 3, "page_size": 25, "filters": {}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page3}");
    assert_eq!(page3["page"]["total_items"], json!(125));
    assert_eq!(page3["page"]["total_pages"], json!(5));
    assert_eq!(page3["sort"]["field"], "node_id");
    assert_eq!(page3["sort"]["direction"], "asc");
    assert!(
        item_ids(page3["items"].as_array().unwrap(), "node_id").contains(&"node-070".to_string())
    );

    // Full-dataset query finds the page-3 record from page 1.
    let (status, filtered) = post_json(
        &state,
        &token,
        "/v1/nodes",
        json!({
            "page": 1,
            "page_size": 25,
            "filters": {"query": "target-needle"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{filtered}");
    assert_eq!(filtered["page"]["total_items"], json!(1));
    assert_eq!(filtered["items"][0]["node_id"], "node-070");
    assert_eq!(filtered["filters"]["applied"]["query"], "target-needle");

    // State aliases and maintenance filters operate over all 125 nodes.
    for (filters, expected_total, applied_key, applied_value) in [
        (json!({"state": "TenantReady"}), 42, "state", "tenantready"),
        (json!({"state": "offline"}), 41, "state", "offline"),
        (json!({"state": "ready"}), 84, "state", "ready"),
        (json!({"maintenance": "true"}), 18, "maintenance", "true"),
        (json!({"maintenance": "false"}), 107, "maintenance", "false"),
    ] {
        let (status, body) = post_json(
            &state,
            &token,
            "/v1/nodes",
            json!({"page": 1, "page_size": 50, "filters": filters}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["page"]["total_items"], json!(expected_total));
        assert_eq!(body["filters"]["applied"][applied_key], applied_value);
    }

    let (status, empty) = post_json(
        &state,
        &token,
        "/v1/nodes",
        json!({"page": 1, "page_size": 50, "filters": {"query": "no-such-node"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{empty}");
    assert_eq!(empty["page"]["total_items"], json!(0));
    assert_eq!(empty["page"]["total_pages"], json!(0));
    assert_eq!(empty["items"].as_array().unwrap().len(), 0);

    let (status, malformed) = post_json(
        &state,
        &token,
        "/v1/nodes",
        json!({"page": "bad", "page_size": 0, "filters": {}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{malformed}");
    assert_eq!(malformed["page"]["page"], json!(1));
    assert_eq!(malformed["page"]["page_size"], json!(50));
    assert_eq!(malformed["page"]["total_items"], json!(125));
    assert_eq!(malformed["page"]["total_pages"], json!(3));
    assert_eq!(malformed["items"].as_array().unwrap().len(), 50);

    for payload in [
        json!({"filters": {"bogus": "x"}}),
        json!({"filters": {"state": "bogus-state"}}),
        json!({"filters": {"maintenance": "maybe"}}),
        json!({"filters": {}, "sort": {"field": "bogus", "direction": "asc"}}),
        json!({"filters": {}, "sort": {"field": "memory", "direction": "up"}}),
    ] {
        let (status, body) = post_json(&state, &token, "/v1/nodes", payload.clone()).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "payload {payload} should be rejected: {body}"
        );
    }

    for ascending in [true, false] {
        let direction = if ascending { "asc" } else { "desc" };
        for (field, kind) in [
            ("memory", "memory"),
            ("storage", "storage"),
            ("cpu", "node_cpu"),
        ] {
            let body = json!({
                "filters": {},
                "sort": {"field": field, "direction": direction}
            });
            let items = fetch_all_pages(&state, &token, "/v1/nodes", body, 40, 4).await;
            let ids = item_ids(&items, "node_id");
            assert_eq!(
                ids,
                expected_sorted_ids("node", kind, ascending),
                "node {field} {direction} order"
            );
        }
    }
}

#[tokio::test]
async fn task_list_filters_sorts_paginates_and_rejects_unsupported_filters() {
    let state = build_state().await;
    let token = token_for(&state, "u-task-ops", "task-ops", "operator").await;
    seed_tasks(&state).await;

    let (status, page1) = post_json(
        &state,
        &token,
        "/v1/tasks",
        json!({"page": 1, "page_size": 50, "filters": {}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page1}");
    assert_eq!(page1["page"]["total_items"], json!(125));
    assert_eq!(page1["page"]["total_pages"], json!(3));
    assert_eq!(page1["sort"]["field"], "started_unix_ms");
    assert_eq!(page1["sort"]["direction"], "desc");

    // Full-dataset query finds the matching op even though default ordering
    // would place it on a later page.
    let (status, filtered) = post_json(
        &state,
        &token,
        "/v1/tasks",
        json!({
            "page": 1,
            "page_size": 25,
            "filters": {"query": "target-needle"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{filtered}");
    assert_eq!(filtered["page"]["total_items"], json!(1));
    assert_eq!(filtered["items"][0]["task_id"], "op-0070");
    assert_eq!(filtered["filters"]["applied"]["query"], "target-needle");

    // Status aliases map to the stored operation vocabulary honestly.
    for (filters, expected_total, applied_value) in [
        (json!({"status": "queued"}), 42, "queued"),
        (json!({"status": "failed"}), 21, "failed"),
        (json!({"status": "running"}), 21, "running"),
        (json!({"status": "succeeded"}), 21, "succeeded"),
        (json!({"status": "cancelled"}), 20, "cancelled"),
    ] {
        let (status, body) = post_json(
            &state,
            &token,
            "/v1/tasks",
            json!({"page": 1, "page_size": 50, "filters": filters}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["page"]["total_items"], json!(expected_total));
        assert_eq!(body["filters"]["applied"]["status"], applied_value);
    }

    let (status, vm_tasks) = post_json(
        &state,
        &token,
        "/v1/tasks",
        json!({"page": 1, "page_size": 50, "filters": {"resource_kind": "vm"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{vm_tasks}");
    assert_eq!(vm_tasks["page"]["total_items"], json!(32));
    assert_eq!(vm_tasks["filters"]["applied"]["resource_kind"], "vm");

    // Window filters are applied to the full dataset and echoed honestly.
    for (window, expected_total) in [("24h", 6), ("7d", 30), ("30d", 120), ("active", 63)] {
        let (status, body) = post_json(
            &state,
            &token,
            "/v1/tasks",
            json!({
                "page": 1,
                "page_size": 50,
                "filters": {"window": window}
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["page"]["total_items"], json!(expected_total));
        assert_eq!(body["filters"]["applied"]["window"], window);
    }

    // Empty results and malformed paging recover cleanly.
    let (status, empty) = post_json(
        &state,
        &token,
        "/v1/tasks",
        json!({"page": 1, "page_size": 50, "filters": {"query": "no-such-task"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{empty}");
    assert_eq!(empty["page"]["total_items"], json!(0));
    assert_eq!(empty["page"]["total_pages"], json!(0));
    assert_eq!(empty["items"].as_array().unwrap().len(), 0);

    let (status, malformed) = post_json(
        &state,
        &token,
        "/v1/tasks",
        json!({"page": "bad", "page_size": 0, "filters": {}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{malformed}");
    assert_eq!(malformed["page"]["page"], json!(1));
    assert_eq!(malformed["page"]["page_size"], json!(50));
    assert_eq!(malformed["page"]["total_items"], json!(125));
    assert_eq!(malformed["page"]["total_pages"], json!(3));
    assert_eq!(malformed["items"].as_array().unwrap().len(), 50);

    // Unsupported task filters and invalid sort/filter values are rejected,
    // never silently ignored or echoed as applied.
    for payload in [
        json!({"filters": {"node_id": "n-1"}}),
        json!({"filters": {"status": "bogus-status"}}),
        json!({"filters": {"resource_kind": "bogus-kind"}}),
        json!({"filters": {"window": "bogus-window"}}),
        json!({"filters": {}, "sort": {"field": "bogus", "direction": "asc"}}),
        json!({"filters": {}, "sort": {"field": "started", "direction": "sideways"}}),
    ] {
        let (status, body) = post_json(&state, &token, "/v1/tasks", payload.clone()).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "payload {payload} should be rejected: {body}"
        );
        assert_eq!(body["code"], "BAD_REQUEST");
    }

    // Sorting is stable across pages and ties in both directions, with ties
    // broken by task_id ascending.
    for ascending in [true, false] {
        let direction = if ascending { "asc" } else { "desc" };
        let body = json!({
            "filters": {},
            "sort": {"field": "started", "direction": direction}
        });
        let items = fetch_all_pages(&state, &token, "/v1/tasks", body, 40, 4).await;
        let ids = item_ids(&items, "task_id");
        assert_eq!(
            ids,
            expected_task_ids(ascending),
            "task started {direction} order"
        );
    }
}

fn timestamp_seconds_ago(seconds: i64) -> String {
    let ts = time::OffsetDateTime::now_utc() - time::Duration::seconds(seconds);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        ts.year(),
        u8::from(ts.month()),
        ts.day(),
        ts.hour(),
        ts.minute(),
        ts.second()
    )
}

async fn seed_health_node(
    state: &AppState,
    node_id: &str,
    observation: Option<(&str, Option<&str>, &str)>,
    inventory_reported_at: Option<&str>,
) {
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
        .bind(node_id)
        .bind(format!("{node_id}.example"))
        .bind(node_id)
        .execute(&state.pool)
        .await
        .expect("seed health node");
    if let Some((observed_state, health_status, last_seen_at)) = observation {
        sqlx::query(
            "INSERT INTO node_observed_state \
             (node_id, observed_generation, observed_state, health_status, runtime_status, last_seen_at) \
             VALUES (?, 1, ?, ?, 'Running', ?)",
        )
        .bind(node_id)
        .bind(observed_state)
        .bind(health_status)
        .bind(last_seen_at)
        .execute(&state.pool)
        .await
        .expect("seed health node observation");
    }
    if let Some(last_reported_at) = inventory_reported_at {
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, disk_bytes, last_reported_at) \
             VALUES (?, 'x86_64', 8, ?, ?, ?)",
        )
        .bind(node_id)
        .bind(16 * GIB)
        .bind(32 * GIB)
        .bind(last_reported_at)
        .execute(&state.pool)
        .await
        .expect("seed health node inventory");
    }
}

type HealthNodeFixture<'a> = (
    &'a str,
    Option<(&'a str, Option<&'a str>, &'a str)>,
    Option<&'a str>,
);

#[tokio::test]
async fn node_health_sort_uses_derived_contract_health_not_raw_column() {
    let state = build_state().await;
    let token = token_for(&state, "u-node-health", "node-health", "viewer").await;
    let fresh = timestamp_seconds_ago(2);
    let stale_heartbeat = timestamp_seconds_ago(20);
    let unreachable_heartbeat = timestamp_seconds_ago(40);
    let stale_inventory = timestamp_seconds_ago(60);
    let invalid_timestamp = "not-a-timestamp".to_string();

    let fixtures: [HealthNodeFixture<'_>; 11] = [
        // Raw healthy and fresh => healthy.
        (
            "health-01-raw-healthy-fresh",
            Some(("TenantReady", Some("healthy"), fresh.as_str())),
            Some(fresh.as_str()),
        ),
        // Raw warning/critical collapse to the same displayed degraded state.
        (
            "health-02-raw-warning-fresh",
            Some(("TenantReady", Some("warning"), fresh.as_str())),
            Some(fresh.as_str()),
        ),
        (
            "health-03-raw-critical-fresh",
            Some(("TenantReady", Some("critical"), fresh.as_str())),
            Some(fresh.as_str()),
        ),
        // Raw healthy, stale heartbeat (15s < age <= 30s) => degraded.
        (
            "health-04-stale-heartbeat",
            Some(("TenantReady", Some("healthy"), stale_heartbeat.as_str())),
            Some(fresh.as_str()),
        ),
        // Raw healthy, stale inventory (>45s) => degraded.
        (
            "health-05-stale-inventory",
            Some(("TenantReady", Some("healthy"), fresh.as_str())),
            Some(stale_inventory.as_str()),
        ),
        // Raw healthy, missing inventory observation => degraded.
        (
            "health-06-missing-inventory",
            Some(("TenantReady", Some("healthy"), fresh.as_str())),
            None,
        ),
        // Raw healthy, unreachable heartbeat (>30s) => unreachable.
        (
            "health-07-unreachable-heartbeat",
            Some((
                "TenantReady",
                Some("healthy"),
                unreachable_heartbeat.as_str(),
            )),
            Some(fresh.as_str()),
        ),
        // Persisted Unreachable state overlay wins even with fresh heartbeat.
        (
            "health-08-state-unreachable",
            Some(("Unreachable", Some("healthy"), fresh.as_str())),
            Some(fresh.as_str()),
        ),
        // Missing observation row => unknown even with inventory.
        ("health-09-missing-observation", None, Some(fresh.as_str())),
        // Unrecognized raw health value => unknown, never healthy.
        (
            "health-10-raw-unknown-value",
            Some(("TenantReady", Some("mystery"), fresh.as_str())),
            Some(fresh.as_str()),
        ),
        // Unreadable receipt timestamp => unknown.
        (
            "health-11-invalid-timestamp",
            Some(("TenantReady", Some("healthy"), invalid_timestamp.as_str())),
            Some(fresh.as_str()),
        ),
    ];
    let expected_health = [
        ("health-01-raw-healthy-fresh", "healthy"),
        ("health-02-raw-warning-fresh", "degraded"),
        ("health-03-raw-critical-fresh", "degraded"),
        ("health-04-stale-heartbeat", "degraded"),
        ("health-05-stale-inventory", "degraded"),
        ("health-06-missing-inventory", "degraded"),
        ("health-07-unreachable-heartbeat", "unreachable"),
        ("health-08-state-unreachable", "unreachable"),
        ("health-09-missing-observation", "unknown"),
        ("health-10-raw-unknown-value", "unknown"),
        ("health-11-invalid-timestamp", "unknown"),
    ];
    for (node_id, observation, inventory) in fixtures {
        seed_health_node(&state, node_id, observation, inventory).await;
    }

    for ascending in [true, false] {
        let direction = if ascending { "asc" } else { "desc" };
        let mut items = Vec::new();
        for page in 1..=6 {
            let (status, body) = post_json(
                &state,
                &token,
                "/v1/nodes",
                json!({
                    "page": page,
                    "page_size": 2,
                    "filters": {},
                    "sort": {"field": "health", "direction": direction}
                }),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "page {page}: {body}");
            assert_eq!(body["page"]["total_items"], json!(11));
            assert_eq!(body["page"]["total_pages"], json!(6));
            assert_eq!(body["sort"]["field"], "health");
            assert_eq!(body["sort"]["direction"], direction);
            items.extend(body["items"].as_array().expect("items array").clone());
        }
        let seen: std::collections::BTreeMap<String, String> = items
            .iter()
            .map(|item| {
                (
                    item["node_id"].as_str().expect("node id").to_string(),
                    item["health"].as_str().expect("health").to_string(),
                )
            })
            .collect();
        for (node_id, health) in expected_health {
            assert_eq!(
                seen.get(node_id).map(String::as_str),
                Some(health),
                "displayed health for {node_id}"
            );
        }
        let mut expected: Vec<(&str, &str)> = expected_health.to_vec();
        expected.sort_by(|a, b| {
            let primary = if ascending {
                a.1.cmp(b.1)
            } else {
                b.1.cmp(a.1)
            };
            primary.then_with(|| a.0.cmp(b.0))
        });
        let expected_ids: Vec<String> = expected
            .into_iter()
            .map(|(node_id, _)| node_id.to_string())
            .collect();
        assert_eq!(
            item_ids(&items, "node_id"),
            expected_ids,
            "health {direction}"
        );
    }
}

#[tokio::test]
async fn task_list_mixed_case_kinds_aliases_and_status_validation_message() {
    let state = build_state().await;
    let token = token_for(&state, "u-task-regress", "task-regress", "operator").await;
    let rows = [
        ("op-01", "Volume", "2026-12-18T00:00:01Z"),
        ("op-02", "volume", "2026-12-18T00:00:02Z"),
        ("op-03", "Volume", "2026-12-18T00:00:03Z"),
        ("op-04", "Vm", "2026-12-18T00:00:04Z"),
        ("op-05", "vm", "2026-12-18T00:00:05Z"),
        ("op-06", "Node", "2026-12-18T00:00:06Z"),
        ("op-07", "Network", "2026-12-18T00:00:07Z"),
    ];
    for (operation_id, resource_kind, requested_at) in rows {
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              requested_by, requested_at, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 'CreateVm', 'Succeeded', 'actor', ?, ?, ?)",
        )
        .bind(operation_id)
        .bind(format!("idem-{operation_id}"))
        .bind(resource_kind)
        .bind(format!("res-{operation_id}"))
        .bind(requested_at)
        .bind(requested_at)
        .bind(requested_at)
        .execute(&state.pool)
        .await
        .expect("seed mixed-case task");
    }

    // Case-insensitive filter matching for stored capitalized ResourceKind values.
    for (requested_kind, expected_ids) in [
        ("volume", vec!["op-03", "op-02", "op-01"]),
        ("VOLUME", vec!["op-03", "op-02", "op-01"]),
        ("vm", vec!["op-05", "op-04"]),
        ("Node", vec!["op-06"]),
    ] {
        let (status, body) = post_json(
            &state,
            &token,
            "/v1/tasks",
            json!({
                "page": 1,
                "page_size": 50,
                "filters": {"resource_kind": requested_kind}
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{requested_kind}: {body}");
        assert_eq!(body["page"]["total_items"], json!(expected_ids.len()));
        assert_eq!(
            body["filters"]["applied"]["resource_kind"],
            requested_kind.to_ascii_lowercase()
        );
        assert_eq!(
            item_ids(body["items"].as_array().unwrap(), "task_id"),
            expected_ids
        );
    }

    // Resource-kind sorting uses LOWER(resource_kind) and keeps operation_id
    // ascending as the deterministic tie-breaker in both directions.
    for (ascending, expected_ids) in [
        (
            true,
            vec![
                "op-07", "op-06", "op-04", "op-05", "op-01", "op-02", "op-03",
            ],
        ),
        (
            false,
            vec![
                "op-01", "op-02", "op-03", "op-04", "op-05", "op-06", "op-07",
            ],
        ),
    ] {
        let direction = if ascending { "asc" } else { "desc" };
        let mut items = Vec::new();
        for page in 1..=4 {
            let (status, body) = post_json(
                &state,
                &token,
                "/v1/tasks",
                json!({
                    "page": page,
                    "page_size": 2,
                    "filters": {},
                    "sort": {"field": "resource_kind", "direction": direction}
                }),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "page {page}: {body}");
            assert_eq!(body["page"]["total_items"], json!(7));
            assert_eq!(body["page"]["total_pages"], json!(4));
            assert_eq!(body["sort"]["field"], "resource_kind");
            assert_eq!(body["sort"]["direction"], direction);
            items.extend(body["items"].as_array().unwrap().clone());
        }
        assert_eq!(
            item_ids(&items, "task_id"),
            expected_ids,
            "resource_kind {direction} order"
        );
    }

    let desc_ids = vec![
        "op-07", "op-06", "op-05", "op-04", "op-03", "op-02", "op-01",
    ];
    let asc_ids = vec![
        "op-01", "op-02", "op-03", "op-04", "op-05", "op-06", "op-07",
    ];
    // Aliases of the default descending field inherit desc when direction is
    // omitted, and the response echoes the canonical field/direction.
    for extra in [
        json!({}),
        json!({"sort": {"field": "requested_at"}}),
        json!({"sort": {"field": "started"}}),
        json!({"sort": {"field": "started_at"}}),
        json!({"sort": {"field": "startedunixms"}}),
        json!({"sort": "started_at"}),
        json!({"sort": "requested_at"}),
        json!({"sort_field": "requested_at"}),
        json!({"sort_by": "started"}),
    ] {
        let mut body = json!({"page": 1, "page_size": 50, "filters": {}});
        if let Value::Object(extra_map) = extra {
            body.as_object_mut().unwrap().extend(extra_map);
        }
        let (status, response) = post_json(&state, &token, "/v1/tasks", body).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        assert_eq!(response["sort"]["field"], "started_unix_ms");
        assert_eq!(response["sort"]["direction"], "desc");
        assert_eq!(
            item_ids(response["items"].as_array().unwrap(), "task_id"),
            desc_ids
        );
    }

    // Explicit direction on an alias is still honored.
    let (status, explicit_asc) = post_json(
        &state,
        &token,
        "/v1/tasks",
        json!({
            "page": 1,
            "page_size": 50,
            "filters": {},
            "sort": {"field": "requested_at", "direction": "asc"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{explicit_asc}");
    assert_eq!(explicit_asc["sort"]["field"], "started_unix_ms");
    assert_eq!(explicit_asc["sort"]["direction"], "asc");
    assert_eq!(
        item_ids(explicit_asc["items"].as_array().unwrap(), "task_id"),
        asc_ids
    );

    // Non-default fields without an explicit direction still default asc.
    let (status, status_sort) = post_json(
        &state,
        &token,
        "/v1/tasks",
        json!({
            "page": 1,
            "page_size": 50,
            "filters": {},
            "sort": {"field": "status"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{status_sort}");
    assert_eq!(status_sort["sort"]["field"], "status");
    assert_eq!(status_sort["sort"]["direction"], "asc");
    assert_eq!(
        item_ids(status_sort["items"].as_array().unwrap(), "task_id"),
        asc_ids
    );

    // Status validation errors enumerate every accepted alias/variant.
    let (status, invalid_status) = post_json(
        &state,
        &token,
        "/v1/tasks",
        json!({"filters": {"status": "bogus-status"}}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid_status}");
    assert_eq!(invalid_status["code"], "BAD_REQUEST");
    let message = invalid_status["message"].as_str().expect("error message");
    assert!(message.contains("'bogus-status'"), "{message}");
    for alias in [
        "queued",
        "pending",
        "accepted",
        "running",
        "retry-pending",
        "retry_pending",
        "retrypending",
        "succeeded",
        "success",
        "completed",
        "failed",
        "error",
        "rejected",
        "cancelled",
        "canceled",
        "superseded",
        "stale",
        "conflict",
        "awaiting-operator-input",
        "awaiting_operator_input",
        "awaitingoperatorinput",
    ] {
        assert!(
            message.contains(alias),
            "status validation message missing '{alias}': {message}"
        );
    }
}

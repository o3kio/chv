#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! Integration tests for the P7-6 truthful node re-home status route
//! `GET /v1/nodes/{node_id}/rehome` (#871/#1050).
//!
//! The route reads `chv_controlplane_store::NodeRehomeRepository` rows through
//! the real BFF router and reports persisted plan/entry truth:
//! - no plan -> empty list plus a truthful false/zero summary;
//! - active plan -> exact persisted states (Pending/Migrating/Completed),
//!   destination/migration/operation ids, fences, generations, timestamps,
//!   refusal fields, and bounded/redacted proof/preflight evidence;
//! - Blocked/NeedsAttention entries and plans -> truthful counts and
//!   `blocks_maintenance_entry=true`;
//! - unresolved plan entry + terminal Completed/Cancelled history with
//!   deterministic ordering and explicit plan/entry limits/truncation;
//! - unknown/removed nodes -> 404; malformed query -> 400;
//! - auth matches the existing live-node read surfaces (viewer/operator/admin
//!   allowed, anonymous/invalid/must-change-password rejected).

use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use chv_common::SystemClock;
use chv_controlplane_store::{
    AddNodeRehomePlanEntryInput, AlertRepository, AlertRuleRepository, ApplyRunRepository,
    BackupRepository, BindNodeRehomeMigrationInput, BlockNodeRehomeEntryInput,
    CancelNodeRehomePlanInput, CompleteNodeRehomePlanInput, ConvergeNodeRehomeEntryInput,
    CreateNodeRehomePlanInput, DesiredStateRepository, DriftReportRepository, EventRepository,
    ImageRepository, MarkNodeRehomeEntryNeedsAttentionInput, MarkNodeRehomePlanBlockedInput,
    NetworkRepository, NodeEmptyProofInput, NodeRehomePlanEntryRow, NodeRehomePlanRow,
    NodeRehomePlanState, NodeRehomeRepository, NodeRepository, NotificationOutboxRepository,
    ObservedStateRepository, OperationRepository, StartNodeRehomeEntryPreflightInput,
    TopologyRepository, NODE_REHOME_PROOF_MAX_AGE_MS,
};
use chv_webui_bff::mutations::MutationService;
use chv_webui_bff::{AppState, BffError};
use sqlx::sqlite::SqlitePoolOptions;
use tower::ServiceExt;

const SRC: &str = "n-src";
const DST: &str = "n-dst";
const SRC_VER: i64 = 7;
const DST_VER: i64 = 7;
const PLACEMENT_GEN: i64 = 3;
const HANDOFF_EPOCH: i64 = 4;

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

async fn seed_jwt_as(
    state: &AppState,
    user_id: &str,
    role: &str,
    must_change_password: bool,
) -> String {
    sqlx::query(
        "INSERT INTO users (user_id, username, password_hash, role, must_change_password) \
         VALUES (?, ?, 'x', ?, ?)",
    )
    .bind(user_id)
    .bind(user_id)
    .bind(role)
    .bind(i64::from(must_change_password))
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
        username: user_id.to_string(),
        role: role.to_string(),
        exp,
        must_change_password,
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

async fn seed_node(state: &AppState, node_id: &str) {
    sqlx::query("INSERT OR IGNORE INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
        .bind(node_id)
        .bind(format!("host-{node_id}"))
        .bind(format!("Node {node_id}"))
        .execute(&state.pool)
        .await
        .expect("seed node");
    sqlx::query(
        "INSERT OR IGNORE INTO node_desired_state (node_id, desired_generation, desired_state) \
         VALUES (?, 1, 'Draining')",
    )
    .bind(node_id)
    .execute(&state.pool)
    .await
    .expect("seed node desired state");
}

async fn seed_vm(state: &AppState, vm_id: &str, node_id: &str) {
    sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?, ?, ?)")
        .bind(vm_id)
        .bind(node_id)
        .bind(vm_id)
        .execute(&state.pool)
        .await
        .expect("seed vm");
}

async fn seed_core_migration(
    state: &AppState,
    migration_id: &str,
    vm_id: &str,
    source_node_id: &str,
    destination_node_id: &str,
) -> String {
    let operation_id = format!("op-{migration_id}");
    sqlx::query(
        r#"INSERT INTO operations
               (operation_id, idempotency_key, resource_kind, resource_id,
                operation_type, status, requested_at)
           VALUES (?, ?, 'vm', ?, 'MigrateVm', 'Accepted',
                   strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))"#,
    )
    .bind(&operation_id)
    .bind(format!("idem-{migration_id}"))
    .bind(vm_id)
    .execute(&state.pool)
    .await
    .expect("seed operation");
    let now_ms = chv_common::now_unix_ms();
    sqlx::query(
        r#"INSERT INTO migrations (
               migration_id, operation_id, vm_id, source_node_id,
               destination_node_id, phase, mode, migration_lane,
               source_expected_vm_version, destination_expected_vm_version,
               core_placement_generation, core_handoff_epoch,
               source_core_operation_id, destination_core_operation_id,
               cancel_source_core_operation_id,
               cancel_destination_core_operation_id,
               source_observed_at_ms, destination_observed_at_ms,
               preflight_report_json
           ) VALUES (
               ?, ?, ?, ?, ?, 'PreflightPassed', 'shared_storage_memory', 'core',
               ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, '{}'
           )"#,
    )
    .bind(migration_id)
    .bind(&operation_id)
    .bind(vm_id)
    .bind(source_node_id)
    .bind(destination_node_id)
    .bind(SRC_VER)
    .bind(DST_VER)
    .bind(PLACEMENT_GEN)
    .bind(HANDOFF_EPOCH)
    .bind(format!("src-{migration_id}"))
    .bind(format!("dst-{migration_id}"))
    .bind(format!("cancel-src-{migration_id}"))
    .bind(format!("cancel-dst-{migration_id}"))
    .bind(now_ms)
    .bind(now_ms)
    .execute(&state.pool)
    .await
    .expect("seed core migration");
    operation_id
}

async fn create_plan(
    repo: &NodeRehomeRepository,
    plan_id: &str,
    node_id: &str,
    allow_workload_stop: bool,
    operation_id: &str,
) -> NodeRehomePlanRow {
    repo.create_or_reuse_plan(
        &CreateNodeRehomePlanInput {
            plan_id: plan_id.to_string(),
            node_id: node_id.to_string(),
            target_node_id: Some(DST.to_string()),
            allow_workload_stop,
            requested_by: Some("op-user".to_string()),
            reason: Some("explicit operator drain".to_string()),
            operation_id: Some(operation_id.to_string()),
        },
        None,
    )
    .await
    .expect("create plan")
    .plan
}

async fn add_entry(repo: &NodeRehomeRepository, plan_id: &str, vm_id: &str) {
    repo.add_entry(
        &AddNodeRehomePlanEntryInput {
            plan_id: plan_id.to_string(),
            vm_id: vm_id.to_string(),
            requested_by: Some("op-user".to_string()),
        },
        None,
    )
    .await
    .expect("add entry");
}

async fn start_preflight(
    repo: &NodeRehomeRepository,
    plan_id: &str,
    vm_id: &str,
    generation: i64,
) -> NodeRehomePlanEntryRow {
    repo.start_entry_preflight(
        &StartNodeRehomeEntryPreflightInput {
            plan_id: plan_id.to_string(),
            vm_id: vm_id.to_string(),
            expected_generation: generation,
            actor: Some("rehomer".to_string()),
        },
        None,
    )
    .await
    .expect("start preflight")
}

#[allow(clippy::too_many_arguments)]
async fn bind_entry(
    repo: &NodeRehomeRepository,
    plan_id: &str,
    vm_id: &str,
    entry_generation: i64,
    migration_id: &str,
    operation_id: &str,
    preflight_report_json: Option<String>,
) -> NodeRehomePlanEntryRow {
    repo.bind_entry_migration(
        &BindNodeRehomeMigrationInput {
            plan_id: plan_id.to_string(),
            vm_id: vm_id.to_string(),
            expected_generation: entry_generation,
            destination_node_id: DST.to_string(),
            migration_id: migration_id.to_string(),
            operation_id: operation_id.to_string(),
            placement_generation: PLACEMENT_GEN,
            source_expected_vm_version: SRC_VER,
            destination_expected_vm_version: DST_VER,
            handoff_epoch: HANDOFF_EPOCH,
            preflight_report_json,
            actor: Some("rehomer".to_string()),
        },
        None,
    )
    .await
    .expect("bind entry migration")
}

async fn get_json(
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

#[tokio::test]
async fn node_rehome_empty_returns_truthful_empty_summary() {
    let state = build_state().await;
    let token = seed_jwt_as(&state, "u-viewer", "viewer", false).await;
    seed_node(&state, SRC).await;

    let (status, body) = get_json(state, "/v1/nodes/n-src/rehome", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["node_id"], SRC);
    assert_eq!(body["summary"]["unresolved_plan"], false);
    assert_eq!(
        body["summary"]["unresolved_plan_id"],
        serde_json::Value::Null
    );
    assert_eq!(
        body["summary"]["unresolved_plan_state"],
        serde_json::Value::Null
    );
    assert_eq!(body["summary"]["blocks_maintenance_entry"], false);
    assert_eq!(body["summary"]["plan_count"], 0);
    assert_eq!(body["summary"]["returned_plan_count"], 0);
    assert_eq!(body["summary"]["blocked_entry_count"], 0);
    assert_eq!(body["summary"]["needs_attention_entry_count"], 0);
    assert_eq!(body["summary"]["in_flight_entry_count"], 0);
    assert_eq!(body["summary"]["non_terminal_migration_count"], 0);
    assert_eq!(body["limit"], 20);
    assert_eq!(body["truncated"], false);
    assert_eq!(body["plans"], serde_json::json!([]));
}

#[tokio::test]
async fn node_rehome_active_plan_serializes_persisted_entries_and_fences() {
    let state = build_state().await;
    let token = seed_jwt_as(&state, "u-operator", "operator", false).await;
    seed_node(&state, SRC).await;
    seed_node(&state, DST).await;
    for vm_id in ["vm-a-pending", "vm-b-migrating", "vm-c-completed"] {
        seed_vm(&state, vm_id, SRC).await;
    }
    let repo = NodeRehomeRepository::new(state.pool.clone());
    let plan = create_plan(&repo, "plan-active", SRC, true, "op-drain").await;
    assert_eq!(plan.generation, 1);
    for vm_id in ["vm-a-pending", "vm-b-migrating", "vm-c-completed"] {
        add_entry(&repo, "plan-active", vm_id).await;
    }

    // Completed entry first so the plan's single in-flight slot is free for
    // the Migrating entry; its preflight report is oversized and must be
    // bounded/omitted rather than echoed raw.
    let started_completed = start_preflight(&repo, "plan-active", "vm-c-completed", 1).await;
    let op_completed =
        seed_core_migration(&state, "mig-completed", "vm-c-completed", SRC, DST).await;
    let long_padding = "P".repeat(9_000);
    let large_report = format!(r#"{{"eligible":true,"padding":"{long_padding}"}}"#);
    let bound_completed = bind_entry(
        &repo,
        "plan-active",
        "vm-c-completed",
        started_completed.generation,
        "mig-completed",
        &op_completed,
        Some(large_report),
    )
    .await;
    sqlx::query(
        "UPDATE migrations SET phase = 'Completed', \
         destination_receiver_ready_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
         destination_activation_observed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
         destination_promoted_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
         WHERE migration_id = 'mig-completed'",
    )
    .execute(&state.pool)
    .await
    .expect("complete migration proof");
    let current_plan = repo.get_plan("plan-active").await.unwrap().unwrap();
    let completed = repo
        .converge_entry_from_migration(
            &ConvergeNodeRehomeEntryInput {
                plan_id: "plan-active".to_string(),
                vm_id: "vm-c-completed".to_string(),
                expected_entry_generation: bound_completed.generation,
                expected_plan_generation: current_plan.generation,
                actor: Some("reaper".to_string()),
            },
            None,
        )
        .await
        .expect("converge completed entry");
    assert_eq!(completed.entry.state, "Completed");

    let started_migrating = start_preflight(&repo, "plan-active", "vm-b-migrating", 1).await;
    let op_migrating =
        seed_core_migration(&state, "mig-migrating", "vm-b-migrating", SRC, DST).await;
    let small_report = serde_json::json!({
        "eligible": true,
        "destination_node_id": DST,
        "api_token": "super-secret-token-value",
        "apiKey": "camel-secret-value",
        "private-key": "hyphen-secret-value",
        "passphrase": "phrase-secret-value",
    })
    .to_string();
    let bound_migrating = bind_entry(
        &repo,
        "plan-active",
        "vm-b-migrating",
        started_migrating.generation,
        "mig-migrating",
        &op_migrating,
        Some(small_report),
    )
    .await;
    assert_eq!(bound_migrating.state, "Migrating");

    let (status, body) = get_json(state, "/v1/nodes/n-src/rehome", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let raw_body = body.to_string();
    for secret in [
        "super-secret-token-value",
        "camel-secret-value",
        "hyphen-secret-value",
        "phrase-secret-value",
    ] {
        assert!(
            !raw_body.contains(secret),
            "preflight report secrets must be redacted: {raw_body}"
        );
    }
    assert!(
        !raw_body.contains(&"P".repeat(500)),
        "oversized preflight report bytes must not be echoed"
    );

    assert_eq!(body["node_id"], SRC);
    assert_eq!(body["summary"]["unresolved_plan"], true);
    assert_eq!(body["summary"]["unresolved_plan_id"], "plan-active");
    assert_eq!(body["summary"]["unresolved_plan_state"], "Active");
    assert_eq!(body["summary"]["blocks_maintenance_entry"], true);
    assert_eq!(body["summary"]["plan_count"], 1);
    assert_eq!(body["summary"]["returned_plan_count"], 1);
    assert_eq!(body["summary"]["blocked_entry_count"], 0);
    assert_eq!(body["summary"]["needs_attention_entry_count"], 0);
    assert_eq!(body["summary"]["in_flight_entry_count"], 1);
    assert_eq!(body["summary"]["non_terminal_migration_count"], 1);

    let plan_json = &body["plans"][0];
    assert_eq!(plan_json["plan_id"], "plan-active");
    assert_eq!(plan_json["node_id"], SRC);
    assert_eq!(plan_json["target_node_id"], DST);
    assert_eq!(plan_json["state"], "Active");
    assert_eq!(plan_json["allow_workload_stop"], true);
    assert_eq!(plan_json["requested_by"], "op-user");
    assert!(plan_json["requested_at"].as_str().is_some());
    assert_eq!(plan_json["reason"], "explicit operator drain");
    assert_eq!(plan_json["operation_id"], "op-drain");
    assert_eq!(plan_json["refusal_code"], serde_json::Value::Null);
    assert_eq!(plan_json["refusal_reason"], serde_json::Value::Null);
    assert_eq!(plan_json["error_message"], serde_json::Value::Null);
    assert_eq!(plan_json["generation"], 1);
    assert_eq!(plan_json["node_empty_proof"]["present"], false);
    assert_eq!(
        plan_json["node_empty_proof"]["observed_at_ms"],
        serde_json::Value::Null
    );
    assert_eq!(
        plan_json["node_empty_proof"]["fresh_until_ms"],
        serde_json::Value::Null
    );
    assert_eq!(
        plan_json["node_empty_proof"]["evidence"],
        serde_json::Value::Null
    );
    assert_eq!(plan_json["cancel_requested_at"], serde_json::Value::Null);
    assert_eq!(plan_json["cancelled_at"], serde_json::Value::Null);
    assert_eq!(plan_json["resolved_at"], serde_json::Value::Null);
    assert_eq!(plan_json["resumed_at"], serde_json::Value::Null);
    assert_eq!(plan_json["completed_at"], serde_json::Value::Null);
    assert_eq!(plan_json["entry_count"], 3);
    assert_eq!(plan_json["returned_entry_count"], 3);
    assert_eq!(plan_json["entries_truncated"], false);

    let entries = plan_json["entries"].as_array().expect("entries array");
    assert_eq!(entries.len(), 3);
    let states: Vec<&str> = entries
        .iter()
        .map(|entry| entry["state"].as_str().expect("entry state"))
        .collect();
    assert_eq!(states, vec!["Pending", "Migrating", "Completed"]);
    let vm_ids: Vec<&str> = entries
        .iter()
        .map(|entry| entry["vm_id"].as_str().expect("vm_id"))
        .collect();
    assert_eq!(
        vm_ids,
        vec!["vm-a-pending", "vm-b-migrating", "vm-c-completed"]
    );

    let pending = &entries[0];
    assert_eq!(pending["destination_node_id"], serde_json::Value::Null);
    assert_eq!(pending["migration_id"], serde_json::Value::Null);
    assert_eq!(pending["preflight_report"]["present"], false);
    assert_eq!(
        pending["preflight_report"]["report"],
        serde_json::Value::Null
    );

    let migrating = &entries[1];
    assert_eq!(migrating["destination_node_id"], DST);
    assert_eq!(migrating["migration_id"], "mig-migrating");
    assert_eq!(migrating["operation_id"], op_migrating);
    assert_eq!(migrating["placement_generation"], PLACEMENT_GEN);
    assert_eq!(migrating["source_expected_vm_version"], SRC_VER);
    assert_eq!(migrating["destination_expected_vm_version"], DST_VER);
    assert_eq!(migrating["handoff_epoch"], HANDOFF_EPOCH);
    assert_eq!(migrating["generation"], bound_migrating.generation);
    assert_eq!(migrating["refusal_code"], serde_json::Value::Null);
    assert_eq!(migrating["refusal_reason"], serde_json::Value::Null);
    assert_eq!(migrating["error_message"], serde_json::Value::Null);
    assert!(migrating["started_at"].as_str().is_some());
    assert_eq!(migrating["completed_at"], serde_json::Value::Null);
    assert!(migrating["created_at"].as_str().is_some());
    assert!(migrating["updated_at"].as_str().is_some());
    assert_eq!(migrating["preflight_report"]["present"], true);
    assert_eq!(migrating["preflight_report"]["truncated"], false);
    assert_eq!(
        migrating["preflight_report"]["report"]["destination_node_id"],
        DST
    );
    assert_eq!(
        migrating["preflight_report"]["report"]["api_token"],
        "[REDACTED]"
    );
    assert_eq!(
        migrating["preflight_report"]["report"]["apiKey"],
        "[REDACTED]"
    );
    assert_eq!(
        migrating["preflight_report"]["report"]["private-key"],
        "[REDACTED]"
    );
    assert_eq!(
        migrating["preflight_report"]["report"]["passphrase"],
        "[REDACTED]"
    );

    let completed_json = &entries[2];
    assert_eq!(completed_json["destination_node_id"], DST);
    assert_eq!(completed_json["migration_id"], "mig-completed");
    assert_eq!(completed_json["operation_id"], op_completed);
    assert_eq!(completed_json["generation"], completed.entry.generation);
    assert!(completed_json["completed_at"].as_str().is_some());
    assert_eq!(completed_json["preflight_report"]["present"], true);
    assert_eq!(completed_json["preflight_report"]["truncated"], true);
    assert_eq!(
        completed_json["preflight_report"]["report"]["available"],
        false
    );
    assert_eq!(
        completed_json["preflight_report"]["report"]["reason"],
        "evidence_exceeds_response_limit"
    );
    assert!(
        completed_json["preflight_report"]["report"]["original_bytes"]
            .as_u64()
            .unwrap()
            > 8_000
    );
}

#[tokio::test]
async fn node_rehome_entry_truncation_invalid_report_and_query_validation() {
    let state = build_state().await;
    let token = seed_jwt_as(&state, "u-viewer", "viewer", false).await;
    seed_node(&state, SRC).await;
    seed_node(&state, DST).await;
    let repo = NodeRehomeRepository::new(state.pool.clone());
    create_plan(&repo, "plan-large", SRC, false, "op-large").await;

    sqlx::query(
        "WITH RECURSIVE seq(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM seq WHERE x < 201) \
         INSERT INTO vms (vm_id, node_id, display_name) \
         SELECT printf('vm-%03d', x), 'n-src', printf('vm-%03d', x) FROM seq",
    )
    .execute(&state.pool)
    .await
    .expect("seed 201 VMs");
    sqlx::query(
        "WITH RECURSIVE seq(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM seq WHERE x < 201) \
         INSERT INTO node_rehome_plan_entries \
             (plan_id, vm_id, state, requested_by, created_at, updated_at, generation) \
         SELECT 'plan-large', printf('vm-%03d', x), 'Pending', 'op-user', \
                '2026-01-04T00:00:00Z', '2026-01-04T00:00:00Z', 1 FROM seq",
    )
    .execute(&state.pool)
    .await
    .expect("seed 201 entries");
    sqlx::query(
        "UPDATE node_rehome_plan_entries SET preflight_report_json = '{not-valid-json' \
         WHERE plan_id = 'plan-large' AND vm_id = 'vm-001'",
    )
    .execute(&state.pool)
    .await
    .expect("corrupt one persisted report");

    let (status, body) = get_json(
        state.clone(),
        "/v1/nodes/n-src/rehome?limit=1",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["summary"]["plan_count"], 1);
    assert_eq!(body["summary"]["returned_plan_count"], 1);
    let plan = &body["plans"][0];
    assert_eq!(plan["entry_count"], 201);
    assert_eq!(plan["returned_entry_count"], 200);
    assert_eq!(plan["entries_truncated"], true);
    assert_eq!(plan["entries"].as_array().unwrap().len(), 200);
    let first = &plan["entries"][0];
    assert_eq!(first["vm_id"], "vm-001");
    assert_eq!(first["preflight_report"]["present"], true);
    assert_eq!(first["preflight_report"]["truncated"], true);
    assert_eq!(first["preflight_report"]["report"]["available"], false);
    assert_eq!(
        first["preflight_report"]["report"]["reason"],
        "evidence_not_valid_json"
    );

    let (status, invalid) = get_json(
        state.clone(),
        "/v1/nodes/n-src/rehome?foo=bar",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(invalid["code"], "BAD_REQUEST");

    let (status, zero_clamped) =
        get_json(state, "/v1/nodes/n-src/rehome?limit=0", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(zero_clamped["limit"], 1);
    assert_eq!(zero_clamped["summary"]["returned_plan_count"], 1);
    assert_eq!(zero_clamped["truncated"], false);
}

#[tokio::test]
async fn node_rehome_invalid_persisted_proof_json_is_not_echoed() {
    let state = build_state().await;
    let token = seed_jwt_as(&state, "u-viewer", "viewer", false).await;
    seed_node(&state, SRC).await;
    seed_node(&state, DST).await;
    let repo = NodeRehomeRepository::new(state.pool.clone());
    create_plan(&repo, "plan-proof", SRC, false, "op-proof").await;
    let observed_at_ms = chv_common::now_unix_ms();
    repo.complete_plan(
        &CompleteNodeRehomePlanInput {
            plan_id: "plan-proof".to_string(),
            expected_state: NodeRehomePlanState::Active,
            expected_generation: 1,
            proof: NodeEmptyProofInput {
                observed_at_ms,
                evidence_json: r#"{"probe":"workloads"}"#.to_string(),
            },
            actor: Some("operator".to_string()),
        },
        None,
    )
    .await
    .expect("complete empty plan");
    sqlx::query(
        "UPDATE node_rehome_plans SET node_empty_proof_evidence_json = '{not-valid-json' \
         WHERE plan_id = 'plan-proof'",
    )
    .execute(&state.pool)
    .await
    .expect("corrupt persisted proof JSON");

    let (status, body) = get_json(state, "/v1/nodes/n-src/rehome", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let plan = &body["plans"][0];
    assert_eq!(plan["state"], "Completed");
    assert_eq!(plan["node_empty_proof"]["present"], true);
    assert_eq!(plan["node_empty_proof"]["evidence_truncated"], true);
    assert_eq!(plan["node_empty_proof"]["evidence"]["available"], false);
    assert_eq!(
        plan["node_empty_proof"]["evidence"]["reason"],
        "evidence_not_valid_json"
    );
}

#[tokio::test]
async fn node_rehome_blocked_and_needs_attention_truth_and_maintenance_block() {
    let state = build_state().await;
    let token = seed_jwt_as(&state, "u-operator", "operator", false).await;
    seed_node(&state, SRC).await;
    seed_node(&state, "n-blocked").await;
    seed_node(&state, DST).await;
    for (vm_id, node_id) in [
        ("vm-attention", SRC),
        ("vm-blocked", SRC),
        ("vm-blocked-plan", "n-blocked"),
    ] {
        seed_vm(&state, vm_id, node_id).await;
    }
    let repo = NodeRehomeRepository::new(state.pool.clone());

    // NeedsAttention entry + plan, plus a preserved Blocked entry in the same
    // plan (blocked preflight entry is never auto-cancelled by attention).
    create_plan(&repo, "plan-attention", SRC, false, "op-attention").await;
    add_entry(&repo, "plan-attention", "vm-attention").await;
    add_entry(&repo, "plan-attention", "vm-blocked").await;

    let blocked_preflight = start_preflight(&repo, "plan-attention", "vm-blocked", 1).await;
    repo.block_entry(
        &BlockNodeRehomeEntryInput {
            plan_id: "plan-attention".to_string(),
            vm_id: "vm-blocked".to_string(),
            expected_generation: blocked_preflight.generation,
            refusal_code: "MIGRATION_CPU_INCOMPATIBLE".to_string(),
            refusal_reason: "source and destination CPU baselines differ".to_string(),
            actor: Some("rehomer".to_string()),
        },
        None,
    )
    .await
    .expect("block entry");

    let attention_preflight = start_preflight(&repo, "plan-attention", "vm-attention", 1).await;
    let attention = repo
        .mark_entry_needs_attention(
            &MarkNodeRehomeEntryNeedsAttentionInput {
                plan_id: "plan-attention".to_string(),
                vm_id: "vm-attention".to_string(),
                expected_entry_generation: attention_preflight.generation,
                expected_plan_generation: 1,
                refusal_code: Some("MIGRATION_NEEDS_ATTENTION".to_string()),
                refusal_reason: "post-send migration state is ambiguous".to_string(),
                actor: Some("reaper".to_string()),
            },
            None,
        )
        .await
        .expect("mark needs attention");
    assert_eq!(attention.plan.state, "NeedsAttention");
    assert_eq!(attention.entry.state, "NeedsAttention");

    let (status, body) = get_json(state.clone(), "/v1/nodes/n-src/rehome", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["summary"]["unresolved_plan"], true);
    assert_eq!(body["summary"]["unresolved_plan_id"], "plan-attention");
    assert_eq!(body["summary"]["unresolved_plan_state"], "NeedsAttention");
    assert_eq!(body["summary"]["blocks_maintenance_entry"], true);
    assert_eq!(body["summary"]["blocked_entry_count"], 1);
    assert_eq!(body["summary"]["needs_attention_entry_count"], 1);
    assert_eq!(body["summary"]["in_flight_entry_count"], 0);
    assert_eq!(body["summary"]["plan_count"], 1);

    let plan_json = &body["plans"][0];
    assert_eq!(plan_json["state"], "NeedsAttention");
    assert_eq!(plan_json["generation"], attention.plan.generation);
    assert_eq!(plan_json["refusal_code"], "MIGRATION_NEEDS_ATTENTION");
    assert_eq!(
        plan_json["refusal_reason"],
        "post-send migration state is ambiguous"
    );
    assert_eq!(
        plan_json["error_message"],
        "post-send migration state is ambiguous"
    );
    let entries = plan_json["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["vm_id"], "vm-attention");
    assert_eq!(entries[0]["state"], "NeedsAttention");
    assert_eq!(entries[0]["refusal_code"], "MIGRATION_NEEDS_ATTENTION");
    assert_eq!(
        entries[0]["refusal_reason"],
        "post-send migration state is ambiguous"
    );
    assert_eq!(entries[1]["vm_id"], "vm-blocked");
    assert_eq!(entries[1]["state"], "Blocked");
    assert_eq!(entries[1]["refusal_code"], "MIGRATION_CPU_INCOMPATIBLE");
    assert_eq!(
        entries[1]["refusal_reason"],
        "source and destination CPU baselines differ"
    );

    // Blocked plan state on a second node is also surfaced truthfully.
    create_plan(&repo, "plan-blocked", "n-blocked", false, "op-blocked").await;
    add_entry(&repo, "plan-blocked", "vm-blocked-plan").await;
    let preflight = start_preflight(&repo, "plan-blocked", "vm-blocked-plan", 1).await;
    repo.block_entry(
        &BlockNodeRehomeEntryInput {
            plan_id: "plan-blocked".to_string(),
            vm_id: "vm-blocked-plan".to_string(),
            expected_generation: preflight.generation,
            refusal_code: "MIGRATION_DEST_CAPACITY".to_string(),
            refusal_reason: "destination has insufficient memory headroom".to_string(),
            actor: Some("rehomer".to_string()),
        },
        None,
    )
    .await
    .expect("block entry on blocked plan");
    let blocked_plan = repo
        .mark_plan_blocked(
            &MarkNodeRehomePlanBlockedInput {
                plan_id: "plan-blocked".to_string(),
                expected_state: NodeRehomePlanState::Active,
                expected_generation: 1,
                refusal_code: "PLACEMENT_UNSATISFIABLE".to_string(),
                refusal_reason: "no eligible destination".to_string(),
                actor: Some("operator".to_string()),
            },
            None,
        )
        .await
        .expect("mark plan blocked");
    assert_eq!(blocked_plan.state, "Blocked");

    let (status, blocked_body) = get_json(state, "/v1/nodes/n-blocked/rehome", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(blocked_body["summary"]["unresolved_plan"], true);
    assert_eq!(blocked_body["summary"]["unresolved_plan_state"], "Blocked");
    assert_eq!(blocked_body["summary"]["blocks_maintenance_entry"], true);
    assert_eq!(blocked_body["summary"]["blocked_entry_count"], 1);
    assert_eq!(blocked_body["summary"]["needs_attention_entry_count"], 0);
    assert_eq!(blocked_body["summary"]["in_flight_entry_count"], 0);
    assert_eq!(blocked_body["plans"][0]["state"], "Blocked");
    assert_eq!(
        blocked_body["plans"][0]["refusal_code"],
        "PLACEMENT_UNSATISFIABLE"
    );
    assert_eq!(
        blocked_body["plans"][0]["refusal_reason"],
        "no eligible destination"
    );
}

#[tokio::test]
async fn node_rehome_history_is_ordered_and_reports_terminal_audit_truth() {
    let state = build_state().await;
    let token = seed_jwt_as(&state, "u-viewer", "viewer", false).await;
    seed_node(&state, SRC).await;
    seed_node(&state, DST).await;
    seed_vm(&state, "vm-hist", SRC).await;
    seed_vm(&state, "vm-a", SRC).await;
    seed_vm(&state, "vm-b", SRC).await;
    let repo = NodeRehomeRepository::new(state.pool.clone());

    // Cancelled history plan with a pre-send entry auto-cancelled by the store.
    create_plan(&repo, "plan-history", SRC, false, "op-history").await;
    add_entry(&repo, "plan-history", "vm-hist").await;
    let cancelled_plan = repo
        .cancel_plan(
            &CancelNodeRehomePlanInput {
                plan_id: "plan-history".to_string(),
                expected_state: NodeRehomePlanState::Active,
                expected_generation: 1,
                reason: "operator cancelled drain".to_string(),
                actor: Some("operator".to_string()),
            },
            None,
        )
        .await
        .expect("cancel plan");
    assert_eq!(cancelled_plan.state, "Cancelled");

    // Completed history plan with durable fresh node-empty proof.
    create_plan(&repo, "plan-completed", SRC, false, "op-completed").await;
    let observed_at_ms = chv_common::now_unix_ms();
    let completed_plan = repo
        .complete_plan(
            &CompleteNodeRehomePlanInput {
                plan_id: "plan-completed".to_string(),
                expected_state: NodeRehomePlanState::Active,
                expected_generation: 1,
                proof: NodeEmptyProofInput {
                    observed_at_ms,
                    evidence_json: serde_json::json!({
                        "probe": "workloads",
                        "remaining": [],
                        "secret": "proof-secret-value",
                    })
                    .to_string(),
                },
                actor: Some("operator".to_string()),
            },
            None,
        )
        .await
        .expect("complete plan");
    assert_eq!(completed_plan.state, "Completed");

    // Current unresolved plan with two Pending entries; pin created_at values
    // so plan/entry ordering is deterministic even when rows share a second.
    create_plan(&repo, "plan-active", SRC, false, "op-active").await;
    add_entry(&repo, "plan-active", "vm-b").await;
    add_entry(&repo, "plan-active", "vm-a").await;
    sqlx::query(
        "UPDATE node_rehome_plans SET created_at = CASE plan_id \
            WHEN 'plan-history' THEN '2026-01-01T00:00:00Z' \
            WHEN 'plan-completed' THEN '2026-01-02T00:00:00Z' \
            WHEN 'plan-active' THEN '2026-01-03T00:00:00Z' \
            ELSE created_at END",
    )
    .execute(&state.pool)
    .await
    .expect("pin plan created_at ordering");
    sqlx::query(
        "UPDATE node_rehome_plan_entries SET created_at = '2026-01-03T00:00:00Z' \
         WHERE plan_id = 'plan-active'",
    )
    .execute(&state.pool)
    .await
    .expect("pin entry created_at ordering");

    let (status, body) = get_json(state.clone(), "/v1/nodes/n-src/rehome", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let raw_body = body.to_string();
    assert!(
        !raw_body.contains("proof-secret-value"),
        "node-empty proof evidence secrets must be redacted: {raw_body}"
    );
    assert_eq!(body["summary"]["unresolved_plan"], true);
    assert_eq!(body["summary"]["unresolved_plan_id"], "plan-active");
    assert_eq!(body["summary"]["unresolved_plan_state"], "Active");
    assert_eq!(body["summary"]["blocks_maintenance_entry"], true);
    assert_eq!(body["summary"]["plan_count"], 3);
    assert_eq!(body["summary"]["returned_plan_count"], 3);
    assert_eq!(body["summary"]["blocked_entry_count"], 0);
    assert_eq!(body["summary"]["needs_attention_entry_count"], 0);
    assert_eq!(body["summary"]["in_flight_entry_count"], 0);
    assert_eq!(body["summary"]["non_terminal_migration_count"], 0);
    assert_eq!(body["truncated"], false);

    let plans = body["plans"].as_array().expect("plans array");
    assert_eq!(plans.len(), 3);
    let plan_ids: Vec<&str> = plans
        .iter()
        .map(|plan| plan["plan_id"].as_str().expect("plan_id"))
        .collect();
    assert_eq!(
        plan_ids,
        vec!["plan-active", "plan-completed", "plan-history"]
    );

    let active = &plans[0];
    let active_vm_order: Vec<&str> = active["entries"]
        .as_array()
        .expect("active entries")
        .iter()
        .map(|entry| entry["vm_id"].as_str().expect("vm_id"))
        .collect();
    assert_eq!(active_vm_order, vec!["vm-a", "vm-b"]);
    assert_eq!(active["entries"][0]["state"], "Pending");

    let completed = &plans[1];
    assert_eq!(completed["state"], "Completed");
    assert_eq!(completed["generation"], completed_plan.generation);
    assert!(completed["completed_at"].as_str().is_some());
    assert_eq!(completed["node_empty_proof"]["present"], true);
    assert_eq!(
        completed["node_empty_proof"]["observed_at_ms"],
        observed_at_ms
    );
    assert_eq!(
        completed["node_empty_proof"]["fresh_until_ms"],
        observed_at_ms + NODE_REHOME_PROOF_MAX_AGE_MS
    );
    assert_eq!(completed["node_empty_proof"]["evidence_truncated"], false);
    assert_eq!(
        completed["node_empty_proof"]["evidence"]["probe"],
        "workloads"
    );
    assert_eq!(
        completed["node_empty_proof"]["evidence"]["remaining"],
        serde_json::json!([])
    );
    assert_eq!(
        completed["node_empty_proof"]["evidence"]["secret"],
        "[REDACTED]"
    );

    let history = &plans[2];
    assert_eq!(history["state"], "Cancelled");
    assert_eq!(history["generation"], cancelled_plan.generation);
    assert!(history["cancel_requested_at"].as_str().is_some());
    assert_eq!(history["cancel_requested_by"], "operator");
    assert_eq!(history["cancel_reason"], "operator cancelled drain");
    assert!(history["cancelled_at"].as_str().is_some());
    assert_eq!(history["cancelled_by"], "operator");
    assert!(history["completed_at"].is_null());
    let history_entry = &history["entries"][0];
    assert_eq!(history_entry["vm_id"], "vm-hist");
    assert_eq!(history_entry["state"], "Cancelled");
    assert!(history_entry["cancelled_at"].as_str().is_some());
    assert_eq!(history_entry["cancelled_by"], "operator");
    assert_eq!(history_entry["cancel_reason"], "operator cancelled drain");

    // Plan limit applies only to the returned list; summary counts stay total
    // and truncation is explicit.
    let (status, limited) = get_json(
        state.clone(),
        "/v1/nodes/n-src/rehome?limit=1",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(limited["limit"], 1);
    assert_eq!(limited["truncated"], true);
    assert_eq!(limited["summary"]["plan_count"], 3);
    assert_eq!(limited["summary"]["returned_plan_count"], 1);
    assert_eq!(limited["plans"].as_array().unwrap().len(), 1);
    assert_eq!(limited["plans"][0]["plan_id"], "plan-active");

    let (status, clamped) = get_json(
        state.clone(),
        "/v1/nodes/n-src/rehome?limit=9999",
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(clamped["limit"], 100);
    assert_eq!(clamped["summary"]["returned_plan_count"], 3);
    assert_eq!(clamped["truncated"], false);

    let (status, invalid) =
        get_json(state, "/v1/nodes/n-src/rehome?limit=bogus", Some(&token)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(invalid["code"], "BAD_REQUEST");
}

#[tokio::test]
async fn node_rehome_unknown_removed_and_invalid_node_ids() {
    let state = build_state().await;
    let token = seed_jwt_as(&state, "u-viewer", "viewer", false).await;

    let (status, body) = get_json(state.clone(), "/v1/nodes/n-missing/rehome", Some(&token)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "NOT_FOUND");
    assert!(body["message"]
        .as_str()
        .unwrap_or_default()
        .contains("n-missing"));

    seed_node(&state, "removed-node").await;
    sqlx::query(
        "UPDATE nodes SET removed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
         membership_state = 'removed' WHERE node_id = 'removed-node'",
    )
    .execute(&state.pool)
    .await
    .expect("tombstone node");
    let (status, body) =
        get_json(state.clone(), "/v1/nodes/removed-node/rehome", Some(&token)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "NOT_FOUND");

    let overly_long = "n".repeat(300);
    let (status, body) = get_json(
        state,
        &format!("/v1/nodes/{overly_long}/rehome"),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "BAD_REQUEST");
}

#[tokio::test]
async fn node_rehome_auth_matrix_matches_live_node_read_surface() {
    let state = build_state().await;
    seed_node(&state, SRC).await;

    let (status, body) = get_json(state.clone(), "/v1/nodes/n-src/rehome", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "UNAUTHORIZED");

    let (status, body) = get_json(
        state.clone(),
        "/v1/nodes/n-src/rehome",
        Some("not-a-valid-token"),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "UNAUTHORIZED");

    let viewer = seed_jwt_as(&state, "u-viewer", "viewer", false).await;
    let operator = seed_jwt_as(&state, "u-operator", "operator", false).await;
    let admin = seed_jwt_as(&state, "u-admin", "admin", false).await;
    let rotating = seed_jwt_as(&state, "u-rotating", "operator", true).await;

    for token in [&viewer, &operator, &admin] {
        let (status, body) = get_json(
            state.clone(),
            "/v1/nodes/n-src/rehome",
            Some(token.as_str()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["node_id"], SRC);
    }

    let (status, body) = get_json(state, "/v1/nodes/n-src/rehome", Some(&rotating)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "PASSWORD_CHANGE_REQUIRED");
}

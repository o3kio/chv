#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! Integration tests for the #522 PR 2 BFF route: `POST
//! /v1/volumes/delete` — the first producer of the PR 1 `DeleteVolume`
//! dispatch carrier (#534), and the platform's first data-destroying
//! operator surface.
//!
//! These tests boot the real `bff_router` and pin the adopted design's
//! PR-2 matrix (docs/design/issue-522-volume-delete-api.md §6):
//!
//! - **happy path** — the journaled row shapes: the TOMBSTONE
//!   (`volume_desired_state.desired_status = 'Deleting'`, generation
//!   bumped, `updated_by` the deleter — the `volumes` row is NOT
//!   deleted, DP1's claim-time class resolution / clone replay
//!   rationale) plus an `Accepted` `DeleteVolume` operation with the
//!   `delete-volume-{volume_id}` idempotency key (the arm PR 1
//!   landed), and the volume read surfaces rendering "Deleting";
//! - **DP5 attached guard** — an attached volume → 400 naming the
//!   mutate-detach path, no force flag, ZERO journaling; the
//!   refinement: an attachment to a VM whose own desired_status is
//!   'Deleting' does NOT count (volumes of deleted VMs are deletable);
//! - **DP6 kind gate** — only `volume_kind = 'data'` is deletable;
//!   NULL-kind (boot disks / VM-embedded) → 400 naming the VM
//!   lifecycle;
//! - **DP7 reference guards** — an in-flight operation → 409 (a
//!   terminal one does NOT block), an enabled backup schedule → 400
//!   naming the schedule (a disabled one does not block);
//! - **#1080 core-managed delete** — a standalone `data` volume on a
//!   core-managed node is accepted and journaled exactly like a legacy
//!   node (Core executes the destroy); the gate fails open on
//!   unreported/legacy nodes and the standalone create guard stays;
//! - **ownership** — `require_volume_owner` inside the transaction
//!   (non-owner → 403, ownerless → admin-only);
//! - **#406 idempotent retry** — a direct API request repeating the same
//!   payload (including the original expected_generation) replays the
//!   recorded outcome without re-bumping the generation or journaling a
//!   second operation;
//! - **task watch** — the DeleteVolume operation surfaces through
//!   `POST /v1/tasks/get`;
//! - **DP8 sibling verbs** — mutate/snapshot/restore-snapshot/
//!   delete-snapshot/clone refuse a 'Deleting' volume before reaching
//!   the mutation service.

use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use chv_common::SystemClock;
use chv_controlplane_store::{
    AlertRepository, AlertRuleRepository, ApplyRunRepository, BackupRepository,
    DesiredStateRepository, DriftReportRepository, EventRepository, ImageRepository,
    NetworkRepository, NfsMountInput, NfsMountRepository, NfsMountStatus, NodeRepository,
    NotificationOutboxRepository, ObservedStateRepository, OperationRepository, StorageExportInput,
    StorageExportRepository, TopologyRepository,
};
use chv_webui_bff::auth::Claims;
use chv_webui_bff::mutations::MutationService;
use chv_webui_bff::{AppState, BffError};
use serde_json::Value;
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

/// Seed one enrolled node with NO inventory row (never reported an
/// authority mode — the DP10 check fails open).
async fn seed_node(state: &AppState, node_id: &str) {
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'h', 'h')")
        .bind(node_id)
        .execute(&state.pool)
        .await
        .expect("seed node");
}

/// Seed one enrolled node plus an inventory row with an optional
/// authority mode.
async fn seed_node_inventory(state: &AppState, node_id: &str, authority_mode: Option<&str>) {
    seed_node(state, node_id).await;
    sqlx::query(
        "INSERT INTO node_inventory (node_id, architecture, cpu_count, memory_bytes, storage_classes, authority_mode) \
         VALUES (?, 'x86_64', 1, 1024, '[\"local\"]', ?)",
    )
    .bind(node_id)
    .bind(authority_mode)
    .execute(&state.pool)
    .await
    .expect("seed node inventory");
}

/// Seed a VM with an explicit desired_status (the DP5 refinement's
/// 'Deleting' leg needs one) and a requester.
async fn seed_vm(state: &AppState, vm_id: &str, requested_by: &str, desired_status: &str) {
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, ?)")
        .bind(vm_id)
        .bind(vm_id)
        .execute(&state.pool)
        .await
        .expect("insert vm");
    sqlx::query(
        "INSERT INTO vm_desired_state (vm_id, desired_generation, desired_status, requested_by, cpu_count, memory_bytes) \
         VALUES (?, 1, ?, ?, 0, 0)",
    )
    .bind(vm_id)
    .bind(desired_status)
    .bind(requested_by)
    .execute(&state.pool)
    .await
    .expect("insert vm_desired_state");
}

/// Seed the observed runtime status a DP5 'Deleting' VM is judged by
/// (`vm_observed_state.runtime_status`, the only runtime-status source).
async fn seed_vm_observed(state: &AppState, vm_id: &str, runtime_status: &str) {
    sqlx::query(
        "INSERT INTO vm_observed_state (vm_id, observed_generation, runtime_status) \
         VALUES (?, 1, ?)",
    )
    .bind(vm_id)
    .bind(runtime_status)
    .execute(&state.pool)
    .await
    .expect("insert vm_observed_state");
}

/// Seed a deletable standalone volume: `volume_kind = 'data'` (DP6's
/// gate), an owner, a capacity, and an `Active` desired state at
/// generation 1 — optionally attached to a VM (DP5's guard input).
async fn seed_data_volume(
    state: &AppState,
    volume_id: &str,
    owner_id: Option<&str>,
    attached_vm_id: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, owner_id, capacity_bytes, volume_kind, updated_at) \
         VALUES (?, 'n-1', ?, ?, 1073741824, 'data', strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(volume_id)
    .bind(volume_id)
    .bind(owner_id)
    .execute(&state.pool)
    .await
    .expect("insert volume");
    sqlx::query(
        "INSERT INTO volume_desired_state (volume_id, desired_generation, desired_status, requested_by, attached_vm_id) \
         VALUES (?, 1, 'Active', ?, ?)",
    )
    .bind(volume_id)
    .bind(owner_id)
    .bind(attached_vm_id)
    .execute(&state.pool)
    .await
    .expect("insert volume_desired_state");
}

/// Seed one `volume_lease` row. `released_unix_ms = None` is a live claim
/// (the destroy gate's input); `Some(_)` is history the live-row query
/// ignores. Expiry is supplied explicitly so tests can pin both the
/// unexpired-refusal and the expired-clearance branches without a clock.
async fn seed_volume_lease(
    state: &AppState,
    volume_id: &str,
    owner_node_id: &str,
    epoch: u64,
    lease_state: &str,
    expires_unix_ms: i64,
    released_unix_ms: Option<i64>,
) {
    sqlx::query(
        "INSERT INTO volume_lease \
         (volume_id, owner_node_id, epoch, state, operation_id, purpose, \
          acquired_unix_ms, renewed_unix_ms, expires_unix_ms, released_unix_ms) \
         VALUES (?, ?, ?, ?, 'op-lease', 'write', 0, 0, ?, ?)",
    )
    .bind(volume_id)
    .bind(owner_node_id)
    .bind(i64::try_from(epoch).expect("test epoch fits i64"))
    .bind(lease_state)
    .bind(expires_unix_ms)
    .bind(released_unix_ms)
    .execute(&state.pool)
    .await
    .expect("insert volume lease");
}

/// Seed an operation row for a volume with an explicit status (DP7's
/// in-flight guard input).
async fn seed_volume_operation(
    state: &AppState,
    operation_id: &str,
    volume_id: &str,
    operation_type: &str,
    status: &str,
) {
    sqlx::query(
        "INSERT INTO operations (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, requested_by) \
         VALUES (?, ?, 'volume', ?, ?, ?, 'u-operator')",
    )
    .bind(operation_id)
    .bind(format!("seed-{operation_id}"))
    .bind(volume_id)
    .bind(operation_type)
    .bind(status)
    .execute(&state.pool)
    .await
    .expect("insert operation");
}

/// The state a rejected delete must leave untouched: the `volumes` row
/// (never deleted — DP1), the `volume_desired_state` row (status and
/// generation — the tombstone is the only writer), and the
/// `operations` table (no DeleteVolume row). The three-table loop of
/// the create-route suite, delete-shaped: a rejection must journal
/// nothing anywhere a delete would write.
async fn assert_delete_journaled_nothing(state: &AppState, volume_id: &str) {
    let volumes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = ?")
        .bind(volume_id)
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(
        volumes, 1,
        "a rejected delete must not remove the volumes row"
    );
    let vds: (i64, Option<String>) = sqlx::query_as(
        "SELECT desired_generation, desired_status FROM volume_desired_state WHERE volume_id = ?",
    )
    .bind(volume_id)
    .fetch_one(&state.pool)
    .await
    .expect("volume desired state row");
    assert_eq!(
        vds.1.as_deref(),
        Some("Active"),
        "a rejected delete must not tombstone the desired state"
    );
    assert_eq!(vds.0, 1, "a rejected delete must not bump the generation");
    let delete_ops: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE operation_type = 'DeleteVolume' AND resource_id = ?",
    )
    .bind(volume_id)
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(
        delete_ops, 0,
        "a rejected delete must not journal a DeleteVolume operation"
    );
}

async fn post(state: &AppState, token: &str, path: &str, body: &str) -> (StatusCode, Value) {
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

/// POST /v1/volumes/delete as the operator `sub`, sending the generation the
/// detail read reports (contract §4 rule 10). A missing volume falls back to
/// generation 1 so the 404 path is still exercised.
async fn delete_as(state: &AppState, sub: &str, volume_id: &str) -> (StatusCode, Value) {
    let token = token_for(state, sub, "operator");
    let expected_generation = {
        let (status, body) = post(
            state,
            &token,
            "/v1/volumes/get",
            &format!(r#"{{"volume_id":"{volume_id}"}}"#),
        )
        .await;
        if status == StatusCode::OK {
            body.pointer("/summary/desired_generation")
                .and_then(Value::as_u64)
                .filter(|generation| *generation > 0)
                .unwrap_or(1)
        } else {
            1
        }
    };
    post(
        state,
        &token,
        "/v1/volumes/delete",
        &format!(r#"{{"volume_id":"{volume_id}","expected_generation":{expected_generation}}}"#),
    )
    .await
}

/// List volumes as `sub` and return the response body.
async fn list_volumes_as(state: &AppState, sub: &str) -> Value {
    let token = token_for(state, sub, "operator");
    let (status, body) = post(state, &token, "/v1/volumes", r#"{"page":1,"page_size":50}"#).await;
    assert_eq!(status, StatusCode::OK, "volume list body: {body}");
    body
}

/// The `volume_id`s in a list response, in the order served.
fn listed_volume_ids(body: &Value) -> Vec<String> {
    body.get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            item.get("volume_id")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect()
}

/// GET a volume as `sub`.
async fn get_volume_as(state: &AppState, sub: &str, volume_id: &str) -> (StatusCode, Value) {
    let token = token_for(state, sub, "operator");
    post(
        state,
        &token,
        "/v1/volumes/get",
        &format!(r#"{{"volume_id":"{volume_id}"}}"#),
    )
    .await
}

// ─────────────────────────────────────────────────────────────────────
// Happy path — the design's row shapes
// ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn delete_on_a_removed_node_journals_a_succeeded_control_plane_operation() {
    let state = build_state().await;
    seed_node_inventory(&state, "n-1", Some("legacy")).await;
    let token = token_for(&state, "u-operator", "operator");
    let (status, body) = post(
        &state,
        &token,
        "/v1/volumes/create",
        r#"{"name":"gone-vol","node_id":"n-1","capacity_bytes":1073741824}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "volume create body: {body}");
    let volume_id = body["volume_id"].as_str().expect("volume_id").to_string();
    sqlx::query("UPDATE operations SET status = 'Succeeded' WHERE resource_id = ?")
        .bind(&volume_id)
        .execute(&state.pool)
        .await
        .expect("resolve create");
    sqlx::query("UPDATE nodes SET removed_at = '2026-01-01T00:00:00Z' WHERE node_id = 'n-1'")
        .execute(&state.pool)
        .await
        .expect("tombstone node");

    let (status, body) = delete_as(&state, "u-operator", &volume_id).await;
    assert_eq!(status, StatusCode::OK, "volume delete body: {body}");

    // No agent can reclaim the volume, so the operation must be born
    // terminal rather than left Accepted for a claim query that excludes
    // the tombstoned node.
    let operation: (String, Option<String>) = sqlx::query_as(
        "SELECT status, completed_at FROM operations \
         WHERE operation_type = 'DeleteVolume' AND resource_id = ?",
    )
    .bind(&volume_id)
    .fetch_one(&state.pool)
    .await
    .expect("DeleteVolume operation");
    assert_eq!(operation.0, "Succeeded");
    assert!(operation.1.is_some(), "a terminal op carries completed_at");
    let desired: (i64, Option<String>) = sqlx::query_as(
        "SELECT desired_generation, desired_status FROM volume_desired_state WHERE volume_id = ?",
    )
    .bind(&volume_id)
    .fetch_one(&state.pool)
    .await
    .expect("volume desired state");
    assert!(
        desired.0 > 1,
        "the tombstone must reserve above the create's generation 1, got {}",
        desired.0
    );
    assert_eq!(desired.1.as_deref(), Some("Deleting"));
}

#[tokio::test]
async fn happy_path_journals_the_design_row_shapes() {
    let state = build_state().await;
    seed_node_inventory(&state, "n-1", Some("legacy")).await;

    // Create through the real route so the delete operates on the
    // exact rows create journals (kind 'data', Pending, generation 1),
    // then resolve the create so DP7's in-flight guard does not (and
    // must not) hold the delete — a volume whose create is terminal is
    // deletable, the DP8 no-state-gating stance.
    let token = token_for(&state, "u-operator", "operator");
    let (status, body) = post(
        &state,
        &token,
        "/v1/volumes/create",
        r#"{"name":"data-vol","node_id":"n-1","capacity_bytes":1073741824}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "volume create body: {body}");
    let volume_id = body["volume_id"].as_str().expect("volume_id").to_string();
    sqlx::query("UPDATE operations SET status = 'Succeeded' WHERE resource_id = ?")
        .bind(&volume_id)
        .execute(&state.pool)
        .await
        .expect("resolve create");

    let (status, body) = delete_as(&state, "u-operator", &volume_id).await;
    assert_eq!(status, StatusCode::OK, "volume delete body: {body}");

    // The response shape mirrors the create route / delete_vm (DP1).
    assert_eq!(body["accepted"], true, "body: {body}");
    let task_id = body["task_id"].as_str().expect("task_id").to_string();
    assert!(!task_id.is_empty(), "body: {body}");
    assert_eq!(body["volume_id"].as_str(), Some(volume_id.as_str()));
    assert!(
        body["summary"]
            .as_str()
            .is_some_and(|s| s.contains("data-vol")),
        "the summary names the volume: {body}"
    );
    assert_eq!(
        body["next_refresh_path"],
        format!("/api/v1/tasks/{task_id}"),
        "body: {body}"
    );

    // The tombstone (DP1): desired_status 'Deleting', generation
    // reserved above the create's 1 (the durable sequence, #972),
    // updated_by the deleter. The volumes row is NOT deleted —
    // claim-time class resolution and clone replay depend on living
    // rows.
    let vds: (i64, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT desired_generation, desired_status, updated_by FROM volume_desired_state WHERE volume_id = ?",
    )
    .bind(&volume_id)
    .fetch_one(&state.pool)
    .await
    .expect("volume desired state row");
    assert!(
        vds.0 > 1,
        "the tombstone reserves above the create's generation 1, got {}",
        vds.0
    );
    assert_eq!(
        vds.1.as_deref(),
        Some("Deleting"),
        "the tombstone's desired_status"
    );
    assert_eq!(
        vds.2.as_deref(),
        Some("u-operator"),
        "updated_by is the deleter"
    );

    let volumes: (Option<String>, Option<String>, Option<i64>) = sqlx::query_as(
        "SELECT volume_kind, owner_id, capacity_bytes FROM volumes WHERE volume_id = ?",
    )
    .bind(&volume_id)
    .fetch_one(&state.pool)
    .await
    .expect("the volumes row persists (DP1)");
    assert_eq!(volumes.0.as_deref(), Some("data"));
    assert_eq!(volumes.1.as_deref(), Some("u-operator"));
    assert_eq!(volumes.2, Some(1073741824));

    // The Accepted DeleteVolume operation — the arm PR 1 landed — with
    // the design's idempotency key, the resource_kind the BFF's volume
    // display surfaces read, the owner stamped, and the bumped
    // generation.
    let op: (String, String, String, String, String, Option<i64>) = sqlx::query_as(
        "SELECT idempotency_key, resource_kind, operation_type, status, requested_by, desired_generation FROM operations WHERE operation_id = ?",
    )
    .bind(&task_id)
    .fetch_one(&state.pool)
    .await
    .expect("operation row");
    assert_eq!(op.0, format!("delete-volume-{volume_id}"));
    assert_eq!(op.1, "volume");
    assert_eq!(op.2, "DeleteVolume");
    assert_eq!(op.3, "Accepted");
    assert_eq!(op.4, "u-operator");
    assert_eq!(
        op.5,
        Some(vds.0),
        "the operation and tombstone carry the same reserved generation"
    );

    // The read surfaces render the tombstone with zero extra work (the
    // COALESCE already prefers vds.desired_status).
    let (status, body) = post(
        &state,
        &token,
        "/v1/volumes/get",
        &format!(r#"{{"volume_id":"{volume_id}"}}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(
        body.pointer("/summary/status").and_then(|v| v.as_str()),
        Some("Deleting"),
        "the detail surface must render the tombstone: {body}"
    );
}

/// #887: once the DeleteVolume operation reaches terminal Succeeded the
/// retained `volumes` row is an internal idempotency/audit tombstone. The
/// operator projections must treat it as gone — list omits it and get is
/// 404 — while the physical row and the recorded operation stay available
/// for idempotent replay.
#[tokio::test]
async fn succeeded_delete_disappears_from_volume_list_and_get() {
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_data_volume(&state, "vol-gone", Some("u-operator"), None).await;
    seed_data_volume(&state, "vol-live", Some("u-operator"), None).await;

    let (status, body) = delete_as(&state, "u-operator", "vol-gone").await;
    assert_eq!(status, StatusCode::OK, "volume delete body: {body}");
    let task_id = body["task_id"].as_str().expect("task_id").to_string();

    // In flight (Accepted): the tombstone is still an operator-visible
    // volume, rendered as Deleting — the pre-#887 behavior for a delete
    // that has not completed.
    let list = list_volumes_as(&state, "u-operator").await;
    assert_eq!(
        listed_volume_ids(&list),
        vec!["vol-gone".to_string(), "vol-live".to_string()],
        "an in-flight delete stays listed: {list}"
    );
    let (status, body) = get_volume_as(&state, "u-operator", "vol-gone").await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(
        body.pointer("/summary/status").and_then(Value::as_str),
        Some("Deleting"),
        "an in-flight delete still renders as Deleting: {body}"
    );

    // The dispatch succeeded: the row is now a succeeded-delete tombstone.
    sqlx::query(
        "UPDATE operations SET status = 'Succeeded', \
         completed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE operation_id = ?",
    )
    .bind(&task_id)
    .execute(&state.pool)
    .await
    .expect("complete the DeleteVolume operation");
    // The completion is written by the control-plane orchestrator, not a BFF
    // mutation, so in production it does not invalidate the BFF list cache:
    // a list read may keep serving the stale `Deleting` row for up to the
    // 5-second TTL. This test explicitly invalidates to model the read after
    // that window (get/detail routes are not cached).
    state.cache.invalidate("volumes:").await;

    let list = list_volumes_as(&state, "u-operator").await;
    assert_eq!(
        listed_volume_ids(&list),
        vec!["vol-live".to_string()],
        "a succeeded-delete tombstone must be absent from the list: {list}"
    );
    assert_eq!(
        list.pointer("/page/total_items").and_then(Value::as_u64),
        Some(1),
        "the pagination count must use the same live projection: {list}"
    );

    let (status, body) = get_volume_as(&state, "u-operator", "vol-gone").await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a succeeded-delete tombstone must 404 on get: {body}"
    );

    // The physical row and its recorded operation are retained (DP1): a
    // direct API request repeating the original expected_generation still
    // replays the recorded outcome rather than 404ing.
    let (status, replay) = post(
        &state,
        &token_for(&state, "u-operator", "operator"),
        "/v1/volumes/delete",
        r#"{"volume_id":"vol-gone","expected_generation":1}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "replay body: {replay}");
    assert_eq!(replay["accepted"], true, "replay body: {replay}");
    assert_eq!(
        replay["task_id"].as_str(),
        Some(task_id.as_str()),
        "the replay must return the recorded operation: {replay}"
    );
    assert_eq!(
        replay["recorded_status"].as_str(),
        Some("Succeeded"),
        "the replay must return the recorded terminal outcome: {replay}"
    );
    let physical_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-gone'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(physical_rows, 1, "the tombstone row is retained (DP1)");
}

/// #887: the filter is keyed on a *succeeded* DeleteVolume, not on the
/// 'Deleting' desired state itself. A terminally failed delete must remain
/// visible for inspection/remediation. Only a direct API request repeating
/// the original expected_generation replays the recorded terminal failure; a
/// CLI rerun re-reads the bumped generation and gets 409 (or 404 after
/// success), so neither dispatches again (explicit retry is #522).
#[tokio::test]
async fn failed_delete_stays_visible_in_list_and_get() {
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_data_volume(&state, "vol-failed-delete", Some("u-operator"), None).await;

    let (status, body) = delete_as(&state, "u-operator", "vol-failed-delete").await;
    assert_eq!(status, StatusCode::OK, "volume delete body: {body}");
    let task_id = body["task_id"].as_str().expect("task_id").to_string();
    sqlx::query("UPDATE operations SET status = 'Failed' WHERE operation_id = ?")
        .bind(&task_id)
        .execute(&state.pool)
        .await
        .expect("fail the DeleteVolume operation");
    state.cache.invalidate("volumes:").await;

    let list = list_volumes_as(&state, "u-operator").await;
    assert_eq!(
        listed_volume_ids(&list),
        vec!["vol-failed-delete".to_string()],
        "a failed delete must remain visible for inspection/remediation: {list}"
    );
    let (status, body) = get_volume_as(&state, "u-operator", "vol-failed-delete").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a failed delete must remain get-able: {body}"
    );

    // A direct API request repeating the original expected_generation is a
    // replay, not an explicit retry: it returns the recorded terminal
    // `Failed` outcome and never dispatches again.
    let (status, replay) =
        delete_with_generation(&state, "u-operator", "vol-failed-delete", 1).await;
    assert_eq!(status, StatusCode::OK, "replay body: {replay}");
    assert_eq!(
        replay["task_id"].as_str(),
        Some(task_id.as_str()),
        "the replay must return the recorded operation: {replay}"
    );
    assert_eq!(
        replay["recorded_status"].as_str(),
        Some("Failed"),
        "the replay must return the recorded terminal failure: {replay}"
    );
    let delete_ops: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE operation_type = 'DeleteVolume' AND resource_id = 'vol-failed-delete'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(
        delete_ops, 1,
        "a repeated terminal delete must not journal a second operation"
    );
}

/// #887: the VM surface's volume projections use `live_volumes`. DP5 permits
/// deleting a volume attached to a VM that is marked for deletion once that VM
/// is observed non-executing, and the VM delete never clears the volume's
/// `attached_vm_id` until its own completion. Until then the still-visible VM
/// must not keep reporting the succeeded-delete tombstone as attached.
#[tokio::test]
async fn succeeded_volume_tombstone_is_not_reported_as_attached_to_a_visible_vm() {
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_vm(&state, "vm-dying", "u-operator", "Deleting").await;
    seed_vm_observed(&state, "vm-dying", "Failed").await;
    seed_data_volume(&state, "vol-attached", Some("u-operator"), Some("vm-dying")).await;

    let (status, body) = delete_as(&state, "u-operator", "vol-attached").await;
    assert_eq!(status, StatusCode::OK, "volume delete body: {body}");
    let task_id = body["task_id"].as_str().expect("task_id").to_string();
    sqlx::query("UPDATE operations SET status = 'Succeeded' WHERE operation_id = ?")
        .bind(&task_id)
        .execute(&state.pool)
        .await
        .expect("complete the DeleteVolume operation");

    let token = token_for(&state, "u-operator", "operator");
    let (status, detail) = post(&state, &token, "/v1/vms/get", r#"{"vm_id":"vm-dying"}"#).await;
    assert_eq!(status, StatusCode::OK, "vm detail body: {detail}");
    let attached = detail
        .pointer("/summary/attached_volumes")
        .and_then(Value::as_array)
        .expect("summary.attached_volumes");
    assert!(
        attached.iter().all(|volume| {
            volume.get("volume_id").and_then(Value::as_str) != Some("vol-attached")
        }),
        "a succeeded-delete tombstone must not remain attached in VM detail: {detail}"
    );

    let (status, list) = post(&state, &token, "/v1/vms", r#"{"page":1,"page_size":50}"#).await;
    assert_eq!(status, StatusCode::OK, "vm list body: {list}");
    let vm = list["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item.get("vm_id").and_then(Value::as_str) == Some("vm-dying"))
        .expect("the not-yet-completed VM delete stays visible");
    assert_eq!(
        vm.get("volume_count").and_then(Value::as_u64),
        Some(0),
        "the VM list must not count a succeeded-delete tombstone: {list}"
    );

    // The physical attachment row is retained until the VM delete completes
    // (the tombstone only hides it from operator projections).
    let attached_vm_id: Option<String> = sqlx::query_scalar(
        "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-attached'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(
        attached_vm_id.as_deref(),
        Some("vm-dying"),
        "the physical attachment must remain for the VM-delete completion"
    );
}

/// #887 cross-tenant tombstone visibility: the tombstone predicate is global,
/// not owner-scoped, and it must not hide another tenant's live volume. This
/// is deliberately NOT a read-isolation test: the existing BFF volume
/// list/get policy does not filter by owner, as the final assertions show.
#[tokio::test]
async fn cross_tenant_tombstone_visibility_is_global_and_leaves_live_volumes_readable() {
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_data_volume(&state, "vol-alice", Some("u-alice"), None).await;
    seed_data_volume(&state, "vol-bob", Some("u-bob"), None).await;

    let (status, body) = delete_as(&state, "u-alice", "vol-alice").await;
    assert_eq!(status, StatusCode::OK, "volume delete body: {body}");
    let task_id = body["task_id"].as_str().expect("task_id").to_string();
    sqlx::query("UPDATE operations SET status = 'Succeeded' WHERE operation_id = ?")
        .bind(&task_id)
        .execute(&state.pool)
        .await
        .expect("complete the DeleteVolume operation");
    state.cache.invalidate("volumes:").await;

    // Bob's projection does not expose Alice's tombstone.
    let list = list_volumes_as(&state, "u-bob").await;
    assert_eq!(
        listed_volume_ids(&list),
        vec!["vol-bob".to_string()],
        "another tenant's succeeded tombstone must not appear: {list}"
    );
    let (status, body) = get_volume_as(&state, "u-bob", "vol-alice").await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "another tenant must not read the tombstone: {body}"
    );

    // Alice's projection loses only her deleted volume. The existing
    // non-owner-filtered policy still shows Bob's live volume, and the
    // tombstone predicate must not hide it.
    let list = list_volumes_as(&state, "u-alice").await;
    assert_eq!(
        listed_volume_ids(&list),
        vec!["vol-bob".to_string()],
        "the tombstone must not hide another tenant's live volume: {list}"
    );
    let (status, body) = get_volume_as(&state, "u-alice", "vol-bob").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "another tenant's live volume must stay readable: {body}"
    );
}

#[tokio::test]
async fn a_terminally_failed_create_is_deletable() {
    // DP8: no state-machine gating beyond the guards — a volume whose
    // create dispatch failed terminally is exactly the volume
    // operators most need to delete (the artifact may or may not
    // exist; the destroy's absent-artifact-is-success contract makes
    // either case safe).
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_data_volume(&state, "vol-failed", Some("u-operator"), None).await;
    seed_volume_operation(&state, "op-create", "vol-failed", "CreateVolume", "Failed").await;

    let (status, body) = delete_as(&state, "u-operator", "vol-failed").await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let status: Option<String> = sqlx::query_scalar(
        "SELECT desired_status FROM volume_desired_state WHERE volume_id = 'vol-failed'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(status.as_deref(), Some("Deleting"));
}

// ─────────────────────────────────────────────────────────────────────
// Auth, ids, ownership
// ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn requires_authentication_and_operator_role() {
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_data_volume(&state, "vol-auth", Some("u-admin"), None).await;
    let body = r#"{"volume_id":"vol-auth","expected_generation":1}"#;

    // No bearer token → 401.
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
    let req = Request::builder()
        .method("POST")
        .uri("/v1/volumes/delete")
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // Viewer role → 403 (operator-or-admin, like the sibling volume routes).
    let viewer = token_for(&state, "u-viewer", "viewer");
    let (status, body_out) = post(&state, &viewer, "/v1/volumes/delete", body).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a viewer must not delete volumes: {body_out}"
    );

    // Admin is allowed (operator-OR-admin).
    let admin = token_for(&state, "u-admin", "admin");
    let (status, body_out) = post(&state, &admin, "/v1/volumes/delete", body).await;
    assert_eq!(status, StatusCode::OK, "admin delete body: {body_out}");

    // The 401/403 attempts journaled nothing (only the admin delete
    // tombstoned).
    let ops: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE operation_type = 'DeleteVolume'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(ops, 1, "only the admin delete journaled an operation");
}

#[tokio::test]
async fn rejects_missing_and_unknown_volume_ids() {
    let state = build_state().await;
    seed_node(&state, "n-1").await;

    // A body with no volume_id at all → 400 naming the field.
    let token = token_for(&state, "u-operator", "operator");
    let (status, body) = post(&state, &token, "/v1/volumes/delete", "{}").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    let body = body.to_string();
    assert!(
        body.contains("volume_id"),
        "the rejection must name the field: {body}"
    );

    // An unknown volume_id → 404 (the delete_vm shape).
    let (status, body) = delete_as(&state, "u-operator", "vol-nope").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "body: {body}");

    // Zero journaling across the three tables a delete writes.
    for (table, label) in [
        ("volumes", "volumes"),
        ("volume_desired_state", "volume desired state"),
        ("operations", "operations"),
    ] {
        let count: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
                .fetch_one(&state.pool)
                .await
                .unwrap();
        assert_eq!(count, 0, "a rejected delete must not journal {label}");
    }
}

#[tokio::test]
async fn delete_requires_the_observed_generation_and_refuses_a_stale_one() {
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_data_volume(&state, "vol-gen", Some("u-operator"), None).await;
    let token = token_for(&state, "u-operator", "operator");

    // Missing expected_generation is a caller error, never an implicit
    // "delete whatever is current".
    let (status, body) = post(
        &state,
        &token,
        "/v1/volumes/delete",
        r#"{"volume_id":"vol-gen"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert!(
        body.to_string().contains("expected_generation"),
        "the rejection must name the field: {body}"
    );

    // A stale observation is the contract §4 rule 10 typed 409, and it
    // journals nothing.
    let (status, body) = post(
        &state,
        &token,
        "/v1/volumes/delete",
        r#"{"volume_id":"vol-gen","expected_generation":99}"#,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "body: {body}");
    assert_eq!(
        body.get("code").and_then(Value::as_str),
        Some("NFS_DESTROY_GENERATION_MISMATCH"),
        "the refusal must be the typed mismatch: {body}"
    );
    assert_delete_journaled_nothing(&state, "vol-gen").await;

    // The generation the detail read reports is accepted exactly once.
    let (status, body) = post(
        &state,
        &token,
        "/v1/volumes/delete",
        r#"{"volume_id":"vol-gen","expected_generation":1}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
}

#[tokio::test]
async fn ownership_is_enforced_inside_the_transaction() {
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_data_volume(&state, "vol-alice", Some("u-alice"), None).await;
    // Pre-#386 legacy shape: no owner stamped.
    seed_data_volume(&state, "vol-legacy", None, None).await;

    // A non-owner operator → 403.
    let (status, body) = delete_as(&state, "u-bob", "vol-alice").await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a non-owner must not delete: {body}"
    );
    assert_delete_journaled_nothing(&state, "vol-alice").await;

    // An ownerless volume is admin-only by design.
    let (status, body) = delete_as(&state, "u-operator", "vol-legacy").await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "an ownerless volume must be admin-only: {body}"
    );
    assert_delete_journaled_nothing(&state, "vol-legacy").await;

    // The owner deletes their own.
    let (status, body) = delete_as(&state, "u-alice", "vol-alice").await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
}

// ─────────────────────────────────────────────────────────────────────
// DP5 — the attached guard, and its deleting-VM refinement
// ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn rejects_attached_volume_naming_the_detach_path() {
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_vm(&state, "vm-live", "u-bob", "Running").await;
    seed_data_volume(&state, "vol-attached", Some("u-operator"), Some("vm-live")).await;

    let (status, body) = delete_as(&state, "u-operator", "vol-attached").await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "an attached volume must reject at accept: {body}"
    );
    let body = body.to_string();
    assert!(
        body.contains("vm-live"),
        "the rejection must name the attaching VM: {body}"
    );
    assert!(
        body.contains("detach"),
        "the rejection must name the detach-first path: {body}"
    );
    assert!(
        body.contains("/v1/volumes/mutate"),
        "the rejection must name the mutate-detach route: {body}"
    );
    assert!(
        body.contains("no force"),
        "the rejection must state there is no force path (DP5): {body}"
    );
    assert_delete_journaled_nothing(&state, "vol-attached").await;
}

#[tokio::test]
async fn allows_delete_of_a_volume_attached_to_a_deleting_vm() {
    // DP5's refinement, pinned: VM delete tombstones the VM rows and
    // never clears volume VDS attached_vm_id, so an attachment to a
    // 'Deleting' VM can count as not-attached — without this, a volume
    // whose VM was deleted could never be deleted. The refinement is
    // now gated on the OBSERVED runtime state: the delete intent alone
    // is journaled while the guest may still run, so only an observed
    // non-executing state (Stopped here) frees the disk. The refusing
    // companion test below pins Running/Paused/Created/Unknown/absent.
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_vm(&state, "vm-dying", "u-bob", "Deleting").await;
    seed_vm_observed(&state, "vm-dying", "Stopped").await;
    seed_data_volume(&state, "vol-orphaned", Some("u-operator"), Some("vm-dying")).await;

    let (status, body) = delete_as(&state, "u-operator", "vol-orphaned").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a volume attached to a deleting STOPPED VM IS deletable: {body}"
    );
    let vds: (i64, Option<String>) = sqlx::query_as(
        "SELECT desired_generation, desired_status FROM volume_desired_state WHERE volume_id = 'vol-orphaned'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(vds.1.as_deref(), Some("Deleting"));
    assert!(
        vds.0 > 1,
        "the tombstone must reserve above the seeded generation 1, got {}",
        vds.0
    );
}

#[tokio::test]
async fn rejects_delete_of_a_deleting_vms_volume_until_it_is_observed_non_executing() {
    // The intent is 'Deleting' but the observed guest may still be
    // executing. Every state except Stopped/Failed/Deleted (and an
    // absent observation) must keep the volume attached — fail closed.
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    for (index, observed) in [
        Some("Running"),
        Some("Paused"),
        Some("Created"),
        Some("Unknown"),
        None,
    ]
    .into_iter()
    .enumerate()
    {
        let vm_id = format!("vm-dying-{index}");
        let volume_id = format!("vol-dying-{index}");
        seed_vm(&state, &vm_id, "u-bob", "Deleting").await;
        if let Some(runtime_status) = observed {
            seed_vm_observed(&state, &vm_id, runtime_status).await;
        }
        seed_data_volume(&state, &volume_id, Some("u-operator"), Some(&vm_id)).await;

        let (status, body) = delete_as(&state, "u-operator", &volume_id).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "desired Deleting + observed {observed:?} must stay attached: {body}"
        );
        assert!(
            body.to_string().contains(&vm_id),
            "the refusal must name the attaching VM: {body}"
        );
        assert_delete_journaled_nothing(&state, &volume_id).await;
    }
}

// ─────────────────────────────────────────────────────────────────────
// DP6 — the kind gate
// ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn rejects_null_kind_volumes_naming_the_vm_lifecycle() {
    // NULL volume_kind = every VM-embedded/boot disk (and every
    // pre-#513 volume). The gate is also the locator gate: the carrier
    // locator would MISS an embedded disk's vm-dir-nested path, so
    // accepting it would tombstone the row and reclaim nothing.
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, owner_id, capacity_bytes, updated_at) \
         VALUES ('vol-boot', 'n-1', 'vol-boot', 'u-operator', 1073741824, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .execute(&state.pool)
    .await
    .expect("insert embedded volume");
    sqlx::query(
        "INSERT INTO volume_desired_state (volume_id, desired_generation, desired_status, requested_by) \
         VALUES ('vol-boot', 1, 'Active', 'u-operator')",
    )
    .execute(&state.pool)
    .await
    .expect("insert volume_desired_state");

    let (status, body) = delete_as(&state, "u-operator", "vol-boot").await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a NULL-kind volume must reject at accept: {body}"
    );
    let body = body.to_string();
    assert!(
        body.contains("data"),
        "the rejection must name the deletable kind: {body}"
    );
    assert!(
        body.contains("VM"),
        "the rejection must name the VM lifecycle: {body}"
    );
    assert_delete_journaled_nothing(&state, "vol-boot").await;
}

// ─────────────────────────────────────────────────────────────────────
// DP7 — the reference guards
// ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn rejects_in_flight_operations_with_409() {
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_data_volume(&state, "vol-busy", Some("u-operator"), None).await;

    for (op_id, status) in [
        ("op-acc", "Accepted"),
        ("op-run", "Running"),
        // Review S2: a create sitting in dispatch backoff (RetryPending)
        // must block the delete too — its retry would re-provision the
        // store behind the tombstone.
        ("op-retry", "RetryPending"),
    ] {
        seed_volume_operation(&state, op_id, "vol-busy", "SnapshotVolume", status).await;
        let (status, body) = delete_as(&state, "u-operator", "vol-busy").await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "an in-flight operation must 409 (a transient condition, not a validation error): {body}"
        );
        let body = body.to_string();
        assert!(
            body.contains(op_id),
            "the rejection must name the in-flight operation: {body}"
        );
        // Resolve this one so the next iteration's 409 names its own
        // operation (the guard's LIMIT 1 picks either in-flight row).
        sqlx::query("UPDATE operations SET status = 'Succeeded' WHERE operation_id = ?")
            .bind(op_id)
            .execute(&state.pool)
            .await
            .expect("resolve seeded op");
    }
    assert_delete_journaled_nothing(&state, "vol-busy").await;

    // A terminal operation does NOT block — and neither does the
    // volume's own recorded DeleteVolume (the #406 replay, pinned
    // separately below).
    sqlx::query("UPDATE operations SET status = 'Succeeded' WHERE resource_id = 'vol-busy'")
        .execute(&state.pool)
        .await
        .expect("resolve in-flight");
    let (status, body) = delete_as(&state, "u-operator", "vol-busy").await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
}

#[tokio::test]
async fn rejects_enabled_backup_schedules_naming_the_schedule() {
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_vm(&state, "vm-1", "u-operator", "Running").await;
    seed_data_volume(&state, "vol-backed", Some("u-operator"), None).await;
    sqlx::query(
        "INSERT INTO backup_schedules (schedule_id, vm_id, volume_id, name, cron_expression, enabled) \
         VALUES ('sched-1', 'vm-1', 'vol-backed', 'nightly', '0 2 * * *', 1)",
    )
    .execute(&state.pool)
    .await
    .expect("seed backup schedule");

    let (status, body) = delete_as(&state, "u-operator", "vol-backed").await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "an enabled backup schedule must reject the delete: {body}"
    );
    let body = body.to_string();
    assert!(
        body.contains("sched-1"),
        "the rejection must name the schedule: {body}"
    );
    assert!(
        body.contains("/v1/backups/schedules/"),
        "the rejection must name the disable path: {body}"
    );
    assert_delete_journaled_nothing(&state, "vol-backed").await;

    // A disabled schedule does not block (the worker will not claim
    // it) — the guard's clause is "enabled".
    sqlx::query("UPDATE backup_schedules SET enabled = 0 WHERE schedule_id = 'sched-1'")
        .execute(&state.pool)
        .await
        .expect("disable schedule");
    let (status, body) = delete_as(&state, "u-operator", "vol-backed").await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
}

// ─────────────────────────────────────────────────────────────────────
// #1080 — core-managed standalone data-volume delete is Core-executed
// ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn accepts_core_managed_node_and_journals_delete_volume() {
    let state = build_state().await;
    seed_node_inventory(&state, "n-core", Some("core-managed")).await;
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, owner_id, capacity_bytes, volume_kind, updated_at) \
         VALUES ('vol-core', 'n-core', 'vol-core', 'u-operator', 1073741824, 'data', strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .execute(&state.pool)
    .await
    .expect("insert volume");
    sqlx::query(
        "INSERT INTO volume_desired_state (volume_id, desired_generation, desired_status, requested_by) \
         VALUES ('vol-core', 1, 'Active', 'u-operator')",
    )
    .execute(&state.pool)
    .await
    .expect("insert volume_desired_state");

    let (status, body) = delete_as(&state, "u-operator", "vol-core").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "#1080: a standalone data-volume delete on a core-managed node must be accepted: {body}"
    );
    assert_eq!(
        body.get("accepted").and_then(Value::as_bool),
        Some(true),
        "the delete must return the accepted response: {body}"
    );
    let vds: (i64, Option<String>) = sqlx::query_as(
        "SELECT desired_generation, desired_status FROM volume_desired_state WHERE volume_id = 'vol-core'",
    )
    .fetch_one(&state.pool)
    .await
    .expect("volume desired state row");
    assert_eq!(vds.1.as_deref(), Some("Deleting"));
    assert!(vds.0 > 1, "the tombstone must advance the generation");
    let operation_type: String = sqlx::query_scalar(
        "SELECT operation_type FROM operations WHERE resource_kind = 'volume' AND resource_id = 'vol-core'",
    )
    .fetch_one(&state.pool)
    .await
    .expect("DeleteVolume operation");
    assert_eq!(operation_type, "DeleteVolume");
}

#[tokio::test]
async fn core_managed_check_fails_open_on_unreported_and_legacy_modes() {
    // get_authority_mode's None (no inventory row) and 'legacy' both keep
    // accepting: the delete route has no core-managed rejection at all.
    let state = build_state().await;
    seed_node(&state, "n-noreport").await;
    seed_node_inventory(&state, "n-legacy", Some("legacy")).await;
    for (vol, node) in [("vol-noreport", "n-noreport"), ("vol-legacy", "n-legacy")] {
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, owner_id, capacity_bytes, volume_kind, updated_at) \
             VALUES (?, ?, ?, 'u-operator', 1073741824, 'data', strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(vol)
        .bind(node)
        .bind(vol)
        .execute(&state.pool)
        .await
        .expect("insert volume");
        sqlx::query(
            "INSERT INTO volume_desired_state (volume_id, desired_generation, desired_status, requested_by) \
             VALUES (?, 1, 'Active', 'u-operator')",
        )
        .bind(vol)
        .execute(&state.pool)
        .await
        .expect("insert volume_desired_state");

        let (status, body) = delete_as(&state, "u-operator", vol).await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
    }
}

// ─────────────────────────────────────────────────────────────────────
// #406 — idempotent retry
// ─────────────────────────────────────────────────────────────────────

async fn delete_with_generation(
    state: &AppState,
    sub: &str,
    volume_id: &str,
    expected_generation: u64,
) -> (StatusCode, Value) {
    let token = token_for(state, sub, "operator");
    post(
        state,
        &token,
        "/v1/volumes/delete",
        &format!(r#"{{"volume_id":"{volume_id}","expected_generation":{expected_generation}}}"#),
    )
    .await
}

#[tokio::test]
async fn idempotent_retry_replays_the_recorded_outcome() {
    // The tombstone keeps the rows, so a retried delete re-enters the
    // handler with the same `delete-volume-{volume_id}` key. The #406
    // contract: a retry that repeats the SAME payload replays the
    // recorded outcome — the original task_id — without re-bumping the
    // generation or journaling a second operation. The replay check runs
    // BEFORE the guards, so the delete's own now-in-flight operation
    // cannot 409 the retry. Both calls pin generation 1 explicitly: the
    // tombstone advances the stored generation above 1, so re-reading it
    // (as `delete_as` does) would send a DIFFERENT payload and must
    // conflict (see `idempotent_retry_with_a_changed_generation_conflicts`).
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_data_volume(&state, "vol-retry", Some("u-operator"), None).await;

    let (status, first) = delete_with_generation(&state, "u-operator", "vol-retry", 1).await;
    assert_eq!(status, StatusCode::OK, "body: {first}");
    let first_task = first["task_id"].as_str().unwrap().to_string();
    let generation_after_first: i64 = sqlx::query_scalar(
        "SELECT desired_generation FROM volume_desired_state WHERE volume_id = 'vol-retry'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();

    let (status, second) = delete_with_generation(&state, "u-operator", "vol-retry", 1).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a same-payload retried delete must replay, not 409/500: {second}"
    );
    assert_eq!(
        second["task_id"].as_str(),
        Some(first_task.as_str()),
        "the retry replays the recorded task_id: {second}"
    );
    assert_eq!(
        second["recorded_status"].as_str(),
        Some("Accepted"),
        "the replay surfaces the recorded status: {second}"
    );

    // Exactly one DeleteVolume operation, and the generation bumped
    // exactly once.
    let ops: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE operation_type = 'DeleteVolume' AND resource_id = 'vol-retry'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(ops, 1, "the retry must not journal a second operation");
    let generation: i64 = sqlx::query_scalar(
        "SELECT desired_generation FROM volume_desired_state WHERE volume_id = 'vol-retry'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(
        generation, generation_after_first,
        "the retry must not re-bump the generation"
    );
}

#[tokio::test]
async fn idempotent_retry_with_a_changed_generation_conflicts() {
    // Contract §6.1: a replay is only valid for the recorded payload. The
    // generation is part of the delete payload, so a retry that presents a
    // different precondition (here: a different expected generation) is a
    // conflicting request, not a replay. It must 409 without a second
    // operation, a second tombstone, or another generation bump.
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_data_volume(&state, "vol-changed", Some("u-operator"), None).await;

    let (status, first) = delete_with_generation(&state, "u-operator", "vol-changed", 1).await;
    assert_eq!(status, StatusCode::OK, "body: {first}");
    let generation_after_first: i64 = sqlx::query_scalar(
        "SELECT desired_generation FROM volume_desired_state WHERE volume_id = 'vol-changed'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();

    let (status, second) = delete_with_generation(&state, "u-operator", "vol-changed", 2).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a changed payload under the same key is CONFLICT: {second}"
    );
    assert_eq!(
        second["code"].as_str(),
        Some("CONFLICT"),
        "the refusal surfaces the typed code: {second}"
    );

    let ops: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE operation_type = 'DeleteVolume' AND resource_id = 'vol-changed'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(
        ops, 1,
        "the conflicting retry must not journal an operation"
    );
    let generation: i64 = sqlx::query_scalar(
        "SELECT desired_generation FROM volume_desired_state WHERE volume_id = 'vol-changed'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(
        generation, generation_after_first,
        "the conflicting retry must not re-bump the generation"
    );
    let recorded: i64 = sqlx::query_scalar(
        "SELECT expected_generation FROM operations WHERE idempotency_key = 'delete-volume-vol-changed'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(
        recorded, 1,
        "the journal keeps the original request's precondition"
    );
}

/// #972: the control plane reserves an attach generation in the operation
/// INSERT transaction, then persists desired state in a *later* transaction.
/// A volume delete accepted in that gap reserves a strictly higher number
/// and wins; the attach's deferred persist is refused rather than rewinding
/// the tombstone. This pins the chosen reservation/persist split semantics
/// (#801 arrival order): the later acceptance takes the higher generation,
/// and the earlier intent is the one that loses.
#[tokio::test]
async fn a_delete_accepted_between_attach_reservation_and_persist_wins() {
    use chv_controlplane_store::{
        AutoOperationCreateInput, AutoOperationKey, StoreError, VolumeAttachmentPatchInput,
    };
    use chv_controlplane_types::domain::{
        Generation, OperationId, OperationStatus, ResourceId, ResourceKind,
    };

    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_data_volume(&state, "vol-split", Some("u-operator"), None).await;

    // (1) The CP accept path reserves the attach generation inside its
    // operation INSERT transaction. A `Pending` row does not trip the
    // delete's DP7 in-flight guard, which only blocks accepted/running
    // operations.
    let (_receipt, attach_generation) = state
        .operation_repo
        .create_or_get_auto_generation(
            &AutoOperationCreateInput {
                operation_id: OperationId::new("op-split-attach").unwrap(),
                resource_kind: ResourceKind::Volume,
                resource_id: Some(ResourceId::new("vol-split").unwrap()),
                operation_type: "AttachVolume".into(),
                status: OperationStatus::Pending,
                requested_by: Some("u-operator".into()),
                updated_by: None,
                observed_generation: None,
                correlation_id: None,
                requested_unix_ms: 1000,
            },
            AutoOperationKey::PerGeneration(Box::new(|generation: Generation| {
                format!("attach-volume-vol-split-{generation}")
            })),
        )
        .await
        .expect("attach reservation");

    // (2) A delete accepted in the reservation/persist gap.
    let (status, body) = delete_as(&state, "u-operator", "vol-split").await;
    assert_eq!(status, StatusCode::OK, "delete body: {body}");

    let (tombstone_generation, tombstone_status): (i64, Option<String>) = sqlx::query_as(
        "SELECT desired_generation, desired_status FROM volume_desired_state WHERE volume_id = 'vol-split'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(tombstone_status.as_deref(), Some("Deleting"));
    let attach_generation = i64::try_from(attach_generation.get()).unwrap();
    assert!(
        tombstone_generation > attach_generation,
        "the later delete must reserve above the already-reserved attach generation \
         ({tombstone_generation} <= {attach_generation})"
    );

    // (3) The attach's deferred persist arrives with its lower generation.
    // The later acceptance wins: the tombstone is not rewound and the
    // attach patch is refused.
    let refused = state
        .desired_state_repo
        .set_volume_attachment(
            &VolumeAttachmentPatchInput {
                volume_id: ResourceId::new("vol-split").unwrap(),
                desired_generation: Generation::new(u64::try_from(attach_generation).unwrap()),
                desired_status: None,
                requested_by: Some("u-operator".into()),
                updated_by: None,
                attached_vm_id: None,
                attachment_operation_id: None,
                requested_unix_ms: 2000,
            },
            None,
        )
        .await;
    assert!(
        matches!(refused, Err(StoreError::Conflict { .. })),
        "the earlier intent's persist must be refused, not rewind the tombstone: {refused:?}"
    );

    let (after_generation, after_status): (i64, Option<String>) = sqlx::query_as(
        "SELECT desired_generation, desired_status FROM volume_desired_state WHERE volume_id = 'vol-split'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(
        after_generation, tombstone_generation,
        "the refused persist must not rewind the later acceptance"
    );
    assert_eq!(after_status.as_deref(), Some("Deleting"));

    // (4) A CP acceptance after the delete reserves strictly above the
    // tombstone: the sequence is the single ordering authority in both
    // directions, so nothing is fenced stale.
    let (_receipt, later) = state
        .operation_repo
        .create_or_get_auto_generation(
            &AutoOperationCreateInput {
                operation_id: OperationId::new("op-split-later").unwrap(),
                resource_kind: ResourceKind::Volume,
                resource_id: Some(ResourceId::new("vol-split").unwrap()),
                operation_type: "DetachVolume".into(),
                status: OperationStatus::Pending,
                requested_by: Some("u-operator".into()),
                updated_by: None,
                observed_generation: None,
                correlation_id: None,
                requested_unix_ms: 3000,
            },
            AutoOperationKey::PerGeneration(Box::new(|generation: Generation| {
                format!("detach-volume-vol-split-{generation}")
            })),
        )
        .await
        .expect("later CP reservation");
    assert!(
        i64::try_from(later.get()).unwrap() > after_generation,
        "a later control-plane acceptance must reserve above the earlier delete"
    );
}

// ─────────────────────────────────────────────────────────────────────
// Task watch — the DeleteVolume operation on the /v1/tasks/get surface
// ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn task_watch_surfaces_the_delete_operation() {
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_data_volume(&state, "vol-watch", Some("u-operator"), None).await;

    let (status, body) = delete_as(&state, "u-operator", "vol-watch").await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let task_id = body["task_id"].as_str().unwrap().to_string();

    // The route `chvctl task watch` polls (#372 DP6).
    let token = token_for(&state, "u-operator", "operator");
    let (status, body) = post(
        &state,
        &token,
        "/v1/tasks/get",
        &format!(r#"{{"task_id":"{task_id}"}}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(
        body.pointer("/detail/operation").and_then(|v| v.as_str()),
        Some("DeleteVolume"),
        "the task surface must carry the DeleteVolume operation: {body}"
    );
    assert_eq!(
        body.pointer("/detail/resource_kind")
            .and_then(|v| v.as_str()),
        Some("volume")
    );
    assert_eq!(
        body.pointer("/detail/resource_id").and_then(|v| v.as_str()),
        Some("vol-watch")
    );
    assert_eq!(
        body.pointer("/detail/status").and_then(|v| v.as_str()),
        Some("Accepted")
    );
    assert_eq!(
        body.pointer("/detail/actor").and_then(|v| v.as_str()),
        Some("u-operator")
    );
}

// ─────────────────────────────────────────────────────────────────────
// cluster-1.0 E07 — cluster-wide lease authority at accept (contract §4 rule 10)
// ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn rejects_delete_under_an_unexpired_held_lease() {
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_node(&state, "n-2").await;
    seed_data_volume(&state, "vol-leased", Some("u-operator"), None).await;
    // Far-future expiry: the holder is live and has not released.
    seed_volume_lease(
        &state,
        "vol-leased",
        "n-2",
        7,
        "held",
        4_000_000_000_000,
        None,
    )
    .await;

    let (status, body) = delete_as(&state, "u-operator", "vol-leased").await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "an unexpired live lease must refuse with 409: {body}"
    );
    let text = body.to_string();
    assert!(
        text.contains("NFS_LEASE_HELD"),
        "the refusal must carry the contract code: {text}"
    );
    assert!(
        text.contains("n-2"),
        "the refusal must name the holder node: {text}"
    );
    assert!(
        text.contains("epoch 7"),
        "the refusal must name the holder epoch: {text}"
    );
    assert!(
        text.contains("stop/detach"),
        "the refusal must name the remediation: {text}"
    );
    assert!(
        text.contains("stays leased"),
        "the refusal must state the lease survives until release: {text}"
    );
    assert_delete_journaled_nothing(&state, "vol-leased").await;
}

#[tokio::test]
async fn allows_delete_under_an_expired_held_lease() {
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_node(&state, "n-2").await;
    seed_data_volume(&state, "vol-expired", Some("u-operator"), None).await;
    // Long past: contract rule 10 lets an expired lease clear.
    seed_volume_lease(&state, "vol-expired", "n-2", 3, "held", 1_000, None).await;

    let (status, body) = delete_as(&state, "u-operator", "vol-expired").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "an expired lease clears per rule 10: {body}"
    );
    let vds: (i64, Option<String>) = sqlx::query_as(
        "SELECT desired_generation, desired_status FROM volume_desired_state WHERE volume_id = 'vol-expired'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(vds.1.as_deref(), Some("Deleting"));
    assert!(
        vds.0 > 1,
        "the tombstone must reserve above the seeded generation 1, got {}",
        vds.0
    );
}

#[tokio::test]
async fn allows_delete_when_the_live_lease_was_released() {
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_node(&state, "n-2").await;
    seed_data_volume(&state, "vol-released", Some("u-operator"), None).await;
    // A released row is history, not authority: the live-row query skips it.
    seed_volume_lease(
        &state,
        "vol-released",
        "n-2",
        4,
        "held",
        4_000_000_000_000,
        Some(1_000),
    )
    .await;

    let (status, body) = delete_as(&state, "u-operator", "vol-released").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a released lease must not block the destroy: {body}"
    );
}

#[tokio::test]
async fn rejects_delete_under_fenced_or_suspect_leases_even_when_expired() {
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_node(&state, "n-2").await;
    for (lease_state, code) in [
        ("fenced", "NFS_LEASE_FENCED"),
        ("suspect", "NFS_LEASE_SUSPECT"),
    ] {
        let volume_id = format!("vol-{lease_state}");
        seed_data_volume(&state, &volume_id, Some("u-operator"), None).await;
        // Already expired on purpose: expiry must never clear a row that
        // needs operator reconciliation.
        seed_volume_lease(&state, &volume_id, "n-2", 3, lease_state, 1_000, None).await;

        let (status, body) = delete_as(&state, "u-operator", &volume_id).await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "a {lease_state} lease must refuse even when expired: {body}"
        );
        assert!(
            body.to_string().contains(code),
            "the refusal must carry {code}: {body}"
        );
        assert_delete_journaled_nothing(&state, &volume_id).await;
    }
}

#[tokio::test]
async fn rejects_delete_under_a_handoff_in_flight() {
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_node(&state, "n-2").await;
    seed_node(&state, "n-3").await;
    seed_data_volume(&state, "vol-handoff", Some("u-operator"), None).await;
    // A prepared handoff rides the source's live row: source n-2 owns epoch
    // 5, destination n-3 holds the non-writable ticket at epoch 6.
    sqlx::query(
        "INSERT INTO volume_lease \
         (volume_id, owner_node_id, epoch, state, operation_id, purpose, \
          acquired_unix_ms, renewed_unix_ms, expires_unix_ms, \
          handoff_destination_node_id, handoff_epoch, handoff_prepared_unix_ms) \
         VALUES (?, 'n-2', 5, 'handoff_prepared', 'op-handoff', 'write', 0, 0, ?, 'n-3', 6, 0)",
    )
    .bind("vol-handoff")
    .bind(4_000_000_000_000_i64)
    .execute(&state.pool)
    .await
    .expect("insert prepared handoff lease");

    let (status, body) = delete_as(&state, "u-operator", "vol-handoff").await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a handoff in flight must refuse the destroy: {body}"
    );
    let text = body.to_string();
    assert!(
        text.contains("NFS_LEASE_HELD"),
        "the refusal must carry the live-claim code: {text}"
    );
    assert!(
        text.contains("handoff"),
        "the refusal must name the in-flight handoff: {text}"
    );
    assert_delete_journaled_nothing(&state, "vol-handoff").await;
}

// ─────────────────────────────────────────────────────────────────────
// DP8 — the sibling verbs refuse a 'Deleting' volume
// ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn sibling_verbs_reject_a_deleting_volume() {
    // Without this guard an attach raced against a delete would
    // create-on-open a fresh default-size file behind the tombstone
    // (the #533 stray-file failure class, manufactured by this
    // design's own window). Every sibling route must refuse BEFORE
    // reaching the mutation service (NoopMutations panics if reached
    // — the guard firing first is the assertion).
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_data_volume(&state, "vol-gone", Some("u-operator"), None).await;
    let (status, body) = delete_as(&state, "u-operator", "vol-gone").await;
    assert_eq!(status, StatusCode::OK, "body: {body}");

    let token = token_for(&state, "u-operator", "operator");
    for (path, body) in [
        (
            "/v1/volumes/mutate",
            r#"{"volume_id":"vol-gone","action":"attach","vm_id":"vm-1"}"#,
        ),
        (
            "/v1/volumes/snapshot",
            r#"{"volume_id":"vol-gone","snapshot_name":"s"}"#,
        ),
        (
            "/v1/volumes/restore-snapshot",
            r#"{"volume_id":"vol-gone","snapshot_name":"s"}"#,
        ),
        (
            "/v1/volumes/delete-snapshot",
            r#"{"volume_id":"vol-gone","snapshot_name":"s"}"#,
        ),
        (
            "/v1/volumes/clone",
            r#"{"source_volume_id":"vol-gone","target_volume_id":"vol-dst"}"#,
        ),
    ] {
        let (status, body_out) = post(&state, &token, path, body).await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "{path} must refuse a 'Deleting' volume: {body_out}"
        );
        let body_out = body_out.to_string();
        assert!(
            body_out.contains("delet"),
            "the rejection must name the delete: {body_out}"
        );
    }

    // The sibling rejections journaled nothing new.
    let ops: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE resource_id = 'vol-gone'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(ops, 1, "only the DeleteVolume operation exists");
}

// ─────────────────────────────────────────────────────────────────────
// E07 BLOCKER 4 — linked NFS cleanup, disable, and fail-closed delete
// ─────────────────────────────────────────────────────────────────────

/// Seed a standalone linked NFS data volume on a node with fresh,
/// advertised NFS facts and one matching registry export.
async fn seed_linked_nfs_delete_fixture(
    state: &AppState,
    volume_id: &str,
    export_id: &str,
    enabled: bool,
) {
    seed_node(state, "n-nfs").await;
    sqlx::query(
        "INSERT INTO node_inventory \
         (node_id, architecture, cpu_count, memory_bytes, storage_classes) \
         VALUES ('n-nfs', 'x86_64', 1, 1024, '[\"nfs\"]')",
    )
    .execute(&state.pool)
    .await
    .expect("seed linked nfs inventory");
    NfsMountRepository::new(state.pool.clone())
        .upsert(&NfsMountInput {
            node_id: chv_controlplane_types::domain::NodeId::new("n-nfs").unwrap(),
            mount_path: "/mnt/node-nfs".into(),
            export_source: "10.0.0.5:/export/chv".into(),
            fsid: "00000000000000ab".into(),
            fstype: "nfs4".into(),
            version: "4.1".into(),
            options: Some("rw,hard".into()),
            writable: true,
            sparse_capable: true,
            uid: Some(9_001),
            gid: Some(9_002),
            capacity_bytes: 1 << 30,
            available_bytes: 1 << 29,
            validated_unix_ms: chv_common::now_unix_ms(),
            status: NfsMountStatus::Ok,
            detail: None,
        })
        .await
        .expect("seed linked nfs facts");
    StorageExportRepository::new(state.pool.clone())
        .create(&StorageExportInput {
            export_id: export_id.to_string(),
            server: "10.0.0.5".into(),
            export_path: "/export/chv/".into(),
            mount_path: Some("/mnt/registry-informational".into()),
            nfs_version: Some("4.1".into()),
            options: Some("rw,hard".into()),
            uid: Some(9_001),
            gid: Some(9_002),
            overcommit_ratio: 1.0,
            enabled,
        })
        .await
        .expect("register linked export");
    sqlx::query(
        "INSERT INTO volumes \
         (volume_id, node_id, display_name, owner_id, capacity_bytes, volume_kind, \
          storage_class, export_ref, updated_at) \
         VALUES (?, 'n-nfs', ?, 'u-operator', 1073741824, 'data', 'nfs', ?, \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(volume_id)
    .bind(volume_id)
    .bind(export_id)
    .execute(&state.pool)
    .await
    .expect("insert linked volume");
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, requested_by) \
         VALUES (?, 1, 'Active', 'u-operator')",
    )
    .bind(volume_id)
    .execute(&state.pool)
    .await
    .expect("insert linked volume desired state");
}

#[tokio::test]
async fn linked_nfs_delete_allows_disabled_export_and_retires_after_tombstone() {
    let state = build_state().await;
    seed_linked_nfs_delete_fixture(&state, "vol-linked-del", "exp-linked-del", false).await;

    // Cleanup permits a disabled export whose canonical identity still
    // matches the node's fresh observation. The pool has one connection, so
    // this also proves the in-transaction connection-based resolver does not
    // deadlock behind the open `BEGIN IMMEDIATE`.
    let (status, body) = delete_as(&state, "u-operator", "vol-linked-del").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "disabled linked export must remain deletable: {body}"
    );
    let operation: (String, Option<String>) = sqlx::query_as(
        "SELECT o.status, vds.desired_status \
         FROM operations o JOIN volume_desired_state vds ON vds.volume_id = o.resource_id \
         WHERE o.operation_type = 'DeleteVolume' AND o.resource_id = 'vol-linked-del'",
    )
    .fetch_one(&state.pool)
    .await
    .expect("DeleteVolume operation");
    assert_eq!(
        operation,
        ("Accepted".to_string(), Some("Deleting".to_string()))
    );

    // While the delete is not terminal, the volume is still live and the
    // export cannot be retired: the linkage is still needed for cleanup.
    let repo = StorageExportRepository::new(state.pool.clone());
    assert!(matches!(
        repo.delete("exp-linked-del")
            .await
            .expect_err("live delete"),
        chv_controlplane_store::StoreError::Conflict { .. }
    ));

    // Once the DeleteVolume tombstone is terminal Succeeded, retirement clears
    // the historical row's linkage and deletes the registry row together.
    sqlx::query(
        "UPDATE operations SET status = 'Succeeded', \
         completed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
         WHERE operation_type = 'DeleteVolume' AND resource_id = 'vol-linked-del'",
    )
    .execute(&state.pool)
    .await
    .expect("terminalize volume tombstone");
    assert!(repo.delete("exp-linked-del").await.expect("retire export"));
    let retained: (i64, Option<String>) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM exports WHERE export_id = 'exp-linked-del'), \
                (SELECT export_ref FROM volumes WHERE volume_id = 'vol-linked-del')",
    )
    .fetch_one(&state.pool)
    .await
    .expect("retirement state");
    assert_eq!(retained, (0, None));
}

#[tokio::test]
async fn linked_nfs_delete_fails_closed_on_unknown_ambiguous_stale_uid_and_store_errors() {
    let state = build_state().await;
    seed_linked_nfs_delete_fixture(&state, "vol-linked-refuse", "exp-linked-refuse", true).await;

    let assert_refusal = |status: StatusCode, body: &Value, expected: StatusCode, code: &str| {
        assert_eq!(status, expected, "unexpected refusal body: {body}");
        assert_eq!(
            body["code"].as_str(),
            Some(code),
            "stable wire code must survive: {body}"
        );
    };

    // Unknown export_ref -> 400.
    sqlx::query(
        "UPDATE volumes SET export_ref = 'exp-missing' WHERE volume_id = 'vol-linked-refuse'",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    let (status, body) = delete_as(&state, "u-operator", "vol-linked-refuse").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body.to_string().contains("NFS_EXPORT_UNKNOWN"),
        "unknown refusal body: {body}"
    );
    assert_delete_journaled_nothing(&state, "vol-linked-refuse").await;
    sqlx::query(
        "UPDATE volumes SET export_ref = 'exp-linked-refuse' WHERE volume_id = 'vol-linked-refuse'",
    )
    .execute(&state.pool)
    .await
    .unwrap();

    // Ambiguous canonical identity -> 409.
    sqlx::query(
        "INSERT INTO exports (export_id, server, export_path, enabled) \
         VALUES ('exp-linked-twin', '10.0.0.5', '/export/chv/', 0)",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    let (status, body) = delete_as(&state, "u-operator", "vol-linked-refuse").await;
    assert_refusal(
        status,
        &body,
        StatusCode::CONFLICT,
        "NFS_EXPORT_IDENTITY_MISMATCH",
    );
    assert_delete_journaled_nothing(&state, "vol-linked-refuse").await;
    sqlx::query("DELETE FROM exports WHERE export_id = 'exp-linked-twin'")
        .execute(&state.pool)
        .await
        .unwrap();

    // UID divergence across fresh nodes for the same canonical identity -> 403.
    seed_node(&state, "n-nfs-peer").await;
    sqlx::query(
        "INSERT INTO node_inventory \
         (node_id, architecture, cpu_count, memory_bytes, storage_classes) \
         VALUES ('n-nfs-peer', 'x86_64', 1, 1024, '[\"nfs\"]')",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    NfsMountRepository::new(state.pool.clone())
        .upsert(&NfsMountInput {
            node_id: chv_controlplane_types::domain::NodeId::new("n-nfs-peer").unwrap(),
            mount_path: "/mnt/peer".into(),
            export_source: "10.0.0.5:/export/chv".into(),
            fsid: "00000000000000ac".into(),
            fstype: "nfs4".into(),
            version: "4.1".into(),
            options: Some("rw,hard".into()),
            writable: true,
            sparse_capable: true,
            uid: Some(9_101),
            gid: Some(9_102),
            capacity_bytes: 1 << 30,
            available_bytes: 1 << 29,
            validated_unix_ms: chv_common::now_unix_ms(),
            status: NfsMountStatus::Ok,
            detail: None,
        })
        .await
        .unwrap();
    let (status, body) = delete_as(&state, "u-operator", "vol-linked-refuse").await;
    assert_refusal(status, &body, StatusCode::FORBIDDEN, "NFS_UID_MISMATCH");
    assert_delete_journaled_nothing(&state, "vol-linked-refuse").await;
    sqlx::query("DELETE FROM node_nfs_mounts WHERE node_id = 'n-nfs-peer'")
        .execute(&state.pool)
        .await
        .unwrap();

    // Stale facts -> 503.
    sqlx::query("UPDATE node_nfs_mounts SET validated_unix_ms = 1 WHERE node_id = 'n-nfs'")
        .execute(&state.pool)
        .await
        .unwrap();
    let (status, body) = delete_as(&state, "u-operator", "vol-linked-refuse").await;
    assert_refusal(
        status,
        &body,
        StatusCode::SERVICE_UNAVAILABLE,
        "NFS_FACTS_STALE",
    );
    assert_delete_journaled_nothing(&state, "vol-linked-refuse").await;
    sqlx::query("UPDATE node_nfs_mounts SET validated_unix_ms = ? WHERE node_id = 'n-nfs'")
        .bind(chv_common::now_unix_ms())
        .execute(&state.pool)
        .await
        .unwrap();

    // A different observed canonical export -> 503: cleanup never targets
    // different bytes just because the export was disabled/ambiguous.
    sqlx::query(
        "UPDATE node_nfs_mounts SET export_source = '10.0.0.9:/export/other' WHERE node_id = 'n-nfs'",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    let (status, body) = delete_as(&state, "u-operator", "vol-linked-refuse").await;
    assert_refusal(
        status,
        &body,
        StatusCode::SERVICE_UNAVAILABLE,
        "NFS_EXPORT_UNMOUNTED",
    );
    assert_delete_journaled_nothing(&state, "vol-linked-refuse").await;

    // Store failure -> 500.
    sqlx::query("DROP TABLE exports")
        .execute(&state.pool)
        .await
        .unwrap();
    let (status, body) = delete_as(&state, "u-operator", "vol-linked-refuse").await;
    assert_refusal(
        status,
        &body,
        StatusCode::INTERNAL_SERVER_ERROR,
        "INTERNAL_ERROR",
    );
    assert_delete_journaled_nothing(&state, "vol-linked-refuse").await;
}

/// B3: VM detail attached-volume projection carries the durable capability
/// evidence Hardware -> Disks needs to enable/disable stopped-attached resize
/// truthfully (capacity/generation/kind/class/image/owner/export).
#[tokio::test]
async fn vm_detail_attached_volume_exposes_resize_capability_evidence() {
    let state = build_state().await;
    seed_node(&state, "n-1").await;
    seed_vm(&state, "vm-resize", "u-operator", "Active").await;
    seed_vm_observed(&state, "vm-resize", "Stopped").await;
    sqlx::query(
        "UPDATE vm_desired_state SET desired_power_state = 'Stopped' \
         WHERE vm_id = 'vm-resize'",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE vm_observed_state SET observed_power_state = 'Stopped' \
         WHERE vm_id = 'vm-resize'",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    seed_data_volume(
        &state,
        "vol-resize-cap",
        Some("u-operator"),
        Some("vm-resize"),
    )
    .await;
    sqlx::query(
        "UPDATE volumes SET storage_class = 'local', image_type = 'raw' \
         WHERE volume_id = 'vol-resize-cap'",
    )
    .execute(&state.pool)
    .await
    .unwrap();

    let token = token_for(&state, "u-operator", "operator");
    let (status, detail) = post(&state, &token, "/v1/vms/get", r#"{"vm_id":"vm-resize"}"#).await;
    assert_eq!(status, StatusCode::OK, "vm detail body: {detail}");
    let volumes = detail
        .pointer("/summary/attached_volumes")
        .and_then(Value::as_array)
        .expect("summary.attached_volumes");
    assert_eq!(volumes.len(), 1);
    let volume = &volumes[0];
    assert_eq!(
        volume.get("volume_id").and_then(Value::as_str),
        Some("vol-resize-cap")
    );
    assert_eq!(
        volume.get("capacity_bytes").and_then(Value::as_i64),
        Some(1073741824)
    );
    assert_eq!(
        volume.get("desired_generation").and_then(Value::as_i64),
        Some(1)
    );
    assert_eq!(
        volume.get("volume_kind").and_then(Value::as_str),
        Some("data")
    );
    assert_eq!(
        volume.get("storage_class").and_then(Value::as_str),
        Some("local")
    );
    assert_eq!(
        volume.get("image_type").and_then(Value::as_str),
        Some("raw")
    );
    assert_eq!(
        volume.get("owner_id").and_then(Value::as_str),
        Some("u-operator")
    );
    assert_eq!(volume.get("export_ref").and_then(Value::as_str), Some(""));
    let expected_serial =
        chv_hypervisor_api::virtio_blk_serial_for_volume_id("vol-resize-cap").unwrap();
    assert_eq!(
        volume.get("serial").and_then(Value::as_str),
        Some(expected_serial.as_str()),
        "attached volume payload must expose the server-derived serial"
    );
}

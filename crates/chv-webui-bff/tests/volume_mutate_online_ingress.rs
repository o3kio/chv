#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! ADR-053 O2a/O2b: BFF HTTP ingress validation for the additive online
//! volume-resize/attach carriers. Malformed/partial online fields and unknown
//! fields must fail closed before the mutation service, journal, or audit side
//! effects; offline requests keep the historical shape.
//!
//! These tests boot the real `bff_router` with a recording `MutationService`
//! so a refusal proves the handler never reached CP admission/journaling.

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
use chv_webui_bff::auth::Claims;
use chv_webui_bff::mutations::MutationService;
use chv_webui_bff::{AppState, BffError};
use sqlx::sqlite::SqlitePoolOptions;
use tower::ServiceExt;

#[derive(Default)]
struct RecordingMutations {
    calls: std::sync::Mutex<Vec<RecordedCall>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecordedCall {
    volume_id: String,
    action: String,
    resize_bytes: Option<u64>,
    expected_generation: Option<u64>,
    online: bool,
    attachment_id: Option<String>,
}

#[async_trait]
impl MutationService for RecordingMutations {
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
        volume_id: String,
        action: String,
        _force: bool,
        resize_bytes: Option<u64>,
        expected_generation: Option<u64>,
        _vm_id: Option<String>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        self.calls.lock().unwrap().push(RecordedCall {
            volume_id: volume_id.clone(),
            action,
            resize_bytes,
            expected_generation,
            online: false,
            attachment_id: None,
        });
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse {
            accepted: true,
            task_id: "task-recording".into(),
            volume_id,
            summary: "recorded".into(),
        })
    }

    async fn mutate_volume_with_online_and_audit(
        &self,
        volume_id: String,
        action: String,
        _force: bool,
        resize_bytes: Option<u64>,
        expected_generation: Option<u64>,
        _vm_id: Option<String>,
        online: bool,
        attachment_id: Option<String>,
        _requested_by: String,
        _audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        self.calls.lock().unwrap().push(RecordedCall {
            volume_id: volume_id.clone(),
            action,
            resize_bytes,
            expected_generation,
            online,
            attachment_id,
        });
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse {
            accepted: true,
            task_id: "task-recording".into(),
            volume_id,
            summary: "recorded".into(),
        })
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

async fn build_state() -> (AppState, Arc<RecordingMutations>) {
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

    let mutations = Arc::new(RecordingMutations::default());
    let state = AppState {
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
    (state, mutations)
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

async fn seed_owned_volume(state: &AppState, volume_id: &str) {
    sqlx::query(
        "INSERT OR IGNORE INTO nodes (node_id, hostname, display_name) VALUES ('n-1', 'h', 'h')",
    )
    .execute(&state.pool)
    .await
    .expect("insert node");
    sqlx::query(
        "INSERT INTO volumes \
         (volume_id, node_id, display_name, owner_id, capacity_bytes, volume_kind, updated_at) \
         VALUES (?, 'n-1', ?, 'u-operator', 1024, 'data', \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(volume_id)
    .bind(volume_id)
    .execute(&state.pool)
    .await
    .expect("insert volume");
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, requested_by) \
         VALUES (?, 1, 'Active', 'u-operator')",
    )
    .bind(volume_id)
    .execute(&state.pool)
    .await
    .expect("insert volume desired state");
}

async fn post_mutate(state: &AppState, token: &str, body: &str) -> (StatusCode, serde_json::Value) {
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
    let req = Request::builder()
        .method("POST")
        .uri("/v1/volumes/mutate")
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

async fn journal_and_audit_counts(state: &AppState) -> (i64, i64) {
    let operations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&state.pool)
        .await
        .unwrap();
    let outbox: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&state.pool)
        .await
        .unwrap();
    (operations, outbox)
}

async fn assert_no_journal_or_audit(state: &AppState, baseline: (i64, i64)) {
    assert_eq!(
        journal_and_audit_counts(state).await,
        baseline,
        "refused ingress must not journal operations or adopted audit-outbox rows"
    );
    let generation: i64 = sqlx::query_scalar(
        "SELECT desired_generation FROM volume_desired_state WHERE volume_id = 'vol-http'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(generation, 1, "refusal must not mutate volume state");
    let capacity: i64 =
        sqlx::query_scalar("SELECT capacity_bytes FROM volumes WHERE volume_id = 'vol-http'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(capacity, 1024, "refusal must not mutate capacity");
}

#[tokio::test]
async fn resize_ingress_accepts_default_offline_and_explicit_online_shapes() {
    let (state, mutations) = build_state().await;
    seed_owned_volume(&state, "vol-http").await;
    let token = token_for(&state, "u-operator", "operator");

    let (status, _) = post_mutate(
        &state,
        &token,
        r#"{
            "volume_id": "vol-http",
            "action": "resize",
            "resize_bytes": 2048,
            "expected_generation": 1
        }"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = post_mutate(
        &state,
        &token,
        r#"{
            "volume_id": "vol-http",
            "action": "resize",
            "resize_bytes": 4096,
            "expected_generation": 1,
            "online": true,
            "attachment_id": "disk-safe-1"
        }"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = mutations.calls.lock().unwrap().clone();
    assert_eq!(
        calls.len(),
        2,
        "both well-formed requests reach admission: {calls:?}"
    );
    assert_eq!(
        calls[0],
        RecordedCall {
            volume_id: "vol-http".into(),
            action: "resize".into(),
            resize_bytes: Some(2048),
            expected_generation: Some(1),
            online: false,
            attachment_id: None,
        }
    );
    assert_eq!(
        calls[1],
        RecordedCall {
            volume_id: "vol-http".into(),
            action: "resize".into(),
            resize_bytes: Some(4096),
            expected_generation: Some(1),
            online: true,
            attachment_id: Some("disk-safe-1".into()),
        }
    );
}

#[tokio::test]
async fn resize_ingress_refuses_malformed_and_partial_online_fields_before_side_effects() {
    let (state, mutations) = build_state().await;
    seed_owned_volume(&state, "vol-http").await;
    let token = token_for(&state, "u-operator", "operator");
    let baseline = journal_and_audit_counts(&state).await;
    let malformed = [
        r#"{"volume_id":"vol-http","action":"resize","resize_bytes":2048,"expected_generation":1,"online":true}"#,
        r#"{"volume_id":"vol-http","action":"resize","resize_bytes":2048,"expected_generation":1,"online":true,"attachment_id":""}"#,
        r#"{"volume_id":"vol-http","action":"resize","resize_bytes":2048,"expected_generation":1,"online":true,"attachment_id":"../disk"}"#,
        r#"{"volume_id":"vol-http","action":"resize","resize_bytes":2048,"expected_generation":1,"attachment_id":"disk-safe-1"}"#,
        r#"{"volume_id":"vol-http","action":"resize","resize_bytes":2048,"expected_generation":1,"online":false,"attachment_id":"disk-safe-1"}"#,
        r#"{"volume_id":"vol-http","action":"resize","resize_bytes":2048,"expected_generation":1,"online":"true","attachment_id":"disk-safe-1"}"#,
        r#"{"volume_id":"vol-http","action":"resize","resize_bytes":2048,"expected_generation":1,"online":null}"#,
        r#"{"volume_id":"vol-http","action":"resize","resize_bytes":2048,"expected_generation":1,"online":true,"attachment_id":7}"#,
        r#"{"volume_id":"vol-http","action":"resize","resize_bytes":"2048","expected_generation":1}"#,
        r#"{"volume_id":"vol-http","action":"resize","resize_bytes":2048,"expected_generation":1,"force":"no"}"#,
        r#"{"volume_id":"vol-http","action":"resize","resize_bytes":2048,"expected_generation":1,"vm_id":7}"#,
        r#"{"volume_id":"vol-http","action":"resize","resize_bytes":2048,"expected_generation":1,"unknown_field":true}"#,
        r#"{"volume_id":"vol-http","action":"resize","resize_bytes":2048,"expected_generation":1,"onlin":true,"attachment_id":"disk-safe-1"}"#,
        r#"{"volume_id":"vol-http","action":"resize","resize_bytes":2048,"expected_generation":1,"online":true,"attachment_id":"disk-safe-1","extra":"x"}"#,
    ];
    for body in malformed {
        let (status, response) = post_mutate(&state, &token, body).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "malformed/partial resize must be a 400: {body} -> {response}"
        );
        assert!(
            mutations.calls.lock().unwrap().is_empty(),
            "malformed ingress must never reach the mutation service: {body}"
        );
        assert_no_journal_or_audit(&state, baseline).await;
    }
}

#[tokio::test]
async fn resize_ingress_refuses_before_lookup_for_unknown_volume() {
    let (state, mutations) = build_state().await;
    let token = token_for(&state, "u-operator", "operator");
    let (status, _) = post_mutate(
        &state,
        &token,
        r#"{"volume_id":"vol-missing","action":"resize","resize_bytes":2048,"expected_generation":1,"online":true}"#,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "malformed online fields must fail before owner lookup returns 404"
    );
    assert!(mutations.calls.lock().unwrap().is_empty());
    let operations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(operations, 0);
}

#[tokio::test]
async fn other_volume_actions_refuse_online_fields_before_side_effects() {
    let (state, mutations) = build_state().await;
    seed_owned_volume(&state, "vol-http").await;
    let token = token_for(&state, "u-operator", "operator");
    let baseline = journal_and_audit_counts(&state).await;
    let malformed = [
        r#"{"volume_id":"vol-http","action":"detach","attachment_id":"disk-safe-1"}"#,
        r#"{"volume_id":"vol-http","action":"detach","online":true,"attachment_id":"disk-safe-1"}"#,
        r#"{"volume_id":"vol-http","action":"snapshot","online":true,"attachment_id":"disk-safe-1"}"#,
        r#"{"volume_id":"vol-http","action":"delete","online":true,"attachment_id":"disk-safe-1"}"#,
    ];
    for body in malformed {
        let (status, response) = post_mutate(&state, &token, body).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "online fields on a non-resize/non-attach action must be a 400: {body} -> {response}"
        );
        assert!(
            mutations.calls.lock().unwrap().is_empty(),
            "unsupported online fields must never reach the mutation service: {body}"
        );
        assert_no_journal_or_audit(&state, baseline).await;
    }
}

#[tokio::test]
async fn attach_online_ingress_refuses_malformed_fields_before_side_effects() {
    let (state, mutations) = build_state().await;
    seed_owned_volume(&state, "vol-http").await;
    let token = token_for(&state, "u-operator", "operator");
    let baseline = journal_and_audit_counts(&state).await;
    let malformed = [
        r#"{"volume_id":"vol-http","action":"attach","vm_id":"vm-1","online":true}"#,
        r#"{"volume_id":"vol-http","action":"attach","vm_id":"vm-1","online":true,"attachment_id":""}"#,
        r#"{"volume_id":"vol-http","action":"attach","vm_id":"vm-1","online":true,"attachment_id":"../disk"}"#,
        r#"{"volume_id":"vol-http","action":"attach","vm_id":"vm-1","online":true,"attachment_id":7}"#,
        r#"{"volume_id":"vol-http","action":"attach","vm_id":"vm-1","online":true,"attachment_id":null}"#,
        r#"{"volume_id":"vol-http","action":"attach","vm_id":"vm-1","online":null}"#,
        r#"{"volume_id":"vol-http","action":"attach","vm_id":"vm-1","online":"true","attachment_id":"disk-safe-1"}"#,
        r#"{"volume_id":"vol-http","action":"attach","vm_id":"vm-1","online":false,"attachment_id":"disk-safe-1"}"#,
        r#"{"volume_id":"vol-http","action":"attach","vm_id":"vm-1","attachment_id":"disk-safe-1"}"#,
        r#"{"volume_id":"vol-http","action":"attach","vm_id":"vm-1","attachment_id":null}"#,
        r#"{"volume_id":"vol-http","action":"attach","online":true,"attachment_id":"disk-safe-1"}"#,
        r#"{"volume_id":"vol-http","action":"attach","vm_id":"../vm","online":true,"attachment_id":"disk-safe-1"}"#,
        r#"{"volume_id":"vol-http","action":"attach","vm_id":"vm-1","online":true,"attachment_id":"vol-http"}"#,
        r#"{"volume_id":"vol-http","action":"attach","vm_id":"vm-1","online":true,"attachment_id":"vm-1"}"#,
        r#"{"volume_id":"vol-http","action":"attach","vm_id":"vm-1","online":true,"attachment_id":"disk-safe-1","extra":"x"}"#,
        r#"{"volume_id":"vol-http","action":"attach","vm_id":"vm-1","online":true,"attachment_id":"disk-safe-1","resize_bytes":2048}"#,
    ];
    for body in malformed {
        let (status, response) = post_mutate(&state, &token, body).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "malformed/partial online attach must be a 400: {body} -> {response}"
        );
        assert!(
            mutations.calls.lock().unwrap().is_empty(),
            "malformed online attach must never reach the mutation service: {body}"
        );
        assert_no_journal_or_audit(&state, baseline).await;
    }
}

#[tokio::test]
async fn attach_online_ingress_accepts_explicit_online_and_offline_carriers() {
    let (state, mutations) = build_state().await;
    seed_owned_volume(&state, "vol-http").await;
    let token = token_for(&state, "u-operator", "operator");

    let (status, response) = post_mutate(
        &state,
        &token,
        r#"{"volume_id":"vol-http","action":"attach","vm_id":"vm-1","online":true,"attachment_id":"disk-safe-1"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "explicit online attach: {response}");

    let (status, response) = post_mutate(
        &state,
        &token,
        r#"{"volume_id":"vol-http","action":"attach","vm_id":"vm-1","online":false}"#,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "explicit offline attach: {response}"
    );

    let calls = mutations.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].online);
    assert_eq!(calls[0].attachment_id.as_deref(), Some("disk-safe-1"));
    assert!(!calls[1].online);
    assert_eq!(calls[1].attachment_id, None);
}

#[tokio::test]
async fn non_resize_volume_action_ingress_is_unchanged_for_existing_fields() {
    let (state, mutations) = build_state().await;
    seed_owned_volume(&state, "vol-http").await;
    let token = token_for(&state, "u-operator", "operator");
    let (status, _) = post_mutate(
        &state,
        &token,
        r#"{"volume_id":"vol-http","action":"attach","vm_id":"vm-1"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = mutations.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].action, "attach");
    assert!(!calls[0].online);
    assert_eq!(calls[0].attachment_id, None);
}

// ─────────────────────────────────────────────────────────────────────
// #1258: update_qos durable mutation, authorization, audit, refusal
// ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn update_qos_persists_clears_and_audits_without_live_claim() {
    let (state, mutations) = build_state().await;
    seed_owned_volume(&state, "vol-http").await;
    let token = token_for(&state, "u-operator", "operator");

    let (status, response) = post_mutate(
        &state,
        &token,
        r#"{
            "volume_id": "vol-http",
            "action": "update_qos",
            "expected_generation": 1,
            "qos": {
                "max_bytes_per_sec": 1048576,
                "max_iops": 500,
                "max_bytes_burst": 2097152,
                "max_iops_burst": 100
            }
        }"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "update_qos response: {response}");
    assert_eq!(response["accepted"], true);
    let summary = response["summary"].as_str().unwrap();
    assert!(
        summary.contains("detach/re-attach")
            && summary.contains("VM recreation/new attachment")
            && summary.contains("never live"),
        "summary must state the truthful existing-attachment limitation: {summary}"
    );
    assert!(
        !summary.contains("next boot"),
        "summary must not claim next-boot convergence: {summary}"
    );
    let qos: (Option<i64>, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT max_bytes_per_sec, max_iops, max_bytes_burst, max_iops_burst \
         FROM volumes WHERE volume_id = 'vol-http'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(
        qos,
        (Some(1_048_576), Some(500), Some(2_097_152), Some(100))
    );
    assert!(
        mutations.calls.lock().unwrap().is_empty(),
        "update_qos is a BFF-direct audited durable mutation and must not call the lifecycle mutation service"
    );
    let (operations, outbox) = journal_and_audit_counts(&state).await;
    assert_eq!(operations, 0);
    assert_eq!(
        outbox, 1,
        "successful update_qos must adopt one audit outbox row"
    );
    let generation: i64 = sqlx::query_scalar(
        "SELECT desired_generation FROM volume_desired_state WHERE volume_id = 'vol-http'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(generation, 1, "durable QoS edit does not mutate generation");

    // Clearing with qos:null removes every column and writes another audit row.
    let (status, response) = post_mutate(
        &state,
        &token,
        r#"{"volume_id":"vol-http","action":"update_qos","qos":null}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "clear response: {response}");
    let clear_summary = response["summary"].as_str().unwrap();
    assert!(clear_summary.contains("Cleared QoS"));
    assert!(clear_summary.contains("detach/re-attach"));
    assert!(clear_summary.contains("never live"));
    assert!(!clear_summary.contains("next boot"));
    let qos: (Option<i64>, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT max_bytes_per_sec, max_iops, max_bytes_burst, max_iops_burst \
         FROM volumes WHERE volume_id = 'vol-http'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(qos, (None, None, None, None));
    assert_eq!(journal_and_audit_counts(&state).await, (0, 2));

    // Admin may update any volume owner's QoS; non-owner operator is refused.
    let admin = token_for(&state, "u-admin", "admin");
    let (status, _) = post_mutate(
        &state,
        &admin,
        r#"{"volume_id":"vol-http","action":"update_qos","qos":{"max_iops":10}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let other = token_for(&state, "u-bob", "operator");
    let (status, _) = post_mutate(
        &state,
        &other,
        r#"{"volume_id":"vol-http","action":"update_qos","qos":{"max_iops":20}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let max_iops: Option<i64> =
        sqlx::query_scalar("SELECT max_iops FROM volumes WHERE volume_id = 'vol-http'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(max_iops, Some(10), "refused owner edit must not mutate");
}

#[tokio::test]
async fn update_qos_refuses_malformed_generation_and_deleting_volume() {
    let (state, mutations) = build_state().await;
    seed_owned_volume(&state, "vol-http").await;
    let token = token_for(&state, "u-operator", "operator");
    let baseline = journal_and_audit_counts(&state).await;
    for body in [
        r#"{"volume_id":"vol-http","action":"update_qos","qos":{"max_bytes_per_sec":0}}"#,
        r#"{"volume_id":"vol-http","action":"update_qos","qos":{"max_iops":-5}}"#,
        r#"{"volume_id":"vol-http","action":"update_qos","qos":{"max_bytes_burst":1}}"#,
        r#"{"volume_id":"vol-http","action":"update_qos","qos":{"max_iops":1,"bogus":2}}"#,
        r#"{"volume_id":"vol-http","action":"update_qos","qos":"fast"}"#,
        r#"{"volume_id":"vol-http","action":"update_qos","qos":{"max_iops":1},"force":true}"#,
        r#"{"volume_id":"vol-http","action":"update_qos","qos":{"max_iops":1},"expected_generation":0}"#,
        r#"{"volume_id":"vol-http","action":"update_qos","qos":{"max_iops":1},"extra":"x"}"#,
    ] {
        let (status, response) = post_mutate(&state, &token, body).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "malformed update_qos must be 400: {body} -> {response}"
        );
    }
    assert!(mutations.calls.lock().unwrap().is_empty());
    assert_eq!(journal_and_audit_counts(&state).await, baseline);
    assert_no_journal_or_audit(&state, baseline).await;

    // A stale expected_generation conflicts before mutating QoS.
    let (status, _) = post_mutate(
        &state,
        &token,
        r#"{"volume_id":"vol-http","action":"update_qos","qos":{"max_iops":1},"expected_generation":99}"#,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(journal_and_audit_counts(&state).await, baseline);

    // A volume being deleted refuses before mutating QoS.
    sqlx::query(
        "UPDATE volume_desired_state SET desired_status = 'Deleting' WHERE volume_id = 'vol-http'",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    let (status, _) = post_mutate(
        &state,
        &token,
        r#"{"volume_id":"vol-http","action":"update_qos","qos":{"max_iops":1}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(journal_and_audit_counts(&state).await, baseline);
}

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! Route-level contract tests for #1213 stopped-VM ISO media (read-only raw
//! disk) attach/detach, firmware boot-order editing, and admin-only media
//! registration/approval.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use chv_common::SystemClock;
use chv_controlplane_store::{
    AlertRepository, AlertRuleRepository, ApplyRunRepository, BackupRepository,
    DesiredStateRepository, DriftReportRepository, EventRepository, ImageRepository,
    NetworkRepository, NodeRepository, NotificationOutboxRepository, ObservedStateRepository,
    OperationRepository, TopologyRepository, BOOT_ORDER_ORDERING_CAPABILITY,
    ISO_MEDIA_ATTACH_CAPABILITY,
};
use chv_webui_bff::audit::AuditOutboxTicket;
use chv_webui_bff::mutations::{
    MutationService, VmBootOrderRequest, VmIsoMediaAttachRequest, VmIsoMediaDetachRequest,
};
use chv_webui_bff::{AppState, BffError};
use serde_json::{json, Value};
use sqlx::sqlite::SqlitePoolOptions;
use tower::ServiceExt;

const MEDIA_PATH: &str = "/srv/chv-media/install.iso";

#[derive(Clone, Copy)]
enum StubOutcome {
    Ok,
    FeatureUnavailable,
    Conflict,
}

struct RecordingMutations {
    calls: Mutex<Vec<String>>,
    outcome: Mutex<StubOutcome>,
}

impl RecordingMutations {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            outcome: Mutex::new(StubOutcome::Ok),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn set_outcome(&self, outcome: StubOutcome) {
        *self.outcome.lock().unwrap() = outcome;
    }

    fn result(
        &self,
        vm_id: String,
        summary: &str,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        match *self.outcome.lock().unwrap() {
            StubOutcome::Ok => Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse {
                accepted: true,
                task_id: format!("task-{vm_id}"),
                vm_id,
                summary: summary.to_string(),
            }),
            StubOutcome::FeatureUnavailable => Err(BffError::ClusterApi {
                status: 501,
                code: "FEATURE_UNAVAILABLE".into(),
                message: "iso-media-attach capability is not available".into(),
            }),
            StubOutcome::Conflict => Err(BffError::Conflict("stale generation".into())),
        }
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
        unreachable!("no VM lifecycle mutations in these tests")
    }
    async fn migrate_vm(
        &self,
        _vm_id: String,
        _target_node_id: String,
        _pause_first: bool,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        unreachable!("no VM migrations in these tests")
    }
    async fn snapshot_vm(
        &self,
        _vm_id: String,
        _destination: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        unreachable!("no VM snapshots in these tests")
    }
    async fn restore_snapshot(
        &self,
        _vm_id: String,
        _source: String,
        _expected_generation: Option<u64>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        unreachable!("no VM snapshot restores in these tests")
    }
    async fn mutate_node(
        &self,
        _node_id: String,
        _action: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse, BffError> {
        unreachable!("no node mutations in these tests")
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
        unreachable!("no volume mutations in these tests")
    }
    async fn snapshot_volume(
        &self,
        _volume_id: String,
        _snapshot_name: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!("no volume snapshots in these tests")
    }
    async fn restore_volume_snapshot(
        &self,
        _volume_id: String,
        _snapshot_name: String,
        _expected_generation: Option<u64>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!("no volume snapshot restores in these tests")
    }
    async fn delete_volume_snapshot(
        &self,
        _volume_id: String,
        _snapshot_name: String,
        _expected_generation: u64,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!("no volume snapshot deletes in these tests")
    }
    async fn clone_volume(
        &self,
        _source_volume_id: String,
        _target_volume_id: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!("no volume clones in these tests")
    }
    async fn mutate_network(
        &self,
        _network_id: String,
        _action: String,
        _force: bool,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNetworkResponse, BffError> {
        unreachable!("no network mutations in these tests")
    }

    async fn attach_iso_media(
        &self,
        request: VmIsoMediaAttachRequest,
        requested_by: String,
        audit: Option<&AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.calls.lock().unwrap().push(format!(
            "attach_iso_media:{}:{}:{}:gen={:?}:op={:?}:by={}:audit={}",
            request.vm_id,
            request.attachment_id,
            request.source_path,
            request.expected_generation,
            request.operation_id,
            requested_by,
            audit.is_some()
        ));
        self.result(request.vm_id, "attaching ISO media")
    }

    async fn detach_iso_media(
        &self,
        request: VmIsoMediaDetachRequest,
        requested_by: String,
        audit: Option<&AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.calls.lock().unwrap().push(format!(
            "detach_iso_media:{}:{}:gen={:?}:op={:?}:by={}:audit={}",
            request.vm_id,
            request.attachment_id,
            request.expected_generation,
            request.operation_id,
            requested_by,
            audit.is_some()
        ));
        self.result(request.vm_id, "detaching ISO media")
    }

    async fn update_boot_order(
        &self,
        request: VmBootOrderRequest,
        requested_by: String,
        audit: Option<&AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.calls.lock().unwrap().push(format!(
            "update_boot_order:{}:{:?}:gen={:?}:op={:?}:by={}:audit={}",
            request.vm_id,
            request.ordered_attachment_ids,
            request.expected_generation,
            request.operation_id,
            requested_by,
            audit.is_some()
        ));
        self.result(request.vm_id, "updating boot order")
    }
}

async fn build_state(mutations: Arc<RecordingMutations>) -> AppState {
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
        mutations,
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

async fn seed_user_and_token(state: &AppState, user_id: &str, role: &str) -> String {
    sqlx::query(
        "INSERT INTO users (user_id, username, password_hash, role, must_change_password) \
         VALUES (?, ?, 'x', ?, 0)",
    )
    .bind(user_id)
    .bind(user_id)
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
        username: user_id.to_string(),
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

async fn set_node_capabilities(state: &AppState, capabilities: &[&str]) {
    let encoded = serde_json::to_string(capabilities).unwrap();
    sqlx::query(
        "INSERT INTO node_feature_capabilities (node_id, capabilities_json) VALUES ('n-1', ?) \
         ON CONFLICT (node_id) DO UPDATE SET capabilities_json = excluded.capabilities_json",
    )
    .bind(encoded)
    .execute(&state.pool)
    .await
    .expect("seed node capabilities");
}

async fn seed_environment(state: &AppState) -> (String, String) {
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('n-1', 'h-1', 'Node 1')",
    )
    .execute(&state.pool)
    .await
    .expect("seed node");
    let owner_token = seed_user_and_token(state, "u-operator", "operator").await;
    let admin_token = seed_user_and_token(state, "u-admin", "admin").await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('vm-media-1', 'n-1', 'vm-media-1', 'u-operator')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");
    sqlx::query(
        "INSERT INTO vm_desired_state \
         (vm_id, desired_generation, desired_status, desired_power_state, target_node_id, \
          cpu_count, memory_bytes, boot_mode) \
         VALUES ('vm-media-1', 5, 'Running', 'Stopped', 'n-1', 2, 2147483648, 'firmware')",
    )
    .execute(&state.pool)
    .await
    .expect("seed desired state");
    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, health_status, observed_power_state) \
         VALUES ('vm-media-1', 5, 'Stopped', 'healthy', 'Stopped')",
    )
    .execute(&state.pool)
    .await
    .expect("seed observed state");
    set_node_capabilities(
        state,
        &[ISO_MEDIA_ATTACH_CAPABILITY, BOOT_ORDER_ORDERING_CAPABILITY],
    )
    .await;
    (owner_token, admin_token)
}

async fn approve_media(state: &AppState, source_path: &str, node_id: Option<&str>) {
    sqlx::query(
        "INSERT INTO images \
         (image_id, display_name, image_type, format, size_bytes, checksum, source_url, os, version, \
          status, node_id, created_at, updated_at) \
         VALUES (?, 'install.iso', 'iso_media', 'raw', NULL, NULL, ?, '', '', 'available', ?, \
                 datetime('now'), datetime('now'))",
    )
    .bind(format!("img-{}", source_path.replace('/', "-")))
    .bind(source_path)
    .bind(node_id)
    .execute(&state.pool)
    .await
    .expect("approve media");
}

async fn seed_attached_media(state: &AppState, attachment_id: &str) {
    sqlx::query(
        "INSERT INTO vm_media_desired_state (vm_id, attachment_id, source_path, desired_status) \
         VALUES ('vm-media-1', ?, ?, 'Attached')",
    )
    .bind(attachment_id)
    .bind(MEDIA_PATH)
    .execute(&state.pool)
    .await
    .expect("seed media attachment");
}

async fn seed_boot_order(state: &AppState, order: &[String]) {
    let encoded = serde_json::to_string(order).unwrap();
    sqlx::query("UPDATE vm_desired_state SET boot_order_json = ? WHERE vm_id = 'vm-media-1'")
        .bind(encoded)
        .execute(&state.pool)
        .await
        .expect("seed boot order");
}

async fn seed_attached_volume(state: &AppState, volume_id: &str) {
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, owner_id, capacity_bytes, updated_at) \
         VALUES (?, 'n-1', ?, 'u-operator', 1073741824, datetime('now'))",
    )
    .bind(volume_id)
    .bind(volume_id)
    .execute(&state.pool)
    .await
    .expect("seed volume");
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, requested_by, attached_vm_id) \
         VALUES (?, 1, 'Active', 'u-operator', 'vm-media-1')",
    )
    .bind(volume_id)
    .execute(&state.pool)
    .await
    .expect("seed attached volume");
}

async fn seed_nic_collision(state: &AppState, nic_id: &str) {
    sqlx::query(
        "INSERT OR IGNORE INTO networks (network_id, node_id, display_name) \
         VALUES ('net-1', 'n-1', 'net-1')",
    )
    .execute(&state.pool)
    .await
    .expect("seed network");
    sqlx::query(
        "INSERT INTO vm_nic_desired_state (nic_id, vm_id, network_id, mac_address, ip_address) \
         VALUES (?, 'vm-media-1', 'net-1', '02:00:00:00:00:01', '10.0.0.2')",
    )
    .bind(nic_id)
    .execute(&state.pool)
    .await
    .expect("seed nic");
}

async fn post_json(
    state: AppState,
    path: &str,
    token: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state);
    let mut builder = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let req = builder
        .body(Body::from(body.to_string()))
        .expect("request builds");
    let resp = app.oneshot(req).await.expect("router responds");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body readable");
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, body)
}

#[tokio::test]
async fn iso_media_registration_is_admin_only_validates_paths_and_stays_out_of_image_catalog() {
    let mutations = Arc::new(RecordingMutations::new());
    let state = build_state(mutations.clone()).await;
    let (owner_token, admin_token) = seed_environment(&state).await;
    let viewer_token = seed_user_and_token(&state, "u-viewer", "viewer").await;

    let body = json!({"source_path": MEDIA_PATH, "node_id": "n-1"});
    for (token, expected, label) in [
        (None, StatusCode::UNAUTHORIZED, "anonymous"),
        (Some(viewer_token.as_str()), StatusCode::FORBIDDEN, "viewer"),
        (
            Some(owner_token.as_str()),
            StatusCode::FORBIDDEN,
            "operator",
        ),
    ] {
        let (status, response) = post_json(
            state.clone(),
            "/v1/images/iso-media/register",
            token,
            body.clone(),
        )
        .await;
        assert_eq!(status, expected, "{label}: {response}");
    }
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM images WHERE image_type = 'iso_media'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(count, 0, "unauthorized registration must not insert rows");

    for (invalid, expected_fragment) in [
        (json!({"source_path": "relative.iso"}), "source_path"),
        (json!({"source_path": "/srv/media/../etc/passwd"}), ".."),
        (json!({"source_path": "/srv/media/a\u{0}b.iso"}), "NUL"),
        (json!({"source_path": "/srv/media/a\nb.iso"}), "control"),
        (json!({"source_path": "https://example.com/a.iso"}), "URL"),
        (json!({"source_path": "/srv/media/a\\b.iso"}), "backslash"),
        (
            json!({"source_path": MEDIA_PATH, "read_only": false}),
            "read_only=false",
        ),
        (
            json!({"source_path": MEDIA_PATH, "image_type": "qcow2"}),
            "raw",
        ),
        (
            json!({"source_path": MEDIA_PATH, "node_id": "missing-node"}),
            "node_id",
        ),
    ] {
        let (status, response) = post_json(
            state.clone(),
            "/v1/images/iso-media/register",
            Some(&admin_token),
            invalid.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}: {response}");
        assert!(
            response["message"]
                .as_str()
                .unwrap_or_default()
                .contains(expected_fragment),
            "{invalid}: rejection must mention {expected_fragment}: {response}"
        );
    }
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM images WHERE image_type = 'iso_media'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(count, 0, "invalid registration must not insert rows");

    let (status, response) = post_json(
        state.clone(),
        "/v1/images/iso-media/register",
        Some(&admin_token),
        body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["image_type"], "iso_media");
    assert_eq!(response["format"], "raw");
    assert_eq!(response["source_path"], MEDIA_PATH);
    assert_eq!(response["source_url"], MEDIA_PATH);
    assert_eq!(response["status"], "available");
    assert_eq!(response["node_id"], "n-1");
    assert_eq!(response["read_only"], true);
    let image_id = response["image_id"].as_str().expect("image_id").to_string();

    let payload: String = sqlx::query_scalar("SELECT payload FROM audit_outbox")
        .fetch_one(&state.pool)
        .await
        .expect("audit outbox row");
    let payload: Value = serde_json::from_str(&payload).expect("audit payload JSON");
    assert_eq!(payload["action"], "image.iso_media_register");
    assert_eq!(payload["method"], "POST");
    assert_eq!(payload["path"], "/v1/images/iso-media/register");
    assert_eq!(payload["resource_kind"], "image");
    assert_eq!(payload["resource_id"], image_id.as_str());
    let audit_log_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_log WHERE path = '/v1/images/iso-media/register' \
         AND outcome = 'success'",
    )
    .fetch_one(&state.pool)
    .await
    .expect("audit log count");
    assert_eq!(
        audit_log_rows, 0,
        "adopted handler leaves dispatch to outbox"
    );

    let (status, response) = post_json(
        state.clone(),
        "/v1/images/iso-media/register",
        Some(&admin_token),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");

    let (status, images) = post_json(
        state.clone(),
        "/v1/images",
        Some(&owner_token),
        json!({"page": 1, "page_size": 50}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{images}");
    assert_eq!(images["page"]["total_items"], 0);
    assert_eq!(images["items"].as_array().map(Vec::len), Some(0));
    assert!(mutations.calls().is_empty());
}

#[tokio::test]
async fn iso_media_attach_detach_and_boot_order_enforce_auth_capability_and_stopped_state() {
    let mutations = Arc::new(RecordingMutations::new());
    let state = build_state(mutations.clone()).await;
    let (owner_token, admin_token) = seed_environment(&state).await;
    let viewer_token = seed_user_and_token(&state, "u-viewer", "viewer").await;
    let other_token = seed_user_and_token(&state, "u-other", "operator").await;
    approve_media(&state, MEDIA_PATH, None).await;

    let attach_body = json!({
        "vm_id": "vm-media-1",
        "attachment_id": "media-a",
        "source_path": MEDIA_PATH,
        "expected_generation": 5,
    });

    // Missing capability refuses with typed FEATURE_UNAVAILABLE before side
    // effects (and before replay/stopped checks).
    set_node_capabilities(&state, &[]).await;
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/iso-media/attach",
        Some(&owner_token),
        attach_body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{response}");
    assert_eq!(response["code"], "FEATURE_UNAVAILABLE");
    assert!(mutations.calls().is_empty());

    set_node_capabilities(&state, &[ISO_MEDIA_ATTACH_CAPABILITY]).await;
    for (token, expected, label) in [
        (None, StatusCode::UNAUTHORIZED, "anonymous"),
        (Some(viewer_token.as_str()), StatusCode::FORBIDDEN, "viewer"),
        (
            Some(other_token.as_str()),
            StatusCode::FORBIDDEN,
            "non-owner operator",
        ),
    ] {
        let (status, response) = post_json(
            state.clone(),
            "/v1/vms/iso-media/attach",
            token,
            attach_body.clone(),
        )
        .await;
        assert_eq!(status, expected, "{label}: {response}");
    }
    assert!(mutations.calls().is_empty());

    // read_only=false is rejected before dispatch.
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/iso-media/attach",
        Some(&owner_token),
        json!({
            "vm_id": "vm-media-1",
            "source_path": MEDIA_PATH,
            "read_only": false
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    assert!(response["message"]
        .as_str()
        .unwrap_or_default()
        .contains("read_only=false"));
    assert!(mutations.calls().is_empty());

    // Unapproved media path is refused before dispatch.
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/iso-media/attach",
        Some(&owner_token),
        json!({
            "vm_id": "vm-media-1",
            "attachment_id": "media-a",
            "source_path": "/srv/chv-media/other.iso"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert!(response["message"]
        .as_str()
        .unwrap_or_default()
        .contains("not registered/approved"));
    assert!(mutations.calls().is_empty());

    // Running desired state refuses with VM_NOT_STOPPED.
    sqlx::query(
        "UPDATE vm_desired_state SET desired_power_state = 'Running' WHERE vm_id = 'vm-media-1'",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/iso-media/attach",
        Some(&owner_token),
        attach_body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert_eq!(response["code"], "VM_NOT_STOPPED");
    sqlx::query(
        "UPDATE vm_desired_state SET desired_power_state = 'Stopped' WHERE vm_id = 'vm-media-1'",
    )
    .execute(&state.pool)
    .await
    .unwrap();

    // Running observed state refuses even when desired is Stopped.
    sqlx::query(
        "UPDATE vm_observed_state SET observed_power_state = 'Running' WHERE vm_id = 'vm-media-1'",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/iso-media/attach",
        Some(&owner_token),
        attach_body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert_eq!(response["code"], "VM_NOT_STOPPED");
    sqlx::query(
        "UPDATE vm_observed_state SET observed_power_state = 'Stopped' WHERE vm_id = 'vm-media-1'",
    )
    .execute(&state.pool)
    .await
    .unwrap();

    // Stale expected_generation conflicts with no dispatch.
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/iso-media/attach",
        Some(&owner_token),
        json!({
            "vm_id": "vm-media-1",
            "attachment_id": "media-a",
            "source_path": MEDIA_PATH,
            "expected_generation": 4
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert!(response["message"]
        .as_str()
        .unwrap_or_default()
        .contains("stale generation"));
    assert!(mutations.calls().is_empty());

    // Explicit zero, negative, overflowing, or non-integer expected_generation
    // is a typed BAD_REQUEST on every media/boot-order route before dispatch.
    for (label, path, body) in [
        (
            "attach zero",
            "/v1/vms/iso-media/attach",
            json!({
                "vm_id": "vm-media-1",
                "attachment_id": "media-a",
                "source_path": MEDIA_PATH,
                "expected_generation": 0
            }),
        ),
        (
            "attach negative",
            "/v1/vms/iso-media/attach",
            json!({
                "vm_id": "vm-media-1",
                "attachment_id": "media-a",
                "source_path": MEDIA_PATH,
                "expected_generation": -1
            }),
        ),
        (
            "attach string",
            "/v1/vms/iso-media/attach",
            json!({
                "vm_id": "vm-media-1",
                "attachment_id": "media-a",
                "source_path": MEDIA_PATH,
                "expected_generation": "5"
            }),
        ),
        (
            "attach overflow",
            "/v1/vms/iso-media/attach",
            json!({
                "vm_id": "vm-media-1",
                "attachment_id": "media-a",
                "source_path": MEDIA_PATH,
                "expected_generation": u64::MAX
            }),
        ),
        (
            "detach zero",
            "/v1/vms/iso-media/detach",
            json!({
                "vm_id": "vm-media-1",
                "attachment_id": "media-a",
                "expected_generation": 0
            }),
        ),
        (
            "boot-order zero",
            "/v1/vms/boot-order",
            json!({
                "vm_id": "vm-media-1",
                "ordered_attachment_ids": [],
                "expected_generation": 0
            }),
        ),
    ] {
        let (status, response) = post_json(state.clone(), path, Some(&owner_token), body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {response}");
        assert!(mutations.calls().is_empty(), "{label}");
    }

    // Attachment id must be unique across storage/network/media namespaces.
    seed_nic_collision(&state, "nic-collision").await;
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/iso-media/attach",
        Some(&owner_token),
        json!({
            "vm_id": "vm-media-1",
            "attachment_id": "nic-collision",
            "source_path": MEDIA_PATH
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert!(response["message"]
        .as_str()
        .unwrap_or_default()
        .contains("network attachment"));
    assert!(mutations.calls().is_empty());

    // Owner attach succeeds; response truthfully reports read-only next-boot
    // semantics and records the audit action.
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/iso-media/attach",
        Some(&owner_token),
        json!({
            "vm_id": "vm-media-1",
            "attachment_id": "media-a",
            "source_path": MEDIA_PATH,
            "expected_generation": 5,
            "operation_id": "op-iso-1",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["accepted"], true);
    assert_eq!(response["attachment_id"], "media-a");
    assert_eq!(response["read_only"], true);
    assert_eq!(response["source_path"], MEDIA_PATH);
    assert_eq!(response["stopped_vm_required"], true);
    assert!(response["semantics"]
        .as_str()
        .unwrap_or_default()
        .contains("next-boot"));
    assert_eq!(
        mutations.calls(),
        vec![format!(
            "attach_iso_media:vm-media-1:media-a:{MEDIA_PATH}:gen=Some(5):op=Some(\"op-iso-1\"):by=u-operator:audit=true"
        )]
    );
    let audit_rows = sqlx::query_as::<_, (String, Option<String>, Option<String>)>(
        "SELECT action, resource_kind, resource_id FROM audit_log \
         WHERE path = '/v1/vms/iso-media/attach' AND outcome = 'success'",
    )
    .fetch_all(&state.pool)
    .await
    .unwrap();
    assert_eq!(
        audit_rows,
        vec![(
            "vm.iso_media_attach".to_string(),
            Some("vm".to_string()),
            Some("vm-media-1".to_string())
        )]
    );
    mutations.calls.lock().unwrap().clear();

    // Explicit replay skips stopped/generation/media checks but still must
    // carry the capability and dispatch the recorded operation id.
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, requested_by) \
         VALUES ('op-iso-1', 'request:op-iso-1', 'vm', 'vm-media-1', 'AttachIsoMedia', 'Accepted', 'u-operator')",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE vm_desired_state SET desired_power_state = 'Running' WHERE vm_id = 'vm-media-1'",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/iso-media/attach",
        Some(&owner_token),
        json!({
            "vm_id": "vm-media-1",
            "attachment_id": "media-a",
            "source_path": MEDIA_PATH,
            "operation_id": "op-iso-1"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(mutations.calls().len(), 1);
    assert!(mutations.calls()[0].contains("op=Some(\"op-iso-1\")"));
    mutations.calls.lock().unwrap().clear();

    // Replaying the same explicit operation id with a changed observed
    // generation is a conflict before dispatch; exact repeated generation is
    // still accepted. The first replay operation above was journaled with no
    // recorded expected_generation, so any explicit generation mismatches.
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/iso-media/attach",
        Some(&owner_token),
        json!({
            "vm_id": "vm-media-1",
            "attachment_id": "media-a",
            "source_path": MEDIA_PATH,
            "expected_generation": 5,
            "operation_id": "op-iso-1"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert!(mutations.calls().is_empty());

    sqlx::query("UPDATE operations SET expected_generation = 5 WHERE operation_id = 'op-iso-1'")
        .execute(&state.pool)
        .await
        .unwrap();
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/iso-media/attach",
        Some(&owner_token),
        json!({
            "vm_id": "vm-media-1",
            "attachment_id": "media-a",
            "source_path": MEDIA_PATH,
            "expected_generation": 5,
            "operation_id": "op-iso-1"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(mutations.calls().len(), 1);
    assert!(mutations.calls()[0].contains("gen=Some(5)"));
    mutations.calls.lock().unwrap().clear();

    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/iso-media/attach",
        Some(&owner_token),
        json!({
            "vm_id": "vm-media-1",
            "attachment_id": "media-a",
            "source_path": MEDIA_PATH,
            "expected_generation": 6,
            "operation_id": "op-iso-1"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert!(mutations.calls().is_empty());

    sqlx::query(
        "UPDATE vm_desired_state SET desired_power_state = 'Stopped' WHERE vm_id = 'vm-media-1'",
    )
    .execute(&state.pool)
    .await
    .unwrap();

    // Same operation id used for a different operation type is a conflict.
    set_node_capabilities(
        &state,
        &[ISO_MEDIA_ATTACH_CAPABILITY, BOOT_ORDER_ORDERING_CAPABILITY],
    )
    .await;
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/boot-order",
        Some(&owner_token),
        json!({
            "vm_id": "vm-media-1",
            "ordered_attachment_ids": [],
            "operation_id": "op-iso-1"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert!(mutations.calls().is_empty());

    // UpdateBootOrder explicit replay also compares the recorded generation:
    // exact replay succeeds, changed generation conflicts without dispatch.
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
          expected_generation, requested_by) \
         VALUES ('op-boot-replay', 'request:op-boot-replay', 'vm', 'vm-media-1', \
                 'UpdateBootOrder', 'Accepted', 5, 'u-operator')",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/boot-order",
        Some(&owner_token),
        json!({
            "vm_id": "vm-media-1",
            "ordered_attachment_ids": [],
            "expected_generation": 5,
            "operation_id": "op-boot-replay"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(mutations.calls().len(), 1);
    assert!(mutations.calls()[0].contains("gen=Some(5)"));
    mutations.calls.lock().unwrap().clear();
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/boot-order",
        Some(&owner_token),
        json!({
            "vm_id": "vm-media-1",
            "ordered_attachment_ids": [],
            "expected_generation": 4,
            "operation_id": "op-boot-replay"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert!(mutations.calls().is_empty());

    // Detach while boot-order references the media is refused.
    seed_attached_media(&state, "media-a").await;
    seed_boot_order(&state, &["media-a".to_string()]).await;
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/iso-media/detach",
        Some(&owner_token),
        json!({"vm_id": "vm-media-1", "attachment_id": "media-a"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    assert!(response["message"]
        .as_str()
        .unwrap_or_default()
        .contains("boot_order"));
    assert!(mutations.calls().is_empty());

    // Clear the boot-order reference, then an administrator may detach;
    // semantics truthfully state the host file is preserved and there is no
    // guest eject.
    seed_boot_order(&state, &[]).await;
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/iso-media/detach",
        Some(&admin_token),
        json!({"vm_id": "vm-media-1", "attachment_id": "media-a"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert!(response["semantics"]
        .as_str()
        .unwrap_or_default()
        .contains("next-boot"));
    let detach_call = mutations.calls().pop().unwrap();
    assert!(detach_call.starts_with("detach_iso_media:vm-media-1:media-a:"));
    assert!(detach_call.contains("by=u-admin"));
    mutations.calls.lock().unwrap().clear();

    // Fresh detach of a non-existent media attachment refuses typed
    // BadRequest before dispatch, matching Core/CP contract.
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/iso-media/detach",
        Some(&admin_token),
        json!({"vm_id": "vm-media-1", "attachment_id": "media-missing"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    assert!(response["message"]
        .as_str()
        .unwrap_or_default()
        .contains("not attached"));
    assert!(mutations.calls().is_empty());

    // Explicit replay of an already-journaled detach still reaches the
    // mutation adapter even though the attachment is absent.
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, requested_by) \
         VALUES ('op-detach-replay', 'request:op-detach-replay', 'vm', 'vm-media-1', \
                 'DetachIsoMedia', 'Accepted', 'u-admin')",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/iso-media/detach",
        Some(&admin_token),
        json!({
            "vm_id": "vm-media-1",
            "attachment_id": "media-missing",
            "operation_id": "op-detach-replay"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let replay_call = mutations.calls().pop().unwrap();
    assert!(replay_call.contains("op=Some(\"op-detach-replay\")"));
    mutations.calls.lock().unwrap().clear();

    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/iso-media/detach",
        Some(&admin_token),
        json!({
            "vm_id": "vm-media-1",
            "attachment_id": "media-missing",
            "expected_generation": 5,
            "operation_id": "op-detach-replay"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert!(mutations.calls().is_empty());
}

async fn seed_attached_online_volume(state: &AppState, volume_id: &str, attachment_id: &str) {
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, owner_id, capacity_bytes, updated_at) \
         VALUES (?, 'n-1', ?, 'u-operator', 1073741824, datetime('now'))",
    )
    .bind(volume_id)
    .bind(volume_id)
    .execute(&state.pool)
    .await
    .expect("seed online volume");
    let operation_id = format!("op-attach-{attachment_id}");
    let correlation = format!(
        "vm=vm-media-1:attach-online=true;attachment_id={attachment_id};attach-authority=core-managed:prev="
    );
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, correlation_id) \
         VALUES (?, ?, 'volume', ?, 'AttachVolume', 'Accepted', ?)",
    )
    .bind(&operation_id)
    .bind(format!("key-{operation_id}"))
    .bind(volume_id)
    .bind(correlation)
    .execute(&state.pool)
    .await
    .expect("seed online attach operation");
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, requested_by, attached_vm_id, \
          attachment_operation_id) \
         VALUES (?, 1, 'Active', 'u-operator', 'vm-media-1', ?)",
    )
    .bind(volume_id)
    .bind(operation_id)
    .execute(&state.pool)
    .await
    .expect("seed attached online volume");
}

#[tokio::test]
async fn boot_order_and_media_collision_use_explicit_online_storage_attachment_id() {
    let mutations = Arc::new(RecordingMutations::new());
    let state = build_state(mutations.clone()).await;
    let (owner_token, _admin_token) = seed_environment(&state).await;
    approve_media(&state, MEDIA_PATH, None).await;
    seed_attached_online_volume(&state, "vol-online", "disk-online").await;

    // Explicit online attachment id is eligible for boot order.
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/boot-order",
        Some(&owner_token),
        json!({
            "vm_id": "vm-media-1",
            "ordered_attachment_ids": ["disk-online"]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["boot_order"], json!(["disk-online"]));
    assert_eq!(mutations.calls().len(), 1);
    mutations.calls.lock().unwrap().clear();

    // Backing volume id is not eligible when an explicit online attachment
    // id is recorded.
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/boot-order",
        Some(&owner_token),
        json!({
            "vm_id": "vm-media-1",
            "ordered_attachment_ids": ["vol-online"]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    assert!(mutations.calls().is_empty());

    // ISO media collision rejection checks the explicit attachment id.
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/iso-media/attach",
        Some(&owner_token),
        json!({
            "vm_id": "vm-media-1",
            "attachment_id": "disk-online",
            "source_path": MEDIA_PATH
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert!(response["message"]
        .as_str()
        .unwrap_or_default()
        .contains("storage attachment"));
    assert!(mutations.calls().is_empty());

    // Malformed/dangling storage attachment operation pointers fail closed.
    sqlx::query(
        "UPDATE volume_desired_state SET attachment_operation_id = 'op-missing-online' \
         WHERE volume_id = 'vol-online'",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/boot-order",
        Some(&owner_token),
        json!({
            "vm_id": "vm-media-1",
            "ordered_attachment_ids": ["disk-online"]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{response}");
    assert!(mutations.calls().is_empty());
}

#[tokio::test]
async fn boot_order_accepts_only_attached_storage_or_media_and_refuses_direct_kernel() {
    let mutations = Arc::new(RecordingMutations::new());
    let state = build_state(mutations.clone()).await;
    let (owner_token, _admin_token) = seed_environment(&state).await;
    seed_attached_volume(&state, "vol-root").await;
    seed_attached_media(&state, "media-a").await;
    seed_nic_collision(&state, "nic-boot").await;

    // Network/PXE ids are ineligible; unknown ids are refused.
    for order in [
        json!(["nic-boot"]),
        json!(["vol-root", "missing"]),
        json!(["vol-root", "vol-root"]),
    ] {
        let (status, response) = post_json(
            state.clone(),
            "/v1/vms/boot-order",
            Some(&owner_token),
            json!({"vm_id": "vm-media-1", "ordered_attachment_ids": order}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{order}: {response}");
    }
    assert!(mutations.calls().is_empty());

    // Direct-kernel boot refuses a non-empty boot order with a typed error.
    sqlx::query(
        "UPDATE vm_desired_state SET boot_mode = 'direct_kernel' WHERE vm_id = 'vm-media-1'",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/boot-order",
        Some(&owner_token),
        json!({
            "vm_id": "vm-media-1",
            "ordered_attachment_ids": ["vol-root", "media-a"]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert_eq!(response["code"], "BOOT_ORDER_REQUIRES_FIRMWARE");
    assert!(mutations.calls().is_empty());

    // Empty order (clear) is allowed even on direct-kernel boot.
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/boot-order",
        Some(&owner_token),
        json!({"vm_id": "vm-media-1", "ordered_attachment_ids": []}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["ordered_attachment_ids"], json!([]));
    assert_eq!(response["firmware_dependent"], true);
    assert_eq!(mutations.calls().len(), 1);
    mutations.calls.lock().unwrap().clear();

    // Restore firmware mode and accept a storage+media order in one mutation.
    sqlx::query("UPDATE vm_desired_state SET boot_mode = 'firmware' WHERE vm_id = 'vm-media-1'")
        .execute(&state.pool)
        .await
        .unwrap();
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/boot-order",
        Some(&owner_token),
        json!({
            "vm_id": "vm-media-1",
            "ordered_attachment_ids": ["vol-root", "media-a"],
            "expected_generation": 5
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["boot_order"], json!(["vol-root", "media-a"]));
    assert_eq!(
        response["ordered_attachment_ids"],
        json!(["vol-root", "media-a"])
    );
    assert_eq!(response["firmware_dependent"], true);
    assert!(response["semantics"]
        .as_str()
        .unwrap_or_default()
        .contains("next-boot"));
    assert_eq!(
        mutations.calls(),
        vec![
            "update_boot_order:vm-media-1:[\"vol-root\", \"media-a\"]:gen=Some(5):op=None:by=u-operator:audit=true"
                .to_string()
        ]
    );

    // Mutations still require the boot-order capability token.
    set_node_capabilities(&state, &[ISO_MEDIA_ATTACH_CAPABILITY]).await;
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/boot-order",
        Some(&owner_token),
        json!({"vm_id": "vm-media-1", "ordered_attachment_ids": []}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{response}");
    assert_eq!(response["code"], "FEATURE_UNAVAILABLE");
    assert_eq!(mutations.calls().len(), 1);
}

#[tokio::test]
async fn media_and_boot_detail_fields_are_additive_and_omitted_when_absent() {
    let mutations = Arc::new(RecordingMutations::new());
    let state = build_state(mutations.clone()).await;
    let (owner_token, _admin_token) = seed_environment(&state).await;

    // Remove capability advertisement and all media/boot state: pre-#1213
    // payload fields must not appear.
    set_node_capabilities(&state, &[]).await;
    let (status, detail) = post_json(
        state.clone(),
        "/v1/vms/get",
        Some(&owner_token),
        json!({"vm_id": "vm-media-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let summary = detail["summary"].as_object().expect("summary object");
    assert!(!summary.contains_key("media_attachments"));
    assert!(!summary.contains_key("boot_order"));
    assert!(!summary.contains_key("media_boot_gate"));

    // With capabilities advertised the gate is present and truthful.
    set_node_capabilities(
        &state,
        &[ISO_MEDIA_ATTACH_CAPABILITY, BOOT_ORDER_ORDERING_CAPABILITY],
    )
    .await;
    let (status, detail) = post_json(
        state.clone(),
        "/v1/vms/get",
        Some(&owner_token),
        json!({"vm_id": "vm-media-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(
        detail["summary"]["media_boot_gate"],
        json!({
            "iso_media_attach_capability": true,
            "boot_order_ordering_capability": true,
            "stopped": true,
            "boot_mode": "firmware",
            "firmware_boot": true,
            "direct_kernel_boot": false,
            "iso_media_attach_supported": true,
            "boot_order_supported": true,
        })
    );

    // Stored media/boot rows are projected read-only with no host delete.
    seed_attached_media(&state, "media-a").await;
    seed_boot_order(&state, &["media-a".to_string()]).await;
    let (status, detail) = post_json(
        state.clone(),
        "/v1/vms/get",
        Some(&owner_token),
        json!({"vm_id": "vm-media-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(
        detail["summary"]["media_attachments"],
        json!([{
            "attachment_id": "media-a",
            "source_path": MEDIA_PATH,
            "desired_status": "Attached",
            "read_only": true,
        }])
    );
    assert_eq!(detail["summary"]["boot_order"], json!(["media-a"]));

    // Running state and direct-kernel mode flip the gate conservatively.
    let digest = format!("sha256:{}", "a".repeat(64));
    sqlx::query(
        "UPDATE vm_desired_state SET desired_power_state = 'Running', \
         boot_contract_version = 1, boot_v1_mode = 'direct_kernel', boot_ref_digest = ?, \
         boot_cmdline = 'console=hvc0 root=/dev/vda1 rw', boot_kernel_release = NULL, \
         boot_ref_size_bytes = NULL, boot_ref_media_type = NULL, boot_ref_architecture = NULL \
         WHERE vm_id = 'vm-media-1'",
    )
    .bind(&digest)
    .execute(&state.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE vm_observed_state SET observed_power_state = 'Running' WHERE vm_id = 'vm-media-1'",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    let (status, detail) = post_json(
        state.clone(),
        "/v1/vms/get",
        Some(&owner_token),
        json!({"vm_id": "vm-media-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["summary"]["media_boot_gate"]["stopped"], false);
    assert_eq!(
        detail["summary"]["media_boot_gate"]["direct_kernel_boot"],
        true
    );
    assert_eq!(
        detail["summary"]["media_boot_gate"]["iso_media_attach_supported"],
        false
    );
    assert_eq!(
        detail["summary"]["media_boot_gate"]["boot_order_supported"],
        false
    );
}

#[tokio::test]
async fn media_mutation_adapter_errors_pass_through_typed() {
    let mutations = Arc::new(RecordingMutations::new());
    let state = build_state(mutations.clone()).await;
    let (owner_token, _admin_token) = seed_environment(&state).await;
    approve_media(&state, MEDIA_PATH, None).await;

    mutations.set_outcome(StubOutcome::FeatureUnavailable);
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/iso-media/attach",
        Some(&owner_token),
        json!({
            "vm_id": "vm-media-1",
            "attachment_id": "media-a",
            "source_path": MEDIA_PATH
        }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{response}");
    assert_eq!(response["code"], "FEATURE_UNAVAILABLE");

    mutations.set_outcome(StubOutcome::Conflict);
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/iso-media/attach",
        Some(&owner_token),
        json!({
            "vm_id": "vm-media-1",
            "attachment_id": "media-a",
            "source_path": MEDIA_PATH
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert_eq!(response["code"], "CONFLICT");
}

#[tokio::test]
async fn media_boot_explicit_replay_legacy_correlation_fallback_fails_closed() {
    let mutations = Arc::new(RecordingMutations::new());
    let state = build_state(mutations.clone()).await;
    let (owner_token, _admin_token) = seed_environment(&state).await;
    approve_media(&state, MEDIA_PATH, None).await;

    let legacy_correlation = r#"{"attachment_id":"media-a","revert":{"media":{"vm_id":"vm-media-1","attachment_id":"media-a","prior":null,"expected":null}},"expected_generation":7}"#;
    let cases = [
        (
            "AttachIsoMedia",
            "/v1/vms/iso-media/attach",
            json!({
                "vm_id": "vm-media-1",
                "attachment_id": "media-a",
                "source_path": MEDIA_PATH
            }),
            "attach_iso_media:",
        ),
        (
            "DetachIsoMedia",
            "/v1/vms/iso-media/detach",
            json!({
                "vm_id": "vm-media-1",
                "attachment_id": "media-a"
            }),
            "detach_iso_media:",
        ),
        (
            "UpdateBootOrder",
            "/v1/vms/boot-order",
            json!({
                "vm_id": "vm-media-1",
                "ordered_attachment_ids": []
            }),
            "update_boot_order:",
        ),
    ];

    for (index, (operation_type, path, base_body, call_prefix)) in cases.into_iter().enumerate() {
        let operation_id = format!("op-legacy-route-{index}");
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              expected_generation, correlation_id, requested_by) \
             VALUES (?, ?, 'vm', 'vm-media-1', ?, 'Accepted', NULL, ?, 'u-operator')",
        )
        .bind(&operation_id)
        .bind(format!("request:{operation_id}"))
        .bind(operation_type)
        .bind(legacy_correlation)
        .execute(&state.pool)
        .await
        .expect("seed legacy parent operation");

        // Exact replay of the correlation's expected_generation 7 succeeds.
        let mut exact = base_body.clone();
        exact["operation_id"] = json!(operation_id);
        exact["expected_generation"] = json!(7);
        let (status, response) =
            post_json(state.clone(), path, Some(&owner_token), exact.clone()).await;
        assert_eq!(status, StatusCode::OK, "{operation_type}: {response}");
        assert_eq!(mutations.calls().len(), 1, "{operation_type}");
        assert!(mutations.calls()[0].starts_with(call_prefix));
        assert!(mutations.calls()[0].contains("gen=Some(7)"));
        mutations.calls.lock().unwrap().clear();

        // Changed generation conflicts before dispatch.
        let mut changed = exact.clone();
        changed["expected_generation"] = json!(8);
        let (status, response) = post_json(state.clone(), path, Some(&owner_token), changed).await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "{operation_type} changed: {response}"
        );
        assert!(mutations.calls().is_empty(), "{operation_type}");

        // Absent request observation conflicts with the legacy 7 as well.
        let mut absent = base_body.clone();
        absent["operation_id"] = json!(operation_id);
        let (status, response) = post_json(state.clone(), path, Some(&owner_token), absent).await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "{operation_type} absent: {response}"
        );
        assert!(mutations.calls().is_empty(), "{operation_type}");

        let row: (Option<i64>, Option<String>) = sqlx::query_as(
            "SELECT expected_generation, correlation_id FROM operations WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(&state.pool)
        .await
        .unwrap();
        assert_eq!(
            row,
            (None, Some(legacy_correlation.to_string())),
            "{operation_type} row must not be backfilled or mutated"
        );

        // Malformed legacy correlation fails closed as Conflict, not Internal.
        let malformed_id = format!("op-legacy-route-malformed-{index}");
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              expected_generation, correlation_id, requested_by) \
             VALUES (?, ?, 'vm', 'vm-media-1', ?, 'Accepted', NULL, 'not-json', 'u-operator')",
        )
        .bind(&malformed_id)
        .bind(format!("request:{malformed_id}"))
        .bind(operation_type)
        .execute(&state.pool)
        .await
        .expect("seed malformed legacy operation");
        let mut malformed = base_body.clone();
        malformed["operation_id"] = json!(malformed_id);
        malformed["expected_generation"] = json!(7);
        let (status, response) =
            post_json(state.clone(), path, Some(&owner_token), malformed).await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "{operation_type} malformed: {response}"
        );
        assert!(mutations.calls().is_empty(), "{operation_type}");

        // Legacy rows with NULL expected_generation and NULL correlation still
        // match absent/None requests.
        let none_id = format!("op-legacy-route-none-{index}");
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              expected_generation, correlation_id, requested_by) \
             VALUES (?, ?, 'vm', 'vm-media-1', ?, 'Accepted', NULL, NULL, 'u-operator')",
        )
        .bind(&none_id)
        .bind(format!("request:{none_id}"))
        .bind(operation_type)
        .execute(&state.pool)
        .await
        .expect("seed legacy no-correlation operation");
        let mut none_body = base_body.clone();
        none_body["operation_id"] = json!(none_id);
        let (status, response) =
            post_json(state.clone(), path, Some(&owner_token), none_body).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{operation_type} legacy none: {response}"
        );
        assert_eq!(mutations.calls().len(), 1, "{operation_type}");
        assert!(mutations.calls()[0].starts_with(call_prefix));
        assert!(mutations.calls()[0].contains("gen=None"));
        mutations.calls.lock().unwrap().clear();
    }

    // New rows with a populated expected_generation keep exact column
    // matching even if the correlation JSON carries a different value.
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
          expected_generation, correlation_id, requested_by) \
         VALUES ('op-new-column', 'request:op-new-column', 'vm', 'vm-media-1', \
                 'UpdateBootOrder', 'Accepted', 5, ?, 'u-operator')",
    )
    .bind(legacy_correlation)
    .execute(&state.pool)
    .await
    .expect("seed populated-column row");
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/boot-order",
        Some(&owner_token),
        json!({
            "vm_id": "vm-media-1",
            "ordered_attachment_ids": [],
            "expected_generation": 5,
            "operation_id": "op-new-column"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(mutations.calls().len(), 1);
    assert!(mutations.calls()[0].contains("gen=Some(5)"));
    mutations.calls.lock().unwrap().clear();
    let (status, response) = post_json(
        state.clone(),
        "/v1/vms/boot-order",
        Some(&owner_token),
        json!({
            "vm_id": "vm-media-1",
            "ordered_attachment_ids": [],
            "expected_generation": 7,
            "operation_id": "op-new-column"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert!(mutations.calls().is_empty());
}

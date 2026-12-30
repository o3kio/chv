#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! Integration tests for the G5 (prompt-06 task 2) BFF payload field:
//! the VM-create payload's optional `vsock_enabled` opt-in for the
//! virtio-vsock monitoring transport.
//!
//! These tests boot the real `bff_router` and pin the accept-time
//! contract:
//!
//! - a payload WITHOUT the field stores 0 — today's behavior
//!   byte-exactly (no device; the opt-in is strictly additive);
//! - a payload with `vsock_enabled: true` persists 1 to
//!   `vm_desired_state.vsock_enabled` (0062), the field the
//!   orchestrator's `build_agent_vm_spec` emits to the agent;
//! - a NON-BOOLEAN value is rejected with HTTP 400 at accept time and
//!   journals nothing (strictly typed — no truthy-string coercion).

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

/// Seed one enrolled, schedulable node so create_vm has a placement target.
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

/// POST /v1/vms/create and return `(status, body)`.
async fn create_vm(state: &AppState, token: &str, body: &str) -> (StatusCode, serde_json::Value) {
    post_with_token(state.clone(), "/v1/vms/create", token, body).await
}

/// Count the rows a create would have journaled across all create tables.
async fn assert_create_journaled_nothing(state: &AppState) {
    for (table, label) in [
        ("vms", "vms"),
        ("vm_desired_state", "vm desired state"),
        ("volumes", "volumes"),
        ("volume_desired_state", "volume desired state"),
        ("operations", "operations"),
    ] {
        let count: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
                .fetch_one(&state.pool)
                .await
                .unwrap();
        assert_eq!(count, 0, "a rejected create must not journal {label}");
    }
}

async fn seed_local_image(
    state: &AppState,
    image_id: &str,
    source_path: &std::path::Path,
    version: &str,
    direct_capable: bool,
) {
    sqlx::query(
        "INSERT INTO images (image_id, display_name, format, source_url, version, checksum, status, boot_direct_kernel_capable) \
         VALUES (?, ?, 'raw', ?, ?, ?, 'available', ?)",
    )
    .bind(image_id)
    .bind(image_id)
    .bind(source_path.to_string_lossy().to_string())
    .bind(version)
    // seed_boot_set records test_digest('a') as source_image_digest, so the
    // seeded image checksum binds to the prepared boot set by default.
    .bind(test_digest('a'))
    .bind(if direct_capable { 1 } else { 0 })
    .execute(&state.pool)
    .await
    .expect("seed image");
}

fn test_digest(ch: char) -> String {
    format!("sha256:{}", ch.to_string().repeat(64))
}

async fn seed_boot_set(
    state: &AppState,
    image_id: &str,
    digest: &str,
    architecture: &str,
    kernel_release: &str,
) {
    sqlx::query(
        "INSERT INTO image_boot_sets \
         (image_id, boot_set_digest, architecture, kernel_release, source_image_digest, kernel_digest, initramfs_digest) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(image_id)
    .bind(digest)
    .bind(architecture)
    .bind(kernel_release)
    .bind(test_digest('a'))
    .bind(test_digest('b'))
    .bind(test_digest('c'))
    .execute(&state.pool)
    .await
    .expect("seed image boot set");
}

#[derive(Debug, sqlx::FromRow)]
struct PersistedBootRow {
    boot_contract_version: Option<i64>,
    boot_v1_mode: Option<String>,
    boot_ref_digest: Option<String>,
    boot_cmdline: Option<String>,
    boot_kernel_release: Option<String>,
    boot_ref_size_bytes: Option<i64>,
    boot_ref_media_type: Option<String>,
    boot_ref_architecture: Option<String>,
}

async fn persisted_boot(state: &AppState, vm_id: &str) -> PersistedBootRow {
    sqlx::query_as::<_, PersistedBootRow>(
        "SELECT boot_contract_version, boot_v1_mode, boot_ref_digest, boot_cmdline, \
                boot_kernel_release, boot_ref_size_bytes, boot_ref_media_type, boot_ref_architecture \
         FROM vm_desired_state WHERE vm_id = ?",
    )
    .bind(vm_id)
    .fetch_one(&state.pool)
    .await
    .expect("persisted boot row")
}

#[tokio::test]
async fn vm_create_omitted_mode_defaults_to_firmware_v1_identity() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let temp = tempfile::tempdir().unwrap();
    let image_path = temp.path().join("image.raw");
    std::fs::write(&image_path, b"image-bytes").unwrap();
    seed_local_image(&state, "img-fw", &image_path, "x86_64", false).await;

    let (status, body) = create_vm(
        &state,
        &token,
        &serde_json::json!({"name": "vm-fw-default", "image_ref": "img-fw"}).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vm create body: {body}");
    let vm_id = body["vm_id"].as_str().expect("vm_id").to_string();
    assert_eq!(body["boot_mode"], "firmware");
    assert!(body["boot_set_digest"].is_null());

    let row = persisted_boot(&state, &vm_id).await;
    assert_eq!(row.boot_contract_version, Some(1));
    assert_eq!(row.boot_v1_mode.as_deref(), Some("firmware"));
    assert_eq!(
        row.boot_ref_digest.as_deref(),
        Some(test_digest('a').as_str()),
        "firmware v1 persists content identity, not host path"
    );
    assert_eq!(row.boot_ref_size_bytes, Some(4194304));
    assert_eq!(
        row.boot_ref_media_type.as_deref(),
        Some("application/vnd.chv.boot.firmware")
    );
    assert_eq!(
        row.boot_ref_architecture.as_deref(),
        Some(std::env::consts::ARCH)
    );
    assert!(row.boot_cmdline.is_none());
    assert!(row.boot_kernel_release.is_none());
    assert!(
        row.boot_ref_digest
            .as_deref()
            .unwrap()
            .starts_with("sha256:"),
        "digest must never be a configured host path"
    );

    let (status, detail) = post_with_token(
        state.clone(),
        "/v1/vms/get",
        &token,
        &serde_json::json!({"vm_id": vm_id}).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail: {detail}");
    let summary = &detail["summary"];
    assert_eq!(summary["boot_mode"], "firmware");
    assert_eq!(summary["boot_contract_version"], 1);
    assert_eq!(summary["firmware_digest"], test_digest('a'));
    assert!(summary["boot_set_digest"].is_null());
    assert!(summary["kernel_release"].is_null());
    assert!(summary["cmdline"].is_null());

    let (status, list) = post_with_token(
        state.clone(),
        "/v1/vms",
        &token,
        &serde_json::json!({"page": 1, "page_size": 10}).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list: {list}");
    let item = &list["items"][0];
    assert_eq!(item["boot_mode"], "firmware");
    assert_eq!(item["firmware_digest"], test_digest('a'));
    assert!(item["boot_set_digest"].is_null());
}

#[tokio::test]
async fn vm_create_explicit_firmware_and_validation_refusals() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;

    // Explicit firmware accepted.
    let (status, body) = create_vm(
        &state,
        &token,
        r#"{"name":"vm-fw","image_ref":"/tmp/x.img","boot_mode":"firmware"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create: {body}");
    assert_eq!(body["boot_mode"], "firmware");
    let vm_id = body["vm_id"].as_str().unwrap();
    assert_eq!(
        persisted_boot(&state, vm_id).await.boot_v1_mode.as_deref(),
        Some("firmware")
    );

    // Unknown mode refused, nothing journaled beyond the existing VM.
    let before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vms")
        .fetch_one(&state.pool)
        .await
        .unwrap();
    for bad in [
        r#"{"name":"vm-unknown","image_ref":"/tmp/x.img","boot_mode":"direct"}"#,
        r#"{"name":"vm-cmd","image_ref":"/tmp/x.img","boot_mode":"firmware","cmdline":"root=/dev/vda1"}"#,
        r#"{"name":"vm-path","image_ref":"/tmp/x.img","kernel_path":"/tmp/kernel"}"#,
        r#"{"name":"vm-ipath","image_ref":"/tmp/x.img","initramfs_path":"/tmp/initramfs"}"#,
        r#"{"name":"vm-fwpath","image_ref":"/tmp/x.img","firmware_path":"/tmp/fw.fd"}"#,
        r#"{"name":"vm-set","image_ref":"/tmp/x.img","boot_mode":"direct_kernel","boot_set_digest":"sha256:deadbeef","cmdline":"root=/dev/vda1"}"#,
    ] {
        let (status, body) = create_vm(&state, &token, bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "payload {bad}: {body}");
    }
    let after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vms")
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(before, after, "invalid boot requests must journal nothing");

    // Unregistered firmware identity refuses fail-closed, never a host path.
    sqlx::query("DELETE FROM boot_firmware_artifacts")
        .execute(&state.pool)
        .await
        .unwrap();
    let (status, body) = create_vm(
        &state,
        &token,
        r#"{"name":"vm-no-fw","image_ref":"/tmp/x.img","boot_mode":"firmware"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "body: {body}");
    assert!(
        format!("{body}").contains("BOOT_ARTIFACT_UNAVAILABLE"),
        "{body}"
    );
    let after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vms")
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(before, after);
}

#[tokio::test]
async fn vm_create_direct_kernel_requires_capable_image_and_verified_boot_set() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let temp = tempfile::tempdir().unwrap();
    let image_path = temp.path().join("image.raw");
    std::fs::write(&image_path, b"image-bytes").unwrap();

    // Unprepared image: direct_kernel refused with typed capability error.
    seed_local_image(&state, "img-incapable", &image_path, "x86_64", false).await;
    let (status, body) = create_vm(
        &state,
        &token,
        &serde_json::json!({
            "name": "vm-dk-no-cap",
            "image_ref": "img-incapable",
            "boot_mode": "direct_kernel",
            "cmdline": "console=hvc0 root=/dev/vda1 rw"
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "body: {body}");
    assert!(
        format!("{body}").contains("BOOT_CAPABILITY_UNSUPPORTED"),
        "{body}"
    );
    assert_create_journaled_nothing(&state).await;

    // Capable image with a verified boot set: succeeds and persists logical identity.
    let digest = test_digest('d');
    seed_local_image(&state, "img-dk", &image_path, "x86_64", true).await;
    seed_boot_set(
        &state,
        "img-dk",
        &digest,
        std::env::consts::ARCH,
        "6.8.0-147-generic",
    )
    .await;
    let (status, body) = create_vm(
        &state,
        &token,
        &serde_json::json!({
            "name": "vm-dk",
            "image_ref": "img-dk",
            "boot_mode": "direct_kernel",
            "cmdline": "console=hvc0 root=/dev/vda1 rw"
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create: {body}");
    assert_eq!(body["boot_mode"], "direct_kernel");
    assert_eq!(body["boot_set_digest"], digest);
    assert_eq!(body["kernel_release"], "6.8.0-147-generic");
    let vm_id = body["vm_id"].as_str().unwrap().to_string();
    let row = persisted_boot(&state, &vm_id).await;
    assert_eq!(row.boot_contract_version, Some(1));
    assert_eq!(row.boot_v1_mode.as_deref(), Some("direct_kernel"));
    assert_eq!(row.boot_ref_digest.as_deref(), Some(digest.as_str()));
    assert_eq!(
        row.boot_cmdline.as_deref(),
        Some("console=hvc0 root=/dev/vda1 rw")
    );
    assert_eq!(
        row.boot_kernel_release.as_deref(),
        Some("6.8.0-147-generic")
    );

    let (status, detail) = post_with_token(
        state.clone(),
        "/v1/vms/get",
        &token,
        &serde_json::json!({"vm_id": vm_id}).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "detail: {detail}");
    let summary = &detail["summary"];
    assert_eq!(summary["boot_mode"], "direct_kernel");
    assert_eq!(summary["boot_set_digest"], digest);
    assert!(summary["firmware_digest"].is_null());
    assert_eq!(summary["kernel_release"], "6.8.0-147-generic");
    assert_eq!(summary["cmdline"], "console=hvc0 root=/dev/vda1 rw");

    // Mismatched architecture refused.
    seed_local_image(&state, "img-arch", &image_path, "aarch64", true).await;
    seed_boot_set(
        &state,
        "img-arch",
        &test_digest('e'),
        "aarch64",
        "6.8.0-arch",
    )
    .await;
    let (status, body) = create_vm(
        &state,
        &token,
        &serde_json::json!({
            "name": "vm-dk-arch",
            "image_ref": "img-arch",
            "boot_mode": "direct_kernel",
            "cmdline": "root=/dev/vda1"
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "body: {body}");
    assert!(
        format!("{body}").contains("BOOT_ARCHITECTURE_MISMATCH"),
        "{body}"
    );

    // Historical mixed-case/whitespace boot-set architecture rows still match
    // the canonical execution architecture case-insensitively (without being
    // misclassified as architecture mismatch).
    let mixed_digest = test_digest('f');
    seed_local_image(
        &state,
        "img-mixed-arch",
        &image_path,
        &std::env::consts::ARCH.to_uppercase(),
        true,
    )
    .await;
    seed_boot_set(
        &state,
        "img-mixed-arch",
        &mixed_digest,
        &format!("  {} ", std::env::consts::ARCH.to_uppercase()),
        "6.8.0-147-generic",
    )
    .await;
    let (status, body) = create_vm(
        &state,
        &token,
        &serde_json::json!({
            "name": "vm-dk-mixed-arch",
            "image_ref": "img-mixed-arch",
            "boot_mode": "direct_kernel",
            "cmdline": "console=hvc0 root=/dev/vda1 rw"
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "mixed-case architecture: {body}");
    assert_eq!(body["boot_set_digest"], mixed_digest);

    // Capable image row with missing boot set refused.
    seed_local_image(&state, "img-nobootset", &image_path, "x86_64", true).await;
    let (status, body) = create_vm(
        &state,
        &token,
        &serde_json::json!({
            "name": "vm-dk-missing",
            "image_ref": "img-nobootset",
            "boot_mode": "direct_kernel",
            "cmdline": "root=/dev/vda1"
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "body: {body}");
    assert!(
        format!("{body}").contains("BOOT_ARTIFACT_SET_MISSING"),
        "{body}"
    );
}

#[tokio::test]
async fn vm_create_direct_kernel_cmdline_validation() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let temp = tempfile::tempdir().unwrap();
    let image_path = temp.path().join("image.raw");
    std::fs::write(&image_path, b"image-bytes").unwrap();
    seed_local_image(&state, "img-dk2", &image_path, "x86_64", true).await;
    seed_boot_set(
        &state,
        "img-dk2",
        &test_digest('f'),
        std::env::consts::ARCH,
        "6.8.0-x",
    )
    .await;

    for (name, payload) in [
        (
            "vm-dk-nocmd",
            serde_json::json!({"name":"vm-dk-nocmd","image_ref":"img-dk2","boot_mode":"direct_kernel"}),
        ),
        (
            "vm-dk-ctrl",
            serde_json::json!({"name":"vm-dk-ctrl","image_ref":"img-dk2","boot_mode":"direct_kernel","cmdline":"root=/dev/vda1\nreboot"}),
        ),
    ] {
        let (status, body) = create_vm(&state, &token, &payload.to_string()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {body}");
    }
    assert_create_journaled_nothing(&state).await;
}

#[tokio::test]
async fn vm_create_direct_kernel_filters_boot_set_by_recorded_checksum() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let temp = tempfile::tempdir().unwrap();
    let image_path = temp.path().join("image.raw");
    std::fs::write(&image_path, b"image-bytes").unwrap();
    seed_local_image(
        &state,
        "img-digest",
        &image_path,
        std::env::consts::ARCH,
        true,
    )
    .await;
    seed_boot_set(
        &state,
        "img-digest",
        &test_digest('9'),
        std::env::consts::ARCH,
        "6.8.0-digest",
    )
    .await;

    // Matching recorded checksum selects the prepared set.
    sqlx::query("UPDATE images SET checksum = ? WHERE image_id = 'img-digest'")
        .bind(test_digest('a'))
        .execute(&state.pool)
        .await
        .unwrap();
    let (status, body) = create_vm(
        &state,
        &token,
        &serde_json::json!({
            "name": "vm-digest-ok",
            "image_ref": "img-digest",
            "boot_mode": "direct_kernel",
            "cmdline": "console=hvc0 root=/dev/vda1 rw"
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create: {body}");
    assert_eq!(body["boot_set_digest"], test_digest('9'));

    // Recorded checksum that does not match the boot set source digest is
    // refused before journaling.
    let before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vms")
        .fetch_one(&state.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE images SET checksum = ? WHERE image_id = 'img-digest'")
        .bind(test_digest('b'))
        .execute(&state.pool)
        .await
        .unwrap();
    let (status, body) = create_vm(
        &state,
        &token,
        &serde_json::json!({
            "name": "vm-digest-mismatch",
            "image_ref": "img-digest",
            "boot_mode": "direct_kernel",
            "cmdline": "console=hvc0 root=/dev/vda1 rw"
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "body: {body}");
    assert!(
        format!("{body}").contains("BOOT_ARTIFACT_DIGEST_MISMATCH"),
        "{body}"
    );
    let after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vms")
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(before, after, "digest mismatch must not journal a VM");
}

#[tokio::test]
async fn vm_create_direct_kernel_refuses_missing_recorded_checksum() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;
    let temp = tempfile::tempdir().unwrap();
    let image_path = temp.path().join("image.raw");
    std::fs::write(&image_path, b"image-bytes").unwrap();
    seed_local_image(
        &state,
        "img-no-checksum",
        &image_path,
        std::env::consts::ARCH,
        true,
    )
    .await;
    sqlx::query("UPDATE images SET checksum = NULL WHERE image_id = 'img-no-checksum'")
        .execute(&state.pool)
        .await
        .unwrap();
    seed_boot_set(
        &state,
        "img-no-checksum",
        &test_digest('7'),
        std::env::consts::ARCH,
        "6.8.0-no-checksum",
    )
    .await;

    let (status, body) = create_vm(
        &state,
        &token,
        &serde_json::json!({
            "name": "vm-no-checksum",
            "image_ref": "img-no-checksum",
            "boot_mode": "direct_kernel",
            "cmdline": "console=hvc0 root=/dev/vda1 rw"
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "body: {body}");
    assert!(
        format!("{body}").contains("BOOT_CAPABILITY_UNSUPPORTED"),
        "{body}"
    );
    assert_create_journaled_nothing(&state).await;

    // A blank/whitespace checksum is equally unusable.
    sqlx::query("UPDATE images SET checksum = '   ' WHERE image_id = 'img-no-checksum'")
        .execute(&state.pool)
        .await
        .unwrap();
    let (status, body) = create_vm(
        &state,
        &token,
        &serde_json::json!({
            "name": "vm-blank-checksum",
            "image_ref": "img-no-checksum",
            "boot_mode": "direct_kernel",
            "cmdline": "console=hvc0 root=/dev/vda1 rw"
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "body: {body}");
    assert!(
        format!("{body}").contains("BOOT_CAPABILITY_UNSUPPORTED"),
        "{body}"
    );
    assert_create_journaled_nothing(&state).await;
}

#[tokio::test]
async fn vm_boot_projection_fails_closed_on_partial_or_invalid_v1_rows() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;

    let (status, created) = create_vm(
        &state,
        &token,
        &serde_json::json!({"name": "vm-projection", "image_ref": "/tmp/x.img"}).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create: {created}");
    let vm_id = created["vm_id"].as_str().unwrap().to_string();

    // Legacy rows with all v1 fields null still project as firmware with null
    // v1 identity fields.
    sqlx::query(
        "UPDATE vm_desired_state SET boot_contract_version = NULL, boot_v1_mode = NULL, \
                boot_ref_digest = NULL, boot_cmdline = NULL, boot_kernel_release = NULL, \
                boot_ref_size_bytes = NULL, boot_ref_media_type = NULL, boot_ref_architecture = NULL \
         WHERE vm_id = ?",
    )
    .bind(&vm_id)
    .execute(&state.pool)
    .await
    .unwrap();
    let (status, detail) = post_with_token(
        state.clone(),
        "/v1/vms/get",
        &token,
        &serde_json::json!({"vm_id": vm_id}).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "legacy detail: {detail}");
    assert_eq!(detail["summary"]["boot_mode"], "firmware");
    assert!(detail["summary"]["boot_contract_version"].is_null());
    assert!(detail["summary"]["firmware_digest"].is_null());
    assert!(detail["summary"]["boot_set_digest"].is_null());

    async fn assert_projection_refused(state: &AppState, token: &str, vm_id: &str, label: &str) {
        let (status, detail) = post_with_token(
            state.clone(),
            "/v1/vms/get",
            token,
            &serde_json::json!({"vm_id": vm_id}).to_string(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{label} get: {detail}"
        );
        assert_eq!(detail["code"], "INTERNAL_ERROR", "{label} get: {detail}");

        let (status, list) = post_with_token(
            state.clone(),
            "/v1/vms",
            token,
            &serde_json::json!({"page": 1, "page_size": 10}).to_string(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{label} list: {list}"
        );
        assert_eq!(list["code"], "INTERNAL_ERROR", "{label} list: {list}");
    }

    // Partially populated v1 fields without a contract version must not be
    // misreported as legacy firmware or a usable direct_kernel identity.
    sqlx::query(
        "UPDATE vm_desired_state SET boot_contract_version = NULL, boot_v1_mode = 'direct_kernel', \
                boot_ref_digest = ?, boot_cmdline = 'console=hvc0 root=/dev/vda1 rw', \
                boot_kernel_release = '6.8.0-test', boot_ref_architecture = 'x86_64' \
         WHERE vm_id = ?",
    )
    .bind(test_digest('d'))
    .bind(&vm_id)
    .execute(&state.pool)
    .await
    .unwrap();
    assert_projection_refused(&state, &token, &vm_id, "partial v1 row").await;

    // A present but empty v1 column is still populated and must not be
    // treated as a legacy all-null row.
    sqlx::query(
        "UPDATE vm_desired_state SET boot_contract_version = NULL, boot_v1_mode = '', \
                boot_ref_digest = NULL, boot_cmdline = NULL, boot_kernel_release = NULL, \
                boot_ref_architecture = NULL \
         WHERE vm_id = ?",
    )
    .bind(&vm_id)
    .execute(&state.pool)
    .await
    .unwrap();
    assert_projection_refused(&state, &token, &vm_id, "empty partial v1 row").await;

    // Unknown v1 mode under contract version 1 must not coerce to firmware.
    sqlx::query(
        "UPDATE vm_desired_state SET boot_contract_version = 1, boot_v1_mode = 'unknown', \
                boot_ref_digest = ?, boot_ref_architecture = 'x86_64' \
         WHERE vm_id = ?",
    )
    .bind(test_digest('d'))
    .bind(&vm_id)
    .execute(&state.pool)
    .await
    .unwrap();
    assert_projection_refused(&state, &token, &vm_id, "unknown v1 mode").await;

    // Unsupported contract versions fail closed as well.
    sqlx::query(
        "UPDATE vm_desired_state SET boot_contract_version = 2, boot_v1_mode = 'firmware', \
                boot_ref_digest = ?, boot_ref_architecture = 'x86_64' \
         WHERE vm_id = ?",
    )
    .bind(test_digest('d'))
    .bind(&vm_id)
    .execute(&state.pool)
    .await
    .unwrap();
    assert_projection_refused(&state, &token, &vm_id, "unsupported contract version").await;

    // Incomplete v1 identities fail closed instead of projecting partially.
    sqlx::query(
        "UPDATE vm_desired_state SET boot_contract_version = 1, boot_v1_mode = 'direct_kernel', \
                boot_ref_digest = ?, boot_cmdline = NULL, boot_kernel_release = NULL, \
                boot_ref_size_bytes = NULL, boot_ref_media_type = NULL, \
                boot_ref_architecture = NULL WHERE vm_id = ?",
    )
    .bind(test_digest('d'))
    .bind(&vm_id)
    .execute(&state.pool)
    .await
    .unwrap();
    assert_projection_refused(&state, &token, &vm_id, "direct_kernel missing cmdline").await;

    sqlx::query(
        "UPDATE vm_desired_state SET boot_contract_version = 1, boot_v1_mode = 'firmware', \
                boot_ref_digest = ?, boot_cmdline = NULL, boot_kernel_release = NULL, \
                boot_ref_size_bytes = NULL, boot_ref_media_type = NULL, \
                boot_ref_architecture = NULL WHERE vm_id = ?",
    )
    .bind(test_digest('d'))
    .bind(&vm_id)
    .execute(&state.pool)
    .await
    .unwrap();
    assert_projection_refused(&state, &token, &vm_id, "firmware missing required fields").await;

    // Invalid v1 values fail closed.
    sqlx::query(
        "UPDATE vm_desired_state SET boot_contract_version = 1, boot_v1_mode = 'direct_kernel', \
                boot_ref_digest = 'not-a-digest', \
                boot_cmdline = 'console=hvc0 root=/dev/vda1 rw', boot_kernel_release = NULL, \
                boot_ref_size_bytes = NULL, boot_ref_media_type = NULL, \
                boot_ref_architecture = NULL WHERE vm_id = ?",
    )
    .bind(&vm_id)
    .execute(&state.pool)
    .await
    .unwrap();
    assert_projection_refused(&state, &token, &vm_id, "invalid direct_kernel digest").await;

    sqlx::query(
        "UPDATE vm_desired_state SET boot_contract_version = 1, boot_v1_mode = 'direct_kernel', \
                boot_ref_digest = ?, boot_cmdline = ?, boot_kernel_release = NULL, \
                boot_ref_size_bytes = NULL, boot_ref_media_type = NULL, \
                boot_ref_architecture = NULL WHERE vm_id = ?",
    )
    .bind(test_digest('d'))
    .bind("console=hvc0\nroot=/dev/vda1 rw")
    .bind(&vm_id)
    .execute(&state.pool)
    .await
    .unwrap();
    assert_projection_refused(&state, &token, &vm_id, "invalid direct_kernel cmdline").await;

    sqlx::query(
        "UPDATE vm_desired_state SET boot_contract_version = 1, boot_v1_mode = 'firmware', \
                boot_ref_digest = ?, boot_cmdline = NULL, boot_kernel_release = NULL, \
                boot_ref_size_bytes = 0, \
                boot_ref_media_type = 'application/vnd.chv.boot.firmware', \
                boot_ref_architecture = 'x86_64' WHERE vm_id = ?",
    )
    .bind(test_digest('d'))
    .bind(&vm_id)
    .execute(&state.pool)
    .await
    .unwrap();
    assert_projection_refused(&state, &token, &vm_id, "invalid firmware size").await;

    // Cross-mode columns fail closed instead of being projected.
    for (label, sql) in [
        (
            "direct_kernel with boot_ref_size_bytes",
            "UPDATE vm_desired_state SET boot_contract_version = 1, \
             boot_v1_mode = 'direct_kernel', boot_ref_digest = ?, \
             boot_cmdline = 'console=hvc0 root=/dev/vda1 rw', \
             boot_kernel_release = NULL, boot_ref_size_bytes = 4194304, \
             boot_ref_media_type = NULL, boot_ref_architecture = NULL WHERE vm_id = ?",
        ),
        (
            "direct_kernel with boot_ref_media_type",
            "UPDATE vm_desired_state SET boot_contract_version = 1, \
             boot_v1_mode = 'direct_kernel', boot_ref_digest = ?, \
             boot_cmdline = 'console=hvc0 root=/dev/vda1 rw', \
             boot_kernel_release = NULL, boot_ref_size_bytes = NULL, \
             boot_ref_media_type = 'application/vnd.chv.boot.firmware', \
             boot_ref_architecture = NULL WHERE vm_id = ?",
        ),
        (
            "direct_kernel with boot_ref_architecture",
            "UPDATE vm_desired_state SET boot_contract_version = 1, \
             boot_v1_mode = 'direct_kernel', boot_ref_digest = ?, \
             boot_cmdline = 'console=hvc0 root=/dev/vda1 rw', \
             boot_kernel_release = NULL, boot_ref_size_bytes = NULL, \
             boot_ref_media_type = NULL, boot_ref_architecture = 'x86_64' WHERE vm_id = ?",
        ),
        (
            "firmware with boot_cmdline",
            "UPDATE vm_desired_state SET boot_contract_version = 1, \
             boot_v1_mode = 'firmware', boot_ref_digest = ?, \
             boot_cmdline = 'console=hvc0 root=/dev/vda1 rw', \
             boot_kernel_release = NULL, boot_ref_size_bytes = 4194304, \
             boot_ref_media_type = 'application/vnd.chv.boot.firmware', \
             boot_ref_architecture = 'x86_64' WHERE vm_id = ?",
        ),
        (
            "firmware with boot_kernel_release",
            "UPDATE vm_desired_state SET boot_contract_version = 1, \
             boot_v1_mode = 'firmware', boot_ref_digest = ?, boot_cmdline = NULL, \
             boot_kernel_release = '6.8.0-147-generic', boot_ref_size_bytes = 4194304, \
             boot_ref_media_type = 'application/vnd.chv.boot.firmware', \
             boot_ref_architecture = 'x86_64' WHERE vm_id = ?",
        ),
    ] {
        sqlx::query(sql)
            .bind(test_digest('d'))
            .bind(&vm_id)
            .execute(&state.pool)
            .await
            .unwrap();
        assert_projection_refused(&state, &token, &vm_id, label).await;
    }

    // Valid firmware identity with whitespace/mixed-case architecture is
    // accepted and normalized consistently with control-plane validation.
    sqlx::query(
        "UPDATE vm_desired_state SET boot_contract_version = 1, boot_v1_mode = 'firmware', \
                boot_ref_digest = ?, boot_cmdline = NULL, boot_kernel_release = NULL, \
                boot_ref_size_bytes = 4194304, \
                boot_ref_media_type = 'application/vnd.chv.boot.firmware', \
                boot_ref_architecture = ? WHERE vm_id = ?",
    )
    .bind(test_digest('d'))
    .bind(format!("  {}  ", std::env::consts::ARCH.to_uppercase()))
    .bind(&vm_id)
    .execute(&state.pool)
    .await
    .unwrap();
    let (status, detail) = post_with_token(
        state.clone(),
        "/v1/vms/get",
        &token,
        &serde_json::json!({"vm_id": vm_id}).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "padded firmware detail: {detail}");
    assert_eq!(detail["summary"]["boot_mode"], "firmware");
    assert_eq!(detail["summary"]["firmware_digest"], test_digest('d'));
}

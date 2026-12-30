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

async fn build_state_with_runtime_dir(runtime_dir: std::path::PathBuf) -> AppState {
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
        agent_runtime_dir: runtime_dir,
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
         VALUES ('n-1', ?, 8, 17179869184, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(std::env::consts::ARCH)
    .execute(&state.pool)
    .await
    .expect("seed node inventory");
}

async fn seed_image(
    state: &AppState,
    image_id: &str,
    source_path: &std::path::Path,
    version: &str,
) {
    sqlx::query(
        "INSERT INTO images (image_id, display_name, format, source_url, version, status) \
         VALUES (?, ?, 'raw', ?, ?, 'available')",
    )
    .bind(image_id)
    .bind(image_id)
    .bind(source_path.to_string_lossy().to_string())
    .bind(version)
    .execute(&state.pool)
    .await
    .expect("seed image");
}

fn guestfish_available() -> bool {
    std::process::Command::new("guestfish")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Build a small raw ext4 image (MBR partitioned) that libguestfs inspects as
/// an operating system. `kernel`/`initrd` control which `/boot` links exist.
fn build_test_image(
    dir: &std::path::Path,
    name: &str,
    kernel_release: Option<&str>,
    initrd_release: Option<&str>,
) -> std::path::PathBuf {
    let content = dir.join(format!("content-{name}"));
    std::fs::create_dir_all(&content).unwrap();
    let write = |file: &str, bytes: &[u8]| {
        let path = content.join(file);
        std::fs::write(&path, bytes).unwrap();
        path
    };
    let os_release = write("os-release", b"NAME=Test\nID=test\n");
    let passwd = write("passwd", b"root:x:0:0:root:/root:/bin/sh\n");
    let fstab = write("fstab", b"/dev/sda1 / ext4 defaults 0 1\n");
    let sh = write("sh", b"#!/bin/sh\necho hi\n");
    let init = write("init", b"#!/bin/sh\nexit 0\n");
    let kernel = write("vmlinuz-test", b"deterministic-kernel-bytes");
    let initramfs = write("initramfs-test", b"deterministic-initramfs-bytes");

    let image_path = dir.join(format!("{name}.raw"));
    let file = std::fs::File::create(&image_path).unwrap();
    file.set_len(64 * 1024 * 1024).unwrap();
    drop(file);

    let mut script = String::new();
    script.push_str("run\npart-init /dev/sda mbr\npart-add /dev/sda p 2048 -2048\n");
    script.push_str("mkfs ext4 /dev/sda1\nmount /dev/sda1 /\n");
    script.push_str(
        "mkdir-p /etc\nmkdir-p /boot\nmkdir-p /bin\nmkdir-p /sbin\nmkdir-p /lib/modules\n",
    );
    script.push_str(&format!(
        "upload {} /etc/os-release\n",
        os_release.display()
    ));
    script.push_str(&format!("upload {} /etc/passwd\n", passwd.display()));
    script.push_str(&format!("upload {} /etc/fstab\n", fstab.display()));
    script.push_str(&format!("upload {} /bin/sh\n", sh.display()));
    script.push_str(&format!("upload {} /sbin/init\n", init.display()));
    script.push_str("chmod 0755 /bin/sh\nchmod 0755 /sbin/init\n");
    if let Some(release) = kernel_release {
        script.push_str(&format!(
            "mkdir-p /lib/modules/{release}\nupload {} /boot/vmlinuz-{release}\n",
            kernel.display()
        ));
        script.push_str(&format!("ln-s vmlinuz-{release} /boot/vmlinuz\n"));
    }
    if let Some(release) = initrd_release {
        script.push_str(&format!(
            "upload {} /boot/initrd.img-{release}\nln-s initrd.img-{release} /boot/initrd.img\n",
            initramfs.display()
        ));
    }
    script.push_str("umount-all\n");
    let cmds = dir.join(format!("{name}.cmds"));
    std::fs::write(&cmds, script).unwrap();
    let status = std::process::Command::new("guestfish")
        .arg("--format=raw")
        .arg("-a")
        .arg(&image_path)
        .arg("--no-progress")
        .arg("-f")
        .arg(&cmds)
        .status()
        .expect("run guestfish image builder");
    assert!(status.success(), "guestfish image build failed");
    image_path
}

async fn prepare(
    state: &AppState,
    token: &str,
    payload: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    post_with_token(
        state.clone(),
        "/v1/images/prepare-boot",
        token,
        &payload.to_string(),
    )
    .await
}

#[tokio::test]
async fn prepare_boot_supported_image_is_stable_idempotent_and_read_only() {
    if !guestfish_available() {
        tracing::warn!("skipping image prepare integration test: guestfish unavailable");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let state = build_state_with_runtime_dir(temp.path().join("agent")).await;
    let token = seed_jwt(&state).await;
    let image_path = build_test_image(
        temp.path(),
        "supported",
        Some("6.8.0-test-gen"),
        Some("6.8.0-test-gen"),
    );
    let source_before = std::fs::read(&image_path).unwrap();
    seed_image(&state, "img-supported", &image_path, std::env::consts::ARCH).await;

    let (status, first) = prepare(
        &state,
        &token,
        serde_json::json!({"image_id": "img-supported"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "prepare: {first}");
    assert_eq!(first["boot_mode"], "direct_kernel");
    assert_eq!(first["created"], true);
    assert_eq!(first["kernel_release"], "6.8.0-test-gen");
    assert_eq!(first["architecture"], std::env::consts::ARCH);
    assert_eq!(first["initramfs_present"], true);
    let digest = first["boot_set_digest"].as_str().unwrap().to_string();
    assert!(digest.starts_with("sha256:"));

    let capability: i64 = sqlx::query_scalar(
        "SELECT boot_direct_kernel_capable FROM images WHERE image_id = 'img-supported'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(capability, 1);
    let rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM image_boot_sets WHERE image_id = 'img-supported' AND boot_set_digest = ?",
    )
    .bind(&digest)
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(rows, 1);

    // Repeat is an idempotent no-op with the same stable manifest digest.
    let (status, second) = prepare(
        &state,
        &token,
        serde_json::json!({"image_id": "img-supported"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "repeat prepare: {second}");
    assert_eq!(second["created"], false);
    assert_eq!(second["boot_set_digest"], digest);
    assert_eq!(second["boot_mode"], first["boot_mode"]);
    assert_eq!(second["kernel_release"], first["kernel_release"]);
    assert_eq!(second["architecture"], first["architecture"]);
    assert_eq!(second["initramfs_present"], first["initramfs_present"]);

    // A distinct image row over the same source bytes derives the same stable
    // manifest digest (manifest is content-addressed, not image-id-keyed).
    seed_image(
        &state,
        "img-supported-copy",
        &image_path,
        std::env::consts::ARCH,
    )
    .await;
    let (status, copy) = prepare(
        &state,
        &token,
        serde_json::json!({"image_id": "img-supported-copy"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "copy prepare: {copy}");
    assert_eq!(copy["boot_set_digest"], digest);
    assert_eq!(copy["created"], true);

    // Source bytes are never modified by read-only preparation.
    let source_after = std::fs::read(&image_path).unwrap();
    assert_eq!(source_before, source_after);
}

#[tokio::test]
async fn prepare_boot_refuses_no_usable_kernel() {
    if !guestfish_available() {
        tracing::warn!("skipping image prepare integration test: guestfish unavailable");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let state = build_state_with_runtime_dir(temp.path().join("agent")).await;
    let token = seed_jwt(&state).await;
    let image_path = build_test_image(temp.path(), "no-kernel", None, Some("6.8.0-test-gen"));
    seed_image(&state, "img-no-kernel", &image_path, std::env::consts::ARCH).await;

    let (status, body) = prepare(
        &state,
        &token,
        serde_json::json!({"image_id": "img-no-kernel"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "body: {body}");
    assert!(
        format!("{body}").contains("BOOT_IMAGE_UNSUPPORTED"),
        "{body}"
    );
    let capability: i64 = sqlx::query_scalar(
        "SELECT boot_direct_kernel_capable FROM images WHERE image_id = 'img-no-kernel'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(capability, 0);
}

#[tokio::test]
async fn prepare_boot_refuses_mismatched_kernel_and_initramfs() {
    if !guestfish_available() {
        tracing::warn!("skipping image prepare integration test: guestfish unavailable");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let state = build_state_with_runtime_dir(temp.path().join("agent")).await;
    let token = seed_jwt(&state).await;
    let image_path = build_test_image(
        temp.path(),
        "mismatch",
        Some("6.8.0-test-gen"),
        Some("6.8.0-other-gen"),
    );
    seed_image(&state, "img-mismatch", &image_path, std::env::consts::ARCH).await;

    let (status, body) = prepare(
        &state,
        &token,
        serde_json::json!({"image_id": "img-mismatch"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "body: {body}");
    assert!(format!("{body}").contains("BOOT_SET_MISMATCH"), "{body}");
    let sets: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM image_boot_sets WHERE image_id = 'img-mismatch'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(sets, 0);
}

#[tokio::test]
async fn prepare_boot_refuses_unsupported_architecture() {
    let temp = tempfile::tempdir().unwrap();
    let state = build_state_with_runtime_dir(temp.path().join("agent")).await;
    let token = seed_jwt(&state).await;
    let image_path = temp.path().join("img.raw");
    std::fs::write(&image_path, b"dummy").unwrap();
    seed_image(&state, "img-arch", &image_path, "aarch64").await;

    let (status, body) = prepare(&state, &token, serde_json::json!({"image_id": "img-arch"})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "body: {body}");
    assert!(
        format!("{body}").contains("BOOT_ARCHITECTURE_MISMATCH"),
        "{body}"
    );
    // Supplying the host architecture in the request must not override the
    // conflicting image-declared architecture.
    let (status, body) = prepare(
        &state,
        &token,
        serde_json::json!({
            "image_id": "img-arch",
            "architecture": std::env::consts::ARCH,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "body: {body}");
    assert!(
        format!("{body}").contains("BOOT_ARCHITECTURE_MISMATCH"),
        "{body}"
    );
    let sets: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM image_boot_sets")
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(sets, 0);
}

#[tokio::test]
async fn prepare_boot_binds_recorded_source_checksum() {
    if !guestfish_available() {
        tracing::warn!("skipping image prepare integration test: guestfish unavailable");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let state = build_state_with_runtime_dir(temp.path().join("agent")).await;
    let token = seed_jwt(&state).await;
    let image_path = build_test_image(
        temp.path(),
        "checksum",
        Some("6.8.0-test-gen"),
        Some("6.8.0-test-gen"),
    );
    seed_image(&state, "img-checksum", &image_path, std::env::consts::ARCH).await;
    let bytes = std::fs::read(&image_path).unwrap();
    let matching = format!("sha256:{}", chv_common::sha256_hex_bytes(&bytes));
    let mismatching = format!("sha256:{}", "0".repeat(64));

    sqlx::query("UPDATE images SET checksum = ? WHERE image_id = 'img-checksum'")
        .bind(&mismatching)
        .execute(&state.pool)
        .await
        .unwrap();
    let (status, body) = prepare(
        &state,
        &token,
        serde_json::json!({"image_id": "img-checksum"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "body: {body}");
    assert!(
        format!("{body}").contains("IMAGE_CHECKSUM_MISMATCH"),
        "{body}"
    );
    let capability: i64 = sqlx::query_scalar(
        "SELECT boot_direct_kernel_capable FROM images WHERE image_id = 'img-checksum'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(capability, 0);

    sqlx::query("UPDATE images SET checksum = ? WHERE image_id = 'img-checksum'")
        .bind(&matching)
        .execute(&state.pool)
        .await
        .unwrap();
    let (status, body) = prepare(
        &state,
        &token,
        serde_json::json!({"image_id": "img-checksum"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["created"], true);
}

#[tokio::test]
async fn prepare_boot_refuses_symlinked_source_image() {
    let temp = tempfile::tempdir().unwrap();
    let state = build_state_with_runtime_dir(temp.path().join("agent")).await;
    let token = seed_jwt(&state).await;
    let real_image = temp.path().join("real.raw");
    std::fs::write(&real_image, b"not-used-before-symlink-check").unwrap();
    let link = temp.path().join("link.raw");
    std::os::unix::fs::symlink(&real_image, &link).unwrap();
    seed_image(&state, "img-link", &link, std::env::consts::ARCH).await;

    let (status, body) = prepare(&state, &token, serde_json::json!({"image_id": "img-link"})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "body: {body}");
    assert!(
        format!("{body}").contains("BOOT_IMAGE_UNSUPPORTED"),
        "{body}"
    );
    let sets: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM image_boot_sets WHERE image_id = 'img-link'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(sets, 0);
}

#[tokio::test]
async fn prepare_boot_rejects_image_claimed_deleting_or_deleted() {
    let temp = tempfile::tempdir().unwrap();
    let state = build_state_with_runtime_dir(temp.path().join("agent")).await;
    let token = seed_jwt(&state).await;
    let image_path = temp.path().join("img.raw");
    std::fs::write(&image_path, b"not-read-for-deleting-image").unwrap();
    seed_image(&state, "img-deleting", &image_path, std::env::consts::ARCH).await;
    sqlx::query("UPDATE images SET status = 'deleting' WHERE image_id = 'img-deleting'")
        .execute(&state.pool)
        .await
        .unwrap();

    let (status, body) = prepare(
        &state,
        &token,
        serde_json::json!({"image_id": "img-deleting"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "body: {body}");
    assert_eq!(body["code"], "IMAGE_DELETE_IN_PROGRESS", "{body}");
    let capability: i64 = sqlx::query_scalar(
        "SELECT boot_direct_kernel_capable FROM images WHERE image_id = 'img-deleting'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(capability, 0);
    let sets: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM image_boot_sets")
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(sets, 0);

    sqlx::query("UPDATE images SET status = 'deleted' WHERE image_id = 'img-deleting'")
        .execute(&state.pool)
        .await
        .unwrap();
    let (status, body) = prepare(
        &state,
        &token,
        serde_json::json!({"image_id": "img-deleting"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "body: {body}");
    let sets: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM image_boot_sets")
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(sets, 0);
}

#[tokio::test]
async fn checksumless_mixed_case_import_prepare_create_normalizes_architecture_and_binds_digest() {
    if !guestfish_available() {
        tracing::warn!("skipping image prepare integration test: guestfish unavailable");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let state = build_state_with_runtime_dir(temp.path().join("agent")).await;
    let token = seed_jwt(&state).await;
    let image_path = build_test_image(
        temp.path(),
        "mixed-case",
        Some("6.8.0-test-gen"),
        Some("6.8.0-test-gen"),
    );
    let canonical_arch = std::env::consts::ARCH;
    let mixed_arch = canonical_arch.to_ascii_uppercase();
    let image_bytes = std::fs::read(&image_path).unwrap();
    let expected_digest = format!("sha256:{}", chv_common::sha256_hex_bytes(&image_bytes));

    // Import with a mixed-case (trimmed) architecture and no checksum.
    let (status, imported) = post_with_token(
        state.clone(),
        "/v1/images/import",
        &token,
        &serde_json::json!({
            "name": "img-mixed-case",
            "source_url": image_path.to_string_lossy(),
            "format": "raw",
            "architecture": format!("  {mixed_arch} "),
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "import: {imported}");
    let image_id = imported["image_id"].as_str().unwrap().to_string();
    let stored_version: String =
        sqlx::query_scalar("SELECT version FROM images WHERE image_id = ?")
            .bind(&image_id)
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(stored_version, canonical_arch);
    let stored_checksum: Option<String> =
        sqlx::query_scalar("SELECT checksum FROM images WHERE image_id = ?")
            .bind(&image_id)
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert!(stored_checksum.is_none());

    // Prepare with a mixed-case request architecture: the computed source
    // digest is persisted into the previously blank image checksum, and the
    // boot set/manifest use the canonical lowercase architecture.
    let (status, prepared) = prepare(
        &state,
        &token,
        serde_json::json!({
            "image_id": image_id,
            "architecture": format!(" {mixed_arch} "),
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "prepare: {prepared}");
    assert_eq!(prepared["created"], true);
    assert_eq!(prepared["architecture"], canonical_arch);
    let stored_checksum: Option<String> =
        sqlx::query_scalar("SELECT checksum FROM images WHERE image_id = ?")
            .bind(&image_id)
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(stored_checksum.as_deref(), Some(expected_digest.as_str()));
    let boot_set: (String, String) = sqlx::query_as(
        "SELECT architecture, source_image_digest FROM image_boot_sets WHERE image_id = ?",
    )
    .bind(&image_id)
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(boot_set.0, canonical_arch);
    assert_eq!(boot_set.1, expected_digest);

    // Seed the placement target now, immediately before create, so the
    // heartbeat/inventory freshness gates cannot expire during guestfish work.
    seed_node(&state).await;

    // Make the image row's declared architecture mixed-case again to exercise
    // create's case-insensitive image/boot-set comparison independently of
    // import normalization.
    sqlx::query("UPDATE images SET version = ? WHERE image_id = ?")
        .bind(&mixed_arch)
        .bind(&image_id)
        .execute(&state.pool)
        .await
        .unwrap();

    let (status, created) = post_with_token(
        state.clone(),
        "/v1/vms/create",
        &token,
        &serde_json::json!({
            "name": "vm-mixed-case-arch",
            "image_ref": image_id,
            "boot_mode": "direct_kernel",
            "cmdline": "console=hvc0 root=/dev/vda1 rw",
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create: {created}");
    assert_eq!(created["boot_mode"], "direct_kernel");
    assert_eq!(created["boot_set_digest"], prepared["boot_set_digest"]);
    let vm_id = created["vm_id"].as_str().unwrap().to_string();
    let boot: (Option<i64>, Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT boot_contract_version, boot_v1_mode, boot_ref_digest, boot_ref_architecture \
         FROM vm_desired_state WHERE vm_id = ?",
    )
    .bind(&vm_id)
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(boot.0, Some(1));
    assert_eq!(boot.1.as_deref(), Some("direct_kernel"));
    assert_eq!(boot.2.as_deref(), prepared["boot_set_digest"].as_str());
    assert_eq!(
        boot.3, None,
        "direct_kernel rows must not persist firmware architecture"
    );
}

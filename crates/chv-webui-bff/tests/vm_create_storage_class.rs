#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! Integration tests for the #379 PR 2 BFF payload field: the VM-create
//! payload's optional per-disk `storage_class`.
//!
//! The design (docs/design/issue-379-storage-class-dispatch.md, §4
//! Option A / §5.1 DP1) makes `volumes.storage_class` the semantic field
//! it always pretended to be: the BFF's VM-create payload accepts an
//! optional class, default NULL = local. These tests boot the real
//! `bff_router` and pin the accept-time contract:
//!
//! - a payload WITHOUT the field creates the volume with a NULL class —
//!   today's behavior byte-exactly (NULL dispatches as "local" all the
//!   way down; the string is never materialized);
//! - a payload naming a DP3 vocabulary class (`lvm`) persists it to
//!   `volumes.storage_class`;
//! - an EXPLICIT `"local"` is stored as the string `"local"` (the
//!   documented NULL-vs-"local" duality, §9 risk 4 — both dispatch
//!   identically);
//! - an unknown class string is rejected with HTTP 400 at accept time
//!   (validated against the single shared DP3 vocabulary in
//!   `chv-hypervisor-api`, never a local copy) and creates nothing;
//!   and — the #512 second-pass follow-up, the node-capability
//!   dimension — the requested class (classless = NULL = local) must
//!   be offered by the placement node's advertised
//!   `node_inventory.storage_classes` (`NodeRepository::node_storage_class_rejection`,
//!   the same shared composition the lifecycle RPC uses), rejecting
//!   with 400 before any row is journaled and failing OPEN on a node
//!   that never reported classes.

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

/// Seed one enrolled, schedulable node so create_vm has a placement
/// target. It reports capacity and evidence but no storage classes (the
/// fail-open unreported shape).
async fn seed_node(state: &AppState) {
    seed_node_with_storage_classes(state, "n-1", &[]).await;
}

/// Seed one enrolled, schedulable node plus an inventory row advertising
/// exactly these storage classes — the JSON array of strings the inventory
/// paths write (`NodeRepository`'s reader parses the same column).
async fn seed_node_with_storage_classes(state: &AppState, node_id: &str, classes: &[&str]) {
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'h', 'h')")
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
         (node_id, architecture, cpu_count, memory_bytes, storage_classes, last_reported_at) \
         VALUES (?, 'x86_64', 16, 17179869184, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(node_id)
    .bind(
        (!classes.is_empty()).then(|| serde_json::to_string(classes).expect("storage class json")),
    )
    .execute(&state.pool)
    .await
    .expect("seed node inventory");
}

/// Seed the fresh `nfs` mount facts an eligible node reports (E07.2b).
async fn seed_fresh_nfs_facts(state: &AppState, node_id: &str) {
    NfsMountRepository::new(state.pool.clone())
        .upsert(&NfsMountInput {
            node_id: chv_controlplane_types::domain::NodeId::new(node_id).unwrap(),
            mount_path: "/mnt/chv-shared".into(),
            export_source: "10.0.0.5:/export/chv".into(),
            fsid: "00000000000000ab".into(),
            fstype: "nfs4".into(),
            version: "4.1".into(),
            options: Some("rw,vers=4.1,hard,proto=tcp,timeo=600,retrans=2,addr=10.0.0.5".into()),
            writable: true,
            sparse_capable: true,
            uid: Some(9_001),
            gid: Some(9_002),
            capacity_bytes: 1_099_511_627_776,
            available_bytes: 824_633_720_832,
            validated_unix_ms: chv_common::now_unix_ms(),
            status: NfsMountStatus::Ok,
            detail: None,
        })
        .await
        .expect("seed nfs facts");
}

/// Count the rows a create would have journaled — every table the
/// create tx writes. A rejected create must leave all of them at zero
/// (the attach-side DP4 test's journaling-nothing pattern).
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

/// The stored storage_class of the (single) boot volume the create tx
/// minted for `display_name` — the volume row is named `{name}-disk`.
async fn volume_class(state: &AppState, display_name: &str) -> Option<String> {
    sqlx::query_scalar::<_, Option<String>>(
        "SELECT storage_class FROM volumes WHERE display_name = ?",
    )
    .bind(format!("{display_name}-disk"))
    .fetch_one(&state.pool)
    .await
    .expect("volume row")
}

/// The stored `(image_type, migratable)` of the (single) boot volume the
/// create tx minted for `display_name` — the pair ADR-031 §3 requires.
async fn volume_format(state: &AppState, display_name: &str) -> (String, bool) {
    sqlx::query_as::<_, (String, bool)>(
        "SELECT image_type, migratable FROM volumes WHERE display_name = ?",
    )
    .bind(format!("{display_name}-disk"))
    .fetch_one(&state.pool)
    .await
    .expect("volume row")
}

#[tokio::test]
async fn vm_create_without_storage_class_stores_null() {
    // The additive default: a payload without the field creates the
    // volume with a NULL class — byte-exactly today's row shape, so the
    // agent dispatches "local" via the absent-field default.
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;

    let (status, body) = create_vm(
        &state,
        &token,
        r#"{"name":"vm-bare","image_ref":"/tmp/x.img"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vm create body: {body}");
    assert_eq!(
        volume_class(&state, "vm-bare").await,
        None,
        "no storage_class in the payload must store NULL"
    );
}

#[tokio::test]
async fn vm_create_with_storage_class_persists_it() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;

    let (status, body) = create_vm(
        &state,
        &token,
        r#"{"name":"vm-lvm","image_ref":"/tmp/x.img","storage_class":"lvm"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vm create body: {body}");
    assert_eq!(
        volume_class(&state, "vm-lvm").await.as_deref(),
        Some("lvm"),
        "a DP3 vocabulary class must persist to volumes.storage_class"
    );

    // An explicit "local" is stored as the string (the documented
    // NULL-vs-"local" duality — both dispatch identically).
    let (status, body) = create_vm(
        &state,
        &token,
        r#"{"name":"vm-explicit-local","image_ref":"/tmp/x.img","storage_class":"local"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vm create body: {body}");
    assert_eq!(
        volume_class(&state, "vm-explicit-local").await.as_deref(),
        Some("local"),
        "an explicit local is stored as the string, never rewritten to NULL"
    );

    // A blank value is semantically absent (NULL), matching the
    // cloud_init_userdata blank-filter convention.
    let (status, body) = create_vm(
        &state,
        &token,
        r#"{"name":"vm-blank","image_ref":"/tmp/x.img","storage_class":"  "}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vm create body: {body}");
    assert_eq!(
        volume_class(&state, "vm-blank").await,
        None,
        "a blank storage_class must be treated as absent"
    );
}

#[tokio::test]
async fn vm_create_rejects_unknown_storage_class_with_400() {
    // Accept-time validation against the single shared DP3 vocabulary:
    // unknown strings (including the stord-boundary local aliases and
    // typos) reject with 400 and create nothing.
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;

    for class in ["zfs", "local-file", "localdisk", "block", "LVM"] {
        let (status, body) = create_vm(
            &state,
            &token,
            &format!(r#"{{"name":"vm-bad","image_ref":"/tmp/x.img","storage_class":"{class}"}}"#),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "storage_class {class:?} must reject: {body}"
        );
        assert!(
            body.to_string().contains("storage_class"),
            "the rejection must name the field: {body}"
        );
    }

    let vms: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vms")
        .fetch_one(&state.pool)
        .await
        .unwrap();
    let volumes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM volumes")
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(vms, 0, "a rejected create must not persist a VM");
    assert_eq!(volumes, 0, "a rejected create must not persist a volume");

    // A non-string value is a 400 too, not a 500.
    let (status, body) = create_vm(
        &state,
        &token,
        r#"{"name":"vm-bad-type","image_ref":"/tmp/x.img","storage_class":3}"#,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
}

// ─────────────────────────────────────────────────────────────────────
// #379 DP4, #512 second-pass follow-up: the node-capability dimension
// on the production create surface. The check is the SAME shared
// composition the lifecycle RPC uses
// (`NodeRepository::node_storage_class_rejection`), fired before the
// create transaction — mirroring the attach-side path's reachable 400.
// ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn vm_create_accepts_class_the_node_offers() {
    // A definite match: an LVM-reporting node accepts an LVM-class
    // create (and persists the class on the boot volume).
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node_with_storage_classes(&state, "n-lvm", &["lvm"]).await;

    let (status, body) = create_vm(
        &state,
        &token,
        r#"{"name":"vm-offer","node_id":"n-lvm","image_ref":"/tmp/x.img","storage_class":"lvm"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vm create body: {body}");
    assert_eq!(
        volume_class(&state, "vm-offer").await.as_deref(),
        Some("lvm"),
        "an offered class must persist to volumes.storage_class"
    );

    // Classless (NULL = local) on a local-reporting node accepts —
    // local-only creates are unchanged.
    seed_node_with_storage_classes(&state, "n-local", &["local"]).await;
    let (status, body) = create_vm(
        &state,
        &token,
        r#"{"name":"vm-bare-local","node_id":"n-local","image_ref":"/tmp/x.img"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vm create body: {body}");
    assert_eq!(
        volume_class(&state, "vm-bare-local").await,
        None,
        "a classless create on a local node must keep storing NULL"
    );
}

#[tokio::test]
async fn vm_create_rejects_class_the_node_does_not_offer() {
    // The definite mismatch: a local-only node must not accept an
    // LVM-class create — 409 PLACEMENT_UNSATISFIABLE before any insert,
    // so nothing is journaled (the attach-side DP4 test's assertion
    // pattern; the cluster contract maps this to 409, not 400).
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node_with_storage_classes(&state, "n-local", &["local"]).await;

    let (status, body) = create_vm(
        &state,
        &token,
        r#"{"name":"vm-nope","node_id":"n-local","image_ref":"/tmp/x.img","storage_class":"lvm"}"#,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a class the node does not offer must reject: {body}"
    );
    let body = body.to_string();
    assert!(
        body.contains("PLACEMENT_UNSATISFIABLE"),
        "the rejection must carry the contract code: {body}"
    );
    assert!(
        body.contains("n-local does not offer storage class lvm"),
        "the rejection must name the node and class: {body}"
    );
    assert_create_journaled_nothing(&state).await;
}

#[tokio::test]
async fn vm_create_rejects_classless_disk_on_lvm_only_node() {
    // Classless = local (the lifecycle-side semantics): an LVM-only
    // node does not offer it, so the default create shape rejects —
    // the exact case that used to 200 and fail only at the agent's
    // stord open.
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node_with_storage_classes(&state, "n-lvm", &["lvm"]).await;

    let (status, body) = create_vm(
        &state,
        &token,
        r#"{"name":"vm-bare-lvm","node_id":"n-lvm","image_ref":"/tmp/x.img"}"#,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a classless create on an LVM-only node must reject: {body}"
    );
    let body = body.to_string();
    assert!(
        body.contains("PLACEMENT_UNSATISFIABLE"),
        "the rejection must carry the contract code: {body}"
    );
    assert!(
        body.contains("n-lvm does not offer storage class local"),
        "the rejection must name the defaulted class: {body}"
    );
    assert_create_journaled_nothing(&state).await;
}

#[tokio::test]
async fn vm_create_rejects_nfs_without_facts_with_503_and_zero_journaling() {
    // E07.2b: the node advertises `nfs`, so placement accepts it; the
    // fail-closed fact gate then refuses because no mount report exists.
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node_with_storage_classes(&state, "n-nfs", &["nfs"]).await;

    let (status, body) = create_vm(
        &state,
        &token,
        r#"{"name":"vm-nfs-miss","node_id":"n-nfs","image_ref":"/tmp/x.img","storage_class":"nfs"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body: {body}");
    assert_eq!(body["code"].as_str(), Some("NFS_FACTS_STALE"), "{body}");
    assert_create_journaled_nothing(&state).await;
}

#[tokio::test]
async fn vm_create_accepts_nfs_with_fresh_facts() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node_with_storage_classes(&state, "n-nfs", &["nfs"]).await;
    seed_fresh_nfs_facts(&state, "n-nfs").await;

    let (status, body) = create_vm(
        &state,
        &token,
        r#"{"name":"vm-nfs-ok","node_id":"n-nfs","image_ref":"/tmp/x.img","storage_class":"nfs"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(
        volume_class(&state, "vm-nfs-ok").await.as_deref(),
        Some("nfs")
    );
    // ADR-031 §3: a cluster-created volume defaults to migratable raw, so
    // the boot disk can actually be the migration substrate. The schema
    // defaults (`raw` / `0`) are the legacy-row backfill, not the API
    // default.
    assert_eq!(
        volume_format(&state, "vm-nfs-ok").await,
        ("raw".into(), true)
    );
}

#[tokio::test]
async fn vm_create_fails_open_on_unreported_storage_classes() {
    // The fail-open discipline, byte-exactly the lifecycle-side
    // semantics: a node that never reported classes (no inventory row,
    // or an inventory row with an EMPTY list) must keep accepting ANY
    // class — an unreported node never rejects; stord's class
    // validation at the open remains the backstop.
    let state = build_state().await;
    let token = seed_jwt(&state).await;

    // No inventory row at all (never reported / pre-#379 agent).
    seed_node(&state).await;
    let (status, body) = create_vm(
        &state,
        &token,
        r#"{"name":"vm-noreport","image_ref":"/tmp/x.img","storage_class":"lvm"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vm create body: {body}");

    // An inventory row whose storage_classes column is NULL (unreported).
    seed_node_with_storage_classes(&state, "n-empty", &[]).await;
    let (status, body) = create_vm(
        &state,
        &token,
        r#"{"name":"vm-empty","node_id":"n-empty","image_ref":"/tmp/x.img","storage_class":"ceph"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vm create body: {body}");
}

#[tokio::test]
async fn vm_create_capability_check_normalizes_legacy_localdisk_report() {
    // DP3 normalization at the shared predicate: a pre-#379 agent's
    // `localdisk` probe report compares as `local`, so a classless
    // create on such a node still matches (the lifecycle-side test's
    // edge, now pinned on the production create surface too).
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node_with_storage_classes(&state, "n-legacy", &["localdisk"]).await;

    let (status, body) = create_vm(
        &state,
        &token,
        r#"{"name":"vm-legacy","node_id":"n-legacy","image_ref":"/tmp/x.img"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vm create body: {body}");
}

// ─────────────────────────────────────────────────────────────────────
// E07 portable-export linkage on the NFS boot volume (#893)
// ─────────────────────────────────────────────────────────────────────

async fn register_export(state: &AppState, export_id: &str, enabled: bool) {
    StorageExportRepository::new(state.pool.clone())
        .create(&StorageExportInput {
            export_id: export_id.to_string(),
            server: "10.0.0.5".into(),
            export_path: "/export/chv/".into(),
            // The node reports /mnt/chv-shared. Registry mount_path is
            // informational and must not affect resolution.
            mount_path: Some("/mnt/registry-informational".into()),
            nfs_version: Some("4.1".into()),
            options: Some("rw,hard".into()),
            uid: Some(9_001),
            gid: Some(9_002),
            overcommit_ratio: 1.0,
            enabled,
        })
        .await
        .expect("register portable export");
}

async fn boot_volume_export_ref(state: &AppState, display_name: &str) -> Option<String> {
    sqlx::query_scalar("SELECT export_ref FROM volumes WHERE display_name = ?")
        .bind(format!("{display_name}-disk"))
        .fetch_one(&state.pool)
        .await
        .expect("boot volume row")
}

#[tokio::test]
async fn vm_create_nfs_export_ref_persists_linkage_and_ignores_registry_mount_path() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node_with_storage_classes(&state, "n-nfs-linked", &["nfs"]).await;
    seed_fresh_nfs_facts(&state, "n-nfs-linked").await;
    register_export(&state, "exp-portable", true).await;

    let (status, body) = create_vm(
        &state,
        &token,
        r#"{"name":"vm-linked","node_id":"n-nfs-linked","image_ref":"/tmp/x.img","storage_class":"nfs","export_ref":"exp-portable"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "linked create body: {body}");
    assert_eq!(
        boot_volume_export_ref(&state, "vm-linked").await.as_deref(),
        Some("exp-portable")
    );

    // Blank linkage remains the legacy NULL row shape.
    let (status, body) = create_vm(
        &state,
        &token,
        r#"{"name":"vm-legacy-nfs","node_id":"n-nfs-linked","image_ref":"/tmp/x.img","storage_class":"nfs","export_ref":"  "}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "blank-linkage body: {body}");
    assert_eq!(boot_volume_export_ref(&state, "vm-legacy-nfs").await, None);
}

#[tokio::test]
async fn vm_create_linked_export_ignores_unrelated_same_path_uid_mismatch() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node_with_storage_classes(&state, "n-nfs-linked", &["nfs"]).await;
    seed_fresh_nfs_facts(&state, "n-nfs-linked").await;
    register_export(&state, "exp-portable", true).await;

    seed_node_with_storage_classes(&state, "n-nfs-unrelated", &["nfs"]).await;
    NfsMountRepository::new(state.pool.clone())
        .upsert(&NfsMountInput {
            node_id: chv_controlplane_types::domain::NodeId::new("n-nfs-unrelated").unwrap(),
            mount_path: "/mnt/chv-shared".into(),
            export_source: "10.0.0.9:/export/unrelated".into(),
            fsid: "ffffffffffffffff".into(),
            fstype: "nfs4".into(),
            version: "4.1".into(),
            options: Some("rw,hard".into()),
            writable: true,
            sparse_capable: true,
            uid: Some(1_234),
            gid: Some(1_235),
            capacity_bytes: 1 << 30,
            available_bytes: 1 << 29,
            validated_unix_ms: chv_common::now_unix_ms(),
            status: NfsMountStatus::Ok,
            detail: None,
        })
        .await
        .expect("unrelated same-path export facts");

    let (status, body) = create_vm(
        &state,
        &token,
        r#"{"name":"vm-linked-cross-path","node_id":"n-nfs-linked","image_ref":"/tmp/x.img","storage_class":"nfs","export_ref":"exp-portable"}"#,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "linked VM create must use canonical identity, not same-path legacy UID comparison: {body}"
    );
    assert_eq!(
        boot_volume_export_ref(&state, "vm-linked-cross-path")
            .await
            .as_deref(),
        Some("exp-portable")
    );
}

#[tokio::test]
async fn vm_create_nfs_export_ref_refuses_unknown_disabled_and_non_nfs() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node_with_storage_classes(&state, "n-nfs-linked", &["nfs"]).await;
    seed_fresh_nfs_facts(&state, "n-nfs-linked").await;
    register_export(&state, "exp-disabled", false).await;

    for (label, payload, expected) in [
        (
            "unknown",
            r#"{"name":"vm-unknown-export","node_id":"n-nfs-linked","image_ref":"/tmp/x.img","storage_class":"nfs","export_ref":"exp-missing"}"#,
            "NFS_EXPORT_UNKNOWN",
        ),
        (
            "disabled",
            r#"{"name":"vm-disabled-export","node_id":"n-nfs-linked","image_ref":"/tmp/x.img","storage_class":"nfs","export_ref":"exp-disabled"}"#,
            "NFS_EXPORT_DISABLED",
        ),
        (
            "non-nfs",
            r#"{"name":"vm-local-export","node_id":"n-nfs-linked","image_ref":"/tmp/x.img","storage_class":"local","export_ref":"exp-disabled"}"#,
            "export_ref is only valid",
        ),
    ] {
        let (status, body) = create_vm(&state, &token, payload).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{label} must reject: {body}"
        );
        assert!(
            body.to_string().contains(expected),
            "{label} must carry {expected}: {body}"
        );
        assert_create_journaled_nothing(&state).await;
    }
}

// ─────────────────────────────────────────────────────────────────────
// #974: BFF create_vm writes the immutable create-transaction marker tying
// the optimistic boot volume to the exact same-transaction CreateVm operation,
// and a rolled-back create writes no marker.
// ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn vm_create_writes_create_operation_marker_and_rollback_writes_none() {
    let state = build_state().await;
    let token = seed_jwt(&state).await;
    seed_node(&state).await;

    let (status, body) = create_vm(
        &state,
        &token,
        r#"{"name":"vm-marked-974","image_ref":"/tmp/x.img"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "vm create body: {body}");
    let (marker, operation_id, create_resource_id): (Option<String>, String, Option<String>) =
        sqlx::query_as(
            "SELECT vds.create_operation_id AS marker_id, \
                    o.operation_id AS operation_id, o.resource_id AS resource_id \
             FROM volume_desired_state vds \
             JOIN volumes v ON v.volume_id = vds.volume_id \
             JOIN operations o ON o.operation_id = vds.create_operation_id \
             WHERE v.display_name = 'vm-marked-974-disk' \
               AND o.operation_type = 'CreateVm'",
        )
        .fetch_one(&state.pool)
        .await
        .expect("marker points at same-transaction CreateVm operation");
    assert_eq!(marker.as_deref(), Some(operation_id.as_str()));
    let vm_id: String =
        sqlx::query_scalar("SELECT vm_id FROM vms WHERE display_name = 'vm-marked-974'")
            .fetch_one(&state.pool)
            .await
            .expect("read vm id");
    assert_eq!(create_resource_id.as_deref(), Some(vm_id.as_str()));

    // Force a post-insert failure later in the same transaction (a tombstoned
    // network reference refuses after the volume/VDS inserts). The whole
    // transaction rolls back: no VM, volume, desired state, or marker.
    sqlx::query(
        "INSERT INTO networks (network_id, display_name) VALUES ('net-dead-974', 'dead-974')",
    )
    .execute(&state.pool)
    .await
    .expect("seed tombstoned network");
    sqlx::query(
        "INSERT INTO network_desired_state (network_id, desired_generation, desired_status) \
         VALUES ('net-dead-974', 2, 'Deleting')",
    )
    .execute(&state.pool)
    .await
    .expect("mark network deleting");
    let (status, body) = create_vm(
        &state,
        &token,
        r#"{"name":"vm-rolled-back-974","image_ref":"/tmp/x.img","network_id":"net-dead-974"}"#,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "rollback trigger refused: {body}"
    );
    let rolled_back_vms: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM vms WHERE display_name = 'vm-rolled-back-974'")
            .fetch_one(&state.pool)
            .await
            .expect("count rolled back vm");
    assert_eq!(rolled_back_vms, 0);
    let rolled_back_markers: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM volume_desired_state vds \
         JOIN volumes v ON v.volume_id = vds.volume_id \
         WHERE v.display_name = 'vm-rolled-back-974-disk' \
            OR vds.create_operation_id LIKE 'create-vm-%' \
               AND NOT EXISTS (SELECT 1 FROM operations o WHERE o.operation_id = vds.create_operation_id)",
    )
    .fetch_one(&state.pool)
    .await
    .expect("count orphan markers");
    assert_eq!(
        rolled_back_markers, 0,
        "rolled-back create writes no marker"
    );
}

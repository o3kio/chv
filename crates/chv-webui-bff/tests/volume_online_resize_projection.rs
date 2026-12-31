#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! #1203: additive, default-off read projection for scoped online volume
//! resize. `/v1/volumes/get` and `/v1/vms/get` expose durable capability,
//! authority, scope, VM-state, pending-marker, and attachment-identity
//! evidence so UI/CLI surfaces can hide online controls whenever any gate
//! input is absent or ambiguous. The projection never mutates state.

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

fn token_for(state: &AppState) -> String {
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    let claims = Claims {
        sub: "u-operator".to_string(),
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

async fn post(state: &AppState, token: &str, path: &str, body: &str) -> serde_json::Value {
    let app = chv_webui_bff::bff_router(state.clone()).with_state(state.clone());
    let req = Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).expect("json response")
}

struct Fixture {
    node_id: &'static str,
    vm_id: &'static str,
    volume_id: &'static str,
    authority_mode: Option<&'static str>,
    advertised: bool,
    volume_kind: &'static str,
    storage_class: &'static str,
    image_type: &'static str,
    export_ref: Option<&'static str>,
    owner_id: &'static str,
    capacity_bytes: i64,
    desired_generation: i64,
    attached: bool,
    vm_vms_node_id: Option<&'static str>,
    vm_target_node_id: Option<&'static str>,
    desired_power_state: &'static str,
    observed_power_state: Option<&'static str>,
    online_attachment_id: Option<&'static str>,
    malformed_attachment_id: Option<&'static str>,
    resize_operation_id: Option<&'static str>,
    resize_to_bytes: Option<i64>,
}

impl Default for Fixture {
    fn default() -> Self {
        Self {
            node_id: "n-1",
            vm_id: "vm-1",
            volume_id: "vol-1",
            authority_mode: Some("core-managed"),
            advertised: true,
            volume_kind: "data",
            storage_class: "local",
            image_type: "raw",
            export_ref: None,
            owner_id: "u-operator",
            capacity_bytes: 1024 * 1024 * 1024,
            desired_generation: 3,
            attached: true,
            vm_vms_node_id: Some("n-1"),
            vm_target_node_id: Some("n-1"),
            desired_power_state: "Running",
            observed_power_state: Some("Running"),
            online_attachment_id: Some("disk-online-1"),
            malformed_attachment_id: None,
            resize_operation_id: None,
            resize_to_bytes: None,
        }
    }
}

async fn seed(state: &AppState, fixture: &Fixture) {
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'h', 'h')")
        .bind(fixture.node_id)
        .execute(&state.pool)
        .await
        .expect("seed node");
    for extra_node in [fixture.vm_vms_node_id, fixture.vm_target_node_id]
        .into_iter()
        .flatten()
    {
        sqlx::query(
            "INSERT OR IGNORE INTO nodes (node_id, hostname, display_name) VALUES (?, 'h', 'h')",
        )
        .bind(extra_node)
        .execute(&state.pool)
        .await
        .expect("seed extra node for VM placement");
    }
    if let Some(mode) = fixture.authority_mode {
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, storage_classes, authority_mode) \
             VALUES (?, 'x86_64', 4, 1073741824, '[\"local\"]', ?)",
        )
        .bind(fixture.node_id)
        .bind(mode)
        .execute(&state.pool)
        .await
        .expect("seed node_inventory");
    }
    if fixture.advertised {
        sqlx::query(
            "INSERT INTO node_feature_capabilities (node_id, capabilities_json) VALUES (?, ?)",
        )
        .bind(fixture.node_id)
        .bind(r#"["online-volume-resize"]"#)
        .execute(&state.pool)
        .await
        .expect("seed node feature capability");
    }

    if fixture.attached {
        sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?, ?, ?)")
            .bind(fixture.vm_id)
            .bind(fixture.vm_vms_node_id)
            .bind(format!("VM {}", fixture.vm_id))
            .execute(&state.pool)
            .await
            .expect("seed vm");
        sqlx::query(
            "INSERT INTO vm_desired_state \
             (vm_id, desired_generation, desired_status, desired_power_state, target_node_id, \
              cpu_count, memory_bytes) \
             VALUES (?, 1, 'Active', ?, ?, 2, 2147483648)",
        )
        .bind(fixture.vm_id)
        .bind(fixture.desired_power_state)
        .bind(fixture.vm_target_node_id)
        .execute(&state.pool)
        .await
        .expect("seed vm_desired_state");
        if let Some(power) = fixture.observed_power_state {
            sqlx::query(
                "INSERT INTO vm_observed_state \
                 (vm_id, observed_generation, runtime_status, node_id, health_status, \
                  observed_power_state) \
                 VALUES (?, 1, ?, ?, 'Healthy', ?)",
            )
            .bind(fixture.vm_id)
            .bind(power)
            .bind(fixture.node_id)
            .bind(power)
            .execute(&state.pool)
            .await
            .expect("seed vm_observed_state");
        }
    }

    sqlx::query(
        "INSERT INTO volumes \
         (volume_id, node_id, display_name, owner_id, capacity_bytes, volume_kind, \
          storage_class, image_type, export_ref, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, datetime('now'))",
    )
    .bind(fixture.volume_id)
    .bind(fixture.node_id)
    .bind(format!("Volume {}", fixture.volume_id))
    .bind(fixture.owner_id)
    .bind(fixture.capacity_bytes)
    .bind(fixture.volume_kind)
    .bind(fixture.storage_class)
    .bind(fixture.image_type)
    .bind(fixture.export_ref)
    .execute(&state.pool)
    .await
    .expect("seed volume");

    let attached_vm = fixture.attached.then_some(fixture.vm_id);
    let attachment_operation_id = if let Some(attachment_id) = fixture.online_attachment_id {
        let operation_id = format!("op-attach-{}", fixture.volume_id);
        let correlation = format!(
            "vm={}:attach-online=true;attachment_id={attachment_id};attach-authority=core-managed:prev=",
            fixture.vm_id
        );
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              correlation_id) \
             VALUES (?, ?, 'volume', ?, 'AttachVolume', 'Accepted', ?)",
        )
        .bind(&operation_id)
        .bind(format!("key-{operation_id}"))
        .bind(fixture.volume_id)
        .bind(correlation)
        .execute(&state.pool)
        .await
        .expect("seed attach operation");
        Some(operation_id)
    } else {
        None
    };

    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, requested_by, attached_vm_id, \
          attachment_id, attachment_operation_id, resize_operation_id, resize_to_bytes, device_name) \
         VALUES (?, ?, 'Active', ?, ?, ?, ?, ?, ?, 'vdb')",
    )
    .bind(fixture.volume_id)
    .bind(fixture.desired_generation)
    .bind(fixture.owner_id)
    .bind(attached_vm)
    .bind(fixture.malformed_attachment_id.or(fixture.online_attachment_id))
    .bind(attachment_operation_id)
    .bind(fixture.resize_operation_id)
    .bind(fixture.resize_to_bytes)
    .execute(&state.pool)
    .await
    .expect("seed volume_desired_state");
}

async fn read_both(
    state: &AppState,
    token: &str,
    fixture: &Fixture,
) -> (serde_json::Value, serde_json::Value) {
    let volume = post(
        state,
        token,
        "/v1/volumes/get",
        &format!(r#"{{"volume_id":"{}"}}"#, fixture.volume_id),
    )
    .await;
    let summary = volume["summary"].clone();
    if fixture.attached {
        let vm = post(
            state,
            token,
            "/v1/vms/get",
            &format!(r#"{{"vm_id":"{}"}}"#, fixture.vm_id),
        )
        .await;
        let attached_volume = vm["summary"]["attached_volumes"]
            .as_array()
            .expect("attached_volumes array")
            .iter()
            .find(|row| row["volume_id"] == fixture.volume_id)
            .expect("volume row in vm detail")
            .clone();
        (summary, attached_volume)
    } else {
        (summary.clone(), summary)
    }
}

#[tokio::test]
async fn default_off_capability_hides_online_control_on_both_read_surfaces() {
    let state = build_state().await;
    let token = token_for(&state);
    let fixture = Fixture {
        advertised: false,
        ..Fixture::default()
    };
    seed(&state, &fixture).await;
    let (volume, vm_row) = read_both(&state, &token, &fixture).await;
    for row in [&volume, &vm_row] {
        let gate = &row["online_resize_gate"];
        assert_eq!(gate["capability"], false, "{row}");
        assert_eq!(gate["capability_name"], "online-volume-resize");
        assert_eq!(gate["core_managed_authority"], true);
        assert_eq!(gate["scope_eligible"], true);
        assert_eq!(gate["vm_running"], true);
        assert_eq!(gate["pending_resize"], false);
        assert_eq!(gate["supported"], false, "{row}");
        assert!(
            gate["refusal_reason"]
                .as_str()
                .unwrap_or("")
                .contains("not durably advertised"),
            "refusal must cite missing capability: {row}"
        );
        assert_eq!(row["attachment_id"], "disk-online-1");
    }
}

#[tokio::test]
async fn authority_scope_vm_state_and_pending_evidence_fail_closed() {
    let cases: Vec<(&str, Fixture)> = vec![
        (
            "legacy authority",
            Fixture {
                authority_mode: Some("legacy"),
                ..Fixture::default()
            },
        ),
        (
            "missing authority",
            Fixture {
                authority_mode: None,
                ..Fixture::default()
            },
        ),
        (
            "wrong volume kind",
            Fixture {
                volume_kind: "system",
                ..Fixture::default()
            },
        ),
        (
            "non-local storage",
            Fixture {
                storage_class: "ceph",
                ..Fixture::default()
            },
        ),
        (
            "non-raw image",
            Fixture {
                image_type: "qcow2",
                ..Fixture::default()
            },
        ),
        (
            "empty image type",
            Fixture {
                image_type: "",
                ..Fixture::default()
            },
        ),
        (
            "whitespace image type",
            Fixture {
                image_type: "   ",
                ..Fixture::default()
            },
        ),
        (
            "whitespace-padded owner",
            Fixture {
                owner_id: " u-operator ",
                ..Fixture::default()
            },
        ),
        (
            "export provenance",
            Fixture {
                export_ref: Some("export-1"),
                ..Fixture::default()
            },
        ),
        (
            "desired stopped VM",
            Fixture {
                desired_power_state: "Stopped",
                ..Fixture::default()
            },
        ),
        (
            "observed stopped VM",
            Fixture {
                observed_power_state: Some("Stopped"),
                ..Fixture::default()
            },
        ),
        (
            "observed unknown VM",
            Fixture {
                observed_power_state: Some("unknown"),
                ..Fixture::default()
            },
        ),
        (
            "unobserved VM",
            Fixture {
                observed_power_state: None,
                ..Fixture::default()
            },
        ),
        (
            "pending resize operation",
            Fixture {
                resize_operation_id: Some("op-resize-1"),
                resize_to_bytes: Some(2 * 1024 * 1024 * 1024),
                ..Fixture::default()
            },
        ),
    ];
    for (label, fixture) in cases {
        let state = build_state().await;
        let token = token_for(&state);
        seed(&state, &fixture).await;
        let (volume, vm_row) = read_both(&state, &token, &fixture).await;
        for row in [&volume, &vm_row] {
            let gate = &row["online_resize_gate"];
            assert_eq!(gate["supported"], false, "{label} must fail closed: {row}");
            assert!(
                gate["refusal_reason"]
                    .as_str()
                    .is_some_and(|reason| !reason.is_empty()),
                "{label} must explain refusal: {row}"
            );
        }
        if label == "pending resize operation" {
            for row in [&volume, &vm_row] {
                assert_eq!(row["online_resize_gate"]["pending_resize"], true);
                assert_eq!(row["resize_operation_id"], "op-resize-1");
                assert_eq!(row["resize_to_bytes"], 2 * 1024 * 1024 * 1024u64);
            }
        }
    }
}

#[tokio::test]
async fn detached_and_legacy_pointer_only_attachments_are_not_online_eligible() {
    let detached = Fixture {
        attached: false,
        online_attachment_id: None,
        ..Fixture::default()
    };
    let state = build_state().await;
    let token = token_for(&state);
    seed(&state, &detached).await;
    let volume = post(
        &state,
        &token,
        "/v1/volumes/get",
        r#"{"volume_id":"vol-1"}"#,
    )
    .await;
    let row = &volume["summary"];
    assert_eq!(row["online_resize_gate"]["supported"], false);
    assert_eq!(row["online_resize_gate"]["vm_running"], false);
    assert!(row["attachment_id"].is_null());

    // Legacy/offline pointer-only attachments resolve to volume_id, which is
    // deliberately ineligible for online resize (must be distinct).
    let legacy = Fixture {
        online_attachment_id: None,
        ..Fixture::default()
    };
    let state = build_state().await;
    let token = token_for(&state);
    seed(&state, &legacy).await;
    let (volume, vm_row) = read_both(&state, &token, &legacy).await;
    for row in [&volume, &vm_row] {
        assert_eq!(row["attachment_id"], "vol-1");
        let gate = &row["online_resize_gate"];
        assert_eq!(gate["supported"], false, "{row}");
        assert_eq!(gate["scope_eligible"], false, "{row}");
        assert!(
            gate["refusal_reason"]
                .as_str()
                .unwrap_or("")
                .contains("distinct from volume id"),
            "{row}"
        );
    }
}

#[tokio::test]
async fn valid_online_attachment_is_eligible_and_exposes_durable_identity() {
    let state = build_state().await;
    let token = token_for(&state);
    let fixture = Fixture::default();
    seed(&state, &fixture).await;
    let (volume, vm_row) = read_both(&state, &token, &fixture).await;
    assert!(
        volume["summary"].get("owner_id").is_none()
            && volume["summary"].get("export_ref").is_none(),
        "volume detail must not expand owner/export read surface: {volume}"
    );
    for row in [&volume, &vm_row] {
        assert_eq!(row["attachment_id"], "disk-online-1", "{row}");
        assert!(row["resize_operation_id"].is_null());
        assert!(row["resize_to_bytes"].is_null());
        let gate = &row["online_resize_gate"];
        assert_eq!(gate["capability"], true, "{row}");
        assert_eq!(gate["capability_name"], "online-volume-resize");
        assert_eq!(gate["authority_mode"], "core-managed");
        assert_eq!(gate["core_managed_authority"], true);
        assert_eq!(gate["scope_eligible"], true);
        assert_eq!(gate["vm_running"], true);
        assert_eq!(gate["pending_resize"], false);
        assert_eq!(gate["supported"], true, "{row}");
        assert!(gate["refusal_reason"].is_null(), "{row}");
    }
}

#[tokio::test]
async fn attached_vm_must_be_durably_placed_on_volume_owning_node() {
    // Equal via the vms.node_id fallback (vm_desired_state.target_node_id NULL).
    let fallback_equal = Fixture {
        vm_vms_node_id: Some("n-1"),
        vm_target_node_id: None,
        ..Fixture::default()
    };
    let state = build_state().await;
    let token = token_for(&state);
    seed(&state, &fallback_equal).await;
    let (volume, vm_row) = read_both(&state, &token, &fallback_equal).await;
    for row in [&volume, &vm_row] {
        assert_eq!(
            row["online_resize_gate"]["supported"], true,
            "VM on volume owning node via vms.node_id fallback must be eligible: {row}"
        );
        assert!(
            row["online_resize_gate"]["refusal_reason"].is_null(),
            "{row}"
        );
    }

    let cases = [
        (
            "target node mismatch wins over vms.node_id",
            Fixture {
                vm_vms_node_id: Some("n-1"),
                vm_target_node_id: Some("n-2"),
                ..Fixture::default()
            },
        ),
        (
            "vms.node_id fallback mismatch",
            Fixture {
                vm_vms_node_id: Some("n-2"),
                vm_target_node_id: None,
                ..Fixture::default()
            },
        ),
        (
            "missing VM placement node",
            Fixture {
                vm_vms_node_id: None,
                vm_target_node_id: None,
                ..Fixture::default()
            },
        ),
        (
            "empty VM placement node",
            Fixture {
                vm_vms_node_id: Some(""),
                vm_target_node_id: Some("   "),
                ..Fixture::default()
            },
        ),
    ];
    for (label, fixture) in cases {
        let state = build_state().await;
        let token = token_for(&state);
        seed(&state, &fixture).await;
        let (volume, vm_row) = read_both(&state, &token, &fixture).await;
        for row in [&volume, &vm_row] {
            let gate = &row["online_resize_gate"];
            assert_eq!(gate["supported"], false, "{label} must fail closed: {row}");
            assert_eq!(gate["scope_eligible"], true, "{label}: {row}");
            assert_eq!(gate["capability"], true, "{label}: {row}");
            assert_eq!(gate["vm_running"], true, "{label}: {row}");
            let refusal = gate["refusal_reason"].as_str().unwrap_or("");
            assert!(
                refusal.contains("owning node") || refusal.contains("placement node"),
                "{label} must cite VM/volume node placement: {row}"
            );
        }
    }
}

#[tokio::test]
async fn malformed_durable_attachment_identity_fails_closed_without_500() {
    let state = build_state().await;
    let token = token_for(&state);
    let fixture = Fixture {
        online_attachment_id: None,
        malformed_attachment_id: Some("disk-orphan"),
        ..Fixture::default()
    };
    seed(&state, &fixture).await;
    let (volume, vm_row) = read_both(&state, &token, &fixture).await;
    for row in [&volume, &vm_row] {
        assert!(row["attachment_id"].is_null(), "{row}");
        let gate = &row["online_resize_gate"];
        assert_eq!(gate["capability"], true, "{row}");
        assert_eq!(gate["supported"], false, "{row}");
        assert_eq!(gate["scope_eligible"], false, "{row}");
        assert!(
            gate["refusal_reason"]
                .as_str()
                .unwrap_or("")
                .contains("durable attachment identity"),
            "{row}"
        );
    }
}

use crate::*;
use chv_config::DeploymentTopology;
use chv_controlplane_store::*;
use chv_controlplane_types::domain::NodeId;
use chv_controlplane_types::transport::NodeTransport;
use control_plane_node_api::control_plane_node_api as proto;
use std::sync::Arc;

use crate::lifecycle::LifecycleService;

// Mock CertificateIssuer for enrollment tests
struct MockCertIssuer;
#[async_trait::async_trait]
impl CertificateIssuer for MockCertIssuer {
    async fn issue_node_identities(
        &self,
        _node_id: &NodeId,
        _advertise_addr: Option<std::net::IpAddr>,
    ) -> Result<IssuedNodeIdentities, ControlPlaneServiceError> {
        Ok(IssuedNodeIdentities {
            client: IssuedCertificate {
                certificate_pem: vec![],
                private_key_pem: vec![],
                ca_pem: vec![],
                serial: "mock-serial".into(),
            },
            server: IssuedCertificate {
                certificate_pem: vec![],
                private_key_pem: vec![],
                ca_pem: vec![],
                serial: "mock-server-serial".into(),
            },
        })
    }
}

/// Certificate issuer that records how many times it was asked to mint.
/// Proves a refused enrollment/rotation never reaches issuance.
#[derive(Default)]
struct CountingCertIssuer {
    calls: std::sync::atomic::AtomicUsize,
}

impl CountingCertIssuer {
    fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl CertificateIssuer for CountingCertIssuer {
    async fn issue_node_identities(
        &self,
        _node_id: &NodeId,
        _advertise_addr: Option<std::net::IpAddr>,
    ) -> Result<IssuedNodeIdentities, ControlPlaneServiceError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(IssuedNodeIdentities {
            client: IssuedCertificate {
                certificate_pem: vec![],
                private_key_pem: vec![],
                ca_pem: vec![],
                serial: "counted-client-serial".into(),
            },
            server: IssuedCertificate {
                certificate_pem: vec![],
                private_key_pem: vec![],
                ca_pem: vec![],
                serial: "counted-server-serial".into(),
            },
        })
    }
}

/// Issues a scripted (client, server) serial pair per call so rotation tests
/// can model distinct certificate generations.
struct ScriptedCertIssuer {
    pairs: std::sync::Mutex<std::collections::VecDeque<(String, String)>>,
}

impl ScriptedCertIssuer {
    fn new(pairs: &[(&str, &str)]) -> Self {
        Self {
            pairs: std::sync::Mutex::new(
                pairs
                    .iter()
                    .map(|(client, server)| ((*client).to_string(), (*server).to_string()))
                    .collect(),
            ),
        }
    }
}

#[async_trait::async_trait]
impl CertificateIssuer for ScriptedCertIssuer {
    async fn issue_node_identities(
        &self,
        _node_id: &NodeId,
        _advertise_addr: Option<std::net::IpAddr>,
    ) -> Result<IssuedNodeIdentities, ControlPlaneServiceError> {
        let (client, server) = self
            .pairs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
            .expect("scripted issuer ran out of serial pairs");
        Ok(IssuedNodeIdentities {
            client: IssuedCertificate {
                certificate_pem: vec![],
                private_key_pem: vec![],
                ca_pem: vec![],
                serial: client,
            },
            server: IssuedCertificate {
                certificate_pem: vec![],
                private_key_pem: vec![],
                ca_pem: vec![],
                serial: server,
            },
        })
    }
}

fn test_app_state(pool: StorePool) -> chv_webui_bff::AppState {
    let pool_for_mutations = pool.clone();
    let pool_for_alerting = pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let operation_repo = OperationRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let alert_repo = AlertRepository::new(pool.clone());
    let desired_state_repo = DesiredStateRepository::new(pool.clone());
    let observed_state_repo = ObservedStateRepository::new(pool.clone());
    let backup_repo = BackupRepository::new(pool.clone());
    let topology_repo = chv_controlplane_store::TopologyRepository::new(pool.clone());
    let network_repo = NetworkRepository::new(pool.clone());
    let image_repo = ImageRepository::new(pool.clone());
    let apply_runs = Arc::new(ApplyRunRepository::new(pool.clone()));
    let drift_reports = Arc::new(chv_controlplane_store::DriftReportRepository::new(
        pool.clone(),
    ));
    let netbox_config =
        Arc::new(chv_controlplane_store::NetboxProjectionConfigRepository::new(pool.clone()));
    let netbox_runs = Arc::new(chv_controlplane_store::NetboxProjectionRunRepository::new(
        pool.clone(),
    ));
    let lifecycle_service = Arc::new(crate::lifecycle::LifecycleServiceImplementation::new(
        node_repo.clone(),
        operation_repo.clone(),
        event_repo.clone(),
        desired_state_repo.clone(),
    ));
    chv_webui_bff::AppState {
        network_vlan_enabled: false,
        pool,
        node_repo,
        operation_repo,
        event_repo,
        alert_repo,
        alert_rules: std::sync::Arc::new(chv_controlplane_store::AlertRuleRepository::new(
            pool_for_alerting.clone(),
        )),
        notification_outbox: std::sync::Arc::new(
            chv_controlplane_store::NotificationOutboxRepository::new(pool_for_alerting),
        ),
        alerting_max_rules: 200,
        notification_channels: chv_webui_bff::NotificationChannels {
            webhook: false,
            slack: false,
        },
        desired_state_repo,
        observed_state_repo,
        backup_repo,
        topology_repo,
        network_repo,
        image_repo,
        apply_runs,
        drift_reports,
        netbox_config,
        netbox_runs,
        mutations: Arc::new(crate::ControlPlaneMutationService::new(
            pool_for_mutations,
            lifecycle_service,
        )),
        jwt_secret: "test-secret".to_string(),
        console_jwt_secret: "test-secret".to_string(),
        monitoring: None,
        monitoring_health: chv_webui_bff::MonitoringHealth::new(),
        agent_runtime_dir: std::path::PathBuf::from("/var/lib/chv/agent"),
        cache: chv_webui_bff::BffCache::new(5),
        clock: Arc::new(chv_common::SystemClock),
    }
}

fn test_admin_token() -> String {
    test_token_claims("test-admin-id", "admin", "admin")
}

fn test_token_for_role(role: &str) -> String {
    if role == "admin" {
        return test_admin_token();
    }
    // Use the seeded synthetic users (`u-viewer`, `u-operator`): #660
    // rejects legacy tokens whose `sub` has no user row.
    test_token_claims(&format!("u-{role}"), role, role)
}

/// Token with an explicit `sub` and admin role, for tests that need a
/// synthetic user id (e.g. deleted-user revocation paths, #660).
fn test_token_for(sub: &str) -> String {
    test_token_claims(sub, "admin", "admin")
}

fn test_token_claims(sub: &str, username: &str, role: &str) -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let exp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    let claims = chv_webui_bff::auth::Claims {
        sub: sub.to_string(),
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
        &jsonwebtoken::EncodingKey::from_secret(b"test-secret").expect("test secret is non-empty"),
    )
    .expect("test token encoding should succeed")
}

#[tokio::test]
async fn test_health_endpoint() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let app = crate::api::router::admin_router(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );

    let response = app
        .oneshot(
            axum::http::Request::get("/health")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_ready_endpoint() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let app = crate::api::router::admin_router(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );

    let response = app
        .oneshot(
            axum::http::Request::get("/ready")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

/// `GET /api/v1/version` (#856): unauthenticated build identity probe.
/// Discovery only — no tenant data, no mutation surface, no negotiation.
#[tokio::test]
async fn version_endpoint_reports_build_identity_without_auth() {
    use axum::body::Body;
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let app = crate::api::router::admin_router_with_guest_agents(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
        None,
        None,
        chv_common::build_info::BuildInfo::new("9.9.9", "deadbeef", "2026-12-08", "test"),
    );

    let response = app
        .oneshot(
            axum::http::Request::get("/api/v1/version")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(axum::http::header::CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-store"),
        "a stale identity must not be cacheable"
    );
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        parsed.as_object().map(|object| object.len()),
        Some(5),
        "the endpoint exposes exactly the five build-identity fields"
    );
    assert_eq!(parsed["version"], "9.9.9");
    assert_eq!(parsed["commit"], "deadbeef");
    assert_eq!(parsed["build_date"], "2026-12-08");
    assert_eq!(parsed["channel"], "test");
    assert_eq!(parsed["api_schema"], "v1");
}

/// `POST /v1/nodes/revoke-certificate` (#661): admin-only, idempotent, and
/// durable. A viewer must be rejected before the handler; the first admin
/// call inserts the denylist row, the second reports `already_revoked`.
#[tokio::test]
async fn revoke_certificate_endpoint_is_admin_only_and_idempotent() {
    use axum::body::Body;
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_id = NodeId::new("node-revoke").unwrap();
    NodeRepository::new(pool.clone())
        .upsert_node(&NodeUpsertInput {
            node_id: node_id.clone(),
            hostname: "host-revoke".into(),
            display_name: "node-revoke".into(),
            certificate_serial: Some("0a3f7b2c".into()),
            server_certificate_serial: None,
            agent_version: None,
            control_plane_version: None,
            agent_transport: None,
            agent_grpc_address: None,
            agent_grpc_port: None,
            agent_advertise_addr: None,
            enrolled_unix_ms: 1_000,
            last_seen_unix_ms: 1_000,
        })
        .await
        .unwrap();

    let app = crate::api::router::admin_router(
        test_app_state(pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );

    let body = serde_json::json!({
        "node_id": "node-revoke",
        "reason": "host compromise"
    })
    .to_string();

    // Viewer is forbidden at the router's admin middleware.
    let viewer_response = app
        .clone()
        .oneshot(
            axum::http::Request::post("/v1/nodes/revoke-certificate")
                .header(
                    "authorization",
                    format!("Bearer {}", test_token_for_role("viewer")),
                )
                .header("content-type", "application/json")
                .body(Body::from(body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(viewer_response.status(), StatusCode::FORBIDDEN);

    // First admin call revokes the node's active serial.
    let first = app
        .clone()
        .oneshot(
            axum::http::Request::post("/v1/nodes/revoke-certificate")
                .header("authorization", format!("Bearer {}", test_admin_token()))
                .header("content-type", "application/json")
                .body(Body::from(body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(first.into_body(), 64 * 1024)
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(parsed["certificate_serial"], "0a3f7b2c");
    assert_eq!(parsed["already_revoked"], false);

    // Repeat: same serial, 200, flagged idempotent.
    let second = app
        .oneshot(
            axum::http::Request::post("/v1/nodes/revoke-certificate")
                .header("authorization", format!("Bearer {}", test_admin_token()))
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(second.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(second.into_body(), 64 * 1024)
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(parsed["already_revoked"], true);

    let repo = chv_controlplane_store::CertificateRevocationRepository::new(pool);
    let rows = repo.list_for_node("node-revoke").await.unwrap();
    assert_eq!(
        rows.len(),
        1,
        "idempotent revocation must not duplicate rows"
    );
    assert_eq!(rows[0].certificate_serial, "0a3f7b2c");
    assert_eq!(rows[0].revoked_by.as_deref(), Some("admin"));
}

/// H2 (#661 review): explicit serial input must be the canonical DB value.
/// Operators copying `openssl x509 -serial` (HEX DER bytes, 16+ chars) used to
/// get a 200 and a denylist row that matched no certificate. Uppercase input is
/// normalized; malformed/openssl-shaped input is a clear 400.
#[tokio::test]
async fn revoke_certificate_serial_shape_is_validated() {
    use axum::body::Body;
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_id = NodeId::new("node-serial-shape").unwrap();
    NodeRepository::new(pool.clone())
        .upsert_node(&NodeUpsertInput {
            node_id,
            hostname: "host-serial-shape".into(),
            display_name: "node-serial-shape".into(),
            certificate_serial: Some("0a3f7b2c".into()),
            server_certificate_serial: None,
            agent_version: None,
            control_plane_version: None,
            agent_transport: None,
            agent_grpc_address: None,
            agent_grpc_port: None,
            agent_advertise_addr: None,
            enrolled_unix_ms: 1_000,
            last_seen_unix_ms: 1_000,
        })
        .await
        .unwrap();

    let app = crate::api::router::admin_router(
        test_app_state(pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );

    let post = |body: serde_json::Value| {
        axum::http::Request::post("/v1/nodes/revoke-certificate")
            .header("authorization", format!("Bearer {}", test_admin_token()))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };

    for bad in [
        "0a3f7b2c2f9e1b4d6a", // openssl -serial HEX DER rendering
        "0a3f7b2",            // too short
        "0a3f7b2cg",          // not hex
        "node-serial-shape",  // pasted node id
    ] {
        let response = app
            .clone()
            .oneshot(post(serde_json::json!({
                "node_id": "node-serial-shape",
                "certificate_serial": bad,
                "reason": "shape test",
            })))
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "serial {bad:?} must be rejected"
        );
        let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let message = parsed["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("canonical CHV serial"),
            "400 must explain the canonical serial; got: {message}"
        );
    }

    // Uppercase is normalized to the stored lowercase form.
    let response = app
        .oneshot(post(serde_json::json!({
            "node_id": "node-serial-shape",
            "certificate_serial": "0A3F7B2C",
            "reason": "uppercase shape",
        })))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(parsed["certificate_serial"], "0a3f7b2c");

    let repo = chv_controlplane_store::CertificateRevocationRepository::new(pool);
    assert!(repo.get("0a3f7b2c").await.unwrap().is_some());
    assert!(
        repo.get("0A3F7B2C").await.unwrap().is_none(),
        "only the normalized lowercase serial is stored"
    );
}

/// Default revocation contains the node: both current identities are denylisted
/// in one call, one audit event names each newly denied serial, and a retry is
/// idempotent (no additional events).
#[tokio::test]
async fn revoke_certificate_default_denylists_all_identities_and_audits_each_new_serial() {
    use axum::body::Body;
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    seed_node_with_dual_serials_and_transport(
        &node_repo,
        "node-dual-revoke",
        Some("0c1d2e3f"),
        Some("0d2e3f40"),
        None,
        None,
        None,
    )
    .await;

    let app = crate::api::router::admin_router(
        test_app_state(pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );
    let post = |body: serde_json::Value| {
        axum::http::Request::post("/v1/nodes/revoke-certificate")
            .header("authorization", format!("Bearer {}", test_admin_token()))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let body = serde_json::json!({
        "node_id": "node-dual-revoke",
        "reason": "host compromise"
    });

    let response = app.clone().oneshot(post(body.clone())).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(parsed["certificate_serial"], "0c1d2e3f");
    assert_eq!(
        parsed["revoked_serials"],
        serde_json::json!(["0c1d2e3f", "0d2e3f40"]),
        "the default must target both current node identities"
    );
    assert_eq!(
        parsed["newly_revoked_serials"],
        serde_json::json!(["0c1d2e3f", "0d2e3f40"])
    );
    assert_eq!(parsed["legacy_client_only"], false);
    assert_eq!(parsed["already_revoked"], false);

    let repo = chv_controlplane_store::CertificateRevocationRepository::new(pool.clone());
    let rows = repo.list_for_node("node-dual-revoke").await.unwrap();
    assert_eq!(rows.len(), 2, "both serials must be denied");
    assert!(repo.is_revoked("0c1d2e3f").await.unwrap());
    assert!(repo.is_revoked("0d2e3f40").await.unwrap());

    let audit_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events \
         WHERE event_type = 'Audit' AND resource_kind = 'node' \
           AND resource_id = 'node-dual-revoke'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        audit_count, 2,
        "the default emits one audit event per newly denied serial"
    );
    let messages: Vec<String> = sqlx::query_scalar(
        "SELECT message FROM events \
         WHERE event_type = 'Audit' AND resource_id = 'node-dual-revoke' \
         ORDER BY message",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(
        messages.iter().any(|message| message.contains("0c1d2e3f")),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|message| message.contains("0d2e3f40")),
        "{messages:?}"
    );

    // Retry: still success, no new denial, no additional audit events.
    let retry = app.oneshot(post(body)).await.unwrap();
    assert_eq!(retry.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(retry.into_body(), 64 * 1024)
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(parsed["already_revoked"], true);
    assert_eq!(parsed["newly_revoked_serials"], serde_json::json!([]));
    assert_eq!(
        parsed["revoked_serials"],
        serde_json::json!(["0c1d2e3f", "0d2e3f40"]),
        "a retry still reports the identities this request targets"
    );
    let audit_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events \
         WHERE event_type = 'Audit' AND resource_id = 'node-dual-revoke'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(audit_count, 2, "a retry must not inflate the journal");
}

#[tokio::test]
async fn revoke_certificate_revokes_per_node_credential_in_default_and_explicit_paths() {
    use axum::body::Body;
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    seed_node_with_dual_serials_and_transport(
        &node_repo,
        "node-cred-revoke",
        Some("0a1b2c3d"),
        Some("0b2c3d4e"),
        None,
        None,
        None,
    )
    .await;
    seed_node_with_dual_serials_and_transport(
        &node_repo,
        "node-cred-explicit",
        Some("1a2b3c4d"),
        Some("1b2c3d4e"),
        None,
        None,
        None,
    )
    .await;
    let credential_repo = NodeAgentCredentialRepository::with_crypto(
        pool.clone(),
        chv_controlplane_store::test_util::test_credential_encryption(),
    );
    let revoked_default = credential_repo
        .issue_or_rotate("node-cred-revoke", Some("enrollment"))
        .await
        .unwrap();
    let revoked_explicit = credential_repo
        .issue_or_rotate("node-cred-explicit", Some("enrollment"))
        .await
        .unwrap();
    assert_ne!(
        revoked_default.credential.secret,
        revoked_explicit.credential.secret
    );

    let app = crate::api::router::admin_router(
        test_app_state(pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );
    let post = |body: serde_json::Value| {
        axum::http::Request::post("/v1/nodes/revoke-certificate")
            .header("authorization", format!("Bearer {}", test_admin_token()))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };

    // Default (whole-node) containment revokes the active credential and names
    // its id in the response and audit evidence without leaking the secret.
    let response = app
        .clone()
        .oneshot(post(serde_json::json!({
            "node_id": "node-cred-revoke",
            "reason": "host compromise"
        })))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        parsed["revoked_credential_ids"],
        serde_json::json!([revoked_default.credential.credential_id])
    );
    assert!(credential_repo
        .get_active("node-cred-revoke")
        .await
        .unwrap()
        .is_none());
    // The other node's credential is not part of the containment.
    assert_eq!(
        credential_repo
            .get_active("node-cred-explicit")
            .await
            .unwrap()
            .unwrap()
            .credential,
        revoked_explicit.credential
    );
    let rows = credential_repo
        .list_for_node("node-cred-revoke")
        .await
        .unwrap();
    assert_eq!(rows[0].revoked_reason.as_deref(), Some("host compromise"));
    assert_eq!(rows[0].revoked_by.as_deref(), Some("admin"));

    let details: Vec<String> = sqlx::query_scalar(
        "SELECT details FROM events WHERE event_type = 'Audit' AND resource_id = 'node-cred-revoke' AND details IS NOT NULL",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(
        !details.is_empty(),
        "revocation audit evidence must be written"
    );
    for detail in &details {
        let value: serde_json::Value = serde_json::from_str(detail).unwrap();
        assert_eq!(
            value["revoked_node_credential_ids"],
            serde_json::json!([revoked_default.credential.credential_id])
        );
        assert!(
            !detail.contains(&revoked_default.credential.secret),
            "credential secret must never appear in audit details"
        );
    }

    // Explicit serial path revokes the node-bound credential when the serial
    // matches the node's current identity, atomically with the denylist row,
    // and records both in the audit evidence without leaking the secret.
    let response = app
        .clone()
        .oneshot(post(serde_json::json!({
            "node_id": "node-cred-explicit",
            "certificate_serial": "1a2b3c4d",
            "reason": "current leaf compromise"
        })))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        parsed["revoked_credential_ids"],
        serde_json::json!([revoked_explicit.credential.credential_id])
    );
    assert!(credential_repo
        .get_active("node-cred-explicit")
        .await
        .unwrap()
        .is_none());
    let explicit_details: Vec<String> = sqlx::query_scalar(
        "SELECT details FROM events WHERE event_type = 'Audit' AND resource_id = 'node-cred-explicit' AND details IS NOT NULL",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(explicit_details.len(), 1);
    let detail: serde_json::Value = serde_json::from_str(&explicit_details[0]).unwrap();
    assert_eq!(
        detail["certificate_serials"],
        serde_json::json!(["1a2b3c4d"])
    );
    assert_eq!(
        detail["revoked_node_credential_ids"],
        serde_json::json!([revoked_explicit.credential.credential_id])
    );
    assert!(!explicit_details[0].contains(&revoked_explicit.credential.secret));
    assert!(
        chv_controlplane_store::CertificateRevocationRepository::new(pool.clone())
            .is_revoked("1a2b3c4d")
            .await
            .unwrap()
    );

    // Retry is idempotent: no new revocation and no duplicate audit event.
    let retry = app
        .oneshot(post(serde_json::json!({
            "node_id": "node-cred-explicit",
            "certificate_serial": "1a2b3c4d",
            "reason": "retry"
        })))
        .await
        .unwrap();
    assert_eq!(retry.status(), StatusCode::OK);
    let audit_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events \
         WHERE event_type = 'Audit' AND resource_id = 'node-cred-explicit'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(audit_count, 1, "a retry must not duplicate the audit event");
}

#[tokio::test]
async fn revoke_certificate_explicit_stale_serial_keeps_active_credential_and_audits() {
    use axum::body::Body;
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    seed_node_with_dual_serials_and_transport(
        &node_repo,
        "node-cred-stale",
        Some("2a2b2c2d"),
        Some("2b2c2d2e"),
        None,
        None,
        None,
    )
    .await;
    let node_id = NodeId::new("node-cred-stale").unwrap();
    assert!(node_repo
        .rotate_certificate_serials(&node_id, "2a2b2c2d", "3a2b2c2d", Some("3b2c2d2e"), None,)
        .await
        .unwrap());
    let credential_repo = NodeAgentCredentialRepository::with_crypto(
        pool.clone(),
        chv_controlplane_store::test_util::test_credential_encryption(),
    );
    let active = credential_repo
        .issue_or_rotate("node-cred-stale", Some("enrollment"))
        .await
        .unwrap();

    let app = crate::api::router::admin_router(
        test_app_state(pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );
    let post = |body: serde_json::Value| {
        axum::http::Request::post("/v1/nodes/revoke-certificate")
            .header("authorization", format!("Bearer {}", test_admin_token()))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };

    // Previous (stale) client serial: denylisted only; the healthy active
    // credential stays usable.
    let response = app
        .clone()
        .oneshot(post(serde_json::json!({
            "node_id": "node-cred-stale",
            "certificate_serial": "2a2b2c2d",
            "reason": "stale leaf"
        })))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(parsed["revoked_credential_ids"], serde_json::json!([]));
    assert_eq!(
        credential_repo
            .get_active("node-cred-stale")
            .await
            .unwrap()
            .unwrap()
            .credential,
        active.credential
    );

    // Nonexistent serial: also leaves the active credential alive.
    let response = app
        .clone()
        .oneshot(post(serde_json::json!({
            "node_id": "node-cred-stale",
            "certificate_serial": "deadbeef",
            "reason": "typo stale leaf"
        })))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(parsed["revoked_credential_ids"], serde_json::json!([]));
    assert_eq!(
        credential_repo
            .get_active("node-cred-stale")
            .await
            .unwrap()
            .unwrap()
            .credential,
        active.credential
    );

    let stale_details: Vec<String> = sqlx::query_scalar(
        "SELECT details FROM events WHERE event_type = 'Audit' AND resource_id = 'node-cred-stale' AND details IS NOT NULL ORDER BY message",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(stale_details.len(), 2);
    for detail in &stale_details {
        let value: serde_json::Value = serde_json::from_str(detail).unwrap();
        assert_eq!(value["revoked_node_credential_ids"], serde_json::json!([]));
        assert!(!detail.contains(&active.credential.secret));
    }

    // Current serial still retires the credential.
    let response = app
        .oneshot(post(serde_json::json!({
            "node_id": "node-cred-stale",
            "certificate_serial": "3a2b2c2d",
            "reason": "current leaf compromise"
        })))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        parsed["revoked_credential_ids"],
        serde_json::json!([active.credential.credential_id])
    );
    assert!(credential_repo
        .get_active("node-cred-stale")
        .await
        .unwrap()
        .is_none());
}

/// A node that rotated before compromise has older serials that are neither
/// current nor the single recorded predecessor. The default containment must
/// denylist the whole issuance history, not just the active pair.
#[tokio::test]
async fn revoke_certificate_default_includes_superseded_generations() {
    use axum::body::Body;
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    seed_node_with_dual_serials_and_transport(
        &node_repo,
        "node-history-revoke",
        Some("1a2b3c4d"),
        Some("2b3c4d5e"),
        None,
        None,
        None,
    )
    .await;
    let node_id = NodeId::new("node-history-revoke").unwrap();
    assert!(node_repo
        .rotate_certificate_serials(&node_id, "1a2b3c4d", "3c4d5e6f", Some("4d5e6f70"), None)
        .await
        .unwrap());
    assert!(node_repo
        .rotate_certificate_serials(&node_id, "3c4d5e6f", "5e6f7081", Some("6f708192"), None)
        .await
        .unwrap());

    let app = crate::api::router::admin_router(
        test_app_state(pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );
    let response = app
        .oneshot(
            axum::http::Request::post("/v1/nodes/revoke-certificate")
                .header("authorization", format!("Bearer {}", test_admin_token()))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "node_id": "node-history-revoke",
                        "reason": "host compromise"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let expected =
        serde_json::json!(["5e6f7081", "6f708192", "3c4d5e6f", "4d5e6f70", "1a2b3c4d", "2b3c4d5e"]);
    assert_eq!(parsed["revoked_serials"], expected);
    assert_eq!(parsed["newly_revoked_serials"], expected);
    assert_eq!(parsed["already_revoked"], false);

    let repo = chv_controlplane_store::CertificateRevocationRepository::new(pool.clone());
    for serial in [
        "1a2b3c4d", "2b3c4d5e", "3c4d5e6f", "4d5e6f70", "5e6f7081", "6f708192",
    ] {
        assert!(
            repo.is_revoked(serial).await.unwrap(),
            "{serial} must be denied"
        );
    }
    assert_eq!(
        repo.list_for_node("node-history-revoke")
            .await
            .unwrap()
            .len(),
        6
    );
    let audit_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events \
         WHERE event_type = 'Audit' AND resource_id = 'node-history-revoke'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(audit_count, 6, "one audit event per newly denied serial");
}

/// An explicit serial keeps single-serial semantics: it can retire a stale
/// leaf without denylisting the node's other current identity.
#[tokio::test]
async fn revoke_certificate_explicit_serial_keeps_the_other_identity_live() {
    use axum::body::Body;
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    seed_node_with_dual_serials_and_transport(
        &node_repo,
        "node-explicit-revoke",
        Some("0e3f4051"),
        Some("0f405162"),
        None,
        None,
        None,
    )
    .await;

    let app = crate::api::router::admin_router(
        test_app_state(pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );
    let response = app
        .oneshot(
            axum::http::Request::post("/v1/nodes/revoke-certificate")
                .header("authorization", format!("Bearer {}", test_admin_token()))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "node_id": "node-explicit-revoke",
                        "certificate_serial": "0e3f4051",
                        "reason": "stale leaf"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(parsed["revoked_serials"], serde_json::json!(["0e3f4051"]));
    assert_eq!(
        parsed["newly_revoked_serials"],
        serde_json::json!(["0e3f4051"])
    );
    assert_eq!(parsed["legacy_client_only"], false);

    let repo = chv_controlplane_store::CertificateRevocationRepository::new(pool);
    assert!(repo.is_revoked("0e3f4051").await.unwrap());
    assert!(
        !repo.is_revoked("0f405162").await.unwrap(),
        "an explicit serial must not take down the other current identity"
    );
}

/// The node list is the operator's signal: a denylisted current serial is
/// flagged and forced unschedulable, while a healthy peer stays schedulable.
#[tokio::test]
async fn node_list_flags_a_revoked_identity_as_unschedulable() {
    use axum::body::Body;
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-revoked-list",
        "TenantReady",
        Some(0),
        Some(0),
        Some("0c1d2e3f"),
    )
    .await;
    sqlx::query(
        "UPDATE nodes SET server_certificate_serial = '0d2e3f40' \
         WHERE node_id = 'node-revoked-list'",
    )
    .execute(&pool)
    .await
    .unwrap();
    // Revoke the *server* serial only: the list must check both identities.
    sqlx::query(
        "INSERT INTO node_certificate_revocations \
         (certificate_serial, node_id, reason) VALUES ('0d2e3f40', 'node-revoked-list', 'test')",
    )
    .execute(&pool)
    .await
    .unwrap();
    seed_e02_node(
        &pool,
        "node-live-list",
        "TenantReady",
        Some(0),
        Some(0),
        Some("0e3f4051"),
    )
    .await;

    let app = crate::api::router::admin_router(
        test_app_state(pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );
    let response = app
        .oneshot(
            axum::http::Request::post("/v1/nodes")
                .header("authorization", format!("Bearer {}", test_admin_token()))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({"page": 1, "page_size": 50, "filters": {}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let items = parsed["items"].as_array().expect("items array");

    let revoked = items
        .iter()
        .find(|item| item["node_id"] == "node-revoked-list")
        .expect("revoked node in list");
    assert_eq!(revoked["identity_revoked"], true);
    assert_eq!(revoked["schedulable"], false);
    assert_eq!(revoked["placement"]["schedulable"], false);

    let live = items
        .iter()
        .find(|item| item["node_id"] == "node-live-list")
        .expect("healthy node in list");
    assert_eq!(live["identity_revoked"], false);
    assert_eq!(
        live["schedulable"], true,
        "the revocation flag must not make a healthy peer unschedulable"
    );
}

/// Revocation is visible on the very next list read, even when a list body was
/// already cached, and the cached overview entries are invalidated. The list
/// route renders clock- and denylist-derived facts, so it must not serve a
/// previously rendered body.
#[tokio::test]
async fn node_list_reflects_a_revocation_immediately_and_invalidates_cached_views() {
    use axum::body::Body;
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-warm-revoke",
        "TenantReady",
        Some(0),
        Some(0),
        Some("1a2b3c4d"),
    )
    .await;
    sqlx::query(
        "UPDATE nodes SET server_certificate_serial = '5e6f7081' \
         WHERE node_id = 'node-warm-revoke'",
    )
    .execute(&pool)
    .await
    .unwrap();

    let state = test_app_state(pool.clone());
    let cache = state.cache.clone();
    // Simulate a warm response cache from an older build/route: the
    // revocation must clear it rather than leave it to the 5 s TTL.
    cache
        .set("nodes:list:1:50", "{\"stale\":true}".to_string())
        .await;
    cache
        .set("overview:test", "{\"stale\":true}".to_string())
        .await;
    let app = crate::api::router::admin_router(
        state,
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );
    let list = |app: axum::Router| async move {
        let response = app
            .oneshot(
                axum::http::Request::post("/v1/nodes")
                    .header("authorization", format!("Bearer {}", test_admin_token()))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({"page": 1, "page_size": 50, "filters": {}}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
    };
    let revoke = |app: axum::Router| async move {
        app.oneshot(
            axum::http::Request::post("/v1/nodes/revoke-certificate")
                .header("authorization", format!("Bearer {}", test_admin_token()))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "node_id": "node-warm-revoke",
                        "reason": "warm list containment"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap()
    };

    let warm = list(app.clone()).await;
    let warm_node = warm["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["node_id"] == "node-warm-revoke")
        .expect("node in warm list");
    assert_eq!(warm_node["identity_revoked"], false);
    assert_eq!(warm_node["schedulable"], true);

    let revoked = revoke(app.clone()).await;
    assert_eq!(revoked.status(), StatusCode::OK);
    assert!(
        cache.get("nodes:list:1:50").await.is_none(),
        "revocation must invalidate every nodes: cache entry"
    );
    assert!(
        cache.get("overview:test").await.is_none(),
        "revocation must invalidate overview cache entries"
    );

    let after = list(app.clone()).await;
    let after_node = after["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["node_id"] == "node-warm-revoke")
        .expect("node after revocation");
    assert_eq!(
        after_node["identity_revoked"], true,
        "the next read must observe the committed denylist row"
    );
    assert_eq!(after_node["schedulable"], false);
    assert_eq!(after_node["placement"]["schedulable"], false);

    // A retry is idempotent: still revoked, still unschedulable, no partial
    // cache state left behind.
    let retry = revoke(app.clone()).await;
    assert_eq!(retry.status(), StatusCode::OK);
    let retry_body = axum::body::to_bytes(retry.into_body(), 64 * 1024)
        .await
        .unwrap();
    let retry_body: serde_json::Value = serde_json::from_slice(&retry_body).unwrap();
    assert_eq!(retry_body["already_revoked"], true);
    let after_retry = list(app).await;
    let after_retry_node = after_retry["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["node_id"] == "node-warm-revoke")
        .expect("node after idempotent retry");
    assert_eq!(after_retry_node["identity_revoked"], true);
    assert_eq!(after_retry_node["schedulable"], false);
}

/// D-CL3: a list read after the heartbeat crosses the 15 s/30 s boundaries
/// must render `suspect`/`unreachable`, never the pre-boundary `healthy`.
#[tokio::test]
async fn node_list_reruns_the_health_projection_after_a_d_cl3_boundary() {
    use axum::body::Body;
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-cl3-age",
        "TenantReady",
        Some(0),
        Some(0),
        Some("22334455"),
    )
    .await;

    let app = crate::api::router::admin_router(
        test_app_state(pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );
    let list = |app: axum::Router| async move {
        let response = app
            .oneshot(
                axum::http::Request::post("/v1/nodes")
                    .header("authorization", format!("Bearer {}", test_admin_token()))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({"page": 1, "page_size": 50, "filters": {}}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
    };
    let node = |body: &serde_json::Value| {
        body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["node_id"] == "node-cl3-age")
            .cloned()
            .expect("node in list")
    };

    let fresh = list(app.clone()).await;
    let fresh = node(&fresh);
    assert_eq!(fresh["health"], "healthy");
    assert_eq!(fresh["placement"]["derived_health"], "healthy");
    assert_eq!(fresh["schedulable"], true);

    sqlx::query(
        "UPDATE node_observed_state \
         SET last_seen_at = strftime('%Y-%m-%dT%H:%M:%SZ','now','-20 seconds') \
         WHERE node_id = 'node-cl3-age'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let suspect = node(&list(app.clone()).await);
    assert_eq!(suspect["placement"]["derived_health"], "suspect");
    assert_ne!(suspect["health"], "healthy");
    assert_eq!(suspect["schedulable"], false);

    sqlx::query(
        "UPDATE node_observed_state \
         SET last_seen_at = strftime('%Y-%m-%dT%H:%M:%SZ','now','-40 seconds') \
         WHERE node_id = 'node-cl3-age'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let unreachable = node(&list(app).await);
    assert_eq!(unreachable["placement"]["derived_health"], "unreachable");
    assert_eq!(unreachable["health"], "unreachable");
    assert_eq!(unreachable["schedulable"], false);
}

/// Regression (CI webui container smoke, G3 round 1): the guest-agent
/// browser pair must merge into the full admin router in BOTH arms.
/// The disabled pair originally carried all five paths in one router
/// passed as both viewer and operator — axum panics with
/// `Overlapping method route` at build time, i.e. a control plane that
/// cannot boot on a default (guest-ingestion-unconfigured) install.
/// No other test boots the full router with the pair mounted, which is
/// exactly how this escaped the local suites.
#[tokio::test]
async fn admin_router_builds_with_guest_agent_pair_in_both_arms() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;

    // --- Disabled arm (the default install / converged-container shape).
    let (viewer, operator) = crate::api::agent_admin::agent_admin_disabled_routers();
    let app = crate::api::router::admin_router_with_guest_agents(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
        Some((viewer, operator)),
        None,
        chv_common::build_info::BuildInfo::unknown(),
    );
    // Building the router already proves no overlap; assert the honest
    // typed 503 through the real viewer middleware + CSRF layer too.
    let token = test_admin_token();
    let response = app
        .oneshot(
            axum::http::Request::post("/v1/monitoring/agents")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(parsed["code"], "guest_ingestion_disabled");

    // --- Enabled arm: the real viewer/operator pair (disjoint paths by
    // construction) must merge into the same outer router too.
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::default();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "chv-test-agent-ca");
    let ca_cert = params.self_signed(&ca_key).unwrap();
    let issuer = Arc::new(
        crate::monitoring_agent::AgentCertificateIssuer::new(
            &ca_cert.pem(),
            &ca_key.serialize_pem(),
        )
        .unwrap(),
    );
    let service = Arc::new(crate::monitoring_agent::MonitoringAgentService::new(
        chv_controlplane_store::MonitoringAgentRepository::new(test_db.pool.clone()),
        issuer,
        None,
        chv_monitoring_store::MonitoringHealth::new(),
        chv_controlplane_store::EventRepository::new(test_db.pool.clone()),
        Default::default(),
        None,
    ));
    let admin_state = Arc::new(crate::api::agent_admin::AgentAdminState {
        service,
        offline_after_ms: 300_000,
        enrollment_grace_ms: 600_000,
        renewal_window_ms: 86_400_000,
    });
    let _ = crate::api::router::admin_router_with_guest_agents(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
        Some((
            crate::api::agent_admin::agent_viewer_router(admin_state.clone()),
            crate::api::agent_admin::agent_operator_router(admin_state),
        )),
        None,
        chv_common::build_info::BuildInfo::unknown(),
    );
}

/// #658 review H1/H2 regression: the audit layer must wrap the FULL
/// production router — the guest-agent browser routes, the CP admin
/// and `/internal` surfaces, the legacy `/api/v1` backup surface, and
/// the outer fallback — not just the BFF's `/v1` routes. Before the
/// fix the audit middleware lived only inside `bff_router`, so every
/// privileged mutation outside `/v1` (and every unmatched non-safe
/// path, which the outer `.fallback` handled outside the BFF's own
/// layered fallback) bypassed the trail entirely. The fix mounts
/// `bff_router_unaudited` inside `admin_router_with_guest_agents` and
/// applies audit at the outermost layer, after fallback registration;
/// this test pins that contract end-to-end against the real router.
#[tokio::test]
async fn production_router_audits_all_privileged_surfaces_exactly_once() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();

    async fn rows_for(pool: &chv_controlplane_store::StorePool, path: &str) -> Vec<AuditLogRow> {
        sqlx::query_as::<_, AuditLogRow>(
            "SELECT * FROM audit_log WHERE path = ? ORDER BY occurred_at_ms DESC, audit_id DESC",
        )
        .bind(path)
        .fetch_all(pool)
        .await
        .expect("query audit rows")
    }

    // The full production shape: guest-agent browser pair mounted
    // (disabled arm → typed 503s), webui off so the fallback is the
    // JSON 404 handler — the same fallback that used to sit outside
    // the audit layer.
    let (viewer, operator) = crate::api::agent_admin::agent_admin_disabled_routers();
    let app = crate::api::router::admin_router_with_guest_agents(
        test_app_state(pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
        Some((viewer, operator)),
        None,
        chv_common::build_info::BuildInfo::unknown(),
    );
    let token = test_admin_token();

    // (a) Unknown non-safe /v1 path: unrouted, so it is answered by the
    // PRODUCTION fallback — this exact request wrote zero rows before
    // the fix. Fail-closed classification must record it (anonymous
    // probing leaves a trace).
    let response = app
        .clone()
        .oneshot(
            axum::http::Request::post("/v1/future-privileged-write")
                .header("content-type", "application/json")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let rows = rows_for(&pool, "/v1/future-privileged-write").await;
    assert_eq!(
        rows.len(),
        1,
        "unknown non-safe /v1 POST through the production fallback must write a row"
    );
    assert_eq!(rows[0].action, "future-privileged-write.post");
    assert_eq!(rows[0].status_code, 404);
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].actor_id, "anonymous");

    // (b) CP admin surface: a routed mutation outside the BFF router.
    // "m-1" does not exist → 404 from the handler, and the attempt is
    // still recorded with the real actor.
    let response = app
        .clone()
        .oneshot(
            axum::http::Request::post("/admin/migrations/m-1/cancel")
                .header("authorization", format!("Bearer {token}"))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    // The cancel handler now owns the transaction and commits the audit
    // evidence as an outbox row; the 404 outcome is pre-stamped, and the
    // direct audit_log stays empty until the dispatcher drains it.
    assert!(
        rows_for(&pool, "/admin/migrations/m-1/cancel")
            .await
            .is_empty(),
        "the adopted cancel row must not be written directly by the middleware"
    );
    let outbox_rows = monitoring_outbox_rows(&pool).await;
    assert_eq!(outbox_rows.len(), 1);
    let cancel_payload = outbox_rows[0]
        .parse_payload()
        .expect("migration cancel outbox payload parses");
    assert_eq!(cancel_payload.action, "migration.cancel");
    assert_eq!(cancel_payload.path, "/admin/migrations/m-1/cancel");
    assert_eq!(cancel_payload.resource_kind.as_deref(), Some("migration"));
    assert_eq!(cancel_payload.resource_id.as_deref(), Some("m-1"));
    assert_eq!(cancel_payload.actor_id, "test-admin-id");
    assert_eq!(cancel_payload.actor_role, "admin");
    assert_eq!(cancel_payload.outcome, "failed");
    assert_eq!(cancel_payload.status_code, 404);

    // (b) /internal surface: the bootstrap-token seed only accepts
    // loopback ConnectInfo; the request injects it the same way the
    // TLS PeerInjectService now does (see tls.rs, review M1).
    let mut request = axum::http::Request::post("/internal/bootstrap-token")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            r#"{"token":"regression-test-token"}"#,
        ))
        .unwrap();
    request.extensions_mut().insert(axum::extract::ConnectInfo(
        "127.0.0.1:54321".parse::<std::net::SocketAddr>().unwrap(),
    ));
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        rows_for(&pool, "/internal/bootstrap-token")
            .await
            .is_empty(),
        "the adopted bootstrap-token seed row must not be written directly"
    );
    let outbox_rows = monitoring_outbox_rows(&pool).await;
    assert_eq!(outbox_rows.len(), 2);
    let seed_payload = outbox_rows
        .iter()
        .map(|row| row.parse_payload().expect("outbox payload parses"))
        .find(|payload| payload.path == "/internal/bootstrap-token")
        .expect("bootstrap-token outbox row committed");
    assert_eq!(seed_payload.action, "bootstrap_token.seed");
    // The durable resource identifier is the SHA-256 of the token, never
    // the plaintext supplied in the request body.
    assert_eq!(
        seed_payload.resource_kind.as_deref(),
        Some("bootstrap_token")
    );
    assert_eq!(
        seed_payload.resource_id.as_deref(),
        Some(chv_common::sha256_hex("regression-test-token").as_str())
    );
    assert_ne!(
        seed_payload.resource_id.as_deref(),
        Some("regression-test-token")
    );
    assert_eq!(seed_payload.status_code, 200);
    assert_eq!(seed_payload.outcome, "success");

    // (b) Guest-agent browser surface (operator tier, disabled arm):
    // the 503 is typed, and the attempt is recorded.
    let response = app
        .clone()
        .oneshot(
            axum::http::Request::post("/v1/monitoring/agents/revoke")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let rows = rows_for(&pool, "/v1/monitoring/agents/revoke").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].action, "agent.revoke");
    assert_eq!(rows[0].resource_kind.as_deref(), Some("monitoring_agent"));
    assert_eq!(rows[0].status_code, 503);

    // (c) A routed BFF mutation: audited EXACTLY once — the outer layer
    // must not double-count what the /v1 surface already records.
    let response = app
        .clone()
        .oneshot(
            axum::http::Request::post("/v1/users/create")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    serde_json::json!({
                        "username": "prod-audit-user",
                        "password": "Sup3rSecretPassw0rd!",
                        "role": "viewer"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let created_user_id: String =
        sqlx::query_scalar("SELECT user_id FROM users WHERE username = 'prod-audit-user'")
            .fetch_one(&pool)
            .await
            .expect("created user id");
    // `/v1/users/create` is an outbox-adopted mutation (#706 PR 2): the
    // handler commits its row into `audit_outbox` with the mutation and
    // the middleware's check-or-insert skips the direct insert. Until the
    // dispatcher runs, `audit_log` is (correctly) still empty.
    assert!(
        rows_for(&pool, "/v1/users/create").await.is_empty(),
        "the adopted row must not be written directly by the middleware"
    );
    let outbox = chv_controlplane_store::AuditOutboxRepository::new(pool.clone());
    let (pending, _) = outbox
        .pending_stats(chv_common::now_unix_ms())
        .await
        .expect("outbox stats");
    assert_eq!(
        pending, 3,
        "migration cancel, bootstrap seed, and user create each hold one pending row"
    );
    // One real dispatcher pass (the same worker mounted in production).
    let dispatcher =
        crate::audit_outbox_dispatcher::AuditOutboxDispatcher::new(outbox, 7 * 86_400_000);
    let dispatched = dispatcher
        .dispatch_pass(chv_common::now_unix_ms() + 1)
        .await
        .expect("dispatch pass");
    assert_eq!(dispatched, 3);

    let bootstrap_hash = chv_common::sha256_hex("regression-test-token");
    let expected = [
        (
            "/admin/migrations/m-1/cancel",
            "migration.cancel",
            "migration",
            "m-1",
            "failed",
            404,
        ),
        (
            "/internal/bootstrap-token",
            "bootstrap_token.seed",
            "bootstrap_token",
            bootstrap_hash.as_str(),
            "success",
            200,
        ),
        (
            "/v1/users/create",
            "user.create",
            "user",
            created_user_id.as_str(),
            "success",
            200,
        ),
    ];
    for (path, action, resource_kind, resource_id, outcome, status_code) in expected {
        let rows = rows_for(&pool, path).await;
        assert_eq!(
            rows.len(),
            1,
            "{path} must be audited exactly once — no double audit"
        );
        assert_eq!(rows[0].action, action);
        assert_eq!(rows[0].resource_kind.as_deref(), Some(resource_kind));
        assert_eq!(rows[0].resource_id.as_deref(), Some(resource_id));
        assert_eq!(rows[0].outcome, outcome);
        assert_eq!(rows[0].status_code, status_code);
    }

    let rows = rows_for(&pool, "/v1/users/create").await;
    assert_eq!(rows[0].actor_id, "test-admin-id");

    // Reads stay out of the trail, and the five mutations above are the
    // COMPLETE table contents — nothing extra, nothing duplicated.
    let response = app
        .clone()
        .oneshot(
            axum::http::Request::get("/health")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(total, 5, "exactly the five audited attempts above");
    assert!(rows_for(&pool, "/health").await.is_empty());
}

// ---------------------------------------------------------------------------
// #1056 — control-plane admin/internal/legacy mutations commit their audit
// evidence in the same transaction as the local state change.
// ---------------------------------------------------------------------------

async fn cp_test_post(
    app: &axum::Router,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
    loopback: bool,
) -> axum::response::Response {
    use tower::ServiceExt;
    let mut builder = axum::http::Request::builder().method("POST").uri(path);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    let mut request = builder
        .body(axum::body::Body::from(body.unwrap_or("").to_string()))
        .unwrap();
    if loopback {
        request.extensions_mut().insert(axum::extract::ConnectInfo(
            "127.0.0.1:54321".parse::<std::net::SocketAddr>().unwrap(),
        ));
    }
    app.clone().oneshot(request).await.unwrap()
}

async fn dispatch_pending_cp_outbox(pool: &StorePool) -> usize {
    let rows = monitoring_outbox_rows(pool).await;
    let due_at_ms = rows
        .iter()
        .filter(|row| row.status == AUDIT_OUTBOX_PENDING)
        .map(|row| row.created_at_ms)
        .max()
        .unwrap_or(0)
        + 1;
    let dispatcher = crate::audit_outbox_dispatcher::AuditOutboxDispatcher::new(
        AuditOutboxRepository::new(pool.clone()),
        7 * 86_400_000,
    );
    dispatcher
        .dispatch_pass(due_at_ms)
        .await
        .expect("dispatch cp outbox")
}

async fn seed_migration_row_for_cancel(pool: &StorePool, migration_id: &str, phase: &str) {
    let vm_id = format!("vm-{migration_id}");
    let operation_id = format!("op-{migration_id}");
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, ?)")
        .bind(&vm_id)
        .bind(&vm_id)
        .execute(pool)
        .await
        .expect("seed migration vm");
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status) \
         VALUES (?, ?, 'vm', ?, 'MigrateVm', 'Pending')",
    )
    .bind(&operation_id)
    .bind(&operation_id)
    .bind(&vm_id)
    .execute(pool)
    .await
    .expect("seed migration operation");
    sqlx::query(
        r#"INSERT INTO migrations
           (migration_id, operation_id, vm_id, source_node_id, destination_node_id, phase)
           VALUES (?, ?, ?, 'node-a', 'node-b', ?)"#,
    )
    .bind(migration_id)
    .bind(&operation_id)
    .bind(&vm_id)
    .bind(phase)
    .execute(pool)
    .await
    .expect("seed migration row");
}

fn cp_admin_app(pool: StorePool) -> axum::Router {
    crate::api::router::admin_router(
        test_app_state(pool),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    )
}

#[tokio::test]
async fn force_release_route_commits_outbox_replays_and_dispatches_exactly_once() {
    use axum::http::StatusCode;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_node_without_inventory(&pool, "node-a").await;
    seed_volume_on_node(&pool, "vol-force", "node-a").await;
    let repo = VolumeLeaseRepository::new(pool.clone());
    repo.acquire(
        &ResourceId::new("vol-force").unwrap(),
        &NodeId::new("node-a").unwrap(),
        "op-force",
        chv_controlplane_store::LeasePurpose::Write,
        1_000,
    )
    .await
    .expect("acquire force-release lease");
    sqlx::query("UPDATE volume_lease SET state = 'fenced' WHERE volume_id = 'vol-force'")
        .execute(&pool)
        .await
        .expect("mark lease fenced");
    let app = cp_admin_app(pool.clone());
    let body = serde_json::json!({
        "holder_node_id": "node-a",
        "epoch": 1,
        "confirm_holder_node_id": "node-a",
        "reason": "inspected the export; holder confirmed stopped",
        "confirm": "force-release",
    })
    .to_string();

    let response = cp_test_post(
        &app,
        "/admin/volumes/vol-force/lease/force-release",
        Some(&test_admin_token()),
        Some(&body),
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let parsed_body: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(parsed_body["cleared"], true);

    let (state, released, reason): (String, Option<i64>, Option<String>) = sqlx::query_as(
        "SELECT state, released_unix_ms, release_reason FROM volume_lease \
         WHERE volume_id = 'vol-force' ORDER BY lease_id DESC LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("read force-released lease");
    assert_eq!(state, "fenced");
    assert!(released.is_some(), "lease must be durably cleared");
    assert!(reason
        .as_deref()
        .is_some_and(|r| r.contains("operator-force-release: test-admin-id:")));

    // Crash boundary: mutation + pending evidence committed, dispatcher not
    // yet run, no direct row from the middleware.
    assert!(
        monitoring_route_audit_rows(&pool, "/admin/volumes/vol-force/lease/force-release")
            .await
            .is_empty(),
        "adopted force-release must not write a direct audit row"
    );
    let outbox = monitoring_outbox_rows(&pool).await;
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].status, AUDIT_OUTBOX_PENDING);
    let payload = outbox[0].parse_payload().expect("payload parses");
    assert_eq!(payload.action, "volume.force_release");
    assert_eq!(payload.path, "/admin/volumes/vol-force/lease/force-release");
    assert_eq!(payload.resource_kind.as_deref(), Some("volume"));
    assert_eq!(payload.resource_id.as_deref(), Some("vol-force"));
    assert_eq!(payload.actor_id, "test-admin-id");
    assert_eq!(payload.actor_role, "admin");
    assert_eq!(payload.outcome, "success");
    assert_eq!(payload.status_code, 200);

    assert_eq!(dispatch_pending_cp_outbox(&pool).await, 1);
    let rows =
        monitoring_route_audit_rows(&pool, "/admin/volumes/vol-force/lease/force-release").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].audit_id, outbox[0].audit_id);
    assert_eq!(rows[0].action, "volume.force_release");
    assert_eq!(rows[0].resource_id.as_deref(), Some("vol-force"));
    assert_eq!(rows[0].status_code, 200);
    assert_eq!(rows[0].outcome, "success");
    assert_eq!(dispatch_pending_cp_outbox(&pool).await, 0);
    assert_eq!(
        monitoring_route_audit_rows(&pool, "/admin/volumes/vol-force/lease/force-release")
            .await
            .len(),
        1
    );

    // Idempotent replay: the lease is already cleared, the response reports
    // cleared=false, and a fresh request still gets its own durable evidence
    // row (no duplicate for the first request).
    let response = cp_test_post(
        &app,
        "/admin/volumes/vol-force/lease/force-release",
        Some(&test_admin_token()),
        Some(&body),
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let replay_body: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(replay_body["cleared"], false);
    let outbox = monitoring_outbox_rows(&pool).await;
    assert_eq!(outbox.len(), 2);
    let replay_row = outbox
        .iter()
        .find(|row| row.status == AUDIT_OUTBOX_PENDING)
        .expect("replay evidence is pending");
    let replay_payload = replay_row.parse_payload().expect("replay payload parses");
    assert_eq!(replay_payload.action, "volume.force_release");
    assert_eq!(replay_payload.resource_kind.as_deref(), Some("volume"));
    assert_eq!(replay_payload.resource_id.as_deref(), Some("vol-force"));
    assert_eq!(replay_payload.outcome, "success");
    assert_eq!(replay_payload.status_code, 200);
    assert_ne!(replay_row.audit_id, outbox[0].audit_id);
    assert_eq!(
        monitoring_route_audit_rows(&pool, "/admin/volumes/vol-force/lease/force-release")
            .await
            .len(),
        1,
        "replay must not duplicate the already-dispatched row before dispatch"
    );
    assert_eq!(dispatch_pending_cp_outbox(&pool).await, 1);
    let rows =
        monitoring_route_audit_rows(&pool, "/admin/volumes/vol-force/lease/force-release").await;
    assert_eq!(rows.len(), 2, "one row per accepted admin request");
}

#[tokio::test]
async fn force_release_route_rolls_back_when_outbox_enqueue_fails() {
    use axum::http::StatusCode;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_node_without_inventory(&pool, "node-a").await;
    seed_volume_on_node(&pool, "vol-force", "node-a").await;
    let repo = VolumeLeaseRepository::new(pool.clone());
    repo.acquire(
        &ResourceId::new("vol-force").unwrap(),
        &NodeId::new("node-a").unwrap(),
        "op-force",
        chv_controlplane_store::LeasePurpose::Write,
        1_000,
    )
    .await
    .expect("acquire force-release lease");
    sqlx::query("UPDATE volume_lease SET state = 'suspect', violation_reason = 'write_unfenced: test' WHERE volume_id = 'vol-force'")
        .execute(&pool)
        .await
        .expect("mark lease suspect");
    sqlx::query("DROP TABLE audit_outbox")
        .execute(&pool)
        .await
        .expect("drop outbox table");
    let app = cp_admin_app(pool.clone());
    let body = serde_json::json!({
        "holder_node_id": "node-a",
        "epoch": 1,
        "confirm_holder_node_id": "node-a",
        "confirm_violation_reason": "write_unfenced: test",
        "reason": "inspected the export; holder confirmed stopped",
        "confirm": "force-release",
    })
    .to_string();

    let response = cp_test_post(
        &app,
        "/admin/volumes/vol-force/lease/force-release",
        Some(&test_admin_token()),
        Some(&body),
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let (state, released): (String, Option<i64>) = sqlx::query_as(
        "SELECT state, released_unix_ms FROM volume_lease \
         WHERE volume_id = 'vol-force' ORDER BY lease_id DESC LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("read refused lease");
    assert_eq!(
        state, "suspect",
        "failed evidence enqueue must roll back state"
    );
    assert!(released.is_none(), "lease must not be cleared on rollback");

    let rows =
        monitoring_route_audit_rows(&pool, "/admin/volumes/vol-force/lease/force-release").await;
    assert_eq!(rows.len(), 1, "failed attempt audited once on direct path");
    assert_eq!(rows[0].action, "volume.force_release");
    assert_eq!(rows[0].resource_kind.as_deref(), Some("volume"));
    assert_eq!(rows[0].resource_id.as_deref(), Some("vol-force"));
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].status_code, 500);
}

#[tokio::test]
async fn migration_cancel_route_prestamps_outcomes_commits_outbox_and_dispatches_once() {
    use axum::http::StatusCode;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_migration_row_for_cancel(&pool, "mig-req", "ConvergingDisk").await;
    seed_migration_row_for_cancel(&pool, "mig-term", "Completed").await;
    seed_migration_row_for_cancel(&pool, "mig-failed", "Failed").await;
    let app = cp_admin_app(pool.clone());
    let token = test_admin_token();

    // Requested -> 202 with success/202 pre-stamped on the pending row.
    let response = cp_test_post(
        &app,
        "/admin/migrations/mig-req/cancel",
        Some(&token),
        None,
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let flag: Option<String> = sqlx::query_scalar(
        "SELECT cancel_requested_at FROM migrations WHERE migration_id = 'mig-req'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(flag.is_some(), "cancel flag committed with evidence");
    assert!(
        monitoring_route_audit_rows(&pool, "/admin/migrations/mig-req/cancel")
            .await
            .is_empty()
    );
    let outbox = monitoring_outbox_rows(&pool).await;
    assert_eq!(outbox.len(), 1);
    let payload = outbox[0].parse_payload().unwrap();
    assert_eq!(payload.action, "migration.cancel");
    assert_eq!(payload.resource_kind.as_deref(), Some("migration"));
    assert_eq!(payload.resource_id.as_deref(), Some("mig-req"));
    assert_eq!(payload.actor_id, "test-admin-id");
    assert_eq!(payload.outcome, "success");
    assert_eq!(payload.status_code, 202);

    // AlreadyRequested replay -> 202, original flag retained, new evidence row.
    let response = cp_test_post(
        &app,
        "/admin/migrations/mig-req/cancel",
        Some(&token),
        None,
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let flag_after: Option<String> = sqlx::query_scalar(
        "SELECT cancel_requested_at FROM migrations WHERE migration_id = 'mig-req'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        flag, flag_after,
        "idempotent replay must not rewrite the flag"
    );
    let outbox = monitoring_outbox_rows(&pool).await;
    assert_eq!(outbox.len(), 2);
    let replay = outbox
        .iter()
        .find(|row| row.status == AUDIT_OUTBOX_PENDING)
        .expect("replay pending row");
    let replay_payload = replay.parse_payload().unwrap();
    assert_eq!(replay_payload.action, "migration.cancel");
    assert_eq!(replay_payload.resource_id.as_deref(), Some("mig-req"));
    assert_eq!(replay_payload.outcome, "success");
    assert_eq!(replay_payload.status_code, 202);

    // Completed -> 200 AlreadyTerminal, no flag flip, no agent-cancel marker.
    let response = cp_test_post(
        &app,
        "/admin/migrations/mig-term/cancel",
        Some(&token),
        None,
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let (flag, pending): (Option<String>, i64) = sqlx::query_as(
        "SELECT cancel_requested_at, agent_cancel_pending FROM migrations WHERE migration_id = 'mig-term'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(flag.is_none());
    assert_eq!(pending, 0);

    // Failed -> 200 AlreadyTerminal plus agent_cancel_pending marker in the
    // same transaction as the outbox row.
    let response = cp_test_post(
        &app,
        "/admin/migrations/mig-failed/cancel",
        Some(&token),
        None,
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let (flag, pending): (Option<String>, i64) = sqlx::query_as(
        "SELECT cancel_requested_at, agent_cancel_pending FROM migrations WHERE migration_id = 'mig-failed'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(flag.is_none());
    assert_eq!(
        pending, 1,
        "Failed terminal migration queues agent-side cancel inside the tx"
    );

    // Missing migration -> 404 with failed/404 pre-stamped evidence row.
    let response = cp_test_post(
        &app,
        "/admin/migrations/missing/cancel",
        Some(&token),
        None,
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let outbox = monitoring_outbox_rows(&pool).await;
    assert_eq!(outbox.len(), 5, "each cancel request has one pending row");
    for row in &outbox {
        assert_eq!(row.status, AUDIT_OUTBOX_PENDING);
        let payload = row.parse_payload().unwrap();
        assert_eq!(payload.action, "migration.cancel");
        assert_eq!(payload.resource_kind.as_deref(), Some("migration"));
        assert_eq!(payload.actor_id, "test-admin-id");
        match payload.resource_id.as_deref() {
            Some("mig-term") | Some("mig-failed") => {
                assert_eq!(payload.outcome, "success");
                assert_eq!(payload.status_code, 200);
            }
            Some("mig-req") => {
                assert_eq!(payload.outcome, "success");
                assert_eq!(payload.status_code, 202);
            }
            Some("missing") => {
                assert_eq!(payload.outcome, "failed");
                assert_eq!(payload.status_code, 404);
            }
            other => panic!("unexpected migration cancel subject: {other:?}"),
        }
    }

    assert_eq!(dispatch_pending_cp_outbox(&pool).await, 5);
    for (path, expected_rows, outcome, status) in [
        ("/admin/migrations/mig-req/cancel", 2, "success", 202),
        ("/admin/migrations/mig-term/cancel", 1, "success", 200),
        ("/admin/migrations/mig-failed/cancel", 1, "success", 200),
        ("/admin/migrations/missing/cancel", 1, "failed", 404),
    ] {
        let rows = monitoring_route_audit_rows(&pool, path).await;
        assert_eq!(rows.len(), expected_rows, "{path}");
        for row in rows {
            assert_eq!(row.action, "migration.cancel");
            assert_eq!(row.resource_kind.as_deref(), Some("migration"));
            assert_eq!(row.outcome, outcome);
            assert_eq!(row.status_code, status);
        }
    }
    assert_eq!(dispatch_pending_cp_outbox(&pool).await, 0);
}

#[tokio::test]
async fn migration_cancel_route_rolls_back_when_outbox_enqueue_fails() {
    use axum::http::StatusCode;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_migration_row_for_cancel(&pool, "mig-rb", "ConvergingDisk").await;
    seed_migration_row_for_cancel(&pool, "mig-rb-failed", "Failed").await;
    sqlx::query("DROP TABLE audit_outbox")
        .execute(&pool)
        .await
        .expect("drop outbox table");
    let app = cp_admin_app(pool.clone());
    let token = test_admin_token();

    for (mig, path) in [
        ("mig-rb", "/admin/migrations/mig-rb/cancel"),
        ("mig-rb-failed", "/admin/migrations/mig-rb-failed/cancel"),
    ] {
        let response = cp_test_post(&app, path, Some(&token), None, false).await;
        assert_eq!(
            response.status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "{path}"
        );
        let rows = monitoring_route_audit_rows(&pool, path).await;
        assert_eq!(rows.len(), 1, "{path}: failed attempt audited once");
        assert_eq!(rows[0].action, "migration.cancel");
        assert_eq!(rows[0].outcome, "failed");
        assert_eq!(rows[0].status_code, 500);

        let (flag, pending): (Option<String>, i64) = sqlx::query_as(
            "SELECT cancel_requested_at, agent_cancel_pending FROM migrations WHERE migration_id = ?",
        )
        .bind(mig)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(flag.is_none(), "{path}: cancel flag must roll back");
        assert_eq!(pending, 0, "{path}: agent cancel marker must roll back");
    }
}

#[tokio::test]
async fn bootstrap_token_seed_route_rolls_back_when_outbox_enqueue_fails() {
    use axum::http::StatusCode;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query("DROP TABLE audit_outbox")
        .execute(&pool)
        .await
        .expect("drop outbox table");
    let app = cp_admin_app(pool.clone());
    let body = serde_json::json!({
        "token": "rollback-bootstrap-token",
        "description": "rollback test",
        "one_time_use": true
    })
    .to_string();

    let response = cp_test_post(&app, "/internal/bootstrap-token", None, Some(&body), true).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let tokens: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM bootstrap_tokens")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        tokens, 0,
        "failed evidence enqueue must roll back the token seed"
    );
    let rows = monitoring_route_audit_rows(&pool, "/internal/bootstrap-token").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].action, "bootstrap_token.seed");
    assert_eq!(rows[0].resource_kind.as_deref(), Some("bootstrap_token"));
    assert_eq!(
        rows[0].resource_id.as_deref(),
        Some(chv_common::sha256_hex("rollback-bootstrap-token").as_str())
    );
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].status_code, 500);
}

#[tokio::test]
async fn legacy_logout_with_valid_token_commits_outbox_and_rolls_back_on_failure() {
    use axum::http::StatusCode;

    // Success: valid session token -> token_version bump and outbox row share
    // one transaction; cookies still clear; dispatcher delivers exactly once.
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let before: i64 = sqlx::query_scalar(
        "SELECT COALESCE(token_version, 0) FROM users WHERE user_id = 'u-admin'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let token = test_token_claims("u-admin", "admin", "admin");
    let app = cp_admin_app(pool.clone());
    let response = cp_test_post(&app, "/api/v1/auth/logout", Some(&token), None, false).await;
    assert_eq!(response.status(), StatusCode::OK);
    let set_cookies: Vec<&str> = response
        .headers()
        .get_all(axum::http::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    assert_eq!(set_cookies.len(), 3, "got: {set_cookies:?}");
    assert!(set_cookies.iter().any(|c| c.starts_with("chv_session=;")));

    let after: i64 =
        sqlx::query_scalar("SELECT token_version FROM users WHERE user_id = 'u-admin'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(after, before + 1, "logout must bump token_version");
    assert!(
        monitoring_route_audit_rows(&pool, "/api/v1/auth/logout")
            .await
            .is_empty(),
        "adopted logout must not write a direct row"
    );
    let outbox = monitoring_outbox_rows(&pool).await;
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].status, AUDIT_OUTBOX_PENDING);
    let payload = outbox[0].parse_payload().unwrap();
    assert_eq!(payload.action, "auth.logout");
    assert_eq!(payload.path, "/api/v1/auth/logout");
    assert_eq!(payload.resource_kind.as_deref(), Some("user"));
    assert_eq!(payload.resource_id.as_deref(), Some("u-admin"));
    assert_eq!(payload.actor_id, "u-admin");
    assert_eq!(payload.outcome, "success");
    assert_eq!(payload.status_code, 200);
    assert_eq!(dispatch_pending_cp_outbox(&pool).await, 1);
    let rows = monitoring_route_audit_rows(&pool, "/api/v1/auth/logout").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].audit_id, outbox[0].audit_id);
    assert_eq!(rows[0].action, "auth.logout");

    // Rollback: enqueue failure fails closed (500), revoke is rolled back.
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let before: i64 = sqlx::query_scalar(
        "SELECT COALESCE(token_version, 0) FROM users WHERE user_id = 'u-admin'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query("DROP TABLE audit_outbox")
        .execute(&pool)
        .await
        .expect("drop outbox table");
    let app = cp_admin_app(pool.clone());
    let response = cp_test_post(&app, "/api/v1/auth/logout", Some(&token), None, false).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(
        response
            .headers()
            .get_all(axum::http::header::SET_COOKIE)
            .iter()
            .next()
            .is_none(),
        "failed logout must not return cookie-clearing success shape"
    );
    let after: i64 =
        sqlx::query_scalar("SELECT token_version FROM users WHERE user_id = 'u-admin'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        after, before,
        "failed evidence enqueue must roll back revocation"
    );
    let rows = monitoring_route_audit_rows(&pool, "/api/v1/auth/logout").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].action, "auth.logout");
    assert_eq!(rows[0].resource_kind.as_deref(), Some("user"));
    assert_eq!(rows[0].resource_id.as_deref(), Some("u-admin"));
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].status_code, 500);
}

#[tokio::test]
async fn non_mutating_cp_http_surfaces_write_direct_evidence_only() {
    use axum::http::StatusCode;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let app = cp_admin_app(pool.clone());
    let token = test_admin_token();

    // Legacy backup fence: authenticated 501, no state write, direct row.
    let response = cp_test_post(
        &app,
        "/api/v1/backup-jobs/j-9/run",
        Some(&token),
        Some("{}"),
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);

    // Install bootstrap/repair stubs: 200 status-only, no state write.
    for path in ["/api/v1/install/bootstrap", "/api/v1/install/repair"] {
        let response = cp_test_post(&app, path, Some(&token), Some("{}"), false).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
    }

    // Unknown non-safe path through the production fallback: 404 direct row.
    let response = cp_test_post(&app, "/v1/future-unimplemented-write", None, None, false).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    // Read-shaped POSTs are not mutations: no audit_log row and no outbox row.
    let response = cp_test_post(
        &app,
        "/v1/quotas/check",
        Some(&token),
        Some(r#"{"requested_vms":1}"#),
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = cp_test_post(
        &app,
        "/v1/cloud-init-templates/t-missing/render",
        Some(&token),
        Some("{}"),
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    assert!(
        monitoring_outbox_rows(&pool).await.is_empty(),
        "read-only/stub/fence/fallback surfaces never enqueue an outbox row"
    );
    let rows = monitoring_route_audit_rows(&pool, "/api/v1/backup-jobs/j-9/run").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].action, "backup.run");
    assert_eq!(rows[0].resource_kind.as_deref(), Some("backup"));
    assert_eq!(rows[0].resource_id.as_deref(), Some("j-9"));
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].status_code, 501);
    assert_eq!(rows[0].actor_id, "test-admin-id");

    for (path, action) in [
        ("/api/v1/install/bootstrap", "install.bootstrap"),
        ("/api/v1/install/repair", "install.repair"),
        (
            "/v1/future-unimplemented-write",
            "future-unimplemented-write.post",
        ),
    ] {
        let rows = monitoring_route_audit_rows(&pool, path).await;
        assert_eq!(rows.len(), 1, "{path}");
        assert_eq!(
            rows[0].resource_kind.as_deref(),
            Some(match path {
                "/v1/future-unimplemented-write" => "unknown",
                _ => "install",
            })
        );
        assert_eq!(rows[0].action, action);
        assert_eq!(
            rows[0].outcome,
            match path {
                "/v1/future-unimplemented-write" => "failed",
                _ => "success",
            }
        );
        assert_eq!(
            rows[0].status_code,
            match path {
                "/v1/future-unimplemented-write" => 404,
                _ => 200,
            }
        );
    }
    assert!(
        monitoring_route_audit_rows(&pool, "/v1/quotas/check")
            .await
            .is_empty(),
        "read-shaped quota check must not be audited"
    );
    assert!(
        monitoring_route_audit_rows(&pool, "/v1/cloud-init-templates/t-missing/render")
            .await
            .is_empty(),
        "render read-shaped POST must not be audited"
    );
}

// ---------------------------------------------------------------------------
// #1056 — guest monitoring-agent operator routes commit audit evidence in
// the same transaction as the mutation (production router + middleware).
// ---------------------------------------------------------------------------

fn monitoring_agent_test_router(pool: StorePool) -> axum::Router {
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::default();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "chv-test-agent-ca");
    let ca_cert = params.self_signed(&ca_key).unwrap();
    let issuer = Arc::new(
        crate::monitoring_agent::AgentCertificateIssuer::new(
            &ca_cert.pem(),
            &ca_key.serialize_pem(),
        )
        .unwrap(),
    );
    let service = Arc::new(crate::monitoring_agent::MonitoringAgentService::new(
        chv_controlplane_store::MonitoringAgentRepository::new(pool.clone()),
        issuer,
        None,
        chv_monitoring_store::MonitoringHealth::new(),
        chv_controlplane_store::EventRepository::new(pool.clone()),
        Default::default(),
        None,
    ));
    let admin_state = Arc::new(crate::api::agent_admin::AgentAdminState {
        service,
        offline_after_ms: 300_000,
        enrollment_grace_ms: 600_000,
        renewal_window_ms: 86_400_000,
    });
    crate::api::router::admin_router_with_guest_agents(
        test_app_state(pool),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
        Some((
            crate::api::agent_admin::agent_viewer_router(admin_state.clone()),
            crate::api::agent_admin::agent_operator_router(admin_state),
        )),
        None,
        chv_common::build_info::BuildInfo::unknown(),
    )
}

async fn seed_monitoring_agent_vm(pool: &StorePool, vm_id: &str) {
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, ?)")
        .bind(vm_id)
        .bind(vm_id)
        .execute(pool)
        .await
        .expect("seed monitoring agent vm");
}

async fn seed_active_monitoring_agent(pool: &StorePool, agent_id: &str, vm_id: &str) {
    seed_monitoring_agent_vm(pool, vm_id).await;
    let now_ms = chv_common::now_unix_ms();
    chv_controlplane_store::MonitoringAgentRepository::new(pool.clone())
        .enroll_agent(
            agent_id,
            vm_id,
            "install-1",
            &chv_controlplane_store::AgentCredential {
                cert_serial: format!("serial-{agent_id}"),
                cert_fingerprint: format!("fingerprint-{agent_id}"),
                cert_not_after_ms: now_ms + 86_400_000,
            },
            "seed",
            now_ms,
        )
        .await
        .expect("seed active monitoring agent");
}

async fn monitoring_route_audit_rows(pool: &StorePool, path: &str) -> Vec<AuditLogRow> {
    sqlx::query_as::<_, AuditLogRow>(
        "SELECT * FROM audit_log WHERE path = ? ORDER BY occurred_at_ms ASC, audit_id ASC",
    )
    .bind(path)
    .fetch_all(pool)
    .await
    .expect("query monitoring route audit rows")
}

async fn monitoring_outbox_rows(pool: &StorePool) -> Vec<AuditOutboxRow> {
    sqlx::query_as::<_, AuditOutboxRow>(
        "SELECT * FROM audit_outbox ORDER BY created_at_ms ASC, outbox_id ASC",
    )
    .fetch_all(pool)
    .await
    .expect("query monitoring outbox rows")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MonitoringOperatorRoute {
    Claim,
    Revoke,
    Rotate,
    Reset,
}

impl MonitoringOperatorRoute {
    const ALL: [Self; 4] = [Self::Claim, Self::Revoke, Self::Rotate, Self::Reset];

    fn path(self) -> &'static str {
        match self {
            Self::Claim => "/v1/monitoring/agents/claim",
            Self::Revoke => "/v1/monitoring/agents/revoke",
            Self::Rotate => "/v1/monitoring/agents/rotate",
            Self::Reset => "/v1/monitoring/agents/reset",
        }
    }

    fn action(self) -> &'static str {
        match self {
            Self::Claim => "agent.issue_claim",
            Self::Revoke => "agent.revoke",
            Self::Rotate => "agent.rotate",
            Self::Reset => "agent.reset",
        }
    }

    fn expected_status(self) -> axum::http::StatusCode {
        match self {
            Self::Claim => axum::http::StatusCode::CREATED,
            _ => axum::http::StatusCode::OK,
        }
    }

    fn body(self) -> serde_json::Value {
        match self {
            Self::Claim => serde_json::json!({ "vm_id": "vm-agent" }),
            _ => serde_json::json!({ "agent_id": "agent-1" }),
        }
    }
}

async fn send_monitoring_operator_route(
    app: &axum::Router,
    route: MonitoringOperatorRoute,
) -> axum::response::Response {
    use tower::ServiceExt;
    app.clone()
        .oneshot(
            axum::http::Request::post(route.path())
                .header("authorization", format!("Bearer {}", test_admin_token()))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(route.body().to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn assert_monitoring_route_mutated(
    pool: &StorePool,
    route: MonitoringOperatorRoute,
    claim_token: Option<&str>,
) {
    match route {
        MonitoringOperatorRoute::Claim => {
            let hash: String = sqlx::query_scalar("SELECT claim_hash FROM monitoring_agent_claims")
                .fetch_one(pool)
                .await
                .expect("claim row committed");
            let token = claim_token.expect("claim response carries plaintext token");
            assert_eq!(hash, chv_common::sha256_hex(token));
        }
        MonitoringOperatorRoute::Revoke => {
            let status: String = sqlx::query_scalar(
                "SELECT status FROM monitoring_agents WHERE agent_id = 'agent-1'",
            )
            .fetch_one(pool)
            .await
            .expect("agent row");
            assert_eq!(status, "revoked");
        }
        MonitoringOperatorRoute::Rotate => {
            let pending: bool = sqlx::query_scalar(
                "SELECT rotation_pending FROM monitoring_agents WHERE agent_id = 'agent-1'",
            )
            .fetch_one(pool)
            .await
            .expect("agent row");
            assert!(pending, "forced rotation must set rotation_pending");
        }
        MonitoringOperatorRoute::Reset => {
            let conflict: bool = sqlx::query_scalar(
                "SELECT identity_conflict FROM monitoring_agents WHERE agent_id = 'agent-1'",
            )
            .fetch_one(pool)
            .await
            .expect("agent row");
            assert!(!conflict, "reset must clear identity_conflict");
        }
    }
}

async fn assert_monitoring_route_mutation_absent(pool: &StorePool, route: MonitoringOperatorRoute) {
    match route {
        MonitoringOperatorRoute::Claim => {
            let claims: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM monitoring_agent_claims")
                .fetch_one(pool)
                .await
                .expect("count claims");
            assert_eq!(claims, 0, "failed claim enqueue must roll back the claim");
        }
        MonitoringOperatorRoute::Revoke => {
            let status: String = sqlx::query_scalar(
                "SELECT status FROM monitoring_agents WHERE agent_id = 'agent-1'",
            )
            .fetch_one(pool)
            .await
            .expect("agent row");
            assert_eq!(status, "active", "failed revoke enqueue must roll back");
        }
        MonitoringOperatorRoute::Rotate => {
            let pending: bool = sqlx::query_scalar(
                "SELECT rotation_pending FROM monitoring_agents WHERE agent_id = 'agent-1'",
            )
            .fetch_one(pool)
            .await
            .expect("agent row");
            assert!(!pending, "failed rotate enqueue must roll back");
        }
        MonitoringOperatorRoute::Reset => {
            let conflict: bool = sqlx::query_scalar(
                "SELECT identity_conflict FROM monitoring_agents WHERE agent_id = 'agent-1'",
            )
            .fetch_one(pool)
            .await
            .expect("agent row");
            assert!(conflict, "failed reset enqueue must roll back");
        }
    }
}

#[tokio::test]
async fn monitoring_agent_operator_routes_commit_outbox_and_survive_crash_before_dispatch() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    for route in MonitoringOperatorRoute::ALL {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let pool = test_db.pool.clone();
        match route {
            MonitoringOperatorRoute::Claim => {
                seed_monitoring_agent_vm(&pool, "vm-agent").await;
            }
            MonitoringOperatorRoute::Revoke | MonitoringOperatorRoute::Rotate => {
                seed_active_monitoring_agent(&pool, "agent-1", "vm-agent").await;
            }
            MonitoringOperatorRoute::Reset => {
                seed_active_monitoring_agent(&pool, "agent-1", "vm-agent").await;
                sqlx::query(
                    "UPDATE monitoring_agents \
                     SET identity_conflict = 1, conflict_reason = 'cloned image' \
                     WHERE agent_id = 'agent-1'",
                )
                .execute(&pool)
                .await
                .expect("flag conflict");
            }
        }
        let app = monitoring_agent_test_router(pool.clone());

        let response = send_monitoring_operator_route(&app, route).await;
        assert_eq!(
            response.status(),
            route.expected_status(),
            "{route:?}: normal response preserved"
        );
        let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let claim_token = (route == MonitoringOperatorRoute::Claim).then(|| {
            body["claim_token"]
                .as_str()
                .expect("plaintext claim token")
                .to_string()
        });
        if let Some(token) = claim_token.as_deref() {
            assert!(token.starts_with("chvm_"));
        }
        assert_monitoring_route_mutated(&pool, route, claim_token.as_deref()).await;

        // Deterministic crash boundary: the handler committed the mutation
        // and the outbox row, but the dispatcher has not run yet.
        assert!(
            monitoring_route_audit_rows(&pool, route.path())
                .await
                .is_empty(),
            "{route:?}: adopted route must not write a direct audit_log row"
        );
        let pending = monitoring_outbox_rows(&pool).await;
        assert_eq!(pending.len(), 1, "{route:?}: one pending outbox row");
        assert_eq!(pending[0].status, AUDIT_OUTBOX_PENDING);
        let payload = pending[0].parse_payload().expect("payload parses");
        assert_eq!(payload.action, route.action());
        assert_eq!(payload.path, route.path());
        assert_eq!(payload.resource_kind.as_deref(), Some("monitoring_agent"));
        assert_eq!(
            payload.resource_id.as_deref(),
            Some(match route {
                MonitoringOperatorRoute::Claim => "vm-agent",
                _ => "agent-1",
            })
        );
        assert_eq!(payload.actor_id, "test-admin-id");
        assert_eq!(
            payload.status_code,
            i64::from(route.expected_status().as_u16())
        );
        assert_eq!(payload.outcome, "success");

        let dispatcher = crate::audit_outbox_dispatcher::AuditOutboxDispatcher::new(
            AuditOutboxRepository::new(pool.clone()),
            7 * 86_400_000,
        );
        let dispatched = dispatcher
            .dispatch_pass(pending[0].created_at_ms + 1)
            .await
            .expect("dispatch pass");
        assert_eq!(
            dispatched, 1,
            "{route:?}: pending row dispatches after restart"
        );
        let rows = monitoring_route_audit_rows(&pool, route.path()).await;
        assert_eq!(rows.len(), 1, "{route:?}: exactly one evidence row");
        assert_eq!(rows[0].audit_id, pending[0].audit_id);
        assert_eq!(rows[0].action, route.action());
        assert_eq!(
            rows[0].resource_id.as_deref(),
            payload.resource_id.as_deref()
        );
        assert_eq!(
            rows[0].status_code,
            i64::from(route.expected_status().as_u16())
        );
        assert_eq!(rows[0].outcome, "success");

        let again = dispatcher
            .dispatch_pass(pending[0].created_at_ms + 60_000)
            .await
            .expect("second dispatch pass");
        assert_eq!(again, 0, "{route:?}: dispatched row is never replayed");
        assert_eq!(
            monitoring_route_audit_rows(&pool, route.path()).await.len(),
            1
        );

        // The rejected/failed state mapping is unchanged for ordinary
        // handler errors: a missing agent still answers 404 and writes a
        // single direct failed row (no outbox entry).
        if route != MonitoringOperatorRoute::Claim {
            let response = app
                .clone()
                .oneshot(
                    axum::http::Request::post(route.path())
                        .header("authorization", format!("Bearer {}", test_admin_token()))
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from(
                            serde_json::json!({ "agent_id": "agent-missing" }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{route:?}");
        }
    }
}

#[tokio::test]
async fn monitoring_agent_operator_routes_roll_back_mutation_when_outbox_enqueue_fails() {
    use axum::http::StatusCode;

    for route in MonitoringOperatorRoute::ALL {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let pool = test_db.pool.clone();
        match route {
            MonitoringOperatorRoute::Claim => {
                seed_monitoring_agent_vm(&pool, "vm-agent").await;
            }
            MonitoringOperatorRoute::Revoke | MonitoringOperatorRoute::Rotate => {
                seed_active_monitoring_agent(&pool, "agent-1", "vm-agent").await;
            }
            MonitoringOperatorRoute::Reset => {
                seed_active_monitoring_agent(&pool, "agent-1", "vm-agent").await;
                sqlx::query(
                    "UPDATE monitoring_agents \
                     SET identity_conflict = 1, conflict_reason = 'cloned image' \
                     WHERE agent_id = 'agent-1'",
                )
                .execute(&pool)
                .await
                .expect("flag conflict");
            }
        }
        sqlx::query("DROP TABLE audit_outbox")
            .execute(&pool)
            .await
            .expect("drop outbox table");
        let app = monitoring_agent_test_router(pool.clone());

        let response = send_monitoring_operator_route(&app, route).await;
        assert_eq!(
            response.status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "{route:?}: failed evidence enqueue must fail closed"
        );
        let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(body.get("claim_token").is_none());
        assert_eq!(body["code"], "internal_error");

        assert_monitoring_route_mutation_absent(&pool, route).await;

        // No post-commit service audit event was emitted for the failed
        // mutation; the middleware records the failed attempt directly.
        let events: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events")
            .fetch_one(&pool)
            .await
            .expect("count events");
        assert_eq!(
            events, 0,
            "{route:?}: failed mutation emits no success event"
        );
        let rows = monitoring_route_audit_rows(&pool, route.path()).await;
        assert_eq!(rows.len(), 1, "{route:?}: failed attempt audited once");
        assert_eq!(rows[0].action, route.action());
        assert_eq!(rows[0].outcome, "failed");
        assert_eq!(rows[0].status_code, 500);
        assert_eq!(rows[0].resource_kind.as_deref(), Some("monitoring_agent"));
        assert_eq!(
            rows[0].resource_id.as_deref(),
            Some(match route {
                MonitoringOperatorRoute::Claim => "vm-agent",
                _ => "agent-1",
            })
        );
    }
}

/// F4: claim issuance deterministically answers `201 Created`, and the
/// handler stamps that outcome/status on the outbox row *before* enqueueing.
/// Invoke the handler directly (no audit middleware): the committed pending
/// row must already carry 201, so a dispatcher racing ahead of the
/// middleware's post-handler finalization can never deliver a stale 200.
#[tokio::test]
async fn monitoring_agent_claim_prestamps_created_status_before_middleware() {
    use axum::http::StatusCode;
    use chv_webui_bff::audit::AuditTicket;
    use chv_webui_bff::auth::{BearerToken, Claims};

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_monitoring_agent_vm(&pool, "vm-agent").await;

    let ca_key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::default();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "chv-test-agent-ca");
    let ca_cert = params.self_signed(&ca_key).unwrap();
    let issuer = Arc::new(
        crate::monitoring_agent::AgentCertificateIssuer::new(
            &ca_cert.pem(),
            &ca_key.serialize_pem(),
        )
        .unwrap(),
    );
    let service = Arc::new(crate::monitoring_agent::MonitoringAgentService::new(
        chv_controlplane_store::MonitoringAgentRepository::new(pool.clone()),
        issuer,
        None,
        chv_monitoring_store::MonitoringHealth::new(),
        chv_controlplane_store::EventRepository::new(pool.clone()),
        Default::default(),
        None,
    ));
    let admin_state = Arc::new(crate::api::agent_admin::AgentAdminState {
        service,
        offline_after_ms: 300_000,
        enrollment_grace_ms: 600_000,
        renewal_window_ms: 86_400_000,
    });

    let ticket = chv_webui_bff::audit::AuditOutboxTicket::from_payload(AuditLogInsert {
        occurred_at_ms: 1_000,
        actor_id: "test-admin-id".into(),
        actor_username: "admin".into(),
        actor_role: "admin".into(),
        action: "agent.issue_claim".into(),
        method: "POST".into(),
        path: "/v1/monitoring/agents/claim".into(),
        resource_kind: Some("monitoring_agent".into()),
        resource_id: None,
        outcome: "success".into(),
        status_code: 200,
        correlation_id: None,
        operation_id: None,
        source_ip: None,
        metadata: r#"{"auth_source":"bearer_jwt"}"#.into(),
    });
    let claims = Claims {
        sub: "test-admin-id".into(),
        username: "admin".into(),
        role: "admin".into(),
        exp: 0,
        must_change_password: false,
        aud: None,
        token_version: None,
    };
    let response = crate::api::agent_admin::issue_claim(
        axum::Extension(admin_state),
        BearerToken(claims),
        AuditTicket(Some(ticket.clone())),
        axum::Json(crate::api::agent_admin::ClaimRequest {
            vm_id: "vm-agent".into(),
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);

    assert!(
        monitoring_route_audit_rows(&pool, "/v1/monitoring/agents/claim")
            .await
            .is_empty(),
        "no middleware ran: evidence is only in the outbox"
    );
    let outbox = monitoring_outbox_rows(&pool).await;
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].status, AUDIT_OUTBOX_PENDING);
    let payload = outbox[0].parse_payload().expect("payload parses");
    assert_eq!(payload.action, "agent.issue_claim");
    assert_eq!(payload.resource_kind.as_deref(), Some("monitoring_agent"));
    assert_eq!(payload.resource_id.as_deref(), Some("vm-agent"));
    assert_eq!(payload.outcome, "success");
    assert_eq!(
        payload.status_code, 201,
        "201 must be stamped before enqueue/commit"
    );
    assert_eq!(outbox[0].audit_id, ticket.audit_id());
}

#[tokio::test]
async fn monitoring_agent_operator_route_survives_service_audit_event_failure() {
    use axum::http::StatusCode;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_active_monitoring_agent(&pool, "agent-1", "vm-agent").await;
    // The best-effort `events` trail is not the durable audit evidence;
    // its failure logs a warning and must not fail or roll back the route.
    sqlx::query("DROP TABLE events")
        .execute(&pool)
        .await
        .expect("drop events table");
    let app = monitoring_agent_test_router(pool.clone());

    let response = send_monitoring_operator_route(&app, MonitoringOperatorRoute::Revoke).await;
    assert_eq!(response.status(), StatusCode::OK);

    assert_monitoring_route_mutated(&pool, MonitoringOperatorRoute::Revoke, None).await;
    let outbox = monitoring_outbox_rows(&pool).await;
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].status, AUDIT_OUTBOX_PENDING);
    assert_eq!(outbox[0].parse_payload().unwrap().action, "agent.revoke");
    assert!(
        monitoring_route_audit_rows(&pool, "/v1/monitoring/agents/revoke")
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn test_deep_health_endpoint() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;

    // Scenario 1: directory exists but has no sockets -> healthy (skipped connectivity)
    let mut app_state = test_app_state(test_db.pool.clone());
    let temp_dir = tempfile::tempdir().unwrap();
    app_state.agent_runtime_dir = temp_dir.path().to_path_buf();
    let app = crate::api::router::admin_router(
        app_state,
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );

    let response = app
        .oneshot(
            axum::http::Request::get("/health/deep")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(json["status"], "healthy");
    let checks = json["checks"].as_object().unwrap();
    assert_eq!(checks["database"]["status"], "pass");
    assert_eq!(checks["agent_socket_dir"]["status"], "pass");
    assert_eq!(checks["agent_connectivity"]["status"], "skipped");
    assert_eq!(
        checks["agent_connectivity"]["detail"],
        "no agent sockets found"
    );

    // Scenario 2: directory does not exist -> degraded
    let mut app_state2 = test_app_state(test_db.pool.clone());
    app_state2.agent_runtime_dir = std::path::PathBuf::from("/nonexistent/chv/agent/dir");
    let app2 = crate::api::router::admin_router(
        app_state2,
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );

    let response2 = app2
        .oneshot(
            axum::http::Request::get("/health/deep")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response2.status(), StatusCode::OK);
    let body2 = axum::body::to_bytes(response2.into_body(), usize::MAX)
        .await
        .unwrap();
    let json2: serde_json::Value = serde_json::from_slice(&body2).unwrap();

    assert_eq!(json2["status"], "degraded");
    let checks2 = json2["checks"].as_object().unwrap();
    assert_eq!(checks2["database"]["status"], "pass");
    assert_eq!(checks2["agent_socket_dir"]["status"], "fail");
    assert_eq!(checks2["agent_connectivity"]["status"], "skipped");
    assert_eq!(
        checks2["agent_connectivity"]["detail"],
        "agent socket directory not available"
    );
}

#[tokio::test]
async fn test_admin_nodes_endpoint() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-http', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let app = crate::api::router::admin_router(
        test_app_state(pool),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );

    let token = test_admin_token();
    let response = app
        .oneshot(
            axum::http::Request::get("/admin/nodes")
                .header("authorization", format!("Bearer {}", token))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(!json["nodes"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_admin_node_not_found() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let app = crate::api::router::admin_router(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );

    let token = test_admin_token();
    let response = app
        .oneshot(
            axum::http::Request::get("/admin/nodes/missing-node")
                .header("authorization", format!("Bearer {}", token))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    // Assert the handler's own 404 body, not the router fallback's
    // NOT_IMPLEMENTED shape: before the `{id}` → `:id` fix the route
    // never matched and this test passed vacuously via the fallback —
    // the body shape is what distinguishes them.
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["error"], "not found");
}

#[tokio::test]
async fn test_admin_node_get_by_id_resolves() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-http', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let app = crate::api::router::admin_router(
        test_app_state(pool),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );

    let token = test_admin_token();
    let response = app
        .oneshot(
            axum::http::Request::get("/admin/nodes/node-http")
                .header("authorization", format!("Bearer {}", token))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    // Pins the route registration: with the old `{id}` brace spelling
    // (a literal segment under matchit 0.7.3) this request fell through
    // to the NOT_IMPLEMENTED fallback and 404'd.
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["node"]["node_id"], "node-http");
}

#[tokio::test]
async fn test_admin_operation_get_by_id_resolves() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO operations (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, requested_at) VALUES ('op-http', 'idem-op-http', 'node', 'node-http', 'Test', 'Pending', strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .execute(&pool)
    .await
    .unwrap();

    let app = crate::api::router::admin_router(
        test_app_state(pool),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );

    let token = test_admin_token();
    let response = app
        .oneshot(
            axum::http::Request::get("/admin/operations/op-http")
                .header("authorization", format!("Bearer {}", token))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    // Same registration pin as the node sibling above.
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["operation"]["operation_id"], "op-http");
}

#[tokio::test]
async fn test_publish_alert_persistence() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let observed_state_repo = ObservedStateRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let alert_repo = AlertRepository::new(pool.clone());
    let node_repo = NodeRepository::new(pool.clone());

    let service =
        TelemetryServiceImplementation::new(node_repo, observed_state_repo, event_repo, alert_repo);

    let op_id = "op-123-custom-string";
    let request_ok = proto::PublishAlertRequest {
        meta: Some(proto::RequestMeta {
            operation_id: op_id.into(),
            requested_by: "test-user".into(),
            target_node_id: "node-1".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-1".into(),
        severity: "Critical".into(),
        alert_type: "disk_full".into(),
        summary: "disk is full".into(),
        details_json: b"{\"usage\": 99}".to_vec(),
    };

    sqlx::query("INSERT INTO operations (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, requested_at) VALUES (?, ?, 'node', 'node-1', 'Test', 'Pending', strftime('%Y-%m-%dT%H:%M:%SZ','now'))")
        .bind(op_id)
        .bind("idem-123")
        .execute(&pool)
        .await
        .unwrap();

    let result = service
        .publish_alert(request_ok)
        .await
        .expect("Publish failed");
    assert_eq!(result.result.unwrap().status, "ok");

    // VERIFY PERSISTENCE - use runtime query to avoid needing DATABASE_URL at compile time
    let alert = sqlx::query("SELECT alert_type, operation_id FROM alerts WHERE node_id = ?")
        .bind("node-1")
        .fetch_one(&pool)
        .await
        .unwrap();
    let alert_type: String = sqlx::Row::get(&alert, "alert_type");
    let operation_id: Option<String> = sqlx::Row::get(&alert, "operation_id");
    assert_eq!(alert_type, "disk_full");
    assert_eq!(operation_id, Some(op_id.to_string()));

    // Case 2: Whitespace-only operation_id should return InvalidArgument
    let request_whitespace = proto::PublishAlertRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "   ".into(),
            requested_by: "test-user".into(),
            target_node_id: "node-1".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-1".into(),
        severity: "Critical".into(),
        alert_type: "disk_full".into(),
        summary: "disk is full".into(),
        details_json: b"{}".to_vec(),
    };
    let result_err = service.publish_alert(request_whitespace).await;
    match result_err {
        Err(ControlPlaneServiceError::InvalidArgument(msg)) => {
            assert!(msg.contains("operation_id cannot be empty"));
        }
        other => panic!(
            "Expected InvalidArgument for whitespace op_id, got {:?}",
            other
        ),
    }
}

#[tokio::test]
async fn test_report_node_state_auto_creates_missing_node_row() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let service = TelemetryServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        ObservedStateRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        AlertRepository::new(pool.clone()),
    );

    let request = proto::NodeStateReport {
        node_id: "node-missing".into(),
        state: "TenantReady".into(),
        observed_generation: "7".into(),
        health_status: "Healthy".into(),
        last_error: "".into(),
        reported_unix_ms: 1_710_000_000_000,
    };

    let result = service
        .report_node_state(request)
        .await
        .expect("report should succeed");
    assert_eq!(result.result.unwrap().status, "ok");

    let node = sqlx::query("SELECT hostname, display_name FROM nodes WHERE node_id = ?")
        .bind("node-missing")
        .fetch_one(&pool)
        .await
        .unwrap();
    let hostname: String = sqlx::Row::get(&node, "hostname");
    let display_name: String = sqlx::Row::get(&node, "display_name");
    assert_eq!(hostname, "node-missing");
    assert_eq!(display_name, "node-missing");

    let observed = sqlx::query(
        "SELECT observed_generation, observed_state FROM node_observed_state WHERE node_id = ?",
    )
    .bind("node-missing")
    .fetch_one(&pool)
    .await
    .unwrap();
    let generation: i64 = sqlx::Row::get(&observed, "observed_generation");
    let observed_state: String = sqlx::Row::get(&observed, "observed_state");
    assert_eq!(generation, 7);
    assert_eq!(observed_state, "TenantReady");
}

#[tokio::test]
async fn test_report_volume_state_persists_and_validates_attachment_identity() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let service = TelemetryServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        ObservedStateRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        AlertRepository::new(pool.clone()),
    );
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) \
         VALUES ('node-vol-telemetry', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) \
         VALUES ('vm-vol-telemetry', 'node-vol-telemetry', 'vm')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes) \
         VALUES ('vol-telemetry', 'node-vol-telemetry', 'vol', 1024)",
    )
    .execute(&pool)
    .await
    .unwrap();

    let report = |runtime_status: &str, observed_generation: &str, attached_vm_id: &str| {
        proto::VolumeStateReport {
            node_id: "node-vol-telemetry".into(),
            volume_id: "vol-telemetry".into(),
            runtime_status: runtime_status.into(),
            observed_generation: observed_generation.into(),
            health_status: "healthy".into(),
            last_error: String::new(),
            reported_unix_ms: 1_710_000_000_000,
            attached_vm_id: attached_vm_id.into(),
        }
    };

    // Empty is the additive old-agent/unknown value.
    service
        .report_volume_state(report("Available", "7", ""))
        .await
        .expect("empty attachment identity must remain accepted");
    let attached: Option<String> = sqlx::query_scalar(
        "SELECT attached_vm_id FROM volume_observed_state WHERE volume_id = 'vol-telemetry'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(attached, None);

    // A valid non-empty identity is persisted, not hardcoded to NULL.
    service
        .report_volume_state(report("Attached", "8", "vm-vol-telemetry"))
        .await
        .expect("valid attachment identity must persist");
    let observed: (i64, String, Option<String>) = sqlx::query_as(
        "SELECT observed_generation, runtime_status, attached_vm_id \
         FROM volume_observed_state WHERE volume_id = 'vol-telemetry'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(observed.0, 8);
    assert_eq!(observed.1, "Attached");
    assert_eq!(observed.2.as_deref(), Some("vm-vol-telemetry"));

    // A malformed non-empty identity is a caller error and must not mutate
    // the last valid observation. Cover both whitespace-only and an id over
    // ResourceId's 32-byte limit.
    for invalid in ["   ", "vm-12345678901234567890123456789012345"] {
        let err = service
            .report_volume_state(report("Attached", "9", invalid))
            .await
            .expect_err("a non-empty invalid VM id must be rejected");
        assert!(
            matches!(err, ControlPlaneServiceError::InvalidArgument(ref message) if message.contains("attached_vm_id")),
            "unexpected error: {err:?}"
        );
    }
    let observed_after: (i64, Option<String>) = sqlx::query_as(
        "SELECT observed_generation, attached_vm_id \
         FROM volume_observed_state WHERE volume_id = 'vol-telemetry'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(observed_after.0, 8);
    assert_eq!(observed_after.1.as_deref(), Some("vm-vol-telemetry"));
}

#[tokio::test]
async fn test_report_network_state_for_unknown_network_is_ok_and_writes_nothing() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let service = TelemetryServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        ObservedStateRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        AlertRepository::new(pool.clone()),
    );

    // No matching `networks` row: the observed-state FK maps to
    // `StoreError::NotFound`, which the handler must swallow as a benign
    // best-effort drop instead of returning a retryable NOT_FOUND.
    let request = proto::NetworkStateReport {
        node_id: "node-1".into(),
        network_id: "net-missing".into(),
        runtime_status: "Ready".into(),
        observed_generation: "0".into(),
        health_status: "healthy".into(),
        last_error: "".into(),
        reported_unix_ms: 1_710_000_000_000,
    };

    let result = service
        .report_network_state(request)
        .await
        .expect("stale network telemetry should be acknowledged");
    assert_eq!(result.result.unwrap().status, "ok");

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM network_observed_state")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn test_report_network_state_persists_existing_network_observation() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let service = TelemetryServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        ObservedStateRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        AlertRepository::new(pool.clone()),
    );

    sqlx::query("INSERT INTO networks (network_id, display_name) VALUES ('net-existing', 'net')")
        .execute(&pool)
        .await
        .unwrap();

    let request = proto::NetworkStateReport {
        node_id: "node-1".into(),
        network_id: "net-existing".into(),
        runtime_status: "Ready".into(),
        observed_generation: "7".into(),
        health_status: "healthy".into(),
        last_error: "".into(),
        reported_unix_ms: 1_710_000_000_000,
    };
    let result = service
        .report_network_state(request)
        .await
        .expect("existing network telemetry should persist");
    assert_eq!(result.result.unwrap().status, "ok");

    let row = sqlx::query(
        "SELECT observed_generation, runtime_status, health_status \
         FROM network_observed_state WHERE network_id = 'net-existing'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(sqlx::Row::get::<i64, _>(&row, "observed_generation"), 7);
    assert_eq!(sqlx::Row::get::<String, _>(&row, "runtime_status"), "Ready");
    assert_eq!(
        sqlx::Row::get::<Option<String>, _>(&row, "health_status").as_deref(),
        Some("healthy")
    );

    // A follow-up core-managed topology report carries generation 0 and
    // refreshes runtime/health without erasing the acked generation.
    let request = proto::NetworkStateReport {
        node_id: "node-1".into(),
        network_id: "net-existing".into(),
        runtime_status: "Pending".into(),
        observed_generation: "0".into(),
        health_status: "degraded".into(),
        last_error: "".into(),
        reported_unix_ms: 1_710_000_005_000,
    };
    service
        .report_network_state(request)
        .await
        .expect("generation-zero topology report should be acknowledged");

    let row = sqlx::query(
        "SELECT observed_generation, runtime_status, health_status \
         FROM network_observed_state WHERE network_id = 'net-existing'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(sqlx::Row::get::<i64, _>(&row, "observed_generation"), 7);
    assert_eq!(
        sqlx::Row::get::<String, _>(&row, "runtime_status"),
        "Pending"
    );
    assert_eq!(
        sqlx::Row::get::<Option<String>, _>(&row, "health_status").as_deref(),
        Some("degraded")
    );
}

#[tokio::test]
async fn test_enrollment_extended_inventory_persistence() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let token_repo = BootstrapTokenRepository::new(pool.clone());
    let cert_issuer = Arc::new(MockCertIssuer);
    let vtep_repo = VtepRepository::new(pool.clone());
    let service =
        EnrollmentServiceImplementation::new(node_repo, token_repo, Some(cert_issuer), vtep_repo);

    // Seed a bootstrap token for enrollment (sha256("123"))
    let hash = "a665a45920422f9d417e4867efdc4fb8a04a1f3fff1fa07e998e86f7f7a27ae3";
    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use) VALUES (?, false)")
        .bind(hash)
        .execute(&pool)
        .await
        .unwrap();

    let mut labels = std::collections::HashMap::new();
    labels.insert("env".to_string(), "prod".to_string());

    let request = proto::EnrollmentRequest {
        bootstrap_token: "123".into(),
        inventory: Some(proto::NodeInventory {
            node_id: "node-new-1".into(),
            hostname: "host-1".into(),
            architecture: "x86_64".into(),
            cpu_threads: 16,
            memory_bytes: 32 * 1024 * 1024 * 1024,
            storage_classes: vec!["ssd".into()],
            network_capabilities: vec!["vxlan".into()],
            hypervisor_capabilities: vec![],
            labels,
            vtep_ip: String::new(),
            wireguard_public_key: String::new(),
            underlay_mtu: 0,
            authority_mode: Default::default(),
            agent_transport: Default::default(),
            agent_advertise_addr: String::new(),
            agent_grpc_port: 0,
            nfs_mount: None,
            migration_advertise_addr: String::new(),
            legacy_copy_replay_v1: false,
        }),
        versions: Some(proto::ServiceVersions {
            node_id: "node-new-1".into(),
            chv_agent_version: "1.0.0".into(),
            chv_stord_version: "1.0.0".into(),
            chv_nwd_version: "1.0.0".into(),
            cloud_hypervisor_version: "40.0.0".into(),
            host_bundle_version: "1.2.3".into(),
        }),
    };

    service
        .enroll_node(request, None, None)
        .await
        .expect("Enrollment failed");

    // VERIFY PERSISTENCE
    let node = sqlx::query("SELECT hostname FROM nodes WHERE node_id = ?")
        .bind("node-new-1")
        .fetch_one(&pool)
        .await
        .unwrap();
    let hostname: String = sqlx::Row::get(&node, "hostname");
    assert_eq!(hostname, "host-1");

    let inv = sqlx::query("SELECT storage_classes, labels FROM node_inventory WHERE node_id = ?")
        .bind("node-new-1")
        .fetch_one(&pool)
        .await
        .unwrap();

    // Check JSONB columns
    let storage_classes_val: serde_json::Value = sqlx::Row::get(&inv, "storage_classes");
    let storage_classes: Vec<String> = serde_json::from_value(storage_classes_val).unwrap();
    assert_eq!(storage_classes, vec!["ssd"]);

    let labels_val: serde_json::Value = sqlx::Row::get(&inv, "labels");
    let labels: std::collections::HashMap<String, String> =
        serde_json::from_value(labels_val).unwrap();
    assert_eq!(labels.get("env").unwrap(), "prod");
}

/// Regression: an in-place upgrade must not leave the node row reporting the
/// version installed at enrollment.
///
/// `nodes.agent_version` was written only by enrollment, while the agent's
/// periodic `ReportServiceVersions` went to `node_versions` history. The node
/// API reads `nodes.agent_version`, so rc.1 -> rc.2 upgrades kept showing
/// rc.1 in the UI even though the running binaries reported rc.2 (observed on
/// the published RC fresh-host run). The version report must refresh the row
/// that the API actually reads.
#[tokio::test]
async fn report_service_versions_refreshes_the_node_row_agent_version() {
    use axum::body::Body;
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_id = NodeId::new("node-version-truth").unwrap();

    NodeRepository::new(pool.clone())
        .upsert_node(&NodeUpsertInput {
            node_id: node_id.clone(),
            hostname: "host-version-truth".into(),
            display_name: "node-version-truth".into(),
            certificate_serial: Some("deadbeef".into()),
            server_certificate_serial: None,
            agent_version: Some("0.4.0-rc.1".into()),
            control_plane_version: Some("0.4.0-rc.1".into()),
            agent_transport: None,
            agent_grpc_address: None,
            agent_grpc_port: None,
            agent_advertise_addr: None,
            enrolled_unix_ms: 1_000,
            last_seen_unix_ms: 1_000,
        })
        .await
        .unwrap();

    let service = InventoryServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        VtepRepository::new(pool.clone()),
        NfsMountRepository::new(pool.clone()),
    );
    InventoryService::report_service_versions(
        &service,
        proto::ReportServiceVersionsRequest {
            meta: Some(proto::RequestMeta {
                operation_id: "versions-after-upgrade".into(),
                requested_by: "agent".into(),
                target_node_id: "node-version-truth".into(),
                desired_state_version: String::new(),
                request_unix_ms: 2_000,
            }),
            versions: Some(proto::ServiceVersions {
                node_id: "node-version-truth".into(),
                chv_agent_version: "0.4.0-rc.2".into(),
                chv_stord_version: "0.4.0-rc.2".into(),
                chv_nwd_version: "0.4.0-rc.2".into(),
                cloud_hypervisor_version: "53.0".into(),
                host_bundle_version: "0.4.0-rc.2".into(),
            }),
        },
    )
    .await
    .expect("version report must succeed");

    let app = crate::api::router::admin_router(
        test_app_state(pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );
    let response = app
        .oneshot(
            axum::http::Request::post("/v1/nodes")
                .header("authorization", format!("Bearer {}", test_admin_token()))
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        parsed["items"][0]["version"], "0.4.0-rc.2",
        "the node API must report the agent's currently-running version, not the enrollment version"
    );

    // The version history still records the report (the audit trail), while
    // the denormalized row is current.
    let history: Vec<String> = sqlx::query_scalar(
        "SELECT version FROM node_versions WHERE node_id = ? AND component_name = ?",
    )
    .bind("node-version-truth")
    .bind(chv_controlplane_types::constants::COMPONENT_AGENT)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(history, vec!["0.4.0-rc.2".to_string()]);
}

#[tokio::test]
async fn test_enrollment_registers_fabric_identity() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let token_repo = BootstrapTokenRepository::new(pool.clone());
    let cert_issuer = Arc::new(MockCertIssuer);
    let vtep_repo = VtepRepository::new(pool.clone());
    let service =
        EnrollmentServiceImplementation::new(node_repo, token_repo, Some(cert_issuer), vtep_repo);

    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use) VALUES (?, false)")
        .bind("a665a45920422f9d417e4867efdc4fb8a04a1f3fff1fa07e998e86f7f7a27ae3")
        .execute(&pool)
        .await
        .unwrap();

    let request = proto::EnrollmentRequest {
        bootstrap_token: "123".into(),
        inventory: Some(proto::NodeInventory {
            node_id: "node-fab-1".into(),
            hostname: "host-fab-1".into(),
            architecture: "x86_64".into(),
            cpu_threads: 8,
            memory_bytes: 16 * 1024 * 1024 * 1024,
            storage_classes: vec![],
            network_capabilities: vec![],
            hypervisor_capabilities: vec![],
            labels: std::collections::HashMap::new(),
            vtep_ip: String::new(),
            wireguard_public_key: "pub-key-material-base64".into(),
            underlay_mtu: 1500,
            authority_mode: Default::default(),
            agent_transport: Default::default(),
            agent_advertise_addr: String::new(),
            agent_grpc_port: 0,
            nfs_mount: None,
            migration_advertise_addr: String::new(),
            legacy_copy_replay_v1: false,
        }),
        versions: Some(proto::ServiceVersions {
            node_id: "node-fab-1".into(),
            chv_agent_version: "1.0.0".into(),
            chv_stord_version: "1.0.0".into(),
            chv_nwd_version: "1.0.0".into(),
            cloud_hypervisor_version: "40.0.0".into(),
            host_bundle_version: "1.2.3".into(),
        }),
    };

    service
        .enroll_node(request, None, None)
        .await
        .expect("enrollment with fabric identity must succeed");

    // The identity row exists with the public key, measured MTU, an
    // allocated fabric IP, and the legacy-column sentinel values.
    let identity = VtepRepository::new(pool.clone())
        .get_fabric_identity("node-fab-1")
        .await
        .unwrap()
        .expect("fabric identity must be registered");
    assert_eq!(
        identity.public_key.as_deref(),
        Some("pub-key-material-base64")
    );
    assert_eq!(identity.underlay_mtu, Some(1500));
    assert_eq!(identity.fabric_ip.as_deref(), Some("100.100.0.1"));
    assert_eq!(
        identity.underlay_endpoint, None,
        "enrollment without a transport peer address stores no endpoint"
    );

    // The periodic inventory re-report updates the identity in place and
    // keeps the allocated fabric IP (key rotation convergence, ADR-021 §5).
    let inventory_service = crate::inventory::InventoryServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        VtepRepository::new(pool.clone()),
        NfsMountRepository::new(pool.clone()),
    );
    crate::inventory::InventoryService::report_node_inventory(
        &inventory_service,
        proto::ReportNodeInventoryRequest {
            meta: Some(proto::RequestMeta {
                operation_id: "op-inv-1".into(),
                requested_by: "test".into(),
                target_node_id: "node-fab-1".into(),
                desired_state_version: "1".into(),
                request_unix_ms: 1000,
            }),
            inventory: Some(proto::NodeInventory {
                node_id: "node-fab-1".into(),
                hostname: "host-fab-1".into(),
                architecture: "x86_64".into(),
                cpu_threads: 8,
                memory_bytes: 16 * 1024 * 1024 * 1024,
                storage_classes: vec![],
                network_capabilities: vec![],
                hypervisor_capabilities: vec![],
                labels: std::collections::HashMap::new(),
                vtep_ip: String::new(),
                wireguard_public_key: "pub-key-rotated".into(),
                underlay_mtu: 0,
                authority_mode: Default::default(),
                agent_transport: Default::default(),
                agent_advertise_addr: String::new(),
                agent_grpc_port: 0,
                nfs_mount: None,
                migration_advertise_addr: String::new(),
                legacy_copy_replay_v1: false,
            }),
        },
        // The transport-level peer address observed by tonic: the periodic
        // re-report derives the underlay endpoint from it.
        Some("198.51.100.7:54321".parse().unwrap()),
    )
    .await
    .expect("periodic inventory with fabric identity must succeed");

    let identity = VtepRepository::new(pool)
        .get_fabric_identity("node-fab-1")
        .await
        .unwrap()
        .expect("identity must survive re-report");
    assert_eq!(identity.public_key.as_deref(), Some("pub-key-rotated"));
    assert_eq!(
        identity.underlay_mtu, None,
        "unmeasured MTU (0) stores NULL"
    );
    assert_eq!(identity.fabric_ip.as_deref(), Some("100.100.0.1"));
    assert_eq!(
        identity.underlay_endpoint.as_deref(),
        Some("198.51.100.7:65001"),
        "the underlay endpoint must be derived from the observed peer \
         address pinned to the fabric WireGuard port"
    );
}

/// Enrolling through a transport whose remote address is known (as tonic
/// reports it in the server) must persist a derived underlay endpoint of
/// `<peer_ip>:<fabric WireGuard port>` alongside the fabric identity
/// (ADR-021 §5; the planner previously failed closed on a NULL endpoint).
#[tokio::test]
async fn test_enrollment_with_peer_addr_derives_underlay_endpoint() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let token_repo = BootstrapTokenRepository::new(pool.clone());
    let cert_issuer = Arc::new(MockCertIssuer);
    let vtep_repo = VtepRepository::new(pool.clone());
    let service =
        EnrollmentServiceImplementation::new(node_repo, token_repo, Some(cert_issuer), vtep_repo);

    // Reusable bootstrap token (sha256("123")).
    let hash = "a665a45920422f9d417e4867efdc4fb8a04a1f3fff1fa07e998e86f7f7a27ae3";
    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use) VALUES (?, false)")
        .bind(hash)
        .execute(&pool)
        .await
        .unwrap();

    let request = proto::EnrollmentRequest {
        bootstrap_token: "123".into(),
        inventory: Some(proto::NodeInventory {
            node_id: "node-fab-ep".into(),
            hostname: "host-fab-ep".into(),
            architecture: "x86_64".into(),
            cpu_threads: 8,
            memory_bytes: 16 * 1024 * 1024 * 1024,
            storage_classes: vec![],
            network_capabilities: vec![],
            hypervisor_capabilities: vec![],
            labels: std::collections::HashMap::new(),
            vtep_ip: String::new(),
            wireguard_public_key: "pub-key-ep-base64".into(),
            underlay_mtu: 1500,
            authority_mode: Default::default(),
            agent_transport: Default::default(),
            agent_advertise_addr: String::new(),
            agent_grpc_port: 0,
            nfs_mount: None,
            migration_advertise_addr: String::new(),
            legacy_copy_replay_v1: false,
        }),
        versions: Some(proto::ServiceVersions {
            node_id: "node-fab-ep".into(),
            chv_agent_version: "1.0.0".into(),
            chv_stord_version: "1.0.0".into(),
            chv_nwd_version: "1.0.0".into(),
            cloud_hypervisor_version: "40.0.0".into(),
            host_bundle_version: "1.2.3".into(),
        }),
    };

    // The ephemeral source port of the gRPC connection must NOT leak into
    // the stored endpoint: only the peer IP is used, pinned to the fabric
    // WireGuard port.
    let peer_addr: std::net::SocketAddr = "203.0.113.9:55555".parse().unwrap();
    service
        .enroll_node(request, Some(peer_addr), None)
        .await
        .expect("enrollment with a peer address must succeed");

    let identity = VtepRepository::new(pool)
        .get_fabric_identity("node-fab-ep")
        .await
        .unwrap()
        .expect("fabric identity must be registered");
    assert_eq!(
        identity.underlay_endpoint.as_deref(),
        Some("203.0.113.9:65001"),
        "underlay endpoint must be the observed peer IP pinned to the \
         fabric WireGuard port"
    );
}

/// The endpoint derivation must bracket IPv6 peer addresses so the stored
/// value parses as `host:port` (an unbracketed v6 address would glue the
/// port onto the last hextet), and keep the plain `ip:port` form for v4.
#[test]
fn test_derive_underlay_endpoint_formats_v4_and_v6() {
    let v4: std::net::SocketAddr = "203.0.113.9:55555".parse().unwrap();
    assert_eq!(
        crate::enrollment::derive_underlay_endpoint(v4),
        "203.0.113.9:65001"
    );

    let v6: std::net::SocketAddr = "[2001:db8::1]:55555".parse().unwrap();
    assert_eq!(
        crate::enrollment::derive_underlay_endpoint(v6),
        "[2001:db8::1]:65001",
        "an IPv6 peer must be bracketed before the port is appended"
    );

    // The derived endpoint must round-trip through SocketAddr parsing
    // (what the fabric plan compiler's peer validation expects).
    let parsed: std::net::SocketAddr = crate::enrollment::derive_underlay_endpoint(v6)
        .parse()
        .expect("a bracketed v6 endpoint must parse as a socket address");
    assert_eq!(parsed.port(), 65001);
    assert!(parsed.is_ipv6());
}

/// Enrolling over an IPv6 transport must persist a bracketed underlay
/// endpoint (round-2 review finding: the endpoint policy).
#[tokio::test]
async fn test_enrollment_with_ipv6_peer_addr_stores_bracketed_endpoint() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let token_repo = BootstrapTokenRepository::new(pool.clone());
    let cert_issuer = Arc::new(MockCertIssuer);
    let vtep_repo = VtepRepository::new(pool.clone());
    let service =
        EnrollmentServiceImplementation::new(node_repo, token_repo, Some(cert_issuer), vtep_repo);

    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use) VALUES (?, false)")
        .bind("a665a45920422f9d417e4867efdc4fb8a04a1f3fff1fa07e998e86f7f7a27ae3")
        .execute(&pool)
        .await
        .unwrap();

    let request = proto::EnrollmentRequest {
        bootstrap_token: "123".into(),
        inventory: Some(proto::NodeInventory {
            node_id: "node-fab-v6".into(),
            hostname: "host-fab-v6".into(),
            architecture: "x86_64".into(),
            cpu_threads: 8,
            memory_bytes: 16 * 1024 * 1024 * 1024,
            storage_classes: vec![],
            network_capabilities: vec![],
            hypervisor_capabilities: vec![],
            labels: std::collections::HashMap::new(),
            vtep_ip: String::new(),
            wireguard_public_key: "pub-key-v6-base64".into(),
            underlay_mtu: 1500,
            authority_mode: Default::default(),
            agent_transport: Default::default(),
            agent_advertise_addr: String::new(),
            agent_grpc_port: 0,
            nfs_mount: None,
            migration_advertise_addr: String::new(),
            legacy_copy_replay_v1: false,
        }),
        versions: Some(proto::ServiceVersions {
            node_id: "node-fab-v6".into(),
            chv_agent_version: "1.0.0".into(),
            chv_stord_version: "1.0.0".into(),
            chv_nwd_version: "1.0.0".into(),
            cloud_hypervisor_version: "40.0.0".into(),
            host_bundle_version: "1.2.3".into(),
        }),
    };

    let peer_addr: std::net::SocketAddr = "[2001:db8:42::1]:55555".parse().unwrap();
    service
        .enroll_node(request, Some(peer_addr), None)
        .await
        .expect("enrollment over an IPv6 transport must succeed");

    let identity = VtepRepository::new(pool)
        .get_fabric_identity("node-fab-v6")
        .await
        .unwrap()
        .expect("fabric identity must be registered");
    assert_eq!(
        identity.underlay_endpoint.as_deref(),
        Some("[2001:db8:42::1]:65001"),
        "an IPv6 peer address must be stored bracketed, pinned to the \
         fabric WireGuard port"
    );
}

/// First registration wins (round-2 review finding): a peer-derived
/// endpoint from a LATER re-report (e.g. a transient LB/proxy/VPN
/// reconnection observed as a different source address) must not replace
/// the endpoint pinned at enrollment.
#[tokio::test]
async fn test_inventory_re_report_does_not_rotate_pinned_underlay_endpoint() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let token_repo = BootstrapTokenRepository::new(pool.clone());
    let cert_issuer = Arc::new(MockCertIssuer);
    let vtep_repo = VtepRepository::new(pool.clone());
    let service =
        EnrollmentServiceImplementation::new(node_repo, token_repo, Some(cert_issuer), vtep_repo);

    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use) VALUES (?, false)")
        .bind("a665a45920422f9d417e4867efdc4fb8a04a1f3fff1fa07e998e86f7f7a27ae3")
        .execute(&pool)
        .await
        .unwrap();

    let request = proto::EnrollmentRequest {
        bootstrap_token: "123".into(),
        inventory: Some(proto::NodeInventory {
            node_id: "node-fab-pin".into(),
            hostname: "host-fab-pin".into(),
            architecture: "x86_64".into(),
            cpu_threads: 8,
            memory_bytes: 16 * 1024 * 1024 * 1024,
            storage_classes: vec![],
            network_capabilities: vec![],
            hypervisor_capabilities: vec![],
            labels: std::collections::HashMap::new(),
            vtep_ip: String::new(),
            wireguard_public_key: "pub-key-pin-base64".into(),
            underlay_mtu: 1500,
            authority_mode: Default::default(),
            agent_transport: Default::default(),
            agent_advertise_addr: String::new(),
            agent_grpc_port: 0,
            nfs_mount: None,
            migration_advertise_addr: String::new(),
            legacy_copy_replay_v1: false,
        }),
        versions: Some(proto::ServiceVersions {
            node_id: "node-fab-pin".into(),
            chv_agent_version: "1.0.0".into(),
            chv_stord_version: "1.0.0".into(),
            chv_nwd_version: "1.0.0".into(),
            cloud_hypervisor_version: "40.0.0".into(),
            host_bundle_version: "1.2.3".into(),
        }),
    };

    // Enrollment through the node's real address pins the endpoint.
    let enroll_peer: std::net::SocketAddr = "198.51.100.23:44444".parse().unwrap();
    service
        .enroll_node(request, Some(enroll_peer), None)
        .await
        .expect("enrollment must succeed");

    // The periodic inventory re-report arrives through a proxy/LB whose
    // address differs: the pinned endpoint must survive (last-writer-wins
    // would silently replace a previously-good endpoint).
    let inventory_service = crate::inventory::InventoryServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        VtepRepository::new(pool.clone()),
        NfsMountRepository::new(pool.clone()),
    );
    crate::inventory::InventoryService::report_node_inventory(
        &inventory_service,
        proto::ReportNodeInventoryRequest {
            meta: Some(proto::RequestMeta {
                operation_id: "op-inv-pin".into(),
                requested_by: "test".into(),
                target_node_id: "node-fab-pin".into(),
                desired_state_version: "1".into(),
                request_unix_ms: 1000,
            }),
            inventory: Some(proto::NodeInventory {
                node_id: "node-fab-pin".into(),
                hostname: "host-fab-pin".into(),
                architecture: "x86_64".into(),
                cpu_threads: 8,
                memory_bytes: 16 * 1024 * 1024 * 1024,
                storage_classes: vec![],
                network_capabilities: vec![],
                hypervisor_capabilities: vec![],
                labels: std::collections::HashMap::new(),
                vtep_ip: String::new(),
                wireguard_public_key: "pub-key-rotated".into(),
                underlay_mtu: 1500,
                authority_mode: Default::default(),
                agent_transport: Default::default(),
                agent_advertise_addr: String::new(),
                agent_grpc_port: 0,
                nfs_mount: None,
                migration_advertise_addr: String::new(),
                legacy_copy_replay_v1: false,
            }),
        },
        Some("203.0.113.77:9999".parse().unwrap()),
    )
    .await
    .expect("periodic inventory must succeed");

    let identity = VtepRepository::new(pool)
        .get_fabric_identity("node-fab-pin")
        .await
        .unwrap()
        .expect("identity must survive re-report");
    assert_eq!(
        identity.underlay_endpoint.as_deref(),
        Some("198.51.100.23:65001"),
        "the endpoint pinned at first registration must not be rotated by \
         a later peer-derived re-report"
    );
    // The identity re-sync itself still works (key rotation converges).
    assert_eq!(identity.public_key.as_deref(), Some("pub-key-rotated"));
}

#[tokio::test]
async fn test_rotate_certificate_missing_node() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool);
    let token_repo = BootstrapTokenRepository::new(test_db.pool.clone());
    let cert_issuer = Arc::new(MockCertIssuer);
    let vtep_repo = VtepRepository::new(test_db.pool.clone());
    let service =
        EnrollmentServiceImplementation::new(node_repo, token_repo, Some(cert_issuer), vtep_repo);

    let request = proto::RotateNodeCertificateRequest {
        node_id: "non-existent-node".into(),
        meta: Some(proto::RequestMeta {
            operation_id: "op-1".into(),
            requested_by: "test".into(),
            target_node_id: "non-existent-node".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
    };

    let result = service
        .rotate_node_certificate(request, None, false, None)
        .await;
    match result {
        Err(ControlPlaneServiceError::NotFound(_)) => { /* Correct */ }
        other => panic!("Expected NotFound error for missing node, got {:?}", other),
    }
}

fn rotate_certificate_request(node_id: &str) -> proto::RotateNodeCertificateRequest {
    proto::RotateNodeCertificateRequest {
        node_id: node_id.into(),
        meta: Some(proto::RequestMeta {
            operation_id: "op-rotate".into(),
            requested_by: "test".into(),
            target_node_id: node_id.into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
    }
}

async fn seed_node_with_certificate_serial(
    repo: &NodeRepository,
    node_id: &str,
    serial: Option<&str>,
) {
    seed_node_with_dual_serials_and_transport(repo, node_id, serial, None, None, None, None).await;
}

async fn seed_node_with_dual_serials_and_transport(
    repo: &NodeRepository,
    node_id: &str,
    client_serial: Option<&str>,
    server_serial: Option<&str>,
    transport: Option<NodeTransport>,
    address: Option<&str>,
    port: Option<u16>,
) {
    repo.upsert_node(&NodeUpsertInput {
        node_id: NodeId::new(node_id).unwrap(),
        hostname: "host".into(),
        display_name: node_id.into(),
        certificate_serial: client_serial.map(str::to_string),
        server_certificate_serial: server_serial.map(str::to_string),
        agent_version: Some("0.1.0".into()),
        control_plane_version: Some("0.1.0".into()),
        agent_transport: transport,
        agent_grpc_address: address.map(str::to_string),
        agent_grpc_port: port,
        agent_advertise_addr: address.map(str::to_string),
        enrolled_unix_ms: 1000,
        last_seen_unix_ms: 1000,
    })
    .await
    .expect("seed node");
}

async fn rotate_test_service() -> (EnrollmentServiceImplementation, NodeRepository) {
    rotate_test_service_with(Arc::new(MockCertIssuer)).await
}

async fn rotate_test_service_with(
    issuer: Arc<dyn CertificateIssuer>,
) -> (EnrollmentServiceImplementation, NodeRepository) {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let node_repo = NodeRepository::new(test_db.pool.clone());
    let token_repo = BootstrapTokenRepository::new(test_db.pool.clone());
    let vtep_repo = VtepRepository::new(test_db.pool.clone());
    let service = EnrollmentServiceImplementation::new(
        node_repo.clone(),
        token_repo,
        Some(issuer),
        vtep_repo,
    );
    (service, node_repo)
}

/// Like [`rotate_test_service_with`], but also returns the pool so a test can
/// age the predecessor recovery window directly.
async fn rotate_scripted_service(
    pairs: &[(&str, &str)],
) -> (EnrollmentServiceImplementation, NodeRepository, StorePool) {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let token_repo = BootstrapTokenRepository::new(pool.clone());
    let vtep_repo = VtepRepository::new(pool.clone());
    let service = EnrollmentServiceImplementation::new(
        node_repo.clone(),
        token_repo,
        Some(Arc::new(ScriptedCertIssuer::new(pairs))),
        vtep_repo,
    );
    (service, node_repo, pool)
}

#[tokio::test]
async fn test_rotate_certificate_accepts_matching_presented_serial() {
    let (service, node_repo) = rotate_test_service().await;
    seed_node_with_certificate_serial(&node_repo, "node-rot", Some("old-serial")).await;

    service
        .rotate_node_certificate(
            rotate_certificate_request("node-rot"),
            Some("old-serial".into()),
            false,
            None,
        )
        .await
        .expect("matching serial must rotate");

    assert_eq!(
        node_repo
            .get_certificate_serial(&NodeId::new("node-rot").unwrap())
            .await
            .unwrap()
            .as_deref(),
        Some("mock-serial"),
        "rotation must persist the newly issued serial"
    );
    assert_eq!(
        node_repo
            .list_issued_certificate_serials(&NodeId::new("node-rot").unwrap())
            .await
            .unwrap()
            .into_iter()
            .map(|row| (row.serial, row.kind))
            .collect::<Vec<_>>(),
        vec![
            ("old-serial".into(), "client".into()),
            ("mock-serial".into(), "client".into()),
            ("mock-server-serial".into(), "server".into()),
        ],
        "a successful service rotation records both newly issued serials"
    );
}

#[tokio::test]
async fn single_host_rotation_of_a_persisted_unix_node_still_succeeds() {
    let (service, node_repo) = rotate_test_service().await;
    let node_id = NodeId::new("node-single-unix-rot").unwrap();
    seed_node_with_dual_serials_and_transport(
        &node_repo,
        node_id.as_str(),
        Some("client-old"),
        Some("server-old"),
        Some(NodeTransport::Unix),
        None,
        None,
    )
    .await;

    service
        .rotate_node_certificate(
            rotate_certificate_request(node_id.as_str()),
            Some("client-old".into()),
            false,
            None,
        )
        .await
        .expect("single-host rotation of a unix node is unchanged");

    assert_eq!(
        node_repo
            .get_certificate_serial(&node_id)
            .await
            .unwrap()
            .as_deref(),
        Some("mock-serial")
    );
}

#[tokio::test]
async fn test_rotate_certificate_rejects_stale_presented_serial() {
    let (service, node_repo) = rotate_test_service().await;
    seed_node_with_certificate_serial(&node_repo, "node-rot", Some("old-serial")).await;

    let result = service
        .rotate_node_certificate(
            rotate_certificate_request("node-rot"),
            Some("stale-serial".into()),
            false,
            None,
        )
        .await;

    match result {
        Err(ControlPlaneServiceError::PermissionDenied(msg)) => {
            assert!(msg.contains("serial"), "got: {msg}");
        }
        other => panic!("expected PermissionDenied for stale serial, got {other:?}"),
    }
    assert_eq!(
        node_repo
            .get_certificate_serial(&NodeId::new("node-rot").unwrap())
            .await
            .unwrap()
            .as_deref(),
        Some("old-serial"),
        "a rejected rotation must not mutate the stored serial"
    );
}

/// A rotation the control plane committed but whose response never reached the
/// agent leaves the agent serving the previous certificate. The next rotation
/// must be accepted with that immediately previous serial, while the
/// compare-and-swap still advances from the stored current serial. The
/// predecessor is consumed and the displaced current becomes the predecessor.
#[tokio::test]
async fn test_rotate_certificate_accepts_the_immediately_previous_serial() {
    let (service, node_repo, _pool) = rotate_scripted_service(&[("client-c", "server-c")]).await;
    let node_id = NodeId::new("node-rot-prev").unwrap();
    seed_node_with_certificate_serial(&node_repo, node_id.as_str(), Some("client-a")).await;
    // Committed rotation whose response was lost: the store now records the
    // new current serial and client-a as the single predecessor.
    assert!(node_repo
        .rotate_certificate_serials(&node_id, "client-a", "client-b", Some("server-b"), None)
        .await
        .unwrap());

    service
        .rotate_node_certificate(
            rotate_certificate_request(node_id.as_str()),
            Some("client-a".into()),
            false,
            None,
        )
        .await
        .expect("proof with the immediately previous serial must rotate");

    let serials = node_repo.get_certificate_serials(&node_id).await.unwrap();
    assert_eq!(serials.certificate_serial.as_deref(), Some("client-c"));
    assert_eq!(
        serials.previous_certificate_serial.as_deref(),
        Some("client-b"),
        "the consumed predecessor is replaced by the displaced current credential"
    );
    assert!(
        serials
            .previous_certificate_proof_expires_at
            .is_some_and(|expires| expires > time::OffsetDateTime::now_utc()),
        "the promoted predecessor carries an open recovery window"
    );
}

/// The full round-1 B3 scenario: legitimately rotate A→B (response delivered),
/// then let a holder of superseded A rotate first. A is consumed and cannot be
/// replayed, and the legitimate holder of B can still rotate instead of being
/// locked out.
#[tokio::test]
async fn test_superseded_predecessor_is_single_use_and_cannot_lock_out_the_current_credential() {
    let (service, node_repo, _pool) =
        rotate_scripted_service(&[("client-c", "server-c"), ("client-d", "server-d")]).await;
    let node_id = NodeId::new("node-b3-scenario").unwrap();
    seed_node_with_certificate_serial(&node_repo, node_id.as_str(), Some("client-a")).await;
    // Legitimate rotation whose response reached the agent: current B,
    // predecessor A.
    assert!(node_repo
        .rotate_certificate_serials(&node_id, "client-a", "client-b", Some("server-b"), None)
        .await
        .unwrap());

    // A holder of superseded A rotates. The control plane accepts it once
    // (inside the recovery window) but consumes A.
    service
        .rotate_node_certificate(
            rotate_certificate_request(node_id.as_str()),
            Some("client-a".into()),
            false,
            None,
        )
        .await
        .expect("the recorded predecessor is still accepted inside its window");
    let serials = node_repo.get_certificate_serials(&node_id).await.unwrap();
    assert_eq!(serials.certificate_serial.as_deref(), Some("client-c"));
    assert_eq!(
        serials.previous_certificate_serial.as_deref(),
        Some("client-b"),
        "A is not kept as reusable recovery authority"
    );

    // Step 3 of the review: repeating the attack with A must fail.
    let replay = service
        .rotate_node_certificate(
            rotate_certificate_request(node_id.as_str()),
            Some("client-a".into()),
            false,
            None,
        )
        .await;
    assert!(
        matches!(replay, Err(ControlPlaneServiceError::PermissionDenied(_))),
        "a consumed predecessor must not mint again, got {replay:?}"
    );

    // The legitimate holder of B is not locked out: B was promoted to the
    // single predecessor and its window is open.
    service
        .rotate_node_certificate(
            rotate_certificate_request(node_id.as_str()),
            Some("client-b".into()),
            false,
            None,
        )
        .await
        .expect("the displaced live credential must still be able to rotate");
    let serials = node_repo.get_certificate_serials(&node_id).await.unwrap();
    assert_eq!(serials.certificate_serial.as_deref(), Some("client-d"));
    assert_eq!(
        serials.previous_certificate_serial.as_deref(),
        Some("client-c")
    );
}

/// After the recovery window closes the predecessor is dead: only the current
/// serial can rotate, and the node recovers by re-enrollment.
#[tokio::test]
async fn test_rotate_certificate_rejects_a_previous_serial_after_the_recovery_window() {
    let (service, node_repo, pool) = rotate_scripted_service(&[]).await;
    let node_id = NodeId::new("node-rot-expired").unwrap();
    seed_node_with_certificate_serial(&node_repo, node_id.as_str(), Some("client-a")).await;
    assert!(node_repo
        .rotate_certificate_serials(&node_id, "client-a", "client-b", Some("server-b"), None)
        .await
        .unwrap());
    sqlx::query("UPDATE nodes SET previous_certificate_proof_expires_at = ? WHERE node_id = ?")
        .bind("2020-01-01T00:00:00Z")
        .bind(node_id.as_str())
        .execute(&pool)
        .await
        .unwrap();

    let result = service
        .rotate_node_certificate(
            rotate_certificate_request(node_id.as_str()),
            Some("client-a".into()),
            false,
            None,
        )
        .await;
    match result {
        Err(ControlPlaneServiceError::PermissionDenied(msg)) => {
            assert!(
                msg.contains("recovery window"),
                "the refusal must name the closed window; got: {msg}"
            );
        }
        other => panic!("expected the closed-window refusal, got {other:?}"),
    }
    assert_eq!(
        node_repo
            .get_certificate_serials(&node_id)
            .await
            .unwrap()
            .certificate_serial
            .as_deref(),
        Some("client-b"),
        "a refused predecessor must not mutate the stored serial"
    );
}

/// Only one predecessor is retained. Once a newer rotation records a different
/// predecessor, the older certificate can no longer prove possession.
#[tokio::test]
async fn test_rotate_certificate_rejects_an_older_than_previous_serial() {
    let (service, node_repo) = rotate_test_service().await;
    let node_id = NodeId::new("node-rot-older").unwrap();
    seed_node_with_certificate_serial(&node_repo, node_id.as_str(), Some("client-a")).await;
    assert!(node_repo
        .rotate_certificate_serials(
            &node_id,
            "client-a",
            "mock-serial",
            Some("mock-server-serial"),
            None,
        )
        .await
        .unwrap());
    // Rotation by the current serial moves the predecessor forward to
    // mock-serial, dropping client-a from the bounded window.
    assert!(node_repo
        .rotate_certificate_serials(
            &node_id,
            "mock-serial",
            "mock-serial",
            Some("mock-server-serial"),
            None,
        )
        .await
        .unwrap());

    let result = service
        .rotate_node_certificate(
            rotate_certificate_request(node_id.as_str()),
            Some("client-a".into()),
            false,
            None,
        )
        .await;
    assert!(
        matches!(result, Err(ControlPlaneServiceError::PermissionDenied(_))),
        "a serial older than the single predecessor must be refused, got {result:?}"
    );
}

#[tokio::test]
async fn test_rotate_certificate_rejects_missing_presented_serial() {
    let (service, node_repo) = rotate_test_service().await;
    seed_node_with_certificate_serial(&node_repo, "node-rot", Some("old-serial")).await;

    let result = service
        .rotate_node_certificate(rotate_certificate_request("node-rot"), None, false, None)
        .await;

    assert!(
        matches!(result, Err(ControlPlaneServiceError::PermissionDenied(_))),
        "missing presented serial must fail closed, got {result:?}"
    );
    assert_eq!(
        node_repo
            .get_certificate_serial(&NodeId::new("node-rot").unwrap())
            .await
            .unwrap()
            .as_deref(),
        Some("old-serial")
    );
}

#[tokio::test]
async fn test_rotate_certificate_rejects_legacy_null_serial() {
    let (service, node_repo) = rotate_test_service().await;
    seed_node_with_certificate_serial(&node_repo, "node-legacy", None).await;

    let result = service
        .rotate_node_certificate(
            rotate_certificate_request("node-legacy"),
            Some("any-serial".into()),
            false,
            None,
        )
        .await;

    match result {
        Err(ControlPlaneServiceError::FailedPrecondition(msg)) => {
            assert!(
                msg.contains("re-enroll"),
                "legacy-node error must tell the operator to re-enroll; got: {msg}"
            );
        }
        other => panic!("expected FailedPrecondition for legacy NULL serial, got {other:?}"),
    }
    assert_eq!(
        node_repo
            .get_certificate_serial(&NodeId::new("node-legacy").unwrap())
            .await
            .unwrap(),
        None,
        "legacy NULL serial must not be bootstrapped by a rejected rotation"
    );
}

#[tokio::test]
async fn test_rotate_certificate_insecure_mode_succeeds_without_presented_serial() {
    let (service, node_repo) = rotate_test_service().await;
    seed_node_with_certificate_serial(&node_repo, "node-dev", Some("old-serial")).await;

    service
        .rotate_node_certificate(rotate_certificate_request("node-dev"), None, true, None)
        .await
        .expect("insecure/dev mode must preserve the bypass");

    assert_eq!(
        node_repo
            .get_certificate_serial(&NodeId::new("node-dev").unwrap())
            .await
            .unwrap()
            .as_deref(),
        Some("mock-serial")
    );
}

#[tokio::test]
async fn test_rotate_certificate_insecure_mode_bootstraps_legacy_null_serial() {
    let (service, node_repo) = rotate_test_service().await;
    seed_node_with_certificate_serial(&node_repo, "node-dev-legacy", None).await;

    service
        .rotate_node_certificate(
            rotate_certificate_request("node-dev-legacy"),
            None,
            true,
            None,
        )
        .await
        .expect("insecure/dev mode must still update a legacy NULL serial");

    assert_eq!(
        node_repo
            .get_certificate_serial(&NodeId::new("node-dev-legacy").unwrap())
            .await
            .unwrap()
            .as_deref(),
        Some("mock-serial")
    );
}

#[tokio::test]
async fn test_report_bootstrap_result_persistence() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let token_repo = BootstrapTokenRepository::new(pool.clone());
    let cert_issuer = Arc::new(MockCertIssuer);
    let vtep_repo = VtepRepository::new(pool.clone());
    let service =
        EnrollmentServiceImplementation::new(node_repo, token_repo, Some(cert_issuer), vtep_repo);

    // Node must exist
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-b1', 'host-b1', 'host-b1')")
        .execute(&pool)
        .await
        .unwrap();

    let request = proto::ReportBootstrapResultRequest {
        node_id: "node-b1".into(),
        bootstrap_status: "SUCCESS".into(),
        message: "".into(),
        meta: Some(proto::RequestMeta {
            operation_id: "op-b1".into(),
            requested_by: "test".into(),
            target_node_id: "node-b1".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
    };

    service
        .report_bootstrap_result(request, None)
        .await
        .expect("Report failed");

    // Verify persistence
    let row =
        sqlx::query("SELECT success, operation_id FROM node_bootstrap_results WHERE node_id = ?")
            .bind("node-b1")
            .fetch_one(&pool)
            .await
            .unwrap();
    let success: bool = sqlx::Row::get(&row, "success");
    let operation_id: Option<String> = sqlx::Row::get(&row, "operation_id");
    assert!(success);
    assert_eq!(operation_id, Some("op-b1".to_string()));
}

#[tokio::test]
async fn test_ca_backed_issuer_issuance() {
    // Generate a temporary CA
    use rcgen::{CertificateParams, DistinguishedName, DnType, IsCa, KeyPair};
    let mut ca_params = CertificateParams::default();
    ca_params.distinguished_name = DistinguishedName::new();
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "Test CA");
    ca_params.is_ca = IsCa::Ca(rcgen::BasicConstraints::Unconstrained);

    let ca_key_pair = KeyPair::generate().unwrap();
    let ca_cert = ca_params.self_signed(&ca_key_pair).unwrap();
    let ca_cert_pem = ca_cert.pem();
    let ca_key_pem = ca_key_pair.serialize_pem();

    let issuer =
        CaBackedCertificateIssuer::new(&ca_cert_pem, &ca_key_pem).expect("Failed to create issuer");
    let node_id = NodeId::new("test-node-1").unwrap();

    let issued = issuer
        .issue_node_identities(&node_id, None)
        .await
        .expect("Failed to issue cert")
        .client;

    // Basic format checks
    assert!(!issued.certificate_pem.is_empty());
    assert!(!issued.private_key_pem.is_empty());
    assert_eq!(issued.ca_pem, ca_cert_pem.as_bytes());

    // Cryptographic chain verification
    use x509_parser::prelude::*;

    // 1. Parse leaf cert from PEM
    let (_, leaf_pem) = parse_x509_pem(&issued.certificate_pem).expect("Failed to parse leaf PEM");
    let (_, leaf) =
        X509Certificate::from_der(&leaf_pem.contents).expect("Failed to parse leaf DER");

    // 2. Verify Subject Common Name
    let cn = leaf
        .subject()
        .iter_common_name()
        .next()
        .unwrap()
        .as_str()
        .unwrap();
    assert_eq!(cn, node_id.as_str());

    // 3. Verify Signature using CA public key
    let (_, ca_pem_parsed) =
        parse_x509_pem(ca_cert_pem.as_bytes()).expect("Failed to parse CA PEM");
    let (_, ca) =
        X509Certificate::from_der(&ca_pem_parsed.contents).expect("Failed to parse CA DER");

    // Verify signature
    leaf.verify_signature(Some(ca.public_key()))
        .expect("Certificate signature verification failed");
}

#[tokio::test]
async fn test_ca_backed_issuer_bounds_certificate_lifetime() {
    // H3 (#661 review): `CertificateParams::default()` yields 1975→4096.
    // Issued node certs must be short-lived so the denylist story is true.
    use rcgen::{CertificateParams, DistinguishedName, DnType, IsCa, KeyPair};
    let mut ca_params = CertificateParams::default();
    ca_params.distinguished_name = DistinguishedName::new();
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "Test CA");
    ca_params.is_ca = IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let ca_key_pair = KeyPair::generate().unwrap();
    let ca_cert = ca_params.self_signed(&ca_key_pair).unwrap();
    let issuer = CaBackedCertificateIssuer::new(&ca_cert.pem(), &ca_key_pair.serialize_pem())
        .expect("create issuer");

    let issued = issuer
        .issue_node_identities(&NodeId::new("node-lifetime").unwrap(), None)
        .await
        .expect("issue cert")
        .client;

    use x509_parser::prelude::*;
    let (_, leaf_pem) = parse_x509_pem(&issued.certificate_pem).expect("parse leaf PEM");
    let (_, leaf) = X509Certificate::from_der(&leaf_pem.contents).expect("parse leaf DER");
    let validity = leaf.validity();
    let lifetime = validity.not_after.timestamp() - validity.not_before.timestamp();

    assert!(
        (89..=91).contains(&(lifetime / 86_400)),
        "lifetime must be bounded to ~90 days, got {lifetime}s"
    );
    let now = ::time::OffsetDateTime::now_utc().unix_timestamp();
    assert!(
        (validity.not_before.timestamp() - now).abs() < 15 * 60,
        "not_before must allow only a small clock-skew window"
    );
    assert!(
        validity.not_after.timestamp() > now,
        "issued certificate must not already be expired"
    );
}

#[tokio::test]
async fn test_ca_backed_issuer_serial_round_trips_through_peer_parser() {
    // #661 proof-of-possession relies on the peer parser recovering the exact
    // string that CaBackedCertificateIssuer stored at enrollment/rotation time.
    use rcgen::{CertificateParams, DistinguishedName, DnType, IsCa, KeyPair};
    let mut ca_params = CertificateParams::default();
    ca_params.distinguished_name = DistinguishedName::new();
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "Test CA");
    ca_params.is_ca = IsCa::Ca(rcgen::BasicConstraints::Unconstrained);

    let ca_key_pair = KeyPair::generate().unwrap();
    let ca_cert = ca_params.self_signed(&ca_key_pair).unwrap();
    let issuer = CaBackedCertificateIssuer::new(&ca_cert.pem(), &ca_key_pair.serialize_pem())
        .expect("create issuer");

    let issued = issuer
        .issue_node_identities(&NodeId::new("node-serial-round-trip").unwrap(), None)
        .await
        .expect("issue cert")
        .client;

    let (_, leaf_pem) =
        x509_parser::prelude::parse_x509_pem(&issued.certificate_pem).expect("parse leaf PEM");
    let parsed = crate::parse_serial_from_der(&leaf_pem.contents)
        .expect("parse serial")
        .expect("certificate must carry a textual serial");

    assert_eq!(
        parsed, issued.serial,
        "parser must return the exact serial stored by CaBackedCertificateIssuer"
    );
}

fn test_ca_issuer() -> CaBackedCertificateIssuer {
    use rcgen::{CertificateParams, DistinguishedName, DnType, IsCa, KeyPair};

    let mut ca_params = CertificateParams::default();
    ca_params.distinguished_name = DistinguishedName::new();
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "Dual Node Test CA");
    ca_params.is_ca = IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let ca_key_pair = KeyPair::generate().unwrap();
    let ca_cert = ca_params.self_signed(&ca_key_pair).unwrap();
    CaBackedCertificateIssuer::new(&ca_cert.pem(), &ca_key_pair.serialize_pem())
        .expect("create CA-backed issuer")
}

fn leaf_der(pem: &[u8]) -> Vec<u8> {
    use x509_parser::prelude::parse_x509_pem;
    parse_x509_pem(pem).expect("parse leaf PEM").1.contents
}

fn assert_chv_serial_shape(serial: &str) {
    assert_eq!(serial.len(), 8, "serial must be 8 chars, got {serial:?}");
    assert!(
        serial
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "serial must be lowercase hex, got {serial:?}"
    );
}

fn first_dns_name<'a>(cert: &'a x509_parser::certificate::X509Certificate<'_>) -> &'a str {
    use x509_parser::prelude::*;
    let san = cert
        .subject_alternative_name()
        .expect("parse SAN")
        .expect("certificate must carry a SAN");
    match san.value.general_names.first() {
        Some(GeneralName::DNSName(name)) => name,
        other => panic!("first SAN must be a DNS name, got {other:?}"),
    }
}

fn ip_sans(cert: &x509_parser::certificate::X509Certificate<'_>) -> Vec<Vec<u8>> {
    use x509_parser::prelude::*;
    let Some(san) = cert.subject_alternative_name().expect("parse SAN") else {
        return Vec::new();
    };
    san.value
        .general_names
        .iter()
        .filter_map(|name| match name {
            GeneralName::IPAddress(bytes) => Some(bytes.to_vec()),
            _ => None,
        })
        .collect()
}

fn enrollment_request(
    node_id: &str,
    transport: proto::AgentTransport,
    advertise_addr: &str,
    port: u16,
) -> proto::EnrollmentRequest {
    proto::EnrollmentRequest {
        bootstrap_token: "123".into(),
        inventory: Some(proto::NodeInventory {
            node_id: node_id.into(),
            hostname: "host".into(),
            architecture: "x86_64".into(),
            cpu_threads: 8,
            memory_bytes: 1024,
            agent_transport: transport as i32,
            agent_advertise_addr: advertise_addr.into(),
            agent_grpc_port: u32::from(port),
            ..Default::default()
        }),
        versions: Some(proto::ServiceVersions {
            node_id: node_id.into(),
            chv_agent_version: "1.0.0".into(),
            chv_stord_version: "1.0.0".into(),
            chv_nwd_version: "1.0.0".into(),
            cloud_hypervisor_version: "40.0.0".into(),
            host_bundle_version: "1.2.3".into(),
        }),
    }
}

const DUAL_TOKEN_HASH: &str = "a665a45920422f9d417e4867efdc4fb8a04a1f3fff1fa07e998e86f7f7a27ae3";

async fn seed_dual_enrollment_token(pool: &StorePool) {
    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use) VALUES (?, false)")
        .bind(DUAL_TOKEN_HASH)
        .execute(pool)
        .await
        .expect("seed bootstrap token");
}

fn ca_backed_service(
    db: &chv_controlplane_store::test_util::TestDb,
) -> EnrollmentServiceImplementation {
    EnrollmentServiceImplementation::new(
        NodeRepository::new(db.pool.clone()),
        BootstrapTokenRepository::new(db.pool.clone()),
        Some(Arc::new(test_ca_issuer())),
        VtepRepository::new(db.pool.clone()),
    )
    .with_node_agent_credentials(NodeAgentCredentialRepository::with_crypto(
        db.pool.clone(),
        chv_controlplane_store::test_util::test_credential_encryption(),
    ))
}

#[tokio::test]
async fn ca_backed_issuer_mints_distinct_client_and_server_identities() {
    use x509_parser::prelude::*;

    let issuer = test_ca_issuer();
    let node_id = NodeId::new("node-dual-shape").unwrap();
    let identities = issuer
        .issue_node_identities(&node_id, None)
        .await
        .expect("issue both identities");

    assert_ne!(
        identities.client.serial, identities.server.serial,
        "the two identities must never share a serial"
    );
    assert_chv_serial_shape(&identities.client.serial);
    assert_chv_serial_shape(&identities.server.serial);

    let client_der = leaf_der(&identities.client.certificate_pem);
    let (_, client) = X509Certificate::from_der(&client_der).expect("parse client DER");
    assert_eq!(
        client
            .subject()
            .iter_common_name()
            .next()
            .unwrap()
            .as_str()
            .unwrap(),
        node_id.as_str()
    );
    assert_eq!(first_dns_name(&client), node_id.as_str());
    assert!(ip_sans(&client).is_empty(), "the client LEAF has no IP SAN");

    let eku = client.extended_key_usage().unwrap().unwrap().value;
    assert!(eku.client_auth, "client identity must allow clientAuth");
    assert!(
        !eku.server_auth,
        "client identity must not allow serverAuth"
    );
    assert!(
        !eku.any
            && !eku.code_signing
            && !eku.email_protection
            && !eku.time_stamping
            && !eku.ocsp_signing
            && eku.other.is_empty(),
        "client EKU must be exactly clientAuth"
    );
    let ku = client.key_usage().unwrap().unwrap().value;
    assert!(ku.digital_signature());
    assert!(
        !ku.key_cert_sign()
            && !ku.crl_sign()
            && !ku.key_encipherment()
            && !ku.data_encipherment()
            && !ku.key_agreement()
            && !ku.non_repudiation()
            && !ku.encipher_only()
            && !ku.decipher_only()
    );

    let server_der = leaf_der(&identities.server.certificate_pem);
    let (_, server) = X509Certificate::from_der(&server_der).expect("parse server DER");
    assert_eq!(
        server
            .subject()
            .iter_common_name()
            .next()
            .unwrap()
            .as_str()
            .unwrap(),
        node_id.as_str()
    );
    assert_eq!(first_dns_name(&server), node_id.as_str());
    assert!(
        ip_sans(&server).is_empty(),
        "no advertised address means no IP SAN"
    );
    let eku = server.extended_key_usage().unwrap().unwrap().value;
    assert!(eku.server_auth, "server identity must allow serverAuth");
    assert!(
        !eku.client_auth,
        "server identity must not allow clientAuth"
    );

    let validity = client.validity();
    let lifetime = validity.not_after.timestamp() - validity.not_before.timestamp();
    assert!(
        (89..=91).contains(&(lifetime / 86_400)),
        "lifetime must be bounded to ~90 days, got {lifetime}s"
    );
    let now = ::time::OffsetDateTime::now_utc().unix_timestamp();
    assert!(
        (validity.not_before.timestamp() - now).abs() < 15 * 60,
        "not_before must allow only a small clock-skew window"
    );
    assert_eq!(
        server.validity().not_after.timestamp(),
        validity.not_after.timestamp(),
        "both identities share the same validity window"
    );
}

#[tokio::test]
async fn ca_backed_server_identity_carries_the_advertised_ip_san() {
    use x509_parser::prelude::*;

    let issuer = test_ca_issuer();
    let node_id = NodeId::new("node-dual-ip").unwrap();
    let addr: std::net::IpAddr = "192.168.10.20".parse().unwrap();
    let identities = issuer
        .issue_node_identities(&node_id, Some(addr))
        .await
        .expect("issue with IP SAN");

    let server_der = leaf_der(&identities.server.certificate_pem);
    let (_, server) = X509Certificate::from_der(&server_der).expect("parse server DER");
    assert_eq!(first_dns_name(&server), node_id.as_str());
    assert_eq!(
        ip_sans(&server),
        vec![vec![192, 168, 10, 20]],
        "the server identity must carry the advertised address as an IP SAN"
    );

    let client_der = leaf_der(&identities.client.certificate_pem);
    let (_, client) = X509Certificate::from_der(&client_der).expect("parse client DER");
    assert!(
        ip_sans(&client).is_empty(),
        "the client identity never carries the server IP SAN"
    );
}

#[tokio::test]
async fn ca_backed_issuer_rejects_non_unicast_advertise_addr() {
    let issuer = test_ca_issuer();
    let node_id = NodeId::new("node-dual-bad-ip").unwrap();

    for raw in [
        "127.0.0.1",
        "0.0.0.0",
        "169.254.10.20",
        "224.0.0.1",
        "255.255.255.255",
        "::1",
        "::",
        "fe80::1",
        "ff02::1",
    ] {
        let addr: std::net::IpAddr = raw.parse().unwrap();
        match issuer.issue_node_identities(&node_id, Some(addr)).await {
            Err(ControlPlaneServiceError::InvalidArgument(message)) => assert!(
                message.contains("agent_advertise_addr"),
                "error must name agent_advertise_addr, got: {message}"
            ),
            Ok(_) => panic!("{raw} must be rejected"),
            Err(other) => panic!("{raw} rejected with the wrong error: {other:?}"),
        }
    }
}

#[tokio::test]
async fn enrollment_over_tcp_returns_and_persists_both_identities() {
    use x509_parser::prelude::*;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    seed_dual_enrollment_token(&test_db.pool).await;
    let node_repo = NodeRepository::new(test_db.pool.clone());
    let service = ca_backed_service(&test_db);

    let response = service
        .enroll_node(
            enrollment_request(
                "node-dual-enroll",
                proto::AgentTransport::Tcp,
                "192.168.10.20",
                9443,
            ),
            None,
            None,
        )
        .await
        .expect("enroll over tcp");

    assert!(!response.certificate_pem.is_empty());
    assert!(!response.private_key_pem.is_empty());
    assert!(!response.server_certificate_pem.is_empty());
    assert!(!response.server_private_key_pem.is_empty());
    assert!(!response.ca_pem.is_empty());

    let node_id = NodeId::new("node-dual-enroll").unwrap();
    let stored = node_repo.get_certificate_serials(&node_id).await.unwrap();
    let client_serial = crate::parse_serial_from_der(&leaf_der(&response.certificate_pem))
        .unwrap()
        .unwrap();
    let server_serial = crate::parse_serial_from_der(&leaf_der(&response.server_certificate_pem))
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.certificate_serial.as_deref(),
        Some(client_serial.as_str())
    );
    assert_eq!(
        stored.server_certificate_serial.as_deref(),
        Some(server_serial.as_str())
    );
    assert_ne!(client_serial, server_serial);

    let server_der = leaf_der(&response.server_certificate_pem);
    let (_, server) = X509Certificate::from_der(&server_der).unwrap();
    assert_eq!(ip_sans(&server), vec![vec![192, 168, 10, 20]]);

    let record = node_repo.get_node_transport(&node_id).await.unwrap();
    assert_eq!(record.agent_transport, "tcp");
    assert_eq!(record.agent_grpc_address.as_deref(), Some("192.168.10.20"));
    assert_eq!(record.agent_grpc_port, Some(9443));
    assert_eq!(
        record.agent_endpoint_generation, 1,
        "dual issuance must not disturb the endpoint generation"
    );
}

#[tokio::test]
async fn enrollment_and_rotation_issue_and_rotate_a_node_bound_credential() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    seed_dual_enrollment_token(&test_db.pool).await;
    let node_repo = NodeRepository::new(test_db.pool.clone());
    let credential_repo = NodeAgentCredentialRepository::with_crypto(
        test_db.pool.clone(),
        chv_controlplane_store::test_util::test_credential_encryption(),
    );
    let service = ca_backed_service(&test_db);

    let enrolled = service
        .enroll_node(
            enrollment_request(
                "node-credential",
                proto::AgentTransport::Tcp,
                "192.168.10.20",
                9443,
            ),
            None,
            None,
        )
        .await
        .expect("enrollment issues a credential");

    assert!(!enrolled.node_credential_id.is_empty());
    assert_eq!(enrolled.node_credential_secret.len(), 64);
    assert_eq!(
        enrolled.node_credential_audience,
        "chv:agent:node-credential"
    );
    assert_eq!(enrolled.node_credential_epoch, 1);
    let active = credential_repo
        .get_active("node-credential")
        .await
        .unwrap()
        .expect("enrollment persisted the active credential");
    assert_eq!(active.credential.credential_id, enrolled.node_credential_id);
    assert_eq!(active.credential.secret, enrolled.node_credential_secret);
    assert_eq!(active.credential.node_id, "node-credential");
    assert_eq!(
        active.credential.audience,
        enrolled.node_credential_audience
    );
    assert_eq!(active.credential.epoch, 1);

    let stored_secret: String = sqlx::query_scalar(
        "SELECT secret_ciphertext FROM node_agent_credentials WHERE node_id = 'node-credential'",
    )
    .fetch_one(&test_db.pool)
    .await
    .unwrap();
    assert!(stored_secret.starts_with("enc:"));
    assert!(!stored_secret.contains(&enrolled.node_credential_secret));

    // Rotation issues a fresh credential in the same commit as the new
    // certificate serials and retires the enrollment credential.
    let node_id = NodeId::new("node-credential").unwrap();
    let serial_before = node_repo
        .get_certificate_serials(&node_id)
        .await
        .unwrap()
        .certificate_serial
        .expect("enrolled serial");
    let rotated = service
        .rotate_node_certificate(
            rotate_certificate_request("node-credential"),
            Some(serial_before),
            false,
            None,
        )
        .await
        .expect("rotation issues a fresh credential");

    assert!(!rotated.node_credential_id.is_empty());
    assert_ne!(rotated.node_credential_id, enrolled.node_credential_id);
    assert_ne!(
        rotated.node_credential_secret,
        enrolled.node_credential_secret
    );
    assert_eq!(
        rotated.node_credential_audience,
        "chv:agent:node-credential"
    );
    assert_eq!(rotated.node_credential_epoch, 2);
    let active = credential_repo
        .get_active("node-credential")
        .await
        .unwrap()
        .expect("rotated credential is active");
    assert_eq!(active.credential.credential_id, rotated.node_credential_id);
    assert_eq!(active.credential.secret, rotated.node_credential_secret);
    assert_eq!(active.credential.epoch, 2);

    let rows = credential_repo
        .list_for_node("node-credential")
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].credential_id, enrolled.node_credential_id);
    assert!(rows[0].revoked_at.is_some());
    assert_eq!(rows[0].revoked_reason.as_deref(), Some("rotated"));
    assert_eq!(rows[1].credential_id, rotated.node_credential_id);
    assert!(rows[1].revoked_at.is_none());
}

#[tokio::test]
async fn multi_host_enrollment_refuses_to_issue_without_a_credential_repository() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let issuer = Arc::new(CountingCertIssuer::default());
    let service = EnrollmentServiceImplementation::new(
        node_repo,
        BootstrapTokenRepository::new(pool.clone()),
        Some(issuer.clone()),
        VtepRepository::new(pool.clone()),
    )
    .with_deployment_topology(DeploymentTopology::MultiHost);

    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use) VALUES (?, true)")
        .bind(DUAL_TOKEN_HASH)
        .execute(&pool)
        .await
        .expect("seed one-time bootstrap token");

    let error = service
        .enroll_node(
            enrollment_request(
                "node-mh-no-cred",
                proto::AgentTransport::Tcp,
                "192.168.10.20",
                9443,
            ),
            None,
            None,
        )
        .await
        .expect_err("multi-host must refuse to enroll without a node credential repository");
    assert!(
        matches!(error, ControlPlaneServiceError::Internal(_)),
        "got {error:?}"
    );
    assert!(
        error.to_string().contains("credential repository"),
        "got {error}"
    );
    assert_eq!(issuer.calls(), 0, "no certificate may be minted");
    let used_at: Option<String> =
        sqlx::query_scalar("SELECT used_at FROM bootstrap_tokens WHERE token_hash = ?")
            .bind(DUAL_TOKEN_HASH)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(used_at, None, "the bootstrap token must not be consumed");
    let node_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM nodes WHERE node_id = 'node-mh-no-cred'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(node_rows, 0);
}

#[tokio::test]
async fn enrollment_and_rotation_fail_closed_before_token_mint_or_cas_when_encryption_is_unavailable(
) {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let issuer = Arc::new(CountingCertIssuer::default());
    let service = EnrollmentServiceImplementation::new(
        node_repo.clone(),
        BootstrapTokenRepository::new(pool.clone()),
        Some(issuer.clone()),
        VtepRepository::new(pool.clone()),
    )
    .with_node_agent_credentials(NodeAgentCredentialRepository::with_crypto(
        pool.clone(),
        chv_controlplane_store::CredentialEncryption::without_key(),
    ));

    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use) VALUES (?, true)")
        .bind(DUAL_TOKEN_HASH)
        .execute(&pool)
        .await
        .expect("seed one-time bootstrap token");

    let error = service
        .enroll_node(
            enrollment_request(
                "node-no-key",
                proto::AgentTransport::Tcp,
                "192.168.10.20",
                9443,
            ),
            None,
            None,
        )
        .await
        .expect_err("missing encryption key must fail enrollment closed");
    assert!(
        matches!(error, ControlPlaneServiceError::Store(_)),
        "got {error:?}"
    );
    assert!(
        error
            .to_string()
            .contains("credential encryption is unavailable"),
        "got {error}"
    );
    assert_eq!(issuer.calls(), 0);
    let used_at: Option<String> =
        sqlx::query_scalar("SELECT used_at FROM bootstrap_tokens WHERE token_hash = ?")
            .bind(DUAL_TOKEN_HASH)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(used_at, None, "encryption failure must not burn the token");
    let node_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM nodes WHERE node_id = 'node-no-key'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(node_rows, 0);

    // Rotation must fail before minting certificates or changing serials.
    seed_node_with_dual_serials_and_transport(
        &node_repo,
        "node-no-key-rot",
        Some("client-old"),
        Some("server-old"),
        Some(NodeTransport::Tcp),
        Some("192.168.10.20"),
        Some(9443),
    )
    .await;
    let rotation_error = service
        .rotate_node_certificate(
            rotate_certificate_request("node-no-key-rot"),
            Some("client-old".into()),
            false,
            None,
        )
        .await
        .expect_err("missing encryption key must fail rotation closed");
    assert!(
        matches!(rotation_error, ControlPlaneServiceError::Store(_)),
        "got {rotation_error:?}"
    );
    assert!(
        rotation_error
            .to_string()
            .contains("credential encryption is unavailable"),
        "got {rotation_error}"
    );
    assert_eq!(issuer.calls(), 0, "rotation must not mint key material");
    let stored = node_repo
        .get_certificate_serials(&NodeId::new("node-no-key-rot").unwrap())
        .await
        .unwrap();
    assert_eq!(stored.certificate_serial.as_deref(), Some("client-old"));
    assert_eq!(
        stored.server_certificate_serial.as_deref(),
        Some("server-old")
    );
}

#[tokio::test]
async fn enrollment_over_unix_issues_a_server_identity_without_ip_san() {
    use x509_parser::prelude::*;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    seed_dual_enrollment_token(&test_db.pool).await;
    let node_repo = NodeRepository::new(test_db.pool.clone());
    let service = ca_backed_service(&test_db);

    let response = service
        .enroll_node(
            enrollment_request("node-unix-enroll", proto::AgentTransport::Unix, "", 0),
            None,
            None,
        )
        .await
        .expect("unix enrollment");

    let stored = node_repo
        .get_certificate_serials(&NodeId::new("node-unix-enroll").unwrap())
        .await
        .unwrap();
    assert!(stored.certificate_serial.is_some());
    assert!(
        stored.server_certificate_serial.is_some(),
        "unix nodes still receive both identities"
    );
    let server_der = leaf_der(&response.server_certificate_pem);
    let (_, server) = X509Certificate::from_der(&server_der).unwrap();
    assert!(
        ip_sans(&server).is_empty(),
        "a unix node has no advertised IP to put in a SAN"
    );
    assert_eq!(
        first_dns_name(&server),
        "node-unix-enroll",
        "the server identity always carries the node id DNS SAN"
    );
}

#[tokio::test]
async fn multi_host_enrollment_over_tcp_issues_the_advertised_ip_san() {
    use x509_parser::prelude::*;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    seed_dual_enrollment_token(&test_db.pool).await;
    let node_repo = NodeRepository::new(test_db.pool.clone());
    let service =
        ca_backed_service(&test_db).with_deployment_topology(DeploymentTopology::MultiHost);

    let response = service
        .enroll_node(
            enrollment_request(
                "node-mh-tcp",
                proto::AgentTransport::Tcp,
                "192.168.10.20",
                9443,
            ),
            None,
            None,
        )
        .await
        .expect("multi-host enrollment over tcp");

    let record = node_repo
        .get_node_transport(&NodeId::new("node-mh-tcp").unwrap())
        .await
        .unwrap();
    assert_eq!(record.agent_transport, "tcp");
    assert_eq!(record.agent_grpc_address.as_deref(), Some("192.168.10.20"));
    assert_eq!(record.agent_grpc_port, Some(9443));

    let server_der = leaf_der(&response.server_certificate_pem);
    let (_, server) = X509Certificate::from_der(&server_der).unwrap();
    assert_eq!(
        ip_sans(&server),
        vec![vec![192, 168, 10, 20]],
        "the issued server identity must carry the advertised IP SAN"
    );
}

#[tokio::test]
async fn multi_host_enrollment_rejects_a_unix_advertisement_without_writes_or_token_use() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let issuer = Arc::new(CountingCertIssuer::default());
    let service = EnrollmentServiceImplementation::new(
        node_repo.clone(),
        BootstrapTokenRepository::new(pool.clone()),
        Some(issuer.clone()),
        VtepRepository::new(pool.clone()),
    )
    .with_deployment_topology(DeploymentTopology::MultiHost)
    .with_node_agent_credentials(NodeAgentCredentialRepository::with_crypto(
        pool.clone(),
        chv_controlplane_store::test_util::test_credential_encryption(),
    ));

    // One-time token: a refusal that consumed it would make recovery
    // impossible without operator action.
    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use) VALUES (?, true)")
        .bind(DUAL_TOKEN_HASH)
        .execute(&pool)
        .await
        .expect("seed one-time bootstrap token");

    let error = service
        .enroll_node(
            enrollment_request("node-mh-unix", proto::AgentTransport::Unix, "", 0),
            None,
            None,
        )
        .await
        .expect_err("multi-host must refuse a unix advertisement");

    match error {
        ControlPlaneServiceError::InvalidArgument(message) => {
            assert!(
                message.starts_with("NODE_ENDPOINT_INVALID: "),
                "got: {message}"
            );
            assert!(message.contains("advertised unix"), "got: {message}");
            assert!(message.contains("agent_grpc_address"), "got: {message}");
            assert!(message.contains("agent_grpc_port"), "got: {message}");
            assert!(message.contains("agent_advertise_addr"), "got: {message}");
            assert!(message.contains("[agent.grpc]"), "got: {message}");
            assert!(message.contains("ADR-029 §1"), "got: {message}");
            assert!(
                message.contains("Nothing was enrolled and no certificate was issued"),
                "got: {message}"
            );
        }
        other => panic!("expected InvalidArgument, got {other:?}"),
    }

    assert_eq!(issuer.calls(), 0, "no certificate may be minted");
    let node_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM nodes WHERE node_id = 'node-mh-unix'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(node_rows, 0, "no node row may be written");
    let used_at: Option<String> =
        sqlx::query_scalar("SELECT used_at FROM bootstrap_tokens WHERE token_hash = ?")
            .bind(DUAL_TOKEN_HASH)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(used_at, None, "the bootstrap token must not be consumed");

    // The same token still enrolls once the node advertises TCP.
    service
        .enroll_node(
            enrollment_request(
                "node-mh-unix",
                proto::AgentTransport::Tcp,
                "192.168.10.20",
                9443,
            ),
            None,
            None,
        )
        .await
        .expect("the unconsumed token must remain usable");
    assert_eq!(issuer.calls(), 1);
}

#[tokio::test]
async fn multi_host_enrollment_rejects_a_missing_advertisement() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let service =
        ca_backed_service(&test_db).with_deployment_topology(DeploymentTopology::MultiHost);

    let error = service
        .enroll_node(
            enrollment_request("node-mh-none", proto::AgentTransport::Unspecified, "", 0),
            None,
            None,
        )
        .await
        .expect_err("multi-host must refuse a node with no advertisement");

    match error {
        ControlPlaneServiceError::InvalidArgument(message) => {
            assert!(
                message.starts_with("NODE_ENDPOINT_INVALID: "),
                "got: {message}"
            );
            assert!(message.contains("advertised nothing"), "got: {message}");
            assert!(message.contains("ADR-029 §1"), "got: {message}");
        }
        other => panic!("expected InvalidArgument, got {other:?}"),
    }
}

#[tokio::test]
async fn multi_host_rotation_refuses_a_persisted_unix_node() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let node_repo = NodeRepository::new(test_db.pool.clone());
    let issuer = Arc::new(CountingCertIssuer::default());
    let service = EnrollmentServiceImplementation::new(
        node_repo.clone(),
        BootstrapTokenRepository::new(test_db.pool.clone()),
        Some(issuer.clone()),
        VtepRepository::new(test_db.pool.clone()),
    )
    .with_deployment_topology(DeploymentTopology::MultiHost)
    .with_node_agent_credentials(NodeAgentCredentialRepository::with_crypto(
        test_db.pool.clone(),
        chv_controlplane_store::test_util::test_credential_encryption(),
    ));
    let node_id = "node-mh-rot-unix";
    seed_node_with_dual_serials_and_transport(
        &node_repo,
        node_id,
        Some("client-old"),
        Some("server-old"),
        Some(NodeTransport::Unix),
        None,
        None,
    )
    .await;

    let error = service
        .rotate_node_certificate(
            rotate_certificate_request(node_id),
            Some("client-old".into()),
            false,
            None,
        )
        .await
        .expect_err("multi-host must not rotate a node it cannot dial");

    match error {
        ControlPlaneServiceError::InvalidArgument(message) => {
            assert!(
                message.starts_with("NODE_ENDPOINT_INVALID: "),
                "got: {message}"
            );
            assert!(
                message.contains("persisted agent_transport = unix"),
                "got: {message}"
            );
            assert!(message.contains("relabelled"), "got: {message}");
            assert!(message.contains("ADR-029 §5"), "got: {message}");
            assert!(
                message.contains("No certificate was issued"),
                "got: {message}"
            );
        }
        other => panic!("expected InvalidArgument, got {other:?}"),
    }

    assert_eq!(issuer.calls(), 0, "rotation must not mint key material");
    let stored = node_repo
        .get_certificate_serials(&NodeId::new(node_id).unwrap())
        .await
        .unwrap();
    assert_eq!(stored.certificate_serial.as_deref(), Some("client-old"));
    assert_eq!(
        stored.server_certificate_serial.as_deref(),
        Some("server-old")
    );
}

#[tokio::test]
async fn rotation_rotates_both_serials_and_uses_the_persisted_ip_san() {
    use x509_parser::prelude::*;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let node_repo = NodeRepository::new(test_db.pool.clone());
    let service = ca_backed_service(&test_db);
    let node_id = NodeId::new("node-dual-rotate").unwrap();
    seed_node_with_dual_serials_and_transport(
        &node_repo,
        node_id.as_str(),
        Some("client-old"),
        Some("server-old"),
        Some(NodeTransport::Tcp),
        Some("192.168.10.20"),
        Some(9443),
    )
    .await;

    let response = service
        .rotate_node_certificate(
            rotate_certificate_request(node_id.as_str()),
            Some("client-old".into()),
            false,
            None,
        )
        .await
        .expect("rotate both identities");

    let stored = node_repo.get_certificate_serials(&node_id).await.unwrap();
    let client_serial = crate::parse_serial_from_der(&leaf_der(&response.certificate_pem))
        .unwrap()
        .unwrap();
    let server_serial = crate::parse_serial_from_der(&leaf_der(&response.server_certificate_pem))
        .unwrap()
        .unwrap();
    assert_ne!(client_serial, "client-old");
    assert_ne!(server_serial, "server-old");
    assert_ne!(client_serial, server_serial);
    assert_eq!(
        stored.certificate_serial.as_deref(),
        Some(client_serial.as_str())
    );
    assert_eq!(
        stored.server_certificate_serial.as_deref(),
        Some(server_serial.as_str())
    );

    let server_der = leaf_der(&response.server_certificate_pem);
    let (_, server) = X509Certificate::from_der(&server_der).unwrap();
    assert_eq!(ip_sans(&server), vec![vec![192, 168, 10, 20]]);
    assert_eq!(first_dns_name(&server), node_id.as_str());
}

#[tokio::test]
async fn stale_rotation_error_leaves_both_serials_unchanged() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let node_repo = NodeRepository::new(test_db.pool.clone());
    let service = ca_backed_service(&test_db);
    let node_id = NodeId::new("node-dual-stale-rotate").unwrap();
    seed_node_with_dual_serials_and_transport(
        &node_repo,
        node_id.as_str(),
        Some("client-old"),
        Some("server-old"),
        Some(NodeTransport::Tcp),
        Some("192.168.10.20"),
        Some(9443),
    )
    .await;

    let result = service
        .rotate_node_certificate(
            rotate_certificate_request(node_id.as_str()),
            Some("client-stale".into()),
            false,
            None,
        )
        .await;

    assert!(
        matches!(result, Err(ControlPlaneServiceError::PermissionDenied(_))),
        "a stale presented serial must keep the existing error, got {result:?}"
    );
    let stored = node_repo.get_certificate_serials(&node_id).await.unwrap();
    assert_eq!(stored.certificate_serial.as_deref(), Some("client-old"));
    assert_eq!(
        stored.server_certificate_serial.as_deref(),
        Some("server-old")
    );
}

#[tokio::test]
async fn rotation_is_refused_after_revoke_node_identities() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let node_repo = NodeRepository::new(test_db.pool.clone());
    let revocation_repo = CertificateRevocationRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-dual-revoked-rotate").unwrap();
    seed_node_with_dual_serials_and_transport(
        &node_repo,
        node_id.as_str(),
        Some("client-old"),
        Some("server-old"),
        Some(NodeTransport::Tcp),
        Some("192.168.10.20"),
        Some(9443),
    )
    .await;

    let revoked = revocation_repo
        .revoke_node_identities(node_id.as_str(), "compromised", Some("ops"), None, None)
        .await
        .expect("revoke both identities");
    assert_eq!(revoked.newly_revoked, vec!["client-old", "server-old"]);

    let service = ca_backed_service(&test_db).with_certificate_revocations(revocation_repo);
    let result = service
        .rotate_node_certificate(
            rotate_certificate_request(node_id.as_str()),
            Some("client-old".into()),
            false,
            None,
        )
        .await;

    match result {
        Err(ControlPlaneServiceError::PermissionDenied(message)) => assert!(
            message.contains("revoked"),
            "error must explain the revoked certificate, got: {message}"
        ),
        other => panic!("rotation after dual revocation must be refused, got {other:?}"),
    }
    let stored = node_repo.get_certificate_serials(&node_id).await.unwrap();
    assert_eq!(stored.certificate_serial.as_deref(), Some("client-old"));
    assert_eq!(
        stored.server_certificate_serial.as_deref(),
        Some("server-old")
    );

    // Even without the pre-mint denylist check, the store's compare-and-swap
    // independently refuses a revoked expected serial (check-to-commit race).
    let service_without_precheck = ca_backed_service(&test_db);
    let cas_result = service_without_precheck
        .rotate_node_certificate(
            rotate_certificate_request(node_id.as_str()),
            Some("client-old".into()),
            false,
            None,
        )
        .await;
    assert!(
        matches!(cas_result, Err(ControlPlaneServiceError::Conflict(_))),
        "the store CAS must refuse a revoked serial, got {cas_result:?}"
    );
    let stored = node_repo.get_certificate_serials(&node_id).await.unwrap();
    assert_eq!(stored.certificate_serial.as_deref(), Some("client-old"));
    assert_eq!(
        stored.server_certificate_serial.as_deref(),
        Some("server-old")
    );
}

#[tokio::test]
async fn removed_node_rejects_its_old_identity_and_volume_network_reports() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    seed_dual_enrollment_token(&test_db.pool).await;
    let node_repo = NodeRepository::new(test_db.pool.clone());
    let service = ca_backed_service(&test_db);
    let node_id = NodeId::new("node-removed-report").unwrap();

    // Enroll, then rotate so the enrollment identity becomes the recorded
    // predecessor rather than the active credential.
    let enrolled = service
        .enroll_node(
            enrollment_request(
                node_id.as_str(),
                proto::AgentTransport::Tcp,
                "192.168.10.20",
                9443,
            ),
            None,
            None,
        )
        .await
        .expect("enroll the node");
    let old_client_serial = crate::parse_serial_from_der(&leaf_der(&enrolled.certificate_pem))
        .unwrap()
        .expect("old client serial");
    let old_server_serial =
        crate::parse_serial_from_der(&leaf_der(&enrolled.server_certificate_pem))
            .unwrap()
            .expect("old server serial");

    let rotated = service
        .rotate_node_certificate(
            rotate_certificate_request(node_id.as_str()),
            Some(old_client_serial.clone()),
            false,
            None,
        )
        .await
        .expect("rotate the node identities");
    let current_client_serial = crate::parse_serial_from_der(&leaf_der(&rotated.certificate_pem))
        .unwrap()
        .expect("current client serial");
    let current_server_serial =
        crate::parse_serial_from_der(&leaf_der(&rotated.server_certificate_pem))
            .unwrap()
            .expect("current server serial");

    let removed = node_repo
        .tombstone_node(
            &NodeRemovalInput {
                node_id: node_id.clone(),
                operation_id: "op-remove-node-removed-report".into(),
                reason: "decommission".into(),
                removed_by: Some("admin".into()),
                removed_unix_ms: 2_000,
            },
            None,
        )
        .await
        .expect("tombstone the node");
    assert!(!removed.already_removed);

    // Removal must deny the whole lineage, including the predecessor that the
    // enrollment certificate still represents.
    let revocation_repo = CertificateRevocationRepository::new(test_db.pool.clone());
    for serial in [
        &old_client_serial,
        &old_server_serial,
        &current_client_serial,
        &current_server_serial,
    ] {
        assert!(
            revocation_repo.is_revoked(serial).await.unwrap(),
            "removal must revoke {serial}"
        );
    }

    // Authenticate with the old client certificate: the serial is parsed from
    // the enrolled leaf exactly as the interceptor does, and the live snapshot
    // denies it.
    let snapshot = RevocationSnapshot::load(&revocation_repo)
        .await
        .expect("load the live revocation snapshot");
    assert!(
        snapshot.is_revoked(Some(old_client_serial.as_str())),
        "the old client certificate must be denied after removal"
    );

    // Removed-node identity check: late reports are refused with the same
    // typed NotFound the VM paths produce via ensure_reporting_node.
    assert!(matches!(
        node_repo.get_node_transport(&node_id).await,
        Err(StoreError::NotFound { .. })
    ));
    let telemetry = TelemetryServiceImplementation::new(
        NodeRepository::new(test_db.pool.clone()),
        ObservedStateRepository::new(test_db.pool.clone()),
        EventRepository::new(test_db.pool.clone()),
        AlertRepository::new(test_db.pool.clone()),
    );
    let volume_report = telemetry
        .report_volume_state(proto::VolumeStateReport {
            node_id: node_id.to_string(),
            volume_id: "vol-removed".into(),
            runtime_status: "Ready".into(),
            observed_generation: "0".into(),
            health_status: "healthy".into(),
            last_error: String::new(),
            reported_unix_ms: 3_000,
            attached_vm_id: String::new(),
        })
        .await;
    assert!(
        matches!(volume_report, Err(ControlPlaneServiceError::NotFound(_))),
        "a removed node must not report volume state, got {volume_report:?}"
    );
    let network_report = telemetry
        .report_network_state(proto::NetworkStateReport {
            node_id: node_id.to_string(),
            network_id: "net-removed".into(),
            runtime_status: "Ready".into(),
            observed_generation: "0".into(),
            health_status: "healthy".into(),
            last_error: String::new(),
            reported_unix_ms: 3_000,
        })
        .await;
    assert!(
        matches!(network_report, Err(ControlPlaneServiceError::NotFound(_))),
        "a removed node must not report network state, got {network_report:?}"
    );
}

#[tokio::test]
async fn rotation_over_tcp_without_a_usable_advertise_addr_fails_closed() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let node_repo = NodeRepository::new(test_db.pool.clone());
    let service = ca_backed_service(&test_db);
    let node_id = NodeId::new("node-dual-no-addr").unwrap();
    seed_node_with_dual_serials_and_transport(
        &node_repo,
        node_id.as_str(),
        Some("client-old"),
        Some("server-old"),
        Some(NodeTransport::Tcp),
        Some("192.168.10.20"),
        Some(9443),
    )
    .await;

    for (update, corrupt) in [
        (
            "UPDATE nodes SET agent_advertise_addr = NULL WHERE node_id = ?",
            "NULL",
        ),
        (
            "UPDATE nodes SET agent_advertise_addr = 'not-an-ip' WHERE node_id = ?",
            "'not-an-ip'",
        ),
    ] {
        sqlx::query(update)
            .bind(node_id.as_str())
            .execute(&test_db.pool)
            .await
            .unwrap();

        let result = service
            .rotate_node_certificate(
                rotate_certificate_request(node_id.as_str()),
                Some("client-old".into()),
                false,
                None,
            )
            .await;
        assert!(
            matches!(result, Err(ControlPlaneServiceError::Internal(_))),
            "tcp rotation with advertise_addr={corrupt} must fail closed, got {result:?}"
        );
        let stored = node_repo.get_certificate_serials(&node_id).await.unwrap();
        assert_eq!(stored.certificate_serial.as_deref(), Some("client-old"));
        assert_eq!(
            stored.server_certificate_serial.as_deref(),
            Some("server-old")
        );
    }
}

#[tokio::test]
async fn test_enrollment_rejects_invalid_bootstrap_token() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let token_repo = chv_controlplane_store::BootstrapTokenRepository::new(pool.clone());
    let cert_issuer = Arc::new(MockCertIssuer);
    let vtep_repo = VtepRepository::new(pool);
    let service =
        EnrollmentServiceImplementation::new(node_repo, token_repo, Some(cert_issuer), vtep_repo);

    let request = proto::EnrollmentRequest {
        bootstrap_token: "invalid-token".into(),
        inventory: Some(proto::NodeInventory {
            node_id: "node-invalid".into(),
            hostname: "host".into(),
            architecture: "x86_64".into(),
            cpu_threads: 1,
            memory_bytes: 1024,
            storage_classes: vec![],
            network_capabilities: vec![],
            hypervisor_capabilities: vec![],
            labels: Default::default(),
            vtep_ip: String::new(),
            wireguard_public_key: String::new(),
            underlay_mtu: 0,
            authority_mode: Default::default(),
            agent_transport: Default::default(),
            agent_advertise_addr: String::new(),
            agent_grpc_port: 0,
            nfs_mount: None,
            migration_advertise_addr: String::new(),
            legacy_copy_replay_v1: false,
        }),
        versions: Some(proto::ServiceVersions {
            node_id: "node-invalid".into(),
            chv_agent_version: "1.0.0".into(),
            chv_stord_version: "1.0.0".into(),
            chv_nwd_version: "1.0.0".into(),
            cloud_hypervisor_version: "1.0.0".into(),
            host_bundle_version: "1.0.0".into(),
        }),
    };

    let result = service.enroll_node(request, None, None).await;
    match result {
        Err(ControlPlaneServiceError::PermissionDenied(msg))
            if msg.starts_with("ENROLLMENT_TOKEN_INVALID:") =>
        { /* Correct */ }
        other => panic!(
            "Expected ENROLLMENT_TOKEN_INVALID for an unknown token, got {:?}",
            other
        ),
    }
}

#[tokio::test]
async fn test_apply_vm_desired_state_persistence() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();

    // Insert a node to satisfy FK constraints
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-vm-1', 'host-vm-1', 'host-vm-1')")
        .execute(&pool)
        .await
        .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let desired_state_repo = DesiredStateRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());

    let service = ReconcileServiceImplementation::new(
        node_repo,
        desired_state_repo,
        event_repo,
        ObservedStateRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
    );

    let spec_json = r#"{"cpu_count": 2, "memory_bytes": 4294967296, "image_ref": "ubuntu-22.04"}"#;
    let request = proto::ApplyVmDesiredStateRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "".into(),
            requested_by: "test-user".into(),
            target_node_id: "node-vm-1".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-vm-1".into(),
        vm_id: "vm-1".into(),
        fragment: Some(proto::DesiredStateFragment {
            id: "vm-1".into(),
            kind: "Vm".into(),
            generation: "1".into(),
            spec_json: spec_json.as_bytes().to_vec(),
            policy_json: vec![],
            updated_at: "2024-01-01T00:00:00Z".into(),
            updated_by: "test-user".into(),
        }),
    };

    let result = service.apply_vm_desired_state(request, None).await;
    assert!(result.is_ok(), "Expected success, got {:?}", result);

    // Verify persistence in vm_desired_state
    let row = sqlx::query("SELECT vm_id, desired_generation FROM vm_desired_state WHERE vm_id = ?")
        .bind("vm-1")
        .fetch_one(&pool)
        .await
        .unwrap();
    let vm_id: String = sqlx::Row::get(&row, "vm_id");
    let desired_generation: i64 = sqlx::Row::get(&row, "desired_generation");
    assert_eq!(vm_id, "vm-1");
    assert_eq!(desired_generation, 1);
}

#[tokio::test]
async fn test_apply_network_desired_state_with_exposures() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();

    // Insert a node to satisfy FK constraints
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-net-1', 'host-net-1', 'host-net-1')")
        .execute(&pool)
        .await
        .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let desired_state_repo = DesiredStateRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());

    let service = ReconcileServiceImplementation::new(
        node_repo,
        desired_state_repo,
        event_repo,
        ObservedStateRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
    );

    let spec_json = r#"{"network_class": "bridge", "exposures": [{"service_name": "web", "protocol": "tcp", "listen_port": 80, "target_port": 8080}]}"#;
    let request = proto::ApplyNetworkDesiredStateRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "".into(),
            requested_by: "test-user".into(),
            target_node_id: "node-net-1".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-net-1".into(),
        network_id: "net-1".into(),
        fragment: Some(proto::DesiredStateFragment {
            id: "net-1".into(),
            kind: "Network".into(),
            generation: "1".into(),
            spec_json: spec_json.as_bytes().to_vec(),
            policy_json: vec![],
            updated_at: "2024-01-01T00:00:00Z".into(),
            updated_by: "test-user".into(),
        }),
    };

    let result = service.apply_network_desired_state(request, None).await;
    assert!(result.is_ok(), "Expected success, got {:?}", result);

    // Verify persistence in network_exposures
    let row = sqlx::query(
        "SELECT network_id, service_name, listen_port FROM network_exposures WHERE network_id = ?",
    )
    .bind("net-1")
    .fetch_one(&pool)
    .await
    .unwrap();
    let network_id: String = sqlx::Row::get(&row, "network_id");
    let service_name: String = sqlx::Row::get(&row, "service_name");
    let listen_port: i32 = sqlx::Row::get(&row, "listen_port");
    assert_eq!(network_id, "net-1");
    assert_eq!(service_name, "web");
    assert_eq!(listen_port, 80);
}

/// E03: an architecture fragment that declares access-mode L2 identity must
/// bind placement to the `vlan-access` capability even if its stale
/// `network_class` still says `bridge`. Otherwise placement could pick a node
/// whose agent never advertised VLAN support and nwd would fail after commit.
#[tokio::test]
async fn test_apply_network_desired_state_binds_access_mode_to_vlan_access_class() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();

    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-net-e03', 'host-net-e03', 'host-net-e03')")
        .execute(&pool)
        .await
        .unwrap();

    let service = ReconcileServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        ObservedStateRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
    )
    .with_network_features(chv_config::NetworkFeatures {
        vlan: chv_config::FeatureGate { enabled: true },
        ..Default::default()
    });

    let spec_json = r#"{"network_class": "bridge", "vlan_id": 100, "uplink_iface": "eno1", "l2_segment_id": "rack-a/leaf1", "mtu": 9000, "dhcp_mode": "external", "untagged": false, "role": "tenant"}"#;
    let request = proto::ApplyNetworkDesiredStateRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "".into(),
            requested_by: "test-user".into(),
            target_node_id: "node-net-e03".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-net-e03".into(),
        network_id: "net-e03".into(),
        fragment: Some(proto::DesiredStateFragment {
            id: "net-e03".into(),
            kind: "Network".into(),
            generation: "1".into(),
            spec_json: spec_json.as_bytes().to_vec(),
            policy_json: vec![],
            updated_at: "2024-01-01T00:00:00Z".into(),
            updated_by: "test-user".into(),
        }),
    };

    service
        .apply_network_desired_state(request, None)
        .await
        .expect("access-mode fragment applies");

    let row = sqlx::query(
        "SELECT network_class, vlan_id, uplink_iface, l2_segment_id, mtu, dhcp_mode \
         FROM networks WHERE network_id = 'net-e03'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let class: Option<String> = sqlx::Row::get(&row, "network_class");
    let vlan_id: Option<i64> = sqlx::Row::get(&row, "vlan_id");
    let uplink: Option<String> = sqlx::Row::get(&row, "uplink_iface");
    let segment: Option<String> = sqlx::Row::get(&row, "l2_segment_id");
    let mtu: i64 = sqlx::Row::get(&row, "mtu");
    let dhcp: String = sqlx::Row::get(&row, "dhcp_mode");
    assert_eq!(class.as_deref(), Some("vlan-access"));
    assert_eq!(vlan_id, Some(100));
    assert_eq!(uplink.as_deref(), Some("eno1"));
    assert_eq!(segment.as_deref(), Some("rack-a/leaf1"));
    assert_eq!(mtu, 9000);
    assert_eq!(dhcp, "external");
}

/// E03 review M2 (round 2): an access-mode fragment that omits `dhcp_mode`
/// means `external`, and that resolved value must be what the store writes.
/// The historical NULL → 'chv' default would otherwise (a) trip the
/// segment/migratable trigger as an after-commit `Internal` (500) or (b)
/// silently record CHV DHCP on a tag-only access network.
#[tokio::test]
async fn test_apply_access_fragment_without_dhcp_mode_resolves_external() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) \
         VALUES ('node-e03-dhcp', 'host-e03-dhcp', 'host-e03-dhcp')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let service = ReconcileServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        ObservedStateRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
    )
    .with_network_features(chv_config::NetworkFeatures {
        vlan: chv_config::FeatureGate { enabled: true },
        ..Default::default()
    });

    // No segment: validation believed `external` but the store used to write
    // `chv`; with a segment the same mismatch tripped the trigger (a 500).
    let shapes = [
        (
            "net-e03-no-segment",
            r#"{"network_class": null, "vlan_id": 101, "uplink_iface": "eno1", "untagged": false}"#,
        ),
        (
            "net-e03-segment",
            r#"{"network_class": null, "vlan_id": 102, "uplink_iface": "eno1", "l2_segment_id": "rack-a/leaf1", "untagged": false}"#,
        ),
    ];
    for (network_id, spec_json) in shapes {
        service
            .apply_network_desired_state(
                proto::ApplyNetworkDesiredStateRequest {
                    meta: Some(proto::RequestMeta {
                        operation_id: String::new(),
                        requested_by: "test-user".into(),
                        target_node_id: "node-e03-dhcp".into(),
                        desired_state_version: "1".into(),
                        request_unix_ms: 1000,
                    }),
                    node_id: "node-e03-dhcp".into(),
                    network_id: network_id.into(),
                    fragment: Some(proto::DesiredStateFragment {
                        id: network_id.into(),
                        kind: "Network".into(),
                        generation: "1".into(),
                        spec_json: spec_json.as_bytes().to_vec(),
                        policy_json: vec![],
                        updated_at: "2024-01-01T00:00:00Z".into(),
                        updated_by: "test-user".into(),
                    }),
                },
                None,
            )
            .await
            .unwrap_or_else(|e| panic!("{network_id} must apply, got {e:?}"));

        let dhcp: String =
            sqlx::query_scalar("SELECT dhcp_mode FROM networks WHERE network_id = ?")
                .bind(network_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            dhcp, "external",
            "{network_id} must resolve an omitted dhcp_mode to external"
        );
    }
}

#[tokio::test]
async fn test_apply_rejects_non_numeric_generation() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();

    let node_repo = NodeRepository::new(pool.clone());
    let desired_state_repo = DesiredStateRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());

    let service = ReconcileServiceImplementation::new(
        node_repo,
        desired_state_repo,
        event_repo,
        ObservedStateRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
    );

    let request = proto::ApplyVmDesiredStateRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-bad-gen".into(),
            requested_by: "test-user".into(),
            target_node_id: "node-bad-gen".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-bad-gen".into(),
        vm_id: "vm-bad-gen".into(),
        fragment: Some(proto::DesiredStateFragment {
            id: "vm-bad-gen".into(),
            kind: "Vm".into(),
            generation: "not-a-number".into(),
            spec_json: b"{}".to_vec(),
            policy_json: vec![],
            updated_at: "2024-01-01T00:00:00Z".into(),
            updated_by: "test-user".into(),
        }),
    };

    let result = service.apply_vm_desired_state(request, None).await;
    match result {
        Err(ControlPlaneServiceError::InvalidArgument(msg)) => {
            assert!(
                msg.contains("generation must be numeric"),
                "Unexpected message: {}",
                msg
            );
        }
        other => panic!(
            "Expected InvalidArgument for non-numeric generation, got {:?}",
            other
        ),
    }
}

#[tokio::test]
async fn test_apply_node_desired_state_persistence() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    // seed node
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-reconcile', 'host', 'host')")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO operations (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, requested_at) VALUES ('op-node', 'idem-node', 'node', 'node-reconcile', 'Test', 'Pending', strftime('%Y-%m-%dT%H:%M:%SZ','now'))")
        .execute(&pool).await.unwrap();
    let node_repo = NodeRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let service = ReconcileServiceImplementation::new(
        node_repo,
        desired_repo,
        event_repo,
        ObservedStateRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
    );

    let req = proto::ApplyNodeDesiredStateRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-node".into(),
            requested_by: "test".into(),
            target_node_id: "node-reconcile".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-reconcile".into(),
        fragment: Some(proto::DesiredStateFragment {
            id: "node-reconcile".into(),
            kind: "Node".into(),
            generation: "1".into(),
            spec_json: br#"{"desired_state": "TenantReady"}"#.to_vec(),
            policy_json: vec![],
            updated_at: "".into(),
            updated_by: "".into(),
        }),
    };

    let resp = service.apply_node_desired_state(req, None).await.unwrap();
    assert_eq!(resp.result.unwrap().status, "ok");
}

#[tokio::test]
async fn test_apply_rejects_invalid_spec_json() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let service = ReconcileServiceImplementation::new(
        node_repo,
        desired_repo,
        event_repo,
        ObservedStateRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
    );

    let req = proto::ApplyVmDesiredStateRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-bad".into(),
            requested_by: "test".into(),
            target_node_id: "".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "".into(),
        vm_id: "vm-1".into(),
        fragment: Some(proto::DesiredStateFragment {
            id: "vm-1".into(),
            kind: "Vm".into(),
            generation: "1".into(),
            spec_json: br#"{"unknown_field": true}"#.to_vec(),
            policy_json: vec![],
            updated_at: "".into(),
            updated_by: "".into(),
        }),
    };

    let result = service.apply_vm_desired_state(req, None).await;
    match result {
        Err(ControlPlaneServiceError::InvalidArgument(_)) => { /* correct */ }
        other => panic!(
            "Expected InvalidArgument for unknown field, got {:?}",
            other
        ),
    }
}

#[tokio::test]
async fn test_create_vm_creates_operation() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();

    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-lifecycle-1', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let operation_repo = OperationRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let desired_state_repo = DesiredStateRepository::new(pool.clone());

    let service = LifecycleServiceImplementation::new(
        node_repo,
        operation_repo,
        event_repo,
        desired_state_repo,
    );

    let request = proto::CreateVmRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "".into(),
            requested_by: "test-user".into(),
            target_node_id: "node-lifecycle-1".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-lifecycle-1".into(),
        vm: Some(proto::VmMutationSpec {
            vm_id: "vm-lifecycle-1".into(),
            vm_spec_json: b"{}".to_vec(),
        }),
    };

    let result = service.create_vm(request, None).await;
    assert!(result.is_ok(), "Expected success, got {:?}", result);

    let row = sqlx::query(
        "SELECT operation_id, status FROM operations WHERE operation_type = 'CreateVm'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let status: String = sqlx::Row::get(&row, "status");
    assert_eq!(status, "Accepted");
}

#[tokio::test]
async fn test_lifecycle_create_volume_shim_stays_closed() {
    // DP1 (#513, adopted): the standalone volume create journals
    // BFF-direct — the CP lifecycle shim must answer unimplemented
    // (naming that decision) and journal NOTHING. Pins the shim so a
    // future refactor cannot silently open a second journaling
    // pipeline behind this surface.
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();

    let node_repo = NodeRepository::new(pool.clone());
    let operation_repo = OperationRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let desired_state_repo = DesiredStateRepository::new(pool.clone());
    let service = LifecycleServiceImplementation::new(
        node_repo,
        operation_repo,
        event_repo,
        desired_state_repo,
    );

    let server = crate::server::LifecycleServer::new(Arc::new(service));
    use proto::lifecycle_service_server::LifecycleService as _;
    let result = server
        .create_volume(tonic::Request::new(proto::CreateVolumeRequest {
            meta: Some(proto::RequestMeta {
                operation_id: "op-shim-1".into(),
                requested_by: "test-user".into(),
                target_node_id: "node-shim-1".into(),
                desired_state_version: "1".into(),
                request_unix_ms: 1000,
            }),
            node_id: "node-shim-1".into(),
            volume: Some(proto::VolumeMutationSpec {
                volume_id: "vol-shim-1".into(),
                vm_id: String::new(),
                volume_spec_json: br#"{"size_bytes":4096}"#.to_vec(),
            }),
            owner_id: String::new(),
            volume_kind: String::new(),
        }))
        .await;

    match result {
        Err(status) => {
            assert_eq!(status.code(), tonic::Code::Unimplemented);
            let msg = status.message();
            assert!(
                msg.contains("BFF"),
                "shim message should name the BFF-direct decision: {msg}"
            );
        }
        Ok(resp) => panic!(
            "Expected unimplemented from the create_volume shim, got {:?}",
            resp.into_inner()
        ),
    }

    // The shim must not journal anything.
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        count, 0,
        "the create_volume shim must not journal operations"
    );
}

fn lifecycle_service_for_migration_test(pool: &StorePool) -> LifecycleServiceImplementation {
    LifecycleServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
    )
}

async fn seed_migration_fixture(pool: &StorePool, vm_node_id: &str) {
    for node_id in ["node-656-a", "node-656-b"] {
        sqlx::query(
            "INSERT OR IGNORE INTO nodes (node_id, hostname, display_name) \
             VALUES (?, ?, ?)",
        )
        .bind(node_id)
        .bind(node_id)
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
    }
    sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-656', ?, 'vm-656')")
        .bind(vm_node_id)
        .execute(pool)
        .await
        .unwrap();
}

/// E09: the extra durable state the synchronous shared-storage admission
/// preflight needs on top of `seed_migration_fixture` — fresh node heartbeat
/// and inventory, matching NFS export facts, a migration endpoint inside the
/// declared segment, and a running VM with one migratable raw `nfs` disk.
async fn seed_e09_shared_admission_fixture(pool: &StorePool) {
    for (node_id, migration_address, management_address) in [
        ("node-656-a", "10.44.0.11", "192.0.2.11"),
        ("node-656-b", "10.44.0.12", "192.0.2.12"),
    ] {
        sqlx::query(
            "UPDATE nodes SET agent_advertise_addr = ?, agent_grpc_address = ? \
             WHERE node_id = ?",
        )
        .bind(management_address)
        .bind(management_address)
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO node_observed_state \
             (node_id, observed_generation, observed_state, health_status, last_seen_at) \
             VALUES (?, 1, 'TenantReady', 'healthy', strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, storage_classes, \
              last_reported_at) \
             VALUES (?, 'x86_64', 8, 8589934592, '[\"nfs\"]', \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
        seed_fresh_nfs_facts(pool, node_id).await;
        chv_controlplane_store::MigrationEndpointRepository::new(pool.clone())
            .upsert(&chv_controlplane_store::MigrationEndpointInput {
                node_id: NodeId::new(node_id).unwrap(),
                advertise_address: migration_address.parse().unwrap(),
                validated_unix_ms: chv_common::now_unix_ms(),
            })
            .await
            .unwrap();
    }
    sqlx::query(
        "UPDATE vms SET hv_memory_shared = 1, placement_generation = 1 \
         WHERE vm_id = 'vm-656'",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vm_desired_state \
         (vm_id, desired_generation, target_node_id, cpu_count, memory_bytes, \
          desired_power_state) VALUES ('vm-656', 1, 'node-656-a', 1, 1073741824, 'Running')",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, node_id) \
         VALUES ('vm-656', 1, 'Running', 'node-656-a')",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volumes \
         (volume_id, display_name, capacity_bytes, storage_class, image_type, migratable) \
         VALUES ('vol-656', 'vol-656', 1073741824, 'nfs', 'raw', 1)",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, attached_vm_id) VALUES ('vol-656', 1, 'vm-656')",
    )
    .execute(pool)
    .await
    .unwrap();
}

fn migrate_vm_request(
    node_id: &str,
    config: Option<proto::MigrationConfig>,
) -> proto::MigrateVmRequest {
    proto::MigrateVmRequest {
        meta: Some(proto::RequestMeta {
            operation_id: String::new(),
            requested_by: "test-user".into(),
            target_node_id: "node-656-a".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: node_id.into(),
        vm_id: "vm-656".into(),
        source_node_id: "node-656-a".into(),
        destination_node_id: "node-656-b".into(),
        config,
    }
}

/// Issue #656: the CP's `LifecycleService::migrate_vm` is directly
/// reachable (not only through the BFF/CLI gate). Absent or false
/// `pause_first` must fail closed before any operation is journaled.
#[tokio::test]
async fn test_lifecycle_migrate_vm_rejects_live_path_without_operation() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let service = lifecycle_service_for_migration_test(&pool);

    for (label, config) in [
        ("absent", None),
        (
            "false",
            Some(proto::MigrationConfig {
                pause_first: false,
                ..Default::default()
            }),
        ),
    ] {
        let err = service
            .migrate_vm(migrate_vm_request("node-656-a", config), None)
            .await
            .expect_err("live migration must fail closed");
        match err {
            ControlPlaneServiceError::InvalidArgument(msg) => {
                assert!(
                    msg.contains("#394") && msg.contains("pause_first=true"),
                    "{label} pause_first rejection must explain the gate and remedy: {msg}"
                );
            }
            other => panic!("expected InvalidArgument for {label} config, got {other:?}"),
        }
    }

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        count, 0,
        "a rejected live migration must not journal an operation"
    );
}

/// The stop-the-world path remains accepted through the same direct trait
/// boundary, and the persisted correlation id round-trips source, dest,
/// and the flag into the orchestrator's config parser.
#[tokio::test]
async fn test_lifecycle_migrate_vm_accepts_pause_first() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_migration_fixture(&pool, "node-656-a").await;
    let service = lifecycle_service_for_migration_test(&pool);

    service
        .migrate_vm(
            migrate_vm_request(
                "node-656-a",
                Some(proto::MigrationConfig {
                    pause_first: true,
                    ..Default::default()
                }),
            ),
            None,
        )
        .await
        .expect("pause-first migration must be accepted");

    let (status, idempotency_key, correlation_id): (String, String, Option<String>) =
        sqlx::query_as(
            "SELECT status, idempotency_key, correlation_id \
             FROM operations WHERE operation_type = 'MigrateVm'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "Accepted");
    assert!(
        idempotency_key.contains("source=node-656-a:dest=node-656-b:pause_first=true"),
        "the stop-the-world flag must ride the migration discriminator: {idempotency_key}"
    );
    let correlation_id = correlation_id.expect("migration correlation id must be persisted");
    assert_eq!(
        correlation_id,
        "source=node-656-a:dest=node-656-b:pause_first=true"
    );
    let (source, destination, config) =
        crate::migration::MigrationConfig::from_correlation_id(&correlation_id);
    assert_eq!(source, "node-656-a");
    assert_eq!(destination, "node-656-b");
    assert!(
        config.pause_first,
        "the persisted correlation id must round-trip pause_first=true"
    );
}

/// E09 (ADR-033 §3): `shared_storage_memory` is admitted without
/// pause-first and the mode rides the correlation_id into the state machine.
#[tokio::test]
async fn test_lifecycle_migrate_vm_accepts_shared_storage_mode() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_migration_fixture(&pool, "node-656-a").await;
    seed_e09_shared_admission_fixture(&pool).await;
    let service = lifecycle_service_for_migration_test(&pool)
        .with_migration_network_cidr(Some("10.44.0.0/24".parse().unwrap()));

    service
        .migrate_vm(
            migrate_vm_request(
                "node-656-a",
                Some(proto::MigrationConfig {
                    mode: proto::MigrationMode::SharedStorageMemory as i32,
                    ..Default::default()
                }),
            ),
            None,
        )
        .await
        .expect("shared-storage mode without pause-first must be accepted");

    let correlation_id: String = sqlx::query_scalar(
        "SELECT correlation_id FROM operations WHERE operation_type = 'MigrateVm'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        correlation_id,
        "source=node-656-a:dest=node-656-b:mode=shared_storage_memory"
    );
    let (_, _, config) = crate::migration::MigrationConfig::from_correlation_id(&correlation_id);
    assert_eq!(
        config.mode,
        crate::migration::MigrationMode::SharedStorageMemory
    );
    assert!(!config.pause_first);
}

/// E09 (contract §3.3/§5.2): a deterministic shared-storage admission refusal
/// is a typed 409 on the request, not a journaled operation the caller must
/// poll. The dispatch-time preflight stays as the fenced TOCTOU recheck.
#[tokio::test]
async fn test_lifecycle_migrate_vm_refuses_shared_preflight_synchronously() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_migration_fixture(&pool, "node-656-a").await;
    seed_e09_shared_admission_fixture(&pool).await;
    // No `[migration] network_cidr`: every shared migration is refused.
    let service = lifecycle_service_for_migration_test(&pool);

    let err = service
        .migrate_vm(
            migrate_vm_request(
                "node-656-a",
                Some(proto::MigrationConfig {
                    mode: proto::MigrationMode::SharedStorageMemory as i32,
                    ..Default::default()
                }),
            ),
            None,
        )
        .await
        .expect_err("an unisolated shared migration must be refused");
    match err {
        ControlPlaneServiceError::ClusterApi {
            status,
            code,
            message,
        } => {
            assert_eq!(
                status, 409,
                "preflight refusals are FAILED_PRECONDITION/409"
            );
            assert_eq!(code, "MIGRATION_NETWORK_UNISOLATED");
            assert!(message.contains("network_cidr"), "{message}");
        }
        other => panic!("expected the typed contract refusal, got {other:?}"),
    }

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        count, 0,
        "a refused shared-storage request must not journal an operation"
    );
}

/// E09 (ADR-033 §3): `pause_first=true` + shared mode is refused with
/// `MIGRATION_PAUSE_FIRST_UNSUPPORTED` before journaling.
#[tokio::test]
async fn test_lifecycle_migrate_vm_rejects_shared_mode_with_pause_first() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let service = lifecycle_service_for_migration_test(&pool);

    let err = service
        .migrate_vm(
            migrate_vm_request(
                "node-656-a",
                Some(proto::MigrationConfig {
                    pause_first: true,
                    mode: proto::MigrationMode::SharedStorageMemory as i32,
                    ..Default::default()
                }),
            ),
            None,
        )
        .await
        .expect_err("pause-first plus shared mode must fail closed");
    match err {
        ControlPlaneServiceError::ClusterApi { status, code, .. } => {
            assert_eq!(
                status, 409,
                "chv-live-migration-v1 5.1 maps this code to FAILED_PRECONDITION/409"
            );
            assert_eq!(
                code,
                chv_errors::ErrorCode::MIGRATION_PAUSE_FIRST_UNSUPPORTED
            );
        }
        other => panic!("expected the typed contract refusal, got {other:?}"),
    }

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        count, 0,
        "a refused shared-mode request must not journal an operation"
    );
}

/// `chv-live-migration-v1` §6.1: a replay of an accepted shared request must
/// return that operation even when the environment is no longer admissible.
/// Freshness (heartbeat, inventory, observed state) can expire while a caller
/// retries a lost response; running the preflight first turned a successful
/// accept into an unreplayable 409.
#[tokio::test]
async fn test_lifecycle_migrate_vm_replays_an_accepted_shared_request() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_migration_fixture(&pool, "node-656-a").await;
    seed_e09_shared_admission_fixture(&pool).await;
    sqlx::query(
        r#"INSERT INTO operations
               (operation_id, idempotency_key, resource_kind, resource_id,
                operation_type, status, correlation_id, requested_at)
           VALUES ('MigrateVm-accepted', 'request:replay-token', 'vm', 'vm-656',
                   'MigrateVm', 'Accepted',
                   'source=node-656-a:dest=node-656-b:mode=shared_storage_memory',
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
    )
    .execute(&pool)
    .await
    .expect("seed the accepted operation");

    // No `[migration] network_cidr`: a *new* shared request would be refused
    // synchronously (previous test). The replay must not run that gate.
    let service = lifecycle_service_for_migration_test(&pool);
    let mut request = migrate_vm_request(
        "node-656-a",
        Some(proto::MigrationConfig {
            mode: proto::MigrationMode::SharedStorageMemory as i32,
            ..Default::default()
        }),
    );
    request.meta.as_mut().unwrap().operation_id = "replay-token".into();

    let ack = service
        .migrate_vm(request, None)
        .await
        .expect("an accepted operation must be replayable");
    assert_eq!(
        ack.result.as_ref().map(|r| r.operation_id.as_str()),
        Some("MigrateVm-accepted"),
        "the replay returns the operation it already accepted"
    );
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1, "a replay must not journal a second operation");
}

/// A self-migration is rejected before journaling. The BFF enforces this,
/// but the direct RPC must not accept an operation the state machine can
/// never dispatch as source → destination.
#[tokio::test]
async fn test_lifecycle_migrate_vm_rejects_same_destination() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_migration_fixture(&pool, "node-656-a").await;
    let service = lifecycle_service_for_migration_test(&pool);

    let mut request = migrate_vm_request(
        "node-656-a",
        Some(proto::MigrationConfig {
            pause_first: true,
            ..Default::default()
        }),
    );
    request.destination_node_id = request.source_node_id.clone();
    let err = service
        .migrate_vm(request, None)
        .await
        .expect_err("source == destination must be rejected");
    match err {
        ControlPlaneServiceError::InvalidArgument(msg) => {
            assert!(msg.contains("destination_node_id"), "got: {msg}");
        }
        other => panic!("expected InvalidArgument for self-migration, got {other:?}"),
    }

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0, "a self-migration must not journal an operation");
}

/// A direct caller must not be able to migrate a VM that is placed on a
/// different node from `source_node_id`.
#[tokio::test]
async fn test_lifecycle_migrate_vm_rejects_vm_on_other_node() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_migration_fixture(&pool, "node-656-b").await;
    let service = lifecycle_service_for_migration_test(&pool);

    let err = service
        .migrate_vm(
            migrate_vm_request(
                "node-656-a",
                Some(proto::MigrationConfig {
                    pause_first: true,
                    ..Default::default()
                }),
            ),
            None,
        )
        .await
        .expect_err("VM placement must match source_node_id");
    match err {
        ControlPlaneServiceError::InvalidArgument(msg) => {
            assert!(
                msg.contains("vm-656") && msg.contains("node-656-b"),
                "the placement rejection must name the VM and actual node: {msg}"
            );
        }
        other => panic!("expected InvalidArgument for placement mismatch, got {other:?}"),
    }

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        count, 0,
        "a misplaced migration must not journal an operation"
    );
}

/// `:` is the discriminator delimiter, so a node reference containing one
/// would be truncated to a different node at dispatch. Reject it before
/// journaling.
#[tokio::test]
async fn test_lifecycle_migrate_vm_rejects_colon_in_node_reference() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_migration_fixture(&pool, "node-656-a").await;
    let service = lifecycle_service_for_migration_test(&pool);

    let mut request = migrate_vm_request(
        "node-656-a",
        Some(proto::MigrationConfig {
            pause_first: true,
            ..Default::default()
        }),
    );
    request.destination_node_id = "node-656-b:rack2".into();
    let err = service
        .migrate_vm(request, None)
        .await
        .expect_err("delimiter-bearing node reference must be rejected");
    match err {
        ControlPlaneServiceError::InvalidArgument(msg) => {
            assert!(msg.contains("delimiter"), "got: {msg}");
        }
        other => panic!("expected InvalidArgument for delimiter-bearing id, got {other:?}"),
    }

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        count, 0,
        "a malformed migration must not journal an operation"
    );
}

/// A caller-supplied operation id replays the existing row. The replay must
/// not redirect the migration to a different source/dest pair, and must not
/// resurrect a terminal/running operation.
#[tokio::test]
async fn test_lifecycle_migrate_vm_replay_rejects_changed_configuration() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_migration_fixture(&pool, "node-656-a").await;
    let service = lifecycle_service_for_migration_test(&pool);

    let mut first = migrate_vm_request(
        "node-656-a",
        Some(proto::MigrationConfig {
            pause_first: true,
            ..Default::default()
        }),
    );
    first.meta.as_mut().unwrap().operation_id = "op-migrate-replay".into();
    service
        .migrate_vm(first, None)
        .await
        .expect("first request is accepted");

    let mut replay = migrate_vm_request(
        "node-656-a",
        Some(proto::MigrationConfig {
            pause_first: true,
            ..Default::default()
        }),
    );
    replay.meta.as_mut().unwrap().operation_id = "op-migrate-replay".into();
    replay.destination_node_id = "node-656-b-different".into();
    let err = service
        .migrate_vm(replay, None)
        .await
        .expect_err("a replay with a different destination must conflict");
    assert!(
        matches!(err, ControlPlaneServiceError::Conflict(_)),
        "expected Conflict for a changed replay, got {err:?}"
    );

    let correlation_id: Option<String> = sqlx::query_scalar(
        "SELECT correlation_id FROM operations WHERE operation_type = 'MigrateVm'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        correlation_id.as_deref(),
        Some("source=node-656-a:dest=node-656-b:pause_first=true"),
        "the rejected replay must not rewrite the original migration config"
    );
}

/// A VM with no recorded placement cannot be migrated from any source.
#[tokio::test]
async fn test_lifecycle_migrate_vm_rejects_unplaced_vm() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    for node_id in ["node-656-a", "node-656-b"] {
        sqlx::query(
            "INSERT OR IGNORE INTO nodes (node_id, hostname, display_name) \
             VALUES (?, ?, ?)",
        )
        .bind(node_id)
        .bind(node_id)
        .bind(node_id)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-656', NULL, 'vm-656')")
        .execute(&pool)
        .await
        .unwrap();
    let service = lifecycle_service_for_migration_test(&pool);

    let err = service
        .migrate_vm(
            migrate_vm_request(
                "node-656-a",
                Some(proto::MigrationConfig {
                    pause_first: true,
                    ..Default::default()
                }),
            ),
            None,
        )
        .await
        .expect_err("an unplaced VM cannot be migrated");
    assert!(
        matches!(err, ControlPlaneServiceError::NotFound(_)),
        "expected NotFound for an unplaced VM, got {err:?}"
    );

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        count, 0,
        "an unplaced migration must not journal an operation"
    );
}

/// A replay of the same configuration must not resurrect a terminal or
/// running operation.
#[tokio::test]
async fn test_lifecycle_migrate_vm_replay_rejects_terminal_operation() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_migration_fixture(&pool, "node-656-a").await;
    let service = lifecycle_service_for_migration_test(&pool);

    let mut request = migrate_vm_request(
        "node-656-a",
        Some(proto::MigrationConfig {
            pause_first: true,
            ..Default::default()
        }),
    );
    request.meta.as_mut().unwrap().operation_id = "op-migrate-terminal".into();
    service
        .migrate_vm(request.clone(), None)
        .await
        .expect("first request is accepted");

    sqlx::query("UPDATE operations SET status = 'Succeeded' WHERE operation_type = 'MigrateVm'")
        .execute(&pool)
        .await
        .unwrap();

    let err = service
        .migrate_vm(request, None)
        .await
        .expect_err("a terminal operation must not be re-accepted");
    match err {
        ControlPlaneServiceError::Conflict(msg) => {
            assert!(msg.contains("terminal/running"), "got: {msg}");
        }
        other => panic!("expected Conflict for a terminal replay, got {other:?}"),
    }

    let status: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_type = 'MigrateVm'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "Succeeded", "the replay must not change the status");
}

/// A caller-supplied operation id is matched by an operation-type-agnostic
/// idempotency key. A `MigrateVm` replay must not accept an operation
/// journaled by a different RPC (and report OK without a migration).
#[tokio::test]
async fn test_lifecycle_migrate_vm_replay_rejects_foreign_operation() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_migration_fixture(&pool, "node-656-a").await;
    sqlx::query(
        "INSERT INTO operations \
            (operation_id, idempotency_key, resource_kind, resource_id, \
             operation_type, status) \
         VALUES ('StartVm-foreign', 'request:op-foreign', 'vm', 'vm-656', \
                 'StartVm', 'Pending')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let service = lifecycle_service_for_migration_test(&pool);

    let mut request = migrate_vm_request(
        "node-656-a",
        Some(proto::MigrationConfig {
            pause_first: true,
            ..Default::default()
        }),
    );
    request.meta.as_mut().unwrap().operation_id = "op-foreign".into();
    let err = service
        .migrate_vm(request, None)
        .await
        .expect_err("a foreign operation id must not be re-accepted as a migration");
    match err {
        ControlPlaneServiceError::Conflict(msg) => {
            assert!(msg.contains("not this MigrateVm"), "got: {msg}");
        }
        other => panic!("expected Conflict for a foreign operation, got {other:?}"),
    }

    let migrations: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE operation_type = 'MigrateVm'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        migrations, 0,
        "no migration may be journaled for the foreign replay"
    );
    let status: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = 'StartVm-foreign'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "Pending", "the foreign operation must be untouched");
}

/// The operation's start event and idempotency key are scoped to
/// `node_id`, so a direct caller must not name a node other than the
/// migration source.
#[tokio::test]
async fn test_lifecycle_migrate_vm_rejects_node_source_mismatch() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let service = lifecycle_service_for_migration_test(&pool);

    let err = service
        .migrate_vm(
            migrate_vm_request(
                "node-656-b",
                Some(proto::MigrationConfig {
                    pause_first: true,
                    ..Default::default()
                }),
            ),
            None,
        )
        .await
        .expect_err("node_id must match source_node_id");
    match err {
        ControlPlaneServiceError::InvalidArgument(msg) => {
            assert!(
                msg.contains("source_node_id"),
                "the mismatch rejection must name the invariant: {msg}"
            );
        }
        other => panic!("expected InvalidArgument for node mismatch, got {other:?}"),
    }

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        count, 0,
        "a mismatched migration must not journal an operation"
    );
}

#[tokio::test]
async fn test_duplicate_idempotency_returns_same_operation() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();

    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-lifecycle-2', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let operation_repo = OperationRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let desired_state_repo = DesiredStateRepository::new(pool.clone());

    let service = LifecycleServiceImplementation::new(
        node_repo,
        operation_repo,
        event_repo,
        desired_state_repo,
    );

    let request = proto::CreateVmRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "".into(),
            requested_by: "test-user".into(),
            target_node_id: "node-lifecycle-2".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-lifecycle-2".into(),
        vm: Some(proto::VmMutationSpec {
            vm_id: "vm-lifecycle-2".into(),
            vm_spec_json: b"{}".to_vec(),
        }),
    };

    let result1 = service.create_vm(request.clone(), None).await.unwrap();
    let result2 = service.create_vm(request, None).await.unwrap();

    assert_eq!(
        result1.result.unwrap().operation_id,
        result2.result.unwrap().operation_id
    );

    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE operation_type = 'CreateVm'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn test_drain_node_updates_desired_state() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();

    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-lifecycle-3', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let operation_repo = OperationRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let desired_state_repo = DesiredStateRepository::new(pool.clone());

    let service = LifecycleServiceImplementation::new(
        node_repo,
        operation_repo,
        event_repo,
        desired_state_repo,
    );

    let request = proto::DrainNodeRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "".into(),
            requested_by: "test-user".into(),
            target_node_id: "node-lifecycle-3".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-lifecycle-3".into(),
        allow_workload_stop: false,
    };

    let result = service.drain_node(request, None).await;
    assert!(result.is_ok(), "Expected success, got {:?}", result);

    let row = sqlx::query("SELECT desired_state FROM node_desired_state WHERE node_id = ?")
        .bind("node-lifecycle-3")
        .fetch_one(&pool)
        .await
        .unwrap();
    let desired_state: String = sqlx::Row::get(&row, "desired_state");
    assert_eq!(desired_state, "Draining");
}

#[tokio::test]
async fn test_enter_maintenance_updates_desired_state() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-maint', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let service = LifecycleServiceImplementation::new(node_repo, op_repo, event_repo, desired_repo);

    let req = proto::EnterMaintenanceRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-maint".into(),
            requested_by: "test".into(),
            target_node_id: "node-maint".into(),
            desired_state_version: "2".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-maint".into(),
        reason: "upgrade".into(),
        force: false,
    };

    let resp = service.enter_maintenance(req, None).await.unwrap();
    assert_eq!(resp.result.unwrap().status, "OK");

    let row = sqlx::query("SELECT desired_state FROM node_desired_state WHERE node_id = ?")
        .bind("node-maint")
        .fetch_one(&pool)
        .await
        .unwrap();
    let state: String = sqlx::Row::get(&row, "desired_state");
    assert_eq!(state, "Maintenance");
}

#[tokio::test]
async fn test_create_vm_writes_desired_state() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-vm', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let service = LifecycleServiceImplementation::new(node_repo, op_repo, event_repo, desired_repo);

    let req = proto::CreateVmRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-vm".into(),
            requested_by: "test".into(),
            target_node_id: "node-vm".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-vm".into(),
        vm: Some(proto::VmMutationSpec {
            vm_id: "vm-1".into(),
            vm_spec_json: br#"{"cpu_count": 2}"#.to_vec(),
        }),
    };

    let resp = service.create_vm(req, None).await.unwrap();
    assert_eq!(resp.result.unwrap().status, "OK");

    let row = sqlx::query("SELECT desired_power_state FROM vm_desired_state WHERE vm_id = ?")
        .bind("vm-1")
        .fetch_one(&pool)
        .await
        .unwrap();
    let power: String = sqlx::Row::get(&row, "desired_power_state");
    assert_eq!(power, "Created");
}

#[tokio::test]
async fn test_lifecycle_invalid_node_id() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let service = LifecycleServiceImplementation::new(node_repo, op_repo, event_repo, desired_repo);

    let req = proto::DrainNodeRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-drain".into(),
            requested_by: "test".into(),
            target_node_id: "missing-node".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "missing-node".into(),
        allow_workload_stop: false,
    };

    let result = service.drain_node(req, None).await;
    match result {
        Err(ControlPlaneServiceError::ClusterApi {
            status: 404, code, ..
        }) if code == "NODE_NOT_FOUND" => { /* correct */ }
        other => panic!(
            "Expected typed NODE_NOT_FOUND for invalid node, got {:?}",
            other
        ),
    }
}

#[test]
fn test_error_to_status_mapping() {
    use tonic::Status;
    let err = ControlPlaneServiceError::NotFound("node-x".into());
    let status: Status = err.into();
    assert_eq!(status.code(), tonic::Code::NotFound);

    let err = ControlPlaneServiceError::InvalidArgument("bad arg".into());
    let status: Status = err.into();
    assert_eq!(status.code(), tonic::Code::InvalidArgument);

    let err = ControlPlaneServiceError::Unauthorized("no".into());
    let status: Status = err.into();
    assert_eq!(status.code(), tonic::Code::Unauthenticated);

    let err = ControlPlaneServiceError::Conflict("dup".into());
    let status: Status = err.into();
    assert_eq!(status.code(), tonic::Code::AlreadyExists);

    let err = ControlPlaneServiceError::StaleGeneration {
        expected: "5".into(),
        received: "3".into(),
    };
    let status: Status = err.into();
    assert_eq!(status.code(), tonic::Code::FailedPrecondition);
}

#[tokio::test]
async fn test_rotate_certificate_returns_not_found_status() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let token_repo = BootstrapTokenRepository::new(pool.clone());
    let cert_issuer = Arc::new(MockCertIssuer);
    let vtep_repo = VtepRepository::new(pool);
    let service =
        EnrollmentServiceImplementation::new(node_repo, token_repo, Some(cert_issuer), vtep_repo);
    let server = crate::server::EnrollmentServer::new(Arc::new(service));

    let request = tonic::Request::new(proto::RotateNodeCertificateRequest {
        node_id: "non-existent-node".into(),
        meta: Some(proto::RequestMeta {
            operation_id: "op-1".into(),
            requested_by: "test".into(),
            target_node_id: "non-existent-node".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
    });
    // Bypass mTLS peer-id check for this storage-error focused test.
    let mut request = request;
    request
        .extensions_mut()
        .insert(crate::peer_identity::InsecurePeer);

    let result = proto::enrollment_service_server::EnrollmentService::rotate_node_certificate(
        &server, request,
    )
    .await;
    match result {
        Err(status) => assert_eq!(status.code(), tonic::Code::NotFound),
        Ok(_) => panic!("Expected NotFound status"),
    }
}

// ============================================================
// Reconcile contract validation tests
// ============================================================

#[tokio::test]
async fn test_apply_vm_rejects_wrong_target_node() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-a', 'host', 'host'), ('node-b', 'host', 'host')")
        .execute(&pool).await.unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let observed_repo = ObservedStateRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    let service = ReconcileServiceImplementation::new(
        node_repo,
        desired_repo,
        event_repo,
        observed_repo,
        op_repo,
    );

    let req = proto::ApplyVmDesiredStateRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "".into(),
            requested_by: "test".into(),
            target_node_id: "node-b".into(), // wrong node
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-a".into(),
        vm_id: "vm-1".into(),
        fragment: Some(proto::DesiredStateFragment {
            id: "vm-1".into(),
            kind: "Vm".into(),
            generation: "1".into(),
            spec_json: br#"{"cpu_count": 2}"#.to_vec(),
            policy_json: vec![],
            updated_at: "".into(),
            updated_by: "".into(),
        }),
    };

    match service.apply_vm_desired_state(req, None).await {
        Err(ControlPlaneServiceError::InvalidArgument(msg)) => {
            assert!(msg.contains("target_node_id mismatch"), "msg: {}", msg);
        }
        other => panic!(
            "Expected InvalidArgument for wrong target_node_id, got {:?}",
            other
        ),
    }
}

#[tokio::test]
async fn test_apply_vm_rejects_wrong_fragment_id() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-a', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let observed_repo = ObservedStateRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    let service = ReconcileServiceImplementation::new(
        node_repo,
        desired_repo,
        event_repo,
        observed_repo,
        op_repo,
    );

    let req = proto::ApplyVmDesiredStateRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "".into(),
            requested_by: "test".into(),
            target_node_id: "node-a".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-a".into(),
        vm_id: "vm-1".into(),
        fragment: Some(proto::DesiredStateFragment {
            id: "vm-WRONG".into(), // wrong id
            kind: "Vm".into(),
            generation: "1".into(),
            spec_json: br#"{"cpu_count": 2}"#.to_vec(),
            policy_json: vec![],
            updated_at: "".into(),
            updated_by: "".into(),
        }),
    };

    match service.apply_vm_desired_state(req, None).await {
        Err(ControlPlaneServiceError::InvalidArgument(msg)) => {
            assert!(msg.contains("fragment.id mismatch"), "msg: {}", msg);
        }
        other => panic!(
            "Expected InvalidArgument for wrong fragment id, got {:?}",
            other
        ),
    }
}

#[tokio::test]
async fn test_apply_vm_rejects_wrong_fragment_kind() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-a', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let observed_repo = ObservedStateRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    let service = ReconcileServiceImplementation::new(
        node_repo,
        desired_repo,
        event_repo,
        observed_repo,
        op_repo,
    );

    let req = proto::ApplyVmDesiredStateRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "".into(),
            requested_by: "test".into(),
            target_node_id: "node-a".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-a".into(),
        vm_id: "vm-1".into(),
        fragment: Some(proto::DesiredStateFragment {
            id: "vm-1".into(),
            kind: "Volume".into(), // wrong kind
            generation: "1".into(),
            spec_json: br#"{"cpu_count": 2}"#.to_vec(),
            policy_json: vec![],
            updated_at: "".into(),
            updated_by: "".into(),
        }),
    };

    match service.apply_vm_desired_state(req, None).await {
        Err(ControlPlaneServiceError::InvalidArgument(msg)) => {
            assert!(msg.contains("fragment.kind mismatch"), "msg: {}", msg);
        }
        other => panic!(
            "Expected InvalidArgument for wrong fragment kind, got {:?}",
            other
        ),
    }
}

// ============================================================
// Acknowledge desired state tests
// ============================================================

#[tokio::test]
async fn test_acknowledge_desired_state_version_persists_observed_generation() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-ack', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-ack', 'vm-ack')")
        .execute(&pool)
        .await
        .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let observed_repo = ObservedStateRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    let service = ReconcileServiceImplementation::new(
        node_repo,
        desired_repo,
        event_repo,
        observed_repo,
        op_repo,
    );

    let req = proto::AcknowledgeDesiredStateVersionRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "".into(),
            requested_by: "test".into(),
            target_node_id: "node-ack".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-ack".into(),
        fragment_kind: "Vm".into(),
        fragment_id: "vm-ack".into(),
        observed_generation: "5".into(),
        apply_status: "ok".into(),
    };

    let resp = service
        .acknowledge_desired_state_version(req, None)
        .await
        .unwrap();
    assert_eq!(resp.result.unwrap().node_observed_generation, "5");

    let row = sqlx::query("SELECT observed_generation FROM vm_observed_state WHERE vm_id = ?")
        .bind("vm-ack")
        .fetch_one(&pool)
        .await
        .unwrap();
    let gen: i64 = sqlx::Row::get(&row, "observed_generation");
    assert_eq!(gen, 5);
}

#[tokio::test]
async fn test_acknowledge_advances_operation_to_succeeded() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-ack2', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-ack2', 'vm-ack2')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO operations (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, requested_at) VALUES ('op-ack2', 'idem-ack2', 'vm', 'vm-ack2', 'Test', 'Pending', strftime('%Y-%m-%dT%H:%M:%SZ','now'))")
        .execute(&pool).await.unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let observed_repo = ObservedStateRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    let service = ReconcileServiceImplementation::new(
        node_repo,
        desired_repo,
        event_repo,
        observed_repo,
        op_repo,
    );

    let req = proto::AcknowledgeDesiredStateVersionRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-ack2".into(),
            requested_by: "test".into(),
            target_node_id: "node-ack2".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-ack2".into(),
        fragment_kind: "Vm".into(),
        fragment_id: "vm-ack2".into(),
        observed_generation: "3".into(),
        apply_status: "".into(), // empty defaults to ok/Succeeded
    };

    service
        .acknowledge_desired_state_version(req, None)
        .await
        .unwrap();

    let row =
        sqlx::query("SELECT status, observed_generation FROM operations WHERE operation_id = ?")
            .bind("op-ack2")
            .fetch_one(&pool)
            .await
            .unwrap();
    let status: String = sqlx::Row::get(&row, "status");
    let gen: i64 = sqlx::Row::get(&row, "observed_generation");
    assert_eq!(status, "Succeeded");
    assert_eq!(gen, 3);
}

#[tokio::test]
async fn test_acknowledge_preserves_existing_vm_runtime_status() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-ack-runtime', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vms (vm_id, display_name) VALUES ('vm-ack-runtime', 'vm-ack-runtime')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vm_observed_state (vm_id, observed_generation, runtime_status, observed_at, updated_at) VALUES ('vm-ack-runtime', 1, 'Running', strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .execute(&pool)
    .await
    .unwrap();

    let service = ReconcileServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        ObservedStateRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
    );

    let req = proto::AcknowledgeDesiredStateVersionRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "".into(),
            requested_by: "test".into(),
            target_node_id: "node-ack-runtime".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-ack-runtime".into(),
        fragment_kind: "Vm".into(),
        fragment_id: "vm-ack-runtime".into(),
        observed_generation: "7".into(),
        apply_status: "conflict".into(),
    };

    service
        .acknowledge_desired_state_version(req, None)
        .await
        .unwrap();

    let row = sqlx::query(
        "SELECT observed_generation, runtime_status FROM vm_observed_state WHERE vm_id = ?",
    )
    .bind("vm-ack-runtime")
    .fetch_one(&pool)
    .await
    .unwrap();
    let generation: i64 = sqlx::Row::get(&row, "observed_generation");
    let runtime_status: String = sqlx::Row::get(&row, "runtime_status");
    assert_eq!(generation, 7);
    assert_eq!(runtime_status, "Running");
}

#[tokio::test]
async fn test_acknowledge_rejects_unknown_fragment_kind() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-ack3', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let observed_repo = ObservedStateRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    let service = ReconcileServiceImplementation::new(
        node_repo,
        desired_repo,
        event_repo,
        observed_repo,
        op_repo,
    );

    let req = proto::AcknowledgeDesiredStateVersionRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "".into(),
            requested_by: "test".into(),
            target_node_id: "node-ack3".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-ack3".into(),
        fragment_kind: "UnknownKind".into(),
        fragment_id: "x".into(),
        observed_generation: "1".into(),
        apply_status: "".into(),
    };

    match service.acknowledge_desired_state_version(req, None).await {
        Err(ControlPlaneServiceError::InvalidArgument(msg)) => {
            assert!(msg.contains("invalid fragment_kind"), "msg: {}", msg);
        }
        other => panic!(
            "Expected InvalidArgument for unknown fragment kind, got {:?}",
            other
        ),
    }
}

#[tokio::test]
async fn test_acknowledge_rejects_unknown_apply_status() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-ack4', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-ack4', 'vm-ack4')")
        .execute(&pool)
        .await
        .unwrap();

    let service = ReconcileServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        ObservedStateRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
    );

    let req = proto::AcknowledgeDesiredStateVersionRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "".into(),
            requested_by: "test".into(),
            target_node_id: "node-ack4".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-ack4".into(),
        fragment_kind: "Vm".into(),
        fragment_id: "vm-ack4".into(),
        observed_generation: "2".into(),
        apply_status: "mystery-status".into(),
    };

    match service.acknowledge_desired_state_version(req, None).await {
        Err(ControlPlaneServiceError::InvalidArgument(msg)) => {
            assert!(msg.contains("invalid apply_status"), "msg: {}", msg);
        }
        other => panic!(
            "Expected InvalidArgument for unknown apply_status, got {:?}",
            other
        ),
    }
}

// ============================================================
// Lifecycle durable intent tests
// ============================================================

#[tokio::test]
async fn test_start_vm_persists_desired_power_state_running() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-start', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-start', 'node-start', 'vm-start')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let service = LifecycleServiceImplementation::new(node_repo, op_repo, event_repo, desired_repo);

    let req = proto::StartVmRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-start".into(),
            requested_by: "test".into(),
            target_node_id: "node-start".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-start".into(),
        vm_id: "vm-start".into(),
    };

    service.start_vm(req, None).await.unwrap();

    let row = sqlx::query(
        "SELECT desired_power_state, desired_status FROM vm_desired_state WHERE vm_id = ?",
    )
    .bind("vm-start")
    .fetch_one(&pool)
    .await
    .unwrap();
    let power: Option<String> = sqlx::Row::get(&row, "desired_power_state");
    let status: Option<String> = sqlx::Row::get(&row, "desired_status");
    assert_eq!(power, Some("Running".to_string()));
    assert!(status.is_none());
}

#[tokio::test]
async fn test_start_vm_preserves_existing_vm_shape() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-vm-preserve', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, tenant_id, placement_policy) VALUES ('vm-preserve', 'node-vm-preserve', 'vm-preserve', 'tenant-a', 'balanced')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vm_desired_state (vm_id, desired_generation, desired_status, requested_at, updated_at, target_node_id, cpu_count, memory_bytes, image_ref, boot_mode, desired_power_state) VALUES ('vm-preserve', 1, 'seeded', strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'), 'node-vm-preserve', 4, 8192, 'image-a', 'uefi', 'Stopped')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let service = LifecycleServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
    );

    let req = proto::StartVmRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "".into(),
            requested_by: "test".into(),
            target_node_id: "node-vm-preserve".into(),
            desired_state_version: "2".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-vm-preserve".into(),
        vm_id: "vm-preserve".into(),
    };

    service.start_vm(req, None).await.unwrap();

    let row = sqlx::query(
        "SELECT cpu_count, memory_bytes, image_ref, boot_mode, desired_power_state FROM vm_desired_state WHERE vm_id = ?",
    )
    .bind("vm-preserve")
    .fetch_one(&pool)
    .await
    .unwrap();
    let cpu_count: Option<i32> = sqlx::Row::get(&row, "cpu_count");
    let memory_bytes: Option<i64> = sqlx::Row::get(&row, "memory_bytes");
    let image_ref: Option<String> = sqlx::Row::get(&row, "image_ref");
    let boot_mode: Option<String> = sqlx::Row::get(&row, "boot_mode");
    let power: Option<String> = sqlx::Row::get(&row, "desired_power_state");
    assert_eq!(cpu_count, Some(4));
    assert_eq!(memory_bytes, Some(8192));
    assert_eq!(image_ref, Some("image-a".to_string()));
    assert_eq!(boot_mode, Some("uefi".to_string()));
    assert_eq!(power, Some("Running".to_string()));
}

#[tokio::test]
async fn test_stop_vm_persists_desired_power_state_stopped() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-stop', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-stop', 'node-stop', 'vm-stop')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let service = LifecycleServiceImplementation::new(node_repo, op_repo, event_repo, desired_repo);

    let req = proto::StopVmRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-stop".into(),
            requested_by: "test".into(),
            target_node_id: "node-stop".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-stop".into(),
        vm_id: "vm-stop".into(),
        force: false,
    };

    service.stop_vm(req, None).await.unwrap();

    let row = sqlx::query("SELECT desired_power_state FROM vm_desired_state WHERE vm_id = ?")
        .bind("vm-stop")
        .fetch_one(&pool)
        .await
        .unwrap();
    let power: Option<String> = sqlx::Row::get(&row, "desired_power_state");
    assert_eq!(power, Some("Stopped".to_string()));
}

#[tokio::test]
async fn test_reboot_vm_persists_desired_power_state_running() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-reboot', 'host', 'host')")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-reboot', 'node-reboot', 'vm-reboot')")
        .execute(&pool)
        .await
        .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let service = LifecycleServiceImplementation::new(node_repo, op_repo, event_repo, desired_repo);

    let req = proto::RebootVmRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-reboot".into(),
            requested_by: "test".into(),
            target_node_id: "node-reboot".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-reboot".into(),
        vm_id: "vm-reboot".into(),
        force: false,
    };

    service.reboot_vm(req, None).await.unwrap();

    let row = sqlx::query("SELECT desired_power_state FROM vm_desired_state WHERE vm_id = ?")
        .bind("vm-reboot")
        .fetch_one(&pool)
        .await
        .unwrap();
    let power: Option<String> = sqlx::Row::get(&row, "desired_power_state");
    // A reboot's desired end-state is Running: the operation carries the
    // transient reboot, and the desired state must not strand itself on a
    // transient label nothing ever clears (the BFF renders desired power
    // state with priority over the observed state).
    assert_eq!(power, Some("Running".to_string()));
}

#[tokio::test]
async fn test_delete_vm_persists_desired_power_state_deleted() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-del', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-del', 'node-del', 'vm-del')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let service = LifecycleServiceImplementation::new(node_repo, op_repo, event_repo, desired_repo);

    let req = proto::DeleteVmRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-del".into(),
            requested_by: "test".into(),
            target_node_id: "node-del".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-del".into(),
        vm_id: "vm-del".into(),
        force: false,
    };

    service.delete_vm(req, None).await.unwrap();

    let row = sqlx::query("SELECT desired_power_state FROM vm_desired_state WHERE vm_id = ?")
        .bind("vm-del")
        .fetch_one(&pool)
        .await
        .unwrap();
    let power: Option<String> = sqlx::Row::get(&row, "desired_power_state");
    assert_eq!(power, Some("Deleted".to_string()));
}

#[tokio::test]
async fn test_attach_volume_persists_attached_vm_id() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-attach', 'host', 'host')")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-attach', 'vm-attach')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes) VALUES ('vol-attach', 'node-attach', 'vol-attach', 1024)",
    )
    .execute(&pool)
    .await
    .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let service = LifecycleServiceImplementation::new(node_repo, op_repo, event_repo, desired_repo);

    let req = proto::AttachVolumeRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-attach".into(),
            requested_by: "test".into(),
            target_node_id: "node-attach".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-attach".into(),
        volume: Some(proto::VolumeMutationSpec {
            volume_id: "vol-attach".into(),
            vm_id: "vm-attach".into(),
            volume_spec_json: vec![],
        }),
    };

    service.attach_volume(req, None).await.unwrap();

    let row = sqlx::query("SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = ?")
        .bind("vol-attach")
        .fetch_one(&pool)
        .await
        .unwrap();
    let vm_id: Option<String> = sqlx::Row::get(&row, "attached_vm_id");
    assert_eq!(vm_id, Some("vm-attach".to_string()));
}

/// #792 review: a volume must not be attached to a VM whose delete reached
/// terminal Succeeded. The physical `vms` row survives as a tombstone, so
/// without a `live_vms` check the FK would accept the write and the volume
/// would be attached to an invisible VM.
#[tokio::test]
async fn test_attach_volume_rejects_succeeded_delete_tombstone() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-tomb', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-tomb', 'vm-tomb')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes) VALUES ('vol-tomb', 'node-tomb', 'vol-tomb', 1024)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO operations
           (operation_id, idempotency_key, resource_kind, resource_id,
            operation_type, status, requested_by, desired_generation,
            requested_at, created_at, updated_at)
           VALUES ('op-del-tomb', 'op-del-tomb', 'vm', 'vm-tomb', 'DeleteVm',
                   'Succeeded', 'test', 1,
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
    )
    .execute(&pool)
    .await
    .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let service = LifecycleServiceImplementation::new(node_repo, op_repo, event_repo, desired_repo);

    let req = proto::AttachVolumeRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-attach-tomb".into(),
            requested_by: "test".into(),
            target_node_id: "node-tomb".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-tomb".into(),
        volume: Some(proto::VolumeMutationSpec {
            volume_id: "vol-tomb".into(),
            vm_id: "vm-tomb".into(),
            volume_spec_json: vec![],
        }),
    };

    let err = service
        .attach_volume(req, None)
        .await
        .expect_err("attach to a succeeded-delete tombstone must be rejected");
    assert!(
        matches!(err, ControlPlaneServiceError::NotFound(_)),
        "expected NotFound-class rejection, got: {err:?}"
    );

    // Nothing was journaled and the volume was left detached.
    let attach_ops: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE operation_type = 'AttachVolume'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(attach_ops, 0, "a rejected attach journals no operation");
    let attached: Option<Option<String>> =
        sqlx::query_scalar("SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = ?")
            .bind("vol-tomb")
            .fetch_optional(&pool)
            .await
            .unwrap();
    assert!(
        attached.flatten().is_none(),
        "a rejected attach leaves the volume detached"
    );
}

#[tokio::test]
async fn test_detach_volume_clears_attached_vm_id() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-detach', 'host', 'host')")
        .execute(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO vms (vm_id, display_name, node_id) VALUES ('vm-detach', 'vm-detach', 'node-detach')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes) VALUES ('vol-detach', 'node-detach', 'vol-detach', 1024)",
    )
    .execute(&pool)
    .await
    .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let service = LifecycleServiceImplementation::new(node_repo, op_repo, event_repo, desired_repo);

    let req = proto::DetachVolumeRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-detach".into(),
            requested_by: "test".into(),
            target_node_id: "node-detach".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-detach".into(),
        vm_id: "vm-detach".into(),
        volume_id: "vol-detach".into(),
        force: false,
    };

    service.detach_volume(req, None).await.unwrap();

    let row = sqlx::query("SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = ?")
        .bind("vol-detach")
        .fetch_one(&pool)
        .await
        .unwrap();
    let vm_id: Option<String> = sqlx::Row::get(&row, "attached_vm_id");
    assert!(vm_id.is_none());
}

#[tokio::test]
async fn test_resize_volume_persists_resize_to_bytes() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_node_with_authority_mode(&pool, "node-resize", Some("legacy")).await;
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes) VALUES ('vol-resize', 'node-resize', 'vol-resize', 1024)",
    )
    .execute(&pool)
    .await
    .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let service = LifecycleServiceImplementation::new(node_repo, op_repo, event_repo, desired_repo);

    let req = proto::ResizeVolumeRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-resize".into(),
            requested_by: "test".into(),
            target_node_id: "node-resize".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-resize".into(),
        volume_id: "vol-resize".into(),
        new_size_bytes: 21474836480,
        expected_generation: 0,
        backend_class: String::new(),
        volume_spec_json: Vec::new(),
        owner_id: String::new(),
        volume_kind: String::new(),
        current_size_bytes: 0,
    };

    service.resize_volume(req, None).await.unwrap();

    let row = sqlx::query("SELECT resize_to_bytes FROM volume_desired_state WHERE volume_id = ?")
        .bind("vol-resize")
        .fetch_one(&pool)
        .await
        .unwrap();
    let size: Option<i64> = sqlx::Row::get(&row, "resize_to_bytes");
    assert_eq!(size, Some(21474836480));
}

#[tokio::test]
async fn test_resize_volume_preserves_existing_volume_shape() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_node_with_authority_mode(&pool, "node-vol-preserve", Some("legacy")).await;
    sqlx::query(
        "INSERT INTO vms (vm_id, display_name) VALUES ('vm-preserve-attach', 'vm-preserve-attach')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, volume_kind, storage_class) VALUES ('vol-preserve', 'node-vol-preserve', 'vol-preserve', 4096, 'Block', 'ssd')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state (volume_id, desired_generation, desired_status, requested_at, updated_at, attached_vm_id, attachment_mode, device_name, read_only, resize_to_bytes) VALUES ('vol-preserve', 1, 'seeded', strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'), 'vm-preserve-attach', 'rw', '/dev/vdb', true, NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();

    let service = LifecycleServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
    );

    let req = proto::ResizeVolumeRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "".into(),
            requested_by: "test".into(),
            target_node_id: "node-vol-preserve".into(),
            desired_state_version: "2".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-vol-preserve".into(),
        volume_id: "vol-preserve".into(),
        new_size_bytes: 16384,
        expected_generation: 0,
        backend_class: String::new(),
        volume_spec_json: Vec::new(),
        owner_id: String::new(),
        volume_kind: String::new(),
        current_size_bytes: 0,
    };

    service.resize_volume(req, None).await.unwrap();

    let volume = sqlx::query(
        "SELECT capacity_bytes, volume_kind, storage_class FROM volumes WHERE volume_id = ?",
    )
    .bind("vol-preserve")
    .fetch_one(&pool)
    .await
    .unwrap();
    let capacity_bytes: i64 = sqlx::Row::get(&volume, "capacity_bytes");
    let volume_kind: Option<String> = sqlx::Row::get(&volume, "volume_kind");
    let storage_class: Option<String> = sqlx::Row::get(&volume, "storage_class");
    assert_eq!(capacity_bytes, 4096);
    assert_eq!(volume_kind, Some("Block".to_string()));
    assert_eq!(storage_class, Some("ssd".to_string()));

    let desired = sqlx::query(
        "SELECT attached_vm_id, attachment_mode, device_name, read_only, resize_to_bytes FROM volume_desired_state WHERE volume_id = ?",
    )
    .bind("vol-preserve")
    .fetch_one(&pool)
    .await
    .unwrap();
    let attached_vm_id: Option<String> = sqlx::Row::get(&desired, "attached_vm_id");
    let attachment_mode: Option<String> = sqlx::Row::get(&desired, "attachment_mode");
    let device_name: Option<String> = sqlx::Row::get(&desired, "device_name");
    let read_only: bool = sqlx::Row::get(&desired, "read_only");
    let resize_to_bytes: Option<i64> = sqlx::Row::get(&desired, "resize_to_bytes");
    assert_eq!(attached_vm_id, Some("vm-preserve-attach".to_string()));
    assert_eq!(attachment_mode, Some("rw".to_string()));
    assert_eq!(device_name, Some("/dev/vdb".to_string()));
    assert!(read_only);
    assert_eq!(resize_to_bytes, Some(16384));
}

#[tokio::test]
async fn test_pause_node_scheduling_persists_scheduling_paused() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-pause', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO node_desired_state (node_id, desired_generation, desired_state, requested_at, updated_at, scheduling_paused) VALUES ('node-pause', 1, 'TenantReady', strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'), false)",
    )
    .execute(&pool)
    .await
    .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let service = LifecycleServiceImplementation::new(node_repo, op_repo, event_repo, desired_repo);

    let req = proto::PauseNodeSchedulingRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-pause".into(),
            requested_by: "test".into(),
            target_node_id: "node-pause".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-pause".into(),
    };

    service.pause_node_scheduling(req, None).await.unwrap();

    let row = sqlx::query("SELECT scheduling_paused FROM node_desired_state WHERE node_id = ?")
        .bind("node-pause")
        .fetch_one(&pool)
        .await
        .unwrap();
    let paused: bool = sqlx::Row::get(&row, "scheduling_paused");
    assert!(paused);
}

#[tokio::test]
async fn test_pause_node_scheduling_preserves_existing_desired_state() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('pause-preserve', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO node_desired_state (node_id, desired_generation, desired_state, requested_at, updated_at, scheduling_paused, allow_workload_stop) VALUES ('pause-preserve', 1, 'Draining', strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'), false, true)",
    )
    .execute(&pool)
    .await
    .unwrap();

    let service = LifecycleServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
    );

    let req = proto::PauseNodeSchedulingRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "".into(),
            requested_by: "test".into(),
            target_node_id: "pause-preserve".into(),
            desired_state_version: "2".into(),
            request_unix_ms: 1000,
        }),
        node_id: "pause-preserve".into(),
    };

    service.pause_node_scheduling(req, None).await.unwrap();

    let row = sqlx::query(
        "SELECT desired_state, scheduling_paused, allow_workload_stop FROM node_desired_state WHERE node_id = ?",
    )
    .bind("pause-preserve")
    .fetch_one(&pool)
    .await
    .unwrap();
    let desired_state: String = sqlx::Row::get(&row, "desired_state");
    let scheduling_paused: bool = sqlx::Row::get(&row, "scheduling_paused");
    let allow_workload_stop: Option<bool> = sqlx::Row::get(&row, "allow_workload_stop");
    assert_eq!(desired_state, "Draining");
    assert!(scheduling_paused);
    assert_eq!(allow_workload_stop, Some(true));
}

#[tokio::test]
async fn test_resume_node_scheduling_clears_scheduling_paused() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-resume', 'host', 'host')")
        .execute(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO node_desired_state (node_id, desired_generation, desired_state, requested_at, updated_at, scheduling_paused) VALUES ('node-resume', 1, 'TenantReady', strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'), true)",
    )
    .execute(&pool)
    .await
    .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let service = LifecycleServiceImplementation::new(node_repo, op_repo, event_repo, desired_repo);

    let req = proto::ResumeNodeSchedulingRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-resume".into(),
            requested_by: "test".into(),
            target_node_id: "node-resume".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-resume".into(),
    };

    service.resume_node_scheduling(req, None).await.unwrap();

    let row = sqlx::query("SELECT scheduling_paused FROM node_desired_state WHERE node_id = ?")
        .bind("node-resume")
        .fetch_one(&pool)
        .await
        .unwrap();
    let paused: bool = sqlx::Row::get(&row, "scheduling_paused");
    assert!(!paused);
}

#[tokio::test]
async fn test_pause_node_scheduling_rejects_missing_desired_state() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('pause-missing', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let service = LifecycleServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
    );

    let req = proto::PauseNodeSchedulingRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-pause-missing".into(),
            requested_by: "test".into(),
            target_node_id: "pause-missing".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "pause-missing".into(),
    };

    let result = service.pause_node_scheduling(req, None).await;
    match result {
        Err(ControlPlaneServiceError::NotFound(msg)) => {
            assert!(msg.contains("node_desired_state"), "msg: {}", msg);
        }
        other => panic!(
            "Expected NotFound for missing desired state, got {:?}",
            other
        ),
    }

    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM node_desired_state WHERE node_id = ?")
            .bind("pause-missing")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count, 0, "no fabricated row should be created");
}

#[tokio::test]
async fn test_resume_node_scheduling_rejects_missing_desired_state() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('resume-missing', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let service = LifecycleServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
    );

    let req = proto::ResumeNodeSchedulingRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-resume-missing".into(),
            requested_by: "test".into(),
            target_node_id: "resume-missing".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "resume-missing".into(),
    };

    let result = service.resume_node_scheduling(req, None).await;
    match result {
        Err(ControlPlaneServiceError::NotFound(msg)) => {
            assert!(msg.contains("node_desired_state"), "msg: {}", msg);
        }
        other => panic!(
            "Expected NotFound for missing desired state, got {:?}",
            other
        ),
    }

    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM node_desired_state WHERE node_id = ?")
            .bind("resume-missing")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count, 0, "no fabricated row should be created");
}

#[tokio::test]
async fn test_exit_maintenance_persists_tenant_ready() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-exit', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO node_observed_state \
         (node_id, observed_generation, observed_state, health_status, runtime_status, last_seen_at) \
         VALUES ('node-exit', 1, 'Maintenance', 'healthy', 'Running', strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO node_inventory \
         (node_id, architecture, cpu_count, memory_bytes, last_reported_at) \
         VALUES ('node-exit', 'x86_64', 8, 8192, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .execute(&pool)
    .await
    .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let service = LifecycleServiceImplementation::new(node_repo, op_repo, event_repo, desired_repo);

    let req = proto::ExitMaintenanceRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-exit".into(),
            requested_by: "test".into(),
            target_node_id: "node-exit".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-exit".into(),
    };

    service.exit_maintenance(req, None).await.unwrap();

    let row = sqlx::query(
        "SELECT desired_state, scheduling_paused FROM node_desired_state WHERE node_id = ?",
    )
    .bind("node-exit")
    .fetch_one(&pool)
    .await
    .unwrap();
    let state: String = sqlx::Row::get(&row, "desired_state");
    let paused: bool = sqlx::Row::get(&row, "scheduling_paused");
    assert_eq!(state, "TenantReady");
    assert!(!paused);
}

#[tokio::test]
async fn test_drain_node_persists_allow_workload_stop() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-drain2', 'host', 'host')")
        .execute(&pool).await.unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let service = LifecycleServiceImplementation::new(node_repo, op_repo, event_repo, desired_repo);

    let req = proto::DrainNodeRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-drain2".into(),
            requested_by: "test".into(),
            target_node_id: "node-drain2".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-drain2".into(),
        allow_workload_stop: true,
    };

    service.drain_node(req, None).await.unwrap();

    let row = sqlx::query("SELECT allow_workload_stop FROM node_desired_state WHERE node_id = ?")
        .bind("node-drain2")
        .fetch_one(&pool)
        .await
        .unwrap();
    let allow: Option<bool> = sqlx::Row::get(&row, "allow_workload_stop");
    assert_eq!(allow, Some(true));
}

#[tokio::test]
async fn test_lifecycle_operation_accepted_after_intent_persisted() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-op', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-op', 'node-op', 'vm-op')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let service = LifecycleServiceImplementation::new(node_repo, op_repo, event_repo, desired_repo);

    let req = proto::StartVmRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "".into(),
            requested_by: "test".into(),
            target_node_id: "node-op".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-op".into(),
        vm_id: "vm-op".into(),
    };

    let resp = service.start_vm(req, None).await.unwrap();
    let op_id = resp.result.unwrap().operation_id;

    let row = sqlx::query("SELECT status FROM operations WHERE operation_id = ?")
        .bind(&op_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let status: String = sqlx::Row::get(&row, "status");
    assert_eq!(status, "Accepted");
}

#[tokio::test]
async fn test_resize_volume_payload_changes_affect_idempotency() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_node_with_authority_mode(&pool, "node-idem-resize", Some("legacy")).await;
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes) VALUES ('vol-idem-resize', 'node-idem-resize', 'vol-idem-resize', 1024)",
    )
    .execute(&pool)
    .await
    .unwrap();

    let service = LifecycleServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
    );

    let req_one = proto::ResizeVolumeRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "".into(),
            requested_by: "test".into(),
            target_node_id: "node-idem-resize".into(),
            desired_state_version: "9".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-idem-resize".into(),
        volume_id: "vol-idem-resize".into(),
        new_size_bytes: 2048,
        expected_generation: 0,
        backend_class: String::new(),
        volume_spec_json: Vec::new(),
        owner_id: String::new(),
        volume_kind: String::new(),
        current_size_bytes: 0,
    };

    let req_two = proto::ResizeVolumeRequest {
        new_size_bytes: 4096,
        ..req_one.clone()
    };

    let op_one = service.resize_volume(req_one, None).await.unwrap();
    let op_two = service.resize_volume(req_two, None).await.unwrap();

    let op_id_one = op_one.result.unwrap().operation_id;
    let op_id_two = op_two.result.unwrap().operation_id;
    assert_ne!(op_id_one, op_id_two);

    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE operation_type = 'ResizeVolume'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count, 2);
}

#[tokio::test]
async fn test_start_vm_rejects_missing_vm() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-missing-vm', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let service = LifecycleServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
    );

    let req = proto::StartVmRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "".into(),
            requested_by: "test".into(),
            target_node_id: "node-missing-vm".into(),
            desired_state_version: "2".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-missing-vm".into(),
        vm_id: "vm-missing".into(),
    };

    match service.start_vm(req, None).await {
        Err(ControlPlaneServiceError::NotFound(msg)) => {
            assert!(msg.contains("vm"), "msg: {}", msg);
        }
        other => panic!("Expected NotFound for missing vm, got {:?}", other),
    }
}

#[tokio::test]
async fn test_resize_volume_rejects_missing_volume() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-missing-vol', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let service = LifecycleServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
    );

    let req = proto::ResizeVolumeRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "".into(),
            requested_by: "test".into(),
            target_node_id: "node-missing-vol".into(),
            desired_state_version: "2".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-missing-vol".into(),
        volume_id: "vol-missing".into(),
        new_size_bytes: 4096,
        expected_generation: 0,
        backend_class: String::new(),
        volume_spec_json: Vec::new(),
        owner_id: String::new(),
        volume_kind: String::new(),
        current_size_bytes: 0,
    };

    match service.resize_volume(req, None).await {
        Err(ControlPlaneServiceError::NotFound(msg)) => {
            assert!(msg.contains("volume"), "msg: {}", msg);
        }
        other => panic!("Expected NotFound for missing volume, got {:?}", other),
    }
}

#[tokio::test]
async fn test_start_vm_fails_operation_when_vm_missing() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-op-fail', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let service = LifecycleServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
    );

    let req = proto::StartVmRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-fail-test".into(),
            requested_by: "test".into(),
            target_node_id: "node-op-fail".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-op-fail".into(),
        vm_id: "vm-missing-op".into(),
    };

    let result = service.start_vm(req, None).await;
    match result {
        Err(ControlPlaneServiceError::NotFound(msg)) => {
            assert!(msg.contains("vm"), "msg: {}", msg);
        }
        other => panic!("Expected NotFound for missing vm, got {:?}", other),
    }

    // Look up the operation by idempotency key to get the actual operation_id
    let operation_id: String =
        sqlx::query_scalar("SELECT operation_id FROM operations WHERE idempotency_key = ?")
            .bind("request:op-fail-test")
            .fetch_one(&pool)
            .await
            .unwrap();

    // Operation should be Failed, not Pending or Accepted
    let row = sqlx::query("SELECT status FROM operations WHERE operation_id = ?")
        .bind(&operation_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let status: String = sqlx::Row::get(&row, "status");
    assert_eq!(status, "Failed");

    // OperationFailed event should exist
    let event = sqlx::query(
        "SELECT event_type FROM events WHERE operation_id = ? AND event_type = 'OperationFailed'",
    )
    .bind(&operation_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let event_type: String = sqlx::Row::get(&event, "event_type");
    assert_eq!(event_type, "OperationFailed");
}

#[tokio::test]
async fn test_failed_operation_can_be_retried_idempotently() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-op-retry', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let service = LifecycleServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
    );

    let req = proto::StartVmRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-retry-test".into(),
            requested_by: "test".into(),
            target_node_id: "node-op-retry".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-op-retry".into(),
        vm_id: "vm-retry-later".into(),
    };

    // First attempt fails because VM does not exist
    let result1 = service.start_vm(req.clone(), None).await;
    assert!(result1.is_err(), "first attempt should fail");

    // Retrieve the actual generated operation_id
    let operation_id: String =
        sqlx::query_scalar("SELECT operation_id FROM operations WHERE idempotency_key = ?")
            .bind("request:op-retry-test")
            .fetch_one(&pool)
            .await
            .unwrap();

    // Create the VM row so the retry can succeed
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-retry-later', 'node-op-retry', 'vm-retry-later')",
    )
    .execute(&pool)
    .await
    .unwrap();

    // Retry with the exact same request
    let resp2 = service.start_vm(req, None).await.unwrap();
    let op_id2 = resp2.result.unwrap().operation_id;

    // Should get the same operation idempotently
    assert_eq!(op_id2, operation_id);

    let row = sqlx::query("SELECT status FROM operations WHERE operation_id = ?")
        .bind(&operation_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let status: String = sqlx::Row::get(&row, "status");
    assert_eq!(status, "Accepted");
}

// ============================================================
// Orchestrator merge logic tests
// ============================================================

#[tokio::test]
async fn test_vm_override_takes_precedence_over_global() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();

    // Seed node, vm, vm_desired_state
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-merge-1', 'host', 'host')")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO vms (vm_id, node_id, display_name, hv_cpu_nested, hv_memory_shared) VALUES ('vm-merge-1', 'node-merge-1', 'vm', 1, 1)")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO vm_desired_state (vm_id, desired_generation, cpu_count, memory_bytes) VALUES ('vm-merge-1', 1, 2, 1073741824)")
        .execute(&pool).await.unwrap();

    // Set global settings opposite to VM overrides
    sqlx::query("UPDATE hypervisor_settings SET cpu_nested = 0, memory_shared = 0 WHERE id = 1")
        .execute(&pool)
        .await
        .unwrap();

    let orchestrator = crate::Orchestrator::new(
        pool.clone(),
        chv_controlplane_store::OperationRepository::new(pool.clone()),
        "/tmp/chv-{node_id}.sock".to_string(),
        "/var/lib/chv/vmlinux".to_string(),
        "/var/lib/chv/CLOUDHV.fd".to_string(),
        crate::NodeClientPool::new(),
        crate::convergence_metrics::new_shared(),
    );

    let spec_json = orchestrator
        .build_agent_vm_spec("vm-merge-1")
        .await
        .unwrap();
    let spec: serde_json::Value = serde_json::from_str(&spec_json).unwrap();
    let hv = spec["hypervisor_overrides"].as_object().unwrap();

    assert_eq!(
        hv["cpu_nested"], true,
        "VM override should take precedence over global"
    );
    assert_eq!(
        hv["memory_shared"], true,
        "VM override should take precedence over global"
    );
}

#[tokio::test]
async fn test_global_setting_takes_precedence_over_default() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();

    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-merge-2', 'host', 'host')")
        .execute(&pool).await.unwrap();
    // VM has NULL overrides
    sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-merge-2', 'node-merge-2', 'vm')")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO vm_desired_state (vm_id, desired_generation, cpu_count, memory_bytes) VALUES ('vm-merge-2', 1, 2, 1073741824)")
        .execute(&pool).await.unwrap();

    // Set global to non-default values (default cpu_nested=true, memory_shared=false)
    sqlx::query("UPDATE hypervisor_settings SET cpu_nested = 0, memory_shared = 1 WHERE id = 1")
        .execute(&pool)
        .await
        .unwrap();

    let orchestrator = crate::Orchestrator::new(
        pool.clone(),
        chv_controlplane_store::OperationRepository::new(pool.clone()),
        "/tmp/chv-{node_id}.sock".to_string(),
        "/var/lib/chv/vmlinux".to_string(),
        "/var/lib/chv/CLOUDHV.fd".to_string(),
        crate::NodeClientPool::new(),
        crate::convergence_metrics::new_shared(),
    );

    let spec_json = orchestrator
        .build_agent_vm_spec("vm-merge-2")
        .await
        .unwrap();
    let spec: serde_json::Value = serde_json::from_str(&spec_json).unwrap();
    let hv = spec["hypervisor_overrides"].as_object().unwrap();

    assert_eq!(
        hv["cpu_nested"], false,
        "Global setting should override default"
    );
    assert_eq!(
        hv["memory_shared"], true,
        "Global setting should override default"
    );
}

#[tokio::test]
async fn test_null_vm_overrides_use_global_settings() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();

    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-merge-3', 'host', 'host')")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-merge-3', 'node-merge-3', 'vm')")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO vm_desired_state (vm_id, desired_generation, cpu_count, memory_bytes) VALUES ('vm-merge-3', 1, 2, 1073741824)")
        .execute(&pool).await.unwrap();

    // Explicit global values
    sqlx::query("UPDATE hypervisor_settings SET cpu_amx = 1, rng_src = '/dev/random', serial_mode = 'File' WHERE id = 1")
        .execute(&pool).await.unwrap();

    let orchestrator = crate::Orchestrator::new(
        pool.clone(),
        chv_controlplane_store::OperationRepository::new(pool.clone()),
        "/tmp/chv-{node_id}.sock".to_string(),
        "/var/lib/chv/vmlinux".to_string(),
        "/var/lib/chv/CLOUDHV.fd".to_string(),
        crate::NodeClientPool::new(),
        crate::convergence_metrics::new_shared(),
    );

    let spec_json = orchestrator
        .build_agent_vm_spec("vm-merge-3")
        .await
        .unwrap();
    let spec: serde_json::Value = serde_json::from_str(&spec_json).unwrap();
    let hv = spec["hypervisor_overrides"].as_object().unwrap();

    assert_eq!(
        hv["cpu_amx"], true,
        "NULL VM override should fall back to global"
    );
    assert_eq!(
        hv["rng_src"], "/dev/random",
        "NULL VM override should fall back to global"
    );
    assert_eq!(
        hv["serial_mode"], "File",
        "NULL VM override should fall back to global"
    );
}

#[tokio::test]
async fn test_defaults_used_when_settings_query_fails() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();

    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-merge-4', 'host', 'host')")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-merge-4', 'node-merge-4', 'vm')")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO vm_desired_state (vm_id, desired_generation, cpu_count, memory_bytes) VALUES ('vm-merge-4', 1, 2, 1073741824)")
        .execute(&pool).await.unwrap();

    // Remove the singleton row so get_settings() fails
    sqlx::query("DELETE FROM hypervisor_settings WHERE id = 1")
        .execute(&pool)
        .await
        .unwrap();

    let orchestrator = crate::Orchestrator::new(
        pool.clone(),
        chv_controlplane_store::OperationRepository::new(pool.clone()),
        "/tmp/chv-{node_id}.sock".to_string(),
        "/var/lib/chv/vmlinux".to_string(),
        "/var/lib/chv/CLOUDHV.fd".to_string(),
        crate::NodeClientPool::new(),
        crate::convergence_metrics::new_shared(),
    );

    let spec_json = orchestrator
        .build_agent_vm_spec("vm-merge-4")
        .await
        .unwrap();
    let spec: serde_json::Value = serde_json::from_str(&spec_json).unwrap();
    let hv = spec["hypervisor_overrides"].as_object().unwrap();

    // Verify hardcoded defaults from chv_common::hypervisor
    assert_eq!(hv["cpu_nested"], true);
    assert_eq!(hv["cpu_amx"], false);
    assert_eq!(hv["cpu_kvm_hyperv"], false);
    assert_eq!(hv["memory_mergeable"], false);
    assert_eq!(hv["memory_hugepages"], false);
    assert_eq!(hv["memory_shared"], false);
    assert_eq!(hv["memory_prefault"], false);
    assert_eq!(hv["iommu"], false);
    assert_eq!(hv["rng_src"], "/dev/urandom");
    assert_eq!(hv["watchdog"], false);
    assert_eq!(hv["landlock_enable"], false);
    // The serial transport default is Socket: cloud-hypervisor v43 gates
    // Pty-mode output until input arrives on the pty, which starves the
    // agent's passive console capture (see chv_common::hypervisor).
    assert_eq!(hv["serial_mode"], "Socket");
    assert_eq!(hv["console_mode"], "Off");
    assert_eq!(hv["pvpanic"], false);
    assert!(hv.get("tpm_type").is_none() || hv["tpm_type"].is_null());
    assert!(hv.get("tpm_socket_path").is_none() || hv["tpm_socket_path"].is_null());
}

#[tokio::test]
async fn test_migrated_serial_default_is_socket_everywhere() {
    // Migration 0054 flips the seeded serial default from Pty (which
    // cloud-hypervisor v43 gates against passive readers, starving the
    // agent's console capture) to Socket. Pin the migrated state of every
    // surface: the singleton global-settings row and the built-in
    // profiles must carry Socket so the orchestrator's normal
    // build_agent_vm_spec path dispatches the capture-capable transport.
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();

    let row = sqlx::query("SELECT serial_mode FROM hypervisor_settings WHERE id = 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    let mode: String = sqlx::Row::get(&row, "serial_mode");
    assert_eq!(mode, "Socket");

    let profiles = sqlx::query(
        "SELECT id, serial_mode FROM hypervisor_profiles WHERE is_builtin = 1 ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(!profiles.is_empty(), "built-in profiles must exist");
    for profile in &profiles {
        let m: String = sqlx::Row::get(profile, "serial_mode");
        assert_eq!(
            m,
            "Socket",
            "built-in profile {} must carry Socket",
            sqlx::Row::get::<&str, _>(profile, "id")
        );
    }

    // The migration's safety guard: a deliberate non-Pty choice survives.
    // Re-run the 0054 statements verbatim against a row set to 'File' and
    // confirm they leave it alone (idempotent on already-migrated rows
    // with non-default values).
    sqlx::query("UPDATE hypervisor_settings SET serial_mode = 'File' WHERE id = 1")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE hypervisor_settings SET serial_mode = 'Socket', updated_at = datetime('now') WHERE id = 1 AND serial_mode = 'Pty'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE hypervisor_profiles SET serial_mode = 'Socket' WHERE is_builtin = 1 AND serial_mode = 'Pty'")
        .execute(&pool)
        .await
        .unwrap();
    let row = sqlx::query("SELECT serial_mode FROM hypervisor_settings WHERE id = 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    let mode: String = sqlx::Row::get(&row, "serial_mode");
    assert_eq!(
        mode, "File",
        "deliberate non-Pty settings must survive the migration"
    );
}

#[tokio::test]
async fn test_post_merge_validation_rejects_iommu_without_memory_shared() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();

    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-merge-5', 'host', 'host')")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO vms (vm_id, node_id, display_name, hv_iommu, hv_memory_shared) VALUES ('vm-merge-5', 'node-merge-5', 'vm', 1, 0)")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO vm_desired_state (vm_id, desired_generation, cpu_count, memory_bytes) VALUES ('vm-merge-5', 1, 2, 1073741824)")
        .execute(&pool).await.unwrap();

    let orchestrator = crate::Orchestrator::new(
        pool.clone(),
        chv_controlplane_store::OperationRepository::new(pool.clone()),
        "/tmp/chv-{node_id}.sock".to_string(),
        "/var/lib/chv/vmlinux".to_string(),
        "/var/lib/chv/CLOUDHV.fd".to_string(),
        crate::NodeClientPool::new(),
        crate::convergence_metrics::new_shared(),
    );

    let result = orchestrator.build_agent_vm_spec("vm-merge-5").await;
    match result {
        Err(chv_errors::ChvError::InvalidArgument { field, reason }) => {
            assert_eq!(field, "hypervisor_overrides");
            assert!(
                reason.contains("iommu=true requires memory_shared=true"),
                "reason: {}",
                reason
            );
        }
        other => panic!(
            "Expected InvalidArgument for iommu without memory_shared, got {:?}",
            other
        ),
    }
}

#[tokio::test]
async fn test_logout_clears_session_cookie() {
    use axum::body::Body;
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let app = crate::api::router::admin_router(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );

    // Logout must terminate the cookie session: clear chv_session with
    // Max-Age=0 and the same attributes the login path sets. The two
    // non-credential UX hint cookies (`chv_role`, `chv_logged_in`) are
    // cleared as well (#660).
    let response = app
        .oneshot(
            axum::http::Request::post("/api/v1/auth/logout")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let set_cookies: Vec<&str> = response
        .headers()
        .get_all(axum::http::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    assert_eq!(set_cookies.len(), 3, "got: {set_cookies:?}");

    let set_cookie = set_cookies
        .iter()
        .find(|c| c.starts_with("chv_session=;"))
        .unwrap_or_else(|| panic!("logout must clear the session cookie: {set_cookies:?}"));
    assert!(set_cookie.contains("Max-Age=0"), "got: {set_cookie}");
    assert!(set_cookie.contains("Path=/"), "got: {set_cookie}");
    assert!(set_cookie.contains("HttpOnly"), "got: {set_cookie}");
    assert!(set_cookie.contains("SameSite=Strict"), "got: {set_cookie}");
    assert_eq!(
        set_cookie.contains("; Secure"),
        chv_webui_bff::auth::cookie_secure(),
        "logout cookie Secure must match the login cookie attribute"
    );

    for hint in ["chv_role=;", "chv_logged_in=;"] {
        let cookie = set_cookies
            .iter()
            .find(|c| c.starts_with(hint))
            .unwrap_or_else(|| panic!("logout must clear {hint}: {set_cookies:?}"));
        assert!(cookie.contains("Max-Age=0"), "got: {cookie}");
        assert!(cookie.contains("Path=/"), "got: {cookie}");
        assert_eq!(
            cookie.contains("; Secure"),
            chv_webui_bff::auth::cookie_secure(),
            "logout hint cookie Secure must match the login cookie attribute"
        );
    }
}

#[tokio::test]
async fn test_logout_for_deleted_user_still_clears_cookies() {
    // M2: the presented account no longer exists, so bump_token_version
    // returns NotFound. Logout must be idempotent — 200 plus every cookie
    // cleared — rather than 500 with the browser stuck on a stale session.
    use axum::body::Body;
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let app = crate::api::router::admin_router(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );

    let orphan = test_token_for("test-user-deleted");
    let response = app
        .oneshot(
            axum::http::Request::post("/api/v1/auth/logout")
                .header("authorization", format!("Bearer {orphan}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let set_cookies: Vec<&str> = response
        .headers()
        .get_all(axum::http::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    assert_eq!(set_cookies.len(), 3, "got: {set_cookies:?}");
    for name in ["chv_session=;", "chv_role=;", "chv_logged_in=;"] {
        assert!(
            set_cookies.iter().any(|c| c.starts_with(name)),
            "logout must clear {name}, got: {set_cookies:?}"
        );
    }

    // The account is gone, so there is no local revocation mutation to
    // couple: the handler drops its transaction and the middleware records
    // one direct evidence row (never an outbox row).
    let outbox: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&test_db.pool)
        .await
        .unwrap();
    assert_eq!(
        outbox, 0,
        "deleted-user logout must not enqueue an outbox row"
    );
    let rows: Vec<AuditLogRow> = sqlx::query_as(
        "SELECT * FROM audit_log WHERE path = '/api/v1/auth/logout' ORDER BY occurred_at_ms ASC",
    )
    .fetch_all(&test_db.pool)
    .await
    .unwrap();
    assert_eq!(
        rows.len(),
        1,
        "deleted-user logout still leaves direct evidence"
    );
    assert_eq!(rows[0].action, "auth.logout");
    assert_eq!(rows[0].outcome, "success");
    assert_eq!(rows[0].status_code, 200);
}

#[tokio::test]
async fn test_login_mints_session_audience_and_token_version() {
    // N4: both mint sites must bind `aud=chv:session` and the user's
    // `token_version`; without this, session/console separation could
    // silently regress to the legacy no-audience path.
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let hash = bcrypt::hash("correctpassword", 4).expect("hash");
    sqlx::query(
        "INSERT INTO users (user_id, username, password_hash, role, token_version) \
         VALUES ('u-cp-aud', 'cp-aud', ?, 'operator', 3)",
    )
    .bind(&hash)
    .execute(&test_db.pool)
    .await
    .expect("seed user");

    let response = crate::api::auth::login_handler(
        axum::extract::State(test_app_state(test_db.pool.clone())),
        axum::Json(serde_json::json!({
            "username": "cp-aud",
            "password": "correctpassword"
        })),
    )
    .await
    .expect("login should succeed");

    let token = response
        .0
        .get("token")
        .and_then(|v| v.as_str())
        .expect("API login returns a token");
    let claims = chv_webui_bff::auth::validate_token(token, "test-secret").expect("decode token");
    assert_eq!(
        claims.aud.as_deref(),
        Some(chv_webui_bff::auth::SESSION_AUDIENCE),
        "control-plane API logins must mint the session audience"
    );
    assert_eq!(claims.token_version, Some(3));
}

// ---------------------------------------------------------------------------
// resolve_inspect_required_operation relay (operator egress to the agent)
// ---------------------------------------------------------------------------
async fn resolve_relay_service() -> (LifecycleServiceImplementation, proto::RequestMeta) {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-resolve-1', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let service = LifecycleServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
    );
    let meta = proto::RequestMeta {
        operation_id: String::new(),
        requested_by: "operator".into(),
        target_node_id: "node-resolve-1".into(),
        desired_state_version: String::new(),
        request_unix_ms: 1,
    };
    (service, meta)
}

fn resolve_request(meta: &proto::RequestMeta) -> proto::ResolveInspectRequiredOperationRequest {
    proto::ResolveInspectRequiredOperationRequest {
        meta: Some(meta.clone()),
        vm_id: "vm-1".into(),
        operation_id: "op-1".into(),
        disposition: "failed".into(),
        note: "inspected: effect never started".into(),
    }
}

#[tokio::test]
async fn resolve_relay_fails_closed_without_node_egress() {
    let (service, meta) = resolve_relay_service().await;
    let result =
        LifecycleService::resolve_inspect_required_operation(&service, resolve_request(&meta))
            .await;
    assert!(matches!(
        result,
        Err(ControlPlaneServiceError::Unsupported(_))
    ));
}

#[tokio::test]
async fn resolve_relay_validates_payload_before_egress() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-resolve-2', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    // Egress is wired to a socket that does not exist: any request that
    // passes validation must fail by ATTEMPTING the relay (connection
    // error), proving validation happens first and the relay happens at
    // all.
    let socket_dir = tempfile::tempdir().unwrap();
    let service = LifecycleServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
    )
    .with_node_egress(
        NodeClientPool::new(),
        socket_dir
            .path()
            .join("agent-{node_id}.sock")
            .display()
            .to_string(),
    );
    let meta = proto::RequestMeta {
        operation_id: String::new(),
        requested_by: "operator".into(),
        target_node_id: "node-resolve-2".into(),
        desired_state_version: String::new(),
        request_unix_ms: 1,
    };

    // Missing meta → invalid argument, no relay.
    let mut request = resolve_request(&meta);
    request.meta = None;
    assert!(matches!(
        LifecycleService::resolve_inspect_required_operation(&service, request).await,
        Err(ControlPlaneServiceError::InvalidArgument(_))
    ));
    // Empty operation_id → invalid argument, no relay.
    let mut request = resolve_request(&meta);
    request.operation_id = "  ".into();
    assert!(matches!(
        LifecycleService::resolve_inspect_required_operation(&service, request).await,
        Err(ControlPlaneServiceError::InvalidArgument(_))
    ));
    // Bad disposition → invalid argument, no relay.
    let mut request = resolve_request(&meta);
    request.disposition = "maybe".into();
    assert!(matches!(
        LifecycleService::resolve_inspect_required_operation(&service, request).await,
        Err(ControlPlaneServiceError::InvalidArgument(_))
    ));
    // Missing note → invalid argument, no relay.
    let mut request = resolve_request(&meta);
    request.note = "   ".into();
    assert!(matches!(
        LifecycleService::resolve_inspect_required_operation(&service, request).await,
        Err(ControlPlaneServiceError::InvalidArgument(_))
    ));
    // Control characters in the note → invalid argument, no relay.
    let mut request = resolve_request(&meta);
    request.note = "line\ninjection".into();
    assert!(matches!(
        LifecycleService::resolve_inspect_required_operation(&service, request).await,
        Err(ControlPlaneServiceError::InvalidArgument(_))
    ));
    // Oversized note (the agent's 8000-byte journal bound) → invalid
    // argument at the relay, not an opaque internal error from the agent's
    // rejection after egress.
    let mut request = resolve_request(&meta);
    request.note = "x".repeat(8_001);
    assert!(matches!(
        LifecycleService::resolve_inspect_required_operation(&service, request).await,
        Err(ControlPlaneServiceError::InvalidArgument(_))
    ));
    // Empty vm_id → the relay is still attempted: `vm_id` is informational
    // and volume-subject operations have no VM identity, so emptiness must
    // not be a control-plane-side rejection.
    let mut request = resolve_request(&meta);
    request.vm_id = String::new();
    assert!(matches!(
        LifecycleService::resolve_inspect_required_operation(&service, request).await,
        Err(ControlPlaneServiceError::NodeUnavailable(_))
    ));
    // A target_node_id that is not a single safe path component would be
    // substituted into the agent socket pattern: rejected at the request
    // boundary (parse_node_id) before any socket resolution (injection
    // defense; resolve_node_endpoint re-checks at substitution).
    let mut injected_meta = meta.clone();
    injected_meta.target_node_id = "../../etc/passwd".into();
    let result = LifecycleService::resolve_inspect_required_operation(
        &service,
        resolve_request(&injected_meta),
    )
    .await;
    assert!(matches!(
        result,
        Err(ControlPlaneServiceError::InvalidArgument(ref reason))
            if reason.contains("path component")
    ));
    // Valid payload → the relay is attempted; the socket does not exist, so
    // the failure is UNAVAILABLE (not internal) and names the node: the
    // caller can distinguish "bad request" from "node unreachable" and fall
    // back to node-local resolution.
    let result =
        LifecycleService::resolve_inspect_required_operation(&service, resolve_request(&meta))
            .await;
    match result {
        Err(ControlPlaneServiceError::NodeUnavailable(reason)) => {
            assert!(reason.contains("node-resolve-2"), "got: {reason}");
        }
        other => panic!("expected node-unavailable relay error, got {other:?}"),
    }
    // An empty requested_by defaults to "control-plane" (NodeClient parity)
    // instead of failing: the request still reaches egress.
    let mut anonymous_meta = meta.clone();
    anonymous_meta.requested_by = "  ".into();
    let result = LifecycleService::resolve_inspect_required_operation(
        &service,
        resolve_request(&anonymous_meta),
    )
    .await;
    match result {
        Err(ControlPlaneServiceError::NodeUnavailable(_)) => {}
        other => panic!("expected node-unavailable relay error, got {other:?}"),
    }
}

// ── #380: clone_volume must materialize the target volume row ──────────────
use chv_controlplane_types::domain::{Generation, OperationId, OperationStatus, ResourceId};
// The clone intent used to PATCH a `volume_desired_state` row for a target
// volume that nothing ever created — the FK violation surfaced as a bare
// `volume with id {target} not found` and `chvctl volume clone` always
// failed. The fix validates source/target up front and upserts the target
// (volumes row with the source's shape + the VDS intent row) in one tx.

async fn clone_test_service() -> (
    LifecycleServiceImplementation,
    chv_controlplane_store::StorePool,
) {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();

    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-clone-1', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let service = LifecycleServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
    );
    (service, pool)
}

fn clone_request(node: &str, source: &str, target: &str) -> proto::CloneVolumeRequest {
    proto::CloneVolumeRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "".into(),
            requested_by: "test-user".into(),
            target_node_id: node.into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: node.into(),
        source_volume_id: source.into(),
        target_volume_id: target.into(),
    }
}

/// #979 round 2: model the orchestrator's durable pre-RPC dispatch count.
async fn record_one_dispatch(pool: &StorePool, operation_id: &str) {
    OperationRepository::new(pool.clone())
        .record_dispatch_attempt(&OperationId::new(operation_id).unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn clone_volume_creates_target_volume_row() {
    let (service, pool) = clone_test_service().await;

    // Seed the source volume (node + 10 GiB, local class) the way the
    // volume-fragment reconcile would.
    DesiredStateRepository::new(pool.clone())
        .upsert_volume(
            &VolumeDesiredStateInput {
                volume_id: ResourceId::new("vol-src-1").unwrap(),
                node_id: Some(NodeId::new("node-clone-1").unwrap()),
                display_name: "vol-src-1".into(),
                capacity_bytes: 10_737_418_240,
                volume_kind: Some("disk".into()),
                storage_class: Some("local".into()),
                // #381 review: the source carries an owner (BFF-created volumes
                // do); the clone target must inherit it or the BFF's
                // require_volume_owner makes the clone admin-only.
                owner_id: Some("user-clone-owner".into()),
                export_ref: None,
                desired_generation: Generation::new(1),
                desired_status: None,
                requested_by: Some("test-user".into()),
                updated_by: None,
                attached_vm_id: None,
                attachment_mode: None,
                device_name: None,
                read_only: false,
                resize_to_bytes: None,
                snapshot_op: None,
                snapshot_name: None,
                clone_source_volume_id: None,
                image_type: None,
                migratable: None,
                requested_unix_ms: 1000,
            },
            None,
        )
        .await
        .unwrap();

    let ack = service
        .clone_volume(
            clone_request("node-clone-1", "vol-src-1", "vol-dst-1"),
            None,
        )
        .await
        .unwrap();
    let result = ack.result.expect("ack must carry result meta");
    assert_eq!(result.status, "OK", "clone must be accepted");

    // The target volume row exists with the source's shape — including the
    // inherited owner (#381 review: an ownerless row is admin-only in the
    // BFF, which would lock a non-admin cloner out of their own clone).
    let row = sqlx::query(
        "SELECT node_id, capacity_bytes, storage_class, owner_id FROM volumes WHERE volume_id = 'vol-dst-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let node: String = sqlx::Row::get(&row, "node_id");
    let capacity: i64 = sqlx::Row::get(&row, "capacity_bytes");
    let class: String = sqlx::Row::get(&row, "storage_class");
    let owner: Option<String> = sqlx::Row::get(&row, "owner_id");
    assert_eq!(node, "node-clone-1");
    assert_eq!(capacity, 10_737_418_240);
    assert_eq!(class, "local");
    assert_eq!(owner.as_deref(), Some("user-clone-owner"));

    // The desired-state intent row records the clone source.
    let clone_source: Option<String> = sqlx::query_scalar(
        "SELECT clone_source_volume_id FROM volume_desired_state WHERE volume_id = 'vol-dst-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(clone_source.as_deref(), Some("vol-src-1"));

    // A later owner-unaware re-upsert (the volume-fragment reconcile
    // shape: owner_id = NULL) must NOT strip the inherited owner.
    DesiredStateRepository::new(pool.clone())
        .upsert_volume(
            &VolumeDesiredStateInput {
                volume_id: ResourceId::new("vol-dst-1").unwrap(),
                node_id: Some(NodeId::new("node-clone-1").unwrap()),
                display_name: "vol-dst-1".into(),
                capacity_bytes: 10_737_418_240,
                volume_kind: Some("disk".into()),
                storage_class: Some("local".into()),
                owner_id: None,
                export_ref: None,
                desired_generation: Generation::new(2),
                desired_status: None,
                requested_by: Some("fragment-reconcile".into()),
                updated_by: None,
                attached_vm_id: None,
                attachment_mode: None,
                device_name: None,
                read_only: false,
                resize_to_bytes: None,
                snapshot_op: None,
                snapshot_name: None,
                clone_source_volume_id: None,
                image_type: None,
                migratable: None,
                requested_unix_ms: 2000,
            },
            None,
        )
        .await
        .unwrap();
    let preserved_owner: Option<String> =
        sqlx::query_scalar("SELECT owner_id FROM volumes WHERE volume_id = 'vol-dst-1'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        preserved_owner.as_deref(),
        Some("user-clone-owner"),
        "fragment reconcile must preserve the clone-inherited owner"
    );

    // The operation was journaled and accepted.
    let status: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_type = 'CloneVolume'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "Accepted");
}

#[tokio::test]
async fn clone_volume_rejects_existing_target() {
    let (service, pool) = clone_test_service().await;

    for id in ["vol-src-1", "vol-dst-1"] {
        DesiredStateRepository::new(pool.clone())
            .upsert_volume(
                &VolumeDesiredStateInput {
                    volume_id: ResourceId::new(id).unwrap(),
                    node_id: Some(NodeId::new("node-clone-1").unwrap()),
                    display_name: id.into(),
                    capacity_bytes: 1024,
                    volume_kind: None,
                    storage_class: None,
                    owner_id: None,
                    export_ref: None,
                    desired_generation: Generation::new(1),
                    desired_status: None,
                    requested_by: None,
                    updated_by: None,
                    attached_vm_id: None,
                    attachment_mode: None,
                    device_name: None,
                    read_only: false,
                    resize_to_bytes: None,
                    snapshot_op: None,
                    snapshot_name: None,
                    clone_source_volume_id: None,
                    image_type: None,
                    migratable: None,
                    requested_unix_ms: 1000,
                },
                None,
            )
            .await
            .unwrap();
    }

    // Clone onto an EXISTING target id must fail up front — the upsert
    // would otherwise overwrite the existing volume's node/capacity.
    let result = service
        .clone_volume(
            clone_request("node-clone-1", "vol-src-1", "vol-dst-1"),
            None,
        )
        .await;
    match result {
        Err(ControlPlaneServiceError::InvalidArgument(msg)) => {
            assert!(msg.contains("already exists"), "got: {msg}");
        }
        other => panic!("expected invalid-argument, got {other:?}"),
    }

    // And no CloneVolume operation was journaled for the rejection.
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE operation_type = 'CloneVolume'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count, 0, "rejected clone must not journal an operation");
}

#[tokio::test]
async fn clone_volume_rejects_missing_source() {
    let (service, pool) = clone_test_service().await;

    let result = service
        .clone_volume(
            clone_request("node-clone-1", "vol-no-such", "vol-dst-2"),
            None,
        )
        .await;
    match result {
        Err(ControlPlaneServiceError::NotFound(msg)) => {
            assert!(msg.contains("vol-no-such"), "got: {msg}");
        }
        other => panic!("expected not-found, got {other:?}"),
    }

    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE operation_type = 'CloneVolume'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count, 0, "rejected clone must not journal an operation");
}

/// Build a temp-file SQLite pool with the same pragma profile as prod
/// (WAL, busy_timeout) — the BFF quota-race suite's shape. The in-memory
/// `TestDb` pool cannot express the cross-connection write locking the
/// #384 race test pins (an in-memory database has no WAL mode). The
/// returned `TempDir` owns the database files; it is returned FIRST so
/// it drops LAST, after the pool's connections close, and cleans up on
/// scope exit — no pid-suffixed-dir accumulation under /tmp.
async fn clone_race_test_service() -> (
    tempfile::TempDir,
    crate::lifecycle::LifecycleServiceImplementation,
    StorePool,
) {
    use std::str::FromStr as _;
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("test.db").display());
    let opts = sqlx::sqlite::SqliteConnectOptions::from_str(&url)
        .unwrap()
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
        .busy_timeout(std::time::Duration::from_secs(5));
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(8)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect_with(opts)
        .await
        .unwrap();
    chv_controlplane_store::run_migrations(&pool, None)
        .await
        .unwrap();

    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-clone-1', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let service = crate::lifecycle::LifecycleServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
    );
    (dir, service, pool)
}

/// Seed the clone source the way the volume-fragment reconcile would.
async fn seed_clone_source(pool: &StorePool, volume_id: &str, capacity_bytes: i64) {
    DesiredStateRepository::new(pool.clone())
        .upsert_volume(
            &VolumeDesiredStateInput {
                volume_id: ResourceId::new(volume_id).unwrap(),
                node_id: Some(NodeId::new("node-clone-1").unwrap()),
                display_name: volume_id.into(),
                capacity_bytes,
                volume_kind: Some("disk".into()),
                storage_class: Some("local".into()),
                owner_id: Some("user-clone-owner".into()),
                export_ref: None,
                desired_generation: Generation::new(1),
                desired_status: None,
                requested_by: Some("test-user".into()),
                updated_by: None,
                attached_vm_id: None,
                attachment_mode: None,
                device_name: None,
                read_only: false,
                resize_to_bytes: None,
                snapshot_op: None,
                snapshot_name: None,
                clone_source_volume_id: None,
                image_type: None,
                migratable: None,
                requested_unix_ms: 1000,
            },
            None,
        )
        .await
        .unwrap();
}

/// The #384 clone race, pinned at the lifecycle tier: two concurrent
/// `clone_volume` calls with the SAME caller-supplied target id (the BFF
/// shape: empty `operation_id`, fresh generations — distinct idempotency
/// keys, so both journal operations). Both pass the accept-time
/// pre-check before either commits; the strict insert inside the store's
/// `BEGIN IMMEDIATE` transaction must fail the loser closed with
/// `Conflict` (gRPC ALREADY_EXISTS / HTTP 409 through the BFF's
/// `map_ack`) instead of last-writer-wins overwriting the winner's row
/// and leaving two live conflicting operations on one target.
#[tokio::test]
async fn clone_volume_concurrent_same_target_yields_conflict_for_loser() {
    let (_dir, service, pool) = clone_race_test_service().await;
    seed_clone_source(&pool, "vol-src-1", 10_737_418_240).await;

    // Deterministic gate: hold the RESERVED lock so BOTH clones pass
    // their accept-time pre-checks (WAL readers never block) and
    // suspend at their first write — the operation journal INSERT —
    // inside the #384 race window, before either can materialize the
    // target. Releasing the gate lets both proceed; the strict insert
    // must then fail exactly one of them closed.
    let mut gate = pool.begin_with("BEGIN IMMEDIATE;").await.unwrap();
    sqlx::query("UPDATE nodes SET display_name = display_name WHERE node_id = 'node-clone-1'")
        .execute(&mut *gate)
        .await
        .unwrap();

    // Distinct desired_state_version => distinct idempotency keys, the
    // same shape two concurrent BFF requests produce.
    let a = {
        let service = service.clone();
        tokio::spawn(async move {
            service
                .clone_volume(
                    clone_request("node-clone-1", "vol-src-1", "vol-dst-1"),
                    None,
                )
                .await
        })
    };
    let mut loser_request = clone_request("node-clone-1", "vol-src-1", "vol-dst-1");
    if let Some(meta) = loser_request.meta.as_mut() {
        meta.desired_state_version = "2".into();
    }
    let b = {
        let service = service.clone();
        tokio::spawn(async move { service.clone_volume(loser_request, None).await })
    };

    // Both pre-checks have now passed (both tasks are parked on the
    // journal write); open the window.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    gate.commit().await.unwrap();

    let results = vec![a.await.unwrap(), b.await.unwrap()];
    let winners = results.iter().filter(|r| r.is_ok()).count();
    assert_eq!(winners, 1, "exactly one clone must be accepted");
    for result in &results {
        match result {
            Ok(_) => {}
            // The race loser: NOT the pre-check's InvalidArgument (400) —
            // its request was well-formed and passed the pre-check; the
            // target appeared at persist time. Conflict is the honest
            // class (409 at the BFF tier).
            Err(ControlPlaneServiceError::Conflict(msg)) => {
                assert!(msg.contains("vol-dst-1"), "got: {msg}");
            }
            other => panic!("race loser must be a Conflict, got {other:?}"),
        }
    }

    // Exactly one target row, carrying the winner's (the source's) shape.
    let (count, capacity): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), MAX(capacity_bytes) FROM volumes WHERE volume_id = 'vol-dst-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 1, "no duplicate target row");
    assert_eq!(capacity, 10_737_418_240);

    // Both operations journaled (both passed the pre-check), but the
    // loser is Failed — no second live operation on the target.
    let statuses: Vec<(String, String)> = sqlx::query_as(
        "SELECT status, COALESCE(error_code, '') FROM operations WHERE operation_type = 'CloneVolume'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(statuses.len(), 2, "both racing clones journal operations");
    assert!(
        statuses.iter().any(|(s, _)| s == "Accepted"),
        "the winner must be Accepted: {statuses:?}"
    );
    assert!(
        statuses
            .iter()
            .any(|(s, code)| s == "Failed" && code == "INTENT_PERSISTENCE_FAILED"),
        "the loser must be Failed with the intent-persist error: {statuses:?}"
    );
}

/// #384 idempotent replay: a direct gRPC caller repeating
/// `meta.operation_id` re-runs the intent persist. The strict insert
/// must treat its own earlier materialization as an idempotent success
/// (same operation id, no Conflict, no duplicate row, no second write) —
/// only a racing DIFFERENT request gets the Conflict.
#[tokio::test]
async fn clone_volume_replayed_operation_id_is_idempotent() {
    let (service, pool) = clone_test_service().await;
    seed_clone_source(&pool, "vol-src-1", 10_737_418_240).await;

    let mut request = clone_request("node-clone-1", "vol-src-1", "vol-dst-1");
    if let Some(meta) = request.meta.as_mut() {
        meta.operation_id = "replay-op-384".into();
    }

    let first = service.clone_volume(request.clone(), None).await.unwrap();
    let first_result = first.result.expect("ack must carry result meta");
    assert_eq!(first_result.status, "OK");

    let (updated_at, requested_at): (String, String) = sqlx::query_as(
        "SELECT v.updated_at, vds.requested_at FROM volumes v \
         JOIN volume_desired_state vds ON v.volume_id = vds.volume_id \
         WHERE v.volume_id = 'vol-dst-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    // The replay: same meta.operation_id, byte-for-byte.
    let second = service.clone_volume(request, None).await.unwrap();
    let second_result = second.result.expect("ack must carry result meta");
    assert_eq!(second_result.status, "OK", "replay must not Conflict");
    assert_eq!(
        second_result.operation_id, first_result.operation_id,
        "the replay must ack the SAME operation"
    );

    // One operation, one target row, nothing rewritten.
    let op_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE operation_type = 'CloneVolume'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(op_count, 1, "replay must not journal a second operation");
    assert_eq!(
        operation_replay_fields(&pool, "replay-op-384").await,
        (
            "CloneVolume".to_string(),
            Some("vol-dst-1".to_string()),
            Some("source=vol-src-1".to_string()),
            "Accepted".to_string()
        ),
        "a same-type/same-resource replay must stay idempotent and keep its journal fields"
    );

    let (row_count, updated_at_2, requested_at_2): (i64, String, String) = sqlx::query_as(
        "SELECT COUNT(*), MAX(v.updated_at), MAX(vds.requested_at) FROM volumes v \
         JOIN volume_desired_state vds ON v.volume_id = vds.volume_id \
         WHERE v.volume_id = 'vol-dst-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row_count, 1, "replay must not duplicate the target row");
    assert_eq!(updated_at, updated_at_2, "replay must not rewrite volumes");
    assert_eq!(
        requested_at, requested_at_2,
        "replay must not rewrite the VDS intent row"
    );
}

/// #979: a deterministic clone refusal discards the materialized target, so
/// the same target id (with a newer desired-state version, i.e. a fresh
/// operation) passes the existing-target pre-check and is accepted again.
#[tokio::test]
async fn clone_volume_same_target_id_retries_after_a_refused_clone() {
    let (service, pool) = clone_test_service().await;
    seed_clone_source(&pool, "vol-src-1", 10_737_418_240).await;

    let first = service
        .clone_volume(
            clone_request("node-clone-1", "vol-src-1", "vol-dst-1"),
            None,
        )
        .await
        .unwrap()
        .result
        .expect("ack must carry result meta");
    assert_eq!(first.status, "OK");

    record_one_dispatch(&pool, &first.operation_id).await;
    let completion = OperationRepository::new(pool.clone())
        .complete_clone_refusal_and_discard_target(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new(first.operation_id.clone()).unwrap(),
                status: OperationStatus::Failed,
                error_code: Some("RESOURCE_EXHAUSTED".into()),
                error_message: Some("clone refused before publish".into()),
                observed_generation: None,
                updated_by: Some("orchestrator".into()),
                updated_unix_ms: 2000,
            },
            &CloneTargetDiscard {
                volume_id: "vol-dst-1",
                source_volume_id: "vol-src-1",
                desired_generation: 1,
            },
        )
        .await
        .unwrap();
    assert!(completion.status_applied);
    assert!(completion.target_discarded);

    let target: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-dst-1'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(target, 0, "the refused target row must be gone");

    let mut retry = clone_request("node-clone-1", "vol-src-1", "vol-dst-1");
    retry
        .meta
        .as_mut()
        .expect("clone request meta")
        .desired_state_version = "2".into();
    let retried = service
        .clone_volume(retry, None)
        .await
        .expect("the discarded id must be reusable")
        .result
        .expect("ack must carry result meta");
    assert_eq!(retried.status, "OK");

    let (rows, generation): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), MAX(desired_generation) FROM volume_desired_state \
         WHERE volume_id = 'vol-dst-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(rows, 1, "the retry must materialize the target");
    assert_eq!(generation, 2, "the retry carries the newer generation");
}

/// #979: replaying the same refused clone (same generation, so the same
/// idempotency key) re-materializes the discarded target and re-accepts the
/// operation instead of failing the target pre-check.
#[tokio::test]
async fn clone_volume_replay_of_a_refused_clone_rematerializes_and_reaccepts() {
    let (service, pool) = clone_test_service().await;
    seed_clone_source(&pool, "vol-src-1", 10_737_418_240).await;

    let request = clone_request("node-clone-1", "vol-src-1", "vol-dst-1");
    let first = service
        .clone_volume(request.clone(), None)
        .await
        .unwrap()
        .result
        .expect("ack must carry result meta");

    record_one_dispatch(&pool, &first.operation_id).await;
    OperationRepository::new(pool.clone())
        .complete_clone_refusal_and_discard_target(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new(first.operation_id.clone()).unwrap(),
                status: OperationStatus::Failed,
                error_code: Some("RESOURCE_EXHAUSTED".into()),
                error_message: Some("clone refused before publish".into()),
                observed_generation: None,
                updated_by: Some("orchestrator".into()),
                updated_unix_ms: 2000,
            },
            &CloneTargetDiscard {
                volume_id: "vol-dst-1",
                source_volume_id: "vol-src-1",
                desired_generation: 1,
            },
        )
        .await
        .unwrap();

    let replay = service
        .clone_volume(request, None)
        .await
        .unwrap()
        .result
        .expect("ack must carry result meta");
    assert_eq!(replay.status, "OK");
    assert_eq!(
        replay.operation_id, first.operation_id,
        "the same request must replay the same operation"
    );

    let (rows, generation, clone_source): (i64, i64, Option<String>) = sqlx::query_as(
        "SELECT COUNT(*), MAX(desired_generation), MAX(clone_source_volume_id) \
         FROM volume_desired_state WHERE volume_id = 'vol-dst-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(rows, 1, "the replay must re-materialize the target");
    assert_eq!(generation, 1);
    assert_eq!(clone_source.as_deref(), Some("vol-src-1"));

    let status: String = sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
        .bind(&first.operation_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "Accepted", "the replay must re-arm the operation");
}

/// #979 finding 2: a replay may only adopt a target its OWN operation
/// materialized. After X is refused and discarded, a different operation Y
/// can materialize the same source -> target at the same generation; X's
/// replay must fail closed rather than adopt Y's row (which it would later
/// be entitled to discard).
#[tokio::test]
async fn clone_volume_replay_does_not_adopt_another_operations_target() {
    let (service, pool) = clone_test_service().await;
    seed_clone_source(&pool, "vol-src-1", 10_737_418_240).await;

    let mut request_x = clone_request("node-clone-1", "vol-src-1", "vol-dst-1");
    request_x
        .meta
        .as_mut()
        .expect("clone request meta")
        .operation_id = "client-op-x".into();
    let first = service
        .clone_volume(request_x.clone(), None)
        .await
        .unwrap()
        .result
        .expect("ack must carry result meta");
    assert_eq!(first.status, "OK");

    record_one_dispatch(&pool, &first.operation_id).await;
    let discarded = OperationRepository::new(pool.clone())
        .complete_clone_refusal_and_discard_target(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new(first.operation_id.clone()).unwrap(),
                status: OperationStatus::Failed,
                error_code: Some("RESOURCE_EXHAUSTED".into()),
                error_message: Some("clone refused before publish".into()),
                observed_generation: None,
                updated_by: Some("orchestrator".into()),
                updated_unix_ms: 2000,
            },
            &CloneTargetDiscard {
                volume_id: "vol-dst-1",
                source_volume_id: "vol-src-1",
                desired_generation: 1,
            },
        )
        .await
        .unwrap();
    assert!(discarded.target_discarded);

    let mut request_y = clone_request("node-clone-1", "vol-src-1", "vol-dst-1");
    request_y
        .meta
        .as_mut()
        .expect("clone request meta")
        .operation_id = "client-op-y".into();
    let second = service
        .clone_volume(request_y, None)
        .await
        .unwrap()
        .result
        .expect("ack must carry result meta");
    assert_eq!(second.status, "OK");
    assert_ne!(
        second.operation_id, first.operation_id,
        "Y must be a distinct operation"
    );

    let owner: Option<String> = sqlx::query_scalar(
        "SELECT clone_operation_id FROM volume_desired_state WHERE volume_id = 'vol-dst-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(owner.as_deref(), Some(second.operation_id.as_str()));

    match service.clone_volume(request_x, None).await {
        Err(ControlPlaneServiceError::Conflict(message)) => assert!(
            message.contains("not owned by this operation"),
            "the replay refusal must name ownership: {message}"
        ),
        other => panic!(
            "expected an ownership Conflict, got {:?}",
            other.map(|ack| ack.result).map_err(|e| e.to_string())
        ),
    }

    let (rows, owner): (i64, Option<String>) = sqlx::query_as(
        "SELECT COUNT(*), MAX(clone_operation_id) FROM volume_desired_state \
         WHERE volume_id = 'vol-dst-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(rows, 1, "Y's target must survive X's replay");
    assert_eq!(
        owner.as_deref(),
        Some(second.operation_id.as_str()),
        "Y must still own the target"
    );
}

/// E04 live-leg regression: a row created before the payload fix has NULL in
/// `operations.correlation_id`. A same-key replay returns that row, so the
/// accept must backfill the dispatch payload instead of dispatching the empty
/// value again. (A non-NULL stale value is not overwritten: a caller-supplied
/// operation id could be replayed with a different request, and redirecting
/// it would be worse — see `backfill_dispatch_payload`.)
#[tokio::test]
async fn clone_volume_replay_backfills_a_null_dispatch_payload() {
    let (service, pool) = clone_test_service().await;
    seed_clone_source(&pool, "vol-src-1", 10_737_418_240).await;

    let mut request = clone_request("node-clone-1", "vol-src-1", "vol-dst-1");
    if let Some(meta) = request.meta.as_mut() {
        meta.operation_id = "replay-backfill-934".into();
    }

    service.clone_volume(request.clone(), None).await.unwrap();
    // Simulate the pre-fix row: the payload never reached the column.
    sqlx::query("UPDATE operations SET correlation_id = NULL WHERE operation_type = 'CloneVolume'")
        .execute(&pool)
        .await
        .unwrap();

    let replay = service.clone_volume(request, None).await.unwrap();
    assert_eq!(replay.result.expect("ack result").status, "OK");

    let correlation: Option<String> = sqlx::query_scalar(
        "SELECT correlation_id FROM operations WHERE operation_type = 'CloneVolume'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        correlation.as_deref(),
        Some("source=vol-src-1"),
        "a same-key replay must backfill the dispatch payload before dispatch"
    );
}

/// #935: `meta.operation_id` is the only caller-controlled correlation value.
/// On a fresh accept the dispatch payload override wins for
/// `correlation_id` and the `OperationStarted` event, while the caller id
/// remains the idempotency key. A replay of a pre-fix-style row — whose
/// `correlation_id` is that caller id — must not overwrite the non-NULL value,
/// because a same-key replay can carry a different request.
#[tokio::test]
async fn reboot_replay_does_not_overwrite_a_caller_supplied_dispatch_payload() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-reboot-keep', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-reboot-keep', 'node-reboot-keep', 'vm-reboot-keep')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let service = LifecycleServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
    );

    let request = proto::RebootVmRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "caller-op-reboot-935".into(),
            requested_by: "test".into(),
            target_node_id: "node-reboot-keep".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-reboot-keep".into(),
        vm_id: "vm-reboot-keep".into(),
        force: true,
    };

    service
        .reboot_vm(request.clone(), None)
        .await
        .expect("first accept");

    let (correlation, idempotency_key): (Option<String>, String) = sqlx::query_as(
        "SELECT correlation_id, idempotency_key FROM operations \
         WHERE operation_type = 'RebootVm'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        correlation.as_deref(),
        Some("force=true"),
        "the accept-time payload overrides meta.operation_id for the dispatch column"
    );
    assert_eq!(
        idempotency_key, "request:caller-op-reboot-935",
        "the caller id remains the idempotency key"
    );
    let operation_id: String =
        sqlx::query_scalar("SELECT operation_id FROM operations WHERE operation_type = 'RebootVm'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let event_correlation: Option<String> = sqlx::query_scalar(
        "SELECT correlation_id FROM events \
         WHERE operation_id = ? AND event_type = 'OperationStarted'",
    )
    .bind(&operation_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        event_correlation.as_deref(),
        Some("force=true"),
        "the accept-time payload override also wins for the started event"
    );

    // Model the pre-fix row: with a caller-supplied `meta.operation_id` the
    // old accept wrote that id to `correlation_id` (there was no payload
    // override), while the key stayed `request:<id>`.
    sqlx::query(
        "UPDATE operations SET correlation_id = 'caller-op-reboot-935' \
         WHERE operation_type = 'RebootVm'",
    )
    .execute(&pool)
    .await
    .unwrap();

    let replay = service
        .reboot_vm(request, None)
        .await
        .expect("replay accept");
    assert_eq!(replay.result.expect("ack result").status, "OK");

    let (correlation, idempotency_key): (Option<String>, String) = sqlx::query_as(
        "SELECT correlation_id, idempotency_key FROM operations \
         WHERE operation_type = 'RebootVm'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        correlation.as_deref(),
        Some("caller-op-reboot-935"),
        "a replay must not overwrite the pre-fix row's non-NULL caller value"
    );
    assert_eq!(
        idempotency_key, "request:caller-op-reboot-935",
        "the caller id remains the idempotency key across a replay"
    );
    let latest_event_correlation: Option<String> = sqlx::query_scalar(
        "SELECT correlation_id FROM events WHERE operation_id = ? \
         ORDER BY rowid DESC LIMIT 1",
    )
    .bind(&operation_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        latest_event_correlation.as_deref(),
        Some("force=true"),
        "the replay's started event carries the payload override, not the caller id"
    );
}

/// #706 review: a clone replay that finds the target absent (a crash between
/// the operation journal INSERT and the target transaction) materializes the
/// target and commits the request's outbox row with it, so the ticket is
/// marked committed. A subsequent pure no-op replay writes nothing and must
/// leave its ticket uncommitted for the direct path.
#[tokio::test]
async fn clone_volume_crash_replay_couples_evidence_only_when_it_writes() {
    use crate::audit_coupling::AdoptedAudit;
    use chv_controlplane_store::{AuditLogInsert, AuditOutboxInsert};
    use std::sync::atomic::AtomicBool;

    let (service, pool) = clone_test_service().await;
    seed_clone_source(&pool, "vol-src-1", 10_737_418_240).await;

    let mut request = clone_request("node-clone-1", "vol-src-1", "vol-dst-1");
    if let Some(meta) = request.meta.as_mut() {
        meta.operation_id = "replay-crash-op-706".into();
    }

    // First attempt journals the operation and materializes the target.
    service.clone_volume(request.clone(), None).await.unwrap();
    // Simulate the crash window: the journal row survives, the target
    // transaction does not.
    sqlx::query("DELETE FROM volume_desired_state WHERE volume_id = 'vol-dst-1'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM volumes WHERE volume_id = 'vol-dst-1'")
        .execute(&pool)
        .await
        .unwrap();

    let audit_insert = |outbox_id: &str, audit_id: &str| AuditOutboxInsert {
        outbox_id: outbox_id.into(),
        audit_id: audit_id.into(),
        payload: AuditLogInsert {
            occurred_at_ms: chv_common::now_unix_ms(),
            actor_id: "node-clone-1".into(),
            actor_username: "node-clone-1".into(),
            actor_role: "node".into(),
            action: "CloneVolume".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.LifecycleService/CloneVolume".into(),
            resource_kind: Some("volume".into()),
            resource_id: Some("vol-dst-1".into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: Some("replay-crash-op-706".into()),
            source_ip: None,
            metadata: r#"{"transport":"grpc","auth_source":"mtls"}"#.into(),
        },
        created_at_ms: chv_common::now_unix_ms(),
    };

    let crash_insert = audit_insert("ob-clone-crash", "audit-clone-crash");
    let committed = AtomicBool::new(false);
    let audit = AdoptedAudit::new(&crash_insert, &committed);
    service
        .clone_volume(request.clone(), Some(&audit))
        .await
        .expect("the crash replay materializes the target");
    assert!(
        committed.load(std::sync::atomic::Ordering::SeqCst),
        "a replay that wrote the target must mark its evidence committed"
    );

    let target_exists: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-dst-1'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(target_exists, 1, "the crash replay restores the target row");
    let outbox: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        outbox, 1,
        "the materialization and evidence commit together"
    );

    // A pure no-op replay takes the same branch but writes nothing.
    let noop_insert = audit_insert("ob-clone-noop", "audit-clone-noop");
    let noop_committed = AtomicBool::new(false);
    let noop_audit = AdoptedAudit::new(&noop_insert, &noop_committed);
    service
        .clone_volume(request, Some(&noop_audit))
        .await
        .expect("the pure replay is an idempotent success");
    assert!(
        !noop_committed.load(std::sync::atomic::Ordering::SeqCst),
        "a no-op replay must leave the ticket for the direct path"
    );
    let outbox: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox, 1, "a no-op replay enqueues no second row");
}

// ── #378: accept-time rejection of the volume snapshot family on
//    core-managed nodes ─────────────────────────────────────────────────
//
// The agent's fail-closed dispatch (Unimplemented on every volume
// snapshot-family RPC in core-managed mode) is the enforcement; these
// tests pin the accept-time UX layer: the CP lifecycle rejects with
// InvalidArgument BEFORE journaling (no operations row, no
// volume_desired_state intent, no clone target volume row), fails OPEN
// on unknown/NULL mode, and leaves legacy nodes byte-for-byte unchanged.

async fn snapshot_family_test_service(
) -> (crate::lifecycle::LifecycleServiceImplementation, StorePool) {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let service = crate::lifecycle::LifecycleServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
    );
    (service, pool)
}

/// Seed a node plus an inventory row carrying `mode` (`None` = the
/// column is NULL — never reported; there is no inventory row only when
/// the node is seeded with [`seed_node_without_inventory`]).
async fn seed_node_with_authority_mode(pool: &StorePool, node_id: &str, mode: Option<&str>) {
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'host', 'host')")
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO node_inventory (node_id, architecture, cpu_count, memory_bytes, authority_mode) \
         VALUES (?, 'x86_64', 1, 1024, ?)",
    )
    .bind(node_id)
    .bind(mode)
    .execute(pool)
    .await
    .unwrap();
}

/// A node that exists but has never reported inventory at all — the
/// fail-open edge for pre-#378 agents.
async fn seed_node_without_inventory(pool: &StorePool, node_id: &str) {
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'host', 'host')")
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
}

async fn seed_volume_on_node(pool: &StorePool, volume_id: &str, node_id: &str) {
    seed_volume(pool, volume_id, Some(node_id)).await;
}

/// A `volumes` row with a NULL `node_id` (the column is `ON DELETE SET
/// NULL`) — the volume's owning node is unknown, so the accept-time mode
/// check must fail open (#495: the helper resolves `volumes.node_id` and
/// never falls back to the request's node).
async fn seed_volume_without_node(pool: &StorePool, volume_id: &str) {
    seed_volume(pool, volume_id, None).await;
}

async fn seed_volume(pool: &StorePool, volume_id: &str, node_id: Option<&str>) {
    DesiredStateRepository::new(pool.clone())
        .upsert_volume(
            &VolumeDesiredStateInput {
                volume_id: ResourceId::new(volume_id).unwrap(),
                node_id: node_id.map(|n| NodeId::new(n).unwrap()),
                display_name: volume_id.into(),
                capacity_bytes: 1024,
                volume_kind: None,
                storage_class: None,
                owner_id: None,
                export_ref: None,
                desired_generation: Generation::new(1),
                desired_status: None,
                requested_by: None,
                updated_by: None,
                attached_vm_id: None,
                attachment_mode: None,
                device_name: None,
                read_only: false,
                resize_to_bytes: None,
                snapshot_op: None,
                snapshot_name: None,
                clone_source_volume_id: None,
                image_type: None,
                migratable: None,
                requested_unix_ms: 1000,
            },
            None,
        )
        .await
        .unwrap();
}

fn snapshot_family_meta(node: &str) -> proto::RequestMeta {
    proto::RequestMeta {
        operation_id: "".into(),
        requested_by: "test-user".into(),
        target_node_id: node.into(),
        desired_state_version: "1".into(),
        request_unix_ms: 1000,
    }
}

fn snapshot_request(node: &str, volume: &str) -> proto::SnapshotVolumeRequest {
    proto::SnapshotVolumeRequest {
        meta: Some(snapshot_family_meta(node)),
        node_id: node.into(),
        volume_id: volume.into(),
        snapshot_name: "snap-1".into(),
    }
}

fn restore_request(node: &str, volume: &str) -> proto::RestoreVolumeRequest {
    proto::RestoreVolumeRequest {
        meta: Some(snapshot_family_meta(node)),
        node_id: node.into(),
        volume_id: volume.into(),
        snapshot_name: "snap-1".into(),
        expected_generation: 0,
        backend_class: String::new(),
        volume_spec_json: Vec::new(),
        owner_id: String::new(),
        volume_kind: String::new(),
    }
}

fn delete_snapshot_request(node: &str, volume: &str) -> proto::DeleteVolumeSnapshotRequest {
    proto::DeleteVolumeSnapshotRequest {
        meta: Some(snapshot_family_meta(node)),
        node_id: node.into(),
        volume_id: volume.into(),
        snapshot_name: "snap-1".into(),
        expected_generation: 1,
        backend_class: String::new(),
        volume_spec_json: Vec::new(),
        owner_id: String::new(),
        volume_kind: String::new(),
    }
}

type SnapshotProbeCall = (String, String, String, String);
type SnapshotProbeCalls = Arc<std::sync::Mutex<Vec<SnapshotProbeCall>>>;

/// Deterministic Core accept-time snapshot probe. Tests can prove absence or
/// simulate an unavailable observation without standing up an agent.
#[derive(Clone)]
struct FixedSnapshotExistenceProbe {
    reply: Arc<std::sync::Mutex<Result<bool, ()>>>,
    calls: SnapshotProbeCalls,
}

impl FixedSnapshotExistenceProbe {
    fn new(reply: Result<bool, ()>) -> Arc<Self> {
        Arc::new(Self {
            reply: Arc::new(std::sync::Mutex::new(reply)),
            calls: Arc::new(std::sync::Mutex::new(Vec::new())),
        })
    }

    fn calls(&self) -> Vec<SnapshotProbeCall> {
        self.calls.lock().unwrap().clone()
    }

    fn set_reply(&self, reply: Result<bool, ()>) {
        *self.reply.lock().unwrap() = reply;
    }
}

#[async_trait::async_trait]
impl crate::lifecycle::SnapshotExistenceProbe for FixedSnapshotExistenceProbe {
    async fn snapshot_exists(
        &self,
        node_id: &str,
        volume_id: &str,
        snapshot_name: &str,
        operation_id: &str,
    ) -> Result<bool, ControlPlaneServiceError> {
        self.calls.lock().unwrap().push((
            node_id.to_string(),
            volume_id.to_string(),
            snapshot_name.to_string(),
            operation_id.to_string(),
        ));
        match *self.reply.lock().unwrap() {
            Ok(exists) => Ok(exists),
            Err(()) => Err(ControlPlaneServiceError::NodeUnavailable(
                "test snapshot probe unavailable".into(),
            )),
        }
    }
}

async fn core_snapshot_delete_test_service(
    probe: Arc<dyn crate::lifecycle::SnapshotExistenceProbe>,
) -> (crate::lifecycle::LifecycleServiceImplementation, StorePool) {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let service = crate::lifecycle::LifecycleServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
    )
    .with_snapshot_existence_probe(probe);
    (service, pool)
}

/// Make a detached Core-managed volume with complete durable provenance.
async fn seed_core_snapshot_delete_volume(pool: &StorePool, volume_id: &str, node_id: &str) {
    seed_volume_on_node(pool, volume_id, node_id).await;
    sqlx::query(
        "UPDATE volumes SET volume_kind = 'data', storage_class = 'local', \
         owner_id = 'owner-1', export_ref = NULL WHERE volume_id = ?",
    )
    .bind(volume_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE volume_desired_state SET attached_vm_id = NULL, desired_generation = 1 \
         WHERE volume_id = ?",
    )
    .bind(volume_id)
    .execute(pool)
    .await
    .unwrap();
}

/// Row 3: the Core restore qualification shares the same complete durable
/// standalone-volume provenance as Core snapshot delete (detached local raw
/// `data`, safe owner, no export provenance, generation 1).
async fn seed_core_restore_volume(pool: &StorePool, volume_id: &str, node_id: &str) {
    seed_core_snapshot_delete_volume(pool, volume_id, node_id).await;
}

fn core_restore_request(
    node: &str,
    volume: &str,
    expected_generation: u64,
) -> proto::RestoreVolumeRequest {
    let mut request = restore_request(node, volume);
    request.expected_generation = expected_generation;
    request
}

async fn seed_live_volume_lease(pool: &StorePool, volume_id: &str, node_id: &str) {
    VolumeLeaseRepository::new(pool.clone())
        .acquire(
            &ResourceId::new(volume_id).unwrap(),
            &NodeId::new(node_id).unwrap(),
            "op-lease-holder",
            LeasePurpose::Write,
            chv_common::now_unix_ms(),
        )
        .await
        .expect("seed live volume lease");
}

/// Simulate the durable outcome of a successful Core dispatch. The operation
/// is terminal and the accept-time snapshot marker has been cleared by the
/// normal terminal-observation path.
async fn mark_core_snapshot_delete_succeeded(
    pool: &StorePool,
    operation_id: &str,
    volume_id: &str,
) {
    sqlx::query(
        "UPDATE operations SET status = 'Succeeded', error_code = NULL, \
         error_message = NULL WHERE operation_id = ?",
    )
    .bind(operation_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE volume_desired_state SET snapshot_op = NULL, snapshot_name = NULL, \
         snapshot_operation_id = NULL WHERE volume_id = ?",
    )
    .bind(volume_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn operation_count(pool: &StorePool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn operation_event_count(pool: &StorePool, operation_id: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE operation_id = ?")
        .bind(operation_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Assert the rejection journaled NOTHING: no operation row of any type
/// and no `volume_desired_state` snapshot intent for the volume. The
/// volume's own rows may pre-exist (the #495 volume-node resolution
/// needs a seeded `volumes` row) — what must not appear is an operation
/// or a `snapshot_op` intent written onto them.
async fn assert_nothing_journaled(pool: &StorePool, volume_id: &str) {
    let ops: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(ops, 0, "a rejected request must not journal an operation");
    let intent: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM volume_desired_state WHERE volume_id = ? AND snapshot_op IS NOT NULL",
    )
    .bind(volume_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        intent, 0,
        "a rejected request must not write a volume_desired_state intent"
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SnapshotFamilyRpc {
    Snapshot,
    Restore,
    Delete,
}

impl SnapshotFamilyRpc {
    fn operation_type(self) -> &'static str {
        match self {
            Self::Snapshot => "SnapshotVolume",
            Self::Restore => "RestoreVolume",
            Self::Delete => "DeleteVolumeSnapshot",
        }
    }

    fn snapshot_op(self) -> &'static str {
        match self {
            Self::Snapshot => "create",
            Self::Restore => "restore",
            Self::Delete => "delete",
        }
    }
}

async fn call_snapshot_family(
    service: &crate::lifecycle::LifecycleServiceImplementation,
    rpc: SnapshotFamilyRpc,
    node: &str,
    volume: &str,
    snapshot_name: &str,
    operation_key: &str,
) -> Result<proto::AckResponse, ControlPlaneServiceError> {
    let meta = |request_meta: &mut Option<proto::RequestMeta>| {
        request_meta.as_mut().unwrap().operation_id = operation_key.into();
    };
    match rpc {
        SnapshotFamilyRpc::Snapshot => {
            let mut request = snapshot_request(node, volume);
            request.snapshot_name = snapshot_name.into();
            meta(&mut request.meta);
            service.snapshot_volume(request, None).await
        }
        SnapshotFamilyRpc::Restore => {
            let mut request = restore_request(node, volume);
            request.snapshot_name = snapshot_name.into();
            meta(&mut request.meta);
            service.restore_volume(request, None).await
        }
        SnapshotFamilyRpc::Delete => {
            let mut request = delete_snapshot_request(node, volume);
            request.snapshot_name = snapshot_name.into();
            meta(&mut request.meta);
            service.delete_volume_snapshot(request, None).await
        }
    }
}

async fn snapshot_marker_columns(
    pool: &StorePool,
    volume_id: &str,
) -> (Option<String>, Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT snapshot_op, snapshot_name, snapshot_operation_id \
         FROM volume_desired_state WHERE volume_id = ?1",
    )
    .bind(volume_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn operation_id_for_request_key(pool: &StorePool, request_key: &str) -> String {
    sqlx::query_scalar("SELECT operation_id FROM operations WHERE idempotency_key = ?1")
        .bind(format!("request:{request_key}"))
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn operation_row_count_for_request_key(pool: &StorePool, request_key: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE idempotency_key = ?1")
        .bind(format!("request:{request_key}"))
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Assert the replay was refused, and that the message proves *this* replay
/// guard refused it (naming the journaled type/volume/name) rather than a
/// #996 per-volume owner conflict that could return the same error code.
fn assert_replay_conflict(
    result: Result<proto::AckResponse, ControlPlaneServiceError>,
    context: &str,
    expected: &[&str],
) {
    match result {
        Err(ControlPlaneServiceError::Conflict(message)) => {
            assert!(
                !message.is_empty(),
                "{context}: the conflict must explain why the replay was refused"
            );
            for needle in expected {
                assert!(
                    message.contains(needle),
                    "{context}: the conflict must identify the replay mismatch ({needle:?}), \
                     got: {message}"
                );
            }
        }
        other => panic!("{context}: expected Conflict, got {other:?}"),
    }
}

/// `(operation_type, resource_id, correlation_id, status)` for the operation
/// journaled under a caller-supplied request key.
async fn operation_replay_fields(
    pool: &StorePool,
    request_key: &str,
) -> (String, Option<String>, Option<String>, String) {
    sqlx::query_as(
        "SELECT operation_type, resource_id, correlation_id, status \
         FROM operations WHERE idempotency_key = ?1",
    )
    .bind(format!("request:{request_key}"))
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn clear_snapshot_marker(
    pool: &StorePool,
    rpc: SnapshotFamilyRpc,
    operation_id: &str,
    volume_id: &str,
    snapshot_name: &str,
) {
    let completion = OperationRepository::new(pool.clone())
        .complete_terminal_and_clear_snapshot_intent(
            &OperationStatusUpdateInput {
                operation_id: chv_controlplane_types::domain::OperationId::new(operation_id)
                    .unwrap(),
                status: chv_controlplane_types::domain::OperationStatus::Succeeded,
                error_code: None,
                error_message: None,
                observed_generation: None,
                updated_by: Some("test".into()),
                updated_unix_ms: 2000,
            },
            rpc.operation_type(),
            volume_id,
            Some(snapshot_name),
            TerminalStatusGuard::ActiveOnly,
            None,
        )
        .await
        .expect("terminal completion");
    assert!(completion.status_applied);
    assert_eq!(completion.snapshot_intent, SnapshotIntentClear::Cleared);
}

/// #947 round 3: the accept persists the raw name into both the dispatch
/// payload and the marker, while dispatch/terminal clear canonicalise it. A
/// padded or `snapshot_name=`-prefixed request would execute as the canonical
/// name but never match the raw marker, stranding `snapshot_op`. Reject it
/// before journaling anything for all three volume-snapshot accepts.
#[tokio::test]
async fn snapshot_family_rejects_non_canonical_snapshot_names_before_journaling() {
    for name in [" foo ", "snapshot_name=foo", "snapshot_name=", " ", ""] {
        for rpc in [
            SnapshotFamilyRpc::Snapshot,
            SnapshotFamilyRpc::Restore,
            SnapshotFamilyRpc::Delete,
        ] {
            let (service, pool) = snapshot_family_test_service().await;
            seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
            seed_volume_on_node(&pool, "vol-leg-1", "node-leg").await;

            let result = match rpc {
                SnapshotFamilyRpc::Snapshot => {
                    let mut request = snapshot_request("node-leg", "vol-leg-1");
                    request.snapshot_name = name.into();
                    service.snapshot_volume(request, None).await
                }
                SnapshotFamilyRpc::Restore => {
                    let mut request = restore_request("node-leg", "vol-leg-1");
                    request.snapshot_name = name.into();
                    service.restore_volume(request, None).await
                }
                SnapshotFamilyRpc::Delete => {
                    let mut request = delete_snapshot_request("node-leg", "vol-leg-1");
                    request.snapshot_name = name.into();
                    service.delete_volume_snapshot(request, None).await
                }
            };
            match result {
                Err(ControlPlaneServiceError::InvalidArgument(msg)) => {
                    assert!(
                        msg.contains("snapshot_name"),
                        "{rpc:?} with {name:?} must name the offending field, got: {msg}"
                    );
                }
                other => {
                    panic!("expected INVALID_ARGUMENT for {rpc:?} with {name:?}, got {other:?}")
                }
            }
            assert_nothing_journaled(&pool, "vol-leg-1").await;
        }
    }
}

/// #947 round 3: a canonical name still accepts, and the raw values the
/// accept persisted (dispatch payload + marker) are identical, so the
/// terminal clear's name fence matches and removes the marker.
#[tokio::test]
async fn canonical_snapshot_name_accepts_and_clears_its_marker_at_terminal() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
    seed_volume_on_node(&pool, "vol-leg-1", "node-leg").await;

    let ack = service
        .snapshot_volume(snapshot_request("node-leg", "vol-leg-1"), None)
        .await
        .expect("a canonical snapshot name must accept");
    assert_eq!(ack.result.expect("ack result").status, "OK");

    let (operation_id, correlation): (String, Option<String>) = sqlx::query_as(
        "SELECT operation_id, correlation_id FROM operations \
         WHERE operation_type = 'SnapshotVolume'",
    )
    .fetch_one(&pool)
    .await
    .expect("read the accepted operation");
    assert_eq!(
        correlation.as_deref(),
        Some("snap-1"),
        "the dispatch payload must be the canonical name verbatim"
    );
    let marker: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT snapshot_op, snapshot_name FROM volume_desired_state \
         WHERE volume_id = 'vol-leg-1'",
    )
    .fetch_one(&pool)
    .await
    .expect("read the accepted marker");
    assert_eq!(
        marker,
        (Some("create".to_string()), Some("snap-1".to_string())),
        "the marker must carry the same canonical name as the dispatch payload"
    );
    let dispatched = snapshot_name_from_correlation(correlation.as_deref());
    assert_eq!(
        dispatched,
        Some("snap-1"),
        "dispatch/clear canonicalisation must be a no-op for the accepted name"
    );

    let completion = OperationRepository::new(pool.clone())
        .complete_terminal_and_clear_snapshot_intent(
            &OperationStatusUpdateInput {
                operation_id: chv_controlplane_types::domain::OperationId::new(operation_id)
                    .unwrap(),
                status: chv_controlplane_types::domain::OperationStatus::Succeeded,
                error_code: None,
                error_message: None,
                observed_generation: None,
                updated_by: Some("test".into()),
                updated_unix_ms: 2000,
            },
            "SnapshotVolume",
            "vol-leg-1",
            dispatched,
            TerminalStatusGuard::ActiveOnly,
            None,
        )
        .await
        .expect("terminal completion");
    assert!(completion.status_applied);
    assert_eq!(completion.snapshot_intent, SnapshotIntentClear::Cleared);
    let marker: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT snapshot_op, snapshot_name FROM volume_desired_state \
         WHERE volume_id = 'vol-leg-1'",
    )
    .fetch_one(&pool)
    .await
    .expect("read the cleared marker");
    assert_eq!(
        marker,
        (None, None),
        "the accepted canonical name must clear its own marker"
    );
}

/// A caller-supplied `meta.operation_id` is a type-agnostic `request:<id>`
/// key, so replaying it with a different snapshot name must be refused before
/// any marker write. Otherwise the same-owner arm would rewrite the marker to
/// a name the terminal clear (derived from the original `correlation_id`) can
/// never match, stranding the volume. Covered while the first marker is live
/// and after it has been cleared at terminal.
#[tokio::test]
async fn snapshot_family_replay_with_a_different_snapshot_name_is_refused() {
    for rpc in [
        SnapshotFamilyRpc::Snapshot,
        SnapshotFamilyRpc::Restore,
        SnapshotFamilyRpc::Delete,
    ] {
        // Live marker: the refused replay must not rewrite it.
        let (service, pool) = snapshot_family_test_service().await;
        seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
        seed_volume_on_node(&pool, "vol-leg-1", "node-leg").await;

        call_snapshot_family(
            &service,
            rpc,
            "node-leg",
            "vol-leg-1",
            "snap-a",
            "req-replay-name",
        )
        .await
        .expect("the first accept succeeds");
        let operation_id = operation_id_for_request_key(&pool, "req-replay-name").await;
        let marker = (
            Some(rpc.snapshot_op().to_string()),
            Some("snap-a".to_string()),
            Some(operation_id.clone()),
        );
        assert_eq!(
            snapshot_marker_columns(&pool, "vol-leg-1").await,
            marker,
            "{rpc:?}: the first accept owns the marker"
        );

        assert_replay_conflict(
            call_snapshot_family(
                &service,
                rpc,
                "node-leg",
                "vol-leg-1",
                "snap-b",
                "req-replay-name",
            )
            .await,
            &format!("{rpc:?}: a different snapshot name on the same key"),
            &[rpc.operation_type(), "vol-leg-1", "snap-a", "snap-b"],
        );
        assert_eq!(
            operation_row_count_for_request_key(&pool, "req-replay-name").await,
            1,
            "{rpc:?}: the refused replay must not journal a second operation"
        );
        assert_eq!(
            snapshot_marker_columns(&pool, "vol-leg-1").await,
            marker,
            "{rpc:?}: the refused replay must not rewrite the live marker"
        );
        assert_eq!(
            operation_replay_fields(&pool, "req-replay-name").await,
            (
                rpc.operation_type().to_string(),
                Some("vol-leg-1".to_string()),
                Some("snap-a".to_string()),
                "Accepted".to_string()
            ),
            "{rpc:?}: the refused replay must not redirect the original operation"
        );

        // Cleared marker: the refused replay must not re-stamp it either.
        let (service, pool) = snapshot_family_test_service().await;
        seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
        seed_volume_on_node(&pool, "vol-leg-1", "node-leg").await;

        call_snapshot_family(
            &service,
            rpc,
            "node-leg",
            "vol-leg-1",
            "snap-a",
            "req-replay-name",
        )
        .await
        .expect("the first accept succeeds");
        let operation_id = operation_id_for_request_key(&pool, "req-replay-name").await;
        clear_snapshot_marker(&pool, rpc, &operation_id, "vol-leg-1", "snap-a").await;
        assert_eq!(
            snapshot_marker_columns(&pool, "vol-leg-1").await,
            (None, None, None),
            "{rpc:?}: the terminal clear empties the marker"
        );

        assert_replay_conflict(
            call_snapshot_family(
                &service,
                rpc,
                "node-leg",
                "vol-leg-1",
                "snap-b",
                "req-replay-name",
            )
            .await,
            &format!("{rpc:?}: a different snapshot name after the marker cleared"),
            &[rpc.operation_type(), "vol-leg-1", "snap-a", "snap-b"],
        );
        assert_eq!(
            operation_row_count_for_request_key(&pool, "req-replay-name").await,
            1,
            "{rpc:?}: the refused replay must not journal a second operation"
        );
        assert_eq!(
            snapshot_marker_columns(&pool, "vol-leg-1").await,
            (None, None, None),
            "{rpc:?}: the refused replay must not re-stamp a cleared marker"
        );
        assert_eq!(
            operation_replay_fields(&pool, "req-replay-name").await,
            (
                rpc.operation_type().to_string(),
                Some("vol-leg-1".to_string()),
                Some("snap-a".to_string()),
                "Succeeded".to_string()
            ),
            "{rpc:?}: the terminal outcome and payload stay authoritative"
        );
    }
}

/// The same caller-supplied key replayed through a different snapshot-family
/// RPC must be refused rather than executing the original operation's row
/// under a new operation type.
#[tokio::test]
async fn snapshot_family_replay_as_a_different_rpc_is_refused() {
    let all = [
        SnapshotFamilyRpc::Snapshot,
        SnapshotFamilyRpc::Restore,
        SnapshotFamilyRpc::Delete,
    ];
    for first in all {
        for second in all {
            if first == second {
                continue;
            }
            let (service, pool) = snapshot_family_test_service().await;
            seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
            seed_volume_on_node(&pool, "vol-leg-1", "node-leg").await;

            call_snapshot_family(
                &service,
                first,
                "node-leg",
                "vol-leg-1",
                "snap-a",
                "req-replay-rpc",
            )
            .await
            .expect("the first accept succeeds");
            let operation_id = operation_id_for_request_key(&pool, "req-replay-rpc").await;
            let marker = (
                Some(first.snapshot_op().to_string()),
                Some("snap-a".to_string()),
                Some(operation_id),
            );

            assert_replay_conflict(
                call_snapshot_family(
                    &service,
                    second,
                    "node-leg",
                    "vol-leg-1",
                    "snap-a",
                    "req-replay-rpc",
                )
                .await,
                &format!("{first:?} replayed as {second:?}"),
                &[first.operation_type(), second.operation_type(), "vol-leg-1"],
            );
            assert_eq!(
                operation_row_count_for_request_key(&pool, "req-replay-rpc").await,
                1,
                "{first:?} replayed as {second:?}: the refused replay must not journal a second operation"
            );
            assert_eq!(
                snapshot_marker_columns(&pool, "vol-leg-1").await,
                marker,
                "{first:?} replayed as {second:?}: the marker is untouched"
            );
            assert_eq!(
                operation_replay_fields(&pool, "req-replay-rpc").await,
                (
                    first.operation_type().to_string(),
                    Some("vol-leg-1".to_string()),
                    Some("snap-a".to_string()),
                    "Accepted".to_string()
                ),
                "{first:?} replayed as {second:?}: the original operation is unchanged"
            );
        }
    }
}

/// The same caller-supplied key replayed for a different volume must be
/// refused; it must not write a marker onto the second volume or retarget the
/// original operation.
#[tokio::test]
async fn snapshot_family_replay_on_a_different_volume_is_refused() {
    for rpc in [
        SnapshotFamilyRpc::Snapshot,
        SnapshotFamilyRpc::Restore,
        SnapshotFamilyRpc::Delete,
    ] {
        let (service, pool) = snapshot_family_test_service().await;
        seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
        seed_volume_on_node(&pool, "vol-leg-1", "node-leg").await;
        seed_volume_on_node(&pool, "vol-leg-2", "node-leg").await;

        call_snapshot_family(
            &service,
            rpc,
            "node-leg",
            "vol-leg-1",
            "snap-a",
            "req-replay-vol",
        )
        .await
        .expect("the first accept succeeds");
        let operation_id = operation_id_for_request_key(&pool, "req-replay-vol").await;
        let marker = (
            Some(rpc.snapshot_op().to_string()),
            Some("snap-a".to_string()),
            Some(operation_id),
        );

        assert_replay_conflict(
            call_snapshot_family(
                &service,
                rpc,
                "node-leg",
                "vol-leg-2",
                "snap-a",
                "req-replay-vol",
            )
            .await,
            &format!("{rpc:?}: a different volume on the same key"),
            &[rpc.operation_type(), "vol-leg-1", "vol-leg-2"],
        );
        assert_eq!(
            operation_row_count_for_request_key(&pool, "req-replay-vol").await,
            1,
            "{rpc:?}: the refused replay must not journal a second operation"
        );
        assert_eq!(
            snapshot_marker_columns(&pool, "vol-leg-1").await,
            marker,
            "{rpc:?}: the original volume keeps its marker"
        );
        assert_eq!(
            snapshot_marker_columns(&pool, "vol-leg-2").await,
            (None, None, None),
            "{rpc:?}: the refused replay must not write a marker on the other volume"
        );
        assert_eq!(
            operation_replay_fields(&pool, "req-replay-vol").await,
            (
                rpc.operation_type().to_string(),
                Some("vol-leg-1".to_string()),
                Some("snap-a".to_string()),
                "Accepted".to_string()
            ),
            "{rpc:?}: the operation keeps its original resource and payload"
        );
    }
}

/// The exact review reproduction: a live `SnapshotVolume` operation is replayed
/// through `CloneVolume` with the same caller-supplied operation id. The clone
/// key (`request:<id>`) matches the snapshot's row, but the request is a
/// different RPC and resource, so it must be refused before the clone's target
/// materialization can Conflict and terminalise the snapshot operation.
#[tokio::test]
async fn cross_rpc_replay_cannot_fail_or_clear_a_live_snapshot_operation() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
    seed_volume_on_node(&pool, "vol-tgt-1", "node-leg").await;
    seed_volume_on_node(&pool, "vol-src-1", "node-leg").await;
    seed_volume_on_node(&pool, "vol-tgt-2", "node-leg").await;

    let mut snapshot = snapshot_request("node-leg", "vol-tgt-1");
    snapshot.snapshot_name = "snap-a".into();
    snapshot.meta.as_mut().expect("snapshot meta").operation_id = "op-x".into();
    let ack = service
        .snapshot_volume(snapshot, None)
        .await
        .expect("the snapshot accept succeeds");
    let operation_id = ack.result.expect("ack result").operation_id;
    let marker = (
        Some("create".to_string()),
        Some("snap-a".to_string()),
        Some(operation_id.clone()),
    );
    assert_eq!(
        snapshot_marker_columns(&pool, "vol-tgt-1").await,
        marker,
        "the snapshot accept owns a live marker"
    );

    let mut clone = clone_request("node-leg", "vol-src-1", "vol-tgt-2");
    clone.meta.as_mut().expect("clone meta").operation_id = "op-x".into();
    assert_replay_conflict(
        service.clone_volume(clone, None).await,
        "a CloneVolume replaying a live SnapshotVolume operation id",
        &["SnapshotVolume", "vol-tgt-1", "CloneVolume", "vol-tgt-2"],
    );

    assert_eq!(
        operation_replay_fields(&pool, "op-x").await,
        (
            "SnapshotVolume".to_string(),
            Some("vol-tgt-1".to_string()),
            Some("snap-a".to_string()),
            "Accepted".to_string()
        ),
        "the snapshot operation must stay Accepted with its correlation intact"
    );
    assert_eq!(
        snapshot_marker_columns(&pool, "vol-tgt-1").await,
        marker,
        "the refused foreign replay must not clear the live marker"
    );
    let failed_events: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE operation_id = ?1 AND event_type = 'OperationFailed'",
    )
    .bind(&operation_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        failed_events, 0,
        "the refused foreign replay must not journal a failed operation event"
    );
    let outbox: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        outbox, 0,
        "the refused foreign replay must not enqueue a failed audit row"
    );
    let target: (Option<String>, i64) = sqlx::query_as(
        "SELECT clone_source_volume_id, capacity_bytes FROM volume_desired_state vds \
         JOIN volumes v USING (volume_id) WHERE vds.volume_id = 'vol-tgt-2'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        target,
        (None, 1024),
        "the refused clone must leave its named target untouched"
    );
}

/// The type/resource floor is not snapshot-specific: a live `SnapshotVolume`
/// operation id replayed through `AttachVolume` is refused before the attach
/// writes an attachment or changes the operation.
#[tokio::test]
async fn cross_rpc_replay_from_a_snapshot_to_attach_is_refused() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
    seed_volume_on_node(&pool, "vol-leg-1", "node-leg").await;
    seed_volume_on_node(&pool, "vol-leg-2", "node-leg").await;
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-cross', 'vm-cross')")
        .execute(&pool)
        .await
        .unwrap();

    call_snapshot_family(
        &service,
        SnapshotFamilyRpc::Snapshot,
        "node-leg",
        "vol-leg-1",
        "snap-a",
        "op-cross",
    )
    .await
    .expect("the snapshot accept succeeds");
    let operation_id = operation_id_for_request_key(&pool, "op-cross").await;
    let marker = (
        Some("create".to_string()),
        Some("snap-a".to_string()),
        Some(operation_id),
    );

    let attach = proto::AttachVolumeRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-cross".into(),
            requested_by: "test-user".into(),
            target_node_id: "node-leg".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-leg".into(),
        volume: Some(proto::VolumeMutationSpec {
            volume_id: "vol-leg-2".into(),
            vm_id: "vm-cross".into(),
            volume_spec_json: vec![],
        }),
    };
    assert_replay_conflict(
        service.attach_volume(attach, None).await,
        "an AttachVolume replaying a SnapshotVolume operation id",
        &["SnapshotVolume", "vol-leg-1", "AttachVolume", "vol-leg-2"],
    );

    assert_eq!(
        operation_replay_fields(&pool, "op-cross").await,
        (
            "SnapshotVolume".to_string(),
            Some("vol-leg-1".to_string()),
            Some("snap-a".to_string()),
            "Accepted".to_string()
        ),
        "the original snapshot operation is untouched"
    );
    assert_eq!(
        snapshot_marker_columns(&pool, "vol-leg-1").await,
        marker,
        "the original snapshot marker is untouched"
    );
    let attached: Option<String> =
        sqlx::query_scalar("SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = ?")
            .bind("vol-leg-2")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        attached.is_none(),
        "the refused attach must not write the second volume's attachment"
    );
}

/// Same-type/different-resource replays are refused too: the caller key is
/// not scoped by the operation type alone.
#[tokio::test]
async fn same_rpc_replay_on_a_different_resource_is_refused() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
    seed_volume_on_node(&pool, "vol-leg-1", "node-leg").await;
    seed_volume_on_node(&pool, "vol-leg-2", "node-leg").await;

    let resize = |volume: &str| proto::ResizeVolumeRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-resize-replay".into(),
            requested_by: "test-user".into(),
            target_node_id: "node-leg".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-leg".into(),
        volume_id: volume.into(),
        new_size_bytes: 2048,
        expected_generation: 0,
        backend_class: String::new(),
        volume_spec_json: Vec::new(),
        owner_id: String::new(),
        volume_kind: String::new(),
        current_size_bytes: 0,
    };
    service
        .resize_volume(resize("vol-leg-1"), None)
        .await
        .expect("the first resize accept succeeds");

    assert_replay_conflict(
        service.resize_volume(resize("vol-leg-2"), None).await,
        "a ResizeVolume replay on a different volume",
        &["ResizeVolume", "vol-leg-1", "vol-leg-2"],
    );

    assert_eq!(
        operation_replay_fields(&pool, "op-resize-replay").await,
        (
            "ResizeVolume".to_string(),
            Some("vol-leg-1".to_string()),
            Some("size=2048".to_string()),
            "Accepted".to_string()
        ),
        "the original resize operation is untouched"
    );
    let second_resize: Option<i64> = sqlx::query_scalar(
        "SELECT resize_to_bytes FROM volume_desired_state WHERE volume_id = 'vol-leg-2'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        second_resize.is_none(),
        "the refused replay must not persist the second volume's resize intent"
    );
    let first_resize: Option<i64> = sqlx::query_scalar(
        "SELECT resize_to_bytes FROM volume_desired_state WHERE volume_id = 'vol-leg-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        first_resize,
        Some(2048),
        "the original volume keeps the accepted resize intent"
    );
}

/// A pre-E04 row has a NULL `correlation_id`. A same-key replay with a
/// matching type/resource/name must still backfill the dispatch payload and
/// accept, and the marker stays owned by that operation.
#[tokio::test]
async fn snapshot_family_legacy_null_correlation_replay_backfills_and_accepts() {
    for rpc in [
        SnapshotFamilyRpc::Snapshot,
        SnapshotFamilyRpc::Restore,
        SnapshotFamilyRpc::Delete,
    ] {
        let (service, pool) = snapshot_family_test_service().await;
        seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
        seed_volume_on_node(&pool, "vol-leg-1", "node-leg").await;

        call_snapshot_family(
            &service,
            rpc,
            "node-leg",
            "vol-leg-1",
            "snap-a",
            "req-replay-legacy",
        )
        .await
        .expect("the first accept succeeds");
        let operation_id = operation_id_for_request_key(&pool, "req-replay-legacy").await;
        sqlx::query("UPDATE operations SET correlation_id = NULL WHERE operation_id = ?1")
            .bind(&operation_id)
            .execute(&pool)
            .await
            .unwrap();

        let ack = call_snapshot_family(
            &service,
            rpc,
            "node-leg",
            "vol-leg-1",
            "snap-a",
            "req-replay-legacy",
        )
        .await
        .expect("a matching legacy NULL-correlation replay must accept");
        assert_eq!(ack.result.expect("ack result").operation_id, operation_id);

        assert_eq!(
            operation_replay_fields(&pool, "req-replay-legacy").await,
            (
                rpc.operation_type().to_string(),
                Some("vol-leg-1".to_string()),
                Some("snap-a".to_string()),
                "Accepted".to_string()
            ),
            "{rpc:?}: the NULL correlation is backfilled with the request name"
        );
        assert_eq!(
            snapshot_marker_columns(&pool, "vol-leg-1").await,
            (
                Some(rpc.snapshot_op().to_string()),
                Some("snap-a".to_string()),
                Some(operation_id)
            ),
            "{rpc:?}: the accepted replay keeps the marker it owns"
        );
    }
}

/// A caller-supplied key does not bind the snapshot name (`request:<id>` has
/// no `snapshot_name=` discriminator), so a NULL-correlation legacy row must
/// not be backfilled from a replay whose name differs from the one the volume
/// marker records for that same operation: the backfill would rewrite the
/// same-owner marker and redirect the operation onto a name its terminal clear
/// can never match.
#[tokio::test]
async fn snapshot_family_legacy_null_correlation_replay_with_a_different_name_is_refused() {
    for rpc in [
        SnapshotFamilyRpc::Snapshot,
        SnapshotFamilyRpc::Restore,
        SnapshotFamilyRpc::Delete,
    ] {
        let (service, pool) = snapshot_family_test_service().await;
        seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
        seed_volume_on_node(&pool, "vol-leg-1", "node-leg").await;

        call_snapshot_family(
            &service,
            rpc,
            "node-leg",
            "vol-leg-1",
            "snap-a",
            "req-replay-legacy-name",
        )
        .await
        .expect("the first accept succeeds");
        let operation_id = operation_id_for_request_key(&pool, "req-replay-legacy-name").await;
        sqlx::query("UPDATE operations SET correlation_id = NULL WHERE operation_id = ?1")
            .bind(&operation_id)
            .execute(&pool)
            .await
            .unwrap();

        let marker_before = (
            Some(rpc.snapshot_op().to_string()),
            Some("snap-a".to_string()),
            Some(operation_id.clone()),
        );
        let operation_before = (
            rpc.operation_type().to_string(),
            Some("vol-leg-1".to_string()),
            None,
            "Accepted".to_string(),
        );
        assert_eq!(
            snapshot_marker_columns(&pool, "vol-leg-1").await,
            marker_before,
            "{rpc:?}: the marker proves the operation's accepted name"
        );
        assert_eq!(
            operation_replay_fields(&pool, "req-replay-legacy-name").await,
            operation_before,
            "{rpc:?}: the legacy row starts with a NULL correlation"
        );

        assert_replay_conflict(
            call_snapshot_family(
                &service,
                rpc,
                "node-leg",
                "vol-leg-1",
                "snap-b",
                "req-replay-legacy-name",
            )
            .await,
            &format!("{rpc:?}: a different name on a NULL-correlation legacy row"),
            &[rpc.operation_type(), "vol-leg-1", "snap-a", "snap-b"],
        );
        assert_eq!(
            snapshot_marker_columns(&pool, "vol-leg-1").await,
            marker_before,
            "{rpc:?}: the refused replay must not rewrite the same-owner marker"
        );
        assert_eq!(
            operation_replay_fields(&pool, "req-replay-legacy-name").await,
            operation_before,
            "{rpc:?}: the refused replay must not backfill the NULL correlation"
        );
        assert_eq!(
            operation_row_count_for_request_key(&pool, "req-replay-legacy-name").await,
            1,
            "{rpc:?}: the refused replay must not journal a second operation"
        );
    }
}

/// Review 5 regression for the concurrent NULL-correlation replay shape
/// (sequential here): both replays can pass the service guard when the marker
/// proves nothing, and only one wins the NULL-only backfill. The store's
/// atomic name binding must refuse the loser's marker write; the operation and
/// marker stay as they were, and a subsequent matching replay still accepts,
/// backfills, and clears the marker at terminal.
#[tokio::test]
async fn snapshot_family_null_correlation_replay_race_loser_writes_no_marker() {
    for rpc in [
        SnapshotFamilyRpc::Snapshot,
        SnapshotFamilyRpc::Restore,
        SnapshotFamilyRpc::Delete,
    ] {
        let (service, pool) = snapshot_family_test_service().await;
        seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
        seed_volume_on_node(&pool, "vol-leg-1", "node-leg").await;

        call_snapshot_family(
            &service,
            rpc,
            "node-leg",
            "vol-leg-1",
            "snap-a",
            "req-replay-legacy-race",
        )
        .await
        .expect("the first accept succeeds");
        let operation_id = operation_id_for_request_key(&pool, "req-replay-legacy-race").await;
        sqlx::query("UPDATE operations SET correlation_id = NULL WHERE operation_id = ?1")
            .bind(&operation_id)
            .execute(&pool)
            .await
            .unwrap();

        let marker_before = (
            Some(rpc.snapshot_op().to_string()),
            Some("snap-a".to_string()),
            Some(operation_id.clone()),
        );
        let operation_before = (
            rpc.operation_type().to_string(),
            Some("vol-leg-1".to_string()),
            None,
            "Accepted".to_string(),
        );
        assert_eq!(
            snapshot_marker_columns(&pool, "vol-leg-1").await,
            marker_before,
            "{rpc:?}: the marker proves the accepted name while the row is legacy-NULL"
        );
        assert_eq!(
            operation_replay_fields(&pool, "req-replay-legacy-race").await,
            operation_before,
            "{rpc:?}: the legacy row starts with a NULL correlation"
        );

        // The race loser: same key, different name. The service guard cannot
        // prove the name from a NULL correlation, so the store's atomic
        // binding (marker name == recorded correlation name) refuses it.
        assert_replay_conflict(
            call_snapshot_family(
                &service,
                rpc,
                "node-leg",
                "vol-leg-1",
                "snap-b",
                "req-replay-legacy-race",
            )
            .await,
            &format!("{rpc:?}: the race loser's different name"),
            &[rpc.operation_type(), "vol-leg-1", "snap-a", "snap-b"],
        );
        assert_eq!(
            snapshot_marker_columns(&pool, "vol-leg-1").await,
            marker_before,
            "{rpc:?}: the loser must not rewrite the marker name"
        );
        assert_eq!(
            operation_replay_fields(&pool, "req-replay-legacy-race").await,
            operation_before,
            "{rpc:?}: the loser must not backfill correlation_id"
        );
        assert_eq!(
            operation_row_count_for_request_key(&pool, "req-replay-legacy-race").await,
            1,
            "{rpc:?}: the refused replay must not journal a second operation"
        );

        // The race winner's (or a later matching) replay still accepts and
        // records the name the marker already holds.
        let ack = call_snapshot_family(
            &service,
            rpc,
            "node-leg",
            "vol-leg-1",
            "snap-a",
            "req-replay-legacy-race",
        )
        .await
        .expect("the matching replay must still accept");
        assert_eq!(ack.result.expect("ack result").operation_id, operation_id);
        assert_eq!(
            operation_replay_fields(&pool, "req-replay-legacy-race").await,
            (
                rpc.operation_type().to_string(),
                Some("vol-leg-1".to_string()),
                Some("snap-a".to_string()),
                "Accepted".to_string()
            ),
            "{rpc:?}: the matching replay backfills the recorded name"
        );
        assert_eq!(
            snapshot_marker_columns(&pool, "vol-leg-1").await,
            marker_before,
            "{rpc:?}: the matching replay keeps the same marker"
        );

        clear_snapshot_marker(&pool, rpc, &operation_id, "vol-leg-1", "snap-a").await;
        assert_eq!(
            snapshot_marker_columns(&pool, "vol-leg-1").await,
            (None, None, None),
            "{rpc:?}: the correlation-derived terminal clear still matches the marker"
        );
    }
}

/// A mismatched replay is refused before the intent write, so its adopted
/// audit ticket must stay uncommitted and no outbox row may be enqueued; the
/// direct path records the refused request.
#[tokio::test]
async fn mismatched_snapshot_replay_leaves_the_adopted_audit_uncommitted() {
    use crate::audit_coupling::AdoptedAudit;
    use chv_controlplane_store::{AuditLogInsert, AuditOutboxInsert};
    use std::sync::atomic::{AtomicBool, Ordering};

    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
    seed_volume_on_node(&pool, "vol-leg-1", "node-leg").await;

    let mut first = snapshot_request("node-leg", "vol-leg-1");
    first.meta.as_mut().unwrap().operation_id = "req-replay-audit".into();
    first.snapshot_name = "snap-a".into();
    service
        .snapshot_volume(first, None)
        .await
        .expect("the first accept succeeds");

    let mut replay = snapshot_request("node-leg", "vol-leg-1");
    replay.meta.as_mut().unwrap().operation_id = "req-replay-audit".into();
    replay.snapshot_name = "snap-b".into();

    let insert = AuditOutboxInsert {
        outbox_id: "ob-replay-audit".into(),
        audit_id: "audit-replay-audit".into(),
        payload: AuditLogInsert {
            occurred_at_ms: chv_common::now_unix_ms(),
            actor_id: "node-leg".into(),
            actor_username: "node-leg".into(),
            actor_role: "node".into(),
            action: "SnapshotVolume".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.LifecycleService/SnapshotVolume".into(),
            resource_kind: Some("volume".into()),
            resource_id: Some("vol-leg-1".into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: Some("req-replay-audit".into()),
            source_ip: None,
            metadata: r#"{"transport":"grpc","auth_source":"mtls"}"#.into(),
        },
        created_at_ms: chv_common::now_unix_ms(),
    };
    let committed = AtomicBool::new(false);
    let audit = AdoptedAudit::new(&insert, &committed);

    assert_replay_conflict(
        service.snapshot_volume(replay, Some(&audit)).await,
        "a mismatched replay carrying an adopted audit row",
        &["SnapshotVolume", "vol-leg-1", "snap-a", "snap-b"],
    );
    assert!(
        !committed.load(Ordering::SeqCst),
        "a refused replay must not mark its audit ticket committed"
    );
    let outbox: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        outbox, 0,
        "a refused replay must enqueue no audit-outbox row"
    );
}

/// #993: replaying a snapshot accept whose operation already reached a
/// terminal state is a pure no-op. It must not re-stamp the cleared marker
/// (which would strand the volume for migration) nor overwrite a newer
/// live owner's marker, and it must leave both operations' outcomes
/// unchanged.
#[tokio::test]
async fn terminal_snapshot_accept_replay_writes_no_marker_and_spares_the_new_owner() {
    use chv_controlplane_types::domain::{OperationId, OperationStatus};

    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
    seed_volume_on_node(&pool, "vol-leg-1", "node-leg").await;

    let mut first = snapshot_request("node-leg", "vol-leg-1");
    first.meta.as_mut().unwrap().operation_id = "req-993-replay".into();
    let ack = service
        .snapshot_volume(first.clone(), None)
        .await
        .expect("the first snapshot accept succeeds");
    let first_op = ack.result.expect("ack result").operation_id;
    assert!(!first_op.is_empty());

    let op_repo = OperationRepository::new(pool.clone());
    let completion = op_repo
        .complete_terminal_and_clear_snapshot_intent(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new(first_op.clone()).unwrap(),
                status: OperationStatus::Succeeded,
                error_code: None,
                error_message: None,
                observed_generation: None,
                updated_by: Some("orchestrator".into()),
                updated_unix_ms: 2000,
            },
            "SnapshotVolume",
            "vol-leg-1",
            Some("snap-1"),
            TerminalStatusGuard::ActiveOnly,
            None,
        )
        .await
        .expect("the first operation terminalises and clears its marker");
    assert_eq!(completion.snapshot_intent, SnapshotIntentClear::Cleared);
    let first_outcome: (String, Option<String>) =
        sqlx::query_as("SELECT status, completed_at FROM operations WHERE operation_id = ?1")
            .bind(&first_op)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(first_outcome.0, "Succeeded");

    let marker = || {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, (Option<String>, Option<String>, Option<String>)>(
                "SELECT snapshot_op, snapshot_name, snapshot_operation_id \
                 FROM volume_desired_state WHERE volume_id = 'vol-leg-1'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };

    // Replay right after the terminal clear: the marker stays NULL.
    let cleared_replay = service
        .snapshot_volume(first.clone(), None)
        .await
        .expect("the terminal replay acknowledges");
    assert_eq!(
        cleared_replay.result.expect("ack result").operation_id,
        first_op
    );
    assert_eq!(
        marker().await,
        (None, None, None),
        "the terminal replay must not re-stamp a cleared marker"
    );

    // A newer operation takes the (now free) marker.
    let mut newer = snapshot_request("node-leg", "vol-leg-1");
    newer.meta.as_mut().unwrap().operation_id = "req-993-newer".into();
    newer.snapshot_name = "snap-2".into();
    let newer_ack = service
        .snapshot_volume(newer, None)
        .await
        .expect("a new owner accepts after the first terminalises");
    let newer_op = newer_ack.result.expect("ack result").operation_id;
    assert_eq!(
        marker().await,
        (
            Some("create".into()),
            Some("snap-2".into()),
            Some(newer_op.clone())
        ),
        "the newer owner holds the marker"
    );

    // The terminal replay: same caller key, same request.
    let replay = service
        .snapshot_volume(first, None)
        .await
        .expect("a terminal replay still acknowledges");
    assert_eq!(replay.result.expect("ack result").operation_id, first_op);
    assert_eq!(
        marker().await,
        (
            Some("create".into()),
            Some("snap-2".into()),
            Some(newer_op.clone())
        ),
        "the terminal replay must not re-stamp the marker or disturb the new owner"
    );
    let replay_outcome: (String, Option<String>) =
        sqlx::query_as("SELECT status, completed_at FROM operations WHERE operation_id = ?1")
            .bind(&first_op)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        replay_outcome, first_outcome,
        "the terminal replay leaves the recorded outcome unchanged"
    );
    let newer_status: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?1")
            .bind(&newer_op)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(newer_status, "Accepted");
}

/// #996: while one operation's snapshot marker is live, a second
/// snapshot-family accept for the same volume is refused at accept time
/// (ALREADY_EXISTS / 409), the live owner's marker is untouched, and the
/// refused operation row is terminalised instead of left `Pending`.
#[tokio::test]
async fn second_live_snapshot_accept_is_refused_without_disturbing_the_first() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
    seed_volume_on_node(&pool, "vol-leg-1", "node-leg").await;

    let mut first = snapshot_request("node-leg", "vol-leg-1");
    first.meta.as_mut().unwrap().operation_id = "req-996-first".into();
    service
        .snapshot_volume(first, None)
        .await
        .expect("the first accept succeeds");
    let first_op: String = sqlx::query_scalar(
        "SELECT operation_id FROM operations WHERE idempotency_key = 'request:req-996-first'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    let mut second = snapshot_request("node-leg", "vol-leg-1");
    second.meta.as_mut().unwrap().operation_id = "req-996-second".into();
    second.snapshot_name = "snap-2".into();
    let error = service
        .snapshot_volume(second, None)
        .await
        .expect_err("a second live owner must be refused");
    let status: tonic::Status = error.into();
    assert_eq!(status.code(), tonic::Code::AlreadyExists);
    assert!(
        status
            .message()
            .contains("a snapshot-family operation is already in flight for this volume"),
        "got: {}",
        status.message()
    );

    let marker: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT snapshot_op, snapshot_name, snapshot_operation_id \
         FROM volume_desired_state WHERE volume_id = 'vol-leg-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        marker,
        (Some("create".into()), Some("snap-1".into()), Some(first_op)),
        "the refused accept leaves the first owner's marker untouched"
    );
    let refused: (String, Option<String>) = sqlx::query_as(
        "SELECT status, completed_at FROM operations \
         WHERE idempotency_key = 'request:req-996-second'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_ne!(
        refused.0, "Pending",
        "the refused accept must not leave a Pending operation"
    );
    assert_eq!(refused.0, "Failed");
}

/// #993/#996 regression: a `Failed/INTENT_PERSISTENCE_FAILED` snapshot
/// accept is retryable by design, so the terminal-replay no-op must not
/// cover it. While A still owns the marker, retrying B stays refused and B
/// stays failed; after A clears, the same retry writes B's marker and
/// re-accepts B. B's own terminal transition then clears it.
#[tokio::test]
async fn failed_snapshot_accept_retry_reconflicts_until_the_live_owner_clears() {
    use chv_controlplane_types::domain::{OperationId, OperationStatus};

    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
    seed_volume_on_node(&pool, "vol-leg-1", "node-leg").await;

    let mut first = snapshot_request("node-leg", "vol-leg-1");
    first.meta.as_mut().unwrap().operation_id = "req-996-retry-a".into();
    let first_ack = service
        .snapshot_volume(first, None)
        .await
        .expect("A accepts and owns the marker");
    let first_op = first_ack.result.expect("ack result").operation_id;

    let mut second = snapshot_request("node-leg", "vol-leg-1");
    second.meta.as_mut().unwrap().operation_id = "req-996-retry-b".into();
    second.snapshot_name = "snap-b".into();
    let refused = service
        .snapshot_volume(second.clone(), None)
        .await
        .expect_err("B is refused while A owns the marker");
    let refused_status: tonic::Status = refused.into();
    assert_eq!(refused_status.code(), tonic::Code::AlreadyExists);

    let (second_op, second_state, second_code): (String, String, Option<String>) = sqlx::query_as(
        "SELECT operation_id, status, error_code FROM operations \
             WHERE idempotency_key = 'request:req-996-retry-b'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(second_state, "Failed");
    assert_eq!(
        second_code.as_deref(),
        Some("INTENT_PERSISTENCE_FAILED"),
        "the refused accept records its persist failure"
    );

    let marker = || {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, (Option<String>, Option<String>, Option<String>)>(
                "SELECT snapshot_op, snapshot_name, snapshot_operation_id \
                 FROM volume_desired_state WHERE volume_id = 'vol-leg-1'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(
        marker().await,
        (
            Some("create".into()),
            Some("snap-1".into()),
            Some(first_op.clone())
        ),
        "the refused B leaves A's marker untouched"
    );

    // B is retryable, but the live owner still refuses it: it must not flip
    // to Accepted with no durable intent or marker.
    let retry_refused = service
        .snapshot_volume(second.clone(), None)
        .await
        .expect_err("the retry is refused while A is still live");
    let retry_status: tonic::Status = retry_refused.into();
    assert_eq!(retry_status.code(), tonic::Code::AlreadyExists);
    let (retry_state, retry_code): (String, Option<String>) =
        sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?1")
            .bind(&second_op)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(retry_state, "Failed");
    assert_eq!(retry_code.as_deref(), Some("INTENT_PERSISTENCE_FAILED"));
    assert_eq!(
        marker().await,
        (
            Some("create".into()),
            Some("snap-1".into()),
            Some(first_op.clone())
        ),
        "the refused retry must not claim or disturb A's marker"
    );

    // A terminalises and clears the volume.
    let op_repo = OperationRepository::new(pool.clone());
    let completion = op_repo
        .complete_terminal_and_clear_snapshot_intent(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new(first_op).unwrap(),
                status: OperationStatus::Succeeded,
                error_code: None,
                error_message: None,
                observed_generation: None,
                updated_by: Some("orchestrator".into()),
                updated_unix_ms: 2000,
            },
            "SnapshotVolume",
            "vol-leg-1",
            Some("snap-1"),
            TerminalStatusGuard::ActiveOnly,
            None,
        )
        .await
        .expect("A terminalises and clears its marker");
    assert_eq!(completion.snapshot_intent, SnapshotIntentClear::Cleared);
    assert_eq!(marker().await, (None, None, None));

    // The same retry now persists B's intent and re-accepts B.
    let retried_ack = service
        .snapshot_volume(second, None)
        .await
        .expect("B retries successfully after A clears");
    assert_eq!(
        retried_ack.result.expect("ack result").operation_id,
        second_op
    );
    assert_eq!(
        marker().await,
        (
            Some("create".into()),
            Some("snap-b".into()),
            Some(second_op.clone())
        ),
        "the successful retry writes B's marker"
    );
    let second_accepted: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?1")
            .bind(&second_op)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(second_accepted, "Accepted");

    // B's own terminal transition clears the marker it now owns.
    let completion = op_repo
        .complete_terminal_and_clear_snapshot_intent(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new(second_op).unwrap(),
                status: OperationStatus::Succeeded,
                error_code: None,
                error_message: None,
                observed_generation: None,
                updated_by: Some("orchestrator".into()),
                updated_unix_ms: 3000,
            },
            "SnapshotVolume",
            "vol-leg-1",
            Some("snap-b"),
            TerminalStatusGuard::ActiveOnly,
            None,
        )
        .await
        .expect("B terminalises and clears its marker");
    assert_eq!(completion.snapshot_intent, SnapshotIntentClear::Cleared);
    assert_eq!(marker().await, (None, None, None));
}

#[tokio::test]
async fn snapshot_volume_accepts_core_managed_node() {
    // E04: snapshot-create is a Core execution operation now, so the
    // accept-time mode refusal is gone. The agent journals the command and
    // the Core executor enforces the source volume's single-writer lock; the
    // accept path must journal exactly like a legacy node.
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_volume_on_node(&pool, "vol-cm-1", "node-cm").await;

    let ack = service
        .snapshot_volume(snapshot_request("node-cm", "vol-cm-1"), None)
        .await
        .expect("core-managed snapshot must be accepted for Core execution");
    assert_eq!(ack.result.expect("ack result").status, "OK");

    let status: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_type = 'SnapshotVolume'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "Accepted");
    // E04 live-leg regression: the orchestrator reads the snapshot name from
    // `operations.correlation_id`. A NULL column dispatched an empty name,
    // which the agent refused after three retries.
    let correlation: Option<String> = sqlx::query_scalar(
        "SELECT correlation_id FROM operations WHERE operation_type = 'SnapshotVolume'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        correlation.as_deref(),
        Some("snap-1"),
        "the accepted snapshot must carry its dispatch payload in correlation_id"
    );
    let intent: Option<String> = sqlx::query_scalar(
        "SELECT snapshot_op FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(intent.as_deref(), Some("create"));
}

#[tokio::test]
async fn restore_volume_core_managed_requires_positive_expected_generation() {
    let probe = FixedSnapshotExistenceProbe::new(Ok(true));
    let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_core_restore_volume(&pool, "vol-cm-1", "node-cm").await;

    let result = service
        .restore_volume(restore_request("node-cm", "vol-cm-1"), None)
        .await;
    match result {
        Err(ControlPlaneServiceError::InvalidArgument(msg)) => {
            assert!(
                msg.contains("expected_generation"),
                "the refusal must name the missing generation fence: {msg}"
            );
        }
        other => panic!("expected invalid-argument, got {other:?}"),
    }
    assert_nothing_journaled(&pool, "vol-cm-1").await;
    assert!(
        probe.calls().is_empty(),
        "Core restore qualification must refuse before the snapshot probe"
    );
}

#[tokio::test]
async fn delete_volume_snapshot_accepts_core_managed_detached_data_volume() {
    let probe = FixedSnapshotExistenceProbe::new(Ok(true));
    let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_core_snapshot_delete_volume(&pool, "vol-cm-1", "node-cm").await;

    let mut request = delete_snapshot_request("node-cm", "vol-cm-1");
    request.meta.as_mut().unwrap().operation_id = "op-core-delete-1".into();
    request.meta.as_mut().unwrap().desired_state_version = "auto".into();
    let ack = service
        .delete_volume_snapshot(request, None)
        .await
        .expect("Core-managed detached snapshot deletion must be accepted");
    assert_eq!(ack.result.expect("ack result").status, "OK");

    // The caller-observed generation E and the auto-reserved dispatch
    // generation G are separate durable facts.
    let (journal_node, stored_e, stored_g, correlation): (
        Option<String>,
        Option<i64>,
        Option<i64>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT dispatch_node_id, expected_generation, desired_generation, correlation_id \
         FROM operations WHERE operation_type = 'DeleteVolumeSnapshot'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(journal_node.as_deref(), Some("node-cm"));
    assert_eq!(stored_e, Some(1));
    assert!(
        stored_g.is_some_and(|generation| generation > 1),
        "auto-reserved dispatch generation must be distinct from E: {stored_g:?}"
    );
    assert_eq!(correlation.as_deref(), Some("snap-1"));

    let (intent, marker_name): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT snapshot_op, snapshot_name FROM volume_desired_state \
         WHERE volume_id = 'vol-cm-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(intent.as_deref(), Some("delete"));
    assert_eq!(marker_name.as_deref(), Some("snap-1"));

    assert_eq!(
        probe.calls(),
        vec![(
            "node-cm".to_string(),
            "vol-cm-1".to_string(),
            "snap-1".to_string(),
            "op-core-delete-1".to_string(),
        )],
        "the existence probe must use durable volume-node placement"
    );
}

/// Two concurrent accepts for the same observed `(volume, snapshot, E)` can
/// both pass the pre-create probe before either marker commits. The store must
/// converge them on the one journaled operation, and the losing lifecycle call
/// must reuse that operation instead of rewriting the marker or journaling a
/// duplicate row.
#[tokio::test]
async fn delete_volume_snapshot_concurrent_natural_key_converges_on_one_operation() {
    let probe = FixedSnapshotExistenceProbe::new(Ok(true));
    let (service, pool) = core_snapshot_delete_test_service(probe).await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_core_snapshot_delete_volume(&pool, "vol-cm-1", "node-cm").await;

    let mut first_request = delete_snapshot_request("node-cm", "vol-cm-1");
    first_request.meta.as_mut().unwrap().operation_id = "op-race-a".into();
    first_request.meta.as_mut().unwrap().desired_state_version = "auto".into();
    let first_ack = service
        .delete_volume_snapshot(first_request, None)
        .await
        .expect("first accept");
    let first_operation_id = first_ack.result.expect("ack result").operation_id;
    let recorded_generation: i64 =
        sqlx::query_scalar("SELECT desired_generation FROM operations WHERE operation_id = ?")
            .bind(&first_operation_id)
            .fetch_one(&pool)
            .await
            .unwrap();

    // Model the concurrent window: the second accept observed E = 1 before
    // the first marker advanced the volume generation, then reaches the write
    // lock after the first operation row exists.
    sqlx::query(
        "UPDATE volume_desired_state SET desired_generation = 1 WHERE volume_id = 'vol-cm-1'",
    )
    .execute(&pool)
    .await
    .unwrap();

    let mut second_request = delete_snapshot_request("node-cm", "vol-cm-1");
    second_request.meta.as_mut().unwrap().operation_id = "op-race-b".into();
    second_request.meta.as_mut().unwrap().desired_state_version = "auto".into();
    let second_ack = service
        .delete_volume_snapshot(second_request, None)
        .await
        .expect("concurrent natural-key accept converges");
    let second_result = second_ack.result.expect("ack result");
    assert_eq!(second_result.status, "OK");
    assert_eq!(
        second_result.operation_id, first_operation_id,
        "the second accept must return the one journaled operation"
    );
    assert_eq!(
        operation_count(&pool).await,
        1,
        "concurrent accepts must journal exactly one operation row"
    );
    let marker_owner: Option<String> = sqlx::query_scalar(
        "SELECT snapshot_operation_id FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(marker_owner.as_deref(), Some(first_operation_id.as_str()));
    let marker_generation: i64 = sqlx::query_scalar(
        "SELECT desired_generation FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        marker_generation, recorded_generation,
        "the replayed marker write must use the original dispatch generation"
    );
}

/// A retry of the same Core delete after its success must be answered from
/// the durable journal. The snapshot is intentionally gone and the volume
/// generation has advanced, so re-running accept-time probes would turn a
/// response-loss retry into a misleading NotFound/Conflict.
#[tokio::test]
async fn delete_volume_snapshot_core_replays_success_without_probe_or_mutation() {
    for caller_operation_id in [Some("op-core-replay-success"), None] {
        let probe = FixedSnapshotExistenceProbe::new(Ok(true));
        let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
        seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
        seed_core_snapshot_delete_volume(&pool, "vol-cm-1", "node-cm").await;

        let mut request = delete_snapshot_request("node-cm", "vol-cm-1");
        request.meta.as_mut().unwrap().desired_state_version = "auto".into();
        request.meta.as_mut().unwrap().operation_id =
            caller_operation_id.unwrap_or_default().into();
        let first = service
            .delete_volume_snapshot(request.clone(), None)
            .await
            .expect("the first Core delete is accepted");
        let operation_id = first.result.expect("ack result").operation_id;
        let stored_generation: i64 =
            sqlx::query_scalar("SELECT desired_generation FROM operations WHERE operation_id = ?")
                .bind(&operation_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(stored_generation > 1);
        mark_core_snapshot_delete_succeeded(&pool, &operation_id, "vol-cm-1").await;
        probe.set_reply(Ok(false));

        let marker_before: (Option<i64>, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT desired_generation, snapshot_op, snapshot_operation_id \
             FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let operations_before = operation_count(&pool).await;
        let events_before = operation_event_count(&pool, &operation_id).await;
        let probe_calls_before = probe.calls().len();

        let replay = service
            .delete_volume_snapshot(request, None)
            .await
            .expect("a response-loss retry must replay the recorded success");
        assert_eq!(
            replay.result.expect("ack result").operation_id,
            operation_id
        );
        assert_eq!(operation_count(&pool).await, operations_before);
        assert_eq!(
            operation_event_count(&pool, &operation_id).await,
            events_before,
            "a successful replay must not append a fresh dispatch event"
        );
        assert_eq!(
            probe.calls().len(),
            probe_calls_before,
            "a successful replay must not probe the intentionally missing snapshot"
        );
        let marker_after: (Option<i64>, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT desired_generation, snapshot_op, snapshot_operation_id \
             FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(marker_after, marker_before);
        assert_eq!(marker_after.1, None);
        assert_eq!(marker_after.2, None);
    }
}

type SnapshotMarkerRow = (
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// An authority downgrade must not make an already-journaled Core delete
/// fall through the legacy accept path. That path journals E = NULL, so a
/// replay must be refused before it appends an event, rewrites the marker,
/// or changes the operation; otherwise the later dispatch-time downgrade
/// guard is protecting a row the accept already mutated.
#[tokio::test]
async fn delete_volume_snapshot_core_replay_after_legacy_downgrade_is_refused_without_mutation() {
    for caller_operation_id in [Some("op-core-downgrade-replay"), None] {
        let probe = FixedSnapshotExistenceProbe::new(Ok(true));
        let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
        seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
        seed_core_snapshot_delete_volume(&pool, "vol-cm-1", "node-cm").await;

        let mut request = delete_snapshot_request("node-cm", "vol-cm-1");
        request.meta.as_mut().unwrap().desired_state_version = "auto".into();
        request.meta.as_mut().unwrap().operation_id =
            caller_operation_id.unwrap_or_default().into();
        let first = service
            .delete_volume_snapshot(request.clone(), None)
            .await
            .expect("the Core accept succeeds");
        let operation_id = first.result.expect("ack result").operation_id;

        sqlx::query(
            "UPDATE node_inventory SET authority_mode = 'legacy' WHERE node_id = 'node-cm'",
        )
        .execute(&pool)
        .await
        .unwrap();

        let operation_before: (String, Option<i64>, Option<i64>, Option<String>, String) =
            sqlx::query_as(
                "SELECT status, desired_generation, expected_generation, correlation_id, \
                        idempotency_key FROM operations WHERE operation_id = ?",
            )
            .bind(&operation_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        let marker_before: SnapshotMarkerRow = sqlx::query_as(
            "SELECT desired_generation, snapshot_op, snapshot_name, snapshot_operation_id, \
                    requested_by FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let events_before = operation_event_count(&pool, &operation_id).await;
        let probe_calls_before = probe.calls().len();

        let result = service.delete_volume_snapshot(request, None).await;
        assert!(
            matches!(result, Err(ControlPlaneServiceError::Conflict(ref message)) if message.contains("Core-managed") && message.contains("legacy")),
            "downgraded Core replay must fail closed, got {result:?}"
        );
        assert_eq!(operation_count(&pool).await, 1);
        assert_eq!(
            operation_event_count(&pool, &operation_id).await,
            events_before,
            "the refused replay must not append an operation event"
        );
        assert_eq!(
            probe.calls().len(),
            probe_calls_before,
            "the authority downgrade must be decided before any mutable probe"
        );
        let operation_after: (String, Option<i64>, Option<i64>, Option<String>, String) =
            sqlx::query_as(
                "SELECT status, desired_generation, expected_generation, correlation_id, \
                        idempotency_key FROM operations WHERE operation_id = ?",
            )
            .bind(&operation_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(operation_after, operation_before);
        let marker_after: SnapshotMarkerRow = sqlx::query_as(
            "SELECT desired_generation, snapshot_op, snapshot_name, snapshot_operation_id, \
                    requested_by FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            marker_after, marker_before,
            "the refused replay must leave the Core marker untouched"
        );
    }
}

/// Retryable failures remain retryable, including for an auto-generation
/// request that carries no caller operation id. The original operation and
/// generation-derived idempotency key must be reused; a second operation
/// would reserve a fresh generation and could execute the delete twice.
#[tokio::test]
async fn delete_volume_snapshot_core_retry_failed_reuses_journal_identity() {
    for caller_operation_id in [Some("op-core-retry-failed"), None] {
        let probe = FixedSnapshotExistenceProbe::new(Ok(true));
        let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
        seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
        seed_core_snapshot_delete_volume(&pool, "vol-cm-1", "node-cm").await;

        let mut request = delete_snapshot_request("node-cm", "vol-cm-1");
        request.meta.as_mut().unwrap().desired_state_version = "auto".into();
        request.meta.as_mut().unwrap().operation_id =
            caller_operation_id.unwrap_or_default().into();
        let first = service
            .delete_volume_snapshot(request.clone(), None)
            .await
            .expect("the first Core delete is accepted");
        let operation_id = first.result.expect("ack result").operation_id;
        sqlx::query(
            "UPDATE operations SET status = 'Failed', error_code = 'AGENT_UNAVAILABLE' \
             WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .execute(&pool)
        .await
        .unwrap();
        probe.set_reply(Err(()));

        let retry = service
            .delete_volume_snapshot(request, None)
            .await
            .expect("a retryable failure must reuse the journaled operation");
        assert_eq!(retry.result.expect("ack result").operation_id, operation_id);
        assert_eq!(operation_count(&pool).await, 1);
        assert_eq!(
            probe.calls().len(),
            1,
            "retry must reuse the accept journal, not re-run the mutable probe"
        );
        let (status, desired_generation, expected_generation): (String, i64, i64) = sqlx::query_as(
            "SELECT status, desired_generation, expected_generation \
                 FROM operations WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(status, "Accepted");
        assert!(desired_generation > expected_generation);
        assert_eq!(expected_generation, 1);
        let marker: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT snapshot_op, snapshot_name, snapshot_operation_id \
             FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            marker,
            (
                Some("delete".into()),
                Some("snap-1".into()),
                Some(operation_id)
            )
        );
    }
}

/// Terminal non-success states must not be resurrected or acknowledged as a
/// successful retry. `NODE_REMOVED` keeps its dedicated admission refusal;
/// the other terminal states require a genuinely new operation.
#[tokio::test]
async fn delete_volume_snapshot_core_replay_refuses_terminal_non_success() {
    for (status, error_code) in [
        ("Failed", Some("NODE_REMOVED")),
        ("Rejected", None),
        ("Cancelled", None),
        ("Stale", None),
        ("Conflict", None),
    ] {
        let probe = FixedSnapshotExistenceProbe::new(Ok(true));
        let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
        seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
        seed_core_snapshot_delete_volume(&pool, "vol-cm-1", "node-cm").await;

        let mut request = delete_snapshot_request("node-cm", "vol-cm-1");
        request.meta.as_mut().unwrap().desired_state_version = "auto".into();
        request.meta.as_mut().unwrap().operation_id =
            format!("op-terminal-{}", status.to_ascii_lowercase());
        let first = service
            .delete_volume_snapshot(request.clone(), None)
            .await
            .expect("the first Core delete is accepted");
        let operation_id = first.result.expect("ack result").operation_id;
        sqlx::query("UPDATE operations SET status = ?, error_code = ? WHERE operation_id = ?")
            .bind(status)
            .bind(error_code)
            .bind(&operation_id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE volume_desired_state SET snapshot_op = NULL, snapshot_name = NULL, \
             snapshot_operation_id = NULL WHERE volume_id = 'vol-cm-1'",
        )
        .execute(&pool)
        .await
        .unwrap();
        probe.set_reply(Err(()));
        let events_before = operation_event_count(&pool, &operation_id).await;

        let result = service.delete_volume_snapshot(request, None).await;
        assert!(
            result.is_err(),
            "{status}/{error_code:?} must not acknowledge a terminal non-success: {result:?}"
        );
        assert_eq!(operation_count(&pool).await, 1);
        assert_eq!(
            operation_event_count(&pool, &operation_id).await,
            events_before,
            "{status}/{error_code:?} must not append a dispatch event"
        );
        assert_eq!(
            probe.calls().len(),
            1,
            "{status}/{error_code:?} must be decided from the journal before probing"
        );
        let marker: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT snapshot_op, snapshot_name, snapshot_operation_id \
             FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(marker, (None, None, None));
        let stored_status: String =
            sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
                .bind(&operation_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(stored_status, status);
    }
}

/// A caller operation id is a type-agnostic idempotency key. Replay lookup
/// must prove the same RPC, volume, snapshot, and observed generation before
/// it suppresses probes or mutates the journal.
#[tokio::test]
async fn delete_volume_snapshot_core_replay_conflicts_on_mismatched_identity() {
    let probe = FixedSnapshotExistenceProbe::new(Ok(true));
    let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_core_snapshot_delete_volume(&pool, "vol-cm-1", "node-cm").await;

    let mut first_request = delete_snapshot_request("node-cm", "vol-cm-1");
    first_request.meta.as_mut().unwrap().desired_state_version = "auto".into();
    first_request.meta.as_mut().unwrap().operation_id = "op-core-replay-identity".into();
    service
        .delete_volume_snapshot(first_request.clone(), None)
        .await
        .expect("the first Core delete is accepted");
    let probe_calls_before = probe.calls().len();

    let mut wrong_name = first_request.clone();
    wrong_name.snapshot_name = "snap-other".into();
    let result = service.delete_volume_snapshot(wrong_name, None).await;
    assert!(
        matches!(result, Err(ControlPlaneServiceError::Conflict(_))),
        "same caller operation id with another snapshot must conflict: {result:?}"
    );

    let mut wrong_generation = first_request;
    wrong_generation.expected_generation = 2;
    let result = service.delete_volume_snapshot(wrong_generation, None).await;
    assert!(
        matches!(result, Err(ControlPlaneServiceError::Conflict(_))),
        "same caller operation id with another observed generation must conflict: {result:?}"
    );
    assert_eq!(
        probe.calls().len(),
        probe_calls_before,
        "identity conflicts must be decided from the journal before probing"
    );
    assert_eq!(operation_count(&pool).await, 1);
    let stored_name: String = sqlx::query_scalar(
        "SELECT snapshot_name FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored_name, "snap-1");
}

/// A caller operation id fixes the operation key, but the caller still
/// controls `meta.desired_state_version`. Replaying the same operation with a
/// different dispatch generation must not rewrite (or terminalize) the
/// already-accepted operation and its marker.
#[tokio::test]
async fn delete_volume_snapshot_core_replay_rejects_mismatched_dispatch_generation() {
    for replayed_generation in [4_u64, 6] {
        let probe = FixedSnapshotExistenceProbe::new(Ok(true));
        let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
        seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
        seed_core_snapshot_delete_volume(&pool, "vol-cm-1", "node-cm").await;

        let mut first_request = delete_snapshot_request("node-cm", "vol-cm-1");
        first_request.meta.as_mut().unwrap().operation_id =
            format!("op-core-dispatch-generation-{replayed_generation}");
        first_request.meta.as_mut().unwrap().desired_state_version = "5".into();
        let first = service
            .delete_volume_snapshot(first_request.clone(), None)
            .await
            .expect("the explicitly-generated Core delete is accepted");
        let operation_id = first.result.expect("ack result").operation_id;

        let operation_before: (String, Option<i64>, Option<i64>, String) = sqlx::query_as(
            "SELECT status, desired_generation, expected_generation, idempotency_key \
             FROM operations WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(operation_before.1, Some(5));
        assert_eq!(operation_before.2, Some(1));
        let marker_before: SnapshotMarkerRow = sqlx::query_as(
            "SELECT desired_generation, snapshot_op, snapshot_name, snapshot_operation_id, \
                    requested_by FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let events_before = operation_event_count(&pool, &operation_id).await;
        let probe_calls_before = probe.calls().len();

        let mut replay = first_request;
        replay.meta.as_mut().unwrap().desired_state_version = replayed_generation.to_string();
        let result = service.delete_volume_snapshot(replay, None).await;
        assert!(
            matches!(result, Err(ControlPlaneServiceError::Conflict(ref message))
                if message.contains("desired_generation")),
            "a replay with G={replayed_generation} must conflict instead of mutating the \
             accepted operation: {result:?}"
        );
        assert_eq!(operation_count(&pool).await, 1);
        assert_eq!(
            operation_event_count(&pool, &operation_id).await,
            events_before,
            "a mismatched-G replay must not append an operation event"
        );
        assert_eq!(
            probe.calls().len(),
            probe_calls_before,
            "a mismatched-G replay must be decided from the journal before probing"
        );
        let operation_after: (String, Option<i64>, Option<i64>, String) = sqlx::query_as(
            "SELECT status, desired_generation, expected_generation, idempotency_key \
             FROM operations WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(operation_after, operation_before);
        let marker_after: SnapshotMarkerRow = sqlx::query_as(
            "SELECT desired_generation, snapshot_op, snapshot_name, snapshot_operation_id, \
                    requested_by FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            marker_after, marker_before,
            "a mismatched-G replay must leave the accepted marker untouched"
        );
    }
}

/// A retry that repeats the original explicit dispatch generation remains a
/// valid idempotent replay: only the operation key is reused, and no second
/// operation or probe is needed.
#[tokio::test]
async fn delete_volume_snapshot_core_replay_accepts_matching_explicit_generation() {
    let probe = FixedSnapshotExistenceProbe::new(Ok(true));
    let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_core_snapshot_delete_volume(&pool, "vol-cm-1", "node-cm").await;

    let mut request = delete_snapshot_request("node-cm", "vol-cm-1");
    request.meta.as_mut().unwrap().operation_id = "op-core-matching-g".into();
    request.meta.as_mut().unwrap().desired_state_version = "5".into();
    let first = service
        .delete_volume_snapshot(request.clone(), None)
        .await
        .expect("the first explicit-generation Core delete is accepted");
    let operation_id = first.result.expect("ack result").operation_id;

    let replay = service
        .delete_volume_snapshot(request, None)
        .await
        .expect("the same explicit dispatch generation must replay");
    assert_eq!(
        replay.result.expect("ack result").operation_id,
        operation_id
    );
    assert_eq!(operation_count(&pool).await, 1);
    assert_eq!(
        probe.calls().len(),
        1,
        "a recognized replay must not repeat the accept-time probe"
    );
    let operation: (Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT desired_generation, expected_generation FROM operations \
         WHERE operation_id = ?",
    )
    .bind(&operation_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(operation, (Some(5), Some(1)));
    let marker: (Option<i64>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT desired_generation, snapshot_op, snapshot_operation_id \
         FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(marker, (Some(5), Some("delete".into()), Some(operation_id)));
}

/// Natural replay lookup is safe only while it identifies one operation.
/// Multiple rows sharing `(volume, snapshot, E)` are ambiguous and must not
/// select an arbitrary winner.
#[tokio::test]
async fn delete_volume_snapshot_core_auto_replay_refuses_ambiguous_natural_key() {
    let probe = FixedSnapshotExistenceProbe::new(Ok(true));
    let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_core_snapshot_delete_volume(&pool, "vol-cm-1", "node-cm").await;

    for (operation_id, key, generation) in [
        ("op-ambiguous-a", "request:ambiguous-a", 2_i64),
        ("op-ambiguous-b", "request:ambiguous-b", 3_i64),
    ] {
        sqlx::query(
            "INSERT INTO operations (operation_id, idempotency_key, resource_kind, \
             resource_id, operation_type, status, desired_generation, \
             expected_generation, correlation_id, dispatch_node_id) \
             VALUES (?, ?, 'volume', 'vol-cm-1', 'DeleteVolumeSnapshot', 'Failed', \
                     ?, 1, 'snap-1', 'node-cm')",
        )
        .bind(operation_id)
        .bind(key)
        .bind(generation)
        .execute(&pool)
        .await
        .unwrap();
    }

    let mut request = delete_snapshot_request("node-cm", "vol-cm-1");
    request.meta.as_mut().unwrap().desired_state_version = "auto".into();
    request.meta.as_mut().unwrap().operation_id = String::new();
    let result = service.delete_volume_snapshot(request, None).await;
    assert!(
        matches!(result, Err(ControlPlaneServiceError::Conflict(_))),
        "ambiguous natural replay identity must fail closed: {result:?}"
    );
    assert_eq!(operation_count(&pool).await, 2);
    assert!(
        probe.calls().is_empty(),
        "ambiguous replay must fail before the mutable snapshot probe"
    );
    let marker: Option<String> = sqlx::query_scalar(
        "SELECT snapshot_op FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(marker, None);
}

/// A genuinely new delete of the same name is not a replay merely because
/// the old operation also named that snapshot. With the current observed
/// generation it reaches the normal existence fence and fails closed.
#[tokio::test]
async fn delete_volume_snapshot_core_new_missing_snapshot_still_fails_closed() {
    let probe = FixedSnapshotExistenceProbe::new(Ok(true));
    let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_core_snapshot_delete_volume(&pool, "vol-cm-1", "node-cm").await;

    let mut first_request = delete_snapshot_request("node-cm", "vol-cm-1");
    first_request.meta.as_mut().unwrap().desired_state_version = "auto".into();
    first_request.meta.as_mut().unwrap().operation_id = String::new();
    let first = service
        .delete_volume_snapshot(first_request, None)
        .await
        .expect("the first Core delete is accepted");
    let operation_id = first.result.expect("ack result").operation_id;
    let current_generation: i64 = sqlx::query_scalar(
        "SELECT desired_generation FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    mark_core_snapshot_delete_succeeded(&pool, &operation_id, "vol-cm-1").await;
    probe.set_reply(Ok(false));

    let mut genuinely_new = delete_snapshot_request("node-cm", "vol-cm-1");
    genuinely_new.meta.as_mut().unwrap().desired_state_version = "auto".into();
    genuinely_new.meta.as_mut().unwrap().operation_id = String::new();
    genuinely_new.expected_generation = current_generation as u64;
    let result = service.delete_volume_snapshot(genuinely_new, None).await;
    assert!(
        matches!(result, Err(ControlPlaneServiceError::NotFound(_))),
        "a new delete of an absent snapshot must stay NotFound: {result:?}"
    );
    assert_eq!(operation_count(&pool).await, 1);
    assert_eq!(
        probe.calls().len(),
        2,
        "only the genuinely new request reaches the existence probe"
    );
}

#[tokio::test]
async fn delete_volume_snapshot_core_pre_journal_refusals() {
    // Each case starts from a complete durable Core-managed volume and breaks
    // exactly one precondition. All must refuse before an operation, event,
    // audit, or desired-state marker exists.
    for case in [
        "zero_expected_generation",
        "stale_expected_generation",
        "attached_to_stopped_vm",
        "not_data_volume",
        "unsupported_backend",
        "nfs_export_provenance",
        "missing_owner",
        "missing_snapshot",
        "probe_unavailable",
        "missing_authority",
        "core_native_authority",
        "unknown_authority",
    ] {
        let probe = match case {
            "missing_snapshot" => FixedSnapshotExistenceProbe::new(Ok(false)),
            "probe_unavailable" => FixedSnapshotExistenceProbe::new(Err(())),
            _ => FixedSnapshotExistenceProbe::new(Ok(true)),
        };
        let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
        seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
        seed_core_snapshot_delete_volume(&pool, "vol-cm-1", "node-cm").await;
        let mut request = delete_snapshot_request("node-cm", "vol-cm-1");
        request.meta.as_mut().unwrap().operation_id = format!("op-{case}");

        match case {
            "zero_expected_generation" => request.expected_generation = 0,
            "stale_expected_generation" => request.expected_generation = 2,
            "attached_to_stopped_vm" => {
                seed_vm_authoritative_node(&pool, "vm-stopped", Some("node-cm"), None).await;
                sqlx::query(
                    "UPDATE volume_desired_state SET attached_vm_id = 'vm-stopped' \
                     WHERE volume_id = 'vol-cm-1'",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "not_data_volume" => {
                sqlx::query(
                    "UPDATE volumes SET volume_kind = 'vm-snapshot' WHERE volume_id = 'vol-cm-1'",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "unsupported_backend" => {
                sqlx::query(
                    "UPDATE volumes SET storage_class = 'ceph' WHERE volume_id = 'vol-cm-1'",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "nfs_export_provenance" => {
                sqlx::query(
                    "UPDATE volumes SET storage_class = 'nfs', export_ref = 'export-1' \
                     WHERE volume_id = 'vol-cm-1'",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "missing_owner" => {
                sqlx::query("UPDATE volumes SET owner_id = NULL WHERE volume_id = 'vol-cm-1'")
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            "missing_authority" => {
                sqlx::query(
                    "UPDATE node_inventory SET authority_mode = NULL WHERE node_id = 'node-cm'",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "core_native_authority" => {
                sqlx::query(
                    "UPDATE node_inventory SET authority_mode = 'core-native' \
                     WHERE node_id = 'node-cm'",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "unknown_authority" => {
                sqlx::query(
                    "UPDATE node_inventory SET authority_mode = 'future-mode' \
                     WHERE node_id = 'node-cm'",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            _ => {}
        }

        let result = service.delete_volume_snapshot(request, None).await;
        let expected_case = match case {
            "stale_expected_generation" => "Conflict",
            "zero_expected_generation"
            | "not_data_volume"
            | "unsupported_backend"
            | "nfs_export_provenance" => "InvalidArgument",
            "missing_snapshot" => "NotFound",
            "probe_unavailable" => "NodeUnavailable",
            _ => "FailedPrecondition",
        };
        let actual_case = match &result {
            Err(ControlPlaneServiceError::InvalidArgument(_)) => "InvalidArgument",
            Err(ControlPlaneServiceError::Conflict(_)) => "Conflict",
            Err(ControlPlaneServiceError::FailedPrecondition(_)) => "FailedPrecondition",
            Err(ControlPlaneServiceError::NotFound(_)) => "NotFound",
            Err(ControlPlaneServiceError::NodeUnavailable(_)) => "NodeUnavailable",
            other => panic!("{case}: unexpected result {other:?}"),
        };
        assert_eq!(actual_case, expected_case, "{case}: {result:?}");
        assert_nothing_journaled(&pool, "vol-cm-1").await;
        if matches!(
            case,
            "missing_authority" | "core_native_authority" | "unknown_authority"
        ) {
            assert!(
                probe.calls().is_empty(),
                "{case}: authority must fail closed before the snapshot probe"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Row 3: Core-managed standalone volume restore lifecycle tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn restore_volume_accepts_core_managed_detached_data_volume() {
    let probe = FixedSnapshotExistenceProbe::new(Ok(true));
    let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_core_restore_volume(&pool, "vol-cm-1", "node-cm").await;

    let mut request = core_restore_request("node-cm", "vol-cm-1", 1);
    request.meta.as_mut().unwrap().operation_id = "op-core-restore-1".into();
    request.meta.as_mut().unwrap().desired_state_version = "auto".into();
    // Matching transport provenance is accepted; it must never override the
    // durable row.
    request.backend_class = "local".into();
    request.owner_id = "owner-1".into();
    request.volume_kind = "data".into();
    request.volume_spec_json = br#"{"image_type":"raw","migratable":false}"#.to_vec();
    let ack = service
        .restore_volume(request, None)
        .await
        .expect("Core-managed detached local raw restore must be accepted");
    let operation_id = ack.result.expect("ack result").operation_id;

    let (journal_node, operation_type, stored_e, stored_g, correlation, idempotency_key): (
        Option<String>,
        String,
        Option<i64>,
        Option<i64>,
        Option<String>,
        String,
    ) = sqlx::query_as(
        "SELECT dispatch_node_id, operation_type, expected_generation, desired_generation, \
                correlation_id, idempotency_key FROM operations WHERE operation_id = ?",
    )
    .bind(&operation_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(operation_type, "RestoreVolume");
    assert_eq!(journal_node.as_deref(), Some("node-cm"));
    assert_eq!(stored_e, Some(1));
    assert!(
        stored_g.is_some_and(|generation| generation > 1),
        "auto-reserved dispatch generation must be distinct from E: {stored_g:?}"
    );
    assert_eq!(correlation.as_deref(), Some("snap-1"));
    assert_eq!(idempotency_key, "request:op-core-restore-1");

    let marker: SnapshotMarkerRow = sqlx::query_as(
        "SELECT desired_generation, snapshot_op, snapshot_name, snapshot_operation_id, \
                requested_by FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        marker,
        (
            stored_g,
            Some("restore".to_string()),
            Some("snap-1".to_string()),
            Some(operation_id),
            Some("test-user".to_string()),
        )
    );
    assert_eq!(
        probe.calls(),
        vec![(
            "node-cm".to_string(),
            "vol-cm-1".to_string(),
            "snap-1".to_string(),
            "op-core-restore-1".to_string(),
        )],
        "the existence probe must use durable volume-node placement"
    );
}

#[tokio::test]
async fn restore_volume_core_replays_success_without_probe_or_mutation() {
    for caller_operation_id in [Some("op-core-restore-replay-success"), None] {
        let probe = FixedSnapshotExistenceProbe::new(Ok(true));
        let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
        seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
        seed_core_restore_volume(&pool, "vol-cm-1", "node-cm").await;

        let mut request = core_restore_request("node-cm", "vol-cm-1", 1);
        request.meta.as_mut().unwrap().desired_state_version = "auto".into();
        request.meta.as_mut().unwrap().operation_id =
            caller_operation_id.unwrap_or_default().into();
        let first = service
            .restore_volume(request.clone(), None)
            .await
            .expect("the first Core restore is accepted");
        let operation_id = first.result.expect("ack result").operation_id;
        let stored_generation: i64 =
            sqlx::query_scalar("SELECT desired_generation FROM operations WHERE operation_id = ?")
                .bind(&operation_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(stored_generation > 1);
        mark_core_snapshot_delete_succeeded(&pool, &operation_id, "vol-cm-1").await;
        probe.set_reply(Ok(false));

        let marker_before: SnapshotMarkerRow = sqlx::query_as(
            "SELECT desired_generation, snapshot_op, snapshot_name, snapshot_operation_id, \
                    requested_by FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let operations_before = operation_count(&pool).await;
        let events_before = operation_event_count(&pool, &operation_id).await;
        let probe_calls_before = probe.calls().len();

        let replay = service
            .restore_volume(request, None)
            .await
            .expect("a response-loss retry must replay the recorded success");
        assert_eq!(
            replay.result.expect("ack result").operation_id,
            operation_id
        );
        assert_eq!(operation_count(&pool).await, operations_before);
        assert_eq!(
            operation_event_count(&pool, &operation_id).await,
            events_before,
            "a successful replay must not append a fresh dispatch event"
        );
        assert_eq!(
            probe.calls().len(),
            probe_calls_before,
            "a successful replay must not re-probe the snapshot"
        );
        let marker_after: SnapshotMarkerRow = sqlx::query_as(
            "SELECT desired_generation, snapshot_op, snapshot_name, snapshot_operation_id, \
                    requested_by FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(marker_after, marker_before);
        assert_eq!(marker_after.1, None);
        assert_eq!(marker_after.3, None);
    }
}

/// An authority downgrade must not make an already-journaled Core restore
/// fall through the legacy accept path and rewrite the journal/marker.
#[tokio::test]
async fn restore_volume_core_replay_after_legacy_downgrade_is_refused_without_mutation() {
    for caller_operation_id in [Some("op-core-restore-downgrade"), None] {
        let probe = FixedSnapshotExistenceProbe::new(Ok(true));
        let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
        seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
        seed_core_restore_volume(&pool, "vol-cm-1", "node-cm").await;

        let mut request = core_restore_request("node-cm", "vol-cm-1", 1);
        request.meta.as_mut().unwrap().desired_state_version = "auto".into();
        request.meta.as_mut().unwrap().operation_id =
            caller_operation_id.unwrap_or_default().into();
        let first = service
            .restore_volume(request.clone(), None)
            .await
            .expect("the Core restore is accepted");
        let operation_id = first.result.expect("ack result").operation_id;

        sqlx::query(
            "UPDATE node_inventory SET authority_mode = 'legacy' WHERE node_id = 'node-cm'",
        )
        .execute(&pool)
        .await
        .unwrap();

        let operation_before: (String, Option<i64>, Option<i64>, Option<String>, String) =
            sqlx::query_as(
                "SELECT status, desired_generation, expected_generation, correlation_id, \
                        idempotency_key FROM operations WHERE operation_id = ?",
            )
            .bind(&operation_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        let marker_before: SnapshotMarkerRow = sqlx::query_as(
            "SELECT desired_generation, snapshot_op, snapshot_name, snapshot_operation_id, \
                    requested_by FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let events_before = operation_event_count(&pool, &operation_id).await;
        let probe_calls_before = probe.calls().len();

        let result = service.restore_volume(request, None).await;
        assert!(
            matches!(result, Err(ControlPlaneServiceError::Conflict(ref message))
                if message.contains("Core-managed") && message.contains("legacy")),
            "downgraded Core restore replay must fail closed, got {result:?}"
        );
        assert_eq!(operation_count(&pool).await, 1);
        assert_eq!(
            operation_event_count(&pool, &operation_id).await,
            events_before,
            "the refused replay must not append an operation event"
        );
        assert_eq!(
            probe.calls().len(),
            probe_calls_before,
            "the authority downgrade must be decided before any mutable probe"
        );
        let operation_after: (String, Option<i64>, Option<i64>, Option<String>, String) =
            sqlx::query_as(
                "SELECT status, desired_generation, expected_generation, correlation_id, \
                        idempotency_key FROM operations WHERE operation_id = ?",
            )
            .bind(&operation_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(operation_after, operation_before);
        let marker_after: SnapshotMarkerRow = sqlx::query_as(
            "SELECT desired_generation, snapshot_op, snapshot_name, snapshot_operation_id, \
                    requested_by FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            marker_after, marker_before,
            "the refused replay must leave the Core marker untouched"
        );
    }
}

#[tokio::test]
async fn restore_volume_core_retry_failed_reuses_journal_identity() {
    for caller_operation_id in [Some("op-core-restore-retry-failed"), None] {
        let probe = FixedSnapshotExistenceProbe::new(Ok(true));
        let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
        seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
        seed_core_restore_volume(&pool, "vol-cm-1", "node-cm").await;

        let mut request = core_restore_request("node-cm", "vol-cm-1", 1);
        request.meta.as_mut().unwrap().desired_state_version = "auto".into();
        request.meta.as_mut().unwrap().operation_id =
            caller_operation_id.unwrap_or_default().into();
        let first = service
            .restore_volume(request.clone(), None)
            .await
            .expect("the first Core restore is accepted");
        let operation_id = first.result.expect("ack result").operation_id;
        sqlx::query(
            "UPDATE operations SET status = 'Failed', error_code = 'AGENT_UNAVAILABLE' \
             WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .execute(&pool)
        .await
        .unwrap();
        probe.set_reply(Err(()));

        let retry = service
            .restore_volume(request, None)
            .await
            .expect("a retryable failure must reuse the journaled operation");
        assert_eq!(retry.result.expect("ack result").operation_id, operation_id);
        assert_eq!(operation_count(&pool).await, 1);
        assert_eq!(
            probe.calls().len(),
            1,
            "retry must reuse the accept journal, not re-run the mutable probe"
        );
        let (status, desired_generation, expected_generation): (String, i64, i64) = sqlx::query_as(
            "SELECT status, desired_generation, expected_generation \
             FROM operations WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(status, "Accepted");
        assert!(desired_generation > expected_generation);
        assert_eq!(expected_generation, 1);
        let marker: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT snapshot_op, snapshot_name, snapshot_operation_id \
             FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            marker,
            (
                Some("restore".into()),
                Some("snap-1".into()),
                Some(operation_id)
            )
        );
    }
}

#[tokio::test]
async fn restore_volume_core_replay_refuses_terminal_non_success() {
    for (status, error_code) in [
        ("Failed", Some("NODE_REMOVED")),
        ("Rejected", None),
        ("Cancelled", None),
        ("Stale", None),
        ("Conflict", None),
    ] {
        let probe = FixedSnapshotExistenceProbe::new(Ok(true));
        let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
        seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
        seed_core_restore_volume(&pool, "vol-cm-1", "node-cm").await;

        let mut request = core_restore_request("node-cm", "vol-cm-1", 1);
        request.meta.as_mut().unwrap().desired_state_version = "auto".into();
        request.meta.as_mut().unwrap().operation_id =
            format!("op-restore-terminal-{}", status.to_ascii_lowercase());
        let first = service
            .restore_volume(request.clone(), None)
            .await
            .expect("the first Core restore is accepted");
        let operation_id = first.result.expect("ack result").operation_id;
        sqlx::query("UPDATE operations SET status = ?, error_code = ? WHERE operation_id = ?")
            .bind(status)
            .bind(error_code)
            .bind(&operation_id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE volume_desired_state SET snapshot_op = NULL, snapshot_name = NULL, \
             snapshot_operation_id = NULL WHERE volume_id = 'vol-cm-1'",
        )
        .execute(&pool)
        .await
        .unwrap();
        probe.set_reply(Err(()));
        let events_before = operation_event_count(&pool, &operation_id).await;

        let result = service.restore_volume(request, None).await;
        assert!(
            result.is_err(),
            "{status}/{error_code:?} must not acknowledge a terminal non-success: {result:?}"
        );
        if status == "Failed" && error_code == Some("NODE_REMOVED") {
            assert!(
                matches!(
                    &result,
                    Err(ControlPlaneServiceError::ClusterApi { code, message, .. })
                        if code == "NODE_NOT_FOUND" && message.contains("removed")
                ),
                "NODE_REMOVED keeps its dedicated admission refusal: {result:?}"
            );
        }
        assert_eq!(operation_count(&pool).await, 1);
        assert_eq!(
            operation_event_count(&pool, &operation_id).await,
            events_before,
            "{status}/{error_code:?} must not append a dispatch event"
        );
        assert_eq!(
            probe.calls().len(),
            1,
            "{status}/{error_code:?} must be decided from the journal before probing"
        );
        let marker: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT snapshot_op, snapshot_name, snapshot_operation_id \
             FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(marker, (None, None, None));
        let stored_status: String =
            sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
                .bind(&operation_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(stored_status, status);
    }
}

#[tokio::test]
async fn restore_volume_core_replay_conflicts_on_mismatched_identity() {
    let probe = FixedSnapshotExistenceProbe::new(Ok(true));
    let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_core_restore_volume(&pool, "vol-cm-1", "node-cm").await;

    let mut first_request = core_restore_request("node-cm", "vol-cm-1", 1);
    first_request.meta.as_mut().unwrap().desired_state_version = "auto".into();
    first_request.meta.as_mut().unwrap().operation_id = "op-core-restore-replay-identity".into();
    service
        .restore_volume(first_request.clone(), None)
        .await
        .expect("the first Core restore is accepted");
    let probe_calls_before = probe.calls().len();

    let mut wrong_name = first_request.clone();
    wrong_name.snapshot_name = "snap-other".into();
    let result = service.restore_volume(wrong_name, None).await;
    assert!(
        matches!(result, Err(ControlPlaneServiceError::Conflict(_))),
        "same caller operation id with another snapshot must conflict: {result:?}"
    );

    let mut wrong_generation = first_request;
    wrong_generation.expected_generation = 2;
    let result = service.restore_volume(wrong_generation, None).await;
    assert!(
        matches!(result, Err(ControlPlaneServiceError::Conflict(_))),
        "same caller operation id with another observed generation must conflict: {result:?}"
    );
    assert_eq!(
        probe.calls().len(),
        probe_calls_before,
        "identity conflicts must be decided from the journal before probing"
    );
    assert_eq!(operation_count(&pool).await, 1);
    let stored_name: String = sqlx::query_scalar(
        "SELECT snapshot_name FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored_name, "snap-1");
}

#[tokio::test]
async fn restore_volume_core_replay_rejects_mismatched_dispatch_generation() {
    for replayed_generation in [4_u64, 6] {
        let probe = FixedSnapshotExistenceProbe::new(Ok(true));
        let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
        seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
        seed_core_restore_volume(&pool, "vol-cm-1", "node-cm").await;

        let mut first_request = core_restore_request("node-cm", "vol-cm-1", 1);
        first_request.meta.as_mut().unwrap().operation_id =
            format!("op-core-restore-dispatch-generation-{replayed_generation}");
        first_request.meta.as_mut().unwrap().desired_state_version = "5".into();
        let first = service
            .restore_volume(first_request.clone(), None)
            .await
            .expect("the explicitly-generated Core restore is accepted");
        let operation_id = first.result.expect("ack result").operation_id;

        let operation_before: (String, Option<i64>, Option<i64>, String) = sqlx::query_as(
            "SELECT status, desired_generation, expected_generation, idempotency_key \
             FROM operations WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(operation_before.1, Some(5));
        assert_eq!(operation_before.2, Some(1));
        let marker_before: SnapshotMarkerRow = sqlx::query_as(
            "SELECT desired_generation, snapshot_op, snapshot_name, snapshot_operation_id, \
                    requested_by FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let events_before = operation_event_count(&pool, &operation_id).await;
        let probe_calls_before = probe.calls().len();

        let mut replay = first_request;
        replay.meta.as_mut().unwrap().desired_state_version = replayed_generation.to_string();
        let result = service.restore_volume(replay, None).await;
        assert!(
            matches!(result, Err(ControlPlaneServiceError::Conflict(ref message))
                if message.contains("desired_generation")),
            "a replay with G={replayed_generation} must conflict instead of mutating the \
             accepted operation: {result:?}"
        );
        assert_eq!(operation_count(&pool).await, 1);
        assert_eq!(
            operation_event_count(&pool, &operation_id).await,
            events_before,
            "a mismatched-G replay must not append an operation event"
        );
        assert_eq!(
            probe.calls().len(),
            probe_calls_before,
            "a mismatched-G replay must be decided from the journal before probing"
        );
        let operation_after: (String, Option<i64>, Option<i64>, String) = sqlx::query_as(
            "SELECT status, desired_generation, expected_generation, idempotency_key \
             FROM operations WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(operation_after, operation_before);
        let marker_after: SnapshotMarkerRow = sqlx::query_as(
            "SELECT desired_generation, snapshot_op, snapshot_name, snapshot_operation_id, \
                    requested_by FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            marker_after, marker_before,
            "a mismatched-G replay must leave the accepted marker untouched"
        );
    }
}

#[tokio::test]
async fn restore_volume_core_replay_accepts_matching_explicit_generation() {
    let probe = FixedSnapshotExistenceProbe::new(Ok(true));
    let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_core_restore_volume(&pool, "vol-cm-1", "node-cm").await;

    let mut request = core_restore_request("node-cm", "vol-cm-1", 1);
    request.meta.as_mut().unwrap().operation_id = "op-core-restore-matching-g".into();
    request.meta.as_mut().unwrap().desired_state_version = "5".into();
    let first = service
        .restore_volume(request.clone(), None)
        .await
        .expect("the first explicit-generation Core restore is accepted");
    let operation_id = first.result.expect("ack result").operation_id;

    let replay = service
        .restore_volume(request, None)
        .await
        .expect("the same explicit dispatch generation must replay");
    assert_eq!(
        replay.result.expect("ack result").operation_id,
        operation_id
    );
    assert_eq!(operation_count(&pool).await, 1);
    assert_eq!(
        probe.calls().len(),
        1,
        "a recognized replay must not repeat the accept-time probe"
    );
    let operation: (Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT desired_generation, expected_generation FROM operations \
         WHERE operation_id = ?",
    )
    .bind(&operation_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(operation, (Some(5), Some(1)));
    let marker: (Option<i64>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT desired_generation, snapshot_op, snapshot_operation_id \
         FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        marker,
        (Some(5), Some("restore".to_string()), Some(operation_id))
    );
}

#[tokio::test]
async fn restore_volume_core_auto_replay_refuses_ambiguous_natural_key() {
    let probe = FixedSnapshotExistenceProbe::new(Ok(true));
    let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_core_restore_volume(&pool, "vol-cm-1", "node-cm").await;

    for (operation_id, key, generation) in [
        (
            "op-restore-ambiguous-a",
            "request:restore-ambiguous-a",
            2_i64,
        ),
        (
            "op-restore-ambiguous-b",
            "request:restore-ambiguous-b",
            3_i64,
        ),
    ] {
        sqlx::query(
            "INSERT INTO operations (operation_id, idempotency_key, resource_kind, \
             resource_id, operation_type, status, desired_generation, \
             expected_generation, correlation_id, dispatch_node_id) \
             VALUES (?, ?, 'volume', 'vol-cm-1', 'RestoreVolume', 'Failed', \
                     ?, 1, 'snap-1', 'node-cm')",
        )
        .bind(operation_id)
        .bind(key)
        .bind(generation)
        .execute(&pool)
        .await
        .unwrap();
    }

    let mut request = core_restore_request("node-cm", "vol-cm-1", 1);
    request.meta.as_mut().unwrap().desired_state_version = "auto".into();
    request.meta.as_mut().unwrap().operation_id = String::new();
    let result = service.restore_volume(request, None).await;
    assert!(
        matches!(result, Err(ControlPlaneServiceError::Conflict(_))),
        "ambiguous natural replay identity must fail closed: {result:?}"
    );
    assert_eq!(operation_count(&pool).await, 2);
    assert!(
        probe.calls().is_empty(),
        "ambiguous replay must fail before the mutable snapshot probe"
    );
    let marker: Option<String> = sqlx::query_scalar(
        "SELECT snapshot_op FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(marker, None);
}

#[tokio::test]
async fn restore_volume_core_new_missing_snapshot_still_fails_closed() {
    let probe = FixedSnapshotExistenceProbe::new(Ok(true));
    let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_core_restore_volume(&pool, "vol-cm-1", "node-cm").await;

    let mut first_request = core_restore_request("node-cm", "vol-cm-1", 1);
    first_request.meta.as_mut().unwrap().desired_state_version = "auto".into();
    first_request.meta.as_mut().unwrap().operation_id = String::new();
    let first = service
        .restore_volume(first_request, None)
        .await
        .expect("the first Core restore is accepted");
    let operation_id = first.result.expect("ack result").operation_id;
    let current_generation: i64 = sqlx::query_scalar(
        "SELECT desired_generation FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    mark_core_snapshot_delete_succeeded(&pool, &operation_id, "vol-cm-1").await;
    probe.set_reply(Ok(false));

    let mut genuinely_new = core_restore_request("node-cm", "vol-cm-1", current_generation as u64);
    genuinely_new.meta.as_mut().unwrap().desired_state_version = "auto".into();
    genuinely_new.meta.as_mut().unwrap().operation_id = String::new();
    let result = service.restore_volume(genuinely_new, None).await;
    assert!(
        matches!(result, Err(ControlPlaneServiceError::NotFound(_))),
        "a new restore of an absent snapshot must stay NotFound: {result:?}"
    );
    assert_eq!(operation_count(&pool).await, 1);
    assert_eq!(
        probe.calls().len(),
        2,
        "only the genuinely new request reaches the existence probe"
    );
}

#[tokio::test]
async fn restore_volume_core_pre_journal_refusals() {
    // Each case starts from a complete durable Core-managed volume and breaks
    // exactly one precondition. All must refuse before an operation, event,
    // audit, or desired-state marker exists.
    for case in [
        "zero_expected_generation",
        "unpersistable_expected_generation",
        "stale_expected_generation",
        "attached_to_stopped_vm",
        "not_data_volume",
        "unsupported_backend",
        "nfs_export_provenance",
        "qcow2_image_type",
        "unknown_image_type",
        "missing_owner",
        "unsafe_owner",
        "missing_desired_state",
        "marker_conflict",
        "lease_live",
        "non_canonical_snapshot",
        "long_snapshot_name",
        "missing_snapshot",
        "probe_unavailable",
        "missing_authority",
        "core_native_authority",
        "unknown_authority",
    ] {
        let probe = match case {
            "missing_snapshot" => FixedSnapshotExistenceProbe::new(Ok(false)),
            "probe_unavailable" => FixedSnapshotExistenceProbe::new(Err(())),
            _ => FixedSnapshotExistenceProbe::new(Ok(true)),
        };
        let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
        seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
        seed_core_restore_volume(&pool, "vol-cm-1", "node-cm").await;
        let mut request = core_restore_request("node-cm", "vol-cm-1", 1);
        request.meta.as_mut().unwrap().operation_id = format!("op-restore-{case}");

        match case {
            "zero_expected_generation" => request.expected_generation = 0,
            "unpersistable_expected_generation" => {
                request.expected_generation = i64::MAX as u64 + 1;
            }
            "stale_expected_generation" => request.expected_generation = 2,
            "attached_to_stopped_vm" => {
                seed_vm_authoritative_node(&pool, "vm-stopped", Some("node-cm"), None).await;
                sqlx::query(
                    "UPDATE volume_desired_state SET attached_vm_id = 'vm-stopped' \
                     WHERE volume_id = 'vol-cm-1'",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "not_data_volume" => {
                sqlx::query(
                    "UPDATE volumes SET volume_kind = 'vm-snapshot' WHERE volume_id = 'vol-cm-1'",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "unsupported_backend" => {
                sqlx::query(
                    "UPDATE volumes SET storage_class = 'ceph' WHERE volume_id = 'vol-cm-1'",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "nfs_export_provenance" => {
                sqlx::query(
                    "UPDATE volumes SET storage_class = 'nfs', export_ref = 'export-1' \
                     WHERE volume_id = 'vol-cm-1'",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "qcow2_image_type" => {
                sqlx::query("UPDATE volumes SET image_type = 'qcow2' WHERE volume_id = 'vol-cm-1'")
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            "unknown_image_type" => {
                sqlx::query(
                    "UPDATE volumes SET image_type = 'future-image' WHERE volume_id = 'vol-cm-1'",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "missing_owner" => {
                sqlx::query("UPDATE volumes SET owner_id = NULL WHERE volume_id = 'vol-cm-1'")
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            "unsafe_owner" => {
                sqlx::query(
                    "UPDATE volumes SET owner_id = 'unsafe owner!' WHERE volume_id = 'vol-cm-1'",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "missing_desired_state" => {
                sqlx::query("DELETE FROM volume_desired_state WHERE volume_id = 'vol-cm-1'")
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            "marker_conflict" => {
                sqlx::query(
                    "UPDATE volume_desired_state SET snapshot_op = 'create', \
                     snapshot_name = 'other', snapshot_operation_id = 'op-other' \
                     WHERE volume_id = 'vol-cm-1'",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "lease_live" => {
                seed_live_volume_lease(&pool, "vol-cm-1", "node-cm").await;
            }
            "non_canonical_snapshot" => {
                request.snapshot_name = "snap/evil".into();
            }
            "long_snapshot_name" => {
                request.snapshot_name = "a".repeat(256);
            }
            "missing_authority" => {
                sqlx::query(
                    "UPDATE node_inventory SET authority_mode = NULL WHERE node_id = 'node-cm'",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "core_native_authority" => {
                sqlx::query(
                    "UPDATE node_inventory SET authority_mode = 'core-native' \
                     WHERE node_id = 'node-cm'",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "unknown_authority" => {
                sqlx::query(
                    "UPDATE node_inventory SET authority_mode = 'future-mode' \
                     WHERE node_id = 'node-cm'",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            _ => {}
        }

        let result = service.restore_volume(request, None).await;
        let expected_case = match case {
            "stale_expected_generation" | "marker_conflict" => "Conflict",
            "zero_expected_generation"
            | "unpersistable_expected_generation"
            | "attached_to_stopped_vm"
            | "not_data_volume"
            | "unsupported_backend"
            | "nfs_export_provenance"
            | "qcow2_image_type"
            | "unknown_image_type"
            | "non_canonical_snapshot"
            | "long_snapshot_name" => "InvalidArgument",
            "missing_snapshot" => "NotFound",
            "probe_unavailable" => "NodeUnavailable",
            _ => "FailedPrecondition",
        };
        let actual_case = match &result {
            Err(ControlPlaneServiceError::InvalidArgument(_)) => "InvalidArgument",
            Err(ControlPlaneServiceError::Conflict(_)) => "Conflict",
            Err(ControlPlaneServiceError::FailedPrecondition(_)) => "FailedPrecondition",
            Err(ControlPlaneServiceError::NotFound(_)) => "NotFound",
            Err(ControlPlaneServiceError::NodeUnavailable(_)) => "NodeUnavailable",
            other => panic!("{case}: unexpected result {other:?}"),
        };
        assert_eq!(actual_case, expected_case, "{case}: {result:?}");
        if case == "marker_conflict" {
            let ops: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(ops, 0, "a rejected request must not journal an operation");
            let marker: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
                "SELECT snapshot_op, snapshot_name, snapshot_operation_id \
                 FROM volume_desired_state WHERE volume_id = 'vol-cm-1'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(
                marker,
                (
                    Some("create".to_string()),
                    Some("other".to_string()),
                    Some("op-other".to_string())
                ),
                "the refused restore must not steal or rewrite the existing marker"
            );
        } else {
            assert_nothing_journaled(&pool, "vol-cm-1").await;
        }
        let expected_probe_calls =
            usize::from(matches!(case, "missing_snapshot" | "probe_unavailable"));
        assert_eq!(
            probe.calls().len(),
            expected_probe_calls,
            "{case}: only existence observation cases may reach the probe"
        );
    }
}

#[tokio::test]
async fn restore_volume_core_rejects_contradictory_request_provenance() {
    type RequestMutation = fn(&mut proto::RestoreVolumeRequest);
    let cases: [(&str, RequestMutation); 13] = [
        ("backend_mismatch", |r| r.backend_class = "ceph".into()),
        ("owner_mismatch", |r| r.owner_id = "other-owner".into()),
        ("kind_mismatch", |r| r.volume_kind = "boot".into()),
        ("spec_invalid_json", |r| {
            r.volume_spec_json = b"not-json".to_vec();
        }),
        ("spec_not_object", |r| {
            r.volume_spec_json = b"[]".to_vec();
        }),
        ("spec_nfs_key", |r| {
            r.volume_spec_json = br#"{"nfs":{}}"#.to_vec();
        }),
        ("spec_nfs_substring", |r| {
            r.volume_spec_json = br#"{"nfs_mount":"x"}"#.to_vec();
        }),
        ("spec_export_ref", |r| {
            r.volume_spec_json = br#"{"export_ref":"export-1"}"#.to_vec();
        }),
        ("spec_unknown_field", |r| {
            r.volume_spec_json = br#"{"backend_class":"local"}"#.to_vec();
        }),
        ("spec_image_type_type", |r| {
            r.volume_spec_json = br#"{"image_type":123}"#.to_vec();
        }),
        ("spec_image_type_mismatch", |r| {
            r.volume_spec_json = br#"{"image_type":"qcow2"}"#.to_vec();
        }),
        ("spec_image_type_invalid", |r| {
            r.volume_spec_json = br#"{"image_type":"future-image"}"#.to_vec();
        }),
        ("spec_migratable_value", |r| {
            r.volume_spec_json = br#"{"migratable":true}"#.to_vec();
        }),
    ];
    for (case, mutate) in cases {
        let probe = FixedSnapshotExistenceProbe::new(Ok(true));
        let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
        seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
        seed_core_restore_volume(&pool, "vol-cm-1", "node-cm").await;
        let mut request = core_restore_request("node-cm", "vol-cm-1", 1);
        request.meta.as_mut().unwrap().operation_id = format!("op-provenance-{case}");
        mutate(&mut request);

        let result = service.restore_volume(request, None).await;
        assert!(
            matches!(result, Err(ControlPlaneServiceError::InvalidArgument(_))),
            "{case}: contradictory provenance must be refused pre-journal: {result:?}"
        );
        assert_nothing_journaled(&pool, "vol-cm-1").await;
        assert!(
            probe.calls().is_empty(),
            "{case}: provenance validation must precede the snapshot probe"
        );
    }

    // Wrong JSON types for the two allowed fields are also refused.
    for (case, spec) in [
        (
            "spec_migratable_type",
            br#"{"migratable":"yes"}"#.as_slice(),
        ),
        (
            "spec_image_type_null_ok_only",
            br#"{"image_type":null}"#.as_slice(),
        ),
    ] {
        let probe = FixedSnapshotExistenceProbe::new(Ok(true));
        let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
        seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
        seed_core_restore_volume(&pool, "vol-cm-1", "node-cm").await;
        let mut request = core_restore_request("node-cm", "vol-cm-1", 1);
        request.meta.as_mut().unwrap().operation_id = format!("op-provenance-{case}");
        request.volume_spec_json = spec.to_vec();

        let result = service.restore_volume(request, None).await;
        if case == "spec_image_type_null_ok_only" {
            assert!(
                result.is_ok(),
                "a null image_type in transport spec is allowed when durable provenance is raw: {result:?}"
            );
        } else {
            assert!(
                matches!(result, Err(ControlPlaneServiceError::InvalidArgument(_))),
                "{case}: wrong spec value type must be refused pre-journal: {result:?}"
            );
            assert_nothing_journaled(&pool, "vol-cm-1").await;
        }
        assert!(
            probe.calls().is_empty() || case == "spec_image_type_null_ok_only",
            "{case}: invalid provenance must not reach the probe"
        );
    }
}

#[tokio::test]
async fn restore_volume_accepts_legacy_and_threads_snapshot_name() {
    // E04 live-leg regression: RestoreVolume dispatches its snapshot name
    // from `operations.correlation_id`. A NULL column meant an empty name
    // and a terminal agent refusal on every legacy restore.
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
    seed_volume_on_node(&pool, "vol-leg-1", "node-leg").await;

    let mut request = restore_request("node-leg", "vol-leg-1");
    // The legacy wire predates the Core generation fence. Zero means "not
    // supplied" and must remain accepted; legacy journals no precondition.
    request.expected_generation = 0;
    let ack = service
        .restore_volume(request, None)
        .await
        .expect("legacy restore must be accepted");
    assert_eq!(ack.result.expect("ack result").status, "OK");

    let (status, expected_generation): (String, Option<i64>) = sqlx::query_as(
        "SELECT status, expected_generation FROM operations \
         WHERE operation_type = 'RestoreVolume'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "Accepted");
    assert_eq!(
        expected_generation, None,
        "legacy restore must preserve the historical E=NULL journal"
    );
    let correlation: Option<String> = sqlx::query_scalar(
        "SELECT correlation_id FROM operations WHERE operation_type = 'RestoreVolume'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        correlation.as_deref(),
        Some("snap-1"),
        "the accepted restore must carry its dispatch payload in correlation_id"
    );
}

#[tokio::test]
async fn delete_volume_snapshot_accepts_legacy_and_threads_snapshot_name() {
    // E04 live-leg regression: DeleteVolumeSnapshot dispatches its snapshot
    // name from `operations.correlation_id` (see restore above).
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
    seed_volume_on_node(&pool, "vol-leg-1", "node-leg").await;

    let mut request = delete_snapshot_request("node-leg", "vol-leg-1");
    // The legacy wire predates the Core generation fence. Zero means "not
    // supplied" and must remain accepted; legacy journals no precondition.
    request.expected_generation = 0;
    let ack = service
        .delete_volume_snapshot(request, None)
        .await
        .expect("legacy snapshot deletion must be accepted without a generation");
    assert_eq!(ack.result.expect("ack result").status, "OK");

    let (status, expected_generation): (String, Option<i64>) = sqlx::query_as(
        "SELECT status, expected_generation FROM operations \
         WHERE operation_type = 'DeleteVolumeSnapshot'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "Accepted");
    assert_eq!(
        expected_generation, None,
        "legacy acceptance must preserve the historical E=NULL journal"
    );
    let correlation: Option<String> = sqlx::query_scalar(
        "SELECT correlation_id FROM operations WHERE operation_type = 'DeleteVolumeSnapshot'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        correlation.as_deref(),
        Some("snap-1"),
        "the accepted snapshot deletion must carry its dispatch payload in correlation_id"
    );
}

// ---------------------------------------------------------------------------
// Row 4: Core-managed VM RestoreSnapshot lifecycle tests
// ---------------------------------------------------------------------------

fn restore_snapshot_request(node: &str, vm: &str) -> proto::RestoreSnapshotRequest {
    proto::RestoreSnapshotRequest {
        meta: Some(snapshot_family_meta(node)),
        node_id: node.into(),
        vm_id: vm.into(),
        source: "vm-snap-1".into(),
        expected_generation: 0,
    }
}

fn core_restore_snapshot_request(
    node: &str,
    vm: &str,
    expected_generation: u64,
) -> proto::RestoreSnapshotRequest {
    let mut request = restore_snapshot_request(node, vm);
    request.expected_generation = expected_generation;
    request
}

async fn seed_restore_snapshot_vm(pool: &StorePool, vm_id: &str, node_id: &str) {
    sqlx::query("INSERT INTO vms (vm_id, display_name, node_id) VALUES (?, ?, ?)")
        .bind(vm_id)
        .bind(vm_id)
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO vm_desired_state \
         (vm_id, desired_generation, desired_power_state, target_node_id) \
         VALUES (?, 1, 'Stopped', ?)",
    )
    .bind(vm_id)
    .bind(node_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, health_status, node_id) \
         VALUES (?, 1, 'Stopped', 'healthy', ?)",
    )
    .bind(vm_id)
    .bind(node_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn vm_desired_power_and_generation(pool: &StorePool, vm_id: &str) -> (i64, Option<String>) {
    sqlx::query_as(
        "SELECT desired_generation, desired_power_state \
         FROM vm_desired_state WHERE vm_id = ?",
    )
    .bind(vm_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn assert_nothing_journaled_vm(pool: &StorePool, vm_id: &str) {
    let ops = operation_count(pool).await;
    assert_eq!(ops, 0, "a rejected request must not journal an operation");
    assert_eq!(
        vm_desired_power_and_generation(pool, vm_id).await,
        (1, Some("Stopped".to_string())),
        "a rejected VM restore must not mutate vm_desired_state"
    );
}

#[tokio::test]
async fn restore_snapshot_accepts_legacy_and_threads_source() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-vm-home", Some("legacy")).await;
    seed_node_with_authority_mode(&pool, "node-request", Some("legacy")).await;
    seed_restore_snapshot_vm(&pool, "vm-leg-1", "node-vm-home").await;

    let mut request = restore_snapshot_request("node-request", "vm-leg-1");
    request.source = "snap-legacy-1".into();
    request.expected_generation = 0;
    let ack = service
        .restore_snapshot(request, None)
        .await
        .expect("legacy VM snapshot restore must be accepted");
    assert_eq!(ack.result.expect("ack result").status, "OK");

    let (operation_type, status, expected_generation, correlation, dispatch_node): (
        String,
        String,
        Option<i64>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT operation_type, status, expected_generation, correlation_id, dispatch_node_id \
         FROM operations WHERE operation_type = 'RestoreSnapshot'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(operation_type, "RestoreSnapshot");
    assert_eq!(status, "Accepted");
    assert_eq!(
        expected_generation, None,
        "legacy restore must preserve the historical E=NULL journal"
    );
    assert_eq!(
        correlation.as_deref(),
        Some("snap-legacy-1"),
        "the accepted legacy restore must carry its raw source in correlation_id"
    );
    assert_eq!(
        dispatch_node, None,
        "legacy acceptance keeps the historical generic-create NULL dispatch node"
    );
    assert_eq!(
        vm_desired_power_and_generation(&pool, "vm-leg-1").await,
        (1, Some("Stopped".to_string()))
    );
}

#[tokio::test]
async fn restore_snapshot_fails_closed_without_explicit_authority() {
    for case in [
        "null_authority",
        "no_inventory",
        "core_native_authority",
        "unknown_authority",
    ] {
        let (service, pool) = snapshot_family_test_service().await;
        let node_id = "node-rs-auth";
        let vm_id = "vm-rs-auth";
        match case {
            "null_authority" => {
                seed_node_with_authority_mode(&pool, node_id, None).await;
            }
            "no_inventory" => {
                seed_node_without_inventory(&pool, node_id).await;
            }
            "core_native_authority" => {
                seed_node_with_authority_mode(&pool, node_id, Some("core-native")).await;
            }
            "unknown_authority" => {
                seed_node_with_authority_mode(&pool, node_id, Some("future-mode")).await;
            }
            _ => unreachable!(),
        }
        seed_restore_snapshot_vm(&pool, vm_id, node_id).await;

        let result = service
            .restore_snapshot(restore_snapshot_request(node_id, vm_id), None)
            .await;
        assert!(
            matches!(result, Err(ControlPlaneServiceError::FailedPrecondition(_))),
            "{case}: non-explicit VM restore authority must fail closed, got {result:?}"
        );
        assert_nothing_journaled_vm(&pool, vm_id).await;
    }
}

type RestoreSnapshotOperationRow = (
    String,
    String,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<String>,
    String,
);

#[tokio::test]
async fn restore_snapshot_accepts_core_managed_vm() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_restore_snapshot_vm(&pool, "vm-cm-1", "node-cm").await;

    let mut request = core_restore_snapshot_request("node-advisory", "vm-cm-1", 1);
    request.source = "snap-vm-1".into();
    request.meta.as_mut().unwrap().operation_id = "op-core-restore-snapshot-1".into();
    request.meta.as_mut().unwrap().desired_state_version = "auto".into();
    let ack = service
        .restore_snapshot(request, None)
        .await
        .expect("Core-managed VM snapshot restore must be accepted");
    let operation_id = ack.result.expect("ack result").operation_id;

    let (
        resource_kind,
        operation_type,
        journal_node,
        stored_e,
        stored_g,
        correlation,
        idempotency_key,
    ): RestoreSnapshotOperationRow = sqlx::query_as(
        "SELECT resource_kind, operation_type, dispatch_node_id, expected_generation, \
                desired_generation, correlation_id, idempotency_key \
         FROM operations WHERE operation_id = ?",
    )
    .bind(&operation_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(resource_kind, "vm");
    assert_eq!(operation_type, "RestoreSnapshot");
    assert_eq!(
        journal_node.as_deref(),
        Some("node-cm"),
        "Core dispatch must bind the durable VM node, not the advisory request node"
    );
    assert_eq!(stored_e, Some(1));
    assert!(
        stored_g.is_some_and(|generation| generation > 1),
        "auto-reserved dispatch generation must be distinct from E: {stored_g:?}"
    );
    assert_eq!(correlation.as_deref(), Some("snap-vm-1"));
    assert_eq!(idempotency_key, "request:op-core-restore-snapshot-1");
    assert_eq!(
        vm_desired_power_and_generation(&pool, "vm-cm-1").await,
        (1, Some("Stopped".to_string())),
        "VM snapshot restore is journal-only and must not write/bump desired state"
    );
}

#[tokio::test]
async fn restore_snapshot_core_replays_success_without_writes() {
    for caller_operation_id in [Some("op-core-rs-replay-success"), None] {
        let (service, pool) = snapshot_family_test_service().await;
        seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
        seed_restore_snapshot_vm(&pool, "vm-cm-1", "node-cm").await;

        let mut request = core_restore_snapshot_request("node-cm", "vm-cm-1", 1);
        request.meta.as_mut().unwrap().desired_state_version = "auto".into();
        request.meta.as_mut().unwrap().operation_id =
            caller_operation_id.unwrap_or_default().into();
        let first = service
            .restore_snapshot(request.clone(), None)
            .await
            .expect("the first Core restore is accepted");
        let operation_id = first.result.expect("ack result").operation_id;
        sqlx::query(
            "UPDATE operations SET status = 'Succeeded', error_code = NULL, \
             error_message = NULL WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .execute(&pool)
        .await
        .unwrap();
        // Advance the VM state after success to prove replay precedes the
        // accept-time generation/power gates and performs no writes.
        sqlx::query(
            "UPDATE vm_desired_state SET desired_generation = 2, \
             desired_power_state = 'Running' WHERE vm_id = 'vm-cm-1'",
        )
        .execute(&pool)
        .await
        .unwrap();

        let state_before = vm_desired_power_and_generation(&pool, "vm-cm-1").await;
        let operations_before = operation_count(&pool).await;
        let events_before = operation_event_count(&pool, &operation_id).await;

        let replay = service
            .restore_snapshot(request, None)
            .await
            .expect("a response-loss retry must replay the recorded success");
        assert_eq!(
            replay.result.expect("ack result").operation_id,
            operation_id
        );
        assert_eq!(operation_count(&pool).await, operations_before);
        assert_eq!(
            operation_event_count(&pool, &operation_id).await,
            events_before,
            "a successful replay must not append a fresh dispatch event"
        );
        assert_eq!(
            vm_desired_power_and_generation(&pool, "vm-cm-1").await,
            state_before,
            "a successful replay must not mutate vm_desired_state"
        );
    }
}

#[tokio::test]
async fn restore_snapshot_core_replay_after_legacy_downgrade_is_refused_without_mutation() {
    for caller_operation_id in [Some("op-core-rs-downgrade"), None] {
        let (service, pool) = snapshot_family_test_service().await;
        seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
        seed_restore_snapshot_vm(&pool, "vm-cm-1", "node-cm").await;

        let mut request = core_restore_snapshot_request("node-cm", "vm-cm-1", 1);
        request.meta.as_mut().unwrap().desired_state_version = "auto".into();
        request.meta.as_mut().unwrap().operation_id =
            caller_operation_id.unwrap_or_default().into();
        let first = service
            .restore_snapshot(request.clone(), None)
            .await
            .expect("the Core restore is accepted");
        let operation_id = first.result.expect("ack result").operation_id;

        sqlx::query(
            "UPDATE node_inventory SET authority_mode = 'legacy' WHERE node_id = 'node-cm'",
        )
        .execute(&pool)
        .await
        .unwrap();

        let operation_before: (String, Option<i64>, Option<i64>, Option<String>, String) =
            sqlx::query_as(
                "SELECT status, desired_generation, expected_generation, correlation_id, \
                        idempotency_key FROM operations WHERE operation_id = ?",
            )
            .bind(&operation_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        let state_before = vm_desired_power_and_generation(&pool, "vm-cm-1").await;
        let events_before = operation_event_count(&pool, &operation_id).await;

        let result = service.restore_snapshot(request.clone(), None).await;
        assert!(
            matches!(result, Err(ControlPlaneServiceError::Conflict(ref message))
                if message.contains("Core-managed") && message.contains("legacy")),
            "downgraded Core restore replay must fail closed, got {result:?}"
        );
        assert_eq!(operation_count(&pool).await, 1);
        assert_eq!(
            operation_event_count(&pool, &operation_id).await,
            events_before,
            "the refused replay must not append an operation event"
        );
        let operation_after: (String, Option<i64>, Option<i64>, Option<String>, String) =
            sqlx::query_as(
                "SELECT status, desired_generation, expected_generation, correlation_id, \
                        idempotency_key FROM operations WHERE operation_id = ?",
            )
            .bind(&operation_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(operation_after, operation_before);
        assert_eq!(
            vm_desired_power_and_generation(&pool, "vm-cm-1").await,
            state_before
        );

        // Dropping E to 0 while keeping the caller operation id must not
        // bypass the downgrade refusal into a fresh legacy accept. An auto
        // request without an operation id has no stable identity at E=0 and
        // retains the Row 3 residual caveat documented in the helper.
        if caller_operation_id.is_some() {
            let mut zero_e = request;
            zero_e.expected_generation = 0;
            let result = service.restore_snapshot(zero_e, None).await;
            assert!(
                matches!(result, Err(ControlPlaneServiceError::Conflict(ref message))
                    if message.contains("Core-managed") && message.contains("legacy")),
                "downgraded Core operation must stay fenced even with E=0, got {result:?}"
            );
            assert_eq!(operation_count(&pool).await, 1);
            assert_eq!(
                vm_desired_power_and_generation(&pool, "vm-cm-1").await,
                state_before
            );
        }
    }
}

#[tokio::test]
async fn restore_snapshot_downgrade_refusal_uses_durable_vm_node_for_explicit_generation_key() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_restore_snapshot_vm(&pool, "vm-cm-1", "node-cm").await;

    // Explicit desired_state_version + empty operation id journals under the
    // durable VM node key, while the caller supplies an unrelated request node.
    let mut request = core_restore_snapshot_request("node-advisory", "vm-cm-1", 1);
    request.meta.as_mut().unwrap().operation_id = String::new();
    request.meta.as_mut().unwrap().desired_state_version = "1".into();
    let first = service
        .restore_snapshot(request.clone(), None)
        .await
        .expect("the Core restore is accepted");
    let operation_id = first.result.expect("ack result").operation_id;
    let key: String =
        sqlx::query_scalar("SELECT idempotency_key FROM operations WHERE operation_id = ?")
            .bind(&operation_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        key, "RestoreSnapshot:node-cm:vm-cm-1:1:source=vm-snap-1",
        "explicit-generation key must bind the durable VM node"
    );

    sqlx::query("UPDATE node_inventory SET authority_mode = 'legacy' WHERE node_id = 'node-cm'")
        .execute(&pool)
        .await
        .unwrap();

    let state_before = vm_desired_power_and_generation(&pool, "vm-cm-1").await;
    let events_before = operation_event_count(&pool, &operation_id).await;

    // E drops to 0 on the downgraded retry, so the observation fallback
    // cannot identify the Core row; the explicit-generation key must still
    // find it using the durable VM node rather than the caller's request node.
    let mut downgraded = request;
    downgraded.expected_generation = 0;
    let result = service.restore_snapshot(downgraded, None).await;
    assert!(
        matches!(result, Err(ControlPlaneServiceError::Conflict(ref message))
            if message.contains("Core-managed") && message.contains("legacy")),
        "downgraded Core restore replay must fail closed for a mismatched request node, got {result:?}"
    );
    assert_eq!(operation_count(&pool).await, 1);
    assert_eq!(
        operation_event_count(&pool, &operation_id).await,
        events_before,
        "the refused replay must not append an operation event"
    );
    assert_eq!(
        vm_desired_power_and_generation(&pool, "vm-cm-1").await,
        state_before
    );
}

#[tokio::test]
async fn restore_snapshot_core_retry_failed_reuses_journal_identity() {
    for caller_operation_id in [Some("op-core-rs-retry-failed"), None] {
        let (service, pool) = snapshot_family_test_service().await;
        seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
        seed_restore_snapshot_vm(&pool, "vm-cm-1", "node-cm").await;

        let mut request = core_restore_snapshot_request("node-cm", "vm-cm-1", 1);
        request.meta.as_mut().unwrap().desired_state_version = "auto".into();
        request.meta.as_mut().unwrap().operation_id =
            caller_operation_id.unwrap_or_default().into();
        let first = service
            .restore_snapshot(request.clone(), None)
            .await
            .expect("the first Core restore is accepted");
        let operation_id = first.result.expect("ack result").operation_id;
        let operation_before: (Option<i64>, Option<i64>, Option<String>, String) = sqlx::query_as(
            "SELECT desired_generation, expected_generation, correlation_id, idempotency_key \
             FROM operations WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE operations SET status = 'Failed', error_code = 'AGENT_UNAVAILABLE' \
             WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .execute(&pool)
        .await
        .unwrap();

        let retry = service
            .restore_snapshot(request, None)
            .await
            .expect("a retryable failure must reuse the journaled operation");
        assert_eq!(retry.result.expect("ack result").operation_id, operation_id);
        assert_eq!(operation_count(&pool).await, 1);
        let (status, desired_generation, expected_generation, correlation, idempotency_key): (
            String,
            Option<i64>,
            Option<i64>,
            Option<String>,
            String,
        ) = sqlx::query_as(
            "SELECT status, desired_generation, expected_generation, correlation_id, \
                    idempotency_key FROM operations WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(status, "Accepted");
        assert_eq!(
            (
                desired_generation,
                expected_generation,
                correlation,
                idempotency_key
            ),
            operation_before
        );
        assert_eq!(
            vm_desired_power_and_generation(&pool, "vm-cm-1").await,
            (1, Some("Stopped".to_string()))
        );
    }
}

#[tokio::test]
async fn restore_snapshot_core_replay_refuses_terminal_non_success() {
    for (status, error_code) in [
        ("Failed", Some("NODE_REMOVED")),
        ("Rejected", None),
        ("Cancelled", None),
        ("Stale", None),
        ("Conflict", None),
    ] {
        let (service, pool) = snapshot_family_test_service().await;
        seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
        seed_restore_snapshot_vm(&pool, "vm-cm-1", "node-cm").await;

        let mut request = core_restore_snapshot_request("node-cm", "vm-cm-1", 1);
        request.meta.as_mut().unwrap().desired_state_version = "auto".into();
        request.meta.as_mut().unwrap().operation_id =
            format!("op-rs-terminal-{}", status.to_ascii_lowercase());
        let first = service
            .restore_snapshot(request.clone(), None)
            .await
            .expect("the first Core restore is accepted");
        let operation_id = first.result.expect("ack result").operation_id;
        sqlx::query("UPDATE operations SET status = ?, error_code = ? WHERE operation_id = ?")
            .bind(status)
            .bind(error_code)
            .bind(&operation_id)
            .execute(&pool)
            .await
            .unwrap();
        let events_before = operation_event_count(&pool, &operation_id).await;

        let result = service.restore_snapshot(request, None).await;
        assert!(
            result.is_err(),
            "{status}/{error_code:?} must not acknowledge a terminal non-success: {result:?}"
        );
        if status == "Failed" && error_code == Some("NODE_REMOVED") {
            assert!(
                matches!(
                    &result,
                    Err(ControlPlaneServiceError::ClusterApi { code, message, .. })
                        if code == "NODE_NOT_FOUND" && message.contains("removed")
                ),
                "NODE_REMOVED keeps its dedicated admission refusal: {result:?}"
            );
        }
        assert_eq!(operation_count(&pool).await, 1);
        assert_eq!(
            operation_event_count(&pool, &operation_id).await,
            events_before,
            "{status}/{error_code:?} must not append a dispatch event"
        );
        let stored_status: String =
            sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
                .bind(&operation_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(stored_status, status);
        assert_eq!(
            vm_desired_power_and_generation(&pool, "vm-cm-1").await,
            (1, Some("Stopped".to_string()))
        );
    }
}

#[tokio::test]
async fn restore_snapshot_core_replay_conflicts_on_mismatched_identity() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_restore_snapshot_vm(&pool, "vm-cm-1", "node-cm").await;

    let mut first_request = core_restore_snapshot_request("node-cm", "vm-cm-1", 1);
    first_request.meta.as_mut().unwrap().desired_state_version = "auto".into();
    first_request.meta.as_mut().unwrap().operation_id = "op-core-rs-replay-identity".into();
    service
        .restore_snapshot(first_request.clone(), None)
        .await
        .expect("the first Core restore is accepted");
    let events_before = operation_event_count(&pool, "op-core-rs-replay-identity").await;

    let mut wrong_source = first_request.clone();
    wrong_source.source = "snap-other".into();
    let result = service.restore_snapshot(wrong_source, None).await;
    assert!(
        matches!(result, Err(ControlPlaneServiceError::Conflict(_))),
        "same caller operation id with another source must conflict: {result:?}"
    );

    let mut wrong_generation = first_request;
    wrong_generation.expected_generation = 2;
    let result = service.restore_snapshot(wrong_generation, None).await;
    assert!(
        matches!(result, Err(ControlPlaneServiceError::Conflict(_))),
        "same caller operation id with another observed generation must conflict: {result:?}"
    );
    assert_eq!(operation_count(&pool).await, 1);
    assert_eq!(
        operation_event_count(&pool, "op-core-rs-replay-identity").await,
        events_before,
        "identity conflicts must be decided from the journal before accepting"
    );
    assert_eq!(
        vm_desired_power_and_generation(&pool, "vm-cm-1").await,
        (1, Some("Stopped".to_string()))
    );
}

#[tokio::test]
async fn restore_snapshot_core_replay_rejects_mismatched_dispatch_generation() {
    for replayed_generation in [4_u64, 6] {
        let (service, pool) = snapshot_family_test_service().await;
        seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
        seed_restore_snapshot_vm(&pool, "vm-cm-1", "node-cm").await;

        let mut first_request = core_restore_snapshot_request("node-cm", "vm-cm-1", 1);
        first_request.meta.as_mut().unwrap().operation_id =
            format!("op-core-rs-dispatch-generation-{replayed_generation}");
        first_request.meta.as_mut().unwrap().desired_state_version = "5".into();
        let first = service
            .restore_snapshot(first_request.clone(), None)
            .await
            .expect("the explicitly-generated Core restore is accepted");
        let operation_id = first.result.expect("ack result").operation_id;

        let operation_before: (String, Option<i64>, Option<i64>, String) = sqlx::query_as(
            "SELECT status, desired_generation, expected_generation, idempotency_key \
             FROM operations WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(operation_before.1, Some(5));
        assert_eq!(operation_before.2, Some(1));
        let events_before = operation_event_count(&pool, &operation_id).await;
        let state_before = vm_desired_power_and_generation(&pool, "vm-cm-1").await;

        let mut replay = first_request;
        replay.meta.as_mut().unwrap().desired_state_version = replayed_generation.to_string();
        let result = service.restore_snapshot(replay, None).await;
        assert!(
            matches!(result, Err(ControlPlaneServiceError::Conflict(ref message))
                if message.contains("desired_generation")),
            "a replay with G={replayed_generation} must conflict instead of mutating the \
             accepted operation: {result:?}"
        );
        assert_eq!(operation_count(&pool).await, 1);
        assert_eq!(
            operation_event_count(&pool, &operation_id).await,
            events_before,
            "a mismatched-G replay must not append an operation event"
        );
        let operation_after: (String, Option<i64>, Option<i64>, String) = sqlx::query_as(
            "SELECT status, desired_generation, expected_generation, idempotency_key \
             FROM operations WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(operation_after, operation_before);
        assert_eq!(
            vm_desired_power_and_generation(&pool, "vm-cm-1").await,
            state_before
        );
    }
}

#[tokio::test]
async fn restore_snapshot_core_replay_accepts_matching_explicit_generation() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_restore_snapshot_vm(&pool, "vm-cm-1", "node-cm").await;

    let mut request = core_restore_snapshot_request("node-cm", "vm-cm-1", 1);
    request.meta.as_mut().unwrap().operation_id = "op-core-rs-matching-g".into();
    request.meta.as_mut().unwrap().desired_state_version = "5".into();
    let first = service
        .restore_snapshot(request.clone(), None)
        .await
        .expect("the first explicit-generation Core restore is accepted");
    let operation_id = first.result.expect("ack result").operation_id;

    let replay = service
        .restore_snapshot(request, None)
        .await
        .expect("the same explicit dispatch generation must replay");
    assert_eq!(
        replay.result.expect("ack result").operation_id,
        operation_id
    );
    assert_eq!(operation_count(&pool).await, 1);
    let operation: (Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT desired_generation, expected_generation FROM operations \
         WHERE operation_id = ?",
    )
    .bind(&operation_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(operation, (Some(5), Some(1)));
    assert_eq!(
        vm_desired_power_and_generation(&pool, "vm-cm-1").await,
        (1, Some("Stopped".to_string()))
    );
}

#[tokio::test]
async fn restore_snapshot_core_auto_replay_refuses_ambiguous_natural_key() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_restore_snapshot_vm(&pool, "vm-cm-1", "node-cm").await;

    for (operation_id, key, generation, correlation) in [
        (
            "op-rs-ambiguous-a",
            "request:rs-ambiguous-a",
            2_i64,
            "vm-snap-1",
        ),
        (
            "op-rs-ambiguous-b",
            "request:rs-ambiguous-b",
            3_i64,
            "source=vm-snap-1",
        ),
    ] {
        sqlx::query(
            "INSERT INTO operations (operation_id, idempotency_key, resource_kind, \
             resource_id, operation_type, status, desired_generation, \
             expected_generation, correlation_id, dispatch_node_id) \
             VALUES (?, ?, 'vm', 'vm-cm-1', 'RestoreSnapshot', 'Failed', \
                     ?, 1, ?, 'node-cm')",
        )
        .bind(operation_id)
        .bind(key)
        .bind(generation)
        .bind(correlation)
        .execute(&pool)
        .await
        .unwrap();
    }

    let mut request = core_restore_snapshot_request("node-cm", "vm-cm-1", 1);
    request.meta.as_mut().unwrap().desired_state_version = "auto".into();
    request.meta.as_mut().unwrap().operation_id = String::new();
    let result = service.restore_snapshot(request, None).await;
    assert!(
        matches!(result, Err(ControlPlaneServiceError::Conflict(_))),
        "ambiguous natural replay identity must fail closed: {result:?}"
    );
    assert_eq!(operation_count(&pool).await, 2);
    assert_eq!(
        vm_desired_power_and_generation(&pool, "vm-cm-1").await,
        (1, Some("Stopped".to_string()))
    );
}

#[tokio::test]
async fn restore_snapshot_core_pre_journal_refusals() {
    for case in [
        "zero_expected_generation",
        "unpersistable_expected_generation",
        "stale_expected_generation",
        "missing_vm_record",
        "vm_without_owning_node",
        "missing_desired_state",
        "vm_running",
        "desired_stopped_observed_running",
        "missing_authority",
        "no_inventory",
        "core_native_authority",
        "unknown_authority",
    ] {
        let (service, pool) = snapshot_family_test_service().await;
        let node_id = "node-rs-refusal";
        let vm_id = "vm-rs-refusal";
        match case {
            "missing_authority" => {
                seed_node_with_authority_mode(&pool, node_id, None).await;
            }
            "no_inventory" => {
                seed_node_without_inventory(&pool, node_id).await;
            }
            "core_native_authority" => {
                seed_node_with_authority_mode(&pool, node_id, Some("core-native")).await;
            }
            "unknown_authority" => {
                seed_node_with_authority_mode(&pool, node_id, Some("future-mode")).await;
            }
            _ => {
                seed_node_with_authority_mode(&pool, node_id, Some("core-managed")).await;
            }
        }
        seed_restore_snapshot_vm(&pool, vm_id, node_id).await;
        let mut request = core_restore_snapshot_request(node_id, vm_id, 1);
        request.meta.as_mut().unwrap().operation_id = format!("op-rs-refusal-{case}");

        match case {
            "zero_expected_generation" => request.expected_generation = 0,
            "unpersistable_expected_generation" => {
                request.expected_generation = i64::MAX as u64 + 1;
            }
            "stale_expected_generation" => request.expected_generation = 2,
            "missing_vm_record" => {
                sqlx::query("DELETE FROM vms WHERE vm_id = ?")
                    .bind(vm_id)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            "vm_without_owning_node" => {
                sqlx::query("UPDATE vms SET node_id = NULL WHERE vm_id = ?")
                    .bind(vm_id)
                    .execute(&pool)
                    .await
                    .unwrap();
                sqlx::query("UPDATE vm_desired_state SET target_node_id = NULL WHERE vm_id = ?")
                    .bind(vm_id)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            "missing_desired_state" => {
                sqlx::query("DELETE FROM vm_desired_state WHERE vm_id = ?")
                    .bind(vm_id)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            "vm_running" => {
                sqlx::query(
                    "UPDATE vm_desired_state SET desired_power_state = 'Running' \
                     WHERE vm_id = ?",
                )
                .bind(vm_id)
                .execute(&pool)
                .await
                .unwrap();
                sqlx::query(
                    "UPDATE vm_observed_state SET runtime_status = 'Running' WHERE vm_id = ?",
                )
                .bind(vm_id)
                .execute(&pool)
                .await
                .unwrap();
            }
            "desired_stopped_observed_running" => {
                sqlx::query(
                    "UPDATE vm_observed_state SET runtime_status = 'Running' WHERE vm_id = ?",
                )
                .bind(vm_id)
                .execute(&pool)
                .await
                .unwrap();
            }
            "missing_authority" => {
                sqlx::query("UPDATE node_inventory SET authority_mode = NULL WHERE node_id = ?")
                    .bind(node_id)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            "core_native_authority" => {
                sqlx::query(
                    "UPDATE node_inventory SET authority_mode = 'core-native' \
                     WHERE node_id = ?",
                )
                .bind(node_id)
                .execute(&pool)
                .await
                .unwrap();
            }
            "unknown_authority" => {
                sqlx::query(
                    "UPDATE node_inventory SET authority_mode = 'future-mode' \
                     WHERE node_id = ?",
                )
                .bind(node_id)
                .execute(&pool)
                .await
                .unwrap();
            }
            _ => {}
        }

        let result = service.restore_snapshot(request, None).await;
        let expected_case = match case {
            "zero_expected_generation"
            | "unpersistable_expected_generation"
            | "missing_vm_record" => "InvalidArgument",
            "stale_expected_generation" => "Conflict",
            _ => "FailedPrecondition",
        };
        let actual_case = match &result {
            Err(ControlPlaneServiceError::InvalidArgument(_)) => "InvalidArgument",
            Err(ControlPlaneServiceError::Conflict(_)) => "Conflict",
            Err(ControlPlaneServiceError::FailedPrecondition(_)) => "FailedPrecondition",
            other => panic!("{case}: unexpected result {other:?}"),
        };
        assert_eq!(actual_case, expected_case, "{case}: {result:?}");
        assert_eq!(
            operation_count(&pool).await,
            0,
            "{case}: a rejected request must not journal an operation"
        );
        match case {
            "missing_vm_record" => {
                let vm_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vms")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                assert_eq!(vm_rows, 0);
            }
            "missing_desired_state" => {
                let desired_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vm_desired_state")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                assert_eq!(desired_rows, 0);
            }
            "vm_running"
            | "desired_stopped_observed_running"
            | "missing_authority"
            | "no_inventory"
            | "core_native_authority"
            | "unknown_authority" => {
                // The VM desired power is either intentionally Running or
                // still Stopped depending on the case; generation must not
                // move and no restore side effect may appear.
                let generation: i64 = sqlx::query_scalar(
                    "SELECT desired_generation FROM vm_desired_state WHERE vm_id = ?",
                )
                .bind(vm_id)
                .fetch_one(&pool)
                .await
                .unwrap();
                assert_eq!(generation, 1, "{case}: desired_generation must not move");
            }
            _ => {
                assert_eq!(
                    vm_desired_power_and_generation(&pool, vm_id).await,
                    (1, Some("Stopped".to_string())),
                    "{case}: refusal must not mutate desired state"
                );
            }
        }
    }
}

#[tokio::test]
async fn restore_snapshot_core_validates_source_path_structurally() {
    // Valid relative and absolute sources are accepted (path structure only;
    // the node agent owns filesystem existence).
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_restore_snapshot_vm(&pool, "vm-cm-1", "node-cm").await;
    for (index, source) in [
        "snap-1",
        "vm.snapshot_1",
        "/var/lib/chv/snapshots/vm-snap-1.bin",
    ]
    .into_iter()
    .enumerate()
    {
        let mut request = core_restore_snapshot_request("node-cm", "vm-cm-1", 1);
        request.source = source.into();
        request.meta.as_mut().unwrap().operation_id = format!("op-rs-valid-source-{index}");
        service
            .restore_snapshot(request, None)
            .await
            .unwrap_or_else(|e| panic!("{source}: structurally valid source refused: {e:?}"));
    }
    let boundary_source = format!("/{}/b", "a".repeat(4093));
    assert_eq!(boundary_source.len(), 4096);
    let mut request = core_restore_snapshot_request("node-cm", "vm-cm-1", 1);
    request.source = boundary_source;
    request.meta.as_mut().unwrap().operation_id = "op-rs-valid-source-boundary".into();
    service
        .restore_snapshot(request, None)
        .await
        .expect("exact 4096-byte source path must be accepted");
    assert_eq!(operation_count(&pool).await, 4);
    assert_eq!(
        vm_desired_power_and_generation(&pool, "vm-cm-1").await,
        (1, Some("Stopped".to_string()))
    );

    // Each invalid shape refuses pre-journal with InvalidArgument.
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_restore_snapshot_vm(&pool, "vm-cm-1", "node-cm").await;
    let long_source = "a".repeat(4097);
    let over_boundary_source = format!("/{}/b", "a".repeat(4094));
    assert_eq!(over_boundary_source.len(), 4097);
    let invalid_sources: Vec<(&str, String)> = vec![
        ("empty", String::new()),
        ("too_long", long_source),
        ("over_boundary", over_boundary_source),
        ("nul", "snap\0bad".into()),
        ("backslash_separator", "snap\\evil".into()),
        ("absolute_backslash_separator", "/var\\snap".into()),
        ("trailing_slash", "/var/lib/snap/".into()),
        ("root_only", "/".into()),
        ("relative_multi", "snap/evil".into()),
        ("cur_dir", "./snap".into()),
        ("parent_dir", "snap/../evil".into()),
        ("double_slash", "/var//snap".into()),
        ("dot_segment", "/var/./snap".into()),
        ("final_dotdot_substring", "/var/lib/snap..bad".into()),
        ("final_space", "/var/lib/bad name".into()),
        ("final_colon", "/var/lib/bad:name".into()),
        ("final_dot_only", "/var/lib/.".into()),
    ];
    for (index, (case, source)) in invalid_sources.into_iter().enumerate() {
        let mut request = core_restore_snapshot_request("node-cm", "vm-cm-1", 1);
        request.source = source;
        request.meta.as_mut().unwrap().operation_id = format!("op-rs-invalid-source-{index}");
        let result = service.restore_snapshot(request, None).await;
        assert!(
            matches!(result, Err(ControlPlaneServiceError::InvalidArgument(_))),
            "{case}: invalid source path must be refused pre-journal: {result:?}"
        );
    }
    assert_eq!(operation_count(&pool).await, 0);
    assert_eq!(
        vm_desired_power_and_generation(&pool, "vm-cm-1").await,
        (1, Some("Stopped".to_string()))
    );
}

#[tokio::test]
async fn clone_volume_accepts_core_managed_placement_node() {
    // E04: clone is a Core execution operation on the placement node (the
    // source's node). The accept path journals the target-volume operation
    // and materializes the target row exactly as on a legacy node; the
    // executor holds BOTH source and target volume locks for the copy window.
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
    seed_volume_on_node(&pool, "vol-src-cm", "node-cm").await;

    let ack = service
        .clone_volume(clone_request("node-leg", "vol-src-cm", "vol-dst-cm"), None)
        .await
        .expect("core-managed clone must be accepted for Core execution");
    assert_eq!(ack.result.expect("ack result").status, "OK");

    let status: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_type = 'CloneVolume'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "Accepted");
    // E04 live-leg regression: clone dispatches its source from
    // `operations.correlation_id` (`source=<id>`); NULL meant an empty source
    // and a terminal agent refusal.
    let correlation: Option<String> = sqlx::query_scalar(
        "SELECT correlation_id FROM operations WHERE operation_type = 'CloneVolume'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        correlation.as_deref(),
        Some("source=vol-src-cm"),
        "the accepted clone must carry its dispatch payload in correlation_id"
    );
    let target: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-dst-cm'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        target, 1,
        "an accepted clone must materialize the target volume row"
    );
}

#[tokio::test]
async fn snapshot_family_fails_open_on_unknown_mode() {
    // NULL column (reported, no mode) and no inventory row at all
    // (never reported — pre-#378 agents) must BOTH keep accepting: the
    // agent's fail-closed dispatch remains the enforcement, so the
    // accept-time check only fires on a definite core-managed report.
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-null", None).await;
    seed_node_without_inventory(&pool, "node-noreport").await;
    seed_volume_on_node(&pool, "vol-null-1", "node-null").await;
    seed_volume_on_node(&pool, "vol-noreport-1", "node-noreport").await;

    for (node, volume) in [
        ("node-null", "vol-null-1"),
        ("node-noreport", "vol-noreport-1"),
    ] {
        let ack = service
            .snapshot_volume(snapshot_request(node, volume), None)
            .await
            .unwrap_or_else(|e| panic!("unknown mode must fail open ({node}): {e:?}"));
        assert_eq!(
            ack.result.expect("ack result").status,
            "OK",
            "unknown mode must fail open ({node})"
        );
    }

    // And the accepts journaled as before: operation Accepted + snapshot
    // intent written.
    let statuses: Vec<String> =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_type = 'SnapshotVolume'")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(statuses, vec!["Accepted".to_string(); 2]);
    let intent: Option<String> = sqlx::query_scalar(
        "SELECT snapshot_op FROM volume_desired_state WHERE volume_id = 'vol-null-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(intent.as_deref(), Some("create"));
}

#[tokio::test]
async fn delete_volume_snapshot_fails_closed_without_explicit_authority() {
    for (index, mode) in [
        ("null", None),
        ("core-native", Some("core-native")),
        ("unknown", Some("future-authority")),
        ("no-inventory", Some("unused")),
    ]
    .into_iter()
    .enumerate()
    {
        let (service, pool) = snapshot_family_test_service().await;
        let node_id = format!("node-auth-{index}");
        let volume_id = format!("vol-auth-{index}");
        if mode.0 == "no-inventory" {
            seed_node_without_inventory(&pool, &node_id).await;
        } else {
            seed_node_with_authority_mode(&pool, &node_id, mode.1).await;
        }
        seed_volume_on_node(&pool, &volume_id, &node_id).await;

        let result = service
            .delete_volume_snapshot(delete_snapshot_request(&node_id, &volume_id), None)
            .await;
        assert!(
            matches!(result, Err(ControlPlaneServiceError::FailedPrecondition(_))),
            "{}: non-explicit authority must fail closed before probing/journaling, got {result:?}",
            mode.0
        );
        assert_nothing_journaled(&pool, &volume_id).await;
    }
}

#[tokio::test]
async fn delete_volume_snapshot_fails_closed_when_volume_node_is_null() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_volume_without_node(&pool, "vol-orphan-delete").await;

    let result = service
        .delete_volume_snapshot(
            delete_snapshot_request("node-cm", "vol-orphan-delete"),
            None,
        )
        .await;
    assert!(
        matches!(result, Err(ControlPlaneServiceError::FailedPrecondition(_))),
        "missing durable volume placement must fail closed, got {result:?}"
    );
    assert_nothing_journaled(&pool, "vol-orphan-delete").await;
}

#[tokio::test]
async fn snapshot_volume_accepts_legacy_node_unchanged() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
    seed_volume_on_node(&pool, "vol-leg-1", "node-leg").await;

    let ack = service
        .snapshot_volume(snapshot_request("node-leg", "vol-leg-1"), None)
        .await
        .expect("legacy node must accept exactly as before");
    assert_eq!(ack.result.expect("ack result").status, "OK");

    let status: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_type = 'SnapshotVolume'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "Accepted");
    let intent: Option<String> = sqlx::query_scalar(
        "SELECT snapshot_op FROM volume_desired_state WHERE volume_id = 'vol-leg-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(intent.as_deref(), Some("create"));
}

// ── #495: the check resolves the VOLUME's node (volumes.node_id — what
//    the orchestrator's dispatch uses), not the request's node_id. A
//    direct-gRPC caller can name any node; the mismatched shapes below
//    pin both directions plus the NULL-node fail-open. ────────────────

#[tokio::test]
async fn snapshot_family_ignores_core_managed_request_node_when_volume_on_legacy_node() {
    // Request names a core-managed node, volume is owned by a legacy
    // node: the dispatch goes to the LEGACY node (the orchestrator reads
    // volumes.node_id), so this must ACCEPT and journal as before — the
    // request-node check of the first cut would have 400'd an operation
    // that pre-#378 executed fine.
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
    seed_volume_on_node(&pool, "vol-mismatch-leg", "node-leg").await;

    let ack = service
        .snapshot_volume(snapshot_request("node-cm", "vol-mismatch-leg"), None)
        .await
        .expect("volume on legacy node must accept regardless of request node");
    assert_eq!(ack.result.expect("ack result").status, "OK");

    let statuses: Vec<String> =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_type = 'SnapshotVolume'")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(statuses, vec!["Accepted".to_string()]);
    let intent: Option<String> = sqlx::query_scalar(
        "SELECT snapshot_op FROM volume_desired_state WHERE volume_id = 'vol-mismatch-leg'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(intent.as_deref(), Some("create"));
}

#[tokio::test]
async fn snapshot_family_uses_volume_node_for_remaining_decisions() {
    // Request names a legacy node, volume is owned by a core-managed
    // node: Core restore and Core snapshot-delete admission are decided
    // from the VOLUME's durable node, never the advisory request node.
    let probe = FixedSnapshotExistenceProbe::new(Ok(true));
    let (service, pool) = core_snapshot_delete_test_service(probe.clone()).await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
    seed_core_snapshot_delete_volume(&pool, "vol-mismatch-cm", "node-cm").await;

    let ack = service
        .snapshot_volume(snapshot_request("node-leg", "vol-mismatch-cm"), None)
        .await
        .expect("E04 snapshot-create must accept on a core-managed volume node");
    assert_eq!(ack.result.expect("ack result").status, "OK");

    // Use separate volumes so each in-flight snapshot-family marker does not
    // (correctly) serialize the next operation behind it.
    seed_core_restore_volume(&pool, "vol-mismatch-cm-restore", "node-cm").await;
    let mut restore = core_restore_request("node-leg", "vol-mismatch-cm-restore", 1);
    restore.meta.as_mut().unwrap().operation_id = "op-restore-via-volume-node".into();
    let ack = service
        .restore_volume(restore, None)
        .await
        .expect("Core restore must be accepted using the volume's node");
    let restore_operation_id = ack.result.expect("ack result").operation_id;
    let journal_node: Option<String> =
        sqlx::query_scalar("SELECT dispatch_node_id FROM operations WHERE operation_id = ?")
            .bind(&restore_operation_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(journal_node.as_deref(), Some("node-cm"));
    let marker: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT snapshot_op, snapshot_name, snapshot_operation_id \
         FROM volume_desired_state WHERE volume_id = 'vol-mismatch-cm-restore'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        marker,
        (
            Some("restore".to_string()),
            Some("snap-1".to_string()),
            Some(restore_operation_id)
        )
    );

    seed_core_snapshot_delete_volume(&pool, "vol-mismatch-cm-del", "node-cm").await;
    let mut delete = delete_snapshot_request("node-leg", "vol-mismatch-cm-del");
    delete.meta.as_mut().unwrap().operation_id = "op-delete-via-volume-node".into();
    let ack = service
        .delete_volume_snapshot(delete, None)
        .await
        .expect("Core delete must be accepted using the volume's node");
    assert_eq!(ack.result.expect("ack result").status, "OK");
    let journal_node: Option<String> =
        sqlx::query_scalar("SELECT dispatch_node_id FROM operations WHERE idempotency_key = ?")
            .bind("request:op-delete-via-volume-node")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(journal_node.as_deref(), Some("node-cm"));

    // All three operations were journaled, and both probes target the
    // volume's durable node.
    let operation_types: Vec<String> =
        sqlx::query_scalar("SELECT operation_type FROM operations ORDER BY operation_type")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        operation_types,
        vec![
            "DeleteVolumeSnapshot".to_string(),
            "RestoreVolume".to_string(),
            "SnapshotVolume".to_string()
        ]
    );
    let probe_calls = probe.calls();
    assert_eq!(probe_calls.len(), 2);
    assert!(
        probe_calls.iter().all(|call| call.0 == "node-cm"),
        "every probe must target the volume's durable node: {probe_calls:?}"
    );
}

#[tokio::test]
async fn snapshot_family_fails_open_when_volume_node_is_null() {
    // The volume's owning node is unknown (NULL volumes.node_id): the
    // mode check cannot resolve a node and must fail open — it never
    // falls back to the request's node, which here names a core-managed
    // node the old request-node check would have rejected on.
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_volume_without_node(&pool, "vol-orphan").await;

    let ack = service
        .snapshot_volume(snapshot_request("node-cm", "vol-orphan"), None)
        .await
        .expect("NULL volume node must fail open (accept)");
    assert_eq!(ack.result.expect("ack result").status, "OK");

    let statuses: Vec<String> =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_type = 'SnapshotVolume'")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(statuses, vec!["Accepted".to_string()]);
    let intent: Option<String> = sqlx::query_scalar(
        "SELECT snapshot_op FROM volume_desired_state WHERE volume_id = 'vol-orphan'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(intent.as_deref(), Some("create"));
}

// ── #379 DP4: accept-time storage-class capability rejection ──────────
//
// The agent's volume open (and stord's own backend-class validation,
// PR 3's startup guards) is the enforcement boundary; these tests pin
// the accept-time UX layer in the #495 shape: the lifecycle rejects
// with InvalidArgument BEFORE journaling (no operations row, no
// desired-state intent), fails OPEN on never-reported classes (empty
// list — inventory not landed, or a pre-#379 agent), resolves the
// VOLUME's node (never the request's advisory node_id), and normalizes
// the DP3 local aliases so legacy `localdisk` reports keep accepting
// NULL-class volumes.

/// Seed a node plus an inventory row reporting exactly these storage
/// classes (the JSON array of strings the inventory paths write; the
/// pre-#379 directory probe emitted names like `localdisk`).
async fn seed_node_with_storage_classes(pool: &StorePool, node_id: &str, classes: &[&str]) {
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'host', 'host')")
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO node_inventory (node_id, architecture, cpu_count, memory_bytes, storage_classes) \
         VALUES (?, 'x86_64', 1, 1024, ?)",
    )
    .bind(node_id)
    .bind(serde_json::to_string(classes).unwrap())
    .execute(pool)
    .await
    .unwrap();
}

/// A `volumes` row on `node_id` carrying `storage_class` (`None` =
/// NULL = local), through the same repository write production uses.
async fn seed_volume_with_class(
    pool: &StorePool,
    volume_id: &str,
    node_id: Option<&str>,
    storage_class: Option<&str>,
) {
    DesiredStateRepository::new(pool.clone())
        .upsert_volume(
            &VolumeDesiredStateInput {
                volume_id: ResourceId::new(volume_id).unwrap(),
                node_id: node_id.map(|n| NodeId::new(n).unwrap()),
                display_name: volume_id.into(),
                capacity_bytes: 1024,
                volume_kind: None,
                storage_class: storage_class.map(str::to_string),
                owner_id: None,
                export_ref: None,
                desired_generation: Generation::new(1),
                desired_status: None,
                requested_by: None,
                updated_by: None,
                attached_vm_id: None,
                attachment_mode: None,
                device_name: None,
                read_only: false,
                resize_to_bytes: None,
                snapshot_op: None,
                snapshot_name: None,
                clone_source_volume_id: None,
                image_type: None,
                migratable: None,
                requested_unix_ms: 1000,
            },
            None,
        )
        .await
        .unwrap();
}

fn dp4_meta(node: &str) -> proto::RequestMeta {
    proto::RequestMeta {
        operation_id: "".into(),
        requested_by: "test-user".into(),
        target_node_id: node.into(),
        desired_state_version: "1".into(),
        request_unix_ms: 1000,
    }
}

fn dp4_create_vm_request(node: &str, vm_id: &str, vm_spec_json: &[u8]) -> proto::CreateVmRequest {
    proto::CreateVmRequest {
        meta: Some(dp4_meta(node)),
        node_id: node.into(),
        vm: Some(proto::VmMutationSpec {
            vm_id: vm_id.into(),
            vm_spec_json: vm_spec_json.to_vec(),
        }),
    }
}

fn dp4_attach_request(node: &str, volume_id: &str, vm_id: &str) -> proto::AttachVolumeRequest {
    proto::AttachVolumeRequest {
        meta: Some(dp4_meta(node)),
        node_id: node.into(),
        volume: Some(proto::VolumeMutationSpec {
            volume_id: volume_id.into(),
            vm_id: vm_id.into(),
            volume_spec_json: vec![],
        }),
    }
}

fn dp4_detach_request(node: &str, volume_id: &str, vm_id: &str) -> proto::DetachVolumeRequest {
    proto::DetachVolumeRequest {
        meta: Some(dp4_meta(node)),
        node_id: node.into(),
        vm_id: vm_id.into(),
        volume_id: volume_id.into(),
        force: false,
    }
}

/// #1081: seed the VM's authoritative placement through the same
/// `COALESCE(vm_desired_state.target_node_id, vms.node_id)` sources the
/// accept/dispatch guards resolve. `target_node_id = None` exercises the
/// legacy `vms.node_id` fallback (or an unknown node when both are None).
async fn seed_vm_authoritative_node(
    pool: &StorePool,
    vm_id: &str,
    vm_node_id: Option<&str>,
    target_node_id: Option<&str>,
) {
    sqlx::query("INSERT INTO vms (vm_id, display_name, node_id) VALUES (?, ?, ?)")
        .bind(vm_id)
        .bind(vm_id)
        .bind(vm_node_id)
        .execute(pool)
        .await
        .unwrap();
    if let Some(target_node_id) = target_node_id {
        sqlx::query(
            "INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id)
             VALUES (?, 1, ?)",
        )
        .bind(vm_id)
        .bind(target_node_id)
        .execute(pool)
        .await
        .unwrap();
    }
}

/// A typed cross-node attach refusal must leave no operation and no
/// optimistic attachment behind.
async fn assert_attach_left_no_writes(pool: &StorePool, volume_id: &str) {
    let ops: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(ops, 0, "a refused attach must not journal an operation");
    let attached: Option<String> =
        sqlx::query_scalar("SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = ?")
            .bind(volume_id)
            .fetch_optional(pool)
            .await
            .unwrap()
            .flatten();
    assert_eq!(
        attached, None,
        "a refused attach must not write an attachment intent"
    );
}

fn assert_volume_node_mismatch(
    result: Result<proto::AckResponse, ControlPlaneServiceError>,
    volume_node: &str,
    vm_node: &str,
) {
    match result {
        Err(ControlPlaneServiceError::ClusterApi {
            status,
            code,
            message,
        }) => {
            assert_eq!(status, 409);
            assert_eq!(code, chv_errors::ErrorCode::VOLUME_NODE_MISMATCH);
            assert!(
                message.contains(volume_node) && message.contains(vm_node),
                "the refusal must name both nodes: {message}"
            );
        }
        other => panic!("expected typed VOLUME_NODE_MISMATCH, got {other:?}"),
    }
}

/// #1081: every non-shareable class is refused synchronously across nodes.
/// This is the direct lifecycle boundary (the BFF has its own precheck), so
/// the test also proves the authoritative accept guard writes nothing.
#[tokio::test]
async fn attach_volume_refuses_non_shareable_cross_node_classes_without_writes() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_without_inventory(&pool, "node-1081-vol").await;
    seed_node_without_inventory(&pool, "node-1081-vm").await;

    for (idx, class) in [
        None,
        Some(""),
        Some("local"),
        Some("lvm"),
        Some("iscsi"),
        Some("ceph"),
        Some("future-shared-fs"),
    ]
    .into_iter()
    .enumerate()
    {
        let volume_id = format!("vol-1081-{idx}");
        let vm_id = format!("vm-1081-{idx}");
        seed_volume_with_class(&pool, &volume_id, Some("node-1081-vol"), class).await;
        seed_vm_authoritative_node(&pool, &vm_id, None, Some("node-1081-vm")).await;

        let result = service
            .attach_volume(
                dp4_attach_request("node-1081-vol", &volume_id, &vm_id),
                None,
            )
            .await;
        assert_volume_node_mismatch(result, "node-1081-vol", "node-1081-vm");
        assert_attach_left_no_writes(&pool, &volume_id).await;
    }
}

/// #1081: `migratable` is a data-format/live-migration hint, not evidence
/// that a volume's storage is reachable from another host.
#[tokio::test]
async fn attach_volume_migratable_flag_does_not_make_local_storage_shareable() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_without_inventory(&pool, "node-1081-vol").await;
    seed_node_without_inventory(&pool, "node-1081-vm").await;
    seed_volume_with_class(
        &pool,
        "vol-1081-migratable",
        Some("node-1081-vol"),
        Some("local"),
    )
    .await;
    sqlx::query("UPDATE volumes SET migratable = 1 WHERE volume_id = 'vol-1081-migratable'")
        .execute(&pool)
        .await
        .unwrap();
    seed_vm_authoritative_node(&pool, "vm-1081-migratable", Some("node-1081-vm"), None).await;

    let result = service
        .attach_volume(
            dp4_attach_request("node-1081-vol", "vol-1081-migratable", "vm-1081-migratable"),
            None,
        )
        .await;
    assert_volume_node_mismatch(result, "node-1081-vol", "node-1081-vm");
    assert_attach_left_no_writes(&pool, "vol-1081-migratable").await;
}

/// #1081: a same-node attach stays on the legacy path and succeeds.
#[tokio::test]
async fn attach_volume_same_node_is_not_refused_by_placement_guard() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_storage_classes(&pool, "node-1081-same", &["local"]).await;
    seed_volume_with_class(
        &pool,
        "vol-1081-same",
        Some("node-1081-same"),
        Some("local"),
    )
    .await;
    seed_vm_authoritative_node(&pool, "vm-1081-same", None, Some("node-1081-same")).await;

    let ack = service
        .attach_volume(
            dp4_attach_request("node-1081-same", "vol-1081-same", "vm-1081-same"),
            None,
        )
        .await
        .expect("same-node local attach must remain valid");
    assert_eq!(ack.result.expect("ack result").status, "OK");

    let (dispatch_node, attached): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT o.dispatch_node_id, v.attached_vm_id
         FROM operations o, volume_desired_state v
         WHERE o.operation_type = 'AttachVolume' AND v.volume_id = 'vol-1081-same'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        dispatch_node, None,
        "same-node attach keeps claim-time resolution"
    );
    assert_eq!(attached.as_deref(), Some("vm-1081-same"));
}

/// #1081: unknown VM placement fails open (the pre-existing #379
/// discipline), rather than inventing a cross-node refusal.
#[tokio::test]
async fn attach_volume_unknown_vm_node_fails_open() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_without_inventory(&pool, "node-1081-vol").await;
    seed_volume_with_class(
        &pool,
        "vol-1081-unknown-vm",
        Some("node-1081-vol"),
        Some("ceph"),
    )
    .await;
    seed_vm_authoritative_node(&pool, "vm-1081-unknown", None, None).await;

    let ack = service
        .attach_volume(
            dp4_attach_request("node-1081-vol", "vol-1081-unknown-vm", "vm-1081-unknown"),
            None,
        )
        .await
        .expect("unknown VM placement must preserve fail-open acceptance");
    assert_eq!(ack.result.expect("ack result").status, "OK");
}

/// #1081: an nfs volume may follow its VM to another node, but the durable
/// dispatch target and storage-capability check belong to the VM node.
/// The volume's home node deliberately reports only `local`, proving the
/// old volume-node capability check is no longer applied to a cross-node
/// shareable attach.
#[tokio::test]
async fn attach_volume_nfs_cross_node_persists_vm_dispatch_node() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_storage_classes(&pool, "node-1081-nfs-vol", &["local"]).await;
    seed_node_with_storage_classes(&pool, "node-1081-nfs-vm", &["nfs"]).await;
    seed_volume_with_class(
        &pool,
        "vol-1081-nfs",
        Some("node-1081-nfs-vol"),
        Some("nfs"),
    )
    .await;
    seed_vm_authoritative_node(&pool, "vm-1081-nfs", None, Some("node-1081-nfs-vm")).await;

    let ack = service
        .attach_volume(
            dp4_attach_request("node-1081-nfs-vol", "vol-1081-nfs", "vm-1081-nfs"),
            None,
        )
        .await
        .expect("a shareable volume must follow the VM across nodes");
    assert_eq!(ack.result.expect("ack result").status, "OK");

    let dispatch_node: Option<String> = sqlx::query_scalar(
        "SELECT dispatch_node_id FROM operations WHERE operation_type = 'AttachVolume'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        dispatch_node.as_deref(),
        Some("node-1081-nfs-vm"),
        "the VM node is the durable dispatch target"
    );
    let attached: Option<String> = sqlx::query_scalar(
        "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-1081-nfs'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(attached.as_deref(), Some("vm-1081-nfs"));
}

/// #1081: a cross-node nfs attach is followed by a detach that must use
/// the same VM-node dispatch target. The BFF continues to supply the
/// volume's home node on the request; the lifecycle's durable target is
/// what makes the detach reach the host that holds the attachment.
#[tokio::test]
async fn detach_volume_nfs_cross_node_uses_vm_dispatch_node_after_attach() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_storage_classes(&pool, "node-1081-detach-home", &["local"]).await;
    seed_node_with_storage_classes(&pool, "node-1081-detach-vm", &["nfs"]).await;
    seed_volume_with_class(
        &pool,
        "vol-1081-detach-nfs",
        Some("node-1081-detach-home"),
        Some("nfs"),
    )
    .await;
    seed_vm_authoritative_node(
        &pool,
        "vm-1081-detach-nfs",
        Some("node-1081-detach-vm"),
        Some("node-1081-detach-vm"),
    )
    .await;

    let attach = service
        .attach_volume(
            dp4_attach_request(
                "node-1081-detach-home",
                "vol-1081-detach-nfs",
                "vm-1081-detach-nfs",
            ),
            None,
        )
        .await
        .expect("cross-node nfs attach must be accepted");
    assert_eq!(attach.result.expect("ack result").status, "OK");

    // The BFF's request node remains the volume home. A distinct explicit
    // generation mirrors the caller-visible sequence (attach=1, detach=2).
    let mut request = dp4_detach_request(
        "node-1081-detach-home",
        "vol-1081-detach-nfs",
        "vm-1081-detach-nfs",
    );
    request.meta.as_mut().expect("meta").desired_state_version = "2".into();
    let detach = service
        .detach_volume(request, None)
        .await
        .expect("cross-node nfs detach must follow the attachment to the VM node");
    assert_eq!(detach.result.expect("ack result").status, "OK");

    let attach_dispatch: Option<String> = sqlx::query_scalar(
        "SELECT dispatch_node_id FROM operations WHERE operation_type = 'AttachVolume'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(attach_dispatch.as_deref(), Some("node-1081-detach-vm"));
    let detach_dispatch: Option<String> = sqlx::query_scalar(
        "SELECT dispatch_node_id FROM operations WHERE operation_type = 'DetachVolume'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        detach_dispatch.as_deref(),
        Some("node-1081-detach-vm"),
        "detach must not fall back to the volume's home node"
    );
    let attached: Option<String> = sqlx::query_scalar(
        "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-1081-detach-nfs'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(attached, None, "the detach intent must be persisted");
}

/// #1081: same-node detach remains on the legacy claim-time resolution.
#[tokio::test]
async fn detach_volume_same_node_keeps_legacy_dispatch_resolution() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_storage_classes(&pool, "node-1081-detach-same", &["local"]).await;
    seed_volume_with_class(
        &pool,
        "vol-1081-detach-same",
        Some("node-1081-detach-same"),
        Some("local"),
    )
    .await;
    seed_vm_authoritative_node(
        &pool,
        "vm-1081-detach-same",
        Some("node-1081-detach-same"),
        None,
    )
    .await;

    let ack = service
        .detach_volume(
            dp4_detach_request(
                "node-1081-detach-same",
                "vol-1081-detach-same",
                "vm-1081-detach-same",
            ),
            None,
        )
        .await
        .expect("same-node detach must stay valid");
    assert_eq!(ack.result.expect("ack result").status, "OK");
    let dispatch: Option<String> = sqlx::query_scalar(
        "SELECT dispatch_node_id FROM operations WHERE operation_type = 'DetachVolume'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        dispatch, None,
        "same-node detach must keep claim-time resolution"
    );
}

/// #1081: detach resolves placement through the physical `vms` row, not
/// `live_vms`. A successful VM-delete tombstone hides the VM from attach, but
/// its retained volume must still be released on the node that held it.
#[tokio::test]
async fn detach_volume_after_vm_delete_tombstone_uses_recorded_node() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_without_inventory(&pool, "node-1081-tomb-home").await;
    seed_node_without_inventory(&pool, "node-1081-tomb-vm").await;
    seed_volume_with_class(
        &pool,
        "vol-1081-tomb",
        Some("node-1081-tomb-home"),
        Some("nfs"),
    )
    .await;
    seed_vm_authoritative_node(
        &pool,
        "vm-1081-tomb",
        Some("node-1081-tomb-vm"),
        Some("node-1081-tomb-vm"),
    )
    .await;
    sqlx::query(
        "UPDATE volume_desired_state SET attached_vm_id = 'vm-1081-tomb' \
         WHERE volume_id = 'vol-1081-tomb'",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
          requested_by, desired_generation, requested_at, created_at, updated_at) \
         VALUES ('op-1081-delete-tomb', 'op-1081-delete-tomb', 'vm', 'vm-1081-tomb', \
                 'DeleteVm', 'Succeeded', 'test', 1, \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .execute(&pool)
    .await
    .unwrap();
    let visible: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM live_vms WHERE vm_id = 'vm-1081-tomb'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(visible, 0, "the successful delete must tombstone the VM");

    let ack = service
        .detach_volume(
            dp4_detach_request("node-1081-tomb-home", "vol-1081-tomb", "vm-1081-tomb"),
            None,
        )
        .await
        .expect("a tombstoned VM's retained volume must remain detachable");
    assert_eq!(ack.result.expect("ack result").status, "OK");
    let dispatch: Option<String> = sqlx::query_scalar(
        "SELECT dispatch_node_id FROM operations WHERE operation_type = 'DetachVolume'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        dispatch.as_deref(),
        Some("node-1081-tomb-vm"),
        "the delete tombstone must not erase the attachment owner's node"
    );
    let attached: Option<String> = sqlx::query_scalar(
        "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-1081-tomb'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(attached, None, "the retained volume must be released");
}

/// #1081: a detach cannot safely fall back to the volume home when the VM's
/// node is unknown. Refuse synchronously and leave the attachment intact.
#[tokio::test]
async fn detach_volume_unknown_vm_node_fails_closed_without_writes() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_without_inventory(&pool, "node-1081-detach-unknown").await;
    seed_volume_with_class(
        &pool,
        "vol-1081-detach-unknown",
        Some("node-1081-detach-unknown"),
        Some("nfs"),
    )
    .await;
    seed_vm_authoritative_node(&pool, "vm-1081-detach-unknown", None, None).await;
    sqlx::query(
        "UPDATE volume_desired_state SET attached_vm_id = 'vm-1081-detach-unknown' \
         WHERE volume_id = 'vol-1081-detach-unknown'",
    )
    .execute(&pool)
    .await
    .unwrap();

    let err = service
        .detach_volume(
            dp4_detach_request(
                "node-1081-detach-unknown",
                "vol-1081-detach-unknown",
                "vm-1081-detach-unknown",
            ),
            None,
        )
        .await
        .expect_err("unknown VM placement must not route detach to the volume home");
    match err {
        ControlPlaneServiceError::ClusterApi { status, code, .. } => {
            assert_eq!(status, 409);
            assert_eq!(code, chv_errors::ErrorCode::VOLUME_NODE_MISMATCH);
        }
        other => panic!("expected typed VOLUME_NODE_MISMATCH, got {other:?}"),
    }
    let ops: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(ops, 0, "a refused detach must not journal an operation");
    let attached: Option<String> = sqlx::query_scalar(
        "SELECT attached_vm_id FROM volume_desired_state \
         WHERE volume_id = 'vol-1081-detach-unknown'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        attached.as_deref(),
        Some("vm-1081-detach-unknown"),
        "a refused detach must not clear the attachment"
    );
}

/// #1081: only nfs may cross nodes. A cross-node detach for local, ceph,
/// empty, or unknown classes is refused rather than sent to the volume home.
#[tokio::test]
async fn detach_volume_refuses_non_shareable_cross_node_classes_without_writes() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_without_inventory(&pool, "node-1081-detach-class-vol").await;
    seed_node_without_inventory(&pool, "node-1081-detach-class-vm").await;

    for (idx, class) in [
        None,
        Some(""),
        Some("local"),
        Some("lvm"),
        Some("ceph"),
        Some("future-shared-fs"),
    ]
    .into_iter()
    .enumerate()
    {
        let volume_id = format!("vol-1081-detach-class-{idx}");
        let vm_id = format!("vm-1081-detach-class-{idx}");
        seed_volume_with_class(&pool, &volume_id, Some("node-1081-detach-class-vol"), class).await;
        seed_vm_authoritative_node(
            &pool,
            &vm_id,
            Some("node-1081-detach-class-vm"),
            Some("node-1081-detach-class-vm"),
        )
        .await;
        sqlx::query("UPDATE volume_desired_state SET attached_vm_id = ? WHERE volume_id = ?")
            .bind(&vm_id)
            .bind(&volume_id)
            .execute(&pool)
            .await
            .unwrap();

        let result = service
            .detach_volume(
                dp4_detach_request("node-1081-detach-class-vol", &volume_id, &vm_id),
                None,
            )
            .await;
        assert_volume_node_mismatch(
            result,
            "node-1081-detach-class-vol",
            "node-1081-detach-class-vm",
        );
        let attached: Option<String> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = ?",
        )
        .bind(&volume_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            attached.as_deref(),
            Some(vm_id.as_str()),
            "a refused cross-node detach must leave the attachment intact"
        );
    }
    let ops: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(ops, 0, "refused detaches must not journal operations");
}

/// Assert a rejected create/attach journaled NOTHING: no operation row
/// of any type, no VM desired-state row, and no attachment intent on
/// the volume.
async fn assert_dp4_rejection_journaled_nothing(pool: &StorePool, vm_id: &str, volume_id: &str) {
    let ops: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(ops, 0, "a rejected request must not journal an operation");
    let vms: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vms WHERE vm_id = ?")
        .bind(vm_id)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(
        vms, 0,
        "a rejected create must not write a VM desired-state row"
    );
    let attached: Option<String> =
        sqlx::query_scalar("SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = ?")
            .bind(volume_id)
            .fetch_optional(pool)
            .await
            .unwrap()
            .flatten();
    assert_eq!(
        attached, None,
        "a rejected attach must not write an attachment intent"
    );
}

#[tokio::test]
async fn create_vm_rejects_disk_class_the_node_does_not_offer() {
    let (service, pool) = snapshot_family_test_service().await;
    // A local-only node (PR 3's inventory now reports the REAL stord
    // backend class): an LVM-class disk in the create spec must reject
    // at accept time instead of burning dispatch retries against a
    // stord that can never open it.
    seed_node_with_storage_classes(&pool, "node-local", &["local"]).await;
    let spec = br#"{"cpu_count":1,"memory_bytes":1024,"disks":[
        {"volume_id":"vol-dp4-a","backend_class":"lvm"},
        {"volume_id":"vol-dp4-b"}]}"#;
    let result = service
        .create_vm(dp4_create_vm_request("node-local", "vm-dp4-1", spec), None)
        .await;
    match result {
        Err(ControlPlaneServiceError::InvalidArgument(msg)) => {
            assert!(
                msg.contains("does not offer storage class lvm"),
                "got: {msg}"
            );
        }
        other => panic!("expected invalid-argument, got {other:?}"),
    }
    assert_dp4_rejection_journaled_nothing(&pool, "vm-dp4-1", "vol-dp4-a").await;
}

/// E07.2b: seed the `nfs` mount facts an eligible node reports.
async fn seed_fresh_nfs_facts(pool: &StorePool, node: &str) {
    NfsMountRepository::new(pool.clone())
        .upsert(&NfsMountInput {
            node_id: NodeId::new(node).unwrap(),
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

#[tokio::test]
async fn create_vm_nfs_disk_without_facts_returns_503_and_journals_nothing() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_storage_classes(&pool, "node-nfs", &["nfs"]).await;
    let spec = br#"{"cpu_count":1,"memory_bytes":1024,"disks":[{"volume_id":"vol-nfs-miss","backend_class":"nfs"}]}"#;

    let result = service
        .create_vm(dp4_create_vm_request("node-nfs", "vm-nfs-miss", spec), None)
        .await;
    match result {
        Err(ControlPlaneServiceError::ClusterApi {
            status,
            code,
            message,
        }) => {
            assert_eq!(status, 503, "NFS fact refusals are Unavailable, not 400");
            assert_eq!(code, "NFS_FACTS_STALE");
            assert!(message.contains("no NFS mount report"), "got: {message}");
        }
        other => panic!("expected 503 NFS_FACTS_STALE, got {other:?}"),
    }
    let ops: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(ops, 0, "a fact refusal must not journal an operation");
}

#[tokio::test]
async fn create_vm_nfs_disk_with_fresh_facts_is_accepted() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_storage_classes(&pool, "node-nfs", &["nfs"]).await;
    seed_fresh_nfs_facts(&pool, "node-nfs").await;
    let spec = br#"{"cpu_count":1,"memory_bytes":1024,"disks":[{"volume_id":"vol-nfs-ok","backend_class":"nfs"}]}"#;

    let ack = service
        .create_vm(dp4_create_vm_request("node-nfs", "vm-nfs-ok", spec), None)
        .await
        .expect("fresh eligible facts must accept");
    assert_eq!(ack.result.expect("ack result").status, "OK");
}

#[tokio::test]
async fn create_vm_rejects_classless_disk_on_lvm_only_node() {
    // NULL = local (B1) at accept time too: an LVM-only node cannot
    // serve a classless disk, and the check says so with the canonical
    // class name rather than materializing "local" into any payload.
    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_storage_classes(&pool, "node-lvm", &["lvm"]).await;
    let spec = br#"{"cpu_count":1,"memory_bytes":1024,"disks":[{"volume_id":"vol-dp4-c"}]}"#;
    let result = service
        .create_vm(dp4_create_vm_request("node-lvm", "vm-dp4-2", spec), None)
        .await;
    match result {
        Err(ControlPlaneServiceError::InvalidArgument(msg)) => {
            assert!(
                msg.contains("does not offer storage class local"),
                "got: {msg}"
            );
        }
        other => panic!("expected invalid-argument, got {other:?}"),
    }
    assert_dp4_rejection_journaled_nothing(&pool, "vm-dp4-2", "vol-dp4-c").await;
}

#[tokio::test]
async fn create_vm_accepts_offered_class_and_fails_open_without_report() {
    let (service, pool) = snapshot_family_test_service().await;
    // Offered class: an LVM node accepts an LVM-class disk spec.
    seed_node_with_storage_classes(&pool, "node-lvm", &["lvm"]).await;
    let spec = br#"{"cpu_count":1,"memory_bytes":1024,"disks":[
        {"volume_id":"vol-dp4-d","backend_class":"lvm"}]}"#;
    let ack = service
        .create_vm(dp4_create_vm_request("node-lvm", "vm-dp4-3", spec), None)
        .await
        .expect("an offered class must accept");
    assert_eq!(ack.result.expect("ack result").status, "OK");

    // Fail-open edges in the #495 discipline: a node with NO inventory
    // row (never reported — pre-#379 agents) keeps accepting any class,
    // and the legacy `localdisk` probe report normalizes to local so a
    // classless disk still matches.
    seed_node_without_inventory(&pool, "node-noreport").await;
    seed_node_with_storage_classes(&pool, "node-legacy-probe", &["localdisk"]).await;
    for (node, vm_id, spec) in [
        (
            "node-noreport",
            "vm-dp4-4",
            br#"{"cpu_count":1,"memory_bytes":1024,"disks":[{"volume_id":"vol-dp4-e","backend_class":"lvm"}]}"#
                as &[u8],
        ),
        (
            "node-legacy-probe",
            "vm-dp4-5",
            br#"{"cpu_count":1,"memory_bytes":1024,"disks":[{"volume_id":"vol-dp4-f"}]}"#,
        ),
    ] {
        let ack = service
            .create_vm(dp4_create_vm_request(node, vm_id, spec), None)
            .await
            .unwrap_or_else(|e| panic!("{node} must fail open: {e:?}"));
        assert_eq!(ack.result.expect("ack result").status, "OK");
    }
}

#[tokio::test]
async fn attach_volume_rejects_class_the_volume_node_does_not_offer() {
    let (service, pool) = snapshot_family_test_service().await;
    // The node checked is the VOLUME's node (the dispatch node, #495
    // lesson), and the class checked is the volumes row's class — the
    // A8 dispatch producer's source — not the request's spec_json.
    seed_node_with_storage_classes(&pool, "node-lvm", &["lvm"]).await;
    seed_volume_with_class(&pool, "vol-dp4-ceph", Some("node-lvm"), Some("ceph")).await;

    // The request names a DIFFERENT node offering ceph: the rejection
    // must still fire against the volume's node.
    seed_node_with_storage_classes(&pool, "node-ceph", &["ceph"]).await;
    let result = service
        .attach_volume(
            dp4_attach_request("node-ceph", "vol-dp4-ceph", "vm-dp4-6"),
            None,
        )
        .await;
    match result {
        Err(ControlPlaneServiceError::InvalidArgument(msg)) => {
            assert!(
                msg.contains("node-lvm does not offer storage class ceph"),
                "got: {msg}"
            );
        }
        other => panic!("expected invalid-argument, got {other:?}"),
    }
    assert_dp4_rejection_journaled_nothing(&pool, "vm-dp4-6", "vol-dp4-ceph").await;
}

#[tokio::test]
async fn attach_volume_accepts_match_and_fails_open_on_unknowns() {
    let (service, pool) = snapshot_family_test_service().await;
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-dp4-7', 'vm-dp4-7')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-dp4-8', 'vm-dp4-8')")
        .execute(&pool)
        .await
        .unwrap();
    // Definite match: an LVM node + an LVM-class volume.
    seed_node_with_storage_classes(&pool, "node-lvm", &["lvm"]).await;
    seed_volume_with_class(&pool, "vol-dp4-lvm", Some("node-lvm"), Some("lvm")).await;
    let ack = service
        .attach_volume(
            dp4_attach_request("node-lvm", "vol-dp4-lvm", "vm-dp4-7"),
            None,
        )
        .await
        .expect("an offered class must accept");
    assert_eq!(ack.result.expect("ack result").status, "OK");

    // Fail-open edges: a node that never reported classes (no inventory
    // row) accepts a class the fleet may or may not offer, and a volume
    // with a NULL node (ON DELETE SET NULL) never falls back to the
    // request's node — there is nothing definitive to check.
    seed_node_without_inventory(&pool, "node-noreport").await;
    seed_volume_with_class(&pool, "vol-dp4-orphan", None, Some("ceph")).await;
    seed_node_with_storage_classes(&pool, "node-local", &["local"]).await;
    let ack = service
        .attach_volume(
            dp4_attach_request("node-noreport", "vol-dp4-orphan", "vm-dp4-8"),
            None,
        )
        .await
        .expect("unreported classes must fail open (accept)");
    assert_eq!(ack.result.expect("ack result").status, "OK");
}

#[tokio::test]
async fn attach_volume_normalizes_legacy_localdisk_report_for_null_class() {
    // DP3 normalization at the accept-time check: a pre-#379 agent's
    // `localdisk` probe report compares as `local`, so a NULL-class
    // volume (NULL = local) keeps attaching exactly as before.
    let (service, pool) = snapshot_family_test_service().await;
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-dp4-9', 'vm-dp4-9')")
        .execute(&pool)
        .await
        .unwrap();
    seed_node_with_storage_classes(&pool, "node-legacy-probe", &["localdisk"]).await;
    seed_volume_with_class(&pool, "vol-dp4-null", Some("node-legacy-probe"), None).await;
    let ack = service
        .attach_volume(
            dp4_attach_request("node-legacy-probe", "vol-dp4-null", "vm-dp4-9"),
            None,
        )
        .await
        .expect("legacy localdisk report + NULL class must accept");
    assert_eq!(ack.result.expect("ack result").status, "OK");
}

// ── #378: inventory ingestion persists the authority mode ──────────────

#[tokio::test]
async fn report_node_inventory_persists_authority_mode() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let inventory_service = crate::inventory::InventoryServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        VtepRepository::new(pool.clone()),
        NfsMountRepository::new(pool.clone()),
    );

    let report = |node: &str, mode: i32| proto::ReportNodeInventoryRequest {
        meta: Some(proto::RequestMeta {
            operation_id: format!("op-{node}"),
            requested_by: "test".into(),
            target_node_id: node.into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        inventory: Some(proto::NodeInventory {
            node_id: node.into(),
            hostname: "host".into(),
            architecture: "x86_64".into(),
            cpu_threads: 1,
            memory_bytes: 1024,
            storage_classes: vec![],
            network_capabilities: vec![],
            hypervisor_capabilities: vec![],
            labels: std::collections::HashMap::new(),
            vtep_ip: String::new(),
            wireguard_public_key: String::new(),
            underlay_mtu: 0,
            authority_mode: mode,
            agent_transport: Default::default(),
            agent_advertise_addr: String::new(),
            agent_grpc_port: 0,
            nfs_mount: None,
            migration_advertise_addr: String::new(),
            legacy_copy_replay_v1: false,
        }),
    };

    let node_repo = NodeRepository::new(pool.clone());

    // A definite core-managed report persists to the column.
    crate::inventory::InventoryService::report_node_inventory(
        &inventory_service,
        report("node-inv-cm", proto::AuthorityMode::CoreManaged as i32),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        node_repo
            .get_authority_mode(&NodeId::new("node-inv-cm").unwrap())
            .await
            .unwrap()
            .as_deref(),
        Some("core-managed")
    );

    // UNSPECIFIED (pre-#378 agent) stores NULL — the fail-open edge.
    crate::inventory::InventoryService::report_node_inventory(
        &inventory_service,
        report("node-inv-unset", proto::AuthorityMode::Unspecified as i32),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        node_repo
            .get_authority_mode(&NodeId::new("node-inv-unset").unwrap())
            .await
            .unwrap(),
        None,
        "unspecified mode must persist NULL (fail-open)"
    );

    // An unknown enum int (e.g. a future mode an old CP does not know)
    // ingests to NULL too — not an error, not a persisted garbage value.
    crate::inventory::InventoryService::report_node_inventory(
        &inventory_service,
        report("node-inv-unknown", 99),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        node_repo
            .get_authority_mode(&NodeId::new("node-inv-unknown").unwrap())
            .await
            .unwrap(),
        None,
        "an unknown authority-mode enum int must persist NULL (fail-open)"
    );

    // An unspecified re-report must not wipe an established mode (the
    // upsert COALESCEs like the version columns).
    crate::inventory::InventoryService::report_node_inventory(
        &inventory_service,
        report("node-inv-cm", proto::AuthorityMode::Unspecified as i32),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        node_repo
            .get_authority_mode(&NodeId::new("node-inv-cm").unwrap())
            .await
            .unwrap()
            .as_deref(),
        Some("core-managed"),
        "an unspecified re-report must not wipe an established mode"
    );

    // A mode flip (core-managed → legacy at agent restart) overwrites.
    crate::inventory::InventoryService::report_node_inventory(
        &inventory_service,
        report("node-inv-cm", proto::AuthorityMode::Legacy as i32),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        node_repo
            .get_authority_mode(&NodeId::new("node-inv-cm").unwrap())
            .await
            .unwrap()
            .as_deref(),
        Some("legacy")
    );
}

#[tokio::test]
async fn report_node_inventory_persists_legacy_copy_replay_capability() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let inventory_service = crate::inventory::InventoryServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        VtepRepository::new(pool.clone()),
        NfsMountRepository::new(pool.clone()),
    );
    let node_repo = NodeRepository::new(pool.clone());
    let node_id = NodeId::new("node-inv-replay").unwrap();

    let report = |capability: bool| proto::ReportNodeInventoryRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-inv-replay".into(),
            requested_by: "test".into(),
            target_node_id: node_id.to_string(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        inventory: Some(proto::NodeInventory {
            node_id: node_id.to_string(),
            hostname: "host".into(),
            legacy_copy_replay_v1: capability,
            ..Default::default()
        }),
    };

    // A post-#959 agent advertises the capability; it is persisted and
    // exposed to the (future) dispatch-side negotiation.
    crate::inventory::InventoryService::report_node_inventory(
        &inventory_service,
        report(true),
        None,
    )
    .await
    .unwrap();
    assert!(node_repo.get_legacy_copy_replay_v1(&node_id).await.unwrap());

    // An old agent omits the field (proto default false). The report must
    // withdraw the claim rather than inherit it.
    crate::inventory::InventoryService::report_node_inventory(
        &inventory_service,
        report(false),
        None,
    )
    .await
    .unwrap();
    assert!(
        !node_repo.get_legacy_copy_replay_v1(&node_id).await.unwrap(),
        "absent/false capability must not leave a stale true in the store"
    );
}

// ── E07.1b: inventory reports persist NFS mount facts ─────────────────

fn nfs_test_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn nfs_test_facts(status: proto::NfsMountStatus) -> proto::NfsMountFacts {
    proto::NfsMountFacts {
        mount_path: "/mnt/chv-shared".into(),
        export_source: "10.0.0.5:/export/chv".into(),
        fsid: "00000000000000ab".into(),
        fstype: "nfs4".into(),
        version: "4.1".into(),
        options: "rw,vers=4.1,hard,proto=tcp,timeo=600,retrans=2,addr=10.0.0.5".into(),
        writable: true,
        sparse_capable: true,
        uid: Some(9_001),
        gid: Some(9_002),
        capacity_bytes: 1_099_511_627_776,
        available_bytes: 824_633_720_832,
        validated_unix_ms: 1_700_000_000_000,
        status: status as i32,
        detail: String::new(),
    }
}

fn nfs_inventory_report(
    node: &str,
    nfs_mount: Option<proto::NfsMountFacts>,
) -> proto::ReportNodeInventoryRequest {
    proto::ReportNodeInventoryRequest {
        meta: Some(proto::RequestMeta {
            operation_id: format!("op-{node}"),
            requested_by: "test".into(),
            target_node_id: node.into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1_000,
        }),
        inventory: Some(proto::NodeInventory {
            node_id: node.into(),
            hostname: "host-nfs".into(),
            architecture: "x86_64".into(),
            cpu_threads: 2,
            memory_bytes: 1024,
            storage_classes: vec![],
            network_capabilities: vec![],
            hypervisor_capabilities: vec![],
            labels: std::collections::HashMap::new(),
            vtep_ip: String::new(),
            wireguard_public_key: String::new(),
            underlay_mtu: 0,
            authority_mode: Default::default(),
            agent_transport: Default::default(),
            agent_advertise_addr: String::new(),
            agent_grpc_port: 0,
            nfs_mount,
            migration_advertise_addr: String::new(),
            legacy_copy_replay_v1: false,
        }),
    }
}

fn nfs_test_service(pool: StorePool) -> crate::inventory::InventoryServiceImplementation {
    crate::inventory::InventoryServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        VtepRepository::new(pool.clone()),
        NfsMountRepository::new(pool),
    )
}

#[tokio::test]
async fn report_node_inventory_persists_nfs_mount_facts() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let service = nfs_test_service(pool.clone());
    let node_id = NodeId::new("node-nfs-healthy").unwrap();
    let facts = nfs_test_facts(proto::NfsMountStatus::Ok);

    let ack = crate::inventory::InventoryService::report_node_inventory(
        &service,
        nfs_inventory_report("node-nfs-healthy", Some(facts.clone())),
        None,
    )
    .await
    .expect("healthy NFS report must succeed");
    assert_eq!(ack.result.expect("ack result").status, "ok");

    let record = NfsMountRepository::new(pool)
        .get(&node_id)
        .await
        .expect("get")
        .expect("facts row must be persisted");

    assert_eq!(record.mount_path, facts.mount_path);
    assert_eq!(record.export_source, facts.export_source);
    assert_eq!(record.fsid, facts.fsid);
    assert_eq!(record.fstype, facts.fstype);
    assert_eq!(record.version, facts.version);
    assert_eq!(record.options.as_deref(), Some(facts.options.as_str()));
    assert!(record.writable);
    assert!(record.sparse_capable);
    assert_eq!(record.uid, Some(9_001));
    assert_eq!(record.gid, Some(9_002));
    assert_eq!(record.capacity_bytes, 1_099_511_627_776);
    assert_eq!(record.available_bytes, 824_633_720_832);
    assert_eq!(record.validated_unix_ms, facts.validated_unix_ms);
    assert_eq!(record.status, NfsMountStatus::Ok);
    assert!(record.detail.is_none());
    assert!(record.is_eligible());
}

#[tokio::test]
async fn report_node_inventory_persists_unmounted_status_as_ineligible() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let service = nfs_test_service(pool.clone());
    let node_id = NodeId::new("node-nfs-unmounted").unwrap();
    let mut facts = nfs_test_facts(proto::NfsMountStatus::Unmounted);
    facts.writable = false;
    facts.sparse_capable = false;

    crate::inventory::InventoryService::report_node_inventory(
        &service,
        nfs_inventory_report("node-nfs-unmounted", Some(facts)),
        None,
    )
    .await
    .expect("an unmounted export is a valid report, not a rejected one");

    let record = NfsMountRepository::new(pool)
        .get(&node_id)
        .await
        .expect("get")
        .expect("row");
    assert_eq!(record.status, NfsMountStatus::Unmounted);
    assert!(!record.is_eligible());
}

#[tokio::test]
async fn absent_nfs_mount_deletes_previously_persisted_facts() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let service = nfs_test_service(pool.clone());
    let node_id = NodeId::new("node-nfs-withdraw").unwrap();

    crate::inventory::InventoryService::report_node_inventory(
        &service,
        nfs_inventory_report(
            "node-nfs-withdraw",
            Some(nfs_test_facts(proto::NfsMountStatus::Ok)),
        ),
        None,
    )
    .await
    .expect("initial report");
    assert!(NfsMountRepository::new(pool.clone())
        .get(&node_id)
        .await
        .expect("get")
        .is_some());

    // The node stopped reporting NFS (class disabled or withdrawn): the
    // facts row must not outlive the report.
    crate::inventory::InventoryService::report_node_inventory(
        &service,
        nfs_inventory_report("node-nfs-withdraw", None),
        None,
    )
    .await
    .expect("withdrawing report must succeed");
    assert!(NfsMountRepository::new(pool)
        .get(&node_id)
        .await
        .expect("get")
        .is_none());
}

#[tokio::test]
async fn unknown_nfs_status_ingests_as_unspecified_and_ineligible() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let service = nfs_test_service(pool.clone());
    let node_id = NodeId::new("node-nfs-unknown-status").unwrap();
    let mut facts = nfs_test_facts(proto::NfsMountStatus::Ok);
    // A future status integer this control plane does not know.
    facts.status = 99;

    crate::inventory::InventoryService::report_node_inventory(
        &service,
        nfs_inventory_report("node-nfs-unknown-status", Some(facts)),
        None,
    )
    .await
    .expect("unknown status must not reject the whole report");

    let record = NfsMountRepository::new(pool)
        .get(&node_id)
        .await
        .expect("get")
        .expect("row");
    assert_eq!(record.status, NfsMountStatus::Unspecified);
    assert!(!record.is_eligible());
}

#[tokio::test]
async fn tombstoned_node_facts_are_not_written() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_id = NodeId::new("node-nfs-tombstoned").unwrap();
    NodeRepository::new(pool.clone())
        .upsert_node(&NodeUpsertInput {
            node_id: node_id.clone(),
            hostname: "host-nfs-tombstoned".into(),
            display_name: "node-nfs-tombstoned".into(),
            certificate_serial: None,
            server_certificate_serial: None,
            agent_version: None,
            control_plane_version: None,
            agent_transport: None,
            agent_grpc_address: None,
            agent_grpc_port: None,
            agent_advertise_addr: None,
            enrolled_unix_ms: 1_000,
            last_seen_unix_ms: 2_000,
        })
        .await
        .expect("insert node");
    sqlx::query(
        "UPDATE nodes SET removed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
         membership_state = 'removed' WHERE node_id = ?",
    )
    .bind(node_id.as_str())
    .execute(&pool)
    .await
    .expect("tombstone node");

    let service = nfs_test_service(pool.clone());
    crate::inventory::InventoryService::report_node_inventory(
        &service,
        nfs_inventory_report(
            "node-nfs-tombstoned",
            Some(nfs_test_facts(proto::NfsMountStatus::Ok)),
        ),
        None,
    )
    .await
    .expect_err("the existing tombstone gate must reject the report");

    assert!(
        NfsMountRepository::new(pool)
            .get(&node_id)
            .await
            .expect("get")
            .is_none(),
        "facts must not be written for a tombstoned node"
    );
}

#[tokio::test]
async fn nfs_freshness_uses_the_callers_boundary() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let service = nfs_test_service(pool.clone());
    let node_id = NodeId::new("node-nfs-fresh").unwrap();
    let repo = NfsMountRepository::new(pool);

    for (validated, expect_fresh) in [
        (nfs_test_now_ms() - 44_000, true),
        (nfs_test_now_ms() - 46_000, false),
    ] {
        let mut facts = nfs_test_facts(proto::NfsMountStatus::Ok);
        facts.validated_unix_ms = validated;
        crate::inventory::InventoryService::report_node_inventory(
            &service,
            nfs_inventory_report("node-nfs-fresh", Some(facts)),
            None,
        )
        .await
        .expect("report");

        let record = repo.get(&node_id).await.expect("get").expect("row");
        assert_eq!(
            record.is_fresh(nfs_test_now_ms(), 45_000),
            expect_fresh,
            "validated {} ms ago at a 45 s bound",
            nfs_test_now_ms() - validated
        );
    }
}

#[tokio::test]
async fn absurdly_future_nfs_timestamp_is_clamped_to_now() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let service = nfs_test_service(pool.clone());
    let node_id = NodeId::new("node-nfs-future").unwrap();
    let before = nfs_test_now_ms();
    let mut facts = nfs_test_facts(proto::NfsMountStatus::Ok);
    facts.validated_unix_ms = before + 10 * 60 * 1000;
    facts.detail = "clock skew acknowledged".into();

    crate::inventory::InventoryService::report_node_inventory(
        &service,
        nfs_inventory_report("node-nfs-future", Some(facts)),
        None,
    )
    .await
    .expect("a skewed timestamp must not reject the report");

    let record = NfsMountRepository::new(pool)
        .get(&node_id)
        .await
        .expect("get")
        .expect("row");
    assert!(
        record.validated_unix_ms <= nfs_test_now_ms(),
        "future timestamp must be clamped to now, got {}",
        record.validated_unix_ms
    );
    assert_eq!(
        record.detail.as_deref(),
        Some("clock skew acknowledged"),
        "clamping must not rewrite detail"
    );
}

// ── #378: the BFF surface over HTTP (router → mutation service →
//    lifecycle), same harness as the admin-router tests above ───────────

#[tokio::test]
async fn volume_snapshot_and_clone_accepted_over_http_on_core_managed_node() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;
    seed_node_with_authority_mode(&pool, "node-leg", Some("legacy")).await;
    seed_volume_on_node(&pool, "vol-http-cm", "node-cm").await;
    seed_volume_on_node(&pool, "vol-http-leg", "node-leg").await;

    let app = crate::api::router::admin_router(
        test_app_state(pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );
    let token = test_admin_token();

    let post = |path: &str, body: &str| {
        Request::builder()
            .method("POST")
            .uri(path)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };

    // E04: a core-managed snapshot is accepted (200) and journaled for Core
    // execution, exactly like the legacy node below.
    for (volume, label) in [("vol-http-cm", "core-managed"), ("vol-http-leg", "legacy")] {
        let response = app
            .clone()
            .oneshot(post(
                "/v1/volumes/snapshot",
                &format!(r#"{{"volume_id":"{volume}","snapshot_name":"snap-1"}}"#),
            ))
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "{label} snapshot must be accepted"
        );
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["accepted"].as_bool(), Some(true));
    }

    // Clone against a core-managed source over HTTP: same 200 accept.
    let response = app
        .oneshot(post(
            "/v1/volumes/clone",
            r#"{"source_volume_id":"vol-http-cm","target_volume_id":"vol-http-dst"}"#,
        ))
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "core-managed clone must be accepted"
    );
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["accepted"].as_bool(), Some(true));
}

// ─────────────────────────────────────────────────────────────────────
// #499 — the late-fragment resurrection pin (end to end)
// ─────────────────────────────────────────────────────────────────────

/// The #499 scenario, through the real fragment entry point: an
/// operator deletes a network (the BFF route's tombstone — the NDS row
/// kept with a terminal 'Deleting' status and a generation bump), and a
/// `NetworkFragments` report that was queued on the agent before the
/// delete arrives afterwards. The fragment carries a wall-clock
/// generation (the shape that beats the tombstone's small integer), so
/// only the `IS NOT 'Deleting'` conflict-arm term stands between it and
/// a resurrected network.
///
/// Asserted: the ingest fails loudly (the warn + DesiredStateRejected
/// event path), the NDS tombstone survives byte-for-byte, the physical
/// `networks` row is not re-asserted, and no exposure row lands. The
/// network stays deleted.
#[tokio::test]
async fn late_network_fragment_cannot_resurrect_a_deleted_network() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();

    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-499', 'host-499', 'host-499')",
    )
    .execute(&pool)
    .await
    .unwrap();

    // The pre-delete shape: a live network the agent has applied and
    // reported (NDS generation 3 — BFF create writes 1, two updates
    // bumped it).
    sqlx::query(
        "INSERT INTO networks (network_id, node_id, display_name, network_class) \
         VALUES ('net-499', 'node-499', 'tenant-net', 'bridge')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO network_desired_state (network_id, desired_generation, desired_status) \
         VALUES ('net-499', 3, 'Active')",
    )
    .execute(&pool)
    .await
    .unwrap();

    // The operator delete — the exact tombstone shape the BFF
    // route's transaction writes (#499). Production reserves the generation
    // from the #972 durable sequence; this test stands in with a relative
    // `+ 1` because it only needs to dominate the seeded value.
    sqlx::query(
        r#"
        INSERT INTO network_desired_state (
            network_id, desired_generation, desired_status, updated_by,
            requested_at, updated_at
        )
        VALUES ('net-499', 1, 'Deleting', 'op@test', strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))
        ON CONFLICT (network_id) DO UPDATE SET
            desired_status = 'Deleting',
            desired_generation = network_desired_state.desired_generation + 1,
            updated_by = EXCLUDED.updated_by,
            updated_at = EXCLUDED.updated_at
        "#,
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        sqlx::query_as::<_, (i64, Option<String>)>(
            "SELECT desired_generation, desired_status FROM network_desired_state \
             WHERE network_id = 'net-499'"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        (4, Some("Deleting".into())),
        "the tombstone must have landed at generation 4 (3 + 1)"
    );

    // The fragment rides a dispatched operation (the agent echoes the
    // operation id of the intent it applied) — seeded so the rejection
    // event's FK (`events.operation_id REFERENCES operations`) holds.
    sqlx::query(
        "INSERT INTO operations (operation_id, idempotency_key, resource_kind, resource_id, \
         operation_type, status) \
         VALUES ('op-499-late', 'op-499-late', 'network', 'net-499', 'ApplyNetworkDesiredState', 'Succeeded')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let node_repo = NodeRepository::new(pool.clone());
    let desired_state_repo = DesiredStateRepository::new(pool.clone());
    let event_repo = EventRepository::new(pool.clone());

    let service = ReconcileServiceImplementation::new(
        node_repo,
        desired_state_repo,
        event_repo,
        ObservedStateRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
    );

    // The late fragment: the agent's deferred-report shape — the spec it
    // applied BEFORE the delete, echoed with a wall-clock-milliseconds
    // generation (what the CP-side mutation verbs mint; the worst case
    // for the tombstone's small-integer generation).
    let spec_json = r#"{"network_class": "bridge", "exposures": [{"service_name": "web", "protocol": "tcp", "listen_port": 80, "target_port": 8080}]}"#;
    let request = proto::ApplyNetworkDesiredStateRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-499-late".into(),
            requested_by: "agent".into(),
            target_node_id: "node-499".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1_769_000_000_000,
        }),
        node_id: "node-499".into(),
        network_id: "net-499".into(),
        fragment: Some(proto::DesiredStateFragment {
            id: "net-499".into(),
            kind: "Network".into(),
            generation: "1769000000000".into(),
            spec_json: spec_json.as_bytes().to_vec(),
            policy_json: vec![],
            updated_at: "2026-10-07T00:00:00Z".into(),
            updated_by: "agent".into(),
        }),
    };

    let result = service.apply_network_desired_state(request, None).await;
    assert!(
        result.is_err(),
        "a fragment for a tombstoned network must be dropped, got: {:?}",
        result
    );

    // No NDS resurrection, no physical re-assert, no exposures.
    assert_eq!(
        sqlx::query_as::<_, (i64, Option<String>)>(
            "SELECT desired_generation, desired_status FROM network_desired_state \
             WHERE network_id = 'net-499'"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        (4, Some("Deleting".into())),
        "the tombstone must survive the late fragment byte-for-byte"
    );
    assert_eq!(
        sqlx::query_as::<_, (Option<String>, String)>(
            "SELECT node_id, display_name FROM networks WHERE network_id = 'net-499'"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        (Some("node-499".into()), "tenant-net".into()),
        "the physical networks row must not be re-asserted by the refused fragment"
    );
    let exposures: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM network_exposures WHERE network_id = 'net-499'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(exposures, 0, "no exposure row may land for a tombstone");

    // The loud refusal: the DesiredStateRejected event the fragment
    // path emits before returning the error (beside the warn log).
    let rejected: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE resource_id = 'net-499' AND event_type = 'DesiredStateRejected'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        rejected > 0,
        "the refused fragment must leave a desired_state_rejected event"
    );
}

// ---------------------------------------------------------------------------
// Static Web UI serving (issue #447 — decision D3 target)
// ---------------------------------------------------------------------------

/// A minimal built-UI-tree fixture: the SPA shell, one content-hashed
/// immutable asset, and one plain asset — enough to pin the ServeDir
/// route, the SPA fallback, and both Cache-Control postures without a
/// real `ui/build` (which is gitignored, hence ServeDir-from-disk
/// rather than rust-embed in the first place).
fn fixture_ui_tree() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("ui tempdir");
    std::fs::write(
        dir.path().join("index.html"),
        "<!doctype html><html><body>chv-ui-fixture-shell</body></html>",
    )
    .expect("write index.html");
    let immutable = dir.path().join("_app").join("immutable");
    std::fs::create_dir_all(&immutable).expect("mkdir _app/immutable");
    std::fs::write(
        immutable.join("app.HASH1234.js"),
        "// chv-ui-fixture-immutable-asset",
    )
    .expect("write immutable asset");
    std::fs::write(
        dir.path().join("favicon.svg"),
        "<svg><!-- chv-ui-fixture-favicon --></svg>",
    )
    .expect("write favicon");
    dir
}

fn webui_enabled_at(dir: &std::path::Path) -> chv_config::WebUiConfig {
    chv_config::WebUiConfig {
        enabled: true,
        dir: dir.to_path_buf(),
    }
}

#[tokio::test]
async fn webui_root_serves_index_html_with_no_cache() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let ui = fixture_ui_tree();
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let app = crate::api::router::admin_router(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        webui_enabled_at(ui.path()),
    );

    let response = app
        .oneshot(
            axum::http::Request::get("/")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    // ServeDir guesses the content type from the extension.
    assert!(response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/html")));
    // nginx parity (`location = /index.html`): the shell is never
    // cached, or an upgrade serves a stale shell against new hashed
    // assets.
    assert_eq!(
        response
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-cache, no-store, must-revalidate")
    );
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = std::str::from_utf8(&body).unwrap();
    assert!(
        text.contains("chv-ui-fixture-shell"),
        "the served bytes must be the fixture index.html"
    );
}

#[tokio::test]
async fn webui_spa_fallback_serves_index_html() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let ui = fixture_ui_tree();
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let app = crate::api::router::admin_router(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        webui_enabled_at(ui.path()),
    );

    // A client-side route that has no file behind it — the
    // `try_files … /index.html` leg.
    let response = app
        .oneshot(
            axum::http::Request::get("/vms/some-vm/console-history")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-cache, no-store, must-revalidate"),
        "the SPA fallback serves index.html, so it gets index.html's no-cache header"
    );
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = std::str::from_utf8(&body).unwrap();
    assert!(text.contains("chv-ui-fixture-shell"));
}

#[tokio::test]
async fn webui_immutable_asset_served_with_one_year_cache() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let ui = fixture_ui_tree();
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let app = crate::api::router::admin_router(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        webui_enabled_at(ui.path()),
    );

    let response = app
        .oneshot(
            axum::http::Request::get("/_app/immutable/app.HASH1234.js")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    // nginx parity (`location /_app/immutable/`): content-hashed
    // filenames make the response permanently cacheable.
    assert_eq!(
        response
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("public, max-age=31536000, immutable")
    );
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(
        std::str::from_utf8(&body).unwrap(),
        "// chv-ui-fixture-immutable-asset",
        "the served bytes must be the fixture asset's real bytes"
    );
}

#[tokio::test]
async fn webui_plain_asset_carries_no_cache_control() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let ui = fixture_ui_tree();
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let app = crate::api::router::admin_router(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        webui_enabled_at(ui.path()),
    );

    // nginx parity: only the shell and the immutable tree carry
    // Cache-Control; every other asset gets none.
    let response = app
        .oneshot(
            axum::http::Request::get("/favicon.svg")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers().get("cache-control"), None);
}

#[tokio::test]
async fn webui_reserved_prefixes_keep_the_json_404() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let ui = fixture_ui_tree();
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let app = crate::api::router::admin_router(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        webui_enabled_at(ui.path()),
    );

    // Issue #447's reserved list, verbatim: /v1, /api, /admin, /health*,
    // /ready, /internal, /metrics. An unmatched path under one of these
    // is an API miss and must stay machine-readable JSON — never the
    // SPA's index.html.
    for path in [
        "/v1/does-not-exist",
        "/api/v1/does-not-exist",
        "/admin/does-not-exist",
        "/internal/does-not-exist",
        "/metrics/does-not-exist",
        "/healthnothing",
        "/ready/does-not-exist",
    ] {
        let response = app
            .clone()
            .oneshot(
                axum::http::Request::get(path)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "GET {path}");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            json["error"]["code"], "NOT_IMPLEMENTED",
            "GET {path} must keep the JSON 404 shape"
        );
    }
}

#[tokio::test]
async fn webui_disabled_keeps_the_json_404_everywhere() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    // The fail-closed default ([webui] absent / enabled = false): the
    // router is byte-identical to the pre-#447 fallback.
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let app = crate::api::router::admin_router(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );

    for path in ["/", "/vms/some-vm"] {
        let response = app
            .clone()
            .oneshot(
                axum::http::Request::get(path)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "GET {path}");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["error"]["code"], "NOT_IMPLEMENTED");
    }
}

#[tokio::test]
async fn webui_assets_get_the_security_headers() {
    use tower::ServiceExt;

    let ui = fixture_ui_tree();
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let app = crate::api::router::admin_router(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        webui_enabled_at(ui.path()),
    );

    // The router-level security_headers layer wraps the fallback too —
    // a served asset must carry the same CSP/nosniff/DENY/referrer set
    // as every API response (issue #447's verification requirement).
    let response = app
        .oneshot(
            axum::http::Request::get("/")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let headers = response.headers();
    assert!(headers.get("content-security-policy").is_some());
    assert_eq!(
        headers
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        headers.get("x-frame-options").and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    assert!(headers.get("referrer-policy").is_some());
}

#[tokio::test]
async fn security_headers_hsts_only_when_tls_configured() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let (viewer, operator) = crate::api::agent_admin::agent_admin_disabled_routers();
    let plaintext = crate::api::router::admin_router_with_guest_agents(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
        Some((viewer, operator)),
        None,
        chv_common::build_info::BuildInfo::unknown(),
    );
    let response = plaintext
        .oneshot(
            axum::http::Request::get("/health")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response
            .headers()
            .get("strict-transport-security")
            .is_none(),
        "plaintext listener must not emit HSTS"
    );
    assert!(response.headers().get("content-security-policy").is_some());

    let (viewer, operator) = crate::api::agent_admin::agent_admin_disabled_routers();
    let tls = crate::api::router::admin_router_with_guest_agents_and_tls(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
        Some((viewer, operator)),
        None,
        chv_common::build_info::BuildInfo::unknown(),
        true,
    );
    let response = tls
        .oneshot(
            axum::http::Request::get("/health")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("strict-transport-security")
            .and_then(|v| v.to_str().ok()),
        Some("max-age=31536000")
    );
    // Existing hardening headers stay intact alongside HSTS.
    assert!(response.headers().get("content-security-policy").is_some());
    assert_eq!(
        response
            .headers()
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        response
            .headers()
            .get("x-frame-options")
            .and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    assert!(response.headers().get("referrer-policy").is_some());
}

#[tokio::test]
async fn webui_enabled_does_not_change_v1_auth_or_csrf() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let ui = fixture_ui_tree();
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let app = crate::api::router::admin_router(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        webui_enabled_at(ui.path()),
    );

    // Forbidden outcome unchanged (issue #447's verification
    // requirement): a matched /v1 route still demands authentication —
    // the static fallback never shields API routes.
    let response = app
        .clone()
        .oneshot(
            axum::http::Request::post("/v1/vms")
                .header("content-type", "application/json")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["code"], "UNAUTHORIZED");

    // Authentication now runs before the backup fence (the fence replaced
    // handlers that each required `BearerToken`): an anonymous request gets
    // 401, never the 501 posture message.
    let response = app
        .clone()
        .oneshot(
            axum::http::Request::get("/api/v1/backup-history")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    // And the CSRF middleware's content-type gate is untouched for an
    // authenticated caller: a form-native POST to a matched legacy route
    // still dies in the middleware with 415 before the fence/handler runs.
    let response = app
        .oneshot(
            axum::http::Request::post("/api/v1/backup-jobs")
                .header("authorization", format!("Bearer {}", test_admin_token()))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["code"], "CSRF_REJECTED");

    // With a valid credential the fence still answers deterministically: the
    // route exists (501), it did not move (404).
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let app = crate::api::router::admin_router(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
    );
    let response = app
        .oneshot(
            axum::http::Request::get("/api/v1/backup-history")
                .header("authorization", format!("Bearer {}", test_admin_token()))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
}

#[tokio::test]
async fn webui_matched_routes_still_win_over_the_fallback() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let ui = fixture_ui_tree();
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let app = crate::api::router::admin_router(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        webui_enabled_at(ui.path()),
    );

    // The fallback only fires when NO route matches: the real /health
    // route keeps answering JSON, not the UI shell.
    let response = app
        .oneshot(
            axum::http::Request::get("/health")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(json.get("status").is_some());
}

#[tokio::test]
async fn webui_missing_dir_is_a_404_not_a_crash() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    // enabled = true with a directory that does not exist: every UI
    // route 404s (ServeDir/ServeFile find nothing) — fail-closed, no
    // panic, no 500. The startup warn names the directory.
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let app = crate::api::router::admin_router(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        webui_enabled_at(std::path::Path::new("/nonexistent/chv/ui-fixture")),
    );

    let response = app
        .oneshot(
            axum::http::Request::get("/")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn webui_non_get_static_request_is_method_not_allowed() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    let ui = fixture_ui_tree();
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let app = crate::api::router::admin_router(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        webui_enabled_at(ui.path()),
    );

    // ServeDir answers non-GET/HEAD with 405 (nginx parity: static
    // files reject POST). Disclosed, not specced by #447 — the issue
    // only specifies GET serving.
    let response = app
        .oneshot(
            axum::http::Request::post("/")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn webui_metrics_stays_prometheus_and_renamed_ui_route_serves_the_spa() {
    use axum::http::StatusCode;
    use tower::ServiceExt;

    // #447 review ruling 2 (2026-10-07): the UI's former top-level
    // /metrics page (an Overview alias, ui/src/routes/metrics) was
    // shadowed by this matched admin prometheus route on every hard
    // load — F5/deep-link returned 401 or prometheus text and the SPA's
    // client-side redirect never ran. The SvelteKit route is renamed to
    // /observability; this pin is the fix's proof: /metrics keeps the
    // admin-gated prometheus route (untouched, per the ruling), and the
    // renamed path is a non-reserved SPA route served the shell.
    let ui = fixture_ui_tree();
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let app = crate::api::router::admin_router(
        test_app_state(test_db.pool.clone()),
        crate::convergence_metrics::new_shared(),
        webui_enabled_at(ui.path()),
    );

    // /metrics without a token: still the admin gate's 401 — the static
    // fallback never shields the matched route.
    let response = app
        .clone()
        .oneshot(
            axum::http::Request::get("/metrics")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    // /metrics with a valid admin token: the prometheus handler itself
    // (200 with the exposition, or 503 "metrics recorder not
    // initialized" in this test process — either proves the route
    // matched and auth passed; what it must never be is the SPA shell).
    let response = app
        .clone()
        .oneshot(
            axum::http::Request::get("/metrics")
                .header("authorization", format!("Bearer {}", test_admin_token()))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        response.status() == StatusCode::OK || response.status() == StatusCode::SERVICE_UNAVAILABLE,
        "an authenticated /metrics request must reach the prometheus handler"
    );
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(
        !std::str::from_utf8(&body)
            .unwrap()
            .contains("chv-ui-fixture-shell"),
        "/metrics must never serve the SPA shell"
    );

    // The renamed UI route: a non-reserved path, so the SPA fallback
    // serves the shell and the client-side redirect to / can run.
    let response = app
        .oneshot(
            axum::http::Request::get("/observability")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(std::str::from_utf8(&body)
        .unwrap()
        .contains("chv-ui-fixture-shell"));
}

// ---------------------------------------------------------------------------
// cluster-1.0 E02: node lifecycle completion
// ---------------------------------------------------------------------------

async fn seed_e02_node(
    pool: &StorePool,
    node_id: &str,
    desired_state: &str,
    heartbeat_age_seconds: Option<i64>,
    inventory_age_seconds: Option<i64>,
    certificate_serial: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name, certificate_serial) \
         VALUES (?, ?, ?, ?)",
    )
    .bind(node_id)
    .bind(node_id)
    .bind(node_id)
    .bind(certificate_serial)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO node_desired_state \
         (node_id, desired_generation, desired_state, scheduling_paused) \
         VALUES (?, 1, ?, 0)",
    )
    .bind(node_id)
    .bind(desired_state)
    .execute(pool)
    .await
    .unwrap();
    if let Some(age) = heartbeat_age_seconds {
        sqlx::query(
            "INSERT INTO node_observed_state \
             (node_id, observed_generation, observed_state, health_status, runtime_status, last_seen_at) \
             VALUES (?, 1, ?, 'healthy', 'Running', strftime('%Y-%m-%dT%H:%M:%SZ','now', ?))",
        )
        .bind(node_id)
        .bind(desired_state)
        .bind(format!("-{age} seconds"))
        .execute(pool)
        .await
        .unwrap();
    }
    if let Some(age) = inventory_age_seconds {
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, last_reported_at) \
             VALUES (?, 'x86_64', 8, 8192, strftime('%Y-%m-%dT%H:%M:%SZ','now', ?))",
        )
        .bind(node_id)
        .bind(format!("-{age} seconds"))
        .execute(pool)
        .await
        .unwrap();
    }
}

async fn seed_e02_vm(
    pool: &StorePool,
    vm_id: &str,
    node_id: &str,
    desired_power_state: &str,
    observed_runtime: Option<&str>,
) {
    sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?, ?, ?)")
        .bind(vm_id)
        .bind(node_id)
        .bind(vm_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO vm_desired_state \
         (vm_id, desired_generation, desired_power_state, target_node_id) \
         VALUES (?, 1, ?, ?)",
    )
    .bind(vm_id)
    .bind(desired_power_state)
    .bind(node_id)
    .execute(pool)
    .await
    .unwrap();
    if let Some(runtime) = observed_runtime {
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status, health_status, node_id) \
             VALUES (?, 1, ?, 'healthy', ?)",
        )
        .bind(vm_id)
        .bind(runtime)
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
    }
}

fn e02_service(pool: &StorePool) -> LifecycleServiceImplementation {
    LifecycleServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
    )
}

fn e02_meta(operation_id: &str, node_id: &str) -> proto::RequestMeta {
    proto::RequestMeta {
        operation_id: operation_id.into(),
        requested_by: "test-operator".into(),
        target_node_id: node_id.into(),
        desired_state_version: "2".into(),
        request_unix_ms: 1000,
    }
}

async fn wait_for_vm_operation_id(pool: &StorePool, vm_id: &str, operation_type: &str) -> String {
    loop {
        let found: Option<String> = sqlx::query_scalar(
            "SELECT operation_id FROM operations \
             WHERE resource_kind = 'vm' AND resource_id = ? AND operation_type = ? \
             ORDER BY rowid DESC LIMIT 1",
        )
        .bind(vm_id)
        .bind(operation_type)
        .fetch_optional(pool)
        .await
        .unwrap();
        if let Some(operation_id) = found {
            return operation_id;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn test_drain_blocks_running_workloads_without_opt_in_and_stops_with_it() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-drain-e02",
        "TenantReady",
        Some(1),
        Some(1),
        None,
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-drain-e02",
        "node-drain-e02",
        "Running",
        Some("Running"),
    )
    .await;
    let service = e02_service(&pool);

    let blocked = service
        .drain_node(
            proto::DrainNodeRequest {
                meta: Some(e02_meta("op-drain-blocked", "node-drain-e02")),
                node_id: "node-drain-e02".into(),
                allow_workload_stop: false,
            },
            None,
        )
        .await;
    match blocked {
        Err(ControlPlaneServiceError::ClusterApi {
            status: 409, code, ..
        }) if code == "DRAIN_BLOCKED" => {}
        other => panic!("expected DRAIN_BLOCKED, got {other:?}"),
    }

    service
        .drain_node(
            proto::DrainNodeRequest {
                meta: Some(e02_meta("op-drain-allow", "node-drain-e02")),
                node_id: "node-drain-e02".into(),
                allow_workload_stop: true,
            },
            None,
        )
        .await
        .expect("drain with allow_workload_stop succeeds");

    let stop_ops: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE operation_type = 'StopVm' AND resource_id = 'vm-drain-e02'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stop_ops, 1, "drain must journal a durable StopVm intent");
    let desired: String = sqlx::query_scalar(
        "SELECT desired_state FROM node_desired_state WHERE node_id = 'node-drain-e02'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(desired, "Draining");
}

#[tokio::test]
async fn test_enter_maintenance_guards_running_workloads_and_requires_force_reason() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-maint-e02",
        "TenantReady",
        Some(1),
        Some(1),
        None,
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-maint-e02",
        "node-maint-e02",
        "Running",
        Some("Running"),
    )
    .await;
    let service = e02_service(&pool);
    let request = |force: bool, reason: &str| proto::EnterMaintenanceRequest {
        meta: Some(e02_meta("op-maint-e02", "node-maint-e02")),
        node_id: "node-maint-e02".into(),
        reason: reason.into(),
        force,
    };

    let blocked = service
        .enter_maintenance(request(false, "upgrade"), None)
        .await;
    assert!(matches!(
        blocked,
        Err(ControlPlaneServiceError::ClusterApi { code, .. }) if code == "DRAIN_BLOCKED"
    ));

    let no_reason = service.enter_maintenance(request(true, "  "), None).await;
    assert!(matches!(
        no_reason,
        Err(ControlPlaneServiceError::InvalidArgument(_))
    ));

    service
        .enter_maintenance(request(true, "forced upgrade"), None)
        .await
        .expect("forced maintenance with a reason succeeds");
    let membership: String =
        sqlx::query_scalar("SELECT membership_state FROM nodes WHERE node_id = 'node-maint-e02'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(membership, "maintenance");
}

#[tokio::test]
async fn test_exit_maintenance_requires_fresh_evidence() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-exit-stale",
        "Maintenance",
        Some(60),
        Some(120),
        None,
    )
    .await;
    let service = e02_service(&pool);

    let result = service
        .exit_maintenance(
            proto::ExitMaintenanceRequest {
                meta: Some(e02_meta("op-exit-stale", "node-exit-stale")),
                node_id: "node-exit-stale".into(),
            },
            None,
        )
        .await;
    assert!(matches!(
        result,
        Err(ControlPlaneServiceError::ClusterApi { status: 409, code, .. })
            if code == "NODE_NOT_SCHEDULABLE"
    ));
}

#[tokio::test]
async fn test_resume_scheduling_rejects_non_tenant_ready_lifecycle() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(&pool, "node-resume-maint", "Maintenance", None, None, None).await;
    let service = e02_service(&pool);

    let result = service
        .resume_node_scheduling(
            proto::ResumeNodeSchedulingRequest {
                meta: Some(e02_meta("op-resume-maint", "node-resume-maint")),
                node_id: "node-resume-maint".into(),
            },
            None,
        )
        .await;
    assert!(matches!(
        result,
        Err(ControlPlaneServiceError::ClusterApi { status: 409, code, .. })
            if code == "NODE_NOT_SCHEDULABLE"
    ));
}

#[tokio::test]
async fn test_remove_node_refuses_unsafe_running_and_unreachable_workloads() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(&pool, "node-rem-run", "TenantReady", Some(1), Some(1), None).await;
    seed_e02_vm(
        &pool,
        "vm-rem-run",
        "node-rem-run",
        "Running",
        Some("Running"),
    )
    .await;
    let service = e02_service(&pool);

    let running = service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta("op-rem-run", "node-rem-run")),
                node_id: "node-rem-run".into(),
                allow_workload_stop: false,
                reason: "retire".into(),
            },
            None,
        )
        .await;
    assert!(matches!(
        running,
        Err(ControlPlaneServiceError::ClusterApi { status: 409, code, .. })
            if code == "NODE_REMOVAL_UNSAFE"
    ));

    seed_e02_node(
        &pool,
        "node-rem-unreachable",
        "TenantReady",
        Some(120),
        Some(1),
        None,
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-rem-unreachable",
        "node-rem-unreachable",
        "Stopped",
        Some("Stopped"),
    )
    .await;
    let unreachable = service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta("op-rem-unreachable", "node-rem-unreachable")),
                node_id: "node-rem-unreachable".into(),
                allow_workload_stop: true,
                reason: "retire".into(),
            },
            None,
        )
        .await;
    assert!(matches!(
        unreachable,
        Err(ControlPlaneServiceError::ClusterApi { status: 409, code, .. })
            if code == "NODE_REMOVAL_UNSAFE"
    ));

    let removed: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM nodes WHERE removed_at IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(removed, 0, "a refused removal must not tombstone the node");
}

#[tokio::test]
async fn test_remove_node_tombstones_after_observed_stop_and_revokes_certificate() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-rem-ok",
        "TenantReady",
        Some(1),
        Some(1),
        Some("0b1c2d3e"),
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-rem-ok",
        "node-rem-ok",
        "Stopped",
        Some("Stopped"),
    )
    .await;
    let service = e02_service(&pool);

    let response = service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta("op-rem-ok", "node-rem-ok")),
                node_id: "node-rem-ok".into(),
                allow_workload_stop: false,
                reason: "hardware decommission".into(),
            },
            None,
        )
        .await
        .expect("a confirmed-stopped workload permits removal");
    let first_operation = response.result.unwrap();
    assert_eq!(first_operation.status, "OK");

    let (removed_at, membership, endpoint): (Option<String>, String, Option<String>) =
        sqlx::query_as(
            "SELECT removed_at, membership_state, agent_ws_address FROM nodes WHERE node_id = 'node-rem-ok'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(removed_at.is_some());
    assert_eq!(membership, "removed");
    assert!(endpoint.is_none());

    let reason: String = sqlx::query_scalar(
        "SELECT reason FROM node_certificate_revocations WHERE certificate_serial = '0b1c2d3e'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(reason, "node removed: hardware decommission");

    // Idempotent retry: no second tombstone/revocation, still successful.
    let again = service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta("op-rem-ok-2", "node-rem-ok")),
                node_id: "node-rem-ok".into(),
                allow_workload_stop: true,
                reason: "retry".into(),
            },
            None,
        )
        .await
        .expect("removal of an already removed node is an idempotent success");
    let replay = again.result.unwrap();
    assert_eq!(replay.status, "OK");
    assert_eq!(
        replay.operation_id, first_operation.operation_id,
        "an idempotent replay must return the operation that removed the node"
    );
}

#[tokio::test]
async fn test_removed_node_refuses_start_but_allows_cleanup_stop_and_delete() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-cleaned",
        "TenantReady",
        Some(120),
        Some(120),
        None,
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-clean-stop",
        "node-cleaned",
        "Running",
        Some("Stopped"),
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-clean-delete",
        "node-cleaned",
        "Stopped",
        Some("Stopped"),
    )
    .await;
    sqlx::query(
        "UPDATE nodes SET removed_at = '2026-01-01T00:00:00Z', \
         membership_state = 'removed' WHERE node_id = 'node-cleaned'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let service = e02_service(&pool);

    let start = service
        .start_vm(
            proto::StartVmRequest {
                meta: Some(e02_meta("op-clean-start", "node-cleaned")),
                node_id: "node-cleaned".into(),
                vm_id: "vm-clean-stop".into(),
            },
            None,
        )
        .await;
    assert!(
        matches!(
            start,
            Err(ControlPlaneServiceError::ClusterApi { status: 404, code, .. })
                if code == "NODE_NOT_FOUND"
        ),
        "a removed node must never accept a start intent"
    );

    let stop = service
        .stop_vm(
            proto::StopVmRequest {
                meta: Some(e02_meta("op-clean-stop", "node-cleaned")),
                node_id: "node-cleaned".into(),
                vm_id: "vm-clean-stop".into(),
                force: false,
            },
            None,
        )
        .await
        .expect("stop is control-plane cleanup after removal");
    assert_eq!(stop.result.unwrap().status, "OK");
    let stop_status: String = sqlx::query_scalar(
        "SELECT status FROM operations WHERE idempotency_key = 'request:op-clean-stop'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        stop_status, "Succeeded",
        "cleanup stop must not stay Accepted for a removed host"
    );
    let desired: String = sqlx::query_scalar(
        "SELECT desired_power_state FROM vm_desired_state WHERE vm_id = 'vm-clean-stop'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(desired, "Stopped");

    let delete = service
        .delete_vm(
            proto::DeleteVmRequest {
                meta: Some(e02_meta("op-clean-delete", "node-cleaned")),
                node_id: "node-cleaned".into(),
                vm_id: "vm-clean-delete".into(),
                force: false,
            },
            None,
        )
        .await
        .expect("delete is control-plane cleanup after removal");
    assert_eq!(delete.result.unwrap().status, "OK");
    let delete_status: String = sqlx::query_scalar(
        "SELECT status FROM operations WHERE idempotency_key = 'request:op-clean-delete'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(delete_status, "Succeeded");
    let observed: String = sqlx::query_scalar(
        "SELECT runtime_status FROM vm_observed_state WHERE vm_id = 'vm-clean-delete'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        observed, "Deleted",
        "cleanup delete must write the same observed tombstone as a dispatched delete"
    );
}

#[tokio::test]
async fn cleanup_admission_persists_intent_when_removal_won_the_race() {
    // Interleaving: the cleanup op is journaled, removal commits and marks it
    // Failed/NODE_REMOVED, and only then does admission run. The cleanup
    // helper must still write the requested power state before the caller
    // supersedes the operation; otherwise it reports success while the VM
    // keeps displaying Running.
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-race",
        "TenantReady",
        Some(120),
        Some(120),
        None,
    )
    .await;
    seed_e02_vm(&pool, "vm-race", "node-race", "Running", Some("Running")).await;
    sqlx::query(
        "INSERT INTO operations (operation_id, idempotency_key, resource_kind, resource_id, \
         operation_type, status, requested_by, desired_generation, error_code, \
         requested_at, created_at, updated_at) \
         VALUES ('op-race', 'StopVm:vm-race', 'vm', 'vm-race', 'StopVm', 'Failed', \
                 'test-operator', 1, 'NODE_REMOVED', \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .execute(&pool)
    .await
    .unwrap();
    let service = e02_service(&pool);
    let desired_repo = DesiredStateRepository::new(pool.clone());

    let error = service
        .persist_cleanup_intent_and_accept_adopted(
            &chv_controlplane_types::domain::OperationId::new("op-race").unwrap(),
            None,
            move || async move {
                desired_repo
                    .set_vm_power_state(
                        &VmPowerStatePatchInput {
                            vm_id: chv_controlplane_types::domain::ResourceId::new("vm-race")
                                .unwrap(),
                            desired_generation: Generation::new(1),
                            desired_status: None,
                            requested_by: Some("test-operator".into()),
                            updated_by: None,
                            target_node_id: Some(NodeId::new("node-race").unwrap()),
                            desired_power_state: Some("Stopped".into()),
                            requested_unix_ms: 2000,
                        },
                        None,
                    )
                    .await
            },
        )
        .await
        .expect_err("removal already terminalized the operation");

    assert!(
        matches!(
            error,
            ControlPlaneServiceError::ClusterApi { status: 404, ref code, .. }
                if code == "NODE_NOT_FOUND"
        ),
        "the caller must see the removal race, not success: {error:?}"
    );
    let desired: String = sqlx::query_scalar(
        "SELECT desired_power_state FROM vm_desired_state WHERE vm_id = 'vm-race'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        desired, "Stopped",
        "cleanup admission must persist the requested intent before completion"
    );

    // The caller's cleanup completion then supersedes the recorded outcome.
    let operation_repo = OperationRepository::new(pool.clone());
    assert!(operation_repo
        .complete_cleanup_succeeded(
            &chv_controlplane_types::domain::OperationId::new("op-race").unwrap(),
            None,
            3000,
        )
        .await
        .unwrap());
    let status: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = 'op-race'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "Succeeded");
}

#[tokio::test]
async fn cleanup_persistence_failure_never_destroys_the_removal_outcome_and_stays_retryable() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-fail",
        "TenantReady",
        Some(120),
        Some(120),
        None,
    )
    .await;
    seed_e02_vm(&pool, "vm-fail", "node-fail", "Running", Some("Stopped")).await;
    for (operation_id, status, code) in [
        ("op-removed-fail", "Failed", Some("NODE_REMOVED")),
        ("op-retry-fail", "Pending", None),
    ] {
        sqlx::query(
            "INSERT INTO operations (operation_id, idempotency_key, resource_kind, resource_id, \
             operation_type, status, requested_by, desired_generation, error_code, \
             requested_at, created_at, updated_at) \
             VALUES (?, ?, 'vm', 'vm-fail', 'StopVm', ?, 'test-operator', 1, ?, \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(operation_id)
        .bind(format!("request:{operation_id}"))
        .bind(status)
        .bind(code)
        .execute(&pool)
        .await
        .unwrap();
    }
    let service = e02_service(&pool);
    let fail = || async {
        Err::<(), ControlPlaneServiceError>(ControlPlaneServiceError::Internal(
            "persist boom".into(),
        ))
    };

    // Removal already recorded the truthful terminal outcome: a later
    // persistence failure must not overwrite it.
    let removed_id = chv_controlplane_types::domain::OperationId::new("op-removed-fail").unwrap();
    service
        .persist_cleanup_intent_and_accept_adopted(&removed_id, None, fail)
        .await
        .expect_err("the persistence error is still returned");
    let (status, code): (String, Option<String>) = sqlx::query_as(
        "SELECT status, error_code FROM operations WHERE operation_id = 'op-removed-fail'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "Failed");
    assert_eq!(code.as_deref(), Some("NODE_REMOVED"));

    // An active cleanup that fails to persist is recorded as retryable, not
    // terminally lost.
    let retry_id = chv_controlplane_types::domain::OperationId::new("op-retry-fail").unwrap();
    service
        .persist_cleanup_intent_and_accept_adopted(&retry_id, None, fail)
        .await
        .expect_err("the persistence error is still returned");
    let (status, code): (String, Option<String>) = sqlx::query_as(
        "SELECT status, error_code FROM operations WHERE operation_id = 'op-retry-fail'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "Failed");
    assert_eq!(code.as_deref(), Some("INTENT_PERSISTENCE_FAILED"));

    // The node is then removed, and the same request id retries the cleanup:
    // the successful persistence supersedes INTENT_PERSISTENCE_FAILED.
    sqlx::query("UPDATE nodes SET removed_at = '2026-01-01T00:00:00Z' WHERE node_id = 'node-fail'")
        .execute(&pool)
        .await
        .unwrap();
    let ack = service
        .stop_vm(
            proto::StopVmRequest {
                meta: Some(e02_meta("op-retry-fail", "node-fail")),
                node_id: "node-fail".into(),
                vm_id: "vm-fail".into(),
                force: false,
            },
            None,
        )
        .await
        .expect("the retry completes the retained cleanup");
    assert_eq!(ack.result.unwrap().status, "OK");
    let status: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = 'op-retry-fail'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "Succeeded");
    let desired: String = sqlx::query_scalar(
        "SELECT desired_power_state FROM vm_desired_state WHERE vm_id = 'vm-fail'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(desired, "Stopped");
}

/// #994: seed a live `SnapshotVolume` operation that owns the volume's
/// in-flight marker.
async fn seed_994_snapshot_operation(
    pool: &StorePool,
    operation_id: &str,
    volume_id: &str,
    snapshot_name: &str,
) {
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) \
         VALUES ('node-994', 'host', 'host')",
    )
    .execute(pool)
    .await
    .expect("seed the node");
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes) \
         VALUES (?, 'node-994', ?, 1024)",
    )
    .bind(volume_id)
    .bind(volume_id)
    .execute(pool)
    .await
    .expect("seed the volume");
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, correlation_id, desired_generation, requested_at, created_at, updated_at) \
         VALUES (?, ?, 'volume', ?, 'SnapshotVolume', 'Pending', ?, 1, \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(operation_id)
    .bind(format!("request:{operation_id}"))
    .bind(volume_id)
    .bind(snapshot_name)
    .execute(pool)
    .await
    .expect("seed the operation");
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, snapshot_op, snapshot_name, \
          snapshot_operation_id) \
         VALUES (?, 1, 'Available', 'create', ?, ?)",
    )
    .bind(volume_id)
    .bind(snapshot_name)
    .bind(operation_id)
    .execute(pool)
    .await
    .expect("seed the marker");
}

/// #994: a non-cleanup persist failure is not the authoritative terminal
/// outcome. Node removal can commit `Failed/NODE_REMOVED` while the persist is
/// in flight; the active-only guard must leave that status, code, message and
/// `completed_at` untouched instead of overwriting them.
#[tokio::test]
async fn non_cleanup_persist_failure_keeps_a_racing_removal_outcome() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_994_snapshot_operation(
        &pool,
        "op-994-removed",
        "vol-994-removed",
        "snap-994-removed",
    )
    .await;
    let operation_id = chv_controlplane_types::domain::OperationId::new("op-994-removed").unwrap();
    let removal_pool = pool.clone();
    let error = service
        .persist_intent_and_accept_adopted_when_written(&operation_id, None, move || async move {
            // The tombstone commits its truthful outcome between the persist
            // attempt's start and its failure.
            sqlx::query(
                "UPDATE operations SET status = 'Failed', error_code = 'NODE_REMOVED', \
                 error_message = 'node removed', completed_at = '2026-01-01T00:00:00Z' \
                 WHERE operation_id = 'op-994-removed'",
            )
            .execute(&removal_pool)
            .await
            .expect("simulate a concurrent removal");
            Err::<bool, crate::lifecycle::SnapshotIntentPersistError>(
                crate::lifecycle::SnapshotIntentPersistError::Other(
                    ControlPlaneServiceError::Internal("persist boom".into()),
                ),
            )
        })
        .await
        .expect_err("the persist error is still returned");
    assert!(matches!(error, ControlPlaneServiceError::Internal(_)));
    let (status, code, message, completed_at): (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT status, error_code, error_message, completed_at FROM operations \
         WHERE operation_id = 'op-994-removed'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "Failed");
    assert_eq!(code.as_deref(), Some("NODE_REMOVED"));
    assert_eq!(message.as_deref(), Some("node removed"));
    assert_eq!(
        completed_at.as_deref(),
        Some("2026-01-01T00:00:00Z"),
        "the racing removal's completion timestamp must survive"
    );
}

/// #994: the non-cleanup persist-failure arm still terminalises a live row
/// (active-only) and clears the snapshot marker it owns, so migration
/// preflight cannot refuse the volume forever.
#[tokio::test]
async fn non_cleanup_persist_failure_terminalises_a_live_row_and_clears_the_marker() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_994_snapshot_operation(&pool, "op-994-live", "vol-994-live", "snap-994-live").await;
    let operation_id = chv_controlplane_types::domain::OperationId::new("op-994-live").unwrap();
    service
        .persist_intent_and_accept_adopted(&operation_id, None, || async {
            Err::<(), ControlPlaneServiceError>(ControlPlaneServiceError::Internal(
                "persist boom".into(),
            ))
        })
        .await
        .expect_err("the persist error is still returned");

    let (status, code, completed_at): (String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT status, error_code, completed_at FROM operations WHERE operation_id = 'op-994-live'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "Failed");
    assert_eq!(code.as_deref(), Some("INTENT_PERSISTENCE_FAILED"));
    assert!(completed_at.is_some(), "the live row is terminalised");
    let marker: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT snapshot_op, snapshot_name, snapshot_operation_id \
         FROM volume_desired_state WHERE volume_id = 'vol-994-live'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(marker, (None, None, None));
}

#[tokio::test]
async fn test_remove_node_refuses_an_unreachable_node_even_without_workloads() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-rem-empty-unreachable",
        "TenantReady",
        Some(120),
        Some(1),
        None,
    )
    .await;
    let service = e02_service(&pool);

    let result = service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta(
                    "op-rem-empty-unreachable",
                    "node-rem-empty-unreachable",
                )),
                node_id: "node-rem-empty-unreachable".into(),
                allow_workload_stop: true,
                reason: "hardware failure".into(),
            },
            None,
        )
        .await;
    assert!(
        matches!(
            result,
            Err(ControlPlaneServiceError::ClusterApi { status: 409, code, .. })
                if code == "NODE_REMOVAL_UNSAFE"
        ),
        "without a confirmed power-off, even an empty unreachable host is unsafe to remove"
    );
    let removed_at: Option<String> = sqlx::query_scalar(
        "SELECT removed_at FROM nodes WHERE node_id = 'node-rem-empty-unreachable'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(removed_at.is_none());
}

#[tokio::test]
async fn test_drain_retries_reconcile_missing_stop_intents_and_return_the_recorded_op() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-drain-retry",
        "TenantReady",
        Some(1),
        Some(1),
        None,
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-drain-retry",
        "node-drain-retry",
        "Running",
        Some("Running"),
    )
    .await;
    let service = e02_service(&pool);

    let first = service
        .drain_node(
            proto::DrainNodeRequest {
                meta: Some(e02_meta("op-drain-retry-first", "node-drain-retry")),
                node_id: "node-drain-retry".into(),
                allow_workload_stop: true,
            },
            None,
        )
        .await
        .expect("first drain succeeds");
    let first_operation = first.result.unwrap().operation_id;

    // Simulate the stop intent going missing after the first acknowledgement.
    sqlx::query(
        "DELETE FROM operations WHERE operation_type = 'StopVm' AND resource_id = 'vm-drain-retry'",
    )
    .execute(&pool)
    .await
    .unwrap();

    let retry = service
        .drain_node(
            proto::DrainNodeRequest {
                meta: Some(e02_meta("op-drain-retry-second", "node-drain-retry")),
                node_id: "node-drain-retry".into(),
                allow_workload_stop: true,
            },
            None,
        )
        .await
        .expect("a retry on a Draining node re-reconciles");
    assert_eq!(
        retry.result.unwrap().operation_id,
        first_operation,
        "a retry must return the recorded drain operation, not a synthetic id"
    );
    let stop_ops: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE operation_type = 'StopVm' AND resource_id = 'vm-drain-retry'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stop_ops, 1, "the retry must re-journal the missing stop");
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NodeControlUnderTest {
    Pause,
    Resume,
    Drain,
    EnterMaintenance,
    ExitMaintenance,
}

impl NodeControlUnderTest {
    const ALL: [Self; 5] = [
        Self::Pause,
        Self::Resume,
        Self::Drain,
        Self::EnterMaintenance,
        Self::ExitMaintenance,
    ];

    fn operation_type(self) -> &'static str {
        match self {
            Self::Pause => "PauseNodeScheduling",
            Self::Resume => "ResumeNodeScheduling",
            Self::Drain => "DrainNode",
            Self::EnterMaintenance => "EnterMaintenance",
            Self::ExitMaintenance => "ExitMaintenance",
        }
    }

    fn slug(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Drain => "drain",
            Self::EnterMaintenance => "maint",
            Self::ExitMaintenance => "exit",
        }
    }

    /// Seed the node in the pre-state each control expects.
    async fn seed(self, pool: &StorePool, node_id: &str) {
        match self {
            Self::Pause => {
                seed_e02_node(pool, node_id, "TenantReady", Some(1), Some(1), None).await;
                sqlx::query("UPDATE nodes SET membership_state = 'active' WHERE node_id = ?")
                    .bind(node_id)
                    .execute(pool)
                    .await
                    .unwrap();
            }
            Self::Resume => {
                seed_e02_node(pool, node_id, "TenantReady", Some(1), Some(1), None).await;
                sqlx::query("UPDATE nodes SET membership_state = 'cordoned' WHERE node_id = ?")
                    .bind(node_id)
                    .execute(pool)
                    .await
                    .unwrap();
                sqlx::query(
                    "UPDATE node_desired_state SET scheduling_paused = 1 WHERE node_id = ?",
                )
                .bind(node_id)
                .execute(pool)
                .await
                .unwrap();
            }
            Self::Drain => {
                seed_e02_node(pool, node_id, "TenantReady", Some(1), Some(1), None).await;
            }
            Self::EnterMaintenance => {
                seed_e02_node(pool, node_id, "TenantReady", Some(1), Some(1), None).await;
            }
            Self::ExitMaintenance => {
                seed_e02_node(pool, node_id, "Maintenance", Some(1), Some(1), None).await;
                sqlx::query("UPDATE nodes SET membership_state = 'maintenance' WHERE node_id = ?")
                    .bind(node_id)
                    .execute(pool)
                    .await
                    .unwrap();
                sqlx::query(
                    "UPDATE node_desired_state SET state_reason = 'upgrade' WHERE node_id = ?",
                )
                .bind(node_id)
                .execute(pool)
                .await
                .unwrap();
            }
        }
    }

    /// Seed the node after the control's state change has already applied,
    /// matching the legacy row left behind when the old accept-for-dispatch
    /// path eventually failed `DISPATCH_FAILED`.
    async fn seed_applied(self, pool: &StorePool, node_id: &str) {
        self.seed(pool, node_id).await;
        match self {
            Self::Pause => {
                sqlx::query(
                    "UPDATE node_desired_state SET scheduling_paused = 1 WHERE node_id = ?",
                )
                .bind(node_id)
                .execute(pool)
                .await
                .unwrap();
                sqlx::query("UPDATE nodes SET membership_state = 'cordoned' WHERE node_id = ?")
                    .bind(node_id)
                    .execute(pool)
                    .await
                    .unwrap();
            }
            Self::Resume => {
                sqlx::query(
                    "UPDATE node_desired_state SET scheduling_paused = 0 WHERE node_id = ?",
                )
                .bind(node_id)
                .execute(pool)
                .await
                .unwrap();
                sqlx::query("UPDATE nodes SET membership_state = 'active' WHERE node_id = ?")
                    .bind(node_id)
                    .execute(pool)
                    .await
                    .unwrap();
            }
            Self::Drain => {
                sqlx::query(
                    "UPDATE node_desired_state \
                     SET desired_state = 'Draining', allow_workload_stop = 1 \
                     WHERE node_id = ?",
                )
                .bind(node_id)
                .execute(pool)
                .await
                .unwrap();
            }
            Self::EnterMaintenance => {
                sqlx::query(
                    "UPDATE node_desired_state \
                     SET desired_state = 'Maintenance', state_reason = 'upgrade' \
                     WHERE node_id = ?",
                )
                .bind(node_id)
                .execute(pool)
                .await
                .unwrap();
                sqlx::query("UPDATE nodes SET membership_state = 'maintenance' WHERE node_id = ?")
                    .bind(node_id)
                    .execute(pool)
                    .await
                    .unwrap();
            }
            Self::ExitMaintenance => {
                sqlx::query(
                    "UPDATE node_desired_state \
                     SET desired_state = 'TenantReady', state_reason = NULL \
                     WHERE node_id = ?",
                )
                .bind(node_id)
                .execute(pool)
                .await
                .unwrap();
                sqlx::query("UPDATE nodes SET membership_state = 'active' WHERE node_id = ?")
                    .bind(node_id)
                    .execute(pool)
                    .await
                    .unwrap();
            }
        }
    }

    async fn call(
        self,
        service: &LifecycleServiceImplementation,
        node_id: &str,
        caller_operation_id: &str,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        self.call_with_meta(
            service,
            node_id,
            Some(e02_meta(caller_operation_id, node_id)),
        )
        .await
    }

    /// The BFF/WebUI request shape: no caller operation id and the reserved
    /// auto-generation handoff.
    async fn call_auto(
        self,
        service: &LifecycleServiceImplementation,
        node_id: &str,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        self.call_with_meta(
            service,
            node_id,
            Some(proto::RequestMeta {
                operation_id: String::new(),
                requested_by: "bff-operator".into(),
                target_node_id: node_id.into(),
                desired_state_version: chv_controlplane_store::DESIRED_GENERATION_AUTO.into(),
                request_unix_ms: 1000,
            }),
        )
        .await
    }

    async fn call_with_meta(
        self,
        service: &LifecycleServiceImplementation,
        node_id: &str,
        meta: Option<proto::RequestMeta>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        match self {
            Self::Pause => {
                service
                    .pause_node_scheduling(
                        proto::PauseNodeSchedulingRequest {
                            meta,
                            node_id: node_id.into(),
                        },
                        None,
                    )
                    .await
            }
            Self::Resume => {
                service
                    .resume_node_scheduling(
                        proto::ResumeNodeSchedulingRequest {
                            meta,
                            node_id: node_id.into(),
                        },
                        None,
                    )
                    .await
            }
            Self::Drain => {
                service
                    .drain_node(
                        proto::DrainNodeRequest {
                            meta,
                            node_id: node_id.into(),
                            allow_workload_stop: true,
                        },
                        None,
                    )
                    .await
            }
            Self::EnterMaintenance => {
                service
                    .enter_maintenance(
                        proto::EnterMaintenanceRequest {
                            meta,
                            node_id: node_id.into(),
                            reason: "upgrade".into(),
                            force: false,
                        },
                        None,
                    )
                    .await
            }
            Self::ExitMaintenance => {
                service
                    .exit_maintenance(
                        proto::ExitMaintenanceRequest {
                            meta,
                            node_id: node_id.into(),
                        },
                        None,
                    )
                    .await
            }
        }
    }

    async fn assert_applied(self, pool: &StorePool, node_id: &str) {
        let (desired_state, reason, paused, allow_stop, membership): (
            String,
            Option<String>,
            i64,
            Option<i64>,
            String,
        ) = sqlx::query_as(
            "SELECT nds.desired_state, nds.state_reason, nds.scheduling_paused, \
                    nds.allow_workload_stop, n.membership_state \
             FROM node_desired_state nds JOIN nodes n ON n.node_id = nds.node_id \
             WHERE nds.node_id = ?",
        )
        .bind(node_id)
        .fetch_one(pool)
        .await
        .unwrap();

        match self {
            Self::Pause => {
                assert_eq!(paused, 1, "{self:?}: scheduling must be paused");
                assert_eq!(membership, "cordoned", "{self:?}: membership");
            }
            Self::Resume => {
                assert_eq!(paused, 0, "{self:?}: scheduling must resume");
                assert_eq!(membership, "active", "{self:?}: membership");
            }
            Self::Drain => {
                assert_eq!(desired_state, "Draining", "{self:?}: desired state");
                assert_eq!(allow_stop, Some(1), "{self:?}: allow_workload_stop");
            }
            Self::EnterMaintenance => {
                assert_eq!(desired_state, "Maintenance", "{self:?}: desired state");
                assert_eq!(reason.as_deref(), Some("upgrade"), "{self:?}: reason");
                assert_eq!(membership, "maintenance", "{self:?}: membership");
            }
            Self::ExitMaintenance => {
                assert_eq!(desired_state, "TenantReady", "{self:?}: desired state");
                assert_eq!(reason, None, "{self:?}: reason cleared");
                assert_eq!(membership, "active", "{self:?}: membership");
            }
        }
    }
}

async fn read_node_control_operation(
    pool: &StorePool,
    operation_id: &str,
) -> (String, Option<String>, Option<String>, Option<String>, i64) {
    sqlx::query_as(
        "SELECT status, error_code, error_message, completed_at, dispatch_attempts \
         FROM operations WHERE operation_id = ?",
    )
    .bind(operation_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn assert_node_control_operation_succeeded(
    pool: &StorePool,
    operation_id: &str,
    operation_type: &str,
    resource_id: &str,
) {
    assert_node_control_operation_succeeded_with_failed_events(
        pool,
        operation_id,
        operation_type,
        resource_id,
        0,
    )
    .await;
}

/// Like [`assert_node_control_operation_succeeded`], but allows a retried
/// legacy failure row to retain the genuine `OperationFailed` event from the
/// attempt it supersedes.
async fn assert_node_control_operation_succeeded_with_failed_events(
    pool: &StorePool,
    operation_id: &str,
    operation_type: &str,
    resource_id: &str,
    expected_failed_events: i64,
) {
    let (status, error_code, error_message, completed_at, dispatch_attempts): (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        i64,
    ) = read_node_control_operation(pool, operation_id).await;
    assert_eq!(
        status, "Succeeded",
        "{operation_type}: node control must terminalize truthfully"
    );
    assert_eq!(error_code, None, "{operation_type}: no error_code");
    assert_eq!(error_message, None, "{operation_type}: no error_message");
    assert!(
        completed_at.is_some(),
        "{operation_type}: completed_at must be stamped"
    );
    assert_eq!(
        dispatch_attempts, 0,
        "{operation_type}: no agent dispatch attempt may be recorded or fabricated"
    );
    let failed_events: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE operation_id = ? AND event_type = 'OperationFailed'",
    )
    .bind(operation_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        failed_events, expected_failed_events,
        "{operation_type}: unexpected OperationFailed event count"
    );
    let claimable: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations \
         WHERE operation_type = ? AND resource_kind = 'node' AND resource_id = ? \
           AND status IN ('Pending', 'Accepted', 'Running', 'RetryPending')",
    )
    .bind(operation_type)
    .bind(resource_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        claimable, 0,
        "{operation_type}: no row may remain claimable for async agent dispatch"
    );
}

async fn seed_legacy_failed_node_control_operation(
    pool: &StorePool,
    operation_id: &str,
    operation_type: &str,
    node_id: &str,
    code: &str,
) {
    seed_legacy_node_control_operation(
        pool,
        operation_id,
        operation_type,
        node_id,
        "Failed",
        Some(code),
        Some(&format!("request:{operation_id}")),
    )
    .await;
}

async fn seed_legacy_node_control_operation(
    pool: &StorePool,
    operation_id: &str,
    operation_type: &str,
    node_id: &str,
    status: &str,
    error_code: Option<&str>,
    idempotency_key: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, error_code, error_message, requested_by, completed_at, \
          requested_at, created_at, updated_at) \
         VALUES (?, ?, 'node', ?, ?, ?, ?, \
                 CASE WHEN ? IS NULL THEN NULL ELSE 'legacy failure' END, 'legacy', \
                 CASE WHEN ? IN ('Pending', 'Accepted', 'Running', 'RetryPending') \
                      THEN NULL ELSE '2026-01-01T00:00:00Z' END, \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .bind(operation_id)
    .bind(idempotency_key.unwrap_or(operation_id))
    .bind(node_id)
    .bind(operation_type)
    .bind(status)
    .bind(error_code)
    .bind(error_code)
    .bind(status)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn test_node_controls_terminalize_succeeded_without_agent_dispatch() {
    for rpc in NodeControlUnderTest::ALL {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let pool = test_db.pool.clone();
        let node_id = format!("nc-{}", rpc.slug());
        rpc.seed(&pool, &node_id).await;
        let service = e02_service(&pool);

        let ack = rpc
            .call(&service, &node_id, "caller-node-control")
            .await
            .unwrap_or_else(|e| panic!("{rpc:?}: node control failed: {e:?}"));
        let result = ack.result.expect("ack result");
        assert_eq!(result.status, "OK", "{rpc:?}: ack status");
        assert_node_control_operation_succeeded(
            &pool,
            &result.operation_id,
            rpc.operation_type(),
            &node_id,
        )
        .await;
        let leaked_dispatch: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations \
             WHERE operation_type = ? AND resource_id = ? AND dispatch_attempts != 0",
        )
        .bind(rpc.operation_type())
        .bind(&node_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            leaked_dispatch, 0,
            "{rpc:?}: synchronous CP control must not record a dispatch attempt"
        );
        rpc.assert_applied(&pool, &node_id).await;
    }
}

#[tokio::test]
async fn test_node_controls_terminalize_succeeded_in_core_managed_mode() {
    for rpc in NodeControlUnderTest::ALL {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let pool = test_db.pool.clone();
        let node_id = format!("nc-cm-{}", rpc.slug());
        rpc.seed(&pool, &node_id).await;
        sqlx::query("UPDATE node_inventory SET authority_mode = 'core-managed' WHERE node_id = ?")
            .bind(&node_id)
            .execute(&pool)
            .await
            .unwrap();
        let service = e02_service(&pool);

        let ack = rpc
            .call(&service, &node_id, "caller-node-control-core-managed")
            .await
            .unwrap_or_else(|e| panic!("{rpc:?}: core-managed node control failed: {e:?}"));
        let result = ack.result.expect("ack result");
        assert_eq!(result.status, "OK", "{rpc:?}: ack status");
        assert_node_control_operation_succeeded(
            &pool,
            &result.operation_id,
            rpc.operation_type(),
            &node_id,
        )
        .await;
        rpc.assert_applied(&pool, &node_id).await;
    }
}

#[tokio::test]
async fn test_node_control_idempotent_replay_returns_the_recorded_operation() {
    for rpc in NodeControlUnderTest::ALL {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let pool = test_db.pool.clone();
        let node_id = format!("nc-replay-{}", rpc.slug());
        rpc.seed(&pool, &node_id).await;
        let service = e02_service(&pool);

        let first = rpc
            .call(&service, &node_id, "caller-node-replay")
            .await
            .unwrap_or_else(|e| panic!("{rpc:?}: first call failed: {e:?}"))
            .result
            .expect("first ack result");
        assert_eq!(first.status, "OK");
        assert_node_control_operation_succeeded(
            &pool,
            &first.operation_id,
            rpc.operation_type(),
            &node_id,
        )
        .await;

        let second = rpc
            .call(&service, &node_id, "caller-node-replay")
            .await
            .unwrap_or_else(|e| panic!("{rpc:?}: replay failed: {e:?}"))
            .result
            .expect("second ack result");
        assert_eq!(second.status, "OK", "{rpc:?}: replay ack status");
        assert_eq!(
            second.operation_id, first.operation_id,
            "{rpc:?}: replay must return the recorded operation id"
        );

        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations \
             WHERE operation_type = ? AND resource_kind = 'node' AND resource_id = ?",
        )
        .bind(rpc.operation_type())
        .bind(&node_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 1, "{rpc:?}: replay must not journal a second row");
        assert_node_control_operation_succeeded(
            &pool,
            &first.operation_id,
            rpc.operation_type(),
            &node_id,
        )
        .await;
        rpc.assert_applied(&pool, &node_id).await;
    }
}

#[tokio::test]
async fn test_legacy_node_control_failed_dispatch_retry_terminalizes_succeeded() {
    for rpc in NodeControlUnderTest::ALL {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let pool = test_db.pool.clone();
        let node_id = format!("nc-legacy-{}", rpc.slug());
        rpc.seed_applied(&pool, &node_id).await;
        let legacy_id = format!("{}-legacy-dispatch-failed", rpc.operation_type());
        seed_legacy_failed_node_control_operation(
            &pool,
            &legacy_id,
            rpc.operation_type(),
            &node_id,
            "DISPATCH_FAILED",
        )
        .await;

        let service = e02_service(&pool);
        let ack = rpc
            .call(&service, &node_id, &legacy_id)
            .await
            .unwrap_or_else(|e| panic!("{rpc:?}: legacy retry failed: {e:?}"));
        let result = ack.result.expect("legacy retry ack result");
        assert_eq!(result.status, "OK", "{rpc:?}: legacy retry ack status");
        assert_eq!(
            result.operation_id, legacy_id,
            "{rpc:?}: retry must complete and return the recorded legacy operation"
        );

        let (status, error_code, error_message, completed_at, dispatch_attempts): (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            i64,
        ) = read_node_control_operation(&pool, &legacy_id).await;
        assert_eq!(status, "Succeeded", "{rpc:?}: legacy failure superseded");
        assert_eq!(error_code, None, "{rpc:?}: error_code cleared");
        assert_eq!(error_message, None, "{rpc:?}: error_message cleared");
        assert_ne!(
            completed_at.as_deref(),
            Some("2026-01-01T00:00:00Z"),
            "{rpc:?}: completed_at refreshed by completion"
        );
        assert_eq!(
            dispatch_attempts, 0,
            "{rpc:?}: completion must not fabricate a dispatch attempt"
        );
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations \
             WHERE operation_type = ? AND resource_kind = 'node' AND resource_id = ?",
        )
        .bind(rpc.operation_type())
        .bind(&node_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 1, "{rpc:?}: retry must reuse the legacy row");
        let claimable: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations \
             WHERE operation_type = ? AND resource_id = ? \
               AND status IN ('Pending', 'Accepted', 'Running', 'RetryPending')",
        )
        .bind(rpc.operation_type())
        .bind(&node_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(claimable, 0, "{rpc:?}: no claimable row after retry");
        rpc.assert_applied(&pool, &node_id).await;
    }
}

#[tokio::test]
async fn test_node_control_retry_of_legacy_accepted_row_completes_succeeded() {
    for rpc in NodeControlUnderTest::ALL {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let pool = test_db.pool.clone();
        let node_id = format!("node-legacy-accepted-{}", rpc.slug());
        rpc.seed_applied(&pool, &node_id).await;
        let legacy_id = format!("{}-legacy-accepted", rpc.operation_type());
        let key = format!("request:{legacy_id}");
        seed_legacy_node_control_operation(
            &pool,
            &legacy_id,
            rpc.operation_type(),
            &node_id,
            "Accepted",
            None,
            Some(&key),
        )
        .await;

        let service = e02_service(&pool);
        let ack = rpc
            .call(&service, &node_id, &legacy_id)
            .await
            .unwrap_or_else(|e| panic!("{rpc:?}: legacy accepted retry failed: {e:?}"));
        let result = ack.result.expect("legacy accepted ack result");
        assert_eq!(
            result.operation_id, legacy_id,
            "{rpc:?}: retry must return the recorded legacy operation"
        );
        assert_node_control_operation_succeeded(&pool, &legacy_id, rpc.operation_type(), &node_id)
            .await;
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations \
             WHERE operation_type = ? AND resource_kind = 'node' AND resource_id = ?",
        )
        .bind(rpc.operation_type())
        .bind(&node_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 1, "{rpc:?}: no duplicate row is journaled");
        rpc.assert_applied(&pool, &node_id).await;

        // The same legacy Accepted retry on a node whose target state has not
        // applied yet must apply the state writes before terminalizing it.
        let fresh_db = chv_controlplane_store::test_util::TestDb::new().await;
        let fresh_pool = fresh_db.pool.clone();
        let fresh_node_id = format!("node-la-fresh-{}", rpc.slug());
        rpc.seed(&fresh_pool, &fresh_node_id).await;
        let fresh_legacy_id = format!("{}-legacy-accepted-fresh", rpc.operation_type());
        let fresh_key = format!("request:{fresh_legacy_id}");
        seed_legacy_node_control_operation(
            &fresh_pool,
            &fresh_legacy_id,
            rpc.operation_type(),
            &fresh_node_id,
            "Accepted",
            None,
            Some(&fresh_key),
        )
        .await;
        let fresh_service = e02_service(&fresh_pool);
        let fresh_ack = rpc
            .call(&fresh_service, &fresh_node_id, &fresh_legacy_id)
            .await
            .unwrap_or_else(|e| panic!("{rpc:?}: fresh legacy accepted retry failed: {e:?}"));
        assert_eq!(
            fresh_ack.result.expect("fresh ack result").operation_id,
            fresh_legacy_id,
            "{rpc:?}: fresh retry must return the recorded legacy operation"
        );
        assert_node_control_operation_succeeded(
            &fresh_pool,
            &fresh_legacy_id,
            rpc.operation_type(),
            &fresh_node_id,
        )
        .await;
        let fresh_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations \
             WHERE operation_type = ? AND resource_kind = 'node' AND resource_id = ?",
        )
        .bind(rpc.operation_type())
        .bind(&fresh_node_id)
        .fetch_one(&fresh_pool)
        .await
        .unwrap();
        assert_eq!(fresh_count, 1, "{rpc:?}: fresh retry journals one row");
        rpc.assert_applied(&fresh_pool, &fresh_node_id).await;
    }
}

#[tokio::test]
async fn test_node_control_auto_fresh_id_retry_reuses_and_reconciles_stale_rows() {
    for rpc in NodeControlUnderTest::ALL {
        // A stale Pending row from an interrupted attempt on a node whose
        // target state has not applied yet is reused and completed after the
        // fresh auto request's own writes.
        {
            let test_db = chv_controlplane_store::test_util::TestDb::new().await;
            let pool = test_db.pool.clone();
            let node_id = format!("node-auto-pending-{}", rpc.slug());
            rpc.seed(&pool, &node_id).await;
            let stale_id = format!("{}-stale-pending", rpc.operation_type());
            seed_legacy_node_control_operation(
                &pool,
                &stale_id,
                rpc.operation_type(),
                &node_id,
                "Pending",
                None,
                None,
            )
            .await;

            let service = e02_service(&pool);
            let ack = rpc
                .call_auto(&service, &node_id)
                .await
                .unwrap_or_else(|e| panic!("{rpc:?}: auto retry failed: {e:?}"));
            let result = ack.result.expect("auto retry ack result");
            assert_eq!(
                result.operation_id, stale_id,
                "{rpc:?}: fresh auto retry must reuse the stale Pending row"
            );
            assert_node_control_operation_succeeded(
                &pool,
                &stale_id,
                rpc.operation_type(),
                &node_id,
            )
            .await;
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM operations \
                 WHERE operation_type = ? AND resource_kind = 'node' AND resource_id = ?",
            )
            .bind(rpc.operation_type())
            .bind(&node_id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(count, 1, "{rpc:?}: fresh retry must not duplicate the row");
            rpc.assert_applied(&pool, &node_id).await;
        }

        // Every stale retryable sibling (Pending, legacy Accepted, legacy
        // Failed) is reconciled once the already-applied/fresh request's
        // required writes succeed.
        {
            let test_db = chv_controlplane_store::test_util::TestDb::new().await;
            let pool = test_db.pool.clone();
            let node_id = format!("node-auto-siblings-{}", rpc.slug());
            rpc.seed_applied(&pool, &node_id).await;
            let pending_id = format!("{}-auto-stale-pending", rpc.operation_type());
            let accepted_id = format!("{}-auto-stale-accepted", rpc.operation_type());
            let failed_id = format!("{}-auto-stale-failed", rpc.operation_type());
            for (id, status, code) in [
                (pending_id.as_str(), "Pending", None),
                (accepted_id.as_str(), "Accepted", None),
                (failed_id.as_str(), "Failed", Some("DISPATCH_FAILED")),
            ] {
                seed_legacy_node_control_operation(
                    &pool,
                    id,
                    rpc.operation_type(),
                    &node_id,
                    status,
                    code,
                    None,
                )
                .await;
            }

            let service = e02_service(&pool);
            let ack = rpc
                .call_auto(&service, &node_id)
                .await
                .unwrap_or_else(|e| panic!("{rpc:?}: auto sibling retry failed: {e:?}"));
            let result = ack.result.expect("auto sibling ack result");
            assert_eq!(
                result.operation_id, failed_id,
                "{rpc:?}: ack must report the newest recorded retryable row"
            );
            for id in [&pending_id, &accepted_id, &failed_id] {
                assert_node_control_operation_succeeded(&pool, id, rpc.operation_type(), &node_id)
                    .await;
            }
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM operations \
                 WHERE operation_type = ? AND resource_kind = 'node' AND resource_id = ?",
            )
            .bind(rpc.operation_type())
            .bind(&node_id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(
                count, 3,
                "{rpc:?}: reconciliation must complete siblings without creating a duplicate"
            );
            rpc.assert_applied(&pool, &node_id).await;
        }
    }
}

#[tokio::test]
async fn test_enter_maintenance_already_maintenance_applies_membership_before_completion() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_id = "node-maint-membership-repair";
    NodeControlUnderTest::EnterMaintenance
        .seed_applied(&pool, node_id)
        .await;
    // Desired state is Maintenance but the membership projection drifted.
    sqlx::query("UPDATE nodes SET membership_state = 'cordoned' WHERE node_id = ?")
        .bind(node_id)
        .execute(&pool)
        .await
        .unwrap();
    let stale_id = "EnterMaintenance-stale-pending";
    let key = format!("request:{stale_id}");
    seed_legacy_node_control_operation(
        &pool,
        stale_id,
        "EnterMaintenance",
        node_id,
        "Pending",
        None,
        Some(&key),
    )
    .await;

    let service = e02_service(&pool);
    let ack = NodeControlUnderTest::EnterMaintenance
        .call(&service, node_id, stale_id)
        .await
        .expect("already-maintenance retry succeeds");
    let result = ack.result.unwrap();
    assert_eq!(result.operation_id, stale_id);
    let membership: String =
        sqlx::query_scalar("SELECT membership_state FROM nodes WHERE node_id = ?")
            .bind(node_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        membership, "maintenance",
        "already-maintenance retry must repair the membership projection"
    );
    assert_node_control_operation_succeeded(&pool, stale_id, "EnterMaintenance", node_id).await;
}

#[tokio::test]
async fn test_enter_maintenance_already_maintenance_membership_failure_fails_recorded_rows_truthfully(
) {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_id = "node-maint-membership-fail";
    NodeControlUnderTest::EnterMaintenance
        .seed_applied(&pool, node_id)
        .await;
    sqlx::query("UPDATE nodes SET membership_state = 'cordoned' WHERE node_id = ?")
        .bind(node_id)
        .execute(&pool)
        .await
        .unwrap();
    let requested_id = "EnterMaintenance-membership-fail-requested";
    let requested_key = format!("request:{requested_id}");
    seed_legacy_node_control_operation(
        &pool,
        requested_id,
        "EnterMaintenance",
        node_id,
        "Pending",
        None,
        Some(&requested_key),
    )
    .await;
    let sibling_id = "EnterMaintenance-membership-fail-sibling";
    seed_legacy_node_control_operation(
        &pool,
        sibling_id,
        "EnterMaintenance",
        node_id,
        "Pending",
        None,
        None,
    )
    .await;
    sqlx::query(
        "CREATE TRIGGER fail_membership_update \
         BEFORE UPDATE OF membership_state ON nodes \
         WHEN OLD.node_id = 'node-maint-membership-fail' \
         BEGIN \
             SELECT RAISE(ABORT, 'simulated membership write failure'); \
         END",
    )
    .execute(&pool)
    .await
    .unwrap();

    let service = e02_service(&pool);
    let error = NodeControlUnderTest::EnterMaintenance
        .call(&service, node_id, requested_id)
        .await
        .expect_err("membership write failure must fail the already-maintenance retry");
    assert!(matches!(error, ControlPlaneServiceError::Store(_)));

    let (status, error_code, completed_at): (String, Option<String>, Option<String>) =
        sqlx::query_as(
            "SELECT status, error_code, completed_at FROM operations WHERE operation_id = ?",
        )
        .bind(requested_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "Failed");
    assert_eq!(error_code.as_deref(), Some("INTENT_PERSISTENCE_FAILED"));
    assert!(completed_at.is_some());
    let failed_events: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE operation_id = ? AND event_type = 'OperationFailed'",
    )
    .bind(requested_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(failed_events, 1);
    // The sibling Pending row must not be completed before the membership
    // write is known to have committed.
    let sibling_status: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
            .bind(sibling_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(sibling_status, "Pending");
    let membership: String =
        sqlx::query_scalar("SELECT membership_state FROM nodes WHERE node_id = ?")
            .bind(node_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(membership, "cordoned");

    // Once the membership write can apply, a fresh auto retry completes the
    // retryable rows truthfully (including the earlier failed attempt).
    sqlx::query("DROP TRIGGER fail_membership_update")
        .execute(&pool)
        .await
        .unwrap();
    let retry = NodeControlUnderTest::EnterMaintenance
        .call_auto(&service, node_id)
        .await
        .expect("retry after membership write recovers succeeds");
    let retry_result = retry.result.unwrap();
    assert_eq!(
        retry_result.operation_id, sibling_id,
        "ack reports the newest recorded row"
    );
    assert_node_control_operation_succeeded_with_failed_events(
        &pool,
        requested_id,
        "EnterMaintenance",
        node_id,
        1,
    )
    .await;
    assert_node_control_operation_succeeded(&pool, sibling_id, "EnterMaintenance", node_id).await;
    let membership: String =
        sqlx::query_scalar("SELECT membership_state FROM nodes WHERE node_id = ?")
            .bind(node_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(membership, "maintenance");
}

#[tokio::test]
async fn test_node_control_membership_failure_does_not_mark_succeeded() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_id = "node-membership-race";
    NodeControlUnderTest::Pause.seed(&pool, node_id).await;
    // Simulate the node disappearing after the intent commit but before the
    // required membership write: the intent update removes the node row, so
    // `set_membership_state` matches zero rows and fails.
    sqlx::query(
        "CREATE TRIGGER remove_node_after_pause_intent \
         AFTER UPDATE ON node_desired_state \
         WHEN NEW.node_id = 'node-membership-race' AND NEW.scheduling_paused = 1 \
         BEGIN \
             UPDATE nodes SET removed_at = '2026-03-01T00:00:00Z' \
             WHERE node_id = NEW.node_id; \
         END",
    )
    .execute(&pool)
    .await
    .unwrap();

    let service = e02_service(&pool);
    let error = NodeControlUnderTest::Pause
        .call(&service, node_id, "caller-membership-race")
        .await
        .expect_err("membership write failure must fail the RPC");
    assert!(matches!(error, ControlPlaneServiceError::NotFound(_)));

    let operation_id: String = sqlx::query_scalar(
        "SELECT operation_id FROM operations \
         WHERE operation_type = 'PauseNodeScheduling' AND resource_id = ?",
    )
    .bind(node_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let (status, error_code, completed_at): (String, Option<String>, Option<String>) =
        sqlx::query_as(
            "SELECT status, error_code, completed_at FROM operations WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "Failed");
    assert_eq!(error_code.as_deref(), Some("INTENT_PERSISTENCE_FAILED"));
    assert!(completed_at.is_some());
    let failed_events: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE operation_id = ? AND event_type = 'OperationFailed'",
    )
    .bind(&operation_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(failed_events, 1);
}

#[tokio::test]
async fn test_node_control_node_removed_race_preserves_node_removed_outcome() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_id = "node-removed-race";
    NodeControlUnderTest::Pause.seed(&pool, node_id).await;
    sqlx::query(
        "CREATE TRIGGER tombstone_node_and_operation_after_pause_intent \
         AFTER UPDATE ON node_desired_state \
         WHEN NEW.node_id = 'node-removed-race' AND NEW.scheduling_paused = 1 \
         BEGIN \
             UPDATE nodes SET removed_at = '2026-03-01T00:00:00Z', \
                              membership_state = 'removed' \
             WHERE node_id = NEW.node_id; \
             UPDATE operations SET status = 'Failed', error_code = 'NODE_REMOVED', \
                                   error_message = 'node removed', \
                                   completed_at = '2026-03-01T00:00:00Z' \
             WHERE resource_kind = 'node' AND resource_id = NEW.node_id \
               AND operation_type = 'PauseNodeScheduling' \
               AND status NOT IN ('Succeeded', 'Failed', 'Rejected', 'Cancelled', 'Stale', 'Conflict'); \
         END",
    )
    .execute(&pool)
    .await
    .unwrap();

    let service = e02_service(&pool);
    let error = NodeControlUnderTest::Pause
        .call(&service, node_id, "caller-removed-race")
        .await
        .expect_err("removal race must not report success");
    assert!(
        matches!(
            error,
            ControlPlaneServiceError::ClusterApi { status: 404, ref code, .. }
                if code == "NODE_NOT_FOUND"
        ),
        "expected NODE_NOT_FOUND, got {error:?}"
    );

    let operation_id: String = sqlx::query_scalar(
        "SELECT operation_id FROM operations \
         WHERE operation_type = 'PauseNodeScheduling' AND resource_id = ?",
    )
    .bind(node_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let (status, error_code, completed_at): (String, Option<String>, Option<String>) =
        sqlx::query_as(
            "SELECT status, error_code, completed_at FROM operations WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "Failed", "NODE_REMOVED must stay terminal");
    assert_eq!(error_code.as_deref(), Some("NODE_REMOVED"));
    assert_eq!(completed_at.as_deref(), Some("2026-03-01T00:00:00Z"));
    let failed_events: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE operation_id = ? AND event_type = 'OperationFailed'",
    )
    .bind(&operation_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        failed_events, 0,
        "an already-terminal NODE_REMOVED row must not gain a contradictory failure event"
    );
}

#[tokio::test]
async fn test_drain_stop_journal_failure_terminalizes_drain_blocked_and_retry_succeeds() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_id = "node-drain-journal-fail";
    seed_e02_node(&pool, node_id, "TenantReady", Some(1), Some(1), None).await;
    seed_e02_vm(
        &pool,
        "vm-drain-journal-fail",
        node_id,
        "Running",
        Some("Running"),
    )
    .await;
    // Fail the StopVm journal insert after the DrainNode operation row has
    // been created but before the drain intent + completion run.
    sqlx::query(
        "CREATE TRIGGER fail_drain_stop_journal \
         BEFORE INSERT ON operations \
         WHEN NEW.operation_type = 'StopVm' \
              AND NEW.resource_id = 'vm-drain-journal-fail' \
         BEGIN \
             SELECT RAISE(ABORT, 'simulated StopVm journal failure'); \
         END",
    )
    .execute(&pool)
    .await
    .unwrap();

    let service = e02_service(&pool);
    let error = service
        .drain_node(
            proto::DrainNodeRequest {
                meta: Some(e02_meta("op-drain-journal-fail", node_id)),
                node_id: node_id.into(),
                allow_workload_stop: true,
            },
            None,
        )
        .await
        .expect_err("failed StopVm journal must block the drain");
    assert!(
        matches!(
            error,
            ControlPlaneServiceError::ClusterApi { status: 409, ref code, .. }
                if code == "DRAIN_BLOCKED"
        ),
        "expected DRAIN_BLOCKED, got {error:?}"
    );

    let operation_id: String = sqlx::query_scalar(
        "SELECT operation_id FROM operations \
         WHERE operation_type = 'DrainNode' AND resource_id = ?",
    )
    .bind(node_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let (status, error_code, completed_at): (String, Option<String>, Option<String>) =
        sqlx::query_as(
            "SELECT status, error_code, completed_at FROM operations WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "Failed");
    assert_eq!(error_code.as_deref(), Some("DRAIN_BLOCKED"));
    assert!(completed_at.is_some());
    let desired_state: String =
        sqlx::query_scalar("SELECT desired_state FROM node_desired_state WHERE node_id = ?")
            .bind(node_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        desired_state, "TenantReady",
        "drain intent must not apply when StopVm journaling failed"
    );
    let stop_ops: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE operation_type = 'StopVm' AND resource_id = 'vm-drain-journal-fail'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stop_ops, 0);

    sqlx::query("DROP TRIGGER fail_drain_stop_journal")
        .execute(&pool)
        .await
        .unwrap();
    let retry = service
        .drain_node(
            proto::DrainNodeRequest {
                meta: Some(e02_meta("op-drain-journal-fail", node_id)),
                node_id: node_id.into(),
                allow_workload_stop: true,
            },
            None,
        )
        .await
        .expect("retry after StopVm journal recovers succeeds");
    let retry_result = retry.result.unwrap();
    assert_eq!(retry_result.operation_id, operation_id);
    let (status, error_code, error_message, completed_at, dispatch_attempts): (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        i64,
    ) = read_node_control_operation(&pool, &operation_id).await;
    assert_eq!(status, "Succeeded");
    assert_eq!(error_code, None);
    assert_eq!(error_message, None);
    assert!(completed_at.is_some());
    assert_eq!(dispatch_attempts, 0);
    // The earlier genuine failure keeps its OperationFailed event; the retry
    // only terminalizes the same operation truthfully.
    let failed_events: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE operation_id = ? AND event_type = 'OperationFailed'",
    )
    .bind(&operation_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(failed_events, 1);
    NodeControlUnderTest::Drain
        .assert_applied(&pool, node_id)
        .await;
    let stop_ops: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE operation_type = 'StopVm' AND resource_id = 'vm-drain-journal-fail'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        stop_ops, 1,
        "StopVm must be journaled before the drain operation terminalizes"
    );
}

#[tokio::test]
async fn test_drain_legacy_failed_dispatch_already_draining_retry_returns_recorded_operation() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_id = "node-drain-legacy-already-draining";
    NodeControlUnderTest::Drain
        .seed_applied(&pool, node_id)
        .await;
    let legacy_id = "DrainNode-legacy-dispatch-failed";
    seed_legacy_failed_node_control_operation(
        &pool,
        legacy_id,
        "DrainNode",
        node_id,
        "DISPATCH_FAILED",
    )
    .await;

    let service = e02_service(&pool);
    // A retry may carry a fresh caller operation id (the BFF mints none), so
    // the already-draining branch must resolve and complete the recorded row.
    let ack = NodeControlUnderTest::Drain
        .call(&service, node_id, "retry-drain-new-request")
        .await
        .expect("already-draining retry succeeds");
    let result = ack.result.unwrap();
    assert_eq!(result.status, "OK");
    assert_eq!(result.operation_id, legacy_id);
    assert_eq!(
        result.human_summary, "drain node already requested",
        "existing ack summary preserved"
    );
    assert_node_control_operation_succeeded(&pool, legacy_id, "DrainNode", node_id).await;
}

#[tokio::test]
async fn test_drain_already_draining_stop_journal_failure_fails_recorded_operation() {
    for auto_request in [false, true] {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let pool = test_db.pool.clone();
        let suffix = if auto_request { "auto" } else { "explicit" };
        let node_id = format!("node-drain-already-fail-{suffix}");
        let vm_id = format!("vm-drain-already-fail-{suffix}");
        NodeControlUnderTest::Drain
            .seed_applied(&pool, &node_id)
            .await;
        seed_e02_vm(&pool, &vm_id, &node_id, "Running", Some("Running")).await;
        let recorded_id = format!("DrainNode-recorded-{suffix}");
        let key = format!("request:{recorded_id}");
        // Explicit retries name the pending row; the BFF/WebUI auto shape
        // has no caller id and must resolve the recorded legacy failure.
        let (status, code, idempotency_key) = if auto_request {
            ("Failed", Some("DISPATCH_FAILED"), None)
        } else {
            ("Pending", None, Some(key.as_str()))
        };
        seed_legacy_node_control_operation(
            &pool,
            &recorded_id,
            "DrainNode",
            &node_id,
            status,
            code,
            idempotency_key,
        )
        .await;
        sqlx::query(
            "CREATE TRIGGER fail_drain_stop_journal \
             BEFORE INSERT ON operations \
             WHEN NEW.operation_type = 'StopVm' \
             BEGIN \
                 SELECT RAISE(ABORT, 'simulated StopVm journal failure'); \
             END",
        )
        .execute(&pool)
        .await
        .unwrap();

        let service = e02_service(&pool);
        let error = if auto_request {
            NodeControlUnderTest::Drain
                .call_auto(&service, &node_id)
                .await
                .expect_err("failed StopVm journal must block the already-draining retry")
        } else {
            NodeControlUnderTest::Drain
                .call(&service, &node_id, &recorded_id)
                .await
                .expect_err("failed StopVm journal must block the already-draining retry")
        };
        assert!(
            matches!(
                error,
                ControlPlaneServiceError::ClusterApi { status: 409, ref code, .. }
                    if code == "DRAIN_BLOCKED"
            ),
            "{suffix}: expected DRAIN_BLOCKED, got {error:?}"
        );

        let (status, error_code, error_message, completed_at, dispatch_attempts) =
            read_node_control_operation(&pool, &recorded_id).await;
        assert_eq!(status, "Failed", "{suffix}: recorded row must fail");
        assert_eq!(
            error_code.as_deref(),
            Some("DRAIN_BLOCKED"),
            "{suffix}: recorded row must carry DRAIN_BLOCKED"
        );
        assert!(
            error_message
                .as_deref()
                .is_some_and(|message| message.contains("failed to journal StopVm")),
            "{suffix}: failure message must explain the StopVm journal failure"
        );
        assert!(
            completed_at.is_some(),
            "{suffix}: failure must stamp completed_at"
        );
        assert_eq!(dispatch_attempts, 0);
        let failed_events: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM events WHERE operation_id = ? AND event_type = 'OperationFailed'",
        )
        .bind(&recorded_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            failed_events, 1,
            "{suffix}: exactly one OperationFailed event for the transition"
        );
        let claimable: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations \
             WHERE operation_type = 'DrainNode' AND resource_kind = 'node' \
               AND resource_id = ? \
               AND status IN ('Pending', 'Accepted', 'Running', 'RetryPending')",
        )
        .bind(&node_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            claimable, 0,
            "{suffix}: failed retry must not leave a claimable DrainNode row"
        );
        let desired_state: String =
            sqlx::query_scalar("SELECT desired_state FROM node_desired_state WHERE node_id = ?")
                .bind(&node_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(desired_state, "Draining");
        let stop_ops: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations \
             WHERE operation_type = 'StopVm' AND resource_id = ?",
        )
        .bind(&vm_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(stop_ops, 0);
    }
}

#[tokio::test]
async fn test_already_applied_retry_prefers_newest_recorded_id_including_strict_terminal() {
    for rpc in [
        NodeControlUnderTest::Drain,
        NodeControlUnderTest::EnterMaintenance,
    ] {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let pool = test_db.pool.clone();
        let node_id = format!("node-recorded-ack-{}", rpc.slug());
        rpc.seed_applied(&pool, &node_id).await;
        let old_id = format!("{}-old-succeeded", rpc.operation_type());
        let rejected_id = format!("{}-newest-rejected", rpc.operation_type());
        seed_legacy_node_control_operation(
            &pool,
            &old_id,
            rpc.operation_type(),
            &node_id,
            "Succeeded",
            None,
            None,
        )
        .await;
        seed_legacy_node_control_operation(
            &pool,
            &rejected_id,
            rpc.operation_type(),
            &node_id,
            "Rejected",
            Some("AGENT_REJECTED"),
            None,
        )
        .await;

        let service = e02_service(&pool);
        let ack = rpc
            .call_auto(&service, &node_id)
            .await
            .unwrap_or_else(|e| panic!("{rpc:?}: already-applied retry failed: {e:?}"));
        assert_eq!(
            ack.result.expect("ack result").operation_id,
            rejected_id,
            "{rpc:?}: ack must prefer the newest recorded row even when strict terminal"
        );
        let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT operation_id, status, error_code FROM operations \
             WHERE operation_type = ? AND resource_kind = 'node' AND resource_id = ? \
             ORDER BY rowid ASC",
        )
        .bind(rpc.operation_type())
        .bind(&node_id)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            rows,
            vec![
                (old_id.clone(), "Succeeded".to_string(), None),
                (
                    rejected_id.clone(),
                    "Rejected".to_string(),
                    Some("AGENT_REJECTED".to_string())
                ),
            ],
            "{rpc:?}: strict terminal rows stay immutable and no duplicate is inserted"
        );

        // With no recorded row at all the already-applied branch still returns
        // a synthetic id and journals nothing.
        let empty_node = format!("node-recorded-ack-empty-{}", rpc.slug());
        rpc.seed_applied(&pool, &empty_node).await;
        let empty_ack = rpc
            .call_auto(&service, &empty_node)
            .await
            .unwrap_or_else(|e| panic!("{rpc:?}: empty already-applied retry failed: {e:?}"));
        let synthetic = empty_ack.result.expect("ack result").operation_id;
        assert!(
            synthetic.starts_with(&format!("{}-", rpc.operation_type())),
            "{rpc:?}: expected synthetic id, got {synthetic}"
        );
        let empty_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations \
             WHERE operation_type = ? AND resource_kind = 'node' AND resource_id = ?",
        )
        .bind(rpc.operation_type())
        .bind(&empty_node)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            empty_count, 0,
            "{rpc:?}: already-applied mutation journals no new operation row"
        );
    }
}

#[tokio::test]
async fn test_node_control_auto_retry_waits_for_in_flight_handler_before_completing_pending() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_id = "node-control-serialized-retry";
    NodeControlUnderTest::Pause.seed(&pool, node_id).await;
    let stale_id = "PauseNodeScheduling-in-flight-pending";
    seed_legacy_node_control_operation(
        &pool,
        stale_id,
        "PauseNodeScheduling",
        node_id,
        "Pending",
        None,
        None,
    )
    .await;

    let service = e02_service(&pool);
    // Hold the process-wide node-control serialization lock to represent a
    // concurrent handler still running its required state writes. A fresh
    // auto retry must wait rather than reconcile/complete the in-flight
    // Pending row before those writes are known committed.
    let guard = crate::lifecycle::node_control_serial_lock_for_test()
        .lock()
        .await;
    let retry_service = service.clone();
    let retry_node = node_id.to_string();
    let retry = tokio::spawn(async move {
        NodeControlUnderTest::Pause
            .call_auto(&retry_service, &retry_node)
            .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let status_while_locked: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
            .bind(stale_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        status_while_locked, "Pending",
        "a concurrent retry must not complete an in-flight Pending row"
    );
    drop(guard);

    let ack = tokio::time::timeout(std::time::Duration::from_secs(5), retry)
        .await
        .expect("retry must not deadlock on the node-control lock")
        .expect("retry task panicked")
        .expect("retry succeeds once the in-flight handler releases the lock");
    assert_eq!(ack.result.expect("ack result").operation_id, stale_id);
    assert_node_control_operation_succeeded(&pool, stale_id, "PauseNodeScheduling", node_id).await;
}

#[tokio::test]
async fn test_membership_state_preserves_maintenance_and_pause_independently() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-membership",
        "Maintenance",
        Some(1),
        Some(1),
        None,
    )
    .await;
    let service = e02_service(&pool);

    service
        .pause_node_scheduling(
            proto::PauseNodeSchedulingRequest {
                meta: Some(e02_meta("op-membership-pause", "node-membership")),
                node_id: "node-membership".into(),
            },
            None,
        )
        .await
        .expect("pause on a maintenance node is accepted");
    let membership: String =
        sqlx::query_scalar("SELECT membership_state FROM nodes WHERE node_id = 'node-membership'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        membership, "maintenance",
        "pausing scheduling must not downgrade a maintenance lifecycle"
    );

    service
        .exit_maintenance(
            proto::ExitMaintenanceRequest {
                meta: Some(e02_meta("op-membership-exit", "node-membership")),
                node_id: "node-membership".into(),
            },
            None,
        )
        .await
        .expect("exit maintenance succeeds with fresh evidence");
    let membership: String =
        sqlx::query_scalar("SELECT membership_state FROM nodes WHERE node_id = 'node-membership'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        membership, "cordoned",
        "the independent scheduling pause survives exit-maintenance"
    );
}

#[tokio::test]
async fn test_remove_node_pins_a_desired_running_workload_that_is_currently_stopped() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(&pool, "node-rem-pin", "TenantReady", Some(1), Some(1), None).await;
    seed_e02_vm(
        &pool,
        "vm-rem-pin",
        "node-rem-pin",
        "Running",
        Some("Stopped"),
    )
    .await;
    let service = e02_service(&pool).with_removal_wait(
        std::time::Duration::from_millis(400),
        std::time::Duration::from_millis(20),
    );

    // Desired Running + observed Stopped is still may-run: without the
    // stop intent the reconciler could restart it during removal.
    let refused = service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta("op-rem-pin-refused", "node-rem-pin")),
                node_id: "node-rem-pin".into(),
                allow_workload_stop: false,
                reason: "retire".into(),
            },
            None,
        )
        .await;
    assert!(matches!(
        refused,
        Err(ControlPlaneServiceError::ClusterApi { status: 409, code, .. })
            if code == "NODE_REMOVAL_UNSAFE"
    ));

    service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta("op-rem-pin", "node-rem-pin")),
                node_id: "node-rem-pin".into(),
                allow_workload_stop: true,
                reason: "retire".into(),
            },
            None,
        )
        .await
        .expect("stop intent pins the desired state and removal completes");

    let stop_ops: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE operation_type = 'StopVm' AND resource_id = 'vm-rem-pin'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stop_ops, 1, "removal must journal a StopVm intent");
    let desired: String = sqlx::query_scalar(
        "SELECT desired_power_state FROM vm_desired_state WHERE vm_id = 'vm-rem-pin'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(desired, "Stopped");
    let removed_at: Option<String> =
        sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = 'node-rem-pin'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(removed_at.is_some());
}

#[tokio::test]
async fn test_remove_node_escalates_to_force_stop_then_times_out_unsafe() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-rem-escalate",
        "TenantReady",
        Some(1),
        Some(1),
        None,
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-rem-escalate",
        "node-rem-escalate",
        "Running",
        Some("Running"),
    )
    .await;
    let service = e02_service(&pool).with_removal_wait(
        std::time::Duration::from_millis(400),
        std::time::Duration::from_millis(20),
    );

    let result = service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta("op-rem-escalate", "node-rem-escalate")),
                node_id: "node-rem-escalate".into(),
                allow_workload_stop: true,
                reason: "retire".into(),
            },
            None,
        )
        .await;
    assert!(
        matches!(
            result,
            Err(ControlPlaneServiceError::ClusterApi { status: 409, ref code, .. })
                if code == "NODE_REMOVAL_UNSAFE"
        ),
        "unconfirmed stop must fail unsafe: {result:?}"
    );

    let graceful: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE operation_type = 'StopVm' AND resource_id = 'vm-rem-escalate'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let forced: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE operation_type = 'ForceStopVm' AND resource_id = 'vm-rem-escalate'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(graceful, 1, "graceful stop is journaled first");
    assert_eq!(forced, 1, "still-running workload escalates to ForceStopVm");

    let removed_at: Option<String> =
        sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = 'node-rem-escalate'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(removed_at.is_none(), "timeout must not tombstone the node");
    let failed_status: String = sqlx::query_scalar(
        "SELECT status FROM operations WHERE correlation_id = 'op-rem-escalate'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(failed_status, "Failed");
}

async fn seed_core_removal_vm_operation(
    pool: &StorePool,
    operation_id: &str,
    vm_id: &str,
    operation_type: &str,
    status: &str,
) {
    sqlx::query(
        "INSERT INTO operations (
            operation_id, idempotency_key, resource_kind, resource_id,
            operation_type, status, requested_at
        ) VALUES (?, ?, 'vm', ?, ?, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(operation_id)
    .bind(format!("test:{operation_id}"))
    .bind(vm_id)
    .bind(operation_type)
    .bind(status)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_core_removal_vm_operation_at_generation(
    pool: &StorePool,
    operation_id: &str,
    vm_id: &str,
    operation_type: &str,
    status: &str,
    desired_generation: i64,
) {
    sqlx::query(
        "INSERT INTO operations (
            operation_id, idempotency_key, resource_kind, resource_id,
            operation_type, status, desired_generation, requested_at
        ) VALUES (?, ?, 'vm', ?, ?, ?, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(operation_id)
    .bind(format!("test:{operation_id}"))
    .bind(vm_id)
    .bind(operation_type)
    .bind(status)
    .bind(desired_generation)
    .execute(pool)
    .await
    .unwrap();
}

async fn mark_core_managed(pool: &StorePool, node_id: &str) {
    sqlx::query("UPDATE node_inventory SET authority_mode = 'core-managed' WHERE node_id = ?")
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn test_remove_core_managed_node_waits_for_slow_stop_terminal_success() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-rem-core-slow",
        "TenantReady",
        Some(1),
        Some(1),
        None,
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-rem-core-slow",
        "node-rem-core-slow",
        "Running",
        Some("Running"),
    )
    .await;
    sqlx::query(
        "UPDATE node_inventory SET authority_mode = 'core-managed' \
         WHERE node_id = 'node-rem-core-slow'",
    )
    .execute(&pool)
    .await
    .unwrap();

    // Legacy removal would time out at 1 s and escalate to ForceStopVm.
    // The explicit Stop gets 3x that budget in core-managed mode.
    let service = e02_service(&pool).with_removal_wait(
        std::time::Duration::from_secs(1),
        std::time::Duration::from_millis(20),
    );

    let stop_pool = pool.clone();
    tokio::spawn(async move {
        let stop_operation =
            wait_for_vm_operation_id(&stop_pool, "vm-rem-core-slow", "StopVm").await;
        // Guest-initiated shutdown under `--no-shutdown` reports Stopped
        // while the VMM still holds memory/vCPU. Make that observation
        // available immediately: removal must still wait for the explicit
        // Stop executor's terminal journal outcome.
        sqlx::query(
            "UPDATE vm_observed_state SET runtime_status = 'Stopped' \
             WHERE vm_id = 'vm-rem-core-slow'",
        )
        .execute(&stop_pool)
        .await
        .unwrap();
        // Deliberately later than the legacy 1 s removal deadline.
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        sqlx::query(
            "UPDATE operations SET status = 'Succeeded', completed_at = '2026-01-01T00:00:00Z' \
             WHERE operation_id = ?",
        )
        .bind(&stop_operation)
        .execute(&stop_pool)
        .await
        .unwrap();
    });

    let started = tokio::time::Instant::now();
    let response = service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta("op-rem-core-slow", "node-rem-core-slow")),
                node_id: "node-rem-core-slow".into(),
                allow_workload_stop: true,
                reason: "retire core-managed node".into(),
            },
            None,
        )
        .await
        .expect("core-managed removal waits for the explicit stop to finish");
    let elapsed = started.elapsed();
    assert_eq!(response.result.unwrap().status, "OK");
    assert!(
        elapsed >= std::time::Duration::from_millis(1500),
        "removal must not accept observed Stopped before the StopVm terminal \
         outcome (elapsed {elapsed:?})"
    );

    let forced: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations \
         WHERE operation_type = 'ForceStopVm' AND resource_id = 'vm-rem-core-slow'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        forced, 0,
        "core-managed removal must never journal ForceStopVm"
    );
    let stop_status: String = sqlx::query_scalar(
        "SELECT status FROM operations \
         WHERE operation_type = 'StopVm' AND resource_id = 'vm-rem-core-slow'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stop_status, "Succeeded");
    let removed_at: Option<String> =
        sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = 'node-rem-core-slow'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(removed_at.is_some());
}

#[tokio::test]
async fn test_remove_core_managed_node_refuses_terminal_stop_failure_without_force() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-rem-core-fail",
        "TenantReady",
        Some(1),
        Some(1),
        None,
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-rem-core-fail",
        "node-rem-core-fail",
        "Running",
        Some("Running"),
    )
    .await;
    sqlx::query(
        "UPDATE node_inventory SET authority_mode = 'core-managed' \
         WHERE node_id = 'node-rem-core-fail'",
    )
    .execute(&pool)
    .await
    .unwrap();

    let service = e02_service(&pool).with_removal_wait(
        std::time::Duration::from_secs(1),
        std::time::Duration::from_millis(20),
    );

    let stop_pool = pool.clone();
    tokio::spawn(async move {
        let stop_operation =
            wait_for_vm_operation_id(&stop_pool, "vm-rem-core-fail", "StopVm").await;
        sqlx::query(
            "UPDATE vm_observed_state SET runtime_status = 'Stopped' \
             WHERE vm_id = 'vm-rem-core-fail'",
        )
        .execute(&stop_pool)
        .await
        .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        sqlx::query(
            "UPDATE operations \
             SET status = 'Failed', error_code = 'VMM_TEARDOWN_FAILED', \
                 completed_at = '2026-01-01T00:00:00Z' \
             WHERE operation_id = ?",
        )
        .bind(&stop_operation)
        .execute(&stop_pool)
        .await
        .unwrap();
    });

    let result = service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta("op-rem-core-fail", "node-rem-core-fail")),
                node_id: "node-rem-core-fail".into(),
                allow_workload_stop: true,
                reason: "retire core-managed node".into(),
            },
            None,
        )
        .await;
    assert!(
        matches!(
            result,
            Err(ControlPlaneServiceError::ClusterApi { status: 409, ref code, ref message, .. })
                if code == "NODE_REMOVAL_UNSAFE"
                    && message.contains("StopVm")
                    && message.contains("Failed")
                    && message.contains("VMM_TEARDOWN_FAILED")
        ),
        "terminal Stop failure must refuse removal truthfully: {result:?}"
    );

    let forced: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations \
         WHERE operation_type = 'ForceStopVm' AND resource_id = 'vm-rem-core-fail'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        forced, 0,
        "core-managed failure must not escalate to ForceStopVm"
    );
    let removed_at: Option<String> =
        sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = 'node-rem-core-fail'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        removed_at.is_none(),
        "failed Stop must not tombstone the node"
    );
    let removal_status: String = sqlx::query_scalar(
        "SELECT status FROM operations WHERE correlation_id = 'op-rem-core-fail'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(removal_status, "Failed");
}

#[tokio::test]
async fn test_remove_core_managed_stopped_vm_requires_vmm_teardown_proof() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-rem-core-unproven",
        "TenantReady",
        Some(1),
        Some(1),
        None,
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-rem-core-unproven",
        "node-rem-core-unproven",
        "Stopped",
        Some("Stopped"),
    )
    .await;
    mark_core_managed(&pool, "node-rem-core-unproven").await;
    let service = e02_service(&pool).with_removal_wait(
        std::time::Duration::from_millis(500),
        std::time::Duration::from_millis(10),
    );

    let result = service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta("op-rem-core-unproven", "node-rem-core-unproven")),
                node_id: "node-rem-core-unproven".into(),
                allow_workload_stop: false,
                reason: "retire".into(),
            },
            None,
        )
        .await;
    assert!(
        matches!(
            result,
            Err(ControlPlaneServiceError::ClusterApi { status: 409, ref code, ref message, .. })
                if code == "NODE_REMOVAL_UNSAFE" && message.contains("VMM-teardown proof")
        ),
        "observed Stopped without StopVm evidence must fail closed: {result:?}"
    );

    let stop_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations \
         WHERE operation_type IN ('StopVm', 'ForceStopVm') \
           AND resource_id = 'vm-rem-core-unproven'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        stop_count, 0,
        "allow_workload_stop=false must not synthesize a new StopVm"
    );
    let removed_at: Option<String> =
        sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = 'node-rem-core-unproven'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(removed_at.is_none());
}

#[tokio::test]
async fn test_remove_core_managed_stopped_vm_accepts_terminal_stop_after_latest_start() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-rem-core-proven",
        "TenantReady",
        Some(1),
        Some(1),
        None,
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-rem-core-proven",
        "node-rem-core-proven",
        "Stopped",
        Some("Stopped"),
    )
    .await;
    mark_core_managed(&pool, "node-rem-core-proven").await;
    seed_core_removal_vm_operation_at_generation(
        &pool,
        "op-rem-core-proven-start",
        "vm-rem-core-proven",
        "StartVm",
        "Succeeded",
        1,
    )
    .await;
    seed_core_removal_vm_operation_at_generation(
        &pool,
        "op-rem-core-proven-stop",
        "vm-rem-core-proven",
        "StopVm",
        "Succeeded",
        2,
    )
    .await;
    let service = e02_service(&pool).with_removal_wait(
        std::time::Duration::from_millis(500),
        std::time::Duration::from_millis(10),
    );

    let response = service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta("op-rem-core-proven", "node-rem-core-proven")),
                node_id: "node-rem-core-proven".into(),
                allow_workload_stop: false,
                reason: "retire".into(),
            },
            None,
        )
        .await
        .expect("a terminal StopVm after the latest start is VMM-teardown proof");
    assert_eq!(response.result.unwrap().status, "OK");

    let stop_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations \
         WHERE operation_type = 'StopVm' AND resource_id = 'vm-rem-core-proven'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        stop_count, 1,
        "verified teardown must not journal an unnecessary new StopVm"
    );
    let removed_at: Option<String> =
        sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = 'node-rem-core-proven'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(removed_at.is_some());
}

#[tokio::test]
async fn test_remove_core_managed_equal_generation_direct_stop_does_not_fence_delayed_start() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-rem-core-direct-equal",
        "TenantReady",
        Some(1),
        Some(1),
        None,
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-rem-core-direct-equal",
        "node-rem-core-direct-equal",
        "Running",
        Some("Running"),
    )
    .await;
    mark_core_managed(&pool, "node-rem-core-direct-equal").await;
    let service = e02_service(&pool).with_removal_wait(
        std::time::Duration::from_millis(500),
        std::time::Duration::from_millis(10),
    );

    // The StartVm is journaled first but its agent dispatch is delayed. A
    // direct API caller then journals a normal StopVm with the same explicit
    // generation; Core accepts equal generations, so the delayed StartVm can
    // still create a VMM after this stop.
    let mut start_meta = e02_meta(
        "op-rem-core-direct-equal-start",
        "node-rem-core-direct-equal",
    );
    start_meta.desired_state_version = "2".into();
    service
        .start_vm(
            proto::StartVmRequest {
                meta: Some(start_meta),
                node_id: "node-rem-core-direct-equal".into(),
                vm_id: "vm-rem-core-direct-equal".into(),
            },
            None,
        )
        .await
        .expect("the delayed StartVm is journaled first");

    let mut stop_meta = e02_meta(
        "op-rem-core-direct-equal-stop",
        "node-rem-core-direct-equal",
    );
    stop_meta.desired_state_version = "2".into();
    service
        .stop_vm(
            proto::StopVmRequest {
                meta: Some(stop_meta),
                node_id: "node-rem-core-direct-equal".into(),
                vm_id: "vm-rem-core-direct-equal".into(),
                force: false,
            },
            None,
        )
        .await
        .expect("the direct-API StopVm is journaled");
    let stop_operation: String = sqlx::query_scalar(
        "SELECT operation_id FROM operations \
         WHERE idempotency_key = 'request:op-rem-core-direct-equal-stop'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE operations SET status = 'Succeeded' WHERE operation_id = ?")
        .bind(&stop_operation)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE vm_observed_state SET runtime_status = 'Stopped' \
         WHERE vm_id = 'vm-rem-core-direct-equal'",
    )
    .execute(&pool)
    .await
    .unwrap();

    let result = service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta(
                    "op-rem-core-direct-equal-remove",
                    "node-rem-core-direct-equal",
                )),
                node_id: "node-rem-core-direct-equal".into(),
                allow_workload_stop: false,
                reason: "retire".into(),
            },
            None,
        )
        .await;
    assert!(
        matches!(
            result,
            Err(ControlPlaneServiceError::ClusterApi { status: 409, ref code, ref message, .. })
                if code == "NODE_REMOVAL_UNSAFE" && message.contains("VMM-teardown proof")
        ),
        "an equal-generation direct StopVm must not prove teardown for the delayed StartVm: {result:?}"
    );

    let stop_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations \
         WHERE operation_type = 'StopVm' AND resource_id = 'vm-rem-core-direct-equal'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        stop_count, 1,
        "allow_workload_stop=false must not synthesize a removal-scoped StopVm"
    );
    let removed_at: Option<String> = sqlx::query_scalar(
        "SELECT removed_at FROM nodes WHERE node_id = 'node-rem-core-direct-equal'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        removed_at.is_none(),
        "the unfenced delayed StartVm must prevent the tombstone"
    );
}

#[tokio::test]
async fn test_remove_core_managed_strictly_newer_direct_stop_is_vmm_teardown_proof() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-rem-core-direct-newer",
        "TenantReady",
        Some(1),
        Some(1),
        None,
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-rem-core-direct-newer",
        "node-rem-core-direct-newer",
        "Running",
        Some("Running"),
    )
    .await;
    mark_core_managed(&pool, "node-rem-core-direct-newer").await;
    let service = e02_service(&pool).with_removal_wait(
        std::time::Duration::from_millis(500),
        std::time::Duration::from_millis(10),
    );

    let mut start_meta = e02_meta(
        "op-rem-core-direct-newer-start",
        "node-rem-core-direct-newer",
    );
    start_meta.desired_state_version = "2".into();
    service
        .start_vm(
            proto::StartVmRequest {
                meta: Some(start_meta),
                node_id: "node-rem-core-direct-newer".into(),
                vm_id: "vm-rem-core-direct-newer".into(),
            },
            None,
        )
        .await
        .expect("the StartVm is journaled first");

    // A direct (non-removal-scoped) StopVm with a strictly newer generation
    // remains valid historical proof.
    let mut stop_meta = e02_meta(
        "op-rem-core-direct-newer-stop",
        "node-rem-core-direct-newer",
    );
    stop_meta.desired_state_version = "3".into();
    service
        .stop_vm(
            proto::StopVmRequest {
                meta: Some(stop_meta),
                node_id: "node-rem-core-direct-newer".into(),
                vm_id: "vm-rem-core-direct-newer".into(),
                force: false,
            },
            None,
        )
        .await
        .expect("the direct-API StopVm is journaled");
    let stop_operation: String = sqlx::query_scalar(
        "SELECT operation_id FROM operations \
         WHERE idempotency_key = 'request:op-rem-core-direct-newer-stop'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE operations SET status = 'Succeeded' WHERE operation_id = ?")
        .bind(&stop_operation)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE vm_observed_state SET runtime_status = 'Stopped' \
         WHERE vm_id = 'vm-rem-core-direct-newer'",
    )
    .execute(&pool)
    .await
    .unwrap();

    let response = service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta(
                    "op-rem-core-direct-newer-remove",
                    "node-rem-core-direct-newer",
                )),
                node_id: "node-rem-core-direct-newer".into(),
                allow_workload_stop: false,
                reason: "retire".into(),
            },
            None,
        )
        .await
        .expect("a strictly newer direct StopVm must prove VMM teardown");
    assert_eq!(response.result.unwrap().status, "OK");

    let stop_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations \
         WHERE operation_type = 'StopVm' AND resource_id = 'vm-rem-core-direct-newer'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        stop_count, 1,
        "verified teardown must not journal an unnecessary new StopVm"
    );
    let removed_at: Option<String> = sqlx::query_scalar(
        "SELECT removed_at FROM nodes WHERE node_id = 'node-rem-core-direct-newer'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(removed_at.is_some());
}

#[tokio::test]
async fn test_remove_core_managed_rejects_stop_success_before_a_later_start() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-rem-core-ancient-stop",
        "TenantReady",
        Some(1),
        Some(1),
        None,
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-rem-core-ancient-stop",
        "node-rem-core-ancient-stop",
        "Stopped",
        Some("Stopped"),
    )
    .await;
    mark_core_managed(&pool, "node-rem-core-ancient-stop").await;
    seed_core_removal_vm_operation(
        &pool,
        "op-rem-core-ancient-stop-old",
        "vm-rem-core-ancient-stop",
        "StopVm",
        "Succeeded",
    )
    .await;
    seed_core_removal_vm_operation(
        &pool,
        "op-rem-core-ancient-stop-start",
        "vm-rem-core-ancient-stop",
        "StartVm",
        "Succeeded",
    )
    .await;
    let service = e02_service(&pool).with_removal_wait(
        std::time::Duration::from_millis(500),
        std::time::Duration::from_millis(10),
    );

    let result = service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta(
                    "op-rem-core-ancient-stop",
                    "node-rem-core-ancient-stop",
                )),
                node_id: "node-rem-core-ancient-stop".into(),
                allow_workload_stop: false,
                reason: "retire".into(),
            },
            None,
        )
        .await;
    assert!(
        matches!(
            result,
            Err(ControlPlaneServiceError::ClusterApi { status: 409, ref code, .. })
                if code == "NODE_REMOVAL_UNSAFE"
        ),
        "a StopVm older than the latest start must not prove VMM teardown: {result:?}"
    );
    let stop_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations \
         WHERE operation_type = 'StopVm' AND resource_id = 'vm-rem-core-ancient-stop'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stop_count, 1, "no new stop may be journaled without opt-in");
    let removed_at: Option<String> = sqlx::query_scalar(
        "SELECT removed_at FROM nodes WHERE node_id = 'node-rem-core-ancient-stop'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(removed_at.is_none());
}

#[tokio::test]
async fn test_remove_core_managed_follows_existing_in_flight_stop_without_new_stop() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-rem-core-existing-stop",
        "TenantReady",
        Some(1),
        Some(1),
        None,
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-rem-core-existing-stop",
        "node-rem-core-existing-stop",
        "Stopped",
        Some("Stopped"),
    )
    .await;
    mark_core_managed(&pool, "node-rem-core-existing-stop").await;
    seed_core_removal_vm_operation(
        &pool,
        "op-rem-core-existing-stop-running",
        "vm-rem-core-existing-stop",
        "StopVm",
        "Running",
    )
    .await;

    let stop_pool = pool.clone();
    tokio::spawn(async move {
        let stop_operation =
            wait_for_vm_operation_id(&stop_pool, "vm-rem-core-existing-stop", "StopVm").await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        sqlx::query("UPDATE operations SET status = 'Succeeded' WHERE operation_id = ?")
            .bind(&stop_operation)
            .execute(&stop_pool)
            .await
            .unwrap();
    });

    let service = e02_service(&pool).with_removal_wait(
        std::time::Duration::from_secs(1),
        std::time::Duration::from_millis(10),
    );
    let response = service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta(
                    "op-rem-core-existing-stop",
                    "node-rem-core-existing-stop",
                )),
                node_id: "node-rem-core-existing-stop".into(),
                allow_workload_stop: false,
                reason: "retire".into(),
            },
            None,
        )
        .await
        .expect("an existing in-flight StopVm is safe teardown evidence to follow");
    assert_eq!(response.result.unwrap().status, "OK");

    let stop_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations \
         WHERE operation_type = 'StopVm' AND resource_id = 'vm-rem-core-existing-stop'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stop_count, 1, "the existing StopVm must be reused");
    let removed_at: Option<String> = sqlx::query_scalar(
        "SELECT removed_at FROM nodes WHERE node_id = 'node-rem-core-existing-stop'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(removed_at.is_some());
}

#[tokio::test]
async fn test_remove_core_managed_stopped_vm_does_not_hide_behind_another_vms_stop() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-rem-core-mixed",
        "TenantReady",
        Some(1),
        Some(1),
        None,
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-rem-core-mixed-a",
        "node-rem-core-mixed",
        "Stopped",
        Some("Stopped"),
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-rem-core-mixed-b",
        "node-rem-core-mixed",
        "Stopped",
        Some("Stopped"),
    )
    .await;
    mark_core_managed(&pool, "node-rem-core-mixed").await;
    seed_core_removal_vm_operation(
        &pool,
        "op-rem-core-mixed-a-stop",
        "vm-rem-core-mixed-a",
        "StopVm",
        "Running",
    )
    .await;

    let stop_pool = pool.clone();
    tokio::spawn(async move {
        let stop_a = wait_for_vm_operation_id(&stop_pool, "vm-rem-core-mixed-a", "StopVm").await;
        let stop_b = wait_for_vm_operation_id(&stop_pool, "vm-rem-core-mixed-b", "StopVm").await;
        sqlx::query("UPDATE operations SET status = 'Succeeded' WHERE operation_id IN (?, ?)")
            .bind(&stop_a)
            .bind(&stop_b)
            .execute(&stop_pool)
            .await
            .unwrap();
    });

    let service = e02_service(&pool).with_removal_wait(
        std::time::Duration::from_secs(1),
        std::time::Duration::from_millis(10),
    );
    let response = service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta("op-rem-core-mixed", "node-rem-core-mixed")),
                node_id: "node-rem-core-mixed".into(),
                allow_workload_stop: true,
                reason: "retire".into(),
            },
            None,
        )
        .await
        .expect("the unproven Stopped/Stopped VM must get its own teardown");
    assert_eq!(response.result.unwrap().status, "OK");

    let stop_b: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations \
         WHERE operation_type = 'StopVm' AND resource_id = 'vm-rem-core-mixed-b'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        stop_b, 1,
        "the untracked Stopped/Stopped VM must not ride on another VM's StopVm"
    );
    let removed_at: Option<String> =
        sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = 'node-rem-core-mixed'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(removed_at.is_some());
}

#[tokio::test]
async fn test_remove_core_managed_unproven_stopped_vm_fails_without_opt_in_even_during_another_stop(
) {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-rem-core-mixed-refused",
        "TenantReady",
        Some(1),
        Some(1),
        None,
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-rem-core-mixed-refused-a",
        "node-rem-core-mixed-refused",
        "Stopped",
        Some("Stopped"),
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-rem-core-mixed-refused-b",
        "node-rem-core-mixed-refused",
        "Stopped",
        Some("Stopped"),
    )
    .await;
    mark_core_managed(&pool, "node-rem-core-mixed-refused").await;
    seed_core_removal_vm_operation(
        &pool,
        "op-rem-core-mixed-refused-a-stop",
        "vm-rem-core-mixed-refused-a",
        "StopVm",
        "Running",
    )
    .await;
    let service = e02_service(&pool).with_removal_wait(
        std::time::Duration::from_millis(500),
        std::time::Duration::from_millis(10),
    );

    let result = service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta(
                    "op-rem-core-mixed-refused",
                    "node-rem-core-mixed-refused",
                )),
                node_id: "node-rem-core-mixed-refused".into(),
                allow_workload_stop: false,
                reason: "retire".into(),
            },
            None,
        )
        .await;
    assert!(
        matches!(
            result,
            Err(ControlPlaneServiceError::ClusterApi { status: 409, ref code, .. })
                if code == "NODE_REMOVAL_UNSAFE"
        ),
        "the unproven VM must block removal while another VM's StopVm is in flight: {result:?}"
    );

    let stop_b: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations \
         WHERE operation_type = 'StopVm' AND resource_id = 'vm-rem-core-mixed-refused-b'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stop_b, 0, "allow_workload_stop=false must not stop the VM");
    let removed_at: Option<String> = sqlx::query_scalar(
        "SELECT removed_at FROM nodes WHERE node_id = 'node-rem-core-mixed-refused'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(removed_at.is_none());
}

#[tokio::test]
async fn test_remove_core_managed_terminal_stop_failure_can_be_retried_by_a_new_removal() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-rem-core-retry",
        "TenantReady",
        Some(1),
        Some(1),
        None,
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-rem-core-retry",
        "node-rem-core-retry",
        "Stopped",
        Some("Stopped"),
    )
    .await;
    mark_core_managed(&pool, "node-rem-core-retry").await;
    let service = e02_service(&pool).with_removal_wait(
        std::time::Duration::from_secs(1),
        std::time::Duration::from_millis(10),
    );

    let first_stop_pool = pool.clone();
    tokio::spawn(async move {
        let stop_operation =
            wait_for_vm_operation_id(&first_stop_pool, "vm-rem-core-retry", "StopVm").await;
        // Let StopVm finish its acceptance write before injecting the
        // executor's terminal outcome.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        sqlx::query(
            "UPDATE operations \
             SET status = 'Failed', error_code = 'VMM_TEARDOWN_FAILED' \
             WHERE operation_id = ?",
        )
        .bind(&stop_operation)
        .execute(&first_stop_pool)
        .await
        .unwrap();
    });

    let first = service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta("op-rem-core-retry-1", "node-rem-core-retry")),
                node_id: "node-rem-core-retry".into(),
                allow_workload_stop: true,
                reason: "retire".into(),
            },
            None,
        )
        .await;
    assert!(
        matches!(
            first,
            Err(ControlPlaneServiceError::ClusterApi { status: 409, ref code, .. })
                if code == "NODE_REMOVAL_UNSAFE"
        ),
        "the removal that observed the terminal failure must refuse: {first:?}"
    );
    let first_stop: String = sqlx::query_scalar(
        "SELECT operation_id FROM operations \
         WHERE operation_type = 'StopVm' AND resource_id = 'vm-rem-core-retry' \
         ORDER BY rowid LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    let second_stop_pool = pool.clone();
    let first_stop_for_wait = first_stop.clone();
    tokio::spawn(async move {
        let stop_operation = loop {
            let found: Option<String> = sqlx::query_scalar(
                "SELECT operation_id FROM operations \
                 WHERE operation_type = 'StopVm' AND resource_id = 'vm-rem-core-retry' \
                   AND operation_id != ? \
                 ORDER BY rowid DESC LIMIT 1",
            )
            .bind(&first_stop_for_wait)
            .fetch_optional(&second_stop_pool)
            .await
            .unwrap();
            if let Some(operation_id) = found {
                break operation_id;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        };
        // The row is visible before StopVm acceptance completes; do not let
        // the executor outcome be overwritten by that final acceptance write.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        sqlx::query("UPDATE operations SET status = 'Succeeded' WHERE operation_id = ?")
            .bind(&stop_operation)
            .execute(&second_stop_pool)
            .await
            .unwrap();
    });

    let response = service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta("op-rem-core-retry-2", "node-rem-core-retry")),
                node_id: "node-rem-core-retry".into(),
                allow_workload_stop: true,
                reason: "retire".into(),
            },
            None,
        )
        .await
        .expect("a new removal must make a fresh authorized StopVm attempt");
    assert_eq!(response.result.unwrap().status, "OK");

    let stop_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations \
         WHERE operation_type = 'StopVm' AND resource_id = 'vm-rem-core-retry'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        stop_count, 2,
        "a new removal must not re-accept the prior failed StopVm"
    );
}

#[tokio::test]
async fn test_remove_core_managed_same_removal_retry_after_later_start_uses_fresh_stop() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-rem-core-replayed-stop",
        "TenantReady",
        Some(1),
        Some(1),
        None,
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-rem-core-replayed-stop",
        "node-rem-core-replayed-stop",
        "Stopped",
        Some("Stopped"),
    )
    .await;
    mark_core_managed(&pool, "node-rem-core-replayed-stop").await;
    seed_core_removal_vm_operation_at_generation(
        &pool,
        "op-rem-core-replayed-stop-start-1",
        "vm-rem-core-replayed-stop",
        "StartVm",
        "Succeeded",
        1,
    )
    .await;

    let service = e02_service(&pool).with_removal_wait(
        std::time::Duration::from_secs(1),
        std::time::Duration::from_millis(10),
    );

    // Let the removal journal its first StopVm, then admit a new StartVm
    // before that StopVm reaches terminal success. The first removal must
    // refuse because the old StopVm cannot prove the new incarnation gone.
    let first_stop_pool = pool.clone();
    tokio::spawn(async move {
        let stop_operation =
            wait_for_vm_operation_id(&first_stop_pool, "vm-rem-core-replayed-stop", "StopVm").await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        seed_core_removal_vm_operation_at_generation(
            &first_stop_pool,
            "op-rem-core-replayed-stop-start-2",
            "vm-rem-core-replayed-stop",
            "StartVm",
            "Succeeded",
            2,
        )
        .await;
        sqlx::query("UPDATE operations SET status = 'Succeeded' WHERE operation_id = ?")
            .bind(&stop_operation)
            .execute(&first_stop_pool)
            .await
            .unwrap();
    });

    let first = service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta(
                    "op-rem-core-replayed-stop-request",
                    "node-rem-core-replayed-stop",
                )),
                node_id: "node-rem-core-replayed-stop".into(),
                allow_workload_stop: true,
                reason: "retire".into(),
            },
            None,
        )
        .await;
    assert!(
        matches!(
            first,
            Err(ControlPlaneServiceError::ClusterApi { status: 409, ref code, .. })
                if code == "NODE_REMOVAL_UNSAFE"
        ),
        "the StopVm that predates the later StartVm must not prove teardown: {first:?}"
    );
    let first_stop: String = sqlx::query_scalar(
        "SELECT operation_id FROM operations \
         WHERE operation_type = 'StopVm' AND resource_id = 'vm-rem-core-replayed-stop' \
         ORDER BY rowid LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    // Retry the *same* RemoveNode request. The old StopVm row is still
    // terminal-successful, but it was journaled before start-2. Replaying it
    // must not satisfy this retry; a new StopVm must execute after start-2.
    let second_stop_pool = pool.clone();
    let first_stop_for_wait = first_stop.clone();
    tokio::spawn(async move {
        let stop_operation = loop {
            let found: Option<String> = sqlx::query_scalar(
                "SELECT operation_id FROM operations \
                 WHERE operation_type = 'StopVm' \
                   AND resource_id = 'vm-rem-core-replayed-stop' \
                   AND operation_id != ? \
                 ORDER BY rowid DESC LIMIT 1",
            )
            .bind(&first_stop_for_wait)
            .fetch_optional(&second_stop_pool)
            .await
            .unwrap();
            if let Some(operation_id) = found {
                break operation_id;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        };
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        sqlx::query("UPDATE operations SET status = 'Succeeded' WHERE operation_id = ?")
            .bind(&stop_operation)
            .execute(&second_stop_pool)
            .await
            .unwrap();
    });

    let response = service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta(
                    "op-rem-core-replayed-stop-request",
                    "node-rem-core-replayed-stop",
                )),
                node_id: "node-rem-core-replayed-stop".into(),
                allow_workload_stop: true,
                reason: "retire".into(),
            },
            None,
        )
        .await
        .expect("the same removal request must issue a fresh StopVm after a later StartVm");
    assert_eq!(response.result.unwrap().status, "OK");

    let stop_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations \
         WHERE operation_type = 'StopVm' AND resource_id = 'vm-rem-core-replayed-stop'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        stop_count, 2,
        "the retry must not replay the ancient successful StopVm as new proof"
    );
    let second_stop: String = sqlx::query_scalar(
        "SELECT operation_id FROM operations \
         WHERE operation_type = 'StopVm' AND resource_id = 'vm-rem-core-replayed-stop' \
         ORDER BY rowid DESC LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_ne!(first_stop, second_stop);

    let start_2_sequence: i64 = sqlx::query_scalar(
        "SELECT rowid FROM operations WHERE operation_id = 'op-rem-core-replayed-stop-start-2'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let second_stop_sequence: i64 =
        sqlx::query_scalar("SELECT rowid FROM operations WHERE operation_id = ?")
            .bind(&second_stop)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        second_stop_sequence > start_2_sequence,
        "the replacement StopVm must be journaled after the later StartVm"
    );

    let forced: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations \
         WHERE operation_type = 'ForceStopVm' AND resource_id = 'vm-rem-core-replayed-stop'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(forced, 0, "Core-managed removal must never force-stop");
    let removed_at: Option<String> = sqlx::query_scalar(
        "SELECT removed_at FROM nodes WHERE node_id = 'node-rem-core-replayed-stop'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(removed_at.is_some());
}

#[tokio::test]
async fn test_remove_core_managed_equal_generation_delayed_start_gets_strictly_newer_stop() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-rem-core-delayed-start",
        "TenantReady",
        Some(1),
        Some(1),
        None,
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-rem-core-delayed-start",
        "node-rem-core-delayed-start",
        "Running",
        Some("Running"),
    )
    .await;
    mark_core_managed(&pool, "node-rem-core-delayed-start").await;

    // The StartVm is journaled (and submit-acked) first, but its agent
    // dispatch is delayed until after removal's StopVm reaches Core. Both it
    // and the RemoveNode request carry generation 2, so rowid ordering alone
    // cannot protect the executor: Core accepts equal generations.
    let delayed_start_generation = 2_i64;
    seed_core_removal_vm_operation_at_generation(
        &pool,
        "op-rem-core-delayed-start-start",
        "vm-rem-core-delayed-start",
        "StartVm",
        "Succeeded",
        delayed_start_generation,
    )
    .await;

    let service = e02_service(&pool).with_removal_wait(
        std::time::Duration::from_secs(1),
        std::time::Duration::from_millis(10),
    );
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
    let stop_pool = pool.clone();
    tokio::spawn(async move {
        let stop_operation =
            wait_for_vm_operation_id(&stop_pool, "vm-rem-core-delayed-start", "StopVm").await;
        // Let the StopVm acceptance write finish before recording the
        // executor's terminal outcome.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let generation: Option<i64> =
            sqlx::query_scalar("SELECT desired_generation FROM operations WHERE operation_id = ?")
                .bind(&stop_operation)
                .fetch_one(&stop_pool)
                .await
                .unwrap();
        let _ = stop_tx.send((stop_operation.clone(), generation));
        sqlx::query("UPDATE operations SET status = 'Succeeded' WHERE operation_id = ?")
            .bind(&stop_operation)
            .execute(&stop_pool)
            .await
            .unwrap();
    });

    let response = service
        .remove_node(
            proto::RemoveNodeRequest {
                meta: Some(e02_meta(
                    "op-rem-core-delayed-start-request",
                    "node-rem-core-delayed-start",
                )),
                node_id: "node-rem-core-delayed-start".into(),
                allow_workload_stop: true,
                reason: "retire".into(),
            },
            None,
        )
        .await
        .expect("the removal StopVm must prove teardown for the equal-generation StartVm");
    assert_eq!(response.result.unwrap().status, "OK");

    let (stop_operation, stop_generation) = stop_rx
        .await
        .expect("the removal-scoped StopVm generation must be observed");
    let stop_generation = stop_generation.expect("the removal StopVm must reserve a generation");
    let removal_generation: i64 = sqlx::query_scalar(
        "SELECT desired_generation FROM operations \
         WHERE idempotency_key = 'request:op-rem-core-delayed-start-request'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let start_generation: i64 = sqlx::query_scalar(
        "SELECT desired_generation FROM operations \
         WHERE operation_id = 'op-rem-core-delayed-start-start'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(start_generation, delayed_start_generation);
    assert_eq!(
        removal_generation, delayed_start_generation,
        "the fixture must model the equal-generation delayed-Start interleaving"
    );
    assert!(
        stop_generation > start_generation,
        "removal StopVm generation {stop_generation} must be strictly newer than \
         the delayed StartVm generation {start_generation} so Core rejects the Start"
    );
    assert!(
        stop_generation > removal_generation,
        "the auto-reserved StopVm generation must also exceed the removal request"
    );

    let start_sequence: i64 = sqlx::query_scalar(
        "SELECT rowid FROM operations \
         WHERE operation_id = 'op-rem-core-delayed-start-start'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let stop_sequence: i64 =
        sqlx::query_scalar("SELECT rowid FROM operations WHERE operation_id = ?")
            .bind(&stop_operation)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        stop_sequence > start_sequence,
        "the proving StopVm must also be later in the CP journal"
    );
    let removed_at: Option<String> = sqlx::query_scalar(
        "SELECT removed_at FROM nodes WHERE node_id = 'node-rem-core-delayed-start'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(removed_at.is_some());
}

#[tokio::test]
async fn test_remove_core_managed_same_removal_replay_keeps_reserved_stop_generation() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-rem-core-replay-generation",
        "TenantReady",
        Some(1),
        Some(1),
        None,
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-rem-core-replay-generation",
        "node-rem-core-replay-generation",
        "Running",
        Some("Running"),
    )
    .await;
    mark_core_managed(&pool, "node-rem-core-replay-generation").await;
    seed_core_removal_vm_operation_at_generation(
        &pool,
        "op-rem-core-replay-generation-start",
        "vm-rem-core-replay-generation",
        "StartVm",
        "Succeeded",
        2,
    )
    .await;

    let service = e02_service(&pool).with_removal_wait(
        std::time::Duration::from_millis(500),
        std::time::Duration::from_millis(10),
    );
    let request = || proto::RemoveNodeRequest {
        meta: Some(e02_meta(
            "op-rem-core-replay-generation-request",
            "node-rem-core-replay-generation",
        )),
        node_id: "node-rem-core-replay-generation".into(),
        allow_workload_stop: true,
        reason: "retire".into(),
    };

    // Let the first attempt reserve the removal-scoped StopVm but time out
    // before its executor outcome arrives. The retry uses the exact same
    // RemoveNode request and unchanged start/power intent, so the fixed
    // auto-generation key must replay the original StopVm and generation.
    let first = service.remove_node(request(), None).await;
    assert!(
        matches!(
            first,
            Err(ControlPlaneServiceError::ClusterApi { status: 409, ref code, .. })
                if code == "NODE_REMOVAL_UNSAFE"
        ),
        "the first attempt must time out while its StopVm is non-terminal: {first:?}"
    );
    let (first_stop, first_generation): (String, i64) = sqlx::query_as(
        "SELECT operation_id, desired_generation FROM operations \
         WHERE operation_type = 'StopVm' \
           AND resource_id = 'vm-rem-core-replay-generation'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        first_generation > 2,
        "the first removal StopVm must reserve above the generation-2 StartVm"
    );
    sqlx::query("UPDATE operations SET status = 'Succeeded' WHERE operation_id = ?")
        .bind(&first_stop)
        .execute(&pool)
        .await
        .unwrap();

    let response = service
        .remove_node(request(), None)
        .await
        .expect("the same removal request must replay its recorded StopVm");
    assert_eq!(response.result.unwrap().status, "OK");

    let stop_rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT operation_id, desired_generation FROM operations \
         WHERE operation_type = 'StopVm' \
           AND resource_id = 'vm-rem-core-replay-generation' \
         ORDER BY rowid",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        stop_rows,
        vec![(first_stop.clone(), first_generation)],
        "same-removal replay must reuse the original StopVm and its reserved generation"
    );
    let removed_at: Option<String> = sqlx::query_scalar(
        "SELECT removed_at FROM nodes WHERE node_id = 'node-rem-core-replay-generation'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(removed_at.is_some());
}

#[tokio::test]
async fn test_removed_node_late_report_is_refused() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-late-report",
        "TenantReady",
        Some(1),
        Some(1),
        None,
    )
    .await;

    NodeRepository::new(pool.clone())
        .tombstone_node(
            &NodeRemovalInput {
                node_id: NodeId::new("node-late-report").unwrap(),
                operation_id: "op-late-report".into(),
                reason: "retired".into(),
                removed_by: Some("admin".into()),
                removed_unix_ms: 2000,
            },
            None,
        )
        .await
        .expect("tombstone node");

    let telemetry = TelemetryServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        ObservedStateRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        AlertRepository::new(pool.clone()),
    );
    let result = telemetry
        .report_node_state(proto::NodeStateReport {
            node_id: "node-late-report".into(),
            state: "TenantReady".into(),
            observed_generation: "9".into(),
            health_status: "Healthy".into(),
            last_error: "".into(),
            reported_unix_ms: 3_000,
        })
        .await;
    assert!(
        matches!(result, Err(ControlPlaneServiceError::NotFound(_))),
        "a tombstoned node must refuse late reports: {result:?}"
    );

    let observed_generation: i64 = sqlx::query_scalar(
        "SELECT observed_generation FROM node_observed_state WHERE node_id = 'node-late-report'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        observed_generation, 1,
        "late report must not update observation"
    );
}

// ── cluster-1.0 E01.2a: endpoint advertisement over the wire ───────────

fn endpoint_inventory_report(
    node: &str,
    transport: proto::AgentTransport,
    advertise_addr: &str,
    port: u32,
    cpu_threads: u64,
) -> proto::ReportNodeInventoryRequest {
    proto::ReportNodeInventoryRequest {
        meta: Some(proto::RequestMeta {
            operation_id: format!("op-{node}-{port}"),
            requested_by: "test".into(),
            target_node_id: node.into(),
            desired_state_version: "1".into(),
            request_unix_ms: 1000,
        }),
        inventory: Some(proto::NodeInventory {
            node_id: node.into(),
            hostname: "host".into(),
            architecture: "x86_64".into(),
            cpu_threads,
            memory_bytes: 1024,
            storage_classes: vec![],
            network_capabilities: vec![],
            hypervisor_capabilities: vec![],
            labels: std::collections::HashMap::new(),
            vtep_ip: String::new(),
            wireguard_public_key: String::new(),
            underlay_mtu: 0,
            authority_mode: Default::default(),
            agent_transport: transport as i32,
            agent_advertise_addr: advertise_addr.into(),
            agent_grpc_port: port,
            nfs_mount: None,
            migration_advertise_addr: String::new(),
            legacy_copy_replay_v1: false,
        }),
    }
}

#[tokio::test]
async fn report_node_inventory_persists_tcp_advertisement_and_bumps_generation_once() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let inventory_service = crate::inventory::InventoryServiceImplementation::new(
        node_repo.clone(),
        VtepRepository::new(pool.clone()),
        NfsMountRepository::new(pool.clone()),
    );
    let node_id = NodeId::new("node-advert-inventory").unwrap();

    crate::inventory::InventoryService::report_node_inventory(
        &inventory_service,
        endpoint_inventory_report(
            "node-advert-inventory",
            proto::AgentTransport::Unspecified,
            "",
            0,
            4,
        ),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        node_repo
            .get_node_transport(&node_id)
            .await
            .unwrap()
            .agent_endpoint_generation,
        1
    );

    crate::inventory::InventoryService::report_node_inventory(
        &inventory_service,
        endpoint_inventory_report(
            "node-advert-inventory",
            proto::AgentTransport::Tcp,
            "192.168.10.20",
            9443,
            8,
        ),
        None,
    )
    .await
    .unwrap();

    let record = node_repo.get_node_transport(&node_id).await.unwrap();
    assert_eq!(record.agent_transport, "tcp");
    assert_eq!(record.agent_grpc_address.as_deref(), Some("192.168.10.20"));
    assert_eq!(record.agent_grpc_port, Some(9443));
    assert_eq!(
        record.agent_advertise_addr.as_deref(),
        Some("192.168.10.20")
    );
    assert_eq!(
        record.agent_endpoint_generation, 2,
        "the first advertised TCP endpoint must bump the generation exactly once"
    );
}

#[tokio::test]
async fn multi_host_inventory_rejects_a_unix_advertisement_before_writes() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let inventory_service = crate::inventory::InventoryServiceImplementation::new(
        node_repo.clone(),
        VtepRepository::new(pool.clone()),
        NfsMountRepository::new(pool.clone()),
    )
    .with_deployment_topology(DeploymentTopology::MultiHost);

    let error = crate::inventory::InventoryService::report_node_inventory(
        &inventory_service,
        endpoint_inventory_report("node-mh-inventory", proto::AgentTransport::Unix, "", 0, 8),
        None,
    )
    .await
    .expect_err("a multi-host inventory must refuse a unix advertisement");

    match error {
        ControlPlaneServiceError::InvalidArgument(message) => {
            assert!(
                message.starts_with("NODE_ENDPOINT_INVALID: "),
                "got: {message}"
            );
            assert!(message.contains("advertised unix"), "got: {message}");
            assert!(message.contains("Nothing was written"), "got: {message}");
        }
        other => panic!("expected InvalidArgument, got {other:?}"),
    }

    let node_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM nodes WHERE node_id = 'node-mh-inventory'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(node_rows, 0, "the refusal must not write a node row");
    let inventory_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM node_inventory WHERE node_id = 'node-mh-inventory'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(inventory_rows, 0, "the refusal must not write inventory");
}

#[tokio::test]
async fn single_host_inventory_still_accepts_a_unix_advertisement() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let inventory_service = crate::inventory::InventoryServiceImplementation::new(
        node_repo.clone(),
        VtepRepository::new(pool.clone()),
        NfsMountRepository::new(pool.clone()),
    )
    .with_deployment_topology(DeploymentTopology::SingleHost);

    crate::inventory::InventoryService::report_node_inventory(
        &inventory_service,
        endpoint_inventory_report("node-sh-inventory", proto::AgentTransport::Unix, "", 0, 8),
        None,
    )
    .await
    .expect("single-host inventory keeps the unix posture");

    let record = node_repo
        .get_node_transport(&NodeId::new("node-sh-inventory").unwrap())
        .await
        .unwrap();
    assert_eq!(record.agent_transport, "unix");
}

#[tokio::test]
async fn enrollment_persists_tcp_advertisement_through_upsert_node() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let service = EnrollmentServiceImplementation::new(
        node_repo.clone(),
        BootstrapTokenRepository::new(pool.clone()),
        Some(Arc::new(MockCertIssuer)),
        VtepRepository::new(pool.clone()),
    );

    let hash = "a665a45920422f9d417e4867efdc4fb8a04a1f3fff1fa07e998e86f7f7a27ae3";
    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use) VALUES (?, false)")
        .bind(hash)
        .execute(&pool)
        .await
        .unwrap();

    let request = proto::EnrollmentRequest {
        bootstrap_token: "123".into(),
        inventory: Some(proto::NodeInventory {
            node_id: "node-advert-enroll".into(),
            hostname: "host".into(),
            architecture: "x86_64".into(),
            cpu_threads: 8,
            memory_bytes: 1024,
            storage_classes: vec![],
            network_capabilities: vec![],
            hypervisor_capabilities: vec![],
            labels: std::collections::HashMap::new(),
            vtep_ip: String::new(),
            wireguard_public_key: String::new(),
            underlay_mtu: 0,
            authority_mode: Default::default(),
            agent_transport: proto::AgentTransport::Tcp as i32,
            agent_advertise_addr: "192.168.10.20".into(),
            agent_grpc_port: 9443,
            nfs_mount: None,
            migration_advertise_addr: String::new(),
            legacy_copy_replay_v1: false,
        }),
        versions: Some(proto::ServiceVersions {
            node_id: "node-advert-enroll".into(),
            chv_agent_version: "1.0.0".into(),
            chv_stord_version: "1.0.0".into(),
            chv_nwd_version: "1.0.0".into(),
            cloud_hypervisor_version: "40.0.0".into(),
            host_bundle_version: "1.2.3".into(),
        }),
    };

    service.enroll_node(request, None, None).await.unwrap();

    let record = node_repo
        .get_node_transport(&NodeId::new("node-advert-enroll").unwrap())
        .await
        .unwrap();
    assert_eq!(record.agent_transport, "tcp");
    assert_eq!(record.agent_grpc_address.as_deref(), Some("192.168.10.20"));
    assert_eq!(record.agent_grpc_port, Some(9443));
    assert_eq!(
        record.agent_advertise_addr.as_deref(),
        Some("192.168.10.20")
    );
    assert_eq!(record.agent_endpoint_generation, 1);
}

#[tokio::test]
async fn enroll_node_binds_asserted_node_id_to_peer_before_consuming_token() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let service = EnrollmentServiceImplementation::new(
        node_repo.clone(),
        BootstrapTokenRepository::new(pool.clone()),
        Some(Arc::new(MockCertIssuer)),
        VtepRepository::new(pool.clone()),
    );
    let server = crate::server::EnrollmentServer::new(Arc::new(service));

    // One-time token: if the mismatched attempt consumed it, the matching
    // retry below could not succeed without operator intervention.
    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use) VALUES (?, true)")
        .bind(DUAL_TOKEN_HASH)
        .execute(&pool)
        .await
        .expect("seed one-time bootstrap token");

    let mut impostor = tonic::Request::new(enrollment_request(
        "node-peer-bound",
        proto::AgentTransport::Unix,
        "",
        0,
    ));
    impostor
        .extensions_mut()
        .insert(crate::peer_identity::PeerNodeId(
            NodeId::new("node-impostor").unwrap(),
        ));
    let status =
        proto::enrollment_service_server::EnrollmentService::enroll_node(&server, impostor)
            .await
            .expect_err("a peer may not enroll a different node id");
    assert_eq!(status.code(), tonic::Code::PermissionDenied, "{status}");
    assert!(
        status.message().contains("does not match"),
        "the refusal must name the peer/inventory mismatch: {status}"
    );
    assert!(
        node_repo
            .get_node_transport(&NodeId::new("node-peer-bound").unwrap())
            .await
            .is_err(),
        "a refused enrollment must not write the node row"
    );

    // The same one-time token is still usable by the matching peer.
    let mut matching = tonic::Request::new(enrollment_request(
        "node-peer-bound",
        proto::AgentTransport::Unix,
        "",
        0,
    ));
    matching
        .extensions_mut()
        .insert(crate::peer_identity::PeerNodeId(
            NodeId::new("node-peer-bound").unwrap(),
        ));
    proto::enrollment_service_server::EnrollmentService::enroll_node(&server, matching)
        .await
        .expect("the matching peer enrolls with the unconsumed token");
    assert!(
        node_repo
            .get_node_transport(&NodeId::new("node-peer-bound").unwrap())
            .await
            .is_ok(),
        "the matching enrollment writes the node row"
    );
}

#[tokio::test]
async fn enroll_node_accepts_matching_peer_and_consumes_the_token() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let service = EnrollmentServiceImplementation::new(
        node_repo.clone(),
        BootstrapTokenRepository::new(pool.clone()),
        Some(Arc::new(MockCertIssuer)),
        VtepRepository::new(pool.clone()),
    );
    let server = crate::server::EnrollmentServer::new(Arc::new(service));

    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use) VALUES (?, true)")
        .bind(DUAL_TOKEN_HASH)
        .execute(&pool)
        .await
        .expect("seed one-time bootstrap token");

    // The bootstrap certificate carries CN/SAN = the inventory node id, so
    // this is the shipped shape: peer identity == asserted node id.
    let mut matching = tonic::Request::new(enrollment_request(
        "node-peer-match",
        proto::AgentTransport::Unix,
        "",
        0,
    ));
    matching
        .extensions_mut()
        .insert(crate::peer_identity::PeerNodeId(
            NodeId::new("node-peer-match").unwrap(),
        ));
    let response =
        proto::enrollment_service_server::EnrollmentService::enroll_node(&server, matching)
            .await
            .expect("a peer whose identity matches the asserted node id must enroll");
    assert_eq!(response.get_ref().issued_node_id, "node-peer-match");
    assert!(
        node_repo
            .get_node_transport(&NodeId::new("node-peer-match").unwrap())
            .await
            .is_ok(),
        "the accepted enrollment writes the node row"
    );
    let used_at: Option<String> =
        sqlx::query_scalar("SELECT used_at FROM bootstrap_tokens WHERE token_hash = ?")
            .bind(DUAL_TOKEN_HASH)
            .fetch_one(&pool)
            .await
            .expect("read token consumption");
    assert!(
        used_at.is_some(),
        "the accepted enrollment consumes the one-time token"
    );
}

#[tokio::test]
async fn unspecified_advertisement_preserves_an_existing_tcp_endpoint() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let inventory_service = crate::inventory::InventoryServiceImplementation::new(
        node_repo.clone(),
        VtepRepository::new(pool.clone()),
        NfsMountRepository::new(pool.clone()),
    );
    let node_id = NodeId::new("node-advert-backcompat").unwrap();

    node_repo
        .upsert_node(&NodeUpsertInput {
            node_id: node_id.clone(),
            hostname: "host".into(),
            display_name: "node".into(),
            certificate_serial: None,
            server_certificate_serial: None,
            agent_version: None,
            control_plane_version: None,
            agent_transport: Some(NodeTransport::Tcp),
            agent_grpc_address: Some("192.168.10.20".into()),
            agent_grpc_port: Some(9443),
            agent_advertise_addr: Some("192.168.10.20".into()),
            enrolled_unix_ms: 1000,
            last_seen_unix_ms: 1000,
        })
        .await
        .unwrap();

    crate::inventory::InventoryService::report_node_inventory(
        &inventory_service,
        endpoint_inventory_report(
            "node-advert-backcompat",
            proto::AgentTransport::Unspecified,
            "",
            0,
            16,
        ),
        None,
    )
    .await
    .unwrap();

    let record = node_repo.get_node_transport(&node_id).await.unwrap();
    assert_eq!(record.agent_transport, "tcp");
    assert_eq!(record.agent_grpc_address.as_deref(), Some("192.168.10.20"));
    assert_eq!(record.agent_grpc_port, Some(9443));
    assert_eq!(record.agent_endpoint_generation, 1);
}

#[tokio::test]
async fn invalid_tcp_advertisement_is_refused_without_writing_inventory() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let inventory_service = crate::inventory::InventoryServiceImplementation::new(
        node_repo.clone(),
        VtepRepository::new(pool.clone()),
        NfsMountRepository::new(pool.clone()),
    );
    let node_id = NodeId::new("node-advert-invalid").unwrap();

    // Baseline: a valid TCP endpoint plus an inventory row at 4 CPUs.
    node_repo
        .upsert_node(&NodeUpsertInput {
            node_id: node_id.clone(),
            hostname: "host".into(),
            display_name: "node".into(),
            certificate_serial: None,
            server_certificate_serial: None,
            agent_version: None,
            control_plane_version: None,
            agent_transport: Some(NodeTransport::Tcp),
            agent_grpc_address: Some("192.168.10.20".into()),
            agent_grpc_port: Some(9443),
            agent_advertise_addr: Some("192.168.10.20".into()),
            enrolled_unix_ms: 1000,
            last_seen_unix_ms: 1000,
        })
        .await
        .unwrap();
    node_repo
        .upsert_inventory(&NodeInventoryInput {
            node_id: node_id.clone(),
            architecture: "x86_64".into(),
            kernel_version: None,
            os_release: None,
            cpu_count: 4,
            memory_bytes: 1024,
            disk_bytes: None,
            cloud_hypervisor_version: None,
            chv_agent_version: None,
            chv_stord_version: None,
            chv_nwd_version: None,
            host_bundle_version: None,
            inventory_status: Some("test".into()),
            storage_classes: None,
            network_capabilities: None,
            labels: None,
            hypervisor_capabilities: None,
            authority_mode: None,
            legacy_copy_replay_v1: false,
            agent_transport: None,
            agent_grpc_address: None,
            agent_grpc_port: None,
            agent_advertise_addr: None,
            reported_unix_ms: 1000,
        })
        .await
        .unwrap();

    for (addr, port) in [
        ("127.0.0.1", 9443),
        ("192.168.10.20", 0),
        ("192.168.10.20", 65_536),
        ("", 9443),
    ] {
        let error = crate::inventory::InventoryService::report_node_inventory(
            &inventory_service,
            endpoint_inventory_report(
                "node-advert-invalid",
                proto::AgentTransport::Tcp,
                addr,
                port,
                32,
            ),
            None,
        )
        .await
        .expect_err("invalid advertisement must be refused");
        assert!(
            matches!(error, ControlPlaneServiceError::InvalidArgument(_)),
            "expected InvalidArgument for {addr:?}:{port}, got {error:?}"
        );

        let record = node_repo.get_node_transport(&node_id).await.unwrap();
        assert_eq!(record.agent_transport, "tcp");
        assert_eq!(record.agent_grpc_address.as_deref(), Some("192.168.10.20"));
        assert_eq!(record.agent_grpc_port, Some(9443));
        assert_eq!(record.agent_endpoint_generation, 1);

        let cpu_count: i32 =
            sqlx::query_scalar("SELECT cpu_count FROM node_inventory WHERE node_id = ?")
                .bind("node-advert-invalid")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            cpu_count, 4,
            "a refused advertisement must not write the inventory row"
        );
    }
}

#[tokio::test]
async fn unix_advertisement_persists_unix_without_an_address() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let inventory_service = crate::inventory::InventoryServiceImplementation::new(
        node_repo.clone(),
        VtepRepository::new(pool.clone()),
        NfsMountRepository::new(pool.clone()),
    );
    let node_id = NodeId::new("node-advert-unix").unwrap();

    crate::inventory::InventoryService::report_node_inventory(
        &inventory_service,
        endpoint_inventory_report("node-advert-unix", proto::AgentTransport::Unix, "", 0, 4),
        None,
    )
    .await
    .unwrap();

    let record = node_repo.get_node_transport(&node_id).await.unwrap();
    assert_eq!(record.agent_transport, "unix");
    assert_eq!(record.agent_grpc_address, None);
    assert_eq!(record.agent_grpc_port, None);
    assert_eq!(record.agent_advertise_addr, None);
    assert_eq!(record.agent_endpoint_generation, 1);
}

/// #972: only the `auto` sentinel defers to the reserved sequence. An
/// explicit decimal generation is journaled verbatim, so a request that
/// genuinely carries an older number still reaches the agent's #801 fence
/// (`stale_generation_rejected` in `chv-agent-core`) and is refused
/// `STALE_GENERATION` instead of being silently bumped to a fresh number.
#[tokio::test]
async fn explicit_desired_generation_is_not_replaced_by_the_reserved_sequence() {
    use chv_controlplane_types::domain::{OperationId, OperationStatus, ResourceKind};

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_e02_node(
        &pool,
        "node-explicit",
        "TenantReady",
        Some(1),
        Some(1),
        None,
    )
    .await;
    seed_e02_vm(
        &pool,
        "vm-explicit",
        "node-explicit",
        "Stopped",
        Some("Stopped"),
    )
    .await;

    // Advance the durable sequence past the explicit value first.
    let repo = OperationRepository::new(pool.clone());
    let (_receipt, reserved) = repo
        .create_or_get_auto_generation(
            &chv_controlplane_store::AutoOperationCreateInput {
                operation_id: OperationId::new("op-explicit-reserve").unwrap(),
                resource_kind: ResourceKind::Vm,
                resource_id: Some(
                    chv_controlplane_types::domain::ResourceId::new("vm-explicit").unwrap(),
                ),
                operation_type: "StartVm".into(),
                status: OperationStatus::Pending,
                requested_by: Some("test-operator".into()),
                updated_by: None,
                observed_generation: None,
                correlation_id: None,
                requested_unix_ms: 1000,
            },
            chv_controlplane_store::AutoOperationKey::PerGeneration(Box::new(|generation| {
                format!("explicit-reserve:{}", generation)
            })),
        )
        .await
        .expect("reserve a newer generation");
    assert!(reserved.get() > 2);

    let service = e02_service(&pool);
    let ack = service
        .start_vm(
            proto::StartVmRequest {
                meta: Some(e02_meta("op-explicit-start", "node-explicit")),
                node_id: "node-explicit".into(),
                vm_id: "vm-explicit".into(),
            },
            None,
        )
        .await
        .expect("start with an explicit generation is still accepted");
    assert_eq!(ack.result.unwrap().status, "OK");

    let generation: Option<i64> = sqlx::query_scalar(
        "SELECT desired_generation FROM operations \
         WHERE idempotency_key = 'request:op-explicit-start'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        generation,
        Some(2),
        "an explicit generation must not be replaced by the reserved sequence"
    );
}

/// #993 (review 6): the store's atomic name binding is a *non-terminalising*
/// refusal. Driving the adopt helper directly with `NameMismatch` (the store
/// variant's service mapping) must return `Conflict` and leave the shared
/// `Accepted` operation, its live marker, and the adopted audit ticket
/// untouched: no `Failed/INTENT_PERSISTENCE_FAILED`, no marker clear, and no
/// outbox enqueue. This is the arm the concurrent replay loser takes; the
/// #994 `Other` arm still terminalises (pinned separately).
#[tokio::test]
async fn snapshot_name_mismatch_persist_refusal_does_not_terminalise_the_operation() {
    use crate::audit_coupling::AdoptedAudit;
    use crate::lifecycle::SnapshotIntentPersistError;
    use chv_controlplane_store::{AuditLogInsert, AuditOutboxInsert};
    use chv_controlplane_types::domain::{OperationId, OperationStatus, ResourceKind};
    use std::sync::atomic::{AtomicBool, Ordering};

    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-name-refusal", Some("legacy")).await;
    seed_volume_on_node(&pool, "vol-name-refusal", "node-name-refusal").await;

    let operation_id = OperationId::new("op-name-refusal").unwrap();
    OperationRepository::new(pool.clone())
        .create_or_get(&OperationCreateInput {
            operation_id: operation_id.clone(),
            idempotency_key: "request:op-name-refusal".into(),
            resource_kind: ResourceKind::Volume,
            resource_id: Some(ResourceId::new("vol-name-refusal").unwrap()),
            operation_type: "SnapshotVolume".into(),
            status: OperationStatus::Accepted,
            requested_by: Some("test-user".into()),
            updated_by: None,
            desired_generation: Some(Generation::new(1)),
            observed_generation: None,
            correlation_id: Some("snap-a".into()),
            requested_unix_ms: 1000,
        })
        .await
        .unwrap();
    sqlx::query(
        "UPDATE volume_desired_state \
         SET snapshot_op = 'create', snapshot_name = 'snap-a', \
             snapshot_operation_id = 'op-name-refusal' \
         WHERE volume_id = 'vol-name-refusal'",
    )
    .execute(&pool)
    .await
    .unwrap();

    let insert = AuditOutboxInsert {
        outbox_id: "ob-name-refusal".into(),
        audit_id: "audit-name-refusal".into(),
        payload: AuditLogInsert {
            occurred_at_ms: chv_common::now_unix_ms(),
            actor_id: "node-name-refusal".into(),
            actor_username: "node-name-refusal".into(),
            actor_role: "node".into(),
            action: "SnapshotVolume".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.LifecycleService/SnapshotVolume".into(),
            resource_kind: Some("volume".into()),
            resource_id: Some("vol-name-refusal".into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: Some("op-name-refusal".into()),
            source_ip: None,
            metadata: r#"{"transport":"grpc","auth_source":"mtls"}"#.into(),
        },
        created_at_ms: chv_common::now_unix_ms(),
    };
    let committed = AtomicBool::new(false);
    let audit = AdoptedAudit::new(&insert, &committed);

    let error = service
        .persist_intent_and_accept_adopted_when_written(&operation_id, Some(&audit), || async {
            // Exercise the production mapping, not just the enum variant: the
            // store's new variant must land in `NameMismatch` (non-terminalising)
            // rather than `Other` (which would terminalise).
            Err::<bool, SnapshotIntentPersistError>(SnapshotIntentPersistError::from(
                chv_controlplane_store::StoreError::SnapshotNameMismatch {
                    volume_id: "vol-name-refusal".into(),
                    operation_id: "op-name-refusal".into(),
                    recorded: "snap-a".into(),
                    requested: "snap-b".into(),
                },
            ))
        })
        .await
        .expect_err("the mismatched persist is refused");
    match error {
        ControlPlaneServiceError::Conflict(message) => {
            assert!(message.contains("vol-name-refusal"), "got: {message}");
            assert!(message.contains("op-name-refusal"), "got: {message}");
            assert!(message.contains("snap-a"), "got: {message}");
            assert!(message.contains("snap-b"), "got: {message}");
        }
        other => panic!("expected Conflict, got {other:?}"),
    }
    assert!(
        !committed.load(Ordering::SeqCst),
        "a non-terminalising refusal must not mark the adopted ticket committed"
    );

    let (status, correlation_id, error_code): (String, Option<String>, Option<String>) =
        sqlx::query_as(
            "SELECT status, correlation_id, error_code FROM operations \
         WHERE operation_id = 'op-name-refusal'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "Accepted", "the shared operation must stay live");
    assert_eq!(correlation_id.as_deref(), Some("snap-a"));
    assert_eq!(
        error_code, None,
        "the refusal must not write INTENT_PERSISTENCE_FAILED"
    );
    assert_eq!(
        snapshot_marker_columns(&pool, "vol-name-refusal").await,
        (
            Some("create".into()),
            Some("snap-a".into()),
            Some("op-name-refusal".into())
        ),
        "the live marker must be untouched"
    );
    let outbox: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox, 0, "a refused persist enqueues no outbox row");
}

/// #993 (review 6) end-to-end race regression: two concurrent `SnapshotVolume`
/// calls share a caller-supplied `meta.operation_id` and carry different
/// snapshot names, while the journaled operation has a NULL `correlation_id`
/// and the volume has no marker yet. Exactly one wins; the loser is refused
/// with `Conflict`, which may come from the fast caller-side replay guard (if
/// it observes the winner's NULL-only backfill) or from the store's atomic name
/// binding (if both guards passed while the correlation was still NULL).
/// Either way the shared operation must stay `Accepted` and the marker name
/// must equal the recorded correlation name and belong to that operation.
///
/// On `ed4be69f` the store-refusal arm ran `fail_operation_if_active`, so the
/// loser could turn the shared row into `Failed/INTENT_PERSISTENCE_FAILED` and
/// clear the winner's marker; this test pins the non-terminalising refusal.
#[tokio::test]
async fn concurrent_null_correlation_replay_race_never_fails_the_shared_operation() {
    use chv_controlplane_types::domain::{OperationId, OperationStatus, ResourceKind};

    let (service, pool) = snapshot_family_test_service().await;
    seed_node_with_authority_mode(&pool, "node-race", Some("legacy")).await;
    seed_volume_on_node(&pool, "vol-race", "node-race").await;

    // The pre-race row: request-keyed, NULL correlation (the legacy backfill
    // shape), Pending so either racer may accept it.
    OperationRepository::new(pool.clone())
        .create_or_get(&OperationCreateInput {
            operation_id: OperationId::new("op-race").unwrap(),
            idempotency_key: "request:req-race".into(),
            resource_kind: ResourceKind::Volume,
            resource_id: Some(ResourceId::new("vol-race").unwrap()),
            operation_type: "SnapshotVolume".into(),
            status: OperationStatus::Pending,
            requested_by: Some("test-user".into()),
            updated_by: None,
            desired_generation: Some(Generation::new(1)),
            observed_generation: None,
            correlation_id: None,
            requested_unix_ms: 1000,
        })
        .await
        .unwrap();

    let mut request_a = snapshot_request("node-race", "vol-race");
    request_a.meta.as_mut().unwrap().operation_id = "req-race".into();
    request_a.snapshot_name = "snap-a".into();
    let mut request_b = snapshot_request("node-race", "vol-race");
    request_b.meta.as_mut().unwrap().operation_id = "req-race".into();
    request_b.snapshot_name = "snap-b".into();

    let (result_a, result_b) = tokio::join!(
        service.snapshot_volume(request_a, None),
        service.snapshot_volume(request_b, None)
    );

    let mut winner: Option<&str> = None;
    let mut conflicts = 0;
    for (name, result) in [("snap-a", result_a), ("snap-b", result_b)] {
        match result {
            Ok(ack) => {
                assert_eq!(
                    ack.result.expect("ack result").operation_id,
                    "op-race",
                    "both racers reuse the journaled operation"
                );
                assert!(
                    winner.replace(name).is_none(),
                    "exactly one racer may succeed"
                );
            }
            Err(ControlPlaneServiceError::Conflict(message)) => {
                conflicts += 1;
                assert!(
                    message.contains("vol-race") && message.contains("op-race"),
                    "the refusal must identify the replay mismatch, got: {message}"
                );
            }
            Err(other) => panic!("{name}: expected Conflict, got {other:?}"),
        }
    }
    assert_eq!(conflicts, 1, "exactly one racer must be refused");
    let winner = winner.expect("exactly one racer must succeed");
    let loser = if winner == "snap-a" {
        "snap-b"
    } else {
        "snap-a"
    };

    let (status, correlation_id, error_code): (String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT status, correlation_id, error_code FROM operations WHERE operation_id = 'op-race'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        status, "Accepted",
        "the loser must never terminalise the shared operation (loser: {loser})"
    );
    assert_eq!(
        error_code, None,
        "the loser must not write INTENT_PERSISTENCE_FAILED"
    );
    assert_eq!(
        correlation_id.as_deref(),
        Some(winner),
        "the recorded correlation must be the winning name"
    );
    assert_eq!(
        snapshot_marker_columns(&pool, "vol-race").await,
        (
            Some("create".into()),
            Some(winner.to_string()),
            Some("op-race".into())
        ),
        "the marker name must match the correlation name and be owned by the shared operation"
    );
    assert_eq!(
        operation_row_count_for_request_key(&pool, "req-race").await,
        1,
        "the race must not journal a second operation"
    );
}

// ---------------------------------------------------------------------------
// #990: audited operator reclaim of a retained re-dispatched clone target.
// ---------------------------------------------------------------------------

struct FixedArtifactProbe {
    facts: crate::lifecycle::ArtifactProbeFacts,
    error: Option<&'static str>,
    calls: std::sync::atomic::AtomicUsize,
}

impl FixedArtifactProbe {
    fn clean() -> Arc<Self> {
        Arc::new(Self {
            facts: crate::lifecycle::ArtifactProbeFacts::default(),
            error: None,
            calls: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    fn with_facts(facts: crate::lifecycle::ArtifactProbeFacts) -> Arc<Self> {
        Arc::new(Self {
            facts,
            error: None,
            calls: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    fn unavailable() -> Arc<Self> {
        Arc::new(Self {
            facts: crate::lifecycle::ArtifactProbeFacts::default(),
            error: Some("simulated agent transport failure"),
            calls: std::sync::atomic::AtomicUsize::new(0),
        })
    }
}

#[async_trait::async_trait]
impl crate::lifecycle::CloneTargetArtifactProbe for FixedArtifactProbe {
    async fn probe(
        &self,
        _node_id: &str,
        _volume_id: &str,
        _backend_class: &str,
        _locator: &str,
        _operation_id: &str,
    ) -> Result<crate::lifecycle::ArtifactProbeFacts, ControlPlaneServiceError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        match self.error {
            Some(message) => Err(ControlPlaneServiceError::NodeUnavailable(message.into())),
            None => Ok(self.facts),
        }
    }
}

async fn seed_reclaim_service_target(pool: &StorePool, status: &str, attempts: i64) {
    sqlx::query(
        "INSERT OR IGNORE INTO nodes (node_id, hostname, display_name) \
         VALUES ('node-990', 'node-990', 'node-990')",
    )
    .execute(pool)
    .await
    .unwrap();
    for (volume_id, display_name) in [("vol-990-svc-src", "source"), ("vol-990-svc-dst", "target")]
    {
        sqlx::query(
            "INSERT INTO volumes \
             (volume_id, node_id, display_name, capacity_bytes, storage_class) \
             VALUES (?, 'node-990', ?, 4096, 'local')",
        )
        .bind(volume_id)
        .bind(display_name)
        .execute(pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, clone_source_volume_id, clone_operation_id) \
         VALUES ('vol-990-svc-dst', 7, 'vol-990-svc-src', 'op-990-svc')",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, dispatch_attempts, desired_generation, correlation_id) \
         VALUES ('op-990-svc', 'idem-op-990-svc', 'volume', 'vol-990-svc-dst', \
                 'CloneVolume', ?, ?, 7, 'source=vol-990-svc-src')",
    )
    .bind(status)
    .bind(attempts)
    .execute(pool)
    .await
    .unwrap();
}

fn reclaim_service(
    pool: &StorePool,
    probe: Arc<FixedArtifactProbe>,
) -> LifecycleServiceImplementation {
    LifecycleServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
    )
    .with_artifact_probe(probe)
}

async fn reclaim_audit_rows(pool: &StorePool) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE operation_type = 'ReclaimCloneTarget'",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn reclaim_clone_target_probes_then_deletes_and_audits() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_reclaim_service_target(&pool, "Failed", 2).await;
    let probe = FixedArtifactProbe::clean();
    let service = reclaim_service(&pool, probe.clone());

    let report = service
        .reclaim_clone_target("vol-990-svc-dst", "admin-990", None)
        .await
        .expect("a clean probe must let the guarded reclaim proceed");

    assert_eq!(report.volume_id, "vol-990-svc-dst");
    assert_eq!(report.node_id, "node-990");
    assert_eq!(report.backend_class, "local");
    assert_eq!(report.locator, "vol-990-svc-dst.img");
    assert!(!report.exists);
    assert!(!report.part_in_flight);
    assert_eq!(
        probe.calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the probe must run exactly once"
    );
    let target: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-990-svc-dst'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(target, 0, "the target row must be gone");
    assert_eq!(
        reclaim_audit_rows(&pool).await,
        1,
        "the audit row must exist"
    );
    let audit_actor: String =
        sqlx::query_scalar("SELECT requested_by FROM operations WHERE operation_id = ?")
            .bind(&report.reclaim_operation_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(audit_actor, "admin-990");
}

#[tokio::test]
async fn reclaim_clone_target_refuses_a_published_or_in_flight_artifact() {
    for (exists, part_in_flight) in [(true, false), (false, true)] {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let pool = test_db.pool.clone();
        seed_reclaim_service_target(&pool, "Failed", 2).await;
        let probe = FixedArtifactProbe::with_facts(crate::lifecycle::ArtifactProbeFacts {
            exists,
            part_in_flight,
            size_bytes: if exists { 4096 } else { 0 },
        });
        let service = reclaim_service(&pool, probe);

        let err = service
            .reclaim_clone_target("vol-990-svc-dst", "admin-990", None)
            .await
            .expect_err("an artifact or live .part must refuse the reclaim");
        assert!(matches!(err, ControlPlaneServiceError::Conflict(_)));
        let target: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-990-svc-dst'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(target, 1, "nothing may be removed on a refusal");
        assert_eq!(reclaim_audit_rows(&pool).await, 0);
    }
}

#[tokio::test]
async fn reclaim_clone_target_transport_failure_removes_nothing() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_reclaim_service_target(&pool, "Failed", 2).await;
    let service = reclaim_service(&pool, FixedArtifactProbe::unavailable());

    let err = service
        .reclaim_clone_target("vol-990-svc-dst", "admin-990", None)
        .await
        .expect_err("an unreachable probe must not be read as absence");
    assert!(
        matches!(err, ControlPlaneServiceError::NodeUnavailable(_)),
        "the probe transport failure must stay retryable, got {err:?}"
    );
    let target: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-990-svc-dst'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        target, 1,
        "nothing may be removed when the probe is unknown"
    );
    assert_eq!(reclaim_audit_rows(&pool).await, 0);
}

#[tokio::test]
async fn reclaim_clone_target_refuses_a_non_local_class_before_probing() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_reclaim_service_target(&pool, "Failed", 2).await;
    sqlx::query("UPDATE volumes SET storage_class = 'nfs' WHERE volume_id = 'vol-990-svc-dst'")
        .execute(&pool)
        .await
        .unwrap();
    let probe = FixedArtifactProbe::clean();
    let service = reclaim_service(&pool, probe.clone());

    let err = service
        .reclaim_clone_target("vol-990-svc-dst", "admin-990", None)
        .await
        .expect_err("a class whose carrier is outside the runtime dir must not be probed");
    assert!(
        matches!(err, ControlPlaneServiceError::Conflict(_)),
        "{err:?}"
    );
    assert!(
        err.to_string().contains("local-carrier"),
        "the refusal must explain the supported classes: {err}"
    );
    assert_eq!(
        probe.calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the probe must not run for a class it cannot resolve"
    );
    let target: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-990-svc-dst'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(target, 1, "nothing may be removed on the class refusal");
    assert_eq!(reclaim_audit_rows(&pool).await, 0);
}

#[tokio::test]
async fn reclaim_clone_target_fences_on_the_operation_acceptance_generation() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_reclaim_service_target(&pool, "Failed", 2).await;
    // Model a later failed resize/re-upsert that advanced the VDS row while
    // the clone operation still records the generation it was accepted at.
    sqlx::query(
        "UPDATE volume_desired_state SET desired_generation = 8 \
         WHERE volume_id = 'vol-990-svc-dst'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let probe = FixedArtifactProbe::clean();
    let service = reclaim_service(&pool, probe.clone());

    let err = service
        .reclaim_clone_target("vol-990-svc-dst", "admin-990", None)
        .await
        .expect_err("the store must fence the row to the operation's acceptance generation");
    assert!(
        matches!(err, ControlPlaneServiceError::Conflict(_)),
        "a clean probe on a later incarnation must still be retained, got {err:?}"
    );
    assert_eq!(
        probe.calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the probe runs; the store, not the probe, must reject the wrong incarnation"
    );
    let target: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-990-svc-dst'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(target, 1, "the later incarnation must not be deleted");
    assert_eq!(reclaim_audit_rows(&pool).await, 0);
}

#[tokio::test]
async fn reclaim_clone_target_accepts_a_fresh_clone_id_after_reclaim() {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_reclaim_service_target(&pool, "Failed", 2).await;
    let service = reclaim_service(&pool, FixedArtifactProbe::clean());
    service
        .reclaim_clone_target("vol-990-svc-dst", "admin-990", None)
        .await
        .expect("the reclaim must succeed");

    let materialized = DesiredStateRepository::new(pool.clone())
        .materialize_clone_target(
            &ResourceId::new("vol-990-svc-src").unwrap(),
            &chv_controlplane_store::CloneTargetSpec {
                target_volume_id: ResourceId::new("vol-990-svc-dst").unwrap(),
                operation_id: chv_controlplane_types::domain::OperationId::new("op-990-svc-fresh")
                    .unwrap(),
                placement_node_id: Some(NodeId::new("node-990").unwrap()),
                display_name: "fresh target".into(),
                desired_generation: chv_controlplane_types::domain::Generation::new(9),
                requested_by: Some("admin-990".into()),
                requested_unix_ms: 4000,
            },
            false,
            None,
        )
        .await
        .expect("the reclaimed id must be reusable by a fresh clone operation");
    assert!(materialized.created);
}

// ---------------------------------------------------------------------------
// E07 portable export registry — admin route, validation, and audit subject
// ---------------------------------------------------------------------------

async fn storage_export_request(
    app: &axum::Router,
    method: axum::http::Method,
    path: &str,
    token: Option<&str>,
    body: Option<serde_json::Value>,
) -> (axum::http::StatusCode, serde_json::Value) {
    use tower::ServiceExt;

    let mut builder = axum::http::Request::builder().method(method).uri(path);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    let request = builder
        .body(axum::body::Body::from(
            body.map(|body| body.to_string()).unwrap_or_default(),
        ))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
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

#[tokio::test]
async fn admin_storage_exports_crud_is_admin_only_normalized_and_audited() {
    use axum::http::{Method, StatusCode};

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let app = cp_admin_app(pool.clone());
    let admin = test_admin_token();

    // The registry is admin-only: anonymous callers cannot enumerate it and
    // an authenticated viewer cannot mutate it.
    let (status, _) =
        storage_export_request(&app, Method::GET, "/admin/storage/exports", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = storage_export_request(
        &app,
        Method::POST,
        "/admin/storage/exports",
        Some(&test_token_for_role("viewer")),
        Some(serde_json::json!({
            "export_id": "exp-a",
            "server": "10.0.0.5",
            "export_path": "/export/chv"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM exports")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );

    let create_body = serde_json::json!({
        "export_id": "exp-a",
        "server": "NFS.Example",
        "export_path": "/export/chv/",
        "mount_path": "/mnt/operator-informational",
        "nfs_version": "4.1",
        "options": "rw,hard,proto=tcp",
        "uid": 9001,
        "gid": 9002,
        "overcommit_ratio": 1.5,
        "enabled": true
    });
    let (status, body) = storage_export_request(
        &app,
        Method::POST,
        "/admin/storage/exports",
        Some(&admin),
        Some(create_body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create body: {body}");
    assert_eq!(body["export"]["export_id"], "exp-a");
    assert_eq!(body["export"]["server"], "nfs.example");
    assert_eq!(body["export"]["export_path"], "/export/chv");
    assert_eq!(body["export"]["enabled"], true);

    // The create's evidence is in the transactional outbox with its subject
    // and deterministic 201 pre-stamped; the direct row is only the denied
    // viewer attempt until dispatch.
    let outbox = monitoring_outbox_rows(&pool).await;
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].status, AUDIT_OUTBOX_PENDING);
    let payload = outbox[0].parse_payload().expect("outbox payload");
    assert_eq!(payload.resource_kind.as_deref(), Some("export"));
    assert_eq!(payload.resource_id.as_deref(), Some("exp-a"));
    assert_eq!(payload.outcome, "success");
    assert_eq!(payload.status_code, 201);
    let audit = monitoring_route_audit_rows(&pool, "/admin/storage/exports").await;
    assert_eq!(audit.len(), 1, "only the denied viewer row is direct");
    assert_eq!(audit[0].status_code, 403);

    let (status, body) = storage_export_request(
        &app,
        Method::GET,
        "/admin/storage/exports",
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list body: {body}");
    assert_eq!(body["exports"].as_array().unwrap().len(), 1);
    assert_eq!(body["exports"][0]["export_id"], "exp-a");

    // The canonical identity of an existing export_id is immutable; changing
    // it is refused with 409 and enqueues nothing.
    let (status, body) = storage_export_request(
        &app,
        Method::PUT,
        "/admin/storage/exports/exp-a",
        Some(&admin),
        Some(serde_json::json!({
            "export_id": "exp-a",
            "server": "NAS.Example",
            "export_path": "/srv/nfs/",
            "enabled": false
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "identity change body: {body}");
    assert!(body.to_string().contains("immutable"));
    let (server, export_path): (String, String) =
        sqlx::query_as("SELECT server, export_path FROM exports WHERE export_id = 'exp-a'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(server, "nfs.example");
    assert_eq!(export_path, "/export/chv");
    assert_eq!(monitoring_outbox_rows(&pool).await.len(), 1);

    // Update is a full replace of mutable fields; equivalent canonical
    // spellings retain the identity and normalize back to the same pair.
    let (status, body) = storage_export_request(
        &app,
        Method::PUT,
        "/admin/storage/exports/exp-a",
        Some(&admin),
        Some(serde_json::json!({
            "export_id": "exp-a",
            "server": "NFS.EXAMPLE",
            "export_path": "/export/chv/",
            "mount_path": "/mnt/updated",
            "enabled": false
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "update body: {body}");
    assert_eq!(body["export"]["server"], "nfs.example");
    assert_eq!(body["export"]["export_path"], "/export/chv");
    assert_eq!(body["export"]["enabled"], false);
    let outbox = monitoring_outbox_rows(&pool).await;
    assert_eq!(outbox.len(), 2);
    let payload = outbox[1].parse_payload().expect("replace outbox payload");
    assert_eq!(payload.resource_kind.as_deref(), Some("export"));
    assert_eq!(payload.resource_id.as_deref(), Some("exp-a"));
    assert_eq!(payload.outcome, "success");
    assert_eq!(payload.status_code, 200);

    // Canonical identity is unique regardless of which export_ref carries
    // it; a duplicate is a conflict, not a second alias for the same export.
    let (status, _) = storage_export_request(
        &app,
        Method::POST,
        "/admin/storage/exports",
        Some(&admin),
        Some(serde_json::json!({
            "export_id": "exp-b",
            "server": "nfs.example",
            "export_path": "/export/chv"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(monitoring_outbox_rows(&pool).await.len(), 2);

    // A volume's durable linkage fences both deletion and identity changes.
    seed_node_without_inventory(&pool, "node-a").await;
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, volume_kind, \
         storage_class, export_ref, updated_at) \
         VALUES ('vol-a', 'node-a', 'vol-a', 1, 'data', 'nfs', 'exp-a', \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (status, body) = storage_export_request(
        &app,
        Method::DELETE,
        "/admin/storage/exports/exp-a",
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "delete body: {body}");
    assert!(body.to_string().contains("volume"));
    let (status, body) = storage_export_request(
        &app,
        Method::PUT,
        "/admin/storage/exports/exp-a",
        Some(&admin),
        Some(serde_json::json!({
            "export_id": "exp-a",
            "server": "nas.example",
            "export_path": "/srv/nfs"
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "referenced identity change body: {body}"
    );
    assert_eq!(
        monitoring_outbox_rows(&pool).await.len(),
        2,
        "failed/referenced mutations enqueue nothing"
    );

    // A terminal Succeeded DeleteVolume tombstone is not a live reference:
    // retirement clears the retained row's export_ref and deletes the export
    // in the same transaction. The historical volume row itself stays.
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, \
          operation_type, status, requested_by, desired_generation, \
          requested_at, created_at, updated_at, completed_at) \
         VALUES ('op-del-a', 'op-del-a', 'volume', 'vol-a', \
                 'DeleteVolume', 'Succeeded', 'tester', 9, \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (status, body) = storage_export_request(
        &app,
        Method::DELETE,
        "/admin/storage/exports/exp-a",
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "delete body: {body}");
    assert_eq!(body["deleted"], true);
    let retired: (i64, Option<String>) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-a'), \
                (SELECT export_ref FROM volumes WHERE volume_id = 'vol-a')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        retired,
        (1, None),
        "tombstone-only retirement preserves the historical row and clears its export_ref"
    );
    let outbox = monitoring_outbox_rows(&pool).await;
    assert_eq!(outbox.len(), 3);
    let payload = outbox[2].parse_payload().expect("delete outbox payload");
    assert_eq!(payload.resource_id.as_deref(), Some("exp-a"));
    assert_eq!(payload.outcome, "success");
    assert_eq!(payload.status_code, 200);
    let (status, _) = storage_export_request(
        &app,
        Method::GET,
        "/admin/storage/exports/exp-a",
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Dispatching the adopted rows delivers each mutation's evidence exactly
    // once alongside the direct failed/no-op rows.
    assert_eq!(dispatch_pending_cp_outbox(&pool).await, 3);
    let audit = monitoring_route_audit_rows(&pool, "/admin/storage/exports").await;
    assert_eq!(
        audit.len(),
        3,
        "viewer denial, create success, and duplicate create conflict"
    );
    let created = audit
        .iter()
        .find(|row| row.status_code == 201)
        .expect("successful create audit row");
    assert_eq!(created.resource_kind.as_deref(), Some("export"));
    assert_eq!(created.resource_id.as_deref(), Some("exp-a"));
    let put_rows = monitoring_route_audit_rows(&pool, "/admin/storage/exports/exp-a").await;
    assert_eq!(
        put_rows.iter().filter(|row| row.method == "PUT").count(),
        3,
        "one replace success and two refused identity changes"
    );
    assert_eq!(dispatch_pending_cp_outbox(&pool).await, 0);
}

#[tokio::test]
async fn admin_storage_export_create_audit_failure_rolls_back_export() {
    use axum::http::{Method, StatusCode};

    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();
    let app = cp_admin_app(pool.clone());
    let admin = test_admin_token();
    sqlx::query(
        "CREATE TRIGGER fail_audit_outbox BEFORE INSERT ON audit_outbox \
         BEGIN SELECT RAISE(ABORT, 'audit outbox unavailable'); END",
    )
    .execute(&pool)
    .await
    .unwrap();

    let (status, _) = storage_export_request(
        &app,
        Method::POST,
        "/admin/storage/exports",
        Some(&admin),
        Some(serde_json::json!({
            "export_id": "exp-fail",
            "server": "10.0.0.5",
            "export_path": "/export/chv"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM exports")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0,
        "failed audit enqueue must roll back the export insert"
    );
    assert_eq!(monitoring_outbox_rows(&pool).await.len(), 0);
    let rows = monitoring_route_audit_rows(&pool, "/admin/storage/exports").await;
    assert_eq!(rows.len(), 1, "one direct failed row");
    assert_eq!(rows[0].status_code, 500);
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].resource_kind.as_deref(), Some("export"));
    assert_eq!(rows[0].resource_id.as_deref(), Some("exp-fail"));
}

// ---------------------------------------------------------------------------
// E07 BLOCKER 3/4: linked export accept-time resolution and placement vs
// cleanup semantics at the lifecycle boundary.
// ---------------------------------------------------------------------------

async fn seed_lifecycle_linked_nfs(
    pool: &StorePool,
    node_id: &str,
    vm_id: &str,
    volume_id: &str,
    export_id: &str,
    attached_vm: Option<&str>,
) {
    seed_node_with_storage_classes(pool, node_id, &["nfs"]).await;
    NfsMountRepository::new(pool.clone())
        .upsert(&NfsMountInput {
            node_id: NodeId::new(node_id).unwrap(),
            mount_path: "/mnt/node-specific".into(),
            export_source: "10.0.0.5:/export/chv".into(),
            fsid: "00000000000000aa".into(),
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
    StorageExportRepository::new(pool.clone())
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
            enabled: true,
        })
        .await
        .expect("register linked export");
    seed_vm_authoritative_node(pool, vm_id, Some(node_id), Some(node_id)).await;
    seed_volume_with_class(pool, volume_id, Some(node_id), Some("nfs")).await;
    sqlx::query(
        "UPDATE volumes SET export_ref = ?, image_type = 'raw', migratable = 1 \
         WHERE volume_id = ?",
    )
    .bind(export_id)
    .bind(volume_id)
    .execute(pool)
    .await
    .expect("link volume export");
    sqlx::query(
        "UPDATE volume_desired_state SET attached_vm_id = ?, \
         desired_status = CASE WHEN ? IS NULL THEN 'Pending' ELSE 'Attached' END \
         WHERE volume_id = ?",
    )
    .bind(attached_vm)
    .bind(attached_vm)
    .bind(volume_id)
    .execute(pool)
    .await
    .expect("seed attachment shape");
}

fn assert_lifecycle_linked_refusal(
    result: Result<proto::AckResponse, ControlPlaneServiceError>,
    expected_status: u16,
    expected_code: &str,
) {
    match result {
        Err(ControlPlaneServiceError::ClusterApi {
            status,
            code,
            message,
        }) => {
            assert_eq!(status, expected_status, "message: {message}");
            assert_eq!(code, expected_code, "message: {message}");
            assert!(
                message.contains(expected_code),
                "the wire message must carry the greppable code: {message}"
            );
        }
        Err(ControlPlaneServiceError::Internal(message)) => {
            assert_eq!(expected_status, 500);
            assert!(
                message.contains(expected_code),
                "expected {expected_code} in internal error: {message}"
            );
        }
        other => panic!("expected status {expected_status} code {expected_code}, got {other:?}"),
    }
}

#[tokio::test]
async fn lifecycle_attach_linked_export_accepts_resolved_identity() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_lifecycle_linked_nfs(
        &pool,
        "node-life-att",
        "vm-life-att",
        "vol-life-att",
        "exp-life-att",
        None,
    )
    .await;

    let ack = service
        .attach_volume(
            dp4_attach_request("node-life-att", "vol-life-att", "vm-life-att"),
            None,
        )
        .await
        .expect("linked attach with fresh matching facts must be accepted");
    assert_eq!(ack.result.expect("ack result").status, "OK");
    let (ops, attached): (i64, Option<String>) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM operations WHERE operation_type = 'AttachVolume'), \
                (SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-life-att')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(ops, 1);
    assert_eq!(attached.as_deref(), Some("vm-life-att"));
}

#[tokio::test]
async fn lifecycle_attach_linked_export_refuses_exact_mappings_before_accept() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_lifecycle_linked_nfs(
        &pool,
        "node-life-att-refuse",
        "vm-life-att-refuse",
        "vol-life-att-refuse",
        "exp-life-att-refuse",
        None,
    )
    .await;
    let attach = || async {
        service
            .attach_volume(
                dp4_attach_request(
                    "node-life-att-refuse",
                    "vol-life-att-refuse",
                    "vm-life-att-refuse",
                ),
                None,
            )
            .await
    };
    let no_writes = || async {
        let ops: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            ops, 0,
            "a refused linked attach must not journal an operation"
        );
        let attached: Option<String> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_desired_state \
             WHERE volume_id = 'vol-life-att-refuse'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            attached, None,
            "a refused linked attach must not write intent"
        );
    };

    sqlx::query(
        "UPDATE volumes SET export_ref = 'exp-missing' WHERE volume_id = 'vol-life-att-refuse'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_lifecycle_linked_refusal(attach().await, 400, "NFS_EXPORT_UNKNOWN");
    no_writes().await;
    sqlx::query(
        "UPDATE volumes SET export_ref = 'exp-life-att-refuse' \
         WHERE volume_id = 'vol-life-att-refuse'",
    )
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query("UPDATE exports SET enabled = 0 WHERE export_id = 'exp-life-att-refuse'")
        .execute(&pool)
        .await
        .unwrap();
    assert_lifecycle_linked_refusal(attach().await, 400, "NFS_EXPORT_DISABLED");
    no_writes().await;
    sqlx::query("UPDATE exports SET enabled = 1 WHERE export_id = 'exp-life-att-refuse'")
        .execute(&pool)
        .await
        .unwrap();

    sqlx::query(
        "INSERT INTO exports (export_id, server, export_path, enabled) \
         VALUES ('exp-life-twin', '10.0.0.5', '/export/chv/', 1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_lifecycle_linked_refusal(attach().await, 409, "NFS_EXPORT_IDENTITY_MISMATCH");
    no_writes().await;
    sqlx::query("DELETE FROM exports WHERE export_id = 'exp-life-twin'")
        .execute(&pool)
        .await
        .unwrap();

    seed_node_with_storage_classes(&pool, "node-life-att-peer", &["nfs"]).await;
    NfsMountRepository::new(pool.clone())
        .upsert(&NfsMountInput {
            node_id: NodeId::new("node-life-att-peer").unwrap(),
            mount_path: "/mnt/peer".into(),
            export_source: "10.0.0.5:/export/chv".into(),
            fsid: "00000000000000bb".into(),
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
    assert_lifecycle_linked_refusal(attach().await, 403, "NFS_UID_MISMATCH");
    no_writes().await;
    sqlx::query("DELETE FROM node_nfs_mounts WHERE node_id = 'node-life-att-peer'")
        .execute(&pool)
        .await
        .unwrap();

    sqlx::query(
        "UPDATE node_nfs_mounts SET validated_unix_ms = 1 WHERE node_id = 'node-life-att-refuse'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_lifecycle_linked_refusal(attach().await, 503, "NFS_FACTS_STALE");
    no_writes().await;
    sqlx::query(
        "UPDATE node_nfs_mounts SET validated_unix_ms = ? WHERE node_id = 'node-life-att-refuse'",
    )
    .bind(chv_common::now_unix_ms())
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "UPDATE node_nfs_mounts SET export_source = '10.0.0.9:/export/other' \
         WHERE node_id = 'node-life-att-refuse'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_lifecycle_linked_refusal(attach().await, 503, "NFS_EXPORT_UNMOUNTED");
    no_writes().await;

    sqlx::query("DROP TABLE exports")
        .execute(&pool)
        .await
        .unwrap();
    assert_lifecycle_linked_refusal(attach().await, 500, "failed to resolve export_ref");
    no_writes().await;
}

#[tokio::test]
async fn lifecycle_detach_linked_export_cleanup_allows_disabled() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_lifecycle_linked_nfs(
        &pool,
        "node-life-det",
        "vm-life-det",
        "vol-life-det",
        "exp-life-det",
        Some("vm-life-det"),
    )
    .await;
    sqlx::query("UPDATE exports SET enabled = 0 WHERE export_id = 'exp-life-det'")
        .execute(&pool)
        .await
        .unwrap();

    let ack = service
        .detach_volume(
            dp4_detach_request("node-life-det", "vol-life-det", "vm-life-det"),
            None,
        )
        .await
        .expect("cleanup detach must allow a disabled linked export with matching identity");
    assert_eq!(ack.result.expect("ack result").status, "OK");
    let (ops, attached): (i64, Option<String>) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM operations WHERE operation_type = 'DetachVolume'), \
                (SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-life-det')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(ops, 1);
    assert_eq!(attached, None);
}

#[tokio::test]
async fn lifecycle_detach_linked_export_refuses_exact_mappings_before_accept() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_lifecycle_linked_nfs(
        &pool,
        "node-life-det-refuse",
        "vm-life-det-refuse",
        "vol-life-det-refuse",
        "exp-life-det-refuse",
        Some("vm-life-det-refuse"),
    )
    .await;
    let detach = || async {
        service
            .detach_volume(
                dp4_detach_request(
                    "node-life-det-refuse",
                    "vol-life-det-refuse",
                    "vm-life-det-refuse",
                ),
                None,
            )
            .await
    };
    let no_writes = || async {
        let ops: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            ops, 0,
            "a refused linked detach must not journal an operation"
        );
        let attached: Option<String> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_desired_state \
             WHERE volume_id = 'vol-life-det-refuse'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            attached.as_deref(),
            Some("vm-life-det-refuse"),
            "a refused linked detach must preserve the attachment"
        );
    };

    sqlx::query(
        "UPDATE volumes SET export_ref = 'exp-missing' WHERE volume_id = 'vol-life-det-refuse'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_lifecycle_linked_refusal(detach().await, 400, "NFS_EXPORT_UNKNOWN");
    no_writes().await;
    sqlx::query(
        "UPDATE volumes SET export_ref = 'exp-life-det-refuse' \
         WHERE volume_id = 'vol-life-det-refuse'",
    )
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO exports (export_id, server, export_path, enabled) \
         VALUES ('exp-life-det-twin', '10.0.0.5', '/export/chv/', 0)",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_lifecycle_linked_refusal(detach().await, 409, "NFS_EXPORT_IDENTITY_MISMATCH");
    no_writes().await;
    sqlx::query("DELETE FROM exports WHERE export_id = 'exp-life-det-twin'")
        .execute(&pool)
        .await
        .unwrap();

    seed_node_with_storage_classes(&pool, "node-life-det-peer", &["nfs"]).await;
    NfsMountRepository::new(pool.clone())
        .upsert(&NfsMountInput {
            node_id: NodeId::new("node-life-det-peer").unwrap(),
            mount_path: "/mnt/peer".into(),
            export_source: "10.0.0.5:/export/chv".into(),
            fsid: "00000000000000cc".into(),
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
    assert_lifecycle_linked_refusal(detach().await, 403, "NFS_UID_MISMATCH");
    no_writes().await;
    sqlx::query("DELETE FROM node_nfs_mounts WHERE node_id = 'node-life-det-peer'")
        .execute(&pool)
        .await
        .unwrap();

    sqlx::query(
        "UPDATE node_nfs_mounts SET validated_unix_ms = 1 WHERE node_id = 'node-life-det-refuse'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_lifecycle_linked_refusal(detach().await, 503, "NFS_FACTS_STALE");
    no_writes().await;
    sqlx::query(
        "UPDATE node_nfs_mounts SET validated_unix_ms = ? WHERE node_id = 'node-life-det-refuse'",
    )
    .bind(chv_common::now_unix_ms())
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "UPDATE node_nfs_mounts SET export_source = '10.0.0.9:/export/other' \
         WHERE node_id = 'node-life-det-refuse'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_lifecycle_linked_refusal(detach().await, 503, "NFS_EXPORT_UNMOUNTED");
    no_writes().await;

    sqlx::query("DROP TABLE exports")
        .execute(&pool)
        .await
        .unwrap();
    assert_lifecycle_linked_refusal(detach().await, 500, "failed to resolve export_ref");
    no_writes().await;
}

#[tokio::test]
async fn lifecycle_start_vm_linked_export_requires_placement() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_lifecycle_linked_nfs(
        &pool,
        "node-life-start",
        "vm-life-start",
        "vol-life-start",
        "exp-life-start",
        Some("vm-life-start"),
    )
    .await;
    sqlx::query("UPDATE exports SET enabled = 0 WHERE export_id = 'exp-life-start'")
        .execute(&pool)
        .await
        .unwrap();

    let request = |version: &str| proto::StartVmRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "".into(),
            requested_by: "test-user".into(),
            target_node_id: "node-life-start".into(),
            desired_state_version: version.into(),
            request_unix_ms: 1000,
        }),
        node_id: "node-life-start".into(),
        vm_id: "vm-life-start".into(),
    };

    assert_lifecycle_linked_refusal(
        service.start_vm(request("2"), None).await,
        400,
        "NFS_EXPORT_DISABLED",
    );
    let ops: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(ops, 0, "refused start must not journal an operation");

    sqlx::query("UPDATE exports SET enabled = 1 WHERE export_id = 'exp-life-start'")
        .execute(&pool)
        .await
        .unwrap();
    let ack = service
        .start_vm(request("2"), None)
        .await
        .expect("enabled linked export must allow placement start");
    assert_eq!(ack.result.expect("ack result").status, "OK");
    let ops: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE operation_type = 'StartVm'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(ops, 1);
}

// ---------------------------------------------------------------------------
// Row 16: Core-managed standalone volume resize lifecycle tests
// ---------------------------------------------------------------------------

async fn seed_core_resize_volume(
    pool: &StorePool,
    node_id: &str,
    mode: Option<&str>,
    volume_id: &str,
) {
    seed_node_with_authority_mode(pool, node_id, mode).await;
    seed_volume_on_node(pool, volume_id, node_id).await;
    sqlx::query(
        "UPDATE volumes SET capacity_bytes = 1024, volume_kind = 'data', \
         storage_class = 'local', owner_id = 'owner-core', image_type = 'raw', \
         migratable = 1, export_ref = NULL WHERE volume_id = ?",
    )
    .bind(volume_id)
    .execute(pool)
    .await
    .unwrap();
}

fn core_resize_request(
    node_id: &str,
    volume_id: &str,
    operation_id: &str,
    desired_state_version: &str,
    new_size_bytes: u64,
    expected_generation: u64,
) -> proto::ResizeVolumeRequest {
    proto::ResizeVolumeRequest {
        meta: Some(proto::RequestMeta {
            operation_id: operation_id.into(),
            requested_by: "test-user".into(),
            target_node_id: node_id.into(),
            desired_state_version: desired_state_version.into(),
            request_unix_ms: 1000,
        }),
        node_id: node_id.into(),
        volume_id: volume_id.into(),
        new_size_bytes,
        expected_generation,
        backend_class: "local".into(),
        volume_spec_json: br#"{"image_type":"raw","migratable":true}"#.to_vec(),
        owner_id: "owner-core".into(),
        volume_kind: "data".into(),
        current_size_bytes: 1024,
    }
}

async fn assert_core_resize_refused_without_side_effects(
    service: &crate::lifecycle::LifecycleServiceImplementation,
    pool: &StorePool,
    request: proto::ResizeVolumeRequest,
    volume_id: &str,
    context: &str,
    expected_variant: &str,
    expected_needle: &str,
) {
    let before: (Option<i64>, Option<String>, i64) = sqlx::query_as(
        "SELECT resize_to_bytes, resize_operation_id, desired_generation \
         FROM volume_desired_state WHERE volume_id = ?",
    )
    .bind(volume_id)
    .fetch_one(pool)
    .await
    .unwrap();
    let capacity_before: i64 =
        sqlx::query_scalar("SELECT capacity_bytes FROM volumes WHERE volume_id = ?")
            .bind(volume_id)
            .fetch_one(pool)
            .await
            .unwrap();
    let error = service
        .resize_volume(request, None)
        .await
        .expect_err(context);
    let rendered = error.to_string();
    let variant_matches = match expected_variant {
        "InvalidArgument" => matches!(error, ControlPlaneServiceError::InvalidArgument(_)),
        "FailedPrecondition" => {
            matches!(error, ControlPlaneServiceError::FailedPrecondition(_))
        }
        "Conflict" => matches!(error, ControlPlaneServiceError::Conflict(_)),
        "NotFound" => matches!(error, ControlPlaneServiceError::NotFound(_)),
        other => panic!("unknown expected variant {other}"),
    };
    assert!(
        variant_matches,
        "{context}: expected {expected_variant}, got {error:?}"
    );
    assert!(
        rendered.contains(expected_needle),
        "{context}: expected message to contain {expected_needle:?}, got {rendered:?}"
    );
    let ops: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(ops, 0, "{context}: refusal must journal no operation");
    let after: (Option<i64>, Option<String>, i64) = sqlx::query_as(
        "SELECT resize_to_bytes, resize_operation_id, desired_generation \
         FROM volume_desired_state WHERE volume_id = ?",
    )
    .bind(volume_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(before, after, "{context}: refusal must not write intent");
    let capacity: i64 =
        sqlx::query_scalar("SELECT capacity_bytes FROM volumes WHERE volume_id = ?")
            .bind(volume_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(
        capacity, capacity_before,
        "{context}: refusal must not change capacity"
    );
}

#[tokio::test]
async fn core_resize_volume_accepts_qualified_detached_local_and_replays() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_core_resize_volume(&pool, "node-core-r", Some("core-managed"), "vol-core-r").await;

    let request = core_resize_request(
        "node-core-r",
        "vol-core-r",
        "req-core-resize-accept",
        "auto",
        2048,
        1,
    );
    let ack = service
        .resize_volume(request.clone(), None)
        .await
        .expect("qualified Core resize must accept");
    let operation_id = ack.result.expect("ack result").operation_id;
    assert_eq!(
        operation_id,
        operation_id_for_request_key(&pool, "req-core-resize-accept").await
    );

    let (operation_type, expected_generation, correlation_id, status, key, desired_generation): (
        String,
        Option<i64>,
        Option<String>,
        String,
        String,
        Option<i64>,
    ) = sqlx::query_as(
        "SELECT operation_type, expected_generation, correlation_id, status, idempotency_key, \
                desired_generation FROM operations WHERE operation_id = ?",
    )
    .bind(&operation_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(operation_type, "ResizeVolume");
    assert_eq!(expected_generation, Some(1));
    assert_eq!(
        correlation_id.as_deref(),
        Some("size=2048;volume-resize-authority=core-managed")
    );
    assert_eq!(status, "Accepted");
    assert_eq!(key, "request:req-core-resize-accept");
    let recorded_desired = desired_generation.expect("positive operation generation");
    assert!(
        recorded_desired > 1,
        "auto generation must reserve a fresh generation, got {recorded_desired}"
    );

    let (resize_to_bytes, resize_operation_id, vds_generation): (Option<i64>, Option<String>, i64) =
        sqlx::query_as(
            "SELECT resize_to_bytes, resize_operation_id, desired_generation \
             FROM volume_desired_state WHERE volume_id = 'vol-core-r'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(resize_to_bytes, Some(2048));
    assert_eq!(resize_operation_id.as_deref(), Some(operation_id.as_str()));
    assert_eq!(vds_generation, recorded_desired);
    let capacity: i64 =
        sqlx::query_scalar("SELECT capacity_bytes FROM volumes WHERE volume_id = 'vol-core-r'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(capacity, 1024, "accept must not apply capacity");

    // Same fixed request key + exact body replays without allocating a
    // second operation or rewriting the marker generation.
    let replay_ack = service
        .resize_volume(request.clone(), None)
        .await
        .expect("idempotent Core replay must accept");
    assert_eq!(
        replay_ack.result.expect("ack result").operation_id,
        operation_id
    );
    let op_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(op_count, 1, "replay must not journal a second operation");
    let (replay_resize, replay_owner, replay_generation): (Option<i64>, Option<String>, i64) =
        sqlx::query_as(
            "SELECT resize_to_bytes, resize_operation_id, desired_generation \
             FROM volume_desired_state WHERE volume_id = 'vol-core-r'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(replay_resize, Some(2048));
    assert_eq!(replay_owner.as_deref(), Some(operation_id.as_str()));
    assert_eq!(replay_generation, recorded_desired);

    // Changed payload on the same key conflicts before any write.
    let mut changed_size = request.clone();
    changed_size.new_size_bytes = 4096;
    assert_replay_conflict(
        service.resize_volume(changed_size, None).await,
        "changed-size Core replay",
        &["2048", "4096"],
    );
    let mut changed_generation = request.clone();
    changed_generation.expected_generation = 2;
    assert_replay_conflict(
        service.resize_volume(changed_generation, None).await,
        "changed-expected-generation Core replay",
        &["expected_generation"],
    );
    let op_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(op_count, 1, "refused replays must not journal operations");
    let (resize_after, owner_after, generation_after): (Option<i64>, Option<String>, i64) =
        sqlx::query_as(
            "SELECT resize_to_bytes, resize_operation_id, desired_generation \
             FROM volume_desired_state WHERE volume_id = 'vol-core-r'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(resize_after, Some(2048));
    assert_eq!(owner_after.as_deref(), Some(operation_id.as_str()));
    assert_eq!(generation_after, recorded_desired);
}

#[tokio::test]
async fn core_resize_volume_natural_replay_and_competing_resize_conflict() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_core_resize_volume(&pool, "node-core-n", Some("core-managed"), "vol-core-n").await;

    let first = core_resize_request("node-core-n", "vol-core-n", "", "auto", 2048, 1);
    let ack = service
        .resize_volume(first.clone(), None)
        .await
        .expect("first natural Core resize");
    let operation_id = ack.result.expect("ack result").operation_id;

    let replay = service
        .resize_volume(first, None)
        .await
        .expect("natural replay by (volume, size, expected generation)");
    assert_eq!(
        replay.result.expect("ack result").operation_id,
        operation_id
    );
    let op_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE operation_type = 'ResizeVolume'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(op_count, 1, "natural replay must reuse the journal row");

    // A second resize with the current generation is refused because the
    // volume already has a pending marker owned by the first operation.
    let current_generation: i64 = sqlx::query_scalar(
        "SELECT desired_generation FROM volume_desired_state WHERE volume_id = 'vol-core-n'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let competing = core_resize_request(
        "node-core-n",
        "vol-core-n",
        "",
        "auto",
        4096,
        current_generation as u64,
    );
    let error = service
        .resize_volume(competing, None)
        .await
        .expect_err("competing resize while marker pending must conflict");
    assert!(
        matches!(error, ControlPlaneServiceError::Conflict(_)),
        "expected Conflict, got {error:?}"
    );
    assert!(
        error.to_string().contains("in-flight resize operation"),
        "unexpected conflict message: {error:?}"
    );
    let op_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        op_count, 1,
        "competing resize must not journal an operation"
    );
    let (resize_to_bytes, owner): (Option<i64>, Option<String>) = sqlx::query_as(
        "SELECT resize_to_bytes, resize_operation_id \
         FROM volume_desired_state WHERE volume_id = 'vol-core-n'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(resize_to_bytes, Some(2048));
    assert_eq!(owner.as_deref(), Some(operation_id.as_str()));
}

#[tokio::test]
async fn core_resize_volume_requires_positive_matching_expected_generation() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_core_resize_volume(&pool, "node-core-g", Some("core-managed"), "vol-core-g").await;

    let zero = core_resize_request("node-core-g", "vol-core-g", "req-g0", "auto", 2048, 0);
    assert_core_resize_refused_without_side_effects(
        &service,
        &pool,
        zero,
        "vol-core-g",
        "zero expected_generation",
        "InvalidArgument",
        "expected_generation",
    )
    .await;

    let stale = core_resize_request("node-core-g", "vol-core-g", "req-g2", "auto", 2048, 2);
    assert_core_resize_refused_without_side_effects(
        &service,
        &pool,
        stale,
        "vol-core-g",
        "stale expected_generation",
        "Conflict",
        "does not match volume vol-core-g current generation 1",
    )
    .await;
}

#[tokio::test]
async fn core_resize_volume_authority_fails_closed_on_unknown_and_core_native() {
    for (idx, mode) in [Some("unknown-mode"), Some("core-native")]
        .into_iter()
        .enumerate()
    {
        let (service, pool) = snapshot_family_test_service().await;
        let node = format!("node-core-badm{idx}");
        let volume = format!("vol-core-badm{idx}");
        seed_core_resize_volume(&pool, &node, mode, &volume).await;
        let request = core_resize_request(&node, &volume, "req-badmode", "auto", 2048, 1);
        assert_core_resize_refused_without_side_effects(
            &service,
            &pool,
            request,
            &volume,
            &format!("mode {mode:?}"),
            "FailedPrecondition",
            "requires 'legacy' or 'core-managed'",
        )
        .await;
    }
}

#[tokio::test]
async fn core_resize_volume_null_authority_uses_legacy_path() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_core_resize_volume(&pool, "node-core-null", None, "vol-core-null").await;
    let mut request = core_resize_request(
        "node-core-null",
        "vol-core-null",
        "req-null",
        "auto",
        2048,
        0,
    );
    request.backend_class.clear();
    request.volume_spec_json.clear();
    request.owner_id.clear();
    request.volume_kind.clear();
    request.current_size_bytes = 0;
    service
        .resize_volume(request, None)
        .await
        .expect("NULL authority keeps the fail-open legacy resize path");
    let (correlation, expected, owner): (Option<String>, Option<i64>, Option<String>) =
        sqlx::query_as(
            "SELECT o.correlation_id, o.expected_generation, vds.resize_operation_id \
             FROM operations o JOIN volume_desired_state vds ON vds.volume_id = o.resource_id \
             WHERE o.operation_type = 'ResizeVolume' AND o.resource_id = 'vol-core-null'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(correlation.as_deref(), Some("size=2048"));
    assert_eq!(expected, None);
    assert_eq!(owner, None);
}

#[tokio::test]
async fn core_resize_volume_refuses_core_to_legacy_replay_and_downgrade() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_core_resize_volume(
        &pool,
        "node-core-down",
        Some("core-managed"),
        "vol-core-down",
    )
    .await;

    let request = core_resize_request(
        "node-core-down",
        "vol-core-down",
        "req-core-down",
        "auto",
        2048,
        1,
    );
    service
        .resize_volume(request.clone(), None)
        .await
        .expect("Core accept");
    sqlx::query("UPDATE node_inventory SET authority_mode = 'legacy' WHERE node_id = ?")
        .bind("node-core-down")
        .execute(&pool)
        .await
        .unwrap();

    let error = service
        .resize_volume(request, None)
        .await
        .expect_err("Core replay after downgrade to legacy must refuse");
    assert!(
        matches!(error, ControlPlaneServiceError::Conflict(_)),
        "expected Conflict, got {error:?}"
    );
    let rendered = error.to_string();
    assert!(
        rendered.contains("Core-managed") && rendered.contains("legacy"),
        "unexpected downgrade refusal: {rendered}"
    );
    let op_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        op_count, 1,
        "downgrade replay must not journal an operation"
    );
    let (resize_to_bytes, owner): (Option<i64>, Option<String>) = sqlx::query_as(
        "SELECT resize_to_bytes, resize_operation_id \
         FROM volume_desired_state WHERE volume_id = 'vol-core-down'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(resize_to_bytes, Some(2048));
    assert!(owner.is_some());
}

#[tokio::test]
async fn core_resize_volume_refuses_legacy_to_core_replay_after_upgrade() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_core_resize_volume(&pool, "node-leg-up", Some("legacy"), "vol-leg-up").await;
    // Legacy accepts even an attached/non-local shape.
    sqlx::query("UPDATE volumes SET storage_class = 'lvm' WHERE volume_id = 'vol-leg-up'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-leg-up', 'vm-leg-up')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE volume_desired_state SET attached_vm_id = 'vm-leg-up' \
         WHERE volume_id = 'vol-leg-up'",
    )
    .execute(&pool)
    .await
    .unwrap();

    let mut legacy =
        core_resize_request("node-leg-up", "vol-leg-up", "req-leg-up", "auto", 2048, 0);
    legacy.backend_class.clear();
    legacy.volume_spec_json.clear();
    legacy.owner_id.clear();
    legacy.volume_kind.clear();
    legacy.current_size_bytes = 0;
    service
        .resize_volume(legacy, None)
        .await
        .expect("legacy attached/non-local resize must still accept");

    let (correlation, expected): (Option<String>, Option<i64>) = sqlx::query_as(
        "SELECT correlation_id, expected_generation FROM operations \
         WHERE operation_type = 'ResizeVolume'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(correlation.as_deref(), Some("size=2048"));
    assert_eq!(expected, None, "legacy rows keep NULL expected_generation");

    sqlx::query("UPDATE node_inventory SET authority_mode = 'core-managed' WHERE node_id = ?")
        .bind("node-leg-up")
        .execute(&pool)
        .await
        .unwrap();
    let core_request =
        core_resize_request("node-leg-up", "vol-leg-up", "req-leg-up", "auto", 2048, 1);
    assert_replay_conflict(
        service.resize_volume(core_request, None).await,
        "legacy operation replayed as Core",
        &["Core-managed", "marker"],
    );
    let op_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(op_count, 1, "upgrade replay must not journal an operation");
    let (resize_to_bytes, owner): (Option<i64>, Option<String>) = sqlx::query_as(
        "SELECT resize_to_bytes, resize_operation_id \
         FROM volume_desired_state WHERE volume_id = 'vol-leg-up'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(resize_to_bytes, Some(2048), "legacy marker is untouched");
    assert_eq!(owner, None, "legacy marker keeps NULL owner");
}

#[tokio::test]
async fn core_resize_volume_qualification_refuses_unqualified_without_side_effects() {
    struct Case {
        name: &'static str,
        setup_sql: &'static str,
        extra_setup: Option<&'static str>,
        new_size: u64,
        expected_variant: &'static str,
        needle: &'static str,
    }
    let cases = [
        Case {
            name: "attached volume",
            setup_sql: "UPDATE volume_desired_state SET attached_vm_id = 'vm-core-q' \
                        WHERE volume_id = 'vol-core-q'",
            extra_setup: Some("INSERT INTO vms (vm_id, display_name) VALUES ('vm-core-q', 'vm')"),
            new_size: 2048,
            expected_variant: "InvalidArgument",
            needle: "requires a detached volume",
        },
        Case {
            name: "lvm class",
            setup_sql: "UPDATE volumes SET storage_class = 'lvm' WHERE volume_id = 'vol-core-q'",
            extra_setup: None,
            new_size: 2048,
            expected_variant: "InvalidArgument",
            needle: "only qualifies backend class 'local'",
        },
        Case {
            name: "ceph class",
            setup_sql: "UPDATE volumes SET storage_class = 'ceph' WHERE volume_id = 'vol-core-q'",
            extra_setup: None,
            new_size: 2048,
            expected_variant: "InvalidArgument",
            needle: "only qualifies backend class 'local'",
        },
        Case {
            name: "iscsi class",
            setup_sql: "UPDATE volumes SET storage_class = 'iscsi' WHERE volume_id = 'vol-core-q'",
            extra_setup: None,
            new_size: 2048,
            expected_variant: "InvalidArgument",
            needle: "only qualifies backend class 'local'",
        },
        Case {
            name: "nfs class",
            setup_sql: "UPDATE volumes SET storage_class = 'nfs' WHERE volume_id = 'vol-core-q'",
            extra_setup: None,
            new_size: 2048,
            expected_variant: "InvalidArgument",
            needle: "only qualifies backend class 'local'",
        },
        Case {
            name: "export linked",
            setup_sql: "UPDATE volumes SET export_ref = 'exp-core-q' \
                        WHERE volume_id = 'vol-core-q'",
            extra_setup: None,
            new_size: 2048,
            expected_variant: "InvalidArgument",
            needle: "carries durable export provenance",
        },
        Case {
            name: "qcow2 image",
            setup_sql: "UPDATE volumes SET image_type = 'qcow2' WHERE volume_id = 'vol-core-q'",
            extra_setup: None,
            new_size: 2048,
            expected_variant: "InvalidArgument",
            needle: "only qualifies image_type 'raw'",
        },
        Case {
            name: "unknown image",
            setup_sql: "UPDATE volumes SET image_type = 'vmdk' WHERE volume_id = 'vol-core-q'",
            extra_setup: None,
            new_size: 2048,
            expected_variant: "InvalidArgument",
            needle: "invalid durable image_type",
        },
        Case {
            name: "boot kind",
            setup_sql: "UPDATE volumes SET volume_kind = 'boot' WHERE volume_id = 'vol-core-q'",
            extra_setup: None,
            new_size: 2048,
            expected_variant: "InvalidArgument",
            needle: "standalone volume_kind 'data'",
        },
        Case {
            name: "missing kind",
            setup_sql: "UPDATE volumes SET volume_kind = NULL WHERE volume_id = 'vol-core-q'",
            extra_setup: None,
            new_size: 2048,
            expected_variant: "InvalidArgument",
            needle: "standalone volume_kind 'data'",
        },
        Case {
            name: "null owner",
            setup_sql: "UPDATE volumes SET owner_id = NULL WHERE volume_id = 'vol-core-q'",
            extra_setup: None,
            new_size: 2048,
            expected_variant: "FailedPrecondition",
            needle: "no safe durable owner provenance",
        },
        Case {
            name: "unsafe owner",
            setup_sql: "UPDATE volumes SET owner_id = 'bad owner!' WHERE volume_id = 'vol-core-q'",
            extra_setup: None,
            new_size: 2048,
            expected_variant: "FailedPrecondition",
            needle: "no safe durable owner provenance",
        },
        Case {
            name: "zero capacity",
            setup_sql: "UPDATE volumes SET capacity_bytes = 0 WHERE volume_id = 'vol-core-q'",
            extra_setup: None,
            new_size: 2048,
            expected_variant: "InvalidArgument",
            needle: "current_size_bytes 0 must be between 1",
        },
        Case {
            name: "oversized capacity",
            setup_sql: "UPDATE volumes SET capacity_bytes = 1125899906842625 \
                        WHERE volume_id = 'vol-core-q'",
            extra_setup: None,
            new_size: 2048,
            expected_variant: "InvalidArgument",
            needle: "current_size_bytes 1125899906842625 must be between 1",
        },
        Case {
            name: "equal size",
            setup_sql: "SELECT 1",
            extra_setup: None,
            new_size: 1024,
            expected_variant: "InvalidArgument",
            needle: "growth-only",
        },
        Case {
            name: "shrink",
            setup_sql: "SELECT 1",
            extra_setup: None,
            new_size: 512,
            expected_variant: "InvalidArgument",
            needle: "growth-only",
        },
        Case {
            name: "zero new size",
            setup_sql: "SELECT 1",
            extra_setup: None,
            new_size: 0,
            expected_variant: "InvalidArgument",
            needle: "must be between 1 and",
        },
        Case {
            name: "oversized new size",
            setup_sql: "SELECT 1",
            extra_setup: None,
            new_size: 1_125_899_906_842_625,
            expected_variant: "InvalidArgument",
            needle: "must be between 1 and",
        },
    ];
    for case in cases {
        let (service, pool) = snapshot_family_test_service().await;
        seed_core_resize_volume(&pool, "node-core-q", Some("core-managed"), "vol-core-q").await;
        if let Some(extra) = case.extra_setup {
            sqlx::query(extra).execute(&pool).await.unwrap();
        }
        sqlx::query(case.setup_sql).execute(&pool).await.unwrap();
        let request = core_resize_request(
            "node-core-q",
            "vol-core-q",
            "req-core-q",
            "auto",
            case.new_size,
            1,
        );
        assert_core_resize_refused_without_side_effects(
            &service,
            &pool,
            request,
            "vol-core-q",
            case.name,
            case.expected_variant,
            case.needle,
        )
        .await;
    }
}

#[tokio::test]
async fn core_resize_volume_refuses_unsafe_volume_id() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_core_resize_volume(&pool, "node-core-id", Some("core-managed"), "vol bad id").await;
    let request = core_resize_request("node-core-id", "vol bad id", "req-core-id", "auto", 2048, 1);
    assert_core_resize_refused_without_side_effects(
        &service,
        &pool,
        request,
        "vol bad id",
        "unsafe volume id",
        "InvalidArgument",
        "safe volume id",
    )
    .await;
}

#[tokio::test]
async fn core_resize_volume_refuses_request_row_contradictions_and_nfs_spec() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_core_resize_volume(&pool, "node-core-c", Some("core-managed"), "vol-core-c").await;

    let base = core_resize_request("node-core-c", "vol-core-c", "req-core-c", "auto", 2048, 1);
    let mut cases: Vec<(&str, proto::ResizeVolumeRequest, &str)> = Vec::new();
    let mut backend = base.clone();
    backend.backend_class = "lvm".into();
    cases.push((
        "backend mismatch",
        backend,
        "does not match durable class 'local'",
    ));
    let mut owner = base.clone();
    owner.owner_id = "owner-other".into();
    cases.push((
        "owner mismatch",
        owner,
        "does not match durable owner provenance",
    ));
    let mut kind = base.clone();
    kind.volume_kind = "boot".into();
    cases.push(("kind mismatch", kind, "does not match durable 'data'"));
    let mut current = base.clone();
    current.current_size_bytes = 2048;
    cases.push((
        "current size mismatch",
        current,
        "does not match durable capacity_bytes",
    ));
    let mut qcow2 = base.clone();
    qcow2.volume_spec_json = br#"{"image_type":"qcow2"}"#.to_vec();
    cases.push((
        "spec qcow2",
        qcow2,
        "does not match durable image_type 'raw'",
    ));
    let mut migratable = base.clone();
    migratable.volume_spec_json = br#"{"migratable":false}"#.to_vec();
    cases.push(("spec migratable", migratable, "does not match durable true"));
    let mut unknown = base.clone();
    unknown.volume_spec_json = br#"{"backend_class":"local"}"#.to_vec();
    cases.push((
        "spec unknown key",
        unknown,
        "does not accept spec field 'backend_class'",
    ));
    let mut nfs = base.clone();
    nfs.volume_spec_json = br#"{"nfs":{"mount_path":"/mnt/x","fsid":"1"}}"#.to_vec();
    cases.push(("spec nfs", nfs, "refuses NFS/export spec field 'nfs'"));
    let mut mount = base.clone();
    mount.volume_spec_json = br#"{"mount_path":"/mnt/x"}"#.to_vec();
    cases.push((
        "spec mount_path",
        mount,
        "refuses NFS/export spec field 'mount_path'",
    ));
    let mut invalid_json = base.clone();
    invalid_json.volume_spec_json = b"not-json".to_vec();
    cases.push(("spec invalid json", invalid_json, "not valid JSON"));
    let mut non_string_image = base.clone();
    non_string_image.volume_spec_json = br#"{"image_type":42}"#.to_vec();
    cases.push((
        "spec non-string image",
        non_string_image,
        "image_type must be a string",
    ));
    let mut non_bool_migratable = base.clone();
    non_bool_migratable.volume_spec_json = br#"{"migratable":"yes"}"#.to_vec();
    cases.push((
        "spec non-bool migratable",
        non_bool_migratable,
        "migratable must be a boolean",
    ));

    for (name, request, needle) in cases {
        assert_core_resize_refused_without_side_effects(
            &service,
            &pool,
            request,
            "vol-core-c",
            name,
            "InvalidArgument",
            needle,
        )
        .await;
    }
}

#[tokio::test]
async fn core_resize_volume_refuses_pending_marker_owners_and_attached_state() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_core_resize_volume(&pool, "node-core-m", Some("core-managed"), "vol-core-m").await;
    let next_generation: u64 = 2;
    sqlx::query(
        "UPDATE volume_desired_state SET desired_generation = ? WHERE volume_id = 'vol-core-m'",
    )
    .bind(next_generation as i64)
    .execute(&pool)
    .await
    .unwrap();

    let request = core_resize_request(
        "node-core-m",
        "vol-core-m",
        "req-core-m",
        "auto",
        2048,
        next_generation,
    );

    sqlx::query(
        "UPDATE volume_desired_state SET resize_to_bytes = 2048, \
         resize_operation_id = 'op-existing-resize' WHERE volume_id = 'vol-core-m'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_core_resize_refused_without_side_effects(
        &service,
        &pool,
        request.clone(),
        "vol-core-m",
        "owned pending marker",
        "Conflict",
        "already has an in-flight resize operation",
    )
    .await;

    sqlx::query(
        "UPDATE volume_desired_state SET resize_to_bytes = 2048, resize_operation_id = NULL \
         WHERE volume_id = 'vol-core-m'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_core_resize_refused_without_side_effects(
        &service,
        &pool,
        request.clone(),
        "vol-core-m",
        "pending legacy marker",
        "Conflict",
        "already has a pending resize marker",
    )
    .await;

    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-core-m', 'vm')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE volume_desired_state SET resize_to_bytes = NULL, resize_operation_id = NULL, \
         attached_vm_id = 'vm-core-m' WHERE volume_id = 'vol-core-m'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_core_resize_refused_without_side_effects(
        &service,
        &pool,
        request,
        "vol-core-m",
        "attached durable state",
        "InvalidArgument",
        "requires a detached volume",
    )
    .await;
}

// ── P3-L1: core-managed refusal of CP admissions with no dispatch arm ──
//
// `AddDisk`, `RemoveDevice`, `AddNet`, `ResizeDisk`, and
// `SendGratuitousArp` have no orchestrator dispatch arm. Core-managed
// admission must therefore fail closed with the same typed unsupported
// error before journaling anything, while legacy/absent/unknown authority
// keeps the historical accept path.

#[derive(Clone, Copy, Debug)]
enum UndispatchableLifecycleRpc {
    AddDisk,
    RemoveDevice,
    AddNet,
    ResizeDisk,
    SendGratuitousArp,
}

impl UndispatchableLifecycleRpc {
    const ALL: [Self; 5] = [
        Self::AddDisk,
        Self::RemoveDevice,
        Self::AddNet,
        Self::ResizeDisk,
        Self::SendGratuitousArp,
    ];

    fn operation_type(self) -> &'static str {
        match self {
            Self::AddDisk => "AddDisk",
            Self::RemoveDevice => "RemoveDevice",
            Self::AddNet => "AddNet",
            Self::ResizeDisk => "ResizeDisk",
            Self::SendGratuitousArp => "SendGratuitousArp",
        }
    }

    fn unsupported_message(self) -> &'static str {
        match self {
            Self::AddDisk => "add_disk is unsupported in core-managed mode",
            Self::RemoveDevice => "remove_device is unsupported in core-managed mode",
            Self::AddNet => "add_net is unsupported in core-managed mode",
            Self::ResizeDisk => "resize_disk is unsupported in core-managed mode",
            Self::SendGratuitousArp => "send_gratuitous_arp is unsupported in core-managed mode",
        }
    }
}

async fn call_undispatchable_lifecycle_rpc(
    service: &crate::lifecycle::LifecycleServiceImplementation,
    rpc: UndispatchableLifecycleRpc,
    node_id: &str,
    operation_id: &str,
) -> Result<proto::AckResponse, ControlPlaneServiceError> {
    call_undispatchable_lifecycle_rpc_with(service, rpc, node_id, operation_id, "1", "net-1").await
}

async fn call_undispatchable_lifecycle_rpc_with(
    service: &crate::lifecycle::LifecycleServiceImplementation,
    rpc: UndispatchableLifecycleRpc,
    node_id: &str,
    operation_id: &str,
    desired_state_version: &str,
    network_id: &str,
) -> Result<proto::AckResponse, ControlPlaneServiceError> {
    let meta = Some(proto::RequestMeta {
        operation_id: operation_id.into(),
        requested_by: "test-user".into(),
        target_node_id: node_id.into(),
        desired_state_version: desired_state_version.into(),
        request_unix_ms: 1_000,
    });
    match rpc {
        UndispatchableLifecycleRpc::AddDisk => {
            service
                .add_disk(
                    proto::AddDiskRequest {
                        meta,
                        node_id: node_id.into(),
                        vm_id: "vm-1".into(),
                        disk_path: "/var/lib/chv/disks/data.raw".into(),
                        read_only: false,
                        disk_id: "disk-1".into(),
                        image_type: Some("raw".into()),
                    },
                    None,
                )
                .await
        }
        UndispatchableLifecycleRpc::RemoveDevice => {
            service
                .remove_device(
                    proto::RemoveDeviceRequest {
                        meta,
                        node_id: node_id.into(),
                        vm_id: "vm-1".into(),
                        device_id: "dev-1".into(),
                    },
                    None,
                )
                .await
        }
        UndispatchableLifecycleRpc::AddNet => {
            service
                .add_net(
                    proto::AddNetRequest {
                        meta,
                        node_id: node_id.into(),
                        vm_id: "vm-1".into(),
                        tap_name: "tap0".into(),
                        mac_address: "02:00:00:00:00:01".into(),
                        net_id: "net-1".into(),
                    },
                    None,
                )
                .await
        }
        UndispatchableLifecycleRpc::ResizeDisk => {
            service
                .resize_disk(
                    proto::ResizeDiskRequest {
                        meta,
                        node_id: node_id.into(),
                        vm_id: "vm-1".into(),
                        disk_id: "disk-1".into(),
                        new_size_bytes: 2 * 1024 * 1024 * 1024,
                    },
                    None,
                )
                .await
        }
        UndispatchableLifecycleRpc::SendGratuitousArp => {
            service
                .send_gratuitous_arp(
                    proto::SendGratuitousArpRequest {
                        meta,
                        node_id: node_id.into(),
                        network_id: network_id.into(),
                        vm_ip: "10.0.0.5".into(),
                        bridge_name: "br0".into(),
                    },
                    None,
                )
                .await
        }
    }
}

async fn seed_undispatchable_effective_node(
    pool: &StorePool,
    rpc: UndispatchableLifecycleRpc,
    node_id: &str,
) {
    match rpc {
        UndispatchableLifecycleRpc::SendGratuitousArp => {
            seed_network_row(pool, "net-1", Some(node_id)).await;
        }
        _ => {
            seed_vm_authoritative_node(pool, "vm-1", Some(node_id), Some(node_id)).await;
        }
    }
}

async fn seed_vm_desired_state_row(pool: &StorePool, vm_id: &str, target_node_id: Option<&str>) {
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, ?)")
        .bind(vm_id)
        .bind(vm_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id) \
         VALUES (?, 1, ?)",
    )
    .bind(vm_id)
    .bind(target_node_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_network_row(pool: &StorePool, network_id: &str, node_id: Option<&str>) {
    sqlx::query("INSERT INTO networks (network_id, node_id, display_name) VALUES (?, ?, ?)")
        .bind(network_id)
        .bind(node_id)
        .bind(network_id)
        .execute(pool)
        .await
        .unwrap();
}

async fn assert_undispatchable_legacy_accepted(
    service: &crate::lifecycle::LifecycleServiceImplementation,
    pool: &StorePool,
    rpc: UndispatchableLifecycleRpc,
    operation_id: &str,
    context: &str,
) {
    let ack = call_undispatchable_lifecycle_rpc(service, rpc, "node-request", operation_id)
        .await
        .unwrap_or_else(|e| panic!("{context} / {rpc:?}: legacy admission failed: {e:?}"));
    assert_eq!(
        ack.result.expect("ack result").status,
        "OK",
        "{context} / {rpc:?}: legacy admission must still be accepted"
    );

    let operations: Vec<(String, String, String)> =
        sqlx::query_as("SELECT operation_id, status, operation_type FROM operations")
            .fetch_all(pool)
            .await
            .unwrap_or_else(|e| panic!("{context} / {rpc:?}: missing operation: {e}"));
    assert_eq!(
        operations.len(),
        1,
        "{context} / {rpc:?}: legacy admission must journal exactly one operation"
    );
    let (journal_operation_id, status, operation_type) = &operations[0];
    assert_eq!(status, "Accepted", "{context} / {rpc:?}");
    assert_eq!(operation_type, rpc.operation_type(), "{context} / {rpc:?}");
    let started: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events \
         WHERE operation_id = ? AND event_type = 'OperationStarted'",
    )
    .bind(journal_operation_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(started, 1, "{context} / {rpc:?}: OperationStarted event");
}

async fn assert_no_lifecycle_journal_rows(pool: &StorePool) {
    let operations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(operations, 0, "refusal must not journal an operation");
    let events: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(events, 0, "refusal must not emit an operation event");
    let outbox: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(outbox, 0, "refusal must not enqueue audit evidence");
}

fn assert_undispatchable_unsupported(
    error: ControlPlaneServiceError,
    rpc: UndispatchableLifecycleRpc,
    context: &str,
) {
    match error {
        ControlPlaneServiceError::Unsupported(message) => {
            assert_eq!(
                message,
                rpc.unsupported_message(),
                "{context} / {rpc:?}: refusal must match the agent's core-managed message"
            );
        }
        other => panic!("{context} / {rpc:?}: expected Unsupported, got {other:?}"),
    }
}

fn assert_node_not_found(
    error: ControlPlaneServiceError,
    rpc: UndispatchableLifecycleRpc,
    context: &str,
) {
    match error {
        ControlPlaneServiceError::ClusterApi {
            status: 404, code, ..
        } if code == "NODE_NOT_FOUND" => {}
        other => {
            panic!("{context} / {rpc:?}: expected ClusterApi 404 NODE_NOT_FOUND, got {other:?}")
        }
    }
}

#[tokio::test]
async fn core_managed_rejects_undispatchable_lifecycle_admissions_before_journaling() {
    for rpc in UndispatchableLifecycleRpc::ALL {
        let (service, pool) = snapshot_family_test_service().await;
        seed_node_with_authority_mode(&pool, "node-cm", Some("core-managed")).await;

        let error = call_undispatchable_lifecycle_rpc(&service, rpc, "node-cm", "op-cm-refused")
            .await
            .expect_err("core-managed request must be refused");
        assert_undispatchable_unsupported(error, rpc, "explicit generation");
        assert_no_lifecycle_journal_rows(&pool).await;

        let auto_error = call_undispatchable_lifecycle_rpc_with(
            &service,
            rpc,
            "node-cm",
            "op-cm-auto-refused",
            "auto",
            "net-1",
        )
        .await
        .expect_err("core-managed auto-generation request must be refused");
        assert_undispatchable_unsupported(auto_error, rpc, "auto generation");
        assert_no_lifecycle_journal_rows(&pool).await;
    }
}

#[derive(Clone, Copy)]
struct UndispatchableMismatchCase {
    label: &'static str,
    request_mode: Option<&'static str>,
    seed_request_inventory: bool,
    effective_mode: Option<&'static str>,
    seed_effective_inventory: bool,
}

#[tokio::test]
async fn undispatchable_effective_node_mismatch_refuses_in_both_directions_without_rows() {
    let cases = [
        UndispatchableMismatchCase {
            label: "legacy request / core-managed durable target",
            request_mode: Some("legacy"),
            seed_request_inventory: true,
            effective_mode: Some("core-managed"),
            seed_effective_inventory: true,
        },
        UndispatchableMismatchCase {
            label: "no-inventory request / core-managed durable target",
            request_mode: None,
            seed_request_inventory: false,
            effective_mode: Some("core-managed"),
            seed_effective_inventory: true,
        },
        UndispatchableMismatchCase {
            label: "core-managed request / legacy durable target",
            request_mode: Some("core-managed"),
            seed_request_inventory: true,
            effective_mode: Some("legacy"),
            seed_effective_inventory: true,
        },
        UndispatchableMismatchCase {
            label: "core-managed request / no-inventory durable target",
            request_mode: Some("core-managed"),
            seed_request_inventory: true,
            effective_mode: None,
            seed_effective_inventory: false,
        },
    ];
    for case in cases {
        for rpc in UndispatchableLifecycleRpc::ALL {
            let (service, pool) = snapshot_family_test_service().await;
            if case.seed_request_inventory {
                seed_node_with_authority_mode(&pool, "node-request", case.request_mode).await;
            } else {
                seed_node_without_inventory(&pool, "node-request").await;
            }
            if case.seed_effective_inventory {
                seed_node_with_authority_mode(&pool, "node-effective", case.effective_mode).await;
            } else {
                seed_node_without_inventory(&pool, "node-effective").await;
            }
            seed_undispatchable_effective_node(&pool, rpc, "node-effective").await;

            let error =
                call_undispatchable_lifecycle_rpc(&service, rpc, "node-request", "op-mismatch")
                    .await
                    .expect_err("authority mismatch must fail closed");
            assert_undispatchable_unsupported(error, rpc, case.label);
            assert_no_lifecycle_journal_rows(&pool).await;
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum UndispatchableVmPrimary {
    Missing,
    NullTarget,
}

#[derive(Clone, Copy, Debug)]
enum UndispatchableFallbackTable {
    Volumes,
    Networks,
}

async fn seed_undispatchable_request_node(
    pool: &StorePool,
    seed_inventory: bool,
    mode: Option<&str>,
) {
    if seed_inventory {
        seed_node_with_authority_mode(pool, "node-request", mode).await;
    } else {
        seed_node_without_inventory(pool, "node-request").await;
    }
}

#[tokio::test]
async fn undispatchable_vm_ops_resolve_claim_coalesce_fallbacks_without_rows() {
    let vm_rpcs = [
        UndispatchableLifecycleRpc::AddDisk,
        UndispatchableLifecycleRpc::RemoveDevice,
        UndispatchableLifecycleRpc::AddNet,
        UndispatchableLifecycleRpc::ResizeDisk,
    ];
    for rpc in vm_rpcs {
        for (request_label, seed_request_inventory, request_mode) in [
            ("legacy request", true, Some("legacy")),
            ("no-inventory request", false, None),
        ] {
            for primary in [
                UndispatchableVmPrimary::Missing,
                UndispatchableVmPrimary::NullTarget,
            ] {
                for fallback in [
                    UndispatchableFallbackTable::Volumes,
                    UndispatchableFallbackTable::Networks,
                ] {
                    let (service, pool) = snapshot_family_test_service().await;
                    seed_undispatchable_request_node(&pool, seed_request_inventory, request_mode)
                        .await;
                    seed_node_with_authority_mode(&pool, "node-effective", Some("core-managed"))
                        .await;
                    if matches!(primary, UndispatchableVmPrimary::NullTarget) {
                        seed_vm_desired_state_row(&pool, "vm-1", None).await;
                    }
                    match fallback {
                        UndispatchableFallbackTable::Volumes => {
                            seed_volume_on_node(&pool, "vm-1", "node-effective").await;
                        }
                        UndispatchableFallbackTable::Networks => {
                            seed_network_row(&pool, "vm-1", Some("node-effective")).await;
                        }
                    }

                    let context =
                        format!("{request_label} / {primary:?} primary / {fallback:?} fallback");
                    let error = call_undispatchable_lifecycle_rpc(
                        &service,
                        rpc,
                        "node-request",
                        "op-coalesce",
                    )
                    .await
                    .expect_err("COALESCE fallback to a core-managed node must refuse");
                    assert_undispatchable_unsupported(error, rpc, &context);
                    assert_no_lifecycle_journal_rows(&pool).await;
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum UndispatchableNetworkPrimary {
    Missing,
    NullNode,
    LegacyNode,
}

#[derive(Clone, Copy, Debug)]
enum UndispatchableNetworkFallback {
    VmDesiredState,
    Volumes,
}

#[tokio::test]
async fn send_gratuitous_arp_resolves_claim_coalesce_fallbacks_without_rows() {
    for (request_label, seed_request_inventory, request_mode) in [
        ("legacy request", true, Some("legacy")),
        ("no-inventory request", false, None),
    ] {
        for primary in [
            UndispatchableNetworkPrimary::Missing,
            UndispatchableNetworkPrimary::NullNode,
            UndispatchableNetworkPrimary::LegacyNode,
        ] {
            for fallback in [
                UndispatchableNetworkFallback::VmDesiredState,
                UndispatchableNetworkFallback::Volumes,
            ] {
                let (service, pool) = snapshot_family_test_service().await;
                seed_undispatchable_request_node(&pool, seed_request_inventory, request_mode).await;
                seed_node_with_authority_mode(&pool, "node-effective", Some("core-managed")).await;
                match primary {
                    UndispatchableNetworkPrimary::Missing => {}
                    UndispatchableNetworkPrimary::NullNode => {
                        seed_network_row(&pool, "net-1", None).await;
                    }
                    UndispatchableNetworkPrimary::LegacyNode => {
                        seed_network_row(&pool, "net-1", Some("node-request")).await;
                    }
                }
                match fallback {
                    UndispatchableNetworkFallback::VmDesiredState => {
                        seed_vm_desired_state_row(&pool, "net-1", Some("node-effective")).await;
                    }
                    UndispatchableNetworkFallback::Volumes => {
                        seed_volume_on_node(&pool, "net-1", "node-effective").await;
                    }
                }

                let context =
                    format!("{request_label} / {primary:?} primary / {fallback:?} fallback");
                let error = call_undispatchable_lifecycle_rpc(
                    &service,
                    UndispatchableLifecycleRpc::SendGratuitousArp,
                    "node-request",
                    "op-coalesce",
                )
                .await
                .expect_err("COALESCE fallback to a core-managed node must refuse");
                assert_undispatchable_unsupported(
                    error,
                    UndispatchableLifecycleRpc::SendGratuitousArp,
                    &context,
                );
                assert_no_lifecycle_journal_rows(&pool).await;
            }
        }
    }
}

#[tokio::test]
async fn undispatchable_missing_or_tombstoned_request_node_returns_not_found_without_rows() {
    for rpc in UndispatchableLifecycleRpc::ALL {
        let (service, pool) = snapshot_family_test_service().await;
        let error = call_undispatchable_lifecycle_rpc(&service, rpc, "node-missing", "op-missing")
            .await
            .expect_err("missing request node must fail closed");
        assert_node_not_found(error, rpc, "missing");
        assert_no_lifecycle_journal_rows(&pool).await;

        let (service, pool) = snapshot_family_test_service().await;
        seed_node_with_authority_mode(&pool, "node-removed", Some("core-managed")).await;
        sqlx::query(
            "UPDATE nodes SET removed_at = '2026-01-01T00:00:00Z' WHERE node_id = 'node-removed'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let error = call_undispatchable_lifecycle_rpc(&service, rpc, "node-removed", "op-removed")
            .await
            .expect_err("tombstoned request node must fail closed");
        assert_node_not_found(error, rpc, "tombstoned");
        assert_no_lifecycle_journal_rows(&pool).await;
    }
}

#[tokio::test]
async fn undispatchable_invalid_desired_state_version_is_invalid_argument_before_refusal() {
    let invalid = [
        ("", "desired_state_version is required"),
        ("not-a-generation", "generation must be numeric"),
    ];
    for rpc in UndispatchableLifecycleRpc::ALL {
        for (label, mode) in [
            ("core-managed", Some("core-managed")),
            ("legacy", Some("legacy")),
        ] {
            for (version, expected_message) in invalid {
                let (service, pool) = snapshot_family_test_service().await;
                seed_node_with_authority_mode(&pool, "node-gen", mode).await;

                let error = call_undispatchable_lifecycle_rpc_with(
                    &service,
                    rpc,
                    "node-gen",
                    "op-bad-generation",
                    version,
                    "net-1",
                )
                .await
                .expect_err("invalid desired_state_version must fail with InvalidArgument");
                match error {
                    ControlPlaneServiceError::InvalidArgument(message) => {
                        assert_eq!(
                            message, expected_message,
                            "{label} / {rpc:?}: validation message"
                        );
                    }
                    other => panic!("{label} / {rpc:?}: expected InvalidArgument, got {other:?}"),
                }
                assert_no_lifecycle_journal_rows(&pool).await;
            }
        }
    }
}

#[tokio::test]
async fn send_gratuitous_arp_invalid_network_id_is_invalid_argument_before_refusal() {
    for (label, mode) in [
        ("core-managed", Some("core-managed")),
        ("legacy", Some("legacy")),
    ] {
        let (service, pool) = snapshot_family_test_service().await;
        seed_node_with_authority_mode(&pool, "node-net", mode).await;
        let invalid_network_id = "net-123456789012345678901234567890";
        let error = call_undispatchable_lifecycle_rpc_with(
            &service,
            UndispatchableLifecycleRpc::SendGratuitousArp,
            "node-net",
            "op-bad-network-id",
            "1",
            invalid_network_id,
        )
        .await
        .expect_err("invalid network_id must fail with InvalidArgument");
        match error {
            ControlPlaneServiceError::InvalidArgument(message) => {
                assert!(
                    message.contains("invalid network_id"),
                    "{label}: unexpected message: {message}"
                );
            }
            other => panic!("{label}: expected InvalidArgument, got {other:?}"),
        }
        assert_no_lifecycle_journal_rows(&pool).await;
    }
}

#[tokio::test]
async fn non_core_managed_authority_preserves_legacy_admission_for_undispatchable_surfaces() {
    let cases: [(&str, Option<&str>, bool); 5] = [
        ("explicit legacy", Some("legacy"), true),
        ("NULL authority_mode", None, true),
        ("core-native fail-open", Some("core-native"), true),
        ("unknown mode fail-open", Some("future-mode"), true),
        ("no inventory fail-open", None, false),
    ];
    for (label, mode, seed_inventory) in cases {
        for rpc in UndispatchableLifecycleRpc::ALL {
            let (service, pool) = snapshot_family_test_service().await;
            seed_undispatchable_request_node(&pool, seed_inventory, mode).await;

            assert_undispatchable_legacy_accepted(&service, &pool, rpc, "op-leg-accepted", label)
                .await;
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum UndispatchableDurableState {
    LegacyNode,
    NullPlacement,
    MissingInventory,
    NullAuthorityMode,
}

async fn seed_undispatchable_fail_open_durable_row(
    pool: &StorePool,
    rpc: UndispatchableLifecycleRpc,
    state: UndispatchableDurableState,
) {
    match state {
        UndispatchableDurableState::NullPlacement => match rpc {
            UndispatchableLifecycleRpc::SendGratuitousArp => {
                seed_network_row(pool, "net-1", None).await;
            }
            _ => seed_vm_desired_state_row(pool, "vm-1", None).await,
        },
        UndispatchableDurableState::LegacyNode => {
            seed_node_with_authority_mode(pool, "node-effective", Some("legacy")).await;
            seed_undispatchable_effective_node(pool, rpc, "node-effective").await;
        }
        UndispatchableDurableState::MissingInventory => {
            seed_node_without_inventory(pool, "node-effective").await;
            seed_undispatchable_effective_node(pool, rpc, "node-effective").await;
        }
        UndispatchableDurableState::NullAuthorityMode => {
            seed_node_with_authority_mode(pool, "node-effective", None).await;
            seed_undispatchable_effective_node(pool, rpc, "node-effective").await;
        }
    }
}

#[tokio::test]
async fn undispatchable_durable_fail_open_rows_accept_legacy_admission() {
    let cases = [
        (
            "legacy request + durable row on legacy node",
            UndispatchableDurableState::LegacyNode,
        ),
        (
            "legacy request + durable row with NULL placement",
            UndispatchableDurableState::NullPlacement,
        ),
        (
            "legacy request + durable node missing inventory",
            UndispatchableDurableState::MissingInventory,
        ),
        (
            "legacy request + durable node with NULL authority_mode",
            UndispatchableDurableState::NullAuthorityMode,
        ),
    ];
    for (label, state) in cases {
        for rpc in UndispatchableLifecycleRpc::ALL {
            let (service, pool) = snapshot_family_test_service().await;
            seed_node_with_authority_mode(&pool, "node-request", Some("legacy")).await;
            seed_undispatchable_fail_open_durable_row(&pool, rpc, state).await;

            assert_undispatchable_legacy_accepted(
                &service,
                &pool,
                rpc,
                "op-durable-leg-accepted",
                &format!("{label} / {state:?}"),
            )
            .await;
        }
    }
}

#[tokio::test]
async fn legacy_resize_remains_available_for_attached_and_non_local_volumes() {
    let (service, pool) = snapshot_family_test_service().await;
    seed_core_resize_volume(&pool, "node-legacy-r", Some("legacy"), "vol-legacy-r").await;
    sqlx::query("UPDATE volumes SET storage_class = 'ceph' WHERE volume_id = 'vol-legacy-r'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-legacy-r', 'vm')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE volume_desired_state SET attached_vm_id = 'vm-legacy-r' \
         WHERE volume_id = 'vol-legacy-r'",
    )
    .execute(&pool)
    .await
    .unwrap();

    let mut request = core_resize_request(
        "node-legacy-r",
        "vol-legacy-r",
        "req-legacy-r",
        "auto",
        2048,
        0,
    );
    request.backend_class.clear();
    request.volume_spec_json.clear();
    request.owner_id.clear();
    request.volume_kind.clear();
    request.current_size_bytes = 0;
    let ack = service
        .resize_volume(request, None)
        .await
        .expect("legacy resize keeps working for attached non-local volumes");
    assert_eq!(ack.result.expect("ack result").status, "OK");
    let (correlation, expected, owner): (Option<String>, Option<i64>, Option<String>) =
        sqlx::query_as(
            "SELECT o.correlation_id, o.expected_generation, vds.resize_operation_id \
             FROM operations o JOIN volume_desired_state vds \
               ON vds.volume_id = o.resource_id \
             WHERE o.operation_type = 'ResizeVolume'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(correlation.as_deref(), Some("size=2048"));
    assert_eq!(expected, None);
    assert_eq!(owner, None);
    let attached: Option<String> = sqlx::query_scalar(
        "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-legacy-r'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(attached.as_deref(), Some("vm-legacy-r"));
}

//! HTTP/BFF coverage for online node enrollment routes (#1350): role matrix,
//! CSRF, no-store headers, rate limits, audit adoption, and secret-free
//! list/status responses.

use super::*;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use chv_controlplane_store::{AuditLogRow, StorePool};
use std::sync::Arc;
use tower::ServiceExt;

struct EnrollmentFixture {
    app: axum::Router,
    pool: StorePool,
    service: Arc<NodeEnrollmentService>,
}

fn generate_test_ca(common_name: &str) -> (String, String) {
    use rcgen::{CertificateParams, DistinguishedName, DnType, IsCa, KeyPair};

    let mut params = CertificateParams::default();
    params.distinguished_name = DistinguishedName::new();
    params
        .distinguished_name
        .push(DnType::CommonName, common_name);
    params.is_ca = IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let key = KeyPair::generate().unwrap();
    let cert = params.self_signed(&key).unwrap();
    (cert.pem(), key.serialize_pem())
}

async fn enrollment_fixture() -> EnrollmentFixture {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();

    let (node_ca_pem, node_ca_key_pem) = generate_test_ca("Enrollment Node Test CA");
    let (cp_server_ca_pem, _) = generate_test_ca("Enrollment CP Server Test CA");
    let (cp_client_ca_pem, _) = generate_test_ca("Enrollment CP Client Test CA");
    let issuer = CaBackedCertificateIssuer::new(&node_ca_pem, &node_ca_key_pem)
        .expect("CA-backed issuer for node CA");

    let service = Arc::new(
        NodeEnrollmentService::new(
            NodeEnrollmentRepository::new(pool.clone()),
            NodeRepository::new(pool.clone()),
            Some(Arc::new(issuer)),
            Some(CertificateRevocationRepository::new(pool.clone())),
            Some(NodeAgentCredentialRepository::with_crypto(
                pool.clone(),
                chv_controlplane_store::test_util::test_credential_encryption(),
            )),
            DeploymentTopology::MultiHost,
        )
        .with_public_url(Some("https://cp.example.test:8443".into()))
        .with_public_trust(
            Some(cp_server_ca_pem),
            Some(cp_client_ca_pem),
            Some(node_ca_pem),
        ),
    );

    let state = Arc::new(crate::api::node_enrollment::NodeEnrollmentAdminState {
        service: service.clone(),
    });
    let viewer = crate::api::node_enrollment::node_enrollment_viewer_router(state.clone());
    let admin = crate::api::node_enrollment::node_enrollment_admin_router(state);
    let app = crate::api::router::admin_router_with_invitations_and_tls(
        test_app_state(pool.clone()),
        crate::convergence_metrics::new_shared(),
        chv_config::WebUiConfig::default(),
        None,
        None,
        Some((viewer, admin)),
        chv_common::build_info::BuildInfo::unknown(),
        false,
    );
    EnrollmentFixture { app, pool, service }
}

async fn enrollment_get(app: &axum::Router, path: &str, token: Option<&str>) -> Response {
    let mut builder = Request::builder().method("GET").uri(path);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    app.clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn enrollment_post(
    app: &axum::Router,
    path: &str,
    token: Option<&str>,
    content_type: Option<&str>,
    body: &str,
) -> Response {
    let mut builder = Request::builder().method("POST").uri(path);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    if let Some(content_type) = content_type {
        builder = builder.header("content-type", content_type);
    }
    app.clone()
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap()
}

fn assert_no_store(response: &Response) {
    assert_eq!(
        response
            .headers()
            .get("cache-control")
            .and_then(|value| value.to_str().ok()),
        Some("no-store, max-age=0")
    );
    assert_eq!(
        response
            .headers()
            .get("pragma")
            .and_then(|value| value.to_str().ok()),
        Some("no-cache")
    );
    assert_eq!(
        response
            .headers()
            .get("x-content-type-options")
            .and_then(|value| value.to_str().ok()),
        Some("nosniff")
    );
}

async fn response_json(response: Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn admin_token_must_change_password() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};

    let exp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    let claims = chv_webui_bff::auth::Claims {
        sub: "test-admin-id".into(),
        username: "admin".into(),
        role: "admin".into(),
        exp,
        must_change_password: true,
        aud: None,
        token_version: None,
    };
    let header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256);
    jsonwebtoken::encode(
        &header,
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(b"test-secret").unwrap(),
    )
    .unwrap()
}

async fn outbox_payloads(pool: &StorePool) -> Vec<AuditLogInsert> {
    monitoring_outbox_rows(pool)
        .await
        .iter()
        .map(|row| row.parse_payload().expect("outbox payload parses"))
        .collect()
}

async fn all_outbox_payloads_text(pool: &StorePool) -> String {
    monitoring_outbox_rows(pool)
        .await
        .iter()
        .map(|row| row.payload.clone())
        .collect::<Vec<_>>()
        .join("\n")
}

async fn audit_log_rows_for_path(pool: &StorePool, path: &str) -> Vec<AuditLogRow> {
    sqlx::query_as::<_, AuditLogRow>(
        "SELECT * FROM audit_log WHERE path = ? ORDER BY occurred_at_ms ASC, audit_id ASC",
    )
    .bind(path)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn enrollment_routes_enforce_role_csrf_password_change_and_no_store() {
    let fixture = enrollment_fixture().await;
    let admin = test_admin_token();
    let viewer = test_token_for_role("viewer");
    let operator = test_token_for_role("operator");

    // Unauthenticated tier: 401 with no-store on the error path.
    let response = enrollment_get(&fixture.app, "/v1/nodes/enrollment-capabilities", None).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_no_store(&response);

    // Viewer-tier capability read succeeds and reports availability/limits.
    let response = enrollment_get(
        &fixture.app,
        "/v1/nodes/enrollment-capabilities",
        Some(&viewer),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_no_store(&response);
    let body = response_json(response).await;
    assert_eq!(body["schema_version"], 1);
    assert_eq!(body["capabilities"]["available"], true);
    assert!(body["capabilities"]["reason"].is_null());
    assert_eq!(body["capabilities"]["topology"], "multi-host");
    assert_eq!(
        body["capabilities"]["control_plane_url"],
        "https://cp.example.test:8443"
    );
    assert_eq!(
        body["capabilities"]["ca_fingerprint_sha256"]
            .as_str()
            .map(str::len),
        Some(64)
    );

    // Viewer and operator can list invitations.
    for token in [&viewer, &operator] {
        let response = enrollment_get(
            &fixture.app,
            "/v1/nodes/enrollment-invitations",
            Some(token),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_no_store(&response);
    }

    // Non-admins cannot mutate invitations and cannot touch join tokens.
    let create_body = serde_json::json!({
        "node_id": "hv-01",
        "expected_advertise_addr": "192.0.2.10",
    })
    .to_string();
    for token in [&viewer, &operator] {
        let response = enrollment_post(
            &fixture.app,
            "/v1/nodes/enrollment-invitations",
            Some(token),
            Some("application/json"),
            &create_body,
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_no_store(&response);
        let body = response_json(response).await;
        assert_eq!(body["code"], "FORBIDDEN");
    }
    let response = enrollment_get(&fixture.app, "/v1/nodes/join-tokens", Some(&viewer)).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_no_store(&response);

    // JSON-mutation CSRF shape: a form-native content type is rejected 415.
    let response = enrollment_post(
        &fixture.app,
        "/v1/nodes/enrollment-invitations",
        Some(&admin),
        Some("text/plain"),
        &create_body,
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_no_store(&response);
    let body = response_json(response).await;
    assert_eq!(body["code"], "CSRF_REJECTED");

    // Admin tokens with must_change_password are blocked before the handler.
    let must_change = admin_token_must_change_password();
    let response = enrollment_post(
        &fixture.app,
        "/v1/nodes/join-tokens",
        Some(&must_change),
        Some("application/json"),
        r#"{"label":"blocked"}"#,
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_no_store(&response);
    let body = response_json(response).await;
    assert_eq!(body["code"], "PASSWORD_CHANGE_REQUIRED");
}

#[tokio::test]
async fn invitation_create_returns_one_time_bundle_and_lists_never_leak_secrets() {
    let fixture = enrollment_fixture().await;
    let admin = test_admin_token();
    let viewer = test_token_for_role("viewer");

    let create_body = serde_json::json!({
        "node_id": "hv-01",
        "display_name": "Rack A Host",
        "expected_advertise_addr": "192.0.2.10",
        "expires_in_seconds": 900,
    })
    .to_string();
    let response = enrollment_post(
        &fixture.app,
        "/v1/nodes/enrollment-invitations",
        Some(&admin),
        Some("application/json"),
        &create_body,
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_no_store(&response);
    let created = response_json(response).await;

    let invitation_id = created["invitation"]["invitation_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(created["invitation"]["node_id"], "hv-01");
    assert_eq!(created["invitation"]["status"], "pending");
    assert_eq!(created["invitation"]["intent_kind"], "new");
    assert_eq!(created["bundle_filename"], "chv-join-hv-01.chvjoin");

    let bundle = &created["join_bundle"];
    assert_eq!(bundle["schema_version"], 1);
    assert_eq!(bundle["node_id"], "hv-01");
    assert_eq!(bundle["expected_advertise_addr"], "192.0.2.10");
    assert_eq!(bundle["control_plane_url"], "https://cp.example.test:8443");
    assert_eq!(
        bundle["ca_fingerprint_sha256"].as_str().map(str::len),
        Some(64)
    );
    assert_eq!(
        bundle["node_ca_fingerprint_sha256"].as_str().map(str::len),
        Some(64)
    );
    let bootstrap_token = bundle["bootstrap_token"].as_str().unwrap();
    let token_hex = bootstrap_token
        .strip_prefix("chv_jinv_")
        .expect("invitation token prefix");
    assert_eq!(token_hex.len(), 64);
    assert!(token_hex
        .bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    let private_key = bundle["bootstrap_private_key_pem"].as_str().unwrap();
    assert!(private_key.contains("PRIVATE KEY"));
    assert!(bundle["bootstrap_certificate_pem"]
        .as_str()
        .unwrap()
        .contains("BEGIN CERTIFICATE"));
    assert!(bundle["cp_server_ca_pem"]
        .as_str()
        .unwrap()
        .contains("BEGIN CERTIFICATE"));

    // At rest only the SHA-256 token hash exists; never the plaintext token.
    let stored_hash: String = sqlx::query_scalar(
        "SELECT token_hash FROM node_enrollment_invitations WHERE invitation_id = ?",
    )
    .bind(&invitation_id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(stored_hash, chv_common::sha256_hex(bootstrap_token));
    assert_ne!(stored_hash, bootstrap_token);
    let invitation_row_text: String = sqlx::query_scalar(
        "SELECT COALESCE(display_name,'') || '|' || invitation_id || '|' || token_hash \
         FROM node_enrollment_invitations WHERE invitation_id = ?",
    )
    .bind(&invitation_id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert!(!invitation_row_text.contains(bootstrap_token));
    assert!(!invitation_row_text.contains("PRIVATE KEY"));

    // Status/list routes are viewer-readable and expose public metadata only.
    let response = enrollment_get(
        &fixture.app,
        &format!("/v1/nodes/enrollment-invitations/{invitation_id}"),
        Some(&viewer),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_no_store(&response);
    let status_body = response_json(response).await;
    assert_eq!(status_body["invitation"]["invitation_id"], invitation_id);
    let status_text = status_body.to_string();
    assert!(!status_text.contains(bootstrap_token));
    assert!(!status_text.contains("PRIVATE KEY"));
    assert!(!status_text.contains("join_bundle"));

    let response = enrollment_get(
        &fixture.app,
        "/v1/nodes/enrollment-invitations",
        Some(&viewer),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_no_store(&response);
    let list = response_json(response).await;
    assert_eq!(list["invitations"].as_array().map(Vec::len), Some(1));
    let list_text = list.to_string();
    assert!(!list_text.contains(bootstrap_token));
    assert!(!list_text.contains("PRIVATE KEY"));
    assert!(!list_text.contains("join_bundle"));

    // Successful adopted mutation writes exactly one outbox row with the
    // invitation identity and no secret material.
    let now = serde_json::json!({
        "invitation_id": invitation_id,
        "reason": "operator changed plans",
    })
    .to_string();
    let response = enrollment_post(
        &fixture.app,
        "/v1/nodes/enrollment-invitations/cancel",
        Some(&admin),
        Some("application/json"),
        &now,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_no_store(&response);
    let cancelled = response_json(response).await;
    assert_eq!(cancelled["changed"], true);
    assert_eq!(cancelled["invitation"]["status"], "cancelled");
    assert_eq!(
        cancelled["invitation"]["cancel_reason"],
        "operator changed plans"
    );

    let payloads = outbox_payloads(&fixture.pool).await;
    let actions: Vec<&str> = payloads.iter().map(|p| p.action.as_str()).collect();
    assert_eq!(
        actions,
        vec![
            "node.enrollment_invitation_create",
            "node.enrollment_invitation_cancel"
        ]
    );
    assert!(payloads
        .iter()
        .all(|p| p.resource_kind.as_deref() == Some("node_enrollment_invitation")));
    assert_eq!(payloads[0].resource_id.as_deref(), Some("hv-01"));
    assert_eq!(
        payloads[1].resource_id.as_deref(),
        Some(invitation_id.as_str())
    );
    assert_eq!(payloads[0].outcome, AUDIT_OUTCOME_SUCCESS);
    assert_eq!(payloads[0].status_code, 201);
    assert_eq!(payloads[1].status_code, 200);
    assert_eq!(payloads[0].actor_username, "admin");

    let outbox_text = all_outbox_payloads_text(&fixture.pool).await;
    assert!(!outbox_text.contains(bootstrap_token));
    assert!(!outbox_text.contains("PRIVATE KEY"));
    assert!(!outbox_text.contains("BEGIN CERTIFICATE"));
    let direct_rows =
        audit_log_rows_for_path(&fixture.pool, "/v1/nodes/enrollment-invitations").await;
    assert!(
        direct_rows
            .iter()
            .all(|row| !row.metadata.contains(bootstrap_token)
                && !row.metadata.contains("PRIVATE KEY")),
        "direct audit rows must not carry secret material"
    );
}

#[tokio::test]
async fn join_token_api_is_secret_free_and_audited() {
    let fixture = enrollment_fixture().await;
    let admin = test_admin_token();

    let create_body = serde_json::json!({
        "label": "rack-a",
        "intended_node_id": "hv-02",
        "ttl_seconds": 900,
        "max_uses": 2,
    })
    .to_string();
    let response = enrollment_post(
        &fixture.app,
        "/v1/nodes/join-tokens",
        Some(&admin),
        Some("application/json"),
        &create_body,
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_no_store(&response);
    let created = response_json(response).await;

    let token = created["token"].as_str().unwrap().to_string();
    let token_hex = token.strip_prefix("chv_jtok_").expect("join token prefix");
    assert_eq!(token_hex.len(), 64);
    assert!(token_hex
        .bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    let token_id = created["token_id"].as_str().unwrap().to_string();
    assert!(token_id.starts_with("jtk_"));
    assert_eq!(created["max_uses"], 2);
    assert_eq!(created["control_plane_url"], "https://cp.example.test:8443");
    assert_eq!(
        created["ca_fingerprint_sha256"].as_str().map(str::len),
        Some(64)
    );
    assert_eq!(created["join_token"]["token_id"], token_id);
    assert_eq!(created["join_token"]["intended_node_id"], "hv-02");
    assert_eq!(created["join_token"]["use_count"], 0);
    assert!(created["join_token"].get("token").is_none());
    assert!(created["join_token"].get("token_hash").is_none());

    let one_liner = created["one_liner"].as_str().unwrap();
    assert!(one_liner.contains("CHV_JOIN_TOKEN"));
    assert!(one_liner.contains("install-node.sh"));
    assert!(one_liner.contains("--proto '=https'"));
    assert!(one_liner.contains("--tlsv1.2"));
    assert!(one_liner.contains("'https://cp.example.test:8443'"));
    assert!(one_liner.contains("--node-id 'hv-02'"));
    assert!(one_liner.contains(&format!(
        "--ca-fingerprint '{}'",
        created["ca_fingerprint_sha256"].as_str().unwrap()
    )));
    assert!(
        !one_liner.contains(&token),
        "the one-liner must prompt for the token rather than embed it"
    );

    let stored_hash: String =
        sqlx::query_scalar("SELECT token_hash FROM node_join_tokens WHERE token_id = ?")
            .bind(&token_id)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(stored_hash, chv_common::sha256_hex(&token));
    assert_ne!(stored_hash, token);

    let response = enrollment_get(&fixture.app, "/v1/nodes/join-tokens", Some(&admin)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_no_store(&response);
    let list = response_json(response).await;
    assert_eq!(list["join_tokens"].as_array().map(Vec::len), Some(1));
    let list_text = list.to_string();
    assert!(!list_text.contains(&token));
    assert!(!list_text.contains(&stored_hash));

    let revoke_body = serde_json::json!({
        "token_id": token_id,
        "reason": "rollout finished",
    })
    .to_string();
    let response = enrollment_post(
        &fixture.app,
        "/v1/nodes/join-tokens/revoke",
        Some(&admin),
        Some("application/json"),
        &revoke_body,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_no_store(&response);
    let revoked = response_json(response).await;
    assert_eq!(revoked["changed"], true);
    assert_eq!(revoked["join_token"]["revoked_by"], "admin");
    assert_eq!(revoked["join_token"]["revoke_reason"], "rollout finished");
    assert!(!revoked.to_string().contains(&token));

    let payloads = outbox_payloads(&fixture.pool).await;
    let actions: Vec<&str> = payloads.iter().map(|p| p.action.as_str()).collect();
    assert_eq!(
        actions,
        vec!["node.join_token_create", "node.join_token_revoke"]
    );
    assert!(payloads
        .iter()
        .all(|p| p.resource_kind.as_deref() == Some("node_join_token")));
    assert_eq!(payloads[0].resource_id.as_deref(), Some("hv-02"));
    assert_eq!(payloads[1].resource_id.as_deref(), Some(token_id.as_str()));
    assert_eq!(payloads[0].status_code, 201);
    assert_eq!(payloads[1].status_code, 200);
    let outbox_text = all_outbox_payloads_text(&fixture.pool).await;
    assert!(!outbox_text.contains(&token));
    assert!(!outbox_text.contains(&stored_hash));
}

#[tokio::test]
async fn admin_enrollment_mutations_are_rate_limited_per_actor() {
    let fixture = enrollment_fixture().await;
    let admin = test_admin_token();

    for index in 0..crate::node_enrollment::ADMIN_MUTATION_RATE_LIMIT_PER_MINUTE {
        let body = serde_json::json!({
            "invitation_id": format!("inv-missing-{index}"),
        })
        .to_string();
        let response = enrollment_post(
            &fixture.app,
            "/v1/nodes/enrollment-invitations/cancel",
            Some(&admin),
            Some("application/json"),
            &body,
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_no_store(&response);
    }

    let body = serde_json::json!({ "invitation_id": "inv-missing-over-limit" }).to_string();
    let response = enrollment_post(
        &fixture.app,
        "/v1/nodes/enrollment-invitations/cancel",
        Some(&admin),
        Some("application/json"),
        &body,
    )
    .await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_no_store(&response);
    let limited = response_json(response).await;
    assert_eq!(limited["code"], "NODE_ENROLLMENT_RATE_LIMITED");

    // The limiter is keyed per actor: another admin is unaffected.
    let other_admin = test_token_claims("u-admin", "u-admin", "admin");
    let response = enrollment_post(
        &fixture.app,
        "/v1/nodes/enrollment-invitations/cancel",
        Some(&other_admin),
        Some("application/json"),
        &body,
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    // The service capability probe remains read-only and unthrottled.
    let response = enrollment_get(
        &fixture.app,
        "/v1/nodes/enrollment-capabilities",
        Some(&admin),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let capabilities = response_json(response).await;
    assert_eq!(capabilities["capabilities"]["available"], true);
    let _ = &fixture.service;
}

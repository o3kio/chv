#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! Regression tests for C1 + H1: cross-node trust gap on agent-side gRPC handlers.
//!
//! Threat scenario: a compromised node holding a *valid* leaf certificate for
//! `node-a` mints a request that asserts `node_id = "node-b"` on the wire,
//! attempting to rotate node-b's certificate / overwrite node-b's observed
//! state / pollute its telemetry.
//!
//! The fix wires a peer-identity layer (see `peer_identity.rs`) that pins the
//! wire-asserted `node_id` to the peer's mTLS leaf cert. These tests assert
//! the gRPC server shim rejects mismatches with `permission_denied` and
//! accepts matches.
//!
//! These tests deliberately exercise the `server.rs` shim layer (not the inner
//! service trait), because the shim is where peer-identity enforcement lives.
//! They construct `tonic::Request` instances with synthetic `PeerNodeId`
//! extensions — equivalent to what the production `PeerIdentityInterceptor`
//! would have inserted.

use chv_controlplane_service::{
    parse_node_id_from_der, EnrollmentServer, EnrollmentServiceImplementation, InsecurePeer,
    IssuedCertificate, IssuedNodeIdentities, PeerCertificateSerial, PeerIdentityInterceptor,
    PeerNodeId, RevocationSnapshot,
};
use chv_controlplane_store::{
    test_util::create_test_pool, BootstrapTokenRepository, NodeRepository, NodeUpsertInput,
    VtepRepository,
};
use chv_controlplane_types::domain::NodeId;
use control_plane_node_api::control_plane_node_api as proto;
use std::sync::Arc;
use tonic::{Code, Request};

// ---- helpers ---------------------------------------------------------------

/// Build a minimal self-signed leaf cert (DER) carrying `node_id` in CN+SAN.
fn fake_leaf_der(node_id: &str) -> Vec<u8> {
    use rcgen::string::Ia5String;
    use rcgen::{CertificateParams, DistinguishedName, DnType, IsCa, KeyPair, SanType};

    let mut params = CertificateParams::default();
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, node_id);
    let dns = Ia5String::try_from(node_id.to_string()).unwrap();
    params.subject_alt_names.push(SanType::DnsName(dns));
    params.is_ca = IsCa::NoCa;

    let key = KeyPair::generate().unwrap();
    let cert = params.self_signed(&key).unwrap();
    cert.der().to_vec()
}

/// CertificateIssuer stub that always returns a fixed payload.
struct StubIssuer;

#[async_trait::async_trait]
impl chv_controlplane_service::CertificateIssuer for StubIssuer {
    async fn issue_node_identities(
        &self,
        _node_id: &NodeId,
        _advertise_addr: Option<std::net::IpAddr>,
    ) -> Result<IssuedNodeIdentities, chv_controlplane_service::ControlPlaneServiceError> {
        Ok(IssuedNodeIdentities {
            client: IssuedCertificate {
                certificate_pem: b"cert".to_vec(),
                private_key_pem: b"key".to_vec(),
                ca_pem: b"ca".to_vec(),
                serial: "stub-serial".into(),
            },
            server: IssuedCertificate {
                certificate_pem: b"server-cert".to_vec(),
                private_key_pem: b"server-key".to_vec(),
                ca_pem: b"ca".to_vec(),
                serial: "stub-server-serial".into(),
            },
        })
    }
}

async fn build_enrollment_server() -> (EnrollmentServer, NodeRepository) {
    build_enrollment_server_with_revocation(&[]).await
}

async fn build_enrollment_server_with_revocation(
    revoked_serials: &[&str],
) -> (EnrollmentServer, NodeRepository) {
    let pool = create_test_pool().await;
    let node_repo = NodeRepository::new(pool.clone());
    let token_repo = BootstrapTokenRepository::new(pool.clone());
    let vtep_repo = VtepRepository::new(pool.clone());

    // Pre-seed node-a so cert rotation against the real DB does not fail
    // before reaching the peer-identity check.
    node_repo
        .upsert_node(&NodeUpsertInput {
            node_id: NodeId::new("node-a").unwrap(),
            hostname: "host-a".into(),
            display_name: "node-a".into(),
            certificate_serial: Some("old-serial".into()),
            server_certificate_serial: None,
            agent_version: Some("0.1.0".into()),
            control_plane_version: Some("0.1.0".into()),
            agent_transport: None,
            agent_grpc_address: None,
            agent_grpc_port: None,
            agent_advertise_addr: None,
            enrolled_unix_ms: 1_000,
            last_seen_unix_ms: 1_000,
        })
        .await
        .expect("seed node-a");

    let svc = EnrollmentServiceImplementation::new(
        node_repo.clone(),
        token_repo,
        Some(Arc::new(StubIssuer)),
        vtep_repo,
    )
    .with_certificate_revocations(
        chv_controlplane_store::CertificateRevocationRepository::new(pool.clone()),
    );
    let revocation = RevocationSnapshot::from_serials(revoked_serials.iter().copied());
    (
        EnrollmentServer::new(Arc::new(svc)).with_revocation(revocation),
        node_repo,
    )
}

fn request_with_peer<T>(payload: T, peer_node_id: &str) -> Request<T> {
    let mut req = Request::new(payload);
    req.extensions_mut().insert(PeerNodeId(
        NodeId::new(peer_node_id.to_string()).expect("valid node_id"),
    ));
    req
}

/// Production-shaped request: peer identity plus the serial of the leaf
/// certificate the peer presented.
fn request_with_peer_serial<T>(payload: T, peer_node_id: &str, serial: Option<&str>) -> Request<T> {
    let mut req = request_with_peer(payload, peer_node_id);
    req.extensions_mut()
        .insert(PeerCertificateSerial(serial.map(str::to_string)));
    req
}

fn rotate_payload(node_id: &str, operation_id: &str) -> proto::RotateNodeCertificateRequest {
    proto::RotateNodeCertificateRequest {
        migration_tls: None,
        meta: Some(proto::RequestMeta {
            operation_id: operation_id.into(),
            requested_by: "node-a".into(),
            target_node_id: node_id.into(),
            desired_state_version: "1".into(),
            request_unix_ms: 0,
        }),
        node_id: node_id.into(),
    }
}

// ---- regression tests for C1 + H1 -----------------------------------------

/// C1 regression: a peer authenticated as `node-a` MUST NOT be able to rotate
/// `node-b`'s certificate. Without the fix, the handler accepts the wire
/// `node_id` and mints a fresh cert for node-b — a complete cross-node
/// impersonation primitive.
#[tokio::test]
async fn rotate_node_certificate_rejects_peer_node_id_mismatch() {
    use proto::enrollment_service_server::EnrollmentService as _;

    let (server, _repo) = build_enrollment_server().await;

    let payload = proto::RotateNodeCertificateRequest {
        migration_tls: None,
        meta: Some(proto::RequestMeta {
            operation_id: "op-1".into(),
            requested_by: "node-a".into(),
            target_node_id: "node-b".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 0,
        }),
        node_id: "node-b".into(), // attacker asserts a different node
    };

    let req = request_with_peer(payload, "node-a");
    let status = server
        .rotate_node_certificate(req)
        .await
        .expect_err("must reject cross-node rotation");

    assert_eq!(
        status.code(),
        Code::PermissionDenied,
        "mismatch must produce permission_denied; got: {} ({})",
        status.code(),
        status.message()
    );
    assert!(
        status.message().contains("node-a") && status.message().contains("node-b"),
        "status message must name both peer and requested ids; got: {}",
        status.message()
    );
}

/// Positive path: when the peer matches and presents the serial of its
/// currently trusted certificate, rotation proceeds.
#[tokio::test]
async fn rotate_node_certificate_accepts_matching_peer_and_serial() {
    use proto::enrollment_service_server::EnrollmentService as _;

    let (server, repo) = build_enrollment_server().await;

    let payload = proto::RotateNodeCertificateRequest {
        migration_tls: None,
        meta: Some(proto::RequestMeta {
            operation_id: "op-2".into(),
            requested_by: "node-a".into(),
            target_node_id: "node-a".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 0,
        }),
        node_id: "node-a".into(),
    };

    let req = request_with_peer_serial(payload, "node-a", Some("old-serial"));
    let resp = server
        .rotate_node_certificate(req)
        .await
        .expect("matching peer and serial must succeed");
    let body = resp.into_inner();
    assert!(!body.certificate_pem.is_empty());
    assert_eq!(
        repo.get_certificate_serial(&NodeId::new("node-a").unwrap())
            .await
            .unwrap()
            .as_deref(),
        Some("stub-serial"),
        "successful rotation must persist the newly issued serial"
    );
}

/// Stale/foreign serial: the peer's node id matches, but the presented
/// certificate is not the one the control plane currently trusts. This is the
/// replay/old-cert case #661 closes: reject without minting or mutating.
#[tokio::test]
async fn rotate_node_certificate_rejects_stale_serial_without_mutation() {
    use proto::enrollment_service_server::EnrollmentService as _;

    let (server, repo) = build_enrollment_server().await;
    let req = request_with_peer_serial(
        rotate_payload("node-a", "op-stale"),
        "node-a",
        Some("stale-serial"),
    );

    let status = server
        .rotate_node_certificate(req)
        .await
        .expect_err("stale serial must be rejected");
    assert_eq!(
        status.code(),
        Code::PermissionDenied,
        "stale serial must produce permission_denied; got: {} ({})",
        status.code(),
        status.message()
    );
    assert_eq!(
        repo.get_certificate_serial(&NodeId::new("node-a").unwrap())
            .await
            .unwrap()
            .as_deref(),
        Some("old-serial"),
        "rejected rotation must leave the stored serial unchanged"
    );
}

/// B1 (#661): a revoked certificate must be able to reach `EnrollNode` with a
/// fresh one-time bootstrap token — that is the documented recovery path. The
/// enrollment service uses an identity-only interceptor; the token is the
/// authentication factor.
#[tokio::test]
async fn revoked_serial_can_enroll_with_valid_bootstrap_token() {
    use proto::enrollment_service_server::EnrollmentService as _;

    let (server, repo) = build_enrollment_server_with_revocation(&["revoked-serial"]).await;
    // sha256("123")
    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use) VALUES (?, true)")
        .bind("a665a45920422f9d417e4867efdc4fb8a04a1f3fff1fa07e998e86f7f7a27ae3")
        .execute(repo.pool())
        .await
        .unwrap();

    // Shape produced by the identity-only enrollment interceptor: identity and
    // serial are bound, but the revoked serial was not rejected.
    let req = request_with_peer_serial(
        enroll_payload("123", "node-reenroll"),
        "node-reenroll",
        Some("revoked-serial"),
    );

    let resp = server
        .enroll_node(req)
        .await
        .expect("revoked certificate + valid one-time token must enroll");
    assert!(!resp.into_inner().certificate_pem.is_empty());
}

/// A revoked certificate alone is not an enrollment credential: without a
/// valid bootstrap token the call is refused with the §8 token code.
#[tokio::test]
async fn revoked_serial_enroll_without_valid_bootstrap_token_is_denied() {
    use proto::enrollment_service_server::EnrollmentService as _;

    let (server, _repo) = build_enrollment_server_with_revocation(&["revoked-serial"]).await;

    for token in ["", "not-a-real-token"] {
        let req = request_with_peer_serial(
            enroll_payload(token, "node-reenroll"),
            "node-reenroll",
            Some("revoked-serial"),
        );
        let status = server
            .enroll_node(req)
            .await
            .expect_err("enrollment must require a valid bootstrap token");
        assert_eq!(
            status.code(),
            Code::PermissionDenied,
            "invalid token must be a token refusal; got: {} ({})",
            status.code(),
            status.message()
        );
        assert!(
            status.message().starts_with("ENROLLMENT_TOKEN_INVALID:"),
            "refusal must carry the §8 code; got: {}",
            status.message()
        );
    }
}

/// E01 §8: a consumed one-time token is INVALID for the identity that
/// consumed it and REUSED for a different identity. The consumer is recorded
/// by the store at consumption time; the inventory node id is the identity
/// the shim bound to the mTLS peer.
#[tokio::test]
async fn consumed_bootstrap_token_is_classified_by_consuming_identity() {
    use proto::enrollment_service_server::EnrollmentService as _;

    let (server, repo) = build_enrollment_server().await;
    // sha256("123")
    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use) VALUES (?, true)")
        .bind("a665a45920422f9d417e4867efdc4fb8a04a1f3fff1fa07e998e86f7f7a27ae3")
        .execute(repo.pool())
        .await
        .unwrap();

    server
        .enroll_node(request_with_peer_serial(
            enroll_payload("123", "node-a"),
            "node-a",
            None,
        ))
        .await
        .expect("first use of a fresh one-time token must enroll");

    let status = server
        .enroll_node(request_with_peer_serial(
            enroll_payload("123", "node-b"),
            "node-b",
            None,
        ))
        .await
        .expect_err("a different identity must not reuse the consumed token");
    assert_eq!(status.code(), Code::PermissionDenied);
    assert!(
        status.message().starts_with("ENROLLMENT_TOKEN_REUSED:"),
        "got: {}",
        status.message()
    );

    let status = server
        .enroll_node(request_with_peer_serial(
            enroll_payload("123", "node-a"),
            "node-a",
            None,
        ))
        .await
        .expect_err("the same identity may not replay its consumed token");
    assert_eq!(status.code(), Code::PermissionDenied);
    assert!(
        status.message().starts_with("ENROLLMENT_TOKEN_INVALID:"),
        "same-identity replay is a consumed token, not reuse; got: {}",
        status.message()
    );
}

/// E01 §8: a one-time token consumed before migration 0090 has a NULL
/// recorded consumer. It cannot prove a different presenter, so any identity
/// presenting it gets INVALID, never a REUSED attribution.
#[tokio::test]
async fn pre_migration_consumed_token_is_invalid_not_reused() {
    use proto::enrollment_service_server::EnrollmentService as _;

    let (server, repo) = build_enrollment_server().await;
    // sha256("123"), consumed under 0089: used_at set, consumer NULL.
    sqlx::query(
        "INSERT INTO bootstrap_tokens (token_hash, one_time_use, used_at) \
         VALUES (?, true, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind("a665a45920422f9d417e4867efdc4fb8a04a1f3fff1fa07e998e86f7f7a27ae3")
    .execute(repo.pool())
    .await
    .unwrap();

    let stored: (Option<String>,) =
        sqlx::query_as("SELECT consumed_by_node_id FROM bootstrap_tokens")
            .fetch_one(repo.pool())
            .await
            .unwrap();
    assert_eq!(stored.0, None, "pre-0090 shape has no consumer");

    for node in ["node-a", "node-b"] {
        let status = server
            .enroll_node(request_with_peer_serial(
                enroll_payload("123", node),
                node,
                None,
            ))
            .await
            .expect_err("a consumed token must not enroll");
        assert_eq!(status.code(), Code::PermissionDenied);
        assert!(
            status.message().starts_with("ENROLLMENT_TOKEN_INVALID:"),
            "a NULL consumer must not be classified as reuse; got: {}",
            status.message()
        );
    }
}

/// E01 §8: an expired one-time token is INVALID, like an unknown one.
#[tokio::test]
async fn expired_bootstrap_token_is_invalid() {
    use proto::enrollment_service_server::EnrollmentService as _;

    let (server, repo) = build_enrollment_server().await;
    // sha256("456")
    sqlx::query(
        "INSERT INTO bootstrap_tokens (token_hash, one_time_use, expires_at) \
         VALUES (?, true, strftime('%Y-%m-%dT%H:%M:%SZ', strftime('%s','now') - 3600, 'unixepoch'))",
    )
    .bind("b3a8e0e1f9ab1bfe3a36f231f676f78bb30a519d2b21e6c530c0eee8ebb4a5d0")
    .execute(repo.pool())
    .await
    .unwrap();

    let status = server
        .enroll_node(request_with_peer_serial(
            enroll_payload("456", "node-expired"),
            "node-expired",
            None,
        ))
        .await
        .expect_err("an expired token must not enroll");
    assert_eq!(status.code(), Code::PermissionDenied);
    assert!(
        status.message().starts_with("ENROLLMENT_TOKEN_INVALID:"),
        "got: {}",
        status.message()
    );
}

fn enroll_payload(token: &str, node_id: &str) -> proto::EnrollmentRequest {
    proto::EnrollmentRequest {
        migration_tls: None,
        bootstrap_token: token.into(),
        inventory: Some(proto::NodeInventory {
            live_compute_update_support: false,
            migration_tls: None,
            node_id: node_id.into(),
            hostname: "host-reenroll".into(),
            architecture: "x86_64".into(),
            cpu_threads: 2,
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
            hugepage_inventory: None,
            cpu_topology_inventory: None,
            compute_reservation_support: false,
        }),
        versions: Some(proto::ServiceVersions {
            node_id: node_id.into(),
            chv_agent_version: "1.0.0".into(),
            chv_stord_version: "1.0.0".into(),
            chv_nwd_version: "1.0.0".into(),
            cloud_hypervisor_version: "40.0.0".into(),
            host_bundle_version: "1.2.3".into(),
            feature_capabilities: Vec::new(),
        }),
    }
}

/// A revoked serial must not rotate, even though it still matches the stored
/// active serial. Otherwise a thief holding the stolen certificate could
/// exchange it for a fresh, unrevoked certificate and defeat revocation.
#[tokio::test]
async fn rotate_node_certificate_rejects_revoked_serial() {
    use proto::enrollment_service_server::EnrollmentService as _;

    let (server, repo) = build_enrollment_server_with_revocation(&["old-serial"]).await;
    chv_controlplane_store::CertificateRevocationRepository::new(repo.pool().clone())
        .revoke(&chv_controlplane_store::RevokeCertificateInput {
            certificate_serial: "old-serial",
            node_id: "node-a",
            reason: "host compromise",
            revoked_by: Some("admin"),
            revoked_at: None,
            expires_at: None,
        })
        .await
        .expect("revoke old-serial");

    let req = request_with_peer_serial(
        rotate_payload("node-a", "op-revoked"),
        "node-a",
        Some("old-serial"),
    );

    let status = server
        .rotate_node_certificate(req)
        .await
        .expect_err("revoked serial must not rotate");
    assert_eq!(
        status.code(),
        Code::Unauthenticated,
        "revoked serial must produce unauthenticated; got: {} ({})",
        status.code(),
        status.message()
    );
    assert_eq!(status.message(), "peer certificate is revoked");
    assert_eq!(
        repo.get_certificate_serial(&NodeId::new("node-a").unwrap())
            .await
            .unwrap()
            .as_deref(),
        Some("old-serial"),
        "rejected rotation must leave the stored serial unchanged"
    );
}

/// Production requests without a presented serial (no extension at all) must
/// fail closed even when the node id matches.
#[tokio::test]
async fn rotate_node_certificate_rejects_missing_presented_serial() {
    use proto::enrollment_service_server::EnrollmentService as _;

    let (server, repo) = build_enrollment_server().await;
    let req = request_with_peer(rotate_payload("node-a", "op-missing-serial"), "node-a");

    let status = server
        .rotate_node_certificate(req)
        .await
        .expect_err("missing presented serial must be rejected");
    assert_eq!(status.code(), Code::PermissionDenied);
    assert_eq!(
        repo.get_certificate_serial(&NodeId::new("node-a").unwrap())
            .await
            .unwrap()
            .as_deref(),
        Some("old-serial")
    );
}

/// Explicit `None` serial (extension present but unrepresentable) is equally
/// rejected in production.
#[tokio::test]
async fn rotate_node_certificate_rejects_none_presented_serial() {
    use proto::enrollment_service_server::EnrollmentService as _;

    let (server, _repo) = build_enrollment_server().await;
    let req = request_with_peer_serial(rotate_payload("node-a", "op-none-serial"), "node-a", None);

    let status = server
        .rotate_node_certificate(req)
        .await
        .expect_err("None presented serial must be rejected");
    assert_eq!(status.code(), Code::PermissionDenied);
}

/// A missing node row must still surface NotFound (not a serial/permission
/// error) even when the request is otherwise production-shaped.
#[tokio::test]
async fn rotate_node_certificate_missing_node_returns_not_found() {
    use proto::enrollment_service_server::EnrollmentService as _;

    let (server, _repo) = build_enrollment_server().await;
    let req = request_with_peer_serial(
        rotate_payload("node-missing", "op-missing-node"),
        "node-missing",
        Some("any-serial"),
    );

    let status = server
        .rotate_node_certificate(req)
        .await
        .expect_err("missing node must be rejected");
    assert_eq!(status.code(), Code::NotFound);
}

/// H1 regression: bootstrap-result reports must also be peer-pinned. An
/// attacker holding node-a's cert cannot poison node-b's bootstrap state.
#[tokio::test]
async fn report_bootstrap_result_rejects_peer_node_id_mismatch() {
    use proto::enrollment_service_server::EnrollmentService as _;

    let (server, _repo) = build_enrollment_server().await;

    let payload = proto::ReportBootstrapResultRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-3".into(),
            requested_by: "node-a".into(),
            target_node_id: "node-b".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 0,
        }),
        node_id: "node-b".into(),
        bootstrap_status: "success".into(),
        message: "".into(),
    };

    let req = request_with_peer(payload, "node-a");
    let status = server
        .report_bootstrap_result(req)
        .await
        .expect_err("must reject cross-node bootstrap report");

    assert_eq!(status.code(), Code::PermissionDenied);
}

/// N1 (#661 review): `ReportBootstrapResult` rides the identity-only
/// enrollment interceptor but must still deny a revoked certificate — it
/// upserts node state and is not the token-authenticated enrollment path.
#[tokio::test]
async fn report_bootstrap_result_rejects_revoked_serial() {
    use proto::enrollment_service_server::EnrollmentService as _;

    let (server, _repo) = build_enrollment_server_with_revocation(&["revoked-serial"]).await;

    let payload = proto::ReportBootstrapResultRequest {
        meta: Some(proto::RequestMeta {
            operation_id: "op-revoked-report".into(),
            requested_by: "node-a".into(),
            target_node_id: "node-a".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 0,
        }),
        node_id: "node-a".into(),
        bootstrap_status: "success".into(),
        message: "".into(),
    };

    let req = request_with_peer_serial(payload, "node-a", Some("revoked-serial"));
    let status = server
        .report_bootstrap_result(req)
        .await
        .expect_err("revoked serial must not upsert bootstrap results");

    assert_eq!(status.code(), Code::Unauthenticated);
    assert_eq!(status.message(), "peer certificate is revoked");
}

/// Defense-in-depth: when no peer identity extension is present (i.e. the
/// interceptor did NOT run), the handler must still reject — never silently
/// accept the wire-asserted node_id.
#[tokio::test]
async fn rotate_node_certificate_rejects_when_peer_identity_missing() {
    use proto::enrollment_service_server::EnrollmentService as _;

    let (server, _repo) = build_enrollment_server().await;

    let payload = proto::RotateNodeCertificateRequest {
        migration_tls: None,
        meta: Some(proto::RequestMeta {
            operation_id: "op-4".into(),
            requested_by: "node-a".into(),
            target_node_id: "node-a".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 0,
        }),
        node_id: "node-a".into(),
    };

    // Do NOT insert PeerNodeId — simulate misconfigured server / interceptor bug.
    let req = Request::new(payload);
    let status = server
        .rotate_node_certificate(req)
        .await
        .expect_err("must reject when peer identity absent");
    assert_eq!(status.code(), Code::PermissionDenied);
}

/// Insecure-mode passthrough: when the request carries [`InsecurePeer`]
/// (CHV_ALLOW_INSECURE=1 dev mode), peer verification is intentionally
/// bypassed. Production deployments MUST NOT enable insecure mode, but the
/// new serial is still recorded so dev/test rotation stays coherent.
#[tokio::test]
async fn rotate_node_certificate_insecure_mode_skips_check() {
    use proto::enrollment_service_server::EnrollmentService as _;

    let (server, repo) = build_enrollment_server().await;

    let payload = proto::RotateNodeCertificateRequest {
        migration_tls: None,
        meta: Some(proto::RequestMeta {
            operation_id: "op-5".into(),
            requested_by: "anyone".into(),
            target_node_id: "node-a".into(),
            desired_state_version: "1".into(),
            request_unix_ms: 0,
        }),
        node_id: "node-a".into(),
    };

    let mut req = Request::new(payload);
    req.extensions_mut().insert(InsecurePeer);

    let resp = server
        .rotate_node_certificate(req)
        .await
        .expect("insecure mode must skip peer check");
    let body = resp.into_inner();
    assert!(!body.certificate_pem.is_empty());
    assert_eq!(
        repo.get_certificate_serial(&NodeId::new("node-a").unwrap())
            .await
            .unwrap()
            .as_deref(),
        Some("stub-serial"),
        "insecure rotation must still record the new serial"
    );
}

/// Sanity: the cert parser used by the production interceptor recovers the
/// node_id from the SAN of a CHV-issued cert. (Pairs the unit test in
/// `peer_identity::tests` from a public-API surface.)
#[test]
fn cert_parser_round_trips_node_id() {
    let der = fake_leaf_der("node-x");
    let got = parse_node_id_from_der(&der).expect("parse");
    assert_eq!(got.as_str(), "node-x");
}

/// Interceptor wiring smoke test: in insecure mode, the interceptor inserts
/// `InsecurePeer` into request extensions and lets the request through.
/// Only valid when compiled with the `dev` feature — production builds reject allow_insecure=true.
#[test]
#[cfg(feature = "dev")]
fn interceptor_insecure_mode_marks_request() {
    let interceptor = PeerIdentityInterceptor::new(true, RevocationSnapshot::empty())
        .expect("dev build permits insecure mode");
    let req: Request<()> = Request::new(());
    let out = interceptor.intercept(req).expect("insecure passthrough");
    assert!(out.extensions().get::<InsecurePeer>().is_some());
    assert!(out.extensions().get::<PeerNodeId>().is_none());
}

/// In production mode (mTLS required), a request with no TLS info MUST be
/// rejected by the interceptor — defense-in-depth so handlers never see a
/// production request without a pinned peer identity.
#[test]
fn interceptor_secure_mode_rejects_when_tls_info_absent() {
    let interceptor = PeerIdentityInterceptor::new(false, RevocationSnapshot::empty())
        .expect("secure mode always valid");
    let req: Request<()> = Request::new(());
    let err = interceptor
        .intercept(req)
        .expect_err("must reject when no TLS connect info");
    assert_eq!(err.code(), Code::Unauthenticated);
}

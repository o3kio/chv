//! Service-level enrollment flow coverage (#1350): invitation-bound mTLS
//! `EnrollNode`, token-only CSR `JoinNode`, refusal matrix, and transactional
//! max-use consumption.

use super::*;
use crate::peer_identity::{PeerCertificateClass, CERT_CLASS_OU_BOOTSTRAP, CERT_CLASS_OU_MANAGED};
use chv_controlplane_store::{AuditLogRow, StorePool};
use chv_controlplane_types::domain::NodeId;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use x509_parser::prelude::FromDer;

struct CountingFlowIssuer {
    inner: CaBackedCertificateIssuer,
    node_calls: AtomicUsize,
    bootstrap_calls: AtomicUsize,
    csr_calls: AtomicUsize,
}

impl CountingFlowIssuer {
    fn new(inner: CaBackedCertificateIssuer) -> Self {
        Self {
            inner,
            node_calls: AtomicUsize::new(0),
            bootstrap_calls: AtomicUsize::new(0),
            csr_calls: AtomicUsize::new(0),
        }
    }

    fn total_calls(&self) -> usize {
        self.node_calls.load(Ordering::SeqCst)
            + self.bootstrap_calls.load(Ordering::SeqCst)
            + self.csr_calls.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl CertificateIssuer for CountingFlowIssuer {
    async fn issue_node_identities(
        &self,
        node_id: &NodeId,
        advertise_addr: Option<std::net::IpAddr>,
    ) -> Result<IssuedNodeIdentities, ControlPlaneServiceError> {
        self.node_calls.fetch_add(1, Ordering::SeqCst);
        self.inner
            .issue_node_identities(node_id, advertise_addr)
            .await
    }

    async fn issue_bootstrap_certificate(
        &self,
        node_id: &NodeId,
        ttl: time::Duration,
    ) -> Result<IssuedCertificate, ControlPlaneServiceError> {
        self.bootstrap_calls.fetch_add(1, Ordering::SeqCst);
        self.inner.issue_bootstrap_certificate(node_id, ttl).await
    }

    async fn issue_node_identities_from_csr(
        &self,
        node_id: &NodeId,
        advertise_addr: Option<std::net::IpAddr>,
        client_csr_pem: &[u8],
        server_csr_pem: &[u8],
    ) -> Result<IssuedNodeIdentities, ControlPlaneServiceError> {
        self.csr_calls.fetch_add(1, Ordering::SeqCst);
        self.inner
            .issue_node_identities_from_csr(node_id, advertise_addr, client_csr_pem, server_csr_pem)
            .await
    }
}

struct FlowFixture {
    pool: StorePool,
    service: EnrollmentServiceImplementation,
    enrollment: Arc<NodeEnrollmentService>,
    issuer: Arc<CountingFlowIssuer>,
    cp_server_ca_pem: String,
    cp_client_ca_pem: String,
    node_ca_pem: String,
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

async fn flow_fixture() -> FlowFixture {
    let test_db = chv_controlplane_store::test_util::TestDb::new().await;
    let pool = test_db.pool.clone();

    let (node_ca_pem, node_ca_key_pem) = generate_test_ca("Enrollment Flow Node CA");
    let (cp_server_ca_pem, _) = generate_test_ca("Enrollment Flow CP Server CA");
    let (cp_client_ca_pem, _) = generate_test_ca("Enrollment Flow CP Client CA");
    let issuer = Arc::new(CountingFlowIssuer::new(
        CaBackedCertificateIssuer::new(&node_ca_pem, &node_ca_key_pem).expect("CA-backed issuer"),
    ));

    let service = EnrollmentServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        BootstrapTokenRepository::new(pool.clone()),
        Some(issuer.clone()),
        VtepRepository::new(pool.clone()),
    )
    .with_deployment_topology(DeploymentTopology::MultiHost)
    .with_certificate_revocations(CertificateRevocationRepository::new(pool.clone()))
    .with_node_agent_credentials(NodeAgentCredentialRepository::with_crypto(
        pool.clone(),
        chv_controlplane_store::test_util::test_credential_encryption(),
    ))
    .with_node_enrollment_repository(NodeEnrollmentRepository::new(pool.clone()))
    .with_public_trust(
        Some(cp_server_ca_pem.clone()),
        Some(cp_client_ca_pem.clone()),
        Some(node_ca_pem.clone()),
    );

    let enrollment = Arc::new(
        NodeEnrollmentService::new(
            NodeEnrollmentRepository::new(pool.clone()),
            NodeRepository::new(pool.clone()),
            Some(issuer.clone()),
            Some(CertificateRevocationRepository::new(pool.clone())),
            Some(NodeAgentCredentialRepository::with_crypto(
                pool.clone(),
                chv_controlplane_store::test_util::test_credential_encryption(),
            )),
            DeploymentTopology::MultiHost,
        )
        .with_public_url(Some("https://cp.example.test:8443".into()))
        .with_public_trust(
            Some(cp_server_ca_pem.clone()),
            Some(cp_client_ca_pem.clone()),
            Some(node_ca_pem.clone()),
        ),
    );

    FlowFixture {
        pool,
        service,
        enrollment,
        issuer,
        cp_server_ca_pem,
        cp_client_ca_pem,
        node_ca_pem,
    }
}

fn generate_node_csr(node_id: &str) -> Vec<u8> {
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
        .expect("generate node keypair");
    let dns_name = rcgen::string::Ia5String::try_from(node_id).expect("node id DNS SAN");
    let mut params = rcgen::CertificateParams::default();
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, node_id);
    params.subject_alt_names = vec![rcgen::SanType::DnsName(dns_name)];
    params.is_ca = rcgen::IsCa::NoCa;
    params
        .serialize_request(&key)
        .expect("serialize node CSR")
        .pem()
        .expect("CSR PEM")
        .into_bytes()
}

fn join_request(
    token: &str,
    node_id: &str,
    advertise_addr: &str,
    port: u32,
) -> proto::JoinNodeRequest {
    proto::JoinNodeRequest {
        join_token: token.to_string(),
        node_id: node_id.to_string(),
        advertise_addr: advertise_addr.to_string(),
        inventory: Some(proto::NodeInventory {
            live_compute_update_support: false,
            node_id: String::new(),
            hostname: "host".into(),
            architecture: "x86_64".into(),
            cpu_threads: 8,
            memory_bytes: 4 * 1024 * 1024 * 1024,
            agent_transport: proto::AgentTransport::Tcp as i32,
            agent_advertise_addr: String::new(),
            agent_grpc_port: port,
            ..Default::default()
        }),
        versions: Some(enrollment_versions(node_id)),
        client_csr_pem: generate_node_csr(node_id),
        server_csr_pem: generate_node_csr(node_id),
        migration_tls: None,
    }
}

fn enrollment_versions(node_id: &str) -> proto::ServiceVersions {
    proto::ServiceVersions {
        node_id: node_id.into(),
        chv_agent_version: "1.0.0".into(),
        chv_stord_version: "1.0.0".into(),
        chv_nwd_version: "1.0.0".into(),
        cloud_hypervisor_version: "40.0.0".into(),
        host_bundle_version: "1.2.3".into(),
        feature_capabilities: Vec::new(),
    }
}

fn invitation_enrollment_request(
    node_id: &str,
    advertise_addr: &str,
    token: &str,
) -> proto::EnrollmentRequest {
    let mut request = enrollment_request(node_id, proto::AgentTransport::Tcp, advertise_addr, 9443);
    request.bootstrap_token = token.to_string();
    request
}

fn assert_permission_denied<T: std::fmt::Debug>(
    result: Result<T, ControlPlaneServiceError>,
    needle: &str,
) {
    match result {
        Err(ControlPlaneServiceError::PermissionDenied(message)) => {
            assert!(
                message.contains(needle),
                "expected denial containing {needle:?}, got {message:?}"
            );
        }
        other => panic!("expected permission denied containing {needle:?}, got {other:?}"),
    }
}

fn certificate_ous(pem: &[u8]) -> Vec<String> {
    let der = leaf_der(pem);
    let (_, cert) =
        x509_parser::certificate::X509Certificate::from_der(&der).expect("parse leaf certificate");
    cert.subject()
        .iter_organizational_unit()
        .filter_map(|ou| ou.as_str().ok().map(str::to_string))
        .collect()
}

fn certificate_eku_client_auth_only(pem: &[u8]) -> bool {
    let der = leaf_der(pem);
    let (_, cert) =
        x509_parser::certificate::X509Certificate::from_der(&der).expect("parse leaf certificate");
    let eku = cert
        .extended_key_usage()
        .expect("parse EKU")
        .expect("certificate carries EKU")
        .value;
    eku.client_auth && !eku.server_auth
}

async fn create_invitation(
    fixture: &FlowFixture,
    node_id: &str,
    advertise_addr: &str,
) -> CreatedInvitation {
    fixture
        .enrollment
        .create_invitation(
            CreateInvitationRequest {
                node_id: node_id.into(),
                display_name: Some("Flow Test Host".into()),
                expected_advertise_addr: advertise_addr.into(),
                expires_in_seconds: Some(900),
            },
            "admin",
            None,
        )
        .await
        .expect("create invitation")
}

async fn create_join_token(
    fixture: &FlowFixture,
    label: &str,
    intended_node_id: Option<&str>,
    max_uses: i64,
) -> CreatedJoinToken {
    fixture
        .enrollment
        .create_join_token(
            CreateJoinTokenRequest {
                label: label.into(),
                intended_node_id: intended_node_id.map(str::to_string),
                ttl_seconds: Some(900),
                max_uses: Some(max_uses),
            },
            "admin",
            None,
        )
        .await
        .expect("create join token")
}

async fn node_count(pool: &StorePool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM nodes")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn revocation_reason(pool: &StorePool, serial: &str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT reason FROM node_certificate_revocations WHERE certificate_serial = ?",
    )
    .bind(serial)
    .fetch_optional(pool)
    .await
    .unwrap()
}

async fn join_token_use_count(pool: &StorePool, token_id: &str) -> i64 {
    sqlx::query_scalar("SELECT use_count FROM node_join_tokens WHERE token_id = ?")
        .bind(token_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn invitation_enroll_node_binds_token_node_serial_address_and_class() {
    let fixture = flow_fixture().await;
    let created = create_invitation(&fixture, "hv-inv-01", "192.0.2.30").await;
    let invitation_id = created.invitation.invitation_id.clone();
    let token = created.join_bundle.bootstrap_token.clone();
    let serial = created.join_bundle.bootstrap_certificate_serial.clone();
    assert_eq!(serial.len(), 8);
    let bootstrap_ous = certificate_ous(created.join_bundle.bootstrap_certificate_pem.as_bytes());
    assert!(bootstrap_ous.iter().any(|ou| ou == CERT_CLASS_OU_BOOTSTRAP));
    assert!(!bootstrap_ous.iter().any(|ou| ou == CERT_CLASS_OU_MANAGED));
    assert!(certificate_eku_client_auth_only(
        created.join_bundle.bootstrap_certificate_pem.as_bytes()
    ));

    // Wrong advertise address: refusal before token consumption or issuance,
    // invitation remains pending and no node row appears.
    let request = invitation_enrollment_request("hv-inv-01", "192.0.2.99", &token);
    assert_permission_denied(
        fixture
            .service
            .enroll_node_with_peer(
                request,
                None,
                None,
                Some(serial.clone()),
                Some(PeerCertificateClass::Bootstrap),
            )
            .await,
        "NODE_ENROLLMENT_ADVERTISE_MISMATCH",
    );
    assert_eq!(node_count(&fixture.pool).await, 0);

    // Wrong node id with the right token: refused.
    let request = invitation_enrollment_request("hv-other", "192.0.2.30", &token);
    assert_permission_denied(
        fixture
            .service
            .enroll_node_with_peer(
                request,
                None,
                None,
                Some(serial.clone()),
                Some(PeerCertificateClass::Bootstrap),
            )
            .await,
        "ENROLLMENT_TOKEN_NODE_MISMATCH",
    );

    // Managed / unmarked legacy certificate classes cannot present an
    // invitation token on EnrollNode.
    let request = invitation_enrollment_request("hv-inv-01", "192.0.2.30", &token);
    assert_permission_denied(
        fixture
            .service
            .enroll_node_with_peer(
                request,
                None,
                None,
                Some(serial.clone()),
                Some(PeerCertificateClass::Managed),
            )
            .await,
        "ENROLLMENT_CERT_CLASS_INVALID",
    );

    let request = invitation_enrollment_request("hv-inv-01", "192.0.2.30", &token);
    assert_permission_denied(
        fixture
            .service
            .enroll_node_with_peer(
                request,
                None,
                None,
                Some(serial.clone()),
                Some(PeerCertificateClass::LegacyUnmarked),
            )
            .await,
        "ENROLLMENT_CERT_CLASS_INVALID",
    );

    // A bootstrap-class leaf with the wrong serial is retired/refused.
    let request = invitation_enrollment_request("hv-inv-01", "192.0.2.30", &token);
    assert_permission_denied(
        fixture
            .service
            .enroll_node_with_peer(
                request,
                None,
                None,
                Some("deadbeef".into()),
                Some(PeerCertificateClass::Bootstrap),
            )
            .await,
        "ENROLLMENT_BOOTSTRAP_CERT_RETIRED",
    );

    // None of the refusals consumed the invitation or its token.
    let invitation = fixture
        .enrollment
        .get_invitation(&invitation_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(invitation.status, "pending");
    assert!(invitation.consumed_at.is_none());
    let used_at: Option<String> =
        sqlx::query_scalar("SELECT used_at FROM bootstrap_tokens WHERE invitation_id = ?")
            .bind(&invitation_id)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert!(used_at.is_none());

    // Correct bootstrap class + serial + matching node/address succeeds.
    let request = invitation_enrollment_request("hv-inv-01", "192.0.2.30", &token);
    let response = fixture
        .service
        .enroll_node_with_peer(
            request,
            None,
            None,
            Some(serial.clone()),
            Some(PeerCertificateClass::Bootstrap),
        )
        .await
        .expect("invitation enrollment succeeds");
    assert_eq!(response.issued_node_id, "hv-inv-01");
    assert_eq!(response.node_credential_audience, "chv:agent:hv-inv-01");
    assert!(!response.node_credential_secret.is_empty());
    assert!(!response.private_key_pem.is_empty());
    let managed_ous = certificate_ous(&response.certificate_pem);
    assert!(managed_ous.iter().any(|ou| ou == CERT_CLASS_OU_MANAGED));
    assert!(!managed_ous.iter().any(|ou| ou == CERT_CLASS_OU_BOOTSTRAP));
    assert_eq!(
        revocation_reason(&fixture.pool, &serial).await.as_deref(),
        Some("enrollment_invitation_consumed")
    );

    let invitation = fixture
        .enrollment
        .get_invitation(&invitation_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(invitation.status, "consumed");
    assert_eq!(invitation.consumed_by_node_id.as_deref(), Some("hv-inv-01"));

    let stored_serial: Option<String> =
        sqlx::query_scalar("SELECT certificate_serial FROM nodes WHERE node_id = ?")
            .bind("hv-inv-01")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    let issued_serial = crate::parse_serial_from_der(&leaf_der(&response.certificate_pem))
        .unwrap()
        .expect("issued certificate has serial");
    assert_eq!(stored_serial.as_deref(), Some(issued_serial.as_str()));

    // Credential at rest is encrypted, not the plaintext secret.
    let (stored_ciphertext, stored_audience): (String, String) = sqlx::query_as(
        "SELECT secret_ciphertext, audience FROM node_agent_credentials \
         WHERE node_id = ? AND revoked_at IS NULL",
    )
    .bind("hv-inv-01")
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(stored_audience, "chv:agent:hv-inv-01");
    assert_ne!(stored_ciphertext, response.node_credential_secret);

    // Replay of the consumed invitation token is refused without overwriting
    // the enrolled node.
    let request = invitation_enrollment_request("hv-inv-01", "192.0.2.30", &token);
    assert_permission_denied(
        fixture
            .service
            .enroll_node_with_peer(
                request,
                None,
                None,
                Some(serial.clone()),
                Some(PeerCertificateClass::Bootstrap),
            )
            .await,
        "ENROLLMENT_TOKEN_INVALID",
    );
    assert_eq!(node_count(&fixture.pool).await, 1);
    let unchanged_serial: Option<String> =
        sqlx::query_scalar("SELECT certificate_serial FROM nodes WHERE node_id = ?")
            .bind("hv-inv-01")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(unchanged_serial.as_deref(), Some(issued_serial.as_str()));

    // Invitation and join-token rows hold only hashes, never plaintext
    // secrets.
    let invitation_row: String = sqlx::query_scalar(
        "SELECT invitation_id || '|' || token_hash || '|' || COALESCE(display_name,'') \
         FROM node_enrollment_invitations WHERE invitation_id = ?",
    )
    .bind(&invitation_id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert!(!invitation_row.contains(&token));
    assert!(!invitation_row.contains("PRIVATE KEY"));
    assert!(!invitation_row.contains(&response.node_credential_secret));
}

#[tokio::test]
async fn cancelled_and_expired_invitations_retire_tokens_and_bootstrap_serials() {
    let fixture = flow_fixture().await;

    // Cancel path: synchronous token revocation + serial retirement.
    let cancelled = create_invitation(&fixture, "hv-cancel-01", "192.0.2.31").await;
    let cancel_id = cancelled.invitation.invitation_id.clone();
    let cancel_token = cancelled.join_bundle.bootstrap_token.clone();
    let cancel_serial = cancelled.join_bundle.bootstrap_certificate_serial.clone();
    let outcome = fixture
        .enrollment
        .cancel_invitation(&cancel_id, "admin", Some("test cancel"), None)
        .await
        .expect("cancel invitation");
    assert!(outcome.changed);
    assert_eq!(outcome.invitation.status, "cancelled");
    assert_eq!(
        revocation_reason(&fixture.pool, &cancel_serial)
            .await
            .as_deref(),
        Some("enrollment_invitation_cancelled")
    );
    let revoked_at: Option<String> =
        sqlx::query_scalar("SELECT revoked_at FROM bootstrap_tokens WHERE invitation_id = ?")
            .bind(&cancel_id)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert!(revoked_at.is_some());
    assert_permission_denied(
        fixture
            .service
            .authorize_enroll_peer(
                &NodeId::new("hv-cancel-01").unwrap(),
                Some(&cancel_serial),
                PeerCertificateClass::Bootstrap,
            )
            .await,
        "ENROLLMENT_BOOTSTRAP_CERT_RETIRED",
    );
    let request = invitation_enrollment_request("hv-cancel-01", "192.0.2.31", &cancel_token);
    assert_permission_denied(
        fixture
            .service
            .enroll_node_with_peer(
                request,
                None,
                None,
                Some(cancel_serial.clone()),
                Some(PeerCertificateClass::Bootstrap),
            )
            .await,
        "ENROLLMENT_TOKEN_INVALID",
    );
    assert_eq!(node_count(&fixture.pool).await, 0);

    // Expiry sweep transitions pending -> expired and synchronously retires
    // the token and bootstrap serial.
    let expired = create_invitation(&fixture, "hv-exp-01", "192.0.2.32").await;
    let expired_id = expired.invitation.invitation_id.clone();
    let expired_token = expired.join_bundle.bootstrap_token.clone();
    let expired_serial = expired.join_bundle.bootstrap_certificate_serial.clone();
    sqlx::query(
        "UPDATE node_enrollment_invitations \
         SET expires_at = '2000-01-01T00:00:00Z', \
             bootstrap_not_after = '2000-01-01T00:00:00Z' \
         WHERE invitation_id = ?",
    )
    .bind(&expired_id)
    .execute(&fixture.pool)
    .await
    .unwrap();
    fixture
        .enrollment
        .repo()
        .sweep_expired()
        .await
        .expect("sweep expired invitations");
    let expired_view = fixture
        .enrollment
        .get_invitation(&expired_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(expired_view.status, "expired");
    assert_eq!(
        revocation_reason(&fixture.pool, &expired_serial)
            .await
            .as_deref(),
        Some("enrollment_invitation_expired")
    );
    let request = invitation_enrollment_request("hv-exp-01", "192.0.2.32", &expired_token);
    assert_permission_denied(
        fixture
            .service
            .enroll_node_with_peer(
                request,
                None,
                None,
                Some(expired_serial.clone()),
                Some(PeerCertificateClass::Bootstrap),
            )
            .await,
        "ENROLLMENT_TOKEN_INVALID",
    );
    assert_eq!(node_count(&fixture.pool).await, 0);
}

#[tokio::test]
async fn certificate_class_policy_is_managed_only_for_rotation_and_legacy_gate_is_explicit() {
    let fixture = flow_fixture().await;
    let node_id = NodeId::new("hv-class-01").unwrap();

    // Non-strict compatibility default: unmarked legacy leaves remain
    // accepted on EnrollNode so rolling upgrades do not break existing nodes.
    fixture
        .service
        .authorize_enroll_peer(
            &node_id,
            Some("abcd1234"),
            PeerCertificateClass::LegacyUnmarked,
        )
        .await
        .expect("legacy compatibility window open by default");
    fixture
        .service
        .authorize_managed_peer(PeerCertificateClass::LegacyUnmarked)
        .await
        .expect("legacy compatibility window open for managed-only RPCs");

    // Managed leaves are never accepted for EnrollNode; bootstrap leaves are
    // never accepted for steady-state/rotation RPCs.
    assert_permission_denied(
        fixture
            .service
            .authorize_enroll_peer(&node_id, Some("abcd1234"), PeerCertificateClass::Managed)
            .await,
        "ENROLLMENT_CERT_CLASS_INVALID",
    );
    assert_permission_denied(
        fixture
            .service
            .authorize_managed_peer(PeerCertificateClass::Bootstrap)
            .await,
        "ENROLLMENT_CERT_CLASS_INVALID",
    );
    fixture
        .service
        .authorize_managed_peer(PeerCertificateClass::Managed)
        .await
        .expect("managed identities allowed for steady-state RPCs");

    // Explicit strict gate closes the legacy compatibility window everywhere.
    let strict = fixture
        .service
        .clone()
        .with_strict_certificate_classes(true);
    assert_permission_denied(
        strict
            .authorize_enroll_peer(
                &node_id,
                Some("abcd1234"),
                PeerCertificateClass::LegacyUnmarked,
            )
            .await,
        "ENROLLMENT_CERT_CLASS_INVALID",
    );
    assert_permission_denied(
        strict
            .authorize_managed_peer(PeerCertificateClass::LegacyUnmarked)
            .await,
        "ENROLLMENT_CERT_CLASS_INVALID",
    );
}

async fn seed_node(pool: &StorePool, node_id: &str, serial: &str) {
    // Serial issuance is globally unique in the store, so multiple seeded
    // nodes in one fixture must not share a synthetic server serial.
    seed_node_with_certificate_serial(&NodeRepository::new(pool.clone()), node_id, Some(serial))
        .await;
}

async fn tombstone_node_row(pool: &StorePool, node_id: &str) {
    sqlx::query("UPDATE nodes SET removed_at = '2026-12-29T00:00:00Z' WHERE node_id = ?")
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
}

async fn node_credential_count(pool: &StorePool, node_id: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM node_agent_credentials WHERE node_id = ?")
        .bind(node_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn invitation_enroll_node_refuses_active_and_tombstoned_before_issuance() {
    let fixture = flow_fixture().await;

    // An identity that becomes active after invitation creation must be
    // refused before token consumption or certificate issuance, without
    // overwriting the live node.
    let active = create_invitation(&fixture, "hv-active-01", "192.0.2.50").await;
    let active_id = active.invitation.invitation_id.clone();
    let active_token = active.join_bundle.bootstrap_token.clone();
    let active_serial = active.join_bundle.bootstrap_certificate_serial.clone();
    seed_node(&fixture.pool, "hv-active-01", "a1b2c3d4").await;
    let baseline_calls = fixture.issuer.total_calls();
    let request = invitation_enrollment_request("hv-active-01", "192.0.2.50", &active_token);
    let error = fixture
        .service
        .enroll_node_with_peer(
            request,
            None,
            None,
            Some(active_serial.clone()),
            Some(PeerCertificateClass::Bootstrap),
        )
        .await
        .expect_err("active node must be refused before issuance");
    match error {
        ControlPlaneServiceError::Conflict(message) => assert!(
            message.contains("NODE_ENROLLMENT_NODE_EXISTS"),
            "unexpected conflict: {message}"
        ),
        other => panic!("expected Conflict, got {other:?}"),
    }
    assert_eq!(
        fixture.issuer.total_calls(),
        baseline_calls,
        "active-node refusal must not reach certificate issuance"
    );
    assert_eq!(
        bootstrap_token_used_at(&fixture.pool, &active_id).await,
        None
    );
    assert_eq!(
        fixture
            .enrollment
            .get_invitation(&active_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        "pending"
    );
    assert_eq!(
        node_credential_count(&fixture.pool, "hv-active-01").await,
        0
    );
    let stored_serial: Option<String> =
        sqlx::query_scalar("SELECT certificate_serial FROM nodes WHERE node_id = ?")
            .bind("hv-active-01")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(stored_serial.as_deref(), Some("a1b2c3d4"));

    // Creating a fresh invitation for an already active or tombstoned node
    // fails before minting a bootstrap certificate.
    let baseline_calls = fixture.issuer.total_calls();
    let active_create = fixture
        .enrollment
        .create_invitation(
            CreateInvitationRequest {
                node_id: "hv-active-01".into(),
                display_name: None,
                expected_advertise_addr: "192.0.2.51".into(),
                expires_in_seconds: Some(900),
            },
            "admin",
            None,
        )
        .await
        .expect_err("active node invitation must be refused");
    assert!(matches!(
        active_create,
        ControlPlaneServiceError::ClusterApi { status: 409, ref code, .. }
            if code == "NODE_ENROLLMENT_NODE_EXISTS"
    ));
    assert_eq!(fixture.issuer.total_calls(), baseline_calls);

    seed_node(&fixture.pool, "hv-tomb-01", "b1b2c3d4").await;
    tombstone_node_row(&fixture.pool, "hv-tomb-01").await;
    let baseline_calls = fixture.issuer.total_calls();
    let tomb_create = fixture
        .enrollment
        .create_invitation(
            CreateInvitationRequest {
                node_id: "hv-tomb-01".into(),
                display_name: None,
                expected_advertise_addr: "192.0.2.52".into(),
                expires_in_seconds: Some(900),
            },
            "admin",
            None,
        )
        .await
        .expect_err("tombstoned node invitation must be refused");
    assert!(matches!(
        tomb_create,
        ControlPlaneServiceError::ClusterApi { status: 409, ref code, .. }
            if code == "NODE_ENROLLMENT_TOMBSTONED"
    ));
    assert_eq!(fixture.issuer.total_calls(), baseline_calls);

    // An invitation whose node is tombstoned before redemption is refused
    // before issuance and leaves the invitation pending/usable.
    let tomb = create_invitation(&fixture, "hv-tomb-02", "192.0.2.53").await;
    let tomb_id = tomb.invitation.invitation_id.clone();
    let tomb_token = tomb.join_bundle.bootstrap_token.clone();
    let tomb_serial = tomb.join_bundle.bootstrap_certificate_serial.clone();
    seed_node(&fixture.pool, "hv-tomb-02", "c1b2c3d4").await;
    tombstone_node_row(&fixture.pool, "hv-tomb-02").await;
    let baseline_calls = fixture.issuer.total_calls();
    let request = invitation_enrollment_request("hv-tomb-02", "192.0.2.53", &tomb_token);
    let error = fixture
        .service
        .enroll_node_with_peer(
            request,
            None,
            None,
            Some(tomb_serial.clone()),
            Some(PeerCertificateClass::Bootstrap),
        )
        .await
        .expect_err("tombstoned node must be refused before issuance");
    match error {
        ControlPlaneServiceError::Conflict(message) => assert!(
            message.contains("NODE_ENROLLMENT_TOMBSTONED"),
            "unexpected conflict: {message}"
        ),
        other => panic!("expected Conflict, got {other:?}"),
    }
    assert_eq!(fixture.issuer.total_calls(), baseline_calls);
    assert_eq!(bootstrap_token_used_at(&fixture.pool, &tomb_id).await, None);
    assert_eq!(
        fixture
            .enrollment
            .get_invitation(&tomb_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        "pending"
    );
    assert_eq!(node_credential_count(&fixture.pool, "hv-tomb-02").await, 0);
}

async fn bootstrap_token_used_at(pool: &StorePool, invitation_id: &str) -> Option<String> {
    sqlx::query_scalar("SELECT used_at FROM bootstrap_tokens WHERE invitation_id = ?")
        .bind(invitation_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn join_node_rejects_strict_node_ids_and_refuses_active_or_tombstoned_before_issuance() {
    let fixture = flow_fixture().await;
    let token = create_join_token(&fixture, "preflight", None, 5).await;

    // JoinNode uses the strict shared node-id contract, not the looser legacy
    // EnrollNode compatibility shape.
    for invalid_node_id in ["-leading", "bad/id", "trailing-"] {
        let request = join_request(&token.token, invalid_node_id, "192.0.2.54", 9443);
        let error = fixture
            .service
            .join_node(request, None, None)
            .await
            .expect_err("invalid node id must be rejected");
        match error {
            ControlPlaneServiceError::ClusterApi {
                status: 400, code, ..
            } => {
                assert_eq!(code, "NODE_ENROLLMENT_ID_INVALID")
            }
            other => panic!("expected NODE_ENROLLMENT_ID_INVALID, got {other:?}"),
        }
    }
    assert_eq!(
        join_token_use_count(&fixture.pool, &token.token_id).await,
        0
    );
    assert_eq!(fixture.issuer.total_calls(), 0);

    // Active node: token preflight succeeds, node-state preflight refuses,
    // and neither CSR signing nor use consumption happens.
    seed_node(&fixture.pool, "hv-join-active", "d1b2c3d4").await;
    let request = join_request(&token.token, "hv-join-active", "192.0.2.55", 9443);
    let error = fixture
        .service
        .join_node(request, None, None)
        .await
        .expect_err("active node must be refused before issuance");
    match error {
        ControlPlaneServiceError::Conflict(message) => assert!(
            message.contains("NODE_ENROLLMENT_NODE_EXISTS"),
            "unexpected conflict: {message}"
        ),
        other => panic!("expected Conflict, got {other:?}"),
    }
    assert_eq!(fixture.issuer.total_calls(), 0);
    assert_eq!(
        join_token_use_count(&fixture.pool, &token.token_id).await,
        0
    );
    assert_eq!(
        node_credential_count(&fixture.pool, "hv-join-active").await,
        0
    );
    let stored_serial: Option<String> =
        sqlx::query_scalar("SELECT certificate_serial FROM nodes WHERE node_id = ?")
            .bind("hv-join-active")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(stored_serial.as_deref(), Some("d1b2c3d4"));

    seed_node(&fixture.pool, "hv-join-tomb", "e1b2c3d4").await;
    tombstone_node_row(&fixture.pool, "hv-join-tomb").await;
    let request = join_request(&token.token, "hv-join-tomb", "192.0.2.56", 9443);
    let error = fixture
        .service
        .join_node(request, None, None)
        .await
        .expect_err("tombstoned node must be refused before issuance");
    match error {
        ControlPlaneServiceError::Conflict(message) => assert!(
            message.contains("NODE_ENROLLMENT_TOMBSTONED"),
            "unexpected conflict: {message}"
        ),
        other => panic!("expected Conflict, got {other:?}"),
    }
    assert_eq!(fixture.issuer.total_calls(), 0);
    assert_eq!(
        join_token_use_count(&fixture.pool, &token.token_id).await,
        0
    );
    assert_eq!(
        node_credential_count(&fixture.pool, "hv-join-tomb").await,
        0
    );

    // The same token remains fully usable for a fresh identity.
    let request = join_request(&token.token, "hv-join-fresh", "192.0.2.57", 9443);
    let response = fixture
        .service
        .join_node(request, None, None)
        .await
        .expect("fresh node join succeeds after preflight refusals");
    assert_eq!(response.issued_node_id, "hv-join-fresh");
    assert_eq!(
        join_token_use_count(&fixture.pool, &token.token_id).await,
        1
    );
    assert_eq!(fixture.issuer.total_calls(), 1);
}

#[tokio::test]
async fn join_node_token_only_csr_enrollment_is_once_only_and_refuses_revoked_or_mismatched() {
    let fixture = flow_fixture().await;

    // Trust discovery exposes only the three public CA PEMs.
    let trust = fixture
        .service
        .enrollment_trust()
        .await
        .expect("trust discovery available");
    assert_eq!(
        String::from_utf8(trust.cp_server_ca_pem).unwrap(),
        fixture.cp_server_ca_pem
    );
    assert_eq!(
        String::from_utf8(trust.cp_client_ca_pem).unwrap(),
        fixture.cp_client_ca_pem
    );
    assert_eq!(
        String::from_utf8(trust.node_ca_pem).unwrap(),
        fixture.node_ca_pem
    );

    let token = create_join_token(&fixture, "rack-a", Some("hv-join-01"), 1).await;
    assert!(token.token.starts_with("chv_jtok_"));
    assert_eq!(token.token.len(), "chv_jtok_".len() + 64);
    assert!(token.one_liner.contains("--node-id 'hv-join-01'"));

    // Node mismatch is refused before consuming the token use.
    let wrong_node = join_request(&token.token, "hv-other", "192.0.2.41", 9443);
    assert_permission_denied(
        fixture.service.join_node(wrong_node, None, None).await,
        "ENROLLMENT_TOKEN_INVALID",
    );
    assert_eq!(
        join_token_use_count(&fixture.pool, &token.token_id).await,
        0
    );
    assert_eq!(node_count(&fixture.pool).await, 0);

    // Wrong advertised address is refused before token consumption.
    let bad_addr = join_request(&token.token, "hv-join-01", "127.0.0.1", 9443);
    let bad_addr_error = fixture.service.join_node(bad_addr, None, None).await;
    assert!(
        bad_addr_error.is_err(),
        "loopback advertise address must be refused"
    );
    assert_eq!(
        join_token_use_count(&fixture.pool, &token.token_id).await,
        0
    );

    // Correct node/token: CSRs are signed, private keys never come back, and
    // a bound per-node credential is issued once.
    let request = join_request(&token.token, "hv-join-01", "192.0.2.41", 9443);
    let response = fixture
        .service
        .join_node(request, None, None)
        .await
        .expect("join node succeeds");
    assert_eq!(response.issued_node_id, "hv-join-01");
    assert_eq!(response.node_credential_audience, "chv:agent:hv-join-01");
    assert!(!response.node_credential_secret.is_empty());
    assert_eq!(response.node_credential_epoch, 1);
    assert!(!response.certificate_pem.is_empty());
    assert!(!response.server_certificate_pem.is_empty());
    assert!(!response.ca_pem.is_empty());
    assert!(
        !response
            .certificate_pem
            .windows(11)
            .any(|w| w == b"PRIVATE KEY"),
        "JoinNode must never return private keys"
    );
    assert!(
        !response
            .server_certificate_pem
            .windows(11)
            .any(|w| w == b"PRIVATE KEY"),
        "JoinNode must never return server private keys"
    );

    // Returned managed certificates carry the managed marker and proper EKU /
    // SAN bindings; private key PEMs stay empty by construction.
    let client_ous = certificate_ous(&response.certificate_pem);
    assert!(client_ous.iter().any(|ou| ou == CERT_CLASS_OU_MANAGED));
    assert!(!client_ous.iter().any(|ou| ou == CERT_CLASS_OU_BOOTSTRAP));
    let server_ous = certificate_ous(&response.server_certificate_pem);
    assert!(server_ous.iter().any(|ou| ou == CERT_CLASS_OU_MANAGED));
    let client_der = leaf_der(&response.certificate_pem);
    let (_, client_cert) =
        x509_parser::certificate::X509Certificate::from_der(&client_der).unwrap();
    assert_eq!(first_dns_name(&client_cert), "hv-join-01");
    let server_der = leaf_der(&response.server_certificate_pem);
    let (_, server_cert) =
        x509_parser::certificate::X509Certificate::from_der(&server_der).unwrap();
    assert_eq!(first_dns_name(&server_cert), "hv-join-01");
    assert_eq!(
        ip_sans(&server_cert),
        vec![std::net::Ipv4Addr::new(192, 0, 2, 41).octets().to_vec()]
    );

    // Token use consumed exactly once, node persisted with issued serials.
    assert_eq!(
        join_token_use_count(&fixture.pool, &token.token_id).await,
        1
    );
    let node = NodeRepository::new(fixture.pool.clone())
        .get_node_transport(&NodeId::new("hv-join-01").unwrap())
        .await
        .expect("node transport persisted");
    assert_eq!(node.agent_transport, "tcp");
    assert_eq!(node.agent_grpc_address.as_deref(), Some("192.0.2.41"));
    assert_eq!(node.agent_grpc_port, Some(9443));
    assert_eq!(node.agent_advertise_addr.as_deref(), Some("192.0.2.41"));

    let stored_hash: String =
        sqlx::query_scalar("SELECT token_hash FROM node_join_tokens WHERE token_id = ?")
            .bind(&token.token_id)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(stored_hash, chv_common::sha256_hex(&token.token));
    assert_ne!(stored_hash, token.token);
    let join_row: String = sqlx::query_scalar(
        "SELECT token_id || '|' || token_hash || '|' || label || '|' || COALESCE(intended_node_id,'') \
         FROM node_join_tokens WHERE token_id = ?",
    )
    .bind(&token.token_id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert!(!join_row.contains(&token.token));
    assert!(!join_row.contains(&response.node_credential_secret));

    // Replaying the exhausted one-time token (same node or different node) is
    // refused and leaves the cluster unchanged.
    let replay_same = join_request(&token.token, "hv-join-01", "192.0.2.41", 9443);
    assert_permission_denied(
        fixture.service.join_node(replay_same, None, None).await,
        "ENROLLMENT_TOKEN_INVALID",
    );
    let replay_other = join_request(&token.token, "hv-join-02", "192.0.2.42", 9443);
    assert_permission_denied(
        fixture.service.join_node(replay_other, None, None).await,
        "ENROLLMENT_TOKEN_INVALID",
    );
    assert_eq!(node_count(&fixture.pool).await, 1);

    // Revoked-but-unused token is refused with zero use consumption.
    let revoked = create_join_token(&fixture, "revoked", Some("hv-revoked-01"), 1).await;
    let revoked_outcome = fixture
        .enrollment
        .revoke_join_token(&revoked.token_id, "admin", Some("lot changed"), None)
        .await
        .expect("revoke join token");
    assert!(revoked_outcome.1);
    let revoked_request = join_request(&revoked.token, "hv-revoked-01", "192.0.2.43", 9443);
    assert_permission_denied(
        fixture.service.join_node(revoked_request, None, None).await,
        "ENROLLMENT_TOKEN_INVALID",
    );
    assert_eq!(
        join_token_use_count(&fixture.pool, &revoked.token_id).await,
        0
    );
    assert_eq!(node_count(&fixture.pool).await, 1);
}

#[tokio::test]
async fn concurrent_join_node_consumes_at_most_max_uses_and_writes_only_winners() {
    let fixture = flow_fixture().await;
    let token = create_join_token(&fixture, "burst", None, 2).await;

    let mut handles = Vec::new();
    for index in 0..5u8 {
        let service = fixture.service.clone();
        let token_value = token.token.clone();
        let node_id = format!("hv-burst-{index}");
        let advertise_addr = format!("192.0.2.{}", 60 + index);
        handles.push(tokio::spawn(async move {
            let request = join_request(&token_value, &node_id, &advertise_addr, 9443);
            let result = service.join_node(request, None, None).await;
            (node_id, result)
        }));
    }

    let mut successes = Vec::new();
    let mut denied = Vec::new();
    for handle in handles {
        let (node_id, result) = handle.await.expect("join task");
        match result {
            Ok(response) => {
                assert_eq!(response.issued_node_id, node_id);
                assert_eq!(
                    response.node_credential_audience,
                    format!("chv:agent:{node_id}")
                );
                successes.push(node_id);
            }
            Err(ControlPlaneServiceError::PermissionDenied(message)) => {
                assert!(
                    message.contains("ENROLLMENT_TOKEN_INVALID"),
                    "unexpected denial: {message}"
                );
                denied.push(node_id);
            }
            Err(other) => panic!("unexpected join error for {node_id}: {other:?}"),
        }
    }
    assert_eq!(successes.len(), 2, "exactly max_uses=2 joins may commit");
    assert_eq!(denied.len(), 3, "the remaining attempts must fail closed");
    assert_eq!(
        join_token_use_count(&fixture.pool, &token.token_id).await,
        2
    );
    assert_eq!(node_count(&fixture.pool).await, 2);

    for node_id in &successes {
        let active_credentials: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM node_agent_credentials WHERE node_id = ? AND revoked_at IS NULL",
        )
        .bind(node_id)
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
        assert_eq!(active_credentials, 1);
    }
    for node_id in &denied {
        let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM nodes WHERE node_id = ?")
            .bind(node_id)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
        assert_eq!(exists, 0, "denied node {node_id} must not have a row");
    }

    // The token secret appears nowhere in persistence or audit tables.
    let all_join_columns: String = sqlx::query_scalar(
        "SELECT COALESCE(GROUP_CONCAT(token_id || token_hash || label || \
         COALESCE(intended_node_id,'') || COALESCE(last_used_at,'') || \
         COALESCE(revoked_at,''), '|'), '') FROM node_join_tokens",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert!(!all_join_columns.contains(&token.token));
    let audit_rows: Vec<AuditLogRow> = sqlx::query_as::<_, AuditLogRow>("SELECT * FROM audit_log")
        .fetch_all(&fixture.pool)
        .await
        .unwrap();
    assert!(audit_rows
        .iter()
        .all(|row| !row.metadata.contains(&token.token)));
}

fn enrollment_service_with_trust(
    fixture: &FlowFixture,
    cp_server_ca_pem: String,
    cp_client_ca_pem: String,
    node_ca_pem: String,
    issuer: Arc<dyn CertificateIssuer>,
) -> NodeEnrollmentService {
    NodeEnrollmentService::new(
        NodeEnrollmentRepository::new(fixture.pool.clone()),
        NodeRepository::new(fixture.pool.clone()),
        Some(issuer),
        Some(CertificateRevocationRepository::new(fixture.pool.clone())),
        Some(NodeAgentCredentialRepository::with_crypto(
            fixture.pool.clone(),
            chv_controlplane_store::test_util::test_credential_encryption(),
        )),
        DeploymentTopology::MultiHost,
    )
    .with_public_url(Some("https://cp.example.test:8443".into()))
    .with_public_trust(
        Some(cp_server_ca_pem),
        Some(cp_client_ca_pem),
        Some(node_ca_pem),
    )
}

struct InvalidUtf8Issuer {
    certificate_pem: Vec<u8>,
    private_key_pem: Vec<u8>,
    serial: String,
}

#[async_trait::async_trait]
impl CertificateIssuer for InvalidUtf8Issuer {
    async fn issue_node_identities(
        &self,
        _node_id: &NodeId,
        _advertise_addr: Option<std::net::IpAddr>,
    ) -> Result<IssuedNodeIdentities, ControlPlaneServiceError> {
        Err(ControlPlaneServiceError::Internal(
            "not used in this test".into(),
        ))
    }

    async fn issue_bootstrap_certificate(
        &self,
        _node_id: &NodeId,
        _ttl: time::Duration,
    ) -> Result<IssuedCertificate, ControlPlaneServiceError> {
        Ok(IssuedCertificate {
            certificate_pem: self.certificate_pem.clone(),
            private_key_pem: self.private_key_pem.clone(),
            ca_pem: Vec::new(),
            serial: self.serial.clone(),
        })
    }
}

async fn invitation_count(pool: &StorePool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM node_enrollment_invitations")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn join_token_count(pool: &StorePool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM node_join_tokens")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn malformed_public_trust_and_non_utf8_issuer_material_fail_before_persistence() {
    let fixture = flow_fixture().await;

    // Every CA role is parsed and validated, not just the fingerprint-bearing
    // server CA; malformed material fails before either store transaction.
    for (label, cp_server, cp_client, node_ca) in [
        (
            "server",
            "not pem".to_string(),
            fixture.cp_client_ca_pem.clone(),
            fixture.node_ca_pem.clone(),
        ),
        (
            "client",
            fixture.cp_server_ca_pem.clone(),
            "not pem".to_string(),
            fixture.node_ca_pem.clone(),
        ),
        (
            "node",
            fixture.cp_server_ca_pem.clone(),
            fixture.cp_client_ca_pem.clone(),
            "not pem".to_string(),
        ),
    ] {
        let issuer: Arc<dyn CertificateIssuer> = fixture.issuer.clone();
        let service =
            enrollment_service_with_trust(&fixture, cp_server, cp_client, node_ca, issuer);
        let invitation_error = service
            .create_invitation(
                CreateInvitationRequest {
                    node_id: "hv-bad-trust".into(),
                    display_name: None,
                    expected_advertise_addr: "192.0.2.70".into(),
                    expires_in_seconds: Some(900),
                },
                "admin",
                None,
            )
            .await
            .expect_err("malformed CA must refuse invitations");
        assert!(
            matches!(
                invitation_error,
                ControlPlaneServiceError::ClusterApi {
                    status: 503,
                    ref code,
                    ..
                } if code == "NODE_ENROLLMENT_UNAVAILABLE"
            ),
            "unexpected invitation error for malformed {label} CA: {invitation_error:?}"
        );
        let token_error = service
            .create_join_token(
                CreateJoinTokenRequest {
                    label: "bad trust".into(),
                    intended_node_id: None,
                    ttl_seconds: Some(900),
                    max_uses: Some(1),
                },
                "admin",
                None,
            )
            .await
            .expect_err("malformed CA must refuse join tokens");
        assert!(
            matches!(
                token_error,
                ControlPlaneServiceError::ClusterApi {
                    status: 503,
                    ref code,
                    ..
                } if code == "NODE_ENROLLMENT_UNAVAILABLE"
            ),
            "unexpected token error for malformed {label} CA: {token_error:?}"
        );
    }
    assert_eq!(invitation_count(&fixture.pool).await, 0);
    assert_eq!(join_token_count(&fixture.pool).await, 0);

    // Invalid UTF-8 returned by the issuer is converted before the store
    // transaction, for both the certificate and private-key PEM fields.
    for (label, certificate_pem, private_key_pem) in [
        ("certificate", vec![0xff], b"unused-key".to_vec()),
        ("private key", b"unused-cert".to_vec(), vec![0xff]),
    ] {
        let issuer: Arc<dyn CertificateIssuer> = Arc::new(InvalidUtf8Issuer {
            certificate_pem,
            private_key_pem,
            serial: format!("f0{}", if label == "certificate" { "01" } else { "02" }),
        });
        let service = enrollment_service_with_trust(
            &fixture,
            fixture.cp_server_ca_pem.clone(),
            fixture.cp_client_ca_pem.clone(),
            fixture.node_ca_pem.clone(),
            issuer,
        );
        let error = service
            .create_invitation(
                CreateInvitationRequest {
                    node_id: format!("hv-utf8-{}", label.replace(' ', "-")),
                    display_name: None,
                    expected_advertise_addr: "192.0.2.71".into(),
                    expires_in_seconds: Some(900),
                },
                "admin",
                None,
            )
            .await
            .expect_err("non-UTF-8 issuer PEM must fail closed");
        match error {
            ControlPlaneServiceError::Internal(message) => {
                assert!(
                    message.contains("not UTF-8"),
                    "unexpected internal error: {message}"
                );
            }
            other => panic!("expected Internal for non-UTF-8 {label}, got {other:?}"),
        }
    }
    assert_eq!(invitation_count(&fixture.pool).await, 0);
    assert_eq!(join_token_count(&fixture.pool).await, 0);
    let audit_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(audit_rows, 0);
}

#[tokio::test]
async fn pending_invitation_cap_is_rejected_before_minting_and_frees_after_cancel() {
    let fixture = flow_fixture().await;
    let repo = NodeEnrollmentRepository::new(fixture.pool.clone());
    let expires_at = chv_common::datetime::format_rfc3339(
        time::OffsetDateTime::now_utc() + time::Duration::minutes(30),
    );
    let not_after = chv_common::datetime::format_rfc3339(
        time::OffsetDateTime::now_utc() + time::Duration::minutes(35),
    );
    for index in 0..MAX_PENDING_INVITATIONS {
        let invitation_id = format!("inv-cap-{index}");
        let node_id = format!("hv-cap-{index}");
        let token_hash = format!("{:064x}", index + 1);
        let serial = format!("{:08x}", 0x1000 + index);
        let created = repo
            .create_invitation(
                &chv_controlplane_store::CreateInvitationInput {
                    invitation_id: &invitation_id,
                    node_id: &node_id,
                    display_name: None,
                    expected_advertise_addr: "192.0.2.80",
                    intent_kind: chv_controlplane_store::INTENT_KIND_NEW,
                    token_hash: &token_hash,
                    bootstrap_certificate_serial: &serial,
                    bootstrap_not_after: &not_after,
                    expires_at: &expires_at,
                    created_by: "seed",
                },
                None,
            )
            .await
            .unwrap();
        assert!(matches!(
            created,
            chv_controlplane_store::CreateInvitationOutcome::Created(_)
        ));
    }
    let baseline_calls = fixture.issuer.total_calls();
    let error = fixture
        .enrollment
        .create_invitation(
            CreateInvitationRequest {
                node_id: "hv-cap-overflow".into(),
                display_name: None,
                expected_advertise_addr: "192.0.2.81".into(),
                expires_in_seconds: Some(900),
            },
            "admin",
            None,
        )
        .await
        .expect_err("pending cap must refuse creation");
    assert!(
        matches!(
            error,
            ControlPlaneServiceError::ClusterApi {
                status: 409,
                ref code,
                ..
            } if code == "NODE_ENROLLMENT_PENDING_LIMIT"
        ),
        "unexpected pending-limit error: {error:?}"
    );
    assert_eq!(
        fixture.issuer.total_calls(),
        baseline_calls,
        "pending-limit refusal must happen before minting a certificate"
    );
    assert_eq!(
        invitation_count(&fixture.pool).await,
        MAX_PENDING_INVITATIONS
    );

    fixture
        .enrollment
        .cancel_invitation("inv-cap-0", "admin", Some("free slot"), None)
        .await
        .expect("cancel one invitation");
    let created = fixture
        .enrollment
        .create_invitation(
            CreateInvitationRequest {
                node_id: "hv-cap-replacement".into(),
                display_name: None,
                expected_advertise_addr: "192.0.2.82".into(),
                expires_in_seconds: Some(900),
            },
            "admin",
            None,
        )
        .await
        .expect("slot freed by cancellation");
    assert_eq!(created.invitation.node_id, "hv-cap-replacement");
    let pending_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM node_enrollment_invitations WHERE status = 'pending'",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(pending_count, MAX_PENDING_INVITATIONS);
    assert_eq!(
        invitation_count(&fixture.pool).await,
        MAX_PENDING_INVITATIONS + 1
    );
}

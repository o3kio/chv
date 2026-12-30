use crate::error::ControlPlaneServiceError;
use crate::inventory::{reported_endpoint, ReportedEndpoint};
use crate::peer_identity::CERT_CLASS_OU_MANAGED;
use crate::peer_identity::{
    strict_certificate_classes_from_env, PeerCertificateClass, CERT_CLASS_OU_BOOTSTRAP,
};
use crate::request_rate_limit::RequestRateLimiter;
use async_trait::async_trait;
use chv_config::DeploymentTopology;
use chv_controlplane_store::{
    BootstrapTokenRepository, BootstrapTokenValidation, EnrollmentNodeState,
    IssuedNodeAgentCredential, MigrationEndpointRepository, NodeAgentCredentialRepository,
    NodeBootstrapResultInput, NodeEnrollmentRepository, NodeInventoryInput, NodeRepository,
    NodeTransportRecord, NodeUpsertInput, NodeVersionInput, VtepRepository,
};
use chv_controlplane_types::domain::NodeId;
use chv_controlplane_types::transport::NodeTransport;
use control_plane_node_api::control_plane_node_api as proto;
use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// WireGuard listener port of chv-nwd's fabric transport (ADR-021 §6).
/// This matches the `fabric.wireguard_port` DEFAULT in chv-config, but
/// the port is node-config-overridable and the control plane cannot see
/// node configuration: a node that overrides `fabric.wireguard_port`
/// must not rely on control-plane-derived underlay endpoints (they pin
/// this default port). There is deliberately no CP-side knob for this
/// value — it exists only to derive endpoints from observed gRPC peer
/// addresses until agents report their own underlay addressing.
pub(crate) const FABRIC_WIREGUARD_PORT: u16 = 65001;

/// Derive a node's fabric underlay endpoint from the transport-level
/// peer address the control plane actually observed, pinned to the
/// fabric WireGuard port. IPv6 peer addresses are bracketed so the
/// endpoint parses as `host:port`.
pub(crate) fn derive_underlay_endpoint(addr: SocketAddr) -> String {
    match addr.ip() {
        std::net::IpAddr::V4(ip) => format!("{ip}:{FABRIC_WIREGUARD_PORT}"),
        std::net::IpAddr::V6(ip) => format!("[{ip}]:{FABRIC_WIREGUARD_PORT}"),
    }
}

/// The IP SAN the node-server identity must carry for an enrollment.
///
/// `reported_endpoint` has already parsed and validated the TCP advertisement;
/// Unix/unspecified enrollments carry no IP SAN. A TCP advertisement that
/// somehow lacks a parseable address fails closed rather than minting a
/// server certificate that cannot be dialled.
fn enrollment_advertise_addr(
    endpoint: &ReportedEndpoint,
) -> Result<Option<IpAddr>, ControlPlaneServiceError> {
    if endpoint.transport != Some(NodeTransport::Tcp) {
        return Ok(None);
    }
    let raw = endpoint.advertise_addr.as_deref().ok_or_else(|| {
        ControlPlaneServiceError::Internal(
            "validated tcp advertisement is missing its advertise address".into(),
        )
    })?;
    raw.parse::<IpAddr>().map(Some).map_err(|e| {
        ControlPlaneServiceError::Internal(format!(
            "validated tcp advertisement {raw:?} is not an IP literal: {e}"
        ))
    })
}

/// The IP SAN the node-server identity must carry for a rotation.
///
/// Rotation must use the **persisted** advertisement (the request has no
/// inventory). A TCP node whose advertise address is missing, unparseable or
/// non-unicast fails closed with `Internal`: minting a server certificate
/// without the IP SAN the dialer will verify would hand out an unusable cert.
fn rotation_advertise_addr(
    node_id: &NodeId,
    record: &NodeTransportRecord,
    topology: DeploymentTopology,
) -> Result<Option<IpAddr>, ControlPlaneServiceError> {
    let transport = record.resolved_transport().map_err(|e| {
        ControlPlaneServiceError::Internal(format!(
            "node {node_id} has an unreadable persisted agent transport: {e}"
        ))
    })?;
    if topology == DeploymentTopology::MultiHost && transport != NodeTransport::Tcp {
        // A multi-host control plane can only dial TCP. A persisted `unix`
        // row is either a pre-upgrade single-host node or a node relabelled
        // as remote without an advertisement; rotating either would hand out
        // credentials for an endpoint the CP can never reach (ADR-029 §5).
        return Err(ControlPlaneServiceError::InvalidArgument(format!(
            "NODE_ENDPOINT_INVALID: node {node_id} has persisted agent_transport = {transport}, \
             which a multi-host control plane cannot dial; it must be re-enrolled with a \
             unicast TCP endpoint (agent_grpc_address/agent_grpc_port/agent_advertise_addr in \
             [agent.grpc]). A pre-upgrade single-host row must not be relabelled as a remote \
             node (ADR-029 §5). No certificate was issued."
        )));
    }
    if transport != NodeTransport::Tcp {
        return Ok(None);
    }
    let raw = record.agent_advertise_addr.as_deref().ok_or_else(|| {
        ControlPlaneServiceError::Internal(format!(
            "node {node_id} advertises tcp but has no persisted agent_advertise_addr; \
             refusing to mint a node-server certificate without its IP SAN"
        ))
    })?;
    let addr = raw.parse::<IpAddr>().map_err(|e| {
        ControlPlaneServiceError::Internal(format!(
            "node {node_id} has an unparseable persisted agent_advertise_addr {raw:?}: {e}"
        ))
    })?;
    validate_unicast_advertise_addr(addr).map_err(|e| {
        ControlPlaneServiceError::Internal(format!(
            "node {node_id} has a non-unicast persisted agent_advertise_addr: {e}"
        ))
    })?;
    Ok(Some(addr))
}

#[async_trait]
pub trait CertificateIssuer: Send + Sync {
    /// Issue the two certificates a node owns (ADR-029 §3):
    ///
    /// * `client` — EKU `clientAuth`, presented by the agent to the control
    ///   plane;
    /// * `server` — EKU `serverAuth`, presented by the agent's listener to the
    ///   control plane dialer. An IP SAN is added when `advertise_addr` is
    ///   `Some` (the node's validated unicast advertisement).
    async fn issue_node_identities(
        &self,
        node_id: &NodeId,
        advertise_addr: Option<std::net::IpAddr>,
    ) -> Result<IssuedNodeIdentities, ControlPlaneServiceError>;

    /// Mint one short-lived enrollment bootstrap certificate for `node_id`.
    ///
    /// Bootstrap identities are clientAuth-only, carry [`CERT_CLASS_OU_BOOTSTRAP`],
    /// and are returned once with their generated private key. The serial is a
    /// fresh canonical CHV 8-hex serial; callers retry on collision.
    async fn issue_bootstrap_certificate(
        &self,
        node_id: &NodeId,
        ttl: time::Duration,
    ) -> Result<IssuedCertificate, ControlPlaneServiceError> {
        let _ = (node_id, ttl);
        Err(ControlPlaneServiceError::Internal(
            "certificate issuer does not support enrollment bootstrap certificates".into(),
        ))
    }

    /// Sign managed node client/server identities from node-generated CSRs.
    ///
    /// Private keys never leave the node; returned `private_key_pem` fields
    /// are empty. Managed markers and canonical serials are minted here.
    async fn issue_node_identities_from_csr(
        &self,
        node_id: &NodeId,
        advertise_addr: Option<std::net::IpAddr>,
        client_csr_pem: &[u8],
        server_csr_pem: &[u8],
    ) -> Result<IssuedNodeIdentities, ControlPlaneServiceError> {
        let _ = (node_id, advertise_addr, client_csr_pem, server_csr_pem);
        Err(ControlPlaneServiceError::Internal(
            "certificate issuer does not support CSR-based node identity signing".into(),
        ))
    }
}

pub struct IssuedCertificate {
    pub certificate_pem: Vec<u8>,
    pub private_key_pem: Vec<u8>,
    pub ca_pem: Vec<u8>,
    pub serial: String,
}

/// The node's two certificate identities, minted in one issuance call.
pub struct IssuedNodeIdentities {
    pub client: IssuedCertificate,
    pub server: IssuedCertificate,
}

/// Reject addresses a node must never advertise as its dial target.
///
/// `reported_endpoint` already validates TCP advertisements, but issuance is
/// the last point before an address becomes a certificate SAN, so this repeats
/// the check defensively (never trust an upstream invariant across a public
/// constructor boundary). The rule itself is shared with `NodeEndpoint::tcp`
/// via [`chv_controlplane_types::transport::is_unicast_endpoint_host`].
pub(crate) fn validate_unicast_advertise_addr(
    addr: IpAddr,
) -> Result<(), ControlPlaneServiceError> {
    if !chv_controlplane_types::transport::is_unicast_endpoint_host(addr) {
        return Err(ControlPlaneServiceError::InvalidArgument(format!(
            "agent_advertise_addr: {addr} must be a unicast address"
        )));
    }
    Ok(())
}

/// Bounded attempts to mint a serial that is not already denied.
///
/// CHV serials are 32-bit (`gen_short_id`), so a collision with an existing
/// denylist row is unlikely but possible. Handing out a certificate whose
/// serial is already revoked would make a freshly issued credential unusable
/// (and, worse, indistinguishable from the revoked one in audit logs).
pub(crate) const MAX_CERTIFICATE_ISSUE_ATTEMPTS: usize = 8;
/// Per-source-IP budget for unauthenticated/one-time-token enrollment RPCs.
/// Enrollment is an operator-driven event; this bounds token guessing and
/// store-scan floods without affecting steady-state mTLS RPCs.
pub const ENROLLMENT_ATTEMPTS_PER_MINUTE: usize = 60;

/// Issue both node identities, regenerating when either serial is denied,
/// already appears in the global issued-certificate history, or the issuer
/// returns the same serial twice.
///
/// The revocation table is authoritative for rotation; the issued history
/// closes reuse of any serial across node and migration identities (revocation
/// and audit attribution key on the serial alone). Bounded by
/// [`MAX_CERTIFICATE_ISSUE_ATTEMPTS`] so a broken random source fails instead
/// of spinning.
pub(crate) async fn issue_unrevoked_node_identities(
    issuer: &dyn CertificateIssuer,
    node_id: &NodeId,
    advertise_addr: Option<std::net::IpAddr>,
    revocation_repo: Option<&chv_controlplane_store::CertificateRevocationRepository>,
    issued_serials: &[String],
) -> Result<IssuedNodeIdentities, ControlPlaneServiceError> {
    let already_issued: HashSet<&str> = issued_serials
        .iter()
        .map(|serial| serial.trim())
        .filter(|serial| !serial.is_empty())
        .collect();
    for attempt in 0..MAX_CERTIFICATE_ISSUE_ATTEMPTS {
        let identities = issuer
            .issue_node_identities(node_id, advertise_addr)
            .await?;

        if identities.client.serial == identities.server.serial {
            tracing::warn!(
                node_id = %node_id,
                certificate_serial = %identities.client.serial,
                attempt,
                "issuer returned the same serial for both node identities; regenerating"
            );
            continue;
        }
        if already_issued.contains(identities.client.serial.trim())
            || already_issued.contains(identities.server.serial.trim())
        {
            tracing::warn!(
                node_id = %node_id,
                client_serial = %identities.client.serial,
                server_serial = %identities.server.serial,
                attempt,
                "freshly minted node identity serial already exists in issued history; regenerating"
            );
            continue;
        }

        let client_revoked = match revocation_repo {
            Some(repo) => repo.is_revoked(&identities.client.serial).await?,
            None => false,
        };
        let server_revoked = match revocation_repo {
            Some(repo) => repo.is_revoked(&identities.server.serial).await?,
            None => false,
        };
        if client_revoked || server_revoked {
            tracing::warn!(
                node_id = %node_id,
                client_serial = %identities.client.serial,
                server_serial = %identities.server.serial,
                attempt,
                "freshly minted node identity serial is revoked; regenerating"
            );
            continue;
        }

        return Ok(identities);
    }

    Err(ControlPlaneServiceError::Internal(format!(
        "failed to mint node identities with unrevoked, distinct serials for node {node_id} \
         after {MAX_CERTIFICATE_ISSUE_ATTEMPTS} attempts"
    )))
}

use crate::audit_coupling::AdoptedAudit;

#[async_trait]
pub trait EnrollmentService: Send + Sync {
    /// `peer_addr` is the transport-level remote address of the gRPC call
    /// (from `tonic::Request::remote_addr`). It is used to derive the
    /// node's fabric underlay endpoint when the request does not carry
    /// one explicitly.
    ///
    /// `audit` is the request's pre-minted audit-outbox row (#706). When
    /// present, the implementation enqueues it inside its **final**
    /// mutation transaction so the evidence commits with the mutation or
    /// not at all. `None` means "not coupled": in-process/BFF callers and
    /// adapters running without an audit store pass `None` and the caller
    /// keeps the post-hoc direct insert.
    async fn enroll_node(
        &self,
        request: proto::EnrollmentRequest,
        peer_addr: Option<SocketAddr>,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::EnrollmentResponse, ControlPlaneServiceError>;

    /// Enrollment with the transport-verified peer certificate context.
    ///
    /// `presented_serial` and `class` come from the mTLS leaf (never from the
    /// wire). The default preserves in-process/test implementations that only
    /// implement [`Self::enroll_node`].
    async fn enroll_node_with_peer(
        &self,
        request: proto::EnrollmentRequest,
        peer_addr: Option<SocketAddr>,
        audit: Option<&AdoptedAudit<'_>>,
        presented_serial: Option<String>,
        class: Option<PeerCertificateClass>,
    ) -> Result<proto::EnrollmentResponse, ControlPlaneServiceError> {
        let _ = (presented_serial, class);
        self.enroll_node(request, peer_addr, audit).await
    }

    /// Synchronous certificate-class/invitation preflight for an mTLS
    /// `EnrollNode` call. Runs before token consumption or issuance.
    async fn authorize_enroll_peer(
        &self,
        node_id: &NodeId,
        presented_serial: Option<&str>,
        class: PeerCertificateClass,
    ) -> Result<(), ControlPlaneServiceError> {
        let _ = (node_id, presented_serial, class);
        Ok(())
    }

    /// Enforce the managed-only certificate-class policy for enrollment-service
    /// RPCs that are not the token-authenticated `EnrollNode` path
    /// (`RotateNodeCertificate`, `ReportBootstrapResult`). Legacy unmarked
    /// certificates remain accepted only while the explicit compatibility gate
    /// is open.
    async fn authorize_managed_peer(
        &self,
        class: PeerCertificateClass,
    ) -> Result<(), ControlPlaneServiceError> {
        let _ = class;
        Ok(())
    }

    /// Public CP/node trust anchors for first-contact bootstrap.
    async fn enrollment_trust(
        &self,
    ) -> Result<proto::EnrollmentTrustResponse, ControlPlaneServiceError> {
        Err(ControlPlaneServiceError::Unsupported(
            "enrollment trust discovery is not configured".into(),
        ))
    }

    /// Token-only CSR enrollment for a fresh compute node (`JoinNode`).
    ///
    /// The caller authenticates with a shared join token over verified CP
    /// server TLS; no client certificate is required. Private keys never
    /// leave the node: the request carries CSRs and the response returns only
    /// signed public certificates and one-time per-node credential metadata.
    async fn join_node(
        &self,
        request: proto::JoinNodeRequest,
        peer_addr: Option<SocketAddr>,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::JoinNodeResponse, ControlPlaneServiceError> {
        let _ = (request, peer_addr, audit);
        Err(ControlPlaneServiceError::Unsupported(
            "token-only JoinNode is not implemented by this enrollment service".into(),
        ))
    }

    /// Rotate a node's certificate.
    ///
    /// `presented_serial` is the serial of the mTLS leaf certificate the peer
    /// actually presented (from [`crate::PeerCertificateSerial`]); in secure
    /// mode it must match the serial currently recorded for the node. This is
    /// the proof-of-possession check that prevents a compromised node holding
    /// its own valid certificate from rotating another node's certificate, and
    /// prevents replay with a stale certificate after a rotation.
    ///
    /// `allow_insecure` is the dev-mode (`CHV_ALLOW_INSECURE=1`) bypass. It
    /// still records the new serial, but skips the presented/stored equality
    /// check; it must never be set in production.
    ///
    /// `audit` follows [`Self::enroll_node`]: the outbox row commits with
    /// the compare-and-swap that records the new serial (and is never
    /// enqueued when the swap loses the race).
    async fn rotate_node_certificate(
        &self,
        request: proto::RotateNodeCertificateRequest,
        presented_serial: Option<String>,
        allow_insecure: bool,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::RotateNodeCertificateResponse, ControlPlaneServiceError>;

    /// `audit` follows [`Self::enroll_node`]: the outbox row commits with
    /// the bootstrap-result upsert.
    async fn report_bootstrap_result(
        &self,
        request: proto::ReportBootstrapResultRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;
}

#[derive(Clone)]
pub struct EnrollmentServiceImplementation {
    node_repo: NodeRepository,
    token_repo: BootstrapTokenRepository,
    cert_issuer: Option<Arc<dyn CertificateIssuer>>,
    vtep_repo: VtepRepository,
    /// Durable certificate denylist (#661). The store-level compare-and-swap
    /// always rejects revoked serials; wiring this in adds a pre-mint check
    /// with an operator-actionable error instead of a "lost race" conflict.
    revocation_repo: Option<chv_controlplane_store::CertificateRevocationRepository>,
    /// Declared deployment shape. Defaults to single-host so existing
    /// constructions keep their behaviour; a multi-host control plane refuses
    /// to enroll or rotate a node whose persisted/advertised transport is not
    /// TCP (ADR-029 §1, §5).
    deployment_topology: DeploymentTopology,
    /// Per-node agent credential repository (#1054, ADR-029 §6). When
    /// installed, enrollment/rotation issues a fresh credential atomically
    /// with the node row/serials and returns it once in the response.
    node_agent_credentials: Option<NodeAgentCredentialRepository>,
    /// ADR-056: optional dedicated migration CA issuer for CSR-based
    /// migration identity issuance. Separate from the node CA issuer.
    migration_tls_issuer: Option<Arc<dyn crate::migration_tls::MigrationCertificateIssuer>>,
    /// ADR-056: optional `[migration] network_cidr` used to validate the
    /// CSR-requested migration advertise address.
    migration_network_cidr: Option<chv_config::Ipv4Cidr>,
    migration_endpoint_repo: MigrationEndpointRepository,
    /// Enrollment invitation repository used to bind a bootstrap-class
    /// `EnrollNode` to a pending invitation/serial and to consume it
    /// atomically with the enrollment commit.
    node_enrollment: Option<NodeEnrollmentRepository>,
    strict_certificate_classes: bool,
    public_cp_server_ca_pem: Option<Vec<u8>>,
    public_cp_client_ca_pem: Option<Vec<u8>>,
    public_node_ca_pem: Option<Vec<u8>>,
    enrollment_attempts: RequestRateLimiter,
}

impl EnrollmentServiceImplementation {
    pub fn new(
        node_repo: NodeRepository,
        token_repo: BootstrapTokenRepository,
        cert_issuer: Option<Arc<dyn CertificateIssuer>>,
        vtep_repo: VtepRepository,
    ) -> Self {
        let migration_endpoint_repo = MigrationEndpointRepository::new(node_repo.pool().clone());
        Self {
            node_repo,
            token_repo,
            cert_issuer,
            vtep_repo,
            revocation_repo: None,
            deployment_topology: DeploymentTopology::SingleHost,
            node_agent_credentials: None,
            migration_tls_issuer: None,
            migration_network_cidr: None,
            migration_endpoint_repo,
            node_enrollment: None,
            strict_certificate_classes: strict_certificate_classes_from_env(),
            public_cp_server_ca_pem: None,
            public_cp_client_ca_pem: None,
            public_node_ca_pem: None,
            enrollment_attempts: RequestRateLimiter::new(
                ENROLLMENT_ATTEMPTS_PER_MINUTE,
                std::time::Duration::from_secs(60),
            ),
        }
    }

    /// Attach the public trust anchors served by `GetEnrollmentTrust`.
    pub fn with_public_trust(
        mut self,
        cp_server_ca_pem: Option<String>,
        cp_client_ca_pem: Option<String>,
        node_ca_pem: Option<String>,
    ) -> Self {
        self.public_cp_server_ca_pem = cp_server_ca_pem.map(String::into_bytes);
        self.public_cp_client_ca_pem = cp_client_ca_pem.map(String::into_bytes);
        self.public_node_ca_pem = node_ca_pem.map(String::into_bytes);
        self
    }

    /// Attach the enrollment-invitation repository (WebUI/CLI add-host).
    pub fn with_node_enrollment_repository(mut self, repository: NodeEnrollmentRepository) -> Self {
        self.node_enrollment = Some(repository);
        self
    }

    /// Override the legacy unmarked-certificate compatibility gate.
    pub fn with_strict_certificate_classes(mut self, strict: bool) -> Self {
        self.strict_certificate_classes = strict;
        self
    }

    /// Declare the fleet shape this control plane runs. A multi-host service
    /// fails enrollment and rotation closed unless the node's transport is
    /// TCP; single-host keeps the Unix behaviour unchanged.
    pub fn with_deployment_topology(mut self, topology: DeploymentTopology) -> Self {
        self.deployment_topology = topology;
        self
    }

    /// Attach the certificate denylist so rotation fails fast (with the
    /// revocation reason class) before minting key material.
    pub fn with_certificate_revocations(
        mut self,
        revocation_repo: chv_controlplane_store::CertificateRevocationRepository,
    ) -> Self {
        self.revocation_repo = Some(revocation_repo);
        self
    }

    /// Install the per-node agent credential repository (#1054, ADR-029 §6).
    /// Enrollment and rotation issue/rotate a node-bound credential in the
    /// same transaction as the node identity and return it once.
    pub fn with_node_agent_credentials(
        mut self,
        node_agent_credentials: NodeAgentCredentialRepository,
    ) -> Self {
        self.node_agent_credentials = Some(node_agent_credentials);
        self
    }

    /// Attach the dedicated migration CA issuer and configured migration
    /// network segment (ADR-056). Existing test/constructions keep no issuer
    /// and no migration identity issuance.
    pub fn with_migration_tls_issuer(
        mut self,
        issuer: Arc<dyn crate::migration_tls::MigrationCertificateIssuer>,
        network_cidr: Option<chv_config::Ipv4Cidr>,
    ) -> Self {
        self.migration_tls_issuer = Some(issuer);
        self.migration_network_cidr = network_cidr;
        self
    }

    fn check_enrollment_rate_limit(
        &self,
        peer_addr: Option<SocketAddr>,
    ) -> Result<(), ControlPlaneServiceError> {
        let key = peer_addr
            .map(|addr| addr.ip().to_string())
            .unwrap_or_else(|| "unknown".to_string());
        if self.enrollment_attempts.allow(&key) {
            return Ok(());
        }
        Err(ControlPlaneServiceError::ClusterApi {
            status: 429,
            code: "ENROLLMENT_RATE_LIMITED".into(),
            message: "too many enrollment attempts; try again later".into(),
        })
    }

    fn require_node_credentials_for_topology(&self) -> Result<(), ControlPlaneServiceError> {
        if self.deployment_topology == DeploymentTopology::MultiHost
            && self.node_agent_credentials.is_none()
        {
            return Err(ControlPlaneServiceError::Internal(
                "multi-host control plane has no per-node agent credential repository configured; \
                 refusing to issue identities without a node-bound credential (ADR-029 §6)"
                    .into(),
            ));
        }
        Ok(())
    }

    fn prepare_node_credential(
        &self,
        node_id: &NodeId,
    ) -> Result<Option<chv_controlplane_store::PreparedNodeAgentCredential>, ControlPlaneServiceError>
    {
        self.require_node_credentials_for_topology()?;
        match &self.node_agent_credentials {
            Some(repo) => Ok(Some(repo.prepare(node_id.as_str())?)),
            None => Ok(None),
        }
    }

    fn validate_migration_request_address(
        &self,
        node_id: &NodeId,
        request: &proto::MigrationIdentityRequest,
        reported_address: Option<&str>,
    ) -> Result<std::net::Ipv4Addr, ControlPlaneServiceError> {
        let raw = request.migration_advertise_addr.trim();
        if raw.is_empty() {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "migration identity request for node {node_id} is missing migration_advertise_addr"
            )));
        }
        let address: std::net::Ipv4Addr = raw.parse().map_err(|_| {
            ControlPlaneServiceError::InvalidArgument(format!(
                "migration_advertise_addr {raw:?} for node {node_id} must be an IPv4 literal"
            ))
        })?;
        if address.to_string() != raw {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "migration_advertise_addr {raw:?} for node {node_id} is not in canonical IPv4 literal form"
            )));
        }
        if !chv_controlplane_types::transport::is_unicast_endpoint_host(std::net::IpAddr::V4(
            address,
        )) {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "migration_advertise_addr {address} for node {node_id} must be a unicast IPv4 address"
            )));
        }
        let reported = reported_address.unwrap_or("").trim();
        if reported.is_empty() || reported != raw {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "migration_advertise_addr {raw:?} for node {node_id} does not match the node's reported migration address {reported:?}"
            )));
        }
        if let Some(cidr) = self.migration_network_cidr {
            if !cidr.contains(address) {
                return Err(ControlPlaneServiceError::InvalidArgument(format!(
                    "migration_advertise_addr {address} for node {node_id} is outside the configured [migration] network_cidr {cidr}"
                )));
            }
        }
        Ok(address)
    }

    async fn issue_migration_identity_if_requested(
        &self,
        node_id: &NodeId,
        request: Option<&proto::MigrationIdentityRequest>,
        reported_address: Option<&str>,
        issued_serials: &[String],
    ) -> Result<Option<proto::MigrationTlsIdentity>, ControlPlaneServiceError> {
        let Some(request) = request else {
            return Ok(None);
        };
        let Some(issuer) = self.migration_tls_issuer.as_ref() else {
            // A deployment with [migration] CA unset still enrolls nodes for
            // non-TCP operation; it cannot issue migration identities and
            // every TCP preflight refuses MIGRATION_TLS_MATERIAL_MISSING.
            return Ok(None);
        };
        let address =
            self.validate_migration_request_address(node_id, request, reported_address)?;
        // Serial uniqueness spans the full issued-certificate history, not
        // just the paired leaf or the revocation denylist. The caller loads
        // that history and includes the node serials minted in this same
        // request so migration leaves cannot collide with them either.
        let identity = issuer
            .issue_migration_identity(
                node_id,
                address,
                request,
                self.revocation_repo.as_ref(),
                issued_serials,
            )
            .await?;
        Ok(Some(identity))
    }

    fn now_ms(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64
    }

    /// A multi-host control plane can only reach a node over TCP. Refuse an
    /// advertisement that is Unix or absent before anything is minted,
    /// consumed, or written (ADR-029 §1).
    fn ensure_multi_host_tcp_advertisement(
        &self,
        node_id: &NodeId,
        endpoint: &ReportedEndpoint,
    ) -> Result<(), ControlPlaneServiceError> {
        if self.deployment_topology != DeploymentTopology::MultiHost {
            return Ok(());
        }
        if endpoint.transport == Some(NodeTransport::Tcp) {
            return Ok(());
        }
        let advertised = endpoint
            .transport
            .map(NodeTransport::as_str)
            .unwrap_or("nothing");
        Err(ControlPlaneServiceError::InvalidArgument(format!(
            "NODE_ENDPOINT_INVALID: node {node_id} advertised {advertised}; a multi-host control \
             plane requires a unicast TCP agent endpoint (agent_grpc_address/agent_grpc_port/\
             agent_advertise_addr in [agent.grpc], ADR-029 §1). Nothing was enrolled and no \
             certificate was issued."
        )))
    }
}

/// Read-only pre-issuance guard for a new node identity. The same refusal is
/// re-checked authoritatively inside the enrollment transaction; this keeps
/// active/tombstoned targets from triggering certificate signing or token
/// consumption in the first place.
async fn ensure_new_node_identity_available(
    repo: &NodeEnrollmentRepository,
    node_id: &NodeId,
) -> Result<(), ControlPlaneServiceError> {
    match repo.node_state_for_new_enrollment(node_id.as_str()).await? {
        EnrollmentNodeState::Absent => Ok(()),
        EnrollmentNodeState::Active => Err(ControlPlaneServiceError::Conflict(format!(
            "NODE_ENROLLMENT_NODE_EXISTS: node {node_id} is already enrolled"
        ))),
        EnrollmentNodeState::Tombstoned => Err(ControlPlaneServiceError::Conflict(format!(
            "NODE_ENROLLMENT_TOMBSTONED: node {node_id} was removed and cannot be re-enrolled"
        ))),
    }
}

fn enrollment_token_refusal(
    node_id: &NodeId,
    validation: BootstrapTokenValidation,
) -> ControlPlaneServiceError {
    match validation {
        BootstrapTokenValidation::Invalid | BootstrapTokenValidation::Expired => {
            ControlPlaneServiceError::PermissionDenied(format!(
                "ENROLLMENT_TOKEN_INVALID: bootstrap token is unknown, expired, or already \
                 used; nothing was enrolled for node {node_id}"
            ))
        }
        BootstrapTokenValidation::AlreadyUsed {
            consumed_by_node_id,
        } => {
            // A different (bound) identity presenting someone else's
            // consumed token is a reuse attempt, not a typo. A NULL
            // consumer cannot prove a different identity (pre-0090 row),
            // so it stays INVALID rather than making an unprovable claim.
            let reused = consumed_by_node_id
                .as_deref()
                .is_some_and(|consumer| consumer != node_id.as_str());
            if reused {
                tracing::warn!(
                    node_id = %node_id,
                    consumed_by = consumed_by_node_id.as_deref().unwrap_or("unknown"),
                    "bootstrap token reused by a different node identity"
                );
                return ControlPlaneServiceError::PermissionDenied(format!(
                    "ENROLLMENT_TOKEN_REUSED: bootstrap token was already consumed by a \
                     different node identity; nothing was enrolled for node {node_id}"
                ));
            }
            ControlPlaneServiceError::PermissionDenied(format!(
                "ENROLLMENT_TOKEN_INVALID: bootstrap token is unknown, expired, or already \
                 used; nothing was enrolled for node {node_id}"
            ))
        }
        BootstrapTokenValidation::Revoked => ControlPlaneServiceError::PermissionDenied(format!(
            "ENROLLMENT_TOKEN_INVALID: bootstrap token was revoked; nothing was enrolled \
                 for node {node_id}"
        )),
        BootstrapTokenValidation::NodeMismatch => {
            ControlPlaneServiceError::PermissionDenied(format!(
                "ENROLLMENT_TOKEN_NODE_MISMATCH: bootstrap token is not valid for node \
                 {node_id}; nothing was enrolled"
            ))
        }
        BootstrapTokenValidation::Valid => {
            // The store returns `Committed` for a valid token; reaching this
            // arm is an internal invariant violation, never a silent success.
            ControlPlaneServiceError::Internal(
                "enrollment token validation returned Valid without committing".into(),
            )
        }
    }
}

use chv_controlplane_types::constants::{
    COMPONENT_AGENT, SOURCE_ENROLLMENT, STATUS_OK, SUMMARY_BOOTSTRAP_REPORTED,
    SUMMARY_CERT_ROTATED, SUMMARY_NODE_ENROLLED,
};

#[async_trait]
impl EnrollmentService for EnrollmentServiceImplementation {
    async fn enroll_node(
        &self,
        request: proto::EnrollmentRequest,
        peer_addr: Option<SocketAddr>,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::EnrollmentResponse, ControlPlaneServiceError> {
        self.enroll_node_inner(request, peer_addr, audit, None, None)
            .await
    }

    async fn enroll_node_with_peer(
        &self,
        request: proto::EnrollmentRequest,
        peer_addr: Option<SocketAddr>,
        audit: Option<&AdoptedAudit<'_>>,
        presented_serial: Option<String>,
        class: Option<PeerCertificateClass>,
    ) -> Result<proto::EnrollmentResponse, ControlPlaneServiceError> {
        self.enroll_node_inner(request, peer_addr, audit, presented_serial, class)
            .await
    }

    async fn authorize_enroll_peer(
        &self,
        node_id: &NodeId,
        presented_serial: Option<&str>,
        class: PeerCertificateClass,
    ) -> Result<(), ControlPlaneServiceError> {
        match class {
            PeerCertificateClass::Managed => Err(ControlPlaneServiceError::PermissionDenied(
                "ENROLLMENT_CERT_CLASS_INVALID: managed node certificates are not accepted for \
                 EnrollNode; present a bootstrap certificate or re-enroll with a bootstrap token"
                    .into(),
            )),
            PeerCertificateClass::Bootstrap => {
                let serial = presented_serial.map(str::trim).filter(|s| !s.is_empty());
                let Some(serial) = serial else {
                    return Err(ControlPlaneServiceError::PermissionDenied(
                        "ENROLLMENT_CERT_CLASS_INVALID: bootstrap-class certificate has no usable \
                         serial"
                            .into(),
                    ));
                };
                if let Some(repo) = &self.revocation_repo {
                    if repo.is_revoked(serial).await? {
                        return Err(ControlPlaneServiceError::PermissionDenied(format!(
                            "ENROLLMENT_BOOTSTRAP_CERT_RETIRED: bootstrap certificate for node \
                             {node_id} has been retired; request a new invitation"
                        )));
                    }
                }
                let Some(repo) = &self.node_enrollment else {
                    return Err(ControlPlaneServiceError::PermissionDenied(
                        "ENROLLMENT_BOOTSTRAP_CERT_RETIRED: no pending invitation exists for this \
                         bootstrap certificate"
                            .into(),
                    ));
                };
                let invitation = repo
                    .invitation_for_bootstrap_serial(node_id.as_str(), serial)
                    .await?;
                match invitation {
                    Some(inv)
                        if inv.status == chv_controlplane_store::INVITATION_STATUS_PENDING =>
                    {
                        Ok(())
                    }
                    _ => Err(ControlPlaneServiceError::PermissionDenied(format!(
                        "ENROLLMENT_BOOTSTRAP_CERT_RETIRED: bootstrap certificate for node \
                         {node_id} does not belong to a pending, unexpired invitation"
                    ))),
                }
            }
            PeerCertificateClass::LegacyUnmarked => {
                if self.strict_certificate_classes {
                    Err(ControlPlaneServiceError::PermissionDenied(
                        "ENROLLMENT_CERT_CLASS_INVALID: unmarked legacy certificates are disabled \
                         by CHV_STRICT_NODE_CERT_CLASS"
                            .into(),
                    ))
                } else {
                    Ok(())
                }
            }
        }
    }

    async fn enrollment_trust(
        &self,
    ) -> Result<proto::EnrollmentTrustResponse, ControlPlaneServiceError> {
        let cp_server_ca_pem = self
            .public_cp_server_ca_pem
            .clone()
            .filter(|v| !v.is_empty());
        let cp_client_ca_pem = self
            .public_cp_client_ca_pem
            .clone()
            .filter(|v| !v.is_empty());
        let node_ca_pem = self.public_node_ca_pem.clone().filter(|v| !v.is_empty());
        match (cp_server_ca_pem, cp_client_ca_pem, node_ca_pem) {
            (Some(cp_server_ca_pem), Some(cp_client_ca_pem), Some(node_ca_pem)) => {
                Ok(proto::EnrollmentTrustResponse {
                    cp_server_ca_pem,
                    cp_client_ca_pem,
                    node_ca_pem,
                })
            }
            _ => Err(ControlPlaneServiceError::FailedPrecondition(
                "NODE_ENROLLMENT_UNAVAILABLE: public enrollment trust anchors are not configured"
                    .into(),
            )),
        }
    }

    async fn join_node(
        &self,
        request: proto::JoinNodeRequest,
        peer_addr: Option<SocketAddr>,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::JoinNodeResponse, ControlPlaneServiceError> {
        self.join_node_inner(request, peer_addr, audit).await
    }

    async fn authorize_managed_peer(
        &self,
        class: PeerCertificateClass,
    ) -> Result<(), ControlPlaneServiceError> {
        match class {
            PeerCertificateClass::Managed => Ok(()),
            PeerCertificateClass::Bootstrap => Err(ControlPlaneServiceError::PermissionDenied(
                "ENROLLMENT_CERT_CLASS_INVALID: bootstrap certificates are accepted only for EnrollNode, not steady-state or rotation RPCs"
                    .into(),
            )),
            PeerCertificateClass::LegacyUnmarked => {
                if self.strict_certificate_classes {
                    Err(ControlPlaneServiceError::PermissionDenied(
                        "ENROLLMENT_CERT_CLASS_INVALID: unmarked legacy certificates are disabled by CHV_STRICT_NODE_CERT_CLASS"
                            .into(),
                    ))
                } else {
                    Ok(())
                }
            }
        }
    }

    async fn rotate_node_certificate(
        &self,
        request: proto::RotateNodeCertificateRequest,
        presented_serial: Option<String>,
        allow_insecure: bool,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::RotateNodeCertificateResponse, ControlPlaneServiceError> {
        self.rotate_node_certificate_impl(request, presented_serial, allow_insecure, audit)
            .await
    }

    async fn report_bootstrap_result(
        &self,
        request: proto::ReportBootstrapResultRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        self.report_bootstrap_result_impl(request, audit).await
    }
}

impl EnrollmentServiceImplementation {
    async fn enroll_node_inner(
        &self,
        request: proto::EnrollmentRequest,
        peer_addr: Option<SocketAddr>,
        audit: Option<&AdoptedAudit<'_>>,
        presented_serial: Option<String>,
        peer_class: Option<PeerCertificateClass>,
    ) -> Result<proto::EnrollmentResponse, ControlPlaneServiceError> {
        self.check_enrollment_rate_limit(peer_addr)?;
        let inventory = request
            .inventory
            .ok_or_else(|| ControlPlaneServiceError::InvalidArgument("missing inventory".into()))?;
        let versions = request
            .versions
            .ok_or_else(|| ControlPlaneServiceError::InvalidArgument("missing versions".into()))?;

        let node_id = NodeId::new(inventory.node_id.clone()).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid node_id: {}", e))
        })?;
        // The node id persists into the nodes table and later reaches
        // agent-socket pattern substitution (dispatch, migration, the
        // resolve relay) and certificate subjects: it must be a single safe
        // path component. `is_safe_path_component` keeps legitimately-named
        // nodes enrollable — only traversal-shaped ids (separators, dot
        // components, control characters) are rejected, at the boundary
        // where node data enters the control plane.
        if !chv_common::is_safe_path_component(node_id.as_str()) {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "invalid node_id {:?}: must be a single path component",
                node_id.as_str()
            )));
        }

        // Validate the endpoint advertisement and the multi-host posture
        // before consuming the bootstrap token or issuing a certificate: a
        // refused advertisement must leave the token usable and write
        // nothing (ADR-029 §1, §4).
        let endpoint = reported_endpoint(&inventory, &node_id)?;
        self.ensure_multi_host_tcp_advertisement(&node_id, &endpoint)?;

        // Resolve invitation binding and enforce certificate-class policy
        // before minting key material or consuming the token.
        let invitation = match &self.node_enrollment {
            Some(repo) => repo.invitation_for_token(&request.bootstrap_token).await?,
            None => None,
        };
        match (&invitation, peer_class) {
            (Some(_), Some(PeerCertificateClass::Managed)) => {
                return Err(ControlPlaneServiceError::PermissionDenied(
                    "ENROLLMENT_CERT_CLASS_INVALID: managed certificates are not accepted for \
                     invitation enrollment"
                        .into(),
                ));
            }
            (Some(_), Some(PeerCertificateClass::LegacyUnmarked)) => {
                return Err(ControlPlaneServiceError::PermissionDenied(
                    "ENROLLMENT_CERT_CLASS_INVALID: an invitation requires a bootstrap-class \
                     certificate"
                        .into(),
                ));
            }
            (None, Some(PeerCertificateClass::Bootstrap)) => {
                return Err(ControlPlaneServiceError::PermissionDenied(
                    "ENROLLMENT_BOOTSTRAP_CERT_RETIRED: bootstrap certificate has no pending \
                     invitation"
                        .into(),
                ));
            }
            (None, Some(PeerCertificateClass::Managed)) => {
                return Err(ControlPlaneServiceError::PermissionDenied(
                    "ENROLLMENT_CERT_CLASS_INVALID: managed certificates are not accepted for \
                     EnrollNode"
                        .into(),
                ));
            }
            (None, Some(PeerCertificateClass::LegacyUnmarked))
                if self.strict_certificate_classes =>
            {
                return Err(ControlPlaneServiceError::PermissionDenied(
                    "ENROLLMENT_CERT_CLASS_INVALID: unmarked legacy certificates are disabled \
                     by CHV_STRICT_NODE_CERT_CLASS"
                        .into(),
                ));
            }
            _ => {}
        }
        let mut invitation_id_for_commit: Option<String> = None;
        let mut bootstrap_serial_for_commit: Option<String> = None;
        if let Some(inv) = &invitation {
            if inv.node_id != node_id.as_str() {
                return Err(ControlPlaneServiceError::PermissionDenied(format!(
                    "ENROLLMENT_TOKEN_NODE_MISMATCH: bootstrap token is not valid for node \
                     {node_id}; nothing was enrolled"
                )));
            }
            if inv.status != chv_controlplane_store::INVITATION_STATUS_PENDING {
                return Err(ControlPlaneServiceError::PermissionDenied(format!(
                    "ENROLLMENT_TOKEN_INVALID: enrollment invitation for node {node_id} is {}; \
                     nothing was enrolled",
                    inv.status
                )));
            }
            let serial = presented_serial
                .as_deref()
                .map(str::trim)
                .filter(|serial| !serial.is_empty())
                .ok_or_else(|| {
                    ControlPlaneServiceError::PermissionDenied(
                        "ENROLLMENT_BOOTSTRAP_CERT_RETIRED: bootstrap certificate serial is \
                         unavailable"
                            .into(),
                    )
                })?;
            if serial != inv.bootstrap_certificate_serial {
                return Err(ControlPlaneServiceError::PermissionDenied(format!(
                    "ENROLLMENT_BOOTSTRAP_CERT_RETIRED: bootstrap certificate does not belong to \
                     the pending invitation for node {node_id}"
                )));
            }
            let advertised = endpoint.advertise_addr.as_deref().unwrap_or("");
            if advertised != inv.expected_advertise_addr {
                return Err(ControlPlaneServiceError::PermissionDenied(format!(
                    "NODE_ENROLLMENT_ADVERTISE_MISMATCH: advertised address for node {node_id} \
                     does not match the invitation; nothing was enrolled and the invitation \
                     remains pending"
                )));
            }
            if let Some(repo) = &self.node_enrollment {
                ensure_new_node_identity_available(repo, &node_id).await?;
            }
            invitation_id_for_commit = Some(inv.invitation_id.clone());
            bootstrap_serial_for_commit = Some(serial.to_string());
        }

        // Prepare the per-node credential before consuming the one-time token
        // or minting certificates: an unavailable encryption key must fail
        // closed without burning the token or minting certificates (#1054).
        let prepared_credential = self.prepare_node_credential(&node_id)?;

        // Preflight the bootstrap token before minting key material. This
        // read is advisory only: the authoritative validate-and-consume runs
        // inside the enrollment transaction below, so a concurrent consumer
        // still wins the race and nothing is left behind.
        match self
            .token_repo
            .validate_for_node(&request.bootstrap_token, node_id.as_str())
            .await?
        {
            BootstrapTokenValidation::Valid => {}
            rejected => return Err(enrollment_token_refusal(&node_id, rejected)),
        }

        let advertise_addr = enrollment_advertise_addr(&endpoint)?;

        // Issue certificates
        let cert_issuer = self
            .cert_issuer
            .as_ref()
            .ok_or_else(|| ControlPlaneServiceError::Internal("CA not configured".into()))?;
        let mut issued_serials = self.node_repo.list_all_issued_certificate_serials().await?;
        let identities = issue_unrevoked_node_identities(
            cert_issuer.as_ref(),
            &node_id,
            advertise_addr,
            self.revocation_repo.as_ref(),
            &issued_serials,
        )
        .await?;
        issued_serials.push(identities.client.serial.clone());
        issued_serials.push(identities.server.serial.clone());
        let migration_identity = self
            .issue_migration_identity_if_requested(
                &node_id,
                request.migration_tls.as_ref(),
                Some(inventory.migration_advertise_addr.as_str()),
                &issued_serials,
            )
            .await?;
        let migration_tls_metadata = migration_identity
            .as_ref()
            .map(|identity| {
                crate::migration_tls::issued_migration_tls_metadata_from_identity(
                    &node_id, identity,
                )
            })
            .transpose()?;

        let now = self.now_ms();

        let node_input = NodeUpsertInput {
            node_id: node_id.clone(),
            hostname: inventory.hostname.clone(),
            display_name: inventory.hostname.clone(),
            certificate_serial: Some(identities.client.serial.clone()),
            server_certificate_serial: Some(identities.server.serial.clone()),
            agent_version: Some(versions.chv_agent_version.clone()),
            control_plane_version: Some(env!("CARGO_PKG_VERSION").to_string()),
            agent_transport: endpoint.transport,
            agent_grpc_address: endpoint.address.clone(),
            agent_grpc_port: endpoint.port,
            agent_advertise_addr: endpoint.advertise_addr.clone(),
            enrolled_unix_ms: now,
            last_seen_unix_ms: now,
        };

        let storage_classes = if inventory.storage_classes.is_empty() {
            None
        } else {
            Some(
                serde_json::to_value(&inventory.storage_classes).map_err(|e| {
                    ControlPlaneServiceError::Internal(format!(
                        "failed to serialize storage_classes: {}",
                        e
                    ))
                })?,
            )
        };
        let network_capabilities = if inventory.network_capabilities.is_empty() {
            None
        } else {
            Some(
                serde_json::to_value(&inventory.network_capabilities).map_err(|e| {
                    ControlPlaneServiceError::Internal(format!(
                        "failed to serialize network_capabilities: {}",
                        e
                    ))
                })?,
            )
        };
        let labels = if inventory.labels.is_empty() {
            None
        } else {
            Some(serde_json::to_value(&inventory.labels).map_err(|e| {
                ControlPlaneServiceError::Internal(format!("failed to serialize labels: {}", e))
            })?)
        };
        let hypervisor_capabilities = if inventory.hypervisor_capabilities.is_empty() {
            None
        } else {
            Some(
                serde_json::to_value(&inventory.hypervisor_capabilities).map_err(|e| {
                    ControlPlaneServiceError::Internal(format!(
                        "failed to serialize hypervisor_capabilities: {}",
                        e
                    ))
                })?,
            )
        };

        let inventory_input = NodeInventoryInput {
            node_id: node_id.clone(),
            architecture: inventory.architecture.clone(),
            kernel_version: None,
            os_release: None,
            cpu_count: inventory.cpu_threads as i32,
            memory_bytes: inventory.memory_bytes as i64,
            disk_bytes: None,
            cloud_hypervisor_version: Some(versions.cloud_hypervisor_version.clone()),
            chv_agent_version: Some(versions.chv_agent_version.clone()),
            chv_stord_version: Some(versions.chv_stord_version.clone()),
            chv_nwd_version: Some(versions.chv_nwd_version.clone()),
            host_bundle_version: Some(versions.host_bundle_version.clone()),
            inventory_status: Some(SOURCE_ENROLLMENT.into()),
            storage_classes,
            network_capabilities,
            labels,
            hypervisor_capabilities,
            // #378: the authority mode rides the enrollment inventory
            // (first contact) and is re-reported on every periodic
            // inventory cycle.
            authority_mode: crate::inventory::authority_mode_text(inventory.authority_mode),
            legacy_copy_replay_v1: inventory.legacy_copy_replay_v1,
            agent_transport: endpoint.transport,
            agent_grpc_address: endpoint.address.clone(),
            agent_grpc_port: endpoint.port,
            agent_advertise_addr: endpoint.advertise_addr.clone(),
            reported_unix_ms: now,
        };

        let feature_capabilities = versions.feature_capabilities;
        let version_input = NodeVersionInput {
            node_id: node_id.clone(),
            component_name: COMPONENT_AGENT.into(),
            version: versions.chv_agent_version,
            source: Some(SOURCE_ENROLLMENT.into()),
            reported_unix_ms: now,
        };

        let underlay_endpoint = peer_addr.map(derive_underlay_endpoint);
        let fabric_identity = if inventory.wireguard_public_key.is_empty() {
            None
        } else {
            Some(chv_controlplane_store::FabricIdentityCommit {
                public_key: &inventory.wireguard_public_key,
                underlay_mtu: inventory.underlay_mtu,
                underlay_endpoint: underlay_endpoint.as_deref(),
            })
        };

        let commit = chv_controlplane_store::EnrollmentCommit {
            token: &request.bootstrap_token,
            node_id: node_id.as_str(),
            node: &node_input,
            prepared_credential: prepared_credential.as_ref(),
            inventory: &inventory_input,
            version: &version_input,
            feature_capabilities: &feature_capabilities,
            vtep_ip: if inventory.vtep_ip.is_empty() {
                None
            } else {
                Some(inventory.vtep_ip.as_str())
            },
            fabric_identity,
            migration_tls: migration_tls_metadata.as_ref(),
            invitation_id: invitation_id_for_commit.as_deref(),
            bootstrap_serial: bootstrap_serial_for_commit.as_deref(),
            join_token: None,
            enforce_new_node: invitation_id_for_commit.is_some(),
        };

        // #706 / #1056: token consumption, node + inventory + version +
        // optional VTEP/fabric writes, and the audit-outbox row commit in one
        // transaction. The outbox enqueue is the last fallible statement, so
        // a crash before the dispatcher still leaves pending evidence and
        // every state write rolls back if the evidence cannot be recorded.
        let issued_credential = match chv_controlplane_store::commit_enrollment(
            &self.node_repo,
            &self.token_repo,
            &self.vtep_repo,
            &commit,
            audit.map(AdoptedAudit::insert),
        )
        .await?
        {
            chv_controlplane_store::EnrollmentCommitOutcome::Committed { node_credential } => {
                if let Some(audit) = audit {
                    audit.mark_committed();
                }
                node_credential
            }
            chv_controlplane_store::EnrollmentCommitOutcome::TokenRejected(validation) => {
                return Err(enrollment_token_refusal(&node_id, validation));
            }
            chv_controlplane_store::EnrollmentCommitOutcome::JoinTokenRejected(validation) => {
                return Err(ControlPlaneServiceError::PermissionDenied(format!(
                    "ENROLLMENT_TOKEN_INVALID: join token was refused ({validation:?}); nothing \
                     was enrolled for node {node_id}"
                )));
            }
            chv_controlplane_store::EnrollmentCommitOutcome::NodeExists => {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "NODE_ENROLLMENT_NODE_EXISTS: node {node_id} is already enrolled"
                )));
            }
            chv_controlplane_store::EnrollmentCommitOutcome::Tombstoned => {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "NODE_ENROLLMENT_TOMBSTONED: node {node_id} was removed and cannot be \
                     re-enrolled"
                )));
            }
        };

        Ok(proto::EnrollmentResponse {
            result: Some(proto::ResultMeta {
                operation_id: "".into(),
                status: STATUS_OK.into(),
                node_observed_generation: "".into(),
                error_code: "".into(),
                human_summary: SUMMARY_NODE_ENROLLED.into(),
                receiver_url: String::new(),
            }),
            issued_node_id: node_id.to_string(),
            certificate_pem: identities.client.certificate_pem,
            private_key_pem: identities.client.private_key_pem,
            ca_pem: identities.client.ca_pem,
            server_certificate_pem: identities.server.certificate_pem,
            server_private_key_pem: identities.server.private_key_pem,
            node_credential_id: issued_credential
                .as_ref()
                .map(|c| c.credential.credential_id.clone())
                .unwrap_or_default(),
            node_credential_secret: issued_credential
                .as_ref()
                .map(|c| c.credential.secret.clone())
                .unwrap_or_default(),
            node_credential_audience: issued_credential
                .as_ref()
                .map(|c| c.credential.audience.clone())
                .unwrap_or_default(),
            node_credential_epoch: issued_credential
                .as_ref()
                .map(|c| c.credential.epoch)
                .unwrap_or(0),
            migration_tls: migration_identity,
        })
    }
}

impl EnrollmentServiceImplementation {
    async fn join_node_inner(
        &self,
        request: proto::JoinNodeRequest,
        peer_addr: Option<SocketAddr>,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::JoinNodeResponse, ControlPlaneServiceError> {
        self.check_enrollment_rate_limit(peer_addr)?;
        // JoinNode is the strict modern path shared with the WebUI invitation
        // and CLI helper; keep the legacy EnrollNode compatibility shape above.
        let node_id = crate::node_enrollment::validate_node_id(&request.node_id)?;

        let advertise_addr = request.advertise_addr.trim();
        if advertise_addr.is_empty() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "NODE_ENROLLMENT_ADVERTISE_ADDR_REQUIRED: advertise_addr must be a unicast IP literal; the control plane never auto-detects it"
                    .into(),
            ));
        }
        if advertise_addr.parse::<IpAddr>().is_err() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "NODE_ENROLLMENT_ADVERTISE_ADDR_INVALID: advertise_addr must be a unicast IP literal"
                    .into(),
            ));
        }

        let mut inventory = request
            .inventory
            .ok_or_else(|| ControlPlaneServiceError::InvalidArgument("missing inventory".into()))?;
        if !inventory.node_id.is_empty() && inventory.node_id != node_id.as_str() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "inventory.node_id must equal join node_id".into(),
            ));
        }
        if !inventory.agent_advertise_addr.is_empty()
            && inventory.agent_advertise_addr.trim() != advertise_addr
        {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "inventory.agent_advertise_addr must equal advertise_addr".into(),
            ));
        }
        inventory.node_id = node_id.to_string();
        inventory.agent_transport = proto::AgentTransport::Tcp as i32;
        inventory.agent_advertise_addr = advertise_addr.to_string();
        let versions = request
            .versions
            .ok_or_else(|| ControlPlaneServiceError::InvalidArgument("missing versions".into()))?;

        let endpoint = reported_endpoint(&inventory, &node_id)?;
        self.ensure_multi_host_tcp_advertisement(&node_id, &endpoint)?;
        let advertise_ip = enrollment_advertise_addr(&endpoint)?;

        if request.client_csr_pem.is_empty() || request.server_csr_pem.is_empty() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "node client and server CSRs are required".into(),
            ));
        }

        let Some(enrollment_repo) = &self.node_enrollment else {
            return Err(ControlPlaneServiceError::FailedPrecondition(
                "NODE_ENROLLMENT_UNAVAILABLE: online enrollment is not configured on this control plane"
                    .into(),
            ));
        };

        // Fail closed on credential encryption/topology before consuming a
        // join-token use or signing any certificate.
        let prepared_credential = self.prepare_node_credential(&node_id)?;

        // Advisory preflight; the authoritative consume/re-check happens in
        // the short enrollment transaction below.
        match enrollment_repo
            .validate_join_token(&request.join_token, node_id.as_str())
            .await?
        {
            chv_controlplane_store::JoinTokenValidation::Valid { .. } => {}
            _ => {
                return Err(ControlPlaneServiceError::PermissionDenied(
                    "ENROLLMENT_TOKEN_INVALID: join token is unknown, expired, revoked, exhausted, or not valid for this node; nothing was enrolled"
                        .into(),
                ))
            }
        }
        ensure_new_node_identity_available(enrollment_repo, &node_id).await?;

        let cert_issuer = self
            .cert_issuer
            .as_ref()
            .ok_or_else(|| ControlPlaneServiceError::Internal("CA not configured".into()))?;
        let mut issued_serials = self.node_repo.list_all_issued_certificate_serials().await?;
        let pending_bootstrap_serials = enrollment_repo.list_pending_bootstrap_serials().await?;
        let pending_set: HashSet<&str> = pending_bootstrap_serials
            .iter()
            .map(|serial| serial.trim())
            .filter(|serial| !serial.is_empty())
            .collect();
        let identities = {
            let mut chosen = None;
            for attempt in 0..MAX_CERTIFICATE_ISSUE_ATTEMPTS {
                let candidate = cert_issuer
                    .issue_node_identities_from_csr(
                        &node_id,
                        advertise_ip,
                        &request.client_csr_pem,
                        &request.server_csr_pem,
                    )
                    .await?;
                if candidate.client.serial == candidate.server.serial {
                    continue;
                }
                if issued_serials.iter().any(|s| {
                    s.trim() == candidate.client.serial.trim()
                        || s.trim() == candidate.server.serial.trim()
                }) || pending_set.contains(candidate.client.serial.trim())
                    || pending_set.contains(candidate.server.serial.trim())
                {
                    tracing::warn!(
                        node_id = %node_id,
                        attempt,
                        "freshly signed node identity serial collides with issued or pending serial; regenerating"
                    );
                    continue;
                }
                let revoked = match &self.revocation_repo {
                    Some(repo) => {
                        repo.is_revoked(&candidate.client.serial).await?
                            || repo.is_revoked(&candidate.server.serial).await?
                    }
                    None => false,
                };
                if revoked {
                    tracing::warn!(
                        node_id = %node_id,
                        attempt,
                        "freshly signed node identity serial is revoked; regenerating"
                    );
                    continue;
                }
                chosen = Some(candidate);
                break;
            }
            chosen.ok_or_else(|| {
                ControlPlaneServiceError::Internal(format!(
                    "failed to sign node identities with unrevoked, distinct serials for node {node_id} after {MAX_CERTIFICATE_ISSUE_ATTEMPTS} attempts"
                ))
            })?
        };
        issued_serials.push(identities.client.serial.clone());
        issued_serials.push(identities.server.serial.clone());
        let migration_identity = self
            .issue_migration_identity_if_requested(
                &node_id,
                request.migration_tls.as_ref(),
                Some(inventory.migration_advertise_addr.as_str()),
                &issued_serials,
            )
            .await?;
        let migration_tls_metadata = migration_identity
            .as_ref()
            .map(|identity| {
                crate::migration_tls::issued_migration_tls_metadata_from_identity(
                    &node_id, identity,
                )
            })
            .transpose()?;

        let now = self.now_ms();
        let hostname = if inventory.hostname.trim().is_empty() {
            node_id.to_string()
        } else {
            inventory.hostname.clone()
        };
        let node_input = NodeUpsertInput {
            node_id: node_id.clone(),
            hostname: hostname.clone(),
            display_name: hostname.clone(),
            certificate_serial: Some(identities.client.serial.clone()),
            server_certificate_serial: Some(identities.server.serial.clone()),
            agent_version: Some(versions.chv_agent_version.clone()),
            control_plane_version: Some(env!("CARGO_PKG_VERSION").to_string()),
            agent_transport: endpoint.transport,
            agent_grpc_address: endpoint.address.clone(),
            agent_grpc_port: endpoint.port,
            agent_advertise_addr: endpoint.advertise_addr.clone(),
            enrolled_unix_ms: now,
            last_seen_unix_ms: now,
        };

        let to_json = |values: &Vec<String>,
                       field: &str|
         -> Result<Option<serde_json::Value>, ControlPlaneServiceError> {
            if values.is_empty() {
                Ok(None)
            } else {
                serde_json::to_value(values).map(Some).map_err(|e| {
                    ControlPlaneServiceError::Internal(format!("failed to serialize {field}: {e}"))
                })
            }
        };
        let storage_classes = to_json(&inventory.storage_classes, "storage_classes")?;
        let network_capabilities =
            to_json(&inventory.network_capabilities, "network_capabilities")?;
        let hypervisor_capabilities = to_json(
            &inventory.hypervisor_capabilities,
            "hypervisor_capabilities",
        )?;
        let labels = if inventory.labels.is_empty() {
            None
        } else {
            Some(serde_json::to_value(&inventory.labels).map_err(|e| {
                ControlPlaneServiceError::Internal(format!("failed to serialize labels: {e}"))
            })?)
        };

        let inventory_input = NodeInventoryInput {
            node_id: node_id.clone(),
            architecture: inventory.architecture.clone(),
            kernel_version: None,
            os_release: None,
            cpu_count: inventory.cpu_threads as i32,
            memory_bytes: inventory.memory_bytes as i64,
            disk_bytes: None,
            cloud_hypervisor_version: Some(versions.cloud_hypervisor_version.clone()),
            chv_agent_version: Some(versions.chv_agent_version.clone()),
            chv_stord_version: Some(versions.chv_stord_version.clone()),
            chv_nwd_version: Some(versions.chv_nwd_version.clone()),
            host_bundle_version: Some(versions.host_bundle_version.clone()),
            inventory_status: Some(SOURCE_ENROLLMENT.into()),
            storage_classes,
            network_capabilities,
            labels,
            hypervisor_capabilities,
            authority_mode: crate::inventory::authority_mode_text(inventory.authority_mode),
            legacy_copy_replay_v1: inventory.legacy_copy_replay_v1,
            agent_transport: endpoint.transport,
            agent_grpc_address: endpoint.address.clone(),
            agent_grpc_port: endpoint.port,
            agent_advertise_addr: endpoint.advertise_addr.clone(),
            reported_unix_ms: now,
        };

        let feature_capabilities = versions.feature_capabilities;
        let version_input = NodeVersionInput {
            node_id: node_id.clone(),
            component_name: COMPONENT_AGENT.into(),
            version: versions.chv_agent_version,
            source: Some(SOURCE_ENROLLMENT.into()),
            reported_unix_ms: now,
        };
        let underlay_endpoint = peer_addr.map(derive_underlay_endpoint);
        let fabric_identity = if inventory.wireguard_public_key.is_empty() {
            None
        } else {
            Some(chv_controlplane_store::FabricIdentityCommit {
                public_key: &inventory.wireguard_public_key,
                underlay_mtu: inventory.underlay_mtu,
                underlay_endpoint: underlay_endpoint.as_deref(),
            })
        };
        let vtep_ip = if inventory.vtep_ip.is_empty() {
            None
        } else {
            Some(inventory.vtep_ip.as_str())
        };

        let commit = chv_controlplane_store::EnrollmentCommit {
            token: "",
            node_id: node_id.as_str(),
            node: &node_input,
            prepared_credential: prepared_credential.as_ref(),
            inventory: &inventory_input,
            version: &version_input,
            feature_capabilities: &feature_capabilities,
            vtep_ip,
            fabric_identity,
            migration_tls: migration_tls_metadata.as_ref(),
            invitation_id: None,
            bootstrap_serial: None,
            join_token: Some(&request.join_token),
            enforce_new_node: true,
        };
        let issued_credential = match chv_controlplane_store::commit_enrollment(
            &self.node_repo,
            &self.token_repo,
            &self.vtep_repo,
            &commit,
            audit.map(AdoptedAudit::insert),
        )
        .await?
        {
            chv_controlplane_store::EnrollmentCommitOutcome::Committed { node_credential } => {
                if let Some(audit) = audit {
                    audit.mark_committed();
                }
                node_credential
            }
            chv_controlplane_store::EnrollmentCommitOutcome::TokenRejected(_)
            | chv_controlplane_store::EnrollmentCommitOutcome::JoinTokenRejected(_) => {
                return Err(ControlPlaneServiceError::PermissionDenied(
                    "ENROLLMENT_TOKEN_INVALID: join token is unknown, expired, revoked, exhausted, or not valid for this node; nothing was enrolled"
                        .into(),
                ))
            }
            chv_controlplane_store::EnrollmentCommitOutcome::NodeExists => {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "NODE_ENROLLMENT_NODE_EXISTS: node {node_id} is already enrolled"
                )))
            }
            chv_controlplane_store::EnrollmentCommitOutcome::Tombstoned => {
                return Err(ControlPlaneServiceError::Conflict(format!(
                    "NODE_ENROLLMENT_TOMBSTONED: node {node_id} was removed and cannot be re-enrolled"
                )))
            }
        };

        Ok(proto::JoinNodeResponse {
            result: Some(proto::ResultMeta {
                operation_id: String::new(),
                status: STATUS_OK.into(),
                node_observed_generation: String::new(),
                error_code: String::new(),
                human_summary: SUMMARY_NODE_ENROLLED.into(),
                receiver_url: String::new(),
            }),
            issued_node_id: node_id.to_string(),
            certificate_pem: identities.client.certificate_pem,
            server_certificate_pem: identities.server.certificate_pem,
            ca_pem: identities.client.ca_pem,
            node_credential_id: issued_credential
                .as_ref()
                .map(|c| c.credential.credential_id.clone())
                .unwrap_or_default(),
            node_credential_secret: issued_credential
                .as_ref()
                .map(|c| c.credential.secret.clone())
                .unwrap_or_default(),
            node_credential_audience: issued_credential
                .as_ref()
                .map(|c| c.credential.audience.clone())
                .unwrap_or_default(),
            node_credential_epoch: issued_credential
                .as_ref()
                .map(|c| c.credential.epoch)
                .unwrap_or(0),
            migration_tls: migration_identity,
        })
    }

    async fn rotate_node_certificate_impl(
        &self,
        request: proto::RotateNodeCertificateRequest,
        presented_serial: Option<String>,
        allow_insecure: bool,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::RotateNodeCertificateResponse, ControlPlaneServiceError> {
        let node_id = NodeId::new(request.node_id).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid node_id: {}", e))
        })?;

        let meta = request
            .meta
            .ok_or_else(|| ControlPlaneServiceError::InvalidArgument("missing meta".into()))?;

        // Load the currently trusted serials before minting anything. A
        // missing node is NotFound (not a proof-of-possession failure); an
        // existing node with a NULL serial is a legacy row we cannot safely
        // rotate. The previous serial is the single-use, time-bounded recovery
        // proof for a rotation whose response was lost after the control plane
        // committed.
        let stored = self.node_repo.get_certificate_serials(&node_id).await?;
        let stored_serial = stored.certificate_serial.clone();
        let previous_serial = stored.previous_certificate_serial.clone();
        let mut proof_serial: Option<String> = None;

        if !allow_insecure {
            let expected = stored_serial.as_deref().ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "node {node_id} has no recorded certificate serial (legacy enrollment); \
                     re-enroll the node before rotating its certificate"
                ))
            })?;
            let presented = presented_serial.as_deref().ok_or_else(|| {
                ControlPlaneServiceError::PermissionDenied(
                    "certificate rotation requires proof of possession of the current or \
                     immediately previous node certificate serial"
                        .into(),
                )
            })?;
            let uses_previous = presented != expected;
            if uses_previous && previous_serial.as_deref() != Some(presented) {
                tracing::warn!(
                    node_id = %node_id,
                    presented_serial = %presented,
                    "rejecting certificate rotation: presented serial is neither the active nor \
                     the immediately previous serial"
                );
                return Err(ControlPlaneServiceError::PermissionDenied(
                    "presented certificate serial does not match the node's active or \
                     immediately previous certificate; re-enroll if the current certificate \
                     was lost"
                        .into(),
                ));
            }
            if uses_previous {
                // A predecessor is recovery proof for a rotation whose
                // response was lost, not standing authority. It is single-use
                // (the successful rotation consumes it and promotes the
                // displaced current credential) and only accepted while the
                // window recorded at the displacing rotation is open.
                let within_window = stored
                    .previous_certificate_proof_expires_at
                    .is_some_and(|expires| expires >= time::OffsetDateTime::now_utc());
                if !within_window {
                    tracing::warn!(
                        node_id = %node_id,
                        presented_serial = %presented,
                        "rejecting certificate rotation: the predecessor recovery window has \
                         closed"
                    );
                    return Err(ControlPlaneServiceError::PermissionDenied(
                        "the presented certificate is a superseded predecessor whose recovery \
                         window has closed; the current certificate must prove possession or \
                         the node must re-enroll"
                            .into(),
                    ));
                }
                tracing::info!(
                    node_id = %node_id,
                    presented_serial = %presented,
                    active_serial = %expected,
                    "accepting one recovery rotation from the immediately previous serial"
                );
            }

            // A revoked serial must never be exchangeable for a fresh
            // certificate: otherwise a thief holding the stolen certificate
            // could rotate to a new, unrevoked one. Check the serial actually
            // presented (which may be the previous one). The store's
            // compare-and-swap also refuses a revoked presented or active
            // serial, closing the check-to-commit race.
            if let Some(repo) = &self.revocation_repo {
                if repo.is_revoked(presented).await? {
                    tracing::warn!(
                        node_id = %node_id,
                        certificate_serial = %presented,
                        "rejecting certificate rotation: presented certificate is revoked"
                    );
                    return Err(ControlPlaneServiceError::PermissionDenied(
                        "the presented certificate has been revoked; re-enroll the node with a \
                         fresh bootstrap token"
                            .into(),
                    ));
                }
            }
            proof_serial = Some(presented.to_string());
        }

        // Prepare the rotated per-node credential before minting certificates:
        // encryption failure must not produce a half-applied identity.
        let prepared_credential = self.prepare_node_credential(&node_id)?;

        // Only now, after the proof-of-possession check, mint the new certs.
        let cert_issuer = self
            .cert_issuer
            .as_ref()
            .ok_or_else(|| ControlPlaneServiceError::Internal("CA not configured".into()))?;
        let transport_record = self.node_repo.get_node_transport(&node_id).await?;
        let advertise_addr =
            rotation_advertise_addr(&node_id, &transport_record, self.deployment_topology)?;
        let mut issued_serials = self.node_repo.list_all_issued_certificate_serials().await?;
        let identities = issue_unrevoked_node_identities(
            cert_issuer.as_ref(),
            &node_id,
            advertise_addr,
            self.revocation_repo.as_ref(),
            &issued_serials,
        )
        .await?;
        issued_serials.push(identities.client.serial.clone());
        issued_serials.push(identities.server.serial.clone());
        let persisted_migration_address = if request.migration_tls.is_some() {
            let endpoint = self
                .migration_endpoint_repo
                .get(&node_id)
                .await?
                .ok_or_else(|| {
                    ControlPlaneServiceError::FailedPrecondition(format!(
                        "node {node_id} has no reported [migration] advertise_address; migration identity rotation is refused"
                    ))
                })?;
            Some(endpoint.advertise_address.clone())
        } else {
            None
        };
        let migration_identity = self
            .issue_migration_identity_if_requested(
                &node_id,
                request.migration_tls.as_ref(),
                persisted_migration_address.as_deref(),
                &issued_serials,
            )
            .await?;
        let migration_tls_metadata = migration_identity
            .as_ref()
            .map(|identity| {
                crate::migration_tls::issued_migration_tls_metadata_from_identity(
                    &node_id, identity,
                )
            })
            .transpose()?;

        // Commit with a compare-and-swap against the serial we validated. If a
        // concurrent rotation won the race, do not hand out this key material.
        let issued_credential: Option<IssuedNodeAgentCredential> = match stored_serial.as_deref() {
            Some(expected) => {
                let proof = proof_serial.as_deref().unwrap_or(expected);
                let outcome = self
                    .node_repo
                    .rotate_certificate_serials_with_proof_credential_and_migration(
                        &node_id,
                        expected,
                        proof,
                        &identities.client.serial,
                        Some(&identities.server.serial),
                        prepared_credential.as_ref(),
                        audit.map(AdoptedAudit::insert),
                        migration_tls_metadata.as_ref(),
                    )
                    .await?;
                if !outcome.rotated {
                    return Err(ControlPlaneServiceError::Conflict(format!(
                        "certificate rotation for node {node_id} lost a concurrent rotation \
                             race; retry with the current certificate"
                    )));
                }
                outcome.node_credential
            }
            // Insecure/dev mode only: no stored node-client serial to compare
            // against (legacy row). Preserve the existing unconditional
            // node-client serial update so local development/tests keep
            // working. The returned node-server serial is left unrecorded on
            // this legacy branch; any issued migration client/server leaf
            // serials and public issued metadata are still recorded atomically
            // with the update and audit/credential writes.
            None => {
                self.node_repo
                    .update_certificate_serial_with_credential_and_migration(
                        &node_id,
                        &identities.client.serial,
                        prepared_credential.as_ref(),
                        audit.map(AdoptedAudit::insert),
                        migration_tls_metadata.as_ref(),
                    )
                    .await?
            }
        };
        if let Some(audit) = audit {
            audit.mark_committed();
        }

        Ok(proto::RotateNodeCertificateResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id,
                status: STATUS_OK.into(),
                node_observed_generation: "".into(),
                error_code: "".into(),
                human_summary: SUMMARY_CERT_ROTATED.into(),
                receiver_url: String::new(),
            }),
            certificate_pem: identities.client.certificate_pem,
            private_key_pem: identities.client.private_key_pem,
            ca_pem: identities.client.ca_pem,
            server_certificate_pem: identities.server.certificate_pem,
            server_private_key_pem: identities.server.private_key_pem,
            node_credential_id: issued_credential
                .as_ref()
                .map(|c| c.credential.credential_id.clone())
                .unwrap_or_default(),
            node_credential_secret: issued_credential
                .as_ref()
                .map(|c| c.credential.secret.clone())
                .unwrap_or_default(),
            node_credential_audience: issued_credential
                .as_ref()
                .map(|c| c.credential.audience.clone())
                .unwrap_or_default(),
            node_credential_epoch: issued_credential
                .as_ref()
                .map(|c| c.credential.epoch)
                .unwrap_or(0),
            migration_tls: migration_identity,
        })
    }

    async fn report_bootstrap_result_impl(
        &self,
        request: proto::ReportBootstrapResultRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let node_id = NodeId::new(request.node_id).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid node_id: {}", e))
        })?;

        let meta = request
            .meta
            .ok_or_else(|| ControlPlaneServiceError::InvalidArgument("missing meta".into()))?;

        let status_lower = request.bootstrap_status.to_lowercase();
        let success = status_lower == "success" || status_lower == "ok";

        // PERSIST BOOTSTRAP RESULT
        self.node_repo
            .upsert_bootstrap_result(
                &NodeBootstrapResultInput {
                    node_id,
                    operation_id: if meta.operation_id.is_empty() {
                        None
                    } else {
                        Some(meta.operation_id.clone())
                    },
                    success,
                    error_message: if success { None } else { Some(request.message) },
                    details: None, // bootstrap report doesn't have details_json yet
                    started_unix_ms: None,
                    completed_unix_ms: self.now_ms(),
                },
                audit.map(AdoptedAudit::insert),
            )
            .await?;
        if let Some(audit) = audit {
            audit.mark_committed();
        }

        Ok(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id,
                status: STATUS_OK.into(),
                node_observed_generation: "".into(),
                error_code: "".into(),
                human_summary: SUMMARY_BOOTSTRAP_REPORTED.into(),
                receiver_url: String::new(),
            }),
        })
    }
}

pub struct CaBackedCertificateIssuer {
    ca_issuer: rcgen::Issuer<'static, rcgen::KeyPair>,
    ca_pem: String,
}

impl CaBackedCertificateIssuer {
    pub fn new(ca_cert_pem: &str, ca_key_pem: &str) -> Result<Self, ControlPlaneServiceError> {
        let ca_key_pair = rcgen::KeyPair::from_pem(ca_key_pem).map_err(|e| {
            ControlPlaneServiceError::Internal(format!("failed to parse CA key: {}", e))
        })?;

        let ca_issuer = rcgen::Issuer::from_ca_cert_pem(ca_cert_pem, ca_key_pair).map_err(|e| {
            ControlPlaneServiceError::Internal(format!("failed to parse CA cert: {}", e))
        })?;

        Ok(Self {
            ca_issuer,
            ca_pem: ca_cert_pem.to_string(),
        })
    }
}

#[async_trait]
impl CertificateIssuer for CaBackedCertificateIssuer {
    async fn issue_node_identities(
        &self,
        node_id: &NodeId,
        advertise_addr: Option<IpAddr>,
    ) -> Result<IssuedNodeIdentities, ControlPlaneServiceError> {
        use rcgen::string::Ia5String;
        use rcgen::{
            CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair,
            KeyUsagePurpose, SanType,
        };

        if let Some(addr) = advertise_addr {
            validate_unicast_advertise_addr(addr)?;
        }

        // `CertificateParams::default()` leaves the validity unbounded in
        // practice (1975→4096), which makes the "short-lived certificate plus
        // denylist" revocation story untrue (#661 review H3). Issued node
        // certs are intentionally bounded: five minutes of clock skew on the
        // not-before side, 90 days of life. Agents rotate every 12 hours, so
        // this is a safety bound, not the normal renewal mechanism. Existing
        // certificates are unaffected. Both identities share one window.
        let now = time::OffsetDateTime::now_utc();
        let not_before = now - time::Duration::minutes(5);
        let not_after = now + time::Duration::days(90);

        let dns_name = Ia5String::try_from(node_id.as_str()).map_err(|e| {
            ControlPlaneServiceError::Internal(format!("invalid node_id for DNS: {}", e))
        })?;

        let client_serial = chv_common::gen_short_id();
        let mut server_serial = chv_common::gen_short_id();
        // The two identities are distinct credentials; reusing a serial would
        // make audit and revocation unable to tell them apart. Retry the
        // server serial a bounded number of times.
        for _ in 0..MAX_CERTIFICATE_ISSUE_ATTEMPTS {
            if server_serial != client_serial {
                break;
            }
            server_serial = chv_common::gen_short_id();
        }
        if server_serial == client_serial {
            return Err(ControlPlaneServiceError::Internal(format!(
                "failed to mint distinct node identity serials for node {node_id} \
                 after {MAX_CERTIFICATE_ISSUE_ATTEMPTS} attempts"
            )));
        }

        let mint = |serial: &str,
                    extended_key_usage: ExtendedKeyUsagePurpose,
                    ip_san: Option<IpAddr>|
         -> Result<IssuedCertificate, ControlPlaneServiceError> {
            let mut params = CertificateParams::default();
            params.distinguished_name = DistinguishedName::new();
            params
                .distinguished_name
                .push(DnType::CommonName, node_id.as_str());
            params
                .distinguished_name
                .push(DnType::OrganizationalUnitName, CERT_CLASS_OU_MANAGED);
            params.not_before = not_before;
            params.not_after = not_after;
            // The node id is always the first DNS SAN: peer identity
            // derivation prefers it over the CN.
            params
                .subject_alt_names
                .push(SanType::DnsName(dns_name.clone()));
            if let Some(addr) = ip_san {
                params.subject_alt_names.push(SanType::IpAddress(addr));
            }
            params.is_ca = IsCa::NoCa;
            params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
            params.extended_key_usages = vec![extended_key_usage];
            params.serial_number = Some(rcgen::SerialNumber::from(serial.as_bytes().to_vec()));

            let key_pair = KeyPair::generate()
                .map_err(|e| ControlPlaneServiceError::Internal(e.to_string()))?;
            let cert = params.signed_by(&key_pair, &self.ca_issuer).map_err(|e| {
                ControlPlaneServiceError::Internal(format!("signing failed: {}", e))
            })?;
            Ok(IssuedCertificate {
                certificate_pem: cert.pem().into_bytes(),
                private_key_pem: key_pair.serialize_pem().into_bytes(),
                ca_pem: self.ca_pem.as_bytes().to_vec(),
                serial: serial.to_string(),
            })
        };

        let client = mint(&client_serial, ExtendedKeyUsagePurpose::ClientAuth, None)?;
        let server = mint(
            &server_serial,
            ExtendedKeyUsagePurpose::ServerAuth,
            advertise_addr,
        )?;
        Ok(IssuedNodeIdentities { client, server })
    }

    async fn issue_bootstrap_certificate(
        &self,
        node_id: &NodeId,
        ttl: time::Duration,
    ) -> Result<IssuedCertificate, ControlPlaneServiceError> {
        use rcgen::string::Ia5String;
        use rcgen::{
            CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair,
            KeyUsagePurpose, SanType,
        };

        let now = time::OffsetDateTime::now_utc();
        let not_before = now - time::Duration::minutes(5);
        let not_after = now + ttl + time::Duration::minutes(5);
        let dns_name = Ia5String::try_from(node_id.as_str()).map_err(|e| {
            ControlPlaneServiceError::Internal(format!("invalid node_id for DNS: {e}"))
        })?;
        let serial = chv_common::gen_short_id();
        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        params
            .distinguished_name
            .push(DnType::CommonName, node_id.as_str());
        params
            .distinguished_name
            .push(DnType::OrganizationalUnitName, CERT_CLASS_OU_BOOTSTRAP);
        params.not_before = not_before;
        params.not_after = not_after;
        params.subject_alt_names.push(SanType::DnsName(dns_name));
        params.is_ca = IsCa::NoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        params.serial_number = Some(rcgen::SerialNumber::from(serial.as_bytes().to_vec()));
        let key_pair =
            KeyPair::generate().map_err(|e| ControlPlaneServiceError::Internal(e.to_string()))?;
        let cert = params
            .signed_by(&key_pair, &self.ca_issuer)
            .map_err(|e| ControlPlaneServiceError::Internal(format!("signing failed: {e}")))?;
        Ok(IssuedCertificate {
            certificate_pem: cert.pem().into_bytes(),
            private_key_pem: key_pair.serialize_pem().into_bytes(),
            ca_pem: self.ca_pem.as_bytes().to_vec(),
            serial,
        })
    }

    async fn issue_node_identities_from_csr(
        &self,
        node_id: &NodeId,
        advertise_addr: Option<IpAddr>,
        client_csr_pem: &[u8],
        server_csr_pem: &[u8],
    ) -> Result<IssuedNodeIdentities, ControlPlaneServiceError> {
        if let Some(addr) = advertise_addr {
            validate_unicast_advertise_addr(addr)?;
        }
        let client_serial = chv_common::gen_short_id();
        let mut server_serial = chv_common::gen_short_id();
        for _ in 0..MAX_CERTIFICATE_ISSUE_ATTEMPTS {
            if server_serial != client_serial {
                break;
            }
            server_serial = chv_common::gen_short_id();
        }
        if server_serial == client_serial {
            return Err(ControlPlaneServiceError::Internal(format!(
                "failed to mint distinct node identity serials for node {node_id} after \
                 {MAX_CERTIFICATE_ISSUE_ATTEMPTS} attempts"
            )));
        }
        let client = self.sign_csr(
            node_id,
            client_csr_pem,
            &client_serial,
            rcgen::ExtendedKeyUsagePurpose::ClientAuth,
            None,
        )?;
        let server = self.sign_csr(
            node_id,
            server_csr_pem,
            &server_serial,
            rcgen::ExtendedKeyUsagePurpose::ServerAuth,
            advertise_addr,
        )?;
        Ok(IssuedNodeIdentities { client, server })
    }
}

impl CaBackedCertificateIssuer {
    fn sign_csr(
        &self,
        node_id: &NodeId,
        csr_pem: &[u8],
        serial: &str,
        eku: rcgen::ExtendedKeyUsagePurpose,
        advertise_addr: Option<IpAddr>,
    ) -> Result<IssuedCertificate, ControlPlaneServiceError> {
        use rcgen::string::Ia5String;
        use rcgen::{
            CertificateSigningRequestParams, DistinguishedName, DnType, IsCa, KeyUsagePurpose,
            SanType,
        };
        if csr_pem.is_empty() || csr_pem.len() > 64 * 1024 {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "node CSR is empty or exceeds 64 KiB".into(),
            ));
        }
        let csr_str = std::str::from_utf8(csr_pem).map_err(|_| {
            ControlPlaneServiceError::InvalidArgument("node CSR is not valid UTF-8 PEM".into())
        })?;
        let mut csr = CertificateSigningRequestParams::from_pem(csr_str).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid node CSR: {e}"))
        })?;
        let cn = csr_subject_cn(csr_pem)?;
        if cn.as_deref() != Some(node_id.as_str()) {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "node CSR subject CN must equal node id {node_id}"
            )));
        }
        for san in &csr.params.subject_alt_names {
            match san {
                SanType::DnsName(dns) if dns.as_str() == node_id.as_str() => {}
                SanType::DnsName(dns) => {
                    return Err(ControlPlaneServiceError::InvalidArgument(format!(
                        "node CSR DNS SAN {:?} does not match node id {:?}",
                        dns.as_str(),
                        node_id.as_str()
                    )));
                }
                _ => {}
            }
        }
        let now = time::OffsetDateTime::now_utc();
        let params = &mut csr.params;
        params.distinguished_name = DistinguishedName::new();
        params
            .distinguished_name
            .push(DnType::CommonName, node_id.as_str());
        params
            .distinguished_name
            .push(DnType::OrganizationalUnitName, CERT_CLASS_OU_MANAGED);
        let dns_name = Ia5String::try_from(node_id.as_str()).map_err(|e| {
            ControlPlaneServiceError::Internal(format!("invalid node_id for DNS: {e}"))
        })?;
        params.subject_alt_names = vec![SanType::DnsName(dns_name)];
        if let Some(addr) = advertise_addr {
            params.subject_alt_names.push(SanType::IpAddress(addr));
        }
        params.is_ca = IsCa::NoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![eku];
        params.serial_number = Some(rcgen::SerialNumber::from(serial.as_bytes().to_vec()));
        params.not_before = now - time::Duration::minutes(5);
        params.not_after = now + time::Duration::days(90);
        let signed = csr.signed_by(&self.ca_issuer).map_err(|e| {
            ControlPlaneServiceError::Internal(format!("signing node CSR failed: {e}"))
        })?;
        Ok(IssuedCertificate {
            certificate_pem: signed.pem().into_bytes(),
            private_key_pem: Vec::new(),
            ca_pem: self.ca_pem.as_bytes().to_vec(),
            serial: serial.to_string(),
        })
    }
}

fn csr_subject_cn(csr_pem: &[u8]) -> Result<Option<String>, ControlPlaneServiceError> {
    let (_, pem) = x509_parser::pem::parse_x509_pem(csr_pem).map_err(|e| {
        ControlPlaneServiceError::InvalidArgument(format!("invalid node CSR PEM: {e}"))
    })?;
    use x509_parser::prelude::FromDer;
    let (_, csr) =
        x509_parser::certification_request::X509CertificationRequest::from_der(&pem.contents)
            .map_err(|e| {
                ControlPlaneServiceError::InvalidArgument(format!("invalid node CSR X.509: {e}"))
            })?;
    let cn = csr
        .certification_request_info
        .subject
        .iter_common_name()
        .next()
        .and_then(|cn| cn.as_str().ok())
        .map(str::to_string);
    Ok(cn)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chv_controlplane_store::{
        test_util::TestDb, CertificateRevocationRepository, RevokeCertificateInput,
    };
    use std::collections::VecDeque;
    use std::sync::Mutex;

    /// Issuer stub that returns a scripted sequence of serial pairs.
    struct SequenceIssuer {
        pairs: Mutex<VecDeque<(String, String)>>,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl SequenceIssuer {
        /// Each single serial is paired with a derived server serial; useful
        /// for the client-only helper tests.
        fn new(serials: &[&str]) -> Self {
            let pairs: Vec<(String, String)> = serials
                .iter()
                .map(|s| ((*s).to_string(), format!("{s}-server")))
                .collect();
            Self {
                pairs: Mutex::new(pairs.into()),
                calls: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn with_pairs(pairs: &[(&str, &str)]) -> Self {
            Self {
                pairs: Mutex::new(
                    pairs
                        .iter()
                        .map(|(client, server)| ((*client).to_string(), (*server).to_string()))
                        .collect(),
                ),
                calls: std::sync::atomic::AtomicUsize::new(0),
            }
        }
    }

    fn issued_identity(serial: String) -> IssuedCertificate {
        IssuedCertificate {
            certificate_pem: vec![],
            private_key_pem: vec![],
            ca_pem: vec![],
            serial,
        }
    }

    #[async_trait]
    impl CertificateIssuer for SequenceIssuer {
        async fn issue_node_identities(
            &self,
            _node_id: &NodeId,
            _advertise_addr: Option<IpAddr>,
        ) -> Result<IssuedNodeIdentities, ControlPlaneServiceError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let (client, server) = self
                .pairs
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| ("00000000".into(), "00000001".into()));
            Ok(IssuedNodeIdentities {
                client: issued_identity(client),
                server: issued_identity(server),
            })
        }
    }

    async fn revoked_repo(serials: &[&str]) -> (TestDb, CertificateRevocationRepository) {
        let db = TestDb::new().await;
        let repo = CertificateRevocationRepository::new(db.pool.clone());
        for serial in serials {
            repo.revoke(&RevokeCertificateInput {
                certificate_serial: serial,
                node_id: "node-m4",
                reason: "test",
                revoked_by: None,
                revoked_at: None,
                expires_at: None,
            })
            .await
            .unwrap();
        }
        (db, repo)
    }

    #[tokio::test]
    async fn minted_serial_colliding_with_denylist_is_regenerated() {
        let (_db, repo) = revoked_repo(&["aaaaaaaa"]).await;
        let issuer = SequenceIssuer::new(&["aaaaaaaa", "bbbbbbbb"]);
        let node_id = NodeId::new("node-m4").unwrap();

        let issued = issue_unrevoked_node_identities(&issuer, &node_id, None, Some(&repo), &[])
            .await
            .expect("second serial is not revoked")
            .client;

        assert_eq!(issued.serial, "bbbbbbbb");
        assert_eq!(
            issuer.calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "a revoked collision must be discarded and re-minted exactly once"
        );
    }

    #[tokio::test]
    async fn minted_serial_colliding_with_issued_history_is_regenerated() {
        let issuer = SequenceIssuer::new(&["aaaaaaaa", "bbbbbbbb"]);
        let node_id = NodeId::new("node-m4").unwrap();
        let issued_history = vec!["aaaaaaaa".to_string()];

        let issued =
            issue_unrevoked_node_identities(&issuer, &node_id, None, None, &issued_history)
                .await
                .expect("second serial is not in issued history")
                .client;

        assert_eq!(issued.serial, "bbbbbbbb");
        assert_eq!(
            issuer.calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "a serial already present in global issuance history must be discarded"
        );
    }

    #[tokio::test]
    async fn minted_serial_exhaustion_fails_closed() {
        let (_db, repo) = revoked_repo(&["aaaaaaaa"]).await;
        // Every attempt collides.
        let serials = vec!["aaaaaaaa"; MAX_CERTIFICATE_ISSUE_ATTEMPTS];
        let issuer = SequenceIssuer::new(&serials);
        let node_id = NodeId::new("node-m4").unwrap();

        let error = match issue_unrevoked_node_identities(&issuer, &node_id, None, Some(&repo), &[])
            .await
        {
            Ok(_) => panic!("must fail instead of issuing a revoked serial"),
            Err(error) => error,
        };

        assert!(matches!(error, ControlPlaneServiceError::Internal(_)));
        assert_eq!(
            issuer.calls.load(std::sync::atomic::Ordering::SeqCst),
            MAX_CERTIFICATE_ISSUE_ATTEMPTS
        );
    }

    #[tokio::test]
    async fn no_denylist_configured_accepts_first_serial() {
        let issuer = SequenceIssuer::new(&["cccccccc"]);
        let node_id = NodeId::new("node-m4").unwrap();

        let issued = issue_unrevoked_node_identities(&issuer, &node_id, None, None, &[])
            .await
            .expect("no denylist means no collision check")
            .client;

        assert_eq!(issued.serial, "cccccccc");
        assert_eq!(issuer.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn revoked_server_serial_is_regenerated_even_when_client_is_clean() {
        let (_db, repo) = revoked_repo(&["server-blocked"]).await;
        let issuer = SequenceIssuer::with_pairs(&[
            ("client-first", "server-blocked"),
            ("client-second", "server-clean"),
        ]);
        let node_id = NodeId::new("node-m4").unwrap();

        let identities = issue_unrevoked_node_identities(&issuer, &node_id, None, Some(&repo), &[])
            .await
            .expect("second pair has an unrevoked server serial");

        assert_eq!(identities.client.serial, "client-second");
        assert_eq!(identities.server.serial, "server-clean");
        assert_eq!(
            issuer.calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "a revoked server serial must discard the whole pair and re-mint"
        );
    }

    #[tokio::test]
    async fn duplicate_client_and_server_serials_are_never_returned() {
        let issuer = SequenceIssuer::with_pairs(&[
            ("same-serial", "same-serial"),
            ("client-two", "server-two"),
        ]);
        let node_id = NodeId::new("node-m4").unwrap();

        let identities = issue_unrevoked_node_identities(&issuer, &node_id, None, None, &[])
            .await
            .expect("second pair is distinct");

        assert_eq!(identities.client.serial, "client-two");
        assert_eq!(identities.server.serial, "server-two");
        assert_eq!(issuer.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    }
}

#[cfg(test)]
mod audit_coupling_tests {
    use super::*;
    use chv_controlplane_store::{test_util::TestDb, AuditLogInsert, AuditOutboxInsert};
    use std::sync::Arc;

    fn outbox_insert(outbox_id: &str, metadata: String) -> AuditOutboxInsert {
        AuditOutboxInsert {
            outbox_id: outbox_id.into(),
            audit_id: format!("audit-{outbox_id}"),
            payload: AuditLogInsert {
                occurred_at_ms: 1_000,
                actor_id: "node-a".into(),
                actor_username: "node-a".into(),
                actor_role: "node".into(),
                action: "RotateNodeCertificate".into(),
                method: "gRPC".into(),
                path: "chv.controlplane.node.v1.EnrollmentService/RotateNodeCertificate".into(),
                resource_kind: Some("node".into()),
                resource_id: Some("node-a".into()),
                outcome: "success".into(),
                status_code: 200,
                correlation_id: None,
                operation_id: None,
                source_ip: None,
                metadata,
            },
            created_at_ms: 1_000,
        }
    }

    struct StaticSerialIssuer;

    #[async_trait]
    impl CertificateIssuer for StaticSerialIssuer {
        async fn issue_node_identities(
            &self,
            _node_id: &NodeId,
            _advertise_addr: Option<IpAddr>,
        ) -> Result<IssuedNodeIdentities, ControlPlaneServiceError> {
            Ok(IssuedNodeIdentities {
                client: IssuedCertificate {
                    certificate_pem: vec![],
                    private_key_pem: vec![],
                    ca_pem: vec![],
                    serial: "serial-new".into(),
                },
                server: IssuedCertificate {
                    certificate_pem: vec![],
                    private_key_pem: vec![],
                    ca_pem: vec![],
                    serial: "serial-new-server".into(),
                },
            })
        }
    }

    /// An adopted rotation whose audit payload exceeds the store's 16 KiB
    /// bound must fail closed: the transaction is rolled back, so neither
    /// the new serial nor an outbox row exists.
    #[tokio::test]
    async fn oversized_audit_payload_rolls_back_the_adopted_rotation() {
        let db = TestDb::new().await;
        let node_repo = NodeRepository::new(db.pool.clone());
        node_repo
            .upsert_node(&NodeUpsertInput {
                node_id: NodeId::new("node-a").unwrap(),
                hostname: "node-a".into(),
                display_name: "node-a".into(),
                certificate_serial: Some("old-serial".into()),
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
            .expect("seed node");

        let service = EnrollmentServiceImplementation::new(
            node_repo.clone(),
            BootstrapTokenRepository::new(db.pool.clone()),
            Some(Arc::new(StaticSerialIssuer)),
            VtepRepository::new(db.pool.clone()),
        );

        // > the 16 KiB payload bound enforced by `enqueue_on_tx`.
        let oversized = outbox_insert("ob-oversized", "x".repeat(16 * 1024 + 1));
        let committed = std::sync::atomic::AtomicBool::new(false);
        let coupling = AdoptedAudit::new(&oversized, &committed);
        let error = service
            .rotate_node_certificate(
                proto::RotateNodeCertificateRequest {
                    migration_tls: None,
                    meta: Some(proto::RequestMeta::default()),
                    node_id: "node-a".into(),
                },
                Some("old-serial".into()),
                false,
                Some(&coupling),
            )
            .await
            .expect_err("oversized evidence must fail the mutation closed");
        assert!(
            matches!(error, ControlPlaneServiceError::Store(_)),
            "expected a store validation error, got {error:?}"
        );

        assert_eq!(
            node_repo
                .get_certificate_serial(&NodeId::new("node-a").unwrap())
                .await
                .expect("read serial")
                .as_deref(),
            Some("old-serial"),
            "the certificate rotation must roll back"
        );
        let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
            .fetch_one(&db.pool)
            .await
            .expect("count outbox");
        assert_eq!(outbox_rows, 0, "no outbox row survives the rollback");
        let history_rows: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM node_certificate_issued_serials \
             WHERE node_id = 'node-a' AND serial IN ('serial-new', 'serial-new-server')",
        )
        .fetch_one(&db.pool)
        .await
        .expect("count issued history");
        assert_eq!(
            history_rows, 0,
            "issued-serial history commits (or rolls back) with the rotation"
        );
    }
}

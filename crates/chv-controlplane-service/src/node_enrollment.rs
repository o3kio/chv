//! Online node-enrollment invitations and shared CLI join tokens (#1350).
//!
//! This service is the capability-gated orchestration layer over
//! [`chv_controlplane_store::NodeEnrollmentRepository`]. It mints one-time
//! bootstrap identities or shared join tokens before a short SQLite
//! transaction, never persists plaintext secrets, and fails closed whenever the
//! deployment is not a multi-host control plane with a node CA and
//! credential-encryption key available.

use crate::audit_coupling::AdoptedAudit;
use crate::enrollment::CertificateIssuer;
use crate::error::ControlPlaneServiceError;
use crate::request_rate_limit::RequestRateLimiter;
use chv_config::DeploymentTopology;
use chv_controlplane_store::{
    BootstrapTokenRepository, CancelInvitationOutcome, CertificateRevocationRepository,
    CreateInvitationInput, CreateInvitationOutcome, CreateJoinTokenInput, CreateJoinTokenOutcome,
    EnrollmentInvitationView, NodeAgentCredentialRepository, NodeEnrollmentRepository,
    NodeJoinTokenView, NodeRepository, INTENT_KIND_NEW,
};
use chv_controlplane_types::domain::NodeId;
use chv_controlplane_types::transport::is_unicast_endpoint_host;
use rand::RngExt;
use serde::Serialize;
use std::net::IpAddr;
use std::sync::Arc;
use time::{Duration, OffsetDateTime};
use x509_parser::prelude::FromDer;

pub const INVITATION_TTL_MIN_SECS: u64 = 300;
pub const INVITATION_TTL_DEFAULT_SECS: u64 = 1800;
pub const INVITATION_TTL_MAX_SECS: u64 = 3600;
pub const JOIN_TOKEN_TTL_MIN_SECS: u64 = 300;
pub const JOIN_TOKEN_TTL_DEFAULT_SECS: u64 = 1800;
pub const JOIN_TOKEN_TTL_MAX_SECS: u64 = 3600;
pub const MAX_PENDING_INVITATIONS: i64 = chv_controlplane_store::MAX_PENDING_INVITATIONS;
pub const MAX_JOIN_TOKEN_USES: i64 = 1000;
pub const ADMIN_MUTATION_RATE_LIMIT_PER_MINUTE: usize = 30;
const BOOTSTRAP_SERIAL_ATTEMPTS: usize = 16;

/// Public capability snapshot for the WebUI/CLI. Never contains secret or key
/// material.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NodeEnrollmentCapability {
    pub available: bool,
    pub reason_code: Option<String>,
    pub reason: Option<String>,
    pub topology: String,
    pub invitation_ttl_min_seconds: u64,
    pub invitation_ttl_default_seconds: u64,
    pub invitation_ttl_max_seconds: u64,
    pub join_token_ttl_min_seconds: u64,
    pub join_token_ttl_default_seconds: u64,
    pub join_token_ttl_max_seconds: u64,
    pub join_token_max_uses: i64,
    pub control_plane_url: Option<String>,
    pub ca_fingerprint_sha256: Option<String>,
}

/// Strict versioned one-time join bundle (`chv-join-<node_id>.chvjoin`).
///
/// Serialized as strict JSON and consumed by the compiled `chv-node-join`
/// helper. Contains enrollment-only secrets (bootstrap key + one-time token)
/// and the public trust anchors. It deliberately excludes `jwt.secret`, CA
/// private keys, credential encryption keys, and the bootstrap token hash.
#[derive(Clone, Serialize)]
pub struct JoinBundle {
    pub schema_version: u32,
    pub control_plane_url: String,
    pub node_id: String,
    pub expected_advertise_addr: String,
    pub expires_at: String,
    pub ca_fingerprint_sha256: String,
    pub node_ca_fingerprint_sha256: String,
    pub cp_server_ca_pem: String,
    pub cp_client_ca_pem: String,
    pub node_ca_pem: String,
    pub bootstrap_certificate_pem: String,
    pub bootstrap_certificate_serial: String,
    pub bootstrap_private_key_pem: String,
    pub bootstrap_token: String,
}

impl std::fmt::Debug for JoinBundle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JoinBundle")
            .field("schema_version", &self.schema_version)
            .field("control_plane_url", &self.control_plane_url)
            .field("node_id", &self.node_id)
            .field("expected_advertise_addr", &self.expected_advertise_addr)
            .field("expires_at", &self.expires_at)
            .field("ca_fingerprint_sha256", &self.ca_fingerprint_sha256)
            .field(
                "node_ca_fingerprint_sha256",
                &self.node_ca_fingerprint_sha256,
            )
            .field(
                "bootstrap_certificate_serial",
                &self.bootstrap_certificate_serial,
            )
            .field("secrets", &"<redacted>")
            .finish()
    }
}

/// Result of creating an invitation. The bundle is returned exactly once and
/// never persisted in plaintext.
#[derive(Clone)]
pub struct CreatedInvitation {
    pub invitation: EnrollmentInvitationView,
    pub join_bundle: JoinBundle,
    pub bundle_filename: String,
}

impl std::fmt::Debug for CreatedInvitation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedInvitation")
            .field("invitation", &self.invitation)
            .field("bundle_filename", &self.bundle_filename)
            .finish()
    }
}

/// Input for creating a WebUI/API enrollment invitation.
#[derive(Debug, Clone)]
pub struct CreateInvitationRequest {
    pub node_id: String,
    pub display_name: Option<String>,
    pub expected_advertise_addr: String,
    pub expires_in_seconds: Option<u64>,
}

/// Result of cancelling an invitation.
#[derive(Debug, Clone)]
pub struct CancelledInvitation {
    pub invitation: EnrollmentInvitationView,
    pub changed: bool,
}

/// Fully parsed and fingerprint-checked public enrollment trust anchors.
struct ValidatedPublicTrust {
    cp_server_ca_pem: String,
    cp_client_ca_pem: String,
    node_ca_pem: String,
    ca_fingerprint_sha256: String,
    node_ca_fingerprint_sha256: String,
}

/// Input for creating a CLI shared join token.
#[derive(Debug, Clone)]
pub struct CreateJoinTokenRequest {
    pub label: String,
    pub intended_node_id: Option<String>,
    pub ttl_seconds: Option<u64>,
    pub max_uses: Option<i64>,
}

/// One-time creation response for a shared join token.
#[derive(Clone)]
pub struct CreatedJoinToken {
    pub token: String,
    pub token_id: String,
    pub expires_at: String,
    pub max_uses: i64,
    pub control_plane_url: String,
    pub ca_fingerprint_sha256: String,
    pub one_liner: String,
    pub token_view: NodeJoinTokenView,
}

impl std::fmt::Debug for CreatedJoinToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedJoinToken")
            .field("token_id", &self.token_id)
            .field("expires_at", &self.expires_at)
            .field("max_uses", &self.max_uses)
            .field("control_plane_url", &self.control_plane_url)
            .field("ca_fingerprint_sha256", &self.ca_fingerprint_sha256)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// Service-level capability and policy inputs. Constructed by the control-plane
/// bootstrap from runtime configuration, never from request data.
pub struct NodeEnrollmentService {
    repo: NodeEnrollmentRepository,
    node_repo: NodeRepository,
    issuer: Option<Arc<dyn CertificateIssuer>>,
    revocation_repo: Option<CertificateRevocationRepository>,
    node_agent_credentials: Option<NodeAgentCredentialRepository>,
    topology: DeploymentTopology,
    public_url: Option<String>,
    installer_base_url: Option<String>,
    cp_server_ca_pem: Option<String>,
    cp_client_ca_pem: Option<String>,
    node_ca_pem: Option<String>,
    admin_mutations: RequestRateLimiter,
}

impl NodeEnrollmentService {
    pub fn new(
        repo: NodeEnrollmentRepository,
        node_repo: NodeRepository,
        issuer: Option<Arc<dyn CertificateIssuer>>,
        revocation_repo: Option<CertificateRevocationRepository>,
        node_agent_credentials: Option<NodeAgentCredentialRepository>,
        topology: DeploymentTopology,
    ) -> Self {
        Self {
            repo,
            node_repo,
            issuer,
            revocation_repo,
            node_agent_credentials,
            topology,
            public_url: None,
            installer_base_url: None,
            cp_server_ca_pem: None,
            cp_client_ca_pem: None,
            node_ca_pem: None,
            admin_mutations: RequestRateLimiter::new(
                ADMIN_MUTATION_RATE_LIMIT_PER_MINUTE,
                std::time::Duration::from_secs(60),
            ),
        }
    }

    pub fn with_public_url(mut self, url: Option<String>) -> Self {
        self.public_url = url;
        self
    }

    pub fn with_installer_base_url(mut self, url: Option<String>) -> Self {
        self.installer_base_url = url;
        self
    }

    pub fn with_public_trust(
        mut self,
        cp_server_ca_pem: Option<String>,
        cp_client_ca_pem: Option<String>,
        node_ca_pem: Option<String>,
    ) -> Self {
        self.cp_server_ca_pem = cp_server_ca_pem;
        self.cp_client_ca_pem = cp_client_ca_pem;
        self.node_ca_pem = node_ca_pem;
        self
    }

    fn unavailable(&self) -> Option<(String, String)> {
        if self.topology != DeploymentTopology::MultiHost {
            return Some((
                "NODE_ENROLLMENT_UNAVAILABLE".into(),
                "online node enrollment requires deployment.topology = multi-host".into(),
            ));
        }
        if self.issuer.is_none() {
            return Some((
                "NODE_ENROLLMENT_UNAVAILABLE".into(),
                "node CA issuer is not configured; online enrollment cannot mint certificates"
                    .into(),
            ));
        }
        let credentials_ok = self
            .node_agent_credentials
            .as_ref()
            .map(NodeAgentCredentialRepository::encryption_available)
            .unwrap_or(false);
        if !credentials_ok {
            return Some((
                "NODE_ENROLLMENT_CREDENTIALS_UNAVAILABLE".into(),
                "per-node agent credential encryption is not configured; refusing to enroll \
                 nodes without a bound encrypted credential"
                    .into(),
            ));
        }
        if self
            .public_url
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
        {
            return Some((
                "NODE_ENROLLMENT_UNAVAILABLE".into(),
                "[node_enrollment].public_url (the control-plane HTTPS endpoint nodes dial) is \
                 not configured"
                    .into(),
            ));
        }
        if self
            .cp_server_ca_pem
            .as_deref()
            .map(|pem| pem.trim().is_empty())
            .unwrap_or(true)
            || self
                .cp_client_ca_pem
                .as_deref()
                .map(|pem| pem.trim().is_empty())
                .unwrap_or(true)
            || self
                .node_ca_pem
                .as_deref()
                .map(|pem| pem.trim().is_empty())
                .unwrap_or(true)
        {
            return Some((
                "NODE_ENROLLMENT_UNAVAILABLE".into(),
                "control-plane server CA, control-plane client CA, and node CA public \
                 certificates are required to issue a join bundle"
                    .into(),
            ));
        }
        if let Err(message) = validated_public_trust_from(
            self.cp_server_ca_pem.as_deref(),
            self.cp_client_ca_pem.as_deref(),
            self.node_ca_pem.as_deref(),
        ) {
            return Some(("NODE_ENROLLMENT_UNAVAILABLE".into(), message));
        }
        None
    }

    fn validated_public_trust(&self) -> Result<ValidatedPublicTrust, ControlPlaneServiceError> {
        validated_public_trust_from(
            self.cp_server_ca_pem.as_deref(),
            self.cp_client_ca_pem.as_deref(),
            self.node_ca_pem.as_deref(),
        )
        .map_err(|message| ControlPlaneServiceError::ClusterApi {
            status: 503,
            code: "NODE_ENROLLMENT_UNAVAILABLE".into(),
            message,
        })
    }

    fn ensure_available(&self) -> Result<(), ControlPlaneServiceError> {
        if let Some((code, message)) = self.unavailable() {
            return Err(ControlPlaneServiceError::ClusterApi {
                status: 503,
                code,
                message,
            });
        }
        Ok(())
    }

    fn check_admin_mutation_rate(&self, actor: &str) -> Result<(), ControlPlaneServiceError> {
        if self.admin_mutations.allow(actor) {
            return Ok(());
        }
        Err(ControlPlaneServiceError::ClusterApi {
            status: 429,
            code: "NODE_ENROLLMENT_RATE_LIMITED".into(),
            message: format!(
                "too many enrollment administration changes; retry after the rate window \
                 ({ADMIN_MUTATION_RATE_LIMIT_PER_MINUTE} per minute)"
            ),
        })
    }

    pub fn capabilities(&self) -> NodeEnrollmentCapability {
        let reason = self.unavailable();
        let ca_fingerprint = self.cp_server_ca_pem.as_deref().and_then(pem_fingerprint);
        NodeEnrollmentCapability {
            available: reason.is_none(),
            reason_code: reason.as_ref().map(|(code, _)| code.clone()),
            reason: reason.map(|(_, message)| message),
            topology: match self.topology {
                DeploymentTopology::SingleHost => "single-host",
                DeploymentTopology::MultiHost => "multi-host",
            }
            .to_string(),
            invitation_ttl_min_seconds: INVITATION_TTL_MIN_SECS,
            invitation_ttl_default_seconds: INVITATION_TTL_DEFAULT_SECS,
            invitation_ttl_max_seconds: INVITATION_TTL_MAX_SECS,
            join_token_ttl_min_seconds: JOIN_TOKEN_TTL_MIN_SECS,
            join_token_ttl_default_seconds: JOIN_TOKEN_TTL_DEFAULT_SECS,
            join_token_ttl_max_seconds: JOIN_TOKEN_TTL_MAX_SECS,
            join_token_max_uses: MAX_JOIN_TOKEN_USES,
            control_plane_url: self.public_url.clone(),
            ca_fingerprint_sha256: ca_fingerprint,
        }
    }

    pub fn repo(&self) -> &NodeEnrollmentRepository {
        &self.repo
    }

    pub fn control_plane_url(&self) -> Option<&str> {
        self.public_url.as_deref()
    }

    pub fn ca_fingerprint_sha256(&self) -> Option<String> {
        self.cp_server_ca_pem.as_deref().and_then(pem_fingerprint)
    }

    pub async fn create_invitation(
        &self,
        request: CreateInvitationRequest,
        actor: &str,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<CreatedInvitation, ControlPlaneServiceError> {
        self.ensure_available()?;
        self.check_admin_mutation_rate(actor)?;

        let node_id = validate_node_id(&request.node_id)?;
        let display_name = validate_display_name(request.display_name.as_deref())?;
        let expected_advertise_addr = validate_unicast_addr(&request.expected_advertise_addr)?;
        let ttl_secs = validate_ttl(
            request.expires_in_seconds,
            INVITATION_TTL_MIN_SECS,
            INVITATION_TTL_DEFAULT_SECS,
            INVITATION_TTL_MAX_SECS,
            "NODE_ENROLLMENT_TTL_INVALID",
        )?;
        // Parse every public trust anchor and compute all fingerprints before
        // any certificate minting or store transaction. Malformed CA material
        // therefore fails closed without persisting an unusable invitation.
        let ValidatedPublicTrust {
            cp_server_ca_pem,
            cp_client_ca_pem,
            node_ca_pem,
            ca_fingerprint_sha256,
            node_ca_fingerprint_sha256,
        } = self.validated_public_trust()?;
        let public_url = self.public_url.clone().unwrap_or_default();

        // Refuse active/tombstoned identities before minting a bootstrap
        // certificate; the transaction below re-checks authoritatively.
        match self
            .repo
            .node_state_for_new_enrollment(node_id.as_str())
            .await?
        {
            chv_controlplane_store::EnrollmentNodeState::Absent => {}
            chv_controlplane_store::EnrollmentNodeState::Active => {
                return Err(ControlPlaneServiceError::ClusterApi {
                    status: 409,
                    code: "NODE_ENROLLMENT_NODE_EXISTS".into(),
                    message: format!("node {node_id} is already enrolled"),
                })
            }
            chv_controlplane_store::EnrollmentNodeState::Tombstoned => {
                return Err(ControlPlaneServiceError::ClusterApi {
                    status: 409,
                    code: "NODE_ENROLLMENT_TOMBSTONED".into(),
                    message: format!(
                        "node {node_id} was removed and cannot be re-enrolled as a new node"
                    ),
                })
            }
        }

        let pending = self.repo.count_pending_invitations().await?;
        if pending >= MAX_PENDING_INVITATIONS {
            return Err(ControlPlaneServiceError::ClusterApi {
                status: 409,
                code: "NODE_ENROLLMENT_PENDING_LIMIT".into(),
                message: format!(
                    "at most {MAX_PENDING_INVITATIONS} pending enrollment invitations are allowed; \
                     cancel or wait for existing invitations to expire"
                ),
            });
        }

        let now = OffsetDateTime::now_utc();
        let expires_at =
            chv_common::datetime::format_rfc3339(now + Duration::seconds(ttl_secs as i64));
        let token = generate_token("chv_jinv_");
        let token_hash = chv_common::sha256_hex(&token);
        let invitation_id = format!("inv_{}", chv_common::gen_resource_id());

        let issued_serials = self.node_repo.list_all_issued_certificate_serials().await?;
        let pending_serials = self.repo.list_pending_bootstrap_serials().await?;
        let deadline = now + Duration::seconds(ttl_secs as i64);
        let ttl = Duration::seconds(ttl_secs as i64);
        let mut minted = None;
        for attempt in 0..BOOTSTRAP_SERIAL_ATTEMPTS {
            let issuer = self.issuer.as_ref().ok_or_else(|| {
                ControlPlaneServiceError::Internal("node CA issuer is not configured".into())
            })?;
            let candidate = issuer.issue_bootstrap_certificate(&node_id, ttl).await?;
            let collides = issued_serials
                .iter()
                .any(|serial| serial.trim() == candidate.serial.trim())
                || pending_serials
                    .iter()
                    .any(|serial| serial.trim() == candidate.serial.trim())
                || match &self.revocation_repo {
                    Some(repo) => repo.is_revoked(&candidate.serial).await?,
                    None => false,
                };
            if !collides {
                minted = Some(candidate);
                break;
            }
            tracing::warn!(
                node_id = %node_id,
                attempt,
                "bootstrap certificate serial collision; regenerating"
            );
        }
        let minted = minted.ok_or_else(|| {
            ControlPlaneServiceError::Internal(format!(
                "failed to mint a collision-free bootstrap certificate for node {node_id} \
                 after {BOOTSTRAP_SERIAL_ATTEMPTS} attempts"
            ))
        })?;

        // Convert the minted PEM material before opening the store transaction
        // so an invalid issuer response cannot leave a persisted invitation.
        let bootstrap_certificate_pem =
            String::from_utf8(minted.certificate_pem).map_err(|_| {
                ControlPlaneServiceError::Internal(
                    "issued bootstrap certificate is not UTF-8 PEM".into(),
                )
            })?;
        let bootstrap_private_key_pem =
            String::from_utf8(minted.private_key_pem).map_err(|_| {
                ControlPlaneServiceError::Internal(
                    "issued bootstrap private key is not UTF-8 PEM".into(),
                )
            })?;
        let bootstrap_not_after =
            chv_common::datetime::format_rfc3339(deadline + Duration::minutes(5));
        let input = CreateInvitationInput {
            invitation_id: &invitation_id,
            node_id: node_id.as_str(),
            display_name: display_name.as_deref(),
            expected_advertise_addr: &expected_advertise_addr,
            intent_kind: INTENT_KIND_NEW,
            token_hash: &token_hash,
            bootstrap_certificate_serial: &minted.serial,
            bootstrap_not_after: &bootstrap_not_after,
            expires_at: &expires_at,
            created_by: actor,
        };
        let outcome = self
            .repo
            .create_invitation(&input, audit.map(AdoptedAudit::insert))
            .await?;
        let invitation = match outcome {
            CreateInvitationOutcome::Created(view) => {
                if let Some(audit) = audit {
                    audit.mark_committed();
                }
                *view
            }
            CreateInvitationOutcome::NodeExists => {
                return Err(ControlPlaneServiceError::ClusterApi {
                    status: 409,
                    code: "NODE_ENROLLMENT_NODE_EXISTS".into(),
                    message: format!("node {node_id} is already enrolled"),
                })
            }
            CreateInvitationOutcome::Tombstoned => {
                return Err(ControlPlaneServiceError::ClusterApi {
                    status: 409,
                    code: "NODE_ENROLLMENT_TOMBSTONED".into(),
                    message: format!(
                        "node {node_id} was removed and cannot be re-enrolled as a new node"
                    ),
                })
            }
            CreateInvitationOutcome::PendingExists(existing) => {
                return Err(ControlPlaneServiceError::ClusterApi {
                    status: 409,
                    code: "NODE_ENROLLMENT_PENDING_EXISTS".into(),
                    message: format!(
                        "node {node_id} already has a pending enrollment invitation ({existing})"
                    ),
                })
            }
            CreateInvitationOutcome::PendingLimit => {
                return Err(ControlPlaneServiceError::ClusterApi {
                    status: 409,
                    code: "NODE_ENROLLMENT_PENDING_LIMIT".into(),
                    message: format!(
                        "at most {MAX_PENDING_INVITATIONS} pending enrollment invitations are allowed; \
                         cancel or wait for existing invitations to expire"
                    ),
                })
            }
        };

        let join_bundle = JoinBundle {
            schema_version: 1,
            control_plane_url: public_url,
            node_id: node_id.to_string(),
            expected_advertise_addr,
            expires_at,
            ca_fingerprint_sha256,
            node_ca_fingerprint_sha256,
            cp_server_ca_pem,
            cp_client_ca_pem,
            node_ca_pem,
            bootstrap_certificate_pem,
            bootstrap_certificate_serial: minted.serial,
            bootstrap_private_key_pem,
            bootstrap_token: token,
        };
        Ok(CreatedInvitation {
            bundle_filename: format!("chv-join-{node_id}.chvjoin"),
            invitation,
            join_bundle,
        })
    }

    pub async fn list_invitations(
        &self,
        limit: i64,
    ) -> Result<Vec<EnrollmentInvitationView>, ControlPlaneServiceError> {
        self.ensure_available()?;
        Ok(self.repo.list_invitations(limit).await?)
    }

    pub async fn get_invitation(
        &self,
        invitation_id: &str,
    ) -> Result<Option<EnrollmentInvitationView>, ControlPlaneServiceError> {
        self.ensure_available()?;
        Ok(self.repo.get_invitation(invitation_id).await?)
    }

    pub async fn cancel_invitation(
        &self,
        invitation_id: &str,
        actor: &str,
        reason: Option<&str>,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<CancelledInvitation, ControlPlaneServiceError> {
        self.ensure_available()?;
        self.check_admin_mutation_rate(actor)?;
        if invitation_id.trim().is_empty() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "invitation_id must not be empty".into(),
            ));
        }
        let reason = reason.map(str::trim).filter(|r| !r.is_empty());
        if let Some(reason) = reason {
            if reason.len() > 512 || reason.chars().any(char::is_control) {
                return Err(ControlPlaneServiceError::InvalidArgument(
                    "cancel reason must be at most 512 bytes without control characters".into(),
                ));
            }
        }
        match self
            .repo
            .cancel_invitation(
                invitation_id,
                actor,
                reason,
                audit.map(AdoptedAudit::insert),
            )
            .await?
        {
            CancelInvitationOutcome::Cancelled {
                invitation,
                changed,
            } => {
                if let Some(audit) = audit {
                    audit.mark_committed();
                }
                Ok(CancelledInvitation {
                    invitation: *invitation,
                    changed,
                })
            }
            CancelInvitationOutcome::NotFound => Err(ControlPlaneServiceError::ClusterApi {
                status: 404,
                code: "NODE_ENROLLMENT_INVITATION_NOT_FOUND".into(),
                message: format!("enrollment invitation {invitation_id} does not exist"),
            }),
            CancelInvitationOutcome::AlreadyConsumed => Err(ControlPlaneServiceError::ClusterApi {
                status: 409,
                code: "NODE_ENROLLMENT_ALREADY_CONSUMED".into(),
                message: format!("enrollment invitation {invitation_id} was already consumed"),
            }),
        }
    }

    pub async fn create_join_token(
        &self,
        request: CreateJoinTokenRequest,
        actor: &str,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<CreatedJoinToken, ControlPlaneServiceError> {
        self.ensure_available()?;
        self.check_admin_mutation_rate(actor)?;
        let label = request.label.trim();
        if label.is_empty() || label.len() > 128 || label.chars().any(char::is_control) {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "label must be 1-128 bytes without control characters".into(),
            ));
        }
        let intended_node_id = match request.intended_node_id.as_deref().map(str::trim) {
            Some(raw) if !raw.is_empty() => Some(validate_node_id(raw)?),
            _ => None,
        };
        let ttl_secs = validate_ttl(
            request.ttl_seconds,
            JOIN_TOKEN_TTL_MIN_SECS,
            JOIN_TOKEN_TTL_DEFAULT_SECS,
            JOIN_TOKEN_TTL_MAX_SECS,
            "NODE_ENROLLMENT_TTL_INVALID",
        )?;
        let max_uses = request.max_uses.unwrap_or(1);
        if !(1..=MAX_JOIN_TOKEN_USES).contains(&max_uses) {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "max_uses must be between 1 and {MAX_JOIN_TOKEN_USES}"
            )));
        }
        // Validate all public CA PEMs and the join-token CA fingerprint
        // before the store transaction so malformed trust material cannot
        // persist a token row and audit row with no usable response.
        let ca_fingerprint_sha256 = self.validated_public_trust()?.ca_fingerprint_sha256;
        let public_url = self.public_url.clone().unwrap_or_default();
        let now = OffsetDateTime::now_utc();
        let expires_at =
            chv_common::datetime::format_rfc3339(now + Duration::seconds(ttl_secs as i64));
        let token = generate_token("chv_jtok_");
        let token_hash = chv_common::sha256_hex(&token);
        let token_id = format!("jtk_{}", chv_common::gen_resource_id());
        let input = CreateJoinTokenInput {
            token_id: &token_id,
            token_hash: &token_hash,
            label,
            intended_node_id: intended_node_id.as_ref().map(|id| id.as_str()),
            max_uses,
            expires_at: &expires_at,
            created_by: actor,
        };
        let token_view = match self
            .repo
            .create_join_token(&input, audit.map(AdoptedAudit::insert))
            .await?
        {
            CreateJoinTokenOutcome::Created(view) => {
                if let Some(audit) = audit {
                    audit.mark_committed();
                }
                *view
            }
            CreateJoinTokenOutcome::NodeExists => {
                return Err(ControlPlaneServiceError::ClusterApi {
                    status: 409,
                    code: "NODE_ENROLLMENT_NODE_EXISTS".into(),
                    message: "the intended node id is already enrolled".into(),
                })
            }
            CreateJoinTokenOutcome::Tombstoned => {
                return Err(ControlPlaneServiceError::ClusterApi {
                    status: 409,
                    code: "NODE_ENROLLMENT_TOMBSTONED".into(),
                    message: "the intended node id was removed and cannot be re-enrolled".into(),
                })
            }
        };
        let installer_base = self
            .installer_base_url
            .clone()
            .filter(|url| !url.trim().is_empty())
            .unwrap_or_else(|| public_url.clone());
        let base = shell_single_quote(installer_base.trim_end_matches('/'));
        let cp = shell_single_quote(public_url.trim_end_matches('/'));
        let fp = shell_single_quote(&ca_fingerprint_sha256);
        let node_prompt = intended_node_id
            .as_ref()
            .map(|_| "read -rp 'Node ID: ' CHV_NODE_ID && echo && export CHV_NODE_ID && ")
            .unwrap_or_default();
        let node_flag = intended_node_id
            .as_ref()
            .map(|node_id| format!(" --node-id {}", shell_single_quote(node_id.as_str())))
            .unwrap_or_else(|| " --node-id \"$CHV_NODE_ID\"".to_string());
        let one_liner = format!(
            "read -rsp 'CHV join token: ' CHV_JOIN_TOKEN && echo && export CHV_JOIN_TOKEN && \
             {node_prompt}read -rp 'Advertise IP: ' CHV_ADVERTISE_ADDR && export CHV_ADVERTISE_ADDR && \
             curl -fsSL --proto '=https' --tlsv1.2 {base}/install-node.sh -o /tmp/chv-install-node.sh && \
             (cd /tmp && curl -fsSL --proto '=https' --tlsv1.2 {base}/install-node.sh.sha256 | sha256sum -c -) && \
             sudo --preserve-env=CHV_JOIN_TOKEN bash /tmp/chv-install-node.sh \
             --role=node --join-token-env CHV_JOIN_TOKEN \
             --control-plane-url {cp} --ca-fingerprint {fp}{node_flag} \
             --advertise-addr \"$CHV_ADVERTISE_ADDR\"",
        );
        Ok(CreatedJoinToken {
            token,
            token_id: token_id.clone(),
            expires_at,
            max_uses,
            control_plane_url: public_url,
            ca_fingerprint_sha256,
            one_liner,
            token_view,
        })
    }

    pub async fn list_join_tokens(
        &self,
    ) -> Result<Vec<NodeJoinTokenView>, ControlPlaneServiceError> {
        self.ensure_available()?;
        Ok(self.repo.list_join_tokens().await?)
    }

    pub async fn revoke_join_token(
        &self,
        token_id: &str,
        actor: &str,
        reason: Option<&str>,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<(NodeJoinTokenView, bool), ControlPlaneServiceError> {
        self.ensure_available()?;
        self.check_admin_mutation_rate(actor)?;
        if token_id.trim().is_empty() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "token_id must not be empty".into(),
            ));
        }
        let reason = reason.map(str::trim).filter(|r| !r.is_empty());
        if let Some(reason) = reason {
            if reason.len() > 512 || reason.chars().any(char::is_control) {
                return Err(ControlPlaneServiceError::InvalidArgument(
                    "revoke reason must be at most 512 bytes without control characters".into(),
                ));
            }
        }
        let (view, changed) = self
            .repo
            .revoke_join_token(token_id, actor, reason, audit.map(AdoptedAudit::insert))
            .await?;
        if let Some(audit) = audit {
            audit.mark_committed();
        }
        Ok((view, changed))
    }

    /// Read-only helper for callers that only hold a token repository.
    pub fn token_repository(&self) -> BootstrapTokenRepository {
        BootstrapTokenRepository::new(self.repo.pool().clone())
    }
}

pub(crate) fn validate_node_id(raw: &str) -> Result<NodeId, ControlPlaneServiceError> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > 253 {
        return Err(ControlPlaneServiceError::ClusterApi {
            status: 400,
            code: "NODE_ENROLLMENT_ID_INVALID".into(),
            message: "node_id must be 1-253 characters".into(),
        });
    }
    let node_id =
        NodeId::new(raw.to_string()).map_err(|e| ControlPlaneServiceError::ClusterApi {
            status: 400,
            code: "NODE_ENROLLMENT_ID_INVALID".into(),
            message: format!("invalid node_id: {e}"),
        })?;
    let bytes = raw.as_bytes();
    let valid_shape = bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if !valid_shape || !chv_common::is_safe_path_component(node_id.as_str()) {
        return Err(ControlPlaneServiceError::ClusterApi {
            status: 400,
            code: "NODE_ENROLLMENT_ID_INVALID".into(),
            message: "node_id must be 1-253 ASCII characters matching \
                      [A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?"
                .into(),
        });
    }
    Ok(node_id)
}

fn validate_display_name(raw: Option<&str>) -> Result<Option<String>, ControlPlaneServiceError> {
    let Some(raw) = raw.map(str::trim).filter(|name| !name.is_empty()) else {
        return Ok(None);
    };
    if raw.len() > 128 || raw.chars().any(char::is_control) {
        return Err(ControlPlaneServiceError::InvalidArgument(
            "display_name must be at most 128 bytes without control characters".into(),
        ));
    }
    Ok(Some(raw.to_string()))
}

fn validate_unicast_addr(raw: &str) -> Result<String, ControlPlaneServiceError> {
    let raw = raw.trim();
    let addr: IpAddr = raw
        .parse()
        .map_err(|_| ControlPlaneServiceError::ClusterApi {
            status: 400,
            code: "NODE_ENROLLMENT_ADVERTISE_ADDR_INVALID".into(),
            message: "expected_advertise_addr must be a unicast IP literal".into(),
        })?;
    if !is_unicast_endpoint_host(addr) {
        return Err(ControlPlaneServiceError::ClusterApi {
            status: 400,
            code: "NODE_ENROLLMENT_ADVERTISE_ADDR_INVALID".into(),
            message: "expected_advertise_addr must be a unicast IP literal (not loopback, \
                      unspecified, link-local, or multicast)"
                .into(),
        });
    }
    Ok(addr.to_string())
}

fn validate_ttl(
    value: Option<u64>,
    min: u64,
    default: u64,
    max: u64,
    code: &str,
) -> Result<u64, ControlPlaneServiceError> {
    let ttl = value.unwrap_or(default);
    if !(min..=max).contains(&ttl) {
        return Err(ControlPlaneServiceError::ClusterApi {
            status: 400,
            code: code.into(),
            message: format!("ttl must be between {min} and {max} seconds"),
        });
    }
    Ok(ttl)
}

fn generate_token(prefix: &str) -> String {
    let bytes: [u8; 32] = rand::rng().random();
    let mut token = String::with_capacity(prefix.len() + bytes.len() * 2);
    token.push_str(prefix);
    for byte in bytes {
        token.push_str(&format!("{byte:02x}"));
    }
    token
}

fn parse_single_ca_pem(pem: &str, role: &str) -> Result<(Vec<u8>, String), String> {
    if pem.trim().is_empty() || pem.len() > 64 * 1024 {
        return Err(format!("{role} is empty or exceeds the 64 KiB PEM bound"));
    }
    let mut der = None;
    let mut blocks = 0usize;
    for block in x509_parser::pem::Pem::iter_from_buffer(pem.as_bytes()) {
        let block = block.map_err(|_| format!("{role} is not valid PEM"))?;
        if block.label != "CERTIFICATE" {
            return Err(format!(
                "{role} must contain only CERTIFICATE blocks (found a {} block)",
                block.label
            ));
        }
        blocks += 1;
        if blocks > 1 {
            return Err(format!("{role} must contain exactly one CERTIFICATE block"));
        }
        der = Some(block.contents);
    }
    let der = der.ok_or_else(|| format!("{role} must contain exactly one CERTIFICATE block"))?;
    if der.is_empty() {
        return Err(format!("{role} contains an empty CERTIFICATE block"));
    }
    let (_, cert) = x509_parser::certificate::X509Certificate::from_der(&der)
        .map_err(|_| format!("{role} contains an invalid X.509 certificate"))?;
    let is_ca = cert
        .basic_constraints()
        .map_err(|_| format!("{role} has an invalid basicConstraints extension"))?
        .is_some_and(|bc| bc.value.ca);
    if !is_ca {
        return Err(format!("{role} must be a CA certificate"));
    }
    let now = OffsetDateTime::now_utc();
    if cert.validity().not_before.to_datetime() > now + Duration::seconds(300) {
        return Err(format!("{role} is not yet valid"));
    }
    if cert.validity().not_after.to_datetime() <= now {
        return Err(format!("{role} is expired"));
    }
    let fingerprint = chv_common::sha256_hex_bytes(&der);
    Ok((der, fingerprint))
}

fn validated_public_trust_from(
    cp_server_ca_pem: Option<&str>,
    cp_client_ca_pem: Option<&str>,
    node_ca_pem: Option<&str>,
) -> Result<ValidatedPublicTrust, String> {
    let cp_server = cp_server_ca_pem
        .filter(|pem| !pem.trim().is_empty())
        .ok_or_else(|| "control-plane server CA public certificate is required".to_string())?;
    let cp_client = cp_client_ca_pem
        .filter(|pem| !pem.trim().is_empty())
        .ok_or_else(|| "control-plane client CA public certificate is required".to_string())?;
    let node = node_ca_pem
        .filter(|pem| !pem.trim().is_empty())
        .ok_or_else(|| "node CA public certificate is required".to_string())?;
    let (cp_server_der, ca_fingerprint_sha256) =
        parse_single_ca_pem(cp_server, "control-plane server CA")?;
    let (cp_client_der, _) = parse_single_ca_pem(cp_client, "control-plane client CA")?;
    let (node_der, node_ca_fingerprint_sha256) = parse_single_ca_pem(node, "node CA")?;
    if cp_server_der == cp_client_der {
        return Err(
            "control-plane server CA and control-plane client CA must be distinct trust domains"
                .into(),
        );
    }
    if cp_server_der == node_der {
        return Err(
            "control-plane server CA must not be the node CA (a node certificate holder could \
             impersonate the control plane)"
                .into(),
        );
    }
    if cp_client_der == node_der {
        return Err(
            "control-plane client CA must not be the node CA (a node certificate holder could \
             authenticate as the control plane)"
                .into(),
        );
    }
    Ok(ValidatedPublicTrust {
        cp_server_ca_pem: cp_server.to_string(),
        cp_client_ca_pem: cp_client.to_string(),
        node_ca_pem: node.to_string(),
        ca_fingerprint_sha256,
        node_ca_fingerprint_sha256,
    })
}

pub fn pem_fingerprint(pem: &str) -> Option<String> {
    parse_single_ca_pem(pem, "CA certificate")
        .ok()
        .map(|(_, fingerprint)| fingerprint)
}

fn shell_single_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

/// Validate an installer/join-token control-plane URL shape: HTTPS only, no
/// embedded credentials, query, or fragment.
pub fn validate_public_url(raw: &str) -> Result<String, String> {
    let raw = raw.trim().trim_end_matches('/');
    let url = url::Url::parse(raw).map_err(|e| format!("invalid public URL: {e}"))?;
    if url.scheme() != "https" {
        return Err("public URL must use https://".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("public URL must not embed credentials".into());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("public URL must not carry a query or fragment".into());
    }
    if url.host_str().is_none() {
        return Err("public URL must include a host".into());
    }
    Ok(raw.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_node_ids_with_the_installer_and_helper_shape() {
        assert_eq!(
            validate_node_id(" hv-01 ").expect("trimmed id").as_str(),
            "hv-01"
        );
        assert_eq!(validate_node_id("a").expect("single char").as_str(), "a");
        assert!(validate_node_id("hv-01.rack_a").is_ok());
        assert!(validate_node_id(&"a".repeat(253)).is_ok());

        for raw in [
            "",
            " ",
            &"a".repeat(254),
            ".hidden",
            "host-",
            "host name",
            "host/name",
            "host\\name",
            "..",
            "hé",
            "host\u{0}",
        ] {
            let error = validate_node_id(raw).expect_err("invalid node id");
            assert!(
                matches!(
                    error,
                    ControlPlaneServiceError::ClusterApi {
                        status: 400,
                        ref code,
                        ..
                    } if code == "NODE_ENROLLMENT_ID_INVALID"
                ),
                "unexpected error for {raw:?}: {error:?}"
            );
        }
    }

    #[test]
    fn validates_display_names_and_unicast_addresses() {
        assert_eq!(validate_display_name(None).expect("none"), None);
        assert_eq!(validate_display_name(Some("  ")).expect("blank"), None);
        assert_eq!(
            validate_display_name(Some(" Rack A ")).expect("valid"),
            Some("Rack A".into())
        );
        assert!(validate_display_name(Some(&"é".repeat(65))).is_err());
        assert!(validate_display_name(Some("bad\nname")).is_err());

        assert_eq!(
            validate_unicast_addr("192.0.2.11").expect("v4"),
            "192.0.2.11"
        );
        assert_eq!(
            validate_unicast_addr("2001:0db8::1").expect("v6 canonicalized"),
            "2001:db8::1"
        );
        for raw in [
            "localhost",
            "127.0.0.1",
            "0.0.0.0",
            "169.254.1.1",
            "224.0.0.1",
            "ff02::1",
            "::1",
            "::",
            "fe80::1",
        ] {
            assert!(
                validate_unicast_addr(raw).is_err(),
                "{raw} must be rejected"
            );
        }
    }

    #[test]
    fn validates_ttls_and_public_urls() {
        assert_eq!(
            validate_ttl(None, 300, 1800, 3600, "TTL").expect("default"),
            1800
        );
        assert_eq!(
            validate_ttl(Some(300), 300, 1800, 3600, "TTL").expect("min"),
            300
        );
        assert_eq!(
            validate_ttl(Some(3600), 300, 1800, 3600, "TTL").expect("max"),
            3600
        );
        for raw in [Some(299), Some(3601)] {
            let error = validate_ttl(raw, 300, 1800, 3600, "TTL").expect_err("out of range");
            assert!(matches!(
                error,
                ControlPlaneServiceError::ClusterApi {
                    status: 400,
                    ref code,
                    ..
                } if code == "TTL"
            ));
        }

        assert_eq!(
            validate_public_url("https://cp.example.test:8443/").expect("valid"),
            "https://cp.example.test:8443"
        );
        for raw in [
            "http://cp.example.test:8443",
            "https://user:pass@cp.example.test",
            "https://cp.example.test/?x=1",
            "https://cp.example.test/#frag",
            "not-a-url",
        ] {
            assert!(validate_public_url(raw).is_err(), "{raw} must be rejected");
        }
    }

    #[test]
    fn generated_tokens_are_256_bit_hex_and_shell_quoting_is_strict() {
        let a = generate_token("chv_jtok_");
        let b = generate_token("chv_jtok_");
        assert_eq!(a.len(), "chv_jtok_".len() + 64);
        assert_eq!(b.len(), "chv_jtok_".len() + 64);
        assert_ne!(a, b);
        assert!(a
            .strip_prefix("chv_jtok_")
            .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())));
        assert_eq!(shell_single_quote("a'b"), "'a'\\''b'");
        assert_eq!(pem_fingerprint("not pem"), None);
    }
}

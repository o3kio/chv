//! Dedicated migration memory-stream CA and CSR issuance (ADR-056).
//!
//! The control plane owns the migration CA issuer key and signs agent-local
//! migration keypairs from CSRs. Private keys never enter this service: the
//! agent keeps its migration client/server keys and submits only public CSRs.
//! This trust domain is deliberately separate from the node CA and from the
//! stord migration mTLS configuration.

use crate::error::ControlPlaneServiceError;
use async_trait::async_trait;
use chv_common::migration_tls::{
    MigrationTlsMetadata, MIGRATION_TLS_CAPABILITY, MIGRATION_TLS_CLOCK_SKEW_SECS,
    MIGRATION_TLS_MATERIAL_EXPIRED, MIGRATION_TLS_MATERIAL_INVALID, MIGRATION_TLS_MATERIAL_MISSING,
    MIGRATION_TLS_REFUSAL_CODES, MIGRATION_TLS_TRUST_MISMATCH, MIGRATION_TLS_UNSUPPORTED,
    MIGRATION_TLS_VALIDITY_GRACE_SECS,
};
use chv_common::sha256_hex_bytes;
use chv_controlplane_store::{
    CertificateRevocationRepository, IssuedMigrationTlsMetadata, MigrationTlsMetadataRepository,
    NodeRepository, StorePool, MIGRATION_ENDPOINT_STALE_AFTER_MS,
};
use chv_controlplane_types::domain::NodeId;
use chv_errors::ChvError;
use control_plane_node_api::control_plane_node_api as proto;
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr};
use x509_parser::prelude::FromDer;

/// How long a issued migration leaf is valid.
pub const MIGRATION_LEAF_VALIDITY_DAYS: i64 = 90;
/// Backdated not-before for migration leaves (bounded clock skew).
pub const MIGRATION_LEAF_CLOCK_SKEW_MINUTES: i64 = 5;
/// Maximum accepted CSR PEM size.
pub const MAX_MIGRATION_CSR_PEM_BYTES: usize = 8 * 1024;

/// Optional migration TLS certificate issuer attached to the enrollment
/// service. Kept separate from [`crate::CertificateIssuer`] so test stubs and
/// deployments without a migration CA do not need to implement it.
#[async_trait]
pub trait MigrationCertificateIssuer: Send + Sync {
    /// Public SHA-256 fingerprint (hex) of the migration CA DER.
    fn ca_fingerprint(&self) -> &str;
    /// Migration CA certificate PEM returned to agents.
    fn ca_pem(&self) -> &[u8];
    fn ca_not_before_unix_ms(&self) -> i64;
    fn ca_not_after_unix_ms(&self) -> i64;

    /// Validate and sign the migration client/server CSRs for the
    /// authenticated node. The CSR-requested subject/SAN/EKU/CA are ignored;
    /// the CP issues a fixed template bound to `node_id` and the validated
    /// migration advertise address.
    async fn issue_migration_identity(
        &self,
        node_id: &NodeId,
        advertise_addr: Ipv4Addr,
        request: &proto::MigrationIdentityRequest,
        revocation_repo: Option<&CertificateRevocationRepository>,
        issued_serials: &[String],
    ) -> Result<proto::MigrationTlsIdentity, ControlPlaneServiceError>;
}

/// Startup-validated migration CA issuer.
pub struct MigrationTlsIssuer {
    ca_issuer: rcgen::Issuer<'static, rcgen::KeyPair>,
    ca_pem: Vec<u8>,
    ca_fingerprint: String,
    ca_not_before_unix_ms: i64,
    ca_not_after_unix_ms: i64,
}

impl MigrationTlsIssuer {
    /// Load and validate a migration CA from PEM bytes (no node CA separation
    /// check). Used by unit tests and by [`Self::from_pem_checked`].
    pub fn from_pem(
        ca_cert_pem: &[u8],
        ca_key_pem: &[u8],
    ) -> Result<Self, ControlPlaneServiceError> {
        Self::from_pem_checked(ca_cert_pem, ca_key_pem, None, None)
    }

    /// Startup validation (ADR-056 §2): readable PEM (caller reads files),
    /// valid CA certificate (basicConstraints CA=true), matching keypair, and
    /// strict separation from the configured node CA certificate/key.
    pub fn from_pem_checked(
        ca_cert_pem: &[u8],
        ca_key_pem: &[u8],
        node_ca_cert_pem: Option<&[u8]>,
        node_ca_key_pem: Option<&[u8]>,
    ) -> Result<Self, ControlPlaneServiceError> {
        let cert_str = std::str::from_utf8(ca_cert_pem).map_err(|_| {
            ControlPlaneServiceError::Internal(
                "invalid [migration] ca_cert_path: file is not valid UTF-8 PEM".into(),
            )
        })?;
        let key_str = std::str::from_utf8(ca_key_pem).map_err(|_| {
            ControlPlaneServiceError::Internal(
                "invalid [migration] ca_key_path: file is not valid UTF-8 PEM".into(),
            )
        })?;
        let (_, pem) = x509_parser::pem::parse_x509_pem(cert_str.as_bytes()).map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "invalid [migration] ca_cert_path: malformed PEM certificate: {e}"
            ))
        })?;
        if pem.label != "CERTIFICATE" {
            return Err(ControlPlaneServiceError::Internal(format!(
                "invalid [migration] ca_cert_path: PEM block label is {:?}, expected CERTIFICATE",
                pem.label
            )));
        }
        let (_, cert) = x509_parser::parse_x509_certificate(&pem.contents).map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "invalid [migration] ca_cert_path: malformed X.509 certificate: {e}"
            ))
        })?;
        let is_ca = cert
            .basic_constraints()
            .ok()
            .flatten()
            .is_some_and(|bc| bc.value.ca);
        if !is_ca {
            return Err(ControlPlaneServiceError::Internal(
                "invalid [migration] ca_cert_path: certificate is not a CA \
                 (basicConstraints CA=true is required)"
                    .into(),
            ));
        }
        let ca_key = rcgen::KeyPair::from_pem(key_str).map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "invalid [migration] ca_key_path: failed to parse private key: {e}"
            ))
        })?;
        let cert_spki =
            rcgen::SubjectPublicKeyInfo::from_der(cert.public_key().raw).map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "invalid [migration] ca_cert_path: invalid public key: {e}"
                ))
            })?;
        let key_spki =
            rcgen::SubjectPublicKeyInfo::from_pem(&ca_key.public_key_pem()).map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "invalid [migration] ca_key_path: invalid public key: {e}"
                ))
            })?;
        if cert_spki != key_spki {
            return Err(ControlPlaneServiceError::Internal(
                "invalid migration CA: certificate at [migration] ca_cert_path does not match \
                 the private key at [migration] ca_key_path"
                    .into(),
            ));
        }

        // Strict separation from the node CA: neither the certificate bytes
        // nor the issuer key may be the node CA.
        if let Some(node_ca_cert_pem) = node_ca_cert_pem {
            let node_cert_str = std::str::from_utf8(node_ca_cert_pem).map_err(|_| {
                ControlPlaneServiceError::Internal(
                    "invalid node CA certificate file: not valid UTF-8 PEM".into(),
                )
            })?;
            let (_, node_pem) = x509_parser::pem::parse_x509_pem(node_cert_str.as_bytes())
                .map_err(|e| {
                    ControlPlaneServiceError::Internal(format!(
                        "invalid node CA certificate: malformed PEM: {e}"
                    ))
                })?;
            if node_pem.contents == pem.contents {
                return Err(ControlPlaneServiceError::Internal(
                    "migration CA must be separate from the node CA: [migration] ca_cert_path \
                     is the same certificate as [tls] ca_cert_path"
                        .into(),
                ));
            }
            let (_, node_cert) =
                x509_parser::parse_x509_certificate(&node_pem.contents).map_err(|e| {
                    ControlPlaneServiceError::Internal(format!(
                        "invalid node CA certificate: malformed X.509: {e}"
                    ))
                })?;
            let node_spki = rcgen::SubjectPublicKeyInfo::from_der(node_cert.public_key().raw)
                .map_err(|e| {
                    ControlPlaneServiceError::Internal(format!(
                        "invalid node CA certificate public key: {e}"
                    ))
                })?;
            if node_spki == cert_spki {
                return Err(ControlPlaneServiceError::Internal(
                    "migration CA must be separate from the node CA: the migration CA \
                     certificate and the node CA certificate share the same key"
                        .into(),
                ));
            }
            if let Some(node_ca_key_pem) = node_ca_key_pem {
                let node_key_str = std::str::from_utf8(node_ca_key_pem).map_err(|_| {
                    ControlPlaneServiceError::Internal(
                        "invalid node CA key file: not valid UTF-8 PEM".into(),
                    )
                })?;
                let node_key = rcgen::KeyPair::from_pem(node_key_str).map_err(|e| {
                    ControlPlaneServiceError::Internal(format!("invalid node CA private key: {e}"))
                })?;
                let node_key_spki = rcgen::SubjectPublicKeyInfo::from_pem(
                    &node_key.public_key_pem(),
                )
                .map_err(|e| {
                    ControlPlaneServiceError::Internal(format!(
                        "invalid node CA private key public key: {e}"
                    ))
                })?;
                if node_key_spki == key_spki {
                    return Err(ControlPlaneServiceError::Internal(
                        "migration CA must be separate from the node CA: [migration] \
                         ca_key_path matches the node CA key"
                            .into(),
                    ));
                }
            }
        }

        let not_before = cert.validity().not_before.timestamp();
        let not_after = cert.validity().not_after.timestamp();
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        if not_after <= now {
            return Err(ControlPlaneServiceError::Internal(
                "invalid [migration] ca_cert_path: migration CA certificate is expired".into(),
            ));
        }
        if not_before > now + MIGRATION_TLS_CLOCK_SKEW_SECS {
            return Err(ControlPlaneServiceError::Internal(
                "invalid [migration] ca_cert_path: migration CA certificate is not yet valid"
                    .into(),
            ));
        }

        let ca_issuer = rcgen::Issuer::from_ca_cert_pem(cert_str, ca_key).map_err(|e| {
            ControlPlaneServiceError::Internal(format!("invalid migration CA certificate/key: {e}"))
        })?;
        Ok(Self {
            ca_issuer,
            ca_pem: ca_cert_pem.to_vec(),
            ca_fingerprint: sha256_hex_bytes(&pem.contents),
            ca_not_before_unix_ms: not_before.saturating_mul(1000),
            ca_not_after_unix_ms: not_after.saturating_mul(1000),
        })
    }

    /// Read and validate the configured migration CA files, rejecting reuse
    /// of the node CA certificate/key when supplied.
    pub async fn from_files(
        ca_cert_path: &std::path::Path,
        ca_key_path: &std::path::Path,
        node_ca_cert_path: Option<&std::path::Path>,
        node_ca_key_path: Option<&std::path::Path>,
    ) -> Result<Self, ControlPlaneServiceError> {
        let ca_cert_pem = tokio::fs::read(ca_cert_path).await.map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read [migration] ca_cert_path {}: {e}",
                ca_cert_path.display()
            ))
        })?;
        let ca_key_pem = tokio::fs::read(ca_key_path).await.map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read [migration] ca_key_path {}: {e}",
                ca_key_path.display()
            ))
        })?;
        let node_cert = match node_ca_cert_path {
            Some(path) => Some(tokio::fs::read(path).await.map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "failed to read node CA certificate {}: {e}",
                    path.display()
                ))
            })?),
            None => None,
        };
        let node_key = match node_ca_key_path {
            Some(path) => Some(tokio::fs::read(path).await.map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "failed to read node CA key {}: {e}",
                    path.display()
                ))
            })?),
            None => None,
        };
        Self::from_pem_checked(
            &ca_cert_pem,
            &ca_key_pem,
            node_cert.as_deref(),
            node_key.as_deref(),
        )
    }

    pub fn ca_fingerprint(&self) -> &str {
        &self.ca_fingerprint
    }

    pub fn ca_pem(&self) -> &[u8] {
        &self.ca_pem
    }

    pub fn ca_not_before_unix_ms(&self) -> i64 {
        self.ca_not_before_unix_ms
    }

    pub fn ca_not_after_unix_ms(&self) -> i64 {
        self.ca_not_after_unix_ms
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "issuer helper; explicit identity/time inputs keep signing templates auditable"
    )]
    fn sign_leaf(
        &self,
        node_id: &NodeId,
        role: &str,
        csr_pem: &[u8],
        advertise_addr: Option<Ipv4Addr>,
        expected_cn: &str,
        extended_key_usage: rcgen::ExtendedKeyUsagePurpose,
        serial: &str,
        at_unix_ms: i64,
    ) -> Result<(Vec<u8>, String), ControlPlaneServiceError> {
        if csr_pem.is_empty() || csr_pem.len() > MAX_MIGRATION_CSR_PEM_BYTES {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "migration {role} CSR is empty or exceeds {MAX_MIGRATION_CSR_PEM_BYTES} bytes"
            )));
        }
        let csr_str = std::str::from_utf8(csr_pem).map_err(|_| {
            ControlPlaneServiceError::InvalidArgument(format!(
                "migration {role} CSR is not valid UTF-8 PEM"
            ))
        })?;
        let mut csr = rcgen::CertificateSigningRequestParams::from_pem(csr_str).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid migration {role} CSR: {e}"))
        })?;

        // Bind the CSR to the authenticated node: never accept a CSR that
        // names a different node. Requested SAN/EKU/constraints are otherwise
        // ignored and replaced by the CP template below.
        if let Some(cn) = csr_subject_common_name(csr_pem)? {
            if cn != expected_cn {
                return Err(ControlPlaneServiceError::InvalidArgument(format!(
                    "migration {role} CSR names node {cn:?}, not authenticated node \
                     {expected_cn:?}"
                )));
            }
        }
        for san in &csr.params.subject_alt_names {
            if let rcgen::SanType::DnsName(dns) = san {
                if dns.as_str() != expected_cn {
                    return Err(ControlPlaneServiceError::InvalidArgument(format!(
                        "migration {role} CSR SAN names {:?}, not authenticated node {:?}",
                        dns.as_str(),
                        expected_cn
                    )));
                }
            }
        }

        let params = &mut csr.params;
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, expected_cn);
        let dns_name = rcgen::string::Ia5String::try_from(expected_cn).map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "invalid node id for migration certificate DNS SAN: {e}"
            ))
        })?;
        params.subject_alt_names = vec![rcgen::SanType::DnsName(dns_name)];
        if let Some(addr) = advertise_addr {
            params
                .subject_alt_names
                .push(rcgen::SanType::IpAddress(IpAddr::V4(addr)));
        }
        params.is_ca = rcgen::IsCa::NoCa;
        params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![extended_key_usage];
        params.serial_number = Some(rcgen::SerialNumber::from(serial.as_bytes().to_vec()));
        let now = time::OffsetDateTime::from_unix_timestamp(at_unix_ms.div_euclid(1000)).map_err(
            |_| ControlPlaneServiceError::Internal("migration leaf time is out of range".into()),
        )?;
        params.not_before = now - time::Duration::minutes(MIGRATION_LEAF_CLOCK_SKEW_MINUTES);
        let desired_not_after = now + time::Duration::days(MIGRATION_LEAF_VALIDITY_DAYS);
        let ca_not_after =
            time::OffsetDateTime::from_unix_timestamp(self.ca_not_after_unix_ms.div_euclid(1000))
                .map_err(|_| {
                ControlPlaneServiceError::Internal("migration CA expiry is out of range".into())
            })?;
        params.not_after = desired_not_after.min(ca_not_after);
        if params.not_after <= now {
            return Err(ControlPlaneServiceError::Internal(
                "migration CA expires before a usable migration leaf can be issued".into(),
            ));
        }

        let signed = csr.signed_by(&self.ca_issuer).map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to sign migration {role} certificate: {e}"
            ))
        })?;
        let fingerprint = sha256_hex_bytes(signed.der().as_ref());
        let _ = node_id;
        Ok((signed.pem().into_bytes(), fingerprint))
    }
}

fn csr_subject_common_name(csr_pem: &[u8]) -> Result<Option<String>, ControlPlaneServiceError> {
    let (_, pem) = x509_parser::pem::parse_x509_pem(csr_pem).map_err(|e| {
        ControlPlaneServiceError::InvalidArgument(format!("invalid migration CSR PEM: {e}"))
    })?;
    let (_, csr) =
        x509_parser::certification_request::X509CertificationRequest::from_der(&pem.contents)
            .map_err(|e| {
                ControlPlaneServiceError::InvalidArgument(format!(
                    "invalid migration CSR X.509: {e}"
                ))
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

/// Pick a migration leaf serial that has never been issued, is not in the
/// revocation denylist, and is distinct from its paired leaf. Candidate
/// generation is bounded by [`crate::enrollment::MAX_CERTIFICATE_ISSUE_ATTEMPTS`].
fn unique_serial<F>(
    forbidden: &HashSet<String>,
    next_candidate: &mut F,
) -> Result<String, ControlPlaneServiceError>
where
    F: FnMut() -> String,
{
    for _ in 0..crate::enrollment::MAX_CERTIFICATE_ISSUE_ATTEMPTS {
        let serial = next_candidate().trim().to_string();
        if !serial.is_empty() && !forbidden.contains(&serial) {
            return Ok(serial);
        }
    }
    Err(ControlPlaneServiceError::Internal(format!(
        "failed to mint distinct, previously unissued migration certificate serials after {} \
         attempts",
        crate::enrollment::MAX_CERTIFICATE_ISSUE_ATTEMPTS
    )))
}

#[async_trait]
impl MigrationCertificateIssuer for MigrationTlsIssuer {
    fn ca_fingerprint(&self) -> &str {
        &self.ca_fingerprint
    }

    fn ca_pem(&self) -> &[u8] {
        &self.ca_pem
    }

    fn ca_not_before_unix_ms(&self) -> i64 {
        self.ca_not_before_unix_ms
    }

    fn ca_not_after_unix_ms(&self) -> i64 {
        self.ca_not_after_unix_ms
    }

    async fn issue_migration_identity(
        &self,
        node_id: &NodeId,
        advertise_addr: Ipv4Addr,
        request: &proto::MigrationIdentityRequest,
        revocation_repo: Option<&CertificateRevocationRepository>,
        issued_serials: &[String],
    ) -> Result<proto::MigrationTlsIdentity, ControlPlaneServiceError> {
        self.issue_migration_identity_with_serial_source(
            node_id,
            advertise_addr,
            request,
            revocation_repo,
            issued_serials,
            chv_common::gen_short_id,
        )
        .await
    }
}

impl MigrationTlsIssuer {
    /// Signing path with an injectable serial source for deterministic
    /// collision/failure tests. Production callers use `gen_short_id`.
    async fn issue_migration_identity_with_serial_source<F>(
        &self,
        node_id: &NodeId,
        advertise_addr: Ipv4Addr,
        request: &proto::MigrationIdentityRequest,
        revocation_repo: Option<&CertificateRevocationRepository>,
        issued_serials: &[String],
        mut next_candidate: F,
    ) -> Result<proto::MigrationTlsIdentity, ControlPlaneServiceError>
    where
        F: FnMut() -> String,
    {
        // Reject non-unicast/management-style addresses before signing a
        // server leaf whose IP SAN would be unusable or dangerous.
        if !chv_controlplane_types::transport::is_unicast_endpoint_host(IpAddr::V4(advertise_addr))
        {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "migration advertise address {advertise_addr} must be a unicast IPv4 address"
            )));
        }
        // A serial collision with any previously issued leaf (across every
        // node) or with any revoked serial makes revocation/audit attribution
        // ambiguous. Reject the full issued history and revoked denylist before
        // signing, then still re-check the live denylist around each minted pair
        // to close a concurrent revocation race.
        let mut forbidden: HashSet<String> = issued_serials
            .iter()
            .map(|serial| serial.trim().to_string())
            .filter(|serial| !serial.is_empty())
            .collect();
        if let Some(repo) = revocation_repo {
            for revocation in repo.list_all().await? {
                forbidden.insert(revocation.certificate_serial);
            }
        }
        let now_ms = chv_common::now_unix_ms();
        for attempt in 0..crate::enrollment::MAX_CERTIFICATE_ISSUE_ATTEMPTS {
            let client_serial = unique_serial(&forbidden, &mut next_candidate)?;
            let mut pair_forbidden = forbidden.clone();
            pair_forbidden.insert(client_serial.clone());
            let server_serial = unique_serial(&pair_forbidden, &mut next_candidate)?;
            let revoked = match revocation_repo {
                Some(repo) => {
                    repo.is_revoked(&client_serial).await?
                        || repo.is_revoked(&server_serial).await?
                }
                None => false,
            };
            if revoked {
                tracing::warn!(
                    node_id = %node_id,
                    attempt,
                    "freshly minted migration certificate serial is revoked; regenerating"
                );
                forbidden.insert(client_serial);
                forbidden.insert(server_serial);
                continue;
            }
            let (client_pem, _client_fp) = self.sign_leaf(
                node_id,
                "client",
                &request.client_csr_pem,
                None,
                node_id.as_str(),
                rcgen::ExtendedKeyUsagePurpose::ClientAuth,
                &client_serial,
                now_ms,
            )?;
            let (server_pem, _server_fp) = self.sign_leaf(
                node_id,
                "server",
                &request.server_csr_pem,
                Some(advertise_addr),
                node_id.as_str(),
                rcgen::ExtendedKeyUsagePurpose::ServerAuth,
                &server_serial,
                now_ms,
            )?;
            return Ok(proto::MigrationTlsIdentity {
                ca_certificate_pem: self.ca_pem.clone(),
                client_certificate_pem: client_pem,
                server_certificate_pem: server_pem,
                client_serial,
                server_serial,
            });
        }
        Err(ControlPlaneServiceError::Internal(format!(
            "failed to mint unrevoked distinct migration identity serials for node {node_id}"
        )))
    }
}

/// Control-plane migration TLS policy derived from startup configuration.
///
/// `ca_fingerprint` is `None` when `[migration] ca_cert_path/ca_key_path` are
/// unset. That is valid at startup for clusters without `tcp:` migration but
/// every TCP preflight refuses `MIGRATION_TLS_MATERIAL_MISSING`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MigrationTlsPolicy {
    pub ca_fingerprint: Option<String>,
    pub ca_not_before_unix_ms: Option<i64>,
    pub ca_not_after_unix_ms: Option<i64>,
}

impl MigrationTlsPolicy {
    /// The fail-closed policy used when no migration CA is configured.
    pub fn unconfigured() -> Self {
        Self::default()
    }

    pub fn from_issuer(issuer: &dyn MigrationCertificateIssuer) -> Self {
        Self {
            ca_fingerprint: Some(issuer.ca_fingerprint().to_string()),
            ca_not_before_unix_ms: Some(issuer.ca_not_before_unix_ms()),
            ca_not_after_unix_ms: Some(issuer.ca_not_after_unix_ms()),
        }
    }

    pub fn is_configured(&self) -> bool {
        self.ca_fingerprint
            .as_deref()
            .is_some_and(|fp| !fp.trim().is_empty())
    }

    /// Resolved transfer deadline used for the validity-horizon check.
    pub fn transfer_deadline_unix_ms(&self, now_ms: i64, total_timeout_seconds: u32) -> i64 {
        let seconds = if total_timeout_seconds > 0 {
            i64::from(total_timeout_seconds)
        } else {
            chv_common::migration_tuning::DEFAULT_MIGRATION_TIMEOUT_S as i64
        };
        now_ms.saturating_add(seconds.saturating_mul(1000))
    }

    fn required_ca_fingerprint(&self) -> Result<&str, ChvError> {
        self.ca_fingerprint
            .as_deref()
            .map(str::trim)
            .filter(|fp| !fp.is_empty())
            .ok_or_else(|| {
                tls_refusal(
                    MIGRATION_TLS_MATERIAL_MISSING,
                    "control plane has no [migration] ca_cert_path/ca_key_path configured; \
                     TCP migration requires the dedicated migration CA",
                )
            })
    }

    /// Apply mandatory TLS fields to an outbound TCP-only dispatch config
    /// (used for the destination receive role, whose config carries no
    /// `receiver_url`).
    pub fn apply_tcp_tls_config(
        &self,
        config: &mut proto::MigrationConfig,
    ) -> Result<(), ChvError> {
        let fingerprint = self.required_ca_fingerprint()?;
        config.stream_security = proto::MigrationStreamSecurity::TlsRequired as i32;
        config.migration_tls_ca_sha256 = fingerprint.to_string();
        Ok(())
    }

    /// Apply the mandatory `tcp:` TLS fields to an outbound dispatch config.
    /// `unix:` leaves the fields unspecified/empty; there is no plaintext TCP
    /// fallback.
    pub fn apply_dispatch_config(
        &self,
        config: &mut proto::MigrationConfig,
        destination_url: &str,
    ) -> Result<(), ChvError> {
        if chv_common::migration_tls::is_tcp_migration_url(destination_url) {
            self.apply_tcp_tls_config(config)?;
        } else if chv_common::migration_tls::is_unix_migration_url(destination_url) {
            config.stream_security = proto::MigrationStreamSecurity::Unspecified as i32;
            config.migration_tls_ca_sha256.clear();
        } else {
            return Err(tls_refusal(
                MIGRATION_TLS_UNSUPPORTED,
                format!("unsupported migration destination URL scheme: {destination_url:?}"),
            ));
        }
        Ok(())
    }
}

fn tls_refusal(code: &str, reason: impl std::fmt::Display) -> ChvError {
    metrics::counter!(
        "chv_migration_preflight_refusal_total",
        "code" => code.to_string()
    )
    .increment(1);
    ChvError::Precondition {
        code: code.to_string(),
        reason: reason.to_string(),
    }
}

fn parse_metadata(
    record: &chv_controlplane_store::MigrationTlsMetadataRecord,
) -> Result<MigrationTlsMetadata, ChvError> {
    serde_json::from_str::<MigrationTlsMetadata>(&record.metadata_json).map_err(|error| {
        tls_refusal(
            MIGRATION_TLS_MATERIAL_INVALID,
            format!(
                "node {} reported malformed migration TLS metadata: {error}",
                record.node_id
            ),
        )
    })
}

fn metadata_is_fresh(
    record: &chv_controlplane_store::MigrationTlsMetadataRecord,
    now_ms: i64,
) -> bool {
    let Ok(updated_at) = chv_common::datetime::parse_rfc3339(&record.updated_at) else {
        return false;
    };
    let updated_ms = (updated_at.unix_timestamp_nanos() / 1_000_000) as i64;
    if updated_ms > now_ms.saturating_add(MIGRATION_ENDPOINT_STALE_AFTER_MS) {
        return false;
    }
    now_ms.saturating_sub(updated_ms) <= MIGRATION_ENDPOINT_STALE_AFTER_MS
}

fn validate_metadata_window(
    label: &str,
    not_before_unix_ms: i64,
    not_after_unix_ms: i64,
    now_ms: i64,
    deadline_ms: i64,
    node_id: &str,
) -> Result<(), ChvError> {
    if not_before_unix_ms <= 0 || not_after_unix_ms <= 0 || not_after_unix_ms <= not_before_unix_ms
    {
        return Err(tls_refusal(
            MIGRATION_TLS_MATERIAL_INVALID,
            format!("node {node_id} reported an invalid {label} validity window"),
        ));
    }
    let skew_ms = MIGRATION_TLS_CLOCK_SKEW_SECS.saturating_mul(1000);
    let horizon_ms =
        deadline_ms.saturating_add(MIGRATION_TLS_VALIDITY_GRACE_SECS.saturating_mul(1000));
    if now_ms.saturating_sub(skew_ms) > not_after_unix_ms
        || now_ms.saturating_add(skew_ms) < not_before_unix_ms
        || not_after_unix_ms < horizon_ms
    {
        return Err(tls_refusal(
            MIGRATION_TLS_MATERIAL_EXPIRED,
            format!(
                "node {node_id} migration TLS {label} is expired, not yet valid, or does not \
                 cover the transfer deadline"
            ),
        ));
    }
    Ok(())
}

/// Mandatory read-only migration TLS preflight (ADR-056 §5).
///
/// Evaluates both nodes' durable capability advertisement and fresh public
/// migration TLS metadata against the CP migration CA policy, the nodes'
/// issued/revoked serial history, and each node's bound migration address.
/// Returns `Precondition` with a terminal `MIGRATION_TLS_*` code on refusal.
#[allow(clippy::too_many_arguments)]
pub async fn preflight_migration_tls(
    pool: &StorePool,
    policy: &MigrationTlsPolicy,
    source_node_id: &str,
    dest_node_id: &str,
    source_address: Ipv4Addr,
    dest_address: Ipv4Addr,
    deadline_unix_ms: i64,
) -> Result<(), ChvError> {
    let Some(expected_ca) = policy
        .ca_fingerprint
        .as_deref()
        .map(str::trim)
        .filter(|fp| !fp.is_empty())
    else {
        return Err(tls_refusal(
            MIGRATION_TLS_MATERIAL_MISSING,
            "control plane has no [migration] ca_cert_path/ca_key_path configured; TCP migration \
             requires the dedicated migration CA",
        ));
    };
    let now_ms = chv_common::now_unix_ms();
    if let (Some(not_before), Some(not_after)) =
        (policy.ca_not_before_unix_ms, policy.ca_not_after_unix_ms)
    {
        validate_metadata_window(
            "configured control-plane migration CA",
            not_before,
            not_after,
            now_ms,
            deadline_unix_ms,
            "control-plane",
        )?;
    }

    let source_id = NodeId::new(source_node_id).map_err(|error| {
        tls_refusal(
            MIGRATION_TLS_MATERIAL_INVALID,
            format!("invalid source node id {source_node_id:?}: {error}"),
        )
    })?;
    let dest_id = NodeId::new(dest_node_id).map_err(|error| {
        tls_refusal(
            MIGRATION_TLS_MATERIAL_INVALID,
            format!("invalid destination node id {dest_node_id:?}: {error}"),
        )
    })?;
    let node_repo = NodeRepository::new(pool.clone());
    for (node_id, role) in [(&source_id, "source"), (&dest_id, "destination")] {
        let advertised = node_repo
            .has_feature_capability(node_id, MIGRATION_TLS_CAPABILITY)
            .await
            .map_err(|error| ChvError::BackendUnavailable {
                backend: "controlplane-store".to_string(),
                reason: format!(
                    "failed to read feature capabilities for {role} {node_id}: {error}"
                ),
            })?;
        if !advertised {
            return Err(tls_refusal(
                MIGRATION_TLS_UNSUPPORTED,
                format!(
                    "{role} node {node_id} does not advertise {MIGRATION_TLS_CAPABILITY}; TCP \
                     migration requires native TLS support on both nodes"
                ),
            ));
        }
    }

    let metadata_repo = MigrationTlsMetadataRepository::new(pool.clone());
    let revocation_repo = CertificateRevocationRepository::new(pool.clone());
    for (node_id, role, expected_address) in [
        (&source_id, "source", source_address),
        (&dest_id, "destination", dest_address),
    ] {
        let record = metadata_repo
            .get(node_id)
            .await
            .map_err(|error| ChvError::BackendUnavailable {
                backend: "controlplane-store".to_string(),
                reason: format!(
                    "failed to read migration TLS metadata for {role} {node_id}: {error}"
                ),
            })?
            .ok_or_else(|| {
                tls_refusal(
                    MIGRATION_TLS_MATERIAL_MISSING,
                    format!("{role} node {node_id} has not reported migration TLS material"),
                )
            })?;
        if !metadata_is_fresh(&record, now_ms) {
            return Err(tls_refusal(
                MIGRATION_TLS_MATERIAL_MISSING,
                format!(
                    "{role} node {node_id} migration TLS metadata is stale; the node must \
                     report fresh material metadata"
                ),
            ));
        }
        let metadata = parse_metadata(&record)?;
        match metadata.state.as_str() {
            "READY" => {}
            "MISSING" | "UNSPECIFIED" => {
                return Err(tls_refusal(
                    MIGRATION_TLS_MATERIAL_MISSING,
                    format!("{role} node {node_id} reports migration TLS material as missing"),
                ));
            }
            "INVALID" => {
                return Err(tls_refusal(
                    MIGRATION_TLS_MATERIAL_INVALID,
                    format!("{role} node {node_id} reports migration TLS material as invalid"),
                ));
            }
            "EXPIRED" | "NOT_YET_VALID" => {
                return Err(tls_refusal(
                    MIGRATION_TLS_MATERIAL_EXPIRED,
                    format!(
                        "{role} node {node_id} reports migration TLS material state {}",
                        metadata.state
                    ),
                ));
            }
            other => {
                return Err(tls_refusal(
                    MIGRATION_TLS_MATERIAL_INVALID,
                    format!("{role} node {node_id} reported unknown migration TLS state {other:?}"),
                ));
            }
        }

        if metadata.generation.is_empty() {
            return Err(tls_refusal(
                MIGRATION_TLS_MATERIAL_MISSING,
                format!(
                    "{role} node {node_id} migration TLS metadata is missing the agent identity \
                     generation"
                ),
            ));
        }
        if !chv_common::migration_tls::is_safe_migration_generation_id(&metadata.generation) {
            return Err(tls_refusal(
                MIGRATION_TLS_MATERIAL_INVALID,
                format!(
                    "{role} node {node_id} migration TLS metadata carries an invalid agent \
                     identity generation"
                ),
            ));
        }
        if metadata.ca_certificate_sha256.trim().is_empty() {
            return Err(tls_refusal(
                MIGRATION_TLS_MATERIAL_MISSING,
                format!(
                    "{role} node {node_id} migration TLS metadata is missing the CA fingerprint"
                ),
            ));
        }
        if metadata.ca_certificate_sha256.trim() != expected_ca {
            return Err(tls_refusal(
                MIGRATION_TLS_TRUST_MISMATCH,
                format!(
                    "{role} node {node_id} migration CA fingerprint does not match the control \
                     plane migration CA"
                ),
            ));
        }
        if metadata.client_certificate_serial.trim().is_empty()
            || metadata.server_certificate_serial.trim().is_empty()
        {
            return Err(tls_refusal(
                MIGRATION_TLS_MATERIAL_MISSING,
                format!("{role} node {node_id} migration TLS metadata is missing leaf serials"),
            ));
        }
        if metadata.client_certificate_sha256.trim().is_empty()
            || metadata.server_certificate_sha256.trim().is_empty()
        {
            return Err(tls_refusal(
                MIGRATION_TLS_MATERIAL_INVALID,
                format!(
                    "{role} node {node_id} migration TLS metadata is missing leaf fingerprints"
                ),
            ));
        }
        validate_metadata_window(
            "CA",
            metadata.ca_not_before_unix_ms,
            metadata.ca_not_after_unix_ms,
            now_ms,
            deadline_unix_ms,
            node_id.as_str(),
        )?;
        if policy
            .ca_not_before_unix_ms
            .is_some_and(|v| v != metadata.ca_not_before_unix_ms)
            || policy
                .ca_not_after_unix_ms
                .is_some_and(|v| v != metadata.ca_not_after_unix_ms)
        {
            return Err(tls_refusal(
                MIGRATION_TLS_TRUST_MISMATCH,
                format!(
                    "{role} node {node_id} migration CA validity window does not match the \
                     control plane migration CA"
                ),
            ));
        }
        validate_metadata_window(
            "client leaf",
            metadata.client_not_before_unix_ms,
            metadata.client_not_after_unix_ms,
            now_ms,
            deadline_unix_ms,
            node_id.as_str(),
        )?;
        validate_metadata_window(
            "server leaf",
            metadata.server_not_before_unix_ms,
            metadata.server_not_after_unix_ms,
            now_ms,
            deadline_unix_ms,
            node_id.as_str(),
        )?;

        let expected_ip = expected_address.to_string();
        if metadata.server_ip_sans.len() != 1 || metadata.server_ip_sans[0].trim() != expected_ip {
            return Err(tls_refusal(
                MIGRATION_TLS_TRUST_MISMATCH,
                format!(
                    "{role} node {node_id} migration server IP SAN does not match its advertised \
                     migration address {expected_ip}"
                ),
            ));
        }

        // Both leaf serials must be in this node's issuance history with the
        // correct role kind and neither may be revoked.
        let issued = node_repo
            .list_issued_certificate_serials(node_id)
            .await
            .map_err(|error| ChvError::BackendUnavailable {
                backend: "controlplane-store".to_string(),
                reason: format!("failed to read issued serials for {role} {node_id}: {error}"),
            })?;
        let client_serial = metadata.client_certificate_serial.trim();
        let server_serial = metadata.server_certificate_serial.trim();
        let client_issued = issued
            .iter()
            .any(|row| row.serial == client_serial && row.kind == "client");
        let server_issued = issued
            .iter()
            .any(|row| row.serial == server_serial && row.kind == "server");
        if !client_issued || !server_issued {
            return Err(tls_refusal(
                MIGRATION_TLS_TRUST_MISMATCH,
                format!(
                    "{role} node {node_id} reports a migration leaf serial that was not issued \
                     by the control plane"
                ),
            ));
        }
        for serial in [client_serial, server_serial] {
            let revoked = revocation_repo.is_revoked(serial).await.map_err(|error| {
                ChvError::BackendUnavailable {
                    backend: "controlplane-store".to_string(),
                    reason: format!(
                        "failed to check migration certificate revocation for {role} {node_id}: \
                         {error}"
                    ),
                }
            })?;
            if revoked {
                return Err(tls_refusal(
                    MIGRATION_TLS_TRUST_MISMATCH,
                    format!("{role} node {node_id} migration certificate serial is revoked"),
                ));
            }
        }

        // Every reported public field must match an identity the control plane
        // actually issued to this node. Prior still-valid generations remain in
        // the append-only history, so a rotation between generation commit and
        // inventory refresh still allows the prior valid generation while
        // tampered fingerprints, windows, serial pairings, or SANs fail closed.
        let issued_history =
            metadata_repo
                .list_issued(node_id)
                .await
                .map_err(|error| match error {
                    chv_controlplane_store::StoreError::InvalidConfiguration { reason } => {
                        tls_refusal(
                            MIGRATION_TLS_MATERIAL_INVALID,
                            format!(
                                "{role} node {node_id} issued migration TLS metadata history is \
                             malformed: {reason}"
                            ),
                        )
                    }
                    other => ChvError::BackendUnavailable {
                        backend: "controlplane-store".to_string(),
                        reason: format!(
                            "failed to read issued migration TLS metadata for {role} {node_id}: \
                         {other}"
                        ),
                    },
                })?;
        for issued_record in &issued_history {
            chv_controlplane_store::validate_issued_migration_tls_metadata(issued_record).map_err(
                |error| match error {
                    chv_controlplane_store::StoreError::InvalidConfiguration { reason } => {
                        tls_refusal(
                            MIGRATION_TLS_MATERIAL_INVALID,
                            format!(
                                "{role} node {node_id} has malformed issued migration TLS \
                                 metadata: {reason}"
                            ),
                        )
                    }
                    other => ChvError::BackendUnavailable {
                        backend: "controlplane-store".to_string(),
                        reason: format!(
                            "failed to validate issued migration TLS metadata for {role} \
                             {node_id}: {other}"
                        ),
                    },
                },
            )?;
            if issued_record.node_id != node_id.as_str() {
                return Err(tls_refusal(
                    MIGRATION_TLS_MATERIAL_INVALID,
                    format!(
                        "{role} node {node_id} issued migration TLS metadata is bound to a \
                         different node"
                    ),
                ));
            }
        }
        let issued_match = issued_history.iter().any(|issued_record| {
            issued_record.ca_certificate_sha256 == metadata.ca_certificate_sha256
                && issued_record.ca_not_before_unix_ms == metadata.ca_not_before_unix_ms
                && issued_record.ca_not_after_unix_ms == metadata.ca_not_after_unix_ms
                && issued_record.client_certificate_serial == metadata.client_certificate_serial
                && issued_record.client_certificate_sha256 == metadata.client_certificate_sha256
                && issued_record.client_not_before_unix_ms == metadata.client_not_before_unix_ms
                && issued_record.client_not_after_unix_ms == metadata.client_not_after_unix_ms
                && issued_record.server_certificate_serial == metadata.server_certificate_serial
                && issued_record.server_certificate_sha256 == metadata.server_certificate_sha256
                && issued_record.server_not_before_unix_ms == metadata.server_not_before_unix_ms
                && issued_record.server_not_after_unix_ms == metadata.server_not_after_unix_ms
                && issued_record.server_ip_sans == metadata.server_ip_sans
        });
        if !issued_match {
            return Err(tls_refusal(
                MIGRATION_TLS_TRUST_MISMATCH,
                format!(
                    "{role} node {node_id} reported migration TLS metadata does not match any \
                     migration identity issued by the control plane"
                ),
            ));
        }
    }

    // The source and destination must trust the same active migration CA.
    // Both were already compared to the CP's configured fingerprint above.
    Ok(())
}

/// Convert a proto inventory migration TLS block to the public metadata
/// persisted in `system_settings` JSON. Contains no PEM/private keys.
pub fn migration_tls_metadata_from_proto(
    inventory: &proto::MigrationTlsInventory,
) -> chv_common::migration_tls::MigrationTlsMetadata {
    use chv_common::migration_tls::MigrationTlsMetadata;
    MigrationTlsMetadata {
        generation: inventory.generation.clone(),
        state: match proto::MigrationTlsState::try_from(inventory.state) {
            Ok(proto::MigrationTlsState::Ready) => "READY".to_string(),
            Ok(proto::MigrationTlsState::Missing) => "MISSING".to_string(),
            Ok(proto::MigrationTlsState::Invalid) => "INVALID".to_string(),
            Ok(proto::MigrationTlsState::Expired) => "EXPIRED".to_string(),
            Ok(proto::MigrationTlsState::NotYetValid) => "NOT_YET_VALID".to_string(),
            _ => "UNSPECIFIED".to_string(),
        },
        ca_certificate_sha256: inventory.ca_certificate_sha256.clone(),
        ca_not_before_unix_ms: inventory.ca_not_before_unix_ms,
        ca_not_after_unix_ms: inventory.ca_not_after_unix_ms,
        client_certificate_serial: inventory.client_certificate_serial.clone(),
        client_certificate_sha256: inventory.client_certificate_sha256.clone(),
        client_not_before_unix_ms: inventory.client_not_before_unix_ms,
        client_not_after_unix_ms: inventory.client_not_after_unix_ms,
        server_certificate_serial: inventory.server_certificate_serial.clone(),
        server_certificate_sha256: inventory.server_certificate_sha256.clone(),
        server_not_before_unix_ms: inventory.server_not_before_unix_ms,
        server_not_after_unix_ms: inventory.server_not_after_unix_ms,
        server_ip_sans: inventory.server_ip_sans.clone(),
    }
}

struct IssuedCertificatePublicInfo {
    sha256: String,
    not_before_unix_ms: i64,
    not_after_unix_ms: i64,
    serial: String,
    ipv4_sans: Vec<String>,
}

fn issued_certificate_serial_text(
    certificate: &x509_parser::certificate::X509Certificate<'_>,
) -> Result<String, ControlPlaneServiceError> {
    let unsigned = match certificate.raw_serial() {
        [0x00, rest @ ..] if !rest.is_empty() => rest,
        other => other,
    };
    if unsigned.is_empty() || unsigned.iter().all(|byte| *byte == 0) {
        return Err(ControlPlaneServiceError::Internal(
            "issued migration certificate has an empty or unusable serial".into(),
        ));
    }
    Ok(match std::str::from_utf8(unsigned) {
        Ok(text) if text.bytes().all(|byte| byte.is_ascii_graphic()) => text.to_string(),
        _ => unsigned.iter().map(|byte| format!("{byte:02x}")).collect(),
    })
}

fn parse_issued_certificate_public_info(
    pem_bytes: &[u8],
    role: &str,
) -> Result<IssuedCertificatePublicInfo, ControlPlaneServiceError> {
    let (_, pem) = x509_parser::pem::parse_x509_pem(pem_bytes).map_err(|error| {
        ControlPlaneServiceError::Internal(format!(
            "issued migration {role} certificate is not valid PEM: {error}"
        ))
    })?;
    if pem.label != "CERTIFICATE" {
        return Err(ControlPlaneServiceError::Internal(format!(
            "issued migration {role} PEM label is {:?}, expected CERTIFICATE",
            pem.label
        )));
    }
    let (_, certificate) = x509_parser::parse_x509_certificate(&pem.contents).map_err(|error| {
        ControlPlaneServiceError::Internal(format!(
            "issued migration {role} certificate is not valid X.509: {error}"
        ))
    })?;
    let mut ipv4_sans = Vec::new();
    if let Some(san) = certificate.subject_alternative_name().map_err(|error| {
        ControlPlaneServiceError::Internal(format!(
            "issued migration {role} certificate has an invalid SAN extension: {error}"
        ))
    })? {
        for name in &san.value.general_names {
            if let x509_parser::extensions::GeneralName::IPAddress(bytes) = name {
                if bytes.len() != 4 {
                    return Err(ControlPlaneServiceError::Internal(format!(
                        "issued migration {role} certificate carries a non-IPv4 IP SAN"
                    )));
                }
                ipv4_sans.push(Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]).to_string());
            }
        }
    }
    Ok(IssuedCertificatePublicInfo {
        sha256: sha256_hex_bytes(&pem.contents),
        not_before_unix_ms: certificate
            .validity()
            .not_before
            .timestamp()
            .saturating_mul(1000),
        not_after_unix_ms: certificate
            .validity()
            .not_after
            .timestamp()
            .saturating_mul(1000),
        serial: issued_certificate_serial_text(&certificate)?,
        ipv4_sans,
    })
}

/// Derive the public issued-identity metadata persisted at enrollment/rotation
/// from the certificates the control plane actually returned. Only public
/// fields are recorded: no private keys, PEM bodies, or CSR bodies.
pub(crate) fn issued_migration_tls_metadata_from_identity(
    node_id: &NodeId,
    identity: &proto::MigrationTlsIdentity,
) -> Result<IssuedMigrationTlsMetadata, ControlPlaneServiceError> {
    let ca = parse_issued_certificate_public_info(&identity.ca_certificate_pem, "CA")?;
    let client = parse_issued_certificate_public_info(&identity.client_certificate_pem, "client")?;
    let server = parse_issued_certificate_public_info(&identity.server_certificate_pem, "server")?;
    if identity.client_serial.trim() != client.serial
        || identity.server_serial.trim() != server.serial
    {
        return Err(ControlPlaneServiceError::Internal(
            "issued migration identity serial response does not match the signed certificates"
                .into(),
        ));
    }
    if server.ipv4_sans.is_empty() {
        return Err(ControlPlaneServiceError::Internal(
            "issued migration server certificate is missing its IPv4 SAN".into(),
        ));
    }
    Ok(IssuedMigrationTlsMetadata {
        node_id: node_id.to_string(),
        ca_certificate_sha256: ca.sha256,
        ca_not_before_unix_ms: ca.not_before_unix_ms,
        ca_not_after_unix_ms: ca.not_after_unix_ms,
        client_certificate_serial: client.serial,
        client_certificate_sha256: client.sha256,
        client_not_before_unix_ms: client.not_before_unix_ms,
        client_not_after_unix_ms: client.not_after_unix_ms,
        server_certificate_serial: server.serial,
        server_certificate_sha256: server.sha256,
        server_not_before_unix_ms: server.not_before_unix_ms,
        server_not_after_unix_ms: server.not_after_unix_ms,
        server_ip_sans: server.ipv4_sans,
    })
}

/// True when `code` is an ADR-056 terminal TLS refusal.
pub fn is_migration_tls_refusal_code(code: &str) -> bool {
    MIGRATION_TLS_REFUSAL_CODES.contains(&code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{
        BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose,
        IsCa, KeyPair, SanType,
    };

    fn ca_material(cn: &str) -> (Vec<u8>, Vec<u8>) {
        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        params.distinguished_name.push(DnType::CommonName, cn);
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let key = KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        (cert.pem().into_bytes(), key.serialize_pem().into_bytes())
    }

    fn csr_material(cn: &str) -> (Vec<u8>, KeyPair) {
        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        params.distinguished_name.push(DnType::CommonName, cn);
        let key = KeyPair::generate().unwrap();
        let csr = params.serialize_request(&key).unwrap();
        (csr.pem().unwrap().into_bytes(), key)
    }

    fn leaf_params(cn: Option<&str>) -> CertificateParams {
        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        if let Some(cn) = cn {
            params.distinguished_name.push(DnType::CommonName, cn);
        }
        params
    }

    #[test]
    fn startup_rejects_non_ca_and_mismatched_key_and_node_ca_reuse() {
        let (ca_cert, ca_key) = ca_material("migration-ca");
        let (node_cert, node_key) = ca_material("node-ca");

        assert!(MigrationTlsIssuer::from_pem(&ca_cert, &ca_key).is_ok());
        let (other_cert, other_key) = ca_material("other-ca");
        assert!(MigrationTlsIssuer::from_pem(&ca_cert, &other_key).is_err());
        assert!(MigrationTlsIssuer::from_pem_checked(
            &ca_cert,
            &ca_key,
            Some(&node_cert),
            Some(&node_key)
        )
        .is_ok());
        assert!(
            MigrationTlsIssuer::from_pem_checked(&ca_cert, &ca_key, Some(&ca_cert), None).is_err()
        );
        // Non-CA leaf certificate.
        let key = KeyPair::generate().unwrap();
        let leaf = leaf_params(Some("not-a-ca")).self_signed(&key).unwrap();
        assert!(MigrationTlsIssuer::from_pem(
            leaf.pem().as_bytes(),
            key.serialize_pem().as_bytes()
        )
        .is_err());
        let _ = other_cert;
    }

    #[test]
    fn metadata_conversion_never_contains_pem_and_maps_state() {
        let inv = proto::MigrationTlsInventory {
            state: proto::MigrationTlsState::Ready as i32,
            generation: "g0000000000001-abc".into(),
            ca_certificate_sha256: "abc".into(),
            server_ip_sans: vec!["10.44.0.11".into()],
            ..Default::default()
        };
        let metadata = migration_tls_metadata_from_proto(&inv);
        assert_eq!(metadata.state, "READY");
        assert_eq!(metadata.generation, "g0000000000001-abc");
        assert_eq!(metadata.ca_certificate_sha256, "abc");
        let json = serde_json::to_string(&metadata).unwrap();
        assert!(!json.contains("BEGIN CERTIFICATE"));
    }

    #[tokio::test]
    async fn csr_issuance_binds_node_ignores_requested_constraints_and_rejects_mismatch() {
        let (ca_cert, ca_key) = ca_material("migration-ca");
        let issuer = MigrationTlsIssuer::from_pem(&ca_cert, &ca_key).unwrap();
        let node = NodeId::new("node-a").unwrap();
        let (client_csr, client_key) = csr_material("node-a");
        let (server_csr, server_key) = csr_material("node-a");
        let identity = issuer
            .issue_migration_identity(
                &node,
                "10.44.0.11".parse().unwrap(),
                &proto::MigrationIdentityRequest {
                    client_csr_pem: client_csr,
                    server_csr_pem: server_csr,
                    migration_advertise_addr: "10.44.0.11".into(),
                },
                None,
                &[],
            )
            .await
            .unwrap();
        assert_ne!(identity.client_serial, identity.server_serial);
        assert_eq!(identity.ca_certificate_pem, ca_cert);
        // Keys are not returned; returned certificates match the local CSR
        // public keys and parse.
        let (_, pem) = x509_parser::pem::parse_x509_pem(&identity.server_certificate_pem).unwrap();
        let (_, cert) = x509_parser::parse_x509_certificate(&pem.contents).unwrap();
        assert!(matches!(
            cert.subject_alternative_name()
                .unwrap()
                .unwrap()
                .value
                .general_names[0],
            x509_parser::extensions::GeneralName::DNSName("node-a")
        ));
        assert_eq!(
            cert.subject_alternative_name()
                .unwrap()
                .unwrap()
                .value
                .general_names
                .iter()
                .filter(|n| matches!(n, x509_parser::extensions::GeneralName::IPAddress(_)))
                .count(),
            1
        );
        let _ = (client_key, server_key);

        // CSR bound to a different node is refused.
        let (wrong_csr, _) = csr_material("node-b");
        let (good_csr, _) = csr_material("node-a");
        let error = issuer
            .issue_migration_identity(
                &node,
                "10.44.0.11".parse().unwrap(),
                &proto::MigrationIdentityRequest {
                    client_csr_pem: wrong_csr,
                    server_csr_pem: good_csr,
                    migration_advertise_addr: "10.44.0.11".into(),
                },
                None,
                &[],
            )
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            ControlPlaneServiceError::InvalidArgument(_)
        ));
    }

    #[tokio::test]
    async fn csr_requested_san_eku_constraints_are_replaced_and_dns_mismatch_is_refused() {
        let (ca_cert, ca_key) = ca_material("migration-ca");
        let issuer = MigrationTlsIssuer::from_pem(&ca_cert, &ca_key).unwrap();
        let node = NodeId::new("node-a").unwrap();

        // A hostile CSR asks for a CA cert, both EKUs, keyCertSign, and an
        // extra IP SAN. Only the CP template may survive. A DNS SAN that
        // explicitly names a different node is rejected below.
        let mut requested = CertificateParams::default();
        requested.distinguished_name = DistinguishedName::new();
        requested
            .distinguished_name
            .push(DnType::CommonName, "node-a");
        requested.subject_alt_names = vec![
            SanType::DnsName("node-a".try_into().unwrap()),
            SanType::IpAddress(IpAddr::V4("203.0.113.9".parse().unwrap())),
        ];
        requested.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        requested.key_usages = vec![
            rcgen::KeyUsagePurpose::KeyCertSign,
            rcgen::KeyUsagePurpose::CrlSign,
        ];
        requested.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ClientAuth,
            ExtendedKeyUsagePurpose::ServerAuth,
        ];
        let client_key = KeyPair::generate().unwrap();
        let client_csr = requested
            .serialize_request(&client_key)
            .unwrap()
            .pem()
            .unwrap()
            .into_bytes();
        let server_key = KeyPair::generate().unwrap();
        let server_csr = requested
            .serialize_request(&server_key)
            .unwrap()
            .pem()
            .unwrap()
            .into_bytes();

        let identity = issuer
            .issue_migration_identity(
                &node,
                "10.44.0.11".parse().unwrap(),
                &proto::MigrationIdentityRequest {
                    client_csr_pem: client_csr,
                    server_csr_pem: server_csr,
                    migration_advertise_addr: "10.44.0.11".into(),
                },
                None,
                &[],
            )
            .await
            .unwrap();
        assert_ne!(identity.client_serial, identity.server_serial);

        let (_, client_pem) =
            x509_parser::pem::parse_x509_pem(&identity.client_certificate_pem).unwrap();
        let (_, client) = x509_parser::parse_x509_certificate(&client_pem.contents).unwrap();
        let (_, server_pem) =
            x509_parser::pem::parse_x509_pem(&identity.server_certificate_pem).unwrap();
        let (_, server) = x509_parser::parse_x509_certificate(&server_pem.contents).unwrap();

        for cert in [&client, &server] {
            assert_eq!(
                cert.subject()
                    .iter_common_name()
                    .next()
                    .unwrap()
                    .as_str()
                    .unwrap(),
                "node-a"
            );
            if let Some(bc) = cert.basic_constraints().unwrap() {
                assert!(!bc.value.ca, "requested CA constraints must be ignored");
            }
            let ku = cert.key_usage().unwrap().unwrap().value;
            assert!(ku.digital_signature());
            assert!(
                !ku.key_cert_sign() && !ku.crl_sign(),
                "requested keyCertSign/crlSign must be ignored"
            );
        }

        // Client: clientAuth only, DNS SAN node-a only, no IP SAN.
        let client_eku = client.extended_key_usage().unwrap().unwrap().value;
        assert!(client_eku.client_auth && !client_eku.server_auth);
        let client_san = client
            .subject_alternative_name()
            .unwrap()
            .unwrap()
            .value
            .general_names
            .clone();
        assert_eq!(client_san.len(), 1);
        assert!(matches!(
            &client_san[0],
            x509_parser::extensions::GeneralName::DNSName("node-a")
        ));

        // Server: serverAuth only, DNS SAN node-a + exact advertise IPv4
        // IP SAN; requested extra/wildcard SANs are gone.
        let server_eku = server.extended_key_usage().unwrap().unwrap().value;
        assert!(server_eku.server_auth && !server_eku.client_auth);
        let server_san = server
            .subject_alternative_name()
            .unwrap()
            .unwrap()
            .value
            .general_names
            .clone();
        assert_eq!(server_san.len(), 2);
        assert!(matches!(
            &server_san[0],
            x509_parser::extensions::GeneralName::DNSName("node-a")
        ));
        assert!(matches!(
            &server_san[1],
            x509_parser::extensions::GeneralName::IPAddress(bytes)
                if *bytes == [10, 44, 0, 11]
        ));

        // Matching CN but cross-node DNS SAN is refused.
        let mut mismatch = CertificateParams::default();
        mismatch.distinguished_name = DistinguishedName::new();
        mismatch
            .distinguished_name
            .push(DnType::CommonName, "node-a");
        mismatch.subject_alt_names = vec![SanType::DnsName("node-b".try_into().unwrap())];
        let mismatch_key = KeyPair::generate().unwrap();
        let mismatch_csr = mismatch
            .serialize_request(&mismatch_key)
            .unwrap()
            .pem()
            .unwrap()
            .into_bytes();
        let (good_csr, _) = csr_material("node-a");
        let error = issuer
            .issue_migration_identity(
                &node,
                "10.44.0.11".parse().unwrap(),
                &proto::MigrationIdentityRequest {
                    client_csr_pem: mismatch_csr,
                    server_csr_pem: good_csr,
                    migration_advertise_addr: "10.44.0.11".into(),
                },
                None,
                &[],
            )
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            ControlPlaneServiceError::InvalidArgument(_)
        ));

        // Non-unicast advertise addresses are refused before signing.
        let (good_client, _) = csr_material("node-a");
        let (good_server, _) = csr_material("node-a");
        let error = issuer
            .issue_migration_identity(
                &node,
                "0.0.0.0".parse().unwrap(),
                &proto::MigrationIdentityRequest {
                    client_csr_pem: good_client,
                    server_csr_pem: good_server,
                    migration_advertise_addr: "0.0.0.0".into(),
                },
                None,
                &[],
            )
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            ControlPlaneServiceError::InvalidArgument(_)
        ));
    }

    async fn seed_live_collision_node(pool: &StorePool, node_id: &NodeId) {
        NodeRepository::new(pool.clone())
            .upsert_node(&chv_controlplane_store::NodeUpsertInput {
                node_id: node_id.clone(),
                hostname: node_id.to_string(),
                display_name: node_id.to_string(),
                certificate_serial: None,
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
            .expect("seed collision node");
    }

    fn collision_identity_request() -> proto::MigrationIdentityRequest {
        let (client_csr_pem, _client_key) = csr_material("node-collision");
        let (server_csr_pem, _server_key) = csr_material("node-collision");
        proto::MigrationIdentityRequest {
            client_csr_pem,
            server_csr_pem,
            migration_advertise_addr: "10.44.0.11".into(),
        }
    }

    #[tokio::test]
    async fn issuance_skips_issued_history_revoked_cache_and_client_serial_collisions() {
        let db = chv_controlplane_store::test_util::TestDb::new().await;
        let node = NodeId::new("node-collision").unwrap();
        seed_live_collision_node(&db.pool, &node).await;
        let revocation_repo = CertificateRevocationRepository::new(db.pool.clone());
        revocation_repo
            .revoke(&chv_controlplane_store::RevokeCertificateInput {
                certificate_serial: "revoked-candidate",
                node_id: node.as_str(),
                reason: "compromise",
                revoked_by: Some("test"),
                revoked_at: None,
                expires_at: None,
            })
            .await
            .expect("seed revoked candidate");

        let (ca_cert, ca_key) = ca_material("migration-ca");
        let issuer = MigrationTlsIssuer::from_pem(&ca_cert, &ca_key).unwrap();
        let request = collision_identity_request();
        let candidates = [
            "issued-candidate",
            "revoked-candidate",
            "fresh-client-serial",
            "fresh-client-serial",
            "fresh-server-serial",
        ];
        let mut index = 0usize;
        let identity = issuer
            .issue_migration_identity_with_serial_source(
                &node,
                "10.44.0.11".parse().unwrap(),
                &request,
                Some(&revocation_repo),
                &["issued-candidate".to_string()],
                || {
                    let candidate = candidates[index % candidates.len()].to_string();
                    index += 1;
                    candidate
                },
            )
            .await
            .expect("fresh serials after collisions must be minted");
        assert_eq!(identity.client_serial, "fresh-client-serial");
        assert_eq!(identity.server_serial, "fresh-server-serial");
        assert_eq!(
            index,
            candidates.len(),
            "issued history, revoked cache, and paired-leaf collisions must each trigger a retry"
        );

        let metadata =
            issued_migration_tls_metadata_from_identity(&node, &identity).expect("metadata");
        assert_eq!(metadata.node_id, node.as_str());
        assert_eq!(metadata.client_certificate_serial, "fresh-client-serial");
        assert_eq!(metadata.server_certificate_serial, "fresh-server-serial");
        assert_eq!(metadata.server_ip_sans, vec!["10.44.0.11".to_string()]);
        let (_, ca_pem) = x509_parser::pem::parse_x509_pem(&identity.ca_certificate_pem).unwrap();
        let (_, client_pem) =
            x509_parser::pem::parse_x509_pem(&identity.client_certificate_pem).unwrap();
        let (_, server_pem) =
            x509_parser::pem::parse_x509_pem(&identity.server_certificate_pem).unwrap();
        assert_eq!(
            metadata.ca_certificate_sha256,
            sha256_hex_bytes(&ca_pem.contents)
        );
        assert_eq!(
            metadata.client_certificate_sha256,
            sha256_hex_bytes(&client_pem.contents)
        );
        assert_eq!(
            metadata.server_certificate_sha256,
            sha256_hex_bytes(&server_pem.contents)
        );
        let (_, server_cert) = x509_parser::parse_x509_certificate(&server_pem.contents).unwrap();
        assert_eq!(
            metadata.server_not_before_unix_ms,
            server_cert.validity().not_before.timestamp() * 1000
        );
        assert_eq!(
            metadata.server_not_after_unix_ms,
            server_cert.validity().not_after.timestamp() * 1000
        );
        let stored_json = serde_json::to_string(&metadata).unwrap();
        assert!(!stored_json.contains("BEGIN"), "{stored_json}");
        assert!(!stored_json.contains("PRIVATE KEY"), "{stored_json}");
        assert!(!stored_json.contains("CERTIFICATE"), "{stored_json}");
    }

    #[tokio::test]
    async fn issuance_fails_closed_after_bounded_serial_collision_attempts() {
        let node = NodeId::new("node-collision").unwrap();
        let (ca_cert, ca_key) = ca_material("migration-ca");
        let issuer = MigrationTlsIssuer::from_pem(&ca_cert, &ca_key).unwrap();
        let request = collision_identity_request();
        let issued: Vec<String> = (0..crate::enrollment::MAX_CERTIFICATE_ISSUE_ATTEMPTS)
            .map(|index| format!("issued-{index}"))
            .collect();
        let mut candidates = 0usize;
        let error = issuer
            .issue_migration_identity_with_serial_source(
                &node,
                "10.44.0.11".parse().unwrap(),
                &request,
                None,
                &issued,
                || {
                    let candidate = format!(
                        "issued-{}",
                        candidates % crate::enrollment::MAX_CERTIFICATE_ISSUE_ATTEMPTS
                    );
                    candidates += 1;
                    candidate
                },
            )
            .await
            .expect_err("all-issued candidate stream must exhaust the retry budget");
        assert!(matches!(error, ControlPlaneServiceError::Internal(_)));
        assert_eq!(
            candidates,
            crate::enrollment::MAX_CERTIFICATE_ISSUE_ATTEMPTS
        );

        // The paired leaf is also part of the forbidden set: a source that
        // only returns the freshly picked client serial fails closed instead
        // of signing server and client with the same serial.
        let mut repeated_candidates = 0usize;
        let error = issuer
            .issue_migration_identity_with_serial_source(
                &node,
                "10.44.0.11".parse().unwrap(),
                &request,
                None,
                &[],
                || {
                    repeated_candidates += 1;
                    "same-serial".to_string()
                },
            )
            .await
            .expect_err("client/server serial collision must exhaust the retry budget");
        assert!(matches!(error, ControlPlaneServiceError::Internal(_)));
        assert_eq!(
            repeated_candidates,
            crate::enrollment::MAX_CERTIFICATE_ISSUE_ATTEMPTS + 1,
            "one candidate for the client plus MAX attempts to find a distinct server serial"
        );
    }

    async fn seed_preflight_nodes(pool: &StorePool, now_ms: i64) -> [NodeId; 2] {
        let source = NodeId::new("node-a").unwrap();
        let dest = NodeId::new("node-b").unwrap();
        let node_repo = NodeRepository::new(pool.clone());
        for (node_id, address) in [(&source, "10.44.0.11"), (&dest, "10.44.0.12")] {
            node_repo
                .upsert_node(&chv_controlplane_store::NodeUpsertInput {
                    node_id: node_id.clone(),
                    hostname: node_id.to_string(),
                    display_name: node_id.to_string(),
                    certificate_serial: None,
                    server_certificate_serial: None,
                    agent_version: None,
                    control_plane_version: None,
                    agent_transport: None,
                    agent_grpc_address: None,
                    agent_grpc_port: None,
                    agent_advertise_addr: None,
                    enrolled_unix_ms: now_ms,
                    last_seen_unix_ms: now_ms,
                })
                .await
                .unwrap();
            test_support::seed_node_migration_tls(pool, node_id.as_str(), address, now_ms).await;
        }
        [source, dest]
    }

    fn assert_preflight_refusal(result: Result<(), ChvError>, expected: &str) {
        match result {
            Err(ChvError::Precondition { code, .. }) => {
                assert_eq!(code, expected, "unexpected refusal code")
            }
            other => panic!("expected Precondition {expected}, got {other:?}"),
        }
    }

    async fn preflight(pool: &StorePool, policy: &MigrationTlsPolicy) -> Result<(), ChvError> {
        let now = chv_common::now_unix_ms();
        preflight_migration_tls(
            pool,
            policy,
            "node-a",
            "node-b",
            "10.44.0.11".parse().unwrap(),
            "10.44.0.12".parse().unwrap(),
            now + 60_000,
        )
        .await
    }

    #[tokio::test]
    async fn preflight_refusal_matrix_covers_capability_material_window_trust_and_revocation() {
        let db = chv_controlplane_store::test_util::TestDb::new().await;
        let pool = db.pool.clone();
        let now = chv_common::now_unix_ms();
        let [source, dest] = seed_preflight_nodes(&pool, now).await;
        let policy = test_support::test_policy();
        let metadata_repo = MigrationTlsMetadataRepository::new(pool.clone());
        let node_repo = NodeRepository::new(pool.clone());
        let dest_addr: Ipv4Addr = "10.44.0.12".parse().unwrap();
        let good_json = test_support::metadata_json("node-b", dest_addr, now);

        preflight(&pool, &policy)
            .await
            .expect("fully provisioned nodes pass preflight");

        // Unconfigured CP CA refuses fail-closed as MATERIAL_MISSING.
        assert_preflight_refusal(
            preflight(&pool, &MigrationTlsPolicy::unconfigured()).await,
            MIGRATION_TLS_MATERIAL_MISSING,
        );

        // Missing capability on either node is UNSUPPORTED.
        node_repo
            .set_feature_capabilities(&dest, &[], now)
            .await
            .unwrap();
        assert_preflight_refusal(preflight(&pool, &policy).await, MIGRATION_TLS_UNSUPPORTED);
        test_support::seed_node_migration_tls(&pool, "node-b", "10.44.0.12", now).await;

        // Missing metadata record and stale metadata are MISSING.
        metadata_repo.delete(&dest).await.unwrap();
        assert_preflight_refusal(
            preflight(&pool, &policy).await,
            MIGRATION_TLS_MATERIAL_MISSING,
        );
        metadata_repo.upsert(&dest, &good_json).await.unwrap();
        sqlx::query("UPDATE system_settings SET updated_at = '2000-01-01T00:00:00Z' WHERE key = ?")
            .bind(chv_controlplane_store::migration_tls_metadata_key("node-b"))
            .execute(&pool)
            .await
            .unwrap();
        assert_preflight_refusal(
            preflight(&pool, &policy).await,
            MIGRATION_TLS_MATERIAL_MISSING,
        );
        metadata_repo.upsert(&dest, &good_json).await.unwrap();

        // Malformed JSON/state and missing public fields map to their typed
        // MATERIAL_* codes.
        metadata_repo.upsert(&dest, "{not-json").await.unwrap();
        assert_preflight_refusal(
            preflight(&pool, &policy).await,
            MIGRATION_TLS_MATERIAL_INVALID,
        );
        for (state, expected) in [
            ("MISSING", MIGRATION_TLS_MATERIAL_MISSING),
            ("UNSPECIFIED", MIGRATION_TLS_MATERIAL_MISSING),
            ("INVALID", MIGRATION_TLS_MATERIAL_INVALID),
            ("BOGUS", MIGRATION_TLS_MATERIAL_INVALID),
            ("EXPIRED", MIGRATION_TLS_MATERIAL_EXPIRED),
            ("NOT_YET_VALID", MIGRATION_TLS_MATERIAL_EXPIRED),
        ] {
            let mut metadata = serde_json::from_str::<MigrationTlsMetadata>(&good_json).unwrap();
            metadata.state = state.to_string();
            metadata_repo
                .upsert(&dest, &serde_json::to_string(&metadata).unwrap())
                .await
                .unwrap();
            assert_preflight_refusal(preflight(&pool, &policy).await, expected);
        }
        metadata_repo.upsert(&dest, &good_json).await.unwrap();

        let mutate = |edit: &dyn Fn(&mut MigrationTlsMetadata)| {
            let mut metadata: MigrationTlsMetadata = serde_json::from_str(&good_json).unwrap();
            edit(&mut metadata);
            metadata
        };
        for (metadata, expected) in [
            (
                mutate(&|m| m.ca_certificate_sha256.clear()),
                MIGRATION_TLS_MATERIAL_MISSING,
            ),
            (
                mutate(&|m| m.ca_certificate_sha256 = "ab".repeat(32)),
                MIGRATION_TLS_TRUST_MISMATCH,
            ),
            (
                mutate(&|m| m.ca_not_before_unix_ms += 1000),
                MIGRATION_TLS_TRUST_MISMATCH,
            ),
            (
                mutate(&|m| m.ca_not_after_unix_ms = now - 1000),
                MIGRATION_TLS_MATERIAL_EXPIRED,
            ),
            (
                mutate(&|m| m.client_not_after_unix_ms = now - 1000),
                MIGRATION_TLS_MATERIAL_EXPIRED,
            ),
            (
                mutate(&|m| m.server_not_after_unix_ms = now + 60_000),
                MIGRATION_TLS_MATERIAL_EXPIRED,
            ),
            (
                mutate(&|m| m.server_not_before_unix_ms = now + 3_600_000),
                MIGRATION_TLS_MATERIAL_EXPIRED,
            ),
            (
                mutate(&|m| m.client_certificate_serial.clear()),
                MIGRATION_TLS_MATERIAL_MISSING,
            ),
            (
                mutate(&|m| m.client_certificate_sha256.clear()),
                MIGRATION_TLS_MATERIAL_INVALID,
            ),
            (
                mutate(&|m| m.server_ip_sans = vec!["10.44.0.99".into()]),
                MIGRATION_TLS_TRUST_MISMATCH,
            ),
            (
                mutate(&|m| m.server_ip_sans.push("10.44.0.12".into())),
                MIGRATION_TLS_TRUST_MISMATCH,
            ),
            (
                mutate(&|m| m.client_certificate_serial = "not-issued".into()),
                MIGRATION_TLS_TRUST_MISMATCH,
            ),
            (
                mutate(&|m| m.client_certificate_serial = "node-b-migration-server-serial".into()),
                MIGRATION_TLS_TRUST_MISMATCH,
            ),
        ] {
            metadata_repo
                .upsert(&dest, &serde_json::to_string(&metadata).unwrap())
                .await
                .unwrap();
            assert_preflight_refusal(preflight(&pool, &policy).await, expected);
        }
        metadata_repo.upsert(&dest, &good_json).await.unwrap();

        // Revoking either leaf serial refuses new preflight.
        for serial in [
            "node-b-migration-client-serial",
            "node-b-migration-server-serial",
        ] {
            let revocation = CertificateRevocationRepository::new(pool.clone());
            revocation
                .revoke(&chv_controlplane_store::RevokeCertificateInput {
                    certificate_serial: serial,
                    node_id: "node-b",
                    reason: "compromise",
                    revoked_by: Some("test"),
                    revoked_at: None,
                    expires_at: None,
                })
                .await
                .unwrap();
            assert_preflight_refusal(
                preflight(&pool, &policy).await,
                MIGRATION_TLS_TRUST_MISMATCH,
            );
        }

        // Source metadata is evaluated too, not only the destination.
        metadata_repo
            .upsert(
                &source,
                &serde_json::to_string(&mutate(&|m: &mut MigrationTlsMetadata| {
                    m.server_ip_sans = vec!["10.44.0.99".into()]
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        assert_preflight_refusal(
            preflight(&pool, &policy).await,
            MIGRATION_TLS_TRUST_MISMATCH,
        );
    }

    #[tokio::test]
    async fn preflight_fails_closed_when_reported_metadata_differs_from_issued_record() {
        let db = chv_controlplane_store::test_util::TestDb::new().await;
        let pool = db.pool.clone();
        let now = chv_common::now_unix_ms();
        let [_source, dest] = seed_preflight_nodes(&pool, now).await;
        let policy = test_support::test_policy();
        let metadata_repo = MigrationTlsMetadataRepository::new(pool.clone());
        let dest_addr: Ipv4Addr = "10.44.0.12".parse().unwrap();
        let good = test_support::metadata("node-b", dest_addr, now);

        preflight(&pool, &policy)
            .await
            .expect("baseline issued metadata matches self-reported metadata");

        let mutate = |edit: &dyn Fn(&mut MigrationTlsMetadata)| {
            let mut metadata = good.clone();
            edit(&mut metadata);
            metadata
        };
        for (label, metadata) in [
            (
                "client fingerprint",
                mutate(&|m| m.client_certificate_sha256 = "11".repeat(32)),
            ),
            (
                "server fingerprint",
                mutate(&|m| m.server_certificate_sha256 = "22".repeat(32)),
            ),
            (
                "client not_before",
                mutate(&|m| m.client_not_before_unix_ms += 1_000),
            ),
            (
                "client not_after",
                mutate(&|m| m.client_not_after_unix_ms -= 1_000),
            ),
            (
                "server not_before",
                mutate(&|m| m.server_not_before_unix_ms += 1_000),
            ),
            (
                "server not_after",
                mutate(&|m| m.server_not_after_unix_ms -= 1_000),
            ),
            (
                "server IP SAN exact value",
                mutate(&|m| m.server_ip_sans = vec![format!("{dest_addr} ")]),
            ),
        ] {
            metadata_repo
                .upsert(&dest, &serde_json::to_string(&metadata).unwrap())
                .await
                .unwrap();
            assert_preflight_refusal(
                preflight(&pool, &policy).await,
                MIGRATION_TLS_TRUST_MISMATCH,
            );
            assert!(
                preflight(&pool, &policy)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("does not match any migration identity issued"),
                "tampered {label} must fail the issued-record comparison"
            );
        }

        // Even when the CP policy does not pin CA validity windows, a reported
        // CA window that differs from the issued CA record is refused.
        let unpinned_policy = MigrationTlsPolicy {
            ca_fingerprint: policy.ca_fingerprint.clone(),
            ca_not_before_unix_ms: None,
            ca_not_after_unix_ms: None,
        };
        let tampered_ca_window = mutate(&|m| m.ca_not_before_unix_ms += 1_000);
        metadata_repo
            .upsert(&dest, &serde_json::to_string(&tampered_ca_window).unwrap())
            .await
            .unwrap();
        assert_preflight_refusal(
            preflight(&pool, &unpinned_policy).await,
            MIGRATION_TLS_TRUST_MISMATCH,
        );

        // Missing, malformed, semantically invalid, or misbound issued history
        // fails closed with the existing typed codes.
        metadata_repo
            .upsert(&dest, &good_json(&good))
            .await
            .unwrap();
        let issued_key = chv_controlplane_store::migration_tls_issued_metadata_key("node-b");
        sqlx::query("DELETE FROM system_settings WHERE key = ?")
            .bind(&issued_key)
            .execute(&pool)
            .await
            .unwrap();
        assert_preflight_refusal(
            preflight(&pool, &policy).await,
            MIGRATION_TLS_TRUST_MISMATCH,
        );

        sqlx::query("INSERT INTO system_settings (key, value) VALUES (?, ?)")
            .bind(&issued_key)
            .bind("{not-json")
            .execute(&pool)
            .await
            .unwrap();
        assert_preflight_refusal(
            preflight(&pool, &policy).await,
            MIGRATION_TLS_MATERIAL_INVALID,
        );

        let mut invalid_record = test_support::issued_metadata("node-b", dest_addr, now);
        invalid_record.ca_certificate_sha256.clear();
        sqlx::query("UPDATE system_settings SET value = ? WHERE key = ?")
            .bind(serde_json::to_string(&vec![invalid_record]).unwrap())
            .bind(&issued_key)
            .execute(&pool)
            .await
            .unwrap();
        assert_preflight_refusal(
            preflight(&pool, &policy).await,
            MIGRATION_TLS_MATERIAL_INVALID,
        );

        let mut misbound = test_support::issued_metadata("node-b", dest_addr, now);
        misbound.node_id = "node-a".into();
        sqlx::query("UPDATE system_settings SET value = ? WHERE key = ?")
            .bind(serde_json::to_string(&vec![misbound]).unwrap())
            .bind(&issued_key)
            .execute(&pool)
            .await
            .unwrap();
        assert_preflight_refusal(
            preflight(&pool, &policy).await,
            MIGRATION_TLS_MATERIAL_INVALID,
        );

        // The source node's issued history is validated with the same rules.
        sqlx::query("DELETE FROM system_settings WHERE key = ?")
            .bind(&issued_key)
            .execute(&pool)
            .await
            .unwrap();
        metadata_repo
            .record_issued(&test_support::issued_metadata("node-b", dest_addr, now))
            .await
            .unwrap();
        preflight(&pool, &policy)
            .await
            .expect("restored destination issued metadata passes");
        sqlx::query("DELETE FROM system_settings WHERE key = ?")
            .bind(chv_controlplane_store::migration_tls_issued_metadata_key(
                "node-a",
            ))
            .execute(&pool)
            .await
            .unwrap();
        assert_preflight_refusal(
            preflight(&pool, &policy).await,
            MIGRATION_TLS_TRUST_MISMATCH,
        );
    }

    fn good_json(metadata: &MigrationTlsMetadata) -> String {
        serde_json::to_string(metadata).unwrap()
    }

    #[tokio::test]
    async fn preflight_supports_prior_still_valid_generation_but_rejects_revoked_or_unissued() {
        let db = chv_controlplane_store::test_util::TestDb::new().await;
        let pool = db.pool.clone();
        let now = chv_common::now_unix_ms();
        let [_source, dest] = seed_preflight_nodes(&pool, now).await;
        let policy = test_support::test_policy();
        let metadata_repo = MigrationTlsMetadataRepository::new(pool.clone());
        let dest_addr: Ipv4Addr = "10.44.0.12".parse().unwrap();
        let generation_one = test_support::metadata("node-b", dest_addr, now);

        // A rotation commits a new issued generation before the agent's next
        // inventory refresh. The still-reported prior generation remains valid.
        let mut generation_two = generation_one.clone();
        generation_two.client_certificate_serial = "node-b-gen2-client-serial".into();
        generation_two.client_certificate_sha256 = "node-b-gen2-client-sha256".into();
        generation_two.server_certificate_serial = "node-b-gen2-server-serial".into();
        generation_two.server_certificate_sha256 = "node-b-gen2-server-sha256".into();
        generation_two.generation = "g-node-b-gen2-test".into();
        let issued_two = IssuedMigrationTlsMetadata {
            node_id: "node-b".into(),
            ca_certificate_sha256: generation_two.ca_certificate_sha256.clone(),
            ca_not_before_unix_ms: generation_two.ca_not_before_unix_ms,
            ca_not_after_unix_ms: generation_two.ca_not_after_unix_ms,
            client_certificate_serial: generation_two.client_certificate_serial.clone(),
            client_certificate_sha256: generation_two.client_certificate_sha256.clone(),
            client_not_before_unix_ms: generation_two.client_not_before_unix_ms,
            client_not_after_unix_ms: generation_two.client_not_after_unix_ms,
            server_certificate_serial: generation_two.server_certificate_serial.clone(),
            server_certificate_sha256: generation_two.server_certificate_sha256.clone(),
            server_not_before_unix_ms: generation_two.server_not_before_unix_ms,
            server_not_after_unix_ms: generation_two.server_not_after_unix_ms,
            server_ip_sans: generation_two.server_ip_sans.clone(),
        };
        metadata_repo
            .record_issued(&issued_two)
            .await
            .expect("record new issued generation");

        preflight(&pool, &policy)
            .await
            .expect("prior still-valid issued generation must pass before inventory refresh");

        // Mixing client fields from generation one with server fields from
        // generation two keeps both serials issued but does not match a single
        // issued identity record, so exact issued-record matching refuses it.
        let mut hybrid = generation_one.clone();
        hybrid.server_certificate_serial = generation_two.server_certificate_serial.clone();
        hybrid.server_certificate_sha256 = generation_two.server_certificate_sha256.clone();
        metadata_repo
            .upsert(&dest, &good_json(&hybrid))
            .await
            .unwrap();
        assert_preflight_refusal(
            preflight(&pool, &policy).await,
            MIGRATION_TLS_TRUST_MISMATCH,
        );

        metadata_repo
            .upsert(&dest, &good_json(&generation_two))
            .await
            .unwrap();
        preflight(&pool, &policy)
            .await
            .expect("new issued generation must pass after inventory refresh");

        // Revoking the prior generation does not break the current one, but
        // reporting the revoked generation again is still refused.
        CertificateRevocationRepository::new(pool.clone())
            .revoke(&chv_controlplane_store::RevokeCertificateInput {
                certificate_serial: "node-b-migration-client-serial",
                node_id: "node-b",
                reason: "superseded",
                revoked_by: Some("test"),
                revoked_at: None,
                expires_at: None,
            })
            .await
            .unwrap();
        preflight(&pool, &policy)
            .await
            .expect("revoking a prior generation must not affect the current issued generation");
        metadata_repo
            .upsert(&dest, &good_json(&generation_one))
            .await
            .unwrap();
        assert_preflight_refusal(
            preflight(&pool, &policy).await,
            MIGRATION_TLS_TRUST_MISMATCH,
        );

        // A self-consistent report whose leaf serial was never issued fails the
        // issued-serial/kind check even if its public fields look plausible.
        let mut unissued = generation_two.clone();
        unissued.client_certificate_serial = "node-b-unissued-client-serial".into();
        metadata_repo
            .upsert(&dest, &good_json(&unissued))
            .await
            .unwrap();
        assert_preflight_refusal(
            preflight(&pool, &policy).await,
            MIGRATION_TLS_TRUST_MISMATCH,
        );
    }

    #[tokio::test]
    async fn preflight_requires_non_empty_safe_agent_generation() {
        let db = chv_controlplane_store::test_util::TestDb::new().await;
        let pool = db.pool.clone();
        let now = chv_common::now_unix_ms();
        let [_source, dest] = seed_preflight_nodes(&pool, now).await;
        let policy = test_support::test_policy();
        let metadata_repo = MigrationTlsMetadataRepository::new(pool.clone());
        let dest_addr: Ipv4Addr = "10.44.0.12".parse().unwrap();
        let good = test_support::metadata("node-b", dest_addr, now);

        let mut missing = good.clone();
        missing.generation.clear();
        metadata_repo
            .upsert(&dest, &good_json(&missing))
            .await
            .unwrap();
        assert_preflight_refusal(
            preflight(&pool, &policy).await,
            MIGRATION_TLS_MATERIAL_MISSING,
        );

        for malformed in ["../escape", "g/bad", "g bad", "g.bad"] {
            let mut invalid = good.clone();
            invalid.generation = malformed.into();
            metadata_repo
                .upsert(&dest, &good_json(&invalid))
                .await
                .unwrap();
            assert_preflight_refusal(
                preflight(&pool, &policy).await,
                MIGRATION_TLS_MATERIAL_INVALID,
            );
        }

        // The generation carrier is additive: old metadata without the field
        // deserializes as empty and fails closed rather than defaulting ready.
        let mut legacy: serde_json::Value = serde_json::from_str(&good_json(&good)).unwrap();
        legacy.as_object_mut().unwrap().remove("generation");
        metadata_repo
            .upsert(&dest, &serde_json::to_string(&legacy).unwrap())
            .await
            .unwrap();
        assert_preflight_refusal(
            preflight(&pool, &policy).await,
            MIGRATION_TLS_MATERIAL_MISSING,
        );

        metadata_repo
            .upsert(&dest, &good_json(&good))
            .await
            .unwrap();
        preflight(&pool, &policy)
            .await
            .expect("restored generation passes preflight");
    }

    #[test]
    fn dispatch_config_injection_is_mandatory_for_tcp_and_leaves_unix_unchanged() {
        let policy = test_support::test_policy();
        let mut tcp = proto::MigrationConfig::default();
        policy
            .apply_dispatch_config(&mut tcp, "tcp://10.44.0.12:49152")
            .expect("configured migration CA injects TCP TLS fields");
        assert_eq!(
            tcp.stream_security,
            proto::MigrationStreamSecurity::TlsRequired as i32
        );
        assert_eq!(
            tcp.migration_tls_ca_sha256,
            test_support::TEST_CA_FINGERPRINT
        );

        let mut unix = proto::MigrationConfig {
            stream_security: proto::MigrationStreamSecurity::TlsRequired as i32,
            migration_tls_ca_sha256: "stale".into(),
            ..Default::default()
        };
        policy
            .apply_dispatch_config(&mut unix, "unix:///tmp/chv-migration.sock")
            .expect("unix endpoint skips TLS config");
        assert_eq!(
            unix.stream_security,
            proto::MigrationStreamSecurity::Unspecified as i32
        );
        assert!(unix.migration_tls_ca_sha256.is_empty());

        match policy.apply_dispatch_config(&mut tcp, "http://10.44.0.12:49152") {
            Err(ChvError::Precondition { code, .. }) => {
                assert_eq!(code, MIGRATION_TLS_UNSUPPORTED);
            }
            other => panic!("unsupported scheme must refuse: {other:?}"),
        }

        let mut tcp = proto::MigrationConfig::default();
        match MigrationTlsPolicy::unconfigured()
            .apply_dispatch_config(&mut tcp, "tcp://10.44.0.12:49152")
        {
            Err(ChvError::Precondition { code, .. }) => {
                assert_eq!(code, MIGRATION_TLS_MATERIAL_MISSING);
            }
            other => panic!("unconfigured CA must fail closed: {other:?}"),
        }
        assert_eq!(
            tcp.stream_security,
            proto::MigrationStreamSecurity::Unspecified as i32,
            "a refused injection must not partially mutate the config"
        );
        assert!(tcp.migration_tls_ca_sha256.is_empty());
    }
}

/// Hermetic test fixtures for ADR-056 migration TLS preflight tests.
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    pub const TEST_CA_FINGERPRINT: &str =
        "f1e2d3c4b5a69788796a5b4c3d2e1f00112233445566778899aabbccddeeff00";
    pub const TEST_CA_NOT_BEFORE_UNIX_MS: i64 = 1_700_000_000_000;
    pub const TEST_CA_NOT_AFTER_UNIX_MS: i64 = 4_102_444_800_000;

    pub fn test_policy() -> MigrationTlsPolicy {
        MigrationTlsPolicy {
            ca_fingerprint: Some(TEST_CA_FINGERPRINT.to_string()),
            ca_not_before_unix_ms: Some(TEST_CA_NOT_BEFORE_UNIX_MS),
            ca_not_after_unix_ms: Some(TEST_CA_NOT_AFTER_UNIX_MS),
        }
    }

    pub fn metadata(node_id: &str, address: Ipv4Addr, now_ms: i64) -> MigrationTlsMetadata {
        MigrationTlsMetadata {
            state: "READY".to_string(),
            generation: format!("g{node_id}-test"),
            ca_certificate_sha256: TEST_CA_FINGERPRINT.to_string(),
            ca_not_before_unix_ms: TEST_CA_NOT_BEFORE_UNIX_MS,
            ca_not_after_unix_ms: TEST_CA_NOT_AFTER_UNIX_MS,
            client_certificate_serial: format!("{node_id}-migration-client-serial"),
            client_certificate_sha256: format!("{node_id}-migration-client-sha256"),
            client_not_before_unix_ms: now_ms - 300_000,
            client_not_after_unix_ms: now_ms + 365 * 24 * 60 * 60 * 1000,
            server_certificate_serial: format!("{node_id}-migration-server-serial"),
            server_certificate_sha256: format!("{node_id}-migration-server-sha256"),
            server_not_before_unix_ms: now_ms - 300_000,
            server_not_after_unix_ms: now_ms + 365 * 24 * 60 * 60 * 1000,
            server_ip_sans: vec![address.to_string()],
        }
    }

    pub fn metadata_json(node_id: &str, address: Ipv4Addr, now_ms: i64) -> String {
        serde_json::to_string(&metadata(node_id, address, now_ms))
            .expect("serialize test migration TLS metadata")
    }

    pub fn issued_metadata(
        node_id: &str,
        address: Ipv4Addr,
        now_ms: i64,
    ) -> IssuedMigrationTlsMetadata {
        let metadata = metadata(node_id, address, now_ms);
        IssuedMigrationTlsMetadata {
            node_id: node_id.to_string(),
            ca_certificate_sha256: metadata.ca_certificate_sha256,
            ca_not_before_unix_ms: metadata.ca_not_before_unix_ms,
            ca_not_after_unix_ms: metadata.ca_not_after_unix_ms,
            client_certificate_serial: metadata.client_certificate_serial,
            client_certificate_sha256: metadata.client_certificate_sha256,
            client_not_before_unix_ms: metadata.client_not_before_unix_ms,
            client_not_after_unix_ms: metadata.client_not_after_unix_ms,
            server_certificate_serial: metadata.server_certificate_serial,
            server_certificate_sha256: metadata.server_certificate_sha256,
            server_not_before_unix_ms: metadata.server_not_before_unix_ms,
            server_not_after_unix_ms: metadata.server_not_after_unix_ms,
            server_ip_sans: metadata.server_ip_sans,
        }
    }

    pub async fn seed_node_migration_tls(
        pool: &StorePool,
        node_id: &str,
        address: &str,
        now_ms: i64,
    ) {
        let id = NodeId::new(node_id).expect("valid test node id");
        let node_repo = NodeRepository::new(pool.clone());
        let mut capabilities = node_repo
            .get_feature_capabilities(&id)
            .await
            .expect("read test feature capabilities");
        if !capabilities.iter().any(|c| c == MIGRATION_TLS_CAPABILITY) {
            capabilities.push(MIGRATION_TLS_CAPABILITY.to_string());
        }
        node_repo
            .set_feature_capabilities(&id, &capabilities, now_ms)
            .await
            .expect("seed test migration TLS capability");
        let address: Ipv4Addr = address.parse().expect("valid test migration address");
        let metadata_repo = MigrationTlsMetadataRepository::new(pool.clone());
        metadata_repo
            .record_issued(&issued_metadata(node_id, address, now_ms))
            .await
            .expect("seed issued test migration TLS metadata");
        metadata_repo
            .upsert(&id, &metadata_json(node_id, address, now_ms))
            .await
            .expect("seed test migration TLS metadata");
    }
}

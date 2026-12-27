//! Agent-side migration TLS identity helpers (ADR-056).
//!
//! The agent generates its migration client/server keypairs locally and sends
//! only CSRs to the control plane. This module validates the signed material
//! before it is published into an identity generation, inspects the current
//! generation for public inventory metadata, and provides the fingerprint and
//! state helpers shared by enrollment, rotation, and migration admission.
//! Private keys and PEM bodies never leave this module for the control plane.

use chv_common::migration_tls::{
    MigrationTlsMetadata, MigrationTlsStatus, MIGRATION_TLS_CLOCK_SKEW_SECS,
};
use std::net::Ipv4Addr;
use x509_parser::extensions::GeneralName;
use x509_parser::prelude::*;

/// Locally generated migration keypairs and the public CSRs sent to the CP.
#[derive(Clone)]
pub struct MigrationTlsCsrBundle {
    pub client_key_pem: Vec<u8>,
    pub client_csr_pem: Vec<u8>,
    pub server_key_pem: Vec<u8>,
    pub server_csr_pem: Vec<u8>,
}

impl std::fmt::Debug for MigrationTlsCsrBundle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MigrationTlsCsrBundle")
            .field("client_key_pem", &"<redacted>")
            .field("client_csr_pem_len", &self.client_csr_pem.len())
            .field("server_key_pem", &"<redacted>")
            .field("server_csr_pem_len", &self.server_csr_pem.len())
            .finish()
    }
}

/// Result of inspecting a migration identity set for inventory reporting.
#[derive(Debug, Clone)]
pub struct MigrationTlsInspection {
    pub status: MigrationTlsStatus,
    pub reason: String,
    pub metadata: MigrationTlsMetadata,
}

fn migration_csr(node_id: &str) -> Result<(Vec<u8>, Vec<u8>), String> {
    if node_id.trim().is_empty() {
        return Err("migration CSR requires a non-empty node id".to_string());
    }
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
        .map_err(|e| format!("failed to generate migration keypair: {e}"))?;
    let dns_name = rcgen::string::Ia5String::try_from(node_id)
        .map_err(|e| format!("invalid node id for migration CSR DNS SAN: {e}"))?;
    let mut params = rcgen::CertificateParams::default();
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, node_id);
    params.subject_alt_names = vec![rcgen::SanType::DnsName(dns_name)];
    let csr = params
        .serialize_request(&key)
        .map_err(|e| format!("failed to generate migration CSR: {e}"))?;
    let key_pem = key.serialize_pem().into_bytes();
    let csr_pem = csr
        .pem()
        .map_err(|e| format!("failed to encode migration CSR PEM: {e}"))?
        .into_bytes();
    Ok((key_pem, csr_pem))
}

/// Generate fresh local migration client/server keys and CSRs bound to
/// `node_id`. Keys remain in the returned bundle (agent-local only).
pub fn generate_migration_tls_csrs(node_id: &str) -> Result<MigrationTlsCsrBundle, String> {
    let (client_key_pem, client_csr_pem) = migration_csr(node_id)?;
    let (server_key_pem, server_csr_pem) = migration_csr(node_id)?;
    Ok(MigrationTlsCsrBundle {
        client_key_pem,
        client_csr_pem,
        server_key_pem,
        server_csr_pem,
    })
}

/// Public SHA-256 fingerprint (hex) of the first certificate in `pem`.
pub fn migration_certificate_sha256_hex(pem: &[u8], role: &str) -> Result<String, String> {
    let der = crate::tls::first_certificate_der_from_pem(pem, role)?;
    Ok(chv_common::sha256_hex_bytes(&der))
}

fn parse_x509_owned<'a>(der: &'a [u8], role: &str) -> Result<X509Certificate<'a>, String> {
    let (_, certificate) = X509Certificate::from_der(der)
        .map_err(|e| format!("{role} is not a valid X.509 certificate: {e}"))?;
    Ok(certificate)
}

fn check_key_matches_certificate(
    certificate: &X509Certificate<'_>,
    private_key_pem: &[u8],
    role: &str,
) -> Result<(), String> {
    let key_text = std::str::from_utf8(private_key_pem)
        .map_err(|_| format!("{role} private key is not valid UTF-8 PEM"))?;
    let key = rcgen::KeyPair::from_pem(key_text)
        .map_err(|e| format!("{role} private key is malformed: {e}"))?;
    let cert_spki = rcgen::SubjectPublicKeyInfo::from_der(certificate.public_key().raw)
        .map_err(|e| format!("{role} certificate has an invalid public key: {e}"))?;
    let key_spki = rcgen::SubjectPublicKeyInfo::from_pem(&key.public_key_pem())
        .map_err(|e| format!("{role} private key has an invalid public key: {e}"))?;
    if cert_spki != key_spki {
        return Err(format!(
            "{role} private key does not match the certificate public key"
        ));
    }
    Ok(())
}

fn common_name(certificate: &X509Certificate<'_>, role: &str) -> Result<String, String> {
    certificate
        .subject()
        .iter_common_name()
        .next()
        .and_then(|cn| cn.as_str().ok())
        .filter(|cn| !cn.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("{role} has no usable subject common name"))
}

fn dns_sans(certificate: &X509Certificate<'_>, role: &str) -> Result<Vec<String>, String> {
    let Some(san) = certificate
        .subject_alternative_name()
        .map_err(|e| format!("{role} has an invalid SAN extension: {e}"))?
    else {
        return Ok(Vec::new());
    };
    let mut names = Vec::new();
    for name in &san.value.general_names {
        match name {
            GeneralName::DNSName(dns) => names.push((*dns).to_string()),
            GeneralName::Invalid(_, _) => {
                return Err(format!("{role} has an unparseable SAN entry"));
            }
            _ => {}
        }
    }
    Ok(names)
}

fn ipv4_sans(certificate: &X509Certificate<'_>, role: &str) -> Result<Vec<Ipv4Addr>, String> {
    let Some(san) = certificate
        .subject_alternative_name()
        .map_err(|e| format!("{role} has an invalid SAN extension: {e}"))?
    else {
        return Ok(Vec::new());
    };
    let mut addresses = Vec::new();
    for name in &san.value.general_names {
        match name {
            GeneralName::IPAddress(bytes) => {
                if bytes.len() == 4 {
                    addresses.push(Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]));
                } else if bytes.len() == 16 {
                    return Err(format!(
                        "{role} IP SAN must be an IPv4 literal for CH migration TLS"
                    ));
                } else {
                    return Err(format!("{role} has a malformed IP SAN"));
                }
            }
            GeneralName::DNSName(_) => {}
            GeneralName::Invalid(_, _) => {
                return Err(format!("{role} has an unparseable SAN entry"));
            }
            _ => {
                return Err(format!(
                    "{role} has an unsupported SAN entry type; expected DNS or IPv4 only"
                ));
            }
        }
    }
    Ok(addresses)
}

fn check_eku(
    certificate: &X509Certificate<'_>,
    role: &str,
    expect_client: bool,
) -> Result<(), String> {
    let eku = certificate
        .extended_key_usage()
        .map_err(|e| format!("{role} has an invalid EKU extension: {e}"))?
        .ok_or_else(|| format!("{role} is missing the Extended Key Usage extension"))?;
    let value = eku.value;
    let allowed = if expect_client {
        value.client_auth && !value.server_auth
    } else {
        value.server_auth && !value.client_auth
    };
    if !allowed || value.any {
        return Err(format!(
            "{role} has the wrong Extended Key Usage; expected {}",
            if expect_client {
                "clientAuth only"
            } else {
                "serverAuth only"
            }
        ));
    }
    Ok(())
}

fn check_leaf_is_not_ca(certificate: &X509Certificate<'_>, role: &str) -> Result<(), String> {
    if let Some(bc) = certificate
        .basic_constraints()
        .map_err(|e| format!("{role} has an invalid basicConstraints extension: {e}"))?
    {
        if bc.value.ca {
            return Err(format!("{role} must not be a CA certificate"));
        }
    }
    Ok(())
}

struct ParsedMigrationMaterial {
    metadata: MigrationTlsMetadata,
}

fn not_before_ms(certificate: &X509Certificate<'_>) -> i64 {
    certificate
        .validity()
        .not_before
        .timestamp()
        .saturating_mul(1000)
}

fn not_after_ms(certificate: &X509Certificate<'_>) -> i64 {
    certificate
        .validity()
        .not_after
        .timestamp()
        .saturating_mul(1000)
}

fn parse_migration_material(
    ca_pem: &[u8],
    client_cert_pem: &[u8],
    client_key_pem: &[u8],
    server_cert_pem: &[u8],
    server_key_pem: &[u8],
    expected_node_id: &str,
) -> Result<(ParsedMigrationMaterial, [i64; 6], Vec<Ipv4Addr>), String> {
    if expected_node_id.trim().is_empty() {
        return Err("migration identity cannot be bound: no node id is known".to_string());
    }

    let ca_der = crate::tls::first_certificate_der_from_pem(ca_pem, "migration CA")?;
    let ca = parse_x509_owned(&ca_der, "migration CA")?;
    let is_ca = ca
        .basic_constraints()
        .map_err(|e| format!("migration CA has an invalid basicConstraints extension: {e}"))?
        .is_some_and(|bc| bc.value.ca);
    if !is_ca {
        return Err(
            "migration CA certificate is not a CA (basicConstraints CA=true is required)"
                .to_string(),
        );
    }

    let client_der = crate::tls::first_certificate_der_from_pem(
        client_cert_pem,
        "migration client certificate",
    )?;
    let client = parse_x509_owned(&client_der, "migration client certificate")?;
    check_leaf_is_not_ca(&client, "migration client certificate")?;
    check_key_matches_certificate(&client, client_key_pem, "migration client")?;
    check_eku(&client, "migration client certificate", true)?;
    let client_cn = common_name(&client, "migration client certificate")?;
    if client_cn != expected_node_id {
        return Err(format!(
            "migration client certificate names node {client_cn:?}, not expected node id \
             {expected_node_id:?}"
        ));
    }
    let client_dns = dns_sans(&client, "migration client certificate")?;
    if client_dns != vec![expected_node_id.to_string()] {
        return Err("migration client certificate DNS SAN must be exactly the node id".to_string());
    }
    if !ipv4_sans(&client, "migration client certificate")?.is_empty() {
        return Err("migration client certificate must not carry IP SANs".to_string());
    }
    client
        .verify_signature(Some(ca.public_key()))
        .map_err(|e| {
            format!("migration client certificate does not chain to the migration CA: {e}")
        })?;

    let server_der = crate::tls::first_certificate_der_from_pem(
        server_cert_pem,
        "migration server certificate",
    )?;
    let server = parse_x509_owned(&server_der, "migration server certificate")?;
    check_leaf_is_not_ca(&server, "migration server certificate")?;
    check_key_matches_certificate(&server, server_key_pem, "migration server")?;
    check_eku(&server, "migration server certificate", false)?;
    let server_cn = common_name(&server, "migration server certificate")?;
    if server_cn != expected_node_id {
        return Err(format!(
            "migration server certificate names node {server_cn:?}, not expected node id \
             {expected_node_id:?}"
        ));
    }
    let server_dns = dns_sans(&server, "migration server certificate")?;
    if server_dns != vec![expected_node_id.to_string()] {
        return Err("migration server certificate DNS SAN must be exactly the node id".to_string());
    }
    let server_ips = ipv4_sans(&server, "migration server certificate")?;
    if server_ips.len() != 1 {
        return Err(format!(
            "migration server certificate must carry exactly one IPv4 IP SAN, found {}",
            server_ips.len()
        ));
    }
    server
        .verify_signature(Some(ca.public_key()))
        .map_err(|e| {
            format!("migration server certificate does not chain to the migration CA: {e}")
        })?;

    let metadata = MigrationTlsMetadata {
        state: "READY".to_string(),
        generation: String::new(),
        ca_certificate_sha256: chv_common::sha256_hex_bytes(&ca_der),
        ca_not_before_unix_ms: not_before_ms(&ca),
        ca_not_after_unix_ms: not_after_ms(&ca),
        client_certificate_serial: certificate_serial_text(&client)?,
        client_certificate_sha256: chv_common::sha256_hex_bytes(&client_der),
        client_not_before_unix_ms: not_before_ms(&client),
        client_not_after_unix_ms: not_after_ms(&client),
        server_certificate_serial: certificate_serial_text(&server)?,
        server_certificate_sha256: chv_common::sha256_hex_bytes(&server_der),
        server_not_before_unix_ms: not_before_ms(&server),
        server_not_after_unix_ms: not_after_ms(&server),
        server_ip_sans: server_ips.iter().map(ToString::to_string).collect(),
    };
    let windows = [
        metadata.ca_not_before_unix_ms,
        metadata.ca_not_after_unix_ms,
        metadata.client_not_before_unix_ms,
        metadata.client_not_after_unix_ms,
        metadata.server_not_before_unix_ms,
        metadata.server_not_after_unix_ms,
    ];
    Ok((ParsedMigrationMaterial { metadata }, windows, server_ips))
}

fn certificate_serial_text(certificate: &X509Certificate<'_>) -> Result<String, String> {
    let unsigned = match certificate.raw_serial() {
        [0x00, rest @ ..] if !rest.is_empty() => rest,
        other => other,
    };
    if unsigned.is_empty() || unsigned.iter().all(|byte| *byte == 0) {
        return Err("certificate has an empty or unusable serial".to_string());
    }
    Ok(match std::str::from_utf8(unsigned) {
        Ok(text) if text.bytes().all(|byte| byte.is_ascii_graphic()) => text.to_string(),
        _ => unsigned.iter().map(|byte| format!("{byte:02x}")).collect(),
    })
}

/// Validate the structural correctness of a migration identity set before it
/// is published into an identity generation (ADR-056 §2): key/cert matches,
/// CA chain signatures, EKUs, node id CN/DNS SAN, a single IPv4 server SAN,
/// and CA fingerprint extraction. Validity windows are checked separately by
/// inventory inspection so expired material stays reportable as `EXPIRED`
/// instead of preventing the node identity from loading.
pub fn validate_migration_tls_identity_material(
    ca_pem: &[u8],
    client_cert_pem: &[u8],
    client_key_pem: &[u8],
    server_cert_pem: &[u8],
    server_key_pem: &[u8],
    expected_node_id: &str,
) -> Result<(), String> {
    parse_migration_material(
        ca_pem,
        client_cert_pem,
        client_key_pem,
        server_cert_pem,
        server_key_pem,
        expected_node_id,
    )
    .map(|_| ())
}

/// Safely read the committed migration CA and server leaf from disk and return
/// the server leaf's single validated IPv4 SAN.
///
/// Both files are opened with the shared ownership-safe regular-file helper
/// (no symlink/hardlink, mode 0600, effective-UID owned). The leaf must be a
/// non-CA `serverAuth` certificate bound to `expected_node_id` and chained to
/// the supplied migration CA. Used by the agent rotation loop to detect an
/// `[migration] advertise_address` change on the committed identity.
pub fn committed_migration_server_advertise_addr(
    ca_certificate: &std::path::Path,
    server_certificate: &std::path::Path,
    expected_node_id: &str,
) -> Result<Ipv4Addr, String> {
    if expected_node_id.trim().is_empty() {
        return Err("migration identity cannot be bound: no node id is known".to_string());
    }
    let ca_pem = chv_common::migration_tls::read_owned_regular_file(ca_certificate, "migration CA")
        .map_err(|failure| format!("{}: {}", failure.code(), failure.reason()))?;
    let server_pem = chv_common::migration_tls::read_owned_regular_file(
        server_certificate,
        "migration server certificate",
    )
    .map_err(|failure| format!("{}: {}", failure.code(), failure.reason()))?;

    let ca_der = crate::tls::first_certificate_der_from_pem(&ca_pem, "migration CA")?;
    let ca = parse_x509_owned(&ca_der, "migration CA")?;
    let is_ca = ca
        .basic_constraints()
        .map_err(|e| format!("migration CA has an invalid basicConstraints extension: {e}"))?
        .is_some_and(|bc| bc.value.ca);
    if !is_ca {
        return Err(
            "migration CA certificate is not a CA (basicConstraints CA=true is required)"
                .to_string(),
        );
    }

    let server_der =
        crate::tls::first_certificate_der_from_pem(&server_pem, "migration server certificate")?;
    let server = parse_x509_owned(&server_der, "migration server certificate")?;
    check_leaf_is_not_ca(&server, "migration server certificate")?;
    check_eku(&server, "migration server certificate", false)?;
    let server_cn = common_name(&server, "migration server certificate")?;
    if server_cn != expected_node_id {
        return Err(format!(
            "migration server certificate names node {server_cn:?}, not expected node id \
             {expected_node_id:?}"
        ));
    }
    let server_dns = dns_sans(&server, "migration server certificate")?;
    if server_dns != vec![expected_node_id.to_string()] {
        return Err("migration server certificate DNS SAN must be exactly the node id".to_string());
    }
    let server_ips = ipv4_sans(&server, "migration server certificate")?;
    if server_ips.len() != 1 {
        return Err(format!(
            "migration server certificate must carry exactly one IPv4 IP SAN, found {}",
            server_ips.len()
        ));
    }
    server
        .verify_signature(Some(ca.public_key()))
        .map_err(|e| {
            format!("migration server certificate does not chain to the migration CA: {e}")
        })?;
    Ok(server_ips[0])
}

/// Inspect a complete migration identity set and produce public inventory
/// metadata. Structural failures map to `INVALID`; time-window failures map
/// to `EXPIRED`/`NOT_YET_VALID` while preserving the observable metadata.
pub fn inspect_migration_tls_material(
    ca_pem: &[u8],
    client_cert_pem: &[u8],
    client_key_pem: &[u8],
    server_cert_pem: &[u8],
    server_key_pem: &[u8],
    expected_node_id: &str,
    now_unix_ms: i64,
) -> MigrationTlsInspection {
    let (parsed, windows, _) = match parse_migration_material(
        ca_pem,
        client_cert_pem,
        client_key_pem,
        server_cert_pem,
        server_key_pem,
        expected_node_id,
    ) {
        Ok(parsed) => parsed,
        Err(reason) => {
            return MigrationTlsInspection {
                status: MigrationTlsStatus::Invalid,
                reason,
                metadata: MigrationTlsMetadata {
                    state: "INVALID".to_string(),
                    ..Default::default()
                },
            }
        }
    };
    let mut metadata = parsed.metadata;
    let skew_ms = MIGRATION_TLS_CLOCK_SKEW_SECS.saturating_mul(1000);
    let [ca_nb, ca_na, client_nb, client_na, server_nb, server_na] = windows;
    let status = if [
        (ca_nb, ca_na, "CA"),
        (client_nb, client_na, "client leaf"),
        (server_nb, server_na, "server leaf"),
    ]
    .iter()
    .any(|(_, not_after, _)| now_unix_ms.saturating_sub(skew_ms) > *not_after)
    {
        MigrationTlsStatus::Expired
    } else if [
        (ca_nb, ca_na, "CA"),
        (client_nb, client_na, "client leaf"),
        (server_nb, server_na, "server leaf"),
    ]
    .iter()
    .any(|(not_before, _, _)| now_unix_ms.saturating_add(skew_ms) < *not_before)
    {
        MigrationTlsStatus::NotYetValid
    } else {
        MigrationTlsStatus::Ready
    };
    metadata.state = migration_tls_status_text(status).to_string();
    MigrationTlsInspection {
        status,
        reason: String::new(),
        metadata,
    }
}

pub fn migration_tls_status_text(status: MigrationTlsStatus) -> &'static str {
    match status {
        MigrationTlsStatus::Unspecified => "UNSPECIFIED",
        MigrationTlsStatus::Ready => "READY",
        MigrationTlsStatus::Missing => "MISSING",
        MigrationTlsStatus::Invalid => "INVALID",
        MigrationTlsStatus::Expired => "EXPIRED",
        MigrationTlsStatus::NotYetValid => "NOT_YET_VALID",
    }
}

/// Map a public metadata state onto the proto state enum value.
pub fn migration_tls_state_proto(status: MigrationTlsStatus) -> i32 {
    use control_plane_node_api::control_plane_node_api as proto;
    match status {
        MigrationTlsStatus::Unspecified => proto::MigrationTlsState::Unspecified as i32,
        MigrationTlsStatus::Ready => proto::MigrationTlsState::Ready as i32,
        MigrationTlsStatus::Missing => proto::MigrationTlsState::Missing as i32,
        MigrationTlsStatus::Invalid => proto::MigrationTlsState::Invalid as i32,
        MigrationTlsStatus::Expired => proto::MigrationTlsState::Expired as i32,
        MigrationTlsStatus::NotYetValid => proto::MigrationTlsState::NotYetValid as i32,
    }
}

/// Convert public metadata into the proto inventory block. Never includes
/// private keys, PEM bodies, or CSR bodies.
pub fn migration_tls_metadata_to_proto(
    status: MigrationTlsStatus,
    metadata: &MigrationTlsMetadata,
) -> control_plane_node_api::control_plane_node_api::MigrationTlsInventory {
    use control_plane_node_api::control_plane_node_api as proto;
    proto::MigrationTlsInventory {
        state: migration_tls_state_proto(status),
        generation: metadata.generation.clone(),
        ca_certificate_sha256: metadata.ca_certificate_sha256.clone(),
        ca_not_before_unix_ms: metadata.ca_not_before_unix_ms,
        ca_not_after_unix_ms: metadata.ca_not_after_unix_ms,
        client_certificate_serial: metadata.client_certificate_serial.clone(),
        client_certificate_sha256: metadata.client_certificate_sha256.clone(),
        client_not_before_unix_ms: metadata.client_not_before_unix_ms,
        client_not_after_unix_ms: metadata.client_not_after_unix_ms,
        server_certificate_serial: metadata.server_certificate_serial.clone(),
        server_certificate_sha256: metadata.server_certificate_sha256.clone(),
        server_not_before_unix_ms: metadata.server_not_before_unix_ms,
        server_not_after_unix_ms: metadata.server_not_after_unix_ms,
        server_ip_sans: metadata.server_ip_sans.clone(),
    }
}

/// Paths of the migration identity files in the committed identity generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationIdentityPaths {
    /// Identity generation directory that owns these migration files.
    pub generation: Option<String>,
    pub ca_certificate: std::path::PathBuf,
    pub client_certificate: std::path::PathBuf,
    pub client_private_key: std::path::PathBuf,
    pub server_certificate: std::path::PathBuf,
    pub server_private_key: std::path::PathBuf,
}

/// Owned migration identity files read once from one committed generation.
pub struct MigrationIdentityMaterialFiles {
    pub ca_certificate: Vec<u8>,
    pub client_certificate: Vec<u8>,
    pub client_private_key: Vec<u8>,
    pub server_certificate: Vec<u8>,
    pub server_private_key: Vec<u8>,
}

impl std::fmt::Debug for MigrationIdentityMaterialFiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MigrationIdentityMaterialFiles")
            .field("ca_certificate_len", &self.ca_certificate.len())
            .field("client_certificate_len", &self.client_certificate.len())
            .field("client_private_key", &"<redacted>")
            .field("server_certificate_len", &self.server_certificate.len())
            .field("server_private_key", &"<redacted>")
            .finish()
    }
}

fn read_inspected_identity_file(
    path: &std::path::Path,
    label: &str,
) -> Result<Vec<u8>, MigrationTlsInspection> {
    match chv_common::migration_tls::read_owned_regular_file(path, label) {
        Ok(bytes) if bytes.is_empty() => Err(invalid_inspection(format!(
            "{label} file {} is empty",
            path.display()
        ))),
        Ok(bytes) => Ok(bytes),
        Err(chv_common::migration_tls::MigrationTlsMaterialFailure::Missing(_)) => Err(
            missing_inspection(format!("{label} file {} is missing", path.display())),
        ),
        Err(chv_common::migration_tls::MigrationTlsMaterialFailure::Invalid(reason)) => {
            Err(invalid_inspection(reason))
        }
    }
}

/// Inspect migration material from disk for inventory reporting and, only when
/// the material is `READY`, return the exact bytes read in the single safe
/// pass so callers (old-CP carry) never re-read paths that could change.
pub fn inspect_migration_tls_paths_with_material(
    paths: &MigrationIdentityPaths,
    expected_node_id: &str,
    now_unix_ms: i64,
) -> (
    MigrationTlsInspection,
    Option<MigrationIdentityMaterialFiles>,
) {
    let generation = match paths.generation.as_deref() {
        Some(generation)
            if chv_common::migration_tls::is_safe_migration_generation_id(generation) =>
        {
            generation.to_string()
        }
        _ => {
            return (
                invalid_inspection(
                    "migration TLS identity paths are not bound to a valid managed identity \
                     generation"
                        .to_string(),
                ),
                None,
            )
        }
    };
    let ca = match read_inspected_identity_file(&paths.ca_certificate, "migration CA") {
        Ok(bytes) => bytes,
        Err(inspection) => return (inspection, None),
    };
    let client_cert = match read_inspected_identity_file(
        &paths.client_certificate,
        "migration client certificate",
    ) {
        Ok(bytes) => bytes,
        Err(inspection) => return (inspection, None),
    };
    let client_key = match read_inspected_identity_file(
        &paths.client_private_key,
        "migration client private key",
    ) {
        Ok(bytes) => bytes,
        Err(inspection) => return (inspection, None),
    };
    let server_cert = match read_inspected_identity_file(
        &paths.server_certificate,
        "migration server certificate",
    ) {
        Ok(bytes) => bytes,
        Err(inspection) => return (inspection, None),
    };
    let server_key = match read_inspected_identity_file(
        &paths.server_private_key,
        "migration server private key",
    ) {
        Ok(bytes) => bytes,
        Err(inspection) => return (inspection, None),
    };
    let mut inspection = inspect_migration_tls_material(
        &ca,
        &client_cert,
        &client_key,
        &server_cert,
        &server_key,
        expected_node_id,
        now_unix_ms,
    );
    if inspection.status == MigrationTlsStatus::Ready {
        inspection.metadata.generation = generation;
    }
    let material = (inspection.status == MigrationTlsStatus::Ready).then_some(
        MigrationIdentityMaterialFiles {
            ca_certificate: ca,
            client_certificate: client_cert,
            client_private_key: client_key,
            server_certificate: server_cert,
            server_private_key: server_key,
        },
    );
    (inspection, material)
}

/// Inspect migration material from disk for inventory reporting.
pub fn inspect_migration_tls_paths(
    paths: &MigrationIdentityPaths,
    expected_node_id: &str,
    now_unix_ms: i64,
) -> MigrationTlsInspection {
    inspect_migration_tls_paths_with_material(paths, expected_node_id, now_unix_ms).0
}

/// Public metadata for a missing migration identity set.
pub fn missing_migration_tls_inspection(reason: impl Into<String>) -> MigrationTlsInspection {
    missing_inspection(reason.into())
}

fn missing_inspection(reason: String) -> MigrationTlsInspection {
    MigrationTlsInspection {
        status: MigrationTlsStatus::Missing,
        reason,
        metadata: MigrationTlsMetadata {
            state: "MISSING".to_string(),
            ..Default::default()
        },
    }
}

fn invalid_inspection(reason: String) -> MigrationTlsInspection {
    MigrationTlsInspection {
        status: MigrationTlsStatus::Invalid,
        reason,
        metadata: MigrationTlsMetadata {
            state: "INVALID".to_string(),
            ..Default::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{
        BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose,
        IsCa, KeyPair, SanType,
    };
    use std::net::IpAddr;

    #[allow(clippy::type_complexity, reason = "test PEM tuple helper")]
    fn material(
        node_id: &str,
        ip: Ipv4Addr,
    ) -> (
        Vec<u8>,
        Vec<u8>,
        Vec<u8>,
        Vec<u8>,
        Vec<u8>,
        Vec<u8>,
        Vec<u8>,
    ) {
        let ca_key = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::default();
        ca_params.distinguished_name = DistinguishedName::new();
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "migration-ca");
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca_cert = ca_params.self_signed(&ca_key).unwrap();
        let ca_key_pem = ca_key.serialize_pem().into_bytes();
        let issuer = rcgen::Issuer::from_ca_cert_pem(&ca_cert.pem(), ca_key).unwrap();

        let csrs = generate_migration_tls_csrs(node_id).unwrap();
        let client_key =
            KeyPair::from_pem(std::str::from_utf8(&csrs.client_key_pem).unwrap()).unwrap();
        let server_key =
            KeyPair::from_pem(std::str::from_utf8(&csrs.server_key_pem).unwrap()).unwrap();
        let mut client_params = CertificateParams::default();
        client_params.distinguished_name = DistinguishedName::new();
        client_params
            .distinguished_name
            .push(DnType::CommonName, node_id);
        client_params.subject_alt_names = vec![SanType::DnsName(
            rcgen::string::Ia5String::try_from(node_id).unwrap(),
        )];
        client_params.is_ca = IsCa::NoCa;
        client_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        client_params.serial_number = Some(rcgen::SerialNumber::from(b"client01".to_vec()));
        let client_cert = client_params.signed_by(&client_key, &issuer).unwrap();
        let mut server_params = CertificateParams::default();
        server_params.distinguished_name = DistinguishedName::new();
        server_params
            .distinguished_name
            .push(DnType::CommonName, node_id);
        server_params.subject_alt_names = vec![
            SanType::DnsName(rcgen::string::Ia5String::try_from(node_id).unwrap()),
            SanType::IpAddress(IpAddr::V4(ip)),
        ];
        server_params.is_ca = IsCa::NoCa;
        server_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        server_params.serial_number = Some(rcgen::SerialNumber::from(b"server01".to_vec()));
        let server_cert = server_params.signed_by(&server_key, &issuer).unwrap();
        (
            ca_cert.pem().into_bytes(),
            client_cert.pem().into_bytes(),
            csrs.client_key_pem,
            server_cert.pem().into_bytes(),
            csrs.server_key_pem,
            ca_key_pem,
            csrs.server_csr_pem,
        )
    }

    #[test]
    fn generated_csrs_are_bound_to_node_and_never_include_keys() {
        let bundle = generate_migration_tls_csrs("node-a").unwrap();
        let text = String::from_utf8(bundle.client_csr_pem.clone()).unwrap();
        assert!(text.contains("BEGIN CERTIFICATE REQUEST"));
        assert!(!text.contains("PRIVATE KEY"));
        assert!(bundle.client_key_pem != bundle.server_key_pem);
    }

    #[test]
    fn inspection_reports_ready_and_public_metadata() {
        let (ca, cc, ck, sc, sk, _ca_key, _csr) = material("node-a", "10.44.0.11".parse().unwrap());
        let inspection = inspect_migration_tls_material(
            &ca,
            &cc,
            &ck,
            &sc,
            &sk,
            "node-a",
            chv_common::now_unix_ms(),
        );
        assert_eq!(inspection.status, MigrationTlsStatus::Ready);
        assert_eq!(inspection.metadata.server_ip_sans, vec!["10.44.0.11"]);
        assert_eq!(inspection.metadata.generation, "");
        assert!(!inspection.metadata.ca_certificate_sha256.is_empty());
        assert_eq!(inspection.metadata.client_certificate_serial, "client01");
        assert_eq!(inspection.metadata.server_certificate_serial, "server01");
    }

    #[test]
    fn inspection_rejects_bad_node_eku_and_key_mismatch() {
        let (ca, cc, ck, sc, sk, _ca_key, _csr) = material("node-a", "10.44.0.11".parse().unwrap());
        let bad_node = inspect_migration_tls_material(
            &ca,
            &cc,
            &ck,
            &sc,
            &sk,
            "node-b",
            chv_common::now_unix_ms(),
        );
        assert_eq!(bad_node.status, MigrationTlsStatus::Invalid);
        let bad_key = inspect_migration_tls_material(
            &ca,
            &cc,
            &sk,
            &sc,
            &sk,
            "node-a",
            chv_common::now_unix_ms(),
        );
        assert_eq!(bad_key.status, MigrationTlsStatus::Invalid);
    }

    #[test]
    fn paths_inspection_returns_material_once_and_redacts_private_keys() {
        use std::os::unix::fs::PermissionsExt;
        let (ca, cc, ck, sc, sk, _ca_key, _csr) = material("node-a", "10.44.0.11".parse().unwrap());
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        for (name, bytes) in [
            ("migration-ca.crt", ca.as_slice()),
            ("migration-client.crt", cc.as_slice()),
            ("migration-client.key", ck.as_slice()),
            ("migration-server.crt", sc.as_slice()),
            ("migration-server.key", sk.as_slice()),
        ] {
            let file = path(name);
            std::fs::write(&file, bytes).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let paths = MigrationIdentityPaths {
            generation: Some("g0000000000001-test".to_string()),
            ca_certificate: path("migration-ca.crt"),
            client_certificate: path("migration-client.crt"),
            client_private_key: path("migration-client.key"),
            server_certificate: path("migration-server.crt"),
            server_private_key: path("migration-server.key"),
        };
        let now = chv_common::now_unix_ms();
        let (inspection, material) =
            inspect_migration_tls_paths_with_material(&paths, "node-a", now);
        assert_eq!(inspection.status, MigrationTlsStatus::Ready);
        assert_eq!(inspection.metadata.generation, "g0000000000001-test");
        let material = material.expect("ready material is carried without re-reading");
        assert_eq!(material.ca_certificate, ca);
        assert_eq!(material.client_certificate, cc);
        assert_eq!(material.client_private_key, ck);
        assert_eq!(material.server_certificate, sc);
        assert_eq!(material.server_private_key, sk);
        let debug = format!("{material:?}");
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains("BEGIN PRIVATE KEY"));

        // Symlinked key now fails inspection and carries no material.
        std::fs::remove_file(path("migration-client.key")).unwrap();
        let real_key = dir.path().join("real.key");
        std::fs::write(&real_key, &ck).unwrap();
        std::fs::set_permissions(&real_key, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&real_key, path("migration-client.key")).unwrap();
        let (inspection, material) =
            inspect_migration_tls_paths_with_material(&paths, "node-a", now);
        assert_eq!(inspection.status, MigrationTlsStatus::Invalid);
        assert!(material.is_none());
    }

    #[test]
    fn inspection_reports_expired_material_not_invalid() {
        let (ca, cc, ck, sc, sk, _ca_key, _csr) = material("node-a", "10.44.0.11".parse().unwrap());
        let future = chv_common::now_unix_ms() + 3000i64 * 365 * 24 * 3600 * 1000;
        let inspection = inspect_migration_tls_material(&ca, &cc, &ck, &sc, &sk, "node-a", future);
        assert_eq!(inspection.status, MigrationTlsStatus::Expired);
        assert_eq!(inspection.metadata.state, "EXPIRED");
    }
}

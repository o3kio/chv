//! Agent-side materialization of per-migration Cloud Hypervisor TLS snapshots
//! (ADR-056 §3).
//!
//! The control plane never supplies filesystem paths and never sees migration
//! private keys. This module copies one committed identity generation into a
//! confined, immutable, per-migration/per-role snapshot, validates the trust
//! chain/EKUs/SANs/expiry/CA fingerprint, and performs bounded, non-destructive
//! orphan cleanup.

use async_trait::async_trait;
use chv_common::migration_tls::{
    is_safe_migration_path_component, migration_tls_dir, role_required_files,
    MigrationTlsMaterialFailure, MIGRATION_TLS_CA_CERT_FILE, MIGRATION_TLS_CLIENT_CERT_FILE,
    MIGRATION_TLS_CLIENT_KEY_FILE, MIGRATION_TLS_CLOCK_SKEW_SECS, MIGRATION_TLS_DESTINATION_ROLE,
    MIGRATION_TLS_MATERIAL_EXPIRED, MIGRATION_TLS_MATERIAL_INVALID, MIGRATION_TLS_MATERIAL_MISSING,
    MIGRATION_TLS_SERVER_CERT_FILE, MIGRATION_TLS_SERVER_KEY_FILE, MIGRATION_TLS_SOURCE_ROLE,
    MIGRATION_TLS_TRUST_MISMATCH, MIGRATION_TLS_UNSUPPORTED,
};
use chv_errors::ChvError;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::net::Ipv4Addr;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use x509_parser::extensions::GeneralName;
use x509_parser::prelude::*;

/// The five agent-owned migration identity files in one committed generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationTlsIdentityPaths {
    pub ca_certificate: PathBuf,
    pub client_certificate: PathBuf,
    pub client_private_key: PathBuf,
    pub server_certificate: PathBuf,
    pub server_private_key: PathBuf,
}

/// Locally resolved migration identity material and its binding data.
#[derive(Debug, Clone)]
pub struct LocalMigrationTlsIdentity {
    pub node_id: String,
    pub migration_advertise_addr: Ipv4Addr,
    pub paths: MigrationTlsIdentityPaths,
}

/// Supplies the runtime with the agent's current migration identity paths.
/// Production wires a NodeCache-backed implementation so enrollment/rotation
/// updates are observed without rebuilding the runtime.
#[async_trait]
pub trait MigrationTlsIdentitySource: Send + Sync {
    async fn current_migration_identity(
        &self,
    ) -> Result<Option<LocalMigrationTlsIdentity>, ChvError>;
}

/// Classified materialization/admission failure mapped to ADR-056 codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationTlsMaterialError {
    Unsupported(String),
    Missing(String),
    Invalid(String),
    Expired(String),
    TrustMismatch(String),
}

impl MigrationTlsMaterialError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unsupported(_) => MIGRATION_TLS_UNSUPPORTED,
            Self::Missing(_) => MIGRATION_TLS_MATERIAL_MISSING,
            Self::Invalid(_) => MIGRATION_TLS_MATERIAL_INVALID,
            Self::Expired(_) => MIGRATION_TLS_MATERIAL_EXPIRED,
            Self::TrustMismatch(_) => MIGRATION_TLS_TRUST_MISMATCH,
        }
    }

    pub fn reason(&self) -> &str {
        match self {
            Self::Unsupported(r)
            | Self::Missing(r)
            | Self::Invalid(r)
            | Self::Expired(r)
            | Self::TrustMismatch(r) => r,
        }
    }

    pub fn into_chv_error(self) -> ChvError {
        ChvError::Precondition {
            code: self.code().to_string(),
            reason: self.reason().to_string(),
        }
    }
}

impl std::fmt::Display for MigrationTlsMaterialError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code(), self.reason())
    }
}

impl std::error::Error for MigrationTlsMaterialError {}

/// Validate the `MigrationConfig` TLS fields for a resolved destination URL.
/// Returns `Some(expected_ca_sha256)` when `tcp:` TLS is required and `None`
/// for `unix:` (which must carry no TLS fields).
pub fn validate_migration_tls_config(
    destination_url: &str,
    stream_security: i32,
    migration_tls_ca_sha256: &str,
) -> Result<Option<String>, MigrationTlsMaterialError> {
    chv_common::migration_tls::validate_migration_tls_config_fields(
        destination_url,
        stream_security,
        migration_tls_ca_sha256,
    )
    .map_err(|failure| match failure {
        chv_common::migration_tls::MigrationTlsConfigFailure::Unsupported(reason) => {
            MigrationTlsMaterialError::Unsupported(reason)
        }
        chv_common::migration_tls::MigrationTlsConfigFailure::Missing(reason) => {
            MigrationTlsMaterialError::Missing(reason)
        }
        chv_common::migration_tls::MigrationTlsConfigFailure::Invalid(reason) => {
            MigrationTlsMaterialError::Invalid(reason)
        }
    })
}

fn parse_x509<'a>(
    der: &'a [u8],
    role: &str,
) -> Result<X509Certificate<'a>, MigrationTlsMaterialError> {
    let (_, cert) = X509Certificate::from_der(der).map_err(|e| {
        MigrationTlsMaterialError::Invalid(format!("{role} is not a valid X.509 certificate: {e}"))
    })?;
    Ok(cert)
}

fn first_cert_der(pem: &[u8], role: &str) -> Result<Vec<u8>, MigrationTlsMaterialError> {
    let text = std::str::from_utf8(pem).map_err(|_| {
        MigrationTlsMaterialError::Invalid(format!("{role} is not valid UTF-8 PEM"))
    })?;
    let (_, block) = x509_parser::pem::parse_x509_pem(text.as_bytes())
        .map_err(|e| MigrationTlsMaterialError::Invalid(format!("{role} is malformed PEM: {e}")))?;
    if block.label != "CERTIFICATE" {
        return Err(MigrationTlsMaterialError::Invalid(format!(
            "{role} PEM label is {:?}, expected CERTIFICATE",
            block.label
        )));
    }
    Ok(block.contents)
}

fn common_name(
    cert: &X509Certificate<'_>,
    role: &str,
) -> Result<String, MigrationTlsMaterialError> {
    cert.subject()
        .iter_common_name()
        .next()
        .and_then(|cn| cn.as_str().ok())
        .filter(|cn| !cn.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            MigrationTlsMaterialError::Invalid(format!("{role} has no usable common name"))
        })
}

fn dns_sans(
    cert: &X509Certificate<'_>,
    role: &str,
) -> Result<Vec<String>, MigrationTlsMaterialError> {
    let Some(san) = cert.subject_alternative_name().map_err(|e| {
        MigrationTlsMaterialError::Invalid(format!("{role} has an invalid SAN extension: {e}"))
    })?
    else {
        return Ok(Vec::new());
    };
    let mut names = Vec::new();
    for name in &san.value.general_names {
        match name {
            GeneralName::DNSName(dns) => names.push((*dns).to_string()),
            GeneralName::Invalid(_, _) => {
                return Err(MigrationTlsMaterialError::Invalid(format!(
                    "{role} has an unparseable SAN entry"
                )))
            }
            _ => {}
        }
    }
    Ok(names)
}

fn ipv4_sans(
    cert: &X509Certificate<'_>,
    role: &str,
) -> Result<Vec<Ipv4Addr>, MigrationTlsMaterialError> {
    let Some(san) = cert.subject_alternative_name().map_err(|e| {
        MigrationTlsMaterialError::Invalid(format!("{role} has an invalid SAN extension: {e}"))
    })?
    else {
        return Ok(Vec::new());
    };
    let mut ips = Vec::new();
    for name in &san.value.general_names {
        match name {
            GeneralName::IPAddress(bytes) if bytes.len() == 4 => {
                ips.push(Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]));
            }
            GeneralName::IPAddress(_) => {
                return Err(MigrationTlsMaterialError::Invalid(format!(
                    "{role} IP SAN must be an IPv4 literal"
                )))
            }
            GeneralName::DNSName(_) => {}
            GeneralName::Invalid(_, _) => {
                return Err(MigrationTlsMaterialError::Invalid(format!(
                    "{role} has an unparseable SAN entry"
                )))
            }
            _ => {
                return Err(MigrationTlsMaterialError::Invalid(format!(
                    "{role} has an unsupported SAN entry type"
                )))
            }
        }
    }
    Ok(ips)
}

fn check_eku(
    cert: &X509Certificate<'_>,
    role: &str,
    expect_client: bool,
) -> Result<(), MigrationTlsMaterialError> {
    let eku = cert
        .extended_key_usage()
        .map_err(|e| {
            MigrationTlsMaterialError::Invalid(format!("{role} has an invalid EKU extension: {e}"))
        })?
        .ok_or_else(|| {
            MigrationTlsMaterialError::Invalid(format!(
                "{role} is missing the Extended Key Usage extension"
            ))
        })?;
    let value = eku.value;
    let allowed = if expect_client {
        value.client_auth && !value.server_auth
    } else {
        value.server_auth && !value.client_auth
    };
    if !allowed || value.any {
        return Err(MigrationTlsMaterialError::Invalid(format!(
            "{role} has the wrong Extended Key Usage; expected {}",
            if expect_client {
                "clientAuth only"
            } else {
                "serverAuth only"
            }
        )));
    }
    Ok(())
}

fn check_key_matches(
    cert: &X509Certificate<'_>,
    key_pem: &[u8],
    role: &str,
) -> Result<(), MigrationTlsMaterialError> {
    let key_text = std::str::from_utf8(key_pem).map_err(|_| {
        MigrationTlsMaterialError::Invalid(format!("{role} private key is not valid UTF-8 PEM"))
    })?;
    let key = rcgen::KeyPair::from_pem(key_text).map_err(|e| {
        MigrationTlsMaterialError::Invalid(format!("{role} private key is malformed: {e}"))
    })?;
    let cert_spki = rcgen::SubjectPublicKeyInfo::from_der(cert.public_key().raw).map_err(|e| {
        MigrationTlsMaterialError::Invalid(format!("{role} certificate public key is invalid: {e}"))
    })?;
    let key_spki = rcgen::SubjectPublicKeyInfo::from_pem(&key.public_key_pem()).map_err(|e| {
        MigrationTlsMaterialError::Invalid(format!("{role} private key public key is invalid: {e}"))
    })?;
    if cert_spki != key_spki {
        return Err(MigrationTlsMaterialError::Invalid(format!(
            "{role} private key does not match the certificate public key"
        )));
    }
    Ok(())
}

fn cert_not_before_ms(cert: &X509Certificate<'_>) -> i64 {
    cert.validity().not_before.timestamp().saturating_mul(1000)
}

fn cert_not_after_ms(cert: &X509Certificate<'_>) -> i64 {
    cert.validity().not_after.timestamp().saturating_mul(1000)
}

fn map_material_failure(failure: MigrationTlsMaterialFailure) -> MigrationTlsMaterialError {
    match failure {
        MigrationTlsMaterialFailure::Missing(reason) => MigrationTlsMaterialError::Missing(reason),
        MigrationTlsMaterialFailure::Invalid(reason) => MigrationTlsMaterialError::Invalid(reason),
    }
}

fn check_ca_basic_constraints(
    cert: &X509Certificate<'_>,
    role: &str,
) -> Result<(), MigrationTlsMaterialError> {
    let constraints = cert
        .basic_constraints()
        .map_err(|e| {
            MigrationTlsMaterialError::Invalid(format!("{role} has invalid basicConstraints: {e}"))
        })?
        .ok_or_else(|| {
            MigrationTlsMaterialError::Invalid(format!(
                "{role} is not a CA (basicConstraints CA=true is required)"
            ))
        })?;
    if !constraints.value.ca {
        return Err(MigrationTlsMaterialError::Invalid(format!(
            "{role} is not a CA (basicConstraints CA=true is required)"
        )));
    }
    Ok(())
}

fn check_leaf_basic_constraints(
    cert: &X509Certificate<'_>,
    role: &str,
) -> Result<(), MigrationTlsMaterialError> {
    if let Some(constraints) = cert.basic_constraints().map_err(|e| {
        MigrationTlsMaterialError::Invalid(format!("{role} has invalid basicConstraints: {e}"))
    })? {
        if constraints.value.ca {
            return Err(MigrationTlsMaterialError::Invalid(format!(
                "{role} must not be a CA (basicConstraints CA=false is required)"
            )));
        }
    }
    Ok(())
}

/// Validate the exact role file set and selected role's contents against the
/// expected node id, migration advertise IPv4 address, CA fingerprint, and
/// current time. Missing or unexpected files in the role set are rejected.
#[allow(
    clippy::too_many_arguments,
    reason = "internal validation helper; explicit fields keep role validation auditable"
)]
fn validate_role_material(
    role: &str,
    files: &BTreeMap<String, Vec<u8>>,
    expected_node_id: &str,
    expected_ca_sha256: &str,
    expected_server_ip: Ipv4Addr,
    now_unix_ms: i64,
) -> Result<(), MigrationTlsMaterialError> {
    let required = role_required_files(role).ok_or_else(|| {
        MigrationTlsMaterialError::Invalid(format!("unknown migration TLS role: {role:?}"))
    })?;
    let expected_names: BTreeSet<&str> = required.iter().copied().collect();
    let found_names: BTreeSet<&str> = files.keys().map(String::as_str).collect();
    if found_names != expected_names {
        return Err(MigrationTlsMaterialError::Invalid(format!(
            "migration TLS {role} material must contain exactly {required:?}, found {:?}",
            found_names
        )));
    }
    if expected_node_id.trim().is_empty() {
        return Err(MigrationTlsMaterialError::Invalid(
            "migration identity cannot be bound: local node id is empty".to_string(),
        ));
    }
    let file = |name: &str| -> Result<&[u8], MigrationTlsMaterialError> {
        files.get(name).map(Vec::as_slice).ok_or_else(|| {
            MigrationTlsMaterialError::Invalid(format!(
                "migration TLS {role} material is missing {name}"
            ))
        })
    };

    let ca_pem = file(MIGRATION_TLS_CA_CERT_FILE)?;
    let ca_der = first_cert_der(ca_pem, "migration CA")?;
    let ca = parse_x509(&ca_der, "migration CA")?;
    check_ca_basic_constraints(&ca, "migration CA")?;
    let actual_ca_fp = chv_common::sha256_hex_bytes(&ca_der);
    if actual_ca_fp != expected_ca_sha256.trim() {
        return Err(MigrationTlsMaterialError::TrustMismatch(
            "local migration CA fingerprint does not match migration_tls_ca_sha256".to_string(),
        ));
    }
    let skew_ms = MIGRATION_TLS_CLOCK_SKEW_SECS.saturating_mul(1000);
    let check_window = |label: &str, cert: &X509Certificate<'_>| {
        let nb = cert_not_before_ms(cert);
        let na = cert_not_after_ms(cert);
        if now_unix_ms.saturating_sub(skew_ms) > na || now_unix_ms.saturating_add(skew_ms) < nb {
            return Err(MigrationTlsMaterialError::Expired(format!(
                "{label} is expired or not yet valid at {now_unix_ms}"
            )));
        }
        Ok(())
    };
    check_window("migration CA", &ca)?;

    match role {
        MIGRATION_TLS_SOURCE_ROLE => {
            let cert_pem = file(MIGRATION_TLS_CLIENT_CERT_FILE)?;
            let key_pem = file(MIGRATION_TLS_CLIENT_KEY_FILE)?;
            let cert_der = first_cert_der(cert_pem, "migration client certificate")?;
            let cert = parse_x509(&cert_der, "migration client certificate")?;
            check_leaf_basic_constraints(&cert, "migration client certificate")?;
            check_key_matches(&cert, key_pem, "migration client")?;
            check_eku(&cert, "migration client certificate", true)?;
            let cn = common_name(&cert, "migration client certificate")?;
            if cn != expected_node_id {
                return Err(MigrationTlsMaterialError::TrustMismatch(format!(
                    "migration client certificate names node {cn:?}, not expected node id {expected_node_id:?}"
                )));
            }
            let dns = dns_sans(&cert, "migration client certificate")?;
            if dns != vec![expected_node_id.to_string()] {
                return Err(MigrationTlsMaterialError::Invalid(
                    "migration client certificate DNS SAN must be exactly the node id".to_string(),
                ));
            }
            if !ipv4_sans(&cert, "migration client certificate")?.is_empty() {
                return Err(MigrationTlsMaterialError::Invalid(
                    "migration client certificate must not carry IP SANs".to_string(),
                ));
            }
            cert.verify_signature(Some(ca.public_key())).map_err(|e| {
                MigrationTlsMaterialError::TrustMismatch(format!(
                    "migration client certificate does not chain to the migration CA: {e}"
                ))
            })?;
            check_window("migration client leaf", &cert)?;
        }
        MIGRATION_TLS_DESTINATION_ROLE => {
            let cert_pem = file(MIGRATION_TLS_SERVER_CERT_FILE)?;
            let key_pem = file(MIGRATION_TLS_SERVER_KEY_FILE)?;
            let cert_der = first_cert_der(cert_pem, "migration server certificate")?;
            let cert = parse_x509(&cert_der, "migration server certificate")?;
            check_leaf_basic_constraints(&cert, "migration server certificate")?;
            check_key_matches(&cert, key_pem, "migration server")?;
            check_eku(&cert, "migration server certificate", false)?;
            let cn = common_name(&cert, "migration server certificate")?;
            if cn != expected_node_id {
                return Err(MigrationTlsMaterialError::TrustMismatch(format!(
                    "migration server certificate names node {cn:?}, not expected node id {expected_node_id:?}"
                )));
            }
            let dns = dns_sans(&cert, "migration server certificate")?;
            if dns != vec![expected_node_id.to_string()] {
                return Err(MigrationTlsMaterialError::Invalid(
                    "migration server certificate DNS SAN must be exactly the node id".to_string(),
                ));
            }
            let ips = ipv4_sans(&cert, "migration server certificate")?;
            if ips != vec![expected_server_ip] {
                return Err(MigrationTlsMaterialError::TrustMismatch(format!(
                    "migration server certificate IP SAN does not match migration advertise address {expected_server_ip}"
                )));
            }
            cert.verify_signature(Some(ca.public_key())).map_err(|e| {
                MigrationTlsMaterialError::TrustMismatch(format!(
                    "migration server certificate does not chain to the migration CA: {e}"
                ))
            })?;
            check_window("migration server leaf", &cert)?;
        }
        _ => {
            return Err(MigrationTlsMaterialError::Invalid(format!(
                "unknown migration TLS role: {role:?}"
            )))
        }
    }
    Ok(())
}

fn read_regular_file(path: &Path, label: &str) -> Result<Vec<u8>, MigrationTlsMaterialError> {
    let bytes = chv_common::migration_tls::read_owned_regular_file(path, label)
        .map_err(map_material_failure)?;
    if bytes.is_empty() {
        return Err(MigrationTlsMaterialError::Invalid(format!(
            "{label} {} is empty",
            path.display()
        )));
    }
    Ok(bytes)
}

fn ensure_dir_no_symlink(path: &Path, mode: u32) -> Result<(), MigrationTlsMaterialError> {
    let effective_uid = nix::unistd::geteuid().as_raw();
    let open = || {
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
            .open(path)
    };
    let directory = match open() {
        Ok(directory) => directory,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut builder = std::fs::DirBuilder::new();
            builder.mode(mode);
            match builder.create(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    return Err(MigrationTlsMaterialError::Invalid(format!(
                        "failed to create migration TLS directory {}: {error}",
                        path.display()
                    )))
                }
            }
            open().map_err(|error| {
                MigrationTlsMaterialError::Invalid(format!(
                    "migration TLS path {} must be a real directory without symlinks: {error}",
                    path.display()
                ))
            })?
        }
        Err(error) => {
            return Err(MigrationTlsMaterialError::Invalid(format!(
                "migration TLS path {} is unreadable or not a real directory: {error}",
                path.display()
            )))
        }
    };
    let meta = directory.metadata().map_err(|error| {
        MigrationTlsMaterialError::Invalid(format!(
            "failed to inspect migration TLS directory {}: {error}",
            path.display()
        ))
    })?;
    if !meta.is_dir() {
        return Err(MigrationTlsMaterialError::Invalid(format!(
            "migration TLS path {} must be a real directory",
            path.display()
        )));
    }
    if meta.uid() != effective_uid {
        return Err(MigrationTlsMaterialError::Invalid(format!(
            "migration TLS path {} is not owned by the effective runtime user",
            path.display()
        )));
    }
    if meta.permissions().mode() & 0o7777 != mode {
        directory
            .set_permissions(std::fs::Permissions::from_mode(mode))
            .map_err(|error| {
                MigrationTlsMaterialError::Invalid(format!(
                    "failed to set mode on migration TLS directory {}: {error}",
                    path.display()
                ))
            })?;
    }
    let meta = directory.metadata().map_err(|error| {
        MigrationTlsMaterialError::Invalid(format!(
            "failed to re-inspect migration TLS directory {}: {error}",
            path.display()
        ))
    })?;
    if meta.permissions().mode() & 0o7777 != mode {
        return Err(MigrationTlsMaterialError::Invalid(format!(
            "migration TLS path {} must have mode {mode:04o}",
            path.display()
        )));
    }
    Ok(())
}

fn fsync_dir(path: &Path) -> Result<(), MigrationTlsMaterialError> {
    let dir = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW)
        .open(path)
        .map_err(|error| {
            MigrationTlsMaterialError::Invalid(format!(
                "failed to open migration TLS directory {} for fsync: {error}",
                path.display()
            ))
        })?;
    dir.sync_all().map_err(|error| {
        MigrationTlsMaterialError::Invalid(format!(
            "failed to fsync migration TLS directory {}: {error}",
            path.display()
        ))
    })
}

fn write_new_file(path: &Path, bytes: &[u8]) -> Result<(), MigrationTlsMaterialError> {
    let mut options = std::fs::OpenOptions::new();
    options
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_EXCL);
    let mut file = options.open(path).map_err(|error| {
        MigrationTlsMaterialError::Invalid(format!(
            "failed to create migration TLS file {}: {error}",
            path.display()
        ))
    })?;
    file.write_all(bytes).map_err(|error| {
        MigrationTlsMaterialError::Invalid(format!(
            "failed to write migration TLS file {}: {error}",
            path.display()
        ))
    })?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
        .map_err(|error| {
            MigrationTlsMaterialError::Invalid(format!(
                "failed to set mode on migration TLS file {}: {error}",
                path.display()
            ))
        })?;
    file.sync_all().map_err(|error| {
        MigrationTlsMaterialError::Invalid(format!(
            "failed to fsync migration TLS file {}: {error}",
            path.display()
        ))
    })?;
    Ok(())
}

fn role_source_bytes(
    role: &str,
    paths: &MigrationTlsIdentityPaths,
) -> Result<BTreeMap<String, Vec<u8>>, MigrationTlsMaterialError> {
    let ca = read_regular_file(&paths.ca_certificate, "migration CA")?;
    let mut files = BTreeMap::new();
    files.insert(MIGRATION_TLS_CA_CERT_FILE.to_string(), ca);
    if role == MIGRATION_TLS_SOURCE_ROLE {
        let cert = read_regular_file(&paths.client_certificate, "migration client certificate")?;
        let key = read_regular_file(&paths.client_private_key, "migration client key")?;
        files.insert(MIGRATION_TLS_CLIENT_CERT_FILE.to_string(), cert);
        files.insert(MIGRATION_TLS_CLIENT_KEY_FILE.to_string(), key);
    } else if role == MIGRATION_TLS_DESTINATION_ROLE {
        let cert = read_regular_file(&paths.server_certificate, "migration server certificate")?;
        let key = read_regular_file(&paths.server_private_key, "migration server key")?;
        files.insert(MIGRATION_TLS_SERVER_CERT_FILE.to_string(), cert);
        files.insert(MIGRATION_TLS_SERVER_KEY_FILE.to_string(), key);
    } else {
        return Err(MigrationTlsMaterialError::Invalid(format!(
            "unknown migration TLS role: {role:?}"
        )));
    }
    Ok(files)
}

/// Revalidate an existing role snapshot from one open-descriptor-relative read,
/// then bind it to the exact expected role file set and contents from the
/// committed identity generation. A stale generation or tampered snapshot fails
/// closed instead of being silently reused.
#[allow(
    clippy::too_many_arguments,
    reason = "internal replay validation helper; explicit binding fields are auditable"
)]
fn validate_existing_final(
    final_dir: &Path,
    role: &str,
    expected_files: &BTreeMap<String, Vec<u8>>,
    expected_ca_sha256: &str,
    expected_node_id: &str,
    expected_server_ip: Ipv4Addr,
    now_unix_ms: i64,
) -> Result<(), MigrationTlsMaterialError> {
    let snapshot_files =
        chv_common::migration_tls::read_materialized_tls_dir_files(final_dir, role)
            .map_err(map_material_failure)?;
    validate_role_material(
        role,
        &snapshot_files,
        expected_node_id,
        expected_ca_sha256,
        expected_server_ip,
        now_unix_ms,
    )?;
    if &snapshot_files != expected_files {
        return Err(MigrationTlsMaterialError::Invalid(format!(
            "materialized migration TLS snapshot {} does not match the committed identity generation for role {role}",
            final_dir.display()
        )));
    }
    Ok(())
}

/// Materialize the role-specific `tls_dir` snapshot for one migration.
///
/// Confined under `{runtime_dir}/migration-tls/<vm_id>/<migration_id>/<role>/`,
/// staging is sibling-only and atomically renamed into place after full
/// validation. Replays revalidate an existing final directory.
#[allow(clippy::too_many_arguments)]
pub fn materialize_migration_tls(
    runtime_dir: &Path,
    vm_id: &str,
    migration_id: &str,
    role: &str,
    identity: &LocalMigrationTlsIdentity,
    expected_ca_sha256: &str,
    now_unix_ms: i64,
) -> Result<PathBuf, MigrationTlsMaterialError> {
    materialize_migration_tls_with_publish(
        runtime_dir,
        vm_id,
        migration_id,
        role,
        identity,
        expected_ca_sha256,
        now_unix_ms,
        |staging_dir, final_dir| {
            std::fs::rename(staging_dir, final_dir).map_err(|error| {
                MigrationTlsMaterialError::Invalid(format!(
                    "failed to atomically publish migration TLS snapshot {}: {error}",
                    final_dir.display()
                ))
            })
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn materialize_migration_tls_with_publish<F>(
    runtime_dir: &Path,
    vm_id: &str,
    migration_id: &str,
    role: &str,
    identity: &LocalMigrationTlsIdentity,
    expected_ca_sha256: &str,
    now_unix_ms: i64,
    publish: F,
) -> Result<PathBuf, MigrationTlsMaterialError>
where
    F: FnOnce(&Path, &Path) -> Result<(), MigrationTlsMaterialError>,
{
    if !is_safe_migration_path_component(vm_id) {
        return Err(MigrationTlsMaterialError::Invalid(format!(
            "unsafe vm_id path component for migration TLS: {vm_id:?}"
        )));
    }
    if !is_safe_migration_path_component(migration_id) {
        return Err(MigrationTlsMaterialError::Invalid(format!(
            "unsafe migration_id path component for migration TLS: {migration_id:?}"
        )));
    }
    let required = role_required_files(role).ok_or_else(|| {
        MigrationTlsMaterialError::Invalid(format!("unknown migration TLS role: {role:?}"))
    })?;

    let source_bytes = role_source_bytes(role, &identity.paths)?;
    validate_role_material(
        role,
        &source_bytes,
        &identity.node_id,
        expected_ca_sha256,
        identity.migration_advertise_addr,
        now_unix_ms,
    )?;

    let canonical_runtime = std::fs::canonicalize(runtime_dir).map_err(|error| {
        MigrationTlsMaterialError::Invalid(format!(
            "agent runtime dir {} cannot be resolved for migration TLS: {error}",
            runtime_dir.display()
        ))
    })?;
    let root = canonical_runtime.join("migration-tls");
    ensure_dir_no_symlink(&root, 0o700)?;
    let root_canonical = std::fs::canonicalize(&root).map_err(|error| {
        MigrationTlsMaterialError::Invalid(format!(
            "migration TLS root {} cannot be resolved: {error}",
            root.display()
        ))
    })?;
    if root_canonical != root {
        return Err(MigrationTlsMaterialError::Invalid(
            "migration TLS root resolves through a symlink".to_string(),
        ));
    }
    let vm_dir = root.join(vm_id);
    ensure_dir_no_symlink(&vm_dir, 0o700)?;
    let migration_dir = vm_dir.join(migration_id);
    ensure_dir_no_symlink(&migration_dir, 0o700)?;
    let final_dir = migration_dir.join(role);
    if final_dir
        .canonicalize()
        .map(|p| p != final_dir)
        .unwrap_or(false)
    {
        return Err(MigrationTlsMaterialError::Invalid(format!(
            "migration TLS directory {} escapes the confined root",
            final_dir.display()
        )));
    }
    match std::fs::symlink_metadata(&final_dir) {
        Ok(_) => {
            validate_existing_final(
                &final_dir,
                role,
                &source_bytes,
                expected_ca_sha256,
                &identity.node_id,
                identity.migration_advertise_addr,
                now_unix_ms,
            )?;
            return Ok(final_dir);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(MigrationTlsMaterialError::Invalid(format!(
                "migration TLS path {} is unreadable: {error}",
                final_dir.display()
            )))
        }
    }

    let staging_suffix = format!(".{role}.staging.{}", chv_common::gen_short_id());
    let staging_dir = migration_dir.join(staging_suffix);
    let result = (|| -> Result<(), MigrationTlsMaterialError> {
        ensure_dir_no_symlink(&staging_dir, 0o700)?;
        for (name, bytes) in &source_bytes {
            write_new_file(&staging_dir.join(name), bytes)?;
        }
        fsync_dir(&staging_dir)?;
        validate_existing_final(
            &staging_dir,
            role,
            &source_bytes,
            expected_ca_sha256,
            &identity.node_id,
            identity.migration_advertise_addr,
            now_unix_ms,
        )?;
        let expected_names: BTreeSet<&str> = required.iter().copied().collect();
        let found_names: BTreeSet<String> = std::fs::read_dir(&staging_dir)
            .map_err(|e| {
                MigrationTlsMaterialError::Invalid(format!(
                    "failed to list migration TLS staging dir: {e}"
                ))
            })?
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        if found_names.len() != expected_names.len()
            || !expected_names
                .iter()
                .all(|name| found_names.contains(*name))
        {
            return Err(MigrationTlsMaterialError::Invalid(
                "migration TLS staging dir does not contain exactly the role-required files"
                    .to_string(),
            ));
        }
        publish(&staging_dir, &final_dir)?;
        fsync_dir(&migration_dir)?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = remove_dir_confined(&staging_dir, &migration_dir, role);
        return Err(error);
    }
    Ok(final_dir)
}

fn remove_dir_confined(
    dir: &Path,
    parent: &Path,
    role: &str,
) -> Result<(), MigrationTlsMaterialError> {
    let meta = match std::fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(MigrationTlsMaterialError::Invalid(format!(
                "cannot inspect migration TLS directory {}: {error}",
                dir.display()
            )))
        }
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(MigrationTlsMaterialError::Invalid(format!(
            "refusing to remove non-directory migration TLS path {}",
            dir.display()
        )));
    }
    if dir.parent() != Some(parent) {
        return Err(MigrationTlsMaterialError::Invalid(format!(
            "refusing to remove migration TLS directory outside its parent: {}",
            dir.display()
        )));
    }
    let required = role_required_files(role).unwrap_or(&[]);
    for entry in std::fs::read_dir(dir).map_err(|error| {
        MigrationTlsMaterialError::Invalid(format!(
            "cannot list migration TLS directory {}: {error}",
            dir.display()
        ))
    })? {
        let entry = entry.map_err(|error| {
            MigrationTlsMaterialError::Invalid(format!(
                "cannot read migration TLS directory entry: {error}"
            ))
        })?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !required.contains(&name.as_str()) && !name.contains(".staging.") {
            return Err(MigrationTlsMaterialError::Invalid(format!(
                "refusing to remove unexpected entry {name:?} in migration TLS directory"
            )));
        }
        let path = entry.path();
        let file_meta = std::fs::symlink_metadata(&path).map_err(|error| {
            MigrationTlsMaterialError::Invalid(format!(
                "cannot inspect migration TLS entry {}: {error}",
                path.display()
            ))
        })?;
        if file_meta.file_type().is_symlink() || !file_meta.is_file() || file_meta.nlink() != 1 {
            return Err(MigrationTlsMaterialError::Invalid(format!(
                "refusing to remove non-regular migration TLS entry {}",
                path.display()
            )));
        }
        std::fs::remove_file(&path).map_err(|error| {
            MigrationTlsMaterialError::Invalid(format!(
                "failed to remove migration TLS file {}: {error}",
                path.display()
            ))
        })?;
    }
    std::fs::remove_dir(dir).map_err(|error| {
        MigrationTlsMaterialError::Invalid(format!(
            "failed to remove migration TLS directory {}: {error}",
            dir.display()
        ))
    })
}

/// Remove one materialized role snapshot and prune empty parent directories.
///
/// Confined to `{root}/<vm_id>/<migration_id>/<role>` with safe single-component
/// identifiers; a symlink, unexpected entry, or path outside the canonical
/// root is retained and refused.
pub fn cleanup_materialized_migration_tls(
    tls_dir: &Path,
    root: &Path,
    role: &str,
) -> Result<(), MigrationTlsMaterialError> {
    if role_required_files(role).is_none() {
        return Err(MigrationTlsMaterialError::Invalid(format!(
            "unknown migration TLS role: {role:?}"
        )));
    }
    if !tls_dir.is_absolute() || !root.is_absolute() {
        return Err(MigrationTlsMaterialError::Invalid(
            "migration TLS cleanup requires absolute paths".to_string(),
        ));
    }
    if tls_dir.file_name().and_then(|name| name.to_str()) != Some(role) {
        return Err(MigrationTlsMaterialError::Invalid(format!(
            "migration TLS cleanup path {} is not a {role} role snapshot",
            tls_dir.display()
        )));
    }
    let Some(migration_dir) = tls_dir.parent() else {
        return Err(MigrationTlsMaterialError::Invalid(
            "migration TLS path has no parent".to_string(),
        ));
    };
    let Some(vm_dir) = migration_dir.parent() else {
        return Err(MigrationTlsMaterialError::Invalid(
            "migration TLS path has no VM parent".to_string(),
        ));
    };
    let Some(observed_root) = vm_dir.parent() else {
        return Err(MigrationTlsMaterialError::Invalid(
            "migration TLS path has no root parent".to_string(),
        ));
    };
    let vm_id = vm_dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let migration_id = migration_dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if !is_safe_migration_path_component(vm_id) || !is_safe_migration_path_component(migration_id) {
        return Err(MigrationTlsMaterialError::Invalid(
            "migration TLS cleanup path contains an unsafe identifier".to_string(),
        ));
    }
    if observed_root != root {
        let root_canonical = std::fs::canonicalize(root).map_err(|error| {
            MigrationTlsMaterialError::Invalid(format!(
                "migration TLS root {} cannot be resolved for cleanup: {error}",
                root.display()
            ))
        })?;
        let observed_canonical = std::fs::canonicalize(observed_root).map_err(|error| {
            MigrationTlsMaterialError::Invalid(format!(
                "migration TLS root {} cannot be resolved for cleanup: {error}",
                observed_root.display()
            ))
        })?;
        if root_canonical != observed_canonical {
            return Err(MigrationTlsMaterialError::Invalid(format!(
                "refusing to clean migration TLS path {} outside root {}",
                tls_dir.display(),
                root.display()
            )));
        }
    }
    let root_meta = std::fs::symlink_metadata(root).map_err(|error| {
        MigrationTlsMaterialError::Invalid(format!(
            "migration TLS root {} is unavailable for cleanup: {error}",
            root.display()
        ))
    })?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Err(MigrationTlsMaterialError::Invalid(format!(
            "migration TLS root {} must be a real directory",
            root.display()
        )));
    }
    let root_canonical = std::fs::canonicalize(root).map_err(|error| {
        MigrationTlsMaterialError::Invalid(format!(
            "migration TLS root {} cannot be resolved for cleanup: {error}",
            root.display()
        ))
    })?;
    let observed_canonical = std::fs::canonicalize(observed_root).map_err(|error| {
        MigrationTlsMaterialError::Invalid(format!(
            "migration TLS root {} cannot be resolved for cleanup: {error}",
            observed_root.display()
        ))
    })?;
    if observed_canonical != root_canonical {
        return Err(MigrationTlsMaterialError::Invalid(format!(
            "refusing to clean migration TLS path {} outside root {}",
            tls_dir.display(),
            root.display()
        )));
    }
    // Validate the intermediate VM/migration directories are real directories
    // (not symlinks) before removing anything.
    for dir in [vm_dir, migration_dir] {
        let meta = std::fs::symlink_metadata(dir).map_err(|error| {
            MigrationTlsMaterialError::Invalid(format!(
                "migration TLS path {} is unavailable for cleanup: {error}",
                dir.display()
            ))
        })?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(MigrationTlsMaterialError::Invalid(format!(
                "migration TLS path {} must be a real directory",
                dir.display()
            )));
        }
    }
    if tls_dir.exists() {
        let resolved = std::fs::canonicalize(tls_dir).map_err(|error| {
            MigrationTlsMaterialError::Invalid(format!(
                "migration tls_dir {} cannot be resolved for cleanup: {error}",
                tls_dir.display()
            ))
        })?;
        if resolved != tls_dir || !resolved.starts_with(&root_canonical) {
            return Err(MigrationTlsMaterialError::Invalid(format!(
                "refusing to clean migration TLS path {} that escapes the root {}",
                tls_dir.display(),
                root.display()
            )));
        }
    }
    remove_dir_confined(tls_dir, migration_dir, role)?;
    // Prune empty migration/vm directories without touching non-empty ones.
    for dir in [Some(migration_dir), Some(vm_dir)] {
        let Some(dir) = dir else { continue };
        if !dir.starts_with(&root_canonical) || dir == root_canonical {
            continue;
        }
        if let Ok(mut entries) = std::fs::read_dir(dir) {
            if entries.next().is_none() {
                let _ = std::fs::remove_dir(dir);
            }
        }
    }
    Ok(())
}

/// Bounded, non-destructive startup orphan sweep (ADR-056 §3).
///
/// Removes only role snapshots whose `(vm_id, migration_id)` is not in
/// `active_migrations` and whose `vm_id` is not in `live_vms`. Any symlink,
/// unexpected entry, or directory with an active/live reference is retained.
pub fn sweep_orphaned_migration_tls(
    runtime_dir: &Path,
    active_migrations: &BTreeSet<(String, String)>,
    live_vms: &BTreeSet<String>,
) -> Result<usize, MigrationTlsMaterialError> {
    const MAX_ENTRIES: usize = 10_000;
    let root = match std::fs::canonicalize(runtime_dir) {
        Ok(dir) => dir.join("migration-tls"),
        Err(_) => runtime_dir.join("migration-tls"),
    };
    let meta = match std::fs::symlink_metadata(&root) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => {
            return Err(MigrationTlsMaterialError::Invalid(format!(
                "cannot inspect migration TLS root {}: {error}",
                root.display()
            )))
        }
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(MigrationTlsMaterialError::Invalid(format!(
            "migration TLS root {} must be a real directory",
            root.display()
        )));
    }
    let root_canonical = std::fs::canonicalize(&root).map_err(|e| {
        MigrationTlsMaterialError::Invalid(format!("cannot resolve migration TLS root: {e}"))
    })?;
    if root_canonical != root
        && std::fs::canonicalize(runtime_dir).ok() == Some(runtime_dir.to_path_buf())
    {
        return Err(MigrationTlsMaterialError::Invalid(
            "migration TLS root resolves through a symlink".to_string(),
        ));
    }
    let mut seen = 0usize;
    let mut removed = 0usize;
    let vm_entries = match std::fs::read_dir(&root_canonical) {
        Ok(entries) => entries,
        Err(error) => {
            return Err(MigrationTlsMaterialError::Invalid(format!(
                "cannot list migration TLS root: {error}"
            )))
        }
    };
    for vm_entry in vm_entries {
        seen += 1;
        if seen > MAX_ENTRIES {
            tracing::warn!(
                marker = "MIGRATION_TLS_ORPHAN_SWEEP_BOUND",
                "migration TLS orphan sweep hit entry bound; remaining entries retained"
            );
            break;
        }
        let Ok(vm_entry) = vm_entry else { continue };
        let vm_id = vm_entry.file_name().to_string_lossy().into_owned();
        let vm_path = vm_entry.path();
        let vm_meta = match std::fs::symlink_metadata(&vm_path) {
            Ok(meta) => meta,
            Err(_) => continue,
        };
        if !is_safe_migration_path_component(&vm_id)
            || vm_meta.file_type().is_symlink()
            || !vm_meta.is_dir()
        {
            tracing::warn!(path = %vm_path.display(), "retaining ambiguous migration TLS entry during orphan sweep");
            continue;
        }
        if live_vms.contains(&vm_id) {
            tracing::info!(vm_id = %vm_id, "retaining migration TLS snapshots referenced by a live VM");
            continue;
        }
        let migration_entries = match std::fs::read_dir(&vm_path) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for migration_entry in migration_entries {
            seen += 1;
            if seen > MAX_ENTRIES {
                tracing::warn!(
                    marker = "MIGRATION_TLS_ORPHAN_SWEEP_BOUND",
                    "migration TLS orphan sweep hit entry bound; remaining entries retained"
                );
                break;
            }
            let Ok(migration_entry) = migration_entry else {
                continue;
            };
            let migration_id = migration_entry.file_name().to_string_lossy().into_owned();
            let migration_path = migration_entry.path();
            let migration_meta = match std::fs::symlink_metadata(&migration_path) {
                Ok(meta) => meta,
                Err(_) => continue,
            };
            if !is_safe_migration_path_component(&migration_id)
                || migration_meta.file_type().is_symlink()
                || !migration_meta.is_dir()
            {
                tracing::warn!(path = %migration_path.display(), "retaining ambiguous migration TLS migration entry during orphan sweep");
                continue;
            }
            if active_migrations.contains(&(vm_id.clone(), migration_id.clone())) {
                continue;
            }
            let role_entries = match std::fs::read_dir(&migration_path) {
                Ok(entries) => entries,
                Err(_) => continue,
            };
            let mut all_removed = true;
            for role_entry in role_entries {
                seen += 1;
                if seen > MAX_ENTRIES {
                    tracing::warn!(
                        marker = "MIGRATION_TLS_ORPHAN_SWEEP_BOUND",
                        "migration TLS orphan sweep hit entry bound; remaining entries retained"
                    );
                    all_removed = false;
                    break;
                }
                let Ok(role_entry) = role_entry else {
                    all_removed = false;
                    continue;
                };
                let role = role_entry.file_name().to_string_lossy().into_owned();
                let role_path = role_entry.path();
                if role_required_files(&role).is_none() {
                    tracing::warn!(path = %role_path.display(), "retaining unknown migration TLS role entry during orphan sweep");
                    all_removed = false;
                    continue;
                }
                match remove_dir_confined(&role_path, &migration_path, &role) {
                    Ok(()) => removed += 1,
                    Err(error) => {
                        tracing::warn!(path = %role_path.display(), error = %error, "retaining migration TLS snapshot that could not be safely removed");
                        all_removed = false;
                    }
                }
            }
            if all_removed {
                let _ = std::fs::remove_dir(&migration_path);
            }
        }
        let vm_is_empty = std::fs::read_dir(&vm_path)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(false);
        if vm_is_empty {
            let _ = std::fs::remove_dir(&vm_path);
        }
    }
    Ok(removed)
}

/// Derive the deterministic snapshot path and its confinement root.
pub fn deterministic_tls_dir(
    runtime_dir: &Path,
    vm_id: &str,
    migration_id: &str,
    role: &str,
) -> Result<(PathBuf, PathBuf), MigrationTlsMaterialError> {
    let path = migration_tls_dir(runtime_dir, vm_id, migration_id, role)
        .map_err(MigrationTlsMaterialError::Invalid)?;
    let root = runtime_dir.join("migration-tls");
    Ok((path, root))
}

/// Production `MigrationTlsMaterializer` backed by the committed NodeCache
/// identity generation paths. The cache is read on every call so enrollment
/// or rotation is observed without rebuilding the runtime.
pub struct NodeCacheMigrationTlsMaterializer {
    cache: std::sync::Arc<tokio::sync::Mutex<crate::cache::NodeCache>>,
    runtime_dir: PathBuf,
    migration_advertise_addr: Option<Ipv4Addr>,
}

impl NodeCacheMigrationTlsMaterializer {
    pub fn new(
        cache: std::sync::Arc<tokio::sync::Mutex<crate::cache::NodeCache>>,
        runtime_dir: PathBuf,
        migration_advertise_addr: Option<Ipv4Addr>,
    ) -> Self {
        Self {
            cache,
            runtime_dir,
            migration_advertise_addr,
        }
    }

    fn advertising_addr(&self) -> Result<Ipv4Addr, MigrationTlsMaterialError> {
        self.migration_advertise_addr.ok_or_else(|| {
            MigrationTlsMaterialError::Invalid(
                "migration advertise address is not configured; cannot bind migration TLS identity"
                    .to_string(),
            )
        })
    }
}

#[async_trait]
impl chv_agent_runtime_ch::migration_tls::MigrationTlsMaterializer
    for NodeCacheMigrationTlsMaterializer
{
    async fn materialize(
        &self,
        vm_id: &str,
        migration_id: &str,
        role: &str,
        expected_ca_sha256: &str,
    ) -> Result<PathBuf, ChvError> {
        let identity = {
            let cache = self.cache.lock().await;
            let node_id = cache.node_id.clone();
            let (
                Some(ca),
                Some(client_cert),
                Some(client_key),
                Some(server_cert),
                Some(server_key),
            ) = (
                cache.migration_ca_path.clone(),
                cache.migration_client_certificate_path.clone(),
                cache.migration_client_private_key_path.clone(),
                cache.migration_server_certificate_path.clone(),
                cache.migration_server_private_key_path.clone(),
            )
            else {
                return Err(MigrationTlsMaterialError::Missing(
                    "this node has no committed migration TLS identity generation".to_string(),
                )
                .into_chv_error());
            };
            LocalMigrationTlsIdentity {
                node_id,
                migration_advertise_addr: self
                    .advertising_addr()
                    .map_err(|e| e.into_chv_error())?,
                paths: MigrationTlsIdentityPaths {
                    ca_certificate: PathBuf::from(ca),
                    client_certificate: PathBuf::from(client_cert),
                    client_private_key: PathBuf::from(client_key),
                    server_certificate: PathBuf::from(server_cert),
                    server_private_key: PathBuf::from(server_key),
                },
            }
        };
        let runtime_dir = self.runtime_dir.clone();
        let vm_id = vm_id.to_string();
        let migration_id = migration_id.to_string();
        let role = role.to_string();
        let expected = expected_ca_sha256.to_string();
        let now = chv_common::now_unix_ms();
        tokio::task::spawn_blocking(move || {
            materialize_migration_tls(
                &runtime_dir,
                &vm_id,
                &migration_id,
                &role,
                &identity,
                &expected,
                now,
            )
        })
        .await
        .map_err(|error| ChvError::Internal {
            reason: format!("migration TLS materialization task failed: {error}"),
        })?
        .map_err(MigrationTlsMaterialError::into_chv_error)
    }

    async fn cleanup(&self, tls_dir: &Path, role: &str) {
        let tls_dir = tls_dir.to_path_buf();
        let role = role.to_string();
        let role_for_log = role.clone();
        let root = self.runtime_dir.join("migration-tls");
        let result = tokio::task::spawn_blocking(move || {
            cleanup_materialized_migration_tls(&tls_dir, &root, &role)
        })
        .await;
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(
                    role = %role_for_log,
                    error = %error,
                    "best-effort cleanup of materialized migration TLS snapshot failed"
                );
            }
            Err(error) => {
                tracing::warn!(
                    role = %role_for_log,
                    error = %error,
                    "migration TLS cleanup task failed"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::IpAddr;
    use std::os::unix::fs::PermissionsExt;

    use rcgen::{
        BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose,
        IsCa, KeyPair, SanType,
    };

    struct CertMaterial {
        ca_pem: Vec<u8>,
        ca_key_pem: Vec<u8>,
        client_cert_pem: Vec<u8>,
        client_key_pem: Vec<u8>,
        server_cert_pem: Vec<u8>,
        server_key_pem: Vec<u8>,
    }

    impl CertMaterial {
        fn ca_sha256(&self) -> String {
            let ca_der = first_cert_der(&self.ca_pem, "migration CA").unwrap();
            chv_common::sha256_hex_bytes(&ca_der)
        }
    }

    #[allow(clippy::too_many_arguments, reason = "test certificate mint helper")]
    fn mint(
        _node_id: &str,
        server_ip: Ipv4Addr,
        client_cn: &str,
        client_san: &str,
        client_eku: ExtendedKeyUsagePurpose,
        server_cn: &str,
        server_san: &str,
        server_ip_san: Ipv4Addr,
    ) -> CertMaterial {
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

        let client_key = KeyPair::generate().unwrap();
        let mut client_params = CertificateParams::default();
        client_params.distinguished_name = DistinguishedName::new();
        client_params
            .distinguished_name
            .push(DnType::CommonName, client_cn);
        client_params.subject_alt_names = vec![SanType::DnsName(
            rcgen::string::Ia5String::try_from(client_san).unwrap(),
        )];
        client_params.is_ca = IsCa::NoCa;
        client_params.extended_key_usages = vec![client_eku];
        client_params.serial_number = Some(rcgen::SerialNumber::from(b"client01".to_vec()));
        let client_cert = client_params.signed_by(&client_key, &issuer).unwrap();

        let server_key = KeyPair::generate().unwrap();
        let mut server_params = CertificateParams::default();
        server_params.distinguished_name = DistinguishedName::new();
        server_params
            .distinguished_name
            .push(DnType::CommonName, server_cn);
        server_params.subject_alt_names = vec![
            SanType::DnsName(rcgen::string::Ia5String::try_from(server_san).unwrap()),
            SanType::IpAddress(IpAddr::V4(server_ip_san)),
        ];
        server_params.is_ca = IsCa::NoCa;
        server_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        server_params.serial_number = Some(rcgen::SerialNumber::from(b"server01".to_vec()));
        let server_cert = server_params.signed_by(&server_key, &issuer).unwrap();

        let _ = server_ip;
        CertMaterial {
            ca_pem: ca_cert.pem().into_bytes(),
            ca_key_pem,
            client_cert_pem: client_cert.pem().into_bytes(),
            client_key_pem: client_key.serialize_pem().into_bytes(),
            server_cert_pem: server_cert.pem().into_bytes(),
            server_key_pem: server_key.serialize_pem().into_bytes(),
        }
    }

    fn base_material(node_id: &str, ip: Ipv4Addr) -> CertMaterial {
        mint(
            node_id,
            ip,
            node_id,
            node_id,
            ExtendedKeyUsagePurpose::ClientAuth,
            node_id,
            node_id,
            ip,
        )
    }

    /// Mint a distinct leaf generation under the same committed CA.
    fn mint_same_ca(base: &CertMaterial, serial: &[u8]) -> CertMaterial {
        let ca_pem = std::str::from_utf8(&base.ca_pem).unwrap();
        let ca_key = KeyPair::from_pem(std::str::from_utf8(&base.ca_key_pem).unwrap()).unwrap();
        let issuer = rcgen::Issuer::from_ca_cert_pem(ca_pem, ca_key).unwrap();
        let ip = "10.44.0.11".parse::<IpAddr>().unwrap();
        let client_key = KeyPair::generate().unwrap();
        let mut client_params = CertificateParams::default();
        client_params.distinguished_name = DistinguishedName::new();
        client_params
            .distinguished_name
            .push(DnType::CommonName, "node-a");
        client_params.subject_alt_names = vec![SanType::DnsName(
            rcgen::string::Ia5String::try_from("node-a").unwrap(),
        )];
        client_params.is_ca = IsCa::NoCa;
        client_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        client_params.serial_number = Some(rcgen::SerialNumber::from(serial.to_vec()));
        let client_cert = client_params.signed_by(&client_key, &issuer).unwrap();

        let server_key = KeyPair::generate().unwrap();
        let mut server_params = CertificateParams::default();
        server_params.distinguished_name = DistinguishedName::new();
        server_params
            .distinguished_name
            .push(DnType::CommonName, "node-a");
        server_params.subject_alt_names = vec![
            SanType::DnsName(rcgen::string::Ia5String::try_from("node-a").unwrap()),
            SanType::IpAddress(ip),
        ];
        server_params.is_ca = IsCa::NoCa;
        server_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        server_params.serial_number = Some(rcgen::SerialNumber::from(serial.to_vec()));
        let server_cert = server_params.signed_by(&server_key, &issuer).unwrap();

        CertMaterial {
            ca_pem: base.ca_pem.clone(),
            ca_key_pem: base.ca_key_pem.clone(),
            client_cert_pem: client_cert.pem().into_bytes(),
            client_key_pem: client_key.serialize_pem().into_bytes(),
            server_cert_pem: server_cert.pem().into_bytes(),
            server_key_pem: server_key.serialize_pem().into_bytes(),
        }
    }

    fn write_identity(root: &Path, material: &CertMaterial) -> MigrationTlsIdentityPaths {
        std::fs::create_dir_all(root).unwrap();
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let files = [
            ("migration-ca.crt", material.ca_pem.as_slice()),
            ("migration-client.crt", material.client_cert_pem.as_slice()),
            ("migration-client.key", material.client_key_pem.as_slice()),
            ("migration-server.crt", material.server_cert_pem.as_slice()),
            ("migration-server.key", material.server_key_pem.as_slice()),
        ];
        for (name, bytes) in files {
            let path = root.join(name);
            std::fs::write(&path, bytes).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        MigrationTlsIdentityPaths {
            ca_certificate: root.join("migration-ca.crt"),
            client_certificate: root.join("migration-client.crt"),
            client_private_key: root.join("migration-client.key"),
            server_certificate: root.join("migration-server.crt"),
            server_private_key: root.join("migration-server.key"),
        }
    }

    fn identity(
        node_id: &str,
        addr: &str,
        paths: MigrationTlsIdentityPaths,
    ) -> LocalMigrationTlsIdentity {
        LocalMigrationTlsIdentity {
            node_id: node_id.to_string(),
            migration_advertise_addr: addr.parse().unwrap(),
            paths,
        }
    }

    fn canonical(path: &Path) -> PathBuf {
        path.canonicalize().unwrap()
    }

    fn write_structural_snapshot(role_dir: &Path, role: &str) {
        std::fs::create_dir_all(role_dir).unwrap();
        std::fs::set_permissions(role_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let required = role_required_files(role).unwrap();
        for name in required {
            let path = role_dir.join(name);
            let pem = if name.ends_with("-key.pem") {
                "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n"
            } else {
                "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n"
            };
            std::fs::write(&path, pem).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    #[test]
    fn materialize_publishes_exact_role_snapshots_with_private_modes() {
        let runtime = tempfile::tempdir().unwrap();
        let runtime_root = canonical(runtime.path());
        let id_dir = tempfile::tempdir().unwrap();
        let material = base_material("node-a", "10.44.0.11".parse().unwrap());
        let paths = write_identity(id_dir.path(), &material);
        let id = identity("node-a", "10.44.0.11", paths);
        let now = chv_common::now_unix_ms();
        let ca_fp = material.ca_sha256();

        let source = materialize_migration_tls(
            &runtime_root,
            "vm-1",
            "mig-1",
            MIGRATION_TLS_SOURCE_ROLE,
            &id,
            &ca_fp,
            now,
        )
        .unwrap();
        assert_eq!(
            source,
            runtime_root
                .join("migration-tls")
                .join("vm-1")
                .join("mig-1")
                .join("source")
        );
        let destination = materialize_migration_tls(
            &runtime_root,
            "vm-1",
            "mig-1",
            MIGRATION_TLS_DESTINATION_ROLE,
            &id,
            &ca_fp,
            now,
        )
        .unwrap();

        let proc_uid = std::fs::metadata("/proc/self").unwrap().uid();
        for (dir, expected_files, old_cert, old_key) in [
            (
                &source,
                vec![
                    MIGRATION_TLS_CA_CERT_FILE,
                    MIGRATION_TLS_CLIENT_CERT_FILE,
                    MIGRATION_TLS_CLIENT_KEY_FILE,
                ],
                material.client_cert_pem.as_slice(),
                material.client_key_pem.as_slice(),
            ),
            (
                &destination,
                vec![
                    MIGRATION_TLS_CA_CERT_FILE,
                    MIGRATION_TLS_SERVER_CERT_FILE,
                    MIGRATION_TLS_SERVER_KEY_FILE,
                ],
                material.server_cert_pem.as_slice(),
                material.server_key_pem.as_slice(),
            ),
        ] {
            let meta = std::fs::symlink_metadata(dir).unwrap();
            assert!(meta.is_dir());
            assert_eq!(meta.permissions().mode() & 0o777, 0o700);
            assert_eq!(meta.uid(), proc_uid);
            let mut actual = std::fs::read_dir(dir)
                .unwrap()
                .map(|entry| {
                    let entry = entry.unwrap();
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let file_meta = std::fs::symlink_metadata(entry.path()).unwrap();
                    assert!(file_meta.is_file());
                    assert_eq!(file_meta.permissions().mode() & 0o777, 0o600);
                    assert_eq!(file_meta.uid(), proc_uid);
                    name
                })
                .collect::<Vec<_>>();
            actual.sort();
            let cert_name = expected_files[1];
            let key_name = expected_files[2];
            let mut expected = expected_files;
            expected.sort();
            assert_eq!(actual, expected);
            let ca = std::fs::read(dir.join(MIGRATION_TLS_CA_CERT_FILE)).unwrap();
            assert_eq!(ca, material.ca_pem);
            assert_eq!(std::fs::read(dir.join(cert_name)).unwrap(), old_cert);
            assert_eq!(std::fs::read(dir.join(key_name)).unwrap(), old_key);
        }
        let migration_dir = source.parent().unwrap();
        let entries: Vec<_> = std::fs::read_dir(migration_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries.len(), 2, "no staging leftovers: {entries:?}");
        assert!(entries.contains(&"source".to_string()));
        assert!(entries.contains(&"destination".to_string()));
    }

    #[test]
    fn materialize_rejects_missing_invalid_expired_and_untrusted_material() {
        let runtime = tempfile::tempdir().unwrap();
        let runtime_root = canonical(runtime.path());
        let now = chv_common::now_unix_ms();
        let ip = "10.44.0.11".parse::<Ipv4Addr>().unwrap();

        // Missing identity file: no runtime TLS root is created (fail before publish).
        let id_dir = tempfile::tempdir().unwrap();
        let material = base_material("node-a", ip);
        let mut paths = write_identity(id_dir.path(), &material);
        paths.client_private_key = id_dir.path().join("missing-client.key");
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-missing",
            "mig-missing",
            MIGRATION_TLS_SOURCE_ROLE,
            &identity("node-a", "10.44.0.11", paths),
            &material.ca_sha256(),
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_MISSING);
        assert!(!runtime_root.join("migration-tls").exists());

        // Symlink identity file, group-readable key, and wrong key are invalid.
        let id_dir = tempfile::tempdir().unwrap();
        let material = base_material("node-a", ip);
        let paths = write_identity(id_dir.path(), &material);
        let target = id_dir.path().join("real-ca.crt");
        std::fs::copy(&paths.ca_certificate, &target).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::remove_file(&paths.ca_certificate).unwrap();
        std::os::unix::fs::symlink(&target, &paths.ca_certificate).unwrap();
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-symlink",
            "mig-symlink",
            MIGRATION_TLS_SOURCE_ROLE,
            &identity("node-a", "10.44.0.11", paths),
            &material.ca_sha256(),
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);

        let id_dir = tempfile::tempdir().unwrap();
        let material = base_material("node-a", ip);
        let paths = write_identity(id_dir.path(), &material);
        std::fs::set_permissions(
            &paths.client_private_key,
            std::fs::Permissions::from_mode(0o640),
        )
        .unwrap();
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-mode",
            "mig-mode",
            MIGRATION_TLS_SOURCE_ROLE,
            &identity("node-a", "10.44.0.11", paths),
            &material.ca_sha256(),
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);

        let id_dir = tempfile::tempdir().unwrap();
        let material = base_material("node-a", ip);
        let mut paths = write_identity(id_dir.path(), &material);
        paths.client_private_key = paths.server_private_key.clone();
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-key",
            "mig-key",
            MIGRATION_TLS_SOURCE_ROLE,
            &identity("node-a", "10.44.0.11", paths),
            &material.ca_sha256(),
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);

        // Wrong EKU and DNS SAN mismatch are invalid.
        let wrong_eku = mint(
            "node-a",
            ip,
            "node-a",
            "node-a",
            ExtendedKeyUsagePurpose::ServerAuth,
            "node-a",
            "node-a",
            ip,
        );
        let id_dir = tempfile::tempdir().unwrap();
        let paths = write_identity(id_dir.path(), &wrong_eku);
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-eku",
            "mig-eku",
            MIGRATION_TLS_SOURCE_ROLE,
            &identity("node-a", "10.44.0.11", paths),
            &wrong_eku.ca_sha256(),
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);

        let wrong_san = mint(
            "node-a",
            ip,
            "node-a",
            "node-b",
            ExtendedKeyUsagePurpose::ClientAuth,
            "node-a",
            "node-a",
            ip,
        );
        let id_dir = tempfile::tempdir().unwrap();
        let paths = write_identity(id_dir.path(), &wrong_san);
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-san",
            "mig-san",
            MIGRATION_TLS_SOURCE_ROLE,
            &identity("node-a", "10.44.0.11", paths),
            &wrong_san.ca_sha256(),
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);

        // Wrong CA fingerprint, node bind, and advertise IP are trust mismatches.
        let id_dir = tempfile::tempdir().unwrap();
        let material = base_material("node-a", ip);
        let paths = write_identity(id_dir.path(), &material);
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-ca",
            "mig-ca",
            MIGRATION_TLS_SOURCE_ROLE,
            &identity("node-a", "10.44.0.11", paths),
            &"00".repeat(32),
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_TRUST_MISMATCH);

        let id_dir = tempfile::tempdir().unwrap();
        let paths = write_identity(id_dir.path(), &material);
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-node",
            "mig-node",
            MIGRATION_TLS_SOURCE_ROLE,
            &identity("node-b", "10.44.0.11", paths),
            &material.ca_sha256(),
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_TRUST_MISMATCH);

        let id_dir = tempfile::tempdir().unwrap();
        let paths = write_identity(id_dir.path(), &material);
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-ip",
            "mig-ip",
            MIGRATION_TLS_DESTINATION_ROLE,
            &identity("node-a", "10.44.0.12", paths),
            &material.ca_sha256(),
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_TRUST_MISMATCH);

        // Expired / not-yet-valid material.
        let id_dir = tempfile::tempdir().unwrap();
        let paths = write_identity(id_dir.path(), &material);
        let far_future = now + 3000i64 * 365 * 24 * 3600 * 1000;
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-expired",
            "mig-expired",
            MIGRATION_TLS_SOURCE_ROLE,
            &identity("node-a", "10.44.0.11", paths),
            &material.ca_sha256(),
            far_future,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_EXPIRED);
        assert!(!runtime_root.join("migration-tls").exists());
    }

    #[test]
    fn materialize_rejects_traversal_roles_and_symlinked_root() {
        let runtime = tempfile::tempdir().unwrap();
        let runtime_root = canonical(runtime.path());
        let id_dir = tempfile::tempdir().unwrap();
        let material = base_material("node-a", "10.44.0.11".parse().unwrap());
        let paths = write_identity(id_dir.path(), &material);
        let id = identity("node-a", "10.44.0.11", paths);
        let now = chv_common::now_unix_ms();
        let fp = material.ca_sha256();

        for (vm, mig, role) in [
            ("../escape", "mig-1", "source"),
            ("vm-1", "a/b", "source"),
            ("vm-1", "mig-1", "mystery"),
        ] {
            let err =
                materialize_migration_tls(&runtime_root, vm, mig, role, &id, &fp, now).unwrap_err();
            assert_eq!(
                err.code(),
                MIGRATION_TLS_MATERIAL_INVALID,
                "{vm}/{mig}/{role}"
            );
        }

        let outside = tempfile::tempdir().unwrap();
        let symlink_root = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), symlink_root.path().join("migration-tls"))
            .unwrap();
        let err = materialize_migration_tls(
            &canonical(symlink_root.path()),
            "vm-1",
            "mig-1",
            MIGRATION_TLS_SOURCE_ROLE,
            &id,
            &fp,
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
    }

    #[test]
    fn materialize_revalidates_existing_snapshots_without_overwriting() {
        let runtime = tempfile::tempdir().unwrap();
        let runtime_root = canonical(runtime.path());
        let id_dir = tempfile::tempdir().unwrap();
        let material = base_material("node-a", "10.44.0.11".parse().unwrap());
        let paths = write_identity(id_dir.path(), &material);
        let id = identity("node-a", "10.44.0.11", paths);
        let now = chv_common::now_unix_ms();
        let fp = material.ca_sha256();

        let source = materialize_migration_tls(
            &runtime_root,
            "vm-1",
            "mig-1",
            MIGRATION_TLS_SOURCE_ROLE,
            &id,
            &fp,
            now,
        )
        .unwrap();
        let original_cert = std::fs::read(source.join(MIGRATION_TLS_CLIENT_CERT_FILE)).unwrap();

        // Replay with the same identity succeeds without rewriting.
        let replay = materialize_migration_tls(
            &runtime_root,
            "vm-1",
            "mig-1",
            MIGRATION_TLS_SOURCE_ROLE,
            &id,
            &fp,
            now,
        )
        .unwrap();
        assert_eq!(replay, source);
        assert_eq!(
            std::fs::read(source.join(MIGRATION_TLS_CLIENT_CERT_FILE)).unwrap(),
            original_cert
        );

        // Replay with a different expected CA refuses and leaves the snapshot intact.
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-1",
            "mig-1",
            MIGRATION_TLS_SOURCE_ROLE,
            &id,
            &"ff".repeat(32),
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_TRUST_MISMATCH);
        assert_eq!(
            std::fs::read(source.join(MIGRATION_TLS_CLIENT_CERT_FILE)).unwrap(),
            original_cert
        );

        // A tampered/non-conforming existing directory fails revalidation and is
        // not overwritten or repaired silently.
        let extra = source.join("unexpected.pem");
        std::fs::write(&extra, "x").unwrap();
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-1",
            "mig-1",
            MIGRATION_TLS_SOURCE_ROLE,
            &id,
            &fp,
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        assert!(extra.exists());
        std::fs::remove_file(&extra).unwrap();
    }

    #[test]
    fn materialize_publish_failure_removes_staging_directory() {
        let runtime = tempfile::tempdir().unwrap();
        let runtime_root = canonical(runtime.path());
        let id_dir = tempfile::tempdir().unwrap();
        let material = base_material("node-a", "10.44.0.11".parse().unwrap());
        let paths = write_identity(id_dir.path(), &material);
        let id = identity("node-a", "10.44.0.11", paths);
        let now = chv_common::now_unix_ms();
        let fp = material.ca_sha256();
        let final_dir = runtime_root
            .join("migration-tls")
            .join("vm-publish-fail")
            .join("mig-publish-fail")
            .join("source");

        let err = materialize_migration_tls_with_publish(
            &runtime_root,
            "vm-publish-fail",
            "mig-publish-fail",
            MIGRATION_TLS_SOURCE_ROLE,
            &id,
            &fp,
            now,
            |staging_dir, _final_dir| {
                // The complete role file set has been written and validated
                // into the sibling staging directory at this point.
                assert!(staging_dir.join(MIGRATION_TLS_CA_CERT_FILE).is_file());
                assert!(staging_dir.join(MIGRATION_TLS_CLIENT_CERT_FILE).is_file());
                assert!(staging_dir.join(MIGRATION_TLS_CLIENT_KEY_FILE).is_file());
                Err(MigrationTlsMaterialError::Invalid(
                    "injected publish failure after staging".to_string(),
                ))
            },
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        assert!(
            !final_dir.exists(),
            "failed publish must never expose a final migration TLS snapshot"
        );
        let migration_dir = final_dir.parent().unwrap();
        let leftovers: Vec<_> = std::fs::read_dir(migration_dir)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        assert!(
            leftovers.is_empty(),
            "failed materialization must remove partial/staging directories: {leftovers:?}"
        );
    }

    #[test]
    fn cleanup_is_confined_and_prunes_empty_parents() {
        let runtime = tempfile::tempdir().unwrap();
        let runtime_root = canonical(runtime.path());
        let root = runtime_root.join("migration-tls");
        let id_dir = tempfile::tempdir().unwrap();
        let material = base_material("node-a", "10.44.0.11".parse().unwrap());
        let paths = write_identity(id_dir.path(), &material);
        let id = identity("node-a", "10.44.0.11", paths);
        let now = chv_common::now_unix_ms();
        let fp = material.ca_sha256();

        let source = materialize_migration_tls(
            &runtime_root,
            "vm-1",
            "mig-1",
            MIGRATION_TLS_SOURCE_ROLE,
            &id,
            &fp,
            now,
        )
        .unwrap();
        let destination = materialize_migration_tls(
            &runtime_root,
            "vm-1",
            "mig-1",
            MIGRATION_TLS_DESTINATION_ROLE,
            &id,
            &fp,
            now,
        )
        .unwrap();
        cleanup_materialized_migration_tls(&source, &root, MIGRATION_TLS_SOURCE_ROLE).unwrap();
        assert!(!source.exists());
        assert!(destination.exists(), "other role snapshot must survive");
        cleanup_materialized_migration_tls(&destination, &root, MIGRATION_TLS_DESTINATION_ROLE)
            .unwrap();
        assert!(!destination.exists());
        assert!(!runtime_root.join("migration-tls/vm-1/mig-1").exists());
        assert!(!runtime_root.join("migration-tls/vm-1").exists());
        assert!(root.exists(), "root itself is retained");

        // Unexpected entry inside a snapshot: refused and retained.
        let source = materialize_migration_tls(
            &runtime_root,
            "vm-2",
            "mig-2",
            MIGRATION_TLS_SOURCE_ROLE,
            &id,
            &fp,
            now,
        )
        .unwrap();
        let foreign = source.join("foreign.pem");
        std::fs::write(&foreign, "x").unwrap();
        let err = cleanup_materialized_migration_tls(&source, &root, MIGRATION_TLS_SOURCE_ROLE)
            .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        assert!(foreign.exists());
        assert!(source.exists());

        // Symlink snapshot path: refused and target retained.
        let target_dir = runtime_root.join("migration-tls/vm-3/mig-3/source");
        write_structural_snapshot(&target_dir, MIGRATION_TLS_SOURCE_ROLE);
        let link_parent = runtime_root.join("migration-tls/vm-link/mig-link");
        std::fs::create_dir_all(&link_parent).unwrap();
        let link = link_parent.join("source");
        std::os::unix::fs::symlink(&target_dir, &link).unwrap();
        let err = cleanup_materialized_migration_tls(&link, &root, MIGRATION_TLS_SOURCE_ROLE)
            .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        assert!(target_dir.exists());
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());

        // Path outside the declared root: refused and retained.
        let outside = tempfile::tempdir().unwrap();
        let outside_source = outside.path().join("source");
        write_structural_snapshot(&outside_source, MIGRATION_TLS_SOURCE_ROLE);
        let err =
            cleanup_materialized_migration_tls(&outside_source, &root, MIGRATION_TLS_SOURCE_ROLE)
                .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        assert!(outside_source.exists());
    }

    #[test]
    fn rotation_isolation_preserves_old_snapshots() {
        let runtime = tempfile::tempdir().unwrap();
        let runtime_root = canonical(runtime.path());
        let root = runtime_root.join("migration-tls");
        let now = chv_common::now_unix_ms();
        let ip = "10.44.0.11".parse::<Ipv4Addr>().unwrap();

        let old_dir = tempfile::tempdir().unwrap();
        let old = base_material("node-a", ip);
        let old_paths = write_identity(old_dir.path(), &old);
        let old_id = identity("node-a", "10.44.0.11", old_paths);
        let old_source = materialize_migration_tls(
            &runtime_root,
            "vm-1",
            "mig-old",
            MIGRATION_TLS_SOURCE_ROLE,
            &old_id,
            &old.ca_sha256(),
            now,
        )
        .unwrap();

        let new_dir = tempfile::tempdir().unwrap();
        let new = base_material("node-a", ip);
        let new_paths = write_identity(new_dir.path(), &new);
        let new_id = identity("node-a", "10.44.0.11", new_paths);
        let new_source = materialize_migration_tls(
            &runtime_root,
            "vm-1",
            "mig-new",
            MIGRATION_TLS_SOURCE_ROLE,
            &new_id,
            &new.ca_sha256(),
            now,
        )
        .unwrap();

        assert_eq!(
            std::fs::read(old_source.join(MIGRATION_TLS_CLIENT_CERT_FILE)).unwrap(),
            old.client_cert_pem
        );
        assert_eq!(
            std::fs::read(new_source.join(MIGRATION_TLS_CLIENT_CERT_FILE)).unwrap(),
            new.client_cert_pem
        );
        assert_ne!(old.client_cert_pem, new.client_cert_pem);

        // Rotating the live identity does not rewrite an existing migration's
        // snapshot and a mismatched CA refuses replay.
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-1",
            "mig-old",
            MIGRATION_TLS_SOURCE_ROLE,
            &new_id,
            &new.ca_sha256(),
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_TRUST_MISMATCH);
        assert_eq!(
            std::fs::read(old_source.join(MIGRATION_TLS_CLIENT_CERT_FILE)).unwrap(),
            old.client_cert_pem
        );

        // The newer snapshot's materialization and cleanup never mutated the
        // older pinned snapshot's independent files.
        assert_eq!(
            std::fs::read(old_source.join(MIGRATION_TLS_CLIENT_CERT_FILE)).unwrap(),
            old.client_cert_pem
        );
        cleanup_materialized_migration_tls(&old_source, &root, MIGRATION_TLS_SOURCE_ROLE).unwrap();
        assert!(!old_source.exists());
        assert!(new_source.exists(), "newer migration snapshot must survive");
        assert_eq!(
            std::fs::read(new_source.join(MIGRATION_TLS_CLIENT_CERT_FILE)).unwrap(),
            new.client_cert_pem
        );
    }

    #[test]
    fn orphan_sweep_removes_only_unreferenced_role_snapshots() {
        let runtime = tempfile::tempdir().unwrap();
        let runtime_root = canonical(runtime.path());
        let root = runtime_root.join("migration-tls");

        // Live VM: retained even though no active migration references it.
        let live = root.join("vm-live/mig-old/source");
        write_structural_snapshot(&live, MIGRATION_TLS_SOURCE_ROLE);
        // Active migration: retained even though the VM is not marked live.
        let active_source = root.join("vm-active/mig-active/source");
        let active_dest = root.join("vm-active/mig-active/destination");
        write_structural_snapshot(&active_source, MIGRATION_TLS_SOURCE_ROLE);
        write_structural_snapshot(&active_dest, MIGRATION_TLS_DESTINATION_ROLE);
        // Orphan migration: both role snapshots and empty parents removed.
        let orphan_source = root.join("vm-orphan/mig-orphan/source");
        let orphan_dest = root.join("vm-orphan/mig-orphan/destination");
        write_structural_snapshot(&orphan_source, MIGRATION_TLS_SOURCE_ROLE);
        write_structural_snapshot(&orphan_dest, MIGRATION_TLS_DESTINATION_ROLE);
        // Unknown role entry: retained non-destructively.
        let unknown_role = root.join("vm-unknown/mig-unknown/mystery");
        std::fs::create_dir_all(&unknown_role).unwrap();
        let unknown_file = unknown_role.join("note.pem");
        std::fs::write(&unknown_file, "x").unwrap();
        // Symlinked VM entry: retained and target untouched.
        let external = tempfile::tempdir().unwrap();
        let external_role = external.path().join("source");
        write_structural_snapshot(&external_role, MIGRATION_TLS_SOURCE_ROLE);
        let symlink_vm = root.join("vm-link");
        std::os::unix::fs::symlink(external.path(), &symlink_vm).unwrap();
        // Dirty orphan role: unexpected entry blocks removal.
        let dirty_role = root.join("vm-dirty/mig-dirty/source");
        write_structural_snapshot(&dirty_role, MIGRATION_TLS_SOURCE_ROLE);
        let dirty_extra = dirty_role.join("foreign.pem");
        std::fs::write(&dirty_extra, "x").unwrap();

        let mut active = BTreeSet::new();
        active.insert(("vm-active".to_string(), "mig-active".to_string()));
        let mut live_vms = BTreeSet::new();
        live_vms.insert("vm-live".to_string());
        let removed = sweep_orphaned_migration_tls(&runtime_root, &active, &live_vms).unwrap();
        assert_eq!(removed, 2, "only the two pure orphan role snapshots");
        assert!(live.exists());
        assert!(active_source.exists());
        assert!(active_dest.exists());
        assert!(!orphan_source.exists());
        assert!(!orphan_dest.exists());
        assert!(!runtime_root.join("migration-tls/vm-orphan").exists());
        assert!(unknown_role.exists());
        assert!(unknown_file.exists());
        assert!(std::fs::symlink_metadata(&symlink_vm)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(external_role.exists());
        assert!(dirty_role.exists());
        assert!(dirty_extra.exists());

        // No root directory is a clean no-op.
        let empty_runtime = tempfile::tempdir().unwrap();
        assert_eq!(
            sweep_orphaned_migration_tls(
                &canonical(empty_runtime.path()),
                &BTreeSet::new(),
                &BTreeSet::new()
            )
            .unwrap(),
            0
        );
    }

    #[test]
    fn materialize_rejects_hardlinked_identity_and_snapshot_files() {
        let runtime = tempfile::tempdir().unwrap();
        let runtime_root = canonical(runtime.path());
        let now = chv_common::now_unix_ms();
        let ip = "10.44.0.11".parse::<Ipv4Addr>().unwrap();

        // Hard-linked identity file (nlink != 1) is rejected.
        let id_dir = tempfile::tempdir().unwrap();
        let material = base_material("node-a", ip);
        let paths = write_identity(id_dir.path(), &material);
        let linked = id_dir.path().join("client-cert-hardlink.pem");
        std::fs::hard_link(&paths.client_certificate, &linked).unwrap();
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-hard-id",
            "mig-hard-id",
            MIGRATION_TLS_SOURCE_ROLE,
            &identity("node-a", "10.44.0.11", paths.clone()),
            &material.ca_sha256(),
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        assert!(!runtime_root.join("migration-tls").exists());
        std::fs::remove_file(&linked).unwrap();

        // A materialized snapshot file with an extra hard link is rejected on replay.
        let source = materialize_migration_tls(
            &runtime_root,
            "vm-hard-snap",
            "mig-hard-snap",
            MIGRATION_TLS_SOURCE_ROLE,
            &identity("node-a", "10.44.0.11", paths),
            &material.ca_sha256(),
            now,
        )
        .unwrap();
        let snapshot_link = runtime_root.join("snapshot-hardlink.pem");
        std::fs::hard_link(source.join(MIGRATION_TLS_CLIENT_CERT_FILE), &snapshot_link).unwrap();
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-hard-snap",
            "mig-hard-snap",
            MIGRATION_TLS_SOURCE_ROLE,
            &identity(
                "node-a",
                "10.44.0.11",
                write_identity(id_dir.path(), &material),
            ),
            &material.ca_sha256(),
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        assert!(source.exists());
        std::fs::remove_file(&snapshot_link).unwrap();
    }

    #[test]
    fn materialize_rejects_symlinked_snapshot_role_and_entries() {
        let runtime = tempfile::tempdir().unwrap();
        let runtime_root = canonical(runtime.path());
        let now = chv_common::now_unix_ms();
        let ip = "10.44.0.11".parse::<Ipv4Addr>().unwrap();
        let id_dir = tempfile::tempdir().unwrap();
        let material = base_material("node-a", ip);
        let paths = write_identity(id_dir.path(), &material);
        let id = identity("node-a", "10.44.0.11", paths.clone());
        let fp = material.ca_sha256();

        // Replace the final role directory with a symlink to a valid snapshot
        // outside the confinement root; replay must refuse and leave the target.
        let external = tempfile::tempdir().unwrap();
        let external_source = external.path().join("migration-tls/vm-1/mig-x/source");
        let external_identity = identity(
            "node-a",
            "10.44.0.11",
            write_identity(external.path(), &material),
        );
        materialize_migration_tls(
            external.path(),
            "vm-1",
            "mig-x",
            MIGRATION_TLS_SOURCE_ROLE,
            &external_identity,
            &fp,
            now,
        )
        .unwrap();
        let link_migration_dir = runtime_root.join("migration-tls/vm-link/mig-link");
        std::fs::create_dir_all(&link_migration_dir).unwrap();
        std::fs::set_permissions(
            link_migration_dir.parent().unwrap(),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        std::fs::set_permissions(&link_migration_dir, std::fs::Permissions::from_mode(0o700))
            .unwrap();
        std::os::unix::fs::symlink(&external_source, link_migration_dir.join("source")).unwrap();
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-link",
            "mig-link",
            MIGRATION_TLS_SOURCE_ROLE,
            &id,
            &fp,
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        assert!(external_source.exists());

        // Symlinked file inside an otherwise valid role snapshot is refused.
        let source = materialize_migration_tls(
            &runtime_root,
            "vm-file-link",
            "mig-file-link",
            MIGRATION_TLS_SOURCE_ROLE,
            &id,
            &fp,
            now,
        )
        .unwrap();
        let real = runtime_root.join("real-client-cert.pem");
        std::fs::copy(source.join(MIGRATION_TLS_CLIENT_CERT_FILE), &real).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::remove_file(source.join(MIGRATION_TLS_CLIENT_CERT_FILE)).unwrap();
        std::os::unix::fs::symlink(&real, source.join(MIGRATION_TLS_CLIENT_CERT_FILE)).unwrap();
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-file-link",
            "mig-file-link",
            MIGRATION_TLS_SOURCE_ROLE,
            &id,
            &fp,
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        assert!(
            std::fs::symlink_metadata(source.join(MIGRATION_TLS_CLIENT_CERT_FILE))
                .unwrap()
                .file_type()
                .is_symlink()
        );

        // Symlinked intermediate vm/migration directory is rejected without
        // creating anything outside the root.
        let outside = tempfile::tempdir().unwrap();
        let vm_link = runtime_root.join("migration-tls/vm-intermediate");
        std::os::unix::fs::symlink(outside.path(), &vm_link).unwrap();
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-intermediate",
            "mig-1",
            MIGRATION_TLS_SOURCE_ROLE,
            &id,
            &fp,
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
    }

    #[test]
    fn materialize_rejects_wrong_snapshot_modes_extra_and_wrong_role_files() {
        let runtime = tempfile::tempdir().unwrap();
        let runtime_root = canonical(runtime.path());
        let now = chv_common::now_unix_ms();
        let ip = "10.44.0.11".parse::<Ipv4Addr>().unwrap();
        let id_dir = tempfile::tempdir().unwrap();
        let material = base_material("node-a", ip);
        let paths = write_identity(id_dir.path(), &material);
        let id = identity("node-a", "10.44.0.11", paths.clone());
        let fp = material.ca_sha256();

        let source = materialize_migration_tls(
            &runtime_root,
            "vm-1",
            "mig-1",
            MIGRATION_TLS_SOURCE_ROLE,
            &id,
            &fp,
            now,
        )
        .unwrap();

        // Snapshot directory with overly broad mode is rejected.
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o755)).unwrap();
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-1",
            "mig-1",
            MIGRATION_TLS_SOURCE_ROLE,
            &id,
            &fp,
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o700)).unwrap();

        // Snapshot file with overly broad mode is rejected.
        let key = source.join(MIGRATION_TLS_CLIENT_KEY_FILE);
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o640)).unwrap();
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-1",
            "mig-1",
            MIGRATION_TLS_SOURCE_ROLE,
            &id,
            &fp,
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();

        // Source role validation rejects a destination-role file set even when
        // every individual file is itself valid role material.
        let dest_files = BTreeMap::from([
            (
                MIGRATION_TLS_CA_CERT_FILE.to_string(),
                material.ca_pem.clone(),
            ),
            (
                MIGRATION_TLS_SERVER_CERT_FILE.to_string(),
                material.server_cert_pem.clone(),
            ),
            (
                MIGRATION_TLS_SERVER_KEY_FILE.to_string(),
                material.server_key_pem.clone(),
            ),
        ]);
        let err = validate_role_material(
            MIGRATION_TLS_SOURCE_ROLE,
            &dest_files,
            "node-a",
            &fp,
            ip,
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);

        // Replacing the snapshot contents with the other role's schema fails
        // replay as missing/unexpected files.
        std::fs::remove_file(source.join(MIGRATION_TLS_CLIENT_CERT_FILE)).unwrap();
        std::fs::remove_file(source.join(MIGRATION_TLS_CLIENT_KEY_FILE)).unwrap();
        for (name, bytes) in [
            (
                MIGRATION_TLS_SERVER_CERT_FILE,
                material.server_cert_pem.as_slice(),
            ),
            (
                MIGRATION_TLS_SERVER_KEY_FILE,
                material.server_key_pem.as_slice(),
            ),
        ] {
            let path = source.join(name);
            std::fs::write(&path, bytes).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-1",
            "mig-1",
            MIGRATION_TLS_SOURCE_ROLE,
            &id,
            &fp,
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        assert!(!source.join(MIGRATION_TLS_CLIENT_CERT_FILE).exists());
    }

    #[test]
    fn replay_rejects_stale_same_ca_leaf_generation_and_keeps_snapshot() {
        let runtime = tempfile::tempdir().unwrap();
        let runtime_root = canonical(runtime.path());
        let now = chv_common::now_unix_ms();
        let ip = "10.44.0.11".parse::<Ipv4Addr>().unwrap();
        let old_dir = tempfile::tempdir().unwrap();
        let old = base_material("node-a", ip);
        let old_paths = write_identity(old_dir.path(), &old);
        let fp = old.ca_sha256();
        let source = materialize_migration_tls(
            &runtime_root,
            "vm-stale",
            "mig-stale",
            MIGRATION_TLS_SOURCE_ROLE,
            &identity("node-a", "10.44.0.11", old_paths),
            &fp,
            now,
        )
        .unwrap();
        let old_cert = std::fs::read(source.join(MIGRATION_TLS_CLIENT_CERT_FILE)).unwrap();

        // Same CA, fresh leaf generation (different serial and keys): replay
        // must fail closed rather than reusing the stale same-CA snapshot.
        let new = mint_same_ca(&old, b"client02");
        assert_eq!(new.ca_sha256(), fp);
        assert_ne!(new.client_cert_pem, old.client_cert_pem);
        let new_dir = tempfile::tempdir().unwrap();
        let new_paths = write_identity(new_dir.path(), &new);
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-stale",
            "mig-stale",
            MIGRATION_TLS_SOURCE_ROLE,
            &identity("node-a", "10.44.0.11", new_paths),
            &fp,
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        assert_eq!(
            std::fs::read(source.join(MIGRATION_TLS_CLIENT_CERT_FILE)).unwrap(),
            old_cert
        );
    }

    #[test]
    fn materialize_enforces_ca_and_leaf_basic_constraints() {
        let runtime = tempfile::tempdir().unwrap();
        let runtime_root = canonical(runtime.path());
        let now = chv_common::now_unix_ms();
        let ip = "10.44.0.11".parse::<Ipv4Addr>().unwrap();
        let base = base_material("node-a", ip);

        // CA certificate with basicConstraints CA=false (or absent) is rejected.
        let id_dir = tempfile::tempdir().unwrap();
        let paths = write_identity(id_dir.path(), &base);
        let bad_ca_key = KeyPair::generate().unwrap();
        let mut bad_ca_params = CertificateParams::default();
        bad_ca_params.distinguished_name = DistinguishedName::new();
        bad_ca_params
            .distinguished_name
            .push(DnType::CommonName, "migration-ca");
        bad_ca_params.is_ca = IsCa::NoCa;
        let bad_ca_cert = bad_ca_params.self_signed(&bad_ca_key).unwrap();
        let bad_ca_pem = bad_ca_cert.pem().into_bytes();
        std::fs::write(&paths.ca_certificate, &bad_ca_pem).unwrap();
        std::fs::set_permissions(
            &paths.ca_certificate,
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        let bad_ca_fp =
            chv_common::sha256_hex_bytes(&first_cert_der(&bad_ca_pem, "migration CA").unwrap());
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-ca-flag",
            "mig-ca-flag",
            MIGRATION_TLS_SOURCE_ROLE,
            &identity("node-a", "10.44.0.11", paths),
            &bad_ca_fp,
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);

        // Leaf certificate with basicConstraints CA=true is rejected.
        let id_dir = tempfile::tempdir().unwrap();
        let bad_leaf = mint_same_ca(&base, b"client03");
        let paths = write_identity(id_dir.path(), &bad_leaf);
        let ca_key = KeyPair::from_pem(std::str::from_utf8(&base.ca_key_pem).unwrap()).unwrap();
        let issuer =
            rcgen::Issuer::from_ca_cert_pem(std::str::from_utf8(&base.ca_pem).unwrap(), ca_key)
                .unwrap();
        let leaf_key = KeyPair::generate().unwrap();
        let mut leaf_params = CertificateParams::default();
        leaf_params.distinguished_name = DistinguishedName::new();
        leaf_params
            .distinguished_name
            .push(DnType::CommonName, "node-a");
        leaf_params.subject_alt_names = vec![SanType::DnsName(
            rcgen::string::Ia5String::try_from("node-a").unwrap(),
        )];
        leaf_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        let leaf_cert = leaf_params.signed_by(&leaf_key, &issuer).unwrap();
        std::fs::write(&paths.client_certificate, leaf_cert.pem()).unwrap();
        std::fs::set_permissions(
            &paths.client_certificate,
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        std::fs::write(&paths.client_private_key, leaf_key.serialize_pem()).unwrap();
        std::fs::set_permissions(
            &paths.client_private_key,
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        let err = materialize_migration_tls(
            &runtime_root,
            "vm-leaf-ca",
            "mig-leaf-ca",
            MIGRATION_TLS_SOURCE_ROLE,
            &identity("node-a", "10.44.0.11", paths),
            &base.ca_sha256(),
            now,
        )
        .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
    }

    #[test]
    fn validate_config_fields_delegates_contract() {
        let fp = "a".repeat(64);
        assert_eq!(
            validate_migration_tls_config(
                "tcp://10.44.0.12:49152",
                chv_common::migration_tls::MIGRATION_STREAM_SECURITY_TLS_REQUIRED,
                &fp
            )
            .unwrap(),
            Some(fp.clone())
        );
        assert_eq!(
            validate_migration_tls_config("unix:/run/chv/mig.sock", 0, "").unwrap(),
            None
        );
        assert_eq!(
            validate_migration_tls_config("tcp://10.44.0.12:49152", 0, &fp)
                .unwrap_err()
                .code(),
            MIGRATION_TLS_UNSUPPORTED
        );
        assert_eq!(
            validate_migration_tls_config(
                "tcp://10.44.0.12:49152",
                chv_common::migration_tls::MIGRATION_STREAM_SECURITY_TLS_REQUIRED,
                ""
            )
            .unwrap_err()
            .code(),
            MIGRATION_TLS_MATERIAL_MISSING
        );
        assert_eq!(
            validate_migration_tls_config(
                "unix:/run/chv/mig.sock",
                chv_common::migration_tls::MIGRATION_STREAM_SECURITY_TLS_REQUIRED,
                &fp
            )
            .unwrap_err()
            .code(),
            MIGRATION_TLS_MATERIAL_INVALID
        );
    }

    #[tokio::test]
    async fn node_cache_materializer_reads_generation_and_maps_errors() {
        use chv_agent_runtime_ch::migration_tls::MigrationTlsMaterializer as _;

        let runtime = tempfile::tempdir().unwrap();
        let runtime_root = canonical(runtime.path());
        let id_dir = tempfile::tempdir().unwrap();
        let material = base_material("node-a", "10.44.0.11".parse().unwrap());
        let paths = write_identity(id_dir.path(), &material);

        let cache = crate::cache::NodeCache::new("node-a");
        let cache = std::sync::Arc::new(tokio::sync::Mutex::new(cache));
        let missing_materializer = NodeCacheMigrationTlsMaterializer::new(
            cache.clone(),
            runtime_root.clone(),
            Some("10.44.0.11".parse().unwrap()),
        );
        let err = missing_materializer
            .materialize(
                "vm-1",
                "mig-1",
                MIGRATION_TLS_SOURCE_ROLE,
                &material.ca_sha256(),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ChvError::Precondition { ref code, .. } if code == MIGRATION_TLS_MATERIAL_MISSING
        ));

        {
            let mut cache = cache.lock().await;
            cache.migration_ca_path = Some(paths.ca_certificate.to_string_lossy().into_owned());
            cache.migration_client_certificate_path =
                Some(paths.client_certificate.to_string_lossy().into_owned());
            cache.migration_client_private_key_path =
                Some(paths.client_private_key.to_string_lossy().into_owned());
            cache.migration_server_certificate_path =
                Some(paths.server_certificate.to_string_lossy().into_owned());
            cache.migration_server_private_key_path =
                Some(paths.server_private_key.to_string_lossy().into_owned());
        }

        let no_addr =
            NodeCacheMigrationTlsMaterializer::new(cache.clone(), runtime_root.clone(), None);
        let err = no_addr
            .materialize(
                "vm-1",
                "mig-1",
                MIGRATION_TLS_SOURCE_ROLE,
                &material.ca_sha256(),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ChvError::Precondition { ref code, .. } if code == MIGRATION_TLS_MATERIAL_INVALID
        ));

        let materializer = NodeCacheMigrationTlsMaterializer::new(
            cache,
            runtime_root.clone(),
            Some("10.44.0.11".parse().unwrap()),
        );
        let dir = materializer
            .materialize(
                "vm-1",
                "mig-1",
                MIGRATION_TLS_SOURCE_ROLE,
                &material.ca_sha256(),
            )
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(dir.join(MIGRATION_TLS_CLIENT_CERT_FILE)).unwrap(),
            material.client_cert_pem
        );
        materializer.cleanup(&dir, MIGRATION_TLS_SOURCE_ROLE).await;
        assert!(!dir.exists());
    }
}

//! Startup validation for the control plane's TCP dispatch identity
//! (`[agent_transport.tls]`, ADR-029 §3).
//!
//! A TCP or multi-host control plane authenticates to every agent with one
//! client certificate. If that material is wrong, the failure would otherwise
//! surface per dispatch — as an opaque mTLS dial error for every node — instead
//! of at startup. [`validate_dispatch_tls`] therefore reads all three files,
//! parses the node CA, builds the rustls client configuration (which proves the
//! private key matches the certificate), and enforces the identity contract:
//! the subject CN is exactly `chv-controlplane-client` and EKU is `clientAuth`.
//! A DNS SAN carrying that name is not sufficient: the agent authorizes on the
//! subject CN only, so a SAN-only certificate would pass startup and then fail
//! every dispatch.
//!
//! Every rejection is a stable, operator-greppable string prefixed with
//! [`ERROR_PREFIX`] that names the configuration field and file path.

use chv_config::AgentTransportTlsConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use std::path::Path;

/// Stable prefix for every dispatch-identity rejection.
pub const ERROR_PREFIX: &str = "agent_transport.tls:";

/// The one CN a control-plane dispatch client must carry.
pub const DISPATCH_CLIENT_COMMON_NAME: &str = "chv-controlplane-client";

/// Facts extracted from the validated client leaf.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchIdentityFacts {
    /// Subject common name, when present. This is the authoritative identity.
    pub common_name: Option<String>,
    /// DNS subject alternative names, in certificate order. Reported in
    /// rejection messages; a SAN never satisfies the dispatch identity.
    pub dns_sans: Vec<String>,
    /// Whether `extendedKeyUsage` contains `clientAuth`.
    pub client_auth_eku: bool,
}

impl DispatchIdentityFacts {
    /// True when the identity contract is met: the subject CN equals the
    /// control-plane client name and the leaf is `clientAuth`.
    pub fn is_valid(&self) -> bool {
        self.client_auth_eku && self.common_name.as_deref() == Some(DISPATCH_CLIENT_COMMON_NAME)
    }
}

/// Read and validate the three `[agent_transport.tls]` files.
///
/// This is the entry point called from control-plane startup before any
/// manager is built. Any failure is fatal: a bad dispatch identity must not
/// become a per-node dial failure.
pub async fn validate_dispatch_tls(
    tls: &AgentTransportTlsConfig,
) -> Result<DispatchIdentityFacts, String> {
    let client_cert = read_pem(
        &tls.client_cert_path,
        "agent_transport.tls.client_cert_path",
    )
    .await?;
    let client_key = read_pem(&tls.client_key_path, "agent_transport.tls.client_key_path").await?;
    let ca_cert = read_pem(&tls.ca_cert_path, "agent_transport.tls.ca_cert_path").await?;
    validate_dispatch_identity_material(&client_cert, &client_key, &ca_cert)
}

/// Pure validation over the already-read PEM bytes.
pub fn validate_dispatch_identity_material(
    client_cert_pem: &[u8],
    client_key_pem: &[u8],
    ca_cert_pem: &[u8],
) -> Result<DispatchIdentityFacts, String> {
    if is_blank(client_cert_pem) {
        return Err(format!(
            "{ERROR_PREFIX} client_cert_path is empty; it must contain the \
             {DISPATCH_CLIENT_COMMON_NAME} client certificate"
        ));
    }
    if is_blank(client_key_pem) {
        return Err(format!(
            "{ERROR_PREFIX} client_key_path is empty; it must contain the private key for the \
             {DISPATCH_CLIENT_COMMON_NAME} client certificate"
        ));
    }
    if is_blank(ca_cert_pem) {
        return Err(format!(
            "{ERROR_PREFIX} ca_cert_path is empty; it must contain the node CA that signs agent \
             node-server certificates"
        ));
    }

    let facts = parse_client_identity(client_cert_pem)?;
    if !facts.client_auth_eku {
        return Err(format!(
            "{ERROR_PREFIX} client_cert_path certificate must include an extendedKeyUsage \
             extension containing clientAuth (1.3.6.1.5.5.7.3.2) (ADR-029 §3)"
        ));
    }
    if facts.common_name.as_deref() != Some(DISPATCH_CLIENT_COMMON_NAME) {
        return Err(format!(
            "{ERROR_PREFIX} client_cert_path certificate subject CN must be exactly \
             {DISPATCH_CLIENT_COMMON_NAME:?}; found CN {:?}, DNS SANs {:?} (ADR-029 §3; a \
             DNS SAN alone is rejected by the agent, so it cannot satisfy this contract)",
            facts.common_name, facts.dns_sans
        ));
    }

    ensure_node_ca(ca_cert_pem)?;
    // Building the client config proves the key parses and matches the
    // certificate (rustls compares SubjectPublicKeyInfo), so a mismatched pair
    // cannot reach the first dispatch.
    build_client_config(client_cert_pem, client_key_pem, ca_cert_pem)?;
    Ok(facts)
}

/// Refuse a node CA that is not a CA certificate. `rustls::RootCertStore`
/// accepts a leaf as a trust anchor; that would make the CP trust the wrong
/// kind of object and mask a path mix-up.
fn ensure_node_ca(ca_cert_pem: &[u8]) -> Result<(), String> {
    use x509_parser::prelude::*;

    let der = first_certificate_der(ca_cert_pem, "agent_transport.tls.ca_cert_path")?;
    let (_, cert) = X509Certificate::from_der(&der).map_err(|e| {
        format!("{ERROR_PREFIX} ca_cert_path is not a valid X.509 certificate: {e}")
    })?;
    let is_ca = matches!(
        cert.basic_constraints(),
        Ok(Some(extension)) if extension.value.ca
    );
    if !is_ca {
        return Err(format!(
            "{ERROR_PREFIX} ca_cert_path certificate is not a CA (basicConstraints CA is not \
             asserted); it must be the node CA that signs agent node-server certificates"
        ));
    }
    Ok(())
}

fn parse_client_identity(client_cert_pem: &[u8]) -> Result<DispatchIdentityFacts, String> {
    use x509_parser::prelude::*;

    let der = first_certificate_der(client_cert_pem, "agent_transport.tls.client_cert_path")?;
    let (_, cert) = X509Certificate::from_der(&der).map_err(|e| {
        format!("{ERROR_PREFIX} client_cert_path is not a valid X.509 certificate: {e}")
    })?;

    let common_name = cert
        .subject()
        .iter_common_name()
        .next()
        .and_then(|cn| cn.as_str().ok())
        .map(str::to_string);
    let mut dns_sans = Vec::new();
    if let Ok(Some(san)) = cert.subject_alternative_name() {
        for name in &san.value.general_names {
            if let GeneralName::DNSName(dns) = name {
                let dns = dns.trim();
                if !dns.is_empty() {
                    dns_sans.push(dns.to_string());
                }
            }
        }
    }
    let client_auth_eku = matches!(
        cert.extended_key_usage(),
        Ok(Some(extension)) if extension.value.client_auth
    );

    Ok(DispatchIdentityFacts {
        common_name,
        dns_sans,
        client_auth_eku,
    })
}

fn build_client_config(
    client_cert_pem: &[u8],
    client_key_pem: &[u8],
    ca_cert_pem: &[u8],
) -> Result<(), String> {
    let mut roots = rustls::RootCertStore::empty();
    let mut ca_count = 0usize;
    for cert in CertificateDer::pem_slice_iter(ca_cert_pem) {
        let cert = cert.map_err(|e| {
            format!("{ERROR_PREFIX} ca_cert_path is not a valid PEM certificate: {e}")
        })?;
        roots
            .add(cert)
            .map_err(|e| format!("{ERROR_PREFIX} ca_cert_path cannot be trusted as a CA: {e}"))?;
        ca_count += 1;
    }
    if ca_count == 0 {
        return Err(format!(
            "{ERROR_PREFIX} ca_cert_path contains no certificate"
        ));
    }

    let client_certs: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(client_cert_pem)
            .collect::<Result<_, _>>()
            .map_err(|e| {
                format!("{ERROR_PREFIX} client_cert_path is not a valid PEM certificate: {e}")
            })?;
    let client_key = PrivateKeyDer::from_pem_slice(client_key_pem).map_err(|e| {
        format!("{ERROR_PREFIX} client_key_path is not a valid PEM private key: {e}")
    })?;

    // ring is the workspace-wide provider (root Cargo.toml; sqlx
    // `tls-rustls-ring`). The 0.23.48 deprecation only prefers a
    // post-quantum-capable provider; that migration is separate.
    #[allow(deprecated)]
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| {
            format!("{ERROR_PREFIX} cannot enable the default TLS protocol versions: {e}")
        })?
        .with_root_certificates(roots)
        .with_client_auth_cert(client_certs, client_key)
        .map_err(|e| {
            format!(
                "{ERROR_PREFIX} client_key_path does not match client_cert_path, or the \
                 certificate chain is unusable: {e}"
            )
        })?;
    Ok(())
}

fn first_certificate_der(pem: &[u8], field: &str) -> Result<Vec<u8>, String> {
    let (_, parsed) = x509_parser::pem::parse_x509_pem(pem)
        .map_err(|e| format!("{ERROR_PREFIX} {field} is not a valid PEM certificate: {e}"))?;
    if parsed.label != "CERTIFICATE" {
        return Err(format!(
            "{ERROR_PREFIX} {field} PEM block has label {:?}; expected CERTIFICATE",
            parsed.label
        ));
    }
    Ok(parsed.contents)
}

async fn read_pem(path: &Path, field: &str) -> Result<Vec<u8>, String> {
    tokio::fs::read(path).await.map_err(|e| {
        format!(
            "{ERROR_PREFIX} cannot read {field} at {}: {e}",
            path.display()
        )
    })
}

fn is_blank(bytes: &[u8]) -> bool {
    bytes.iter().all(u8::is_ascii_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{
        BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose,
        IsCa, Issuer, KeyPair, SanType,
    };

    struct TestCa {
        pem: String,
        issuer: Issuer<'static, KeyPair>,
    }

    fn test_ca() -> TestCa {
        let key = KeyPair::generate().expect("CA keypair");
        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        params
            .distinguished_name
            .push(DnType::CommonName, "node-ca");
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![
            rcgen::KeyUsagePurpose::KeyCertSign,
            rcgen::KeyUsagePurpose::CrlSign,
        ];
        let cert = params.self_signed(&key).expect("CA certificate");
        let pem = cert.pem();
        let issuer = Issuer::from_ca_cert_pem(&pem, key).expect("issuer");
        TestCa { pem, issuer }
    }

    struct Leaf {
        cert_pem: String,
        key_pem: String,
    }

    fn leaf(
        ca: &TestCa,
        common_name: &str,
        dns_san: Option<&str>,
        ekus: Vec<ExtendedKeyUsagePurpose>,
    ) -> Leaf {
        let key = KeyPair::generate().expect("leaf keypair");
        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        params
            .distinguished_name
            .push(DnType::CommonName, common_name);
        params.is_ca = IsCa::NoCa;
        params.extended_key_usages = ekus;
        if let Some(name) = dns_san {
            params
                .subject_alt_names
                .push(SanType::DnsName(name.try_into().expect("DNS SAN")));
        }
        let cert = params
            .signed_by(&key, &ca.issuer)
            .expect("signed client cert");
        Leaf {
            cert_pem: cert.pem(),
            key_pem: key.serialize_pem(),
        }
    }

    fn valid_leaf(ca: &TestCa) -> Leaf {
        leaf(
            ca,
            DISPATCH_CLIENT_COMMON_NAME,
            None,
            vec![ExtendedKeyUsagePurpose::ClientAuth],
        )
    }

    #[test]
    fn accepts_a_client_auth_identity_with_the_expected_cn() {
        let ca = test_ca();
        let leaf = valid_leaf(&ca);
        let facts = validate_dispatch_identity_material(
            leaf.cert_pem.as_bytes(),
            leaf.key_pem.as_bytes(),
            ca.pem.as_bytes(),
        )
        .expect("valid dispatch identity");
        assert!(facts.is_valid());
        assert_eq!(
            facts.common_name.as_deref(),
            Some(DISPATCH_CLIENT_COMMON_NAME)
        );
    }

    #[test]
    fn refuses_a_matching_dns_san_when_the_subject_cn_differs() {
        let ca = test_ca();
        let leaf = leaf(
            &ca,
            "some-other-cn",
            Some(DISPATCH_CLIENT_COMMON_NAME),
            vec![ExtendedKeyUsagePurpose::ClientAuth],
        );
        let err = validate_dispatch_identity_material(
            leaf.cert_pem.as_bytes(),
            leaf.key_pem.as_bytes(),
            ca.pem.as_bytes(),
        )
        .expect_err("a DNS SAN alone must not satisfy the dispatch identity");
        assert!(err.starts_with(ERROR_PREFIX), "{err}");
        assert!(err.contains("subject CN"), "{err}");
        assert!(err.contains(DISPATCH_CLIENT_COMMON_NAME), "{err}");
        assert!(err.contains("some-other-cn"), "{err}");
    }

    #[test]
    fn refuses_a_key_that_does_not_match_the_certificate() {
        let ca = test_ca();
        let leaf = valid_leaf(&ca);
        let other = valid_leaf(&ca);
        let err = validate_dispatch_identity_material(
            leaf.cert_pem.as_bytes(),
            other.key_pem.as_bytes(),
            ca.pem.as_bytes(),
        )
        .expect_err("a mismatched key must be refused at startup");
        assert!(err.starts_with(ERROR_PREFIX), "{err}");
        assert!(err.contains("client_key_path"), "{err}");
        assert!(err.contains("does not match"), "{err}");
    }

    #[test]
    fn refuses_the_wrong_common_name() {
        let ca = test_ca();
        let leaf = leaf(
            &ca,
            "chv-controlplane",
            None,
            vec![ExtendedKeyUsagePurpose::ClientAuth],
        );
        let err = validate_dispatch_identity_material(
            leaf.cert_pem.as_bytes(),
            leaf.key_pem.as_bytes(),
            ca.pem.as_bytes(),
        )
        .expect_err("CN must be the exact dispatch identity");
        assert!(err.starts_with(ERROR_PREFIX), "{err}");
        assert!(err.contains(DISPATCH_CLIENT_COMMON_NAME), "{err}");
    }

    #[test]
    fn refuses_a_missing_client_auth_eku() {
        let ca = test_ca();
        let leaf = leaf(&ca, DISPATCH_CLIENT_COMMON_NAME, None, Vec::new());
        let err = validate_dispatch_identity_material(
            leaf.cert_pem.as_bytes(),
            leaf.key_pem.as_bytes(),
            ca.pem.as_bytes(),
        )
        .expect_err("EKU clientAuth is required");
        assert!(err.starts_with(ERROR_PREFIX), "{err}");
        assert!(err.contains("clientAuth"), "{err}");
        assert!(err.contains("client_cert_path"), "{err}");
    }

    #[test]
    fn refuses_a_ca_certificate_that_is_not_a_ca() {
        let ca = test_ca();
        let good_leaf = valid_leaf(&ca);
        // Use a non-CA certificate as the trust anchor path.
        let not_a_ca = leaf(
            &ca,
            "not-a-ca",
            None,
            vec![ExtendedKeyUsagePurpose::ClientAuth],
        );
        let err = validate_dispatch_identity_material(
            good_leaf.cert_pem.as_bytes(),
            good_leaf.key_pem.as_bytes(),
            not_a_ca.cert_pem.as_bytes(),
        )
        .expect_err("ca_cert_path must be a CA certificate");
        assert!(err.starts_with(ERROR_PREFIX), "{err}");
        assert!(err.contains("ca_cert_path"), "{err}");
        assert!(err.contains("not a CA"), "{err}");
    }

    #[test]
    fn refuses_empty_material_naming_the_field() {
        let ca = test_ca();
        let leaf = valid_leaf(&ca);
        let err = validate_dispatch_identity_material(
            b" \n\t",
            leaf.key_pem.as_bytes(),
            ca.pem.as_bytes(),
        )
        .expect_err("empty client cert must fail");
        assert!(err.contains("client_cert_path is empty"), "{err}");

        let err =
            validate_dispatch_identity_material(leaf.cert_pem.as_bytes(), b"", ca.pem.as_bytes())
                .expect_err("empty key must fail");
        assert!(err.contains("client_key_path is empty"), "{err}");

        let err = validate_dispatch_identity_material(
            leaf.cert_pem.as_bytes(),
            leaf.key_pem.as_bytes(),
            b"",
        )
        .expect_err("empty CA must fail");
        assert!(err.contains("ca_cert_path is empty"), "{err}");
    }

    #[tokio::test]
    async fn refuses_an_unreadable_path_naming_the_field_and_path() {
        let ca = test_ca();
        let leaf = valid_leaf(&ca);
        let dir = tempfile::tempdir().expect("tempdir");
        let cert = dir.path().join("client.crt");
        let key = dir.path().join("client.key");
        let missing_ca = dir.path().join("missing-node-ca.crt");
        std::fs::write(&cert, &leaf.cert_pem).expect("write cert");
        std::fs::write(&key, &leaf.key_pem).expect("write key");
        let tls = AgentTransportTlsConfig {
            client_cert_path: cert,
            client_key_path: key,
            ca_cert_path: missing_ca.clone(),
        };

        let err = validate_dispatch_tls(&tls)
            .await
            .expect_err("an unreadable CA must stop startup");
        assert!(err.starts_with(ERROR_PREFIX), "{err}");
        assert!(err.contains("ca_cert_path"), "{err}");
        assert!(err.contains(&missing_ca.display().to_string()), "{err}");
    }
}

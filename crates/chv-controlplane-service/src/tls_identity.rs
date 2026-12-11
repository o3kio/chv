//! Control-plane server certificate validation for multi-host startup.
//!
//! ADR-029 §3.3 makes the control-plane server certificate part of the
//! multi-host declaration: the installer's `DNS:localhost,IP:127.0.0.1`
//! certificate is sufficient for the single-host loopback listener but cannot
//! identify a control plane that agents reach across a network. `deployment.
//! topology = multi-host` therefore fails startup unless the server certificate
//! can actually be dialled and is rooted in the dedicated control-plane server
//! CA rather than the node CA.
//!
//! The entry points here are pure (no I/O, no environment) so the rules are
//! exercised directly by unit tests. Every rejection is a stable,
//! operator-greppable string prefixed with [`ERROR_PREFIX`] that names the
//! configuration file discovering the problem.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// Stable prefix for every multi-host certificate rejection. Operators search
/// startup logs for this exactly.
pub const ERROR_PREFIX: &str = "multi-host control-plane TLS:";

/// Facts extracted from the control-plane server certificate.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServerCertificateFacts {
    /// DNS subject alternative names, in certificate order.
    pub dns_sans: Vec<String>,
    /// IP subject alternative names, in certificate order.
    pub ip_sans: Vec<IpAddr>,
    /// Whether `extendedKeyUsage` is present and contains `serverAuth`.
    pub server_auth_eku: bool,
    /// SANs an agent could plausibly dial: every DNS/IP SAN except loopback
    /// and unspecified addresses (`localhost`, `127.0.0.1`, `::1`). Callers
    /// log these at info as the operator-facing contract for `grpc_bind`.
    pub accepted_sans: Vec<String>,
}

/// Parse the first certificate in `pem` and extract the facts the multi-host
/// gate needs. A malformed PEM block or X.509 body is an error naming
/// `server_cert_path`.
pub fn parse_server_certificate(pem: &[u8]) -> Result<ServerCertificateFacts, String> {
    use x509_parser::prelude::*;

    let der = first_certificate_der(pem, "server_cert_path")?;
    let (_, cert) = X509Certificate::from_der(&der).map_err(|e| {
        format!("{ERROR_PREFIX} server_cert_path is not a valid X.509 certificate: {e}")
    })?;

    let mut dns_sans = Vec::new();
    let mut ip_sans = Vec::new();
    let mut accepted_sans = Vec::new();

    if let Ok(Some(san)) = cert.subject_alternative_name() {
        for name in &san.value.general_names {
            match name {
                GeneralName::DNSName(dns) => {
                    let dns = dns.trim();
                    if dns.is_empty() {
                        continue;
                    }
                    dns_sans.push(dns.to_string());
                    if !is_loopback_dns_name(dns) {
                        accepted_sans.push(dns.to_string());
                    }
                }
                GeneralName::IPAddress(bytes) => {
                    if let Some(ip) = ip_from_san_bytes(bytes) {
                        ip_sans.push(ip);
                        if !ip.is_loopback() && !ip.is_unspecified() {
                            accepted_sans.push(ip.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let server_auth_eku = matches!(
        cert.extended_key_usage(),
        Ok(Some(ext)) if ext.value.server_auth
    );

    Ok(ServerCertificateFacts {
        dns_sans,
        ip_sans,
        server_auth_eku,
        accepted_sans,
    })
}

/// Multi-host startup gate (ADR-029 §3.3).
///
/// `node_ca_pem` is `[tls].ca_cert_path` when set: the CP server certificate
/// MUST NOT be signed by the node CA and MUST NOT *be* that certificate.
///
/// The rules, in evaluation order:
/// 1. SAN coverage for the actual `grpc_bind`.
/// 2. An explicit `extendedKeyUsage` containing `serverAuth`.
/// 3. CA separation from the node CA (when one is configured).
pub fn validate_multi_host_server_certificate(
    pem: &[u8],
    bind: SocketAddr,
    node_ca_pem: Option<&[u8]>,
) -> Result<ServerCertificateFacts, String> {
    let facts = parse_server_certificate(pem)?;

    if bind.ip().is_unspecified() {
        if facts.accepted_sans.is_empty() {
            return Err(format!(
                "{ERROR_PREFIX} server_cert_path has no usable SAN for grpc_bind {bind}: a \
                 wildcard bind requires at least one non-loopback DNS or IP SAN (localhost, \
                 127.0.0.1, and ::1 do not count) so agents know the name to dial (ADR-029 §3.3)"
            ));
        }
    } else if !facts.ip_sans.contains(&bind.ip()) {
        return Err(format!(
            "{ERROR_PREFIX} server_cert_path has no IP SAN for grpc_bind {bind}: the certificate \
             must carry the bind address as an IP SAN so agents can verify the endpoint they \
             dial (ADR-029 §3.3)"
        ));
    }

    if !facts.server_auth_eku {
        return Err(format!(
            "{ERROR_PREFIX} server_cert_path certificate must include an extendedKeyUsage \
             extension containing serverAuth (1.3.6.1.5.5.7.3.1); an absent or clientAuth-only \
             EKU is refused (ADR-029 §3)"
        ));
    }

    if let Some(node_ca_pem) = node_ca_pem {
        use x509_parser::prelude::*;

        let server_der = first_certificate_der(pem, "server_cert_path")?;
        let node_ca_der = first_certificate_der(node_ca_pem, "ca_cert_path")?;
        let (_, server) = X509Certificate::from_der(&server_der).map_err(|e| {
            format!("{ERROR_PREFIX} server_cert_path is not a valid X.509 certificate: {e}")
        })?;
        let (_, node_ca) = X509Certificate::from_der(&node_ca_der).map_err(|e| {
            format!("{ERROR_PREFIX} ca_cert_path is not a valid X.509 certificate: {e}")
        })?;

        if server.as_raw() == node_ca.as_raw() {
            return Err(format!(
                "{ERROR_PREFIX} server_cert_path is the node CA certificate itself \
                 (ca_cert_path); the control-plane server certificate must chain to a dedicated \
                 control-plane server CA, never the node CA (ADR-029 §3)"
            ));
        }
        if server.verify_signature(Some(node_ca.public_key())).is_ok() {
            return Err(format!(
                "{ERROR_PREFIX} server_cert_path certificate is signed by the node CA \
                 (ca_cert_path); it must chain to a dedicated control-plane server CA, never \
                 the node CA (ADR-029 §3)"
            ));
        }
    }

    Ok(facts)
}

/// Decode the first PEM certificate block into DER. `role` names the file's
/// purpose in every error so a startup failure points an operator at the
/// right key.
fn first_certificate_der(pem: &[u8], role: &str) -> Result<Vec<u8>, String> {
    let (_, parsed) = x509_parser::pem::parse_x509_pem(pem)
        .map_err(|e| format!("{ERROR_PREFIX} {role} is not a valid PEM certificate: {e}"))?;
    if parsed.label != "CERTIFICATE" {
        return Err(format!(
            "{ERROR_PREFIX} {role} PEM block has label {:?}; expected CERTIFICATE",
            parsed.label
        ));
    }
    Ok(parsed.contents)
}

fn ip_from_san_bytes(bytes: &[u8]) -> Option<IpAddr> {
    match bytes.len() {
        4 => Some(IpAddr::V4(Ipv4Addr::new(
            bytes[0], bytes[1], bytes[2], bytes[3],
        ))),
        16 => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(bytes);
            Some(IpAddr::V6(Ipv6Addr::from(octets)))
        }
        _ => None,
    }
}

/// `localhost` never identifies a control plane across a network.
fn is_loopback_dns_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("localhost")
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

    fn test_ca(common_name: &str) -> TestCa {
        test_ca_params(common_name, Vec::new(), Vec::new())
    }

    /// A CA that also carries a dialable server identity, so a test can use it
    /// as the server certificate itself without failing the SAN/EKU rules
    /// first and masking the CA-separation check.
    fn test_ca_with_server_identity(common_name: &str) -> TestCa {
        test_ca_params(
            common_name,
            vec![dns("cp.example.test")],
            vec![ExtendedKeyUsagePurpose::ServerAuth],
        )
    }

    fn test_ca_params(
        common_name: &str,
        sans: Vec<SanType>,
        ekus: Vec<ExtendedKeyUsagePurpose>,
    ) -> TestCa {
        let key = KeyPair::generate().expect("ca keypair");
        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        params
            .distinguished_name
            .push(DnType::CommonName, common_name);
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.subject_alt_names = sans;
        params.extended_key_usages = ekus;
        let cert = params.self_signed(&key).expect("self-signed CA");
        let pem = cert.pem();
        let issuer = Issuer::from_ca_cert_pem(&pem, key).expect("issuer");
        TestCa { pem, issuer }
    }

    fn leaf_pem(
        issuer: &Issuer<'_, KeyPair>,
        sans: Vec<SanType>,
        ekus: Vec<ExtendedKeyUsagePurpose>,
    ) -> String {
        let key = KeyPair::generate().expect("leaf keypair");
        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        params
            .distinguished_name
            .push(DnType::CommonName, "chv-controlplane");
        params.subject_alt_names = sans;
        params.extended_key_usages = ekus;
        params.signed_by(&key, issuer).expect("signed leaf").pem()
    }

    fn dns(name: &str) -> SanType {
        SanType::DnsName(name.try_into().expect("valid DNS SAN"))
    }

    fn bind(ip: &str) -> SocketAddr {
        format!("{ip}:8443").parse().expect("socket address")
    }

    fn server_auth_leaf(ca: &TestCa, sans: Vec<SanType>) -> String {
        leaf_pem(&ca.issuer, sans, vec![ExtendedKeyUsagePurpose::ServerAuth])
    }

    #[test]
    fn specific_ipv4_bind_with_matching_ip_san_is_ok() {
        let ca = test_ca("control-plane-server-ca");
        let pem = server_auth_leaf(
            &ca,
            vec![
                dns("cp.example.test"),
                SanType::IpAddress("10.0.0.5".parse().unwrap()),
            ],
        );
        let facts = validate_multi_host_server_certificate(pem.as_bytes(), bind("10.0.0.5"), None)
            .expect("matching IP SAN");
        assert!(facts.server_auth_eku);
        assert!(facts.ip_sans.contains(&"10.0.0.5".parse().unwrap()));
    }

    #[test]
    fn specific_ipv4_bind_without_matching_ip_san_is_refused() {
        let ca = test_ca("control-plane-server-ca");
        // Same certificate as the acceptance case, different bind address.
        let pem = server_auth_leaf(
            &ca,
            vec![
                dns("cp.example.test"),
                SanType::IpAddress("10.0.0.5".parse().unwrap()),
            ],
        );
        let err = validate_multi_host_server_certificate(pem.as_bytes(), bind("10.0.0.6"), None)
            .expect_err("bind address must be an IP SAN");
        assert!(err.starts_with(ERROR_PREFIX), "{err}");
        assert!(err.contains("no IP SAN"), "{err}");
        assert!(err.contains("grpc_bind"), "{err}");
    }

    #[test]
    fn installer_style_loopback_only_certificate_is_refused_on_a_wildcard_bind() {
        // Exactly what scripts/install.sh mints: DNS:localhost, IP:127.0.0.1,
        // signed by the shared node CA. It can only identify a loopback
        // listener, never a multi-host control plane.
        let node_ca = test_ca("chv-ca");
        let pem = server_auth_leaf(
            &node_ca,
            vec![
                dns("localhost"),
                SanType::IpAddress("127.0.0.1".parse().unwrap()),
            ],
        );
        let err = validate_multi_host_server_certificate(
            pem.as_bytes(),
            bind("0.0.0.0"),
            Some(node_ca.pem.as_bytes()),
        )
        .expect_err("the installer loopback certificate cannot serve a wildcard bind");
        assert!(err.starts_with(ERROR_PREFIX), "{err}");
        assert!(err.contains("wildcard bind"), "{err}");
    }

    #[test]
    fn wildcard_bind_with_a_dns_san_is_ok() {
        let ca = test_ca("control-plane-server-ca");
        let pem = server_auth_leaf(&ca, vec![dns("cp.example.test")]);
        let facts = validate_multi_host_server_certificate(pem.as_bytes(), bind("0.0.0.0"), None)
            .expect("a dialable DNS SAN is enough for a wildcard bind");
        assert_eq!(facts.accepted_sans, vec!["cp.example.test".to_string()]);
    }

    #[test]
    fn wildcard_bind_with_a_non_loopback_ip_san_is_ok() {
        let ca = test_ca("control-plane-server-ca");
        let pem = server_auth_leaf(
            &ca,
            vec![
                dns("localhost"),
                SanType::IpAddress("10.0.0.1".parse().unwrap()),
            ],
        );
        let facts = validate_multi_host_server_certificate(pem.as_bytes(), bind("[::]"), None)
            .expect("a non-loopback IP SAN is enough for a wildcard bind");
        assert!(facts.accepted_sans.contains(&"10.0.0.1".to_string()));
    }

    #[test]
    fn missing_eku_is_refused() {
        let ca = test_ca("control-plane-server-ca");
        let pem = leaf_pem(&ca.issuer, vec![dns("cp.example.test")], Vec::new());
        let err = validate_multi_host_server_certificate(
            pem.as_bytes(),
            bind("0.0.0.0"),
            Some(ca.pem.as_bytes()),
        )
        .expect_err("absent EKU is refused");
        assert!(err.contains("extendedKeyUsage"), "{err}");
        assert!(err.contains("serverAuth"), "{err}");
        assert!(err.contains("1.3.6.1.5.5.7.3.1"), "{err}");
    }

    #[test]
    fn client_auth_only_eku_is_refused() {
        let ca = test_ca("control-plane-server-ca");
        let pem = leaf_pem(
            &ca.issuer,
            vec![dns("cp.example.test")],
            vec![ExtendedKeyUsagePurpose::ClientAuth],
        );
        let err = validate_multi_host_server_certificate(
            pem.as_bytes(),
            bind("0.0.0.0"),
            Some(ca.pem.as_bytes()),
        )
        .expect_err("clientAuth-only is not a server identity");
        assert!(err.contains("serverAuth"), "{err}");
    }

    #[test]
    fn server_auth_eku_is_accepted() {
        let ca = test_ca("control-plane-server-ca");
        let pem = server_auth_leaf(&ca, vec![dns("cp.example.test")]);
        let facts = validate_multi_host_server_certificate(pem.as_bytes(), bind("0.0.0.0"), None)
            .expect("serverAuth present");
        assert!(facts.server_auth_eku);
    }

    #[test]
    fn server_certificate_signed_by_the_node_ca_is_refused() {
        let node_ca = test_ca("chv-ca");
        let pem = server_auth_leaf(&node_ca, vec![dns("cp.example.test")]);
        let err = validate_multi_host_server_certificate(
            pem.as_bytes(),
            bind("0.0.0.0"),
            Some(node_ca.pem.as_bytes()),
        )
        .expect_err("the CP server certificate must not chain to the node CA");
        assert!(err.contains("signed by the node CA"), "{err}");
        assert!(err.contains("dedicated control-plane server CA"), "{err}");
        assert!(err.contains("ADR-029"), "{err}");
    }

    #[test]
    fn the_node_ca_certificate_used_as_the_server_certificate_is_refused() {
        let node_ca = test_ca_with_server_identity("chv-ca");
        let err = validate_multi_host_server_certificate(
            node_ca.pem.as_bytes(),
            bind("0.0.0.0"),
            Some(node_ca.pem.as_bytes()),
        )
        .expect_err("the node CA itself cannot be the server certificate");
        assert!(err.contains("is the node CA certificate itself"), "{err}");
        assert!(err.contains("dedicated control-plane server CA"), "{err}");
    }

    #[test]
    fn server_certificate_signed_by_a_distinct_ca_is_ok() {
        let node_ca = test_ca("chv-ca");
        let server_ca = test_ca("control-plane-server-ca");
        let pem = server_auth_leaf(&server_ca, vec![dns("cp.example.test")]);
        assert!(validate_multi_host_server_certificate(
            pem.as_bytes(),
            bind("0.0.0.0"),
            Some(node_ca.pem.as_bytes()),
        )
        .is_ok());
    }

    #[test]
    fn malformed_server_pem_is_refused_with_the_role() {
        let err =
            validate_multi_host_server_certificate(b"not a certificate", bind("0.0.0.0"), None)
                .expect_err("malformed PEM must fail");
        assert!(err.starts_with(ERROR_PREFIX), "{err}");
        assert!(err.contains("server_cert_path"), "{err}");
        assert!(err.contains("not a valid PEM certificate"), "{err}");
    }

    #[test]
    fn malformed_node_ca_pem_is_refused_with_the_role() {
        let ca = test_ca("control-plane-server-ca");
        let pem = server_auth_leaf(&ca, vec![dns("cp.example.test")]);
        let err = validate_multi_host_server_certificate(
            pem.as_bytes(),
            bind("0.0.0.0"),
            Some(b"not a certificate"),
        )
        .expect_err("malformed node CA must fail");
        assert!(err.contains("ca_cert_path"), "{err}");
    }
}

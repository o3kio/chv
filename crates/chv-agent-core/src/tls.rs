//! Control-plane TLS trust helpers (ADR-029 §3).
//!
//! The control-plane server certificate is verified against the exact host
//! the operator configured in `control_plane_addr`; there is no default name
//! and no "localhost" fallback. The trust anchor for that certificate is the
//! control-plane server CA, which must never be the node CA.

use chv_errors::ChvError;

/// TLS server name for the control-plane endpoint: the URI host exactly as
/// the operator wrote it (DNS name or IP literal, no brackets). Never a
/// default — a certificate can only be verified against the name dialled.
pub fn control_plane_server_name(endpoint: &str) -> Result<String, ChvError> {
    let endpoint = tonic::transport::Endpoint::try_from(endpoint.to_string()).map_err(|e| {
        ChvError::InvalidArgument {
            field: "control_plane_addr".to_string(),
            reason: format!("invalid control-plane endpoint {endpoint:?}: {e}"),
        }
    })?;
    // A scheme is required: an authority-form string such as
    // `cp.example.test:8443` is ambiguous and is not what an operator writes
    // for a tonic endpoint. The scheme itself is not restricted (callers
    // decide whether TLS is used).
    if endpoint.uri().scheme().is_none() {
        return Err(ChvError::InvalidArgument {
            field: "control_plane_addr".to_string(),
            reason: format!(
                "control-plane endpoint {endpoint:?} has no scheme; expected \
                 https://<host>:<port> (or http:// for a plaintext endpoint)"
            ),
        });
    }
    let host = endpoint
        .uri()
        .host()
        .map(str::trim)
        .map(|host| {
            // http::Authority normally strips IPv6 brackets, but some
            // versions retain them; the TLS server name must never carry
            // them.
            host.strip_prefix('[')
                .and_then(|host| host.strip_suffix(']'))
                .unwrap_or(host)
        })
        .filter(|host| !host.is_empty())
        .ok_or_else(|| ChvError::InvalidArgument {
            field: "control_plane_addr".to_string(),
            reason: format!(
                "control-plane endpoint {endpoint:?} has no host; refusing to derive a \
                 default TLS server name — a certificate can only be verified against \
                 the name actually dialled"
            ),
        })?;
    Ok(host.to_string())
}

/// Decode the first PEM certificate block into DER. `role` names the file's
/// purpose in every error so a startup failure points an operator at the
/// right key.
pub fn first_certificate_der_from_pem(pem: &[u8], role: &str) -> Result<Vec<u8>, String> {
    let (_, parsed) = x509_parser::pem::parse_x509_pem(pem)
        .map_err(|e| format!("{role} is not a valid PEM certificate: {e}"))?;
    if parsed.label != "CERTIFICATE" {
        return Err(format!(
            "{role} PEM block has label {:?}; expected CERTIFICATE",
            parsed.label
        ));
    }
    Ok(parsed.contents)
}

/// Serial of the first certificate in `pem`, in the same textual form the
/// control plane records in `nodes.certificate_serial`.
///
/// Enrollment metadata needs the issued serial without trusting the control
/// plane's response fields: the certificate itself is the durable source. CHV
/// serials are printable ASCII bytes in the DER INTEGER (an 8-character hex
/// string); any other encoding is canonicalized to lowercase hex so the value
/// is still stable and comparable.
pub fn certificate_serial_from_pem(pem: &[u8], role: &str) -> Result<String, String> {
    let der = first_certificate_der_from_pem(pem, role)?;
    let (_, certificate) = x509_parser::parse_x509_certificate(&der)
        .map_err(|e| format!("{role} is not a valid X.509 certificate: {e}"))?;
    serial_text(certificate.raw_serial())
        .ok_or_else(|| format!("{role} has an empty or unusable certificate serial"))
}

/// Subject common name of the first certificate in `pem`.
///
/// Used by identity recovery to bind a recovered client/server certificate to
/// the node id the local cache/configuration records. The control plane mints
/// both node identities with `CN = node_id`, so a generation whose certificate
/// names a different node must be refused rather than adopted (an orphaned
/// generation, a restored directory, or a swapped pointer).
pub fn certificate_common_name_from_pem(pem: &[u8], role: &str) -> Result<String, String> {
    use x509_parser::prelude::*;

    let der = first_certificate_der_from_pem(pem, role)?;
    let (_, certificate) = X509Certificate::from_der(&der)
        .map_err(|e| format!("{role} is not a valid X.509 certificate: {e}"))?;
    let common_name = certificate
        .subject()
        .iter_common_name()
        .next()
        .and_then(|cn| cn.as_str().ok())
        .filter(|cn| !cn.is_empty())
        .ok_or_else(|| format!("{role} has no usable subject common name"))?;
    Ok(common_name.to_string())
}

/// Decode every PEM certificate block in `pem` into DER, in file order.
///
/// Startup CA-separation checks must inspect the same trust set the TLS stack
/// installs. rustls loads every certificate in a PEM bundle as a root, so
/// comparing only the first block lets a node CA placed after a legitimate CA
/// become trusted (ADR-029 §3). An empty or mixed-label file is an error: the
/// caller cannot prove what the bundle contains.
pub fn all_certificate_ders_from_pem(pem: &[u8], role: &str) -> Result<Vec<Vec<u8>>, String> {
    let mut ders = Vec::new();
    for block in x509_parser::pem::Pem::iter_from_buffer(pem) {
        let block = block.map_err(|e| format!("{role} is not a valid PEM bundle: {e}"))?;
        if block.label != "CERTIFICATE" {
            return Err(format!(
                "{role} PEM block has label {:?}; expected CERTIFICATE",
                block.label
            ));
        }
        if block.contents.is_empty() {
            return Err(format!("{role} contains an empty certificate block"));
        }
        ders.push(block.contents);
    }
    if ders.is_empty() {
        return Err(format!(
            "{role} is not a valid PEM certificate: no CERTIFICATE block found"
        ));
    }
    Ok(ders)
}

fn serial_text(raw: &[u8]) -> Option<String> {
    // Strip exactly one DER sign-padding byte. Any other leading zero was
    // already removed by the issuer's DER encoder before the certificate was
    // minted.
    let unsigned = match raw {
        [0x00, rest @ ..] if !rest.is_empty() => rest,
        _ => raw,
    };
    if unsigned.is_empty() || unsigned.iter().all(|byte| *byte == 0) {
        return None;
    }
    Some(match std::str::from_utf8(unsigned) {
        Ok(text) if text.bytes().all(|byte| byte.is_ascii_graphic()) => text.to_string(),
        _ => unsigned.iter().map(|byte| format!("{byte:02x}")).collect(),
    })
}

/// Refuse a control-plane server CA that is the same certificate as the node
/// CA (ADR-029 §3). A node that trusts the node CA as its control plane can be
/// impersonated by any node certificate holder.
pub fn ensure_distinct_ca(control_plane_ca_der: &[u8], node_ca_der: &[u8]) -> Result<(), String> {
    use x509_parser::prelude::*;

    let (_, control_plane) = X509Certificate::from_der(control_plane_ca_der)
        .map_err(|e| format!("control-plane server CA is not a valid X.509 certificate: {e}"))?;
    let (_, node) = X509Certificate::from_der(node_ca_der)
        .map_err(|e| format!("node CA is not a valid X.509 certificate: {e}"))?;
    if control_plane.as_raw() == node.as_raw() {
        return Err(
            "the control-plane server CA must not be the node CA (ADR-029 §3): a node \
             that trusts the node CA as its control plane can be impersonated by any \
             node certificate holder"
                .to_string(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn self_signed_der(common_name: &str) -> Vec<u8> {
        let key = rcgen::KeyPair::generate().expect("keypair");
        let mut params = rcgen::CertificateParams::default();
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, common_name);
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        params
            .self_signed(&key)
            .expect("self-signed cert")
            .der()
            .to_vec()
    }

    #[test]
    fn server_name_is_the_configured_ipv4_host() {
        assert_eq!(
            control_plane_server_name("https://192.168.122.1:8443").unwrap(),
            "192.168.122.1"
        );
    }

    #[test]
    fn server_name_is_the_configured_dns_host() {
        assert_eq!(
            control_plane_server_name("https://cp.example.test:8443").unwrap(),
            "cp.example.test"
        );
    }

    #[test]
    fn server_name_strips_ipv6_brackets() {
        assert_eq!(
            control_plane_server_name("https://[fd00::1]:8443").unwrap(),
            "fd00::1"
        );
    }

    #[test]
    fn server_name_accepts_an_explicit_plaintext_endpoint() {
        // The helper does not require `https://`; the caller decides whether
        // TLS is used.
        assert_eq!(
            control_plane_server_name("http://10.0.0.1:8443").unwrap(),
            "10.0.0.1"
        );
    }

    #[test]
    fn missing_host_is_an_invalid_argument() {
        let err = control_plane_server_name("https://").expect_err("no host must be refused");
        match err {
            ChvError::InvalidArgument { field, .. } => {
                assert_eq!(field, "control_plane_addr");
            }
            other => panic!("expected InvalidArgument, got {other:?}"),
        }
    }

    #[test]
    fn scheme_less_endpoint_is_an_invalid_argument() {
        let err =
            control_plane_server_name("cp.example.test:8443").expect_err("scheme-less must fail");
        match err {
            ChvError::InvalidArgument { field, reason } => {
                assert_eq!(field, "control_plane_addr");
                assert!(!reason.contains("localhost"), "{reason}");
            }
            other => panic!("expected InvalidArgument, got {other:?}"),
        }
    }

    #[test]
    fn missing_host_error_never_defaults_to_localhost() {
        let err = control_plane_server_name("https://").expect_err("no host must be refused");
        assert!(!format!("{err}").contains("localhost"), "{err}");
    }

    #[test]
    fn client_tls_call_sites_never_hardcode_localhost() {
        // The only name that may reach TLS is the one derived from the
        // operator's endpoint. This pins the removal of the previous
        // `.domain_name("localhost")` default that could never verify a real
        // address.
        let enrollment = include_str!("enrollment.rs");
        let control_plane = include_str!("control_plane.rs");
        assert!(
            !enrollment.contains("\"localhost\""),
            "enrollment client must not hardcode a TLS server name"
        );
        assert!(
            !control_plane.contains("\"localhost\""),
            "control-plane client must not hardcode a TLS server name"
        );
    }

    #[test]
    fn certificate_serial_matches_the_control_plane_canonicalization() {
        // The control plane records the issued serial bytes as printable ASCII
        // (`SerialNumber::from(serial.as_bytes())`) and parses the presented
        // certificate the same way. The agent's enrollment metadata must use
        // the identical text so the two sides agree byte for byte.
        let key = rcgen::KeyPair::generate().expect("keypair");
        let mut params = rcgen::CertificateParams::default();
        params.serial_number = Some(rcgen::SerialNumber::from(b"0a3f7b2c".to_vec()));
        let pem = params.self_signed(&key).expect("self-signed cert").pem();
        assert_eq!(
            certificate_serial_from_pem(pem.as_bytes(), "test certificate").unwrap(),
            "0a3f7b2c"
        );
    }

    #[test]
    fn certificate_serial_canonicalizes_non_ascii_serials_as_hex() {
        let key = rcgen::KeyPair::generate().expect("keypair");
        let mut params = rcgen::CertificateParams::default();
        params.serial_number = Some(rcgen::SerialNumber::from(vec![0x01, 0xff]));
        let pem = params.self_signed(&key).expect("self-signed cert").pem();
        assert_eq!(
            certificate_serial_from_pem(pem.as_bytes(), "test certificate").unwrap(),
            "01ff"
        );
    }

    #[test]
    fn certificate_serial_rejects_material_that_is_not_a_certificate() {
        let error = certificate_serial_from_pem(b"not a certificate", "issued certificate")
            .expect_err("non-PEM bytes must fail");
        assert!(error.contains("issued certificate"), "{error}");
    }

    #[test]
    fn ensure_distinct_ca_refuses_identical_certificates() {
        let der = self_signed_der("node-ca");
        let err = ensure_distinct_ca(&der, &der).expect_err("same CA must be refused");
        assert!(err.contains("node CA"), "{err}");
        assert!(err.contains("ADR-029"), "{err}");
    }

    #[test]
    fn ensure_distinct_ca_accepts_different_certificates() {
        let control_plane = self_signed_der("control-plane-server-ca");
        let node = self_signed_der("node-ca");
        assert!(ensure_distinct_ca(&control_plane, &node).is_ok());
    }

    #[test]
    fn ensure_distinct_ca_refuses_unparseable_material_with_the_role() {
        let node = self_signed_der("node-ca");
        let err = ensure_distinct_ca(b"not a certificate", &node)
            .expect_err("non-PEM material must be refused");
        assert!(err.contains("control-plane server CA"), "{err}");

        let control_plane = self_signed_der("control-plane-server-ca");
        let err = ensure_distinct_ca(&control_plane, b"not a certificate")
            .expect_err("non-PEM material must be refused");
        assert!(err.contains("node CA"), "{err}");
    }

    #[test]
    fn first_certificate_der_rejects_non_pem_with_the_role() {
        let err = first_certificate_der_from_pem(b"not a certificate", "node CA")
            .expect_err("non-PEM must fail");
        assert!(err.contains("node CA"), "{err}");
    }

    #[test]
    fn certificate_common_name_is_the_node_identity() {
        let key = rcgen::KeyPair::generate().expect("keypair");
        let mut params = rcgen::CertificateParams::default();
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "node-1");
        let pem = params.self_signed(&key).expect("self-signed cert").pem();
        assert_eq!(
            certificate_common_name_from_pem(pem.as_bytes(), "node client certificate").unwrap(),
            "node-1"
        );
    }

    #[test]
    fn certificate_common_name_rejects_a_certificate_without_a_cn() {
        let key = rcgen::KeyPair::generate().expect("keypair");
        let mut params = rcgen::CertificateParams::default();
        params.distinguished_name = rcgen::DistinguishedName::new();
        let pem = params.self_signed(&key).expect("self-signed cert").pem();
        let err = certificate_common_name_from_pem(pem.as_bytes(), "node server certificate")
            .expect_err("a CN-less certificate must be refused");
        assert!(err.contains("node server certificate"), "{err}");
    }

    #[test]
    fn all_certificate_ders_returns_every_block_in_order() {
        let make = |cn: &str| {
            let key = rcgen::KeyPair::generate().expect("keypair");
            let mut params = rcgen::CertificateParams::default();
            params.distinguished_name = rcgen::DistinguishedName::new();
            params
                .distinguished_name
                .push(rcgen::DnType::CommonName, cn);
            params.self_signed(&key).expect("self-signed cert")
        };
        let first = make("first-ca");
        let second = make("second-ca");
        let bundle = format!("{}{}", first.pem(), second.pem()).into_bytes();
        let ders = all_certificate_ders_from_pem(&bundle, "CA bundle").expect("two certificates");
        assert_eq!(ders, vec![first.der().to_vec(), second.der().to_vec()]);
    }

    #[test]
    fn all_certificate_ders_rejects_an_empty_bundle() {
        let err = all_certificate_ders_from_pem(b"", "CA bundle").expect_err("empty must fail");
        assert!(err.contains("CA bundle"), "{err}");
        assert!(err.contains("no CERTIFICATE block found"), "{err}");
    }
}

//! Shared strict certificate, trust-anchor, and URL validation.
//!
//! Error strings identify the role and failure class only. They must never
//! include PEM bodies, private keys, tokens, or certificate serial secrets.

use ::time::{Duration, OffsetDateTime};
use std::net::IpAddr;
use x509_parser::extensions::GeneralName;
use x509_parser::prelude::*;

pub const CERT_CLASS_OU_MANAGED: &str = "chv-cert-class=managed";
pub const CERT_CLASS_OU_BOOTSTRAP: &str = "chv-cert-class=bootstrap";

pub const CLOCK_SKEW_SECS: i64 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeafClass {
    Bootstrap,
    Managed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeafEku {
    ClientOnly,
    ServerOnly,
}

pub fn validate_node_id(raw: &str) -> Result<String, String> {
    let value = raw.trim();
    if value.is_empty() || value.len() > 253 {
        return Err("node_id must be 1-253 characters".into());
    }
    let bytes = value.as_bytes();
    let is_alnum = |byte: u8| byte.is_ascii_alphanumeric();
    if !is_alnum(bytes[0]) || !is_alnum(bytes[bytes.len() - 1]) {
        return Err(
            "node_id must start and end with an ASCII letter or digit and match \
             [A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?"
                .into(),
        );
    }
    if !bytes
        .iter()
        .all(|byte| is_alnum(*byte) || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(
            "node_id must contain only ASCII letters, digits, '.', '_' or '-' \
             (matching [A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?)"
                .into(),
        );
    }
    Ok(value.to_string())
}

pub fn validate_unicast_ip(raw: &str) -> Result<IpAddr, String> {
    let addr: IpAddr = raw
        .trim()
        .parse()
        .map_err(|_| "advertise address must be an IP literal".to_string())?;
    if addr.to_string() != raw.trim() {
        return Err("advertise address must be a canonical IP literal".into());
    }
    if !chv_controlplane_types::transport::is_unicast_endpoint_host(addr) {
        return Err(
            "advertise address must be a unicast non-loopback, non-link-local IP literal".into(),
        );
    }
    Ok(addr)
}

pub fn validate_https_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let url = url::Url::parse(trimmed).map_err(|_| "invalid control-plane URL".to_string())?;
    if url.scheme() != "https" {
        return Err("control-plane URL must use https://".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("control-plane URL must not embed credentials".into());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("control-plane URL must not carry a query or fragment".into());
    }
    if url.host_str().is_none() {
        return Err("control-plane URL must include a host".into());
    }
    Ok(trimmed.to_string())
}

pub fn validate_ca_pem(pem: &str, role: &str) -> Result<Vec<Vec<u8>>, String> {
    if pem.len() > 64 * 1024 {
        return Err(format!("{role} exceeds the 64 KiB PEM bound"));
    }
    let mut ders = Vec::new();
    for block in x509_parser::pem::Pem::iter_from_buffer(pem.as_bytes()) {
        let block = block.map_err(|_| format!("{role} is not a valid PEM bundle"))?;
        if block.label != "CERTIFICATE" {
            return Err(format!(
                "{role} must contain only CERTIFICATE blocks (found a {} block)",
                block.label
            ));
        }
        if block.contents.is_empty() {
            return Err(format!("{role} contains an empty CERTIFICATE block"));
        }
        let (_, cert) = X509Certificate::from_der(&block.contents)
            .map_err(|_| format!("{role} contains an invalid X.509 certificate"))?;
        let is_ca = cert
            .basic_constraints()
            .map_err(|_| format!("{role} has an invalid basicConstraints extension"))?
            .is_some_and(|bc| bc.value.ca);
        if !is_ca {
            return Err(format!("{role} must contain CA certificates only"));
        }
        let now = OffsetDateTime::now_utc();
        let not_before = cert.validity().not_before.to_datetime();
        let not_after = cert.validity().not_after.to_datetime();
        if not_before > now + Duration::seconds(CLOCK_SKEW_SECS) {
            return Err(format!(
                "{role} contains a CA certificate that is not yet valid"
            ));
        }
        if not_after <= now {
            return Err(format!("{role} contains an expired CA certificate"));
        }
        ders.push(block.contents);
    }
    if ders.is_empty() {
        return Err(format!(
            "{role} must contain at least one CERTIFICATE block"
        ));
    }
    Ok(ders)
}

pub fn single_certificate_der(pem: &str, role: &str) -> Result<Vec<u8>, String> {
    if pem.len() > 64 * 1024 {
        return Err(format!("{role} exceeds the 64 KiB PEM bound"));
    }
    let mut blocks = 0usize;
    let mut der = Vec::new();
    for block in x509_parser::pem::Pem::iter_from_buffer(pem.as_bytes()) {
        let block = block.map_err(|_| format!("{role} is not valid PEM"))?;
        if block.label != "CERTIFICATE" {
            return Err(format!(
                "{role} must contain a single CERTIFICATE block (found a {} block)",
                block.label
            ));
        }
        blocks += 1;
        if blocks > 1 {
            return Err(format!("{role} must contain exactly one CERTIFICATE block"));
        }
        der = block.contents;
    }
    if blocks != 1 || der.is_empty() {
        return Err(format!("{role} must contain exactly one CERTIFICATE block"));
    }
    Ok(der)
}

pub fn validate_ca_bundle_pem(pem: &str, role: &str) -> Result<(Vec<Vec<u8>>, String), String> {
    let ders = validate_ca_pem(pem, role)?;
    if ders.len() != 1 {
        return Err(format!(
            "{role} must contain exactly one CA certificate (found {})",
            ders.len()
        ));
    }
    let first = ders.first().ok_or_else(|| format!("{role} is empty"))?;
    let fingerprint = chv_common::sha256_hex_bytes(first);
    Ok((ders, fingerprint))
}

pub fn validate_token_format(
    token: &str,
    required_prefix: &str,
    role: &str,
) -> Result<String, String> {
    let value = token.trim();
    if value.is_empty() || value.len() > 512 {
        return Err(format!("{role} must be 1-512 characters"));
    }
    if value
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(format!(
            "{role} must not contain whitespace or control characters"
        ));
    }
    let Some(secret) = value.strip_prefix(required_prefix) else {
        return Err(format!("{role} does not have the expected format"));
    };
    if secret.len() != 64 || !secret.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!(
            "{role} must match <prefix><64 hex characters> generated by CHV"
        ));
    }
    Ok(value.to_string())
}

#[cfg(test)]
pub fn pem_fingerprint(pem: &str, role: &str) -> Result<String, String> {
    let der = single_certificate_der(pem, role)?;
    Ok(chv_common::sha256_hex_bytes(&der))
}

pub fn validate_fingerprint_hex(raw: &str, role: &str) -> Result<String, String> {
    let value = raw.trim();
    if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("{role} must be a 64-character SHA-256 hex digest"));
    }
    Ok(value.to_ascii_lowercase())
}

pub fn ensure_trust_domains_distinct(
    cp_server_ders: &[Vec<u8>],
    cp_client_ders: &[Vec<u8>],
    node_ders: &[Vec<u8>],
) -> Result<(), String> {
    let overlaps = |a: &[Vec<u8>], b: &[Vec<u8>]| a.iter().any(|x| b.iter().any(|y| x == y));
    if overlaps(cp_server_ders, cp_client_ders) {
        return Err(
            "control-plane server CA and control-plane client CA must be distinct trust domains"
                .into(),
        );
    }
    if overlaps(cp_server_ders, node_ders) {
        return Err(
            "control-plane server CA must not be the node CA (a node certificate holder could \
             impersonate the control plane)"
                .into(),
        );
    }
    if overlaps(cp_client_ders, node_ders) {
        return Err(
            "control-plane client CA must not be the node CA (a node certificate holder could \
             authenticate as the control plane)"
                .into(),
        );
    }
    Ok(())
}

pub fn verify_private_key_matches_certificate(
    cert_der: &[u8],
    private_key_pem: &str,
    role: &str,
) -> Result<(), String> {
    if private_key_pem.len() > 64 * 1024 {
        return Err(format!("{role} private key exceeds the 64 KiB bound"));
    }
    let key = rcgen::KeyPair::from_pem(private_key_pem)
        .map_err(|_| format!("{role} private key is malformed"))?;
    let (_, certificate) = X509Certificate::from_der(cert_der)
        .map_err(|_| format!("{role} certificate is malformed"))?;
    let cert_spki = rcgen::SubjectPublicKeyInfo::from_der(certificate.public_key().raw)
        .map_err(|_| format!("{role} certificate public key is invalid"))?;
    let key_spki = rcgen::SubjectPublicKeyInfo::from_pem(&key.public_key_pem())
        .map_err(|_| format!("{role} private key public half is invalid"))?;
    if cert_spki != key_spki {
        return Err(format!(
            "{role} private key does not match the certificate public key"
        ));
    }
    Ok(())
}

pub fn validate_leaf_certificate(
    pem: &str,
    role: &str,
    expected_node_id: &str,
    expected_class: LeafClass,
    expected_eku: LeafEku,
    expected_ip_san: Option<IpAddr>,
    ca_ders: &[Vec<u8>],
) -> Result<(Vec<u8>, String), String> {
    let der = single_certificate_der(pem, role)?;
    let (_, cert) =
        X509Certificate::from_der(&der).map_err(|_| format!("{role} is not valid X.509"))?;

    let common_name = cert
        .subject()
        .iter_common_name()
        .next()
        .and_then(|cn| cn.as_str().ok())
        .filter(|cn| !cn.is_empty())
        .ok_or_else(|| format!("{role} has no subject CN"))?;
    if common_name != expected_node_id {
        return Err(format!(
            "{role} subject CN does not match the expected node id"
        ));
    }

    let dns_sans = dns_sans(&cert, role)?;
    if dns_sans.first().map(String::as_str) != Some(expected_node_id) {
        return Err(format!(
            "{role} first DNS SAN must equal the expected node id"
        ));
    }

    let (has_managed, has_bootstrap) = class_markers(&cert, role)?;
    match expected_class {
        LeafClass::Bootstrap => {
            if !has_bootstrap || has_managed {
                return Err(format!(
                    "{role} must carry exactly the bootstrap certificate-class marker"
                ));
            }
        }
        LeafClass::Managed => {
            if !has_managed || has_bootstrap {
                return Err(format!(
                    "{role} must carry exactly the managed certificate-class marker"
                ));
            }
        }
    }

    if let Some(bc) = cert
        .basic_constraints()
        .map_err(|_| format!("{role} has an invalid basicConstraints extension"))?
    {
        if bc.value.ca {
            return Err(format!("{role} must not be a CA certificate"));
        }
    }

    let eku = cert
        .extended_key_usage()
        .map_err(|_| format!("{role} has an invalid extendedKeyUsage extension"))?
        .ok_or_else(|| format!("{role} is missing the extendedKeyUsage extension"))?;
    let eku_ok = match expected_eku {
        LeafEku::ClientOnly => eku.value.client_auth && !eku.value.server_auth && !eku.value.any,
        LeafEku::ServerOnly => eku.value.server_auth && !eku.value.client_auth && !eku.value.any,
    };
    if !eku_ok {
        return Err(format!(
            "{role} has the wrong extendedKeyUsage (expected {})",
            match expected_eku {
                LeafEku::ClientOnly => "clientAuth only",
                LeafEku::ServerOnly => "serverAuth only",
            }
        ));
    }

    if let Some(expected_ip) = expected_ip_san {
        let ips = ip_sans(&cert, role)?;
        if !ips.iter().any(|ip| ip == &expected_ip) {
            return Err(format!(
                "{role} IP SAN does not include the advertised address"
            ));
        }
    }

    let now = OffsetDateTime::now_utc();
    let not_before = cert.validity().not_before.to_datetime();
    let not_after = cert.validity().not_after.to_datetime();
    if not_before > now + Duration::seconds(CLOCK_SKEW_SECS) {
        return Err(format!("{role} is not yet valid"));
    }
    if not_after <= now {
        return Err(format!("{role} is expired"));
    }

    let mut verified = false;
    for ca_der in ca_ders {
        let (_, ca) = X509Certificate::from_der(ca_der)
            .map_err(|_| "node CA is not valid X.509".to_string())?;
        if cert.issuer().as_raw() != ca.subject().as_raw() {
            continue;
        }
        if cert.verify_signature(Some(ca.public_key())).is_ok() {
            verified = true;
            break;
        }
    }
    if !verified {
        return Err(format!("{role} does not chain to the node CA"));
    }

    let serial = chv_agent_core::tls::certificate_serial_from_pem(pem.as_bytes(), role)
        .map_err(|_| format!("{role} has no usable certificate serial"))?;
    Ok((der, serial))
}

pub fn validate_bootstrap_certificate(
    pem: &str,
    expected_node_id: &str,
    expected_serial: &str,
    node_ca_ders: &[Vec<u8>],
) -> Result<(Vec<u8>, String), String> {
    let (der, serial) = validate_leaf_certificate(
        pem,
        "bootstrap certificate",
        expected_node_id,
        LeafClass::Bootstrap,
        LeafEku::ClientOnly,
        None,
        node_ca_ders,
    )?;
    if serial != expected_serial.trim() {
        return Err("bootstrap certificate serial does not match the invitation".into());
    }
    Ok((der, serial))
}

fn dns_sans(cert: &X509Certificate<'_>, role: &str) -> Result<Vec<String>, String> {
    let Some(san) = cert
        .subject_alternative_name()
        .map_err(|_| format!("{role} has an invalid SAN extension"))?
    else {
        return Ok(Vec::new());
    };
    let mut names = Vec::new();
    for name in &san.value.general_names {
        match name {
            GeneralName::DNSName(dns) => names.push((*dns).to_string()),
            GeneralName::Invalid(_, _) => {
                return Err(format!("{role} has an unparseable SAN entry"))
            }
            _ => {}
        }
    }
    Ok(names)
}

fn ip_sans(cert: &X509Certificate<'_>, role: &str) -> Result<Vec<IpAddr>, String> {
    let Some(san) = cert
        .subject_alternative_name()
        .map_err(|_| format!("{role} has an invalid SAN extension"))?
    else {
        return Ok(Vec::new());
    };
    let mut ips = Vec::new();
    for name in &san.value.general_names {
        if let GeneralName::IPAddress(bytes) = name {
            let addr = match bytes.len() {
                4 => IpAddr::from([bytes[0], bytes[1], bytes[2], bytes[3]]),
                16 => {
                    let mut raw = [0u8; 16];
                    raw.copy_from_slice(bytes);
                    IpAddr::from(raw)
                }
                _ => return Err(format!("{role} has a malformed IP SAN")),
            };
            ips.push(addr);
        }
    }
    Ok(ips)
}

fn class_markers(cert: &X509Certificate<'_>, role: &str) -> Result<(bool, bool), String> {
    let mut managed = false;
    let mut bootstrap = false;
    for ou in cert.subject().iter_organizational_unit() {
        let value = ou
            .as_str()
            .map_err(|_| format!("{role} has a non-UTF-8 organizationalUnitName marker"))?;
        match value {
            CERT_CLASS_OU_MANAGED => managed = true,
            CERT_CLASS_OU_BOOTSTRAP => bootstrap = true,
            _ => {}
        }
    }
    Ok((managed, bootstrap))
}

//! Strict one-time join-bundle parsing, validation, TLS preflight, and staging.
//!
//! The bundle file is parsed as strict versioned JSON with duplicate-key,
//! unknown-field, size, and trailing-data rejection. Secrets and PEM bodies are
//! never included in error text, logs, or stdout.

use crate::stage;
use crate::validate;
use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};
use std::fmt;
use std::path::Path;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const MAX_BUNDLE_BYTES: usize = 256 * 1024;
const MAX_PEM_BYTES: usize = 64 * 1024;
const MAX_URL_BYTES: usize = 2048;
const MAX_TOKEN_BYTES: usize = 512;
const MAX_SERIAL_BYTES: usize = 128;
const SCHEMA_VERSION: u32 = 1;
const BOOTSTRAP_TOKEN_PREFIX: &str = "chv_jinv_";
const DEFAULT_AGENT_GRPC_PORT: u16 = 9443;

#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct JoinBundleFile {
    schema_version: u32,
    control_plane_url: String,
    node_id: String,
    expected_advertise_addr: String,
    expires_at: String,
    ca_fingerprint_sha256: String,
    node_ca_fingerprint_sha256: String,
    cp_server_ca_pem: String,
    cp_client_ca_pem: String,
    node_ca_pem: String,
    bootstrap_certificate_pem: String,
    bootstrap_certificate_serial: String,
    bootstrap_private_key_pem: String,
    bootstrap_token: String,
}

pub(crate) struct ValidatedBundle {
    pub node_id: String,
    pub control_plane_url: String,
    pub advertise_addr: String,
    pub ca_fingerprint_sha256: String,
    pub cp_client_ca_fingerprint_sha256: String,
    pub node_ca_fingerprint_sha256: String,
    pub cp_server_ca_pem: String,
    pub cp_client_ca_pem: String,
    pub node_ca_pem: String,
    pub cp_server_ca_ders: Vec<Vec<u8>>,
    pub bootstrap_certificate_pem: String,
    pub bootstrap_private_key_pem: String,
    pub bootstrap_token: String,
}

impl fmt::Debug for ValidatedBundle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValidatedBundle")
            .field("node_id", &self.node_id)
            .field("control_plane_url", &self.control_plane_url)
            .field("advertise_addr", &self.advertise_addr)
            .field("secrets", &"<redacted>")
            .finish()
    }
}

/// Parse JSON while rejecting duplicate object keys at every depth.
struct StrictJson(Value);

impl<'de> serde::Deserialize<'de> for StrictJson {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct StrictJsonVisitor;

        impl<'de> Visitor<'de> for StrictJsonVisitor {
            type Value = StrictJson;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a strict JSON value")
            }

            fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
                Ok(StrictJson(Value::Bool(value)))
            }

            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
                Ok(StrictJson(Value::Number(Number::from(value))))
            }

            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
                Ok(StrictJson(Value::Number(Number::from(value))))
            }

            fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Number::from_f64(value)
                    .map(|number| StrictJson(Value::Number(number)))
                    .ok_or_else(|| E::custom("non-finite JSON number"))
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(StrictJson(Value::String(value.to_string())))
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(StrictJson(Value::String(value)))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(StrictJson(Value::Null))
            }

            fn visit_seq<A>(self, mut access: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut values = Vec::new();
                while let Some(StrictJson(value)) = access.next_element()? {
                    values.push(value);
                }
                Ok(StrictJson(Value::Array(values)))
            }

            fn visit_map<A>(self, mut access: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut values = Map::new();
                while let Some(key) = access.next_key::<String>()? {
                    if values.contains_key(&key) {
                        return Err(de::Error::custom("duplicate JSON key"));
                    }
                    let StrictJson(value) = access.next_value()?;
                    values.insert(key, value);
                }
                Ok(StrictJson(Value::Object(values)))
            }
        }

        deserializer.deserialize_any(StrictJsonVisitor)
    }
}

fn parse_strict_bundle(bytes: &[u8]) -> Result<JoinBundleFile, String> {
    if bytes.len() > MAX_BUNDLE_BYTES {
        return Err(format!(
            "join bundle exceeds the {MAX_BUNDLE_BYTES}-byte size bound"
        ));
    }
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let StrictJson(value) = <StrictJson as serde::Deserialize>::deserialize(&mut deserializer)
        .map_err(|_| {
            "join bundle is not valid strict JSON (duplicate, malformed, or trailing content)"
                .to_string()
        })?;
    deserializer.end().map_err(|_| {
        "join bundle is not valid strict JSON (duplicate, malformed, or trailing content)"
            .to_string()
    })?;
    serde_json::from_value::<JoinBundleFile>(value).map_err(|_| {
        "join bundle does not match the strict version-1 schema (missing, unexpected, or \
         wrongly typed fields)"
            .to_string()
    })
}

fn bound_field<'a>(
    value: &'a str,
    max: usize,
    non_empty: bool,
    role: &str,
) -> Result<&'a str, String> {
    if value.len() > max || (non_empty && value.is_empty()) {
        return Err(format!(
            "join bundle {role} is empty or exceeds its {max}-byte bound"
        ));
    }
    Ok(value)
}

fn validate_bundle_contents(
    file: JoinBundleFile,
    advertise_override: Option<&str>,
    now: OffsetDateTime,
) -> Result<ValidatedBundle, String> {
    if file.schema_version != SCHEMA_VERSION {
        return Err(format!(
            "join bundle schema_version must be exactly {SCHEMA_VERSION}"
        ));
    }

    let node_id = validate::validate_node_id(bound_field(&file.node_id, 253, true, "node_id")?)?;
    let control_plane_url = validate::validate_https_url(bound_field(
        &file.control_plane_url,
        MAX_URL_BYTES,
        true,
        "control_plane_url",
    )?)?;

    let bundle_advertise_raw = bound_field(
        &file.expected_advertise_addr,
        64,
        true,
        "expected_advertise_addr",
    )?;
    let bundle_advertise = validate::validate_unicast_ip(bundle_advertise_raw)?;
    let advertise_addr = match advertise_override {
        Some(raw) => {
            let override_addr = validate::validate_unicast_ip(raw)?;
            if override_addr != bundle_advertise {
                return Err(
                    "advertise address does not match the invitation bundle's expected address"
                        .into(),
                );
            }
            override_addr.to_string()
        }
        None => bundle_advertise.to_string(),
    };

    let expires_raw = bound_field(&file.expires_at, 64, true, "expires_at")?;
    let expires_at = OffsetDateTime::parse(expires_raw, &Rfc3339)
        .map_err(|_| "join bundle expires_at is not a valid RFC 3339 timestamp".to_string())?;
    if expires_at <= now {
        return Err("join bundle has expired".into());
    }

    let ca_fingerprint_sha256 = validate::validate_fingerprint_hex(
        bound_field(
            &file.ca_fingerprint_sha256,
            64,
            true,
            "ca_fingerprint_sha256",
        )?,
        "ca_fingerprint_sha256",
    )?;
    let node_ca_fingerprint_sha256 = validate::validate_fingerprint_hex(
        bound_field(
            &file.node_ca_fingerprint_sha256,
            64,
            true,
            "node_ca_fingerprint_sha256",
        )?,
        "node_ca_fingerprint_sha256",
    )?;

    let cp_server_ca_pem = bound_field(
        &file.cp_server_ca_pem,
        MAX_PEM_BYTES,
        true,
        "cp_server_ca_pem",
    )?
    .to_string();
    let cp_client_ca_pem = bound_field(
        &file.cp_client_ca_pem,
        MAX_PEM_BYTES,
        true,
        "cp_client_ca_pem",
    )?
    .to_string();
    let node_ca_pem =
        bound_field(&file.node_ca_pem, MAX_PEM_BYTES, true, "node_ca_pem")?.to_string();

    let (cp_server_ca_ders, computed_server_fp) =
        validate::validate_ca_bundle_pem(&cp_server_ca_pem, "cp_server_ca_pem")?;
    if computed_server_fp != ca_fingerprint_sha256 {
        return Err("cp_server_ca_pem does not match the bundle ca_fingerprint_sha256".into());
    }
    let (cp_client_ca_ders, cp_client_ca_fingerprint_sha256) =
        validate::validate_ca_bundle_pem(&cp_client_ca_pem, "cp_client_ca_pem")?;
    let (node_ca_ders, computed_node_fp) =
        validate::validate_ca_bundle_pem(&node_ca_pem, "node_ca_pem")?;
    if computed_node_fp != node_ca_fingerprint_sha256 {
        return Err("node_ca_pem does not match the bundle node_ca_fingerprint_sha256".into());
    }
    validate::ensure_trust_domains_distinct(&cp_server_ca_ders, &cp_client_ca_ders, &node_ca_ders)?;

    let bootstrap_certificate_serial = bound_field(
        &file.bootstrap_certificate_serial,
        MAX_SERIAL_BYTES,
        true,
        "bootstrap_certificate_serial",
    )?
    .trim()
    .to_string();
    if bootstrap_certificate_serial
        .bytes()
        .any(|b| !b.is_ascii_graphic())
    {
        return Err("join bundle bootstrap_certificate_serial is not printable ASCII".into());
    }
    let bootstrap_certificate_pem = bound_field(
        &file.bootstrap_certificate_pem,
        MAX_PEM_BYTES,
        true,
        "bootstrap_certificate_pem",
    )?
    .to_string();
    let bootstrap_private_key_pem = bound_field(
        &file.bootstrap_private_key_pem,
        MAX_PEM_BYTES,
        true,
        "bootstrap_private_key_pem",
    )?
    .to_string();
    let bootstrap_token_raw = bound_field(
        &file.bootstrap_token,
        MAX_TOKEN_BYTES,
        true,
        "bootstrap_token",
    )?;
    let bootstrap_token = validate::validate_token_format(
        bootstrap_token_raw,
        BOOTSTRAP_TOKEN_PREFIX,
        "bootstrap token",
    )?;

    let (bootstrap_cert_der, _) = validate::validate_bootstrap_certificate(
        &bootstrap_certificate_pem,
        &node_id,
        &bootstrap_certificate_serial,
        &node_ca_ders,
    )?;
    validate::verify_private_key_matches_certificate(
        &bootstrap_cert_der,
        &bootstrap_private_key_pem,
        "bootstrap certificate",
    )?;

    Ok(ValidatedBundle {
        node_id,
        control_plane_url,
        advertise_addr,
        ca_fingerprint_sha256,
        cp_client_ca_fingerprint_sha256,
        node_ca_fingerprint_sha256,
        cp_server_ca_pem,
        cp_client_ca_pem,
        node_ca_pem,
        cp_server_ca_ders,
        bootstrap_certificate_pem,
        bootstrap_private_key_pem,
        bootstrap_token,
    })
}

fn load_bundle(path: &Path, advertise_override: Option<&str>) -> Result<ValidatedBundle, String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|e| format!("cannot read join bundle {}: {e}", path.display()))?;
    if !metadata.file_type().is_file() {
        return Err(format!(
            "join bundle {} must be a regular file, not a symlink or special file",
            path.display()
        ));
    }
    if metadata.len() as usize > MAX_BUNDLE_BYTES {
        return Err(format!(
            "join bundle exceeds the {MAX_BUNDLE_BYTES}-byte size bound"
        ));
    }
    let bytes = std::fs::read(path)
        .map_err(|e| format!("cannot read join bundle {}: {e}", path.display()))?;
    let file = parse_strict_bundle(&bytes)?;
    validate_bundle_contents(file, advertise_override, OffsetDateTime::now_utc())
}

pub(crate) async fn run_bundle(
    bundle_path: &Path,
    out_dir: &Path,
    advertise_override: Option<&str>,
) -> Result<(), String> {
    let bundle = load_bundle(bundle_path, advertise_override)?;

    // Validate the operator's destination path and allocate an invocation-
    // owned private sibling staging directory before any network call. An
    // existing non-empty or unwritable destination fails closed here, without
    // deleting or modifying the operator path.
    let staging = stage::StagingDir::prepare(out_dir)?;

    // Verify the control-plane TLS endpoint against the bundle's pinned
    // server CA (chain, SAN/domain, serverAuth EKU, time) before staging any
    // file or touching services.
    let target = crate::tls::parse_control_plane_target(&bundle.control_plane_url)?;
    crate::tls::verify_control_plane_tls(&target, &bundle.cp_server_ca_ders)
        .await
        .map_err(|e| format!("control-plane TLS preflight failed: {e}"))?;

    let stage_dir = staging.path();
    let stage_result = (|| -> Result<(), String> {
        stage::write_new_file(
            stage_dir,
            stage::CP_SERVER_CA_FILE,
            bundle.cp_server_ca_pem.as_bytes(),
        )?;
        stage::write_new_file(
            stage_dir,
            stage::CP_CLIENT_CA_FILE,
            bundle.cp_client_ca_pem.as_bytes(),
        )?;
        stage::write_new_file(
            stage_dir,
            stage::NODE_CA_FILE,
            bundle.node_ca_pem.as_bytes(),
        )?;
        stage::write_new_file(
            stage_dir,
            stage::BOOTSTRAP_CERT_FILE,
            bundle.bootstrap_certificate_pem.as_bytes(),
        )?;
        stage::write_new_file(
            stage_dir,
            stage::BOOTSTRAP_KEY_FILE,
            bundle.bootstrap_private_key_pem.as_bytes(),
        )?;
        stage::write_new_file(
            stage_dir,
            stage::BOOTSTRAP_TOKEN_FILE,
            bundle.bootstrap_token.as_bytes(),
        )?;

        let metadata = stage::StageMetadata {
            schema_version: 1,
            mode: "bundle".to_string(),
            node_id: bundle.node_id.clone(),
            control_plane_url: bundle.control_plane_url.clone(),
            advertise_addr: bundle.advertise_addr.clone(),
            ca_fingerprint_sha256: bundle.ca_fingerprint_sha256.clone(),
            cp_client_ca_fingerprint_sha256: bundle.cp_client_ca_fingerprint_sha256.clone(),
            node_ca_fingerprint_sha256: bundle.node_ca_fingerprint_sha256.clone(),
            identity_generation: None,
            enrollment_staged: false,
            agent_grpc_port: Some(DEFAULT_AGENT_GRPC_PORT),
        };
        stage::write_public_metadata(
            stage_dir,
            &bundle.node_id,
            &bundle.control_plane_url,
            &bundle.advertise_addr,
            DEFAULT_AGENT_GRPC_PORT,
            &metadata,
        )
    })();
    stage_result?;
    // The temporary directory is complete and private; atomically publish it
    // at out_dir only after every file has been written and fsynced.
    staging.commit()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{
        BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose,
        IsCa, KeyPair, SanType,
    };
    struct Fixture {
        cp_server_ca_pem: String,
        bundle: Value,
    }

    fn ca(name: &str) -> (String, KeyPair) {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        params.distinguished_name.push(DnType::CommonName, name);
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let cert = params.self_signed(&key).unwrap();
        (cert.pem(), key)
    }

    fn fixture() -> Fixture {
        let (node_ca_pem, node_ca_key) = ca("node-ca");
        let (cp_server_ca_pem, _) = ca("cp-server-ca");
        let (cp_client_ca_pem, _) = ca("cp-client-ca");
        let node_ca_issuer = rcgen::Issuer::from_ca_cert_pem(&node_ca_pem, node_ca_key).unwrap();
        let bootstrap_key = KeyPair::generate().unwrap();
        let node_id = "hv-01";
        let serial = "a1b2c3d4";
        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        params.distinguished_name.push(DnType::CommonName, node_id);
        params.distinguished_name.push(
            DnType::OrganizationalUnitName,
            validate::CERT_CLASS_OU_BOOTSTRAP,
        );
        params.subject_alt_names = vec![SanType::DnsName(
            rcgen::string::Ia5String::try_from(node_id).unwrap(),
        )];
        params.is_ca = IsCa::NoCa;
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        params.serial_number = Some(rcgen::SerialNumber::from(serial.as_bytes().to_vec()));
        params.not_before = OffsetDateTime::now_utc() - time::Duration::minutes(5);
        params.not_after = OffsetDateTime::now_utc() + time::Duration::hours(1);
        let bootstrap_cert = params.signed_by(&bootstrap_key, &node_ca_issuer).unwrap();
        let bootstrap_cert_pem = bootstrap_cert.pem();
        let bootstrap_key_pem = bootstrap_key.serialize_pem();

        let node_ca_fp = validate::pem_fingerprint(&node_ca_pem, "node_ca").unwrap();
        let cp_server_fp = validate::pem_fingerprint(&cp_server_ca_pem, "cp_server_ca").unwrap();
        let bundle = serde_json::json!({
            "schema_version": 1,
            "control_plane_url": "https://cp.example.test:8443",
            "node_id": node_id,
            "expected_advertise_addr": "192.0.2.11",
            "expires_at": chv_common::datetime::format_rfc3339(
                OffsetDateTime::now_utc() + time::Duration::minutes(30)
            ),
            "ca_fingerprint_sha256": cp_server_fp,
            "node_ca_fingerprint_sha256": node_ca_fp,
            "cp_server_ca_pem": cp_server_ca_pem,
            "cp_client_ca_pem": cp_client_ca_pem,
            "node_ca_pem": node_ca_pem,
            "bootstrap_certificate_pem": bootstrap_cert_pem,
            "bootstrap_certificate_serial": serial,
            "bootstrap_private_key_pem": bootstrap_key_pem,
            "bootstrap_token": format!("chv_jinv_{}", "ab".repeat(32)),
        });
        Fixture {
            cp_server_ca_pem,
            bundle,
        }
    }

    fn validate_value(value: Value) -> Result<ValidatedBundle, String> {
        let bytes = serde_json::to_vec(&value).unwrap();
        let file = parse_strict_bundle(&bytes)?;
        validate_bundle_contents(file, None, OffsetDateTime::now_utc())
    }

    #[test]
    fn valid_bundle_is_accepted() {
        let f = fixture();
        let validated = validate_value(f.bundle).unwrap();
        assert_eq!(validated.node_id, "hv-01");
        assert_eq!(validated.advertise_addr, "192.0.2.11");
        assert_eq!(validated.bootstrap_token.len(), 73);
    }

    #[test]
    fn duplicate_keys_and_trailing_data_are_rejected() {
        let f = fixture();
        let rendered = serde_json::to_string(&f.bundle).unwrap();
        let duplicate = rendered.replacen("{", "{\"schema_version\":1,\"schema_version\":1,", 1);
        assert!(parse_strict_bundle(duplicate.as_bytes()).is_err());
        let nested_duplicate = rendered.replace(
            "\"bootstrap_token\":",
            "\"bootstrap_token\":\"x\",\"bootstrap_token\":",
        );
        assert!(parse_strict_bundle(nested_duplicate.as_bytes()).is_err());
        let trailing = format!("{rendered} {{}}");
        assert!(parse_strict_bundle(trailing.as_bytes()).is_err());
    }

    #[test]
    fn unknown_fields_and_wrong_schema_are_rejected() {
        let mut value = fixture().bundle;
        value["unexpected_secret"] = Value::String("secret".into());
        assert!(validate_value(value).is_err());

        let mut value = fixture().bundle;
        value["schema_version"] = Value::from(2);
        assert!(validate_value(value).is_err());
    }

    #[test]
    fn bundle_size_bound_is_enforced() {
        let oversized = vec![b' '; MAX_BUNDLE_BYTES + 1];
        assert!(parse_strict_bundle(&oversized).is_err());
    }

    #[test]
    fn expired_bundle_is_rejected() {
        let mut value = fixture().bundle;
        value["expires_at"] = Value::String(chv_common::datetime::format_rfc3339(
            OffsetDateTime::now_utc() - time::Duration::minutes(1),
        ));
        let err = validate_value(value).unwrap_err();
        assert!(err.contains("expired"));
    }

    #[test]
    fn advertise_override_must_match_exactly() {
        let f = fixture();
        let bytes = serde_json::to_vec(&f.bundle).unwrap();
        let file = parse_strict_bundle(&bytes).unwrap();
        assert!(validate_bundle_contents(
            file.clone(),
            Some("192.0.2.12"),
            OffsetDateTime::now_utc()
        )
        .is_err());
        let ok = validate_bundle_contents(
            parse_strict_bundle(&bytes).unwrap(),
            Some("192.0.2.11"),
            OffsetDateTime::now_utc(),
        )
        .unwrap();
        assert_eq!(ok.advertise_addr, "192.0.2.11");
    }

    #[test]
    fn fingerprint_mismatch_is_rejected() {
        let mut value = fixture().bundle;
        value["ca_fingerprint_sha256"] = Value::String("00".repeat(32));
        let err = validate_value(value).unwrap_err();
        assert!(err.contains("fingerprint"));
    }

    #[test]
    fn appended_extra_ca_is_rejected() {
        let f = fixture();
        let (other_ca, _) = ca("attacker-ca");
        let mut value = f.bundle;
        value["cp_server_ca_pem"] = Value::String(format!("{}{}", f.cp_server_ca_pem, other_ca));
        assert!(validate_value(value).is_err());
    }

    #[test]
    fn overlapping_trust_domains_are_rejected() {
        let f = fixture();
        let mut value = f.bundle;
        value["cp_client_ca_pem"] = Value::String(f.cp_server_ca_pem.clone());
        let err = validate_value(value).unwrap_err();
        assert!(err.contains("distinct trust domains"));
    }

    #[test]
    fn bootstrap_key_mismatch_is_rejected() {
        let f = fixture();
        let other = KeyPair::generate().unwrap();
        let mut value = f.bundle;
        value["bootstrap_private_key_pem"] = Value::String(other.serialize_pem());
        let err = validate_value(value).unwrap_err();
        assert!(err.contains("does not match"));
    }

    #[test]
    fn bootstrap_certificate_serial_mismatch_is_rejected() {
        let mut value = fixture().bundle;
        value["bootstrap_certificate_serial"] = Value::String("deadbeef".into());
        assert!(validate_value(value).is_err());
    }

    #[test]
    fn invalid_token_format_is_rejected_without_echoing_it() {
        let f = fixture();
        let secret = "not-a-valid-token-with-zzz";
        let mut value = f.bundle;
        value["bootstrap_token"] = Value::String(secret.into());
        let err = validate_value(value).unwrap_err();
        assert!(!err.contains(secret));
        assert!(!err.contains("PRIVATE KEY"));
    }

    #[test]
    fn run_bundle_refuses_non_empty_out_dir_without_modifying_it() {
        let f = fixture();
        let root = tempfile::tempdir().unwrap();
        let bundle_path = root.path().join("bundle.chvjoin");
        std::fs::write(&bundle_path, serde_json::to_vec(&f.bundle).unwrap()).unwrap();
        let out_dir = root.path().join("operator-out");
        std::fs::create_dir(&out_dir).unwrap();
        std::fs::write(out_dir.join("keep.txt"), b"keep").unwrap();

        let runtime = tokio::runtime::Runtime::new().unwrap();
        let error = runtime
            .block_on(run_bundle(&bundle_path, &out_dir, None))
            .expect_err("non-empty out dir must fail before TLS/staging");
        assert!(error.contains("must be empty"), "unexpected error: {error}");
        assert_eq!(std::fs::read(out_dir.join("keep.txt")).unwrap(), b"keep");
        assert_eq!(std::fs::read_dir(&out_dir).unwrap().count(), 1);
    }

    #[test]
    fn error_text_never_includes_secret_material() {
        let f = fixture();
        let token = f.bundle["bootstrap_token"].as_str().unwrap().to_string();
        let key_marker = "PRIVATE KEY";
        let mut value = f.bundle;
        value["schema_version"] = Value::String("1".into());
        let err = validate_value(value).unwrap_err();
        assert!(!err.contains(&token));
        assert!(!err.contains(key_marker));
    }
}

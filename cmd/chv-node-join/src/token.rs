//! Shared join-token mode: local CSR generation, trust discovery pinned by
//! out-of-band CA fingerprint, token-only `JoinNode`, response validation, and
//! root-only staging of a managed agent identity generation.

use crate::stage;
use crate::tls::{self, ControlPlaneTarget};
use crate::validate::{self, LeafClass, LeafEku};
use control_plane_node_api::control_plane_node_api as proto;
use serde::Serialize;
use std::collections::HashMap;
use std::io::Read as _;
use std::net::IpAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncReadExt;

const JOIN_TOKEN_PREFIX: &str = "chv_jtok_";
const MAX_TOKEN_BYTES: usize = 512;
const MAX_PEM_BYTES: usize = 64 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

pub struct TokenJoinInput {
    pub control_plane_url: String,
    pub ca_fingerprint: String,
    pub node_id: String,
    pub advertise_addr: String,
    pub agent_grpc_port: u16,
    pub token: String,
    pub out_dir: PathBuf,
}

impl std::fmt::Debug for TokenJoinInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenJoinInput")
            .field("control_plane_url", &self.control_plane_url)
            .field("ca_fingerprint", &self.ca_fingerprint)
            .field("node_id", &self.node_id)
            .field("advertise_addr", &self.advertise_addr)
            .field("agent_grpc_port", &self.agent_grpc_port)
            .field("token", &"<redacted>")
            .finish()
    }
}

pub async fn read_token(
    env_name: Option<&str>,
    file_path: Option<&Path>,
    stdin: bool,
) -> Result<String, String> {
    let raw = if let Some(name) = env_name {
        if name.trim().is_empty() {
            return Err("--token-env requires a non-empty environment variable name".into());
        }
        std::env::var(name)
            .map_err(|_| format!("join token environment variable {name} is not set"))?
    } else if let Some(path) = file_path {
        read_token_file(path)?
    } else if stdin {
        let mut bytes = Vec::new();
        let mut handle = tokio::io::stdin().take((MAX_TOKEN_BYTES + 17) as u64);
        handle
            .read_to_end(&mut bytes)
            .await
            .map_err(|e| format!("cannot read join token from stdin: {e}"))?;
        if bytes.len() > MAX_TOKEN_BYTES + 16 {
            return Err("join token from stdin is too large".into());
        }
        String::from_utf8(bytes)
            .map_err(|_| "join token from stdin is not valid UTF-8".to_string())?
    } else {
        return Err(
            "a join token source is required (--token-env, --token-file, or --token-stdin)".into(),
        );
    };
    validate::validate_token_format(&raw, JOIN_TOKEN_PREFIX, "join token")
}

fn read_token_file(path: &Path) -> Result<String, String> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        // Single O_NOFOLLOW open: never follow a final symlink, never block on
        // a FIFO/device, and keep the descriptor private to this process. All
        // subsequent type/size/read checks use this exact open file handle.
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| {
            if error.raw_os_error() == Some(libc::ELOOP) {
                format!(
                    "join token file {} must be a regular file, not a symlink or special file",
                    path.display()
                )
            } else {
                format!("cannot read join token file {}: {error}", path.display())
            }
        })?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("cannot inspect join token file {}: {error}", path.display()))?;
    if !metadata.file_type().is_file() {
        return Err(format!(
            "join token file {} must be a regular file, not a symlink or special file",
            path.display()
        ));
    }
    if metadata.len() > (MAX_TOKEN_BYTES + 16) as u64 {
        return Err("join token file is too large".into());
    }
    let mut bytes = Vec::new();
    file.by_ref()
        .take((MAX_TOKEN_BYTES + 17) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read join token file {}: {error}", path.display()))?;
    if bytes.len() > MAX_TOKEN_BYTES + 16 {
        return Err("join token file is too large".into());
    }
    String::from_utf8(bytes).map_err(|_| "join token file is not valid UTF-8".to_string())
}

fn post_commit_local_failure(node_id: &str, error: String) -> String {
    format!(
        "control-plane JoinNode for node {node_id} completed (the join token use may already be \
         consumed), but local identity staging failed: {error}. The identity was not installed; \
         revoke or remove the partial enrollment on the control plane, then re-enroll with a fresh \
         join token."
    )
}

fn generate_node_csr(node_id: &str) -> Result<(String, String), String> {
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
        .map_err(|_| "failed to generate node keypair".to_string())?;
    let dns_name = rcgen::string::Ia5String::try_from(node_id)
        .map_err(|_| "node_id is not a valid DNS SAN".to_string())?;
    let mut params = rcgen::CertificateParams::default();
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, node_id);
    params.subject_alt_names = vec![rcgen::SanType::DnsName(dns_name)];
    params.is_ca = rcgen::IsCa::NoCa;
    let csr = params
        .serialize_request(&key)
        .map_err(|_| "failed to generate node CSR".to_string())?;
    let csr_pem = csr
        .pem()
        .map_err(|_| "failed to encode node CSR PEM".to_string())?;
    Ok((key.serialize_pem(), csr_pem))
}

struct ValidatedTrust {
    cp_server_ca_pem: String,
    cp_client_ca_pem: String,
    node_ca_pem: String,
    cp_server_ca_ders: Vec<Vec<u8>>,
    node_ca_ders: Vec<Vec<u8>>,
    cp_client_ca_fingerprint_sha256: String,
    node_ca_fingerprint_sha256: String,
}

impl std::fmt::Debug for ValidatedTrust {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ValidatedTrust")
            .field(
                "cp_client_ca_fingerprint_sha256",
                &self.cp_client_ca_fingerprint_sha256,
            )
            .field(
                "node_ca_fingerprint_sha256",
                &self.node_ca_fingerprint_sha256,
            )
            .finish()
    }
}

fn utf8_pem(bytes: &[u8], role: &str) -> Result<String, String> {
    if bytes.is_empty() || bytes.len() > MAX_PEM_BYTES {
        return Err(format!("{role} is empty or exceeds the 64 KiB PEM bound"));
    }
    std::str::from_utf8(bytes)
        .map(str::to_string)
        .map_err(|_| format!("{role} is not valid UTF-8 PEM"))
}

fn validate_trust_response(
    response: proto::EnrollmentTrustResponse,
    expected_ca_fingerprint: &str,
) -> Result<ValidatedTrust, String> {
    let cp_server_ca_pem = utf8_pem(&response.cp_server_ca_pem, "control-plane server CA")?;
    let cp_client_ca_pem = utf8_pem(&response.cp_client_ca_pem, "control-plane client CA")?;
    let node_ca_pem = utf8_pem(&response.node_ca_pem, "node CA")?;

    let (cp_server_ca_ders, cp_server_fp) =
        validate::validate_ca_bundle_pem(&cp_server_ca_pem, "control-plane server CA")?;
    if cp_server_fp != expected_ca_fingerprint {
        return Err(
            "control-plane server CA fingerprint does not match the out-of-band --ca-fingerprint"
                .into(),
        );
    }
    let (cp_client_ca_ders, cp_client_ca_fingerprint_sha256) =
        validate::validate_ca_bundle_pem(&cp_client_ca_pem, "control-plane client CA")?;
    let (node_ca_ders, node_ca_fingerprint_sha256) =
        validate::validate_ca_bundle_pem(&node_ca_pem, "node CA")?;
    validate::ensure_trust_domains_distinct(&cp_server_ca_ders, &cp_client_ca_ders, &node_ca_ders)?;

    Ok(ValidatedTrust {
        cp_server_ca_pem,
        cp_client_ca_pem,
        node_ca_pem,
        cp_server_ca_ders,
        node_ca_ders,
        cp_client_ca_fingerprint_sha256,
        node_ca_fingerprint_sha256,
    })
}

struct ValidatedJoinResponse {
    client_certificate_pem: String,
    server_certificate_pem: String,
    client_serial: String,
    server_serial: String,
    credential_id: String,
    credential_secret: String,
    credential_audience: String,
    credential_epoch: u64,
}

fn validate_join_response(
    response: proto::JoinNodeResponse,
    node_id: &str,
    advertise_ip: IpAddr,
    trust: &ValidatedTrust,
    client_key_pem: &str,
    server_key_pem: &str,
) -> Result<ValidatedJoinResponse, String> {
    let result = response
        .result
        .as_ref()
        .ok_or_else(|| "join response is missing result metadata".to_string())?;
    if result.status != "ok" || !result.error_code.is_empty() {
        return Err("control plane join response did not report ok status".into());
    }
    if response.issued_node_id != node_id {
        return Err("join response issued node id does not match the requested node id".into());
    }
    if response.migration_tls.is_some() {
        return Err("join response carried unexpected migration TLS material".into());
    }
    if response.certificate_pem.is_empty() || response.server_certificate_pem.is_empty() {
        return Err("join response is missing an issued node certificate".into());
    }
    let response_ca_pem = utf8_pem(&response.ca_pem, "join response node CA")?;
    let (response_ca_ders, response_ca_fp) =
        validate::validate_ca_bundle_pem(&response_ca_pem, "join response node CA")?;
    if response_ca_fp != trust.node_ca_fingerprint_sha256 || response_ca_ders != trust.node_ca_ders
    {
        return Err("join response node CA does not match the discovered node trust anchor".into());
    }

    let client_certificate_pem = utf8_pem(&response.certificate_pem, "issued client certificate")?;
    let server_certificate_pem = utf8_pem(
        &response.server_certificate_pem,
        "issued server certificate",
    )?;
    let (client_cert_der, client_serial) = validate::validate_leaf_certificate(
        &client_certificate_pem,
        "issued client certificate",
        node_id,
        LeafClass::Managed,
        LeafEku::ClientOnly,
        None,
        &trust.node_ca_ders,
    )?;
    validate::verify_private_key_matches_certificate(
        &client_cert_der,
        client_key_pem,
        "issued client certificate",
    )?;
    let (server_cert_der, server_serial) = validate::validate_leaf_certificate(
        &server_certificate_pem,
        "issued server certificate",
        node_id,
        LeafClass::Managed,
        LeafEku::ServerOnly,
        Some(advertise_ip),
        &trust.node_ca_ders,
    )?;
    validate::verify_private_key_matches_certificate(
        &server_cert_der,
        server_key_pem,
        "issued server certificate",
    )?;
    if client_serial == server_serial {
        return Err("join response reused one certificate serial for both identities".into());
    }

    let credential_id = response.node_credential_id;
    let credential_secret = response.node_credential_secret;
    let credential_audience = response.node_credential_audience;
    let credential_epoch = response.node_credential_epoch;
    if credential_id.is_empty()
        || credential_id.len() > 256
        || credential_id.bytes().any(|b| b.is_ascii_control())
    {
        return Err("join response carried an invalid node credential id".into());
    }
    if credential_secret.is_empty()
        || credential_secret.len() > MAX_TOKEN_BYTES
        || credential_secret
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err("join response carried an invalid node credential secret".into());
    }
    if credential_audience != chv_common::node_agent_audience(node_id) {
        return Err("join response node credential audience does not bind this node id".into());
    }
    if credential_epoch == 0 {
        return Err("join response node credential epoch must be greater than zero".into());
    }

    Ok(ValidatedJoinResponse {
        client_certificate_pem,
        server_certificate_pem,
        client_serial,
        server_serial,
        credential_id,
        credential_secret,
        credential_audience,
        credential_epoch,
    })
}

fn sanitize_status_error(status: &tonic::Status, token: &str) -> String {
    let mut message = status.message().replace(token, "<redacted>");
    message.retain(|c| !c.is_control());
    if message.len() > 512 {
        let mut boundary = 512;
        while !message.is_char_boundary(boundary) {
            boundary -= 1;
        }
        message.truncate(boundary);
    }
    if message.is_empty() {
        format!("control plane rejected request ({:?})", status.code())
    } else {
        format!(
            "control plane rejected request ({:?}): {message}",
            status.code()
        )
    }
}

fn hostname(node_id: &str) -> String {
    let raw = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| node_id.to_string());
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        node_id.to_string()
    } else {
        trimmed.to_string()
    }
}

fn memory_bytes() -> u64 {
    let Ok(contents) = std::fs::read_to_string("/proc/meminfo") else {
        return 0;
    };
    for line in contents.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let kb = rest
                .split_whitespace()
                .next()
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(0);
            return kb.saturating_mul(1024);
        }
    }
    0
}

fn build_inventory(
    node_id: &str,
    advertise_addr: &str,
    agent_grpc_port: u16,
) -> proto::NodeInventory {
    let cpu_threads = std::thread::available_parallelism()
        .map(|count| count.get() as u64)
        .unwrap_or(1);
    proto::NodeInventory {
        node_id: node_id.to_string(),
        hostname: hostname(node_id),
        architecture: std::env::consts::ARCH.to_string(),
        cpu_threads,
        memory_bytes: memory_bytes(),
        storage_classes: Vec::new(),
        network_capabilities: Vec::new(),
        labels: HashMap::new(),
        hypervisor_capabilities: Vec::new(),
        vtep_ip: String::new(),
        wireguard_public_key: String::new(),
        underlay_mtu: 0,
        authority_mode: proto::AuthorityMode::CoreManaged as i32,
        agent_transport: proto::AgentTransport::Tcp as i32,
        agent_advertise_addr: advertise_addr.to_string(),
        agent_grpc_port: u32::from(agent_grpc_port),
        nfs_mount: None,
        migration_advertise_addr: String::new(),
        legacy_copy_replay_v1: true,
        migration_tls: None,
        hugepage_inventory: None,
        cpu_topology_inventory: None,
        compute_reservation_support: true,
        live_compute_update_support: false,
    }
}

fn build_versions(node_id: &str) -> proto::ServiceVersions {
    let version = env!("CARGO_PKG_VERSION").to_string();
    proto::ServiceVersions {
        node_id: node_id.to_string(),
        chv_agent_version: version.clone(),
        chv_stord_version: version.clone(),
        chv_nwd_version: version.clone(),
        cloud_hypervisor_version: String::new(),
        host_bundle_version: version,
        feature_capabilities: Vec::new(),
    }
}

#[derive(Serialize)]
struct EnrollmentIntentRecord<'a> {
    schema: u32,
    enrollment_id: &'a str,
    node_id: &'a str,
    client_serial: Option<&'a str>,
    started_unix_ms: i64,
}

#[derive(Serialize)]
struct EnrollmentMetadataRecord<'a> {
    schema: u32,
    enrollment_id: &'a str,
    node_id: &'a str,
    client_serial: Option<&'a str>,
    server_serial: Option<&'a str>,
    issued_unix_ms: i64,
}

#[derive(Serialize)]
struct NodeCredentialStaged<'a> {
    schema: u32,
    credential_id: &'a str,
    secret: &'a str,
    node_id: &'a str,
    audience: &'a str,
    epoch: u64,
}

struct TokenStaging<'a> {
    out_dir: &'a Path,
    node_id: &'a str,
    control_plane_url: &'a str,
    advertise_addr: &'a str,
    agent_grpc_port: u16,
    trusts: &'a ValidatedTrust,
    client_certificate_pem: &'a str,
    client_key_pem: &'a str,
    server_certificate_pem: &'a str,
    server_key_pem: &'a str,
    response: &'a ValidatedJoinResponse,
}

fn stage_token_identity(input: TokenStaging<'_>) -> Result<String, String> {
    let now_ms = chv_common::now_unix_ms();
    let enrollment_id = uuid::Uuid::new_v4().to_string();
    let generation = format!(
        "g{now_ms:013}-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    );

    let stage_result = (|| -> Result<(), String> {
        stage::write_new_file(
            input.out_dir,
            stage::CP_SERVER_CA_FILE,
            input.trusts.cp_server_ca_pem.as_bytes(),
        )?;
        stage::write_new_file(
            input.out_dir,
            stage::CP_CLIENT_CA_FILE,
            input.trusts.cp_client_ca_pem.as_bytes(),
        )?;
        stage::write_new_file(
            input.out_dir,
            stage::NODE_CA_FILE,
            input.trusts.node_ca_pem.as_bytes(),
        )?;

        let identity_dir = input.out_dir.join(stage::IDENTITY_DIR);
        stage::create_private_dir(&identity_dir)?;

        let marker = EnrollmentIntentRecord {
            schema: 1,
            enrollment_id: &enrollment_id,
            node_id: input.node_id,
            client_serial: Some(&input.response.client_serial),
            started_unix_ms: now_ms,
        };
        let marker_bytes = serde_json::to_vec(&marker)
            .map_err(|e| format!("cannot serialize enrollment marker: {e}"))?;
        stage::write_new_file_relative_mode(
            input.out_dir,
            &format!("{}/{}", stage::IDENTITY_DIR, stage::ENROLLMENT_MARKER_FILE),
            &marker_bytes,
            0o600,
        )?;

        let generation_dir = identity_dir.join(&generation);
        stage::create_private_dir(&generation_dir)?;
        let generation_prefix = format!("{}/{}", stage::IDENTITY_DIR, generation);
        stage::write_new_file_relative_mode(
            input.out_dir,
            &format!("{generation_prefix}/{}", stage::CLIENT_CERT_FILE),
            input.client_certificate_pem.as_bytes(),
            0o644,
        )?;
        stage::write_new_file_relative_mode(
            input.out_dir,
            &format!("{generation_prefix}/{}", stage::CLIENT_KEY_FILE),
            input.client_key_pem.as_bytes(),
            0o600,
        )?;
        stage::write_new_file_relative_mode(
            input.out_dir,
            &format!("{generation_prefix}/{}", stage::CA_CERT_FILE),
            input.trusts.node_ca_pem.as_bytes(),
            0o644,
        )?;
        stage::write_new_file_relative_mode(
            input.out_dir,
            &format!("{generation_prefix}/{}", stage::SERVER_CERT_FILE),
            input.server_certificate_pem.as_bytes(),
            0o644,
        )?;
        stage::write_new_file_relative_mode(
            input.out_dir,
            &format!("{generation_prefix}/{}", stage::SERVER_KEY_FILE),
            input.server_key_pem.as_bytes(),
            0o600,
        )?;

        let metadata = EnrollmentMetadataRecord {
            schema: 1,
            enrollment_id: &enrollment_id,
            node_id: input.node_id,
            client_serial: Some(&input.response.client_serial),
            server_serial: Some(&input.response.server_serial),
            issued_unix_ms: now_ms,
        };
        let metadata_bytes = serde_json::to_vec(&metadata)
            .map_err(|e| format!("cannot serialize enrollment metadata: {e}"))?;
        stage::write_new_file_relative_mode(
            input.out_dir,
            &format!("{generation_prefix}/{}", stage::ENROLLMENT_METADATA_FILE),
            &metadata_bytes,
            0o644,
        )?;

        let credential = NodeCredentialStaged {
            schema: 1,
            credential_id: &input.response.credential_id,
            secret: &input.response.credential_secret,
            node_id: input.node_id,
            audience: &input.response.credential_audience,
            epoch: input.response.credential_epoch,
        };
        let credential_bytes = serde_json::to_vec(&credential)
            .map_err(|e| format!("cannot serialize node credential: {e}"))?;
        stage::write_new_file_relative_mode(
            input.out_dir,
            &format!("{generation_prefix}/{}", stage::NODE_CREDENTIAL_FILE),
            &credential_bytes,
            0o600,
        )?;

        let stage_metadata = stage::StageMetadata {
            schema_version: 1,
            mode: "token".to_string(),
            node_id: input.node_id.to_string(),
            control_plane_url: input.control_plane_url.to_string(),
            advertise_addr: input.advertise_addr.to_string(),
            ca_fingerprint_sha256: chv_common::sha256_hex_bytes(
                input
                    .trusts
                    .cp_server_ca_ders
                    .first()
                    .ok_or_else(|| "control-plane server CA trust set is empty".to_string())?,
            ),
            cp_client_ca_fingerprint_sha256: input.trusts.cp_client_ca_fingerprint_sha256.clone(),
            node_ca_fingerprint_sha256: input.trusts.node_ca_fingerprint_sha256.clone(),
            identity_generation: Some(generation.clone()),
            enrollment_staged: true,
            agent_grpc_port: Some(input.agent_grpc_port),
        };
        stage::write_public_metadata(
            input.out_dir,
            input.node_id,
            input.control_plane_url,
            input.advertise_addr,
            input.agent_grpc_port,
            &stage_metadata,
        )?;
        Ok(())
    })();
    stage_result?;
    Ok(generation)
}

pub(crate) async fn run_token(input: TokenJoinInput) -> Result<(), String> {
    let target: ControlPlaneTarget = tls::parse_control_plane_target(&input.control_plane_url)?;
    let ca_fingerprint =
        validate::validate_fingerprint_hex(&input.ca_fingerprint, "--ca-fingerprint")?;
    let node_id = validate::validate_node_id(&input.node_id)?;
    let advertise_ip = validate::validate_unicast_ip(&input.advertise_addr)?;
    let advertise_addr = advertise_ip.to_string();
    if input.agent_grpc_port == 0 {
        return Err("--agent-grpc-port must be non-zero".into());
    }
    let token = validate::validate_token_format(&input.token, JOIN_TOKEN_PREFIX, "join token")?;

    // Preflight the operator's destination and allocate our private sibling
    // staging directory before any network call. A non-empty or unwritable
    // out_dir fails here, before JoinNode can consume the one-time token.
    let staging = stage::StagingDir::prepare(&input.out_dir)?;
    let (client_key_pem, client_csr_pem) = generate_node_csr(&node_id)?;
    let (server_key_pem, server_csr_pem) = generate_node_csr(&node_id)?;

    // Step 1: provisional TLS to fetch public trust only. The join token is
    // never sent over this connection.
    let provisional_config = tls::provisional_client_config()?;
    let provisional_channel = tls::connect_tonic_channel(&target, provisional_config).await?;
    let mut discovery_client =
        proto::enrollment_service_client::EnrollmentServiceClient::new(provisional_channel)
            .max_decoding_message_size(256 * 1024)
            .max_encoding_message_size(64 * 1024);
    let trust_response = tokio::time::timeout(
        REQUEST_TIMEOUT,
        discovery_client.get_enrollment_trust(proto::EnrollmentTrustRequest {}),
    )
    .await
    .map_err(|_| "control-plane trust discovery timed out".to_string())?
    .map_err(|status| sanitize_status_error(&status, &token))?
    .into_inner();
    drop(discovery_client);

    let trust = validate_trust_response(trust_response, &ca_fingerprint)?;

    // Step 2: reconnect with the standard chain/hostname verifier pinned to
    // the fingerprint-verified control-plane server CA.
    let pinned_config = tls::pinned_client_config(&trust.cp_server_ca_ders)?;
    let pinned_channel = tls::connect_tonic_channel(&target, pinned_config)
        .await
        .map_err(|e| format!("pinned control-plane TLS connection failed: {e}"))?;
    let mut client = proto::enrollment_service_client::EnrollmentServiceClient::new(pinned_channel)
        .max_decoding_message_size(256 * 1024)
        .max_encoding_message_size(128 * 1024);

    let request = proto::JoinNodeRequest {
        join_token: token.clone(),
        node_id: node_id.clone(),
        advertise_addr: advertise_addr.clone(),
        inventory: Some(build_inventory(
            &node_id,
            &advertise_addr,
            input.agent_grpc_port,
        )),
        versions: Some(build_versions(&node_id)),
        client_csr_pem: client_csr_pem.into_bytes(),
        server_csr_pem: server_csr_pem.into_bytes(),
        migration_tls: None,
    };
    let response = tokio::time::timeout(REQUEST_TIMEOUT, client.join_node(request))
        .await
        .map_err(|_| "token-only enrollment request timed out".to_string())?
        .map_err(|status| sanitize_status_error(&status, &token))?
        .into_inner();

    // From this point on JoinNode has committed on the control plane (and
    // consumed token use), so validate the response fully in memory and stage
    // into our private temporary directory before publishing out_dir. Any
    // local failure after this boundary reports the committed remote state and
    // safe recovery instead of implying the node was not enrolled.
    let validated = validate_join_response(
        response,
        &node_id,
        advertise_ip,
        &trust,
        &client_key_pem,
        &server_key_pem,
    )
    .map_err(|error| post_commit_local_failure(&node_id, error))?;

    stage_token_identity(TokenStaging {
        out_dir: staging.path(),
        node_id: &node_id,
        control_plane_url: &target.url,
        advertise_addr: &advertise_addr,
        agent_grpc_port: input.agent_grpc_port,
        trusts: &trust,
        client_certificate_pem: &validated.client_certificate_pem,
        client_key_pem: &client_key_pem,
        server_certificate_pem: &validated.server_certificate_pem,
        server_key_pem: &server_key_pem,
        response: &validated,
    })
    .map_err(|error| post_commit_local_failure(&node_id, error))?;
    staging
        .commit()
        .map_err(|error| post_commit_local_failure(&node_id, error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{
        BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose,
        IsCa, KeyPair, SanType,
    };
    use serde_json::Value;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    fn ca(name: &str) -> (String, KeyPair) {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        params.distinguished_name.push(DnType::CommonName, name);
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let cert = params.self_signed(&key).unwrap();
        (cert.pem(), key)
    }

    fn trust_fixture() -> (ValidatedTrust, proto::EnrollmentTrustResponse) {
        let (server_ca, _) = ca("cp-server-ca");
        let (client_ca, _) = ca("cp-client-ca");
        let (node_ca, _) = ca("node-ca");
        let fp = validate::pem_fingerprint(&server_ca, "cp-server-ca").unwrap();
        let response = proto::EnrollmentTrustResponse {
            cp_server_ca_pem: server_ca.into_bytes(),
            cp_client_ca_pem: client_ca.into_bytes(),
            node_ca_pem: node_ca.into_bytes(),
        };
        let trust = validate_trust_response(response.clone(), &fp).unwrap();
        (trust, response)
    }

    #[test]
    fn read_token_from_file_and_prefix_validation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token");
        let token = format!("chv_jtok_{}", "cd".repeat(32));
        let mut file = std::fs::File::create(&path).unwrap();
        writeln!(file, "  {token}").unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let read = runtime
            .block_on(read_token(None, Some(&path), false))
            .unwrap();
        assert_eq!(read, token);

        let bad = dir.path().join("bad");
        std::fs::write(&bad, "wrong-prefix").unwrap();
        assert!(runtime
            .block_on(read_token(None, Some(&bad), false))
            .is_err());

        let link = dir.path().join("token-link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let error = runtime
            .block_on(read_token(None, Some(&link), false))
            .expect_err("symlink token file must be refused");
        assert!(
            error.contains("regular file") || error.contains("symlink"),
            "unexpected symlink error: {error}"
        );

        let dir_as_file = dir.path().join("token-dir");
        std::fs::create_dir(&dir_as_file).unwrap();
        let error = runtime
            .block_on(read_token(None, Some(&dir_as_file), false))
            .expect_err("directory token path must be refused");
        assert!(
            error.contains("regular file"),
            "unexpected directory error: {error}"
        );
    }

    #[test]
    fn token_join_refuses_non_empty_out_dir_before_network() {
        let dir = tempfile::tempdir().unwrap();
        let out_dir = dir.path().join("operator-out");
        std::fs::create_dir(&out_dir).unwrap();
        std::fs::write(out_dir.join("keep.txt"), b"keep").unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let error = runtime
            .block_on(run_token(TokenJoinInput {
                control_plane_url: "https://cp.example.test:8443".into(),
                ca_fingerprint: "ab".repeat(32),
                node_id: "hv-01".into(),
                advertise_addr: "192.0.2.11".into(),
                agent_grpc_port: 9443,
                token: format!("chv_jtok_{}", "cd".repeat(32)),
                out_dir: out_dir.clone(),
            }))
            .expect_err("non-empty out dir must fail before any network call");
        assert!(error.contains("must be empty"), "unexpected error: {error}");
        assert_eq!(std::fs::read(out_dir.join("keep.txt")).unwrap(), b"keep");
        assert_eq!(std::fs::read_dir(&out_dir).unwrap().count(), 1);
    }

    #[test]
    fn trust_response_requires_fingerprint_match_and_distinct_domains() {
        let (trust, response) = trust_fixture();
        assert_eq!(trust.node_ca_fingerprint_sha256.len(), 64);

        assert!(validate_trust_response(response.clone(), &"00".repeat(32)).is_err());

        let mut overlap = response;
        overlap.cp_client_ca_pem = overlap.cp_server_ca_pem.clone();
        let fp = validate::pem_fingerprint(
            &String::from_utf8(overlap.cp_server_ca_pem.clone()).unwrap(),
            "cp-server-ca",
        )
        .unwrap();
        assert!(validate_trust_response(overlap, &fp).is_err());
    }

    #[test]
    fn join_response_validation_and_staging_contract() {
        let (server_ca, _) = ca("cp-server-ca");
        let (client_ca, _) = ca("cp-client-ca");
        let node_ca_key = KeyPair::generate().unwrap();
        let mut node_params = CertificateParams::default();
        node_params.distinguished_name = DistinguishedName::new();
        node_params
            .distinguished_name
            .push(DnType::CommonName, "node-ca");
        node_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let node_ca_pem = node_params.self_signed(&node_ca_key).unwrap().pem();
        let trust_response = proto::EnrollmentTrustResponse {
            cp_server_ca_pem: server_ca.into_bytes(),
            cp_client_ca_pem: client_ca.into_bytes(),
            node_ca_pem: node_ca_pem.clone().into_bytes(),
        };
        let fp = validate::pem_fingerprint(
            std::str::from_utf8(&trust_response.cp_server_ca_pem).unwrap(),
            "cp-server-ca",
        )
        .unwrap();
        let trust = validate_trust_response(trust_response, &fp).unwrap();

        let issuer = rcgen::Issuer::from_ca_cert_pem(&node_ca_pem, node_ca_key).unwrap();
        let client_key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let server_key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let make_cert =
            |eku: ExtendedKeyUsagePurpose, serial: &str, ip: Option<IpAddr>, key: &KeyPair| {
                let mut params = CertificateParams::default();
                params.distinguished_name = DistinguishedName::new();
                params.distinguished_name.push(DnType::CommonName, "hv-01");
                params.distinguished_name.push(
                    DnType::OrganizationalUnitName,
                    validate::CERT_CLASS_OU_MANAGED,
                );
                let mut sans = vec![SanType::DnsName(
                    rcgen::string::Ia5String::try_from("hv-01").unwrap(),
                )];
                if let Some(ip) = ip {
                    sans.push(SanType::IpAddress(ip));
                }
                params.subject_alt_names = sans;
                params.is_ca = IsCa::NoCa;
                params.extended_key_usages = vec![eku];
                params.serial_number = Some(rcgen::SerialNumber::from(serial.as_bytes().to_vec()));
                params.not_before = time::OffsetDateTime::now_utc() - time::Duration::minutes(5);
                params.not_after = time::OffsetDateTime::now_utc() + time::Duration::days(1);
                params.signed_by(key, &issuer).unwrap().pem()
            };
        let ip: IpAddr = "192.0.2.11".parse().unwrap();
        let client_cert = make_cert(
            ExtendedKeyUsagePurpose::ClientAuth,
            "1111aaaa",
            None,
            &client_key,
        );
        let server_cert = make_cert(
            ExtendedKeyUsagePurpose::ServerAuth,
            "2222bbbb",
            Some(ip),
            &server_key,
        );
        let join_response = proto::JoinNodeResponse {
            result: Some(proto::ResultMeta {
                status: "ok".into(),
                ..Default::default()
            }),
            issued_node_id: "hv-01".into(),
            certificate_pem: client_cert.into_bytes(),
            server_certificate_pem: server_cert.into_bytes(),
            ca_pem: node_ca_pem.into_bytes(),
            node_credential_id: "chv-cred-test".into(),
            node_credential_secret: "ab".repeat(32),
            node_credential_audience: chv_common::node_agent_audience("hv-01"),
            node_credential_epoch: 1,
            migration_tls: None,
        };
        let validated = validate_join_response(
            join_response.clone(),
            "hv-01",
            ip,
            &trust,
            &client_key.serialize_pem(),
            &server_key.serialize_pem(),
        )
        .unwrap();
        assert_eq!(validated.client_serial, "1111aaaa");
        assert_eq!(validated.server_serial, "2222bbbb");

        let dir = tempfile::tempdir().unwrap();
        let staging = stage::StagingDir::prepare(dir.path()).unwrap();
        let generation = stage_token_identity(TokenStaging {
            out_dir: staging.path(),
            node_id: "hv-01",
            control_plane_url: "https://cp.example.test:8443",
            advertise_addr: "192.0.2.11",
            agent_grpc_port: 9443,
            trusts: &trust,
            client_certificate_pem: &validated.client_certificate_pem,
            client_key_pem: &client_key.serialize_pem(),
            server_certificate_pem: &validated.server_certificate_pem,
            server_key_pem: &server_key.serialize_pem(),
            response: &validated,
        })
        .unwrap();
        staging.commit().unwrap();
        assert!(dir
            .path()
            .join("identity/.enrollment-in-progress")
            .is_file());
        let gen_dir = dir.path().join("identity").join(&generation);
        for name in [
            "client.crt",
            "client.key",
            "ca.crt",
            "server.crt",
            "server.key",
            "enrollment.json",
            "node-credential.json",
        ] {
            assert!(gen_dir.join(name).is_file(), "missing {name}");
        }
        let metadata: Value =
            serde_json::from_slice(&std::fs::read(dir.path().join("metadata.json")).unwrap())
                .unwrap();
        assert_eq!(metadata["mode"], "token");
        assert_eq!(metadata["enrollment_staged"], true);
        assert_eq!(metadata["identity_generation"], generation);
        let marker: Value = serde_json::from_slice(
            &std::fs::read(dir.path().join("identity/.enrollment-in-progress")).unwrap(),
        )
        .unwrap();
        let enrollment: Value =
            serde_json::from_slice(&std::fs::read(gen_dir.join("enrollment.json")).unwrap())
                .unwrap();
        assert_eq!(marker["enrollment_id"], enrollment["enrollment_id"]);
        assert_eq!(marker["node_id"], "hv-01");
        assert_eq!(enrollment["client_serial"], "1111aaaa");
        let credential: Value =
            serde_json::from_slice(&std::fs::read(gen_dir.join("node-credential.json")).unwrap())
                .unwrap();
        assert_eq!(credential["schema"], 1);
        assert_eq!(credential["audience"], "chv:agent:hv-01");
        let credential_mode = std::fs::metadata(gen_dir.join("node-credential.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(credential_mode, 0o600);
        assert!(!dir.path().join("jwt.secret").exists());
    }

    #[test]
    fn join_response_rejects_wrong_class_and_unexpected_migration() {
        let (server_ca, _) = ca("cp-server-ca");
        let (client_ca, _) = ca("cp-client-ca");
        let node_ca_key = KeyPair::generate().unwrap();
        let mut node_params = CertificateParams::default();
        node_params.distinguished_name = DistinguishedName::new();
        node_params
            .distinguished_name
            .push(DnType::CommonName, "node-ca");
        node_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let node_ca_pem = node_params.self_signed(&node_ca_key).unwrap().pem();
        let trust_response = proto::EnrollmentTrustResponse {
            cp_server_ca_pem: server_ca.into_bytes(),
            cp_client_ca_pem: client_ca.into_bytes(),
            node_ca_pem: node_ca_pem.clone().into_bytes(),
        };
        let fp = validate::pem_fingerprint(
            std::str::from_utf8(&trust_response.cp_server_ca_pem).unwrap(),
            "cp-server-ca",
        )
        .unwrap();
        let trust = validate_trust_response(trust_response, &fp).unwrap();
        let issuer = rcgen::Issuer::from_ca_cert_pem(&node_ca_pem, node_ca_key).unwrap();
        let client_key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let server_key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let make_cert = |class_ou: &str,
                         eku: ExtendedKeyUsagePurpose,
                         serial: &str,
                         ip: Option<IpAddr>,
                         key: &KeyPair| {
            let mut params = CertificateParams::default();
            params.distinguished_name = DistinguishedName::new();
            params.distinguished_name.push(DnType::CommonName, "hv-01");
            params
                .distinguished_name
                .push(DnType::OrganizationalUnitName, class_ou);
            let mut sans = vec![SanType::DnsName(
                rcgen::string::Ia5String::try_from("hv-01").unwrap(),
            )];
            if let Some(ip) = ip {
                sans.push(SanType::IpAddress(ip));
            }
            params.subject_alt_names = sans;
            params.is_ca = IsCa::NoCa;
            params.extended_key_usages = vec![eku];
            params.serial_number = Some(rcgen::SerialNumber::from(serial.as_bytes().to_vec()));
            params.not_before = time::OffsetDateTime::now_utc() - time::Duration::minutes(5);
            params.not_after = time::OffsetDateTime::now_utc() + time::Duration::days(1);
            params.signed_by(key, &issuer).unwrap().pem()
        };
        let ip: IpAddr = "192.0.2.11".parse().unwrap();
        let client_cert = make_cert(
            validate::CERT_CLASS_OU_MANAGED,
            ExtendedKeyUsagePurpose::ClientAuth,
            "1111aaaa",
            None,
            &client_key,
        );
        let server_cert = make_cert(
            validate::CERT_CLASS_OU_BOOTSTRAP,
            ExtendedKeyUsagePurpose::ServerAuth,
            "2222bbbb",
            Some(ip),
            &server_key,
        );
        let response = proto::JoinNodeResponse {
            result: Some(proto::ResultMeta {
                status: "ok".into(),
                ..Default::default()
            }),
            issued_node_id: "hv-01".into(),
            certificate_pem: client_cert.into_bytes(),
            server_certificate_pem: server_cert.into_bytes(),
            ca_pem: node_ca_pem.clone().into_bytes(),
            node_credential_id: "chv-cred-test".into(),
            node_credential_secret: "ab".repeat(32),
            node_credential_audience: chv_common::node_agent_audience("hv-01"),
            node_credential_epoch: 1,
            migration_tls: None,
        };
        assert!(validate_join_response(
            response.clone(),
            "hv-01",
            ip,
            &trust,
            &client_key.serialize_pem(),
            &server_key.serialize_pem(),
        )
        .is_err());
        let mut with_migration = response;
        with_migration.migration_tls = Some(proto::MigrationTlsIdentity::default());
        assert!(validate_join_response(
            with_migration,
            "hv-01",
            ip,
            &trust,
            &client_key.serialize_pem(),
            &server_key.serialize_pem(),
        )
        .is_err());
    }
}

//! Generation-based node identity storage.
//!
//! Node credentials are written as a complete candidate generation under
//! `{runtime_dir}/identity/<generation>/`, validated as a set, and only then
//! selected by atomically replacing the `identity/current` pointer. For a
//! **rotation** the pointer replace is the single commit point: a crash before
//! it leaves the previous generation live, and a crash after it leaves a
//! complete generation that the next startup can resolve.
//!
//! Enrollment has one extra recovery step. A crash between the generation
//! rename and the pointer replace leaves a complete, pointerless generation
//! after the control plane has already consumed the one-time bootstrap token.
//! [`resolve_enrollment_generation`] may then select that generation **only**
//! when its `enrollment.json` matches the durable in-progress marker, and
//! [`adopt_generation`] repoints `identity/current` before the enrollment is
//! recorded as complete. A pointerless generation is never adopted by normal
//! rotation resolution.
//!
//! A failed rotation never overwrites the live generation, and the cache is
//! only updated after the pointer commit. The previous generation is retained
//! as the last-known-good fallback for startup recovery.

use chv_agent_core::agent_server::TcpListenerConfig;
use serde::{Deserialize, Serialize};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;
use tracing::warn;
use uuid::Uuid;

pub const IDENTITY_DIR: &str = "identity";
const CURRENT_POINTER: &str = "current";
const PREVIOUS_POINTER: &str = "previous";

const CLIENT_CERTIFICATE: &str = "client.crt";
const CLIENT_PRIVATE_KEY: &str = "client.key";
const CA_CERTIFICATE: &str = "ca.crt";
const SERVER_CERTIFICATE: &str = "server.crt";
const SERVER_PRIVATE_KEY: &str = "server.key";

/// Durable enrollment metadata written *inside* an enrollment generation.
///
/// For a rotation the pointer commit is the only commit point, so a crash
/// between the commit and the cache save must still leave a self-describing
/// identity. This file is that description: the next startup can rebuild the
/// cache from it without the one-time bootstrap token (which the control plane
/// consumed). For enrollment it is also the proof that lets a complete but
/// pointerless generation be adopted: the enrollment id and node id must match
/// the durable marker exactly.
pub const ENROLLMENT_METADATA: &str = "enrollment.json";

/// Durable "enrollment in progress" marker. It is written before a generation
/// is published and removed only after the cache that records the enrollment
/// is durably saved. The leading dot keeps it out of the generation namespace
/// (`is_generation_name` rejects it), so it can never be selected as identity
/// material.
pub const ENROLLMENT_MARKER: &str = ".enrollment-in-progress";

/// Directory that holds identity generations and the selection pointers.
pub fn identity_dir(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join(IDENTITY_DIR)
}

/// Typed identity-storage failure. Every variant names the operation and path;
/// callers surface it as a rotation/startup error without losing the reason.
#[derive(Debug)]
pub enum IdentityError {
    Io {
        action: &'static str,
        path: PathBuf,
        source: io::Error,
    },
    Invalid {
        path: PathBuf,
        reason: String,
    },
}

impl IdentityError {
    fn io(action: &'static str, path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            action,
            path: path.into(),
            source,
        }
    }

    fn invalid(path: impl Into<PathBuf>, reason: impl Into<String>) -> Self {
        Self::Invalid {
            path: path.into(),
            reason: reason.into(),
        }
    }
}

impl std::fmt::Display for IdentityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io {
                action,
                path,
                source,
            } => write!(
                f,
                "identity {action} at {} failed: {source}",
                path.display()
            ),
            Self::Invalid { path, reason } => {
                write!(
                    f,
                    "identity material at {} is invalid: {reason}",
                    path.display()
                )
            }
        }
    }
}

impl std::error::Error for IdentityError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Invalid { .. } => None,
        }
    }
}

/// Paths that make up one identity set. `generation` is `Some` for a managed
/// generation and `None` for the pre-generation flat cache layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityPaths {
    pub generation: Option<String>,
    pub client_certificate: PathBuf,
    pub client_private_key: PathBuf,
    pub ca_certificate: PathBuf,
    pub server_certificate: Option<PathBuf>,
    pub server_private_key: Option<PathBuf>,
}

impl IdentityPaths {
    fn for_generation(identity_dir: &Path, generation: &str) -> Self {
        let dir = identity_dir.join(generation);
        Self {
            generation: Some(generation.to_string()),
            client_certificate: dir.join(CLIENT_CERTIFICATE),
            client_private_key: dir.join(CLIENT_PRIVATE_KEY),
            ca_certificate: dir.join(CA_CERTIFICATE),
            server_certificate: Some(dir.join(SERVER_CERTIFICATE)),
            server_private_key: Some(dir.join(SERVER_PRIVATE_KEY)),
        }
    }

    /// The pre-generation flat files written by enrollment. Used only as a
    /// last-resort fallback when every generation (and the cache paths) is
    /// unusable, so the first rotation does not lose the enrollment identity.
    fn legacy(runtime_dir: &Path) -> Self {
        Self {
            generation: None,
            client_certificate: runtime_dir.join("agent.crt"),
            client_private_key: runtime_dir.join("agent.key"),
            ca_certificate: runtime_dir.join("ca.crt"),
            server_certificate: Some(runtime_dir.join("agent-server.crt")),
            server_private_key: Some(runtime_dir.join("agent-server.key")),
        }
    }
}

/// The already-read material for a new generation.
#[derive(Debug, Clone, Copy)]
pub struct GenerationMaterial<'a> {
    pub client_certificate: &'a [u8],
    pub client_private_key: &'a [u8],
    pub ca_certificate: &'a [u8],
    pub server_certificate: Option<&'a [u8]>,
    pub server_private_key: Option<&'a [u8]>,
    /// Enrollment metadata, written as [`ENROLLMENT_METADATA`] inside the
    /// generation. `None` for rotations, which are not an enrollment.
    pub enrollment: Option<&'a EnrollmentMetadata>,
}

/// Enrollment metadata persisted in a published generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentMetadata {
    pub schema: u32,
    /// The intent this generation fulfils. A marker whose id does not match
    /// never finalizes an enrollment.
    pub enrollment_id: String,
    pub node_id: String,
    pub client_serial: Option<String>,
    pub server_serial: Option<String>,
    pub issued_unix_ms: i64,
}

impl EnrollmentMetadata {
    pub const SCHEMA: u32 = 1;
}

/// The durable intent written before an enrollment generation is published.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentIntent {
    pub schema: u32,
    pub enrollment_id: String,
    pub node_id: String,
    pub client_serial: Option<String>,
    pub started_unix_ms: i64,
}

impl EnrollmentIntent {
    pub const SCHEMA: u32 = 1;

    pub fn new(
        node_id: impl Into<String>,
        client_serial: Option<String>,
        started_unix_ms: i64,
    ) -> Self {
        Self {
            schema: Self::SCHEMA,
            enrollment_id: Uuid::new_v4().to_string(),
            node_id: node_id.into(),
            client_serial,
            started_unix_ms,
        }
    }
}

/// The configured trust anchor and identity used to validate a staged server
/// pair exactly as the live listener will.
#[derive(Debug, Clone, Copy)]
pub struct ServerValidation<'a> {
    pub client_ca_path: &'a Path,
    pub allowed_client_identity: &'a str,
}

/// Test-only write failure injection. Production callers pass the default.
#[derive(Debug, Clone, Copy, Default)]
pub struct StageHooks {
    pub fail_write_at: Option<usize>,
    /// Fail after the staging directory became a generation directory but
    /// before the pointer commit, exercising the durable-abort path.
    pub fail_after_generation_rename: bool,
    /// Fail after the staging directory became a generation directory and
    /// leave the complete generation in place with no pointer naming it.
    /// This is the test-only simulation of a crash in that window; the
    /// generation is otherwise indistinguishable from a real published one.
    pub fail_after_generation_rename_keeping_generation: bool,
    /// Fail the `previous` pointer write (before the current pointer commit).
    pub fail_previous_pointer: bool,
}

#[derive(Debug, Clone)]
pub struct PublishedGeneration {
    pub generation: String,
    pub paths: IdentityPaths,
}

#[derive(Debug, Clone)]
pub struct ResolvedIdentity {
    pub paths: IdentityPaths,
    pub generation: Option<String>,
}

/// True when `name` is one of our generation names. This is also the path
/// traversal guard for a pointer file: a corrupted pointer is ignored, never
/// followed outside the identity directory.
fn is_generation_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn generation_name(now_unix_ms: i64) -> String {
    let id = Uuid::new_v4().simple().to_string();
    format!("g{now_unix_ms:013}-{}", &id[..12])
}

async fn fsync_dir(path: &Path) -> Result<(), IdentityError> {
    let directory = tokio::fs::File::open(path)
        .await
        .map_err(|e| IdentityError::io("open directory for fsync", path, e))?;
    directory
        .sync_all()
        .await
        .map_err(|e| IdentityError::io("fsync directory", path, e))
}

async fn ensure_identity_dir(identity_dir: &Path) -> Result<(), IdentityError> {
    tokio::fs::create_dir_all(identity_dir)
        .await
        .map_err(|e| IdentityError::io("create identity directory", identity_dir, e))?;
    let metadata = tokio::fs::symlink_metadata(identity_dir)
        .await
        .map_err(|e| IdentityError::io("inspect identity directory", identity_dir, e))?;
    if !metadata.file_type().is_dir() {
        return Err(IdentityError::invalid(
            identity_dir,
            "identity path must be a real directory, not a symlink or special file",
        ));
    }
    tokio::fs::set_permissions(identity_dir, std::fs::Permissions::from_mode(0o700))
        .await
        .map_err(|e| IdentityError::io("set identity directory mode", identity_dir, e))?;
    Ok(())
}

async fn create_staging_dir(identity_dir: &Path) -> Result<PathBuf, IdentityError> {
    let staging = identity_dir.join(format!(".staging-{}", Uuid::new_v4().simple()));
    tokio::fs::create_dir(&staging)
        .await
        .map_err(|e| IdentityError::io("create identity staging directory", &staging, e))?;
    tokio::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o700))
        .await
        .map_err(|e| IdentityError::io("set identity staging directory mode", &staging, e))?;
    Ok(staging)
}

async fn write_staged_file(
    path: &Path,
    contents: &[u8],
    mode: u32,
    write_index: usize,
    hooks: StageHooks,
) -> Result<(), IdentityError> {
    if hooks.fail_write_at == Some(write_index) {
        return Err(IdentityError::io(
            "write staged identity file",
            path,
            io::Error::other("injected staged identity write failure"),
        ));
    }
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .await
        .map_err(|e| IdentityError::io("create staged identity file", path, e))?;
    file.write_all(contents)
        .await
        .map_err(|e| IdentityError::io("write staged identity file", path, e))?;
    file.sync_all()
        .await
        .map_err(|e| IdentityError::io("fsync staged identity file", path, e))
}

/// Read a pointer file. A missing or malformed pointer is `None` rather than an
/// error so startup can fall through to the previous/newest valid generation.
async fn read_pointer(identity_dir: &Path, name: &str) -> Option<String> {
    let path = identity_dir.join(name);
    match tokio::fs::read_to_string(&path).await {
        Ok(contents) => {
            let value = contents.trim();
            if is_generation_name(value) {
                Some(value.to_string())
            } else {
                warn!(
                    path = %path.display(),
                    value,
                    "identity pointer is not a valid generation name; ignoring it"
                );
                None
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            warn!(path = %path.display(), %error, "cannot read identity pointer");
            None
        }
    }
}

/// Atomically replace one pointer file: temp + fsync + rename + directory
/// fsync. The rename is the commit point for that pointer.
async fn write_pointer(
    identity_dir: &Path,
    name: &str,
    generation: &str,
) -> Result<(), IdentityError> {
    let path = identity_dir.join(name);
    let temp = identity_dir.join(format!(".{name}.tmp-{}", Uuid::new_v4().simple()));
    let write = async {
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(&temp)
            .await?;
        file.write_all(generation.as_bytes()).await?;
        file.write_all(b"\n").await?;
        file.sync_all().await?;
        Ok::<(), io::Error>(())
    }
    .await;
    if let Err(error) = write {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(IdentityError::io("write identity pointer", &path, error));
    }
    if let Err(error) = tokio::fs::rename(&temp, &path).await {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(IdentityError::io("publish identity pointer", &path, error));
    }
    fsync_dir(identity_dir).await
}

async fn remove_pointer(identity_dir: &Path, name: &str) -> Result<(), IdentityError> {
    let path = identity_dir.join(name);
    match tokio::fs::remove_file(&path).await {
        Ok(()) => fsync_dir(identity_dir).await,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(IdentityError::io("remove identity pointer", &path, error)),
    }
}

/// Remove a directory and fsync the identity directory, so a removal that was
/// reported as complete cannot be undone by the next power loss.
async fn remove_dir_all_durable(identity_dir: &Path, path: &Path) -> Result<(), IdentityError> {
    match tokio::fs::remove_dir_all(path).await {
        Ok(()) => fsync_dir(identity_dir).await,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(IdentityError::io("remove identity directory", path, error)),
    }
}

/// Move a generation out of the selectable namespace and delete it.
///
/// The rename is atomic and fsynced *before* the recursive delete, so a power
/// loss in the middle of the delete leaves a `.discard-*` directory that
/// [`resolve_identity`] ignores (`is_generation_name` rejects leading dots).
/// A generation whose publication was reported as aborted therefore cannot
/// become the active identity after a crash.
async fn discard_generation_durable(identity_dir: &Path, path: &Path) -> Result<(), IdentityError> {
    if !tokio::fs::try_exists(path).await.unwrap_or(false) {
        return Ok(());
    }
    let discard = identity_dir.join(format!(".discard-{}", Uuid::new_v4().simple()));
    tokio::fs::rename(path, &discard)
        .await
        .map_err(|e| IdentityError::io("quarantine identity generation", path, e))?;
    fsync_dir(identity_dir).await?;
    remove_dir_all_durable(identity_dir, &discard).await
}

/// Durably record that an enrollment is about to be published.
///
/// The marker is written *before* the generation and cleared only after the
/// cache that records the enrollment is durably saved. A crash anywhere in
/// between leaves enough state for startup to finish the enrollment instead of
/// consuming a second (unavailable) bootstrap token.
pub async fn begin_enrollment(
    runtime_dir: &Path,
    intent: &EnrollmentIntent,
) -> Result<(), IdentityError> {
    let identity_dir = identity_dir(runtime_dir);
    ensure_identity_dir(&identity_dir).await?;
    let path = identity_dir.join(ENROLLMENT_MARKER);
    let contents = serde_json::to_vec(intent).map_err(|e| {
        IdentityError::invalid(&path, format!("cannot serialize enrollment intent: {e}"))
    })?;
    match tokio::fs::symlink_metadata(&path).await {
        Ok(metadata) if !metadata.file_type().is_file() => {
            return Err(IdentityError::invalid(
                &path,
                "enrollment marker must be a regular file, not a symlink or special file",
            ))
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(IdentityError::io("inspect enrollment marker", &path, error)),
    }
    let write = async {
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .await?;
        file.write_all(&contents).await?;
        file.sync_all().await?;
        Ok::<(), io::Error>(())
    }
    .await;
    write.map_err(|e| IdentityError::io("write enrollment marker", &path, e))?;
    fsync_dir(&identity_dir).await
}

/// Read the durable enrollment intent, if one was recorded.
///
/// `None` means "no marker" or "unreadable marker"; startup treats both as
/// "nothing to finalize" and falls back to normal enrollment.
pub async fn enrollment_intent(runtime_dir: &Path) -> Option<EnrollmentIntent> {
    let path = identity_dir(runtime_dir).join(ENROLLMENT_MARKER);
    match tokio::fs::read(&path).await {
        Ok(contents) => match serde_json::from_slice(&contents) {
            Ok(intent) => Some(intent),
            Err(error) => {
                warn!(
                    path = %path.display(),
                    %error,
                    "enrollment marker is unreadable; ignoring it"
                );
                None
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            warn!(path = %path.display(), %error, "cannot read enrollment marker");
            None
        }
    }
}

/// Clear the enrollment marker durably (only after the cache was saved).
pub async fn clear_enrollment_marker(runtime_dir: &Path) -> Result<(), IdentityError> {
    let identity_dir = identity_dir(runtime_dir);
    remove_pointer(&identity_dir, ENROLLMENT_MARKER).await
}

/// Read the enrollment metadata carried by one generation, if it has any.
pub async fn read_generation_metadata(
    runtime_dir: &Path,
    generation: &str,
) -> Option<EnrollmentMetadata> {
    if !is_generation_name(generation) {
        return None;
    }
    let path = identity_dir(runtime_dir)
        .join(generation)
        .join(ENROLLMENT_METADATA);
    match tokio::fs::read(&path).await {
        Ok(contents) => match serde_json::from_slice(&contents) {
            Ok(metadata) => Some(metadata),
            Err(error) => {
                warn!(
                    path = %path.display(),
                    %error,
                    "identity generation enrollment metadata is unreadable"
                );
                None
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            warn!(path = %path.display(), %error, "cannot read generation metadata");
            None
        }
    }
}

/// Delete generations that are neither `current`, `previous`, nor named in
/// `keep`, plus staging/discard leftovers from an interrupted publish.
///
/// Called only after the cache durably records the committed generation, so a
/// stale generation can never be the only copy of the live identity. The
/// pointers are re-read here rather than trusted from the caller: the
/// generation named by `previous` is the last-known-good fallback and must
/// survive even if the caller's `keep` list omitted it.
pub async fn prune_generations(runtime_dir: &Path, keep: &[&str]) -> Result<(), IdentityError> {
    let identity_dir = identity_dir(runtime_dir);
    let mut keep: Vec<String> = keep
        .iter()
        .filter(|name| is_generation_name(name))
        .map(|name| (*name).to_string())
        .collect();
    for pointer in [CURRENT_POINTER, PREVIOUS_POINTER] {
        if let Some(generation) = read_pointer(&identity_dir, pointer).await {
            if !keep.contains(&generation) {
                keep.push(generation);
            }
        }
    }

    for generation in list_generations(&identity_dir).await {
        if keep.contains(&generation) {
            continue;
        }
        if let Err(error) =
            discard_generation_durable(&identity_dir, &identity_dir.join(&generation)).await
        {
            warn!(
                generation,
                error = %error,
                "cannot prune an older identity generation; it stays selectable only if a \
                 pointer names it"
            );
        }
    }

    // Staging and discard directories are never selectable. Remove leftovers
    // from a publish that crashed before its own cleanup.
    let mut entries = match tokio::fs::read_dir(&identity_dir).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(IdentityError::io(
                "list identity directory",
                &identity_dir,
                error,
            ))
        }
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !(name.starts_with(".staging-") || name.starts_with(".discard-")) {
            continue;
        }
        if let Err(error) = remove_dir_all_durable(&identity_dir, &entry.path()).await {
            warn!(
                path = %entry.path().display(),
                error = %error,
                "cannot remove an interrupted identity staging/discard directory"
            );
        }
    }
    Ok(())
}

/// List managed generations, newest first. Names are lexically sortable by the
/// timestamp prefix.
async fn list_generations(identity_dir: &Path) -> Vec<String> {
    let mut generations = Vec::new();
    let mut entries = match tokio::fs::read_dir(identity_dir).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return generations,
        Err(error) => {
            warn!(
                path = %identity_dir.display(),
                %error,
                "cannot list identity generations"
            );
            return generations;
        }
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !is_generation_name(name) {
            continue;
        }
        match entry.file_type().await {
            Ok(file_type) if file_type.is_dir() => generations.push(name.to_string()),
            _ => {}
        }
    }
    generations.sort_unstable_by(|a, b| b.cmp(a));
    generations
}

/// Validate a client certificate/key/CA set by building the rustls client
/// configuration. rustls compares the key's SubjectPublicKeyInfo with the
/// certificate, so a mismatched pair is rejected here rather than at the first
/// control-plane dial.
fn validate_client_identity_material(
    certificate_pem: &[u8],
    private_key_pem: &[u8],
    ca_pem: &[u8],
) -> Result<(), String> {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};

    let certificates: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(certificate_pem)
            .collect::<Result<_, _>>()
            .map_err(|e| format!("client certificate is not a valid PEM certificate: {e}"))?;
    if certificates.is_empty() {
        return Err("client certificate PEM contains no certificate".to_string());
    }
    let private_key = PrivateKeyDer::from_pem_slice(private_key_pem)
        .map_err(|e| format!("client private key is not a valid PEM private key: {e}"))?;

    let mut roots = rustls::RootCertStore::empty();
    let mut ca_count = 0usize;
    for certificate in CertificateDer::pem_slice_iter(ca_pem) {
        let certificate =
            certificate.map_err(|e| format!("client CA is not a valid PEM certificate: {e}"))?;
        roots
            .add(certificate)
            .map_err(|e| format!("client CA cannot be trusted as a CA: {e}"))?;
        ca_count += 1;
    }
    if ca_count == 0 {
        return Err("client CA PEM contains no certificate".to_string());
    }

    // ring is the workspace-wide provider (root Cargo.toml).
    #[allow(deprecated)]
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("cannot enable default TLS protocol versions: {e}"))?
        .with_root_certificates(roots)
        .with_client_auth_cert(certificates, private_key)
        .map_err(|e| {
            format!(
                "client private key does not match the certificate, or the chain is unusable: {e}"
            )
        })?;
    Ok(())
}

async fn validate_client_paths(paths: &IdentityPaths) -> Result<(), IdentityError> {
    let certificate = tokio::fs::read(&paths.client_certificate)
        .await
        .map_err(|e| IdentityError::io("read client certificate", &paths.client_certificate, e))?;
    let private_key = tokio::fs::read(&paths.client_private_key)
        .await
        .map_err(|e| IdentityError::io("read client private key", &paths.client_private_key, e))?;
    let ca = tokio::fs::read(&paths.ca_certificate)
        .await
        .map_err(|e| IdentityError::io("read client CA", &paths.ca_certificate, e))?;
    validate_client_identity_material(&certificate, &private_key, &ca)
        .map_err(|reason| IdentityError::invalid(&paths.client_certificate, reason))
}

async fn validate_server_paths(
    paths: &IdentityPaths,
    validation: ServerValidation<'_>,
) -> Result<(), IdentityError> {
    let (Some(certificate), Some(private_key)) = (
        paths.server_certificate.as_deref(),
        paths.server_private_key.as_deref(),
    ) else {
        return Err(IdentityError::invalid(
            &paths.client_certificate,
            "generation has no node-server certificate/key pair",
        ));
    };
    TcpListenerConfig::from_files(
        certificate,
        private_key,
        validation.client_ca_path,
        validation.allowed_client_identity,
    )
    .await
    .map(|_| ())
    .map_err(|error| IdentityError::invalid(certificate, error.to_string()))
}

async fn candidate_is_valid(
    paths: &IdentityPaths,
    expected_node_id: &str,
    server_validation: Option<ServerValidation<'_>>,
    require_server: bool,
) -> Result<(), IdentityError> {
    validate_client_paths(paths).await?;
    validate_certificate_identity(
        &paths.client_certificate,
        expected_node_id,
        "node client certificate",
    )
    .await?;
    if require_server {
        let validation = server_validation.ok_or_else(|| {
            IdentityError::invalid(
                &paths.client_certificate,
                "server validation not configured",
            )
        })?;
        validate_server_paths(paths, validation).await?;
        let server_certificate = paths.server_certificate.as_deref().ok_or_else(|| {
            IdentityError::invalid(
                &paths.client_certificate,
                "generation has no node-server certificate/key pair",
            )
        })?;
        validate_certificate_identity(
            server_certificate,
            expected_node_id,
            "node server certificate",
        )
        .await?;
    }
    Ok(())
}

/// Refuse identity material whose certificate names a different node.
///
/// Loading a certificate and its matching key proves the pair is intact, not
/// that it belongs to this node. Both node identities are minted with
/// `CN = node_id`, so a recovered certificate that does not name the
/// configured/cached node id is never safe to serve.
async fn validate_certificate_identity(
    path: &Path,
    expected_node_id: &str,
    role: &str,
) -> Result<(), IdentityError> {
    if expected_node_id.trim().is_empty() {
        return Err(IdentityError::invalid(
            path,
            format!("{role} cannot be bound: no configured or cached node id is known"),
        ));
    }
    let pem = tokio::fs::read(path)
        .await
        .map_err(|e| IdentityError::io("read certificate for identity binding", path, e))?;
    let common_name = chv_agent_core::tls::certificate_common_name_from_pem(&pem, role)
        .map_err(|reason| IdentityError::invalid(path, reason))?;
    if common_name != expected_node_id {
        return Err(IdentityError::invalid(
            path,
            format!(
                "{role} names node {common_name:?}, not the expected node id \
                 {expected_node_id:?}; refusing to adopt it"
            ),
        ));
    }
    Ok(())
}

/// Write, validate, and publish a new generation. For a rotation the current
/// pointer replace is the only commit point; nothing at the old paths is
/// touched. Enrollment callers get the same publish path and finalize the
/// pointer through [`adopt_generation`] if they crash before this function
/// commits it.
pub async fn publish_generation(
    runtime_dir: &Path,
    material: GenerationMaterial<'_>,
    server_validation: Option<ServerValidation<'_>>,
    hooks: StageHooks,
) -> Result<PublishedGeneration, IdentityError> {
    let identity_dir = identity_dir(runtime_dir);
    ensure_identity_dir(&identity_dir).await?;
    let staging = create_staging_dir(&identity_dir).await?;

    let staged = async {
        write_staged_file(
            &staging.join(CLIENT_CERTIFICATE),
            material.client_certificate,
            0o644,
            0,
            hooks,
        )
        .await?;
        write_staged_file(
            &staging.join(CLIENT_PRIVATE_KEY),
            material.client_private_key,
            0o600,
            1,
            hooks,
        )
        .await?;
        write_staged_file(
            &staging.join(CA_CERTIFICATE),
            material.ca_certificate,
            0o644,
            2,
            hooks,
        )
        .await?;
        let wrote_server = match (material.server_certificate, material.server_private_key) {
            (Some(server_certificate), Some(server_private_key)) => {
                write_staged_file(
                    &staging.join(SERVER_CERTIFICATE),
                    server_certificate,
                    0o644,
                    3,
                    hooks,
                )
                .await?;
                write_staged_file(
                    &staging.join(SERVER_PRIVATE_KEY),
                    server_private_key,
                    0o600,
                    4,
                    hooks,
                )
                .await?;
                true
            }
            _ => false,
        };
        if let Some(enrollment) = material.enrollment {
            let metadata = serde_json::to_vec(enrollment).map_err(|error| {
                IdentityError::invalid(
                    staging.join(ENROLLMENT_METADATA),
                    format!("cannot serialize enrollment metadata: {error}"),
                )
            })?;
            write_staged_file(
                &staging.join(ENROLLMENT_METADATA),
                &metadata,
                0o644,
                5,
                hooks,
            )
            .await?;
        }
        Ok(wrote_server)
    }
    .await;

    let wrote_server = match staged {
        Ok(wrote_server) => wrote_server,
        Err(error) => {
            let _ = remove_dir_all_durable(&identity_dir, &staging).await;
            return Err(error);
        }
    };

    // Every file and the staging directory must be durable before validation,
    // so a crash after the pointer commit can never expose partial bytes.
    if let Err(error) = fsync_dir(&staging).await {
        let _ = remove_dir_all_durable(&identity_dir, &staging).await;
        return Err(error);
    }

    let staged_paths = IdentityPaths {
        generation: None,
        client_certificate: staging.join(CLIENT_CERTIFICATE),
        client_private_key: staging.join(CLIENT_PRIVATE_KEY),
        ca_certificate: staging.join(CA_CERTIFICATE),
        server_certificate: wrote_server.then(|| staging.join(SERVER_CERTIFICATE)),
        server_private_key: wrote_server.then(|| staging.join(SERVER_PRIVATE_KEY)),
    };
    let validation = async {
        validate_client_paths(&staged_paths).await?;
        if wrote_server {
            // A listener validates the pair before it can serve it. Without a
            // TCP listener (single-host) the pair is still stored for a later
            // multi-host rollout, but there is no configured client CA to
            // build the server config with.
            if let Some(validation) = server_validation {
                validate_server_paths(&staged_paths, validation).await?;
            }
        }
        Ok::<(), IdentityError>(())
    }
    .await;
    if let Err(error) = validation {
        let _ = remove_dir_all_durable(&identity_dir, &staging).await;
        return Err(error);
    }

    let generation = generation_name(chv_common::now_unix_ms());
    let generation_dir = identity_dir.join(&generation);
    if let Err(error) = tokio::fs::rename(&staging, &generation_dir).await {
        let _ = remove_dir_all_durable(&identity_dir, &staging).await;
        return Err(IdentityError::io(
            "publish identity generation",
            &generation_dir,
            error,
        ));
    }
    if let Err(error) = fsync_dir(&identity_dir).await {
        let _ = remove_dir_all_durable(&identity_dir, &generation_dir).await;
        return Err(error);
    }

    // Test-only crash point: the generation exists on disk, is complete, and
    // no pointer names it. Unlike `fail_after_generation_rename`, this leaves
    // the generation selectable for enrollment finalization.
    if hooks.fail_after_generation_rename_keeping_generation {
        return Err(IdentityError::io(
            "publish identity generation",
            &generation_dir,
            io::Error::other(
                "injected publish failure after the generation rename (generation kept)",
            ),
        ));
    }

    // Test-only crash point: the generation exists on disk, but no pointer
    // names it and the caller never saw success.
    if hooks.fail_after_generation_rename {
        let _ = discard_generation_durable(&identity_dir, &generation_dir).await;
        return Err(IdentityError::io(
            "publish identity generation",
            &generation_dir,
            io::Error::other("injected publish failure after the generation rename"),
        ));
    }

    let current = read_pointer(&identity_dir, CURRENT_POINTER).await;
    let previous = current
        .as_deref()
        .filter(|current| *current != generation)
        .map(str::to_string);

    // Test-only crash point: abort before either pointer commit.
    if hooks.fail_previous_pointer {
        let _ = discard_generation_durable(&identity_dir, &generation_dir).await;
        return Err(IdentityError::io(
            "publish identity pointer",
            identity_dir.join(CURRENT_POINTER),
            io::Error::other("injected publish failure before the pointer commit"),
        ));
    }

    // Record the last-known-good pointer before changing `current`. A failure
    // here aborts the rotation with `current` untouched.
    if let Some(previous) = previous.as_deref() {
        if let Err(error) = write_pointer(&identity_dir, PREVIOUS_POINTER, previous).await {
            let _ = discard_generation_durable(&identity_dir, &generation_dir).await;
            return Err(error);
        }
    }

    // The commit point.
    if let Err(error) = write_pointer(&identity_dir, CURRENT_POINTER, &generation).await {
        let _ = discard_generation_durable(&identity_dir, &generation_dir).await;
        return Err(error);
    }

    let paths = IdentityPaths::for_generation(&identity_dir, &generation);
    Ok(PublishedGeneration { generation, paths })
}

/// Resolve the newest usable identity: `current`, then `previous`, then the
/// pre-generation cache paths, then the flat enrollment layout. A candidate
/// must prove both pairs **and** that its certificate names `expected_node_id`
/// before it is selected; a corrupted current generation therefore falls back
/// instead of failing startup, and an identity for another node is refused.
///
/// Ordinary recovery deliberately does **not** scan `identity/` for
/// pointerless generations. A complete but unreferenced generation is only
/// legitimate in the enrollment-finalization crash window, where
/// [`resolve_enrollment_generation`] matches it to the durable marker; letting
/// ordinary recovery adopt any valid generation would re-admit the exact
/// generation that finalization refused.
pub async fn resolve_identity(
    runtime_dir: &Path,
    expected_node_id: &str,
    cached: Option<&IdentityPaths>,
    server_validation: Option<ServerValidation<'_>>,
    require_server: bool,
) -> Option<ResolvedIdentity> {
    let identity_dir = identity_dir(runtime_dir);
    let mut candidates: Vec<String> = Vec::new();
    for pointer in [CURRENT_POINTER, PREVIOUS_POINTER] {
        if let Some(generation) = read_pointer(&identity_dir, pointer).await {
            if !candidates.contains(&generation) {
                candidates.push(generation);
            }
        }
    }

    for generation in candidates {
        let paths = IdentityPaths::for_generation(&identity_dir, &generation);
        match candidate_is_valid(&paths, expected_node_id, server_validation, require_server).await
        {
            Ok(()) => {
                return Some(ResolvedIdentity {
                    paths,
                    generation: Some(generation),
                })
            }
            Err(error) => {
                warn!(
                    generation,
                    error = %error,
                    "identity generation is unusable; trying the next candidate"
                );
            }
        }
    }

    if let Some(paths) = cached {
        match candidate_is_valid(paths, expected_node_id, server_validation, require_server).await {
            Ok(()) => {
                return Some(ResolvedIdentity {
                    paths: paths.clone(),
                    generation: None,
                })
            }
            Err(error) => {
                warn!(
                    error = %error,
                    "cached identity paths are unusable; trying the enrollment layout"
                );
            }
        }
    }

    // Last resort: the flat files enrollment wrote before the generation
    // layout existed. They are never overwritten by a rotation, so they are
    // still the last-known-good pair when the only generation is damaged.
    let legacy = IdentityPaths::legacy(runtime_dir);
    match candidate_is_valid(&legacy, expected_node_id, server_validation, require_server).await {
        Ok(()) => Some(ResolvedIdentity {
            paths: legacy,
            generation: None,
        }),
        Err(error) => {
            warn!(error = %error, "enrollment identity layout is unusable");
            None
        }
    }
}

/// A complete generation whose durable enrollment metadata matches an
/// in-progress enrollment marker.
#[derive(Debug, Clone)]
pub struct EnrollmentGeneration {
    pub generation: String,
    pub paths: IdentityPaths,
    pub metadata: EnrollmentMetadata,
}

/// Find the validated generation that finishes an interrupted enrollment.
///
/// This is the **only** path that may select a generation `identity/current`
/// does not name, and it never falls back to `<generation>/` paths alone: the
/// generation's `enrollment.json` must carry the marker's enrollment id and
/// node id. That covers the crash window between the generation rename and the
/// pointer replace, after the control plane has already consumed the one-time
/// bootstrap token. A mismatched, metadata-less, unreadable, or invalid
/// generation is skipped, never adopted.
///
/// Ordinary recovery ([`resolve_identity`]) never scans for pointerless
/// generations: it considers only `current` and `previous` (plus the legacy
/// cache/layout paths). A valid `current`/`previous` still wins over an
/// orphaned generation, and an orphaned generation can never replace it.
pub async fn resolve_enrollment_generation(
    runtime_dir: &Path,
    intent: &EnrollmentIntent,
    server_validation: Option<ServerValidation<'_>>,
    require_server: bool,
) -> Option<EnrollmentGeneration> {
    let identity_dir = identity_dir(runtime_dir);
    for generation in list_generations(&identity_dir).await {
        let Some(metadata) = read_generation_metadata(runtime_dir, &generation).await else {
            continue;
        };
        if metadata.schema != EnrollmentMetadata::SCHEMA
            || metadata.enrollment_id != intent.enrollment_id
            || metadata.node_id != intent.node_id
        {
            continue;
        }
        let paths = IdentityPaths::for_generation(&identity_dir, &generation);
        match candidate_is_valid(&paths, &metadata.node_id, server_validation, require_server).await
        {
            Ok(()) => {
                return Some(EnrollmentGeneration {
                    generation,
                    paths,
                    metadata,
                })
            }
            Err(error) => {
                warn!(
                    generation,
                    enrollment_id = %intent.enrollment_id,
                    error = %error,
                    "the generation matching the in-progress enrollment is unusable; \
                     trying the next candidate"
                );
            }
        }
    }
    None
}

/// Atomically point `identity/current` at an already validated generation.
///
/// Used only to finish an interrupted enrollment after
/// [`resolve_enrollment_generation`] matched the durable marker. The rules are
/// the same as a rotation publish: the generation name is the path-traversal
/// guard, the target must be a real directory, `previous` is written from the
/// prior `current` first, and the pointer replace is a temp-file fsync +
/// rename + directory fsync. If writing `previous` fails, `current` is left
/// untouched so the next startup retries with the marker still present.
pub async fn adopt_generation(runtime_dir: &Path, generation: &str) -> Result<(), IdentityError> {
    let identity_dir = identity_dir(runtime_dir);
    ensure_identity_dir(&identity_dir).await?;
    let generation_dir = identity_dir.join(generation);
    if !is_generation_name(generation) {
        return Err(IdentityError::invalid(
            &generation_dir,
            "not a valid identity generation name",
        ));
    }
    match tokio::fs::symlink_metadata(&generation_dir).await {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => {
            return Err(IdentityError::invalid(
                &generation_dir,
                "identity generation must be a real directory, not a symlink or special file",
            ))
        }
        Err(error) => {
            return Err(IdentityError::io(
                "inspect identity generation",
                &generation_dir,
                error,
            ))
        }
    }

    let current = read_pointer(&identity_dir, CURRENT_POINTER).await;
    if current.as_deref() == Some(generation) {
        return Ok(());
    }
    // Record the last-known-good pointer before changing `current`, exactly as
    // a rotation does.
    if let Some(current) = current.as_deref() {
        write_pointer(&identity_dir, PREVIOUS_POINTER, current).await?;
    }
    write_pointer(&identity_dir, CURRENT_POINTER, generation).await
}

//! Generation-based node identity storage.
//!
//! Node credentials are written as a complete candidate generation under
//! `{runtime_dir}/identity/<generation>/`, validated as a set, and only then
//! selected by atomically replacing the `identity/current` pointer. The pointer
//! replace is the single commit point: a crash before it leaves the previous
//! generation live, and a crash after it leaves a complete generation that the
//! next startup can resolve.
//!
//! A failed rotation never overwrites the live generation, and the cache is
//! only updated after the pointer commit. The previous generation is retained
//! as the last-known-good fallback for startup recovery.

use chv_agent_core::agent_server::TcpListenerConfig;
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
}

#[derive(Debug, Clone)]
pub struct PublishedGeneration {
    pub generation: String,
    pub paths: IdentityPaths,
    /// Generation that was current before this commit, if any.
    pub previous: Option<String>,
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
    server_validation: Option<ServerValidation<'_>>,
    require_server: bool,
) -> Result<(), IdentityError> {
    validate_client_paths(paths).await?;
    if require_server {
        let validation = server_validation.ok_or_else(|| {
            IdentityError::invalid(
                &paths.client_certificate,
                "server validation not configured",
            )
        })?;
        validate_server_paths(paths, validation).await?;
    }
    Ok(())
}

/// Write, validate, and publish a new generation. The current pointer replace
/// is the only commit point; nothing at the old paths is touched.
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
        let (Some(server_certificate), Some(server_private_key)) =
            (material.server_certificate, material.server_private_key)
        else {
            return Ok(false);
        };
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
        Ok(true)
    }
    .await;

    let wrote_server = match staged {
        Ok(wrote_server) => wrote_server,
        Err(error) => {
            let _ = tokio::fs::remove_dir_all(&staging).await;
            return Err(error);
        }
    };

    // Every file and the staging directory must be durable before validation,
    // so a crash after the pointer commit can never expose partial bytes.
    if let Err(error) = fsync_dir(&staging).await {
        let _ = tokio::fs::remove_dir_all(&staging).await;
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
        let _ = tokio::fs::remove_dir_all(&staging).await;
        return Err(error);
    }

    let generation = generation_name(chv_common::now_unix_ms());
    let generation_dir = identity_dir.join(&generation);
    if let Err(error) = tokio::fs::rename(&staging, &generation_dir).await {
        let _ = tokio::fs::remove_dir_all(&staging).await;
        return Err(IdentityError::io(
            "publish identity generation",
            &generation_dir,
            error,
        ));
    }
    if let Err(error) = fsync_dir(&identity_dir).await {
        let _ = tokio::fs::remove_dir_all(&generation_dir).await;
        return Err(error);
    }

    let current = read_pointer(&identity_dir, CURRENT_POINTER).await;
    let previous = current
        .as_deref()
        .filter(|current| *current != generation)
        .map(str::to_string);

    // Record the last-known-good pointer before changing `current`. A failure
    // here aborts the rotation with `current` untouched.
    if let Some(previous) = previous.as_deref() {
        if let Err(error) = write_pointer(&identity_dir, PREVIOUS_POINTER, previous).await {
            let _ = tokio::fs::remove_dir_all(&generation_dir).await;
            return Err(error);
        }
    }

    // The commit point.
    if let Err(error) = write_pointer(&identity_dir, CURRENT_POINTER, &generation).await {
        let _ = tokio::fs::remove_dir_all(&generation_dir).await;
        return Err(error);
    }

    let paths = IdentityPaths::for_generation(&identity_dir, &generation);
    Ok(PublishedGeneration {
        generation,
        paths,
        previous,
    })
}

/// Roll `identity/current` back to a previously committed generation after a
/// cache-save failure and hide the uncommitted generation so the newest-valid
/// fallback cannot select it. With no previous generation the pointer is
/// removed, restoring the pre-rotation (legacy cache-path) state.
pub async fn rollback_current_pointer(
    runtime_dir: &Path,
    previous: Option<&str>,
    discard_generation: Option<&str>,
) -> Result<(), IdentityError> {
    let identity_dir = identity_dir(runtime_dir);
    let mut quarantined: Option<(PathBuf, PathBuf)> = None;
    if let Some(discard) = discard_generation.filter(|name| is_generation_name(name)) {
        let from = identity_dir.join(discard);
        if tokio::fs::try_exists(&from).await.unwrap_or(false) {
            let to = identity_dir.join(format!(".discard-{}", Uuid::new_v4().simple()));
            tokio::fs::rename(&from, &to)
                .await
                .map_err(|e| IdentityError::io("quarantine uncommitted generation", &from, e))?;
            fsync_dir(&identity_dir).await?;
            quarantined = Some((from, to));
        }
    }

    let pointer_result = match previous.filter(|previous| is_generation_name(previous)) {
        Some(previous) => write_pointer(&identity_dir, CURRENT_POINTER, previous).await,
        None => remove_pointer(&identity_dir, CURRENT_POINTER).await,
    };
    match pointer_result {
        Ok(()) => {
            if let Some((_, discarded)) = quarantined {
                let _ = tokio::fs::remove_dir_all(discarded).await;
            }
            Ok(())
        }
        Err(error) => {
            // Put the uncommitted generation back: the pointer still names it,
            // so the process/cache and the next startup stay consistent.
            if let Some((original, discarded)) = quarantined {
                let _ = tokio::fs::rename(discarded, original).await;
            }
            Err(error)
        }
    }
}

/// Resolve the newest usable identity: `current`, then `previous`, then every
/// generation newest-first, then the pre-generation cache paths. A candidate
/// must prove both pairs before it is selected; a corrupted current generation
/// therefore falls back instead of failing startup.
pub async fn resolve_identity(
    runtime_dir: &Path,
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
    for generation in list_generations(&identity_dir).await {
        if !candidates.contains(&generation) {
            candidates.push(generation);
        }
    }

    for generation in candidates {
        let paths = IdentityPaths::for_generation(&identity_dir, &generation);
        match candidate_is_valid(&paths, server_validation, require_server).await {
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
        match candidate_is_valid(paths, server_validation, require_server).await {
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
    match candidate_is_valid(&legacy, server_validation, require_server).await {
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

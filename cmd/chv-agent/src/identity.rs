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
use std::ffi::CString;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};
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
/// Per-node control-plane -> agent credential (#1054, ADR-029 §6),
/// persisted with mode 0600 inside the identity generation so it is
/// committed/rolled back with the certificates it was issued with. The
/// secret is never written to `cache.json`; only this path is.
pub const NODE_CREDENTIAL: &str = "node-credential.json";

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
    pub node_credential: Option<PathBuf>,
    /// ADR-056 migration identity files. All five are `Some` for a generation
    /// that carries migration material; `None` for legacy generations.
    pub migration_ca_certificate: Option<PathBuf>,
    pub migration_client_certificate: Option<PathBuf>,
    pub migration_client_private_key: Option<PathBuf>,
    pub migration_server_certificate: Option<PathBuf>,
    pub migration_server_private_key: Option<PathBuf>,
}

impl IdentityPaths {
    fn for_generation(identity_dir: &Path, generation: &str) -> Self {
        let dir = identity_dir.join(generation);
        // A legacy generation published by a pre-#1054 control plane has no
        // credential file at all. Distinguish that from a recorded credential
        // whose file was removed (the strict loader rejects the missing file);
        // any other metadata error still produces a path candidate so the
        // loader reports the failure instead of silently treating it as legacy.
        let credential_path = dir.join(NODE_CREDENTIAL);
        let node_credential = match std::fs::symlink_metadata(&credential_path) {
            Ok(_) => Some(credential_path),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(_) => Some(credential_path),
        };
        let migration_files = [
            chv_common::migration_tls::MIGRATION_CA_CERT_IDENTITY_FILE,
            chv_common::migration_tls::MIGRATION_CLIENT_CERT_IDENTITY_FILE,
            chv_common::migration_tls::MIGRATION_CLIENT_KEY_IDENTITY_FILE,
            chv_common::migration_tls::MIGRATION_SERVER_CERT_IDENTITY_FILE,
            chv_common::migration_tls::MIGRATION_SERVER_KEY_IDENTITY_FILE,
        ];
        let has_migration_material = migration_files
            .iter()
            .any(|name| std::fs::symlink_metadata(dir.join(name)).is_ok());
        let migration = |name: &str| has_migration_material.then(|| dir.join(name));
        Self {
            generation: Some(generation.to_string()),
            client_certificate: dir.join(CLIENT_CERTIFICATE),
            client_private_key: dir.join(CLIENT_PRIVATE_KEY),
            ca_certificate: dir.join(CA_CERTIFICATE),
            server_certificate: Some(dir.join(SERVER_CERTIFICATE)),
            server_private_key: Some(dir.join(SERVER_PRIVATE_KEY)),
            node_credential,
            migration_ca_certificate: migration(
                chv_common::migration_tls::MIGRATION_CA_CERT_IDENTITY_FILE,
            ),
            migration_client_certificate: migration(
                chv_common::migration_tls::MIGRATION_CLIENT_CERT_IDENTITY_FILE,
            ),
            migration_client_private_key: migration(
                chv_common::migration_tls::MIGRATION_CLIENT_KEY_IDENTITY_FILE,
            ),
            migration_server_certificate: migration(
                chv_common::migration_tls::MIGRATION_SERVER_CERT_IDENTITY_FILE,
            ),
            migration_server_private_key: migration(
                chv_common::migration_tls::MIGRATION_SERVER_KEY_IDENTITY_FILE,
            ),
        }
    }

    /// Migration identity paths for inventory/reporting, if this layout
    /// carries a migration identity set.
    pub fn migration_tls_paths(
        &self,
    ) -> Option<chv_agent_core::migration_tls::MigrationIdentityPaths> {
        Some(chv_agent_core::migration_tls::MigrationIdentityPaths {
            generation: self.generation.clone(),
            ca_certificate: self.migration_ca_certificate.clone()?,
            client_certificate: self.migration_client_certificate.clone()?,
            client_private_key: self.migration_client_private_key.clone()?,
            server_certificate: self.migration_server_certificate.clone()?,
            server_private_key: self.migration_server_private_key.clone()?,
        })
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
            node_credential: None,
            migration_ca_certificate: None,
            migration_client_certificate: None,
            migration_client_private_key: None,
            migration_server_certificate: None,
            migration_server_private_key: None,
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
    /// Per-node agent credential (#1054), written as [`NODE_CREDENTIAL`]
    /// inside the generation with mode 0600. `None` for legacy control
    /// planes that do not issue one.
    pub node_credential: Option<&'a chv_common::NodeAgentCredential>,
    /// ADR-056 migration identity set (public CA/certs + local private keys).
    /// All-or-nothing; `None` only when the control plane issued no migration
    /// identity or the intent is a unix-only/legacy enrollment.
    pub migration_ca_certificate: Option<&'a [u8]>,
    pub migration_client_certificate: Option<&'a [u8]>,
    pub migration_client_private_key: Option<&'a [u8]>,
    pub migration_server_certificate: Option<&'a [u8]>,
    pub migration_server_private_key: Option<&'a [u8]>,
}

/// On-disk representation of one per-node agent credential inside an
/// identity generation. The secret lives only in this 0600 file (and the
/// in-memory `AgentAuth` state); `Debug` redacts it.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NodeCredentialRecord {
    pub schema: u32,
    pub credential_id: String,
    pub secret: String,
    pub node_id: String,
    pub audience: String,
    pub epoch: u64,
}

impl std::fmt::Debug for NodeCredentialRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeCredentialRecord")
            .field("schema", &self.schema)
            .field("credential_id", &self.credential_id)
            .field("secret", &"<redacted>")
            .field("node_id", &self.node_id)
            .field("audience", &self.audience)
            .field("epoch", &self.epoch)
            .finish()
    }
}

impl NodeCredentialRecord {
    pub const SCHEMA: u32 = 1;

    pub fn from_credential(credential: &chv_common::NodeAgentCredential) -> Self {
        Self {
            schema: Self::SCHEMA,
            credential_id: credential.credential_id.clone(),
            secret: credential.secret.clone(),
            node_id: credential.node_id.clone(),
            audience: credential.audience.clone(),
            epoch: credential.epoch,
        }
    }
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

const MAX_NODE_CREDENTIAL_BYTES: usize = 64 * 1024;

fn check_node_credential_metadata(
    path: &Path,
    metadata: &std::fs::Metadata,
) -> Result<(), IdentityError> {
    if !metadata.file_type().is_file() {
        return Err(IdentityError::invalid(
            path,
            "node credential must be a regular file, not a symlink or special file",
        ));
    }
    let mode = metadata.permissions().mode() & 0o777;
    if mode != 0o600 {
        return Err(IdentityError::invalid(
            path,
            format!("node credential must have mode 0600, found {mode:04o}"),
        ));
    }
    // SAFETY: geteuid() has no preconditions and never fails.
    let effective_uid = unsafe { libc::geteuid() };
    if metadata.uid() != effective_uid {
        return Err(IdentityError::invalid(
            path,
            format!(
                "node credential must be owned by the agent's effective uid {effective_uid}, \
                 found {}",
                metadata.uid()
            ),
        ));
    }
    Ok(())
}

fn read_credential_bytes(mut file: std::fs::File, path: &Path) -> Result<Vec<u8>, IdentityError> {
    let metadata = file
        .metadata()
        .map_err(|error| IdentityError::io("inspect node credential", path, error))?;
    check_node_credential_metadata(path, &metadata)?;
    let mut contents = Vec::new();
    let mut limited = file.by_ref().take((MAX_NODE_CREDENTIAL_BYTES + 1) as u64);
    limited
        .read_to_end(&mut contents)
        .map_err(|error| IdentityError::io("read node credential", path, error))?;
    if contents.len() > MAX_NODE_CREDENTIAL_BYTES {
        return Err(IdentityError::invalid(
            path,
            "node credential is unexpectedly large",
        ));
    }
    Ok(contents)
}

/// Open a credential path once with `O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK`,
/// validate the same open file descriptor (regular file, mode 0600, owner),
/// and read only that descriptor so a path swap cannot redirect the read.
fn read_credential_bytes_at_path(path: &Path) -> Result<Vec<u8>, IdentityError> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| {
            if error.raw_os_error() == Some(libc::ELOOP) {
                IdentityError::invalid(
                    path,
                    "node credential must be a regular file, not a symlink or special file",
                )
            } else {
                IdentityError::io("open node credential", path, error)
            }
        })?;
    read_credential_bytes(file, path)
}

fn c_path_component(path: &Path, component: &str) -> Result<CString, IdentityError> {
    CString::new(component.as_bytes()).map_err(|_| {
        IdentityError::invalid(
            path,
            "identity path component contains an interior NUL byte",
        )
    })
}

fn open_directory(path: &Path, flags: libc::c_int) -> Result<OwnedFd, IdentityError> {
    let cpath = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| IdentityError::invalid(path, "identity path contains an interior NUL byte"))?;
    // SAFETY: cpath is a valid NUL-terminated path; the returned fd is owned
    // immediately by the OwnedFd wrapper.
    let fd = unsafe { libc::open(cpath.as_ptr(), flags) };
    if fd < 0 {
        return Err(IdentityError::io(
            "open identity directory",
            path,
            io::Error::last_os_error(),
        ));
    }
    // SAFETY: fd was just returned as a valid, owned descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn open_child_directory(
    parent: &OwnedFd,
    name: &str,
    path: &Path,
    action: &'static str,
) -> Result<OwnedFd, IdentityError> {
    let cname = c_path_component(path, name)?;
    // SAFETY: parent is a valid directory fd, cname is NUL-terminated, and the
    // returned fd is owned immediately.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            cname.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let error = io::Error::last_os_error();
        if matches!(
            error.raw_os_error(),
            Some(libc::ELOOP) | Some(libc::ENOTDIR)
        ) {
            return Err(IdentityError::invalid(
                path,
                "identity path component must be a real directory, not a symlink or special file",
            ));
        }
        return Err(IdentityError::io(action, path, error));
    }
    // SAFETY: fd was just returned as a valid, owned descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn open_child_credential(parent: &OwnedFd, path: &Path) -> Result<std::fs::File, IdentityError> {
    let cname = c_path_component(path, NODE_CREDENTIAL)?;
    // SAFETY: parent is a valid directory fd, cname is NUL-terminated, and the
    // returned fd is owned immediately.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            cname.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ELOOP) {
            return Err(IdentityError::invalid(
                path,
                "node credential must be a regular file, not a symlink or special file",
            ));
        }
        return Err(IdentityError::io("open node credential", path, error));
    }
    // SAFETY: fd was just returned as a valid, owned descriptor.
    Ok(std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
}

/// Validate that `recorded` is exactly
/// `<runtime_dir>/identity/<generation>/node-credential.json`, then open it
/// through `O_NOFOLLOW` directory/file descriptors so no path component under
/// `identity/` can redirect the read through a symlink.
fn read_runtime_credential_bytes(
    runtime_dir: &Path,
    recorded: &Path,
) -> Result<Vec<u8>, IdentityError> {
    let identity = identity_dir(runtime_dir);
    let Some(file_name) = recorded.file_name().and_then(|name| name.to_str()) else {
        return Err(IdentityError::invalid(
            recorded,
            "recorded node credential path has no valid file name",
        ));
    };
    if file_name != NODE_CREDENTIAL {
        return Err(IdentityError::invalid(
            recorded,
            format!(
                "recorded node credential path must end in {NODE_CREDENTIAL:?}; refusing the \
                 unexpected path"
            ),
        ));
    }
    let Some(generation_dir) = recorded.parent() else {
        return Err(IdentityError::invalid(
            recorded,
            "recorded node credential path has no parent directory",
        ));
    };
    let Some(generation) = generation_dir.file_name().and_then(|name| name.to_str()) else {
        return Err(IdentityError::invalid(
            recorded,
            "recorded node credential path has no valid generation directory",
        ));
    };
    if !is_generation_name(generation)
        || generation_dir.parent() != Some(identity.as_path())
        || recorded != identity.join(generation).join(NODE_CREDENTIAL)
    {
        return Err(IdentityError::invalid(
            recorded,
            format!(
                "recorded node credential path must be inside {}; refusing the path",
                identity.display()
            ),
        ));
    }

    let root = open_directory(
        runtime_dir,
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
    )?;
    let identity_fd =
        open_child_directory(&root, IDENTITY_DIR, &identity, "open identity directory")?;
    let generation_fd = open_child_directory(
        &identity_fd,
        generation,
        generation_dir,
        "open identity generation directory",
    )?;
    let file = open_child_credential(&generation_fd, recorded)?;
    read_credential_bytes(file, recorded)
}

fn parse_node_credential(
    path: &Path,
    contents: &[u8],
    expected_node_id: &str,
) -> Result<chv_common::NodeAgentCredential, IdentityError> {
    let record: NodeCredentialRecord = serde_json::from_slice(contents)
        .map_err(|e| IdentityError::invalid(path, format!("cannot parse node credential: {e}")))?;
    if record.schema != NodeCredentialRecord::SCHEMA {
        return Err(IdentityError::invalid(
            path,
            format!(
                "unsupported node credential schema {} (expected {})",
                record.schema,
                NodeCredentialRecord::SCHEMA
            ),
        ));
    }
    if expected_node_id.trim().is_empty() {
        return Err(IdentityError::invalid(
            path,
            "node credential cannot be bound: no configured or cached node id is known",
        ));
    }
    if record.credential_id.trim().is_empty()
        || record.secret.trim().is_empty()
        || record.epoch == 0
    {
        return Err(IdentityError::invalid(
            path,
            "node credential is missing its id, secret, or positive epoch",
        ));
    }
    if record.node_id != expected_node_id {
        return Err(IdentityError::invalid(
            path,
            format!(
                "node credential is bound to node {:?}, not the expected node id {:?}; \
                 refusing to adopt it",
                record.node_id, expected_node_id
            ),
        ));
    }
    let expected_audience = chv_common::node_agent_audience(expected_node_id);
    if record.audience != expected_audience {
        return Err(IdentityError::invalid(
            path,
            format!(
                "node credential audience {:?} does not match expected {:?}; refusing to adopt it",
                record.audience, expected_audience
            ),
        ));
    }
    Ok(chv_common::NodeAgentCredential {
        credential_id: record.credential_id,
        secret: record.secret,
        node_id: record.node_id,
        audience: record.audience,
        epoch: record.epoch,
    })
}

/// Read and validate one persisted per-node agent credential at an explicit
/// path (staged-generation validation/tests).
///
/// The file is opened once with `O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK`; the
/// same descriptor must be a regular file owned by this user with mode 0600.
/// The record must be bound to `expected_node_id` and its audience
/// (`chv:agent:<node_id>`). Any malformed/mismatched record fails closed;
/// error text never includes the secret.
#[cfg_attr(not(test), allow(dead_code))]
pub async fn read_node_credential(
    path: &Path,
    expected_node_id: &str,
) -> Result<chv_common::NodeAgentCredential, IdentityError> {
    let contents = read_credential_bytes_at_path(path)?;
    parse_node_credential(path, &contents, expected_node_id)
}

/// Read the recorded per-node credential from a managed identity generation.
///
/// The path is constrained to
/// `<runtime_dir>/identity/<generation>/node-credential.json` and traversed
/// with `O_NOFOLLOW` directory descriptors so a symlinked component cannot
/// escape the identity directory. A recorded path whose file is missing is an
/// error, never a legacy fallback.
pub async fn read_runtime_node_credential(
    runtime_dir: &Path,
    path: &Path,
    expected_node_id: &str,
) -> Result<chv_common::NodeAgentCredential, IdentityError> {
    let contents = read_runtime_credential_bytes(runtime_dir, path)?;
    parse_node_credential(path, &contents, expected_node_id)
}

async fn validate_node_credential_path(
    paths: &IdentityPaths,
    runtime_dir: &Path,
    expected_node_id: &str,
) -> Result<(), IdentityError> {
    if let Some(path) = paths.node_credential.as_deref() {
        let _ = read_runtime_node_credential(runtime_dir, path, expected_node_id).await?;
    }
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
    runtime_dir: &Path,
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
    validate_node_credential_path(paths, runtime_dir, expected_node_id).await?;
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
        let wrote_credential = if let Some(credential) = material.node_credential {
            let record = NodeCredentialRecord::from_credential(credential);
            let bytes = serde_json::to_vec(&record).map_err(|error| {
                IdentityError::invalid(
                    staging.join(NODE_CREDENTIAL),
                    format!("cannot serialize node credential: {error}"),
                )
            })?;
            write_staged_file(&staging.join(NODE_CREDENTIAL), &bytes, 0o600, 6, hooks).await?;
            true
        } else {
            false
        };
        let migration_material = [
            (
                chv_common::migration_tls::MIGRATION_CA_CERT_IDENTITY_FILE,
                material.migration_ca_certificate,
            ),
            (
                chv_common::migration_tls::MIGRATION_CLIENT_CERT_IDENTITY_FILE,
                material.migration_client_certificate,
            ),
            (
                chv_common::migration_tls::MIGRATION_CLIENT_KEY_IDENTITY_FILE,
                material.migration_client_private_key,
            ),
            (
                chv_common::migration_tls::MIGRATION_SERVER_CERT_IDENTITY_FILE,
                material.migration_server_certificate,
            ),
            (
                chv_common::migration_tls::MIGRATION_SERVER_KEY_IDENTITY_FILE,
                material.migration_server_private_key,
            ),
        ];
        let wrote_migration = if migration_material
            .iter()
            .any(|(_, contents)| contents.is_some())
        {
            if migration_material
                .iter()
                .any(|(_, contents)| contents.is_none())
            {
                return Err(IdentityError::invalid(
                    &staging,
                    "migration identity material must be supplied as a complete five-file set",
                ));
            }
            for (offset, (name, contents)) in migration_material.iter().enumerate() {
                let Some(contents) = contents else {
                    return Err(IdentityError::invalid(
                        &staging,
                        "migration identity material must be supplied as a complete five-file set",
                    ));
                };
                write_staged_file(&staging.join(name), contents, 0o600, 7 + offset, hooks).await?;
            }
            true
        } else {
            false
        };
        Ok((wrote_server, wrote_credential, wrote_migration))
    }
    .await;

    let (wrote_server, wrote_credential, wrote_migration) = match staged {
        Ok(staged) => staged,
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
        node_credential: wrote_credential.then(|| staging.join(NODE_CREDENTIAL)),
        migration_ca_certificate: wrote_migration
            .then(|| staging.join(chv_common::migration_tls::MIGRATION_CA_CERT_IDENTITY_FILE)),
        migration_client_certificate: wrote_migration
            .then(|| staging.join(chv_common::migration_tls::MIGRATION_CLIENT_CERT_IDENTITY_FILE)),
        migration_client_private_key: wrote_migration
            .then(|| staging.join(chv_common::migration_tls::MIGRATION_CLIENT_KEY_IDENTITY_FILE)),
        migration_server_certificate: wrote_migration
            .then(|| staging.join(chv_common::migration_tls::MIGRATION_SERVER_CERT_IDENTITY_FILE)),
        migration_server_private_key: wrote_migration
            .then(|| staging.join(chv_common::migration_tls::MIGRATION_SERVER_KEY_IDENTITY_FILE)),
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
        if wrote_migration {
            let expected_node_id = chv_agent_core::tls::certificate_common_name_from_pem(
                material.client_certificate,
                "node client certificate",
            )
            .map_err(|reason| IdentityError::invalid(&staging, reason))?;
            let read_staged = |path: Option<&PathBuf>| -> Result<Vec<u8>, IdentityError> {
                let path = path.ok_or_else(|| {
                    IdentityError::invalid(
                        &staging,
                        "staged migration identity file path is missing",
                    )
                })?;
                std::fs::read(path)
                    .map_err(|error| IdentityError::io("read staged migration file", path, error))
            };
            let ca = read_staged(staged_paths.migration_ca_certificate.as_ref())?;
            let client_cert = read_staged(staged_paths.migration_client_certificate.as_ref())?;
            let client_key = read_staged(staged_paths.migration_client_private_key.as_ref())?;
            let server_cert = read_staged(staged_paths.migration_server_certificate.as_ref())?;
            let server_key = read_staged(staged_paths.migration_server_private_key.as_ref())?;
            chv_agent_core::migration_tls::validate_migration_tls_identity_material(
                &ca,
                &client_cert,
                &client_key,
                &server_cert,
                &server_key,
                &expected_node_id,
            )
            .map_err(|reason| IdentityError::invalid(&staging, reason))?;
        }
        if wrote_credential {
            // Validate the serialized credential record (mode 0600, binding
            // fields, node == audience suffix) before the generation becomes
            // selectable, so a malformed record can never commit.
            let path = staged_paths.node_credential.as_deref().ok_or_else(|| {
                IdentityError::invalid(
                    Path::new(NODE_CREDENTIAL),
                    "staged node credential path is missing after writing it",
                )
            })?;
            let contents = read_credential_bytes_at_path(path)?;
            let record: NodeCredentialRecord = serde_json::from_slice(&contents).map_err(|e| {
                IdentityError::invalid(path, format!("cannot parse staged node credential: {e}"))
            })?;
            if record.schema != NodeCredentialRecord::SCHEMA
                || record.credential_id.trim().is_empty()
                || record.secret.trim().is_empty()
                || record.node_id.trim().is_empty()
                || record.epoch == 0
                || record.audience != chv_common::node_agent_audience(&record.node_id)
            {
                return Err(IdentityError::invalid(
                    path,
                    "staged node credential record is malformed or not bound to its node/audience",
                ));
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

    let mut paths = IdentityPaths::for_generation(&identity_dir, &generation);
    if !wrote_credential {
        paths.node_credential = None;
    }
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

    let recorded_credential = cached.and_then(|paths| paths.node_credential.as_ref());
    for generation in candidates {
        let paths = IdentityPaths::for_generation(&identity_dir, &generation);
        if paths.node_credential.is_none() && recorded_credential.is_some() {
            warn!(
                generation,
                recorded_credential = %recorded_credential
                    .map(|path| path.display().to_string())
                    .unwrap_or_default(),
                "generation has no per-node credential but the cache records one; refusing to \
                 downgrade to a legacy-compatible identity"
            );
            continue;
        }
        match candidate_is_valid(
            &paths,
            runtime_dir,
            expected_node_id,
            server_validation,
            require_server,
        )
        .await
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
        match candidate_is_valid(
            paths,
            runtime_dir,
            expected_node_id,
            server_validation,
            require_server,
        )
        .await
        {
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

    // Once a per-node credential is recorded, never fall back to the flat
    // legacy layout: that layout has no credential path and would silently
    // clear the record (reopening single-host shared-token compatibility).
    if recorded_credential.is_some() {
        warn!(
            "recorded per-node credential is missing or unusable and no valid identity \
             generation carries it; refusing the credential-less legacy fallback"
        );
        return None;
    }

    // Last resort: the flat files enrollment wrote before the generation
    // layout existed. They are never overwritten by a rotation, so they are
    // still the last-known-good pair when the only generation is damaged.
    let legacy = IdentityPaths::legacy(runtime_dir);
    match candidate_is_valid(
        &legacy,
        runtime_dir,
        expected_node_id,
        server_validation,
        require_server,
    )
    .await
    {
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
        match candidate_is_valid(
            &paths,
            runtime_dir,
            &metadata.node_id,
            server_validation,
            require_server,
        )
        .await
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

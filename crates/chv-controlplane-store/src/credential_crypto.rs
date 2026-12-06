use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use thiserror::Error;
use tracing::{error, info, warn};

/// Errors returned by [`CredentialEncryption::decrypt`].
///
/// Decrypt fails closed: callers MUST handle these errors and never substitute
/// the ciphertext back into a credential field. Returning the literal
/// `enc:hex...` to a downstream consumer (e.g. the S3 client) makes auth
/// failures look like phantom AWS errors and silently breaks backups.
#[derive(Debug, Error)]
pub enum DecryptError {
    /// The input had the `enc:` prefix but the payload could not be hex-decoded
    /// or was shorter than the AES-GCM nonce. The stored value is corrupt.
    #[error("malformed encrypted credential")]
    Malformed,
    /// AES-GCM authentication failed. The configured key does not match the
    /// key used to encrypt this value, or the ciphertext was tampered with.
    #[error("credential authentication failed (wrong key or tampered ciphertext)")]
    AuthFailed,
    /// The decrypted bytes were not valid UTF-8. Authentic per AES-GCM, but
    /// not a recoverable string credential.
    #[error("decrypted credential is not valid UTF-8")]
    InvalidUtf8,
    /// No encryption key is configured. Callers that have an `enc:`-prefixed
    /// value in the database hit this when the operator forgot to set
    /// `CHV_ENCRYPTION_KEY_FILE`/`CHV_ENCRYPTION_KEY` (or rotated the key
    /// away) — the value cannot be recovered and the credential field MUST be
    /// treated as missing.
    #[error("no encryption key configured; cannot decrypt encrypted credential")]
    KeyUnavailable,
}

/// Errors returned by [`CredentialEncryption::encrypt`].
///
/// Encrypt fails closed: callers MUST handle these errors and MUST NOT write
/// the credential. The previous contract returned the plaintext on every
/// failure path (no key, bad nonce, cipher error), silently defeating
/// encryption-at-rest.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum EncryptError {
    /// No usable key is configured. Writing the credential would store it in
    /// plaintext at rest, so the write is rejected.
    #[error(
        "no credential encryption key is configured: refusing to store the \
         credential in plaintext. Set CHV_ENCRYPTION_KEY_FILE (preferred) or \
         CHV_ENCRYPTION_KEY and retry"
    )]
    KeyUnavailable,
    /// The generated nonce was not a valid AES-GCM nonce length. This should
    /// be impossible (the nonce is a fixed 12-byte array); treat it as a
    /// cryptographic configuration failure rather than downgrading to
    /// plaintext.
    #[error(
        "invalid AES-256-GCM nonce: refusing to store the credential in \
         plaintext; check the credential encryption configuration and retry"
    )]
    InvalidNonce,
    /// AES-256-GCM encryption failed. The credential is not persisted.
    #[error(
        "credential encryption failed ({0}): refusing to store the credential \
         in plaintext; retry, and contact the operator if the failure persists"
    )]
    EncryptionFailed(String),
}

/// Errors returned when a credential-encryption key file is unusable.
///
/// Every variant names the offending path and the required mode/contents but
/// never includes the key material itself, so the error is safe to log.
#[derive(Debug, Error)]
pub enum CredentialKeyFileError {
    #[error(
        "credential encryption key file {path} must be a regular file (symlinks, \
         directories, and special files are rejected); create a 0600 file \
         containing the 64-hex-char key"
    )]
    NotRegularFile { path: PathBuf },
    #[error(
        "credential encryption key file {path} has unsafe permissions ({mode:04o}); \
         remove all group/world bits (chmod 0600 {path})"
    )]
    InsecurePermissions { path: PathBuf, mode: u32 },
    #[error(
        "credential encryption key file {path} is empty or malformed; it must \
         contain exactly 64 hexadecimal characters (32 bytes), optionally \
         followed by whitespace"
    )]
    InvalidContents { path: PathBuf },
    #[error("failed to read credential encryption key file {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// Which secret the credential-encryption cipher was keyed from (#336).
///
/// The source is exposed so the control plane can log it at startup and so
/// callers/tests can assert which branch key selection took. It is
/// observability only: it does not change the derivation or the ciphertexts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialKeySource {
    /// Explicit dedicated key from `[secrets] credential_encryption`, or an
    /// injected key (`from_key`). This is the highest-precedence source.
    DedicatedKey,
    /// Dedicated key file from `[secrets] credential_encryption_file` or
    /// `CHV_ENCRYPTION_KEY_FILE` (e.g. `/etc/chv/encryption.key`).
    DedicatedKeyFile,
    /// Dedicated key from the deprecated `CHV_ENCRYPTION_KEY` environment
    /// variable. Still accepted for container/env-driven deployments, but the
    /// key file is preferred.
    DedicatedKeyEnv,
    /// No key is configured. Credential writes fail closed and previously
    /// encrypted rows cannot be decrypted.
    NotConfigured,
}

fn env_non_empty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

#[cfg(unix)]
fn file_mode(metadata: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o777
}

#[cfg(not(unix))]
fn file_mode(_metadata: &std::fs::Metadata) -> u32 {
    // CHV ships on Linux only; non-Unix hosts cannot satisfy the strict
    // permission contract, so fail closed there.
    0o666
}

/// Open the key file read-only without following a final-component symlink.
///
/// Type/mode validation and the read then share one handle, so a path swapped
/// after the open cannot redirect the read to a different inode.
#[cfg(unix)]
fn open_key_file(path: &Path) -> Result<std::fs::File, CredentialKeyFileError> {
    use std::os::unix::fs::OpenOptionsExt;

    std::fs::OpenOptions::new()
        .read(true)
        // O_NONBLOCK makes open() return immediately for a FIFO (which would
        // otherwise block waiting for a writer before the fstat check below).
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|source| {
            if source.raw_os_error() == Some(libc::ELOOP) {
                // O_NOFOLLOW reports a symlink as ELOOP; surface the same
                // actionable "regular file only" error as the fstat check.
                CredentialKeyFileError::NotRegularFile {
                    path: path.to_path_buf(),
                }
            } else {
                CredentialKeyFileError::Io {
                    path: path.to_path_buf(),
                    source,
                }
            }
        })
}

#[cfg(not(unix))]
fn open_key_file(path: &Path) -> Result<std::fs::File, CredentialKeyFileError> {
    std::fs::File::open(path).map_err(|source| CredentialKeyFileError::Io {
        path: path.to_path_buf(),
        source,
    })
}

#[derive(Clone)]
pub struct CredentialEncryption {
    cipher: Option<Aes256Gcm>,
    key_source: CredentialKeySource,
}

impl Default for CredentialEncryption {
    /// Equivalent to [`CredentialEncryption::new`]: reads the process
    /// environment for the configured key.
    fn default() -> Self {
        Self::new()
    }
}

impl CredentialEncryption {
    /// Resolve the credential-encryption key from the process environment.
    ///
    /// Precedence: `CHV_ENCRYPTION_KEY_FILE` > `CHV_ENCRYPTION_KEY`. An
    /// explicit `[secrets] credential_encryption` key / `credential_encryption_file`
    /// is resolved by the control-plane bootstrap and takes precedence over
    /// both. The JWT signing secret is deliberately never consulted: it has a
    /// different rotation lifecycle, and silently re-keying credentials from it
    /// made routine JWT rotation destroy stored S3 credentials (#336).
    pub fn new() -> Self {
        if let Some(path) = env_non_empty("CHV_ENCRYPTION_KEY_FILE") {
            return Self::from_key_file(path);
        }

        match std::env::var("CHV_ENCRYPTION_KEY") {
            // Whitespace-only is not a usable secret. Treat it exactly like
            // unset so a truncated/padded encryption.env fails closed instead
            // of minting a cipher from a publicly guessable value. Do NOT trim
            // the value used for derivation: that would silently re-key hosts
            // whose key has legitimate leading/trailing bytes.
            Ok(key) if !key.trim().is_empty() => {
                Self::from_key_with_source(&key, CredentialKeySource::DedicatedKeyEnv)
            }
            _ => {
                // Unset AND present-but-empty must both warn: an empty value
                // (e.g. a truncated /etc/chv/encryption.env) otherwise disables
                // encryption silently — the install-time guards warn, but the
                // daemon must not trust them.
                warn!(
                    "no credential encryption key is configured \
                     (CHV_ENCRYPTION_KEY_FILE unset and CHV_ENCRYPTION_KEY \
                     unset or empty); credential writes (backup S3 credentials, \
                     NetBox API tokens) will be rejected (fail-closed) until a \
                     key is configured. Existing plaintext rows remain readable, \
                     and previously encrypted rows require the original key."
                );
                Self {
                    cipher: None,
                    key_source: CredentialKeySource::NotConfigured,
                }
            }
        }
    }

    /// Load and validate a dedicated key file, logging an actionable
    /// fail-closed error if it is unusable.
    ///
    /// Used for `CHV_ENCRYPTION_KEY_FILE` and the bootstrap's explicit
    /// `[secrets] credential_encryption_file`. On failure the returned
    /// instance has no cipher and reports [`CredentialKeySource::NotConfigured`],
    /// so credential writes are rejected rather than silently downgraded.
    pub fn from_key_file(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref();
        match Self::try_from_key_file(path) {
            Ok(crypto) => crypto,
            Err(err) => {
                error!(
                    error = %err,
                    "credential encryption key file is unusable: {err}; credential \
                     writes will be rejected (fail-closed)"
                );
                Self {
                    cipher: None,
                    key_source: CredentialKeySource::NotConfigured,
                }
            }
        }
    }

    /// Strict key-file loader used by tests and callers that need the error.
    ///
    /// The file must be a regular file (not a symlink, directory, or special
    /// file), must have no group/world permission bits (0600 or 0400), and
    /// must contain exactly 64 hex characters after trimming surrounding
    /// whitespace. The value is never included in the returned error.
    ///
    /// The file is opened once, with `O_NOFOLLOW | O_NONBLOCK` on Unix, and
    /// both the type/mode checks and the read are performed on that same
    /// handle. That closes the stat-then-read TOCTOU where a regular file could
    /// be swapped for a symlink after validation, and keeps a FIFO at the key
    /// path from blocking `open()`.
    pub fn try_from_key_file(path: impl AsRef<Path>) -> Result<Self, CredentialKeyFileError> {
        use std::io::Read;

        let path = path.as_ref();
        let mut file = open_key_file(path)?;
        let metadata = file
            .metadata()
            .map_err(|source| CredentialKeyFileError::Io {
                path: path.to_path_buf(),
                source,
            })?;

        if !metadata.file_type().is_file() {
            return Err(CredentialKeyFileError::NotRegularFile {
                path: path.to_path_buf(),
            });
        }

        let mode = file_mode(&metadata);
        if mode & 0o077 != 0 || mode & 0o400 == 0 {
            return Err(CredentialKeyFileError::InsecurePermissions {
                path: path.to_path_buf(),
                mode,
            });
        }

        let mut text = String::new();
        file.read_to_string(&mut text).map_err(|source| {
            if source.kind() == std::io::ErrorKind::InvalidData {
                CredentialKeyFileError::InvalidContents {
                    path: path.to_path_buf(),
                }
            } else {
                CredentialKeyFileError::Io {
                    path: path.to_path_buf(),
                    source,
                }
            }
        })?;
        let key = text.trim();

        if key.len() != 64 || !key.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(CredentialKeyFileError::InvalidContents {
                path: path.to_path_buf(),
            });
        }

        Ok(Self::from_key_with_source(
            key,
            CredentialKeySource::DedicatedKeyFile,
        ))
    }

    /// Which secret this instance was keyed from (#336). Startup diagnostics
    /// only; the value never includes key material.
    pub fn key_source(&self) -> CredentialKeySource {
        self.key_source
    }

    /// Builds a cipher from an explicit key secret, bypassing environment
    /// lookup. Used by the control-plane bootstrap when `[secrets]
    /// credential_encryption` is configured (#662) and by the test-support
    /// constructors. An explicit key is a dedicated key, so those instances
    /// report [`CredentialKeySource::DedicatedKey`].
    pub fn from_key(key_str: &str) -> Self {
        Self::from_key_with_source(key_str, CredentialKeySource::DedicatedKey)
    }
    fn from_key_with_source(key_str: &str, key_source: CredentialKeySource) -> Self {
        // Fail closed on an empty/whitespace-only explicit key. `from_key` is
        // public, so a caller passing "" must not get a cipher keyed by the
        // publicly known SHA-256 of the empty string.
        if key_str.trim().is_empty() {
            warn!(
                "credential encryption key is empty; credential writes \
                 (backup S3 credentials, NetBox API tokens) will be rejected \
                 (fail-closed) until CHV_ENCRYPTION_KEY_FILE/CHV_ENCRYPTION_KEY \
                 is configured"
            );
            return Self {
                cipher: None,
                key_source: CredentialKeySource::NotConfigured,
            };
        }

        // Key-source observability (#336): the operator must be able to tell
        // from the logs which secret the credential cipher was keyed from.
        // This runs for both environment selection and the bootstrap's
        // explicit `[secrets] credential_encryption` key.
        match key_source {
            CredentialKeySource::DedicatedKey => {
                info!(
                    "credential encryption key source: dedicated key \
                     ([secrets] credential_encryption); S3 credentials will \
                     be encrypted with it"
                );
            }
            CredentialKeySource::DedicatedKeyFile => {
                info!(
                    "credential encryption key source: dedicated key file \
                     (CHV_ENCRYPTION_KEY_FILE or [secrets] \
                     credential_encryption_file); S3 credentials will be \
                     encrypted with it"
                );
            }
            CredentialKeySource::DedicatedKeyEnv => {
                warn!(
                    "CHV_ENCRYPTION_KEY is deprecated; prefer the dedicated \
                     CHV_ENCRYPTION_KEY_FILE (e.g. /etc/chv/encryption.key, \
                     mode 0600) so credential encryption does not depend on \
                     process environment. The key is still in use, and this \
                     warning does not change encryption behavior."
                );
            }
            CredentialKeySource::NotConfigured => {
                // Unreachable: the empty-key branch above returns early.
            }
        }

        let mut hasher = Sha256::new();
        hasher.update(key_str.as_bytes());
        let key_bytes = hasher.finalize();

        match Aes256Gcm::new_from_slice(&key_bytes) {
            Ok(cipher) => Self {
                cipher: Some(cipher),
                key_source,
            },
            Err(e) => {
                warn!(
                    error = %e,
                    "failed to construct AES-256-GCM cipher from key; credential \
                     writes will be rejected (fail-closed) until this is fixed"
                );
                Self {
                    cipher: None,
                    // Preserve the selected source: the operator still needs
                    // to know which secret was present but unusable.
                    key_source,
                }
            }
        }
    }

    /// Test-support constructor: a no-cipher instance that exercises the
    /// fail-closed write path without mutating process-global environment.
    #[cfg(any(test, feature = "test-util"))]
    pub fn without_key() -> Self {
        Self {
            cipher: None,
            key_source: CredentialKeySource::NotConfigured,
        }
    }

    /// Test-support constructor: a cipher keyed from an explicit secret,
    /// without mutating process-global environment.
    #[cfg(any(test, feature = "test-util"))]
    pub fn with_key(key: &str) -> Self {
        Self::from_key(key)
    }

    /// Encrypts a credential for storage.
    ///
    /// Fail-closed contract: any failure (no key, invalid nonce, cipher error)
    /// returns an [`EncryptError`]. The plaintext is never returned as a
    /// successful result, so a caller that propagates the error cannot
    /// persist the credential in the clear.
    pub fn encrypt(&self, plaintext: &str) -> Result<String, EncryptError> {
        let Some(cipher) = &self.cipher else {
            metrics::counter!(
                "chv_credential_encrypt_total",
                "outcome" => "err_key_unavailable"
            )
            .increment(1);
            return Err(EncryptError::KeyUnavailable);
        };

        let nonce_bytes: [u8; 12] = rand::random();
        let nonce = match Nonce::try_from(nonce_bytes.as_slice()) {
            Ok(nonce) => nonce,
            Err(_) => {
                metrics::counter!(
                    "chv_credential_encrypt_total",
                    "outcome" => "err_invalid_nonce"
                )
                .increment(1);
                return Err(EncryptError::InvalidNonce);
            }
        };
        let ciphertext = match cipher.encrypt(&nonce, plaintext.as_bytes()) {
            Ok(ct) => ct,
            Err(e) => {
                metrics::counter!(
                    "chv_credential_encrypt_total",
                    "outcome" => "err_encrypt"
                )
                .increment(1);
                return Err(EncryptError::EncryptionFailed(e.to_string()));
            }
        };

        let mut combined = Vec::with_capacity(nonce_bytes.len() + ciphertext.len());
        combined.extend_from_slice(&nonce_bytes);
        combined.extend_from_slice(&ciphertext);

        metrics::counter!("chv_credential_encrypt_total", "outcome" => "ok").increment(1);
        Ok(format!("enc:{}", hex::encode(combined)))
    }

    /// Decrypts an `enc:`-prefixed credential.
    ///
    /// Fail-closed contract: any failure mode (wrong key, tampered ciphertext,
    /// malformed payload, missing key) returns a [`DecryptError`]. Callers
    /// MUST NOT fall back to the input string — doing so leaks ciphertext
    /// into downstream consumers as if it were a credential, which silently
    /// breaks S3 backups with opaque auth errors.
    ///
    /// Plaintext values without the `enc:` prefix are returned as-is to
    /// preserve backward compatibility with rows written before encryption
    /// was enabled.
    pub fn decrypt(&self, ciphertext: &str) -> Result<String, DecryptError> {
        // Plaintext (no `enc:` prefix) is a backward-compatibility case: the
        // row was written before encryption was enabled. Pass through unchanged.
        let Some(payload) = ciphertext.strip_prefix("enc:") else {
            metrics::counter!("chv_credential_decrypt_total", "outcome" => "ok_plaintext")
                .increment(1);
            return Ok(ciphertext.to_string());
        };

        // From here on, the value is supposed to be encrypted. Any failure is
        // a hard error — we never return the literal `enc:hex...` to a caller.

        let Some(cipher) = &self.cipher else {
            metrics::counter!("chv_credential_decrypt_total", "outcome" => "err_key_unavailable")
                .increment(1);
            return Err(DecryptError::KeyUnavailable);
        };

        let combined = match hex::decode(payload) {
            Ok(v) => v,
            Err(_) => {
                metrics::counter!("chv_credential_decrypt_total", "outcome" => "err_malformed")
                    .increment(1);
                return Err(DecryptError::Malformed);
            }
        };

        if combined.len() < 12 {
            metrics::counter!("chv_credential_decrypt_total", "outcome" => "err_malformed")
                .increment(1);
            return Err(DecryptError::Malformed);
        }

        let (nonce_bytes, encrypted) = combined.split_at(12);
        let nonce = match Nonce::try_from(nonce_bytes) {
            Ok(nonce) => nonce,
            Err(_) => {
                metrics::counter!("chv_credential_decrypt_total", "outcome" => "err_malformed")
                    .increment(1);
                return Err(DecryptError::Malformed);
            }
        };
        let plain_bytes = match cipher.decrypt(&nonce, encrypted) {
            Ok(v) => v,
            Err(_) => {
                metrics::counter!("chv_credential_decrypt_total", "outcome" => "err_auth")
                    .increment(1);
                return Err(DecryptError::AuthFailed);
            }
        };

        match String::from_utf8(plain_bytes) {
            Ok(s) => {
                metrics::counter!("chv_credential_decrypt_total", "outcome" => "ok").increment(1);
                Ok(s)
            }
            Err(_) => {
                metrics::counter!("chv_credential_decrypt_total", "outcome" => "err_invalid_utf8")
                    .increment(1);
                Err(DecryptError::InvalidUtf8)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Minimal `tracing` subscriber that records the message text of
    /// INFO-, WARN-, and ERROR-level events, so tests can assert which
    /// key-source log line `CredentialEncryption::new` emitted (#336) and
    /// that key-file failures never leak the key value. Installed per-thread
    /// with `tracing::subscriber::set_default`, mirroring the warn-capture
    /// convention in `chv-nwd-core`'s fabric tests.
    mod log_capture {
        use std::sync::{Arc, Mutex as StdMutex};
        use tracing::field::Visit;
        use tracing::span::{Attributes, Id};
        use tracing::{Event, Level, Metadata};

        #[derive(Clone, Default)]
        pub struct LogCollector {
            events: Arc<StdMutex<Vec<(Level, String)>>>,
        }

        impl LogCollector {
            pub fn messages_at(&self, level: Level) -> Vec<String> {
                self.events
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(l, _)| *l == level)
                    .map(|(_, m)| m.clone())
                    .collect()
            }
        }

        struct MessageVisitor(Option<String>);

        impl Visit for MessageVisitor {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = Some(format!("{:?}", value));
                }
            }
        }

        impl tracing::Subscriber for LogCollector {
            fn enabled(&self, metadata: &Metadata<'_>) -> bool {
                matches!(*metadata.level(), Level::INFO | Level::WARN | Level::ERROR)
            }

            fn new_span(&self, _span: &Attributes<'_>) -> Id {
                Id::from_u64(1)
            }

            fn record(&self, _span: &Id, _values: &tracing::span::Record<'_>) {}

            fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

            fn event(&self, event: &Event<'_>) {
                let mut visitor = MessageVisitor(None);
                event.record(&mut visitor);
                if let Some(message) = visitor.0 {
                    self.events
                        .lock()
                        .unwrap()
                        .push((*event.metadata().level(), message));
                }
            }

            fn enter(&self, _span: &Id) {}

            fn exit(&self, _span: &Id) {}
        }
    }

    /// Serializes all tests in this module so they don't race on the
    /// process-global `CHV_ENCRYPTION_KEY`, `CHV_ENCRYPTION_KEY_FILE`, and
    /// `CHV_JWT_SECRET` env vars. Tests that mutate these env vars MUST
    /// acquire this lock.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// RAII guard that snapshots and restores the key-related env vars across
    /// a test.
    struct EnvGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
        prev_enc: Option<String>,
        prev_enc_file: Option<String>,
        prev_jwt: Option<String>,
    }

    impl EnvGuard {
        fn lock() -> Self {
            // poisoned mutex is fine — we only use it for serialization
            let lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let prev_enc = std::env::var("CHV_ENCRYPTION_KEY").ok();
            let prev_enc_file = std::env::var("CHV_ENCRYPTION_KEY_FILE").ok();
            let prev_jwt = std::env::var("CHV_JWT_SECRET").ok();
            // Start every serialized test from a clean key environment; each
            // test sets exactly the sources it exercises. Without this, a
            // developer's shell environment could mask a missing-source bug.
            std::env::remove_var("CHV_ENCRYPTION_KEY");
            std::env::remove_var("CHV_ENCRYPTION_KEY_FILE");
            std::env::remove_var("CHV_JWT_SECRET");
            Self {
                _lock: lock,
                prev_enc,
                prev_enc_file,
                prev_jwt,
            }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.prev_enc {
                Some(v) => std::env::set_var("CHV_ENCRYPTION_KEY", v),
                None => std::env::remove_var("CHV_ENCRYPTION_KEY"),
            }
            match &self.prev_enc_file {
                Some(v) => std::env::set_var("CHV_ENCRYPTION_KEY_FILE", v),
                None => std::env::remove_var("CHV_ENCRYPTION_KEY_FILE"),
            }
            match &self.prev_jwt {
                Some(v) => std::env::set_var("CHV_JWT_SECRET", v),
                None => std::env::remove_var("CHV_JWT_SECRET"),
            }
        }
    }

    #[cfg(unix)]
    fn write_key_file(path: &std::path::Path, contents: &str, mode: u32) {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        let mut file = std::fs::File::create(path).expect("create key file");
        file.write_all(contents.as_bytes()).expect("write key file");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
            .expect("set key file mode");
    }

    #[cfg(unix)]
    fn setup_env_key_file(dir: &std::path::Path, contents: &str) -> std::path::PathBuf {
        let path = dir.join("encryption.key");
        write_key_file(&path, contents, 0o600);
        std::env::set_var("CHV_ENCRYPTION_KEY_FILE", &path);
        std::env::remove_var("CHV_ENCRYPTION_KEY");
        path
    }

    #[test]
    fn test_encrypt_decrypt_roundtrip() {
        let _g = EnvGuard::lock();
        std::env::set_var("CHV_ENCRYPTION_KEY", "test-key-for-unit-tests-12345");

        let crypto = CredentialEncryption::new();
        let plaintext = "my-super-secret-key";

        let encrypted = crypto.encrypt(plaintext).expect("encryption succeeds");
        assert!(encrypted.starts_with("enc:"));
        assert_ne!(encrypted, plaintext);

        let decrypted = crypto.decrypt(&encrypted).expect("roundtrip succeeds");
        assert_eq!(decrypted, plaintext);
    }

    /// The dedicated env-key path still works, reports the env source, and
    /// emits a deprecation warning pointing at the key file. No JWT fallback
    /// is involved.
    #[test]
    fn env_key_works_and_logs_deprecation() {
        let _g = EnvGuard::lock();
        std::env::set_var("CHV_ENCRYPTION_KEY", "dedicated-key-observability");

        let logs = log_capture::LogCollector::default();
        let _subscriber = tracing::subscriber::set_default(logs.clone());
        let crypto = CredentialEncryption::new();

        assert_eq!(crypto.key_source(), CredentialKeySource::DedicatedKeyEnv);

        let warnings = logs.messages_at(tracing::Level::WARN);
        assert!(
            warnings.iter().any(|m| {
                m.contains("CHV_ENCRYPTION_KEY is deprecated")
                    && m.contains("CHV_ENCRYPTION_KEY_FILE")
            }),
            "env key must log a deprecation warning naming the key file, got {:?}",
            warnings
        );

        // The key-source logging is observability only: the cipher still
        // round-trips exactly as before.
        let encrypted = crypto
            .encrypt("dedicated-key-plaintext")
            .expect("encryption succeeds");
        assert!(encrypted.starts_with("enc:"));
        assert_eq!(
            crypto.decrypt(&encrypted).expect("roundtrip succeeds"),
            "dedicated-key-plaintext"
        );
    }

    /// #336: the JWT signing secret is never a credential-encryption source.
    /// A deployment with only `CHV_JWT_SECRET` must fail closed, not silently
    /// encrypt under a secret with a different rotation lifecycle.
    #[test]
    fn jwt_secret_is_never_used_as_fallback() {
        let _g = EnvGuard::lock();
        std::env::set_var("CHV_JWT_SECRET", "jwt-secret-legacy-fallback");

        let crypto = CredentialEncryption::new();

        assert_eq!(crypto.key_source(), CredentialKeySource::NotConfigured);
        assert!(matches!(
            crypto.encrypt("must-not-encrypt"),
            Err(EncryptError::KeyUnavailable)
        ));
    }

    /// #336: a valid 0600 key file is the preferred dedicated source. The
    /// file wins over `CHV_ENCRYPTION_KEY`, and it round-trips correctly.
    #[cfg(unix)]
    #[test]
    fn key_file_loads_and_wins_over_env() {
        let _g = EnvGuard::lock();
        let dir = tempfile::tempdir().expect("tempdir");
        let key = "0123456789abcdef".repeat(4);
        let path = setup_env_key_file(dir.path(), &format!("{key}\n"));
        // Lower precedence: a different env key must not win, or ciphertexts
        // written under the file key would be unreadable.
        std::env::set_var("CHV_ENCRYPTION_KEY", "env-key-that-must-lose");

        let logs = log_capture::LogCollector::default();
        let _subscriber = tracing::subscriber::set_default(logs.clone());
        let crypto = CredentialEncryption::new();

        assert_eq!(crypto.key_source(), CredentialKeySource::DedicatedKeyFile);
        assert!(
            logs.messages_at(tracing::Level::INFO)
                .iter()
                .any(|m| m.contains("dedicated key file")),
            "file key must log its source without printing the key"
        );
        assert!(
            !logs
                .messages_at(tracing::Level::INFO)
                .iter()
                .any(|m| m.contains(&key)),
            "key file contents must never be logged"
        );

        let encrypted = crypto.encrypt("file-key-plaintext").expect("encrypt");
        assert_eq!(
            crypto.decrypt(&encrypted).expect("roundtrip"),
            "file-key-plaintext"
        );

        // A repo using the file path directly sees the same key material.
        let from_file = CredentialEncryption::try_from_key_file(&path).expect("valid key file");
        assert_eq!(
            from_file.decrypt(&encrypted).expect("same key"),
            "file-key-plaintext"
        );
    }

    #[cfg(unix)]
    #[test]
    fn key_file_rejects_symlink() {
        let _g = EnvGuard::lock();
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("real.key");
        write_key_file(&target, &"ab".repeat(32), 0o600);
        let link = dir.path().join("link.key");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        std::env::set_var("CHV_ENCRYPTION_KEY_FILE", &link);

        let crypto = CredentialEncryption::new();
        assert_eq!(crypto.key_source(), CredentialKeySource::NotConfigured);
        assert!(matches!(
            crypto.encrypt("must-not-encrypt"),
            Err(EncryptError::KeyUnavailable)
        ));

        // Prove the open-handle path itself rejects the symlink (O_NOFOLLOW),
        // not just an earlier path stat: the target is a perfectly valid key.
        let err = match CredentialEncryption::try_from_key_file(&link) {
            Err(err) => err,
            Ok(_) => panic!("symlink key file must be rejected by the open handle"),
        };
        assert!(
            matches!(err, CredentialKeyFileError::NotRegularFile { ref path } if path == &link),
            "symlink must fail as NotRegularFile, got {err:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn key_file_rejects_fifo_without_blocking_open() {
        use std::os::unix::ffi::OsStrExt;

        let _g = EnvGuard::lock();
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("encryption.fifo");
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).expect("path");
        // SAFETY: c_path is a valid NUL-terminated path and mkfifo does not
        // retain the pointer.
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo failed: {}", std::io::Error::last_os_error());

        // O_NONBLOCK makes open() return without waiting for a FIFO writer;
        // the handle's fstat then rejects it as non-regular. Reaching this
        // assertion is the no-hang proof (nextest also enforces a timeout).
        let err = match CredentialEncryption::try_from_key_file(&path) {
            Err(err) => err,
            Ok(_) => panic!("FIFO key file must be rejected"),
        };
        assert!(
            matches!(err, CredentialKeyFileError::NotRegularFile { .. }),
            "FIFO must fail as NotRegularFile, got {err:?}"
        );
        assert!(
            err.to_string().contains("encryption.fifo"),
            "FIFO error must name the path: {err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn key_file_rejects_directory() {
        let _g = EnvGuard::lock();
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("encryption.key");
        std::fs::create_dir(&path).expect("directory");
        std::env::set_var("CHV_ENCRYPTION_KEY_FILE", &path);

        let crypto = CredentialEncryption::new();
        assert_eq!(crypto.key_source(), CredentialKeySource::NotConfigured);
    }

    #[cfg(unix)]
    #[test]
    fn key_file_rejects_group_or_world_permissions() {
        let _g = EnvGuard::lock();
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("encryption.key");
        write_key_file(&path, &"cd".repeat(32), 0o644);
        std::env::set_var("CHV_ENCRYPTION_KEY_FILE", &path);

        let crypto = CredentialEncryption::new();
        assert_eq!(crypto.key_source(), CredentialKeySource::NotConfigured);

        let err = match CredentialEncryption::try_from_key_file(&path) {
            Err(err) => err,
            Ok(_) => panic!("0644 key file must be rejected"),
        };
        let message = err.to_string();
        assert!(
            message.contains("unsafe permissions") && message.contains("chmod 0600"),
            "mode error must be actionable: {message}"
        );
        assert!(
            !message.contains(&"cd".repeat(32)),
            "mode error must not contain key material: {message}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn key_file_rejects_missing_file() {
        let _g = EnvGuard::lock();
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("does-not-exist.key");
        std::env::set_var("CHV_ENCRYPTION_KEY_FILE", &path);

        let crypto = CredentialEncryption::new();
        assert_eq!(crypto.key_source(), CredentialKeySource::NotConfigured);

        let err = match CredentialEncryption::try_from_key_file(&path) {
            Err(err) => err,
            Ok(_) => panic!("missing key file must be rejected"),
        };
        assert!(
            err.to_string().contains("failed to read"),
            "missing-file error must be actionable: {err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn key_file_rejects_empty_short_and_non_hex_contents() {
        let _g = EnvGuard::lock();
        let dir = tempfile::tempdir().expect("tempdir");

        for contents in ["", "\n", "abcd", &"zz".repeat(32)] {
            let path = dir.path().join("encryption.key");
            write_key_file(&path, contents, 0o600);
            assert!(
                CredentialEncryption::try_from_key_file(&path).is_err(),
                "must reject {:?}",
                contents
            );
        }
    }

    /// A malformed key file must fail closed with an actionable error that
    /// names the path and required contents, and must never echo the file's
    /// value into logs or errors.
    #[cfg(unix)]
    #[test]
    fn key_file_error_and_logs_never_leak_key_material() {
        let _g = EnvGuard::lock();
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("encryption.key");
        let secret_looking_value = "not-a-valid-key-secret-value";
        write_key_file(&path, secret_looking_value, 0o600);
        std::env::set_var("CHV_ENCRYPTION_KEY_FILE", &path);

        let logs = log_capture::LogCollector::default();
        let _subscriber = tracing::subscriber::set_default(logs.clone());
        let crypto = CredentialEncryption::new();
        assert_eq!(crypto.key_source(), CredentialKeySource::NotConfigured);

        let errors = logs.messages_at(tracing::Level::ERROR);
        assert!(!errors.is_empty(), "key-file failure must be logged");
        for message in errors {
            assert!(
                !message.contains(secret_looking_value),
                "error log leaked key-file contents: {message}"
            );
            assert!(
                message.contains("encryption.key"),
                "error log must name the path: {message}"
            );
        }

        let err = match CredentialEncryption::try_from_key_file(&path) {
            Err(err) => err,
            Ok(_) => panic!("malformed key file must be rejected"),
        };
        let message = err.to_string();
        assert!(
            message.contains("encryption.key") && message.contains("64 hexadecimal characters"),
            "contents error must be actionable: {message}"
        );
        assert!(
            !message.contains(secret_looking_value),
            "contents error leaked key-file value: {message}"
        );
    }

    /// An explicit key (bootstrap `[secrets] credential_encryption` or the
    /// test-support constructors) is a dedicated key.
    #[test]
    fn explicit_key_reports_dedicated_source() {
        assert_eq!(
            CredentialEncryption::from_key("explicit-dedicated-key").key_source(),
            CredentialKeySource::DedicatedKey
        );
    }

    /// A present-but-empty CHV_ENCRYPTION_KEY must NOT silently fall through
    /// to CHV_JWT_SECRET: that would re-introduce the rotation hazard from a
    /// truncated encryption.env. It reports no key instead.
    #[test]
    fn empty_dedicated_key_does_not_fall_back_to_jwt() {
        let _g = EnvGuard::lock();
        std::env::set_var("CHV_ENCRYPTION_KEY", "");
        std::env::set_var("CHV_JWT_SECRET", "jwt-secret-must-not-be-used");

        let crypto = CredentialEncryption::new();
        assert_eq!(crypto.key_source(), CredentialKeySource::NotConfigured);
        assert!(matches!(
            crypto.encrypt("must-not-encrypt"),
            Err(EncryptError::KeyUnavailable)
        ));
    }

    /// Whitespace-only is not a key. A padded/truncated `encryption.env`
    /// must fail closed rather than minting a cipher from a guessable value.
    #[test]
    fn whitespace_only_dedicated_key_fails_closed() {
        let _g = EnvGuard::lock();
        std::env::set_var("CHV_ENCRYPTION_KEY", "   ");
        std::env::set_var("CHV_JWT_SECRET", "jwt-secret-must-not-be-used");

        let crypto = CredentialEncryption::new();
        assert_eq!(crypto.key_source(), CredentialKeySource::NotConfigured);
        assert!(matches!(
            crypto.encrypt("must-not-encrypt"),
            Err(EncryptError::KeyUnavailable)
        ));
    }

    /// The now-public explicit-key constructor must also fail closed on an
    /// empty secret instead of keying AES from SHA-256("").
    #[test]
    fn explicit_empty_key_fails_closed() {
        let crypto = CredentialEncryption::from_key("");
        assert_eq!(crypto.key_source(), CredentialKeySource::NotConfigured);
        assert!(matches!(
            crypto.encrypt("must-not-encrypt"),
            Err(EncryptError::KeyUnavailable)
        ));
    }

    #[test]
    fn test_decrypt_plaintext_backward_compatible() {
        let _g = EnvGuard::lock();
        std::env::set_var("CHV_ENCRYPTION_KEY", "test-key-for-unit-tests-12345");

        let crypto = CredentialEncryption::new();
        let plaintext = "plain-old-value";

        // Decrypting a non-prefixed string returns it as-is for back-compat
        // with rows written before encryption was enabled.
        let decrypted = crypto
            .decrypt(plaintext)
            .expect("plaintext passthrough succeeds");
        assert_eq!(decrypted, plaintext);
    }

    /// Fail-closed (#655): with no key, `encrypt` MUST return
    /// `KeyUnavailable` and MUST NOT return the input as a successful
    /// ciphertext. The previous contract returned the plaintext verbatim,
    /// silently defeating encryption at rest.
    #[test]
    fn test_no_key_encrypt_fails_closed() {
        let _g = EnvGuard::lock();
        std::env::remove_var("CHV_ENCRYPTION_KEY");
        std::env::remove_var("CHV_JWT_SECRET");

        let crypto = CredentialEncryption::new();
        assert_eq!(crypto.key_source(), CredentialKeySource::NotConfigured);
        let plaintext = "no-encryption-active";

        let result = crypto.encrypt(plaintext);
        assert!(
            matches!(result, Err(EncryptError::KeyUnavailable)),
            "expected KeyUnavailable with no key, got {:?}",
            result
        );
        assert_ne!(result, Ok(plaintext.to_string()));

        // Compatibility: legacy plaintext rows remain readable without a key.
        assert_eq!(
            crypto
                .decrypt(plaintext)
                .expect("plaintext passthrough still works"),
            plaintext
        );
    }

    #[test]
    fn test_without_key_constructor_encrypt_fails_closed() {
        let crypto = CredentialEncryption::without_key();
        let plaintext = "injected-no-key";

        let result = crypto.encrypt(plaintext);
        assert!(
            matches!(result, Err(EncryptError::KeyUnavailable)),
            "expected KeyUnavailable, got {:?}",
            result
        );
        assert_ne!(result, Ok(plaintext.to_string()));
    }

    /// The no-key error must tell the operator exactly which setting to fix.
    #[test]
    fn encrypt_error_message_names_encryption_key() {
        let err = CredentialEncryption::without_key()
            .encrypt("secret")
            .expect_err("no-key encryption must fail");
        let message = err.to_string();
        assert!(
            message.contains("CHV_ENCRYPTION_KEY"),
            "operator-facing error must name CHV_ENCRYPTION_KEY: {message}"
        );
        assert!(
            message.contains("plaintext"),
            "operator-facing error must state the plaintext hazard: {message}"
        );
    }

    /// A present-but-empty CHV_ENCRYPTION_KEY (e.g. a truncated
    /// /etc/chv/encryption.env) must behave exactly like no key — and, as
    /// of #335 round 4, emit the same startup warning instead of silently
    /// disabling encryption. Writes are now rejected (#655).
    #[test]
    fn test_empty_key_encrypt_fails_closed() {
        let _g = EnvGuard::lock();
        std::env::set_var("CHV_ENCRYPTION_KEY", "");
        std::env::remove_var("CHV_JWT_SECRET");

        let crypto = CredentialEncryption::new();
        let plaintext = "empty-key-no-encryption";

        let result = crypto.encrypt(plaintext);
        assert!(
            matches!(result, Err(EncryptError::KeyUnavailable)),
            "expected KeyUnavailable with an empty key, got {:?}",
            result
        );
        assert_ne!(result, Ok(plaintext.to_string()));
    }

    /// Fail-closed: tampered ciphertext MUST surface AuthFailed, not be
    /// returned verbatim. Returning the literal `enc:hex...` would let the
    /// caller pass the ciphertext into the S3 client as if it were a
    /// credential.
    #[test]
    fn tampered_ciphertext_returns_auth_failed() {
        let _g = EnvGuard::lock();
        std::env::set_var("CHV_ENCRYPTION_KEY", "tamper-test-key");

        let crypto = CredentialEncryption::new();
        let plaintext = "sensitive-credential";
        let encrypted = crypto.encrypt(plaintext).expect("encryption succeeds");
        assert!(encrypted.starts_with("enc:"));

        // Flip one byte near the tail (auth tag region).
        let mut bytes: Vec<u8> = encrypted.as_bytes().to_vec();
        let tail = bytes.len() - 1;
        bytes[tail] = if bytes[tail] == b'a' { b'b' } else { b'a' };
        let tampered = String::from_utf8(bytes).expect("ASCII hex");

        let result = crypto.decrypt(&tampered);
        assert!(
            matches!(result, Err(DecryptError::AuthFailed)),
            "expected AuthFailed for tampered ciphertext, got {:?}",
            result
        );
    }

    /// C4 regression test: ciphertext encrypted with key A MUST surface
    /// AuthFailed when decrypted with key B. The previous fail-soft contract
    /// returned the ciphertext literal here, which then ended up written
    /// into `s3_access_key`/`s3_secret_key` and passed to the S3 client as
    /// a credential — silently breaking backups with opaque auth errors.
    #[test]
    fn wrong_key_returns_auth_failed() {
        let _g = EnvGuard::lock();

        // Encrypt with key A.
        std::env::set_var("CHV_ENCRYPTION_KEY", "key-A-for-encryption");
        let crypto_a = CredentialEncryption::new();
        let plaintext = "secret-under-key-A";
        let encrypted = crypto_a.encrypt(plaintext).expect("encryption succeeds");
        assert!(encrypted.starts_with("enc:"));

        // Decrypt with key B.
        std::env::set_var("CHV_ENCRYPTION_KEY", "key-B-totally-different");
        let crypto_b = CredentialEncryption::new();
        let result = crypto_b.decrypt(&encrypted);

        assert!(
            matches!(result, Err(DecryptError::AuthFailed)),
            "expected AuthFailed under wrong key, got {:?}",
            result
        );
    }

    #[test]
    fn malformed_hex_after_enc_prefix_returns_malformed() {
        let _g = EnvGuard::lock();
        std::env::set_var("CHV_ENCRYPTION_KEY", "any-key");

        let crypto = CredentialEncryption::new();
        let result = crypto.decrypt("enc:not-valid-hex-zzz");

        assert!(
            matches!(result, Err(DecryptError::Malformed)),
            "expected Malformed for non-hex payload, got {:?}",
            result
        );
    }

    #[test]
    fn empty_ciphertext_after_prefix_returns_malformed() {
        let _g = EnvGuard::lock();
        std::env::set_var("CHV_ENCRYPTION_KEY", "any-key");

        let crypto = CredentialEncryption::new();
        // hex-decode of "" is Ok([]); length 0 is below the 12-byte nonce floor.
        let result = crypto.decrypt("enc:");

        assert!(
            matches!(result, Err(DecryptError::Malformed)),
            "expected Malformed for empty payload, got {:?}",
            result
        );
    }

    #[test]
    fn short_ciphertext_below_nonce_size_returns_malformed() {
        let _g = EnvGuard::lock();
        std::env::set_var("CHV_ENCRYPTION_KEY", "any-key");

        let crypto = CredentialEncryption::new();
        let result = crypto.decrypt("enc:0011");

        assert!(
            matches!(result, Err(DecryptError::Malformed)),
            "expected Malformed for under-nonce payload, got {:?}",
            result
        );
    }

    /// An `enc:`-prefixed value with no configured key cannot be recovered.
    /// We must return KeyUnavailable, not the ciphertext literal.
    #[test]
    fn enc_prefixed_with_no_key_returns_key_unavailable() {
        let _g = EnvGuard::lock();

        // Encrypt under a key…
        std::env::set_var("CHV_ENCRYPTION_KEY", "key-that-will-be-removed");
        let crypto_with_key = CredentialEncryption::new();
        let encrypted = crypto_with_key
            .encrypt("plaintext-under-key")
            .expect("encryption succeeds");
        assert!(encrypted.starts_with("enc:"));

        // …then drop the key (operator misconfig / rotation gap).
        std::env::remove_var("CHV_ENCRYPTION_KEY");
        std::env::remove_var("CHV_JWT_SECRET");
        let crypto_no_key = CredentialEncryption::new();
        let result = crypto_no_key.decrypt(&encrypted);

        assert!(
            matches!(result, Err(DecryptError::KeyUnavailable)),
            "expected KeyUnavailable when key is missing, got {:?}",
            result
        );
    }

    #[test]
    fn encrypt_then_decrypt_roundtrip_with_unicode() {
        let _g = EnvGuard::lock();
        std::env::set_var("CHV_ENCRYPTION_KEY", "unicode-roundtrip-key");

        let crypto = CredentialEncryption::new();
        let plaintext = "hello 🌍 — naïve café 日本語 🚀";

        let encrypted = crypto.encrypt(plaintext).expect("encryption succeeds");
        assert!(encrypted.starts_with("enc:"));

        let decrypted = crypto.decrypt(&encrypted).expect("unicode roundtrip");
        assert_eq!(decrypted, plaintext);
    }
}

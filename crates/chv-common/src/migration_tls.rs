//! ADR-056 native TLS for the Cloud Hypervisor migration memory stream.
//!
//! Shared constants and small pure helpers used by the control plane, the
//! agent, and the Cloud Hypervisor runtime adapter. The trust domain is a
//! dedicated migration CA, separate from the node CA and from the stord
//! migration mTLS configuration.

/// Capability token advertised by TLS-capable agents and required by the CP
/// on both nodes before any `tcp:` migration is admitted.
pub const MIGRATION_TLS_CAPABILITY: &str = "live-migration.memory-stream-tls";

/// Terminal preflight refusal codes (ADR-056 §5). Additive to the §5.1
/// migration refusal registry.
pub const MIGRATION_TLS_UNSUPPORTED: &str = "MIGRATION_TLS_UNSUPPORTED";
pub const MIGRATION_TLS_MATERIAL_MISSING: &str = "MIGRATION_TLS_MATERIAL_MISSING";
pub const MIGRATION_TLS_MATERIAL_INVALID: &str = "MIGRATION_TLS_MATERIAL_INVALID";
pub const MIGRATION_TLS_MATERIAL_EXPIRED: &str = "MIGRATION_TLS_MATERIAL_EXPIRED";
pub const MIGRATION_TLS_TRUST_MISMATCH: &str = "MIGRATION_TLS_TRUST_MISMATCH";

/// Runtime pre-send handshake failure code (ADR-056 §6). Only ever mapped to
/// a deterministic precondition with observed source-running proof.
pub const MIGRATION_TLS_HANDSHAKE_FAILED: &str = "MIGRATION_TLS_HANDSHAKE_FAILED";

/// All ADR-056 terminal preflight refusal codes.
pub const MIGRATION_TLS_REFUSAL_CODES: &[&str] = &[
    MIGRATION_TLS_UNSUPPORTED,
    MIGRATION_TLS_MATERIAL_MISSING,
    MIGRATION_TLS_MATERIAL_INVALID,
    MIGRATION_TLS_MATERIAL_EXPIRED,
    MIGRATION_TLS_TRUST_MISMATCH,
];

/// Role directory names and the exact role-required files (ADR-056 §3).
pub const MIGRATION_TLS_SOURCE_ROLE: &str = "source";
pub const MIGRATION_TLS_DESTINATION_ROLE: &str = "destination";
pub const MIGRATION_TLS_CA_CERT_FILE: &str = "ca-cert.pem";
pub const MIGRATION_TLS_CLIENT_CERT_FILE: &str = "client-cert.pem";
pub const MIGRATION_TLS_CLIENT_KEY_FILE: &str = "client-key.pem";
pub const MIGRATION_TLS_SERVER_CERT_FILE: &str = "server-cert.pem";
pub const MIGRATION_TLS_SERVER_KEY_FILE: &str = "server-key.pem";

/// Agent identity generation file names (ADR-056 §2). Distinct from the node
/// identity files in the same generation directory.
pub const MIGRATION_CLIENT_CERT_IDENTITY_FILE: &str = "migration-client.crt";
pub const MIGRATION_CLIENT_KEY_IDENTITY_FILE: &str = "migration-client.key";
pub const MIGRATION_SERVER_CERT_IDENTITY_FILE: &str = "migration-server.crt";
pub const MIGRATION_SERVER_KEY_IDENTITY_FILE: &str = "migration-server.key";
pub const MIGRATION_CA_CERT_IDENTITY_FILE: &str = "migration-ca.crt";

/// The agent-owned identity files that make up a migration TLS identity set.
pub const MIGRATION_IDENTITY_FILES: &[&str] = &[
    MIGRATION_CLIENT_CERT_IDENTITY_FILE,
    MIGRATION_CLIENT_KEY_IDENTITY_FILE,
    MIGRATION_SERVER_CERT_IDENTITY_FILE,
    MIGRATION_SERVER_KEY_IDENTITY_FILE,
    MIGRATION_CA_CERT_IDENTITY_FILE,
];

/// Bounded clock skew tolerated by migration TLS validity checks.
pub const MIGRATION_TLS_CLOCK_SKEW_SECS: i64 = 5 * 60;

/// Bounded grace added to the transfer deadline when checking that leaf and
/// CA material remain valid for the whole transfer.
pub const MIGRATION_TLS_VALIDITY_GRACE_SECS: i64 = 10 * 60;

/// True for a Cloud Hypervisor TCP migration endpoint (`tcp:` or `tcp://`).
pub fn is_tcp_migration_url(url: &str) -> bool {
    url.starts_with("tcp:") || url.starts_with("tcp://")
}

/// True for a same-node `unix:` migration endpoint.
pub fn is_unix_migration_url(url: &str) -> bool {
    url.starts_with("unix:")
}

/// Validate that an identifier is a single safe path component: non-empty,
/// no separator, no dot components, no NUL or control characters.
pub fn is_safe_migration_path_component(value: &str) -> bool {
    crate::is_safe_path_component(value)
}

/// Validate an agent identity generation identifier. Managed generations use
/// `g<timestamp>-<random>` names: non-empty ASCII alphanumerics, `-`, and `_`.
pub fn is_safe_migration_generation_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// Public migration TLS state (mirrors `MigrationTlsState` in the proto).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MigrationTlsStatus {
    Unspecified,
    Ready,
    Missing,
    Invalid,
    Expired,
    NotYetValid,
}

/// Public migration identity/material metadata persisted by the CP and
/// reported by agents. Contains no private keys, PEM bodies, or CSR bodies.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MigrationTlsMetadata {
    pub state: String,
    /// Agent identity generation that carries this migration material.
    #[serde(default)]
    pub generation: String,
    #[serde(default)]
    pub ca_certificate_sha256: String,
    #[serde(default)]
    pub ca_not_before_unix_ms: i64,
    #[serde(default)]
    pub ca_not_after_unix_ms: i64,
    #[serde(default)]
    pub client_certificate_serial: String,
    #[serde(default)]
    pub client_certificate_sha256: String,
    #[serde(default)]
    pub client_not_before_unix_ms: i64,
    #[serde(default)]
    pub client_not_after_unix_ms: i64,
    #[serde(default)]
    pub server_certificate_serial: String,
    #[serde(default)]
    pub server_certificate_sha256: String,
    #[serde(default)]
    pub server_not_before_unix_ms: i64,
    #[serde(default)]
    pub server_not_after_unix_ms: i64,
    #[serde(default)]
    pub server_ip_sans: Vec<String>,
}

/// Validate that a migration TLS directory has exactly the role-required
/// regular files (no extras, no symlinks). Returns the expected file names
/// for a role or `None` for an unknown role.
pub fn role_required_files(role: &str) -> Option<&'static [&'static str]> {
    match role {
        MIGRATION_TLS_SOURCE_ROLE => Some(&[
            MIGRATION_TLS_CA_CERT_FILE,
            MIGRATION_TLS_CLIENT_CERT_FILE,
            MIGRATION_TLS_CLIENT_KEY_FILE,
        ]),
        MIGRATION_TLS_DESTINATION_ROLE => Some(&[
            MIGRATION_TLS_CA_CERT_FILE,
            MIGRATION_TLS_SERVER_CERT_FILE,
            MIGRATION_TLS_SERVER_KEY_FILE,
        ]),
        _ => None,
    }
}

/// Deterministic per-migration, per-role snapshot directory below the agent
/// runtime root (ADR-056 §3).
pub fn migration_tls_dir(
    runtime_dir: &std::path::Path,
    vm_id: &str,
    migration_id: &str,
    role: &str,
) -> Result<std::path::PathBuf, String> {
    if !is_safe_migration_path_component(vm_id) {
        return Err(format!(
            "unsafe vm_id path component for migration TLS: {vm_id:?}"
        ));
    }
    if !is_safe_migration_path_component(migration_id) {
        return Err(format!(
            "unsafe migration_id path component for migration TLS: {migration_id:?}"
        ));
    }
    if role_required_files(role).is_none() {
        return Err(format!("unknown migration TLS role: {role:?}"));
    }
    Ok(runtime_dir
        .join("migration-tls")
        .join(vm_id)
        .join(migration_id)
        .join(role))
}

fn validate_migration_tls_path_components(path: &std::path::Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err(format!(
            "migration tls_dir {} must be an absolute path",
            path.display()
        ));
    }
    let mut saw_component = false;
    for component in path.components() {
        match component {
            std::path::Component::RootDir => {}
            std::path::Component::Normal(part) => {
                saw_component = true;
                if part.to_string_lossy().is_empty() {
                    return Err("migration tls_dir contains an empty component".to_string());
                }
            }
            std::path::Component::CurDir
            | std::path::Component::ParentDir
            | std::path::Component::Prefix(_) => {
                return Err(format!(
                    "migration tls_dir {} contains an unsafe path component",
                    path.display()
                ));
            }
        }
    }
    if !saw_component {
        return Err("migration tls_dir must not be the filesystem root".to_string());
    }
    Ok(())
}

/// Structured failure from materialized migration TLS validation. Runtime
/// callers map this to the ADR-056 refusal codes: structurally absent material
/// is `MIGRATION_TLS_MATERIAL_MISSING`; malformed/unsafe/non-regular material
/// is `MIGRATION_TLS_MATERIAL_INVALID`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationTlsMaterialFailure {
    Missing(String),
    Invalid(String),
}

impl MigrationTlsMaterialFailure {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Missing(_) => MIGRATION_TLS_MATERIAL_MISSING,
            Self::Invalid(_) => MIGRATION_TLS_MATERIAL_INVALID,
        }
    }

    pub fn reason(&self) -> &str {
        match self {
            Self::Missing(reason) | Self::Invalid(reason) => reason,
        }
    }

    fn missing(reason: impl Into<String>) -> Self {
        Self::Missing(reason.into())
    }

    fn invalid(reason: impl Into<String>) -> Self {
        Self::Invalid(reason.into())
    }
}

impl std::fmt::Display for MigrationTlsMaterialFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.reason())
    }
}

impl std::error::Error for MigrationTlsMaterialFailure {}

/// Raw `MigrationStreamSecurity` enum values (numeric so `chv-common` stays
/// independent of generated proto crates). No plaintext value exists.
pub const MIGRATION_STREAM_SECURITY_UNSPECIFIED: i32 = 0;
pub const MIGRATION_STREAM_SECURITY_TLS_REQUIRED: i32 = 1;

/// Structured failure from validating the additive `MigrationConfig` TLS
/// fields for a resolved destination URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationTlsConfigFailure {
    Unsupported(String),
    Missing(String),
    Invalid(String),
}

impl MigrationTlsConfigFailure {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unsupported(_) => MIGRATION_TLS_UNSUPPORTED,
            Self::Missing(_) => MIGRATION_TLS_MATERIAL_MISSING,
            Self::Invalid(_) => MIGRATION_TLS_MATERIAL_INVALID,
        }
    }

    pub fn reason(&self) -> &str {
        match self {
            Self::Unsupported(reason) | Self::Missing(reason) | Self::Invalid(reason) => reason,
        }
    }
}

impl std::fmt::Display for MigrationTlsConfigFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code(), self.reason())
    }
}

impl std::error::Error for MigrationTlsConfigFailure {}

/// Validate `stream_security` and `migration_tls_ca_sha256` for a destination
/// URL. `tcp:` requires `TLS_REQUIRED` and a canonical 64-character lowercase
/// hex SHA-256 fingerprint. `unix:` requires both fields absent. Returns the
/// expected migration CA fingerprint for `tcp:` and `None` for `unix:`.
pub fn validate_migration_tls_config_fields(
    destination_url: &str,
    stream_security: i32,
    migration_tls_ca_sha256: &str,
) -> Result<Option<String>, MigrationTlsConfigFailure> {
    if is_tcp_migration_url(destination_url) {
        if stream_security != MIGRATION_STREAM_SECURITY_TLS_REQUIRED {
            return Err(MigrationTlsConfigFailure::Unsupported(format!(
                "tcp migration requires MIGRATION_STREAM_SECURITY_TLS_REQUIRED (got {stream_security}); plaintext tcp migration is forbidden"
            )));
        }
        if migration_tls_ca_sha256.is_empty() {
            return Err(MigrationTlsConfigFailure::Missing(
                "tcp migration requires migration_tls_ca_sha256".to_string(),
            ));
        }
        if !is_sha256_hex(migration_tls_ca_sha256) {
            return Err(MigrationTlsConfigFailure::Invalid(
                "migration_tls_ca_sha256 must be a 64-character lowercase hex SHA-256 fingerprint"
                    .to_string(),
            ));
        }
        Ok(Some(migration_tls_ca_sha256.to_string()))
    } else if is_unix_migration_url(destination_url) {
        if stream_security != MIGRATION_STREAM_SECURITY_UNSPECIFIED
            || !migration_tls_ca_sha256.is_empty()
        {
            return Err(MigrationTlsConfigFailure::Invalid(
                "unix migration must not carry migration TLS config fields".to_string(),
            ));
        }
        Ok(None)
    } else {
        Err(MigrationTlsConfigFailure::Unsupported(format!(
            "unsupported migration destination URL scheme: {destination_url:?}"
        )))
    }
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

mod migration_tls_sys {
    use std::ffi::{c_char, c_int, c_uint};

    pub const O_RDONLY: c_int = 0;
    pub const O_NOCTTY: c_int = 0o400;
    pub const O_NONBLOCK: c_int = 0o4000;
    pub const O_DIRECTORY: c_int = 0o200000;
    pub const O_NOFOLLOW: c_int = 0o400000;
    pub const O_CLOEXEC: c_int = 0o2000000;

    #[repr(C)]
    #[allow(dead_code, reason = "C dirent layout fields not used by callers")]
    pub struct Dirent {
        pub d_ino: u64,
        pub d_off: i64,
        pub d_reclen: u16,
        pub d_type: u8,
        pub d_name: [c_char; 256],
    }

    #[repr(C)]
    pub struct Dir {
        _private: [u8; 0],
    }

    // SAFETY: These are standard POSIX/glibc symbols linked through the
    // platform C library used by `std`; declarations match the platform ABI.
    unsafe extern "C" {
        pub fn geteuid() -> u32;
        pub fn openat(dirfd: c_int, pathname: *const c_char, flags: c_int, ...) -> c_int;
        pub fn dup(fd: c_int) -> c_int;
        pub fn close(fd: c_int) -> c_int;
        pub fn fdopendir(fd: c_int) -> *mut Dir;
        pub fn readdir(dirp: *mut Dir) -> *mut Dirent;
        pub fn closedir(dirp: *mut Dir) -> c_int;
        pub fn __errno_location() -> *mut c_int;
    }

    pub fn openat_readonly_nofollow(dirfd: c_int, pathname: *const c_char) -> c_int {
        let flags = O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK | O_NOCTTY;
        // SAFETY: `openat` receives a valid directory fd and a NUL-terminated
        // relative name; flags do not create files. A successful return is a
        // new owned file descriptor.
        unsafe { openat(dirfd, pathname, flags, 0 as c_uint) }
    }
}

fn effective_uid() -> u32 {
    // SAFETY: `geteuid` takes no arguments, has no preconditions, and only
    // reads the calling process's effective user ID.
    unsafe { migration_tls_sys::geteuid() }
}

fn open_error_failure(
    error: std::io::Error,
    path: &std::path::Path,
    label: &str,
) -> MigrationTlsMaterialFailure {
    if error.kind() == std::io::ErrorKind::NotFound {
        MigrationTlsMaterialFailure::missing(format!("{label} {} is missing", path.display()))
    } else {
        MigrationTlsMaterialFailure::invalid(format!(
            "{label} {} cannot be opened: {error}",
            path.display()
        ))
    }
}

/// Open a directory without following a final-component symlink and validate
/// its post-open identity: a real directory, exact mode 0700, and owned by the
/// effective UID. The returned descriptor is used for all relative reads.
pub fn open_owned_directory_no_symlink(
    path: &std::path::Path,
    label: &str,
) -> Result<std::fs::File, MigrationTlsMaterialFailure> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

    let directory = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(
            migration_tls_sys::O_DIRECTORY
                | migration_tls_sys::O_NOFOLLOW
                | migration_tls_sys::O_CLOEXEC,
        )
        .open(path)
        .map_err(|error| open_error_failure(error, path, label))?;
    let meta = directory.metadata().map_err(|error| {
        MigrationTlsMaterialFailure::invalid(format!(
            "{label} {} cannot be inspected: {error}",
            path.display()
        ))
    })?;
    if !meta.is_dir() {
        return Err(MigrationTlsMaterialFailure::invalid(format!(
            "{label} {} must be a real directory",
            path.display()
        )));
    }
    let mode = meta.permissions().mode() & 0o7777;
    if mode != 0o700 {
        return Err(MigrationTlsMaterialFailure::invalid(format!(
            "{label} {} must have mode 0700 (found {mode:04o})",
            path.display()
        )));
    }
    if meta.uid() != effective_uid() {
        return Err(MigrationTlsMaterialFailure::invalid(format!(
            "{label} {} is not owned by the effective runtime user",
            path.display()
        )));
    }
    Ok(directory)
}

fn validate_owned_regular_file(
    file: &std::fs::File,
    path: &std::path::Path,
    label: &str,
) -> Result<(), MigrationTlsMaterialFailure> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let meta = file.metadata().map_err(|error| {
        MigrationTlsMaterialFailure::invalid(format!(
            "{label} {} cannot be inspected: {error}",
            path.display()
        ))
    })?;
    if !meta.file_type().is_file() {
        return Err(MigrationTlsMaterialFailure::invalid(format!(
            "{label} {} must be a regular file (not symlink/special)",
            path.display()
        )));
    }
    if meta.nlink() != 1 {
        return Err(MigrationTlsMaterialFailure::invalid(format!(
            "{label} {} must not be hard-linked",
            path.display()
        )));
    }
    let mode = meta.permissions().mode() & 0o7777;
    if mode != 0o600 {
        return Err(MigrationTlsMaterialFailure::invalid(format!(
            "{label} {} must have mode 0600 (found {mode:04o})",
            path.display()
        )));
    }
    if meta.uid() != effective_uid() {
        return Err(MigrationTlsMaterialFailure::invalid(format!(
            "{label} {} is not owned by the effective runtime user",
            path.display()
        )));
    }
    Ok(())
}

/// Open and read one regular file at `dir`, refusing symlinks with `openat`
/// and validating the post-open file descriptor (regular, nlink == 1, exact
/// mode 0600, owned by the effective UID). No path is re-resolved between the
/// checks and the read.
pub fn read_owned_regular_file_at(
    dir: &std::fs::File,
    name: &str,
    display_path: &std::path::Path,
    label: &str,
) -> Result<Vec<u8>, MigrationTlsMaterialFailure> {
    use std::ffi::CString;
    use std::io::Read as _;
    use std::os::fd::{AsRawFd, FromRawFd};

    let c_name = CString::new(name).map_err(|_| {
        MigrationTlsMaterialFailure::invalid(format!(
            "{label} {name:?} contains an interior NUL byte"
        ))
    })?;
    let raw = migration_tls_sys::openat_readonly_nofollow(dir.as_raw_fd(), c_name.as_ptr());
    if raw < 0 {
        let error = std::io::Error::last_os_error();
        return Err(if error.kind() == std::io::ErrorKind::NotFound {
            MigrationTlsMaterialFailure::missing(format!(
                "{label} {} is missing",
                display_path.display()
            ))
        } else {
            MigrationTlsMaterialFailure::invalid(format!(
                "{label} {} cannot be opened: {error}",
                display_path.display()
            ))
        });
    }
    // SAFETY: `raw` is a freshly opened descriptor owned exclusively here; it
    // is transferred to `File` and closed when dropped.
    let mut file = unsafe { std::fs::File::from_raw_fd(raw) };
    validate_owned_regular_file(&file, display_path, label)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|error| {
        MigrationTlsMaterialFailure::invalid(format!(
            "{label} {} cannot be read: {error}",
            display_path.display()
        ))
    })?;
    Ok(bytes)
}

/// Safely open and read a regular file by path without following a symlink,
/// validating the post-open descriptor (regular, nlink == 1, exact mode 0600,
/// owned by the effective UID).
pub fn read_owned_regular_file(
    path: &std::path::Path,
    label: &str,
) -> Result<Vec<u8>, MigrationTlsMaterialFailure> {
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt;

    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(
            migration_tls_sys::O_NOFOLLOW
                | migration_tls_sys::O_CLOEXEC
                | migration_tls_sys::O_NONBLOCK
                | migration_tls_sys::O_NOCTTY,
        )
        .open(path)
        .map_err(|error| open_error_failure(error, path, label))?;
    validate_owned_regular_file(&file, path, label)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|error| {
        MigrationTlsMaterialFailure::invalid(format!(
            "{label} {} cannot be read: {error}",
            path.display()
        ))
    })?;
    Ok(bytes)
}

/// List the exact entry names of an already-open directory descriptor. Using
/// the open descriptor (not the original path) avoids path-swap races between
/// validation and reading the role files.
pub fn list_directory_entries(
    dir: &std::fs::File,
    display_path: &std::path::Path,
) -> Result<std::collections::BTreeSet<String>, MigrationTlsMaterialFailure> {
    use std::os::fd::AsRawFd;

    // SAFETY: `dup` duplicates a valid open descriptor and returns a new
    // descriptor on success.
    let duplicate = unsafe { migration_tls_sys::dup(dir.as_raw_fd()) };
    if duplicate < 0 {
        return Err(MigrationTlsMaterialFailure::invalid(format!(
            "cannot list {}: {}",
            display_path.display(),
            std::io::Error::last_os_error()
        )));
    }
    // SAFETY: `duplicate` is open and not owned elsewhere; on success
    // `fdopendir` takes ownership and `closedir` releases it below.
    let stream = unsafe { migration_tls_sys::fdopendir(duplicate) };
    if stream.is_null() {
        let error = std::io::Error::last_os_error();
        // SAFETY: `fdopendir` failed, so ownership of `duplicate` remains ours.
        unsafe { migration_tls_sys::close(duplicate) };
        return Err(MigrationTlsMaterialFailure::invalid(format!(
            "cannot list {}: {error}",
            display_path.display()
        )));
    }
    let mut entries = std::collections::BTreeSet::new();
    let mut failure: Option<MigrationTlsMaterialFailure> = None;
    loop {
        // SAFETY: `errno` is thread-local and only inspected after `readdir`
        // returns null to distinguish EOF from an error.
        unsafe { *migration_tls_sys::__errno_location() = 0 };
        // SAFETY: `stream` is a valid DIR pointer; the entry pointer is only
        // used before the next `readdir` call.
        let entry = unsafe { migration_tls_sys::readdir(stream) };
        if entry.is_null() {
            // SAFETY: reading the thread-local errno value set above.
            let errno = unsafe { *migration_tls_sys::__errno_location() };
            if errno != 0 {
                failure = Some(MigrationTlsMaterialFailure::invalid(format!(
                    "cannot read {} entry: {}",
                    display_path.display(),
                    std::io::Error::from_raw_os_error(errno)
                )));
            }
            break;
        }
        // SAFETY: `entry` points to a valid dirent and `d_name` is
        // NUL-terminated for the lifetime of this iteration.
        let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        if name != "." && name != ".." {
            entries.insert(name);
        }
    }
    // SAFETY: `stream` is valid and owned here; it is not used afterwards.
    let closed = unsafe { migration_tls_sys::closedir(stream) };
    if let Some(failure) = failure {
        return Err(failure);
    }
    if closed != 0 {
        return Err(MigrationTlsMaterialFailure::invalid(format!(
            "cannot close directory stream for {}: {}",
            display_path.display(),
            std::io::Error::last_os_error()
        )));
    }
    Ok(entries)
}

/// Safely read and structurally validate a materialized role snapshot, using
/// open-descriptor-relative reads so no path can be swapped between metadata
/// validation and file reads. Returns the exact role file map.
pub fn read_materialized_tls_dir_files(
    tls_dir: &std::path::Path,
    role: &str,
) -> Result<std::collections::BTreeMap<String, Vec<u8>>, MigrationTlsMaterialFailure> {
    let required = role_required_files(role).ok_or_else(|| {
        MigrationTlsMaterialFailure::invalid(format!("unknown migration TLS role: {role:?}"))
    })?;
    validate_migration_tls_path_components(tls_dir)
        .map_err(MigrationTlsMaterialFailure::invalid)?;
    let dir = open_owned_directory_no_symlink(tls_dir, "migration tls_dir")?;
    // Resolve canonical path and reject a symlink anywhere below the root.
    let canonical = std::fs::canonicalize(tls_dir).map_err(|error| {
        MigrationTlsMaterialFailure::invalid(format!(
            "migration tls_dir {} cannot be resolved: {error}",
            tls_dir.display()
        ))
    })?;
    if canonical != tls_dir {
        return Err(MigrationTlsMaterialFailure::invalid(format!(
            "migration tls_dir {} resolves through a symlink/traversal to {}",
            tls_dir.display(),
            canonical.display()
        )));
    }
    let entries = list_directory_entries(&dir, tls_dir)?;
    let expected: std::collections::BTreeSet<String> =
        required.iter().map(|name| (*name).to_string()).collect();
    if entries != expected {
        return Err(MigrationTlsMaterialFailure::invalid(format!(
            "migration tls_dir {} must contain exactly {:?}, found {:?}",
            tls_dir.display(),
            expected,
            entries
        )));
    }
    let mut files = std::collections::BTreeMap::new();
    for name in required {
        let path = tls_dir.join(name);
        let bytes = read_owned_regular_file_at(&dir, name, &path, "migration TLS file")?;
        if bytes.is_empty() {
            return Err(MigrationTlsMaterialFailure::invalid(format!(
                "migration TLS file {} is empty",
                path.display()
            )));
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| {
            MigrationTlsMaterialFailure::invalid(format!(
                "migration TLS file {} is not valid UTF-8 PEM",
                path.display()
            ))
        })?;
        let is_key = name.ends_with("-key.pem");
        let marker = if is_key {
            "-----BEGIN PRIVATE KEY-----"
        } else {
            "-----BEGIN CERTIFICATE-----"
        };
        let marker_alt = if is_key {
            "-----BEGIN EC PRIVATE KEY-----"
        } else {
            "-----BEGIN X509 CERTIFICATE-----"
        };
        if !text.contains(marker) && !text.contains(marker_alt) {
            return Err(MigrationTlsMaterialFailure::invalid(format!(
                "migration TLS file {} does not contain a {} PEM block",
                path.display(),
                if is_key { "private key" } else { "certificate" }
            )));
        }
        files.insert((*name).to_string(), bytes);
    }
    Ok(files)
}

/// Structural validation of an agent-materialized role snapshot, performed by
/// the Cloud Hypervisor adapter before any socket lookup/HTTP request. This
/// deliberately does not parse certificates (the agent already validated the
/// trust chain when materializing); it enforces exact role contents, regular
/// files, ownership-safe modes, and no symlinks.
pub fn validate_materialized_tls_dir(
    tls_dir: &std::path::Path,
    role: &str,
) -> Result<(), MigrationTlsMaterialFailure> {
    read_materialized_tls_dir_files(tls_dir, role).map(|_| ())
}

/// Return bounded, non-secret `(stage, classification)` log fields for an
/// ADR-056 migration TLS precondition. Only known static stage/classification
/// tokens are returned; raw certificate/response diagnostics are never copied
/// into the log fields.
pub fn migration_tls_log_fields(code: &str, reason: &str) -> Option<(&'static str, &'static str)> {
    let stage = match code {
        MIGRATION_TLS_HANDSHAKE_FAILED => "tls_handshake",
        MIGRATION_TLS_UNSUPPORTED
        | MIGRATION_TLS_MATERIAL_MISSING
        | MIGRATION_TLS_MATERIAL_INVALID
        | MIGRATION_TLS_MATERIAL_EXPIRED
        | MIGRATION_TLS_TRUST_MISMATCH => "tls_config",
        _ => return None,
    };
    let classification = if let Some(pos) = reason.find("classification=") {
        let rest = &reason[pos + "classification=".len()..];
        let end = rest
            .find(|c: char| c.is_whitespace() || c == ')' || c == ';' || c == ',')
            .unwrap_or(rest.len());
        match &rest[..end] {
            "unknown_ca" => "unknown_ca",
            "name_mismatch" => "name_mismatch",
            "certificate_expired" => "certificate_expired",
            "peer_rejected" => "peer_rejected",
            "handshake_stall" => "handshake_stall",
            "tls_error" => "tls_error",
            "malformed_material" => "malformed_material",
            _ => "unclassified",
        }
    } else {
        match code {
            MIGRATION_TLS_UNSUPPORTED => "unsupported",
            MIGRATION_TLS_MATERIAL_MISSING => "missing_material",
            MIGRATION_TLS_MATERIAL_INVALID => "malformed_material",
            MIGRATION_TLS_MATERIAL_EXPIRED => "expired",
            MIGRATION_TLS_TRUST_MISMATCH => "trust_mismatch",
            MIGRATION_TLS_HANDSHAKE_FAILED => "unclassified",
            _ => return None,
        }
    };
    Some((stage, classification))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TestTempDir {
        path: std::path::PathBuf,
    }

    impl TestTempDir {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "chv-common-migration-tls-{}-{sequence}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &std::path::Path {
            &self.path
        }
    }

    impl Drop for TestTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn test_tempdir() -> TestTempDir {
        TestTempDir::new()
    }

    fn write_snapshot(dir: &std::path::Path, role: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        for name in role_required_files(role).unwrap() {
            let path = dir.join(name);
            let pem = if name.ends_with("-key.pem") {
                "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n"
            } else {
                "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n"
            };
            std::fs::write(&path, pem).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    fn canonical(path: &std::path::Path) -> std::path::PathBuf {
        path.canonicalize().unwrap()
    }

    #[test]
    fn read_materialized_tls_dir_files_reads_exact_role_snapshot() {
        let temp = test_tempdir();
        let root = canonical(temp.path());
        let dir = root.join("source");
        write_snapshot(&dir, MIGRATION_TLS_SOURCE_ROLE);

        let files = read_materialized_tls_dir_files(&dir, MIGRATION_TLS_SOURCE_ROLE).unwrap();
        assert_eq!(
            files.keys().map(String::as_str).collect::<Vec<_>>(),
            vec![
                MIGRATION_TLS_CA_CERT_FILE,
                MIGRATION_TLS_CLIENT_CERT_FILE,
                MIGRATION_TLS_CLIENT_KEY_FILE
            ]
        );
        assert_eq!(
            files.get(MIGRATION_TLS_CA_CERT_FILE).unwrap(),
            &std::fs::read(dir.join(MIGRATION_TLS_CA_CERT_FILE)).unwrap()
        );
        assert_eq!(
            validate_materialized_tls_dir(&dir, "mystery").unwrap_err(),
            MigrationTlsMaterialFailure::Invalid(
                "unknown migration TLS role: \"mystery\"".to_string()
            )
        );
        // Destination role on the source directory reports extra/missing files.
        let err = validate_materialized_tls_dir(&dir, MIGRATION_TLS_DESTINATION_ROLE).unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
    }

    #[test]
    fn safe_helpers_reject_symlinks_hardlinks_modes_and_ownership() {
        let temp = test_tempdir();
        let root = canonical(temp.path());
        let dir = root.join("source");
        write_snapshot(&dir, MIGRATION_TLS_SOURCE_ROLE);

        // Extra entry is refused.
        let extra = dir.join("extra.pem");
        std::fs::write(&extra, "x").unwrap();
        let err = validate_materialized_tls_dir(&dir, MIGRATION_TLS_SOURCE_ROLE).unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        std::fs::remove_file(&extra).unwrap();

        // Symlinked role directory is refused.
        let link_dir = root.join("source-link");
        std::os::unix::fs::symlink(&dir, &link_dir).unwrap();
        let err = validate_materialized_tls_dir(&link_dir, MIGRATION_TLS_SOURCE_ROLE).unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        std::fs::remove_file(&link_dir).unwrap();

        // Symlinked file inside the snapshot is refused.
        let cert_path = dir.join(MIGRATION_TLS_CLIENT_CERT_FILE);
        let real_cert = root.join("real.pem");
        std::fs::copy(&cert_path, &real_cert).unwrap();
        std::fs::set_permissions(&real_cert, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::remove_file(&cert_path).unwrap();
        std::os::unix::fs::symlink(&real_cert, &cert_path).unwrap();
        let err = validate_materialized_tls_dir(&dir, MIGRATION_TLS_SOURCE_ROLE).unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        std::fs::remove_file(&cert_path).unwrap();
        std::fs::rename(&real_cert, &cert_path).unwrap();

        // Hard-linked file (extra link outside the snapshot) is refused.
        let hard = root.join("hardlink.pem");
        std::fs::hard_link(&cert_path, &hard).unwrap();
        let err = validate_materialized_tls_dir(&dir, MIGRATION_TLS_SOURCE_ROLE).unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        std::fs::remove_file(&hard).unwrap();

        // Wrong directory and file modes are refused.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let err = validate_materialized_tls_dir(&dir, MIGRATION_TLS_SOURCE_ROLE).unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        let key_path = dir.join(MIGRATION_TLS_CLIENT_KEY_FILE);
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o640)).unwrap();
        let err = validate_materialized_tls_dir(&dir, MIGRATION_TLS_SOURCE_ROLE).unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        // A missing role file is refused as invalid role contents; a missing
        // directory is reported as missing.
        std::fs::remove_file(&key_path).unwrap();
        let err = validate_materialized_tls_dir(&dir, MIGRATION_TLS_SOURCE_ROLE).unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        let err = validate_materialized_tls_dir(&root.join("absent"), MIGRATION_TLS_SOURCE_ROLE)
            .unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_MISSING);

        // Direct safe file helper rejects symlink and wrong mode too.
        write_snapshot(&dir, MIGRATION_TLS_SOURCE_ROLE);
        let real = root.join("direct-real.pem");
        std::fs::write(&real, "data").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = root.join("direct-link.pem");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let err = read_owned_regular_file(&link, "test file").unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o644)).unwrap();
        let err = read_owned_regular_file(&real, "test file").unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        let err = open_owned_directory_no_symlink(&link, "test dir").unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
    }

    #[test]
    fn tls_log_fields_are_bounded_and_extract_handshake_classification() {
        assert_eq!(
            migration_tls_log_fields(
                MIGRATION_TLS_HANDSHAKE_FAILED,
                "TLS handshake failed (role=source stage=tls_handshake peer=tcp:127.0.0.1:49152 classification=unknown_ca); SECRET-MATERIAL"
            ),
            Some(("tls_handshake", "unknown_ca"))
        );
        assert_eq!(
            migration_tls_log_fields(MIGRATION_TLS_MATERIAL_INVALID, "malformed tls_dir"),
            Some(("tls_config", "malformed_material"))
        );
        assert_eq!(
            migration_tls_log_fields(MIGRATION_TLS_UNSUPPORTED, "http scheme"),
            Some(("tls_config", "unsupported"))
        );
        assert_eq!(
            migration_tls_log_fields(MIGRATION_TLS_TRUST_MISMATCH, "ca mismatch"),
            Some(("tls_config", "trust_mismatch"))
        );
        assert_eq!(
            migration_tls_log_fields(MIGRATION_TLS_HANDSHAKE_FAILED, "classification=__secret__"),
            Some(("tls_handshake", "unclassified"))
        );
        assert_eq!(migration_tls_log_fields("MIGRATION_OTHER", "x"), None);
    }

    #[test]
    fn read_materialized_rejects_relative_and_traversal_paths() {
        let temp = test_tempdir();
        let root = canonical(temp.path());
        let dir = root.join("source");
        write_snapshot(&dir, MIGRATION_TLS_SOURCE_ROLE);
        let relative = std::path::Path::new("source");
        let err = validate_materialized_tls_dir(relative, MIGRATION_TLS_SOURCE_ROLE).unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
        let traversal = root.join("source/../source");
        let err = validate_materialized_tls_dir(&traversal, MIGRATION_TLS_SOURCE_ROLE).unwrap_err();
        assert_eq!(err.code(), MIGRATION_TLS_MATERIAL_INVALID);
    }
}

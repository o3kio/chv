//! Node-local managed boot artifact store and resolver (contract §9, §14, §16).
//!
//! v1 resolution is node-local only: artifacts and boot-set manifests must
//! already be present under the managed root. There is no multi-node
//! distribution or remote fetch path in this implementation; a node without
//! the exact referenced digest fails closed with a typed precondition.

use cellhv_core_types::{
    BootArtifactMediaType, BootArtifactRef, BootArtifactSetManifest, BootArtifactSetRef, ChvError,
};
use chv_common::Sha256Hasher;
use nix::libc;
use std::ffi::CString;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum single artifact size accepted by the local store (1 GiB).
pub const MAX_BOOT_ARTIFACT_BYTES: u64 = 1024 * 1024 * 1024;
/// Maximum boot-set manifest size accepted by the local store. A manifest is
/// a small fixed-shape JSON document; anything larger is malformed.
pub const MAX_BOOT_SET_MANIFEST_BYTES: u64 = 1024 * 1024;

fn cstring_name(name: &str) -> Result<CString, ChvError> {
    CString::new(name).map_err(|_| ChvError::Internal {
        reason: "boot artifact name contains NUL".to_string(),
    })
}

fn open_root_or_cwd(absolute: bool) -> std::io::Result<File> {
    let base = if absolute { c"/" } else { c"." };
    // SAFETY: `base` is a valid NUL-terminated C string literal and `open`
    // only reads it during this call.
    let fd = unsafe {
        libc::open(
            base.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `open` returned a fresh owned descriptor transferred once.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn open_dir_chain_no_follow(path: &Path, label: &str) -> Result<File, ChvError> {
    if path.as_os_str().is_empty() {
        return Err(precondition(
            "BOOT_ARTIFACT_UNAVAILABLE",
            format!("{label} path is empty"),
        ));
    }
    let mut current = open_root_or_cwd(path.is_absolute()).map_err(|error| {
        precondition(
            "BOOT_ARTIFACT_UNAVAILABLE",
            format!("{label} is unavailable: {error}"),
        )
    })?;
    for component in path.components() {
        match component {
            Component::RootDir | Component::CurDir => continue,
            Component::Normal(part) => {
                let name = part.to_str().ok_or_else(|| {
                    precondition(
                        "BOOT_ARTIFACT_UNAVAILABLE",
                        format!("{label} path is not valid UTF-8"),
                    )
                })?;
                if name.is_empty() || name == "." || name == ".." {
                    return Err(precondition(
                        "BOOT_ARTIFACT_UNAVAILABLE",
                        format!("{label} path contains an invalid component"),
                    ));
                }
                let cname = cstring_name(name)?;
                // SAFETY: `current` is a live directory fd and `cname` is a
                // NUL-terminated string valid for this call.
                let fd = unsafe {
                    libc::openat(
                        current.as_raw_fd(),
                        cname.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                    )
                };
                if fd < 0 {
                    let error = std::io::Error::last_os_error();
                    return Err(precondition(
                        "BOOT_ARTIFACT_UNAVAILABLE",
                        format!("{label} component {name:?} is unavailable: {error}"),
                    ));
                }
                // SAFETY: `openat` returned a fresh owned descriptor.
                current = unsafe { File::from_raw_fd(fd) };
            }
            Component::ParentDir | Component::Prefix(_) => {
                return Err(precondition(
                    "BOOT_ARTIFACT_UNAVAILABLE",
                    format!("{label} path contains a traversal or prefix component"),
                ))
            }
        }
    }
    Ok(current)
}

fn open_or_create_child_dir(parent: RawFd, name: &str, label: &str) -> Result<File, ChvError> {
    let cname = cstring_name(name)?;
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW;
    // SAFETY: `parent` is a live directory fd and `cname` is valid for this call.
    let mut fd = unsafe { libc::openat(parent, cname.as_ptr(), flags) };
    if fd < 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOENT) {
            // SAFETY: `parent` is a live directory fd and `cname` is valid.
            let rc = unsafe { libc::mkdirat(parent, cname.as_ptr(), 0o755) };
            if rc < 0 {
                let mkdir_error = std::io::Error::last_os_error();
                if mkdir_error.raw_os_error() != Some(libc::EEXIST) {
                    return Err(ChvError::Internal {
                        reason: format!(
                            "failed to create managed {label} directory: {mkdir_error}"
                        ),
                    });
                }
            }
            // SAFETY: `parent` is a live directory fd and `cname` is valid.
            fd = unsafe { libc::openat(parent, cname.as_ptr(), flags) };
        }
        if fd < 0 {
            let error = std::io::Error::last_os_error();
            return Err(precondition(
                "BOOT_ARTIFACT_UNAVAILABLE",
                format!("managed {label} is unavailable: {error}"),
            ));
        }
    }
    // SAFETY: `openat` returned a fresh owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn open_or_create_dir_chain_no_follow(path: &Path, label: &str) -> Result<File, ChvError> {
    if path.as_os_str().is_empty() {
        return Err(precondition(
            "BOOT_ARTIFACT_UNAVAILABLE",
            format!("{label} path is empty"),
        ));
    }
    let mut current = open_root_or_cwd(path.is_absolute()).map_err(|error| {
        precondition(
            "BOOT_ARTIFACT_UNAVAILABLE",
            format!("{label} is unavailable: {error}"),
        )
    })?;
    for component in path.components() {
        match component {
            Component::RootDir | Component::CurDir => continue,
            Component::Normal(part) => {
                let name = part.to_str().ok_or_else(|| {
                    precondition(
                        "BOOT_ARTIFACT_UNAVAILABLE",
                        format!("{label} path is not valid UTF-8"),
                    )
                })?;
                if name.is_empty() || name == "." || name == ".." {
                    return Err(precondition(
                        "BOOT_ARTIFACT_UNAVAILABLE",
                        format!("{label} path contains an invalid component"),
                    ));
                }
                current = open_or_create_child_dir(current.as_raw_fd(), name, label)?;
            }
            Component::ParentDir | Component::Prefix(_) => {
                return Err(precondition(
                    "BOOT_ARTIFACT_UNAVAILABLE",
                    format!("{label} path contains a traversal or prefix component"),
                ))
            }
        }
    }
    Ok(current)
}

fn open_regular_optional_at(
    parent: RawFd,
    name: &str,
    max_bytes: u64,
    label: &str,
) -> Result<Option<(File, u64)>, ChvError> {
    let cname = cstring_name(name)?;
    // SAFETY: `parent` is a live directory fd and `cname` is valid for this call.
    let fd = unsafe {
        libc::openat(
            parent,
            cname.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOENT) {
            return Ok(None);
        }
        if error.raw_os_error() == Some(libc::ELOOP) {
            return Err(precondition(
                "BOOT_ARTIFACT_DIGEST_MISMATCH",
                format!("{label} must not be a symlink"),
            ));
        }
        return Err(ChvError::Internal {
            reason: format!("failed to open {label}: {error}"),
        });
    }
    // SAFETY: `openat` returned a fresh owned descriptor.
    let file = unsafe { File::from_raw_fd(fd) };
    let metadata = file.metadata().map_err(|error| ChvError::Internal {
        reason: format!("failed to inspect {label}: {error}"),
    })?;
    if !metadata.file_type().is_file() {
        return Err(precondition(
            "BOOT_ARTIFACT_DIGEST_MISMATCH",
            format!("{label} must be a regular file"),
        ));
    }
    let len = metadata.len();
    if len > max_bytes {
        return Err(precondition(
            "BOOT_ARTIFACT_UNAVAILABLE",
            format!("{label} exceeds the bounded size limit"),
        ));
    }
    Ok(Some((file, len)))
}

fn open_regular_at(
    parent: RawFd,
    name: &str,
    max_bytes: u64,
    missing_code: &str,
    label: &str,
) -> Result<(File, u64), ChvError> {
    match open_regular_optional_at(parent, name, max_bytes, label)? {
        Some(found) => Ok(found),
        None => Err(precondition(
            missing_code,
            format!("{label} is not present in the local store"),
        )),
    }
}

fn precondition(code: &str, reason: impl Into<String>) -> ChvError {
    ChvError::Precondition {
        code: code.to_string(),
        reason: reason.into(),
    }
}

/// Execution architecture token for the current host.
pub fn current_boot_architecture() -> &'static str {
    std::env::consts::ARCH
}

/// Shared derivation of the node-local managed boot artifact root from the
/// agent runtime directory. Control plane preparation, agent restart recovery,
/// and the runtime resolver must all agree on this location.
pub fn boot_artifact_root_for_runtime_dir(runtime_dir: &Path) -> PathBuf {
    runtime_dir
        .parent()
        .map(|parent| parent.join("boot-artifacts"))
        .unwrap_or_else(|| runtime_dir.join("boot-artifacts"))
}

/// Derive a managed boot artifact store from an agent runtime directory.
pub fn boot_artifact_store_for_runtime_dir(runtime_dir: &Path) -> BootArtifactStore {
    BootArtifactStore::new(boot_artifact_root_for_runtime_dir(runtime_dir))
}

/// Resolved direct-kernel boot set (runtime-only local managed paths).
#[derive(Debug, Clone)]
pub struct ResolvedBootSet {
    pub reference: BootArtifactSetRef,
    pub manifest: BootArtifactSetManifest,
    pub kernel_path: PathBuf,
    pub initramfs_path: Option<PathBuf>,
}

/// Content-addressed boot artifact store rooted at a deployment-configured
/// managed directory (default `/var/lib/chv/boot-artifacts`).
#[derive(Debug, Clone)]
pub struct BootArtifactStore {
    root: PathBuf,
}

struct StoreLayout {
    objects: File,
    sets: File,
    tmp: File,
}

impl BootArtifactStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn objects_dir(&self) -> PathBuf {
        self.root.join("objects").join("sha256")
    }

    fn ensure_layout(&self) -> Result<StoreLayout, ChvError> {
        let root =
            open_or_create_dir_chain_no_follow(&self.root, "managed boot artifact store root")?;
        let objects = open_or_create_child_dir(root.as_raw_fd(), "objects", "objects")?;
        let objects = open_or_create_child_dir(objects.as_raw_fd(), "sha256", "objects/sha256")?;
        let sets = open_or_create_child_dir(root.as_raw_fd(), "sets", "sets")?;
        let sets = open_or_create_child_dir(sets.as_raw_fd(), "sha256", "sets/sha256")?;
        let tmp = open_or_create_child_dir(root.as_raw_fd(), "tmp", "tmp")?;
        Ok(StoreLayout { objects, sets, tmp })
    }

    fn digest_hex(digest: &str) -> Result<&str, ChvError> {
        cellhv_core_types::validate_sha256_digest("boot_artifact.digest", digest)?;
        digest
            .strip_prefix("sha256:")
            .ok_or_else(|| ChvError::InvalidArgument {
                field: "boot_artifact.digest".to_string(),
                reason: "must use sha256:<64 lowercase hex>".to_string(),
            })
    }

    fn object_path(&self, digest: &str) -> Result<PathBuf, ChvError> {
        Ok(self.objects_dir().join(Self::digest_hex(digest)?))
    }

    fn create_temp(layout: &StoreLayout, prefix: &str) -> Result<(File, String), ChvError> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let pid = std::process::id();
        // Unique enough per process; O_EXCL creation retries on collision.
        for attempt in 0..100u32 {
            let name = format!("{prefix}.{pid}.{nanos}.{attempt}.tmp");
            let cname = cstring_name(&name)?;
            // SAFETY: `layout.tmp` is a live directory fd and `cname` is a
            // valid NUL-terminated name for this call.
            let fd = unsafe {
                libc::openat(
                    layout.tmp.as_raw_fd(),
                    cname.as_ptr(),
                    libc::O_WRONLY
                        | libc::O_CREAT
                        | libc::O_EXCL
                        | libc::O_NOFOLLOW
                        | libc::O_CLOEXEC,
                    0o600,
                )
            };
            if fd >= 0 {
                // SAFETY: `openat` returned a fresh owned descriptor.
                return Ok((unsafe { File::from_raw_fd(fd) }, name));
            }
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EEXIST) {
                continue;
            }
            return Err(ChvError::Internal {
                reason: format!("failed to create temporary boot artifact: {error}"),
            });
        }
        Err(ChvError::Internal {
            reason: "failed to allocate unique temporary boot artifact file".to_string(),
        })
    }

    fn discard_temp(layout: &StoreLayout, name: &str) {
        if let Ok(cname) = CString::new(name) {
            // SAFETY: `layout.tmp` is a live directory fd and `cname` is valid.
            let _ = unsafe { libc::unlinkat(layout.tmp.as_raw_fd(), cname.as_ptr(), 0) };
        }
    }

    fn fsync_dir_fd(fd: RawFd, label: &str) -> Result<(), ChvError> {
        // SAFETY: `fd` is a live directory descriptor for the duration of the call.
        let rc = unsafe { libc::fsync(fd) };
        if rc < 0 {
            return Err(ChvError::Internal {
                reason: format!(
                    "failed to make {label} directory entry durable: {}",
                    std::io::Error::last_os_error()
                ),
            });
        }
        Ok(())
    }

    fn publish_temp(
        layout: &StoreLayout,
        dest_dir: RawFd,
        temp_name: &str,
        final_name: &str,
        label: &str,
    ) -> Result<(), ChvError> {
        let temp_c = cstring_name(temp_name)?;
        let final_c = cstring_name(final_name)?;
        // SAFETY: both directory fds are live for the duration of the call and
        // both names are valid NUL-terminated strings. linkat does not follow
        // a destination symlink and fails EEXIST instead of replacing it.
        let rc = unsafe {
            libc::linkat(
                layout.tmp.as_raw_fd(),
                temp_c.as_ptr(),
                dest_dir,
                final_c.as_ptr(),
                0,
            )
        };
        let link_result = if rc == 0 {
            Ok(())
        } else {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EEXIST) {
                // Another writer published the content-addressed name first;
                // the caller verifies the existing object before accepting it.
                Ok(())
            } else {
                Err(ChvError::Internal {
                    reason: format!("failed to publish {label} atomically: {error}"),
                })
            }
        };
        // Always remove the temporary link, then make the destination entry and
        // temporary removal durable before reporting success. Callers commit
        // control-plane metadata referencing this name immediately after return.
        let dest_sync = if link_result.is_ok() {
            Self::fsync_dir_fd(dest_dir, &format!("managed {label}"))
        } else {
            Ok(())
        };
        let unlink_result = cstring_name(temp_name).and_then(|cname| {
            // SAFETY: `layout.tmp` is a live directory fd and `cname` is valid.
            let rc = unsafe { libc::unlinkat(layout.tmp.as_raw_fd(), cname.as_ptr(), 0) };
            if rc < 0 {
                Err(ChvError::Internal {
                    reason: format!(
                        "failed to remove temporary {label}: {}",
                        std::io::Error::last_os_error()
                    ),
                })
            } else {
                Ok(())
            }
        });
        let tmp_sync = if unlink_result.is_ok() {
            Self::fsync_dir_fd(layout.tmp.as_raw_fd(), "managed boot artifact tmp")
        } else {
            Ok(())
        };
        link_result?;
        dest_sync?;
        unlink_result?;
        tmp_sync?;
        Ok(())
    }

    fn verify_open_file(
        file: File,
        len: u64,
        expected_size: Option<u64>,
        expected_digest: &str,
        max_bytes: u64,
        label: &str,
    ) -> Result<u64, ChvError> {
        if let Some(expected) = expected_size {
            if len != expected {
                return Err(precondition(
                    "BOOT_ARTIFACT_DIGEST_MISMATCH",
                    format!("{label} size does not match the declared size"),
                ));
            }
        }
        if len > max_bytes {
            return Err(precondition(
                "BOOT_ARTIFACT_UNAVAILABLE",
                format!("{label} exceeds the bounded size limit"),
            ));
        }
        let mut hasher = Sha256Hasher::new();
        let mut limited = file.take(max_bytes.saturating_add(1));
        let mut buf = [0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            let read = limited.read(&mut buf).map_err(|error| ChvError::Internal {
                reason: format!("failed to hash {label}: {error}"),
            })?;
            if read == 0 {
                break;
            }
            total = total.saturating_add(read as u64);
            if total > max_bytes {
                return Err(precondition(
                    "BOOT_ARTIFACT_UNAVAILABLE",
                    format!("{label} exceeds the bounded size limit while being read"),
                ));
            }
            hasher.update(&buf[..read]);
        }
        if let Some(expected) = expected_size {
            if total != expected {
                return Err(precondition(
                    "BOOT_ARTIFACT_DIGEST_MISMATCH",
                    format!("{label} size changed while being verified"),
                ));
            }
        }
        let actual = format!("sha256:{}", hasher.finalize_hex());
        if actual != expected_digest {
            return Err(precondition(
                "BOOT_ARTIFACT_DIGEST_MISMATCH",
                format!("{label} bytes do not match the referenced digest"),
            ));
        }
        Ok(total)
    }

    fn verify_store_file(
        dir: &File,
        name: &str,
        expected_size: Option<u64>,
        expected_digest: &str,
        max_bytes: u64,
        missing_code: &str,
        label: &str,
    ) -> Result<u64, ChvError> {
        let (file, len) = open_regular_at(dir.as_raw_fd(), name, max_bytes, missing_code, label)?;
        Self::verify_open_file(file, len, expected_size, expected_digest, max_bytes, label)
    }

    /// Register a node-configured raw firmware file into the managed store.
    ///
    /// The configured host path is consumed here as input only; the durable
    /// identity returned is the SHA-256 content reference under the managed
    /// root. The source file is never modified.
    pub fn register_firmware_file(&self, path: &Path) -> Result<BootArtifactRef, ChvError> {
        self.register_artifact_file(
            path,
            BootArtifactMediaType::Firmware,
            current_boot_architecture(),
        )
    }

    /// Stream a regular file into the managed content-addressed store without
    /// buffering the whole artifact in memory. Size, digest, and symlink
    /// checks are applied to the same opened source descriptor.
    pub fn register_artifact_file(
        &self,
        path: &Path,
        media_type: BootArtifactMediaType,
        architecture: &str,
    ) -> Result<BootArtifactRef, ChvError> {
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                precondition(
                    "BOOT_ARTIFACT_UNAVAILABLE",
                    "boot artifact source path has no valid file name",
                )
            })?;
        let parent_dir = open_dir_chain_no_follow(parent, "boot artifact source directory")?;
        let (mut source, len) = open_regular_at(
            parent_dir.as_raw_fd(),
            file_name,
            MAX_BOOT_ARTIFACT_BYTES,
            "BOOT_ARTIFACT_UNAVAILABLE",
            "boot artifact source",
        )?;
        if len == 0 {
            return Err(precondition(
                "BOOT_ARTIFACT_UNAVAILABLE",
                "boot artifact is empty",
            ));
        }
        let layout = self.ensure_layout()?;
        let (mut temp, temp_name) = Self::create_temp(&layout, "artifact")?;
        let mut hasher = Sha256Hasher::new();
        let mut total = 0u64;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let read = match source.read(&mut buf) {
                Ok(read) => read,
                Err(error) => {
                    Self::discard_temp(&layout, &temp_name);
                    return Err(precondition(
                        "BOOT_ARTIFACT_UNAVAILABLE",
                        format!("boot artifact source is unreadable: {error}"),
                    ));
                }
            };
            if read == 0 {
                break;
            }
            total = total.saturating_add(read as u64);
            if total > len || total > MAX_BOOT_ARTIFACT_BYTES {
                Self::discard_temp(&layout, &temp_name);
                return Err(precondition(
                    "BOOT_ARTIFACT_DIGEST_MISMATCH",
                    "boot artifact source changed while being read",
                ));
            }
            if let Err(error) = temp.write_all(&buf[..read]) {
                Self::discard_temp(&layout, &temp_name);
                return Err(ChvError::Internal {
                    reason: format!("failed to write temporary boot artifact: {error}"),
                });
            }
            hasher.update(&buf[..read]);
        }
        if total != len {
            Self::discard_temp(&layout, &temp_name);
            return Err(precondition(
                "BOOT_ARTIFACT_DIGEST_MISMATCH",
                "boot artifact source changed while being read",
            ));
        }
        let artifact = BootArtifactRef {
            digest: format!("sha256:{}", hasher.finalize_hex()),
            size_bytes: total,
            media_type,
            architecture: architecture.to_string(),
        };
        if let Err(error) = artifact.validate("boot_artifact", media_type) {
            Self::discard_temp(&layout, &temp_name);
            return Err(error);
        }
        if let Err(error) = temp.sync_all() {
            Self::discard_temp(&layout, &temp_name);
            return Err(ChvError::Internal {
                reason: format!("failed to flush temporary boot artifact: {error}"),
            });
        }
        drop(temp);
        let digest_hex = match Self::digest_hex(&artifact.digest) {
            Ok(value) => value,
            Err(error) => {
                Self::discard_temp(&layout, &temp_name);
                return Err(error);
            }
        };
        Self::publish_temp(
            &layout,
            layout.objects.as_raw_fd(),
            &temp_name,
            digest_hex,
            "boot artifact",
        )?;
        Self::verify_store_file(
            &layout.objects,
            digest_hex,
            Some(artifact.size_bytes),
            &artifact.digest,
            MAX_BOOT_ARTIFACT_BYTES,
            "BOOT_ARTIFACT_UNAVAILABLE",
            "boot artifact",
        )?;
        Ok(artifact)
    }

    /// Materialize raw artifact bytes under the managed object path, verifying
    /// declared size and digest before atomic publication.
    pub fn register_artifact_bytes(
        &self,
        artifact: &BootArtifactRef,
        bytes: &[u8],
    ) -> Result<PathBuf, ChvError> {
        artifact.validate("boot_artifact", artifact.media_type)?;
        if bytes.len() as u64 > MAX_BOOT_ARTIFACT_BYTES {
            return Err(precondition(
                "BOOT_ARTIFACT_UNAVAILABLE",
                "boot artifact exceeds the bounded artifact size limit",
            ));
        }
        if bytes.len() as u64 != artifact.size_bytes {
            return Err(precondition(
                "BOOT_ARTIFACT_DIGEST_MISMATCH",
                "boot artifact bytes do not match the declared size",
            ));
        }
        let actual = format!("sha256:{}", chv_common::sha256_hex_bytes(bytes));
        if actual != artifact.digest {
            return Err(precondition(
                "BOOT_ARTIFACT_DIGEST_MISMATCH",
                "boot artifact bytes do not match the referenced digest",
            ));
        }
        let layout = self.ensure_layout()?;
        let digest_hex = Self::digest_hex(&artifact.digest)?;
        if let Some((file, len)) = open_regular_optional_at(
            layout.objects.as_raw_fd(),
            digest_hex,
            MAX_BOOT_ARTIFACT_BYTES,
            "boot artifact",
        )? {
            Self::verify_open_file(
                file,
                len,
                Some(artifact.size_bytes),
                &artifact.digest,
                MAX_BOOT_ARTIFACT_BYTES,
                "boot artifact",
            )?;
            return self.object_path(&artifact.digest);
        }
        let (mut temp, temp_name) = Self::create_temp(&layout, "artifact")?;
        if let Err(error) = temp.write_all(bytes) {
            Self::discard_temp(&layout, &temp_name);
            return Err(ChvError::Internal {
                reason: format!("failed to write temporary boot artifact: {error}"),
            });
        }
        if let Err(error) = temp.sync_all() {
            Self::discard_temp(&layout, &temp_name);
            return Err(ChvError::Internal {
                reason: format!("failed to flush temporary boot artifact: {error}"),
            });
        }
        drop(temp);
        Self::publish_temp(
            &layout,
            layout.objects.as_raw_fd(),
            &temp_name,
            digest_hex,
            "boot artifact",
        )?;
        Self::verify_store_file(
            &layout.objects,
            digest_hex,
            Some(artifact.size_bytes),
            &artifact.digest,
            MAX_BOOT_ARTIFACT_BYTES,
            "BOOT_ARTIFACT_UNAVAILABLE",
            "boot artifact",
        )?;
        self.object_path(&artifact.digest)
    }

    /// Register a canonical boot-set manifest, content-addressed by its digest.
    pub fn register_manifest(
        &self,
        manifest: &BootArtifactSetManifest,
    ) -> Result<BootArtifactSetRef, ChvError> {
        let reference = manifest.reference()?;
        let bytes = manifest.canonical_bytes()?;
        if bytes.len() as u64 > MAX_BOOT_SET_MANIFEST_BYTES {
            return Err(precondition(
                "BOOT_ARTIFACT_UNAVAILABLE",
                "boot-set manifest exceeds the bounded manifest size limit",
            ));
        }
        let layout = self.ensure_layout()?;
        let digest_hex = Self::digest_hex(&reference.digest)?;
        let name = format!("{digest_hex}.json");
        if let Some((file, len)) = open_regular_optional_at(
            layout.sets.as_raw_fd(),
            &name,
            MAX_BOOT_SET_MANIFEST_BYTES,
            "boot-set manifest",
        )? {
            Self::verify_open_file(
                file,
                len,
                None,
                &reference.digest,
                MAX_BOOT_SET_MANIFEST_BYTES,
                "boot-set manifest",
            )?;
            return Ok(reference);
        }
        let (mut temp, temp_name) = Self::create_temp(&layout, "set")?;
        if let Err(error) = temp.write_all(&bytes) {
            Self::discard_temp(&layout, &temp_name);
            return Err(ChvError::Internal {
                reason: format!("failed to write temporary boot-set manifest: {error}"),
            });
        }
        if let Err(error) = temp.sync_all() {
            Self::discard_temp(&layout, &temp_name);
            return Err(ChvError::Internal {
                reason: format!("failed to flush temporary boot-set manifest: {error}"),
            });
        }
        drop(temp);
        Self::publish_temp(
            &layout,
            layout.sets.as_raw_fd(),
            &temp_name,
            &name,
            "boot-set manifest",
        )?;
        Self::verify_store_file(
            &layout.sets,
            &name,
            None,
            &reference.digest,
            MAX_BOOT_SET_MANIFEST_BYTES,
            "BOOT_ARTIFACT_SET_MISSING",
            "boot-set manifest",
        )?;
        Ok(reference)
    }

    /// Resolve and verify one artifact by exact digest and declared metadata.
    pub fn resolve_artifact(
        &self,
        artifact: &BootArtifactRef,
        expected_media_type: BootArtifactMediaType,
        expected_architecture: &str,
    ) -> Result<PathBuf, ChvError> {
        artifact.validate("boot_artifact", expected_media_type)?;
        if artifact.architecture != expected_architecture {
            return Err(precondition(
                "BOOT_ARCHITECTURE_MISMATCH",
                format!(
                    "boot artifact architecture '{}' differs from execution architecture '{}'",
                    artifact.architecture, expected_architecture
                ),
            ));
        }
        let layout = self.ensure_layout()?;
        let digest_hex = Self::digest_hex(&artifact.digest)?;
        Self::verify_store_file(
            &layout.objects,
            digest_hex,
            Some(artifact.size_bytes),
            &artifact.digest,
            MAX_BOOT_ARTIFACT_BYTES,
            "BOOT_ARTIFACT_UNAVAILABLE",
            "boot artifact",
        )?;
        self.object_path(&artifact.digest)
    }

    pub fn resolve_firmware(&self, firmware: &BootArtifactRef) -> Result<PathBuf, ChvError> {
        self.resolve_artifact(
            firmware,
            BootArtifactMediaType::Firmware,
            current_boot_architecture(),
        )
    }

    /// Resolve a direct-kernel boot set atomically from one manifest.
    ///
    /// Both kernel and optional initramfs come from the same manifest and are
    /// individually size- and digest-verified before any path is returned.
    pub fn resolve_boot_set(&self, set: &BootArtifactSetRef) -> Result<ResolvedBootSet, ChvError> {
        self.resolve_boot_set_for_architecture(set, current_boot_architecture())
    }

    pub fn resolve_boot_set_for_architecture(
        &self,
        set: &BootArtifactSetRef,
        expected_architecture: &str,
    ) -> Result<ResolvedBootSet, ChvError> {
        set.validate()?;
        let layout = self.ensure_layout()?;
        let (mut file, len) = open_regular_at(
            layout.sets.as_raw_fd(),
            &format!("{}.json", Self::digest_hex(&set.digest)?),
            MAX_BOOT_SET_MANIFEST_BYTES,
            "BOOT_ARTIFACT_SET_MISSING",
            "boot-set manifest",
        )?;
        file.seek(SeekFrom::Start(0))
            .map_err(|error| ChvError::Internal {
                reason: format!("failed to read boot-set manifest: {error}"),
            })?;
        let mut bytes = Vec::with_capacity(len as usize);
        (&file)
            .take(MAX_BOOT_SET_MANIFEST_BYTES.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|error| ChvError::Internal {
                reason: format!("failed to read boot-set manifest: {error}"),
            })?;
        if bytes.len() as u64 > MAX_BOOT_SET_MANIFEST_BYTES {
            return Err(precondition(
                "BOOT_ARTIFACT_UNAVAILABLE",
                "boot-set manifest exceeds the bounded manifest size limit",
            ));
        }
        let actual = format!("sha256:{}", chv_common::sha256_hex_bytes(&bytes));
        if actual != set.digest {
            return Err(precondition(
                "BOOT_ARTIFACT_DIGEST_MISMATCH",
                "stored boot-set manifest does not match the referenced digest",
            ));
        }
        let manifest: BootArtifactSetManifest =
            serde_json::from_slice(&bytes).map_err(|error| {
                precondition(
                    "BOOT_ARTIFACT_DIGEST_MISMATCH",
                    format!("stored boot-set manifest is malformed: {error}"),
                )
            })?;
        manifest.validate()?;
        manifest.verify_reference(set)?;
        if manifest.architecture != expected_architecture {
            return Err(precondition(
                "BOOT_ARCHITECTURE_MISMATCH",
                format!(
                    "boot set architecture '{}' differs from execution architecture '{}'",
                    manifest.architecture, expected_architecture
                ),
            ));
        }
        let kernel_path = self.resolve_artifact(
            &manifest.kernel,
            BootArtifactMediaType::Kernel,
            expected_architecture,
        )?;
        let initramfs_path = match &manifest.initramfs {
            Some(initramfs) => Some(self.resolve_artifact(
                initramfs,
                BootArtifactMediaType::Initramfs,
                expected_architecture,
            )?),
            None => None,
        };
        Ok(ResolvedBootSet {
            reference: set.clone(),
            manifest,
            kernel_path,
            initramfs_path,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "chv-boot-artifacts-test-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn artifact(media: BootArtifactMediaType, bytes: &[u8]) -> (BootArtifactRef, &[u8]) {
        let digest = format!("sha256:{}", chv_common::sha256_hex_bytes(bytes));
        (
            BootArtifactRef {
                digest,
                size_bytes: bytes.len() as u64,
                media_type: media,
                architecture: current_boot_architecture().to_string(),
            },
            bytes,
        )
    }

    fn manifest(
        kernel: BootArtifactRef,
        initramfs: Option<BootArtifactRef>,
    ) -> BootArtifactSetManifest {
        BootArtifactSetManifest {
            version: 1,
            architecture: current_boot_architecture().to_string(),
            kernel_release: "6.8.0-test".to_string(),
            source_image_digest: format!("sha256:{}", "1".repeat(64)),
            kernel,
            initramfs,
        }
    }

    #[test]
    fn first_materialization_cache_hit_and_restart() {
        let dir = TestDir::new();
        let store = BootArtifactStore::new(dir.path());
        let (kref, bytes) = artifact(BootArtifactMediaType::Kernel, b"kernel-bytes");
        let path = store.register_artifact_bytes(&kref, bytes).unwrap();
        assert!(path.is_file());
        // cache hit returns same path and verifies existing bytes
        assert_eq!(store.register_artifact_bytes(&kref, bytes).unwrap(), path);
        // restart with existing valid artifact
        let restarted = BootArtifactStore::new(dir.path());
        assert_eq!(
            restarted
                .resolve_artifact(
                    &kref,
                    BootArtifactMediaType::Kernel,
                    current_boot_architecture()
                )
                .unwrap(),
            path
        );
    }

    #[test]
    fn concurrent_same_digest_materialization() {
        let dir = TestDir::new();
        let store = BootArtifactStore::new(dir.path());
        let (kref, bytes) = artifact(BootArtifactMediaType::Kernel, b"concurrent-kernel");
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let store = store.clone();
                let kref = kref.clone();
                std::thread::spawn(move || store.register_artifact_bytes(&kref, bytes))
            })
            .collect();
        let paths: Vec<_> = handles
            .into_iter()
            .map(|h| h.join().unwrap().unwrap())
            .collect();
        assert!(paths.iter().all(|p| p == &paths[0]));
    }

    #[test]
    fn corrupt_size_mismatch_and_invalid_cache_fail_closed() {
        let dir = TestDir::new();
        let store = BootArtifactStore::new(dir.path());
        let (kref, bytes) = artifact(BootArtifactMediaType::Kernel, b"good-kernel");
        assert!(matches!(
            store.register_artifact_bytes(&kref, b"bad"),
            Err(ChvError::Precondition { code, .. }) if code == "BOOT_ARTIFACT_DIGEST_MISMATCH"
        ));
        let path = store.register_artifact_bytes(&kref, bytes).unwrap();
        std::fs::write(&path, b"corrupted!").unwrap();
        assert!(matches!(
            store.register_artifact_bytes(&kref, bytes),
            Err(ChvError::Precondition { code, .. }) if code == "BOOT_ARTIFACT_DIGEST_MISMATCH"
        ));
        assert!(matches!(
            store.resolve_artifact(&kref, BootArtifactMediaType::Kernel, current_boot_architecture()),
            Err(ChvError::Precondition { code, .. }) if code == "BOOT_ARTIFACT_DIGEST_MISMATCH"
        ));
    }

    #[test]
    fn symlink_escape_rejected() {
        let dir = TestDir::new();
        let outside = TestDir::new();
        let store = BootArtifactStore::new(dir.path());
        store.ensure_layout().unwrap();
        let (kref, bytes) = artifact(BootArtifactMediaType::Kernel, b"escaped");
        let outside_file = outside.path().join("outside");
        std::fs::write(&outside_file, bytes).unwrap();
        let final_path = store.object_path(&kref.digest).unwrap();
        std::os::unix::fs::symlink(&outside_file, &final_path).unwrap();
        assert!(store.register_artifact_bytes(&kref, bytes).is_err());
        assert!(store
            .resolve_artifact(
                &kref,
                BootArtifactMediaType::Kernel,
                current_boot_architecture()
            )
            .is_err());
    }

    #[test]
    fn resolve_boot_set_requires_same_verified_pair() {
        let dir = TestDir::new();
        let store = BootArtifactStore::new(dir.path());
        let (kref, kbytes) = artifact(BootArtifactMediaType::Kernel, b"pair-kernel");
        let (iref, ibytes) = artifact(BootArtifactMediaType::Initramfs, b"pair-initramfs");
        let set = manifest(kref, Some(iref));
        let set_ref = store.register_manifest(&set).unwrap();
        // Kernel present, initramfs missing -> fail, never return kernel only.
        store.register_artifact_bytes(&set.kernel, kbytes).unwrap();
        assert!(matches!(
            store.resolve_boot_set(&set_ref),
            Err(ChvError::Precondition { code, .. }) if code == "BOOT_ARTIFACT_UNAVAILABLE"
        ));
        let initramfs = set.initramfs.clone().unwrap();
        store.register_artifact_bytes(&initramfs, ibytes).unwrap();
        let resolved = store.resolve_boot_set(&set_ref).unwrap();
        assert_eq!(resolved.manifest, set);
        assert!(resolved.initramfs_path.is_some());
    }

    #[test]
    fn missing_set_and_architecture_mismatch_are_typed() {
        let dir = TestDir::new();
        let store = BootArtifactStore::new(dir.path());
        let missing = BootArtifactSetRef::new(format!("sha256:{}", "2".repeat(64))).unwrap();
        assert!(matches!(
            store.resolve_boot_set(&missing),
            Err(ChvError::Precondition { code, .. }) if code == "BOOT_ARTIFACT_SET_MISSING"
        ));
        let (kref, kbytes) = artifact(BootArtifactMediaType::Kernel, b"arch-kernel");
        store.register_artifact_bytes(&kref, kbytes).unwrap();
        assert!(matches!(
            store.resolve_artifact(&kref, BootArtifactMediaType::Kernel, "different-arch"),
            Err(ChvError::Precondition { code, .. }) if code == "BOOT_ARCHITECTURE_MISMATCH"
        ));
    }

    #[test]
    fn ensure_layout_rejects_symlinked_store_directories() {
        let dir = TestDir::new();
        let outside = TestDir::new();
        let store = BootArtifactStore::new(dir.path());
        std::os::unix::fs::symlink(outside.path(), dir.path().join("objects")).unwrap();
        assert!(matches!(
            store.ensure_layout(),
            Err(ChvError::Precondition { code, .. }) if code == "BOOT_ARTIFACT_UNAVAILABLE"
        ));

        let nested = TestDir::new();
        std::fs::create_dir_all(nested.path().join("objects")).unwrap();
        std::os::unix::fs::symlink(outside.path(), nested.path().join("objects/sha256")).unwrap();
        let nested_store = BootArtifactStore::new(nested.path());
        assert!(matches!(
            nested_store.ensure_layout(),
            Err(ChvError::Precondition { code, .. }) if code == "BOOT_ARTIFACT_UNAVAILABLE"
        ));
    }

    #[test]
    fn symlinked_missing_tampered_and_oversized_manifests_are_rejected() {
        let dir = TestDir::new();
        let outside = TestDir::new();
        let store = BootArtifactStore::new(dir.path());
        let (kref, _) = artifact(BootArtifactMediaType::Kernel, b"manifest-kernel");
        let set = manifest(kref, None);
        let set_ref = store.register_manifest(&set).unwrap();

        // Tampered manifest bytes fail digest verification.
        let manifest_path = dir.path().join("sets/sha256").join(format!(
            "{}.json",
            set_ref.digest.strip_prefix("sha256:").unwrap()
        ));
        std::fs::write(&manifest_path, b"tampered-manifest").unwrap();
        assert!(matches!(
            store.resolve_boot_set(&set_ref),
            Err(ChvError::Precondition { code, .. }) if code == "BOOT_ARTIFACT_DIGEST_MISMATCH"
        ));

        // A symlink in place of the manifest is rejected without following it.
        std::fs::remove_file(&manifest_path).unwrap();
        let outside_manifest = outside.path().join("outside.json");
        std::fs::write(&outside_manifest, set.canonical_bytes().unwrap()).unwrap();
        std::os::unix::fs::symlink(&outside_manifest, &manifest_path).unwrap();
        assert!(matches!(
            store.resolve_boot_set(&set_ref),
            Err(ChvError::Precondition { code, .. }) if code == "BOOT_ARTIFACT_DIGEST_MISMATCH"
        ));

        // Missing manifest is typed separately from integrity failure.
        std::fs::remove_file(&manifest_path).unwrap();
        assert!(matches!(
            store.resolve_boot_set(&set_ref),
            Err(ChvError::Precondition { code, .. }) if code == "BOOT_ARTIFACT_SET_MISSING"
        ));

        // Oversized manifests are refused before parsing.
        store.ensure_layout().unwrap();
        let oversized_digest = format!("sha256:{}", chv_common::sha256_hex_bytes(b"x"));
        let oversized_path = dir
            .path()
            .join("sets/sha256")
            .join(format!("{}.json", chv_common::sha256_hex_bytes(b"x")));
        let file = std::fs::File::create(&oversized_path).unwrap();
        file.set_len(MAX_BOOT_SET_MANIFEST_BYTES + 1).unwrap();
        drop(file);
        let oversized_ref = BootArtifactSetRef::new(oversized_digest).unwrap();
        assert!(matches!(
            store.resolve_boot_set(&oversized_ref),
            Err(ChvError::Precondition { code, .. }) if code == "BOOT_ARTIFACT_UNAVAILABLE"
        ));
    }

    #[test]
    fn register_artifact_file_streams_and_rejects_bad_sources() {
        let dir = TestDir::new();
        let store = BootArtifactStore::new(dir.path());
        let source_dir = TestDir::new();
        let source = source_dir.path().join("kernel.bin");
        let bytes = b"streamed-kernel-bytes";
        std::fs::write(&source, bytes).unwrap();
        let artifact = store
            .register_artifact_file(
                &source,
                BootArtifactMediaType::Kernel,
                current_boot_architecture(),
            )
            .unwrap();
        assert_eq!(artifact.size_bytes, bytes.len() as u64);
        assert_eq!(
            artifact.digest,
            format!("sha256:{}", chv_common::sha256_hex_bytes(bytes))
        );
        let resolved = store
            .resolve_artifact(
                &artifact,
                BootArtifactMediaType::Kernel,
                current_boot_architecture(),
            )
            .unwrap();
        assert_eq!(std::fs::read(&resolved).unwrap(), bytes);

        // Re-registering the same source is a verified idempotent hit.
        assert_eq!(
            store
                .register_artifact_file(
                    &source,
                    BootArtifactMediaType::Kernel,
                    current_boot_architecture(),
                )
                .unwrap(),
            artifact
        );

        // Empty source refused.
        let empty = source_dir.path().join("empty.bin");
        std::fs::write(&empty, b"").unwrap();
        assert!(matches!(
            store.register_artifact_file(
                &empty,
                BootArtifactMediaType::Kernel,
                current_boot_architecture(),
            ),
            Err(ChvError::Precondition { code, .. }) if code == "BOOT_ARTIFACT_UNAVAILABLE"
        ));

        // Symlinked source refused.
        let link = source_dir.path().join("link.bin");
        std::os::unix::fs::symlink(&source, &link).unwrap();
        assert!(store
            .register_artifact_file(
                &link,
                BootArtifactMediaType::Kernel,
                current_boot_architecture(),
            )
            .is_err());
    }

    #[test]
    fn register_firmware_file_round_trips_and_resolve_arch_checks_set() {
        let dir = TestDir::new();
        let store = BootArtifactStore::new(dir.path());
        let source_dir = TestDir::new();
        let firmware = source_dir.path().join("firmware.fd");
        let fw_bytes = b"firmware-bytes";
        std::fs::write(&firmware, fw_bytes).unwrap();
        let fw_ref = store.register_firmware_file(&firmware).unwrap();
        assert_eq!(fw_ref.media_type, BootArtifactMediaType::Firmware);
        assert_eq!(fw_ref.size_bytes, fw_bytes.len() as u64);
        let fw_path = store.resolve_firmware(&fw_ref).unwrap();
        assert_eq!(std::fs::read(fw_path).unwrap(), fw_bytes);

        let (kref, kbytes) = artifact(BootArtifactMediaType::Kernel, b"set-kernel");
        let (iref, ibytes) = artifact(BootArtifactMediaType::Initramfs, b"set-initramfs");
        let set = manifest(kref, Some(iref));
        let set_ref = store.register_manifest(&set).unwrap();
        // Manifest registration is content-addressed and idempotent.
        assert_eq!(store.register_manifest(&set).unwrap(), set_ref);
        store.register_artifact_bytes(&set.kernel, kbytes).unwrap();
        let initramfs = set.initramfs.clone().unwrap();
        store.register_artifact_bytes(&initramfs, ibytes).unwrap();
        assert!(matches!(
            store.resolve_boot_set_for_architecture(&set_ref, "other-arch"),
            Err(ChvError::Precondition { code, .. }) if code == "BOOT_ARCHITECTURE_MISMATCH"
        ));
        let resolved = store
            .resolve_boot_set_for_architecture(&set_ref, current_boot_architecture())
            .unwrap();
        assert_eq!(resolved.manifest, set);
    }

    #[test]
    fn oversized_stored_object_is_rejected_before_hashing() {
        let dir = TestDir::new();
        let store = BootArtifactStore::new(dir.path());
        store.ensure_layout().unwrap();
        let digest = format!("sha256:{}", chv_common::sha256_hex_bytes(b"sparse"));
        let path = store.object_path(&digest).unwrap();
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_BOOT_ARTIFACT_BYTES + 1).unwrap();
        drop(file);
        let artifact = BootArtifactRef {
            digest,
            size_bytes: 1,
            media_type: BootArtifactMediaType::Kernel,
            architecture: current_boot_architecture().to_string(),
        };
        assert!(matches!(
            store.resolve_artifact(
                &artifact,
                BootArtifactMediaType::Kernel,
                current_boot_architecture()
            ),
            Err(ChvError::Precondition { code, .. }) if code == "BOOT_ARTIFACT_UNAVAILABLE"
        ));
    }

    #[test]
    fn verify_open_file_bounds_reads_after_metadata_check() {
        let dir = TestDir::new();
        let path = dir.path().join("growing-object");
        std::fs::write(&path, vec![b'x'; 128]).unwrap();
        let file = File::open(&path).unwrap();
        assert!(matches!(
            BootArtifactStore::verify_open_file(
                file,
                1,
                Some(1),
                &format!("sha256:{}", "0".repeat(64)),
                16,
                "boot artifact",
            ),
            Err(ChvError::Precondition { code, .. }) if code == "BOOT_ARTIFACT_UNAVAILABLE"
        ));
    }

    #[test]
    fn fifo_store_entry_is_rejected_without_blocking() {
        use std::os::unix::ffi::OsStrExt;

        let dir = TestDir::new();
        let store = BootArtifactStore::new(dir.path());
        store.ensure_layout().unwrap();
        let bytes = b"fifo-collision";
        let digest = format!("sha256:{}", chv_common::sha256_hex_bytes(bytes));
        let path = store.object_path(&digest).unwrap();
        let c_path = CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c_path` is a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let artifact = BootArtifactRef {
            digest,
            size_bytes: bytes.len() as u64,
            media_type: BootArtifactMediaType::Kernel,
            architecture: current_boot_architecture().to_string(),
        };
        assert!(matches!(
            store.register_artifact_bytes(&artifact, bytes),
            Err(ChvError::Precondition { code, .. }) if code == "BOOT_ARTIFACT_DIGEST_MISMATCH"
        ));
    }
}

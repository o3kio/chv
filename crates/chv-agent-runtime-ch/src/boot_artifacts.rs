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
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum single artifact size accepted by the local store (1 GiB).
pub const MAX_BOOT_ARTIFACT_BYTES: u64 = 1024 * 1024 * 1024;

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

    fn sets_dir(&self) -> PathBuf {
        self.root.join("sets").join("sha256")
    }

    fn tmp_dir(&self) -> PathBuf {
        self.root.join("tmp")
    }

    fn ensure_layout(&self) -> Result<PathBuf, ChvError> {
        for dir in [
            self.root.clone(),
            self.objects_dir(),
            self.sets_dir(),
            self.tmp_dir(),
        ] {
            std::fs::create_dir_all(&dir).map_err(|error| ChvError::Internal {
                reason: format!("failed to create boot artifact store directory: {error}"),
            })?;
            let meta = std::fs::symlink_metadata(&dir).map_err(|error| ChvError::Internal {
                reason: format!("failed to inspect boot artifact store directory: {error}"),
            })?;
            if !meta.file_type().is_dir() {
                return Err(precondition(
                    "BOOT_ARTIFACT_UNAVAILABLE",
                    "managed boot artifact store path is not a real directory",
                ));
            }
        }
        let canonical = std::fs::canonicalize(&self.root).map_err(|error| ChvError::Internal {
            reason: format!("failed to canonicalize boot artifact store root: {error}"),
        })?;
        // Resolve the subdirectories too, and require each to stay inside root.
        for dir in [self.objects_dir(), self.sets_dir(), self.tmp_dir()] {
            let canonical_dir =
                std::fs::canonicalize(&dir).map_err(|error| ChvError::Internal {
                    reason: format!(
                        "failed to canonicalize boot artifact store directory: {error}"
                    ),
                })?;
            if !canonical_dir.starts_with(&canonical) {
                return Err(precondition(
                    "BOOT_ARTIFACT_UNAVAILABLE",
                    "managed boot artifact store directory escaped the managed root",
                ));
            }
        }
        Ok(canonical)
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

    fn set_path(&self, digest: &str) -> Result<PathBuf, ChvError> {
        Ok(self
            .sets_dir()
            .join(format!("{}.json", Self::digest_hex(digest)?)))
    }

    fn temp_path(&self, prefix: &str) -> Result<PathBuf, ChvError> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let pid = std::process::id();
        // Unique enough per process; O_EXCL creation retries on collision.
        for attempt in 0..100u32 {
            let name = format!("{prefix}.{pid}.{nanos}.{attempt}.tmp");
            let path = self.tmp_dir().join(name);
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(_) => return Ok(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(ChvError::Internal {
                        reason: format!("failed to create temporary boot artifact: {error}"),
                    })
                }
            }
        }
        Err(ChvError::Internal {
            reason: "failed to allocate unique temporary boot artifact file".to_string(),
        })
    }

    fn ensure_not_symlink(path: &Path, canonical_root: &Path) -> Result<(), ChvError> {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return Ok(());
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(precondition(
                "BOOT_ARTIFACT_DIGEST_MISMATCH",
                "managed boot artifact path is a symlink or non-regular file",
            ));
        }
        let canonical = std::fs::canonicalize(path).map_err(|_| {
            precondition(
                "BOOT_ARTIFACT_UNAVAILABLE",
                "managed boot artifact cannot be canonicalized",
            )
        })?;
        if !canonical.starts_with(canonical_root) {
            return Err(precondition(
                "BOOT_ARTIFACT_UNAVAILABLE",
                "managed boot artifact escaped the managed root",
            ));
        }
        Ok(())
    }

    fn verify_file_bytes(
        path: &Path,
        expected_size: Option<u64>,
        expected_digest: &str,
    ) -> Result<u64, ChvError> {
        let had_expected_size = expected_size.is_some();
        let meta = std::fs::symlink_metadata(path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                precondition(
                    "BOOT_ARTIFACT_UNAVAILABLE",
                    "referenced boot artifact is not present in the local store",
                )
            } else {
                ChvError::Internal {
                    reason: format!("failed to inspect boot artifact: {error}"),
                }
            }
        })?;
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(precondition(
                "BOOT_ARTIFACT_DIGEST_MISMATCH",
                "managed boot artifact path is a symlink or non-regular file",
            ));
        }
        if let Some(expected) = expected_size {
            if meta.len() != expected {
                return Err(precondition(
                    "BOOT_ARTIFACT_DIGEST_MISMATCH",
                    if had_expected_size {
                        "boot artifact size does not match the declared size".to_string()
                    } else {
                        "boot artifact size is unexpected".to_string()
                    },
                ));
            }
        }
        let mut file = std::fs::File::open(path).map_err(|error| ChvError::Internal {
            reason: format!("failed to open boot artifact: {error}"),
        })?;
        let mut hasher = Sha256Hasher::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            let read =
                std::io::Read::read(&mut file, &mut buf).map_err(|error| ChvError::Internal {
                    reason: format!("failed to hash boot artifact: {error}"),
                })?;
            if read == 0 {
                break;
            }
            hasher.update(&buf[..read]);
        }
        let actual = format!("sha256:{}", hasher.finalize_hex());
        if actual != expected_digest {
            return Err(precondition(
                "BOOT_ARTIFACT_DIGEST_MISMATCH",
                "boot artifact bytes do not match the referenced digest",
            ));
        }
        if meta.len() > MAX_BOOT_ARTIFACT_BYTES {
            return Err(precondition(
                "BOOT_ARTIFACT_UNAVAILABLE",
                "boot artifact exceeds the bounded artifact size limit",
            ));
        }
        Ok(meta.len())
    }

    fn publish_temp(
        &self,
        temp: &Path,
        final_path: &Path,
        canonical_root: &Path,
    ) -> Result<(), ChvError> {
        if let Err(error) = std::fs::symlink_metadata(final_path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                let _ = std::fs::remove_file(temp);
                return Err(ChvError::Internal {
                    reason: format!("failed to inspect final boot artifact path: {error}"),
                });
            }
        } else {
            // Another writer won the race. Keep the verified existing object
            // and discard our temporary file; never overwrite it here.
            let _ = std::fs::remove_file(temp);
            return Self::ensure_not_symlink(final_path, canonical_root);
        }
        if let Err(error) = std::fs::rename(temp, final_path) {
            let _ = std::fs::remove_file(temp);
            if final_path.exists() {
                return Self::ensure_not_symlink(final_path, canonical_root);
            }
            return Err(ChvError::Internal {
                reason: format!("failed to publish boot artifact atomically: {error}"),
            });
        }
        Self::ensure_not_symlink(final_path, canonical_root)
    }

    /// Register a node-configured raw firmware file into the managed store.
    ///
    /// The configured host path is consumed here as input only; the durable
    /// identity returned is the SHA-256 content reference under the managed
    /// root. The source file is never modified.
    pub fn register_firmware_file(&self, path: &Path) -> Result<BootArtifactRef, ChvError> {
        let meta = std::fs::symlink_metadata(path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                precondition(
                    "BOOT_ARTIFACT_UNAVAILABLE",
                    "configured firmware file is not present",
                )
            } else {
                ChvError::Internal {
                    reason: format!("failed to inspect configured firmware file: {error}"),
                }
            }
        })?;
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(precondition(
                "BOOT_ARTIFACT_UNAVAILABLE",
                "configured firmware must be a regular non-symlink file",
            ));
        }
        if meta.len() == 0 || meta.len() > MAX_BOOT_ARTIFACT_BYTES {
            return Err(precondition(
                "BOOT_ARTIFACT_UNAVAILABLE",
                "configured firmware size is outside the bounded artifact limit",
            ));
        }
        let bytes = std::fs::read(path).map_err(|error| {
            precondition(
                "BOOT_ARTIFACT_UNAVAILABLE",
                format!("configured firmware is unreadable: {error}"),
            )
        })?;
        if bytes.len() as u64 != meta.len() {
            return Err(precondition(
                "BOOT_ARTIFACT_DIGEST_MISMATCH",
                "configured firmware changed while being read",
            ));
        }
        let artifact = BootArtifactRef {
            digest: format!("sha256:{}", chv_common::sha256_hex_bytes(&bytes)),
            size_bytes: bytes.len() as u64,
            media_type: BootArtifactMediaType::Firmware,
            architecture: current_boot_architecture().to_string(),
        };
        self.register_artifact_bytes(&artifact, &bytes)?;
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
        let canonical_root = self.ensure_layout()?;
        let final_path = self.object_path(&artifact.digest)?;
        if std::fs::symlink_metadata(&final_path).is_ok() {
            Self::ensure_not_symlink(&final_path, &canonical_root)?;
            Self::verify_file_bytes(&final_path, Some(artifact.size_bytes), &artifact.digest)?;
            return Ok(final_path);
        }
        let temp = self.temp_path("artifact")?;
        std::fs::write(&temp, bytes).map_err(|error| {
            let _ = std::fs::remove_file(&temp);
            ChvError::Internal {
                reason: format!("failed to write temporary boot artifact: {error}"),
            }
        })?;
        self.publish_temp(&temp, &final_path, &canonical_root)?;
        Self::verify_file_bytes(&final_path, Some(artifact.size_bytes), &artifact.digest)?;
        Ok(final_path)
    }

    /// Register a canonical boot-set manifest, content-addressed by its digest.
    pub fn register_manifest(
        &self,
        manifest: &BootArtifactSetManifest,
    ) -> Result<BootArtifactSetRef, ChvError> {
        let reference = manifest.reference()?;
        let bytes = manifest.canonical_bytes()?;
        let canonical_root = self.ensure_layout()?;
        let final_path = self.set_path(&reference.digest)?;
        if std::fs::symlink_metadata(&final_path).is_ok() {
            Self::ensure_not_symlink(&final_path, &canonical_root)?;
            Self::verify_file_bytes(&final_path, None, &reference.digest)?;
            return Ok(reference);
        }
        let temp = self.temp_path("set")?;
        std::fs::write(&temp, &bytes).map_err(|error| {
            let _ = std::fs::remove_file(&temp);
            ChvError::Internal {
                reason: format!("failed to write temporary boot-set manifest: {error}"),
            }
        })?;
        self.publish_temp(&temp, &final_path, &canonical_root)?;
        Self::verify_file_bytes(&final_path, None, &reference.digest)?;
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
        let canonical_root = self.ensure_layout()?;
        let path = self.object_path(&artifact.digest)?;
        Self::ensure_not_symlink(&path, &canonical_root)?;
        Self::verify_file_bytes(&path, Some(artifact.size_bytes), &artifact.digest)?;
        Ok(path)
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
        let canonical_root = self.ensure_layout()?;
        let path = self.set_path(&set.digest)?;
        if !path.exists() {
            return Err(precondition(
                "BOOT_ARTIFACT_SET_MISSING",
                "referenced boot artifact set is not present in the local store",
            ));
        }
        Self::ensure_not_symlink(&path, &canonical_root)?;
        let bytes = std::fs::read(&path).map_err(|error| ChvError::Internal {
            reason: format!("failed to read boot-set manifest: {error}"),
        })?;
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
}

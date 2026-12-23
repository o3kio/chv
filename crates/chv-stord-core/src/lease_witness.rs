//! Export-side lease **witness** for class `nfs` (D-CL1, E07.3).
//!
//! The control plane's `volume_lease` row is the only arbiter of write
//! authority (`docs/plans/2026-12-08-cluster-canonical-decisions.md` §D-CL1).
//! The file written here — `<mount_path>/.chv/leases/<volume_id>.lease` — is a
//! **fence witness**, never an arbiter: it is written *after* the CP commits a
//! grant and exists to (a) detect that this host is running with a stale view
//! of authority and (b) leave forensic evidence after an incident.
//!
//! Therefore this module never grants anything. Every path either accepts a
//! grant the CP already committed, or refuses. There is deliberately no
//! "assume ownership when the record is missing/unreadable" arm: a missing
//! record is the only acceptable free state, and an unreadable/invalid record
//! is `NFS_LEASE_UNAVAILABLE` (fail closed).
//!
//! Atomicity: a rename is *not* compare-and-swap (D-CL1 §1.4). The write is
//! temp file + `fsync` + `rename` + directory `fsync` so readers never see a
//! partial record; the epoch comparison that follows is what detects a stale
//! view, and a concurrent host can still win the identical epoch only by
//! presenting the same CP grant — which the CP's unique live row prevents.
//!
//! Safety rules encoded below:
//!
//! * A witness epoch **higher** than the granted epoch is `NFS_LEASE_FENCED`
//!   (the CP is behind; stop and reconcile).
//! * An equal epoch is accepted only for the identical holder *and* operation
//!   (replay). An epoch is never shared by two holders (`NFS_LEASE_STALE`).
//! * A mismatched `export_fsid` is `NFS_EXPORT_IDENTITY_MISMATCH`.
//! * Release never deletes the record, so the next epoch comparison sees it.
//!   A missing record on release is success (idempotent).
//! * Paths are contained in the validated mount; `.chv`, `.chv/leases` and the
//!   record may not be symlinks; the record is capped at [`MAX_WITNESS_BYTES`].

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use chv_common::types::BackendLocator;
use chv_errors::ChvError;
use chv_stord_backends::local::{nfs_lease_directory, NfsLeaseLocation};
use serde::{Deserialize, Serialize};

/// Upper bound on a witness record. The real record is a few hundred bytes;
/// the cap keeps a corrupted/garbage file from being pulled into memory.
pub const MAX_WITNESS_BYTES: u64 = 4096;

/// The witness directory and export identity derived from a validated `nfs`
/// locator (the locator contract is parsed exactly once, in
/// [`nfs_lease_directory`]).
#[derive(Debug, Clone)]
pub struct LeaseWitness {
    location: NfsLeaseLocation,
}

/// A committed CP lease grant, as presented on `OpenVolume`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseGrant {
    pub volume_id: String,
    pub holder_node_id: String,
    pub operation_id: String,
    pub epoch: u64,
    pub expires_unix_ms: i64,
}

/// Witness record state. Only the two states stord may write are modeled;
/// any other value in an existing record is `NFS_LEASE_UNAVAILABLE` (the CP
/// states `handoff_prepared`/`handoff_active`/`fenced`/`suspect` are not
/// written by this witness).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WitnessState {
    Held,
    Released,
}

impl WitnessState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Held => "held",
            Self::Released => "released",
        }
    }
}

/// Stable on-disk record. Field names are contract (`owner_node`, `epoch`,
/// `state`, ...). Deserialization ignores unknown fields on purpose so a
/// newer stord can add diagnostics; a *missing* known field is an invalid
/// record, not a default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseRecord {
    pub volume_id: String,
    pub owner_node: String,
    pub epoch: u64,
    pub state: WitnessState,
    pub operation_id: String,
    pub export_fsid: String,
    pub acquired_unix_ms: i64,
    pub expires_unix_ms: i64,
}

impl LeaseWitness {
    /// Resolve the witness location from a locator that passes the full
    /// class `nfs` contract. A malformed locator keeps its `InvalidArgument`.
    pub fn resolve(locator: &BackendLocator) -> Result<Self, ChvError> {
        Ok(Self {
            location: nfs_lease_directory(locator)?,
        })
    }

    /// The witness directory (`<mount>/.chv/leases`), for diagnostics/tests.
    pub fn directory(&self) -> &Path {
        &self.location.directory
    }

    /// Acquire the witness for `grant`: write `held` at the granted epoch, or
    /// refuse. All filesystem work runs on a blocking thread.
    pub async fn acquire(
        &self,
        grant: &LeaseGrant,
        now_unix_ms: i64,
    ) -> Result<LeaseRecord, ChvError> {
        let location = self.location.clone();
        let grant = grant.clone();
        tokio::task::spawn_blocking(move || acquire_blocking(&location, &grant, now_unix_ms))
            .await
            .map_err(|error| unavailable(format!("witness acquire task failed: {error}")))?
    }

    /// Release the witness for `(volume_id, holder, epoch)`. Idempotent; a
    /// missing record is success. Never deletes the file.
    pub async fn release(
        &self,
        volume_id: &str,
        holder_node_id: &str,
        epoch: u64,
        reason: &str,
        now_unix_ms: i64,
    ) -> Result<(), ChvError> {
        let location = self.location.clone();
        let volume_id = volume_id.to_string();
        let holder_node_id = holder_node_id.to_string();
        let reason = reason.to_string();
        tokio::task::spawn_blocking(move || {
            release_blocking(
                &location,
                &volume_id,
                &holder_node_id,
                epoch,
                &reason,
                now_unix_ms,
            )
        })
        .await
        .map_err(|error| unavailable(format!("witness release task failed: {error}")))?
    }

    /// Verify that a live `held` witness exists for `volume_id` **without
    /// writing, rewriting, or deleting it** (E09 standby open,
    /// `live-migration-cluster-spec` §5.6).
    ///
    /// A standby open carries no CP grant: the destination must not present
    /// `E+1` because stord would read that as the next epoch and fence the
    /// still-live source. What stord can still enforce without CP access is
    /// that a source really holds a live witness (a standby open cannot mint
    /// authority over a free volume) and that the witness names the same
    /// export. The agent is the enforcement point for the control-plane
    /// `handoff_prepared` ticket.
    pub async fn verify_standby(&self, volume_id: &str) -> Result<LeaseRecord, ChvError> {
        let location = self.location.clone();
        let volume_id = volume_id.to_string();
        tokio::task::spawn_blocking(move || verify_standby_blocking(&location, &volume_id))
            .await
            .map_err(|error| unavailable(format!("witness standby task failed: {error}")))?
    }

    /// Read the current witness record without modifying it (destroy guard).
    /// `None` means no record was ever written for the volume.
    pub async fn inspect(&self, volume_id: &str) -> Result<Option<LeaseRecord>, ChvError> {
        let location = self.location.clone();
        let volume_id = volume_id.to_string();
        tokio::task::spawn_blocking(move || inspect_blocking(&location, &volume_id))
            .await
            .map_err(|error| unavailable(format!("witness inspect task failed: {error}")))?
    }
}

fn inspect_blocking(
    location: &NfsLeaseLocation,
    volume_id: &str,
) -> Result<Option<LeaseRecord>, ChvError> {
    WitnessPaths::prepare(location)?.read_record(volume_id)
}

fn verify_standby_blocking(
    location: &NfsLeaseLocation,
    volume_id: &str,
) -> Result<LeaseRecord, ChvError> {
    let paths = WitnessPaths::prepare(location)?;
    let Some(record) = paths.read_record(volume_id)? else {
        return Err(ChvError::InvalidArgument {
            field: "standby".to_string(),
            reason: format!(
                "NFS_LEASE_INVALID: standby open of volume {volume_id} has no live witness; \
                 no source holds a lease to stand by"
            ),
        });
    };
    if record.export_fsid != location.fsid {
        return Err(identity_mismatch(
            volume_id,
            &record.export_fsid,
            &location.fsid,
        ));
    }
    if record.state != WitnessState::Held {
        return Err(ChvError::InvalidArgument {
            field: "standby".to_string(),
            reason: format!(
                "NFS_LEASE_INVALID: standby open of volume {volume_id} requires a live held \
                 witness, found '{}'",
                record.state.as_str()
            ),
        });
    }
    Ok(record)
}

// ---------------------------------------------------------------------------
// Error constructors: the contract codes live in the message so logs and the
// CP never have to guess which refusal fired.
// ---------------------------------------------------------------------------

fn unavailable(detail: impl std::fmt::Display) -> ChvError {
    ChvError::BackendUnavailable {
        backend: "nfs".to_string(),
        reason: format!("NFS_LEASE_UNAVAILABLE: {detail}"),
    }
}

fn fenced(volume_id: &str, witness_epoch: u64, presented_epoch: u64) -> ChvError {
    ChvError::StaleGeneration {
        resource: "NFS_LEASE_FENCED: volume lease witness".to_string(),
        id: volume_id.to_string(),
        expected: witness_epoch.to_string(),
        got: presented_epoch.to_string(),
    }
}

fn stale(volume_id: &str, witness_epoch: u64, presented_epoch: u64) -> ChvError {
    ChvError::StaleGeneration {
        resource: "NFS_LEASE_STALE: volume lease witness".to_string(),
        id: volume_id.to_string(),
        expected: witness_epoch.to_string(),
        got: presented_epoch.to_string(),
    }
}

fn identity_mismatch(volume_id: &str, witness_fsid: &str, locator_fsid: &str) -> ChvError {
    ChvError::Conflict {
        resource: "NFS_EXPORT_IDENTITY_MISMATCH: volume lease witness".to_string(),
        id: format!(
            "{volume_id}: witness export fsid {witness_fsid} != locator export fsid {locator_fsid}"
        ),
    }
}

/// Refusal for an `nfs` open that carried no usable grant. The witness cannot
/// compare without a CP epoch, and "assume epoch 1" would invent authority.
pub fn missing_grant(volume_id: &str) -> ChvError {
    ChvError::StaleGeneration {
        resource: "NFS_LEASE_FENCED: no lease grant presented".to_string(),
        id: volume_id.to_string(),
        expected: "positive lease epoch and holder".to_string(),
        got: "none".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Blocking implementation
// ---------------------------------------------------------------------------

fn acquire_blocking(
    location: &NfsLeaseLocation,
    grant: &LeaseGrant,
    now_unix_ms: i64,
) -> Result<LeaseRecord, ChvError> {
    validate_actor(&grant.volume_id, &grant.holder_node_id, grant.epoch)?;
    let paths = WitnessPaths::prepare(location)?;
    let existing = paths.read_record(&grant.volume_id)?;

    let record = match existing {
        None => held_record(location, grant, now_unix_ms),
        Some(existing) => {
            if existing.volume_id != grant.volume_id {
                return Err(unavailable(format!(
                    "witness record names volume '{}', expected '{}'",
                    existing.volume_id, grant.volume_id
                )));
            }
            if existing.export_fsid != location.fsid {
                return Err(identity_mismatch(
                    &grant.volume_id,
                    &existing.export_fsid,
                    &location.fsid,
                ));
            }
            match existing.state {
                WitnessState::Held => {
                    if existing.epoch > grant.epoch {
                        return Err(fenced(&grant.volume_id, existing.epoch, grant.epoch));
                    }
                    if existing.epoch == grant.epoch {
                        // Same epoch is only ever the *same* claim being
                        // replayed. A different holder/operation at one epoch
                        // means two authorities exist for one epoch.
                        if existing.owner_node != grant.holder_node_id
                            || existing.operation_id != grant.operation_id
                        {
                            return Err(stale(&grant.volume_id, existing.epoch, grant.epoch));
                        }
                        LeaseRecord {
                            // Idempotent replay: refresh the recorded expiry.
                            expires_unix_ms: grant.expires_unix_ms,
                            ..existing
                        }
                    } else {
                        // The CP issued a newer epoch: overwrite the stale
                        // held record with the committed grant.
                        held_record(location, grant, now_unix_ms)
                    }
                }
                WitnessState::Released => {
                    if existing.epoch > grant.epoch {
                        return Err(fenced(&grant.volume_id, existing.epoch, grant.epoch));
                    }
                    if existing.epoch == grant.epoch {
                        // The CP never reissues an epoch, so a released record
                        // at E plus a grant at E is a stale view, not a new
                        // acquisition.
                        return Err(stale(&grant.volume_id, existing.epoch, grant.epoch));
                    }
                    held_record(location, grant, now_unix_ms)
                }
            }
        }
    };

    paths.write_record(&record)?;
    tracing::info!(
        volume_id = %record.volume_id,
        holder = %record.owner_node,
        epoch = record.epoch,
        export_fsid = %record.export_fsid,
        operation_id = %record.operation_id,
        "wrote nfs lease witness"
    );
    Ok(record)
}

fn held_record(location: &NfsLeaseLocation, grant: &LeaseGrant, now_unix_ms: i64) -> LeaseRecord {
    LeaseRecord {
        volume_id: grant.volume_id.clone(),
        owner_node: grant.holder_node_id.clone(),
        epoch: grant.epoch,
        state: WitnessState::Held,
        operation_id: grant.operation_id.clone(),
        export_fsid: location.fsid.clone(),
        acquired_unix_ms: now_unix_ms,
        expires_unix_ms: grant.expires_unix_ms,
    }
}

fn release_blocking(
    location: &NfsLeaseLocation,
    volume_id: &str,
    holder_node_id: &str,
    epoch: u64,
    reason: &str,
    now_unix_ms: i64,
) -> Result<(), ChvError> {
    validate_actor(volume_id, holder_node_id, epoch)?;
    let paths = WitnessPaths::prepare(location)?;
    let existing = paths.read_record(volume_id)?;

    // A missing record is already released (idempotent replay / never leased).
    let Some(mut record) = existing else {
        tracing::info!(
            volume_id,
            holder = holder_node_id,
            epoch,
            reason,
            "nfs lease witness absent; release is a no-op"
        );
        return Ok(());
    };

    if record.volume_id != volume_id {
        return Err(unavailable(format!(
            "witness record names volume '{}', expected '{volume_id}'",
            record.volume_id
        )));
    }
    if record.export_fsid != location.fsid {
        return Err(identity_mismatch(
            volume_id,
            &record.export_fsid,
            &location.fsid,
        ));
    }
    if record.epoch > epoch {
        return Err(fenced(volume_id, record.epoch, epoch));
    }
    if record.epoch < epoch {
        // The witness does not know the epoch being released; claiming it
        // would assert authority the file never recorded.
        return Err(stale(volume_id, record.epoch, epoch));
    }
    if record.owner_node != holder_node_id {
        // Releasing another node's epoch would erase the fence evidence.
        return Err(stale(volume_id, record.epoch, epoch));
    }
    if record.state == WitnessState::Released {
        return Ok(());
    }

    record.state = WitnessState::Released;
    // Keep epoch/fsid/operation_id/acquired for forensics; the file is never
    // deleted so the next epoch comparison still sees this record.
    paths.write_record(&record)?;
    tracing::info!(
        volume_id,
        holder = holder_node_id,
        epoch,
        reason,
        released_at_unix_ms = now_unix_ms,
        "marked nfs lease witness released"
    );
    Ok(())
}

fn validate_actor(volume_id: &str, holder_node_id: &str, epoch: u64) -> Result<(), ChvError> {
    if !chv_common::is_safe_filesystem_id(volume_id) {
        return Err(ChvError::InvalidArgument {
            field: "volume_id".to_string(),
            reason: format!(
                "NFS_LEASE_INVALID: '{volume_id}' is not a safe id (single path component)"
            ),
        });
    }
    if holder_node_id.trim().is_empty() {
        return Err(ChvError::InvalidArgument {
            field: "lease_holder_node_id".to_string(),
            reason: "NFS_LEASE_INVALID: lease holder node id must not be empty".to_string(),
        });
    }
    if epoch == 0 {
        return Err(ChvError::InvalidArgument {
            field: "lease_epoch".to_string(),
            reason: "NFS_LEASE_INVALID: lease epoch must be positive (the CP allocates it)"
                .to_string(),
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Paths and atomic record I/O
// ---------------------------------------------------------------------------

/// Prepared, containment-checked witness paths.
struct WitnessPaths {
    directory: PathBuf,
    canonical_directory: PathBuf,
}

impl WitnessPaths {
    /// Create `<mount>/.chv` and `<mount>/.chv/leases` (mode 0700) and verify
    /// both canonicalize inside the canonical mount root.
    fn prepare(location: &NfsLeaseLocation) -> Result<Self, ChvError> {
        let mount = fs::canonicalize(&location.mount_path).map_err(|error| {
            unavailable(format!(
                "cannot resolve nfs mount '{}': {error}",
                location.mount_path.display()
            ))
        })?;
        let chv = location.mount_path.join(".chv");
        ensure_private_directory(&chv, "witness .chv directory")?;
        ensure_private_directory(&location.directory, "witness .chv/leases directory")?;

        let canonical_chv = fs::canonicalize(&chv)
            .map_err(|error| unavailable(format!("cannot resolve {}: {error}", chv.display())))?;
        let canonical_directory = fs::canonicalize(&location.directory).map_err(|error| {
            unavailable(format!(
                "cannot resolve {}: {error}",
                location.directory.display()
            ))
        })?;
        if !canonical_chv.starts_with(&mount) || !canonical_directory.starts_with(&mount) {
            return Err(unavailable(format!(
                "witness directory escapes nfs_mount_path '{}'",
                mount.display()
            )));
        }
        if canonical_directory != canonical_chv.join("leases") {
            return Err(unavailable(format!(
                "witness directory '{}' is not '<mount>/.chv/leases'",
                canonical_directory.display()
            )));
        }
        Ok(Self {
            directory: canonical_directory.clone(),
            canonical_directory,
        })
    }

    fn record_path(&self, volume_id: &str) -> Result<PathBuf, ChvError> {
        let path = self.directory.join(format!("{volume_id}.lease"));
        // `volume_id` is a safe component (validated by the caller), so this
        // is a lexical no-op; keep it as a second, explicit containment gate.
        if path.parent() != Some(self.canonical_directory.as_path()) {
            return Err(unavailable("witness record path escapes its directory"));
        }
        if let Ok(canonical) = fs::canonicalize(&path) {
            if !canonical.starts_with(&self.canonical_directory) {
                return Err(unavailable(format!(
                    "witness record '{}' resolves outside '{}'",
                    path.display(),
                    self.canonical_directory.display()
                )));
            }
        }
        Ok(path)
    }

    fn read_record(&self, volume_id: &str) -> Result<Option<LeaseRecord>, ChvError> {
        let path = self.record_path(volume_id)?;
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(unavailable(format!(
                    "cannot stat witness record '{}': {error}",
                    path.display()
                )));
            }
        };
        if metadata.file_type().is_symlink() {
            return Err(unavailable(format!(
                "witness record '{}' is a symlink",
                path.display()
            )));
        }
        if !metadata.is_file() {
            return Err(unavailable(format!(
                "witness record '{}' is not a regular file",
                path.display()
            )));
        }
        if metadata.len() > MAX_WITNESS_BYTES {
            return Err(unavailable(format!(
                "witness record '{}' is {} bytes (cap {MAX_WITNESS_BYTES})",
                path.display(),
                metadata.len()
            )));
        }

        // O_NOFOLLOW closes the stat/open race for the final component; the
        // directory components were already canonicalized and contained.
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|error| {
                unavailable(format!(
                    "cannot open witness record '{}': {error}",
                    path.display()
                ))
            })?;
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        file.take(MAX_WITNESS_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| {
                unavailable(format!(
                    "cannot read witness record '{}': {error}",
                    path.display()
                ))
            })?;
        if bytes.len() as u64 > MAX_WITNESS_BYTES {
            return Err(unavailable(format!(
                "witness record '{}' grew past the {MAX_WITNESS_BYTES}-byte cap",
                path.display()
            )));
        }

        // Unknown fields are ignored (forward compatible); an unknown state or
        // a missing field is an invalid record, never "free".
        let record: LeaseRecord = serde_json::from_slice(&bytes).map_err(|error| {
            unavailable(format!(
                "invalid witness record '{}': {error}",
                path.display()
            ))
        })?;
        Ok(Some(record))
    }

    /// Temp file + `fsync` + `rename` + directory `fsync`, mode 0600.
    fn write_record(&self, record: &LeaseRecord) -> Result<(), ChvError> {
        let path = self.record_path(&record.volume_id)?;
        reject_symlink(&path)?;
        let bytes = serde_json::to_vec_pretty(record).map_err(|error| {
            unavailable(format!(
                "cannot encode witness record for '{}': {error}",
                record.volume_id
            ))
        })?;

        static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
        let sequence = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_path = self.directory.join(format!(
            ".tmp-{}-{}-{sequence}.lease",
            std::process::id(),
            record.volume_id
        ));
        reject_symlink(&temp_path)?;

        let write = || -> std::io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp_path)?;
            // The mode is masked by umask; set it explicitly.
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temp_path, &path)?;
            File::open(&self.directory)?.sync_all()?;
            Ok(())
        };

        match write() {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = fs::remove_file(&temp_path);
                Err(unavailable(format!(
                    "cannot write witness record '{}': {error}",
                    path.display()
                )))
            }
        }
    }
}

fn ensure_private_directory(path: &Path, label: &str) -> Result<(), ChvError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(unavailable(format!(
                    "{label} '{}' is a symlink",
                    path.display()
                )));
            }
            if !metadata.is_dir() {
                return Err(unavailable(format!(
                    "{label} '{}' is not a directory",
                    path.display()
                )));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            DirBuilder::new()
                .mode(0o700)
                .create(path)
                .map_err(|error| {
                    unavailable(format!(
                        "cannot create {label} '{}': {error}",
                        path.display()
                    ))
                })?;
        }
        Err(error) => {
            return Err(unavailable(format!(
                "cannot stat {label} '{}': {error}",
                path.display()
            )));
        }
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|error| {
        unavailable(format!(
            "cannot set {label} '{}' to mode 0700: {error}",
            path.display()
        ))
    })?;
    Ok(())
}

fn reject_symlink(path: &Path) -> Result<(), ChvError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(unavailable(format!(
            "refusing to replace symlink '{}'",
            path.display()
        ))),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(unavailable(format!(
            "cannot stat '{}': {error}",
            path.display()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chv_common::types::BackendLocator;
    use std::collections::HashMap;
    use std::os::unix::fs::symlink;
    use std::path::Path;

    const FSID: &str = "0123456789abcdef";

    fn locator(mount: &Path, fsid: &str) -> BackendLocator {
        BackendLocator {
            backend_class: "nfs".to_string(),
            locator: mount.join("vol-1.img").to_string_lossy().to_string(),
            options: HashMap::from([
                (
                    "nfs_mount_path".to_string(),
                    mount.to_string_lossy().to_string(),
                ),
                ("nfs_fsid".to_string(), fsid.to_string()),
            ]),
        }
    }

    fn grant(epoch: u64, holder: &str, operation: &str) -> LeaseGrant {
        LeaseGrant {
            volume_id: "vol-1".to_string(),
            holder_node_id: holder.to_string(),
            operation_id: operation.to_string(),
            epoch,
            expires_unix_ms: 1_700_000_030_000,
        }
    }

    fn witness(mount: &Path) -> LeaseWitness {
        LeaseWitness::resolve(&locator(mount, FSID)).unwrap()
    }

    fn record_path(mount: &Path) -> PathBuf {
        mount.join(".chv").join("leases").join("vol-1.lease")
    }

    fn read_raw(mount: &Path) -> LeaseRecord {
        let bytes = fs::read(record_path(mount)).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn write_raw(mount: &Path, record: &LeaseRecord) {
        let path = record_path(mount);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, serde_json::to_vec(record).unwrap()).unwrap();
    }

    fn held(epoch: u64, holder: &str, operation: &str) -> LeaseRecord {
        LeaseRecord {
            volume_id: "vol-1".to_string(),
            owner_node: holder.to_string(),
            epoch,
            state: WitnessState::Held,
            operation_id: operation.to_string(),
            export_fsid: FSID.to_string(),
            acquired_unix_ms: 1_700_000_000_000,
            expires_unix_ms: 1_700_000_030_000,
        }
    }

    fn assert_code(error: &ChvError, code: &str) {
        let rendered = error.to_string();
        assert!(rendered.contains(code), "expected {code} in '{rendered}'");
    }

    #[tokio::test]
    async fn absent_record_acquires_held_at_the_granted_epoch() {
        let dir = tempfile::tempdir().unwrap();
        let witness = witness(dir.path());

        let record = witness
            .acquire(&grant(1, "node-a", "op-1"), 1_700_000_000_000)
            .await
            .unwrap();

        assert_eq!(record.state, WitnessState::Held);
        assert_eq!(record.epoch, 1);
        assert_eq!(record.owner_node, "node-a");
        assert_eq!(read_raw(dir.path()), record);
    }

    /// E09: a standby open verifies the source's live `held` witness and
    /// leaves the bytes untouched, so a rolled-back transfer needs no witness
    /// repair and the source is never fenced by its own destination.
    #[tokio::test]
    async fn standby_verify_accepts_a_live_held_witness_without_rewriting_it() {
        let dir = tempfile::tempdir().unwrap();
        write_raw(dir.path(), &held(1, "node-src", "op-src"));
        let before = fs::read(record_path(dir.path())).unwrap();

        let record = witness(dir.path()).verify_standby("vol-1").await.unwrap();

        assert_eq!(record.owner_node, "node-src");
        assert_eq!(record.epoch, 1);
        assert_eq!(
            fs::read(record_path(dir.path())).unwrap(),
            before,
            "a standby open must not write, rewrite, or delete the witness"
        );
    }

    #[tokio::test]
    async fn standby_verify_refuses_a_missing_witness() {
        let dir = tempfile::tempdir().unwrap();
        let error = witness(dir.path())
            .verify_standby("vol-1")
            .await
            .unwrap_err();
        assert_code(&error, "NFS_LEASE_INVALID:");
        assert!(!record_path(dir.path()).exists());
    }

    #[tokio::test]
    async fn standby_verify_refuses_a_released_witness() {
        let dir = tempfile::tempdir().unwrap();
        let mut record = held(1, "node-src", "op-src");
        record.state = WitnessState::Released;
        write_raw(dir.path(), &record);

        let error = witness(dir.path())
            .verify_standby("vol-1")
            .await
            .unwrap_err();
        assert_code(&error, "NFS_LEASE_INVALID:");
        assert_eq!(read_raw(dir.path()).state, WitnessState::Released);
    }

    #[tokio::test]
    async fn standby_verify_refuses_an_export_identity_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let mut record = held(1, "node-src", "op-src");
        record.export_fsid = "ffffffffffffffff".to_string();
        write_raw(dir.path(), &record);

        let error = witness(dir.path())
            .verify_standby("vol-1")
            .await
            .unwrap_err();
        assert_code(&error, "NFS_EXPORT_IDENTITY_MISMATCH:");
    }

    #[tokio::test]
    async fn higher_witness_epoch_is_fenced() {
        let dir = tempfile::tempdir().unwrap();
        write_raw(dir.path(), &held(5, "node-a", "op-5"));

        let error = witness(dir.path())
            .acquire(&grant(4, "node-b", "op-4"), 1_700_000_000_000)
            .await
            .unwrap_err();

        assert_code(&error, "NFS_LEASE_FENCED:");
        assert_eq!(
            read_raw(dir.path()).epoch,
            5,
            "the witness must not be overwritten"
        );
    }

    #[tokio::test]
    async fn equal_epoch_same_holder_and_operation_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let witness = witness(dir.path());

        witness
            .acquire(&grant(3, "node-a", "op-1"), 1_700_000_000_000)
            .await
            .unwrap();
        let replay = witness
            .acquire(&grant(3, "node-a", "op-1"), 1_700_000_010_000)
            .await
            .unwrap();

        assert_eq!(replay.state, WitnessState::Held);
        assert_eq!(replay.epoch, 3);
        assert_eq!(replay.acquired_unix_ms, 1_700_000_000_000);
        assert_eq!(read_raw(dir.path()).state, WitnessState::Held);
    }

    #[tokio::test]
    async fn equal_epoch_different_holder_is_stale() {
        let dir = tempfile::tempdir().unwrap();
        let witness = witness(dir.path());

        witness
            .acquire(&grant(3, "node-a", "op-1"), 1_700_000_000_000)
            .await
            .unwrap();
        let error = witness
            .acquire(&grant(3, "node-b", "op-2"), 1_700_000_000_000)
            .await
            .unwrap_err();

        assert_code(&error, "NFS_LEASE_STALE:");
        assert_eq!(read_raw(dir.path()).owner_node, "node-a");
    }

    #[tokio::test]
    async fn equal_epoch_same_holder_different_operation_is_stale() {
        let dir = tempfile::tempdir().unwrap();
        let witness = witness(dir.path());

        witness
            .acquire(&grant(3, "node-a", "op-1"), 1_700_000_000_000)
            .await
            .unwrap();
        let error = witness
            .acquire(&grant(3, "node-a", "op-2"), 1_700_000_000_000)
            .await
            .unwrap_err();

        assert_code(&error, "NFS_LEASE_STALE:");
    }

    #[tokio::test]
    async fn lower_witness_epoch_is_overwritten_by_the_newer_grant() {
        let dir = tempfile::tempdir().unwrap();
        write_raw(dir.path(), &held(2, "node-a", "op-2"));

        let record = witness(dir.path())
            .acquire(&grant(3, "node-b", "op-3"), 1_700_000_000_000)
            .await
            .unwrap();

        assert_eq!(record.epoch, 3);
        assert_eq!(record.owner_node, "node-b");
        assert_eq!(read_raw(dir.path()).owner_node, "node-b");
    }

    #[tokio::test]
    async fn released_at_a_lower_epoch_is_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let mut released = held(2, "node-a", "op-2");
        released.state = WitnessState::Released;
        write_raw(dir.path(), &released);

        let record = witness(dir.path())
            .acquire(&grant(3, "node-b", "op-3"), 1_700_000_000_000)
            .await
            .unwrap();

        assert_eq!(record.state, WitnessState::Held);
        assert_eq!(record.epoch, 3);
    }

    #[tokio::test]
    async fn released_at_a_higher_epoch_is_fenced() {
        let dir = tempfile::tempdir().unwrap();
        let mut released = held(5, "node-a", "op-5");
        released.state = WitnessState::Released;
        write_raw(dir.path(), &released);

        let error = witness(dir.path())
            .acquire(&grant(4, "node-b", "op-4"), 1_700_000_000_000)
            .await
            .unwrap_err();

        assert_code(&error, "NFS_LEASE_FENCED:");
    }

    #[tokio::test]
    async fn released_at_the_same_epoch_is_stale_and_the_epoch_is_not_reused() {
        let dir = tempfile::tempdir().unwrap();
        let mut released = held(3, "node-a", "op-1");
        released.state = WitnessState::Released;
        write_raw(dir.path(), &released);

        let error = witness(dir.path())
            .acquire(&grant(3, "node-b", "op-2"), 1_700_000_000_000)
            .await
            .unwrap_err();

        assert_code(&error, "NFS_LEASE_STALE:");
    }

    #[tokio::test]
    async fn corrupt_record_is_unavailable_and_never_free() {
        let dir = tempfile::tempdir().unwrap();
        let path = record_path(dir.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"{ not json").unwrap();

        let error = witness(dir.path())
            .acquire(&grant(1, "node-a", "op-1"), 1_700_000_000_000)
            .await
            .unwrap_err();

        assert_code(&error, "NFS_LEASE_UNAVAILABLE:");
        assert_eq!(fs::read(&path).unwrap(), b"{ not json");
    }

    #[tokio::test]
    async fn unknown_state_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let path = record_path(dir.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut value = serde_json::to_value(held(1, "node-a", "op-1")).unwrap();
        value["state"] = serde_json::json!("handoff_prepared");
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();

        let error = witness(dir.path())
            .acquire(&grant(2, "node-b", "op-2"), 1_700_000_000_000)
            .await
            .unwrap_err();

        assert_code(&error, "NFS_LEASE_UNAVAILABLE:");
    }

    #[tokio::test]
    async fn unknown_fields_are_ignored_for_forward_compatibility() {
        let dir = tempfile::tempdir().unwrap();
        let path = record_path(dir.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut value = serde_json::to_value(held(1, "node-a", "op-1")).unwrap();
        value["future_diagnostic"] = serde_json::json!("ignored");
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();

        let record = witness(dir.path())
            .acquire(&grant(1, "node-a", "op-1"), 1_700_000_000_000)
            .await
            .unwrap();

        assert_eq!(record.epoch, 1);
    }

    #[tokio::test]
    async fn oversize_record_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let path = record_path(dir.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, vec![b' '; (MAX_WITNESS_BYTES + 1) as usize]).unwrap();

        let error = witness(dir.path())
            .acquire(&grant(1, "node-a", "op-1"), 1_700_000_000_000)
            .await
            .unwrap_err();

        assert_code(&error, "NFS_LEASE_UNAVAILABLE:");
    }

    #[tokio::test]
    async fn fsid_mismatch_is_an_identity_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        write_raw(dir.path(), &held(1, "node-a", "op-1"));

        let other = LeaseWitness::resolve(&locator(dir.path(), "fedcba9876543210")).unwrap();
        let error = other
            .acquire(&grant(2, "node-b", "op-2"), 1_700_000_000_000)
            .await
            .unwrap_err();

        assert_code(&error, "NFS_EXPORT_IDENTITY_MISMATCH:");
        assert_eq!(read_raw(dir.path()).export_fsid, FSID);
    }

    #[tokio::test]
    async fn zero_fsid_matches_only_zero_and_cannot_detect_a_same_zero_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        let zero = "0000000000000000";
        let mut record = held(1, "node-a", "op-1");
        record.export_fsid = zero.to_string();
        write_raw(dir.path(), &record);

        // A newer grant carrying zero fsid is accepted because it compares
        // equal: the witness cannot distinguish a rebuilt export that also
        // reports zero from the original one (disclosed limitation).
        let zero_witness = LeaseWitness::resolve(&locator(dir.path(), zero)).unwrap();
        let granted = zero_witness
            .acquire(&grant(2, "node-b", "op-2"), 1_700_000_000_000)
            .await
            .expect("zero fsid matches zero");
        assert_eq!(granted.epoch, 2);
        assert_eq!(granted.export_fsid, zero);

        // A different fsid against the zero record still fails closed and
        // leaves the record untouched.
        let nonzero = LeaseWitness::resolve(&locator(dir.path(), "0000000000000001")).unwrap();
        let error = nonzero
            .acquire(&grant(3, "node-c", "op-3"), 1_700_000_000_000)
            .await
            .unwrap_err();
        assert_code(&error, "NFS_EXPORT_IDENTITY_MISMATCH:");
        assert_eq!(read_raw(dir.path()).export_fsid, zero);
        assert_eq!(read_raw(dir.path()).epoch, 2);
    }

    #[tokio::test]
    async fn release_of_a_missing_record_succeeds() {
        let dir = tempfile::tempdir().unwrap();

        witness(dir.path())
            .release("vol-1", "node-a", 1, "detach", 1_700_000_000_000)
            .await
            .unwrap();

        assert!(!record_path(dir.path()).exists());
    }

    #[tokio::test]
    async fn release_by_the_owner_marks_released_without_deleting_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let witness = witness(dir.path());
        witness
            .acquire(&grant(3, "node-a", "op-1"), 1_700_000_000_000)
            .await
            .unwrap();

        witness
            .release("vol-1", "node-a", 3, "detach", 1_700_000_005_000)
            .await
            .unwrap();

        let record = read_raw(dir.path());
        assert_eq!(record.state, WitnessState::Released);
        assert_eq!(record.epoch, 3);
        assert_eq!(record.export_fsid, FSID);
        assert_eq!(record.operation_id, "op-1");
    }

    #[tokio::test]
    async fn release_replay_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let witness = witness(dir.path());
        witness
            .acquire(&grant(3, "node-a", "op-1"), 1_700_000_000_000)
            .await
            .unwrap();

        witness
            .release("vol-1", "node-a", 3, "detach", 1_700_000_005_000)
            .await
            .unwrap();
        witness
            .release("vol-1", "node-a", 3, "detach-retry", 1_700_000_006_000)
            .await
            .unwrap();

        assert_eq!(read_raw(dir.path()).state, WitnessState::Released);
    }

    #[tokio::test]
    async fn release_with_a_higher_witness_epoch_is_fenced() {
        let dir = tempfile::tempdir().unwrap();
        write_raw(dir.path(), &held(5, "node-a", "op-5"));

        let error = witness(dir.path())
            .release("vol-1", "node-a", 4, "detach", 1_700_000_000_000)
            .await
            .unwrap_err();

        assert_code(&error, "NFS_LEASE_FENCED:");
        assert_eq!(read_raw(dir.path()).state, WitnessState::Held);
    }

    #[tokio::test]
    async fn release_of_another_nodes_epoch_is_stale() {
        let dir = tempfile::tempdir().unwrap();
        let witness = witness(dir.path());
        witness
            .acquire(&grant(3, "node-a", "op-1"), 1_700_000_000_000)
            .await
            .unwrap();

        let error = witness
            .release("vol-1", "node-b", 3, "detach", 1_700_000_000_000)
            .await
            .unwrap_err();

        assert_code(&error, "NFS_LEASE_STALE:");
        assert_eq!(read_raw(dir.path()).owner_node, "node-a");
        assert_eq!(read_raw(dir.path()).state, WitnessState::Held);
    }

    #[tokio::test]
    async fn symlinked_chv_directory_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), dir.path().join(".chv")).unwrap();

        let error = witness(dir.path())
            .acquire(&grant(1, "node-a", "op-1"), 1_700_000_000_000)
            .await
            .unwrap_err();

        assert_code(&error, "NFS_LEASE_UNAVAILABLE:");
        assert!(
            !outside.path().join("leases").exists(),
            "nothing may be created through the symlink"
        );
    }

    #[tokio::test]
    async fn symlinked_witness_record_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("target.lease");
        fs::write(
            &target,
            serde_json::to_vec(&held(1, "node-a", "op-1")).unwrap(),
        )
        .unwrap();
        let path = record_path(dir.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink(&target, &path).unwrap();

        let error = witness(dir.path())
            .acquire(&grant(2, "node-b", "op-2"), 1_700_000_000_000)
            .await
            .unwrap_err();

        assert_code(&error, "NFS_LEASE_UNAVAILABLE:");
        assert_eq!(
            fs::read_to_string(&target).unwrap(),
            serde_json::to_string(&held(1, "node-a", "op-1")).unwrap()
        );
    }

    #[tokio::test]
    async fn unsafe_volume_id_is_refused_before_touching_the_export() {
        let dir = tempfile::tempdir().unwrap();
        let mut grant = grant(1, "node-a", "op-1");
        grant.volume_id = "../escape".to_string();

        let error = witness(dir.path())
            .acquire(&grant, 1_700_000_000_000)
            .await
            .unwrap_err();

        assert_code(&error, "NFS_LEASE_INVALID");
        assert!(!dir.path().join(".chv").exists());
    }

    #[tokio::test]
    async fn witness_directories_and_record_are_privately_permissioned() {
        let dir = tempfile::tempdir().unwrap();
        witness(dir.path())
            .acquire(&grant(1, "node-a", "op-1"), 1_700_000_000_000)
            .await
            .unwrap();

        let mode = |path: &Path| {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(path).unwrap().mode() & 0o777
        };
        assert_eq!(mode(&dir.path().join(".chv")), 0o700);
        assert_eq!(mode(&dir.path().join(".chv").join("leases")), 0o700);
        assert_eq!(mode(&record_path(dir.path())), 0o600);
    }

    #[test]
    fn resolve_requires_the_nfs_locator_contract() {
        let dir = tempfile::tempdir().unwrap();
        let mut locator = locator(dir.path(), FSID);
        locator.options.remove("nfs_fsid");

        let error = LeaseWitness::resolve(&locator).unwrap_err();
        assert!(matches!(error, ChvError::InvalidArgument { .. }));
    }
}

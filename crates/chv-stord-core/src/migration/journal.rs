//! Durable journal for in-flight storage migrations (issue #1057).
//!
//! The migration task table in [`crate::migration::task`] is in memory. A
//! `chv-stord` restart (upgrade, OOM, crash) therefore used to forget a paused
//! source transfer, leaving the source VM paused until the control-plane
//! reaper noticed, and leaving a partial receiving volume behind on the
//! destination that a retry could not overwrite.
//!
//! This journal records the identity and latest checkpoint of both halves of
//! a migration under `<stord runtime_dir>/migrations/`:
//!
//! - **Source records** (`source-<migration_id>.json`), written by the source
//!   stord as the sender advances through phases/dirty rounds.
//! - **Destination records** (`destination-<volume_id>.json`), written by the
//!   destination stord before it creates the receiving volume and advanced to
//!   `receiving` only after creation succeeded, so recovery can distinguish a
//!   pre-existing live volume from a partial transfer owned by stord.
//!
//! Writes follow the same atomic pattern as the nwd topology journal
//! (`crates/chv-nwd-core/src/topology_store.rs`): temp sibling, `sync_all`,
//! rename, directory sync. Entries carry an explicit schema version; a
//! corrupt, mismatched, or unsupported-version entry fails recovery loudly
//! instead of silently dropping recovery ownership. A missing journal
//! directory is the normal pre-journal/empty state and is not an error.
//!
//! This file stores metadata only — never volume bytes or authorization
//! tokens.

use chv_errors::ChvError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::Mutex;

/// Current on-disk schema version. Bump when the record shape changes in a
/// way old binaries cannot safely interpret; unknown versions fail closed.
pub const MIGRATION_JOURNAL_SCHEMA_VERSION: u32 = 1;

/// Subdirectory of stord's runtime dir holding migration journal entries.
pub const MIGRATION_JOURNAL_DIR: &str = "migrations";

const SOURCE_PREFIX: &str = "source-";
const DESTINATION_PREFIX: &str = "destination-";
const EXTENSION: &str = "json";
/// Common Linux/Unix `NAME_MAX`. Journal ids are checked against the *full*
/// record filename, not just a generic id bound, so an id that would produce
/// `ENAMETOOLONG` is rejected as a clean validation error before any
/// filesystem call. Atomic temp siblings use a short target-independent name
/// so they never inherit the record filename's length.
const MAX_FILENAME_BYTES: usize = 255;

/// Monotonic suffix for atomic-write temp siblings. Process id + sequence
/// makes collisions impossible within a process without a lock; rename is
/// atomic so the last complete writer wins.
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Phase persisted for the source half. Mirrors
/// [`crate::migration::task::MigrationPhase`] but is intentionally an
/// independent wire/disk enum so an on-disk format change is explicit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalPhase {
    Pending,
    PausedPreCopy,
    BulkCopy,
    DirtySync,
    PausedFinalSync,
    Completed,
    Failed,
}

impl JournalPhase {
    /// Terminal phases need no restart conversion; their record is rehydrated
    /// as-is so a status poll after restart reports the real outcome.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed)
    }
}

/// Phase persisted for the destination half.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DestinationPhase {
    /// Intent recorded before `create_receiving_volume` was called. The
    /// volume may or may not exist; recovery only destroys it when the
    /// pre-create stat proved no artifact existed beforehand.
    Preparing,
    /// The backend reported successful creation; `handle` identifies the
    /// stord-owned receiving volume that may be safely cleaned up.
    Receiving,
    /// The sender's finalize digest verified and the destination volume was
    /// committed as the migrated volume. Recovery must NOT delete it.
    Finalized,
    /// An explicit integrity/protocol failure deliberately retained the
    /// partial destination volume for operator inspection. Recovery must NOT
    /// delete it either; the record stays as operator-visible ownership until
    /// the operator removes the volume and journal entry.
    Retained,
}

/// Source-side journal entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRecord {
    pub schema_version: u32,
    pub migration_id: String,
    /// Monotonic checkpoint revision; incremented on every durable update.
    pub generation: u64,
    pub volume_id: String,
    pub handle: String,
    pub peer_endpoint: String,
    pub phase: JournalPhase,
    pub convergence_round: u32,
    pub dirty_blocks_remaining: u64,
    pub bytes_transferred: u64,
    pub total_bytes: u64,
    pub needs_vm_pause: bool,
    pub pause_first: bool,
    pub error_message: String,
    pub finalize_volume_digest: String,
    pub updated_at_unix_ms: i64,
}

/// Destination-side journal entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DestinationRecord {
    pub schema_version: u32,
    pub generation: u64,
    pub volume_id: String,
    /// Source node identity from the verified control-plane token, when
    /// available (`DisabledInsecure` leaves it empty).
    pub peer: String,
    pub size_bytes: u64,
    pub format: String,
    pub phase: DestinationPhase,
    pub handle: String,
    pub backend_id: String,
    pub backend_class: String,
    pub locator: String,
    /// Whether a local carrier already existed before this migration tried to
    /// create the receiving volume. `Some(true)` means recovery must never
    /// touch that pre-existing volume; `None` means the backend could not
    /// prove absence and an interrupted `Preparing` entry fails closed.
    pub preexisting_artifact: Option<bool>,
    pub error_message: String,
    pub updated_at_unix_ms: i64,
}

/// Role-tagged on-disk record. Serializing the enum writes the `role` field
/// alongside the role-specific fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum JournalRecord {
    Source(SourceRecord),
    Destination(DestinationRecord),
}

impl JournalRecord {
    pub fn schema_version(&self) -> u32 {
        match self {
            Self::Source(record) => record.schema_version,
            Self::Destination(record) => record.schema_version,
        }
    }
}

/// Filesystem-backed migration journal rooted at a directory.
#[derive(Debug, Clone)]
pub struct MigrationJournal {
    dir: PathBuf,
    /// Serializes writers/removers in this process so a phantom-task cleanup
    /// cannot race a last persist and resurrect a removed entry.
    mutation_lock: Arc<Mutex<()>>,
    /// Unit-test-only failpoints for exercising the receiver's
    /// retention-persistence fallback and create-failure neutralization
    /// without relying on root-bypassed file permissions. Never present in
    /// non-test builds.
    #[cfg(test)]
    test_fail_destination_persist: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(test)]
    test_fail_destination_remove: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(test)]
    test_fail_destination_quarantine: Arc<std::sync::atomic::AtomicBool>,
}

impl MigrationJournal {
    /// Journal rooted under `<runtime_dir>/migrations`.
    pub fn for_runtime_dir(runtime_dir: &Path) -> Self {
        Self {
            dir: runtime_dir.join(MIGRATION_JOURNAL_DIR),
            mutation_lock: Arc::new(Mutex::new(())),
            #[cfg(test)]
            test_fail_destination_persist: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            #[cfg(test)]
            test_fail_destination_remove: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            #[cfg(test)]
            test_fail_destination_quarantine: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// Journal rooted at an explicit directory (tests and explicit wiring).
    pub fn from_dir(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            mutation_lock: Arc::new(Mutex::new(())),
            #[cfg(test)]
            test_fail_destination_persist: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            #[cfg(test)]
            test_fail_destination_remove: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            #[cfg(test)]
            test_fail_destination_quarantine: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    #[cfg(test)]
    pub(crate) fn set_test_fail_destination_persist(&self, fail: bool) {
        self.test_fail_destination_persist
            .store(fail, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn set_test_fail_destination_remove(&self, fail: bool) {
        self.test_fail_destination_remove
            .store(fail, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn set_test_fail_destination_quarantine(&self, fail: bool) {
        self.test_fail_destination_quarantine
            .store(fail, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn source_path(&self, migration_id: &str) -> Result<PathBuf, ChvError> {
        let file_name = checked_record_file_name(SOURCE_PREFIX, "migration_id", migration_id)?;
        Ok(self.dir.join(file_name))
    }

    pub fn destination_path(&self, volume_id: &str) -> Result<PathBuf, ChvError> {
        let file_name = checked_record_file_name(DESTINATION_PREFIX, "volume_id", volume_id)?;
        Ok(self.dir.join(file_name))
    }

    /// Persist a source checkpoint, unless `should_write` returns false once
    /// the journal mutation lock is held. The second check is what lets a
    /// rejected trigger disable persistence before removing the phantom
    /// entry without a racing persist resurrecting it.
    pub async fn persist_source_if<F>(
        &self,
        record: &SourceRecord,
        should_write: F,
    ) -> Result<(), ChvError>
    where
        F: FnOnce() -> bool,
    {
        let _guard = self.mutation_lock.lock().await;
        if !should_write() {
            return Ok(());
        }
        self.persist_source_unlocked(record).await
    }

    pub async fn persist_source(&self, record: &SourceRecord) -> Result<(), ChvError> {
        let _guard = self.mutation_lock.lock().await;
        self.persist_source_unlocked(record).await
    }

    async fn persist_source_unlocked(&self, record: &SourceRecord) -> Result<(), ChvError> {
        validate_record_schema(record.schema_version)?;
        validate_journal_id("volume_id", &record.volume_id)?;
        let target = self.source_path(&record.migration_id)?;
        self.persist_record_at(&target, &JournalRecord::Source(record.clone()))
            .await
    }

    pub async fn persist_destination(&self, record: &DestinationRecord) -> Result<(), ChvError> {
        let _guard = self.mutation_lock.lock().await;
        self.persist_destination_unlocked(record).await
    }

    /// Reserve a destination record only when none exists for this volume.
    ///
    /// An unresolved record is recovery ownership: overwriting it could turn
    /// a partial stord-owned receiving volume into an apparently pre-existing
    /// one (or vice versa), so a second InitMigration for the same volume is
    /// refused until recovery/cleanup removes the record. The check and write
    /// share the mutation lock so concurrent inbound streams cannot race past
    /// it.
    pub async fn create_destination_intent(
        &self,
        record: &DestinationRecord,
    ) -> Result<(), ChvError> {
        validate_record_schema(record.schema_version)?;
        validate_journal_id("volume_id", &record.volume_id)?;
        let target = self.destination_path(&record.volume_id)?;
        let _guard = self.mutation_lock.lock().await;
        match tokio::fs::symlink_metadata(&target).await {
            Ok(_) => {
                return Err(ChvError::AlreadyExists {
                    resource: "destination migration journal record".to_string(),
                    id: record.volume_id.clone(),
                })
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(ChvError::Io {
                    path: target.to_string_lossy().to_string(),
                    source: e,
                })
            }
        }
        self.persist_destination_unlocked(record).await
    }

    async fn persist_destination_unlocked(
        &self,
        record: &DestinationRecord,
    ) -> Result<(), ChvError> {
        validate_record_schema(record.schema_version)?;
        let target = self.destination_path(&record.volume_id)?;
        #[cfg(test)]
        if self
            .test_fail_destination_persist
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(ChvError::Internal {
                reason: "injected destination journal persistence failure".to_string(),
            });
        }
        self.persist_record_at(&target, &JournalRecord::Destination(record.clone()))
            .await
    }

    async fn persist_record_at(
        &self,
        target: &Path,
        record: &JournalRecord,
    ) -> Result<(), ChvError> {
        self.ensure_dir().await?;
        let bytes = serde_json::to_vec_pretty(record).map_err(|e| ChvError::Internal {
            reason: format!("failed to encode migration journal entry: {e}"),
        })?;
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        // Short, target-independent temp sibling: an id at the filename
        // length boundary cannot overflow NAME_MAX through the temp name.
        let temp = self.dir.join(format!(
            ".migration-{}.{}.tmp",
            std::process::id(),
            sequence
        ));

        let write_result = async {
            use tokio::io::AsyncWriteExt;
            let mut file = tokio::fs::File::create(&temp)
                .await
                .map_err(|e| ChvError::Io {
                    path: temp.to_string_lossy().to_string(),
                    source: e,
                })?;
            file.write_all(&bytes).await.map_err(|e| ChvError::Io {
                path: temp.to_string_lossy().to_string(),
                source: e,
            })?;
            file.sync_all().await.map_err(|e| ChvError::Io {
                path: temp.to_string_lossy().to_string(),
                source: e,
            })?;
            drop(file);
            tokio::fs::rename(&temp, target)
                .await
                .map_err(|e| ChvError::Io {
                    path: target.to_string_lossy().to_string(),
                    source: e,
                })?;
            self.sync_dir().await
        }
        .await;

        if write_result.is_err() {
            let _ = tokio::fs::remove_file(&temp).await;
        }
        write_result
    }

    pub async fn remove_source(&self, migration_id: &str) -> Result<(), ChvError> {
        let target = self.source_path(migration_id)?;
        let _guard = self.mutation_lock.lock().await;
        self.remove_at(&target).await
    }

    pub async fn remove_destination(&self, volume_id: &str) -> Result<(), ChvError> {
        let target = self.destination_path(volume_id)?;
        let _guard = self.mutation_lock.lock().await;
        #[cfg(test)]
        if self
            .test_fail_destination_remove
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(ChvError::Internal {
                reason: "injected destination journal removal failure".to_string(),
            });
        }
        self.remove_at(&target).await
    }

    /// Rename a destination record out of the `*.json` recovery set.
    ///
    /// Fail-closed last resort when a stale `Preparing(Some(false))` record
    /// cannot be rewritten to the ambiguous shape or removed (for example a
    /// create-failure race followed by a journal write/remove failure):
    /// leaving that record active would let restart recovery destructively
    /// act on a possibly external artifact. Renaming to a non-`.json` stray
    /// preserves the bytes for operator inspection while `load_all` ignores
    /// it. Returns the quarantine path.
    pub async fn quarantine_destination(&self, volume_id: &str) -> Result<PathBuf, ChvError> {
        let target = self.destination_path(volume_id)?;
        let _guard = self.mutation_lock.lock().await;
        #[cfg(test)]
        if self
            .test_fail_destination_quarantine
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(ChvError::Internal {
                reason: "injected destination journal quarantine failure".to_string(),
            });
        }
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let quarantine = self.dir.join(format!(
            ".migration-quarantine-{}.{}.stale",
            std::process::id(),
            sequence
        ));
        tokio::fs::rename(&target, &quarantine)
            .await
            .map_err(|e| ChvError::Io {
                path: target.to_string_lossy().to_string(),
                source: e,
            })?;
        self.sync_dir().await?;
        Ok(quarantine)
    }

    async fn remove_at(&self, target: &Path) -> Result<(), ChvError> {
        match tokio::fs::remove_file(target).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                return Err(ChvError::Io {
                    path: target.to_string_lossy().to_string(),
                    source: e,
                })
            }
        }
        self.sync_dir().await
    }

    /// Load every journal entry in deterministic file-name order.
    ///
    /// A missing journal directory is an empty journal (fresh install or
    /// pre-journal state). The directory itself must be a real directory
    /// (not a symlink) and have private `0700` permissions established
    /// successfully; failure to establish that mode is a hard error.
    ///
    /// Only regular `*.json` entries participate. `.tmp` siblings from
    /// interrupted atomic writes, non-`.json` files, and non-UTF-8 filenames
    /// are ignored as strays (they are not journal records). A `*.json`
    /// entry that is a symlink/non-regular file, corrupt, misnamed, or has
    /// an unsupported schema version is a hard startup error instead of
    /// silently dropping recovery ownership.
    pub async fn load_all(&self) -> Result<Vec<JournalRecord>, ChvError> {
        match tokio::fs::symlink_metadata(&self.dir).await {
            Ok(_) => self.verify_dir_and_lock_down().await?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => {
                return Err(ChvError::Io {
                    path: self.dir.to_string_lossy().to_string(),
                    source: e,
                })
            }
        }
        let mut read_dir = match tokio::fs::read_dir(&self.dir).await {
            Ok(read_dir) => read_dir,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => {
                return Err(ChvError::Io {
                    path: self.dir.to_string_lossy().to_string(),
                    source: e,
                })
            }
        };

        let mut entries = Vec::new();
        while let Some(entry) = read_dir.next_entry().await.map_err(|e| ChvError::Io {
            path: self.dir.to_string_lossy().to_string(),
            source: e,
        })? {
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            // Interrupted atomic-write temp siblings are not journal entries.
            if name.starts_with('.') && name.ends_with(".tmp") {
                continue;
            }
            if !name.ends_with(&format!(".{EXTENSION}")) {
                continue;
            }
            entries.push((name.to_string(), entry.path()));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));

        let mut records = Vec::with_capacity(entries.len());
        for (name, path) in entries {
            let metadata = match tokio::fs::symlink_metadata(&path).await {
                Ok(metadata) => metadata,
                // A concurrent remove (e.g. a live receiver cleaning up its
                // completed/aborted stream while diagnostics read the journal)
                // retired this entry after read_dir listed it. That is not
                // corruption; the record is simply gone.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    return Err(ChvError::Io {
                        path: path.to_string_lossy().to_string(),
                        source: e,
                    })
                }
            };
            if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
                return Err(ChvError::Internal {
                    reason: format!(
                        "migration journal entry {} is not a regular file \
                         (symlink/non-regular entries are refused)",
                        path.display()
                    ),
                });
            }
            let bytes = match tokio::fs::read(&path).await {
                Ok(bytes) => bytes,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    return Err(ChvError::Io {
                        path: path.to_string_lossy().to_string(),
                        source: e,
                    })
                }
            };
            let record: JournalRecord =
                serde_json::from_slice(&bytes).map_err(|e| ChvError::Internal {
                    reason: format!("corrupt migration journal entry {}: {e}", path.display()),
                })?;
            validate_record_schema(record.schema_version()).map_err(|e| ChvError::Internal {
                reason: format!(
                    "invalid migration journal entry {} (schema version {}): {e}",
                    path.display(),
                    record.schema_version()
                ),
            })?;
            let expected_name = match &record {
                JournalRecord::Source(source) => {
                    validate_journal_id("volume_id", &source.volume_id).map_err(|e| {
                        ChvError::Internal {
                            reason: format!(
                                "invalid source migration journal entry {}: {e}",
                                path.display()
                            ),
                        }
                    })?;
                    checked_record_file_name(SOURCE_PREFIX, "migration_id", &source.migration_id)
                        .map_err(|e| ChvError::Internal {
                            reason: format!(
                                "invalid source migration journal entry {}: {e}",
                                path.display()
                            ),
                        })?
                }
                JournalRecord::Destination(destination) => checked_record_file_name(
                    DESTINATION_PREFIX,
                    "volume_id",
                    &destination.volume_id,
                )
                .map_err(|e| ChvError::Internal {
                    reason: format!(
                        "invalid destination migration journal entry {}: {e}",
                        path.display()
                    ),
                })?,
            };
            if name != expected_name {
                return Err(ChvError::Internal {
                    reason: format!(
                        "migration journal entry {} names {} (expected {}); \
                         refusing to recover an ambiguous record",
                        path.display(),
                        match &record {
                            JournalRecord::Source(source) => &source.migration_id,
                            JournalRecord::Destination(destination) => &destination.volume_id,
                        },
                        expected_name
                    ),
                });
            }
            records.push(record);
        }
        Ok(records)
    }

    async fn ensure_dir(&self) -> Result<(), ChvError> {
        tokio::fs::create_dir_all(&self.dir)
            .await
            .map_err(|e| ChvError::Io {
                path: self.dir.to_string_lossy().to_string(),
                source: e,
            })?;
        self.verify_dir_and_lock_down().await
    }

    /// Require the journal directory to be a real directory (not a symlink)
    /// and establish mode `0700`. A `set_permissions` failure is fatal: the
    /// journal holds migration ownership metadata and must not silently run
    /// with looser permissions.
    async fn verify_dir_and_lock_down(&self) -> Result<(), ChvError> {
        let metadata = tokio::fs::symlink_metadata(&self.dir)
            .await
            .map_err(|e| ChvError::Io {
                path: self.dir.to_string_lossy().to_string(),
                source: e,
            })?;
        if metadata.file_type().is_symlink() || !metadata.file_type().is_dir() {
            return Err(ChvError::Internal {
                reason: format!(
                    "migration journal path {} is not a real directory \
                     (symlink/non-directory refused)",
                    self.dir.display()
                ),
            });
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tokio::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700))
                .await
                .map_err(|e| ChvError::Io {
                    path: self.dir.to_string_lossy().to_string(),
                    source: e,
                })?;
        }
        Ok(())
    }

    async fn sync_dir(&self) -> Result<(), ChvError> {
        match tokio::fs::File::open(&self.dir).await {
            Ok(dir) => dir.sync_all().await.map_err(|e| ChvError::Io {
                path: self.dir.to_string_lossy().to_string(),
                source: e,
            }),
            Err(e) => Err(ChvError::Io {
                path: self.dir.to_string_lossy().to_string(),
                source: e,
            }),
        }
    }
}

fn validate_record_schema(version: u32) -> Result<(), ChvError> {
    if version != MIGRATION_JOURNAL_SCHEMA_VERSION {
        return Err(ChvError::Internal {
            reason: format!(
                "unsupported migration journal schema version {version} \
                 (this stord expects version {MIGRATION_JOURNAL_SCHEMA_VERSION})"
            ),
        });
    }
    Ok(())
}

/// Validate an id before it becomes a file name. `chv_common::is_safe_filesystem_id`
/// already rejects separators/traversal/control characters; also reject the
/// single-dot component and empty ids.
pub(crate) fn validate_journal_id(field: &str, id: &str) -> Result<(), ChvError> {
    if id == "." || id == ".." || !chv_common::is_safe_filesystem_id(id) {
        return Err(ChvError::InvalidArgument {
            field: field.to_string(),
            reason: format!("'{id}' is not a safe journal id"),
        });
    }
    Ok(())
}

fn record_file_name(prefix: &str, id: &str) -> String {
    format!("{prefix}{id}.{EXTENSION}")
}

/// Validate an id against the *actual* record filename (`prefix` + id +
/// `.json`) and return it. Rejecting oversize ids here produces a clean
/// `InvalidArgument` before any path is handed to the filesystem, rather
/// than an `ENAMETOOLONG` I/O error.
fn checked_record_file_name(prefix: &str, field: &str, id: &str) -> Result<String, ChvError> {
    validate_journal_id(field, id)?;
    let name = record_file_name(prefix, id);
    if name.len() > MAX_FILENAME_BYTES {
        return Err(ChvError::InvalidArgument {
            field: field.to_string(),
            reason: format!(
                "journal id '{id}' produces filename '{name}' ({} bytes), exceeding the \
                 {MAX_FILENAME_BYTES}-byte filename limit",
                name.len()
            ),
        });
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source_record(migration_id: &str) -> SourceRecord {
        SourceRecord {
            schema_version: MIGRATION_JOURNAL_SCHEMA_VERSION,
            migration_id: migration_id.to_string(),
            generation: 1,
            volume_id: "vol-1".to_string(),
            handle: "local-vol-1-vol-1.img".to_string(),
            peer_endpoint: "https://dest:50052".to_string(),
            phase: JournalPhase::DirtySync,
            convergence_round: 2,
            dirty_blocks_remaining: 3,
            bytes_transferred: 4096,
            total_bytes: 8192,
            needs_vm_pause: false,
            pause_first: true,
            error_message: String::new(),
            finalize_volume_digest: String::new(),
            updated_at_unix_ms: 123,
        }
    }

    fn destination_record(volume_id: &str) -> DestinationRecord {
        DestinationRecord {
            schema_version: MIGRATION_JOURNAL_SCHEMA_VERSION,
            generation: 1,
            volume_id: volume_id.to_string(),
            peer: "source-node".to_string(),
            size_bytes: 8192,
            format: "raw".to_string(),
            phase: DestinationPhase::Preparing,
            handle: String::new(),
            backend_id: "local".to_string(),
            backend_class: "local".to_string(),
            locator: format!("{volume_id}.img"),
            preexisting_artifact: Some(false),
            error_message: String::new(),
            updated_at_unix_ms: 123,
        }
    }

    #[tokio::test]
    async fn source_round_trip_and_replace() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MigrationJournal::from_dir(dir.path().join("migrations"));
        let mut record = source_record("dm-vol-1-abc");
        journal.persist_source(&record).await.unwrap();
        record.generation = 2;
        record.convergence_round = 3;
        journal.persist_source(&record).await.unwrap();

        let loaded = journal.load_all().await.unwrap();
        assert_eq!(loaded, vec![JournalRecord::Source(record)]);
    }

    #[tokio::test]
    async fn create_destination_intent_refuses_existing_record() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MigrationJournal::from_dir(dir.path().join("migrations"));
        let record = destination_record("vol-dest");
        journal.create_destination_intent(&record).await.unwrap();
        let err = journal
            .create_destination_intent(&record)
            .await
            .expect_err("existing unresolved destination record must block overwrite");
        assert!(matches!(err, ChvError::AlreadyExists { .. }));
    }

    #[tokio::test]
    async fn destination_round_trip_and_remove_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MigrationJournal::from_dir(dir.path().join("migrations"));
        let mut record = destination_record("vol-dest");
        journal.persist_destination(&record).await.unwrap();
        record.generation = 2;
        record.phase = DestinationPhase::Receiving;
        record.handle = "local-vol-dest-vol-dest.img".to_string();
        journal.persist_destination(&record).await.unwrap();

        let loaded = journal.load_all().await.unwrap();
        assert_eq!(loaded, vec![JournalRecord::Destination(record)]);

        journal.remove_destination("vol-dest").await.unwrap();
        journal.remove_destination("vol-dest").await.unwrap();
        assert!(journal.load_all().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn missing_journal_dir_is_empty_state() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MigrationJournal::from_dir(dir.path().join("does-not-exist"));
        assert!(journal.load_all().await.unwrap().is_empty());
        assert!(!journal.dir().exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_journal_dir_is_refused_for_load_and_writes() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let journal_dir = root.path().join("migrations");
        symlink(outside.path(), &journal_dir).unwrap();
        let journal = MigrationJournal::from_dir(&journal_dir);

        let err = journal
            .load_all()
            .await
            .expect_err("symlinked journal directory must fail startup loudly");
        assert!(
            err.to_string().contains("not a real directory"),
            "unexpected error: {err}"
        );
        let err = journal
            .persist_source(&source_record("dm-vol-1-abc"))
            .await
            .expect_err("symlinked journal directory must refuse writes");
        assert!(
            err.to_string().contains("not a real directory"),
            "unexpected error: {err}"
        );
        assert!(
            std::fs::read_dir(outside.path()).unwrap().next().is_none(),
            "refused journal writes must not touch the symlink target"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn existing_journal_dir_is_locked_to_0700() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let journal_dir = root.path().join("migrations");
        std::fs::create_dir_all(&journal_dir).unwrap();
        std::fs::set_permissions(&journal_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let journal = MigrationJournal::from_dir(&journal_dir);
        assert!(journal.load_all().await.unwrap().is_empty());
        let mode = std::fs::metadata(&journal_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700, "load_all must enforce private journal mode");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn new_journal_dir_is_created_with_0700() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let journal_dir = root.path().join("migrations");
        let journal = MigrationJournal::from_dir(&journal_dir);
        journal
            .persist_source(&source_record("dm-vol-1-abc"))
            .await
            .unwrap();
        let mode = std::fs::metadata(&journal_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700, "journal directory must be private");
    }

    #[tokio::test]
    async fn temp_siblings_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MigrationJournal::from_dir(dir.path());
        journal
            .persist_source(&source_record("dm-vol-1-abc"))
            .await
            .unwrap();
        std::fs::write(
            dir.path().join(".source-dm-vol-1-abc.json.1.2.tmp"),
            b"partial",
        )
        .unwrap();
        let loaded = journal.load_all().await.unwrap();
        assert_eq!(loaded.len(), 1);
    }

    #[tokio::test]
    async fn corrupt_entry_fails_loudly() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MigrationJournal::from_dir(dir.path());
        std::fs::write(dir.path().join("source-dm-vol-1-abc.json"), b"not json").unwrap();
        let err = journal.load_all().await.unwrap_err();
        assert!(err.to_string().contains("corrupt migration journal entry"));
    }

    #[tokio::test]
    async fn unsupported_schema_version_fails_loudly() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MigrationJournal::from_dir(dir.path());
        let mut record = source_record("dm-vol-1-abc");
        record.schema_version = MIGRATION_JOURNAL_SCHEMA_VERSION + 1;
        let bytes = serde_json::to_vec(&JournalRecord::Source(record)).unwrap();
        std::fs::write(dir.path().join("source-dm-vol-1-abc.json"), bytes).unwrap();
        let err = journal.load_all().await.unwrap_err();
        assert!(err
            .to_string()
            .contains("unsupported migration journal schema version"));
    }

    #[tokio::test]
    async fn filename_mismatch_fails_loudly() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MigrationJournal::from_dir(dir.path());
        let record = source_record("dm-vol-1-abc");
        let bytes = serde_json::to_vec(&JournalRecord::Source(record)).unwrap();
        std::fs::write(dir.path().join("source-dm-vol-1-other.json"), bytes).unwrap();
        let err = journal.load_all().await.unwrap_err();
        assert!(err.to_string().contains("names dm-vol-1-abc"));
    }

    #[tokio::test]
    async fn unsafe_ids_are_rejected_before_filesystem_use() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MigrationJournal::from_dir(dir.path());
        for bad in ["../escape", "a/b", "..", ".", ""] {
            assert!(journal.source_path(bad).is_err(), "bad id {bad:?}");
            assert!(journal.destination_path(bad).is_err(), "bad id {bad:?}");
            let mut record = source_record("ok");
            record.migration_id = bad.to_string();
            assert!(journal.persist_source(&record).await.is_err());
        }
    }

    #[tokio::test]
    async fn id_length_is_validated_against_actual_record_filename() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MigrationJournal::from_dir(dir.path());
        let max_source_len = MAX_FILENAME_BYTES - (SOURCE_PREFIX.len() + 1 + EXTENSION.len());
        let max_source = "a".repeat(max_source_len);
        journal
            .persist_source(&source_record(&max_source))
            .await
            .unwrap();
        let too_long_source = "a".repeat(max_source_len + 1);
        let err = journal
            .persist_source(&source_record(&too_long_source))
            .await
            .expect_err("oversize source id must be a clean validation error");
        assert!(
            matches!(err, ChvError::InvalidArgument { .. }),
            "expected validation error, got {err:?}"
        );
        assert!(err.to_string().contains("filename limit"), "{err}");

        let max_dest_len = MAX_FILENAME_BYTES - (DESTINATION_PREFIX.len() + 1 + EXTENSION.len());
        let max_destination = "b".repeat(max_dest_len);
        journal
            .persist_destination(&destination_record(&max_destination))
            .await
            .unwrap();
        let too_long_destination = "b".repeat(max_dest_len + 1);
        let err = journal
            .persist_destination(&destination_record(&too_long_destination))
            .await
            .expect_err("oversize destination id must be a clean validation error");
        assert!(
            matches!(err, ChvError::InvalidArgument { .. }),
            "expected validation error, got {err:?}"
        );
        assert_eq!(journal.load_all().await.unwrap().len(), 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_journal_entry_fails_loudly() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let journal = MigrationJournal::from_dir(dir.path());
        let record = source_record("dm-vol-1-abc");
        let bytes = serde_json::to_vec(&JournalRecord::Source(record)).unwrap();
        let target = outside.path().join("record.json");
        std::fs::write(&target, bytes).unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join("source-dm-vol-1-abc.json")).unwrap();
        let err = journal.load_all().await.unwrap_err();
        assert!(
            err.to_string().contains("not a regular file"),
            "symlink entry must fail loudly: {err}"
        );
    }

    #[tokio::test]
    async fn non_regular_journal_entry_fails_loudly() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MigrationJournal::from_dir(dir.path());
        std::fs::create_dir(dir.path().join("source-dm-vol-1-abc.json")).unwrap();
        let err = journal.load_all().await.unwrap_err();
        assert!(
            err.to_string().contains("not a regular file"),
            "directory entry must fail loudly: {err}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn non_json_and_non_utf8_strays_are_ignored() {
        use std::os::unix::ffi::OsStringExt;
        let dir = tempfile::tempdir().unwrap();
        let journal = MigrationJournal::from_dir(dir.path());
        journal
            .persist_source(&source_record("dm-vol-1-abc"))
            .await
            .unwrap();
        std::fs::write(dir.path().join("README.txt"), b"stray").unwrap();
        let non_utf8 = std::ffi::OsString::from_vec(b"stray-\xff.json".to_vec());
        std::fs::write(dir.path().join(non_utf8), b"not a record").unwrap();
        let loaded = journal.load_all().await.unwrap();
        assert_eq!(loaded.len(), 1);
    }

    #[tokio::test]
    async fn persist_failure_is_reported_when_journal_path_is_unusable() {
        let dir = tempfile::tempdir().unwrap();
        // A regular file where the journal directory must be makes the
        // atomic write impossible. Persistence must surface the error (fail
        // closed) rather than silently pretending the checkpoint was saved.
        std::fs::write(dir.path().join("migrations"), b"not a directory").unwrap();
        let journal = MigrationJournal::for_runtime_dir(dir.path());
        let err = journal
            .persist_source(&source_record("dm-vol-1-abc"))
            .await
            .expect_err("unusable journal path must fail persistence");
        assert!(
            matches!(err, ChvError::Io { .. }),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn disabled_persist_does_not_write() {
        let dir = tempfile::tempdir().unwrap();
        let journal = MigrationJournal::from_dir(dir.path());
        journal
            .persist_source_if(&source_record("dm-vol-1-abc"), || false)
            .await
            .unwrap();
        assert!(journal.load_all().await.unwrap().is_empty());
    }
}

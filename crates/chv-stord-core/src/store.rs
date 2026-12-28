use crate::session::Session;
use chv_errors::ChvError;
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Mutex;

#[derive(Clone)]
pub struct SessionStore {
    conn: Arc<Mutex<Connection>>,
}

/// Result of atomically claiming an operation-scoped snapshot deletion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotDeleteBegin {
    /// First attempt: the caller must perform and then commit the delete.
    Started,
    /// A prior attempt crashed after the side effect but before the commit
    /// marker. The caller must inspect the artifact and finalize.
    Pending,
    /// The same operation already committed; replay is a success.
    Committed,
}

/// Durable replay evidence for an operation-scoped snapshot deletion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotDeleteClaim {
    pub state: SnapshotDeleteBegin,
    pub expected_generation: u64,
    pub snapshot_identity: String,
}

/// Committed deletion claims are idempotent replay evidence for a bounded
/// window. They are pruned during later claims so the table cannot grow
/// without bound.
const SNAPSHOT_DELETE_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// Result of atomically claiming an operation-scoped snapshot restore.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotRestoreBegin {
    /// First attempt: the caller must perform and then commit the restore.
    Started,
    /// A prior attempt wrote a pending claim but did not commit. The caller
    /// must re-prove the same snapshot identity before retrying; missing or
    /// changed snapshot identity fails closed rather than infer success.
    Pending,
    /// The same operation already committed; replay is a success.
    Committed,
}

/// Durable replay evidence for an operation-scoped snapshot restore.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotRestoreClaim {
    pub state: SnapshotRestoreBegin,
    pub expected_generation: u64,
    pub snapshot_identity: String,
}

/// Committed restore claims are idempotent replay evidence for a bounded
/// window and are treated as absent once expired; pending claims are
/// unresolved crash evidence and are never pruned.
const SNAPSHOT_RESTORE_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// Operation-scoped volume mutation kinds stored in the durable claim table.
pub const VOLUME_MUTATION_CREATE: &str = "create";
/// Row 16: operation-scoped Core-managed standalone resize claim kind.
pub const VOLUME_MUTATION_RESIZE: &str = "resize";

/// Result of atomically claiming an operation-scoped volume mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeMutationBegin {
    /// First attempt: the caller must perform and then commit the mutation.
    Started,
    /// A prior attempt wrote a pending claim but did not commit. The caller
    /// must inspect the artifact and finalize or fail closed as ambiguous.
    Pending,
    /// The same operation already committed; replay is a success.
    Committed,
}

/// Durable replay evidence for an operation-scoped volume mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeMutationClaim {
    pub state: VolumeMutationBegin,
    pub volume_id: String,
    pub mutation_kind: String,
    pub parameter_digest: String,
    pub requested_size_bytes: u64,
}

/// Committed claims are idempotent replay evidence for a bounded window.
/// Pending claims are never pruned: they are unresolved crash evidence.
const VOLUME_MUTATION_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// Issue #1208: durable replay state for a streamed image import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageImportClaimRecord {
    pub image_id: String,
    pub parameter_digest: String,
    pub expected_size_bytes: u64,
    pub final_path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageImportClaimOutcome {
    /// Fresh operation: the caller streams, verifies, and commits.
    Started,
    /// Prior attempt wrote a pending claim; caller must verify exact final
    /// artifact identity before adopting or fail closed.
    Pending(ImageImportClaimRecord),
    /// Same operation already committed with identical parameters.
    Committed(ImageImportClaimRecord),
}

/// Issue #1208: durable replay state for an image artifact delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageDeleteClaimRecord {
    pub image_id: String,
    pub final_path: String,
    pub existed: bool,
    /// Durable removal intent recorded before the unlink side effect, with
    /// the observed `existed` value. A crash after this marker can complete
    /// the unlink/replay without losing the truthful existence outcome.
    pub artifact_intent: bool,
    /// Intermediate crash marker: the unlink side effect completed and its
    /// truthful outcome was durably recorded, but the final committed state
    /// transition has not completed yet.
    pub artifact_removed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageDeleteClaimOutcome {
    Started,
    Pending(ImageDeleteClaimRecord),
    Committed(ImageDeleteClaimRecord),
}

const IMAGE_CLAIM_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// Pending image claims are bounded unresolved crash evidence. Stale pending
/// rows are expired so a failed/cancelled operation cannot poison an
/// operation id or image id forever.
pub(crate) const IMAGE_PENDING_CLAIM_RETENTION_MS: i64 = 24 * 60 * 60 * 1000;

impl SessionStore {
    pub fn new(db_path: &Path) -> Result<Self, ChvError> {
        let conn = Connection::open(db_path).map_err(|e| ChvError::Io {
            path: db_path.to_string_lossy().to_string(),
            source: std::io::Error::other(e),
        })?;
        conn.execute(
            "CREATE TABLE IF NOT EXISTS sessions (
                volume_id TEXT NOT NULL,
                attachment_handle TEXT NOT NULL,
                vm_id TEXT,
                export_kind TEXT NOT NULL,
                export_path TEXT NOT NULL,
                runtime_status TEXT NOT NULL,
                backend_class TEXT NOT NULL DEFAULT 'local',
                backend_handle TEXT NOT NULL DEFAULT '',
                backend_locator TEXT NOT NULL DEFAULT '',
                open_options TEXT NOT NULL DEFAULT '',
                device_policy TEXT NOT NULL DEFAULT '',
                PRIMARY KEY (volume_id, attachment_handle)
            )",
            [],
        )
        .map_err(|e| ChvError::Internal {
            reason: format!("sqlite init failed: {}", e),
        })?;
        // Core-managed snapshot deletion is destructive. Keep an
        // operation-scoped record across the filesystem side effect so a
        // replay of the SAME operation can distinguish an already-completed
        // delete from a never-existing snapshot. Legacy idempotent deletion
        // does not write these rows.
        conn.execute(
            "CREATE TABLE IF NOT EXISTS snapshot_deletions (
                operation_id TEXT PRIMARY KEY NOT NULL,
                volume_id TEXT NOT NULL,
                snapshot_name TEXT NOT NULL,
                expected_generation INTEGER NOT NULL,
                snapshot_identity TEXT NOT NULL,
                state TEXT NOT NULL CHECK (state IN ('pending', 'committed')),
                created_unix_ms INTEGER NOT NULL,
                updated_unix_ms INTEGER NOT NULL
            )",
            [],
        )
        .map_err(|e| ChvError::Internal {
            reason: format!("sqlite snapshot_deletions init failed: {}", e),
        })?;
        // Upgrade a table created before identity/generation fencing existed.
        // Missing values default to 0/'' and fail closed on replay instead of
        // authorizing a name-only destructive re-execution.
        for (column, ddl) in [
            (
                "expected_generation",
                "ALTER TABLE snapshot_deletions ADD COLUMN expected_generation INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "snapshot_identity",
                "ALTER TABLE snapshot_deletions ADD COLUMN snapshot_identity TEXT NOT NULL DEFAULT ''",
            ),
        ] {
            let has_column = conn
                .prepare("PRAGMA table_info(snapshot_deletions)")
                .and_then(|mut stmt| {
                    let names = stmt
                        .query_map([], |row| row.get::<_, String>(1))?
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(names.iter().any(|name| name == column))
                })
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite snapshot_deletions schema introspection failed: {e}"),
                })?;
            if !has_column {
                let alter_error = conn.execute(ddl, []).err();
                let upgraded = conn
                    .prepare("PRAGMA table_info(snapshot_deletions)")
                    .and_then(|mut stmt| {
                        let names = stmt
                            .query_map([], |row| row.get::<_, String>(1))?
                            .collect::<Result<Vec<_>, _>>()?;
                        Ok(names.iter().any(|name| name == column))
                    })
                    .map_err(|e| ChvError::Internal {
                        reason: format!(
                            "sqlite snapshot_deletions schema introspection failed: {e}"
                        ),
                    })?;
                if !upgraded {
                    let detail = alter_error
                        .map(|e| e.to_string())
                        .unwrap_or_else(|| format!("column {column} still absent after ALTER"));
                    return Err(ChvError::Internal {
                        reason: format!("sqlite snapshot_deletions upgrade failed: {detail}"),
                    });
                }
            }
        }
        // Row 3: Core-managed snapshot restore overwrites the volume carrier.
        // Keep an operation-scoped record across the filesystem side effect so
        // a replay can distinguish a committed restore from a pending/ambiguous
        // attempt and is bound to the snapshot's per-creation identity.
        conn.execute(
            "CREATE TABLE IF NOT EXISTS snapshot_restores (
                operation_id TEXT PRIMARY KEY NOT NULL,
                volume_id TEXT NOT NULL,
                snapshot_name TEXT NOT NULL,
                expected_generation INTEGER NOT NULL,
                snapshot_identity TEXT NOT NULL,
                state TEXT NOT NULL CHECK (state IN ('pending', 'committed')),
                created_unix_ms INTEGER NOT NULL,
                updated_unix_ms INTEGER NOT NULL
            )",
            [],
        )
        .map_err(|e| ChvError::Internal {
            reason: format!("sqlite snapshot_restores init failed: {}", e),
        })?;
        for (column, ddl) in [
            (
                "expected_generation",
                "ALTER TABLE snapshot_restores ADD COLUMN expected_generation INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "snapshot_identity",
                "ALTER TABLE snapshot_restores ADD COLUMN snapshot_identity TEXT NOT NULL DEFAULT ''",
            ),
        ] {
            let has_column = conn
                .prepare("PRAGMA table_info(snapshot_restores)")
                .and_then(|mut stmt| {
                    let names = stmt
                        .query_map([], |row| row.get::<_, String>(1))?
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(names.iter().any(|name| name == column))
                })
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite snapshot_restores schema introspection failed: {e}"),
                })?;
            if !has_column {
                let alter_error = conn.execute(ddl, []).err();
                let upgraded = conn
                    .prepare("PRAGMA table_info(snapshot_restores)")
                    .and_then(|mut stmt| {
                        let names = stmt
                            .query_map([], |row| row.get::<_, String>(1))?
                            .collect::<Result<Vec<_>, _>>()?;
                        Ok(names.iter().any(|name| name == column))
                    })
                    .map_err(|e| ChvError::Internal {
                        reason: format!(
                            "sqlite snapshot_restores schema introspection failed: {e}"
                        ),
                    })?;
                if !upgraded {
                    let detail = alter_error
                        .map(|e| e.to_string())
                        .unwrap_or_else(|| format!("column {column} still absent after ALTER"));
                    return Err(ChvError::Internal {
                        reason: format!("sqlite snapshot_restores upgrade failed: {detail}"),
                    });
                }
            }
        }
        // Row 1: operation-scoped, crash-safe volume mutations (currently the
        // Core-managed standalone create/provision path). Keyed by the
        // operation id; the volume id, mutation kind, canonical parameter
        // digest, and requested size are bound so an operation id can never be
        // replayed with different parameters.
        conn.execute(
            "CREATE TABLE IF NOT EXISTS volume_mutation_claims (
                operation_id TEXT PRIMARY KEY NOT NULL,
                volume_id TEXT NOT NULL,
                mutation_kind TEXT NOT NULL,
                parameter_digest TEXT NOT NULL,
                requested_size_bytes INTEGER NOT NULL DEFAULT 0,
                state TEXT NOT NULL CHECK (state IN ('pending', 'committed')),
                created_unix_ms INTEGER NOT NULL,
                updated_unix_ms INTEGER NOT NULL
            )",
            [],
        )
        .map_err(|e| ChvError::Internal {
            reason: format!("sqlite volume_mutation_claims init failed: {}", e),
        })?;
        // Issue #1208: durable operation-scoped claims for streamed image
        // uploads and image artifact deletes. Code-initialized (no CP
        // migration); committed rows are bounded replay evidence and pending
        // rows expire after a bounded TTL so failures cannot poison ids forever.
        conn.execute(
            "CREATE TABLE IF NOT EXISTS image_import_claims (
                operation_id TEXT PRIMARY KEY NOT NULL,
                image_id TEXT NOT NULL,
                parameter_digest TEXT NOT NULL,
                expected_size_bytes INTEGER NOT NULL,
                final_path TEXT NOT NULL DEFAULT '',
                sha256 TEXT NOT NULL DEFAULT '',
                state TEXT NOT NULL CHECK (state IN ('pending', 'committed')),
                created_unix_ms INTEGER NOT NULL,
                updated_unix_ms INTEGER NOT NULL
            )",
            [],
        )
        .map_err(|e| ChvError::Internal {
            reason: format!("sqlite image_import_claims init failed: {}", e),
        })?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS image_import_claims_image_id \
             ON image_import_claims(image_id)",
            [],
        )
        .map_err(|e| ChvError::Internal {
            reason: format!("sqlite image_import_claims index init failed: {}", e),
        })?;
        conn.execute(
            "CREATE TABLE IF NOT EXISTS image_delete_claims (
                operation_id TEXT PRIMARY KEY NOT NULL,
                image_id TEXT NOT NULL,
                final_path TEXT NOT NULL DEFAULT '',
                existed INTEGER NOT NULL DEFAULT 0,
                artifact_intent INTEGER NOT NULL DEFAULT 0,
                artifact_removed INTEGER NOT NULL DEFAULT 0,
                state TEXT NOT NULL CHECK (state IN ('pending', 'committed')),
                created_unix_ms INTEGER NOT NULL,
                updated_unix_ms INTEGER NOT NULL
            )",
            [],
        )
        .map_err(|e| ChvError::Internal {
            reason: format!("sqlite image_delete_claims init failed: {}", e),
        })?;
        // Additive in-place upgrade for DBs created before the intermediate
        // artifact-removed marker existed. Ignore duplicate-column errors.
        let _ = conn.execute(
            "ALTER TABLE image_delete_claims ADD COLUMN artifact_removed INTEGER NOT NULL DEFAULT 0",
            [],
        );
        // Additive in-place upgrade for DBs created before the durable
        // pre-unlink intent marker existed. Ignore duplicate-column errors.
        let _ = conn.execute(
            "ALTER TABLE image_delete_claims ADD COLUMN artifact_intent INTEGER NOT NULL DEFAULT 0",
            [],
        );
        // #946: `CREATE TABLE IF NOT EXISTS` leaves a DB created before the
        // `backend_class` column untouched. Upgrade it in place so a restarted
        // stord can still repopulate the copy-time class registry.
        //
        // Attempt the ALTER unconditionally, then recheck the schema. Two
        // processes can open the same pre-#946 DB concurrently: both may see
        // the column missing, but only one ALTER succeeds and the loser sees
        // `duplicate column name`. The ALTER is atomic, so ignoring its error
        // and rechecking is race-tolerant without a transaction; a genuine
        // failure leaves the column absent and is reported below.
        let alter_error = conn
            .execute(
                "ALTER TABLE sessions ADD COLUMN backend_class TEXT NOT NULL DEFAULT 'local'",
                [],
            )
            .err();
        let has_backend_class = conn
            .prepare("PRAGMA table_info(sessions)")
            .and_then(|mut stmt| {
                let names = stmt
                    .query_map([], |row| row.get::<_, String>(1))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(names.iter().any(|name| name == "backend_class"))
            })
            .map_err(|e| ChvError::Internal {
                reason: format!("sqlite schema introspection failed: {}", e),
            })?;
        if !has_backend_class {
            let detail = alter_error
                .map(|e| e.to_string())
                .unwrap_or_else(|| "column still absent after ALTER".to_string());
            return Err(ChvError::Internal {
                reason: format!("sqlite schema upgrade failed: {detail}"),
            });
        }
        // ADR-053 O2b: explicit session attachment identity may differ from
        // the backend-internal handle. Existing/new rows default to empty,
        // which the Session helper treats as "same as attachment_handle".
        // The replay identity fields are additive for O2b review: legacy rows
        // default to empty. Empty/absent-attachment_id OpenVolume replay keeps
        // the historical behavior when all three are empty; explicit-id and
        // new-row replay comparisons stay strict.
        for (column, ddl) in [
            (
                "backend_handle",
                "ALTER TABLE sessions ADD COLUMN backend_handle TEXT NOT NULL DEFAULT ''",
            ),
            (
                "backend_locator",
                "ALTER TABLE sessions ADD COLUMN backend_locator TEXT NOT NULL DEFAULT ''",
            ),
            (
                "open_options",
                "ALTER TABLE sessions ADD COLUMN open_options TEXT NOT NULL DEFAULT ''",
            ),
            (
                "device_policy",
                "ALTER TABLE sessions ADD COLUMN device_policy TEXT NOT NULL DEFAULT ''",
            ),
        ] {
            let alter_error = conn.execute(ddl, []).err();
            let has_column = conn
                .prepare("PRAGMA table_info(sessions)")
                .and_then(|mut stmt| {
                    let names = stmt
                        .query_map([], |row| row.get::<_, String>(1))?
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(names.iter().any(|name| name == column))
                })
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite schema introspection failed: {}", e),
                })?;
            if !has_column {
                let detail = alter_error
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "column still absent after ALTER".to_string());
                return Err(ChvError::Internal {
                    reason: format!("sqlite schema upgrade failed: {detail}"),
                });
            }
        }
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub async fn upsert(&self, session: &Session) -> Result<(), ChvError> {
        let conn = self.conn.clone();
        let session = session.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            conn.execute(
                "INSERT INTO sessions (volume_id, attachment_handle, vm_id, export_kind, export_path, runtime_status, backend_class, backend_handle, backend_locator, open_options, device_policy)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(volume_id, attachment_handle) DO UPDATE SET
                   vm_id = excluded.vm_id,
                   export_kind = excluded.export_kind,
                   export_path = excluded.export_path,
                   runtime_status = excluded.runtime_status,
                   backend_class = excluded.backend_class,
                   backend_handle = excluded.backend_handle,
                   backend_locator = excluded.backend_locator,
                   open_options = excluded.open_options,
                   device_policy = excluded.device_policy",
                params![
                    session.volume_id,
                    session.attachment_handle,
                    session.vm_id.as_deref().unwrap_or(""),
                    session.export_kind,
                    session.export_path,
                    session.runtime_status,
                    session.backend_class,
                    session.backend_handle,
                    session.backend_locator,
                    session.open_options,
                    session.device_policy,
                ],
            ).map_err(|e| ChvError::Internal { reason: format!("sqlite upsert failed: {}", e) })?;
            Ok(())
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("spawn_blocking panicked: {}", e),
        })?
    }

    pub async fn remove(&self, volume_id: &str, handle: &str) -> Result<(), ChvError> {
        let conn = self.conn.clone();
        let volume_id = volume_id.to_string();
        let handle = handle.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            conn.execute(
                "DELETE FROM sessions WHERE volume_id = ?1 AND attachment_handle = ?2",
                params![volume_id, handle],
            )
            .map_err(|e| ChvError::Internal {
                reason: format!("sqlite remove failed: {}", e),
            })?;
            Ok(())
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("spawn_blocking panicked: {}", e),
        })?
    }

    pub async fn list(&self) -> Result<Vec<Session>, ChvError> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT volume_id, attachment_handle, vm_id, export_kind, export_path, runtime_status, backend_class, backend_handle, backend_locator, open_options, device_policy FROM sessions"
            ).map_err(|e| ChvError::Internal { reason: format!("sqlite prepare failed: {}", e) })?;
            let rows = stmt
                .query_map([], |row| {
                    let vm_id: String = row.get(2)?;
                    let backend_class: String = row.get(6)?;
                    Ok(Session {
                        volume_id: row.get(0)?,
                        attachment_handle: row.get(1)?,
                        backend_handle: row.get(7)?,
                        vm_id: if vm_id.is_empty() { None } else { Some(vm_id) },
                        copy_id: None,
                        export_kind: row.get(3)?,
                        export_path: row.get(4)?,
                        runtime_status: row.get(5)?,
                        // A hand-edited or very old row may carry an empty
                        // string; normalize to the historic default so the
                        // class registry never records a meaningless class.
                        backend_class: if backend_class.is_empty() {
                            "local".to_string()
                        } else {
                            backend_class
                        },
                        backend_locator: row.get(8)?,
                        open_options: row.get(9)?,
                        device_policy: row.get(10)?,
                    })
                })
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite query failed: {}", e),
                })?;
            let mut sessions = Vec::new();
            for row in rows {
                sessions.push(row.map_err(|e| ChvError::Internal {
                    reason: format!("sqlite row failed: {}", e),
                })?);
            }
            Ok(sessions)
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("spawn_blocking panicked: {}", e),
        })?
    }

    /// Atomically claim an operation-scoped snapshot deletion.
    ///
    /// A committed row for the same operation is idempotent success. A
    /// mismatched reuse of an operation id is a conflict. A missing row is
    /// inserted as `pending`; the caller performs the destructive step and
    /// then calls [`Self::commit_snapshot_delete`]. The pending row is the
    /// crash evidence that lets replay distinguish "I deleted it" from
    /// "it never existed".
    pub async fn begin_snapshot_delete(
        &self,
        operation_id: &str,
        volume_id: &str,
        snapshot_name: &str,
        expected_generation: u64,
        snapshot_identity: &str,
    ) -> Result<SnapshotDeleteBegin, ChvError> {
        if expected_generation == 0 || snapshot_identity.is_empty() {
            return Err(ChvError::InvalidArgument {
                field: "snapshot_delete".to_string(),
                reason: "Core snapshot delete requires a positive expected_generation and non-empty artifact identity"
                    .to_string(),
            });
        }
        let conn = self.conn.clone();
        let operation_id = operation_id.to_string();
        let volume_id = volume_id.to_string();
        let snapshot_name = snapshot_name.to_string();
        let snapshot_identity = snapshot_identity.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            let tx = conn.unchecked_transaction().map_err(|e| ChvError::Internal {
                reason: format!("sqlite snapshot delete begin failed: {e}"),
            })?;
            let existing: Option<(String, String, i64, String, String)> = tx
                .query_row(
                    "SELECT volume_id, snapshot_name, expected_generation, snapshot_identity, \
                            state FROM snapshot_deletions WHERE operation_id = ?1",
                    params![operation_id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )
                .optional()
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite snapshot delete lookup failed: {e}"),
                })?;
            let outcome = match existing {
                Some((
                    existing_volume,
                    existing_snapshot,
                    existing_generation,
                    existing_identity,
                    state,
                )) => {
                    if existing_volume != volume_id || existing_snapshot != snapshot_name {
                        return Err(ChvError::Conflict {
                            resource: "snapshot delete operation".to_string(),
                            id: format!(
                                "{operation_id} already names {existing_volume}/{existing_snapshot}, \
                                 not {volume_id}/{snapshot_name}"
                            ),
                        });
                    }
                    if existing_generation != expected_generation as i64 {
                        return Err(ChvError::Conflict {
                            resource: "snapshot delete operation".to_string(),
                            id: format!(
                                "{operation_id} was claimed with expected_generation \
                                 {existing_generation}, not {expected_generation}"
                            ),
                        });
                    }
                    if existing_identity != snapshot_identity {
                        return Err(ChvError::Conflict {
                            resource: "snapshot".to_string(),
                            id: format!(
                                "{volume_id}/{snapshot_name} artifact identity changed since the \
                                 pending deletion claim"
                            ),
                        });
                    }
                    if state == "committed" {
                        SnapshotDeleteBegin::Committed
                    } else {
                        SnapshotDeleteBegin::Pending
                    }
                }
                None => {
                    let now = chv_common::now_unix_ms();
                    tx.execute(
                        "DELETE FROM snapshot_deletions \
                         WHERE state = 'committed' AND updated_unix_ms < ?1",
                        params![now.saturating_sub(SNAPSHOT_DELETE_RETENTION_MS)],
                    )
                    .map_err(|e| ChvError::Internal {
                        reason: format!("sqlite snapshot delete prune failed: {e}"),
                    })?;
                    tx.execute(
                        "INSERT INTO snapshot_deletions \
                         (operation_id, volume_id, snapshot_name, expected_generation, \
                          snapshot_identity, state, created_unix_ms, updated_unix_ms) \
                         VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6, ?6)",
                        params![
                            operation_id,
                            volume_id,
                            snapshot_name,
                            expected_generation as i64,
                            snapshot_identity,
                            now
                        ],
                    )
                    .map_err(|e| ChvError::Internal {
                        reason: format!("sqlite snapshot delete insert failed: {e}"),
                    })?;
                    SnapshotDeleteBegin::Started
                }
            };
            tx.commit().map_err(|e| ChvError::Internal {
                reason: format!("sqlite snapshot delete begin commit failed: {e}"),
            })?;
            Ok(outcome)
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("spawn_blocking panicked: {e}"),
        })?
    }

    /// Issue #1208: atomically claim an operation-scoped streamed image import.
    /// Committed claims are bounded 7-day replay evidence and pending claims
    /// expire after 24 hours. Reusing an operation id with different parameters
    /// or an image id owned by another operation is a conflict.
    pub async fn begin_image_import(
        &self,
        operation_id: &str,
        image_id: &str,
        parameter_digest: &str,
        expected_size_bytes: u64,
    ) -> Result<ImageImportClaimOutcome, ChvError> {
        let expected_size_i64 =
            i64::try_from(expected_size_bytes).map_err(|_| ChvError::InvalidArgument {
                field: "expected_size_bytes".to_string(),
                reason: format!(
                    "expected_size_bytes {expected_size_bytes} exceeds the signed 64-bit bound"
                ),
            })?;
        let conn = self.conn.clone();
        let operation_id = operation_id.to_string();
        let image_id = image_id.to_string();
        let parameter_digest = parameter_digest.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            let tx = conn
                .unchecked_transaction()
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite image import claim begin failed: {e}"),
                })?;
            let now = chv_common::now_unix_ms();
            let committed_cutoff = now.saturating_sub(IMAGE_CLAIM_RETENTION_MS);
            let pending_cutoff = now.saturating_sub(IMAGE_PENDING_CLAIM_RETENTION_MS);
            tx.execute(
                "DELETE FROM image_import_claims WHERE \
                 (state = 'committed' AND updated_unix_ms < ?1) OR \
                 (state = 'pending' AND updated_unix_ms < ?2)",
                params![committed_cutoff, pending_cutoff],
            )
            .map_err(|e| ChvError::Internal {
                reason: format!("sqlite image import claim prune failed: {e}"),
            })?;
            let existing: Option<(String, String, i64, String, String, String)> = tx
                .query_row(
                    "SELECT image_id, parameter_digest, expected_size_bytes, final_path, \
                            sha256, state FROM image_import_claims WHERE operation_id = ?1",
                    params![&operation_id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                        ))
                    },
                )
                .optional()
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite image import claim lookup failed: {e}"),
                })?;
            if let Some((
                existing_image,
                existing_digest,
                existing_size,
                final_path,
                sha256,
                state,
            )) = existing
            {
                if existing_image != image_id
                    || existing_digest != parameter_digest
                    || existing_size != expected_size_i64
                {
                    return Err(ChvError::Conflict {
                        resource: "image import operation".to_string(),
                        id: format!(
                            "{operation_id} is already claimed for image {existing_image} \
                             with different parameters"
                        ),
                    });
                }
                let record = ImageImportClaimRecord {
                    image_id: existing_image,
                    parameter_digest: existing_digest,
                    expected_size_bytes: u64::try_from(existing_size).map_err(|_| {
                        ChvError::Internal {
                            reason: format!(
                                "image import operation {operation_id} has negative expected size"
                            ),
                        }
                    })?,
                    final_path,
                    sha256,
                };
                return Ok(if state == "committed" {
                    ImageImportClaimOutcome::Committed(record)
                } else {
                    ImageImportClaimOutcome::Pending(record)
                });
            }
            let other_op: Option<String> = tx
                .query_row(
                    "SELECT operation_id FROM image_import_claims WHERE image_id = ?1 LIMIT 1",
                    params![&image_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite image import duplicate lookup failed: {e}"),
                })?;
            if let Some(other_op) = other_op {
                return Err(ChvError::AlreadyExists {
                    resource: "image".to_string(),
                    id: format!("{image_id} (claimed by operation {other_op})"),
                });
            }
            tx.execute(
                "INSERT INTO image_import_claims \
                 (operation_id, image_id, parameter_digest, expected_size_bytes, \
                  final_path, sha256, state, created_unix_ms, updated_unix_ms) \
                 VALUES (?1, ?2, ?3, ?4, '', '', 'pending', ?5, ?5)",
                params![
                    &operation_id,
                    &image_id,
                    &parameter_digest,
                    expected_size_i64,
                    now
                ],
            )
            .map_err(|e| ChvError::Internal {
                reason: format!("sqlite image import claim insert failed: {e}"),
            })?;
            tx.commit().map_err(|e| ChvError::Internal {
                reason: format!("sqlite image import claim commit failed: {e}"),
            })?;
            Ok(ImageImportClaimOutcome::Started)
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("spawn_blocking panicked: {e}"),
        })?
    }

    /// Issue #1208: commit a streamed image import claim with its verified
    /// final path and computed digest.
    pub async fn commit_image_import(
        &self,
        operation_id: &str,
        final_path: &str,
        sha256: &str,
    ) -> Result<(), ChvError> {
        let conn = self.conn.clone();
        let operation_id = operation_id.to_string();
        let final_path = final_path.to_string();
        let sha256 = sha256.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            let now = chv_common::now_unix_ms();
            let updated = conn
                .execute(
                    "UPDATE image_import_claims SET state = 'committed', final_path = ?2, \
                     sha256 = ?3, updated_unix_ms = ?4 \
                     WHERE operation_id = ?1 AND state = 'pending'",
                    params![&operation_id, &final_path, &sha256, now],
                )
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite image import claim commit failed: {e}"),
                })?;
            if updated != 1 {
                let state: Option<String> = conn
                    .query_row(
                        "SELECT state FROM image_import_claims WHERE operation_id = ?1",
                        params![&operation_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|e| ChvError::Internal {
                        reason: format!("sqlite image import commit recheck failed: {e}"),
                    })?;
                return Err(ChvError::Conflict {
                    resource: "image import operation".to_string(),
                    id: format!(
                        "{operation_id} cannot transition to committed from state {}",
                        state.as_deref().unwrap_or("<missing>")
                    ),
                });
            }
            Ok(())
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("spawn_blocking panicked: {e}"),
        })?
    }

    /// Issue #1208: clear a still-pending import claim after a deterministic
    /// pre-publish failure/cancellation so the operation/image id is not
    /// permanently poisoned. Committed claims (and post-publish ambiguity)
    /// are untouched.
    pub async fn abort_image_import(&self, operation_id: &str) -> Result<(), ChvError> {
        let conn = self.conn.clone();
        let operation_id = operation_id.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            conn.execute(
                "DELETE FROM image_import_claims \
                 WHERE operation_id = ?1 AND state = 'pending'",
                params![&operation_id],
            )
            .map_err(|e| ChvError::Internal {
                reason: format!("sqlite image import claim abort failed: {e}"),
            })?;
            Ok(())
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("spawn_blocking panicked: {e}"),
        })?
    }

    /// Issue #1208: atomically claim an operation-scoped image artifact delete.
    pub async fn begin_image_delete(
        &self,
        operation_id: &str,
        image_id: &str,
    ) -> Result<ImageDeleteClaimOutcome, ChvError> {
        let conn = self.conn.clone();
        let operation_id = operation_id.to_string();
        let image_id = image_id.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            let tx = conn
                .unchecked_transaction()
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite image delete claim begin failed: {e}"),
                })?;
            let now = chv_common::now_unix_ms();
            let committed_cutoff = now.saturating_sub(IMAGE_CLAIM_RETENTION_MS);
            let pending_cutoff = now.saturating_sub(IMAGE_PENDING_CLAIM_RETENTION_MS);
            tx.execute(
                "DELETE FROM image_delete_claims WHERE \
                 (state = 'committed' AND updated_unix_ms < ?1) OR \
                 (state = 'pending' AND updated_unix_ms < ?2 AND artifact_intent = 0)",
                params![committed_cutoff, pending_cutoff],
            )
            .map_err(|e| ChvError::Internal {
                reason: format!("sqlite image delete claim prune failed: {e}"),
            })?;
            let existing: Option<(String, String, i64, String, i64, i64)> = tx
                .query_row(
                    "SELECT image_id, final_path, existed, state, artifact_intent, artifact_removed \
                     FROM image_delete_claims WHERE operation_id = ?1",
                    params![&operation_id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                        ))
                    },
                )
                .optional()
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite image delete claim lookup failed: {e}"),
                })?;
            if let Some((
                existing_image,
                final_path,
                existed,
                state,
                artifact_intent,
                artifact_removed,
            )) = existing
            {
                if existing_image != image_id {
                    return Err(ChvError::Conflict {
                        resource: "image delete operation".to_string(),
                        id: format!(
                            "{operation_id} is already claimed for image {existing_image}, \
                             not {image_id}"
                        ),
                    });
                }
                let record = ImageDeleteClaimRecord {
                    image_id: existing_image,
                    final_path,
                    existed: existed != 0,
                    artifact_intent: artifact_intent != 0,
                    artifact_removed: artifact_removed != 0,
                };
                return Ok(if state == "committed" {
                    ImageDeleteClaimOutcome::Committed(record)
                } else {
                    ImageDeleteClaimOutcome::Pending(record)
                });
            }
            tx.execute(
                "INSERT INTO image_delete_claims \
                 (operation_id, image_id, final_path, existed, artifact_intent, artifact_removed, state, \
                  created_unix_ms, updated_unix_ms) \
                 VALUES (?1, ?2, '', 0, 0, 0, 'pending', ?3, ?3)",
                params![&operation_id, &image_id, now],
            )
            .map_err(|e| ChvError::Internal {
                reason: format!("sqlite image delete claim insert failed: {e}"),
            })?;
            tx.commit().map_err(|e| ChvError::Internal {
                reason: format!("sqlite image delete claim commit failed: {e}"),
            })?;
            Ok(ImageDeleteClaimOutcome::Started)
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("spawn_blocking panicked: {e}"),
        })?
    }

    /// Issue #1208: durably record the removal intent and observed artifact
    /// existence *before* unlinking. A crash after the unlink but before the
    /// `artifact_removed` marker/commit can then replay truthfully without
    /// losing the original `existed` observation.
    pub async fn record_image_delete_intent(
        &self,
        operation_id: &str,
        final_path: &str,
        existed: bool,
    ) -> Result<(), ChvError> {
        let conn = self.conn.clone();
        let operation_id = operation_id.to_string();
        let final_path = final_path.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            let now = chv_common::now_unix_ms();
            let updated = conn
                .execute(
                    "UPDATE image_delete_claims SET final_path = ?2, existed = ?3, \
                     artifact_intent = 1, updated_unix_ms = ?4 \
                     WHERE operation_id = ?1 AND state = 'pending' AND artifact_removed = 0",
                    params![
                        &operation_id,
                        &final_path,
                        if existed { 1_i64 } else { 0_i64 },
                        now
                    ],
                )
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite image delete intent marker failed: {e}"),
                })?;
            if updated != 1 {
                let state: Option<String> = conn
                    .query_row(
                        "SELECT state FROM image_delete_claims WHERE operation_id = ?1",
                        params![&operation_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|e| ChvError::Internal {
                        reason: format!("sqlite image delete intent recheck failed: {e}"),
                    })?;
                return Err(ChvError::Conflict {
                    resource: "image delete operation".to_string(),
                    id: format!(
                        "{operation_id} cannot record artifact removal intent from state {}",
                        state.as_deref().unwrap_or("<missing>")
                    ),
                });
            }
            Ok(())
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("spawn_blocking panicked: {e}"),
        })?
    }

    /// Issue #1208: durably record that the unlink side effect completed and
    /// its truthful outcome (`final_path`, `existed`) before the final
    /// committed state transition. A crash/failed commit after this point
    /// replays the deletion result without re-removing the artifact.
    pub async fn record_image_delete_removed(
        &self,
        operation_id: &str,
        final_path: &str,
        existed: bool,
    ) -> Result<(), ChvError> {
        let conn = self.conn.clone();
        let operation_id = operation_id.to_string();
        let final_path = final_path.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            let now = chv_common::now_unix_ms();
            let updated = conn
                .execute(
                    "UPDATE image_delete_claims SET final_path = ?2, existed = ?3, \
                     artifact_removed = 1, updated_unix_ms = ?4 \
                     WHERE operation_id = ?1 AND state = 'pending'",
                    params![
                        &operation_id,
                        &final_path,
                        if existed { 1_i64 } else { 0_i64 },
                        now
                    ],
                )
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite image delete removed marker failed: {e}"),
                })?;
            if updated != 1 {
                let state: Option<String> = conn
                    .query_row(
                        "SELECT state FROM image_delete_claims WHERE operation_id = ?1",
                        params![&operation_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|e| ChvError::Internal {
                        reason: format!("sqlite image delete marker recheck failed: {e}"),
                    })?;
                return Err(ChvError::Conflict {
                    resource: "image delete operation".to_string(),
                    id: format!(
                        "{operation_id} cannot record artifact removal from state {}",
                        state.as_deref().unwrap_or("<missing>")
                    ),
                });
            }
            Ok(())
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("spawn_blocking panicked: {e}"),
        })?
    }

    /// Issue #1208: commit an image artifact delete claim with the observed
    /// artifact outcome.
    pub async fn commit_image_delete(
        &self,
        operation_id: &str,
        final_path: &str,
        existed: bool,
    ) -> Result<(), ChvError> {
        let conn = self.conn.clone();
        let operation_id = operation_id.to_string();
        let final_path = final_path.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            let now = chv_common::now_unix_ms();
            let updated = conn
                .execute(
                    "UPDATE image_delete_claims SET state = 'committed', final_path = ?2, \
                     existed = ?3, updated_unix_ms = ?4 \
                     WHERE operation_id = ?1 AND state = 'pending'",
                    params![
                        &operation_id,
                        &final_path,
                        if existed { 1_i64 } else { 0_i64 },
                        now
                    ],
                )
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite image delete claim commit failed: {e}"),
                })?;
            if updated != 1 {
                let state: Option<String> = conn
                    .query_row(
                        "SELECT state FROM image_delete_claims WHERE operation_id = ?1",
                        params![&operation_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|e| ChvError::Internal {
                        reason: format!("sqlite image delete commit recheck failed: {e}"),
                    })?;
                return Err(ChvError::Conflict {
                    resource: "image delete operation".to_string(),
                    id: format!(
                        "{operation_id} cannot transition to committed from state {}",
                        state.as_deref().unwrap_or("<missing>")
                    ),
                });
            }
            Ok(())
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("spawn_blocking panicked: {e}"),
        })?
    }

    /// Read an existing operation-scoped deletion claim without creating one.
    ///
    /// This is the replay fast path: a committed same-operation retry returns
    /// success before the handler consults mutable session or volume state.
    /// `None` means no claim exists. A claim that names a different
    /// volume/snapshot is a conflict, never a reason to mutate either object.
    pub async fn probe_snapshot_delete(
        &self,
        operation_id: &str,
        volume_id: &str,
        snapshot_name: &str,
        expected_generation: u64,
    ) -> Result<Option<SnapshotDeleteClaim>, ChvError> {
        let conn = self.conn.clone();
        let operation_id = operation_id.to_string();
        let volume_id = volume_id.to_string();
        let snapshot_name = snapshot_name.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            let existing: Option<(String, String, i64, String, String)> = conn
                .query_row(
                    "SELECT volume_id, snapshot_name, expected_generation, snapshot_identity, \
                            state FROM snapshot_deletions WHERE operation_id = ?1",
                    params![operation_id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )
                .optional()
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite snapshot delete probe failed: {e}"),
                })?;
            match existing {
                Some((
                    existing_volume,
                    existing_snapshot,
                    existing_generation,
                    snapshot_identity,
                    state,
                )) => {
                    if existing_volume != volume_id || existing_snapshot != snapshot_name {
                        return Err(ChvError::Conflict {
                            resource: "snapshot delete operation".to_string(),
                            id: format!(
                                "{operation_id} already names {existing_volume}/{existing_snapshot}, \
                                 not {volume_id}/{snapshot_name}"
                            ),
                        });
                    }
                    if expected_generation == 0
                        || existing_generation != expected_generation as i64
                    {
                        return Err(ChvError::Conflict {
                            resource: "snapshot delete operation".to_string(),
                            id: format!(
                                "{operation_id} was claimed with expected_generation \
                                 {existing_generation}, not {expected_generation}"
                            ),
                        });
                    }
                    Ok(Some(SnapshotDeleteClaim {
                        state: if state == "committed" {
                            SnapshotDeleteBegin::Committed
                        } else {
                            SnapshotDeleteBegin::Pending
                        },
                        expected_generation: u64::try_from(existing_generation).map_err(|_| {
                            ChvError::Internal {
                                reason: format!(
                                    "snapshot delete operation {operation_id} has negative \
                                     expected_generation {existing_generation}"
                                ),
                            }
                        })?,
                        snapshot_identity,
                    }))
                }
                None => Ok(None),
            }
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("spawn_blocking panicked: {e}"),
        })?
    }

    /// Record the committed side effect for an operation-scoped delete.
    pub async fn commit_snapshot_delete(&self, operation_id: &str) -> Result<(), ChvError> {
        let conn = self.conn.clone();
        let operation_id = operation_id.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            let now = chv_common::now_unix_ms();
            let updated = conn
                .execute(
                    "UPDATE snapshot_deletions SET state = 'committed', updated_unix_ms = ?2 \
                     WHERE operation_id = ?1 AND state = 'pending'",
                    params![operation_id, now],
                )
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite snapshot delete commit failed: {e}"),
                })?;
            if updated != 1 {
                let state: Option<String> = conn
                    .query_row(
                        "SELECT state FROM snapshot_deletions WHERE operation_id = ?1",
                        params![operation_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|e| ChvError::Internal {
                        reason: format!("sqlite snapshot delete commit recheck failed: {e}"),
                    })?;
                return Err(ChvError::Conflict {
                    resource: "snapshot delete operation".to_string(),
                    id: format!(
                        "{operation_id} cannot transition to committed from state {}",
                        state.as_deref().unwrap_or("<missing>")
                    ),
                });
            }
            Ok(())
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("spawn_blocking panicked: {e}"),
        })?
    }

    /// Atomically claim an operation-scoped snapshot restore.
    ///
    /// A committed row for the same operation is idempotent success. A
    /// mismatched reuse of an operation id, including a different expected
    /// generation or snapshot identity, is a conflict. A missing row is
    /// inserted as `pending`; the caller performs the verified restore and
    /// then calls [`Self::commit_snapshot_restore`].
    pub async fn begin_snapshot_restore(
        &self,
        operation_id: &str,
        volume_id: &str,
        snapshot_name: &str,
        expected_generation: u64,
        snapshot_identity: &str,
    ) -> Result<SnapshotRestoreBegin, ChvError> {
        if expected_generation == 0 || snapshot_identity.is_empty() {
            return Err(ChvError::InvalidArgument {
                field: "snapshot_restore".to_string(),
                reason: "Core snapshot restore requires a positive expected_generation and non-empty artifact identity"
                    .to_string(),
            });
        }
        let expected_generation_i64 = i64::try_from(expected_generation).map_err(|_| {
            ChvError::InvalidArgument {
                field: "expected_generation".to_string(),
                reason: format!(
                    "expected_generation {expected_generation} exceeds the maximum signed journal value {}",
                    i64::MAX
                ),
            }
        })?;
        let conn = self.conn.clone();
        let operation_id = operation_id.to_string();
        let volume_id = volume_id.to_string();
        let snapshot_name = snapshot_name.to_string();
        let snapshot_identity = snapshot_identity.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            let tx = conn.unchecked_transaction().map_err(|e| ChvError::Internal {
                reason: format!("sqlite snapshot restore begin failed: {e}"),
            })?;
            let now = chv_common::now_unix_ms();
            let expired_cutoff = now.saturating_sub(SNAPSHOT_RESTORE_RETENTION_MS);
            let mut existing: Option<(String, String, i64, String, String, i64)> = tx
                .query_row(
                    "SELECT volume_id, snapshot_name, expected_generation, snapshot_identity, \
                            state, updated_unix_ms FROM snapshot_restores WHERE operation_id = ?1",
                    params![&operation_id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                        ))
                    },
                )
                .optional()
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite snapshot restore lookup failed: {e}"),
                })?;
            if matches!(
                &existing,
                Some((_, _, _, _, state, updated_unix_ms))
                    if state == "committed" && *updated_unix_ms < expired_cutoff
            ) {
                // An expired committed claim is not replay evidence anymore:
                // expire it before the operation-id reuse checks so it behaves
                // exactly like a new operation requiring fresh observation.
                tx.execute(
                    "DELETE FROM snapshot_restores \
                     WHERE operation_id = ?1 AND state = 'committed'",
                    params![&operation_id],
                )
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite snapshot restore expire failed: {e}"),
                })?;
                existing = None;
            }
            let outcome = match existing {
                Some((
                    existing_volume,
                    existing_snapshot,
                    existing_generation,
                    existing_identity,
                    state,
                    _updated_unix_ms,
                )) => {
                    if existing_volume != volume_id || existing_snapshot != snapshot_name {
                        return Err(ChvError::Conflict {
                            resource: "snapshot restore operation".to_string(),
                            id: format!(
                                "{operation_id} already names {existing_volume}/{existing_snapshot}, \
                                 not {volume_id}/{snapshot_name}"
                            ),
                        });
                    }
                    if existing_generation != expected_generation_i64 {
                        return Err(ChvError::Conflict {
                            resource: "snapshot restore operation".to_string(),
                            id: format!(
                                "{operation_id} was claimed with expected_generation \
                                 {existing_generation}, not {expected_generation}"
                            ),
                        });
                    }
                    if existing_identity != snapshot_identity {
                        return Err(ChvError::Conflict {
                            resource: "snapshot".to_string(),
                            id: format!(
                                "{volume_id}/{snapshot_name} artifact identity changed since the \
                                 pending restore claim"
                            ),
                        });
                    }
                    if state == "committed" {
                        SnapshotRestoreBegin::Committed
                    } else {
                        SnapshotRestoreBegin::Pending
                    }
                }
                None => {
                    tx.execute(
                        "DELETE FROM snapshot_restores \
                         WHERE state = 'committed' AND updated_unix_ms < ?1",
                        params![expired_cutoff],
                    )
                    .map_err(|e| ChvError::Internal {
                        reason: format!("sqlite snapshot restore prune failed: {e}"),
                    })?;
                    tx.execute(
                        "INSERT INTO snapshot_restores \
                         (operation_id, volume_id, snapshot_name, expected_generation, \
                          snapshot_identity, state, created_unix_ms, updated_unix_ms) \
                         VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6, ?6)",
                        params![
                            &operation_id,
                            &volume_id,
                            &snapshot_name,
                            expected_generation_i64,
                            &snapshot_identity,
                            now
                        ],
                    )
                    .map_err(|e| ChvError::Internal {
                        reason: format!("sqlite snapshot restore insert failed: {e}"),
                    })?;
                    SnapshotRestoreBegin::Started
                }
            };
            tx.commit().map_err(|e| ChvError::Internal {
                reason: format!("sqlite snapshot restore begin commit failed: {e}"),
            })?;
            Ok(outcome)
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("spawn_blocking panicked: {e}"),
        })?
    }

    /// Read an existing operation-scoped restore claim without creating one.
    ///
    /// This is the replay fast path: a committed same-operation retry returns
    /// success before the handler consults mutable session or snapshot state.
    /// `None` means no claim exists. A claim that names a different
    /// volume/snapshot/generation is a conflict, never a reason to mutate.
    pub async fn probe_snapshot_restore(
        &self,
        operation_id: &str,
        volume_id: &str,
        snapshot_name: &str,
        expected_generation: u64,
    ) -> Result<Option<SnapshotRestoreClaim>, ChvError> {
        let expected_generation_i64 = i64::try_from(expected_generation).map_err(|_| {
            ChvError::InvalidArgument {
                field: "expected_generation".to_string(),
                reason: format!(
                    "expected_generation {expected_generation} exceeds the maximum signed journal value {}",
                    i64::MAX
                ),
            }
        })?;
        let conn = self.conn.clone();
        let operation_id = operation_id.to_string();
        let volume_id = volume_id.to_string();
        let snapshot_name = snapshot_name.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            let now = chv_common::now_unix_ms();
            let expired_cutoff = now.saturating_sub(SNAPSHOT_RESTORE_RETENTION_MS);
            let existing: Option<(String, String, i64, String, String, i64)> = conn
                .query_row(
                    "SELECT volume_id, snapshot_name, expected_generation, snapshot_identity, \
                            state, updated_unix_ms FROM snapshot_restores WHERE operation_id = ?1",
                    params![&operation_id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                        ))
                    },
                )
                .optional()
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite snapshot restore probe failed: {e}"),
                })?;
            match existing {
                Some((
                    existing_volume,
                    existing_snapshot,
                    existing_generation,
                    snapshot_identity,
                    state,
                    updated_unix_ms,
                )) => {
                    if state == "committed" && updated_unix_ms < expired_cutoff {
                        // Expired committed evidence is treated as absent on
                        // probe; a replay must re-prove qualification and
                        // `begin_snapshot_restore` prunes and re-claims it as
                        // a new operation.
                        return Ok(None);
                    }
                    if existing_volume != volume_id || existing_snapshot != snapshot_name {
                        return Err(ChvError::Conflict {
                            resource: "snapshot restore operation".to_string(),
                            id: format!(
                                "{operation_id} already names {existing_volume}/{existing_snapshot}, \
                                 not {volume_id}/{snapshot_name}"
                            ),
                        });
                    }
                    if expected_generation == 0 || existing_generation != expected_generation_i64 {
                        return Err(ChvError::Conflict {
                            resource: "snapshot restore operation".to_string(),
                            id: format!(
                                "{operation_id} was claimed with expected_generation \
                                 {existing_generation}, not {expected_generation}"
                            ),
                        });
                    }
                    Ok(Some(SnapshotRestoreClaim {
                        state: if state == "committed" {
                            SnapshotRestoreBegin::Committed
                        } else {
                            SnapshotRestoreBegin::Pending
                        },
                        expected_generation: u64::try_from(existing_generation).map_err(|_| {
                            ChvError::Internal {
                                reason: format!(
                                    "snapshot restore operation {operation_id} has negative \
                                     expected_generation {existing_generation}"
                                ),
                            }
                        })?,
                        snapshot_identity,
                    }))
                }
                None => Ok(None),
            }
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("spawn_blocking panicked: {e}"),
        })?
    }

    /// Record the committed side effect for an operation-scoped restore.
    pub async fn commit_snapshot_restore(&self, operation_id: &str) -> Result<(), ChvError> {
        let conn = self.conn.clone();
        let operation_id = operation_id.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            let now = chv_common::now_unix_ms();
            let updated = conn
                .execute(
                    "UPDATE snapshot_restores SET state = 'committed', updated_unix_ms = ?2 \
                     WHERE operation_id = ?1 AND state = 'pending'",
                    params![operation_id, now],
                )
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite snapshot restore commit failed: {e}"),
                })?;
            if updated != 1 {
                let state: Option<String> = conn
                    .query_row(
                        "SELECT state FROM snapshot_restores WHERE operation_id = ?1",
                        params![operation_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|e| ChvError::Internal {
                        reason: format!("sqlite snapshot restore commit recheck failed: {e}"),
                    })?;
                return Err(ChvError::Conflict {
                    resource: "snapshot restore operation".to_string(),
                    id: format!(
                        "{operation_id} cannot transition to committed from state {}",
                        state.as_deref().unwrap_or("<missing>")
                    ),
                });
            }
            Ok(())
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("spawn_blocking panicked: {e}"),
        })?
    }

    fn validate_volume_mutation_identity(
        operation_id: &str,
        volume_id: &str,
        mutation_kind: &str,
        parameter_digest: &str,
    ) -> Result<(), ChvError> {
        if operation_id.trim().is_empty()
            || volume_id.trim().is_empty()
            || mutation_kind.trim().is_empty()
            || parameter_digest.trim().is_empty()
        {
            return Err(ChvError::InvalidArgument {
                field: "volume_mutation".to_string(),
                reason:
                    "operation_id, volume_id, mutation_kind, and parameter_digest must be non-empty"
                        .to_string(),
            });
        }
        Ok(())
    }

    /// Read an existing operation-scoped volume mutation claim without creating
    /// one. `None` means no claim exists; a claim naming a different
    /// volume/kind/parameter digest is a conflict, never a reason to mutate.
    pub async fn probe_volume_mutation(
        &self,
        operation_id: &str,
        volume_id: &str,
        mutation_kind: &str,
        parameter_digest: &str,
    ) -> Result<Option<VolumeMutationClaim>, ChvError> {
        Self::validate_volume_mutation_identity(
            operation_id,
            volume_id,
            mutation_kind,
            parameter_digest,
        )?;
        let conn = self.conn.clone();
        let operation_id = operation_id.to_string();
        let volume_id = volume_id.to_string();
        let mutation_kind = mutation_kind.to_string();
        let parameter_digest = parameter_digest.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            let existing: Option<(String, String, String, i64, String)> = conn
                .query_row(
                    "SELECT volume_id, mutation_kind, parameter_digest, requested_size_bytes, \
                            state FROM volume_mutation_claims WHERE operation_id = ?1",
                    params![operation_id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )
                .optional()
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite volume mutation probe failed: {e}"),
                })?;
            let Some((existing_volume, existing_kind, existing_digest, requested_size, state)) =
                existing
            else {
                return Ok(None);
            };
            if existing_volume != volume_id
                || existing_kind != mutation_kind
                || existing_digest != parameter_digest
            {
                return Err(ChvError::Conflict {
                    resource: "volume mutation operation".to_string(),
                    id: format!(
                        "{operation_id} was claimed for {existing_volume}/{existing_kind} with different parameters"
                    ),
                });
            }
            let requested_size_bytes = u64::try_from(requested_size).map_err(|_| {
                ChvError::Internal {
                    reason: format!(
                        "volume mutation operation {operation_id} has negative requested_size_bytes {requested_size}"
                    ),
                }
            })?;
            Ok(Some(VolumeMutationClaim {
                state: if state == "committed" {
                    VolumeMutationBegin::Committed
                } else {
                    VolumeMutationBegin::Pending
                },
                volume_id: existing_volume,
                mutation_kind: existing_kind,
                parameter_digest: existing_digest,
                requested_size_bytes,
            }))
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("spawn_blocking panicked: {e}"),
        })?
    }

    /// Row 16 / ADR-053 O2a: refuse a resize operation while a different
    /// operation has an uncommitted resize claim for the same volume. A
    /// pending claim is crash evidence and must be inspected/resolved rather
    /// than shadowed by a second operation.
    pub async fn has_other_pending_volume_mutation(
        &self,
        operation_id: &str,
        volume_id: &str,
        mutation_kind: &str,
    ) -> Result<bool, ChvError> {
        let conn = self.conn.clone();
        let operation_id = operation_id.to_string();
        let volume_id = volume_id.to_string();
        let mutation_kind = mutation_kind.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM volume_mutation_claims \
                     WHERE volume_id = ?1 AND mutation_kind = ?2 AND state = 'pending' \
                       AND operation_id != ?3",
                    params![volume_id, mutation_kind, operation_id],
                    |row| row.get(0),
                )
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite pending volume mutation lookup failed: {e}"),
                })?;
            Ok(count > 0)
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("spawn_blocking panicked: {e}"),
        })?
    }

    /// Atomically begin an operation-scoped volume mutation.
    ///
    /// A committed row for the same operation/parameters is idempotent success;
    /// a mismatched reuse is a conflict; a missing row is inserted as
    /// `pending` and returns `Started`. The pending row is the crash evidence
    /// that lets a replay inspect the artifact before committing.
    pub async fn begin_volume_mutation(
        &self,
        operation_id: &str,
        volume_id: &str,
        mutation_kind: &str,
        parameter_digest: &str,
        requested_size_bytes: u64,
    ) -> Result<VolumeMutationBegin, ChvError> {
        Self::validate_volume_mutation_identity(
            operation_id,
            volume_id,
            mutation_kind,
            parameter_digest,
        )?;
        if i64::try_from(requested_size_bytes).is_err() {
            return Err(ChvError::InvalidArgument {
                field: "requested_size_bytes".to_string(),
                reason: "requested_size_bytes overflows i64".to_string(),
            });
        }
        let conn = self.conn.clone();
        let operation_id = operation_id.to_string();
        let volume_id = volume_id.to_string();
        let mutation_kind = mutation_kind.to_string();
        let parameter_digest = parameter_digest.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            let tx = conn.unchecked_transaction().map_err(|e| ChvError::Internal {
                reason: format!("sqlite volume mutation begin failed: {e}"),
            })?;
            let existing: Option<(String, String, String, i64, String)> = tx
                .query_row(
                    "SELECT volume_id, mutation_kind, parameter_digest, requested_size_bytes, \
                            state FROM volume_mutation_claims WHERE operation_id = ?1",
                    params![operation_id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )
                .optional()
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite volume mutation lookup failed: {e}"),
                })?;
            let outcome = match existing {
                Some((existing_volume, existing_kind, existing_digest, existing_size, state)) => {
                    if existing_volume != volume_id
                        || existing_kind != mutation_kind
                        || existing_digest != parameter_digest
                    {
                        return Err(ChvError::Conflict {
                            resource: "volume mutation operation".to_string(),
                            id: format!(
                                "{operation_id} already names {existing_volume}/{existing_kind} with different parameters"
                            ),
                        });
                    }
                    if existing_size != requested_size_bytes as i64 {
                        return Err(ChvError::Conflict {
                            resource: "volume mutation operation".to_string(),
                            id: format!(
                                "{operation_id} was claimed with requested_size_bytes {existing_size}, not {requested_size_bytes}"
                            ),
                        });
                    }
                    if state == "committed" {
                        VolumeMutationBegin::Committed
                    } else {
                        VolumeMutationBegin::Pending
                    }
                }
                None => {
                    let now = chv_common::now_unix_ms();
                    tx.execute(
                        "DELETE FROM volume_mutation_claims \
                         WHERE state = 'committed' AND updated_unix_ms < ?1",
                        params![now.saturating_sub(VOLUME_MUTATION_RETENTION_MS)],
                    )
                    .map_err(|e| ChvError::Internal {
                        reason: format!("sqlite volume mutation prune failed: {e}"),
                    })?;
                    tx.execute(
                        "INSERT INTO volume_mutation_claims \
                         (operation_id, volume_id, mutation_kind, parameter_digest, \
                          requested_size_bytes, state, created_unix_ms, updated_unix_ms) \
                         VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6, ?6)",
                        params![
                            operation_id,
                            volume_id,
                            mutation_kind,
                            parameter_digest,
                            requested_size_bytes as i64,
                            now
                        ],
                    )
                    .map_err(|e| ChvError::Internal {
                        reason: format!("sqlite volume mutation insert failed: {e}"),
                    })?;
                    VolumeMutationBegin::Started
                }
            };
            tx.commit().map_err(|e| ChvError::Internal {
                reason: format!("sqlite volume mutation begin commit failed: {e}"),
            })?;
            Ok(outcome)
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("spawn_blocking panicked: {e}"),
        })?
    }

    /// Release a pending claim after `provision` returned a reported error.
    /// Any artifact left behind is still refused by the handler's first-attempt
    /// absence check, so a failed provision can never be replayed into a
    /// committed success. Committed claims are never removed.
    pub async fn abort_volume_mutation(&self, operation_id: &str) -> Result<(), ChvError> {
        let conn = self.conn.clone();
        let operation_id = operation_id.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            let removed = conn
                .execute(
                    "DELETE FROM volume_mutation_claims WHERE operation_id = ?1 AND state = 'pending'",
                    params![operation_id],
                )
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite volume mutation abort failed: {e}"),
                })?;
            if removed != 1 {
                return Err(ChvError::Conflict {
                    resource: "volume mutation operation".to_string(),
                    id: format!("{operation_id} has no pending claim to abort"),
                });
            }
            Ok(())
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("spawn_blocking panicked: {e}"),
        })?
    }

    /// Record the committed side effect for an operation-scoped volume
    /// mutation. Only a pending claim can transition; committed or missing is
    /// a fail-closed conflict.
    pub async fn commit_volume_mutation(&self, operation_id: &str) -> Result<(), ChvError> {
        let conn = self.conn.clone();
        let operation_id = operation_id.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = conn.blocking_lock();
            let now = chv_common::now_unix_ms();
            let updated = conn
                .execute(
                    "UPDATE volume_mutation_claims SET state = 'committed', updated_unix_ms = ?2 \
                     WHERE operation_id = ?1 AND state = 'pending'",
                    params![operation_id, now],
                )
                .map_err(|e| ChvError::Internal {
                    reason: format!("sqlite volume mutation commit failed: {e}"),
                })?;
            if updated != 1 {
                let state: Option<String> = conn
                    .query_row(
                        "SELECT state FROM volume_mutation_claims WHERE operation_id = ?1",
                        params![operation_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|e| ChvError::Internal {
                        reason: format!("sqlite volume mutation commit recheck failed: {e}"),
                    })?;
                return Err(ChvError::Conflict {
                    resource: "volume mutation operation".to_string(),
                    id: format!(
                        "{operation_id} cannot transition to committed from state {}",
                        state.as_deref().unwrap_or("<missing>")
                    ),
                });
            }
            Ok(())
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("spawn_blocking panicked: {e}"),
        })?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_session(volume_id: &str, handle: &str) -> Session {
        Session {
            backend_handle: String::new(),
            volume_id: volume_id.to_string(),
            attachment_handle: handle.to_string(),
            vm_id: Some("vm-1".to_string()),
            copy_id: None,
            export_kind: "raw".to_string(),
            export_path: "/dev/null".to_string(),
            runtime_status: "open".to_string(),
            backend_class: "local".to_string(),
            backend_locator: String::new(),
            open_options: String::new(),
            device_policy: String::new(),
        }
    }

    #[tokio::test]
    async fn store_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(&dir.path().join("stord.db")).unwrap();
        let s = dummy_session("vol-1", "h1");
        store.upsert(&s).await.unwrap();
        let list = store.list().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].volume_id, "vol-1");
        store.remove("vol-1", "h1").await.unwrap();
        assert!(store.list().await.unwrap().is_empty());
    }

    /// #946: the storage class is durable state, not process memory. A fresh
    /// store (the restart shape) must read back the non-default class.
    #[tokio::test]
    async fn store_roundtrip_preserves_backend_class_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("stord.db");
        let store = SessionStore::new(&db).unwrap();
        let mut s = dummy_session("vol-1", "h1");
        s.backend_class = "nfs".to_string();
        store.upsert(&s).await.unwrap();
        drop(store);

        let reopened = SessionStore::new(&db).unwrap();
        let list = reopened.list().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].backend_class, "nfs");
    }

    /// #946: a DB created before the `backend_class` column must be upgraded
    /// in place. Existing rows default to `local` (the historic assumption),
    /// and both reads and writes keep working afterwards.
    #[tokio::test]
    async fn store_upgrades_a_pre_backend_class_schema_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("old.db");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute(
                "CREATE TABLE sessions (
                    volume_id TEXT NOT NULL,
                    attachment_handle TEXT NOT NULL,
                    vm_id TEXT,
                    export_kind TEXT NOT NULL,
                    export_path TEXT NOT NULL,
                    runtime_status TEXT NOT NULL,
                    PRIMARY KEY (volume_id, attachment_handle)
                )",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO sessions (volume_id, attachment_handle, vm_id, export_kind, export_path, runtime_status)
                 VALUES ('vol-old', 'h-old', '', 'raw', '/dev/null', 'open')",
                [],
            )
            .unwrap();
        }

        let store = SessionStore::new(&db).unwrap();
        let list = store.list().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(
            list[0].backend_class, "local",
            "a pre-#946 row must default to the historic local class"
        );

        let mut s = list[0].clone();
        s.backend_class = "nfs".to_string();
        store.upsert(&s).await.unwrap();
        let list = store.list().await.unwrap();
        assert_eq!(list[0].backend_class, "nfs");
    }

    /// #946: the upgrade is idempotent and race-tolerant. `new` always
    /// attempts the ALTER and rechecks, so opening a DB whose column already
    /// exists (a fresh DB, or the winner of a concurrent startup upgrade)
    /// ignores the `duplicate column name` error and leaves a usable store.
    #[tokio::test]
    async fn store_new_on_an_already_upgraded_db_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("stord.db");
        let first = SessionStore::new(&db).unwrap();
        first.upsert(&dummy_session("vol-1", "h1")).await.unwrap();
        drop(first);

        // Reopening exercises the duplicate-column path of the upgrade.
        let second = SessionStore::new(&db).unwrap();
        let list = second.list().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].volume_id, "vol-1");
        assert_eq!(list[0].backend_class, "local");

        let mut s = dummy_session("vol-2", "h2");
        s.backend_class = "nfs".to_string();
        second.upsert(&s).await.unwrap();
        let mut classes: Vec<String> = second
            .list()
            .await
            .unwrap()
            .into_iter()
            .map(|session| session.backend_class)
            .collect();
        classes.sort();
        assert_eq!(classes, vec!["local".to_string(), "nfs".to_string()]);
    }

    #[tokio::test]
    async fn snapshot_delete_commit_requires_a_pending_row_and_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(&dir.path().join("stord.db")).unwrap();
        assert_eq!(
            store
                .begin_snapshot_delete("op-commit", "vol-1", "snap-1", 3, "identity-1")
                .await
                .unwrap(),
            SnapshotDeleteBegin::Started
        );
        store.commit_snapshot_delete("op-commit").await.unwrap();

        let duplicate = store.commit_snapshot_delete("op-commit").await;
        assert!(
            matches!(duplicate, Err(ChvError::Conflict { .. })),
            "committing an already committed or missing claim must fail closed: {duplicate:?}"
        );

        let missing = store.commit_snapshot_delete("op-missing").await;
        assert!(
            matches!(missing, Err(ChvError::Conflict { .. })),
            "committing a missing claim must fail closed: {missing:?}"
        );
    }

    #[tokio::test]
    async fn snapshot_delete_begin_prunes_only_expired_committed_rows() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(&dir.path().join("stord.db")).unwrap();
        store
            .begin_snapshot_delete("op-old-committed", "vol-1", "snap-a", 3, "identity-a")
            .await
            .unwrap();
        store
            .commit_snapshot_delete("op-old-committed")
            .await
            .unwrap();
        store
            .begin_snapshot_delete("op-old-pending", "vol-1", "snap-b", 3, "identity-b")
            .await
            .unwrap();

        let cutoff = chv_common::now_unix_ms() - SNAPSHOT_DELETE_RETENTION_MS - 1_000;
        {
            let conn = store.conn.lock().await;
            conn.execute(
                "UPDATE snapshot_deletions SET updated_unix_ms = ?1 \
                 WHERE operation_id IN ('op-old-committed', 'op-old-pending')",
                params![cutoff],
            )
            .unwrap();
        }

        assert_eq!(
            store
                .begin_snapshot_delete("op-new", "vol-1", "snap-c", 3, "identity-c")
                .await
                .unwrap(),
            SnapshotDeleteBegin::Started
        );
        assert_eq!(
            store
                .probe_snapshot_delete("op-old-committed", "vol-1", "snap-a", 3)
                .await
                .unwrap(),
            None,
            "expired committed claims are pruned"
        );
        assert_eq!(
            store
                .probe_snapshot_delete("op-old-pending", "vol-1", "snap-b", 3)
                .await
                .unwrap()
                .map(|claim| claim.state),
            Some(SnapshotDeleteBegin::Pending),
            "pending claims are never pruned because they are unresolved crash evidence"
        );
    }
    #[tokio::test]
    async fn snapshot_delete_store_upgrades_pre_identity_schema_and_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("old-stord.db");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute(
                "CREATE TABLE snapshot_deletions (
                    operation_id TEXT PRIMARY KEY NOT NULL,
                    volume_id TEXT NOT NULL,
                    snapshot_name TEXT NOT NULL,
                    state TEXT NOT NULL CHECK (state IN ('pending', 'committed')),
                    created_unix_ms INTEGER NOT NULL,
                    updated_unix_ms INTEGER NOT NULL
                )",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO snapshot_deletions \
                 (operation_id, volume_id, snapshot_name, state, created_unix_ms, updated_unix_ms) \
                 VALUES ('op-legacy', 'vol-1', 'snap-a', 'pending', 1, 1)",
                [],
            )
            .unwrap();
        }

        let store = SessionStore::new(&db).unwrap();
        // The upgraded row has generation 0 / empty identity. A replay under
        // a real generation fails on the generation fence first.
        let probe = store
            .probe_snapshot_delete("op-legacy", "vol-1", "snap-a", 3)
            .await;
        assert!(
            matches!(probe, Err(ChvError::Conflict { .. })),
            "legacy row with default generation must not authorize replay: {probe:?}"
        );
        // Pin the empty-identity fence independently: give the legacy row the
        // requested generation while leaving the upgraded identity empty.
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute(
                "UPDATE snapshot_deletions SET expected_generation = 3 \
                 WHERE operation_id = 'op-legacy'",
                [],
            )
            .unwrap();
        }
        let begin = store
            .begin_snapshot_delete("op-legacy", "vol-1", "snap-a", 3, "v1:fresh-identity")
            .await;
        match begin {
            Err(ChvError::Conflict { ref id, .. }) => assert!(
                id.contains("artifact identity changed"),
                "the empty-identity row must be rejected by the identity fence: {id}"
            ),
            other => panic!("legacy row with empty identity must not authorize delete: {other:?}"),
        }
        // New claims insert and replay normally after the in-place upgrade.
        assert_eq!(
            store
                .begin_snapshot_delete("op-new", "vol-1", "snap-b", 3, "v1:fresh-identity")
                .await
                .unwrap(),
            SnapshotDeleteBegin::Started
        );
    }

    #[tokio::test]
    async fn snapshot_restore_claim_lifecycle_binding_and_commit() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(&dir.path().join("stord.db")).unwrap();
        assert_eq!(
            store
                .probe_snapshot_restore("op-restore", "vol-1", "snap-a", 3)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            store
                .begin_snapshot_restore("op-restore", "vol-1", "snap-a", 3, "v1:identity-a")
                .await
                .unwrap(),
            SnapshotRestoreBegin::Started
        );
        assert_eq!(
            store
                .begin_snapshot_restore("op-restore", "vol-1", "snap-a", 3, "v1:identity-a")
                .await
                .unwrap(),
            SnapshotRestoreBegin::Pending,
            "a retry before commit observes Pending"
        );
        let claim = store
            .probe_snapshot_restore("op-restore", "vol-1", "snap-a", 3)
            .await
            .unwrap()
            .expect("pending claim is visible");
        assert_eq!(claim.state, SnapshotRestoreBegin::Pending);
        assert_eq!(claim.expected_generation, 3);
        assert_eq!(claim.snapshot_identity, "v1:identity-a");

        assert!(matches!(
            store
                .begin_snapshot_restore("op-restore", "vol-2", "snap-a", 3, "v1:identity-a")
                .await,
            Err(ChvError::Conflict { .. })
        ));
        assert!(matches!(
            store
                .begin_snapshot_restore("op-restore", "vol-1", "snap-b", 3, "v1:identity-a")
                .await,
            Err(ChvError::Conflict { .. })
        ));
        assert!(matches!(
            store
                .begin_snapshot_restore("op-restore", "vol-1", "snap-a", 4, "v1:identity-a")
                .await,
            Err(ChvError::Conflict { .. })
        ));
        assert!(matches!(
            store
                .begin_snapshot_restore("op-restore", "vol-1", "snap-a", 3, "v1:identity-b")
                .await,
            Err(ChvError::Conflict { .. })
        ));
        assert!(matches!(
            store
                .probe_snapshot_restore("op-restore", "vol-1", "snap-a", 4)
                .await,
            Err(ChvError::Conflict { .. })
        ));

        store.commit_snapshot_restore("op-restore").await.unwrap();
        let committed = store
            .probe_snapshot_restore("op-restore", "vol-1", "snap-a", 3)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(committed.state, SnapshotRestoreBegin::Committed);
        assert_eq!(
            store
                .begin_snapshot_restore("op-restore", "vol-1", "snap-a", 3, "v1:identity-a")
                .await
                .unwrap(),
            SnapshotRestoreBegin::Committed
        );

        assert!(matches!(
            store.commit_snapshot_restore("op-restore").await,
            Err(ChvError::Conflict { .. })
        ));
        assert!(matches!(
            store.commit_snapshot_restore("op-missing").await,
            Err(ChvError::Conflict { .. })
        ));
        assert!(matches!(
            store
                .begin_snapshot_restore("op-zero", "vol-1", "snap-a", 0, "v1:identity-a")
                .await,
            Err(ChvError::InvalidArgument { .. })
        ));
        assert!(matches!(
            store
                .begin_snapshot_restore("op-empty-identity", "vol-1", "snap-a", 3, "")
                .await,
            Err(ChvError::InvalidArgument { .. })
        ));
        let too_large = i64::MAX as u64 + 1;
        assert!(matches!(
            store
                .begin_snapshot_restore(
                    "op-too-large",
                    "vol-1",
                    "snap-a",
                    too_large,
                    "v1:identity-a"
                )
                .await,
            Err(ChvError::InvalidArgument { .. })
        ));
        assert!(matches!(
            store
                .probe_snapshot_restore("op-too-large", "vol-1", "snap-a", too_large)
                .await,
            Err(ChvError::InvalidArgument { .. })
        ));
        assert_eq!(
            store
                .probe_snapshot_restore("op-too-large", "vol-1", "snap-a", 3)
                .await
                .unwrap(),
            None,
            "an out-of-range generation must not create or leak a restore claim"
        );

        let max_generation = i64::MAX as u64;
        assert_eq!(
            store
                .begin_snapshot_restore(
                    "op-max-generation",
                    "vol-1",
                    "snap-max",
                    max_generation,
                    "v1:identity-max"
                )
                .await
                .unwrap(),
            SnapshotRestoreBegin::Started
        );
        let max_claim = store
            .probe_snapshot_restore("op-max-generation", "vol-1", "snap-max", max_generation)
            .await
            .unwrap()
            .expect("i64::MAX is a valid signed journal generation");
        assert_eq!(max_claim.state, SnapshotRestoreBegin::Pending);
        assert_eq!(max_claim.expected_generation, max_generation);
    }

    #[tokio::test]
    async fn snapshot_restore_begin_prunes_only_expired_committed_rows() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(&dir.path().join("stord.db")).unwrap();
        store
            .begin_snapshot_restore("op-old-committed", "vol-1", "snap-a", 3, "identity-a")
            .await
            .unwrap();
        store
            .commit_snapshot_restore("op-old-committed")
            .await
            .unwrap();
        store
            .begin_snapshot_restore("op-old-pending", "vol-1", "snap-b", 3, "identity-b")
            .await
            .unwrap();

        let cutoff = chv_common::now_unix_ms() - SNAPSHOT_RESTORE_RETENTION_MS - 1_000;
        {
            let conn = store.conn.lock().await;
            conn.execute(
                "UPDATE snapshot_restores SET updated_unix_ms = ?1 \
                 WHERE operation_id IN ('op-old-committed', 'op-old-pending')",
                params![cutoff],
            )
            .unwrap();
        }

        assert_eq!(
            store
                .probe_snapshot_restore("op-old-committed", "vol-1", "snap-a", 3)
                .await
                .unwrap(),
            None,
            "expired committed restore claims are not replay evidence even before pruning"
        );
        assert_eq!(
            store
                .begin_snapshot_restore("op-new", "vol-1", "snap-c", 3, "identity-c")
                .await
                .unwrap(),
            SnapshotRestoreBegin::Started
        );
        assert_eq!(
            store
                .probe_snapshot_restore("op-old-committed", "vol-1", "snap-a", 3)
                .await
                .unwrap(),
            None,
            "expired committed restore claims are pruned"
        );
        assert_eq!(
            store
                .begin_snapshot_restore(
                    "op-old-committed",
                    "vol-1",
                    "snap-reclaimed",
                    5,
                    "identity-reclaimed"
                )
                .await
                .unwrap(),
            SnapshotRestoreBegin::Started,
            "an expired operation id is reusable as a new operation"
        );
        assert_eq!(
            store
                .probe_snapshot_restore("op-old-pending", "vol-1", "snap-b", 3)
                .await
                .unwrap()
                .map(|claim| claim.state),
            Some(SnapshotRestoreBegin::Pending),
            "pending restore claims are never pruned because they are unresolved crash evidence"
        );
    }

    #[tokio::test]
    async fn snapshot_restore_store_upgrades_pre_identity_schema_and_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("old-stord.db");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute(
                "CREATE TABLE snapshot_restores (
                    operation_id TEXT PRIMARY KEY NOT NULL,
                    volume_id TEXT NOT NULL,
                    snapshot_name TEXT NOT NULL,
                    state TEXT NOT NULL CHECK (state IN ('pending', 'committed')),
                    created_unix_ms INTEGER NOT NULL,
                    updated_unix_ms INTEGER NOT NULL
                )",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO snapshot_restores \
                 (operation_id, volume_id, snapshot_name, state, created_unix_ms, updated_unix_ms) \
                 VALUES ('op-legacy', 'vol-1', 'snap-a', 'pending', 1, 1)",
                [],
            )
            .unwrap();
        }

        let store = SessionStore::new(&db).unwrap();
        let probe = store
            .probe_snapshot_restore("op-legacy", "vol-1", "snap-a", 3)
            .await;
        assert!(
            matches!(probe, Err(ChvError::Conflict { .. })),
            "legacy row with default generation must not authorize restore replay: {probe:?}"
        );
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute(
                "UPDATE snapshot_restores SET expected_generation = 3 \
                 WHERE operation_id = 'op-legacy'",
                [],
            )
            .unwrap();
        }
        let begin = store
            .begin_snapshot_restore("op-legacy", "vol-1", "snap-a", 3, "v1:fresh-identity")
            .await;
        match begin {
            Err(ChvError::Conflict { ref id, .. }) => assert!(
                id.contains("artifact identity changed"),
                "the empty-identity row must be rejected by the identity fence: {id}"
            ),
            other => panic!("legacy row with empty identity must not authorize restore: {other:?}"),
        }
        assert_eq!(
            store
                .begin_snapshot_restore("op-new", "vol-1", "snap-b", 3, "v1:fresh-identity")
                .await
                .unwrap(),
            SnapshotRestoreBegin::Started
        );
    }

    #[tokio::test]
    async fn volume_mutation_claim_lifecycle_and_parameter_binding() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(&dir.path().join("stord.db")).unwrap();
        assert_eq!(
            store
                .probe_volume_mutation("op-create", "vol-1", "create", "digest-a")
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            store
                .begin_volume_mutation("op-create", "vol-1", "create", "digest-a", 4096)
                .await
                .unwrap(),
            VolumeMutationBegin::Started
        );
        assert_eq!(
            store
                .begin_volume_mutation("op-create", "vol-1", "create", "digest-a", 4096)
                .await
                .unwrap(),
            VolumeMutationBegin::Pending,
            "a retry before commit observes Pending"
        );
        assert!(matches!(
            store
                .probe_volume_mutation("op-create", "vol-1", "create", "digest-b")
                .await,
            Err(ChvError::Conflict { .. })
        ));
        assert!(matches!(
            store
                .begin_volume_mutation("op-create", "vol-2", "create", "digest-a", 4096)
                .await,
            Err(ChvError::Conflict { .. })
        ));
        assert!(matches!(
            store
                .begin_volume_mutation("op-create", "vol-1", "create", "digest-a", 8192)
                .await,
            Err(ChvError::Conflict { .. })
        ));
        store.commit_volume_mutation("op-create").await.unwrap();
        let claim = store
            .probe_volume_mutation("op-create", "vol-1", "create", "digest-a")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claim.state, VolumeMutationBegin::Committed);
        assert_eq!(claim.requested_size_bytes, 4096);
        assert_eq!(
            store
                .begin_volume_mutation("op-create", "vol-1", "create", "digest-a", 4096)
                .await
                .unwrap(),
            VolumeMutationBegin::Committed
        );
        assert!(matches!(
            store.commit_volume_mutation("op-create").await,
            Err(ChvError::Conflict { .. })
        ));
        assert!(matches!(
            store.commit_volume_mutation("op-missing").await,
            Err(ChvError::Conflict { .. })
        ));
    }

    #[tokio::test]
    async fn volume_mutation_begin_prunes_only_expired_committed_claims() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(&dir.path().join("stord.db")).unwrap();
        store
            .begin_volume_mutation("op-old-committed", "vol-1", "create", "digest-a", 1)
            .await
            .unwrap();
        store
            .commit_volume_mutation("op-old-committed")
            .await
            .unwrap();
        store
            .begin_volume_mutation("op-old-pending", "vol-1", "create", "digest-b", 1)
            .await
            .unwrap();
        let cutoff = chv_common::now_unix_ms() - VOLUME_MUTATION_RETENTION_MS - 1_000;
        {
            let conn = store.conn.lock().await;
            conn.execute(
                "UPDATE volume_mutation_claims SET updated_unix_ms = ?1 \
                 WHERE operation_id IN ('op-old-committed', 'op-old-pending')",
                params![cutoff],
            )
            .unwrap();
        }
        store
            .begin_volume_mutation("op-new", "vol-1", "create", "digest-c", 1)
            .await
            .unwrap();
        assert_eq!(
            store
                .probe_volume_mutation("op-old-committed", "vol-1", "create", "digest-a")
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            store
                .probe_volume_mutation("op-old-pending", "vol-1", "create", "digest-b")
                .await
                .unwrap()
                .map(|claim| claim.state),
            Some(VolumeMutationBegin::Pending)
        );
    }
}

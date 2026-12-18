use crate::session::Session;
use chv_errors::ChvError;
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Mutex;

pub struct SessionStore {
    conn: Arc<Mutex<Connection>>,
}

/// Operation-scoped volume mutation kinds stored in the durable claim table.
pub const VOLUME_MUTATION_CREATE: &str = "create";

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
                PRIMARY KEY (volume_id, attachment_handle)
            )",
            [],
        )
        .map_err(|e| ChvError::Internal {
            reason: format!("sqlite init failed: {}", e),
        })?;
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
                "INSERT INTO sessions (volume_id, attachment_handle, vm_id, export_kind, export_path, runtime_status, backend_class)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(volume_id, attachment_handle) DO UPDATE SET
                   vm_id = excluded.vm_id,
                   export_kind = excluded.export_kind,
                   export_path = excluded.export_path,
                   runtime_status = excluded.runtime_status,
                   backend_class = excluded.backend_class",
                params![
                    session.volume_id,
                    session.attachment_handle,
                    session.vm_id.as_deref().unwrap_or(""),
                    session.export_kind,
                    session.export_path,
                    session.runtime_status,
                    session.backend_class,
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
                "SELECT volume_id, attachment_handle, vm_id, export_kind, export_path, runtime_status, backend_class FROM sessions"
            ).map_err(|e| ChvError::Internal { reason: format!("sqlite prepare failed: {}", e) })?;
            let rows = stmt
                .query_map([], |row| {
                    let vm_id: String = row.get(2)?;
                    let backend_class: String = row.get(6)?;
                    Ok(Session {
                        volume_id: row.get(0)?,
                        attachment_handle: row.get(1)?,
                        vm_id: if vm_id.is_empty() { None } else { Some(vm_id) },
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
            volume_id: volume_id.to_string(),
            attachment_handle: handle.to_string(),
            vm_id: Some("vm-1".to_string()),
            export_kind: "raw".to_string(),
            export_path: "/dev/null".to_string(),
            runtime_status: "open".to_string(),
            backend_class: "local".to_string(),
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

use crate::session::Session;
use chv_errors::ChvError;
use rusqlite::{params, Connection};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Mutex;

pub struct SessionStore {
    conn: Arc<Mutex<Connection>>,
}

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
}

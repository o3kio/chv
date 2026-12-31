use dashmap::DashMap;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

#[derive(Debug, Clone)]
pub struct Session {
    pub volume_id: String,
    pub vm_id: Option<String>,
    pub attachment_handle: String,
    /// ADR-053 O2b: backend-internal handle returned by `StorageBackend::open`.
    /// Empty for historical/synthetic sessions (fall back to
    /// `attachment_handle`). When an online attach supplies an explicit
    /// `attachment_id`, `attachment_handle` is that exact identity while
    /// backend attach/detach/close/health use this handle to resolve the
    /// carrier path.
    pub backend_handle: String,
    /// E08: owning copy operation id for `export_kind == "volume-copy"`
    /// sessions. `None` for ordinary open/disk sessions. The reaper's
    /// missing-task fallback must remove only the destroyed copy's session,
    /// never a newer copy's live session for the same volume.
    pub copy_id: Option<String>,
    pub export_kind: String,
    pub export_path: String,
    pub runtime_status: String,
    /// #946: the storage class the volume was last served under. Persisted so
    /// a restarted stord can repopulate the backend's copy-time class registry
    /// without reopening the volume.
    pub backend_class: String,
    /// ADR-053 O2b review: canonical resolved backend locator/path requested
    /// when this session was opened. Every OpenVolume replay shortcut compares
    /// this plus `open_options`/`device_policy`/export/identity/attachment
    /// state and fails closed with Conflict on any mismatch. Pre-upgrade rows
    /// default all three fields to empty and preserve legacy empty/absent
    /// attachment_id replay only; explicit-id replay stays strict.
    pub backend_locator: String,
    /// Canonical serialization of the requested open options map. Replay
    /// accepts a request omitting `seed_from` when this session recorded a
    /// non-empty initial seed source and all other options match; explicit
    /// conflicting or newly added `seed_from` still fails closed.
    pub open_options: String,
    /// Canonical serialization of the requested device policy.
    pub device_policy: String,
}

impl Session {
    /// The handle a storage backend expects for attach/detach/close/health.
    pub fn backend_handle(&self) -> &str {
        if self.backend_handle.is_empty() {
            &self.attachment_handle
        } else {
            &self.backend_handle
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SessionTable {
    inner: Arc<DashMap<(String, String), Session>>,
    /// Serializes volume mutations for the SAME volume across session
    /// open/close/attach/detach, snapshot/clone/restore, destroy, the
    /// operation-scoped Core create/provision path, and Core-managed
    /// destructive snapshot deletion. Keying the gate by volume keeps one
    /// volume's potentially long snapshot/clone/restore copy from blocking
    /// session traffic for unrelated volumes, while still making detached
    /// preflight plus the destructive side effect one critical section for
    /// the target volume. Weak entries keep the gate map bounded across
    /// volume churn; unrelated volumes do not block each other.
    mutation_gates: Arc<Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>>,
}

impl SessionTable {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(DashMap::new()),
            mutation_gates: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Hold across the complete check-and-mutate critical section for
    /// `volume_id`, including session create/remove/retarget and Core-managed
    /// snapshot publication/deletion or create/provision side effects. Gates
    /// are per volume so copy-heavy operations on one volume do not stall
    /// session traffic for other volumes on the node.
    pub async fn mutation_guard(&self, volume_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let gate = {
            let mut gates = match self.mutation_gates.lock() {
                Ok(gates) => gates,
                Err(poisoned) => poisoned.into_inner(),
            };
            // Reclaim entries whose last waiter/guard has dropped. Holding a
            // Weak here means an idle table stays bounded across volume churn.
            gates.retain(|_, weak| weak.strong_count() > 0);
            if let Some(existing) = gates.get(volume_id).and_then(Weak::upgrade) {
                existing
            } else {
                let gate = Arc::new(tokio::sync::Mutex::new(()));
                gates.insert(volume_id.to_string(), Arc::downgrade(&gate));
                gate
            }
        };
        gate.lock_owned().await
    }

    pub fn upsert(&self, session: Session) {
        self.inner.insert(
            (session.volume_id.clone(), session.attachment_handle.clone()),
            session,
        );
    }

    pub fn remove(&self, volume_id: &str, handle: &str) -> Option<Session> {
        self.inner
            .remove(&(volume_id.to_string(), handle.to_string()))
            .map(|(_, v)| v)
    }

    pub fn get(&self, volume_id: &str, handle: &str) -> Option<Session> {
        self.inner
            .get(&(volume_id.to_string(), handle.to_string()))
            .map(|r| r.clone())
    }

    pub fn find_by_volume_and_path(&self, volume_id: &str, path: &str) -> Option<Session> {
        self.inner
            .iter()
            .find(|r| r.value().volume_id == volume_id && r.value().export_path == path)
            .map(|r| r.clone())
    }

    pub fn list(&self) -> Vec<Session> {
        self.inner.iter().map(|r| r.clone()).collect()
    }

    /// Remove the copy session owned by `copy_id` for `volume_id` (E08
    /// reaper fallback when the in-memory copy task is gone). Scoped to the
    /// exact copy: a stale destroy for an earlier copy must not drop a newer
    /// live copy session/fence for the same volume.
    pub fn remove_copy_sessions(&self, volume_id: &str, copy_id: &str) {
        self.inner.retain(|_, session| {
            !(session.volume_id == volume_id
                && session.export_kind == "volume-copy"
                && session.copy_id.as_deref() == Some(copy_id))
        });
    }

    /// Any session for `volume_id`, regardless of handle/path. Used by the
    /// E08 copy to refuse a volume that is already open (the CP is expected
    /// to detach before invoking `CopyVolume`) and by `OpenVolume` to fail
    /// closed while a copy session is live.
    pub fn find_by_volume(&self, volume_id: &str) -> Option<Session> {
        self.inner
            .iter()
            .find(|r| r.value().volume_id == volume_id)
            .map(|r| r.clone())
    }

    pub fn update_vm_id(
        &self,
        volume_id: &str,
        handle: &str,
        vm_id: Option<String>,
        runtime_status: String,
    ) -> bool {
        if let dashmap::mapref::entry::Entry::Occupied(mut entry) = self
            .inner
            .entry((volume_id.to_string(), handle.to_string()))
        {
            let session = entry.get_mut();
            session.vm_id = vm_id;
            session.runtime_status = runtime_status;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_session(volume_id: &str, handle: &str) -> Session {
        Session {
            backend_handle: String::new(),
            volume_id: volume_id.to_string(),
            vm_id: None,
            attachment_handle: handle.to_string(),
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

    #[test]
    fn session_upsert_and_get() {
        let table = SessionTable::new();
        let s = dummy_session("vol-1", "h1");
        table.upsert(s.clone());
        let got = table.get("vol-1", "h1").unwrap();
        assert_eq!(got.volume_id, "vol-1");
    }

    #[test]
    fn session_remove_missing_is_none() {
        let table = SessionTable::new();
        assert!(table.remove("vol-1", "h1").is_none());
    }

    #[test]
    fn remove_copy_sessions_is_scoped_to_the_exact_copy_id() {
        let table = SessionTable::new();
        let copy_session = |volume_id: &str, copy_id: &str, handle: &str| Session {
            backend_handle: String::new(),
            volume_id: volume_id.to_string(),
            vm_id: None,
            attachment_handle: handle.to_string(),
            copy_id: Some(copy_id.to_string()),
            export_kind: "volume-copy".to_string(),
            export_path: "/dev/null".to_string(),
            runtime_status: "copying".to_string(),
            backend_class: "local".to_string(),

            backend_locator: String::new(),
            open_options: String::new(),
            device_policy: String::new(),
        };
        table.upsert(copy_session("vol-1", "copy-old", "h-old"));
        table.upsert(copy_session("vol-1", "copy-new", "h-new"));
        let mut disk = dummy_session("vol-1", "h-disk");
        disk.export_kind = "raw".to_string();
        table.upsert(disk);

        table.remove_copy_sessions("vol-1", "copy-old");
        assert!(table.get("vol-1", "h-old").is_none());
        assert!(
            table.get("vol-1", "h-new").is_some(),
            "a newer copy's session fence must survive a stale destroy"
        );
        assert!(table.get("vol-1", "h-disk").is_some());

        table.remove_copy_sessions("vol-1", "copy-old");
        assert!(
            table.get("vol-1", "h-new").is_some(),
            "replaying the old destroy is idempotent and still copy-scoped"
        );
    }

    #[test]
    fn session_list_returns_all() {
        let table = SessionTable::new();
        table.upsert(dummy_session("vol-1", "h1"));
        table.upsert(dummy_session("vol-2", "h2"));
        assert_eq!(table.list().len(), 2);
    }

    #[test]
    fn session_idempotency_overwrite() {
        let table = SessionTable::new();
        table.upsert(dummy_session("vol-1", "h1"));
        table.upsert(Session {
            backend_handle: String::new(),
            runtime_status: "attached".to_string(),
            ..dummy_session("vol-1", "h1")
        });
        assert_eq!(table.get("vol-1", "h1").unwrap().runtime_status, "attached");
    }

    #[test]
    fn session_find_by_volume_and_path() {
        let table = SessionTable::new();
        let mut s = dummy_session("vol-1", "h1");
        s.export_path = "/data/vol-1.img".to_string();
        table.upsert(s);
        assert!(table
            .find_by_volume_and_path("vol-1", "/data/vol-1.img")
            .is_some());
        assert!(table
            .find_by_volume_and_path("vol-1", "/data/other.img")
            .is_none());
    }

    #[test]
    fn session_update_vm_id() {
        let table = SessionTable::new();
        table.upsert(dummy_session("vol-1", "h1"));
        let updated = table.update_vm_id(
            "vol-1",
            "h1",
            Some("vm-123".to_string()),
            "attached".to_string(),
        );
        assert!(updated);
        let got = table.get("vol-1", "h1").unwrap();
        assert_eq!(got.vm_id, Some("vm-123".to_string()));
        assert_eq!(got.runtime_status, "attached");
    }

    #[test]
    fn session_update_vm_id_missing_is_noop() {
        let table = SessionTable::new();
        let updated = table.update_vm_id(
            "vol-1",
            "h1",
            Some("vm-123".to_string()),
            "attached".to_string(),
        );
        assert!(!updated);
        assert!(table.get("vol-1", "h1").is_none());
    }

    #[tokio::test]
    async fn mutation_guard_serializes_same_volume_and_allows_other_volumes() {
        let table = SessionTable::new();
        let first = table.mutation_guard("vol-1").await;
        // Another volume is independent while vol-1 is held.
        let other = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            table.mutation_guard("vol-2"),
        )
        .await
        .expect("an unrelated volume must not be blocked by vol-1's gate");
        drop(other);
        let table_for_wait = table.clone();
        let waiter = tokio::spawn(async move {
            let _guard = table_for_wait.mutation_guard("vol-1").await;
        });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(
            !waiter.is_finished(),
            "same-volume mutation must wait for the gate"
        );
        drop(first);
        waiter.await.unwrap();
    }
}

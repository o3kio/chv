use crate::migration::journal::{
    JournalPhase, MigrationJournal, SourceRecord, MIGRATION_JOURNAL_SCHEMA_VERSION,
};
use chv_errors::ChvError;
use dashmap::DashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::watch;

/// Phase of a disk migration as tracked by the stord service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationPhase {
    Pending,
    BulkCopy,
    DirtySync,
    /// Pause-first mode (issue #394, Option C): waiting for the VM pause
    /// BEFORE bulk copy — no source byte has been read yet.
    PausedPreCopy,
    PausedFinalSync,
    Completed,
    Failed,
}

impl From<MigrationPhase> for JournalPhase {
    fn from(phase: MigrationPhase) -> Self {
        match phase {
            MigrationPhase::Pending => Self::Pending,
            MigrationPhase::BulkCopy => Self::BulkCopy,
            MigrationPhase::DirtySync => Self::DirtySync,
            MigrationPhase::PausedPreCopy => Self::PausedPreCopy,
            MigrationPhase::PausedFinalSync => Self::PausedFinalSync,
            MigrationPhase::Completed => Self::Completed,
            MigrationPhase::Failed => Self::Failed,
        }
    }
}

impl From<JournalPhase> for MigrationPhase {
    fn from(phase: JournalPhase) -> Self {
        match phase {
            JournalPhase::Pending => Self::Pending,
            JournalPhase::BulkCopy => Self::BulkCopy,
            JournalPhase::DirtySync => Self::DirtySync,
            JournalPhase::PausedPreCopy => Self::PausedPreCopy,
            JournalPhase::PausedFinalSync => Self::PausedFinalSync,
            JournalPhase::Completed => Self::Completed,
            JournalPhase::Failed => Self::Failed,
        }
    }
}

/// Mutable state for an active migration task.
#[derive(Debug, Clone)]
pub struct MigrationTaskState {
    pub phase: MigrationPhase,
    pub convergence_round: u32,
    pub dirty_blocks_remaining: u64,
    pub bytes_transferred: u64,
    pub total_bytes: u64,
    pub needs_vm_pause: bool,
    pub error_message: String,
    /// `"<algo>:<hex>"` rendering of the full-volume digest the sender
    /// computed at finalize (empty until then). Observability for the
    /// destination-verification handshake (issue #392); the raw digest
    /// never leaves the wire format's versioned encoding.
    pub finalize_volume_digest: String,
}

/// An active disk migration tracked by the stord service.
///
/// The background `MigrationSender` task updates `state` as it progresses,
/// and RPC handlers read `state` to service `GetDiskMigrationStatus` requests.
/// The `pause_tx` channel is used by `ResumeDiskMigration` to signal the
/// sender that the VM has been paused and it may proceed with `FinalSync`.
///
/// When a migration journal is attached (issue #1057), every phase/checkpoint
/// transition is durably persisted as a versioned source record. Generation
/// increments on each write and lets restart recovery tell an older record
/// from a newer one.
#[derive(Debug)]
pub struct MigrationTask {
    pub volume_id: String,
    pub handle: String,
    pub dest_endpoint: String,
    pub state: tokio::sync::RwLock<MigrationTaskState>,
    pub pause_tx: watch::Sender<bool>,
    migration_id: Option<String>,
    pause_first: bool,
    journal: Option<Arc<MigrationJournal>>,
    /// Serializes state-snapshot + journal-write pairs so concurrent
    /// checkpoint callers cannot persist generations out of order.
    persist_lock: tokio::sync::Mutex<()>,
    generation: AtomicU64,
    journal_enabled: AtomicBool,
}

impl MigrationTask {
    pub fn new(
        volume_id: String,
        handle: String,
        dest_endpoint: String,
    ) -> (Arc<Self>, watch::Receiver<bool>) {
        Self::new_inner(volume_id, handle, dest_endpoint, None, false, None)
    }

    /// Create a task wired to the durable migration journal (issue #1057).
    pub fn new_with_journal(
        volume_id: String,
        handle: String,
        dest_endpoint: String,
        migration_id: String,
        pause_first: bool,
        journal: Arc<MigrationJournal>,
    ) -> (Arc<Self>, watch::Receiver<bool>) {
        Self::new_inner(
            volume_id,
            handle,
            dest_endpoint,
            Some(migration_id),
            pause_first,
            Some(journal),
        )
    }

    /// Rehydrate a source task from a durable journal record after a restart.
    ///
    /// The returned task has the same identity/checkpoint and a journal
    /// attachment so a recovery transition (active -> terminal Failed) is
    /// persisted with the next generation. The pause channel has no live
    /// sender; recovered tasks are terminal and `resume_disk_migration`
    /// treats a failed send on a terminal task as a benign no-op.
    pub fn from_source_record(record: SourceRecord, journal: Arc<MigrationJournal>) -> Arc<Self> {
        let (pause_tx, _pause_rx) = watch::channel(false);
        let state = MigrationTaskState {
            phase: record.phase.into(),
            convergence_round: record.convergence_round,
            dirty_blocks_remaining: record.dirty_blocks_remaining,
            bytes_transferred: record.bytes_transferred,
            total_bytes: record.total_bytes,
            needs_vm_pause: record.needs_vm_pause,
            error_message: record.error_message,
            finalize_volume_digest: record.finalize_volume_digest,
        };
        Arc::new(Self {
            volume_id: record.volume_id,
            handle: record.handle,
            dest_endpoint: record.peer_endpoint,
            state: tokio::sync::RwLock::new(state),
            pause_tx,
            migration_id: Some(record.migration_id),
            pause_first: record.pause_first,
            journal: Some(journal),
            persist_lock: tokio::sync::Mutex::new(()),
            generation: AtomicU64::new(record.generation),
            journal_enabled: AtomicBool::new(true),
        })
    }

    fn new_inner(
        volume_id: String,
        handle: String,
        dest_endpoint: String,
        migration_id: Option<String>,
        pause_first: bool,
        journal: Option<Arc<MigrationJournal>>,
    ) -> (Arc<Self>, watch::Receiver<bool>) {
        let (pause_tx, pause_rx) = watch::channel(false);
        let task = Arc::new(Self {
            volume_id,
            handle,
            dest_endpoint,
            state: tokio::sync::RwLock::new(MigrationTaskState {
                phase: MigrationPhase::Pending,
                convergence_round: 0,
                dirty_blocks_remaining: 0,
                bytes_transferred: 0,
                total_bytes: 0,
                needs_vm_pause: false,
                error_message: String::new(),
                finalize_volume_digest: String::new(),
            }),
            pause_tx,
            migration_id,
            pause_first,
            journal,
            persist_lock: tokio::sync::Mutex::new(()),
            generation: AtomicU64::new(0),
            journal_enabled: AtomicBool::new(true),
        });
        (task, pause_rx)
    }

    /// Mark the task as failed with the given error message (synchronous
    /// best-effort path used by non-async closures/tests).
    pub fn mark_failed(&self, message: String) {
        match self.state.try_write() {
            Ok(mut state) => {
                state.phase = MigrationPhase::Failed;
                state.error_message = message;
                // Terminal: no pause wait is pending anymore (#582) —
                // the same clearing the sender does at `Completed`.
                state.needs_vm_pause = false;
            }
            Err(_) => {
                tracing::warn!(
                    volume_id = %self.volume_id,
                    "failed to acquire task lock to mark failed"
                );
            }
        }
    }

    /// Mark the task failed and persist the terminal checkpoint.
    pub async fn fail(&self, message: String) -> Result<(), ChvError> {
        self.checkpoint(|state| {
            state.phase = MigrationPhase::Failed;
            state.error_message = message;
            state.needs_vm_pause = false;
        })
        .await
    }

    /// Disable further journal writes for this task. Called before removing a
    /// rejected trigger's phantom record so an in-flight persist cannot
    /// resurrect it after removal.
    pub fn disable_journal(&self) {
        self.journal_enabled.store(false, Ordering::SeqCst);
    }

    /// Persist the current state as a new durable generation.
    pub async fn persist_current(&self) -> Result<(), ChvError> {
        if self.journal.is_none() {
            return Ok(());
        }
        let _persist_guard = self.persist_lock.lock().await;
        let record = {
            let state = self.state.read().await;
            self.build_record(&state)
        };
        match record {
            Some(record) => self.persist_built(record).await,
            None => Ok(()),
        }
    }

    /// Mutate the task state and durably persist the new checkpoint.
    ///
    /// The state lock is released before the journal write so status readers
    /// are never blocked on disk I/O. With no journal attached (unit/integ
    /// tests constructing `MigrationTask::new`), this is a plain state update.
    pub async fn checkpoint<F>(&self, mutate: F) -> Result<(), ChvError>
    where
        F: FnOnce(&mut MigrationTaskState),
    {
        let _persist_guard = if self.journal.is_some() {
            Some(self.persist_lock.lock().await)
        } else {
            None
        };
        let record = {
            let mut state = self.state.write().await;
            mutate(&mut state);
            if self.journal.is_some() {
                self.build_record(&state)
            } else {
                None
            }
        };
        match record {
            Some(record) => self.persist_built(record).await,
            None => Ok(()),
        }
    }

    fn build_record(&self, state: &MigrationTaskState) -> Option<SourceRecord> {
        let migration_id = self.migration_id.as_ref()?;
        Some(SourceRecord {
            schema_version: MIGRATION_JOURNAL_SCHEMA_VERSION,
            migration_id: migration_id.clone(),
            generation: 0,
            volume_id: self.volume_id.clone(),
            handle: self.handle.clone(),
            peer_endpoint: self.dest_endpoint.clone(),
            phase: state.phase.into(),
            convergence_round: state.convergence_round,
            dirty_blocks_remaining: state.dirty_blocks_remaining,
            bytes_transferred: state.bytes_transferred,
            total_bytes: state.total_bytes,
            needs_vm_pause: state.needs_vm_pause,
            pause_first: self.pause_first,
            error_message: state.error_message.clone(),
            finalize_volume_digest: state.finalize_volume_digest.clone(),
            updated_at_unix_ms: chv_common::now_unix_ms(),
        })
    }

    async fn persist_built(&self, mut record: SourceRecord) -> Result<(), ChvError> {
        let Some(journal) = self.journal.as_ref() else {
            return Ok(());
        };
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        record.generation = generation;
        let enabled = &self.journal_enabled;
        journal
            .persist_source_if(&record, || enabled.load(Ordering::SeqCst))
            .await
    }
}

/// Thread-safe table of active disk migrations.
#[derive(Debug, Clone, Default)]
pub struct MigrationTaskTable {
    inner: Arc<DashMap<String, Arc<MigrationTask>>>,
}

impl MigrationTaskTable {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(DashMap::new()),
        }
    }

    pub fn insert(&self, migration_id: String, task: Arc<MigrationTask>) {
        self.inner.insert(migration_id, task);
    }

    pub fn get(&self, migration_id: &str) -> Option<Arc<MigrationTask>> {
        self.inner.get(migration_id).map(|entry| entry.clone())
    }

    pub fn remove(&self, migration_id: &str) -> Option<Arc<MigrationTask>> {
        self.inner.remove(migration_id).map(|(_, task)| task)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_table_insert_and_get() {
        let table = MigrationTaskTable::new();
        let (task, _rx) = MigrationTask::new(
            "vol-1".to_string(),
            "handle-1".to_string(),
            "http://dest:50052".to_string(),
        );
        table.insert("mig-1".to_string(), task.clone());
        let got = table.get("mig-1").unwrap();
        assert_eq!(got.volume_id, "vol-1");
    }

    #[test]
    fn task_table_remove_missing_is_none() {
        let table = MigrationTaskTable::new();
        assert!(table.remove("mig-1").is_none());
    }

    #[tokio::test]
    async fn task_pause_channel_signals() {
        let (task, mut pause_rx) = MigrationTask::new(
            "vol-1".to_string(),
            "handle-1".to_string(),
            "http://dest:50052".to_string(),
        );
        assert!(!*pause_rx.borrow());
        task.pause_tx.send(true).unwrap();
        assert!(*pause_rx.borrow_and_update());
    }

    #[tokio::test]
    async fn journal_checkpoints_increment_generation() {
        use crate::migration::journal::JournalRecord;
        let dir = tempfile::tempdir().unwrap();
        let journal = Arc::new(MigrationJournal::for_runtime_dir(dir.path()));
        let (task, _rx) = MigrationTask::new_with_journal(
            "vol-1".to_string(),
            "handle-1".to_string(),
            "https://dest:50052".to_string(),
            "dm-vol-1-abc".to_string(),
            true,
            journal.clone(),
        );
        task.checkpoint(|state| state.total_bytes = 4096)
            .await
            .unwrap();
        task.checkpoint(|state| {
            state.phase = MigrationPhase::DirtySync;
            state.convergence_round = 2;
            state.dirty_blocks_remaining = 3;
        })
        .await
        .unwrap();
        let records = journal.load_all().await.unwrap();
        let JournalRecord::Source(record) = &records[0] else {
            panic!("expected source record");
        };
        assert_eq!(record.generation, 2);
        assert_eq!(record.phase, JournalPhase::DirtySync);
        assert_eq!(record.convergence_round, 2);
        assert_eq!(record.dirty_blocks_remaining, 3);
        assert!(record.pause_first);
    }

    #[tokio::test]
    async fn disabled_journal_does_not_write() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Arc::new(MigrationJournal::for_runtime_dir(dir.path()));
        let (task, _rx) = MigrationTask::new_with_journal(
            "vol-1".to_string(),
            "handle-1".to_string(),
            "https://dest:50052".to_string(),
            "dm-vol-1-abc".to_string(),
            false,
            journal.clone(),
        );
        task.disable_journal();
        task.fail("rejected".to_string()).await.unwrap();
        assert!(journal.load_all().await.unwrap().is_empty());
    }
}

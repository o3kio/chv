//! NodeCache compatibility projection after Core execution (M2.2b).
//!
//! `ProjectingCoreRuntime` wraps the single Core effector (M2.2a) and, after a
//! Succeeded (`Ok(None)`) outcome, projects the authoritative desired state
//! into NodeCache so the legacy compatibility surface stays readable **without**
//! the Reconciler acting as a second authority (in core-managed mode the
//! Reconciler is constructed observe-only — `Reconciler::new_observe_only`,
//! M2.3 — so it cannot mutate NodeCache or the provider at all).
//!
//! Projection is strictly downstream of Core execution and must never change an
//! executor outcome:
//! - a request that is not the canonical envelope is warned and skipped;
//! - a runtime error or non-`None` result is returned unmodified;
//! - a projection or cache-save failure is warned and skipped;
//! - the returned `Result` is always exactly what `inner.execute` returned.

use crate::cache::NodeCache;
use cellhv_core_executor::{CoreVmRuntime, RuntimeFailure};
use cellhv_core_operations::{
    AuthorityActorError, AuthorityHandle, CanonicalRequest, ErrorClass, MutationCommand,
    OperationJournalEntry,
};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::{Mutex, Notify};
use tracing::{error, warn};

/// Maximum repair attempts before a pending destination projection is
/// dead-lettered in the durable marker (retained for inspection/restart, never
/// silently discarded).
const REPAIR_MAX_ATTEMPTS: u32 = 6;
/// Initial transient-error backoff for projection repairs.
const REPAIR_INITIAL_BACKOFF_MS: u64 = 100;
/// Backoff cap for projection repairs and marker persistence retries.
const REPAIR_MAX_BACKOFF_MS: u64 = 30_000;

/// Wraps a single Core effector and projects Succeeded outcomes into NodeCache.
///
/// The inner runtime performs every real side effect (M2.2a); this wrapper only
/// adds the compatibility projection + cache persistence that follow a
/// Succeeded terminal outcome. Multiple [`ProjectingCoreRuntime`] instances
/// sharing one `cache`/`cache_path` serialize projection+save through the cache
/// mutex.
pub struct ProjectingCoreRuntime {
    inner: Arc<dyn CoreVmRuntime>,
    cache: Arc<Mutex<NodeCache>>,
    cache_path: PathBuf,
    /// Bound durable Core authority, captured alongside the inner runtime so
    /// post-execution projection can read the authoritative VM definition
    /// (including runtime-persisted `observed_power_state`) instead of
    /// projecting the request's stale/Unknown definition.
    authority: Arc<std::sync::Mutex<Option<AuthorityHandle>>>,
    /// Destination migrations whose post-success authoritative read or
    /// durable-generation lookup failed, or whose projection was a
    /// lower-generation no-op. The executor outcome is already Succeeded and
    /// is never rewritten; each projection gap is retried independently in the
    /// background and persisted in a sibling marker file so a restart can
    /// repair it.
    pending_repairs: Arc<Mutex<PendingRepairState>>,
    repair_load_error: Arc<std::sync::Mutex<Option<String>>>,
    repair_wake: Arc<Notify>,
    repair_scheduled: Arc<AtomicBool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingDestinationProjection {
    operation_id: String,
    vm_id: String,
    #[serde(default)]
    generation: Option<String>,
    updated_at: String,
    updated_by: String,
    #[serde(default)]
    attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next_attempt_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dead_letter_at: Option<String>,
    /// In-memory only: projection was applied and saved, but the marker has
    /// not yet been durably updated to remove the completed obligation.
    #[serde(skip)]
    completed: bool,
}

impl PendingDestinationProjection {
    fn new(
        operation_id: String,
        vm_id: String,
        generation: Option<String>,
        updated_at: String,
        updated_by: String,
    ) -> Self {
        Self {
            operation_id,
            vm_id,
            generation,
            updated_at,
            updated_by,
            attempts: 0,
            next_attempt_at_ms: None,
            last_error: None,
            dead_letter_at: None,
            completed: false,
        }
    }

    fn is_dead_lettered(&self) -> bool {
        self.dead_letter_at.is_some()
    }
}

#[derive(Default)]
struct PendingRepairState {
    items: Vec<PendingDestinationProjection>,
    persist_dirty: bool,
    persist_attempts: u32,
    persist_next_attempt_at_ms: Option<u64>,
    last_persist_error: Option<String>,
}

impl PendingRepairState {
    fn has_active_items(&self) -> bool {
        self.items
            .iter()
            .any(|item| !item.completed && !item.is_dead_lettered())
    }

    fn persisted_items(&self) -> Vec<PendingDestinationProjection> {
        self.items
            .iter()
            .filter(|item| !item.completed)
            .cloned()
            .collect()
    }
}

enum RepairAttemptOutcome {
    Applied,
    Remove,
    DeadLetter(String),
    Retry(String),
    NoAuthority,
}

enum RepairWorkerAction {
    Process(Vec<String>),
    Sleep(u64),
    WakeOnly,
}

fn now_unix_ms_u64() -> u64 {
    u64::try_from(chv_common::now_unix_ms()).unwrap_or(0)
}

fn repair_backoff_ms(attempts: u32, initial_ms: u64, max_ms: u64) -> u64 {
    let exponent = attempts.saturating_sub(1).min(16);
    initial_ms
        .saturating_mul(1u64 << exponent)
        .min(max_ms)
        .max(1)
}

fn projection_repair_marker_path(cache_path: &Path) -> PathBuf {
    cache_path.with_extension("projection-pending.json")
}

fn sync_parent_directory(path: &Path) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::File::open(parent)?.sync_all()
}

fn quarantine_pending_repair_marker(path: &Path) -> Option<PathBuf> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let file_name = path.file_name()?.to_string_lossy();
    let quarantine = parent.join(format!("{}.corrupt-{}", file_name, uuid::Uuid::new_v4()));
    match fs::rename(path, &quarantine) {
        Ok(()) => {
            if let Err(error) = sync_parent_directory(path) {
                warn!(
                    path = %parent.display(),
                    error = %error,
                    "projection: could not sync directory after quarantining pending-repair marker"
                );
            }
            Some(quarantine)
        }
        Err(error) => {
            error!(
                path = %path.display(),
                error = %error,
                "projection: could not quarantine pending-repair marker; preserving original file"
            );
            None
        }
    }
}

/// Load the durable pending-repair marker. A corrupt or unreadable marker is
/// quarantined (renamed, never deleted) and its error is surfaced rather than
/// silently discarding the repair obligation.
fn load_pending_repairs(cache_path: &Path) -> (PendingRepairState, Option<String>) {
    let path = projection_repair_marker_path(cache_path);
    match std::fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice::<Vec<PendingDestinationProjection>>(&bytes) {
            Ok(items) => (
                PendingRepairState {
                    items,
                    ..Default::default()
                },
                None,
            ),
            Err(error) => {
                let quarantined = quarantine_pending_repair_marker(&path);
                let message = format!(
                    "unreadable/corrupt pending-repair marker {}: {error}; quarantined={:?}",
                    path.display(),
                    quarantined
                );
                error!(
                    path = %path.display(),
                    quarantine = ?quarantined,
                    error = %error,
                    "projection: quarantined corrupt pending-repair marker; obligation retained for operator recovery"
                );
                (PendingRepairState::default(), Some(message))
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            (PendingRepairState::default(), None)
        }
        Err(error) => {
            let quarantined = quarantine_pending_repair_marker(&path);
            let message = format!(
                "could not read pending-repair marker {}: {error}; quarantined={:?}",
                path.display(),
                quarantined
            );
            error!(
                path = %path.display(),
                quarantine = ?quarantined,
                error = %error,
                "projection: unreadable pending-repair marker quarantined/preserved; obligation not discarded"
            );
            (PendingRepairState::default(), Some(message))
        }
    }
}

/// Atomically replace the pending-repair marker (temp file + fsync + rename)
/// so a crash mid-write cannot leave a truncated marker that startup would
/// quarantine, losing the post-success projection repair obligation.
fn write_pending_repairs_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let file_name = path.file_name().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "pending-repair marker path has no file name",
        )
    })?;
    let temp_path = parent.join(format!(
        ".{}.{}.tmp",
        file_name.to_string_lossy(),
        uuid::Uuid::new_v4()
    ));
    let result = (|| {
        let mut temp = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp_path)?;
        temp.write_all(bytes)?;
        temp.flush()?;
        temp.sync_all()?;
        fs::rename(&temp_path, path)?;
        sync_parent_directory(path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

fn persist_pending_repairs(
    cache_path: &Path,
    pending: &[PendingDestinationProjection],
) -> Result<(), String> {
    let path = projection_repair_marker_path(cache_path);
    if pending.is_empty() {
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "could not remove pending-repair marker {}: {error}",
                    path.display()
                ));
            }
        }
        sync_parent_directory(&path).map_err(|error| {
            format!(
                "could not sync pending-repair marker directory {}: {error}",
                path.display()
            )
        })?;
        return Ok(());
    }
    let bytes = serde_json::to_vec_pretty(pending)
        .map_err(|error| format!("could not encode pending-repair marker: {error}"))?;
    write_pending_repairs_atomically(&path, &bytes).map_err(|error| {
        format!(
            "could not persist pending-repair marker {}: {error}",
            path.display()
        )
    })
}

fn try_persist_state(cache_path: &Path, state: &mut PendingRepairState) -> bool {
    let snapshot = state.persisted_items();
    match persist_pending_repairs(cache_path, &snapshot) {
        Ok(()) => {
            state.persist_dirty = false;
            state.persist_attempts = 0;
            state.persist_next_attempt_at_ms = None;
            state.last_persist_error = None;
            true
        }
        Err(error) => {
            state.persist_dirty = true;
            state.persist_attempts = state.persist_attempts.saturating_add(1);
            let delay = repair_backoff_ms(
                state.persist_attempts,
                REPAIR_INITIAL_BACKOFF_MS,
                REPAIR_MAX_BACKOFF_MS,
            );
            state.persist_next_attempt_at_ms = Some(now_unix_ms_u64().saturating_add(delay));
            state.last_persist_error = Some(error.clone());
            error!(
                error = %error,
                attempts = state.persist_attempts,
                retry_in_ms = delay,
                "projection: pending-repair marker persistence failed; in-memory obligation retained for retry"
            );
            false
        }
    }
}

fn record_repair_retry(item: &mut PendingDestinationProjection, error: String, now_ms: u64) {
    item.attempts = item.attempts.saturating_add(1);
    item.last_error = Some(error.clone());
    if item.attempts >= REPAIR_MAX_ATTEMPTS {
        let reason = format!(
            "repair attempts exhausted after {} attempts: {error}",
            item.attempts
        );
        item.dead_letter_at = Some(now_ms.to_string());
        item.next_attempt_at_ms = None;
        item.last_error = Some(reason.clone());
        error!(
            operation_id = %item.operation_id,
            vm_id = %item.vm_id,
            attempts = item.attempts,
            error = %reason,
            "projection repair exhausted attempts; dead-lettered obligation retained in marker"
        );
    } else {
        let delay = repair_backoff_ms(
            item.attempts,
            REPAIR_INITIAL_BACKOFF_MS,
            REPAIR_MAX_BACKOFF_MS,
        );
        item.next_attempt_at_ms = Some(now_ms.saturating_add(delay));
        warn!(
            operation_id = %item.operation_id,
            vm_id = %item.vm_id,
            attempts = item.attempts,
            retry_in_ms = delay,
            error = %error,
            "projection repair failed transiently; will retry with backoff"
        );
    }
}

fn record_repair_dead_letter(item: &mut PendingDestinationProjection, reason: String, now_ms: u64) {
    item.attempts = item.attempts.saturating_add(1);
    item.last_error = Some(reason.clone());
    item.dead_letter_at = Some(now_ms.to_string());
    item.next_attempt_at_ms = None;
    error!(
        operation_id = %item.operation_id,
        vm_id = %item.vm_id,
        attempts = item.attempts,
        error = %reason,
        "projection repair hit a permanent/terminal failure; dead-lettered obligation retained in marker"
    );
}

/// Attempt one repair for a destination migration projection.
///
/// Classification is intentionally conservative:
/// - a permanently missing/deleted authoritative VM is dead-lettered in the
///   durable marker (the obligation is retained for operator recovery; an
///   already-Succeeded executor outcome is never rewritten),
/// - invalid or mismatched VM ids preserve the established cleanup behavior
///   and remove the obligation,
/// - authority/generation/save failures are transient and retried with capped
///   exponential backoff up to the attempt bound before dead-lettering.
///
/// Migration projections require the durable Core journal generation; a
/// failed/missing lookup never falls back to the small per-VM resource
/// version, and a lower-generation no-op is treated as an unsuccessful
/// attempt rather than refreshing/saving the cache.
async fn process_destination_repair(
    cache: &Arc<Mutex<NodeCache>>,
    cache_path: &Path,
    authority: &Arc<std::sync::Mutex<Option<AuthorityHandle>>>,
    item: &PendingDestinationProjection,
) -> RepairAttemptOutcome {
    let authority_handle = match authority.lock() {
        Ok(guard) => guard.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    };
    let Some(authority_handle) = authority_handle else {
        return RepairAttemptOutcome::NoAuthority;
    };
    let Ok(vm_id) = cellhv_core_types::VmId::new(item.vm_id.clone()) else {
        // Preserve the established invalid-id cleanup behavior.
        return RepairAttemptOutcome::Remove;
    };
    let definition = match authority_handle.vm(vm_id.clone()).await {
        Ok(definition) if definition.id == vm_id => definition,
        Ok(_) => {
            // Preserve the established wrong-vm-id cleanup behavior.
            return RepairAttemptOutcome::Remove;
        }
        Err(AuthorityActorError::Service(error)) if error.class() == ErrorClass::NotFound => {
            return RepairAttemptOutcome::DeadLetter(format!(
                "authoritative VM {} not found (permanently deleted?): {error}",
                vm_id.as_str()
            ));
        }
        Err(error) => {
            return RepairAttemptOutcome::Retry(format!(
                "authoritative VM read failed for {}: {error}",
                vm_id.as_str()
            ));
        }
    };
    // Destination migration projection/repair requires the durable Core
    // journal generation. Never fall back to the small per-VM resource
    // version; a failed/missing lookup retains the obligation for retry.
    let generations = match authority_handle.projection_generations().await {
        Ok(generations) => generations,
        Err(error) => {
            return RepairAttemptOutcome::Retry(format!(
                "durable projection generation query failed for {}: {error}",
                vm_id.as_str()
            ));
        }
    };
    let durable = generations
        .get(vm_id.as_str())
        .copied()
        .filter(|generation| *generation > 0)
        .map(|generation| generation.to_string());
    let Some(durable) = durable else {
        return RepairAttemptOutcome::Retry(format!(
            "durable projection generation missing for {}",
            vm_id.as_str()
        ));
    };
    let generation = match item.generation.as_deref() {
        Some(raw) => match raw.parse::<u64>() {
            Ok(value) if value > 0 => raw.to_string(),
            _ => {
                return RepairAttemptOutcome::Retry(format!(
                    "pending repair generation {raw:?} for {} is not a positive integer",
                    vm_id.as_str()
                ));
            }
        },
        None => durable,
    };
    let mut cache_guard = cache.lock().await;
    if !cache_guard.project_vm_with_generation(
        &definition,
        generation.clone(),
        item.updated_at.clone(),
        item.updated_by.clone(),
    ) {
        drop(cache_guard);
        return RepairAttemptOutcome::Retry(format!(
            "projection at generation {} for {} was a lower-generation no-op against the cache",
            generation,
            vm_id.as_str()
        ));
    }
    if let Err(error) = cache_guard.save(cache_path).await {
        drop(cache_guard);
        return RepairAttemptOutcome::Retry(format!(
            "NodeCache save failed after projecting {}: {error}",
            vm_id.as_str()
        ));
    }
    drop(cache_guard);
    RepairAttemptOutcome::Applied
}

async fn run_projection_repairs(
    cache: Arc<Mutex<NodeCache>>,
    cache_path: PathBuf,
    authority: Arc<std::sync::Mutex<Option<AuthorityHandle>>>,
    pending: Arc<Mutex<PendingRepairState>>,
    wake: Arc<Notify>,
    scheduled: Arc<AtomicBool>,
) {
    loop {
        let action = {
            let mut state = pending.lock().await;
            if state.persist_dirty {
                let now = now_unix_ms_u64();
                if state.persist_next_attempt_at_ms.unwrap_or(0) <= now
                    && try_persist_state(&cache_path, &mut state)
                {
                    state.items.retain(|item| !item.completed);
                }
            }
            let now = now_unix_ms_u64();
            let due_ids: Vec<String> = state
                .items
                .iter()
                .filter(|item| {
                    !item.completed
                        && !item.is_dead_lettered()
                        && item.next_attempt_at_ms.unwrap_or(0) <= now
                })
                .map(|item| item.operation_id.clone())
                .collect();
            let has_active = state.has_active_items();
            let dirty = state.persist_dirty;
            if due_ids.is_empty() && !has_active && !dirty {
                state.items.retain(|item| !item.completed);
                // Set scheduled=false while holding the queue lock so an
                // enqueue either lands before this check or schedules a new
                // worker after we release the lock.
                scheduled.store(false, Ordering::SeqCst);
                return;
            }
            let authority_available = match authority.lock() {
                Ok(guard) => guard.is_some(),
                Err(poisoned) => poisoned.into_inner().is_some(),
            };
            if due_ids.is_empty() {
                let mut wait_ms: Option<u64> = None;
                if dirty {
                    let remaining = state
                        .persist_next_attempt_at_ms
                        .unwrap_or(0)
                        .saturating_sub(now)
                        .max(1);
                    wait_ms = Some(wait_ms.map_or(remaining, |current| current.min(remaining)));
                }
                for item in state
                    .items
                    .iter()
                    .filter(|item| !item.completed && !item.is_dead_lettered())
                {
                    let remaining = item
                        .next_attempt_at_ms
                        .unwrap_or(0)
                        .saturating_sub(now)
                        .max(1);
                    wait_ms = Some(wait_ms.map_or(remaining, |current| current.min(remaining)));
                }
                match wait_ms {
                    Some(wait_ms) => RepairWorkerAction::Sleep(wait_ms),
                    None => RepairWorkerAction::WakeOnly,
                }
            } else if !authority_available {
                if dirty {
                    let remaining = state
                        .persist_next_attempt_at_ms
                        .unwrap_or(0)
                        .saturating_sub(now)
                        .max(1);
                    RepairWorkerAction::Sleep(remaining)
                } else {
                    // Do not burn attempts/CPU without an authority; bind
                    // notifies the worker when the authority becomes ready.
                    RepairWorkerAction::WakeOnly
                }
            } else {
                RepairWorkerAction::Process(due_ids)
            }
        };

        match action {
            RepairWorkerAction::Sleep(wait_ms) => {
                tokio::select! {
                    _ = wake.notified() => {}
                    _ = tokio::time::sleep(std::time::Duration::from_millis(wait_ms)) => {}
                }
            }
            RepairWorkerAction::WakeOnly => {
                wake.notified().await;
            }
            RepairWorkerAction::Process(due_ids) => {
                for operation_id in due_ids {
                    let current = {
                        let state = pending.lock().await;
                        state
                            .items
                            .iter()
                            .find(|item| {
                                item.operation_id == operation_id
                                    && !item.completed
                                    && !item.is_dead_lettered()
                            })
                            .cloned()
                    };
                    let Some(current) = current else {
                        continue;
                    };
                    let outcome =
                        process_destination_repair(&cache, &cache_path, &authority, &current).await;
                    if matches!(outcome, RepairAttemptOutcome::NoAuthority) {
                        break;
                    }
                    let mut state = pending.lock().await;
                    let now = now_unix_ms_u64();
                    match outcome {
                        RepairAttemptOutcome::NoAuthority => unreachable!(),
                        RepairAttemptOutcome::Applied => {
                            if let Some(item) = state
                                .items
                                .iter_mut()
                                .find(|item| item.operation_id == operation_id)
                            {
                                item.completed = true;
                                item.next_attempt_at_ms = None;
                                item.last_error = None;
                            }
                            if try_persist_state(&cache_path, &mut state) {
                                state.items.retain(|item| !item.completed);
                            }
                        }
                        RepairAttemptOutcome::Remove => {
                            state.items.retain(|item| item.operation_id != operation_id);
                            try_persist_state(&cache_path, &mut state);
                        }
                        RepairAttemptOutcome::DeadLetter(reason) => {
                            if let Some(item) = state
                                .items
                                .iter_mut()
                                .find(|item| item.operation_id == operation_id)
                            {
                                record_repair_dead_letter(item, reason, now);
                            }
                            try_persist_state(&cache_path, &mut state);
                        }
                        RepairAttemptOutcome::Retry(reason) => {
                            if let Some(item) = state
                                .items
                                .iter_mut()
                                .find(|item| item.operation_id == operation_id)
                            {
                                record_repair_retry(item, reason, now);
                            }
                            try_persist_state(&cache_path, &mut state);
                        }
                    }
                }
            }
        }
    }
}

impl ProjectingCoreRuntime {
    pub fn new(
        inner: Arc<dyn CoreVmRuntime>,
        cache: Arc<Mutex<NodeCache>>,
        cache_path: PathBuf,
    ) -> Self {
        let (pending_repairs, repair_load_error) = load_pending_repairs(&cache_path);
        Self {
            inner,
            cache,
            cache_path,
            authority: Arc::new(std::sync::Mutex::new(None)),
            pending_repairs: Arc::new(Mutex::new(pending_repairs)),
            repair_load_error: Arc::new(std::sync::Mutex::new(repair_load_error)),
            repair_wake: Arc::new(Notify::new()),
            repair_scheduled: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Surface a corrupt/unreadable pending-repair marker load error (the
    /// original marker is quarantined, never silently deleted).
    pub fn pending_repair_load_error(&self) -> Option<String> {
        match self.repair_load_error.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Return the latest durable marker persistence error, if any. The
    /// in-memory repair obligation remains pending and is retried until the
    /// marker write/remove succeeds.
    pub async fn pending_repair_persistence_error(&self) -> Option<String> {
        self.pending_repairs.lock().await.last_persist_error.clone()
    }

    pub async fn pending_repair_persistence_dirty(&self) -> bool {
        self.pending_repairs.lock().await.persist_dirty
    }

    fn bound_authority(&self) -> Option<AuthorityHandle> {
        match self.authority.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Resolve the durable lifecycle generation for a VM from the Core
    /// operation journal when the operation's request metadata does not carry
    /// an explicit generation. The Core `resource_version` is only a small
    /// per-VM CAS counter and must never lower a converged CP generation.
    async fn durable_projection_generation(
        &self,
        operation_id: &cellhv_core_types::OperationId,
        vm_id: &cellhv_core_types::VmId,
    ) -> Option<String> {
        let authority = self.bound_authority()?;
        match authority.projection_generations().await {
            Ok(generations) => generations
                .get(vm_id.as_str())
                .filter(|generation| **generation > 0)
                .map(|generation| generation.to_string()),
            Err(error) => {
                warn!(
                    operation_id = %operation_id,
                    vm_id = %vm_id.as_str(),
                    error = %error,
                    "projection: durable projection generation could not be read"
                );
                None
            }
        }
    }

    async fn resolve_projection_generation(
        &self,
        operation_id: &cellhv_core_types::OperationId,
        vm_id: &cellhv_core_types::VmId,
        explicit: Option<String>,
        fallback: impl FnOnce() -> String,
    ) -> String {
        if let Some(explicit) = explicit {
            return explicit;
        }
        if let Some(durable) = self
            .durable_projection_generation(operation_id, vm_id)
            .await
        {
            return durable;
        }
        // Non-migration commands retain their historical fallback (the
        // destination migration lane below never uses this fallback).
        fallback()
    }

    /// Destination migration projection/repair requires the durable Core
    /// journal generation. The lookup is fail-closed: unavailable or missing
    /// journal state is an error, never the small per-VM `resource_version`.
    async fn resolve_destination_projection_generation(
        &self,
        operation_id: &cellhv_core_types::OperationId,
        vm_id: &cellhv_core_types::VmId,
        explicit: Option<String>,
    ) -> Result<String, String> {
        let authority = self.bound_authority().ok_or_else(|| {
            format!(
                "operation {} destination projection requires a bound Core authority",
                operation_id
            )
        })?;
        let generations = authority.projection_generations().await.map_err(|error| {
            format!(
                "durable projection generation query failed for {}: {error}",
                vm_id.as_str()
            )
        })?;
        if !generations
            .get(vm_id.as_str())
            .is_some_and(|generation| *generation > 0)
        {
            return Err(format!(
                "durable projection generation missing for {}",
                vm_id.as_str()
            ));
        }
        match explicit {
            Some(raw) => match raw.parse::<u64>() {
                Ok(value) if value > 0 => Ok(raw),
                _ => Err(format!(
                    "migration projection generation {raw:?} for {} is not a positive integer",
                    vm_id.as_str()
                )),
            },
            None => Ok(generations[vm_id.as_str()].to_string()),
        }
    }

    fn ensure_repair_task(&self) {
        if self
            .repair_scheduled
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            self.repair_wake.notify_one();
            return;
        }
        let cache = Arc::clone(&self.cache);
        let cache_path = self.cache_path.clone();
        let authority = Arc::clone(&self.authority);
        let pending = Arc::clone(&self.pending_repairs);
        let wake = Arc::clone(&self.repair_wake);
        let scheduled = Arc::clone(&self.repair_scheduled);
        tokio::spawn(run_projection_repairs(
            cache, cache_path, authority, pending, wake, scheduled,
        ));
    }

    async fn enqueue_destination_projection_repair(
        &self,
        operation_id: &cellhv_core_types::OperationId,
        vm_id: &cellhv_core_types::VmId,
        generation: Option<String>,
        updated_at: String,
        updated_by: String,
    ) {
        let item = PendingDestinationProjection::new(
            operation_id.as_str().to_string(),
            vm_id.as_str().to_string(),
            generation,
            updated_at,
            updated_by,
        );
        {
            let mut state = self.pending_repairs.lock().await;
            if !state
                .items
                .iter()
                .any(|existing| existing.operation_id == item.operation_id)
            {
                state.items.push(item);
                // Persistence failure keeps the in-memory obligation pending
                // and schedules a background marker-write retry; it is never
                // treated as success.
                try_persist_state(&self.cache_path, &mut state);
            }
        }
        self.ensure_repair_task();
    }

    /// Resolve the post-execution authoritative VM definition for projection.
    ///
    /// The request definition is a pre-execution desired-state input: for a
    /// `CreateVm` it always carries `observed_power_state = Unknown` (the
    /// authority rejects any other value as client-controlled), while the
    /// runtime persists the actual observed state (`Created`/`Running`) through
    /// the bound authority. Projecting that request definition would overwrite
    /// truthful observed evidence with Unknown. Return `Some` only when a
    /// durable definition was actually read so callers can distinguish
    /// authoritative evidence from the best-effort request-definition fallback
    /// used when no authority is bound or the read fails. Authoritative reads
    /// are projected verbatim, including a legitimate fail-closed `Unknown`
    /// persisted by the runtime's observation refresh.
    async fn authoritative_vm_definition(
        &self,
        operation_id: &cellhv_core_types::OperationId,
        vm_id: &cellhv_core_types::VmId,
    ) -> Option<cellhv_core_types::VmDefinition> {
        let authority = self.bound_authority()?;
        match authority.vm(vm_id.clone()).await {
            Ok(definition) => Some(definition),
            Err(error) => {
                warn!(
                    operation_id = %operation_id,
                    vm_id = %vm_id.as_str(),
                    error = %error,
                    "projection: authoritative VM definition could not be read after execution"
                );
                None
            }
        }
    }

    async fn authoritative_definition(
        &self,
        operation_id: &cellhv_core_types::OperationId,
        request_definition: &cellhv_core_types::VmDefinition,
    ) -> Option<cellhv_core_types::VmDefinition> {
        let definition = self
            .authoritative_vm_definition(operation_id, &request_definition.id)
            .await?;
        if definition.id != request_definition.id {
            warn!(
                operation_id = %operation_id,
                expected_vm_id = %request_definition.id.as_str(),
                actual_vm_id = %definition.id.as_str(),
                "projection: authoritative VM definition id disagrees with the request; falling back to request definition"
            );
            return None;
        }
        Some(definition)
    }

    /// Parse the operation request into the canonical envelope, or `None` (with
    /// a warning) when it is not one. A malformed request never fails an
    /// already-executed op — it only means "no projection".
    fn surface_request(entry: &OperationJournalEntry) -> Option<CanonicalRequest> {
        match CanonicalRequest::try_from_value(&entry.request) {
            Ok(Some(request)) => Some(request),
            Ok(None) | Err(_) => {
                warn!(
                    operation_id = %entry.operation.id,
                    kind = ?entry.operation.kind,
                    "projection: operation request is not a canonical envelope; skipping compatibility projection"
                );
                // Defensive only: for a genuinely executed operation this branch
                // is unreachable — the inner runtime re-parses the same envelope
                // and fails closed as `InvalidRequest` before any side effect.
                // It guards against a future inner that does not re-parse.
                None
            }
        }
    }

    /// Project one Succeeded terminal outcome into the VM axis of NodeCache.
    ///
    /// This is best-effort by construction: every step is infallible for the
    /// executor (no error is returned to the scheduler), so the only failure
    /// surface left is the cache save, which the caller handles with warn+skip.
    ///
    /// Returns `true` when a cache mutation was applied (the caller then
    /// persists); `false` when nothing changed — a no-op arm (Update/Attach/
    /// Detach), a power-op on a VM with no projected fragment, or an envelope
    /// whose VM id disagrees with the durable operation id — in which case no
    /// save happens and the returned `Result` is still unchanged.
    async fn project(
        &self,
        entry: &OperationJournalEntry,
        request: &CanonicalRequest,
        result: Option<&serde_json::Value>,
    ) -> bool {
        // Row 1: standalone data-volume create is volume-subject and must
        // never project onto the VM axis. Record the observed volume
        // generation in the compatibility cache without inventing an open
        // handle (the create is provision-only and born unattached).
        if let MutationCommand::CreateVolume {
            volume_id,
            source_generation,
            ..
        } = &request.command
        {
            let Some(operation_volume) = entry.operation.volume_id() else {
                warn!(
                    operation_id = %entry.operation.id,
                    "projection: CreateVolume operation has no volume subject; skipping volume projection"
                );
                return false;
            };
            if operation_volume.as_str() != volume_id.as_str() {
                warn!(
                    operation_id = %entry.operation.id,
                    command_volume_id = %volume_id.as_str(),
                    operation_volume_id = %operation_volume.as_str(),
                    "projection: canonical CreateVolume volume id disagrees with the durable operation; skipping projection"
                );
                return false;
            }
            let generation = entry
                .request_metadata
                .as_ref()
                .and_then(|metadata| metadata.legacy_generation)
                .map(|generation| generation.to_string())
                .unwrap_or_else(|| source_generation.get().to_string());
            let mut cache = self.cache.lock().await;
            cache.observe_generation("volume", volume_id.as_str(), generation);
            cache.volume_handles.remove(volume_id.as_str());
            return true;
        }
        // #1080: a standalone data-volume delete is volume-subject and has no
        // VM to converge, but the compatibility cache still retains the
        // volume's local facts (fragment, attachment, handle, generation).
        // Forget them so telemetry stops reporting a destroyed backing store.
        if let MutationCommand::DeleteVolume { volume_id, .. } = &request.command {
            let Some(operation_volume) = entry.operation.volume_id() else {
                warn!(
                    operation_id = %entry.operation.id,
                    "projection: DeleteVolume operation has no volume subject; skipping volume projection"
                );
                return false;
            };
            if operation_volume.as_str() != volume_id.as_str() {
                warn!(
                    operation_id = %entry.operation.id,
                    command_volume_id = %volume_id.as_str(),
                    operation_volume_id = %operation_volume.as_str(),
                    "projection: canonical DeleteVolume volume id disagrees with the durable operation; skipping projection"
                );
                return false;
            }
            let mut cache = self.cache.lock().await;
            cache.forget_volume(volume_id.as_str());
            return true;
        }
        // Row 16 / B3: standalone volume resize is volume-subject and has no
        // VM axis to converge. The compatibility cache records the new
        // observed volume generation without inventing an open handle or
        // attachment. A stopped-attached resize keeps the existing attachment
        // projection untouched (never hot-plugged); the VM sees the grown
        // capacity at its next boot.
        if let MutationCommand::ResizeVolume {
            volume_id,
            source_generation,
            attached_vm_id,
            size_bytes,
            ..
        } = &request.command
        {
            let Some(operation_volume) = entry.operation.volume_id() else {
                warn!(
                    operation_id = %entry.operation.id,
                    "projection: ResizeVolume operation has no volume subject; skipping volume projection"
                );
                return false;
            };
            if operation_volume.as_str() != volume_id.as_str() {
                warn!(
                    operation_id = %entry.operation.id,
                    command_volume_id = %volume_id.as_str(),
                    operation_volume_id = %operation_volume.as_str(),
                    "projection: canonical ResizeVolume volume id disagrees with the durable operation; skipping projection"
                );
                return false;
            }
            let generation = entry
                .request_metadata
                .as_ref()
                .and_then(|metadata| metadata.legacy_generation)
                .map(|generation| generation.to_string())
                .unwrap_or_else(|| source_generation.get().to_string());
            let capacity_bytes = result
                .and_then(|payload| payload.get("capacity_bytes"))
                .and_then(|value| value.as_u64())
                .unwrap_or(*size_bytes);
            let mut cache = self.cache.lock().await;
            cache.observe_generation("volume", volume_id.as_str(), generation);
            cache.project_resize_volume_capacity(
                volume_id.as_str(),
                attached_vm_id.as_ref().map(|vm_id| vm_id.as_str()),
                capacity_bytes,
            );
            return true;
        }
        // Only VM-subject operations project onto the VM axis. A volume-subject
        // snapshot/clone has no VM to converge and must never call
        // `command.vm_id()` unconditionally.
        let Some(authoritative_id) = entry.operation.vm_id() else {
            return false;
        };
        // The durable journal's operation VM id is authoritative for which VM the
        // effector acted on (the executor keys every side effect on it). The
        // envelope command must agree; if it does not, the request row is
        // internally inconsistent and projecting to either id could hit the
        // wrong VM — so warn and skip rather than write a wrong-axis entry.
        let envelope_id = request.command.vm_id();
        if envelope_id != Some(authoritative_id) {
            warn!(
                operation_id = %entry.operation.id,
                envelope_vm_id = ?envelope_id,
                operation_vm_id = ?authoritative_id,
                "projection: canonical envelope VM id disagrees with the durable operation; skipping projection"
            );
            return false;
        }
        let vm_id = authoritative_id.as_str();
        let (updated_at, updated_by) = attribution(entry);
        // #860: a legacy control-plane lifecycle carries its own monotonic
        // generation in the durable request metadata. That is the value the
        // control plane compares against `vm_desired_state.desired_generation`,
        // so the projection (and telemetry derived from it) must report it
        // instead of the unrelated Core `resource_version`.
        let legacy_generation = entry
            .request_metadata
            .as_ref()
            .and_then(|metadata| metadata.legacy_generation)
            .map(|generation| generation.to_string());
        match &request.command {
            MutationCommand::CreateVm { definition } => {
                let projected_definition = self
                    .authoritative_definition(&entry.operation.id, definition)
                    .await
                    .unwrap_or_else(|| definition.clone());
                let generation = self
                    .resolve_projection_generation(
                        &entry.operation.id,
                        authoritative_id,
                        legacy_generation,
                        || definition.resource_version.get().to_string(),
                    )
                    .await;
                let mut cache = self.cache.lock().await;
                cache.project_vm_with_generation(
                    &projected_definition,
                    generation,
                    updated_at,
                    updated_by,
                );
                true
            }
            MutationCommand::DeleteVm { .. } => {
                let mut cache = self.cache.lock().await;
                cache.remove_vm_state(vm_id);
                true
            }
            MutationCommand::StartVm { .. } | MutationCommand::RebootVm { .. } => {
                let mut cache = self.cache.lock().await;
                if !cache.get_fragment("vm", vm_id).is_some() {
                    warn!(
                        vm_id,
                        kind = ?request.command.kind(),
                        "projection: no VM fragment to update after start/reboot — was the startup rebuild skipped?"
                    );
                    false
                } else {
                    if let Some(generation) = legacy_generation {
                        cache.observe_vm_generation(vm_id, generation);
                    }
                    cache.update_vm_power_state(vm_id, "Running", "Running");
                    true
                }
            }
            MutationCommand::StopVm { .. } => {
                let mut cache = self.cache.lock().await;
                if !cache.get_fragment("vm", vm_id).is_some() {
                    warn!(
                        vm_id,
                        kind = ?request.command.kind(),
                        "projection: no VM fragment to update after stop — was the startup rebuild skipped?"
                    );
                    false
                } else {
                    if let Some(generation) = legacy_generation {
                        cache.observe_vm_generation(vm_id, generation);
                    }
                    cache.update_vm_power_state(vm_id, "Stopped", "Stopped");
                    true
                }
            }
            MutationCommand::PauseVm { .. } => {
                let mut cache = self.cache.lock().await;
                if !cache.get_fragment("vm", vm_id).is_some() {
                    warn!(
                        vm_id,
                        kind = ?request.command.kind(),
                        "projection: no VM fragment to update after pause — was the startup rebuild skipped?"
                    );
                    false
                } else {
                    if let Some(generation) = legacy_generation {
                        cache.observe_vm_generation(vm_id, generation);
                    }
                    cache.update_vm_power_state(vm_id, "Paused", "Paused");
                    true
                }
            }
            MutationCommand::ResumeVm { .. } => {
                let mut cache = self.cache.lock().await;
                if !cache.get_fragment("vm", vm_id).is_some() {
                    warn!(
                        vm_id,
                        kind = ?request.command.kind(),
                        "projection: no VM fragment to update after resume — was the startup rebuild skipped?"
                    );
                    false
                } else {
                    if let Some(generation) = legacy_generation {
                        cache.observe_vm_generation(vm_id, generation);
                    }
                    cache.update_vm_power_state(vm_id, "Running", "Running");
                    true
                }
            }
            // E07: a dynamic attach/detach changes the VM's durable topology,
            // so the compatibility projection must apply it to the VM
            // fragment and attachment axis — never leave the cache claiming
            // the old disk set (a stale fragment would fail-open the
            // buffered-I/O migration check for a just-attached nfs disk).
            MutationCommand::AttachVolume {
                vm_id, attachment, ..
            } => {
                let mut cache = self.cache.lock().await;
                cache.project_attach_disk(vm_id.as_str(), attachment)
            }
            MutationCommand::DetachVolume {
                vm_id, storage_ref, ..
            } => {
                let mut cache = self.cache.lock().await;
                cache.project_detach_disk(vm_id.as_str(), storage_ref)
            }
            // B1 (#1201): stopped-VM network attachment changes alter the
            // durable topology, so the compatibility projection must apply
            // them to the VM fragment and attachment axis.
            MutationCommand::AttachNetwork {
                vm_id, attachment, ..
            } => {
                let mut cache = self.cache.lock().await;
                cache.project_attach_network(vm_id.as_str(), attachment)
            }
            MutationCommand::DetachNetwork {
                vm_id,
                attachment_id,
            } => {
                let mut cache = self.cache.lock().await;
                cache.project_detach_network(vm_id.as_str(), attachment_id)
            }
            MutationCommand::ReplaceNetworkAttachment {
                vm_id,
                attachment_id,
                attachment,
            } => {
                let mut cache = self.cache.lock().await;
                cache.project_replace_network_attachment(vm_id.as_str(), attachment_id, attachment)
            }
            MutationCommand::UpdateVm { definition, .. } => {
                let projected_definition = self
                    .authoritative_definition(&entry.operation.id, definition)
                    .await
                    .unwrap_or_else(|| definition.clone());
                let generation = self
                    .resolve_projection_generation(
                        &entry.operation.id,
                        authoritative_id,
                        legacy_generation,
                        || definition.resource_version.get().to_string(),
                    )
                    .await;
                let mut cache = self.cache.lock().await;
                cache.project_vm_update_with_generation(
                    &projected_definition,
                    generation,
                    updated_at,
                    updated_by,
                );
                true
            }
            // Issue #1246: source success forgets the migrated VM from the
            // local compatibility projection (fragment, power, attachments,
            // telemetry) so a stale source row cannot keep reporting; the
            // durable source intent/fence in Core is untouched. Destination
            // success projects the authoritative post-activation definition
            // (promoted Running/Running at the advanced version) so telemetry
            // and attachment evidence converge on the destination.
            MutationCommand::MigrateVm { role, .. } => match role {
                cellhv_core_types::MigrationRole::Source => {
                    let mut cache = self.cache.lock().await;
                    cache.forget_vm_projection(vm_id);
                    true
                }
                cellhv_core_types::MigrationRole::Destination => {
                    let Some(projected_definition) = self
                        .authoritative_vm_definition(&entry.operation.id, authoritative_id)
                        .await
                    else {
                        warn!(
                            operation_id = %entry.operation.id,
                            vm_id,
                            "projection: authoritative destination VM definition unavailable after successful migration; scheduling durable repair without changing the Succeeded outcome"
                        );
                        self.enqueue_destination_projection_repair(
                            &entry.operation.id,
                            authoritative_id,
                            legacy_generation.clone(),
                            updated_at.clone(),
                            updated_by.clone(),
                        )
                        .await;
                        return false;
                    };
                    let generation = match self
                        .resolve_destination_projection_generation(
                            &entry.operation.id,
                            authoritative_id,
                            legacy_generation.clone(),
                        )
                        .await
                    {
                        Ok(generation) => generation,
                        Err(error) => {
                            warn!(
                                operation_id = %entry.operation.id,
                                vm_id,
                                error = %error,
                                "projection: destination migration durable generation unavailable; scheduling durable repair without changing the Succeeded outcome"
                            );
                            self.enqueue_destination_projection_repair(
                                &entry.operation.id,
                                authoritative_id,
                                legacy_generation,
                                updated_at,
                                updated_by,
                            )
                            .await;
                            return false;
                        }
                    };
                    let applied = {
                        let mut cache = self.cache.lock().await;
                        cache.project_vm_with_generation(
                            &projected_definition,
                            generation.clone(),
                            updated_at.clone(),
                            updated_by.clone(),
                        )
                    };
                    if !applied {
                        warn!(
                            operation_id = %entry.operation.id,
                            vm_id,
                            generation = %generation,
                            "projection: destination migration projection was a lower-generation no-op; retaining durable repair obligation without saving as refreshed"
                        );
                        self.enqueue_destination_projection_repair(
                            &entry.operation.id,
                            authoritative_id,
                            legacy_generation,
                            updated_at,
                            updated_by,
                        )
                        .await;
                        return false;
                    }
                    true
                }
            },
            // Out-of-RC-lifecycle in M2.2a: these fail closed as Unsupported and
            // never reach a Succeeded outcome; if one somehow does, the
            // projection is a no-op (nothing to converge) rather than a failure.
            MutationCommand::SnapshotVm { .. }
            | MutationCommand::RestoreSnapshot { .. }
            | MutationCommand::SnapshotVolume { .. }
            | MutationCommand::CloneVolume { .. }
            | MutationCommand::DeleteVolume { .. }
            | MutationCommand::DeleteVolumeSnapshot { .. }
            | MutationCommand::CreateVolume { .. }
            | MutationCommand::ResizeVolume { .. }
            | MutationCommand::RestoreVolume { .. }
            | MutationCommand::CancelMigration { .. }
            | MutationCommand::InjectNmiVm { .. }
            | MutationCommand::AttachIsoMedia { .. }
            | MutationCommand::DetachIsoMedia { .. }
            | MutationCommand::UpdateBootOrder { .. } => false,
        }
    }
}

/// Derived `updated_at`/`updated_by` attribution for a projection, taken from
/// the operation's durable request metadata when present.
fn attribution(entry: &OperationJournalEntry) -> (String, String) {
    match entry.request_metadata.as_ref() {
        Some(metadata) => {
            let requested_by = if metadata.requested_by.trim().is_empty() {
                "core".to_string()
            } else {
                metadata.requested_by.clone()
            };
            (metadata.request_unix_ms.to_string(), requested_by)
        }
        None => (chv_common::now_unix_ms().to_string(), "core".to_string()),
    }
}

#[async_trait::async_trait]
impl CoreVmRuntime for ProjectingCoreRuntime {
    async fn bind_migration_authority(&self, authority: AuthorityHandle) {
        match self.authority.lock() {
            Ok(mut guard) => {
                *guard = Some(authority.clone());
            }
            Err(poisoned) => {
                *poisoned.into_inner() = Some(authority.clone());
            }
        }
        self.inner.bind_migration_authority(authority).await;
        let has_pending = {
            let state = self.pending_repairs.lock().await;
            state.has_active_items() || state.persist_dirty
        };
        if has_pending {
            self.ensure_repair_task();
        }
    }

    async fn execute(
        &self,
        entry: OperationJournalEntry,
    ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
        let request = Self::surface_request(&entry);
        let outcome = self.inner.execute(entry.clone()).await?;
        // Projection runs on the Succeeded path (`Ok(None)`) for every
        // command, and additionally on `Ok(Some(_))` for the explicit
        // commands whose successful execution carries a non-null result but
        // still changes projected desired state (online attach/resize). An
        // `Err(_)` returns early above; no outcome is ever rewritten.
        let should_project = match &outcome {
            None => true,
            Some(_) => request
                .as_ref()
                .is_some_and(|request| command_projects_non_none_result(&request.command)),
        };
        if should_project {
            if let Some(request) = request {
                // Persist only when the projection actually mutated the cache
                // (no-op arms and malformed/skipped projections leave no trace;
                // saving them would just write a redundant snapshot). A save
                // failure must not change the already-validated outcome.
                if self.project(&entry, &request, outcome.as_ref()).await {
                    let cache = self.cache.lock().await;
                    if let Err(error) = cache.save(&self.cache_path).await {
                        warn!(
                            operation_id = %entry.operation.id,
                            error = %error,
                            "NodeCache projection save failed; cache stays stale in-memory"
                        );
                    }
                }
            }
        }
        Ok(outcome)
    }
}

/// Explicit per-command policy for projecting a non-null (`Ok(Some)`) Core
/// result. Online attach/resize return an evidence payload while still
/// changing durable desired state that the compatibility cache (and online
/// resize's attachment evidence lookup) must observe immediately. Every
/// other command keeps the historical rule: only `Ok(None)` projects.
fn command_projects_non_none_result(command: &MutationCommand) -> bool {
    matches!(
        command,
        MutationCommand::AttachVolume { .. }
            | MutationCommand::AttachNetwork { .. }
            | MutationCommand::ResizeVolume { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use cellhv_core_types::{
        BootSpec, ComputeSpec, HostId, IdempotencyKey, MigrationId, MigrationMode, MigrationRole,
        ObservedPowerState, Operation, OperationId, OperationKind, OperationRequestMetadata,
        OperationStatus, RequestedPowerState, ResourceVersion, VmDefinition, VmId,
    };
    use std::collections::{BTreeSet, VecDeque};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Programmable test double for the inner runtime.
    struct StubRuntime {
        outcomes: std::sync::Mutex<
            VecDeque<std::result::Result<Option<serde_json::Value>, RuntimeFailure>>,
        >,
        calls: AtomicUsize,
    }

    impl StubRuntime {
        fn new(
            outcomes: Vec<std::result::Result<Option<serde_json::Value>, RuntimeFailure>>,
        ) -> Self {
            Self {
                outcomes: std::sync::Mutex::new(outcomes.into()),
                calls: AtomicUsize::new(0),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait::async_trait]
    impl CoreVmRuntime for StubRuntime {
        async fn execute(
            &self,
            _operation: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.outcomes
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Ok(None))
        }
    }

    fn definition(vm_id: &str) -> VmDefinition {
        VmDefinition {
            balloon: None,
            id: VmId::new(vm_id).unwrap(),

            display_name: None,
            description: None,
            labels: std::collections::BTreeMap::new(),
            name: format!("{vm_id}-guest"),
            boot: BootSpec::new("/kernel").unwrap(),
            compute: ComputeSpec::new(2, 1024).unwrap(),
            storage: vec![],
            networks: vec![],
            requested_power_state: RequestedPowerState::Stopped,
            observed_power_state: ObservedPowerState::Unknown,
            resource_version: ResourceVersion::ONE,
            cloud_init_userdata: None,
            hypervisor_tuning: None,
            vsock: None,
            platform: None,
            media: Vec::new(),
            boot_order: Vec::new(),
        }
    }

    fn entry(
        kind: OperationKind,
        vm_id: &str,
        request: serde_json::Value,
    ) -> OperationJournalEntry {
        OperationJournalEntry {
            operation: Operation {
                id: OperationId::new("op-1").unwrap(),
                kind,
                subject: cellhv_core_types::OperationSubject::Vm(VmId::new(vm_id).unwrap()),
                status: OperationStatus::Succeeded,
                request_fingerprint: "fingerprint".to_string(),
                attempt_count: 1,
                max_attempts: 3,
            },
            request,
            result: None,
            error: None,
            request_metadata: Some(OperationRequestMetadata {
                requested_by: "requester-1".to_string(),
                external_operation_id: "external-1".to_string(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            }),
            recovery_assessment: None,
            update_vm_effect: None,
            update_vm_platform_assigned: None,
        }
    }

    fn envelope(command: MutationCommand) -> serde_json::Value {
        serde_json::json!({
            "command": command,
            "expected_vm_version": 1,
        })
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        cache: Arc<tokio::sync::Mutex<NodeCache>>,
        cache_path: std::path::PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        // Normalize the temp dir to 0700 regardless of the host umask: the
        // authority-lock and Core fresh-parent checks reject group/other-
        // writable parents, and `tempfile::tempdir()` honors the umask.
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let cache_path = dir.path().join("cache.json");
        Fixture {
            _dir: dir,
            cache: Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1"))),
            cache_path,
        }
    }

    /// Test double that models the Core runtime's observed-power-state
    /// persistence through the bound authority. On success it writes the
    /// configured observed state before returning `Ok(None)`, matching
    /// `CloudHypervisorCoreRuntime`'s create/boot/power paths.
    struct AuthorityObservingRuntime {
        authority: std::sync::Mutex<Option<AuthorityHandle>>,
        observed: ObservedPowerState,
        fail: bool,
        calls: AtomicUsize,
    }

    impl AuthorityObservingRuntime {
        fn succeeding(observed: ObservedPowerState) -> Self {
            Self {
                authority: std::sync::Mutex::new(None),
                observed,
                fail: false,
                calls: AtomicUsize::new(0),
            }
        }

        fn failing() -> Self {
            Self {
                authority: std::sync::Mutex::new(None),
                observed: ObservedPowerState::Unknown,
                fail: true,
                calls: AtomicUsize::new(0),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait::async_trait]
    impl CoreVmRuntime for AuthorityObservingRuntime {
        async fn bind_migration_authority(&self, authority: AuthorityHandle) {
            *self.authority.lock().unwrap() = Some(authority);
        }

        async fn execute(
            &self,
            operation: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                return Err(RuntimeFailure::RuntimeUnavailable);
            }
            let vm_id = operation.operation.require_vm_id().unwrap().clone();
            let authority = self.authority.lock().unwrap().clone();
            if let Some(authority) = authority {
                authority
                    .persist_observed_vm_state(vm_id, self.observed)
                    .await
                    .unwrap();
            }
            Ok(None)
        }
    }

    /// Spawn a real authority with one accepted `CreateVm` operation and
    /// return the journal entry so the wrapper can execute it directly.
    async fn create_authority_fixture(
        operation_id: &str,
        definition: VmDefinition,
    ) -> (
        tempfile::TempDir,
        AuthorityHandle,
        cellhv_core_operations::AuthorityActorJoin,
        OperationJournalEntry,
    ) {
        use cellhv_core_operations::{AuthorityActor, OperationService, SubmitMutation};
        use cellhv_core_types::HostIdentity;

        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let op_id = OperationId::new(operation_id).unwrap();
        let submission = SubmitMutation {
            operation_id: op_id.clone(),
            idempotency_scope: "test".to_string(),
            idempotency_key: IdempotencyKey::new(operation_id).unwrap(),
            expected_vm_version: Some(ResourceVersion::ONE),
            metadata: OperationRequestMetadata {
                requested_by: "integration-requester".to_string(),
                external_operation_id: format!("{operation_id}-external"),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            },
            command: MutationCommand::CreateVm { definition },
        };
        let mut service = OperationService::create_new(
            &dir.path().join("core.db"),
            &HostIdentity {
                id: cellhv_core_types::HostId::new("node-1").unwrap(),
                resource_version: ResourceVersion::ONE,
            },
        )
        .unwrap();
        service.submit(submission).unwrap();
        let (authority, join) = AuthorityActor::spawn(service, 32).unwrap();
        let entry = authority.operation(op_id).await.unwrap();
        (dir, authority, join, entry)
    }

    /// Spawn a real authority with a VM already created and observed Running,
    /// plus one accepted `UpdateVm` operation targeting that Running VM.
    async fn update_authority_fixture(
        operation_id: &str,
        create_definition: VmDefinition,
        update_definition: VmDefinition,
    ) -> (
        tempfile::TempDir,
        AuthorityHandle,
        cellhv_core_operations::AuthorityActorJoin,
        OperationJournalEntry,
    ) {
        use cellhv_core_operations::{AuthorityActor, OperationService, SubmitMutation};
        use cellhv_core_types::HostIdentity;

        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let create_op_id = OperationId::new(format!("{operation_id}-seed")).unwrap();
        let create_submission = SubmitMutation {
            operation_id: create_op_id.clone(),
            idempotency_scope: "test".to_string(),
            idempotency_key: IdempotencyKey::new(format!("{operation_id}-seed")).unwrap(),
            expected_vm_version: Some(ResourceVersion::ONE),
            metadata: OperationRequestMetadata {
                requested_by: "integration-requester".to_string(),
                external_operation_id: format!("{create_op_id}-external"),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            },
            command: MutationCommand::CreateVm {
                definition: create_definition.clone(),
            },
        };
        let mut service = OperationService::create_new(
            &dir.path().join("core.db"),
            &HostIdentity {
                id: cellhv_core_types::HostId::new("node-1").unwrap(),
                resource_version: ResourceVersion::ONE,
            },
        )
        .unwrap();
        // #1204 B4.2: running reserved live compute updates require the
        // explicit internal admission gates in tests.
        service.set_compute_reservation_support(true);
        service.set_live_compute_update_support(true);
        service.submit(create_submission).unwrap();
        service
            .persist_observed_vm_state(&create_definition.id, ObservedPowerState::Running)
            .unwrap();

        let update_op_id = OperationId::new(operation_id).unwrap();
        let update_submission = SubmitMutation {
            operation_id: update_op_id.clone(),
            idempotency_scope: "test".to_string(),
            idempotency_key: IdempotencyKey::new(operation_id).unwrap(),
            expected_vm_version: Some(create_definition.resource_version),
            metadata: OperationRequestMetadata {
                requested_by: "integration-requester".to_string(),
                external_operation_id: format!("{operation_id}-external"),
                request_unix_ms: 1_700_000_000_001,
                legacy_generation: None,
            },
            command: MutationCommand::UpdateVm {
                definition: update_definition,
            },
        };
        service.submit(update_submission).unwrap();
        let (authority, join) = AuthorityActor::spawn(service, 32).unwrap();
        let entry = authority.operation(update_op_id).await.unwrap();
        (dir, authority, join, entry)
    }

    fn migrate_command(role: MigrationRole, vm_id: &str) -> MutationCommand {
        MutationCommand::MigrateVm {
            migration_id: MigrationId::new("m-projection").unwrap(),
            vm_id: VmId::new(vm_id).unwrap(),
            role,
            peer_node_id: HostId::new("peer-node-2").unwrap(),
            mode: MigrationMode::SharedStorageMemory,
            expected_placement_generation: ResourceVersion::new(7).unwrap(),
            handoff_epoch: ResourceVersion::ONE,
            receiver_url: "tcp://10.0.0.2:49152".to_string(),
            destination_vm_definition: None,
            downtime_ms: None,
            timeout_s: None,
            timeout_strategy: None,
            connections: None,
            stream_security: 0,
            migration_tls_ca_sha256: String::new(),
        }
    }

    async fn running_authority_fixture(
        vm_id: &str,
        definition: VmDefinition,
        durable_generation: Option<u64>,
    ) -> (
        tempfile::TempDir,
        AuthorityHandle,
        cellhv_core_operations::AuthorityActorJoin,
    ) {
        running_authority_fixture_with_history(
            vm_id,
            definition,
            durable_generation,
            durable_generation,
            None,
        )
        .await
    }

    async fn running_authority_fixture_with_history(
        vm_id: &str,
        definition: VmDefinition,
        create_generation: Option<u64>,
        start_generation: Option<u64>,
        pause_generation: Option<u64>,
    ) -> (
        tempfile::TempDir,
        AuthorityHandle,
        cellhv_core_operations::AuthorityActorJoin,
    ) {
        use cellhv_core_operations::{AuthorityActor, OperationService, SubmitMutation};

        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let metadata = |generation: Option<u64>| OperationRequestMetadata {
            requested_by: "integration-requester".to_string(),
            external_operation_id: "external-seed".to_string(),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: generation,
        };
        let create_id = OperationId::new(format!("seed-{vm_id}-create")).unwrap();
        let mut service = OperationService::create_new(
            &dir.path().join("core.db"),
            &cellhv_core_types::HostIdentity {
                id: HostId::new("node-1").unwrap(),
                resource_version: ResourceVersion::ONE,
            },
        )
        .unwrap();
        service
            .submit(SubmitMutation {
                operation_id: create_id.clone(),
                idempotency_scope: "test".to_string(),
                idempotency_key: IdempotencyKey::new(create_id.as_str()).unwrap(),
                expected_vm_version: Some(ResourceVersion::ONE),
                metadata: metadata(create_generation),
                command: MutationCommand::CreateVm {
                    definition: definition.clone(),
                },
            })
            .unwrap();
        service
            .persist_observed_vm_state(&definition.id, ObservedPowerState::Running)
            .unwrap();
        let start_id = OperationId::new(format!("seed-{vm_id}-start")).unwrap();
        service
            .submit(SubmitMutation {
                operation_id: start_id.clone(),
                idempotency_scope: "test".to_string(),
                idempotency_key: IdempotencyKey::new(start_id.as_str()).unwrap(),
                expected_vm_version: Some(ResourceVersion::ONE),
                metadata: metadata(start_generation),
                command: MutationCommand::StartVm {
                    vm_id: definition.id.clone(),
                },
            })
            .unwrap();
        let current = service.vm(&definition.id).unwrap();
        assert_eq!(current.resource_version, ResourceVersion::new(2).unwrap());
        assert_eq!(current.requested_power_state, RequestedPowerState::Running);
        assert_eq!(current.observed_power_state, ObservedPowerState::Running);
        if let Some(generation) = pause_generation {
            let pause_id = OperationId::new(format!("seed-{vm_id}-pause")).unwrap();
            service
                .submit(SubmitMutation {
                    operation_id: pause_id.clone(),
                    idempotency_scope: "test".to_string(),
                    idempotency_key: IdempotencyKey::new(pause_id.as_str()).unwrap(),
                    expected_vm_version: Some(current.resource_version),
                    metadata: metadata(Some(generation)),
                    command: MutationCommand::PauseVm {
                        vm_id: definition.id.clone(),
                    },
                })
                .unwrap();
            let _ = service.vm(&definition.id).unwrap();
        }
        let (authority, join) = AuthorityActor::spawn(service, 32).unwrap();
        (dir, authority, join)
    }

    fn observed_storage_attachment() -> cellhv_core_types::StorageAttachmentRef {
        cellhv_core_types::StorageAttachmentRef {
            attachment_id: "disk-observed".to_string(),
            storage_ref: "vol-observed".to_string(),
            read_only: false,
            size_bytes: None,
            seed_from: None,
            backend_class: None,
            nfs_mount_path: None,
            nfs_fsid: None,
            image_type: None,
            migratable: None,
            direct: None,
            locator: None,
            qos: None,
        }
    }

    fn definition_with_volume(vm_id: &str, volume_id: &str) -> VmDefinition {
        let mut def = definition(vm_id);
        let mut disk = observed_storage_attachment();
        disk.attachment_id = format!("disk-{volume_id}");
        disk.storage_ref = volume_id.to_string();
        def.storage = vec![disk];
        def
    }

    #[tokio::test]
    async fn create_projection_uses_authoritative_running_observation_and_unblocks_online_resize() {
        let f = fixture();
        let mut def = definition("vm-observed");
        def.requested_power_state = RequestedPowerState::Running;
        def.observed_power_state = ObservedPowerState::Unknown;
        def.storage = vec![observed_storage_attachment()];
        let (_dir, authority, join, journal_entry) =
            create_authority_fixture("op-create-observed", def.clone()).await;
        let runtime = Arc::new(AuthorityObservingRuntime::succeeding(
            ObservedPowerState::Running,
        ));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            runtime.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        wrapper.bind_migration_authority(authority.clone()).await;

        let outcome = wrapper.execute(journal_entry).await.unwrap();
        assert!(outcome.is_none());
        assert_eq!(runtime.calls(), 1);
        assert_eq!(
            authority
                .vm(def.id.clone())
                .await
                .unwrap()
                .observed_power_state,
            ObservedPowerState::Running,
            "runtime must persist the truthful observed state in Core"
        );

        {
            let cache = f.cache.lock().await;
            let evidence = cache
                .vm_power_state_evidence("vm-observed")
                .expect("projected power evidence");
            assert_eq!(evidence.desired_power_state, "running");
            assert_eq!(
                evidence.observed_power_state, "running",
                "CreateVm projection must use the authoritative post-execution observation, not the request's Unknown"
            );
        }
        let persisted = NodeCache::load(&f.cache_path).await.unwrap();
        let persisted_evidence = persisted
            .vm_power_state_evidence("vm-observed")
            .expect("persisted power evidence");
        assert_eq!(persisted_evidence.observed_power_state, "running");

        // The exact Wave 8 online-resize gate reads its attachment power
        // evidence from this projection; it must no longer fail as unobserved.
        use chv_agent_runtime_ch::core_runtime::{ResizeAttachmentEvidence, VolumeInUseOracle};
        let oracle = crate::resources::NodeCacheVolumeInUse::new(f.cache.clone());
        let evidence = oracle
            .resize_online_attachment("vol-observed", "disk-observed")
            .await;
        match evidence {
            ResizeAttachmentEvidence::OnlineAttached {
                vm_id,
                attachment_id,
                desired_power_state,
                observed_power_state,
            } => {
                assert_eq!(vm_id, "vm-observed");
                assert_eq!(attachment_id, "disk-observed");
                assert_eq!(desired_power_state.as_deref(), Some("running"));
                assert_eq!(
                    observed_power_state.as_deref(),
                    Some("running"),
                    "online resize must observe the authoritative Running state"
                );
            }
            other => panic!("expected OnlineAttached evidence, got {other:?}"),
        }

        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn create_projection_preserves_genuinely_unobserved_state() {
        let f = fixture();
        let mut def = definition("vm-unobserved");
        def.requested_power_state = RequestedPowerState::Running;
        def.observed_power_state = ObservedPowerState::Unknown;
        let (_dir, authority, join, journal_entry) =
            create_authority_fixture("op-create-unobserved", def.clone()).await;
        let runtime = Arc::new(AuthorityObservingRuntime::succeeding(
            ObservedPowerState::Unknown,
        ));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            runtime,
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        wrapper.bind_migration_authority(authority.clone()).await;

        wrapper.execute(journal_entry).await.unwrap();

        let cache = f.cache.lock().await;
        let evidence = cache
            .vm_power_state_evidence("vm-unobserved")
            .expect("projected power evidence");
        assert_eq!(evidence.desired_power_state, "running");
        assert_eq!(
            evidence.observed_power_state, "unknown",
            "projection must not invent Running from requested state when Core has no observation"
        );
        drop(cache);

        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn failed_create_projection_does_not_fabricate_running() {
        let f = fixture();
        let mut def = definition("vm-failed");
        def.requested_power_state = RequestedPowerState::Running;
        def.observed_power_state = ObservedPowerState::Unknown;
        let (_dir, authority, join, journal_entry) =
            create_authority_fixture("op-create-failed", def.clone()).await;
        let runtime = Arc::new(AuthorityObservingRuntime::failing());
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            runtime,
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        wrapper.bind_migration_authority(authority.clone()).await;

        let outcome = wrapper.execute(journal_entry).await;
        assert!(matches!(outcome, Err(RuntimeFailure::RuntimeUnavailable)));
        {
            let cache = f.cache.lock().await;
            assert!(cache.get_fragment("vm", "vm-failed").is_none());
            assert!(cache.vm_power_state_evidence("vm-failed").is_none());
        }
        assert!(!f.cache_path.exists());
        assert_eq!(
            authority
                .vm(def.id.clone())
                .await
                .unwrap()
                .observed_power_state,
            ObservedPowerState::Unknown,
            "a failed create must leave Core observed state genuinely Unknown, not Running"
        );

        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn update_projection_authoritative_unknown_clears_cached_running() {
        let f = fixture();
        let mut create_def = definition("vm-update-unknown");
        create_def.requested_power_state = RequestedPowerState::Running;
        create_def.observed_power_state = ObservedPowerState::Unknown;
        create_def.compute = ComputeSpec::new_with_reservation(
            2,
            1024,
            None,
            None,
            Some(8),
            Some(8192),
            Some(cellhv_core_types::MemoryHotplugMethod::Acpi),
        )
        .unwrap();
        let mut update_def = create_def.clone();
        update_def.resource_version = ResourceVersion::new(2).unwrap();
        update_def.observed_power_state = ObservedPowerState::Running;
        update_def.compute = ComputeSpec::new_with_reservation(
            4,
            4096,
            None,
            None,
            Some(8),
            Some(8192),
            Some(cellhv_core_types::MemoryHotplugMethod::Acpi),
        )
        .unwrap();
        let (_dir, authority, join, journal_entry) =
            update_authority_fixture("op-update-unknown", create_def.clone(), update_def.clone())
                .await;

        let mut cached_running = create_def.clone();
        cached_running.observed_power_state = ObservedPowerState::Running;
        {
            let mut cache = f.cache.lock().await;
            cache.project_vm_with_generation(
                &cached_running,
                "1".to_string(),
                "core".to_string(),
                "core".to_string(),
            );
            assert_eq!(
                cache
                    .vm_power_state_evidence("vm-update-unknown")
                    .unwrap()
                    .observed_power_state,
                "running"
            );
        }

        // The UpdateVm was accepted while Core observed Running, then a
        // post-acceptance observation refresh legitimately marked the VM
        // Unknown before projection. Authoritative projection must carry that
        // fail-closed Unknown into the cache instead of preserving stale
        // Running evidence.
        let runtime = Arc::new(AuthorityObservingRuntime::succeeding(
            ObservedPowerState::Unknown,
        ));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            runtime.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        wrapper.bind_migration_authority(authority.clone()).await;
        wrapper.execute(journal_entry).await.unwrap();
        assert_eq!(runtime.calls(), 1);
        assert_eq!(
            authority
                .vm(create_def.id.clone())
                .await
                .unwrap()
                .observed_power_state,
            ObservedPowerState::Unknown
        );

        let cache = f.cache.lock().await;
        let evidence = cache
            .vm_power_state_evidence("vm-update-unknown")
            .expect("projected power evidence");
        assert_eq!(evidence.desired_power_state, "running");
        assert_eq!(
            evidence.observed_power_state, "unknown",
            "authoritative Core Unknown must clear stale cached Running"
        );
        let frag = cache.get_fragment("vm", "vm-update-unknown").unwrap();
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        assert_eq!((spec.cpus, spec.memory_bytes), (4, 4096));
        drop(cache);

        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn projection_falls_back_to_request_definition_when_authority_read_fails() {
        let f = fixture();
        let mut def = definition("vm-fallback");
        def.requested_power_state = RequestedPowerState::Running;
        def.observed_power_state = ObservedPowerState::Unknown;
        let (_dir, authority, join, journal_entry) =
            create_authority_fixture("op-create-fallback", def.clone()).await;
        authority.shutdown().await.unwrap();
        join.join().await.unwrap();

        let stub = Arc::new(StubRuntime::new(vec![Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub,
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        wrapper.bind_migration_authority(authority).await;
        wrapper.execute(journal_entry).await.unwrap();

        let cache = f.cache.lock().await;
        let evidence = cache
            .vm_power_state_evidence("vm-fallback")
            .expect("projected power evidence");
        assert_eq!(evidence.desired_power_state, "running");
        assert_eq!(
            evidence.observed_power_state, "unknown",
            "authority read failure must fall back fail-closed to the request definition, not invent Running"
        );
    }

    #[tokio::test]
    async fn projection_succeeded_projects_create_into_cache() {
        let f = fixture();
        let stub = Arc::new(StubRuntime::new(vec![Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        let outcome = wrapper
            .execute(entry(
                OperationKind::CreateVm,
                "vm-a",
                envelope(MutationCommand::CreateVm {
                    definition: definition("vm-a"),
                }),
            ))
            .await
            .unwrap();
        assert!(outcome.is_none());
        assert_eq!(stub.calls(), 1);
        let cache = f.cache.lock().await;
        assert!(cache.get_fragment("vm", "vm-a").is_some());
        assert_eq!(cache.get_generation("vm", "vm-a"), Some(&"1".to_string()));
        assert!(cache.vm_attachment_state("vm-a").is_some());
        let persisted = NodeCache::load(&f.cache_path).await.unwrap();
        assert!(persisted.get_fragment("vm", "vm-a").is_some());
        drop(cache);
    }

    #[tokio::test]
    async fn projection_runtime_errors_and_non_none_results_are_returned_unchanged() {
        // A runtime failure must propagate with no projection.
        let f = fixture();
        let stub = Arc::new(StubRuntime::new(vec![Err(
            RuntimeFailure::RuntimeUnavailable,
        )]));
        let wrapper =
            ProjectingCoreRuntime::new(stub.clone(), f.cache.clone(), f.cache_path.clone());
        let outcome = wrapper
            .execute(entry(
                OperationKind::CreateVm,
                "vm-a",
                envelope(MutationCommand::CreateVm {
                    definition: definition("vm-a"),
                }),
            ))
            .await;
        assert!(matches!(outcome, Err(RuntimeFailure::RuntimeUnavailable)));
        assert!(!f.cache.lock().await.get_fragment("vm", "vm-a").is_some());

        // An Ok(Some(_)) result for a command outside the explicit
        // non-null-result projection allowlist must also pass through
        // untouched — no projection, no save.
        let result = serde_json::json!({"observed": "state"});
        let stub = Arc::new(StubRuntime::new(vec![Ok(Some(result.clone()))]));
        let wrapper = ProjectingCoreRuntime::new(stub, f.cache.clone(), f.cache_path.clone());
        let outcome = wrapper
            .execute(entry(
                OperationKind::CreateVm,
                "vm-a",
                envelope(MutationCommand::CreateVm {
                    definition: definition("vm-a"),
                }),
            ))
            .await
            .unwrap();
        assert_eq!(outcome, Some(result));
        assert!(!f.cache.lock().await.get_fragment("vm", "vm-a").is_some());
        assert!(!f.cache_path.exists());
    }

    fn online_attach_attachment() -> cellhv_core_types::StorageAttachmentRef {
        cellhv_core_types::StorageAttachmentRef {
            attachment_id: "disk-qual-1203-a".to_owned(),
            storage_ref: "vol-1".to_owned(),
            read_only: false,
            size_bytes: None,
            seed_from: None,
            backend_class: None,
            nfs_mount_path: None,
            nfs_fsid: None,
            image_type: Some("raw".to_owned()),
            migratable: None,
            direct: None,
            locator: Some("vol-1.img".to_owned()),
            qos: None,
        }
    }

    #[tokio::test]
    async fn online_attach_non_none_result_projects_into_cache_and_persists() {
        let f = fixture();
        {
            let mut cache = f.cache.lock().await;
            cache.project_vm(&definition("vm-a"), "1".to_string(), "core".to_string());
        }
        let payload = serde_json::json!({
            "volume_id": "vol-1",
            "vm_id": "vm-a",
            "attachment_id": "disk-qual-1203-a",
            "observed_device_present": true,
            "guest_visibility": false,
        });
        let stub = Arc::new(StubRuntime::new(vec![Ok(Some(payload.clone()))]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        let outcome = wrapper
            .execute(entry(
                OperationKind::AttachVolume,
                "vm-a",
                envelope(MutationCommand::AttachVolume {
                    vm_id: VmId::new("vm-a").unwrap(),
                    attachment: online_attach_attachment(),
                    online: true,
                }),
            ))
            .await
            .unwrap();
        assert_eq!(stub.calls(), 1);
        assert_eq!(
            outcome,
            Some(payload),
            "projection must never rewrite the non-null executor result"
        );
        {
            let cache = f.cache.lock().await;
            let frag = cache.get_fragment("vm", "vm-a").expect("fragment");
            let spec =
                crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap())
                    .unwrap();
            assert_eq!(spec.disks.len(), 1);
            assert_eq!(spec.disks[0].volume_id, "vol-1");
            assert_eq!(
                spec.disks[0].attachment_id.as_deref(),
                Some("disk-qual-1203-a")
            );
            assert_eq!(
                cache
                    .vm_attachment_state("vm-a")
                    .expect("attachment state")
                    .volume_ids,
                vec!["vol-1".to_owned()]
            );
            cache.validate_projection_invariants().unwrap();
        }
        let persisted = NodeCache::load(&f.cache_path).await.unwrap();
        persisted.validate_projection_invariants().unwrap();
        let frag = persisted.get_fragment("vm", "vm-a").expect("persisted");
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        assert_eq!(spec.disks.len(), 1);
        assert_eq!(spec.disks[0].volume_id, "vol-1");
    }

    #[tokio::test]
    async fn online_resize_non_none_result_converges_generation_and_capacity() {
        let f = fixture();
        {
            let mut cache = f.cache.lock().await;
            let mut def = definition("vm-a");
            def.storage = vec![online_attach_attachment()];
            cache.project_vm(&def, "1".to_string(), "core".to_string());
        }
        let resize_command = MutationCommand::ResizeVolume {
            volume_id: cellhv_core_types::VolumeId::new("vol-1").unwrap(),
            source_generation: ResourceVersion::new(4).unwrap(),
            expected_generation: ResourceVersion::new(4).unwrap(),
            backend_class: "local".to_string(),
            size_bytes: 8192,
            current_size_bytes: 4096,
            image_type: Some("raw".to_string()),
            migratable: Some(true),
            nfs_mount_path: None,
            nfs_fsid: None,
            owner_id: "u-operator".to_string(),
            volume_kind: "data".to_string(),
            attached_vm_id: Some(VmId::new("vm-a").unwrap()),
            online: true,
            attachment_id: Some("disk-qual-1203-a".to_string()),
        };
        let payload = serde_json::json!({
            "capacity_bytes": 16384,
            "capacity_exposed": true,
            "guest_grown": false,
            "volume_id": "vol-1",
            "attached_vm_id": "vm-a",
            "attachment_id": "disk-qual-1203-a",
        });
        let stub = Arc::new(StubRuntime::new(vec![Ok(Some(payload.clone())), Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        let mut journal = volume_entry(
            OperationKind::ResizeVolume,
            "vol-1",
            volume_envelope(resize_command.clone()),
        );
        journal.request_metadata.as_mut().unwrap().legacy_generation = Some(7);
        let outcome = wrapper.execute(journal).await.unwrap();
        assert_eq!(
            outcome,
            Some(payload),
            "projection must never rewrite the non-null executor result"
        );
        {
            let cache = f.cache.lock().await;
            assert_eq!(
                cache.get_generation("volume", "vol-1").map(String::as_str),
                None,
                "no volume fragment exists, so no orphan volume generation is created"
            );
            assert_eq!(cache.observed_volume_generation("vol-1"), Some("7"));
            let frag = cache.get_fragment("vm", "vm-a").unwrap();
            let spec =
                crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap())
                    .unwrap();
            assert_eq!(
                spec.disks[0].size_bytes,
                Some(16384),
                "result capacity_bytes wins over the command size"
            );
            assert_eq!(spec.disks[0].volume_id, "vol-1");
            cache.validate_projection_invariants().unwrap();
        }
        let persisted = NodeCache::load(&f.cache_path).await.unwrap();
        persisted.validate_projection_invariants().unwrap();
        assert_eq!(
            persisted
                .get_generation("volume", "vol-1")
                .map(String::as_str),
            None
        );
        assert_eq!(persisted.observed_volume_generation("vol-1"), Some("7"));
        let frag = persisted.get_fragment("vm", "vm-a").unwrap();
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        assert_eq!(spec.disks[0].size_bytes, Some(16384));

        // Simulate an agent restart: Core's rebuilt definition omits
        // `size_bytes` for the resized disk, but the cache must keep the
        // truthful capacity observed by the online resize projection.
        let mut restarted = persisted;
        let mut core_after_restart = definition("vm-a");
        core_after_restart.storage = vec![online_attach_attachment()];
        restarted.rebuild_from_core(&[core_after_restart]);
        restarted.validate_projection_invariants().unwrap();
        assert_eq!(restarted.observed_volume_generation("vol-1"), Some("7"));
        let frag = restarted.get_fragment("vm", "vm-a").unwrap();
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        assert_eq!(
            spec.disks[0].size_bytes,
            Some(16384),
            "online resize capacity must survive a Core rebuild after restart"
        );

        // An offline attached resize (`Ok(None)`) falls back to the command
        // size and still converges the existing projected disk capacity.
        let offline_command = MutationCommand::ResizeVolume {
            volume_id: cellhv_core_types::VolumeId::new("vol-1").unwrap(),
            source_generation: ResourceVersion::new(5).unwrap(),
            expected_generation: ResourceVersion::new(5).unwrap(),
            backend_class: "local".to_string(),
            size_bytes: 32768,
            current_size_bytes: 16384,
            image_type: Some("raw".to_string()),
            migratable: Some(true),
            nfs_mount_path: None,
            nfs_fsid: None,
            owner_id: "u-operator".to_string(),
            volume_kind: "data".to_string(),
            attached_vm_id: Some(VmId::new("vm-a").unwrap()),
            online: false,
            attachment_id: None,
        };
        let mut offline_journal = volume_entry(
            OperationKind::ResizeVolume,
            "vol-1",
            volume_envelope(offline_command),
        );
        offline_journal
            .request_metadata
            .as_mut()
            .unwrap()
            .legacy_generation = Some(8);
        let outcome = wrapper.execute(offline_journal).await.unwrap();
        assert!(outcome.is_none());
        let cache = f.cache.lock().await;
        assert_eq!(
            cache.get_generation("volume", "vol-1").map(String::as_str),
            None
        );
        assert_eq!(cache.observed_volume_generation("vol-1"), Some("8"));
        let frag = cache.get_fragment("vm", "vm-a").unwrap();
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        assert_eq!(spec.disks[0].size_bytes, Some(32768));
    }

    #[tokio::test]
    async fn non_none_projection_save_failure_never_changes_the_outcome() {
        let f = fixture();
        {
            let mut cache = f.cache.lock().await;
            cache.project_vm(&definition("vm-a"), "1".to_string(), "core".to_string());
        }
        let bad_path = f._dir.path().join("missing").join("cache.json");
        let payload = serde_json::json!({
            "volume_id": "vol-1",
            "vm_id": "vm-a",
            "attachment_id": "disk-qual-1203-a",
            "observed_device_present": true,
            "guest_visibility": false,
        });
        let stub = Arc::new(StubRuntime::new(vec![Ok(Some(payload.clone()))]));
        let wrapper = ProjectingCoreRuntime::new(stub, f.cache.clone(), bad_path);
        let outcome = wrapper
            .execute(entry(
                OperationKind::AttachVolume,
                "vm-a",
                envelope(MutationCommand::AttachVolume {
                    vm_id: VmId::new("vm-a").unwrap(),
                    attachment: online_attach_attachment(),
                    online: true,
                }),
            ))
            .await
            .unwrap();
        assert_eq!(outcome, Some(payload));
        let cache = f.cache.lock().await;
        let frag = cache.get_fragment("vm", "vm-a").unwrap();
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        assert_eq!(spec.disks.len(), 1);
    }

    #[tokio::test]
    async fn resize_projection_does_not_invent_disk_for_other_vm_or_detached() {
        let f = fixture();
        {
            let mut cache = f.cache.lock().await;
            let mut def = definition("vm-a");
            def.storage = vec![online_attach_attachment()];
            cache.project_vm(&def, "1".to_string(), "core".to_string());
            cache.project_vm(&definition("vm-b"), "1".to_string(), "core".to_string());
        }
        let command = |attached_vm_id: Option<VmId>| MutationCommand::ResizeVolume {
            volume_id: cellhv_core_types::VolumeId::new("vol-1").unwrap(),
            source_generation: ResourceVersion::new(4).unwrap(),
            expected_generation: ResourceVersion::new(4).unwrap(),
            backend_class: "local".to_string(),
            size_bytes: 8192,
            current_size_bytes: 4096,
            image_type: Some("raw".to_string()),
            migratable: Some(true),
            nfs_mount_path: None,
            nfs_fsid: None,
            owner_id: "u-operator".to_string(),
            volume_kind: "data".to_string(),
            attached_vm_id,
            online: false,
            attachment_id: None,
        };
        let stub = Arc::new(StubRuntime::new(vec![Ok(None), Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub,
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        wrapper
            .execute(volume_entry(
                OperationKind::ResizeVolume,
                "vol-1",
                volume_envelope(command(Some(VmId::new("vm-b").unwrap()))),
            ))
            .await
            .unwrap();
        wrapper
            .execute(volume_entry(
                OperationKind::ResizeVolume,
                "vol-1",
                volume_envelope(command(None)),
            ))
            .await
            .unwrap();
        let cache = f.cache.lock().await;
        let spec_a = crate::spec::VmSpec::from_json(
            std::str::from_utf8(&cache.get_fragment("vm", "vm-a").unwrap().spec_json).unwrap(),
        )
        .unwrap();
        assert_eq!(
            spec_a.disks[0].size_bytes, None,
            "a resize bound to another VM or no VM must not mutate vm-a's disk"
        );
        let spec_b = crate::spec::VmSpec::from_json(
            std::str::from_utf8(&cache.get_fragment("vm", "vm-b").unwrap().spec_json).unwrap(),
        )
        .unwrap();
        assert!(spec_b.disks.is_empty(), "must not invent a disk on vm-b");
    }

    #[tokio::test]
    async fn projection_malformed_request_is_skipped_but_runtime_still_executes() {
        let f = fixture();
        let stub = Arc::new(StubRuntime::new(vec![Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        let outcome = wrapper
            .execute(entry(
                OperationKind::CreateVm,
                "vm-a",
                serde_json::json!({"not": "an envelope"}),
            ))
            .await
            .unwrap();
        // Succeeded outcome is preserved; the malformed request just skips the
        // projection (and its cache save).
        assert!(outcome.is_none());
        assert_eq!(stub.calls(), 1);
        assert!(!f.cache.lock().await.get_fragment("vm", "vm-a").is_some());
        assert!(!f.cache_path.exists());
    }

    #[tokio::test]
    async fn projection_lifecycle_mutations_update_desired_state() {
        let f = fixture();
        // Start with a projected VM so Start/Stop/Reboot have state to update.
        {
            let mut cache = f.cache.lock().await;
            cache.project_vm(&definition("vm-a"), "0".to_string(), "core".to_string());
        }
        for (kind, command, expected) in [
            (
                OperationKind::StartVm,
                MutationCommand::StartVm {
                    vm_id: VmId::new("vm-a").unwrap(),
                },
                "Running",
            ),
            (
                OperationKind::StopVm,
                MutationCommand::StopVm {
                    vm_id: VmId::new("vm-a").unwrap(),
                },
                "Stopped",
            ),
            (
                OperationKind::RebootVm,
                MutationCommand::RebootVm {
                    vm_id: VmId::new("vm-a").unwrap(),
                },
                "Running",
            ),
            (
                OperationKind::PauseVm,
                MutationCommand::PauseVm {
                    vm_id: VmId::new("vm-a").unwrap(),
                },
                "Paused",
            ),
            (
                OperationKind::ResumeVm,
                MutationCommand::ResumeVm {
                    vm_id: VmId::new("vm-a").unwrap(),
                },
                "Running",
            ),
        ] {
            let stub = Arc::new(StubRuntime::new(vec![Ok(None)]));
            let wrapper = Arc::new(ProjectingCoreRuntime::new(
                stub.clone(),
                f.cache.clone(),
                f.cache_path.clone(),
            ));
            wrapper
                .execute(entry(kind, "vm-a", envelope(command)))
                .await
                .unwrap();
            let cache = f.cache.lock().await;
            let frag = cache.get_fragment("vm", "vm-a").unwrap();
            let spec =
                crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap())
                    .unwrap();
            assert_eq!(spec.desired_state, expected);
            drop(cache);
        }
    }

    #[tokio::test]
    async fn projection_lifecycle_reports_the_legacy_generation() {
        // #860: the control plane compares its `vm_desired_state` generation
        // against what telemetry reports. A Core power-op projection must
        // therefore adopt the durable `legacy_generation`, not keep the
        // unrelated `resource_version`.
        let f = fixture();
        {
            let mut cache = f.cache.lock().await;
            cache.project_vm_with_generation(
                &definition("vm-a"),
                "10".to_string(),
                "0".to_string(),
                "core".to_string(),
            );
        }
        for (kind, command, legacy_generation, expected_state) in [
            (
                OperationKind::StartVm,
                MutationCommand::StartVm {
                    vm_id: VmId::new("vm-a").unwrap(),
                },
                42_u64,
                "Running",
            ),
            (
                OperationKind::StopVm,
                MutationCommand::StopVm {
                    vm_id: VmId::new("vm-a").unwrap(),
                },
                43_u64,
                "Stopped",
            ),
            (
                OperationKind::PauseVm,
                MutationCommand::PauseVm {
                    vm_id: VmId::new("vm-a").unwrap(),
                },
                44_u64,
                "Paused",
            ),
            (
                OperationKind::ResumeVm,
                MutationCommand::ResumeVm {
                    vm_id: VmId::new("vm-a").unwrap(),
                },
                45_u64,
                "Running",
            ),
        ] {
            let stub = Arc::new(StubRuntime::new(vec![Ok(None)]));
            let wrapper = Arc::new(ProjectingCoreRuntime::new(
                stub,
                f.cache.clone(),
                f.cache_path.clone(),
            ));
            let mut journal = entry(kind, "vm-a", envelope(command));
            journal.request_metadata = Some(OperationRequestMetadata {
                requested_by: "cp".to_string(),
                external_operation_id: "external-1".to_string(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: Some(legacy_generation),
            });
            wrapper.execute(journal).await.unwrap();

            let cache = f.cache.lock().await;
            let frag = cache.get_fragment("vm", "vm-a").unwrap();
            assert_eq!(frag.generation, legacy_generation.to_string());
            assert_eq!(
                cache.get_generation("vm", "vm-a"),
                Some(&legacy_generation.to_string())
            );
            let spec =
                crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap())
                    .unwrap();
            assert_eq!(spec.desired_state, expected_state);
            let evidence = cache
                .vm_power_state_evidence("vm-a")
                .expect("projected lifecycle power evidence");
            assert_eq!(
                evidence.desired_power_state,
                expected_state.to_ascii_lowercase(),
                "lifecycle projection must carry the accepted desired state"
            );
            assert_eq!(
                evidence.observed_power_state,
                expected_state.to_ascii_lowercase(),
                "a succeeded Core StartVm/lifecycle projection must expose the observed state immediately"
            );
            drop(cache);
        }
    }

    /// #1256 Wave 9 L4a: a failed/refused Core StartVm never reaches the
    /// post-success projection arm, so the agent cache must keep its prior
    /// non-Running observation and generation instead of fabricating Running.
    #[tokio::test]
    async fn failed_core_start_projection_does_not_fabricate_running() {
        let f = fixture();
        {
            let mut cache = f.cache.lock().await;
            let mut def = definition("vm-start-failed");
            def.observed_power_state = ObservedPowerState::Stopped;
            cache.project_vm_with_generation(
                &def,
                "41".to_string(),
                "0".to_string(),
                "core".to_string(),
            );
            cache.update_vm_observed_power_state("vm-start-failed", "Stopped");
        }
        let stub = Arc::new(StubRuntime::new(vec![Err(
            RuntimeFailure::RuntimeUnavailable,
        )]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        let mut journal = entry(
            OperationKind::StartVm,
            "vm-start-failed",
            envelope(MutationCommand::StartVm {
                vm_id: VmId::new("vm-start-failed").unwrap(),
            }),
        );
        journal.request_metadata = Some(OperationRequestMetadata {
            requested_by: "cp".to_string(),
            external_operation_id: "external-failed-start".to_string(),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: Some(42),
        });
        let outcome = wrapper.execute(journal).await;
        assert!(matches!(outcome, Err(RuntimeFailure::RuntimeUnavailable)));
        assert_eq!(stub.calls(), 1);
        let cache = f.cache.lock().await;
        let evidence = cache
            .vm_power_state_evidence("vm-start-failed")
            .expect("prior projected evidence");
        assert_eq!(
            evidence.observed_power_state, "stopped",
            "a failed StartVm must not fabricate a Running observation"
        );
        assert_eq!(
            cache.get_generation("vm", "vm-start-failed"),
            Some(&"41".to_string()),
            "a failed StartVm must not advance the projected generation"
        );
    }

    #[tokio::test]
    async fn projection_delete_removes_vm_axis_state() {
        let f = fixture();
        {
            let mut cache = f.cache.lock().await;
            cache.project_vm(&definition("vm-a"), "0".to_string(), "core".to_string());
        }
        let stub = Arc::new(StubRuntime::new(vec![Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        wrapper
            .execute(entry(
                OperationKind::DeleteVm,
                "vm-a",
                envelope(MutationCommand::DeleteVm {
                    vm_id: VmId::new("vm-a").unwrap(),
                }),
            ))
            .await
            .unwrap();
        let cache = f.cache.lock().await;
        assert!(!cache.get_fragment("vm", "vm-a").is_some());
        assert!(!cache.vm_attachment_state("vm-a").is_some());
        assert!(!cache.get_generation("vm", "vm-a").is_some());
    }

    #[tokio::test]
    async fn migrate_source_succeeded_projection_forgets_vm_state_and_is_idempotent() {
        let f = fixture();
        let mut source = definition("vm-mig-source");
        source.requested_power_state = RequestedPowerState::Running;
        source.observed_power_state = ObservedPowerState::Running;
        source.storage = vec![observed_storage_attachment()];
        let other = definition("vm-keep");
        {
            let mut cache = f.cache.lock().await;
            cache.project_vm_with_generation(
                &source,
                "5".to_string(),
                "0".to_string(),
                "core".to_string(),
            );
            cache.observe_vm_attachment("vm-mig-source", &["vol-observed".to_string()], &[]);
            cache.project_vm_with_generation(
                &other,
                "3".to_string(),
                "0".to_string(),
                "core".to_string(),
            );
            cache.record_migration_intent("vm-mig-source", "op-source", "node-2", 1);
            cache.record_lease_fence(
                "vm-mig-source",
                crate::cache::LeaseFence {
                    volume_id: "vol-observed".to_string(),
                    epoch: 7,
                    action: crate::cache::LeaseFenceAction::Paused,
                    at_unix_ms: 1_700_000_000_000,
                    authorized_operation_id: None,
                    resume_authorized_operation_id: None,
                },
            );
            cache.remember_pre_existing_volumes("vm-mig-source", &["vol-observed".to_string()]);
        }
        let stub = Arc::new(StubRuntime::new(vec![Ok(None), Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        for _ in 0..2 {
            let outcome = wrapper
                .execute(entry(
                    OperationKind::MigrateVm,
                    "vm-mig-source",
                    envelope(migrate_command(MigrationRole::Source, "vm-mig-source")),
                ))
                .await
                .unwrap();
            assert!(
                outcome.is_none(),
                "projection must preserve the Succeeded outcome across normal and replay runs"
            );
        }
        assert_eq!(stub.calls(), 2);
        {
            let cache = f.cache.lock().await;
            assert!(cache.get_fragment("vm", "vm-mig-source").is_none());
            assert!(cache.get_generation("vm", "vm-mig-source").is_none());
            assert!(cache.vm_attachment_state("vm-mig-source").is_none());
            assert!(cache.vm_power_state_evidence("vm-mig-source").is_none());
            assert!(
                cache.get_fragment("vm", "vm-keep").is_some(),
                "an unrelated projected VM must survive source migration forgetting"
            );
            assert!(
                cache.migration_intent("vm-mig-source").is_some(),
                "source forget must preserve the durable migration intent"
            );
            assert!(
                cache.lease_fence("vm-mig-source").is_some(),
                "source forget must preserve the local lease-fence safety marker"
            );
            assert_eq!(
                cache
                    .pre_existing_volume_generations
                    .get("vm-mig-source")
                    .and_then(|markers| markers.get("vol-observed"))
                    .map(String::as_str),
                Some("5"),
                "source forget must preserve pre-existing volume safety state"
            );
            let volume_telemetry = crate::telemetry::volume_states_for_tick_from_cache(&cache);
            assert!(
                !volume_telemetry.contains_key("vol-observed"),
                "the handed-off source VM attachment must stop being reported"
            );
            cache.validate_projection_invariants().unwrap();
        }
        let rec = crate::reconcile::Reconciler::new_observe_only(
            f.cache.clone(),
            crate::vm_runtime::VmRuntime::new(Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            PathBuf::from("/tmp/fake-stord.sock"),
            PathBuf::from("/tmp/fake-nwd.sock"),
            Arc::new(crate::migration_registry::MigrationTaskRegistry::new()),
        )
        .await;
        let reported_ids: Vec<String> = rec
            .reported_vms()
            .await
            .into_iter()
            .map(|vm| vm.vm_id)
            .collect();
        assert_eq!(
            reported_ids,
            vec!["vm-keep".to_string()],
            "source telemetry must stop reporting the handed-off VM"
        );
        let persisted = NodeCache::load(&f.cache_path).await.unwrap();
        assert!(persisted.get_fragment("vm", "vm-mig-source").is_none());
        assert!(persisted.get_generation("vm", "vm-mig-source").is_none());
        assert!(persisted.vm_attachment_state("vm-mig-source").is_none());
        assert!(persisted.vm_power_state_evidence("vm-mig-source").is_none());
        assert!(persisted.get_fragment("vm", "vm-keep").is_some());
        assert!(persisted.migration_intent("vm-mig-source").is_some());
        assert!(persisted.lease_fence("vm-mig-source").is_some());
        assert_eq!(
            persisted
                .pre_existing_volume_generations
                .get("vm-mig-source")
                .and_then(|markers| markers.get("vol-observed"))
                .map(String::as_str),
            Some("5")
        );
    }

    #[tokio::test]
    async fn migrate_source_then_destination_back_with_changed_disks_replaces_association() {
        use cellhv_core_types::MigrationRole;
        let f = fixture();
        let mut source = definition_with_volume("vm-mig-roundtrip", "vol-old");
        source.requested_power_state = RequestedPowerState::Running;
        source.observed_power_state = ObservedPowerState::Running;
        {
            let mut cache = f.cache.lock().await;
            cache.project_vm_with_generation(
                &source,
                "5".to_string(),
                "0".to_string(),
                "core".to_string(),
            );
            assert_eq!(
                cache.vm_volume_associations.get("vm-mig-roundtrip"),
                Some(&BTreeSet::from(["vol-old".to_string()]))
            );
        }
        let stub = Arc::new(StubRuntime::new(vec![Ok(None), Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        wrapper
            .execute(entry(
                OperationKind::MigrateVm,
                "vm-mig-roundtrip",
                envelope(migrate_command(MigrationRole::Source, "vm-mig-roundtrip")),
            ))
            .await
            .unwrap();
        {
            let cache = f.cache.lock().await;
            assert!(!cache
                .vm_volume_associations
                .contains_key("vm-mig-roundtrip"));
            assert_eq!(
                cache
                    .source_migration_volume_reminders
                    .get("vm-mig-roundtrip"),
                Some(&BTreeSet::from(["vol-old".to_string()])),
                "source forget retains the exact old source disks"
            );
            assert_eq!(
                cache.vm_gate_volumes("vm-mig-roundtrip"),
                vec!["vol-old".to_string()]
            );
            assert_eq!(
                cache.vm_source_handoff_volumes("vm-mig-roundtrip"),
                vec!["vol-old".to_string()]
            );
        }

        let mut destination = definition_with_volume("vm-mig-roundtrip", "vol-new");
        destination.requested_power_state = RequestedPowerState::Running;
        destination.storage[0].attachment_id = "disk-new".to_string();
        let (_auth_dir, authority, join) =
            running_authority_fixture("vm-mig-roundtrip", destination, Some(9000)).await;
        wrapper.bind_migration_authority(authority.clone()).await;
        let mut destination_entry = entry(
            OperationKind::MigrateVm,
            "vm-mig-roundtrip",
            envelope(migrate_command(
                MigrationRole::Destination,
                "vm-mig-roundtrip",
            )),
        );
        destination_entry
            .request_metadata
            .as_mut()
            .unwrap()
            .legacy_generation = Some(9000);
        wrapper
            .execute(destination_entry)
            .await
            .expect("destination projection succeeds");
        {
            let cache = f.cache.lock().await;
            assert!(
                !cache
                    .source_migration_volume_reminders
                    .contains_key("vm-mig-roundtrip"),
                "returning as an authoritative destination clears the old source reminder"
            );
            assert_eq!(
                cache.vm_volume_associations.get("vm-mig-roundtrip"),
                Some(&BTreeSet::from(["vol-new".to_string()])),
                "current membership is replaced with the destination disk set"
            );
            assert_eq!(
                cache
                    .vm_attachment_state("vm-mig-roundtrip")
                    .unwrap()
                    .volume_ids,
                vec!["vol-new".to_string()]
            );
            assert_eq!(
                cache.vm_associated_volumes("vm-mig-roundtrip"),
                vec!["vol-new".to_string()],
                "the old source disk is no longer associated with the VM"
            );
            assert_eq!(
                cache.vm_gate_volumes("vm-mig-roundtrip"),
                vec!["vol-new".to_string()]
            );
            assert_eq!(
                cache.vm_source_handoff_volumes("vm-mig-roundtrip"),
                vec!["vol-new".to_string()]
            );
            cache.validate_projection_invariants().unwrap();
        }
        let persisted = NodeCache::load(&f.cache_path).await.unwrap();
        assert_eq!(
            persisted.vm_volume_associations.get("vm-mig-roundtrip"),
            Some(&BTreeSet::from(["vol-new".to_string()]))
        );
        assert!(!persisted
            .source_migration_volume_reminders
            .contains_key("vm-mig-roundtrip"));
        drop(f);
        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn migrate_source_failure_non_none_and_cancel_leave_projection_unchanged() {
        let f = fixture();
        let mut source = definition("vm-mig-stale");
        source.requested_power_state = RequestedPowerState::Running;
        source.observed_power_state = ObservedPowerState::Running;
        source.storage = vec![observed_storage_attachment()];
        {
            let mut cache = f.cache.lock().await;
            cache.project_vm_with_generation(
                &source,
                "5".to_string(),
                "0".to_string(),
                "core".to_string(),
            );
        }
        let source_command = migrate_command(MigrationRole::Source, "vm-mig-stale");

        // Failed execution returns the runtime failure unchanged and keeps the
        // prior source projection untouched.
        let stub = Arc::new(StubRuntime::new(vec![Err(
            RuntimeFailure::RuntimeUnavailable,
        )]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub,
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        let outcome = wrapper
            .execute(entry(
                OperationKind::MigrateVm,
                "vm-mig-stale",
                envelope(source_command.clone()),
            ))
            .await;
        assert!(matches!(outcome, Err(RuntimeFailure::RuntimeUnavailable)));
        assert!(!f.cache_path.exists());
        {
            let cache = f.cache.lock().await;
            assert!(cache.get_fragment("vm", "vm-mig-stale").is_some());
            assert_eq!(
                cache.get_generation("vm", "vm-mig-stale"),
                Some(&"5".to_string())
            );
            assert!(cache.vm_attachment_state("vm-mig-stale").is_some());
            assert_eq!(
                cache
                    .vm_power_state_evidence("vm-mig-stale")
                    .unwrap()
                    .observed_power_state,
                "running"
            );
        }

        // MigrateVm does not project a non-null result; the outcome and cache
        // pass through untouched.
        let payload = serde_json::json!({"unexpected": "migration-result"});
        let stub = Arc::new(StubRuntime::new(vec![Ok(Some(payload.clone()))]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub,
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        let outcome = wrapper
            .execute(entry(
                OperationKind::MigrateVm,
                "vm-mig-stale",
                envelope(source_command),
            ))
            .await
            .unwrap();
        assert_eq!(outcome, Some(payload));
        assert!(!f.cache_path.exists());
        assert!(f
            .cache
            .lock()
            .await
            .get_fragment("vm", "vm-mig-stale")
            .is_some());

        // CancelMigration remains a projection no-op even on Succeeded.
        let migration_id = MigrationId::new("m-cancel-projection").unwrap();
        let target_operation_id =
            cellhv_core_types::migration_operation_id(&migration_id, MigrationRole::Source)
                .unwrap();
        let stub = Arc::new(StubRuntime::new(vec![Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub,
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        let outcome = wrapper
            .execute(entry(
                OperationKind::CancelMigration,
                "vm-mig-stale",
                envelope(MutationCommand::CancelMigration {
                    migration_id,
                    vm_id: VmId::new("vm-mig-stale").unwrap(),
                    target_role: MigrationRole::Source,
                    target_operation_id,
                    expected_placement_generation: ResourceVersion::new(7).unwrap(),
                    handoff_epoch: ResourceVersion::ONE,
                }),
            ))
            .await
            .unwrap();
        assert!(outcome.is_none());
        assert!(!f.cache_path.exists());
        let cache = f.cache.lock().await;
        assert!(cache.get_fragment("vm", "vm-mig-stale").is_some());
        assert_eq!(
            cache.get_generation("vm", "vm-mig-stale"),
            Some(&"5".to_string())
        );
    }

    #[tokio::test]
    async fn migrate_destination_projection_refreshes_converged_row_and_telemetry_at_global_generation(
    ) {
        let f = fixture();
        let mut destination = definition("vm-mig-destination-telemetry");
        destination.compute = ComputeSpec::new(4, 4096).unwrap();
        destination.storage = vec![observed_storage_attachment()];
        let (_dir, authority, join) = running_authority_fixture(
            "vm-mig-destination-telemetry",
            destination.clone(),
            Some(9000),
        )
        .await;
        // Simulate the CP-converged destination row already present at the
        // migration global generation with placeholder/stale telemetry.
        let mut stale = definition("vm-mig-destination-telemetry");
        stale.compute = ComputeSpec::new(1, 512).unwrap();
        stale.requested_power_state = RequestedPowerState::Stopped;
        stale.observed_power_state = ObservedPowerState::Unknown;
        {
            let mut cache = f.cache.lock().await;
            cache.project_vm_with_generation(
                &stale,
                "9000".to_string(),
                "converged".to_string(),
                "cp".to_string(),
            );
        }
        let stub = Arc::new(StubRuntime::new(vec![Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        wrapper.bind_migration_authority(authority.clone()).await;
        let mut journal = entry(
            OperationKind::MigrateVm,
            "vm-mig-destination-telemetry",
            envelope(migrate_command(
                MigrationRole::Destination,
                "vm-mig-destination-telemetry",
            )),
        );
        journal.request_metadata.as_mut().unwrap().legacy_generation = Some(9000);
        assert!(journal
            .request_metadata
            .as_ref()
            .unwrap()
            .legacy_generation
            .is_some());
        assert!(matches!(journal.request, serde_json::Value::Object(_)));
        // Placement and global migration generations stay separate domains.
        let outcome = wrapper.execute(journal).await.unwrap();
        assert!(outcome.is_none());
        {
            let cache = f.cache.lock().await;
            let fragment = cache
                .get_fragment("vm", "vm-mig-destination-telemetry")
                .expect("destination projection fragment");
            assert_eq!(fragment.generation, "9000");
            let spec =
                crate::spec::VmSpec::from_json(std::str::from_utf8(&fragment.spec_json).unwrap())
                    .unwrap();
            assert_eq!((spec.cpus, spec.memory_bytes), (4, 4096));
            assert_eq!(spec.desired_state, "Running");
            let evidence = cache
                .vm_power_state_evidence("vm-mig-destination-telemetry")
                .expect("destination power evidence");
            assert_eq!(evidence.desired_power_state, "running");
            assert_eq!(evidence.observed_power_state, "running");
            let attachments = cache
                .vm_attachment_state("vm-mig-destination-telemetry")
                .expect("destination attachment projection");
            assert_eq!(attachments.volume_ids, vec!["vol-observed".to_string()]);
            assert_eq!(
                attachments.volume_generations.get("vol-observed"),
                Some(&"9000".to_string()),
                "destination attachment generation must match the migration generation"
            );
            let volume_telemetry = crate::telemetry::volume_states_for_tick_from_cache(&cache);
            assert_eq!(
                volume_telemetry
                    .get("vol-observed")
                    .map(|state| state.observed_generation.as_str()),
                Some("9000"),
                "volume telemetry must converge in the same global generation domain"
            );
            assert_eq!(
                volume_telemetry
                    .get("vol-observed")
                    .and_then(|state| state.attached_vm_id.as_deref()),
                Some("vm-mig-destination-telemetry")
            );
            cache.validate_projection_invariants().unwrap();
        }
        let rec = crate::reconcile::Reconciler::new_observe_only(
            f.cache.clone(),
            crate::vm_runtime::VmRuntime::new(Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            PathBuf::from("/tmp/fake-stord.sock"),
            PathBuf::from("/tmp/fake-nwd.sock"),
            Arc::new(crate::migration_registry::MigrationTaskRegistry::new()),
        )
        .await;
        let reported = rec.reported_vms().await;
        assert_eq!(reported.len(), 1);
        assert_eq!(reported[0].vm_id, "vm-mig-destination-telemetry");
        assert_eq!(reported[0].observed_generation, "9000");
        assert_eq!(reported[0].runtime_status, "Running");
        assert_eq!(reported[0].cpus, 4);
        assert_eq!(reported[0].memory_bytes, 4096);
        let persisted = NodeCache::load(&f.cache_path).await.unwrap();
        assert_eq!(
            persisted
                .vm_attachment_state("vm-mig-destination-telemetry")
                .expect("persisted destination attachment")
                .volume_generations
                .get("vol-observed"),
            Some(&"9000".to_string())
        );
        drop(f);
        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn destination_projection_authority_read_failure_is_durably_repaired_without_rewriting_outcome(
    ) {
        let f = fixture();
        let mut destination = definition("vm-mig-repair");
        destination.compute = ComputeSpec::new(4, 4096).unwrap();
        destination.storage = vec![observed_storage_attachment()];
        let (_dead_dir, dead_authority, dead_join) =
            running_authority_fixture("vm-mig-repair", destination.clone(), Some(9000)).await;
        dead_authority.shutdown().await.unwrap();
        dead_join.join().await.unwrap();

        let stub = Arc::new(StubRuntime::new(vec![Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        wrapper.bind_migration_authority(dead_authority).await;
        let mut journal = entry(
            OperationKind::MigrateVm,
            "vm-mig-repair",
            envelope(migrate_command(MigrationRole::Destination, "vm-mig-repair")),
        );
        journal.request_metadata.as_mut().unwrap().legacy_generation = None;

        let outcome = wrapper.execute(journal).await.unwrap();
        assert!(
            outcome.is_none(),
            "the already-Succeeded executor outcome must be preserved"
        );
        assert_eq!(stub.calls(), 1);
        assert!(
            f.cache
                .lock()
                .await
                .get_fragment("vm", "vm-mig-repair")
                .is_none(),
            "the initial authoritative read failed, so no projection was applied yet"
        );
        let marker_path = projection_repair_marker_path(&f.cache_path);
        assert!(
            marker_path.exists(),
            "the failed post-success projection must leave a durable pending marker"
        );

        // Re-binding the now-readable authority repairs the projection in the
        // background without re-executing the operation or operator action.
        let (_dir, working_authority, working_join) =
            running_authority_fixture("vm-mig-repair", destination.clone(), Some(9000)).await;
        wrapper
            .bind_migration_authority(working_authority.clone())
            .await;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let cache = f.cache.lock().await;
            if cache
                .get_fragment("vm", "vm-mig-repair")
                .is_some_and(|fragment| fragment.generation == "9000")
            {
                assert_eq!(
                    cache
                        .vm_attachment_state("vm-mig-repair")
                        .and_then(|state| state.volume_generations.get("vol-observed"))
                        .map(String::as_str),
                    Some("9000")
                );
                break;
            }
            drop(cache);
            assert!(
                tokio::time::Instant::now() < deadline,
                "pending destination projection repair did not converge"
            );
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(
            stub.calls(),
            1,
            "repair must not re-execute the inner runtime"
        );
        assert!(
            !marker_path.exists(),
            "the pending marker must be cleared after successful repair"
        );

        // Restart path: a persisted pending marker is reloaded by a new
        // wrapper and repaired when the authority is bound, using the durable
        // journal generation rather than the Core resource_version.
        let f2 = fixture();
        persist_pending_repairs(
            &f2.cache_path,
            &[PendingDestinationProjection::new(
                "op-restart-repair".to_string(),
                "vm-mig-repair".to_string(),
                None,
                "1".to_string(),
                "cp".to_string(),
            )],
        )
        .expect("persist pending marker");
        let restarted_stub = Arc::new(StubRuntime::new(vec![]));
        let restarted = Arc::new(ProjectingCoreRuntime::new(
            restarted_stub.clone(),
            f2.cache.clone(),
            f2.cache_path.clone(),
        ));
        restarted
            .bind_migration_authority(working_authority.clone())
            .await;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let cache = f2.cache.lock().await;
            if cache
                .get_fragment("vm", "vm-mig-repair")
                .is_some_and(|fragment| fragment.generation == "9000")
            {
                break;
            }
            drop(cache);
            assert!(
                tokio::time::Instant::now() < deadline,
                "restarted pending destination projection repair did not converge"
            );
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(restarted_stub.calls(), 0);
        assert!(!projection_repair_marker_path(&f2.cache_path).exists());
        let persisted = NodeCache::load(&f2.cache_path).await.unwrap();
        assert_eq!(
            persisted.get_generation("vm", "vm-mig-repair"),
            Some(&"9000".to_string())
        );
        drop(f);
        drop(f2);
        working_authority.shutdown().await.unwrap();
        working_join.join().await.unwrap();
    }

    #[test]
    fn projection_repair_backoff_grows_and_is_bounded() {
        assert_eq!(repair_backoff_ms(0, 100, 30_000), 100);
        assert_eq!(repair_backoff_ms(1, 100, 30_000), 100);
        assert_eq!(repair_backoff_ms(2, 100, 30_000), 200);
        assert_eq!(repair_backoff_ms(3, 100, 30_000), 400);
        assert_eq!(repair_backoff_ms(64, 100, 30_000), 30_000);
        assert!(
            repair_backoff_ms(1, 100, 1) >= 1,
            "backoff never busy-loops"
        );
    }

    fn marker_path(cache_path: &Path) -> PathBuf {
        projection_repair_marker_path(cache_path)
    }

    fn read_pending_marker(cache_path: &Path) -> Vec<PendingDestinationProjection> {
        let bytes = std::fs::read(marker_path(cache_path)).expect("read pending marker");
        serde_json::from_slice(&bytes).expect("decode pending marker")
    }

    #[tokio::test]
    async fn destination_projection_missing_durable_generation_repairs_fail_closed_then_refreshes()
    {
        let f = fixture();
        let mut destination = definition("vm-mig-missing-gen");
        destination.compute = ComputeSpec::new(4, 4096).unwrap();
        destination.requested_power_state = RequestedPowerState::Running;
        destination.observed_power_state = ObservedPowerState::Unknown;
        destination.storage = vec![observed_storage_attachment()];
        let (_missing_dir, missing_authority, missing_join) =
            running_authority_fixture("vm-mig-missing-gen", destination.clone(), None).await;
        // Cache already converged at generation 9000 with placeholder telemetry.
        let mut stale = definition("vm-mig-missing-gen");
        stale.compute = ComputeSpec::new(1, 512).unwrap();
        stale.requested_power_state = RequestedPowerState::Stopped;
        stale.observed_power_state = ObservedPowerState::Unknown;
        {
            let mut cache = f.cache.lock().await;
            cache.project_vm_with_generation(
                &stale,
                "9000".to_string(),
                "converged".to_string(),
                "cp".to_string(),
            );
        }
        let stub = Arc::new(StubRuntime::new(vec![Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        wrapper
            .bind_migration_authority(missing_authority.clone())
            .await;
        let mut journal = entry(
            OperationKind::MigrateVm,
            "vm-mig-missing-gen",
            envelope(migrate_command(
                MigrationRole::Destination,
                "vm-mig-missing-gen",
            )),
        );
        journal.request_metadata.as_mut().unwrap().legacy_generation = None;
        let outcome = wrapper.execute(journal).await.unwrap();
        assert!(outcome.is_none(), "Succeeded outcome is preserved");
        assert!(
            !f.cache_path.exists(),
            "a missing durable generation must not save as refreshed"
        );
        {
            let cache = f.cache.lock().await;
            let fragment = cache
                .get_fragment("vm", "vm-mig-missing-gen")
                .expect("existing fragment remains");
            assert_eq!(fragment.generation, "9000");
            let spec =
                crate::spec::VmSpec::from_json(std::str::from_utf8(&fragment.spec_json).unwrap())
                    .unwrap();
            assert_eq!(
                (spec.cpus, spec.memory_bytes),
                (1, 512),
                "stale cache must not be rewritten without a durable generation"
            );
        }
        assert!(marker_path(&f.cache_path).exists());
        let pending = read_pending_marker(&f.cache_path);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].vm_id, "vm-mig-missing-gen");
        assert_eq!(
            pending[0].generation, None,
            "lookup remains deferred until the durable generation exists"
        );
        assert!(pending[0].dead_letter_at.is_none());

        // A later successful durable lookup at the same generation 9000
        // refreshes the converged cache instead of treating it as a no-op.
        let (_working_dir, working_authority, working_join) =
            running_authority_fixture("vm-mig-missing-gen", destination.clone(), Some(9000)).await;
        wrapper
            .bind_migration_authority(working_authority.clone())
            .await;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let cache = f.cache.lock().await;
            if cache
                .get_fragment("vm", "vm-mig-missing-gen")
                .is_some_and(|fragment| {
                    fragment.generation == "9000"
                        && crate::spec::VmSpec::from_json(
                            std::str::from_utf8(&fragment.spec_json).unwrap(),
                        )
                        .is_ok_and(|spec| spec.cpus == 4 && spec.memory_bytes == 4096)
                })
            {
                break;
            }
            drop(cache);
            assert!(
                tokio::time::Instant::now() < deadline,
                "pending destination repair did not refresh after durable lookup"
            );
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(
            !marker_path(&f.cache_path).exists(),
            "marker clears only after the repaired projection persists"
        );
        let persisted = NodeCache::load(&f.cache_path).await.unwrap();
        assert_eq!(
            persisted.get_generation("vm", "vm-mig-missing-gen"),
            Some(&"9000".to_string())
        );
        drop(f);
        missing_authority.shutdown().await.unwrap();
        missing_join.join().await.unwrap();
        working_authority.shutdown().await.unwrap();
        working_join.join().await.unwrap();
    }

    #[tokio::test]
    async fn destination_projection_lower_generation_no_op_retains_obligation() {
        let f = fixture();
        let mut destination = definition("vm-mig-lower-noop");
        destination.compute = ComputeSpec::new(4, 4096).unwrap();
        destination.requested_power_state = RequestedPowerState::Running;
        destination.observed_power_state = ObservedPowerState::Unknown;
        destination.storage = vec![observed_storage_attachment()];
        // Production-like history: an earlier source/related operation at
        // 8000, the destination migration at 9000, and a newer operation at
        // 9001. Placement generation 7 is carried by the migration command.
        let (_dir, authority, join) = running_authority_fixture_with_history(
            "vm-mig-lower-noop",
            destination,
            Some(8000),
            Some(9000),
            Some(9001),
        )
        .await;
        assert_eq!(
            authority
                .projection_generations()
                .await
                .unwrap()
                .get("vm-mig-lower-noop"),
            Some(&9001),
            "newer operation 9001 is the durable high-water generation"
        );
        let mut newer = definition("vm-mig-lower-noop");
        newer.compute = ComputeSpec::new(8, 8192).unwrap();
        newer.requested_power_state = RequestedPowerState::Running;
        newer.observed_power_state = ObservedPowerState::Running;
        {
            let mut cache = f.cache.lock().await;
            cache.project_vm_with_generation(
                &newer,
                "9001".to_string(),
                "newer".to_string(),
                "cp".to_string(),
            );
        }
        let stub = Arc::new(StubRuntime::new(vec![Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub,
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        wrapper.bind_migration_authority(authority.clone()).await;
        let mut journal = entry(
            OperationKind::MigrateVm,
            "vm-mig-lower-noop",
            envelope(migrate_command(
                MigrationRole::Destination,
                "vm-mig-lower-noop",
            )),
        );
        journal.request_metadata.as_mut().unwrap().legacy_generation = Some(9000);
        let outcome = wrapper.execute(journal).await.unwrap();
        assert!(outcome.is_none());
        assert!(
            !f.cache_path.exists(),
            "a lower-generation no-op must not claim success by saving"
        );
        assert!(marker_path(&f.cache_path).exists());
        let pending = read_pending_marker(&f.cache_path);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].vm_id, "vm-mig-lower-noop");
        assert!(pending[0].dead_letter_at.is_none());
        // Give the background worker a chance to run: the obligation is
        // retained and the newer cache row is never regressed to 9000.
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        {
            let cache = f.cache.lock().await;
            let fragment = cache
                .get_fragment("vm", "vm-mig-lower-noop")
                .expect("newer fragment remains");
            assert_eq!(fragment.generation, "9001");
            let spec =
                crate::spec::VmSpec::from_json(std::str::from_utf8(&fragment.spec_json).unwrap())
                    .unwrap();
            assert_eq!((spec.cpus, spec.memory_bytes), (8, 8192));
        }
        assert!(
            marker_path(&f.cache_path).exists(),
            "lower-generation no-op retains the repair obligation"
        );
        assert!(!f.cache_path.exists());
        drop(f);
        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn projection_repair_isolates_permanently_missing_vm_from_other_vms() {
        let f = fixture();
        let mut destination = definition("vm-repair-isolated");
        destination.compute = ComputeSpec::new(4, 4096).unwrap();
        destination.requested_power_state = RequestedPowerState::Running;
        destination.observed_power_state = ObservedPowerState::Unknown;
        destination.storage = vec![observed_storage_attachment()];
        let (_dir, authority, join) =
            running_authority_fixture("vm-repair-isolated", destination.clone(), Some(9000)).await;
        persist_pending_repairs(
            &f.cache_path,
            &[
                PendingDestinationProjection::new(
                    "op-missing".to_string(),
                    "vm-repair-missing".to_string(),
                    None,
                    "1".to_string(),
                    "cp".to_string(),
                ),
                PendingDestinationProjection::new(
                    "op-ok".to_string(),
                    "vm-repair-isolated".to_string(),
                    None,
                    "1".to_string(),
                    "cp".to_string(),
                ),
            ],
        )
        .unwrap();
        let stub = Arc::new(StubRuntime::new(vec![]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub,
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        wrapper.bind_migration_authority(authority.clone()).await;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let cache = f.cache.lock().await;
            if cache
                .get_fragment("vm", "vm-repair-isolated")
                .is_some_and(|fragment| fragment.generation == "9000")
            {
                break;
            }
            drop(cache);
            assert!(
                tokio::time::Instant::now() < deadline,
                "healthy VM repair was starved by a permanently missing marker"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let pending = read_pending_marker(&f.cache_path);
        assert_eq!(
            pending.len(),
            1,
            "dead-lettered missing-VM obligation is retained, healthy item clears"
        );
        assert_eq!(pending[0].operation_id, "op-missing");
        assert_eq!(pending[0].vm_id, "vm-repair-missing");
        assert!(pending[0].dead_letter_at.is_some());
        assert!(pending[0]
            .last_error
            .as_deref()
            .is_some_and(|message| message.contains("not found")));
        let dead_attempts = pending[0].attempts;
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        let pending = read_pending_marker(&f.cache_path);
        assert_eq!(
            pending[0].attempts, dead_attempts,
            "dead-lettered marker must not busy-loop retries"
        );
        drop(f);
        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn projection_repair_save_failure_backs_off_and_dead_letters_at_bound() {
        let f = fixture();
        let mut destination = definition("vm-repair-save");
        destination.compute = ComputeSpec::new(4, 4096).unwrap();
        destination.requested_power_state = RequestedPowerState::Running;
        destination.observed_power_state = ObservedPowerState::Unknown;
        destination.storage = vec![observed_storage_attachment()];
        let (_dir, authority, join) =
            running_authority_fixture("vm-repair-save", destination.clone(), Some(9000)).await;
        // A directory at the cache path makes NodeCache save persistently fail
        // while the sibling marker remains writable.
        std::fs::create_dir(&f.cache_path).unwrap();
        let mut fresh = PendingDestinationProjection::new(
            "op-save-retry".to_string(),
            "vm-repair-save".to_string(),
            Some("9000".to_string()),
            "1".to_string(),
            "cp".to_string(),
        );
        fresh.attempts = 0;
        let mut bounded = PendingDestinationProjection::new(
            "op-save-bound".to_string(),
            "vm-repair-save".to_string(),
            Some("9000".to_string()),
            "1".to_string(),
            "cp".to_string(),
        );
        bounded.attempts = REPAIR_MAX_ATTEMPTS - 1;
        persist_pending_repairs(&f.cache_path, &[fresh, bounded]).unwrap();
        let stub = Arc::new(StubRuntime::new(vec![]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub,
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        let before_bind = now_unix_ms_u64();
        wrapper.bind_migration_authority(authority.clone()).await;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let pending = read_pending_marker(&f.cache_path);
            if pending
                .iter()
                .any(|item| item.operation_id == "op-save-retry" && item.attempts >= 1)
                && pending.iter().any(|item| {
                    item.operation_id == "op-save-bound" && item.dead_letter_at.is_some()
                })
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "save-failure retry state was not persisted"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let pending = read_pending_marker(&f.cache_path);
        let retry = pending
            .iter()
            .find(|item| item.operation_id == "op-save-retry")
            .unwrap();
        assert_eq!(retry.attempts, 1);
        assert!(retry.dead_letter_at.is_none());
        assert!(retry
            .last_error
            .as_deref()
            .is_some_and(|m| m.contains("save")));
        let next = retry
            .next_attempt_at_ms
            .expect("transient retry records a future backoff deadline");
        assert!(
            next > before_bind,
            "retry must be scheduled in the future, not spun immediately"
        );
        let bounded = pending
            .iter()
            .find(|item| item.operation_id == "op-save-bound")
            .unwrap();
        assert_eq!(bounded.attempts, REPAIR_MAX_ATTEMPTS);
        assert!(bounded.dead_letter_at.is_some());
        assert!(bounded.next_attempt_at_ms.is_none());
        assert!(
            marker_path(&f.cache_path).exists(),
            "dead-lettered save-failure obligation is retained in marker"
        );
        // No busy loop: within the 100ms initial backoff the fresh attempt
        // count must not advance again.
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        let pending = read_pending_marker(&f.cache_path);
        let retry = pending
            .iter()
            .find(|item| item.operation_id == "op-save-retry")
            .unwrap();
        assert_eq!(retry.attempts, 1);
        drop(f);
        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn projection_repair_marker_write_and_remove_failures_retry_observably() {
        let f = fixture();
        let mut destination = definition("vm-repair-marker-io");
        destination.compute = ComputeSpec::new(4, 4096).unwrap();
        destination.requested_power_state = RequestedPowerState::Running;
        destination.observed_power_state = ObservedPowerState::Unknown;
        destination.storage = vec![observed_storage_attachment()];
        let (_dir, authority, join) =
            running_authority_fixture("vm-repair-marker-io", destination.clone(), Some(9000)).await;
        let marker = marker_path(&f.cache_path);
        let stub = Arc::new(StubRuntime::new(vec![]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub,
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        // Create the obstruction after load so startup sees no pre-existing
        // marker; a directory at the marker path forces both write (rename
        // over dir) and remove (remove_file on dir) to fail.
        std::fs::create_dir(&marker).unwrap();
        wrapper.bind_migration_authority(authority.clone()).await;
        wrapper
            .enqueue_destination_projection_repair(
                &OperationId::new("op-marker-io").unwrap(),
                &destination.id,
                Some("9000".to_string()),
                "1".to_string(),
                "cp".to_string(),
            )
            .await;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let cache = f.cache.lock().await;
            let projected = cache
                .get_fragment("vm", "vm-repair-marker-io")
                .is_some_and(|fragment| fragment.generation == "9000");
            drop(cache);
            if projected
                && wrapper.pending_repair_persistence_error().await.is_some()
                && wrapper.pending_repair_persistence_dirty().await
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "marker persistence failure must surface and retain obligation"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            marker.is_dir(),
            "failed marker write must not discard the existing path"
        );
        let error = wrapper
            .pending_repair_persistence_error()
            .await
            .expect("persistence error is observable");
        assert!(error.contains("pending-repair marker"));

        // Once the path becomes writable again, the background worker retries
        // the removal of the stale marker and clears the persistence error.
        std::fs::remove_dir(&marker).unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if !wrapper.pending_repair_persistence_dirty().await
                && !wrapper.pending_repair_persistence_error().await.is_some()
                && !marker.exists()
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "failed marker removal was not retried to convergence"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        drop(f);
        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn corrupt_or_unreadable_projection_marker_is_quarantined_and_surfaced() {
        let f = fixture();
        let marker = marker_path(&f.cache_path);
        std::fs::write(&marker, b"{not valid pending marker json").unwrap();
        let stub = Arc::new(StubRuntime::new(vec![]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub,
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        let error = wrapper
            .pending_repair_load_error()
            .expect("corrupt marker load error is surfaced");
        assert!(error.contains("corrupt"));
        assert!(
            !marker.exists(),
            "corrupt marker is renamed to quarantine, not silently discarded"
        );
        let quarantined: Vec<PathBuf> = std::fs::read_dir(f._dir.path())
            .unwrap()
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.contains(".projection-pending.json.corrupt-"))
            })
            .collect();
        assert_eq!(quarantined.len(), 1);
        assert_eq!(
            std::fs::read(&quarantined[0]).unwrap(),
            b"{not valid pending marker json"
        );

        // Unreadable marker path (a directory) is quarantined/preserved and
        // its error surfaced as well.
        let f2 = fixture();
        let marker2 = marker_path(&f2.cache_path);
        std::fs::create_dir(&marker2).unwrap();
        let wrapper2 = Arc::new(ProjectingCoreRuntime::new(
            Arc::new(StubRuntime::new(vec![])),
            f2.cache.clone(),
            f2.cache_path.clone(),
        ));
        let error = wrapper2
            .pending_repair_load_error()
            .expect("unreadable marker load error is surfaced");
        assert!(error.contains("could not read"));
        assert!(!marker2.exists());
        assert!(
            std::fs::read_dir(f2._dir.path())
                .unwrap()
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .any(|path| path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.contains(".projection-pending.json.corrupt-"))),
            "unreadable marker is quarantined, never deleted"
        );
        drop(f);
        drop(f2);
    }

    #[tokio::test]
    async fn migrate_destination_succeeded_projection_uses_authoritative_running_definition() {
        let f = fixture();
        let mut destination = definition("vm-mig-destination");
        destination.storage = vec![observed_storage_attachment()];
        let (_dir, authority, join) =
            running_authority_fixture("vm-mig-destination", destination, Some(9000)).await;
        let stub = Arc::new(StubRuntime::new(vec![Ok(None), Ok(None), Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        wrapper.bind_migration_authority(authority.clone()).await;
        let mut journal = entry(
            OperationKind::MigrateVm,
            "vm-mig-destination",
            envelope(migrate_command(
                MigrationRole::Destination,
                "vm-mig-destination",
            )),
        );
        journal.request_metadata.as_mut().unwrap().legacy_generation = Some(9000);

        let outcome = wrapper.execute(journal.clone()).await.unwrap();
        assert!(outcome.is_none());
        {
            let cache = f.cache.lock().await;
            let fragment = cache
                .get_fragment("vm", "vm-mig-destination")
                .expect("destination projection fragment");
            assert_eq!(fragment.generation, "9000");
            let spec =
                crate::spec::VmSpec::from_json(std::str::from_utf8(&fragment.spec_json).unwrap())
                    .unwrap();
            assert_eq!(spec.desired_state, "Running");
            let evidence = cache
                .vm_power_state_evidence("vm-mig-destination")
                .expect("destination power evidence");
            assert_eq!(evidence.desired_power_state, "running");
            assert_eq!(evidence.observed_power_state, "running");
            let attachments = cache
                .vm_attachment_state("vm-mig-destination")
                .expect("destination attachment projection");
            assert_eq!(attachments.volume_ids, vec!["vol-observed".to_string()]);
            assert_eq!(
                cache.get_generation("vm", "vm-mig-destination"),
                Some(&"9000".to_string())
            );
            assert_eq!(
                attachments.volume_generations.get("vol-observed"),
                Some(&"9000".to_string()),
                "destination attachment telemetry must use the migration global generation",
            );
            cache.validate_projection_invariants().unwrap();
        }
        let persisted = NodeCache::load(&f.cache_path).await.unwrap();
        let evidence = persisted
            .vm_power_state_evidence("vm-mig-destination")
            .expect("persisted destination power evidence");
        assert_eq!(evidence.desired_power_state, "running");
        assert_eq!(evidence.observed_power_state, "running");
        assert_eq!(
            persisted
                .vm_attachment_state("vm-mig-destination")
                .expect("persisted destination attachment")
                .volume_ids,
            vec!["vol-observed".to_string()]
        );

        // Forward-completion replay of the same Succeeded MigrateVm keeps the
        // destination projection converged.
        let outcome = wrapper.execute(journal).await.unwrap();
        assert!(outcome.is_none());
        {
            let cache = f.cache.lock().await;
            assert_eq!(
                cache
                    .vm_power_state_evidence("vm-mig-destination")
                    .unwrap()
                    .observed_power_state,
                "running"
            );
            assert_eq!(
                cache.get_generation("vm", "vm-mig-destination"),
                Some(&"9000".to_string())
            );
        }

        // Without CP request metadata, the destination projection generation
        // is derived from the durable Core operation journal generation, never
        // the small Core resource version (which is 2 here).
        {
            let mut cache = f.cache.lock().await;
            cache.remove_vm_state("vm-mig-destination");
        }
        let mut fallback = entry(
            OperationKind::MigrateVm,
            "vm-mig-destination",
            envelope(migrate_command(
                MigrationRole::Destination,
                "vm-mig-destination",
            )),
        );
        fallback
            .request_metadata
            .as_mut()
            .unwrap()
            .legacy_generation = None;
        let outcome = wrapper.execute(fallback).await.unwrap();
        assert!(outcome.is_none());
        assert_eq!(stub.calls(), 3);
        {
            let cache = f.cache.lock().await;
            assert_eq!(
                cache.get_generation("vm", "vm-mig-destination"),
                Some(&"9000".to_string()),
                "durable journal generation wins over Core resource_version 2"
            );
            assert_eq!(
                cache
                    .vm_power_state_evidence("vm-mig-destination")
                    .unwrap()
                    .observed_power_state,
                "running"
            );
        }
        drop(f);
        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn projection_update_vm_updates_compute_generation_and_preserves_attachments() {
        let f = fixture();
        let mut original = definition("vm-a");
        original.storage = vec![cellhv_core_types::StorageAttachmentRef {
            attachment_id: "vol-0".to_string(),
            storage_ref: "vol-0".to_string(),
            read_only: false,
            size_bytes: None,
            seed_from: None,
            backend_class: None,
            nfs_mount_path: None,
            nfs_fsid: None,
            image_type: None,
            migratable: None,
            direct: None,
            locator: None,
            qos: None,
        }];
        {
            let mut cache = f.cache.lock().await;
            cache.project_vm_with_generation(
                &original,
                "5".to_string(),
                "core".to_string(),
                "core".to_string(),
            );
        }
        let mut updated = original.clone();
        updated.compute = ComputeSpec::new(4, 4096).unwrap();
        updated.resource_version = ResourceVersion::new(2).unwrap();
        let stub = Arc::new(StubRuntime::new(vec![Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        let mut update_entry = entry(
            OperationKind::UpdateVm,
            "vm-a",
            envelope(MutationCommand::UpdateVm {
                definition: updated,
            }),
        );
        update_entry.request_metadata = Some(OperationRequestMetadata {
            requested_by: "cp".to_string(),
            external_operation_id: "ext-update".to_string(),
            request_unix_ms: 1_700_000_000_001,
            legacy_generation: Some(7),
        });
        wrapper.execute(update_entry).await.unwrap();
        let cache = f.cache.lock().await;
        let frag = cache.get_fragment("vm", "vm-a").unwrap();
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        assert_eq!((spec.cpus, spec.memory_bytes), (4, 4096));
        assert_eq!(frag.generation, "7");
        assert_eq!(cache.get_generation("vm", "vm-a"), Some(&"7".to_string()));
        assert_eq!(
            cache
                .vm_attachment_state("vm-a")
                .unwrap()
                .volume_generations
                .get("vol-0"),
            Some(&"5".to_string()),
            "update projection must preserve the attachment generation"
        );
        drop(cache);
        let persisted = NodeCache::load(&f.cache_path).await.unwrap();
        assert_eq!(
            persisted.get_generation("vm", "vm-a"),
            Some(&"7".to_string())
        );
        assert_eq!(
            persisted
                .vm_attachment_state("vm-a")
                .unwrap()
                .volume_generations
                .get("vol-0"),
            Some(&"5".to_string())
        );
    }

    // ---------------------------------------------------------------------
    // End-to-end: a real JournalExecutor+scheduler drives the wrapper through a
    // real store, and the Succeeded terminal outcome lands in NodeCache.
    // ---------------------------------------------------------------------
    #[tokio::test]
    async fn projection_is_driven_by_a_real_journal_execution() {
        use cellhv_core_operations::{AuthorityActor, OperationService, SubmitMutation};
        use cellhv_core_types::HostIdentity;

        let f = fixture();
        let dir = tempfile::tempdir().unwrap();
        // Same umask normalization as `fixture()`: the Core store's fresh-parent
        // integrity check requires an euid-owned 0700/0750 parent.
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let submissions = SubmitMutation {
            operation_id: OperationId::new("end-to-end").unwrap(),
            idempotency_scope: "test".to_string(),
            idempotency_key: IdempotencyKey::new("end-to-end").unwrap(),
            expected_vm_version: Some(ResourceVersion::ONE),
            metadata: OperationRequestMetadata {
                requested_by: "integration-requester".to_string(),
                external_operation_id: "integration-external".to_string(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            },
            command: MutationCommand::CreateVm {
                definition: {
                    let mut def = definition("vm-e2e");
                    def.storage = vec![cellhv_core_types::StorageAttachmentRef {
                        attachment_id: "vol-0".to_string(),
                        storage_ref: "vol-0".to_string(),
                        read_only: false,
                        size_bytes: None,
                        seed_from: None,
                        backend_class: None,
                        nfs_mount_path: None,
                        nfs_fsid: None,
                        image_type: None,
                        migratable: None,
                        direct: None,
                        locator: None,
                        qos: None,
                    }];
                    def.networks = vec![cellhv_core_types::NetworkAttachmentRef {
                        attachment_id: "nic-0".to_string(),
                        network_ref: "net-0".to_string(),
                        mac_address: None,
                        addressing: None,
                        firewall_policy_json: None,
                        l2: None,
                    }];
                    def
                },
            },
        };
        let mut service = OperationService::create_new(
            &dir.path().join("core.db"),
            &HostIdentity {
                id: cellhv_core_types::HostId::new("node-1").unwrap(),
                resource_version: ResourceVersion::ONE,
            },
        )
        .unwrap();
        service.submit(submissions).unwrap();

        let (authority, join) = AuthorityActor::spawn(service, 32).unwrap();
        let execution = authority.execution_handle();
        let stub = Arc::new(StubRuntime::new(vec![Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub,
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        let executor =
            cellhv_core_executor::JournalExecutor::start(execution, wrapper, 1, 2).unwrap();
        let scan = executor.scan_ready().await.unwrap();
        assert_eq!(scan.scheduled.len(), 1);
        let report = executor.shutdown().await.unwrap();
        assert_eq!(report.completed, 1);
        authority.shutdown().await.unwrap();
        join.join().await.unwrap();

        // The Succeeded CreateVm was projected into the compatibility cache and
        // persisted.
        let cache = f.cache.lock().await;
        let frag = cache.get_fragment("vm", "vm-e2e").unwrap();
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap()).unwrap();
        assert_eq!(spec.disks[0].volume_id, "vol-0");
        assert_eq!(spec.nics[0].network_id, "net-0");
        assert_eq!(frag.updated_by, "integration-requester");
        assert_eq!(frag.updated_at, "1700000000000");
        let persisted = NodeCache::load(&f.cache_path).await.unwrap();
        assert!(persisted.get_fragment("vm", "vm-e2e").is_some());
        drop(cache);
    }

    #[tokio::test]
    async fn projection_noop_arms_leave_cache_untouched() {
        let f = fixture();
        let commands = [
            (
                OperationKind::SnapshotVm,
                MutationCommand::SnapshotVm {
                    vm_id: VmId::new("vm-b").unwrap(),
                    snapshot_name: "snap-0".to_string(),
                },
            ),
            (
                OperationKind::RestoreSnapshot,
                MutationCommand::RestoreSnapshot {
                    vm_id: VmId::new("vm-b").unwrap(),
                    snapshot_path: "snap-0".to_string(),
                    expected_generation: ResourceVersion::ONE,
                    restore_options: Default::default(),
                },
            ),
        ];
        for (kind, command) in commands {
            let stub = Arc::new(StubRuntime::new(vec![Ok(None)]));
            let wrapper = Arc::new(ProjectingCoreRuntime::new(
                stub.clone(),
                f.cache.clone(),
                f.cache_path.clone(),
            ));
            let outcome = wrapper
                .execute(entry(kind, "vm-b", envelope(command)))
                .await
                .unwrap();
            assert!(
                outcome.is_none(),
                "no-op arm must preserve the Succeeded outcome"
            );
        }
        // None of the out-of-RC-lifecycle commands may project or persist.
        let cache = f.cache.lock().await;
        assert!(!cache.get_fragment("vm", "vm-b").is_some());
        assert!(!cache.get_generation("vm", "vm-b").is_some());
        assert!(!cache.vm_attachment_state("vm-b").is_some());
        drop(cache);
        assert!(!f.cache_path.exists());
    }

    #[tokio::test]
    async fn projection_persist_failure_never_changes_the_outcome() {
        // Point the cache path at a directory that does not exist so save()
        // fails. The wrapper must still return the Succeeded outcome unchanged
        // and keep the projection in memory (the startup rebuild repairs the
        // on-disk staleness on the next restart).
        let f = fixture();
        let bad_path = f._dir.path().join("missing").join("cache.json");
        let stub = Arc::new(StubRuntime::new(vec![Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            bad_path,
        ));
        let outcome = wrapper
            .execute(entry(
                OperationKind::CreateVm,
                "vm-a",
                envelope(MutationCommand::CreateVm {
                    definition: definition("vm-a"),
                }),
            ))
            .await
            .unwrap();
        assert!(outcome.is_none());
        // Projection ran in-memory despite the persist failure; the returned
        // Result is untouched.
        assert!(f.cache.lock().await.get_fragment("vm", "vm-a").is_some());
    }

    /// M2.4 fault point 4 (after the provider effect, before the
    /// compatibility projection): simulated process death at the window
    /// leaves the effect done, the operation `running`, and the NodeCache
    /// un-projected. A restart rebuilds the cache from the Core store's
    /// desired state (repairing the projection gap), never re-executes the
    /// effect, and the operator resolution records the outcome the effect
    /// already had.
    #[tokio::test]
    async fn fault_after_effect_before_projection_is_repaired_by_rebuild() {
        use cellhv_core_executor::{FaultPoint, FaultRuntime};
        use cellhv_core_operations::{AuthorityActor, OperationService, SubmitMutation};
        use cellhv_core_types::HostIdentity;

        let f = fixture();
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let submissions = SubmitMutation {
            operation_id: OperationId::new("fault-p4").unwrap(),
            idempotency_scope: "test".to_string(),
            idempotency_key: IdempotencyKey::new("fault-p4").unwrap(),
            expected_vm_version: Some(ResourceVersion::ONE),
            metadata: OperationRequestMetadata {
                requested_by: "integration-requester".to_string(),
                external_operation_id: "integration-external".to_string(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            },
            command: MutationCommand::CreateVm {
                definition: definition("vm-p4"),
            },
        };
        let db_path = dir.path().join("core.db");
        let mut service = OperationService::create_new(
            &db_path,
            &HostIdentity {
                id: cellhv_core_types::HostId::new("node-1").unwrap(),
                resource_version: ResourceVersion::ONE,
            },
        )
        .unwrap();
        service.submit(submissions).unwrap();

        let (authority, join) = AuthorityActor::spawn(service, 32).unwrap();
        let execution = authority.execution_handle();
        // The fault runtime sits INSIDE the projecting wrapper: the stub
        // (provider effect) completes, then the task parks before the
        // projection can run.
        let stub = Arc::new(StubRuntime::new(vec![Ok(None), Ok(None)]));
        let fault = FaultRuntime::park_at(FaultPoint::AfterEffect, stub.clone());
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            fault.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        let executor =
            cellhv_core_executor::JournalExecutor::start(execution, wrapper, 1, 2).unwrap();
        executor.scan_ready().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), fault.reached.notified())
            .await
            .expect("fault point must be reached");
        assert_eq!(
            stub.calls(),
            1,
            "the effect completed before the fault point"
        );
        // Process death at the fault point.
        executor.abort().await.unwrap();
        authority.shutdown().await.unwrap();
        join.join().await.unwrap();

        // The projection never ran: the cache has no fragment, and the
        // operation is still running with its claim fence.
        {
            let cache = f.cache.lock().await;
            assert!(cache.get_fragment("vm", "vm-p4").is_none());
        }

        // Restart: the production composition rebuilds the NodeCache from
        // the Core store's desired state before the executor starts.
        let service = OperationService::open_existing(&db_path).unwrap();
        let rebuild_vms = service.vms().unwrap();
        {
            let mut cache = f.cache.lock().await;
            cache.rebuild_from_core(&rebuild_vms);
        }
        {
            let cache = f.cache.lock().await;
            assert!(
                cache.get_fragment("vm", "vm-p4").is_some(),
                "the rebuild repairs the projection gap from desired state"
            );
        }
        let (authority, join) = AuthorityActor::spawn(service, 32).unwrap();
        let execution = authority.execution_handle();
        execution.classify_restart_interrupted().await.unwrap();
        let restart = execution.restart_operations().await.unwrap();
        assert_eq!(restart.len(), 1);
        assert_eq!(
            restart[0].disposition,
            cellhv_core_operations::RestartDisposition::InspectRequired
        );

        // The restarted executor never re-executes the effect.
        let executor = cellhv_core_executor::JournalExecutor::start(
            execution,
            Arc::new(ProjectingCoreRuntime::new(
                stub.clone(),
                f.cache.clone(),
                f.cache_path.clone(),
            )),
            1,
            2,
        )
        .unwrap();
        executor.scan_ready().await.unwrap();
        assert_eq!(stub.calls(), 1, "no second effect after restart");

        // Operator resolution: the effect did happen.
        authority
            .resolve_inspect_required(
                OperationId::new("fault-p4").unwrap(),
                true,
                "effect completed before fault point 4".to_string(),
            )
            .await
            .unwrap();
        let resolved = authority
            .operation(OperationId::new("fault-p4").unwrap())
            .await
            .unwrap();
        assert_eq!(
            resolved.operation.status,
            cellhv_core_types::OperationStatus::Succeeded
        );
        executor.shutdown().await.unwrap();
        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    fn volume_envelope(command: MutationCommand) -> serde_json::Value {
        serde_json::json!({
            "command": command,
            "expected_vm_version": null,
        })
    }

    fn volume_entry(
        kind: OperationKind,
        volume_id: &str,
        request: serde_json::Value,
    ) -> OperationJournalEntry {
        let mut entry = entry(kind, "unused-vm", request);
        entry.operation.subject = cellhv_core_types::OperationSubject::Volume(
            cellhv_core_types::VolumeId::new(volume_id).unwrap(),
        );
        entry
    }

    #[tokio::test]
    async fn attach_and_detach_project_into_the_vm_fragment_and_attachment_axis() {
        let f = fixture();
        {
            let mut cache = f.cache.lock().await;
            cache.project_vm(&definition("vm-a"), "1".to_string(), "core".to_string());
        }
        let attachment = cellhv_core_types::StorageAttachmentRef {
            attachment_id: "disk-1".to_owned(),
            storage_ref: "vol-1".to_owned(),
            read_only: false,
            size_bytes: Some(4096),
            seed_from: None,
            backend_class: Some("nfs".to_owned()),
            nfs_mount_path: Some("/mnt/chv-shared".to_owned()),
            nfs_fsid: Some("fsid-1".to_owned()),
            image_type: Some("raw".to_owned()),
            migratable: Some(true),
            direct: Some(true),
            locator: None,
            qos: None,
        };
        let stub = Arc::new(StubRuntime::new(vec![Ok(None), Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        wrapper
            .execute(entry(
                OperationKind::AttachVolume,
                "vm-a",
                envelope(MutationCommand::AttachVolume {
                    vm_id: VmId::new("vm-a").unwrap(),
                    attachment: attachment.clone(),
                    online: false,
                }),
            ))
            .await
            .expect("attach projects over a Succeeded outcome");
        {
            let cache = f.cache.lock().await;
            let frag = cache.get_fragment("vm", "vm-a").expect("fragment");
            let spec =
                crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).expect("utf8"))
                    .expect("projected spec parses");
            assert_eq!(spec.disks.len(), 1);
            let disk = &spec.disks[0];
            assert_eq!(disk.volume_id, "vol-1");
            assert_eq!(disk.size_bytes, Some(4096));
            assert_eq!(disk.direct, Some(true));
            let nfs = disk.nfs.as_ref().expect("nfs identity survives projection");
            assert_eq!(nfs.mount_path, "/mnt/chv-shared");
            assert_eq!(nfs.fsid, "fsid-1");
            assert_eq!(
                cache
                    .vm_attachment_state("vm-a")
                    .expect("attachment state")
                    .volume_ids,
                vec!["vol-1".to_owned()]
            );
        }

        wrapper
            .execute(entry(
                OperationKind::DetachVolume,
                "vm-a",
                envelope(MutationCommand::DetachVolume {
                    vm_id: VmId::new("vm-a").unwrap(),
                    attachment_id: attachment.attachment_id.clone(),
                    storage_ref: attachment.storage_ref.clone(),
                }),
            ))
            .await
            .expect("detach projects over a Succeeded outcome");
        let cache = f.cache.lock().await;
        let frag = cache.get_fragment("vm", "vm-a").expect("fragment");
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).expect("utf8"))
                .expect("projected spec parses");
        assert!(
            spec.disks.is_empty(),
            "detach must remove the projected disk"
        );
        assert!(cache
            .vm_attachment_state("vm-a")
            .map(|state| state.volume_ids.is_empty())
            .unwrap_or(true));
    }

    #[tokio::test]
    async fn network_attach_replace_and_detach_project_into_fragment_and_axis() {
        use cellhv_core_types::{NetworkAttachmentL2, NetworkAttachmentRef, NicAddressing};

        let f = fixture();
        {
            let mut cache = f.cache.lock().await;
            cache.project_vm(&definition("vm-a"), "1".to_string(), "core".to_string());
        }
        let first = NetworkAttachmentRef {
            attachment_id: "vm-a-net-0".to_owned(),
            network_ref: "net-0".to_owned(),
            mac_address: Some("02:00:00:00:00:01".to_owned()),
            addressing: Some(NicAddressing {
                ip_address: "10.200.0.11".to_owned(),
                cidr: "10.200.0.0/24".to_owned(),
                gateway: "10.200.0.1".to_owned(),
            }),
            firewall_policy_json: Some("{\"rules\":[]}".to_owned()),
            l2: Some(NetworkAttachmentL2 {
                vlan_id: Some(42),
                uplink_iface: Some("eth0".to_owned()),
                l2_segment_id: Some("seg-1".to_owned()),
                mtu: Some(1500),
                dhcp_mode: Some("external".to_owned()),
                migratable: true,
                role: Some("tenant".to_owned()),
            }),
        };
        // A second NIC on the SAME network must project independently: network
        // attachment uniqueness is by attachment_id, not network_ref.
        let second = NetworkAttachmentRef {
            attachment_id: "vm-a-net-0-b".to_owned(),
            network_ref: "net-0".to_owned(),
            mac_address: Some("02:00:00:00:00:02".to_owned()),
            addressing: None,
            firewall_policy_json: None,
            l2: None,
        };
        let replacement = NetworkAttachmentRef {
            attachment_id: "vm-a-net-0".to_owned(),
            network_ref: "net-1".to_owned(),
            mac_address: Some("02:00:00:00:00:03".to_owned()),
            addressing: None,
            firewall_policy_json: Some("{\"rules\":[1]}".to_owned()),
            l2: Some(NetworkAttachmentL2 {
                vlan_id: Some(7),
                uplink_iface: Some("eth1".to_owned()),
                ..Default::default()
            }),
        };
        let stub = Arc::new(StubRuntime::new(vec![
            Ok(None),
            Ok(None),
            Ok(None),
            Ok(None),
            Ok(None),
        ]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        wrapper
            .execute(entry(
                OperationKind::AttachNetwork,
                "vm-a",
                envelope(MutationCommand::AttachNetwork {
                    vm_id: VmId::new("vm-a").unwrap(),
                    attachment: first.clone(),
                    online: false,
                }),
            ))
            .await
            .expect("attach projects over a Succeeded outcome");
        {
            let cache = f.cache.lock().await;
            let frag = cache.get_fragment("vm", "vm-a").expect("fragment");
            let spec =
                crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).expect("utf8"))
                    .expect("projected spec parses");
            assert_eq!(spec.nics.len(), 1);
            let nic = &spec.nics[0];
            assert_eq!(nic.network_id, "net-0");
            assert_eq!(nic.attachment_id.as_deref(), Some("vm-a-net-0"));
            assert_eq!(nic.ip_address, "10.200.0.11");
            assert_eq!(nic.cidr, "10.200.0.0/24");
            assert_eq!(nic.gateway, "10.200.0.1");
            assert_eq!(nic.firewall_policy_json.as_deref(), Some("{\"rules\":[]}"));
            assert_eq!(nic.vlan_id, Some(42));
            assert_eq!(nic.uplink_iface.as_deref(), Some("eth0"));
            assert_eq!(nic.l2_segment_id.as_deref(), Some("seg-1"));
            assert_eq!(nic.mtu, Some(1500));
            assert_eq!(nic.dhcp_mode.as_deref(), Some("external"));
            assert_eq!(nic.migratable, Some(true));
            assert_eq!(nic.role.as_deref(), Some("tenant"));
            let state = cache.vm_attachment_state("vm-a").expect("attachment state");
            assert_eq!(state.nics.len(), 1);
            assert_eq!(state.nics[0].nic_id, "vm-a-net-0::net-0");
            assert_eq!(state.nics[0].network_id, "net-0");
        }

        wrapper
            .execute(entry(
                OperationKind::AttachNetwork,
                "vm-a",
                envelope(MutationCommand::AttachNetwork {
                    vm_id: VmId::new("vm-a").unwrap(),
                    attachment: second.clone(),
                    online: false,
                }),
            ))
            .await
            .expect("second attach projects");
        {
            let cache = f.cache.lock().await;
            let frag = cache.get_fragment("vm", "vm-a").expect("fragment");
            let spec =
                crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).expect("utf8"))
                    .expect("projected spec parses");
            assert_eq!(spec.nics.len(), 2);
            assert_eq!(spec.nics[1].network_id, "net-0");
            assert_eq!(spec.nics[1].attachment_id.as_deref(), Some("vm-a-net-0-b"));
            assert_eq!(
                cache
                    .vm_attachment_state("vm-a")
                    .expect("attachment state")
                    .nics
                    .len(),
                2
            );
        }

        wrapper
            .execute(entry(
                OperationKind::ReplaceNetworkAttachment,
                "vm-a",
                envelope(MutationCommand::ReplaceNetworkAttachment {
                    vm_id: VmId::new("vm-a").unwrap(),
                    attachment_id: "vm-a-net-0".to_owned(),
                    attachment: replacement.clone(),
                }),
            ))
            .await
            .expect("replace projects atomically");
        {
            let cache = f.cache.lock().await;
            let frag = cache.get_fragment("vm", "vm-a").expect("fragment");
            let spec =
                crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).expect("utf8"))
                    .expect("projected spec parses");
            assert_eq!(spec.nics.len(), 2);
            assert_eq!(spec.nics[0].network_id, "net-1");
            assert_eq!(spec.nics[0].attachment_id.as_deref(), Some("vm-a-net-0"));
            assert_eq!(spec.nics[0].vlan_id, Some(7));
            assert_eq!(spec.nics[1].network_id, "net-0");
            assert_eq!(spec.nics[1].attachment_id.as_deref(), Some("vm-a-net-0-b"));
            let state = cache.vm_attachment_state("vm-a").expect("attachment state");
            assert_eq!(state.nics.len(), 2);
            assert_eq!(state.nics[0].nic_id, "vm-a-net-0::net-1");
            assert_eq!(state.nics[0].network_id, "net-1");
        }

        for attachment_id in ["vm-a-net-0-b", "vm-a-net-0"] {
            wrapper
                .execute(entry(
                    OperationKind::DetachNetwork,
                    "vm-a",
                    envelope(MutationCommand::DetachNetwork {
                        vm_id: VmId::new("vm-a").unwrap(),
                        attachment_id: attachment_id.to_owned(),
                    }),
                ))
                .await
                .expect("detach projects");
        }
        let cache = f.cache.lock().await;
        let frag = cache.get_fragment("vm", "vm-a").expect("fragment");
        let spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).expect("utf8"))
                .expect("projected spec parses");
        assert!(spec.nics.is_empty());
        assert!(cache
            .vm_attachment_state("vm-a")
            .map(|state| state.nics.is_empty() && state.volume_ids.is_empty())
            .unwrap_or(true));
    }

    #[tokio::test]
    async fn volume_commands_skip_vm_projection() {
        let f = fixture();
        let stub = Arc::new(StubRuntime::new(vec![Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        let outcome = wrapper
            .execute(volume_entry(
                OperationKind::SnapshotVolume,
                "vol-a",
                volume_envelope(MutationCommand::SnapshotVolume {
                    volume_id: cellhv_core_types::VolumeId::new("vol-a").unwrap(),
                    snapshot_name: "snap-1".to_owned(),
                    source_generation: ResourceVersion::new(2).unwrap(),
                }),
            ))
            .await
            .unwrap();
        assert!(outcome.is_none());
        assert_eq!(stub.calls(), 1);
        // A volume-subject operation never touches the VM axis: a skipped
        // projection writes no cache snapshot.
        assert!(
            !f.cache_path.exists(),
            "volume projection must not save the VM cache"
        );
        let cache = f.cache.lock().await;
        assert!(cache.get_fragment("vm", "vol-a").is_none());
        cache.validate_projection_invariants().unwrap();
    }

    #[tokio::test]
    async fn vm_snapshot_still_requires_matching_vm_subject() {
        let valid = entry(
            OperationKind::SnapshotVm,
            "vm-a",
            envelope(MutationCommand::SnapshotVm {
                vm_id: VmId::new("vm-a").unwrap(),
                snapshot_name: "snap-1".to_owned(),
            }),
        );
        assert!(valid.operation.validate().is_ok());

        // A SnapshotVm journaled against a volume subject is structurally
        // invalid and must never project.
        let wrong_class = volume_entry(
            OperationKind::SnapshotVm,
            "vol-a",
            envelope(MutationCommand::SnapshotVm {
                vm_id: VmId::new("vm-a").unwrap(),
                snapshot_name: "snap-1".to_owned(),
            }),
        );
        assert!(wrong_class.operation.validate().is_err());

        // A matching VM subject still skips projection when the envelope
        // names a different VM (the projection never guesses the axis).
        let wrong_envelope = entry(
            OperationKind::SnapshotVm,
            "vm-a",
            envelope(MutationCommand::SnapshotVm {
                vm_id: VmId::new("vm-b").unwrap(),
                snapshot_name: "snap-1".to_owned(),
            }),
        );
        let f = fixture();
        let stub = Arc::new(StubRuntime::new(vec![Ok(None), Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        wrapper.execute(wrong_class).await.unwrap();
        wrapper.execute(wrong_envelope).await.unwrap();
        assert_eq!(stub.calls(), 2);
        assert!(!f.cache_path.exists());
    }

    #[tokio::test]
    async fn restore_snapshot_projection_is_a_vm_subject_noop() {
        let matching = entry(
            OperationKind::RestoreSnapshot,
            "vm-a",
            envelope(MutationCommand::RestoreSnapshot {
                vm_id: VmId::new("vm-a").unwrap(),
                snapshot_path: "snap-1".to_owned(),
                expected_generation: ResourceVersion::ONE,
                restore_options: Default::default(),
            }),
        );
        assert!(matching.operation.validate().is_ok());

        // A RestoreSnapshot journaled against a volume subject is structurally
        // invalid and must never project.
        let wrong_class = volume_entry(
            OperationKind::RestoreSnapshot,
            "vol-a",
            envelope(MutationCommand::RestoreSnapshot {
                vm_id: VmId::new("vm-a").unwrap(),
                snapshot_path: "snap-1".to_owned(),
                expected_generation: ResourceVersion::ONE,
                restore_options: Default::default(),
            }),
        );
        assert!(wrong_class.operation.validate().is_err());

        // A matching VM subject still skips projection when the envelope names
        // a different VM; neither path writes to the VM cache.
        let wrong_envelope = entry(
            OperationKind::RestoreSnapshot,
            "vm-a",
            envelope(MutationCommand::RestoreSnapshot {
                vm_id: VmId::new("vm-b").unwrap(),
                snapshot_path: "snap-1".to_owned(),
                expected_generation: ResourceVersion::ONE,
                restore_options: Default::default(),
            }),
        );
        let f = fixture();
        let stub = Arc::new(StubRuntime::new(vec![Ok(None), Ok(None), Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        assert!(wrapper.execute(matching).await.unwrap().is_none());
        wrapper.execute(wrong_class).await.unwrap();
        wrapper.execute(wrong_envelope).await.unwrap();
        assert_eq!(stub.calls(), 3);
        assert!(
            !f.cache_path.exists(),
            "journal-only restore projection must not save the VM cache"
        );
        let cache = f.cache.lock().await;
        assert!(cache.get_fragment("vm", "vm-a").is_none());
        assert!(cache.get_generation("vm", "vm-a").is_none());
    }

    fn volume_fragment(volume_id: &str, generation: &str) -> crate::cache::DesiredStateFragment {
        crate::cache::DesiredStateFragment {
            id: volume_id.to_string(),
            kind: "volume".to_string(),
            generation: generation.to_string(),
            spec_json: b"{}".to_vec(),
            policy_json: Vec::new(),
            updated_at: "2024-01-01T00:00:00Z".to_string(),
            updated_by: "cp".to_string(),
        }
    }

    fn delete_volume_command(volume_id: &str) -> MutationCommand {
        MutationCommand::DeleteVolume {
            volume_id: cellhv_core_types::VolumeId::new(volume_id).unwrap(),
            source_generation: ResourceVersion::new(3).unwrap(),
            expected_generation: ResourceVersion::new(3).unwrap(),
            backend_class: "local".to_string(),
            nfs_mount_path: None,
            nfs_fsid: None,
            image_type: None,
            migratable: None,
            owner_id: "u-operator".to_string(),
            volume_kind: "data".to_string(),
            create_reclaim_operation_id: None,
            create_reclaim_vm_id: None,
        }
    }

    fn create_volume_command(volume_id: &str) -> MutationCommand {
        MutationCommand::CreateVolume {
            volume_id: cellhv_core_types::VolumeId::new(volume_id).unwrap(),
            source_generation: ResourceVersion::new(3).unwrap(),
            backend_class: "local".to_string(),
            size_bytes: 4096,
            image_type: Some("raw".to_string()),
            migratable: Some(true),
            nfs_mount_path: None,
            nfs_fsid: None,
            owner_id: "u-operator".to_string(),
            volume_kind: "data".to_string(),
        }
    }

    #[tokio::test]
    async fn create_volume_projection_records_volume_generation_without_vm_or_handle() {
        let f = fixture();
        {
            let mut cache = f.cache.lock().await;
            cache
                .volume_handles
                .insert("vol-new".to_string(), "stale-handle".to_string());
            cache.store_fragment("volume", "vol-keep", volume_fragment("vol-keep", "2"));
            cache.observe_generation("volume", "vol-keep", "2");
        }
        let stub = Arc::new(StubRuntime::new(vec![Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        let outcome = wrapper
            .execute(volume_entry(
                OperationKind::CreateVolume,
                "vol-new",
                volume_envelope(create_volume_command("vol-new")),
            ))
            .await
            .unwrap();
        assert!(outcome.is_none());
        assert_eq!(stub.calls(), 1);
        {
            let cache = f.cache.lock().await;
            assert_eq!(
                cache
                    .get_generation("volume", "vol-new")
                    .map(String::as_str),
                None,
                "a standalone volume has no fragment, so no orphan generation entry is created"
            );
            assert_eq!(
                cache.observed_volume_generation("vol-new"),
                Some("3"),
                "the source generation is recorded in node-bound observed evidence"
            );
            assert!(
                !cache.volume_handles.contains_key("vol-new"),
                "a provision-only create is born unattached and must not retain a handle"
            );
            assert!(cache.get_fragment("vm", "vol-new").is_none());
            assert!(cache.get_fragment("volume", "vol-new").is_none());
            assert_eq!(
                cache
                    .get_fragment("volume", "vol-keep")
                    .map(|fragment| fragment.generation.as_str()),
                Some("2"),
                "unrelated volume facts survive"
            );
            cache.validate_projection_invariants().unwrap();
        }
        let persisted = NodeCache::load(&f.cache_path).await.unwrap();
        persisted.validate_projection_invariants().unwrap();
        assert_eq!(
            persisted
                .get_generation("volume", "vol-new")
                .map(String::as_str),
            None
        );
        assert_eq!(persisted.observed_volume_generation("vol-new"), Some("3"));
        assert!(!persisted.volume_handles.contains_key("vol-new"));
    }

    #[tokio::test]
    async fn create_volume_projection_skips_subject_mismatch_and_non_volume_subject() {
        let f = fixture();
        {
            let mut cache = f.cache.lock().await;
            cache
                .volume_handles
                .insert("vol-new".to_string(), "existing-handle".to_string());
        }
        let stub = Arc::new(StubRuntime::new(vec![Ok(None), Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        wrapper
            .execute(volume_entry(
                OperationKind::CreateVolume,
                "vol-other",
                volume_envelope(create_volume_command("vol-new")),
            ))
            .await
            .unwrap();
        wrapper
            .execute(entry(
                OperationKind::CreateVolume,
                "vm-a",
                volume_envelope(create_volume_command("vol-new")),
            ))
            .await
            .unwrap();
        assert_eq!(stub.calls(), 2);
        assert!(
            !f.cache_path.exists(),
            "a skipped projection must not persist a cache snapshot"
        );
        let cache = f.cache.lock().await;
        assert!(cache.get_generation("volume", "vol-new").is_none());
        assert_eq!(
            cache.volume_handles.get("vol-new").map(String::as_str),
            Some("existing-handle")
        );
    }

    #[tokio::test]
    async fn delete_volume_projection_forgets_volume_facts_and_persists() {
        let f = fixture();
        {
            let mut cache = f.cache.lock().await;
            cache.store_fragment("volume", "vol-del", volume_fragment("vol-del", "4"));
            cache.store_fragment("volume", "vol-keep", volume_fragment("vol-keep", "2"));
            cache.observe_generation("volume", "vol-del", "4");
            cache.observe_generation("volume", "vol-keep", "2");
            cache
                .volume_handles
                .insert("vol-del".to_string(), "handle-del".to_string());
            cache
                .volume_handles
                .insert("vol-keep".to_string(), "handle-keep".to_string());
            cache.observe_vm_attachment("vm-a", &["vol-del".to_string()], &[]);
            cache.observe_vm_attachment(
                "vm-b",
                &["vol-del".to_string(), "vol-keep".to_string()],
                &[],
            );
        }
        let stub = Arc::new(StubRuntime::new(vec![Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        let outcome = wrapper
            .execute(volume_entry(
                OperationKind::DeleteVolume,
                "vol-del",
                volume_envelope(delete_volume_command("vol-del")),
            ))
            .await
            .unwrap();
        assert!(outcome.is_none());
        assert_eq!(stub.calls(), 1);
        {
            let cache = f.cache.lock().await;
            assert!(cache.get_fragment("volume", "vol-del").is_none());
            assert!(cache.get_generation("volume", "vol-del").is_none());
            assert!(!cache.volume_handles.contains_key("vol-del"));
            assert!(cache.vm_attachment_state("vm-a").is_none());
            let vm_b = cache
                .vm_attachment_state("vm-b")
                .expect("vm-b remains attached");
            assert_eq!(vm_b.volume_ids, vec!["vol-keep".to_string()]);
            assert_eq!(
                cache
                    .get_fragment("volume", "vol-keep")
                    .map(|fragment| fragment.generation.as_str()),
                Some("2"),
                "unrelated volumes must survive the delete projection"
            );
            assert_eq!(
                cache
                    .get_generation("volume", "vol-keep")
                    .map(String::as_str),
                Some("2")
            );
            assert!(cache.volume_handles.contains_key("vol-keep"));
            cache.validate_projection_invariants().unwrap();
        }
        let persisted = NodeCache::load(&f.cache_path).await.unwrap();
        persisted.validate_projection_invariants().unwrap();
        assert!(persisted.get_fragment("volume", "vol-del").is_none());
        assert!(persisted.get_generation("volume", "vol-del").is_none());
        assert!(!persisted.volume_handles.contains_key("vol-del"));
        assert!(persisted.vm_attachment_state("vm-a").is_none());
        assert!(persisted.get_fragment("volume", "vol-keep").is_some());
    }

    #[tokio::test]
    async fn delete_volume_projection_skips_mismatched_or_non_volume_subject() {
        let f = fixture();
        {
            let mut cache = f.cache.lock().await;
            cache.store_fragment("volume", "vol-del", volume_fragment("vol-del", "4"));
            cache.observe_generation("volume", "vol-del", "4");
            cache
                .volume_handles
                .insert("vol-del".to_string(), "handle-del".to_string());
        }
        let stub = Arc::new(StubRuntime::new(vec![Ok(None), Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        // Durable operation subject disagrees with the command volume id.
        wrapper
            .execute(volume_entry(
                OperationKind::DeleteVolume,
                "vol-other",
                volume_envelope(delete_volume_command("vol-del")),
            ))
            .await
            .unwrap();
        // A VM-subject journal row carrying a DeleteVolume command is not a
        // valid volume projection.
        wrapper
            .execute(entry(
                OperationKind::DeleteVolume,
                "vm-a",
                volume_envelope(delete_volume_command("vol-del")),
            ))
            .await
            .unwrap();
        assert_eq!(stub.calls(), 2);
        assert!(
            !f.cache_path.exists(),
            "a skipped projection must not persist a cache snapshot"
        );
        let cache = f.cache.lock().await;
        assert!(cache.get_fragment("volume", "vol-del").is_some());
        assert_eq!(
            cache
                .get_generation("volume", "vol-del")
                .map(String::as_str),
            Some("4")
        );
        assert!(cache.volume_handles.contains_key("vol-del"));
    }

    fn resize_volume_command(volume_id: &str) -> MutationCommand {
        MutationCommand::ResizeVolume {
            volume_id: cellhv_core_types::VolumeId::new(volume_id).unwrap(),
            source_generation: ResourceVersion::new(3).unwrap(),
            expected_generation: ResourceVersion::new(3).unwrap(),
            backend_class: "local".to_string(),
            size_bytes: 8192,
            current_size_bytes: 4096,
            image_type: Some("raw".to_string()),
            migratable: Some(true),
            nfs_mount_path: None,
            nfs_fsid: None,
            owner_id: "u-operator".to_string(),
            volume_kind: "data".to_string(),
            attached_vm_id: None,
            online: false,
            attachment_id: None,
        }
    }

    #[tokio::test]
    async fn resize_volume_projection_updates_generation_without_vm_or_handle_changes() {
        let f = fixture();
        {
            let mut cache = f.cache.lock().await;
            cache
                .volume_handles
                .insert("vol-resize".to_string(), "handle-keep".to_string());
            cache.store_fragment("volume", "vol-resize", volume_fragment("vol-resize", "2"));
            cache.observe_generation("volume", "vol-resize", "2");
        }
        let stub = Arc::new(StubRuntime::new(vec![Ok(None), Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        // Without legacy metadata the direction observes the command's
        // source generation.
        let outcome = wrapper
            .execute(volume_entry(
                OperationKind::ResizeVolume,
                "vol-resize",
                volume_envelope(resize_volume_command("vol-resize")),
            ))
            .await
            .unwrap();
        assert!(outcome.is_none());
        {
            let cache = f.cache.lock().await;
            assert_eq!(
                cache
                    .get_generation("volume", "vol-resize")
                    .map(String::as_str),
                Some("3")
            );
            assert_eq!(
                cache.volume_handles.get("vol-resize").map(String::as_str),
                Some("handle-keep"),
                "resize must not alter attachment handles"
            );
            assert_eq!(
                cache
                    .get_fragment("volume", "vol-resize")
                    .map(|fragment| fragment.generation.as_str()),
                Some("3"),
                "resize advances the paired volume fragment with its generation"
            );
            assert!(cache.get_fragment("vm", "vol-resize").is_none());
            assert!(cache.vm_attachment_state("vol-resize").is_none());
            cache.validate_projection_invariants().unwrap();
        }
        let persisted = NodeCache::load(&f.cache_path).await.unwrap();
        persisted.validate_projection_invariants().unwrap();
        assert_eq!(
            persisted
                .get_generation("volume", "vol-resize")
                .map(String::as_str),
            Some("3")
        );

        // Carry legacy_generation from request metadata (the CP dispatch
        // generation) and project that instead.
        let mut with_metadata = volume_entry(
            OperationKind::ResizeVolume,
            "vol-resize",
            volume_envelope(resize_volume_command("vol-resize")),
        );
        with_metadata
            .request_metadata
            .as_mut()
            .unwrap()
            .legacy_generation = Some(5);
        wrapper.execute(with_metadata).await.unwrap();
        let cache = f.cache.lock().await;
        assert_eq!(
            cache
                .get_generation("volume", "vol-resize")
                .map(String::as_str),
            Some("5")
        );
    }

    #[tokio::test]
    async fn volume_subject_commands_keep_cache_valid_and_reloadable() {
        let f = fixture();
        let stub = Arc::new(StubRuntime::new(vec![
            Ok(None),
            Ok(None),
            Ok(None),
            Ok(None),
        ]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));

        wrapper
            .execute(volume_entry(
                OperationKind::CreateVolume,
                "vol-flow",
                volume_envelope(create_volume_command("vol-flow")),
            ))
            .await
            .unwrap();
        let persisted = NodeCache::load(&f.cache_path).await.unwrap();
        persisted.validate_projection_invariants().unwrap();
        assert_eq!(persisted.observed_volume_generation("vol-flow"), Some("3"));
        assert_eq!(persisted.get_generation("volume", "vol-flow"), None);
        assert!(persisted.volume_fragments.is_empty());

        let mut resize = volume_entry(
            OperationKind::ResizeVolume,
            "vol-flow",
            volume_envelope(resize_volume_command("vol-flow")),
        );
        resize.request_metadata.as_mut().unwrap().legacy_generation = Some(6);
        wrapper.execute(resize).await.unwrap();
        let persisted = NodeCache::load(&f.cache_path).await.unwrap();
        persisted.validate_projection_invariants().unwrap();
        assert_eq!(persisted.observed_volume_generation("vol-flow"), Some("6"));
        assert_eq!(persisted.get_generation("volume", "vol-flow"), None);
        assert!(persisted.volume_fragments.is_empty());

        wrapper
            .execute(volume_entry(
                OperationKind::SnapshotVolume,
                "vol-flow",
                volume_envelope(MutationCommand::SnapshotVolume {
                    volume_id: cellhv_core_types::VolumeId::new("vol-flow").unwrap(),
                    snapshot_name: "snap-1".to_owned(),
                    source_generation: ResourceVersion::new(6).unwrap(),
                }),
            ))
            .await
            .unwrap();
        let cache = f.cache.lock().await;
        cache.validate_projection_invariants().unwrap();
        assert_eq!(cache.observed_volume_generation("vol-flow"), Some("6"));
        drop(cache);

        wrapper
            .execute(volume_entry(
                OperationKind::DeleteVolume,
                "vol-flow",
                volume_envelope(delete_volume_command("vol-flow")),
            ))
            .await
            .unwrap();
        let persisted = NodeCache::load(&f.cache_path).await.unwrap();
        persisted.validate_projection_invariants().unwrap();
        assert_eq!(persisted.observed_volume_generation("vol-flow"), None);
        assert!(persisted.volume_fragments.is_empty());
        assert!(persisted.volume_generations.is_empty());
        assert_eq!(stub.calls(), 4);
    }

    #[tokio::test]
    async fn resize_volume_projection_skips_subject_mismatch_and_non_volume_subject() {
        let f = fixture();
        let stub = Arc::new(StubRuntime::new(vec![Ok(None), Ok(None)]));
        let wrapper = Arc::new(ProjectingCoreRuntime::new(
            stub.clone(),
            f.cache.clone(),
            f.cache_path.clone(),
        ));
        wrapper
            .execute(volume_entry(
                OperationKind::ResizeVolume,
                "vol-other",
                volume_envelope(resize_volume_command("vol-resize")),
            ))
            .await
            .unwrap();
        wrapper
            .execute(entry(
                OperationKind::ResizeVolume,
                "vm-a",
                volume_envelope(resize_volume_command("vol-resize")),
            ))
            .await
            .unwrap();
        assert_eq!(stub.calls(), 2);
        assert!(!f.cache_path.exists());
        assert!(f
            .cache
            .lock()
            .await
            .get_generation("volume", "vol-resize")
            .is_none());
    }
}

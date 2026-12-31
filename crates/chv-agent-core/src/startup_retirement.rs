//! #1070: startup retirement of authority-unknown VM fragments.
//!
//! A stale agent-side VM fragment with no Core `vms` row is rebuilt into the
//! telemetry projection on every restart and re-reported every tick; the
//! control plane answers `NotFound` forever and the runtime directory is
//! never removed. This module retires exactly those ids at startup under
//! fail-closed authority/liveness guards, and quarantines (never deletes) the
//! orphaned runtime directory. A retirement is committed only when the runtime
//! directory is absent or was successfully renamed into quarantine.
//!
//! Guards, evaluated for the whole batch before anything mutates:
//! - **authority**: the Core authority must definitively not know the id
//!   (that is what [`NodeCache::unadopted_cache_vm_ids`] already means) and
//!   must have no non-terminal journal operation for it;
//! - **liveness**: the real `/proc` VMM scan ([`probe_vm_runtime_liveness`])
//!   must answer [`VmRuntimeLiveness::None`] when the runtime directory
//!   exists. `Found` and `Unreadable` are both refusals — never a bare
//!   `Path::exists()`.
//! - **quarantine**: an existing runtime directory must be successfully
//!   renamed into `orphaned-vms/`, a same-filesystem sibling of `vms/`; a skip
//!   (for example, a directory newer than the agent start) or a rename failure
//!   refuses the batch.
//!
//! A refusal leaves the cache and the runtime directory completely untouched.

use crate::cache::NodeCache;
use cellhv_core_types::VmDefinition;
use chv_agent_runtime_ch::process::VmRuntimeLiveness;
use chv_errors::ChvError;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use tracing::{debug, warn};

/// Stable [`crate::cache::RetiredVmFragment::reason`] for the startup path.
pub const RETIREMENT_REASON_AUTHORITY_UNKNOWN: &str = "authority_unknown";

/// Quarantine root, a same-filesystem sibling of `vms/` (#1070).
///
/// It deliberately lives outside the VM-id namespace: `.orphaned` is itself a
/// valid VM id, so a directory inside `vms/` would collide with a real VM and
/// make the rename a self-move. Keeping it beside `vms/` means every VM id,
/// including `.orphaned`, is quarantined into its own entry.
const ORPHANED_VMS_DIR: &str = "orphaned-vms";

/// Quarantine directories are operator evidence, not shared state.
const ORPHANED_DIR_MODE: u32 = 0o700;

/// What happened to one orphaned runtime directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuarantineOutcome {
    /// Renamed from the live VM directory into `orphaned-vms/` (one
    /// same-filesystem rename; never a copy, never an unlink).
    Moved { from: PathBuf, to: PathBuf },
    /// Left in place because its mtime is newer than the agent's start.
    SkippedTooNew {
        path: PathBuf,
        modified_unix_ms: i64,
        agent_started_unix_ms: i64,
    },
    /// Left in place because the path is not a directory (file/symlink).
    SkippedNotDirectory { path: PathBuf },
    /// Left in place because its mtime could not be read (fail closed).
    SkippedMtimeUnreadable { path: PathBuf, reason: String },
}

/// Why a batch was refused. Any refusal means nothing was changed (including
/// ids earlier in the batch that would have passed their guards).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetirementRefusal {
    /// The authority query itself failed: today's refuse-and-warn behavior.
    AuthorityReadFailed { vm_id: String, error: String },
    /// An accepted/running operation still targets the VM.
    NonTerminalOperation { vm_id: String },
    /// `<vms>/<id>` exists and a live VMM owns its api socket.
    LiveVmm { vm_id: String, pid: u32 },
    /// The liveness scan (or the directory stat) could not complete.
    LivenessUnreadable { vm_id: String, reason: String },
    /// The path exists but is not a directory.
    NotADirectory { vm_id: String },
    /// The existing runtime directory could not be moved because it was too
    /// new, was not a directory, or its mtime could not be read.
    QuarantineSkipped {
        vm_id: String,
        outcome: QuarantineOutcome,
    },
    /// The quarantine rename itself failed.
    QuarantineFailed { vm_id: String, error: String },
    /// A cache key that cannot safely be joined onto the runtime root.
    UnsafeVmId { vm_id: String },
}

/// Retained summary of one retired fragment (for logging and tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetiredVmSummary {
    pub vm_id: String,
    pub generation: String,
    pub reason: String,
}

/// Why a projection-less runtime directory was left in the live `vms/`
/// namespace. Every variant is a fail-closed skip: the directory is never
/// removed or modified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectionlessSkip {
    /// The entry name is not a safe single-component VM id.
    InvalidName { name: String },
    /// The entry is a symlink. It is never followed.
    Symlink { name: String },
    /// The entry is neither a directory nor a symlink (for example a file).
    NotADirectory { name: String },
    /// The entry could not be inspected (fail closed).
    UnreadableEntry { name: String, reason: String },
    /// The id is still in the cache projection; the fragment-retirement path
    /// owns it, not this reconciliation.
    AlreadyProjected { vm_id: String },
    /// Startup adoption already tracks the id. It is not projection-less.
    Adopted { vm_id: String },
    /// The Core authority knows the id.
    AuthorityKnown { vm_id: String },
    /// The Core authority retains a delete tombstone for the id. Normal
    /// Core-managed deletion leaves the runtime directory and volume backing
    /// in place (#792/#974); it is not an orphan.
    RetainedAfterDelete { vm_id: String },
    /// A dead adopted entry could not be released from the adapter map, so
    /// the directory was left in place rather than leaving stale state
    /// pointing at a renamed directory.
    StaleAdoptedEntry { vm_id: String, pid: u32 },
    /// A non-terminal journal operation still targets the id.
    NonTerminalOperation { vm_id: String },
    /// The non-terminal-operation query failed; absence could not be proven.
    AuthorityReadFailed { vm_id: String, error: String },
    /// A live VMM owns the runtime directory's api socket.
    LiveVmm { vm_id: String, pid: u32 },
    /// The `/proc` liveness scan could not complete.
    LivenessUnreadable { vm_id: String, reason: String },
    /// The quarantine helper refused to move the directory.
    QuarantineSkipped {
        vm_id: String,
        outcome: QuarantineOutcome,
    },
    /// The quarantine rename failed.
    QuarantineFailed { vm_id: String, error: String },
}

/// Startup-owned ids that must not be treated as projection-less orphans.
///
/// The four classes are deliberately distinct: a cache projection or live
/// adoption owns its directory, a dead adopted entry may be reclaimed only
/// after the guards pass and its stale map entry is released, and a deleted
/// VM's tombstone means the #792/#974 retention contract still owns the
/// runtime directory and volume backing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectionlessProtection {
    /// Pre-rebuild cache projection keys (fragment retirement owns them).
    pub projected_vm_ids: BTreeSet<String>,
    /// Live or liveness-unknown startup-adoption entries.
    pub adopted_vm_ids: BTreeSet<String>,
    /// Dead `Adopted(pid)` entries eligible for guarded reclamation.
    pub dead_adopted_vm_pids: BTreeMap<String, u32>,
    /// VM ids whose authority row is a delete tombstone (#792/#974).
    pub retained_deleted_vm_ids: BTreeSet<String>,
}

/// Result of one projection-less runtime directory reconciliation pass.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProjectionlessReconcileOutcome {
    /// Directories moved into `orphaned-vms/` (same-filesystem rename).
    pub quarantined: Vec<QuarantineOutcome>,
    /// Entries deliberately left in place, with the fail-closed reason.
    pub skipped: Vec<ProjectionlessSkip>,
}

/// What `read_dir` observed for one direct child of the runtime `vms/` root.
/// Kept separate from the guard logic so the warning contract for anomalous
/// entries is testable without depending on a filesystem race.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ObservedEntry {
    Directory,
    InvalidName,
    Symlink,
    NotADirectory,
    Unreadable(String),
}

/// Charge one warning against the pass budget. The suppression summary is
/// emitted separately after all entries are processed.
fn bounded_projectionless_warn(
    warning_budget: &mut usize,
    suppressed_warnings: &mut usize,
    emit: impl FnOnce(),
) {
    if *warning_budget > 0 {
        *warning_budget -= 1;
        emit();
    } else {
        *suppressed_warnings += 1;
    }
}

/// Record the fail-closed skip for an anomalous (non-directory) entry and
/// emit its warning even when no directory is quarantined in this pass.
fn record_projectionless_anomaly(
    name: String,
    entry: ObservedEntry,
    warning_budget: &mut usize,
    suppressed_warnings: &mut usize,
) -> ProjectionlessSkip {
    let skip = match entry {
        ObservedEntry::Directory => unreachable!("directories are candidates, not anomalies"),
        ObservedEntry::InvalidName => ProjectionlessSkip::InvalidName { name },
        ObservedEntry::Symlink => ProjectionlessSkip::Symlink { name },
        ObservedEntry::NotADirectory => ProjectionlessSkip::NotADirectory { name },
        ObservedEntry::Unreadable(reason) => ProjectionlessSkip::UnreadableEntry { name, reason },
    };
    bounded_projectionless_warn(warning_budget, suppressed_warnings, || match &skip {
        ProjectionlessSkip::InvalidName { name } => {
            warn!(
                name = %name,
                "ignoring projection-less runtime entry with an unsafe VM-id name"
            );
        }
        ProjectionlessSkip::Symlink { name } => {
            warn!(
                name = %name,
                "ignoring projection-less runtime entry because it is a symlink"
            );
        }
        ProjectionlessSkip::NotADirectory { name } => {
            warn!(
                name = %name,
                "ignoring projection-less runtime entry because it is not a directory"
            );
        }
        ProjectionlessSkip::UnreadableEntry { name, reason } => {
            warn!(
                name = %name,
                %reason,
                "ignoring projection-less runtime entry because it could not be inspected"
            );
        }
        _ => unreachable!("only anomalous entries are recorded here"),
    });
    skip
}

fn warn_projectionless_suppressed(suppressed_warnings: usize) {
    if suppressed_warnings > 0 {
        warn!(
            suppressed = suppressed_warnings,
            "additional projection-less runtime directory warnings were suppressed"
        );
    }
}

/// Bound on per-directory warnings from one reconciliation pass. A runtime
/// root with many anomalous entries must not be able to flood the journal on
/// every restart; the remainder is reported as one summary.
const MAX_PROJECTIONLESS_WARNINGS: usize = 32;

/// Result of one startup projection rebuild.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupRebuildOutcome {
    /// No unadopted ids: the normal rebuild ran.
    Rebuilt,
    /// Every unadopted id was retired, then the normal rebuild ran.
    RetiredAndRebuilt {
        retired: Vec<RetiredVmSummary>,
        quarantined: Vec<QuarantineOutcome>,
    },
    /// At least one id failed a guard: nothing was retired or rebuilt.
    Refused { refusals: Vec<RetirementRefusal> },
}

/// Rebuild the compatibility VM projection from the Core authority at
/// startup, retiring authority-unknown fragments first (#1070).
///
/// Persists once after the retirement batch (not per id), then applies the
/// normal [`NodeCache::rebuild_from_core`] and persists again. Save failures
/// are logged and do not abort startup, matching the pre-#1070 behavior.
pub async fn rebuild_projection_from_core_at_startup<A, L>(
    cache: &mut NodeCache,
    authority_vms: &[VmDefinition],
    has_non_terminal_operation: A,
    probe_liveness: L,
    vms_root: &Path,
    cache_path: &Path,
    agent_started_unix_ms: i64,
) -> StartupRebuildOutcome
where
    A: Fn(&str) -> Result<bool, ChvError>,
    L: Fn(&Path) -> VmRuntimeLiveness,
{
    rebuild_projection_from_core_at_startup_with_projection(
        cache,
        authority_vms,
        authority_vms,
        has_non_terminal_operation,
        probe_liveness,
        vms_root,
        cache_path,
        agent_started_unix_ms,
    )
    .await
}

/// Startup rebuild variant where the authority-known VM set and the
/// compatibility projection set differ. `authority_vms` stays the full
/// authority set used for unadopted-fragment retirement while
/// `projection_vms` is the exact set projected into NodeCache (for example
/// omitting VMs durably completed as migration sources at their current
/// version).
#[allow(clippy::too_many_arguments)]
pub async fn rebuild_projection_from_core_at_startup_with_projection<A, L>(
    cache: &mut NodeCache,
    authority_vms: &[VmDefinition],
    projection_vms: &[VmDefinition],
    has_non_terminal_operation: A,
    probe_liveness: L,
    vms_root: &Path,
    cache_path: &Path,
    agent_started_unix_ms: i64,
) -> StartupRebuildOutcome
where
    A: Fn(&str) -> Result<bool, ChvError>,
    L: Fn(&Path) -> VmRuntimeLiveness,
{
    let empty = BTreeMap::new();
    rebuild_projection_from_core_at_startup_with_projection_and_generations(
        cache,
        authority_vms,
        projection_vms,
        &empty,
        has_non_terminal_operation,
        probe_liveness,
        vms_root,
        cache_path,
        agent_started_unix_ms,
    )
    .await
}

/// Startup rebuild with explicit durable per-VM lifecycle generations from the
/// Core operation journal, so a restart never regresses a converged migration
/// projection to the small Core `resource_version`.
#[allow(clippy::too_many_arguments)]
pub async fn rebuild_projection_from_core_at_startup_with_projection_and_generations<A, L>(
    cache: &mut NodeCache,
    authority_vms: &[VmDefinition],
    projection_vms: &[VmDefinition],
    projection_generations: &BTreeMap<String, u64>,
    has_non_terminal_operation: A,
    probe_liveness: L,
    vms_root: &Path,
    cache_path: &Path,
    agent_started_unix_ms: i64,
) -> StartupRebuildOutcome
where
    A: Fn(&str) -> Result<bool, ChvError>,
    L: Fn(&Path) -> VmRuntimeLiveness,
{
    rebuild_projection_from_core_at_startup_with(
        cache,
        authority_vms,
        projection_vms,
        projection_generations,
        has_non_terminal_operation,
        probe_liveness,
        quarantine_orphan_vm_dir,
        StartupRebuildPlan {
            vms_root,
            cache_path,
            agent_started_unix_ms,
        },
    )
    .await
}

/// Fixed paths/timing for one startup rebuild.
struct StartupRebuildPlan<'a> {
    vms_root: &'a Path,
    cache_path: &'a Path,
    agent_started_unix_ms: i64,
}

/// Implementation with an injectable quarantine step so the rename-failure and
/// disappeared-directory paths are deterministic in tests.
#[allow(clippy::too_many_arguments)]
async fn rebuild_projection_from_core_at_startup_with<A, L, Q>(
    cache: &mut NodeCache,
    authority_vms: &[VmDefinition],
    projection_vms: &[VmDefinition],
    projection_generations: &BTreeMap<String, u64>,
    has_non_terminal_operation: A,
    probe_liveness: L,
    quarantine: Q,
    plan: StartupRebuildPlan<'_>,
) -> StartupRebuildOutcome
where
    A: Fn(&str) -> Result<bool, ChvError>,
    L: Fn(&Path) -> VmRuntimeLiveness,
    Q: Fn(&Path, &str, i64, i64) -> Result<Option<QuarantineOutcome>, ChvError>,
{
    let StartupRebuildPlan {
        vms_root,
        cache_path,
        agent_started_unix_ms,
    } = plan;
    let unadopted = cache.unadopted_cache_vm_ids(authority_vms);
    if unadopted.is_empty() {
        cache.rebuild_from_core_with_generations_and_authority(
            projection_vms,
            projection_generations,
            authority_vms,
        );
        persist(cache, cache_path).await;
        return StartupRebuildOutcome::Rebuilt;
    }

    let now_unix_ms = chv_common::now_unix_ms();
    let mut refusals = Vec::new();
    let mut dirs_to_quarantine = Vec::new();
    for vm_id in &unadopted {
        if !safe_vm_component(vm_id) {
            refusals.push(RetirementRefusal::UnsafeVmId {
                vm_id: vm_id.clone(),
            });
            continue;
        }
        match has_non_terminal_operation(vm_id) {
            Ok(false) => {}
            Ok(true) => {
                refusals.push(RetirementRefusal::NonTerminalOperation {
                    vm_id: vm_id.clone(),
                });
                continue;
            }
            Err(error) => {
                refusals.push(RetirementRefusal::AuthorityReadFailed {
                    vm_id: vm_id.clone(),
                    error: error.to_string(),
                });
                continue;
            }
        }
        let vm_dir = vms_root.join(vm_id);
        match std::fs::symlink_metadata(&vm_dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => refusals.push(RetirementRefusal::LivenessUnreadable {
                vm_id: vm_id.clone(),
                reason: format!("cannot stat {}: {error}", vm_dir.display()),
            }),
            Ok(metadata) if !metadata.file_type().is_dir() => {
                refusals.push(RetirementRefusal::NotADirectory {
                    vm_id: vm_id.clone(),
                });
            }
            Ok(_) => match probe_liveness(&vm_dir) {
                VmRuntimeLiveness::None => dirs_to_quarantine.push(vm_id.clone()),
                VmRuntimeLiveness::Found(pid) => {
                    refusals.push(RetirementRefusal::LiveVmm {
                        vm_id: vm_id.clone(),
                        pid,
                    });
                }
                VmRuntimeLiveness::Unreadable(reason) => {
                    refusals.push(RetirementRefusal::LivenessUnreadable {
                        vm_id: vm_id.clone(),
                        reason,
                    });
                }
            },
        }
    }

    if !refusals.is_empty() {
        warn_refusals(&refusals);
        return StartupRebuildOutcome::Refused { refusals };
    }

    // Quarantine is part of the fail-closed decision, not a best-effort
    // afterthought: an id is retired only once its directory was absent or
    // successfully renamed. Skips and rename errors refuse the whole batch,
    // and moves already made for earlier ids are rolled back.
    let mut quarantined = Vec::new();
    let mut moved = Vec::new();
    let mut quarantine_refusals = Vec::new();
    for vm_id in &dirs_to_quarantine {
        match quarantine(vms_root, vm_id, agent_started_unix_ms, now_unix_ms) {
            Ok(Some(QuarantineOutcome::Moved { from, to })) => {
                warn!(
                    vm_id = %vm_id,
                    from = %from.display(),
                    to = %to.display(),
                    "quarantined orphaned VM runtime directory"
                );
                moved.push((from.clone(), to.clone()));
                quarantined.push(QuarantineOutcome::Moved { from, to });
            }
            Ok(None) => {
                // The directory disappeared between the guard and the rename:
                // it is absent, so retirement can proceed normally.
            }
            Ok(Some(outcome)) => {
                warn!(
                    vm_id = %vm_id,
                    outcome = ?outcome,
                    "orphaned VM runtime directory was not moved; refusing startup retirement"
                );
                quarantine_refusals.push(RetirementRefusal::QuarantineSkipped {
                    vm_id: vm_id.clone(),
                    outcome,
                });
                break;
            }
            Err(error) => {
                warn!(
                    vm_id = %vm_id,
                    error = %error,
                    "failed to quarantine orphaned VM runtime directory; refusing startup retirement"
                );
                quarantine_refusals.push(RetirementRefusal::QuarantineFailed {
                    vm_id: vm_id.clone(),
                    error: error.to_string(),
                });
                break;
            }
        }
    }
    if !quarantine_refusals.is_empty() {
        rollback_quarantine_moves(&moved);
        return StartupRebuildOutcome::Refused {
            refusals: quarantine_refusals,
        };
    }

    let mut retired = Vec::new();
    for vm_id in &unadopted {
        let Some(record) =
            cache.retire_vm_fragment(vm_id, RETIREMENT_REASON_AUTHORITY_UNKNOWN, now_unix_ms)
        else {
            continue;
        };
        warn!(
            vm_id = %vm_id,
            generation = %record.generation,
            reason = %record.reason,
            "retiring authority-unknown VM fragment from the NodeCache projection"
        );
        retired.push(RetiredVmSummary {
            vm_id: vm_id.clone(),
            generation: record.generation,
            reason: record.reason,
        });
    }

    // One save for the whole retirement batch, then the normal rebuild. A
    // crash between the two leaves the retired ids removed and the known ids
    // rebuilt on the next start (retirement is idempotent).
    persist(cache, cache_path).await;
    cache.rebuild_from_core_with_generations_and_authority(
        projection_vms,
        projection_generations,
        authority_vms,
    );
    persist(cache, cache_path).await;
    StartupRebuildOutcome::RetiredAndRebuilt {
        retired,
        quarantined,
    }
}

fn warn_refusals(refusals: &[RetirementRefusal]) {
    for refusal in refusals {
        warn!(
            refusal = ?refusal,
            "refusing startup retirement of an authority-unknown VM fragment; \
             the cache and runtime directory are unchanged"
        );
    }
}

/// Undo successful quarantine moves when a later id in the same batch is
/// refused. Reverse order keeps nested paths sane; any rollback failure is
/// logged rather than hidden.
fn rollback_quarantine_moves(moves: &[(PathBuf, PathBuf)]) {
    for (from, to) in moves.iter().rev() {
        if let Err(error) = std::fs::rename(to, from) {
            warn!(
                from = %to.display(),
                to = %from.display(),
                error = %error,
                "failed to roll back a quarantine move after a later refusal"
            );
        }
    }
}

async fn persist(cache: &NodeCache, cache_path: &Path) {
    if let Err(error) = cache.save(cache_path).await {
        warn!(error = %error, "core startup rebuild: failed to persist rebuilt NodeCache");
    }
}

/// Reconcile runtime directories that never made it into the NodeCache
/// projection (#1070 residual).
///
/// A directory can exist under `vms/` while the cache has no entry for it:
/// the create crashed before the projection was persisted, or the directory
/// is empty / has no parseable `ch.pid`, so [`chv_agent_runtime_ch`] adoption
/// skips it. Fragment retirement cannot see such an id because it starts from
/// cache keys. This pass starts from the runtime directory instead.
///
/// It is startup-only and fail-closed:
/// - only direct children of `vms_root` whose names are safe VM-id components
///   are considered; the `vms/` root itself must be a real directory (a
///   symlink is not followed), and symlinked/non-directory entries are
///   skipped;
/// - the Core authority must have listed its VMs successfully (the caller
///   passes that snapshot) and must not contain the id;
/// - the id must be absent from the pre-rebuild projection, from the set of
///   live/liveness-unknown startup-adoption entries, and from the authority's
///   retained delete tombstones (#792/#974), so this never races adoption or
///   normal delete retention;
/// - a dead `Adopted(pid)` entry is eligible only after those guards plus the
///   non-terminal-operation and real `/proc` liveness guards, and its stale
///   adapter-map entry must be released before the rename;
/// - the non-terminal-operation query must succeed and answer `false`;
/// - the real `/proc` VMM probe must answer [`VmRuntimeLiveness::None`];
/// - the existing [`quarantine_orphan_vm_dir`] performs the same-filesystem
///   rename, including its mtime guard against creates that raced agent
///   startup. There is no unlink/delete path.
///
/// Each directory is decided independently: a refusal leaves that directory
/// untouched and does not block reclamation of unrelated orphans. A
/// successful pass is idempotent — the moved directory is no longer under
/// `vms/`, so the next start has nothing to do.
pub fn reconcile_projectionless_runtime_dirs_at_startup<A, L, R>(
    authority_vms: &[VmDefinition],
    protection: &ProjectionlessProtection,
    has_non_terminal_operation: A,
    probe_liveness: L,
    release_stale_adopted: R,
    vms_root: &Path,
    agent_started_unix_ms: i64,
) -> ProjectionlessReconcileOutcome
where
    A: Fn(&str) -> Result<bool, ChvError>,
    L: Fn(&Path) -> VmRuntimeLiveness,
    R: Fn(&str, u32) -> bool,
{
    reconcile_projectionless_runtime_dirs_at_startup_with(
        authority_vms,
        protection,
        has_non_terminal_operation,
        probe_liveness,
        release_stale_adopted,
        quarantine_orphan_vm_dir,
        vms_root,
        agent_started_unix_ms,
        chv_common::now_unix_ms(),
    )
}

/// Implementation with injectable quarantine and stale-adoption release steps
/// so rename failures, the too-new skip, and stale-map handling are
/// deterministic in tests.
#[allow(clippy::too_many_arguments)]
fn reconcile_projectionless_runtime_dirs_at_startup_with<A, L, R, Q>(
    authority_vms: &[VmDefinition],
    protection: &ProjectionlessProtection,
    has_non_terminal_operation: A,
    probe_liveness: L,
    release_stale_adopted: R,
    quarantine: Q,
    vms_root: &Path,
    agent_started_unix_ms: i64,
    now_unix_ms: i64,
) -> ProjectionlessReconcileOutcome
where
    A: Fn(&str) -> Result<bool, ChvError>,
    L: Fn(&Path) -> VmRuntimeLiveness,
    R: Fn(&str, u32) -> bool,
    Q: Fn(&Path, &str, i64, i64) -> Result<Option<QuarantineOutcome>, ChvError>,
{
    let mut outcome = ProjectionlessReconcileOutcome::default();

    // Never follow a symlinked `vms/` root: the runtime layout is
    // agent-owned, and a symlink here would let a local writer redirect the
    // enumeration (and the rename) outside the runtime root.
    match std::fs::symlink_metadata(vms_root) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => {
            warn!(
                path = %vms_root.display(),
                "skipping projection-less runtime reconciliation: vms root is not a real directory"
            );
            return outcome;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return outcome,
        Err(error) => {
            warn!(
                path = %vms_root.display(),
                %error,
                "skipping projection-less runtime reconciliation: cannot stat the vms root"
            );
            return outcome;
        }
    }
    let entries = match std::fs::read_dir(vms_root) {
        Ok(entries) => entries,
        Err(error) => {
            warn!(
                path = %vms_root.display(),
                %error,
                "skipping projection-less runtime reconciliation: cannot read the vms root"
            );
            return outcome;
        }
    };

    let mut observed = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                observed.push((
                    "<unknown>".to_string(),
                    ObservedEntry::Unreadable(error.to_string()),
                ));
                continue;
            }
        };
        let raw_name = entry.file_name();
        let Some(name) = raw_name.to_str() else {
            observed.push((
                raw_name.to_string_lossy().to_string(),
                ObservedEntry::InvalidName,
            ));
            continue;
        };
        if !safe_vm_component(name) {
            observed.push((name.to_string(), ObservedEntry::InvalidName));
            continue;
        }
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(error) => {
                observed.push((
                    name.to_string(),
                    ObservedEntry::Unreadable(error.to_string()),
                ));
                continue;
            }
        };
        // `DirEntry::file_type` does not traverse symlinks, so a symlink to a
        // directory is not a directory here and is never followed.
        let observed_entry = if file_type.is_symlink() {
            ObservedEntry::Symlink
        } else if file_type.is_dir() {
            ObservedEntry::Directory
        } else {
            ObservedEntry::NotADirectory
        };
        observed.push((name.to_string(), observed_entry));
    }
    // `read_dir` order is filesystem-dependent; sort so guard evaluation,
    // logging, and tests are deterministic.
    observed.sort_by(|left, right| left.0.cmp(&right.0));

    let mut warning_budget = MAX_PROJECTIONLESS_WARNINGS;
    let mut suppressed_warnings = 0_usize;
    macro_rules! bounded_warn {
        ($($arg:tt)*) => {
            if warning_budget > 0 {
                warning_budget -= 1;
                warn!($($arg)*);
            } else {
                suppressed_warnings += 1;
            }
        };
    }

    let mut candidates = Vec::new();
    for (name, observed_entry) in observed {
        match observed_entry {
            ObservedEntry::Directory => candidates.push(name),
            anomaly => outcome.skipped.push(record_projectionless_anomaly(
                name,
                anomaly,
                &mut warning_budget,
                &mut suppressed_warnings,
            )),
        }
    }

    let authority_ids: HashSet<&str> = authority_vms
        .iter()
        .map(|definition| definition.id.as_str())
        .collect();

    for vm_id in candidates {
        if authority_ids.contains(vm_id.as_str()) {
            debug!(
                vm_id = %vm_id,
                "projection-less runtime directory is authority-known; leaving it in place"
            );
            outcome
                .skipped
                .push(ProjectionlessSkip::AuthorityKnown { vm_id });
            continue;
        }
        if protection.retained_deleted_vm_ids.contains(&vm_id) {
            debug!(
                vm_id = %vm_id,
                "runtime directory belongs to a normally deleted VM retained by the #792/#974 contract; leaving it in place"
            );
            outcome
                .skipped
                .push(ProjectionlessSkip::RetainedAfterDelete { vm_id });
            continue;
        }
        if protection.projected_vm_ids.contains(&vm_id) {
            debug!(
                vm_id = %vm_id,
                "runtime directory belongs to the cache projection; leaving it to fragment retirement"
            );
            outcome
                .skipped
                .push(ProjectionlessSkip::AlreadyProjected { vm_id });
            continue;
        }
        if protection.adopted_vm_ids.contains(&vm_id) {
            debug!(
                vm_id = %vm_id,
                "runtime directory was adopted by a live or liveness-unknown VMM; leaving it in place"
            );
            outcome.skipped.push(ProjectionlessSkip::Adopted { vm_id });
            continue;
        }
        let dead_adopted_pid = protection.dead_adopted_vm_pids.get(&vm_id).copied();
        match has_non_terminal_operation(&vm_id) {
            Ok(false) => {}
            Ok(true) => {
                bounded_warn!(
                    vm_id = %vm_id,
                    "leaving a projection-less runtime directory in place: a non-terminal operation targets it"
                );
                outcome
                    .skipped
                    .push(ProjectionlessSkip::NonTerminalOperation { vm_id });
                continue;
            }
            Err(error) => {
                bounded_warn!(
                    vm_id = %vm_id,
                    %error,
                    "leaving a projection-less runtime directory in place: cannot read non-terminal operations"
                );
                outcome
                    .skipped
                    .push(ProjectionlessSkip::AuthorityReadFailed {
                        vm_id,
                        error: error.to_string(),
                    });
                continue;
            }
        }

        let vm_dir = vms_root.join(&vm_id);
        match probe_liveness(&vm_dir) {
            VmRuntimeLiveness::None => {}
            VmRuntimeLiveness::Found(pid) => {
                bounded_warn!(
                    vm_id = %vm_id,
                    pid,
                    "leaving a projection-less runtime directory in place: a live VMM owns it"
                );
                outcome
                    .skipped
                    .push(ProjectionlessSkip::LiveVmm { vm_id, pid });
                continue;
            }
            VmRuntimeLiveness::Unreadable(reason) => {
                bounded_warn!(
                    vm_id = %vm_id,
                    %reason,
                    "leaving a projection-less runtime directory in place: VMM liveness is unknown"
                );
                outcome
                    .skipped
                    .push(ProjectionlessSkip::LivenessUnreadable { vm_id, reason });
                continue;
            }
        }

        // A dead adopted entry must not be allowed to point at a directory
        // that is about to be renamed. Release it only after the authority,
        // journal, and liveness guards above; a failed release is fail-closed.
        if let Some(pid) = dead_adopted_pid {
            if !release_stale_adopted(&vm_id, pid) {
                bounded_warn!(
                    vm_id = %vm_id,
                    pid,
                    "leaving a projection-less runtime directory in place: the stale adopted VMM entry could not be released"
                );
                outcome
                    .skipped
                    .push(ProjectionlessSkip::StaleAdoptedEntry { vm_id, pid });
                continue;
            }
        }

        match quarantine(vms_root, &vm_id, agent_started_unix_ms, now_unix_ms) {
            Ok(Some(QuarantineOutcome::Moved { from, to })) => {
                bounded_warn!(
                    vm_id = %vm_id,
                    from = %from.display(),
                    to = %to.display(),
                    "quarantined projection-less VM runtime directory"
                );
                outcome
                    .quarantined
                    .push(QuarantineOutcome::Moved { from, to });
            }
            Ok(None) => {
                // The directory disappeared between enumeration and rename:
                // it is absent, which is the desired end state.
            }
            Ok(Some(skip_outcome)) => {
                bounded_warn!(
                    vm_id = %vm_id,
                    outcome = ?skip_outcome,
                    "leaving a projection-less runtime directory in place: quarantine was skipped"
                );
                outcome.skipped.push(ProjectionlessSkip::QuarantineSkipped {
                    vm_id,
                    outcome: skip_outcome,
                });
            }
            Err(error) => {
                bounded_warn!(
                    vm_id = %vm_id,
                    %error,
                    "leaving a projection-less runtime directory in place: quarantine failed"
                );
                outcome.skipped.push(ProjectionlessSkip::QuarantineFailed {
                    vm_id,
                    error: error.to_string(),
                });
            }
        }
    }
    warn_projectionless_suppressed(suppressed_warnings);
    outcome
}

/// Moves `<vms_root>/<vm_id>` to
/// `<agent state dir>/orphaned-vms/<vm_id>-<unix_ms>`, a same-filesystem
/// sibling of `vms/` so no VM id can collide with the quarantine root.
///
/// Callers only invoke this for an id that already passed the authority and
/// liveness guards (authority-unknown and no non-terminal operation), so this
/// helper never moves an authority-known VM or a pending create. It also
/// refuses to move a directory whose mtime is newer than `agent_started`.
/// There is no unlink/remove path here by design: retention is operator
/// evidence.
fn quarantine_orphan_vm_dir(
    vms_root: &Path,
    vm_id: &str,
    agent_started_unix_ms: i64,
    now_unix_ms: i64,
) -> Result<Option<QuarantineOutcome>, ChvError> {
    if !safe_vm_component(vm_id) {
        return Err(ChvError::InvalidArgument {
            field: "vm_id".to_string(),
            reason: format!("unsafe VM id for a runtime path: {vm_id:?}"),
        });
    }
    let from = vms_root.join(vm_id);
    let metadata = match std::fs::symlink_metadata(&from) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(ChvError::Io {
                path: from.to_string_lossy().to_string(),
                source: error,
            })
        }
    };
    if !metadata.file_type().is_dir() {
        return Ok(Some(QuarantineOutcome::SkippedNotDirectory { path: from }));
    }
    let modified_unix_ms = metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64);
    let Some(modified_unix_ms) = modified_unix_ms else {
        return Ok(Some(QuarantineOutcome::SkippedMtimeUnreadable {
            path: from,
            reason: "directory mtime is unavailable".to_string(),
        }));
    };
    if modified_unix_ms > agent_started_unix_ms {
        return Ok(Some(QuarantineOutcome::SkippedTooNew {
            path: from,
            modified_unix_ms,
            agent_started_unix_ms,
        }));
    }

    // Derive the sibling from the runtime layout (never hardcode the agent
    // state dir): `vms_root` is `<agent state dir>/vms`.
    let agent_state_dir = vms_root.parent().ok_or_else(|| ChvError::Internal {
        reason: format!(
            "cannot derive the agent state directory from the vms root {}",
            vms_root.display()
        ),
    })?;
    let orphaned = agent_state_dir.join(ORPHANED_VMS_DIR);
    // The quarantine root is agent-owned state, so a symlink here is never
    // legitimate. Inspect before creating: `create_dir_all` would follow a
    // dangling link and create its target outside the runtime root. The
    // `vms/` root itself is already a directory, so the sibling can be
    // created with a single `create_dir` (no recursive symlink traversal).
    let ensure_real_quarantine_dir = || -> Result<(), ChvError> {
        match std::fs::symlink_metadata(&orphaned) {
            Ok(metadata) if metadata.file_type().is_dir() => Ok(()),
            Ok(_) => Err(ChvError::InvalidArgument {
                field: "orphaned_vms_dir".to_string(),
                reason: format!(
                    "quarantine root {} is not a real directory",
                    orphaned.display()
                ),
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::create_dir(&orphaned) {
                    Ok(()) => Ok(()),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
                    Err(error) => Err(ChvError::Io {
                        path: orphaned.to_string_lossy().to_string(),
                        source: error,
                    }),
                }
            }
            Err(error) => Err(ChvError::Io {
                path: orphaned.to_string_lossy().to_string(),
                source: error,
            }),
        }
    };
    ensure_real_quarantine_dir()?;
    // Re-check after creation/racing so a link swapped in at the final
    // component is still refused, never followed.
    match std::fs::symlink_metadata(&orphaned) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => {
            return Err(ChvError::InvalidArgument {
                field: "orphaned_vms_dir".to_string(),
                reason: format!(
                    "quarantine root {} is not a real directory",
                    orphaned.display()
                ),
            })
        }
        Err(error) => {
            return Err(ChvError::Io {
                path: orphaned.to_string_lossy().to_string(),
                source: error,
            })
        }
    }
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(
        &orphaned,
        std::fs::Permissions::from_mode(ORPHANED_DIR_MODE),
    )
    .map_err(|error| ChvError::Io {
        path: orphaned.to_string_lossy().to_string(),
        source: error,
    })?;

    let mut destination = orphaned.join(format!("{vm_id}-{now_unix_ms}"));
    let mut counter = 1_u32;
    while std::fs::symlink_metadata(&destination).is_ok() {
        destination = orphaned.join(format!("{vm_id}-{now_unix_ms}-{counter}"));
        counter = counter.saturating_add(1);
        if counter > 10_000 {
            return Err(ChvError::AlreadyExists {
                resource: "orphaned vm directory".to_string(),
                id: destination.to_string_lossy().to_string(),
            });
        }
    }
    if let Err(error) = std::fs::rename(&from, &destination) {
        // A source that vanished between the guard and this rename is
        // "absent", not a quarantine failure: re-stat to distinguish a
        // missing source from a missing destination parent.
        if error.kind() == std::io::ErrorKind::NotFound
            && matches!(
                std::fs::symlink_metadata(&from),
                Err(stat_error) if stat_error.kind() == std::io::ErrorKind::NotFound
            )
        {
            return Ok(None);
        }
        return Err(ChvError::Io {
            path: from.to_string_lossy().to_string(),
            source: error,
        });
    }
    Ok(Some(QuarantineOutcome::Moved {
        from,
        to: destination,
    }))
}

/// A cache key must be a canonical safe VM id: a copied/handwritten cache
/// must not be able to steer the quarantine rename outside the runtime root.
/// Delegates to the shared canonical safe-id contract used across layers.
fn safe_vm_component(vm_id: &str) -> bool {
    chv_common::is_safe_id(vm_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cellhv_core_types::{
        BootSpec, ComputeSpec, ObservedPowerState, RequestedPowerState, ResourceVersion, VmId,
    };
    use std::os::unix::fs::PermissionsExt;

    fn vm(id: &str) -> VmDefinition {
        VmDefinition {
            balloon: None,
            id: VmId::new(id).unwrap(),

            display_name: None,
            description: None,
            labels: std::collections::BTreeMap::new(),
            name: id.to_string(),
            boot: BootSpec::new("/kernel").unwrap(),
            compute: ComputeSpec::new(1, 1024).unwrap(),
            storage: Vec::new(),
            networks: Vec::new(),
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

    fn project(cache: &mut NodeCache, id: &str, generation: &str) {
        cache.project_vm_with_generation(
            &vm(id),
            generation.to_string(),
            "test".to_string(),
            "test".to_string(),
        );
    }

    fn vms_root(dir: &tempfile::TempDir) -> PathBuf {
        dir.path().join("vms")
    }

    /// Quarantine root: a same-filesystem sibling of `vms/`, outside the
    /// VM-id namespace.
    fn orphaned_root(vms_root: &Path) -> PathBuf {
        vms_root.parent().unwrap().join(ORPHANED_VMS_DIR)
    }

    #[tokio::test]
    async fn startup_retires_only_the_authority_unknown_fragment_and_rebuilds() {
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        std::fs::create_dir_all(root.join("vm-stale")).unwrap();
        let cache_path = dir.path().join("cache.json");

        let mut cache = NodeCache::new("node-1");
        project(&mut cache, "vm-stale", "9");
        project(&mut cache, "vm-known", "3");
        let authority = vec![vm("vm-known")];

        let outcome = rebuild_projection_from_core_at_startup(
            &mut cache,
            &authority,
            |_| Ok(false),
            |_| VmRuntimeLiveness::None,
            &root,
            &cache_path,
            i64::MAX,
        )
        .await;

        match outcome {
            StartupRebuildOutcome::RetiredAndRebuilt { retired, .. } => {
                assert_eq!(retired.len(), 1);
                assert_eq!(retired[0].vm_id, "vm-stale");
                assert_eq!(retired[0].generation, "9");
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert!(
            !cache.vm_fragments.contains_key("vm-stale"),
            "the stale fragment must stop being reported"
        );
        assert!(cache.retired_vm_fragments.contains_key("vm-stale"));
        assert_eq!(
            cache
                .vm_fragments
                .get("vm-known")
                .map(|f| f.generation.as_str()),
            Some("3"),
            "the authority-known VM survives the rebuild with its observed generation"
        );
        assert_eq!(cache.vm_generations.get("vm-known"), Some(&"3".to_string()));
        assert!(
            !root.join("vm-stale").exists(),
            "the retired runtime directory is quarantined"
        );
        assert!(
            !root.join(ORPHANED_VMS_DIR).exists(),
            "quarantine is a sibling of vms/, never a VM id inside it"
        );
        let quarantined: Vec<_> = std::fs::read_dir(orphaned_root(&root))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(quarantined.len(), 1);

        // The whole sequence persisted the rebuilt projection.
        let reloaded = NodeCache::load(&cache_path).await.unwrap();
        assert!(!reloaded.vm_fragments.contains_key("vm-stale"));
        assert!(reloaded.vm_fragments.contains_key("vm-known"));
        assert!(reloaded.retired_vm_fragments.contains_key("vm-stale"));
    }

    #[tokio::test]
    async fn startup_projection_omits_completed_source_while_authority_keeps_it_known() {
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        // An authority-known source VM's runtime directory is never treated as
        // an unadopted orphan and must not be quarantined.
        std::fs::create_dir_all(root.join("vm-source")).unwrap();
        let cache_path = dir.path().join("cache.json");

        let mut cache = NodeCache::new("node-1");
        project(&mut cache, "vm-source", "5");
        project(&mut cache, "vm-known", "3");
        let authority = vec![vm("vm-source"), vm("vm-known")];
        let projection = vec![vm("vm-known")];

        let outcome = rebuild_projection_from_core_at_startup_with_projection(
            &mut cache,
            &authority,
            &projection,
            |_| Ok(false),
            |_| VmRuntimeLiveness::None,
            &root,
            &cache_path,
            i64::MAX,
        )
        .await;

        assert_eq!(outcome, StartupRebuildOutcome::Rebuilt);
        assert!(
            !cache.vm_fragments.contains_key("vm-source"),
            "completed migration source must not be re-projected at startup"
        );
        assert!(!cache.vm_generations.contains_key("vm-source"));
        assert!(cache.retired_vm_fragments.is_empty());
        assert!(root.join("vm-source").is_dir());
        assert!(!orphaned_root(&root).exists());
        assert_eq!(
            cache
                .vm_fragments
                .get("vm-known")
                .map(|fragment| fragment.generation.as_str()),
            Some("3")
        );

        let reloaded = NodeCache::load(&cache_path).await.unwrap();
        assert!(!reloaded.vm_fragments.contains_key("vm-source"));
        assert!(reloaded.vm_fragments.contains_key("vm-known"));
    }

    #[tokio::test]
    async fn startup_rebuild_preserves_authority_known_source_reminder_and_prunes_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        std::fs::create_dir_all(&root).unwrap();
        let cache_path = dir.path().join("cache.json");

        let mut cache = NodeCache::new("node-1");
        project(&mut cache, "vm-source", "5");
        project(&mut cache, "vm-known", "3");
        project(&mut cache, "vm-deleted", "4");
        cache.source_migration_volume_reminders.insert(
            "vm-source".to_string(),
            BTreeSet::from(["vol-source".to_string()]),
        );
        cache.vm_volume_associations.insert(
            "vm-source".to_string(),
            BTreeSet::from(["vol-source".to_string()]),
        );
        cache.vm_volume_associations.insert(
            "vm-known".to_string(),
            BTreeSet::from(["vol-stale".to_string()]),
        );
        cache.vm_volume_associations.insert(
            "vm-deleted".to_string(),
            BTreeSet::from(["vol-d".to_string()]),
        );
        cache.source_migration_volume_reminders.insert(
            "vm-deleted".to_string(),
            BTreeSet::from(["vol-d".to_string()]),
        );
        let authority = vec![vm("vm-source"), vm("vm-known")];
        let projection = vec![vm("vm-known")];

        let outcome = rebuild_projection_from_core_at_startup_with_projection(
            &mut cache,
            &authority,
            &projection,
            |_| Ok(false),
            |_| VmRuntimeLiveness::None,
            &root,
            &cache_path,
            i64::MAX,
        )
        .await;
        match outcome {
            StartupRebuildOutcome::RetiredAndRebuilt { retired, .. } => {
                assert_eq!(retired.len(), 1);
                assert_eq!(retired[0].vm_id, "vm-deleted");
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert_eq!(
            cache.source_migration_volume_reminders.get("vm-source"),
            Some(&BTreeSet::from(["vol-source".to_string()])),
            "an authority-known completed source keeps its exact retirement reminder"
        );
        assert!(
            !cache.vm_volume_associations.contains_key("vm-source"),
            "the omitted source has no current local membership"
        );
        assert!(
            !cache.vm_volume_associations.contains_key("vm-known"),
            "a projected VM's stale membership is replaced by its authoritative disk set"
        );
        assert!(
            !cache.vm_volume_associations.contains_key("vm-deleted")
                && !cache
                    .source_migration_volume_reminders
                    .contains_key("vm-deleted"),
            "an authority-unknown deleted VM is pruned from associations and reminders"
        );
        let reloaded = NodeCache::load(&cache_path).await.unwrap();
        assert_eq!(
            reloaded.source_migration_volume_reminders.get("vm-source"),
            Some(&BTreeSet::from(["vol-source".to_string()]))
        );
        assert!(!reloaded
            .source_migration_volume_reminders
            .contains_key("vm-deleted"));

        // Re-projecting the source as an authoritative local VM clears the
        // now-historical reminder.
        cache.project_vm_with_generation(
            &vm("vm-source"),
            "6".to_string(),
            "core".to_string(),
            "core".to_string(),
        );
        assert!(!cache
            .source_migration_volume_reminders
            .contains_key("vm-source"));
    }

    /// End-to-end startup shape (#1070): a persisted pre-fix cache is loaded
    /// from disk, the stale id is retired, and the projection written back
    /// describes only authority state plus the bounded retirement record.
    #[tokio::test]
    async fn startup_shape_loads_the_persisted_cache_and_retires_before_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        std::fs::create_dir_all(root.join("vm-stale")).unwrap();
        std::fs::write(root.join("vm-stale").join("vm.sock"), b"").unwrap();
        let cache_path = dir.path().join("agent-cache.json");

        let mut persisted = NodeCache::new("node-1");
        project(&mut persisted, "vm-stale", "9");
        std::fs::write(&cache_path, serde_json::to_vec(&persisted).unwrap()).unwrap();
        std::fs::set_permissions(&cache_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        let mut cache = NodeCache::load(&cache_path).await.unwrap();
        let outcome = rebuild_projection_from_core_at_startup(
            &mut cache,
            &[vm("vm-known")],
            |_| Ok(false),
            |_| VmRuntimeLiveness::None,
            &root,
            &cache_path,
            i64::MAX,
        )
        .await;
        assert!(matches!(
            outcome,
            StartupRebuildOutcome::RetiredAndRebuilt { .. }
        ));

        let reloaded = NodeCache::load(&cache_path).await.unwrap();
        assert!(!reloaded.vm_fragments.contains_key("vm-stale"));
        assert!(!reloaded.vm_generations.contains_key("vm-stale"));
        assert!(reloaded.vm_fragments.contains_key("vm-known"));
        assert!(reloaded.retired_vm_fragments.contains_key("vm-stale"));
        assert!(!root.join("vm-stale").exists());
        let quarantined: Vec<String> = std::fs::read_dir(orphaned_root(&root))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(quarantined.len(), 1);
        assert!(quarantined[0].starts_with("vm-stale-"));
    }

    /// #1070: a guard failure anywhere in the batch must leave every id
    /// untouched, including a second id whose own guards pass, and must not
    /// save the cache. `vm-a-pass` is that passing id: an implementation that
    /// mutates eagerly instead of evaluating the whole batch first would
    /// retire it.
    async fn assert_refused_batch_changes_nothing(
        failing_vm_id: &str,
        expected: RetirementRefusal,
        has_non_terminal_operation: impl Fn(&str) -> Result<bool, ChvError>,
    ) {
        const PASSING_VM_ID: &str = "vm-a-pass";
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        let passing_dir = root.join(PASSING_VM_ID);
        let failing_dir = root.join(failing_vm_id);
        std::fs::create_dir_all(&passing_dir).unwrap();
        std::fs::create_dir_all(&failing_dir).unwrap();
        let cache_path = dir.path().join("cache.json");
        let sentinel = b"pre-existing cache; a refused batch must not save\n";
        std::fs::write(&cache_path, sentinel).unwrap();
        std::fs::set_permissions(&cache_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        let mut cache = NodeCache::new("node-1");
        project(&mut cache, PASSING_VM_ID, "1");
        project(&mut cache, failing_vm_id, "2");

        let outcome = rebuild_projection_from_core_at_startup(
            &mut cache,
            &[],
            has_non_terminal_operation,
            |_| VmRuntimeLiveness::None,
            &root,
            &cache_path,
            i64::MAX,
        )
        .await;

        assert_eq!(
            outcome,
            StartupRebuildOutcome::Refused {
                refusals: vec![expected],
            }
        );
        for vm_id in [PASSING_VM_ID, failing_vm_id] {
            assert!(
                cache.vm_generations.contains_key(vm_id),
                "{vm_id} generation must survive a refused batch"
            );
            assert!(
                cache.vm_fragments.contains_key(vm_id),
                "{vm_id} fragment must survive a refused batch"
            );
        }
        assert!(cache.retired_vm_fragments.is_empty());
        assert!(
            passing_dir.is_dir(),
            "the passing id must not be retired or quarantined"
        );
        assert!(
            failing_dir.is_dir(),
            "the refused id must not be retired or quarantined"
        );
        assert!(!orphaned_root(&root).exists());
        assert_eq!(
            std::fs::read(&cache_path).unwrap(),
            sentinel,
            "a refused batch must not save the cache"
        );
    }

    #[tokio::test]
    async fn in_flight_operation_refuses_the_whole_batch_without_changes() {
        let target = "vm-z-refuse";
        assert_refused_batch_changes_nothing(
            target,
            RetirementRefusal::NonTerminalOperation {
                vm_id: target.to_string(),
            },
            |vm_id| Ok(vm_id == target),
        )
        .await;
    }

    /// Table-driven #1070 guard failures: an authority read error and a
    /// path-traversal id both refuse the batch without mutating anything.
    #[tokio::test]
    async fn authority_read_failure_and_unsafe_vm_id_refuse_the_whole_batch() {
        type RefusalCase = (
            &'static str,
            RetirementRefusal,
            Box<dyn Fn(&str) -> Result<bool, ChvError>>,
        );
        let authority_target = "vm-z-authority";
        let authority_error = || ChvError::Internal {
            reason: "core journal unavailable".to_string(),
        };
        let cases: Vec<RefusalCase> = vec![
            (
                authority_target,
                RetirementRefusal::AuthorityReadFailed {
                    vm_id: authority_target.to_string(),
                    error: authority_error().to_string(),
                },
                Box::new(move |vm_id: &str| {
                    if vm_id == authority_target {
                        Err(authority_error())
                    } else {
                        Ok(false)
                    }
                }),
            ),
            (
                "../vm-escape",
                RetirementRefusal::UnsafeVmId {
                    vm_id: "../vm-escape".to_string(),
                },
                Box::new(|_| Ok(false)),
            ),
        ];
        for (failing_vm_id, expected, has_non_terminal_operation) in cases {
            assert_refused_batch_changes_nothing(
                failing_vm_id,
                expected,
                has_non_terminal_operation.as_ref(),
            )
            .await;
        }
    }

    #[tokio::test]
    async fn live_or_unreadable_liveness_refuses_without_changes() {
        for (probe, expected) in [
            (
                VmRuntimeLiveness::Found(4242),
                RetirementRefusal::LiveVmm {
                    vm_id: "vm-live".to_string(),
                    pid: 4242,
                },
            ),
            (
                VmRuntimeLiveness::Unreadable("hidepid".to_string()),
                RetirementRefusal::LivenessUnreadable {
                    vm_id: "vm-live".to_string(),
                    reason: "hidepid".to_string(),
                },
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = vms_root(&dir);
            std::fs::create_dir_all(root.join("vm-live")).unwrap();
            let cache_path = dir.path().join("cache.json");

            let mut cache = NodeCache::new("node-1");
            project(&mut cache, "vm-live", "2");

            let outcome = rebuild_projection_from_core_at_startup(
                &mut cache,
                &[],
                |_| Ok(false),
                |_| probe.clone(),
                &root,
                &cache_path,
                i64::MAX,
            )
            .await;

            assert_eq!(
                outcome,
                StartupRebuildOutcome::Refused {
                    refusals: vec![expected],
                }
            );
            assert!(cache.vm_fragments.contains_key("vm-live"));
            assert!(cache.vm_generations.contains_key("vm-live"));
            assert!(cache.retired_vm_fragments.is_empty());
            assert!(root.join("vm-live").is_dir());
            assert!(!orphaned_root(&root).exists());
        }
    }

    #[test]
    fn quarantine_renames_and_never_unlinks() {
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        let from = root.join("vm-orphan");
        std::fs::create_dir_all(&from).unwrap();
        std::fs::write(from.join("console.log"), b"evidence\n").unwrap();
        // Runtime directories are not 0700; the rename preserves this mode.
        std::fs::set_permissions(&from, std::fs::Permissions::from_mode(0o775)).unwrap();

        let outcome =
            quarantine_orphan_vm_dir(&root, "vm-orphan", i64::MAX, 1_700_000_000_000).unwrap();

        let QuarantineOutcome::Moved { from: old, to } = outcome.unwrap() else {
            panic!("expected a move");
        };
        assert_eq!(old, from);
        assert!(!from.exists(), "the live path is gone");
        assert!(to.is_dir(), "the quarantined path exists");
        assert_eq!(
            std::fs::read(to.join("console.log")).unwrap(),
            b"evidence\n",
            "the move preserves contents; nothing is unlinked"
        );
        assert_eq!(
            std::fs::metadata(orphaned_root(&root))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700,
            "the orphaned-vms root is agent-private"
        );
        assert_eq!(
            std::fs::metadata(&to).unwrap().permissions().mode() & 0o777,
            0o775,
            "the moved directory keeps the runtime directory's mode"
        );
    }

    /// A symlinked `orphaned-vms` root must not redirect the rename outside
    /// the agent state directory. The dangling-target case also proves the
    /// helper does not create the symlink target before refusing it.
    #[test]
    fn quarantine_refuses_a_symlinked_orphaned_root() {
        for target_exists in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let root = vms_root(&dir);
            let from = root.join("vm-orphan");
            std::fs::create_dir_all(&from).unwrap();
            let outside = dir.path().join("outside-quarantine");
            if target_exists {
                std::fs::create_dir_all(&outside).unwrap();
            }
            std::os::unix::fs::symlink(&outside, orphaned_root(&root)).unwrap();

            let result = quarantine_orphan_vm_dir(&root, "vm-orphan", i64::MAX, 1);

            assert!(result.is_err(), "a symlinked quarantine root is refused");
            assert!(from.is_dir(), "the runtime directory is untouched");
            if target_exists {
                assert!(
                    std::fs::read_dir(&outside).unwrap().next().is_none(),
                    "nothing was moved into the symlink target"
                );
            } else {
                assert!(
                    !outside.exists(),
                    "the dangling symlink target was not created"
                );
            }
            assert!(std::fs::symlink_metadata(orphaned_root(&root))
                .unwrap()
                .file_type()
                .is_symlink());
        }
    }

    #[test]
    fn quarantine_skips_directories_newer_than_the_agent_start() {
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        let from = root.join("vm-fresh");
        std::fs::create_dir_all(&from).unwrap();

        let outcome = quarantine_orphan_vm_dir(&root, "vm-fresh", 0, 1).unwrap();
        assert!(matches!(
            outcome,
            Some(QuarantineOutcome::SkippedTooNew { .. })
        ));
        assert!(from.is_dir());
        assert!(!orphaned_root(&root).exists());
    }

    #[test]
    fn quarantine_collision_appends_a_counter() {
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        let orphaned = orphaned_root(&root);
        std::fs::create_dir_all(orphaned.join("vm-dup-7")).unwrap();
        std::fs::create_dir_all(root.join("vm-dup")).unwrap();

        let outcome = quarantine_orphan_vm_dir(&root, "vm-dup", i64::MAX, 7).unwrap();
        let Some(QuarantineOutcome::Moved { to, .. }) = outcome else {
            panic!("expected a move");
        };
        assert_eq!(to.file_name().unwrap(), "vm-dup-7-1");
    }

    fn mtime_unix_ms(path: &Path) -> i64 {
        std::fs::metadata(path)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
    }

    /// A cache file written before the rebuild must survive any refusal
    /// byte-identically: the retirement batch is committed with one save.
    fn sentinel_cache(dir: &tempfile::TempDir) -> (PathBuf, Vec<u8>) {
        let cache_path = dir.path().join("cache.json");
        let sentinel = b"pre-existing cache; a refused batch must not save\n".to_vec();
        std::fs::write(&cache_path, &sentinel).unwrap();
        std::fs::set_permissions(&cache_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        (cache_path, sentinel)
    }

    /// #1070 review: a `SkippedTooNew` quarantine must refuse the batch, not
    /// commit the retirement while leaving the directory in the live `vms/`
    /// namespace forever. Whichever id is evaluated first, a moving id is
    /// rolled back and nothing is retired or saved.
    #[tokio::test]
    async fn quarantine_skip_refuses_the_batch_and_retires_nothing() {
        const PASSING: &str = "vm-a-pass";
        const TOO_NEW: &str = "vm-z-fresh";
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        let passing_dir = root.join(PASSING);
        std::fs::create_dir_all(&passing_dir).unwrap();
        // The failing directory must be strictly newer than the recorded
        // agent start; `agent_started` is the passing directory's mtime.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let too_new_dir = root.join(TOO_NEW);
        std::fs::create_dir_all(&too_new_dir).unwrap();
        let agent_started = mtime_unix_ms(&passing_dir);
        assert!(mtime_unix_ms(&too_new_dir) > agent_started);
        let (cache_path, sentinel) = sentinel_cache(&dir);

        let mut cache = NodeCache::new("node-1");
        project(&mut cache, PASSING, "1");
        project(&mut cache, TOO_NEW, "2");

        let outcome = rebuild_projection_from_core_at_startup(
            &mut cache,
            &[],
            |_| Ok(false),
            |_| VmRuntimeLiveness::None,
            &root,
            &cache_path,
            agent_started,
        )
        .await;

        let StartupRebuildOutcome::Refused { refusals } = outcome else {
            panic!("a skipped quarantine must refuse the batch: {outcome:?}");
        };
        assert_eq!(refusals.len(), 1, "the batch stops at the first refusal");
        assert!(
            matches!(
                &refusals[0],
                RetirementRefusal::QuarantineSkipped {
                    vm_id,
                    outcome: QuarantineOutcome::SkippedTooNew { .. },
                } if vm_id == TOO_NEW
            ),
            "unexpected refusal: {:?}",
            refusals[0]
        );
        for vm_id in [PASSING, TOO_NEW] {
            assert!(
                cache.vm_fragments.contains_key(vm_id),
                "{vm_id} must not be retired when quarantine refuses"
            );
            assert!(
                root.join(vm_id).is_dir(),
                "{vm_id} must stay in the live vms/ namespace"
            );
        }
        assert!(cache.retired_vm_fragments.is_empty());
        let orphaned = orphaned_root(&root);
        if orphaned.exists() {
            assert!(
                std::fs::read_dir(&orphaned).unwrap().next().is_none(),
                "a moved earlier id must be rolled back, not left quarantined"
            );
        }
        assert_eq!(std::fs::read(&cache_path).unwrap(), sentinel);
    }

    /// #1070 review: an `Err` from the quarantine rename is a refusal, not a
    /// silently orphaned directory. An earlier move in the same batch is
    /// rolled back.
    #[tokio::test]
    async fn quarantine_rename_error_refuses_the_batch_and_retires_nothing() {
        const PASSING: &str = "vm-a-pass";
        const FAILING: &str = "vm-z-rename";
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        for vm_id in [PASSING, FAILING] {
            std::fs::create_dir_all(root.join(vm_id)).unwrap();
        }
        let (cache_path, sentinel) = sentinel_cache(&dir);

        let mut cache = NodeCache::new("node-1");
        project(&mut cache, PASSING, "1");
        project(&mut cache, FAILING, "2");
        let injected = || ChvError::Internal {
            reason: "injected quarantine rename failure".to_string(),
        };

        let outcome = rebuild_projection_from_core_at_startup_with(
            &mut cache,
            &[],
            &[],
            &BTreeMap::new(),
            |_| Ok(false),
            |_| VmRuntimeLiveness::None,
            |vms_root: &Path, vm_id: &str, agent_started: i64, now: i64| {
                if vm_id == FAILING {
                    Err(injected())
                } else {
                    quarantine_orphan_vm_dir(vms_root, vm_id, agent_started, now)
                }
            },
            StartupRebuildPlan {
                vms_root: &root,
                cache_path: &cache_path,
                agent_started_unix_ms: i64::MAX,
            },
        )
        .await;

        let StartupRebuildOutcome::Refused { refusals } = outcome else {
            panic!("a rename error must refuse the batch: {outcome:?}");
        };
        assert_eq!(
            refusals,
            vec![RetirementRefusal::QuarantineFailed {
                vm_id: FAILING.to_string(),
                error: injected().to_string(),
            }]
        );
        for vm_id in [PASSING, FAILING] {
            assert!(
                cache.vm_fragments.contains_key(vm_id),
                "{vm_id} must not be retired when the rename fails"
            );
            assert!(
                root.join(vm_id).is_dir(),
                "{vm_id} must be restored to the live vms/ namespace"
            );
        }
        assert!(cache.retired_vm_fragments.is_empty());
        assert_eq!(std::fs::read(&cache_path).unwrap(), sentinel);
    }

    /// #1070 review: a directory that disappears between the guard and the
    /// rename is simply absent, so retirement proceeds without an error.
    #[tokio::test]
    async fn directory_removed_before_quarantine_still_retires() {
        const VM_ID: &str = "vm-vanished";
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        let vm_dir = root.join(VM_ID);
        std::fs::create_dir_all(&vm_dir).unwrap();
        let cache_path = dir.path().join("cache.json");

        let mut cache = NodeCache::new("node-1");
        project(&mut cache, VM_ID, "3");

        let outcome = rebuild_projection_from_core_at_startup_with(
            &mut cache,
            &[],
            &[],
            &BTreeMap::new(),
            |_| Ok(false),
            |_| VmRuntimeLiveness::None,
            |vms_root: &Path, vm_id: &str, _agent_started: i64, _now: i64| {
                std::fs::remove_dir_all(vms_root.join(vm_id)).unwrap();
                Ok(None)
            },
            StartupRebuildPlan {
                vms_root: &root,
                cache_path: &cache_path,
                agent_started_unix_ms: i64::MAX,
            },
        )
        .await;

        assert_eq!(
            outcome,
            StartupRebuildOutcome::RetiredAndRebuilt {
                retired: vec![RetiredVmSummary {
                    vm_id: VM_ID.to_string(),
                    generation: "3".to_string(),
                    reason: RETIREMENT_REASON_AUTHORITY_UNKNOWN.to_string(),
                }],
                quarantined: Vec::new(),
            }
        );
        assert!(!cache.vm_fragments.contains_key(VM_ID));
        assert!(cache.retired_vm_fragments.contains_key(VM_ID));
        assert!(!vm_dir.exists());
        assert!(!orphaned_root(&root).exists());
    }

    /// #1070 review: a directory too new on this boot is moved on the next
    /// one once its mtime predates the new agent start.
    #[tokio::test]
    async fn next_start_retries_a_previously_too_new_directory() {
        const VM_ID: &str = "vm-retry";
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        let vm_dir = root.join(VM_ID);
        std::fs::create_dir_all(&vm_dir).unwrap();
        let cache_path = dir.path().join("cache.json");

        let mut cache = NodeCache::new("node-1");
        project(&mut cache, VM_ID, "4");

        let first = rebuild_projection_from_core_at_startup(
            &mut cache,
            &[],
            |_| Ok(false),
            |_| VmRuntimeLiveness::None,
            &root,
            &cache_path,
            0,
        )
        .await;
        assert!(
            matches!(
                first,
                StartupRebuildOutcome::Refused { ref refusals }
                    if matches!(
                        refusals.as_slice(),
                        [RetirementRefusal::QuarantineSkipped {
                            outcome: QuarantineOutcome::SkippedTooNew { .. },
                            ..
                        }]
                    )
            ),
            "the first boot must refuse the too-new directory: {first:?}"
        );
        assert!(cache.vm_fragments.contains_key(VM_ID));
        assert!(vm_dir.is_dir());

        let second = rebuild_projection_from_core_at_startup(
            &mut cache,
            &[],
            |_| Ok(false),
            |_| VmRuntimeLiveness::None,
            &root,
            &cache_path,
            i64::MAX,
        )
        .await;
        let StartupRebuildOutcome::RetiredAndRebuilt { quarantined, .. } = second else {
            panic!("the next boot must move the directory: {second:?}");
        };
        assert!(matches!(
            quarantined.as_slice(),
            [QuarantineOutcome::Moved { .. }]
        ));
        assert!(!cache.vm_fragments.contains_key(VM_ID));
        assert!(!vm_dir.exists());
        let quarantined_entries: Vec<_> = std::fs::read_dir(orphaned_root(&root))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(quarantined_entries.len(), 1);
        assert!(quarantined_entries[0]
            .file_name()
            .to_string_lossy()
            .starts_with(VM_ID));
    }

    #[test]
    fn rollback_restores_a_moved_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        let from = root.join("vm-moved");
        std::fs::create_dir_all(&from).unwrap();
        let to = orphaned_root(&root).join("vm-moved-1");
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::rename(&from, &to).unwrap();

        rollback_quarantine_moves(&[(from.clone(), to.clone())]);

        assert!(from.is_dir(), "the rollback restores the live path");
        assert!(!to.exists(), "the quarantine copy is gone");
    }

    /// `.orphaned` is a valid VM id. When the authority knows it, startup
    /// must treat it like any other VM: no retirement, no quarantine, and no
    /// collision with the quarantine root (which is a sibling of `vms/`).
    /// A second, authority-unknown id proves the quarantine root is really
    /// outside `vms/`: reverting to `vms/.orphaned` would put `vm-stale`'s
    /// directory inside the authority-known VM.
    #[tokio::test]
    async fn dot_orphaned_vm_id_is_never_retired_when_authority_known() {
        const VM_ID: &str = ".orphaned";
        const STALE: &str = "vm-stale";
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        let vm_dir = root.join(VM_ID);
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::create_dir_all(root.join(STALE)).unwrap();
        let cache_path = dir.path().join("cache.json");

        let mut cache = NodeCache::new("node-1");
        project(&mut cache, VM_ID, "7");
        project(&mut cache, STALE, "9");

        let outcome = rebuild_projection_from_core_at_startup(
            &mut cache,
            &[vm(VM_ID)],
            |_| Ok(false),
            |_| VmRuntimeLiveness::None,
            &root,
            &cache_path,
            i64::MAX,
        )
        .await;

        let StartupRebuildOutcome::RetiredAndRebuilt { retired, .. } = outcome else {
            panic!("the authority-unknown id must be retired: {outcome:?}");
        };
        assert_eq!(retired.len(), 1);
        assert_eq!(retired[0].vm_id, STALE);
        assert_eq!(cache.vm_generations.get(VM_ID), Some(&"7".to_string()));
        assert!(cache.vm_fragments.contains_key(VM_ID));
        assert!(!cache.vm_fragments.contains_key(STALE));
        assert!(cache.retired_vm_fragments.contains_key(STALE));
        assert!(vm_dir.is_dir(), "the authority-known VM stays in place");
        assert!(!root.join(STALE).exists());

        // The stale id lands in the sibling root ...
        let quarantined: Vec<String> = std::fs::read_dir(orphaned_root(&root))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(quarantined.len(), 1);
        assert!(quarantined[0].starts_with(&format!("{STALE}-")));

        // ... never under `vms/.orphaned/`, which is the authority-known VM,
        // not a quarantine namespace.
        let inside_dot_orphaned: Vec<String> = std::fs::read_dir(&vm_dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        assert!(
            inside_dot_orphaned.is_empty(),
            "no quarantine entry may be created inside the `.orphaned` VM: {inside_dot_orphaned:?}"
        );
    }

    /// `.orphaned` as an authority-unknown id must quarantine into the
    /// sibling root. Inside `vms/` the rename would be a self-move (`EINVAL`)
    /// and would refuse forever.
    #[tokio::test]
    async fn dot_orphaned_vm_id_is_quarantined_into_the_sibling_root() {
        const VM_ID: &str = ".orphaned";
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        let vm_dir = root.join(VM_ID);
        std::fs::create_dir_all(&vm_dir).unwrap();
        let cache_path = dir.path().join("cache.json");

        let mut cache = NodeCache::new("node-1");
        project(&mut cache, VM_ID, "8");

        let outcome = rebuild_projection_from_core_at_startup(
            &mut cache,
            &[],
            |_| Ok(false),
            |_| VmRuntimeLiveness::None,
            &root,
            &cache_path,
            i64::MAX,
        )
        .await;

        let StartupRebuildOutcome::RetiredAndRebuilt { quarantined, .. } = outcome else {
            panic!("a valid `.orphaned` id must be retired: {outcome:?}");
        };
        assert!(matches!(
            quarantined.as_slice(),
            [QuarantineOutcome::Moved { .. }]
        ));
        assert!(!cache.vm_fragments.contains_key(VM_ID));
        assert!(cache.retired_vm_fragments.contains_key(VM_ID));
        assert!(!vm_dir.exists(), "the live path is gone");
        assert!(
            !root.join(ORPHANED_VMS_DIR).exists(),
            "the quarantine root must not live inside vms/"
        );
        let entries: Vec<String> = std::fs::read_dir(orphaned_root(&root))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(entries.len(), 1);
        assert!(
            entries[0].starts_with(".orphaned-"),
            "the quarantined entry keeps the VM id: {entries:?}"
        );
    }

    fn id_set(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| (*id).to_string()).collect()
    }

    /// Minimal WARN collector for the projection-less warning contract.
    /// Installed with `with_default` so the synchronous reconciliation runs
    /// under it on this thread only.
    mod warn_capture {
        use std::sync::{Arc, Mutex};
        use tracing::field::Visit;
        use tracing::span::{Attributes, Id};
        use tracing::{Event, Metadata};

        #[derive(Clone, Debug)]
        pub struct CapturedWarn {
            pub fields: Vec<(String, String)>,
        }

        impl CapturedWarn {
            pub fn field(&self, name: &str) -> Option<&str> {
                self.fields
                    .iter()
                    .find(|(field, _)| field == name)
                    .map(|(_, value)| value.as_str())
            }

            pub fn message(&self) -> &str {
                self.field("message").unwrap_or("")
            }
        }

        #[derive(Clone, Default)]
        pub struct WarnCollector {
            warnings: Arc<Mutex<Vec<CapturedWarn>>>,
        }

        impl WarnCollector {
            pub fn warnings(&self) -> Vec<CapturedWarn> {
                self.warnings.lock().unwrap().clone()
            }

            pub fn warnings_containing(&self, needle: &str) -> Vec<CapturedWarn> {
                self.warnings()
                    .into_iter()
                    .filter(|warning| warning.message().contains(needle))
                    .collect()
            }
        }

        struct FieldVisitor(Vec<(String, String)>);

        impl Visit for FieldVisitor {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0
                    .push((field.name().to_string(), format!("{value:?}")));
            }

            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0.push((field.name().to_string(), value.to_string()));
            }

            fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
                self.0.push((field.name().to_string(), value.to_string()));
            }

            fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
                self.0.push((field.name().to_string(), value.to_string()));
            }
        }

        impl tracing::Subscriber for WarnCollector {
            fn enabled(&self, metadata: &Metadata<'_>) -> bool {
                *metadata.level() == tracing::Level::WARN
            }

            fn new_span(&self, _span: &Attributes<'_>) -> Id {
                Id::from_u64(1)
            }

            fn record(&self, _span: &Id, _values: &tracing::span::Record<'_>) {}

            fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

            fn event(&self, event: &Event<'_>) {
                let mut visitor = FieldVisitor(Vec::new());
                event.record(&mut visitor);
                self.warnings
                    .lock()
                    .unwrap()
                    .push(CapturedWarn { fields: visitor.0 });
            }

            fn enter(&self, _span: &Id) {}

            fn exit(&self, _span: &Id) {}
        }
    }

    /// All four anomalous entry classes warn even when there is nothing to
    /// quarantine. `Unreadable` is the file_type race (entry vanished between
    /// readdir and stat); the recorder is the same production seam.
    #[test]
    fn projectionless_anomalies_warn_even_without_a_quarantine() {
        use warn_capture::WarnCollector;

        let logs = WarnCollector::default();
        let (skips, suppressed) = tracing::subscriber::with_default(logs.clone(), || {
            let mut budget = MAX_PROJECTIONLESS_WARNINGS;
            let mut suppressed = 0;
            let skips = vec![
                record_projectionless_anomaly(
                    "bad\\name".to_string(),
                    ObservedEntry::InvalidName,
                    &mut budget,
                    &mut suppressed,
                ),
                record_projectionless_anomaly(
                    "vm-link".to_string(),
                    ObservedEntry::Symlink,
                    &mut budget,
                    &mut suppressed,
                ),
                record_projectionless_anomaly(
                    "vm-file".to_string(),
                    ObservedEntry::NotADirectory,
                    &mut budget,
                    &mut suppressed,
                ),
                record_projectionless_anomaly(
                    "vm-raced".to_string(),
                    ObservedEntry::Unreadable("vanished".to_string()),
                    &mut budget,
                    &mut suppressed,
                ),
            ];
            (skips, suppressed)
        });

        assert_eq!(suppressed, 0);
        assert!(matches!(
            skips.as_slice(),
            [
                ProjectionlessSkip::InvalidName { .. },
                ProjectionlessSkip::Symlink { .. },
                ProjectionlessSkip::NotADirectory { .. },
                ProjectionlessSkip::UnreadableEntry { .. },
            ]
        ));
        let warnings = logs.warnings();
        assert_eq!(warnings.len(), 4, "{warnings:?}");
        for expected in [
            "unsafe VM-id name",
            "because it is a symlink",
            "because it is not a directory",
            "because it could not be inspected",
        ] {
            assert!(
                warnings
                    .iter()
                    .any(|warning| warning.message().contains(expected)),
                "missing {expected:?} in {warnings:?}"
            );
        }
        assert!(
            logs.warnings_containing("quarantined").is_empty(),
            "an anomaly-only pass has no quarantine warning"
        );
    }

    /// A runtime root with many anomalous entries must not be able to flood
    /// the journal on every restart: the pass emits at most the warning
    /// budget, then one suppression summary.
    #[test]
    fn projectionless_warning_volume_is_bounded_with_a_summary() {
        use warn_capture::WarnCollector;

        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        std::fs::create_dir_all(&root).unwrap();
        for index in 0..(MAX_PROJECTIONLESS_WARNINGS + 8) {
            std::fs::create_dir_all(root.join(format!("bad\\name-{index}"))).unwrap();
        }
        let logs = WarnCollector::default();

        let outcome = tracing::subscriber::with_default(logs.clone(), || {
            run_projectionless_reconcile(
                &[],
                &[],
                &[],
                |_| Ok(false),
                |_| VmRuntimeLiveness::None,
                &root,
            )
        });

        assert!(outcome.quarantined.is_empty(), "{outcome:?}");
        assert_eq!(outcome.skipped.len(), MAX_PROJECTIONLESS_WARNINGS + 8);
        let warnings = logs.warnings();
        assert_eq!(
            warnings.len(),
            MAX_PROJECTIONLESS_WARNINGS + 1,
            "32 bounded warnings plus one suppression summary: {warnings:?}"
        );
        let summary = logs.warnings_containing("warnings were suppressed");
        assert_eq!(summary.len(), 1, "{warnings:?}");
        assert_eq!(summary[0].field("suppressed"), Some("8"));
    }

    fn run_projectionless_reconcile(
        authority: &[VmDefinition],
        projected: &[&str],
        adopted: &[&str],
        has_non_terminal_operation: impl Fn(&str) -> Result<bool, ChvError>,
        probe_liveness: impl Fn(&Path) -> VmRuntimeLiveness,
        vms_root: &Path,
    ) -> ProjectionlessReconcileOutcome {
        let protection = ProjectionlessProtection {
            projected_vm_ids: id_set(projected),
            adopted_vm_ids: id_set(adopted),
            ..ProjectionlessProtection::default()
        };
        reconcile_projectionless_runtime_dirs_at_startup(
            authority,
            &protection,
            has_non_terminal_operation,
            probe_liveness,
            |_, _| true,
            vms_root,
            i64::MAX,
        )
    }

    fn run_projectionless_reconcile_with_protection(
        authority: &[VmDefinition],
        protection: &ProjectionlessProtection,
        has_non_terminal_operation: impl Fn(&str) -> Result<bool, ChvError>,
        probe_liveness: impl Fn(&Path) -> VmRuntimeLiveness,
        release_stale_adopted: impl Fn(&str, u32) -> bool,
        vms_root: &Path,
    ) -> ProjectionlessReconcileOutcome {
        reconcile_projectionless_runtime_dirs_at_startup(
            authority,
            protection,
            has_non_terminal_operation,
            probe_liveness,
            release_stale_adopted,
            vms_root,
            i64::MAX,
        )
    }

    /// #1070 residual: dead `ch.pid` entries are reclaimable, but only after
    /// every authority/journal/liveness guard has passed. Their stale map
    /// entry is released immediately before the rename, and the release is
    /// pid-fenced so it cannot remove a replacement live entry.
    #[test]
    fn projectionless_dead_adopted_release_precedes_quarantine_after_guards() {
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        std::fs::create_dir_all(root.join("vm-dead")).unwrap();
        let protection = ProjectionlessProtection {
            dead_adopted_vm_pids: BTreeMap::from([("vm-dead".to_string(), 4242)]),
            ..ProjectionlessProtection::default()
        };
        let events = std::cell::RefCell::new(Vec::new());

        let outcome = reconcile_projectionless_runtime_dirs_at_startup_with(
            &[],
            &protection,
            |vm_id| {
                assert_eq!(vm_id, "vm-dead");
                events.borrow_mut().push("journal");
                Ok(false)
            },
            |_| {
                events.borrow_mut().push("liveness");
                VmRuntimeLiveness::None
            },
            |vm_id, pid| {
                assert_eq!(vm_id, "vm-dead");
                assert_eq!(pid, 4242);
                events.borrow_mut().push("release");
                true
            },
            |vms_root, vm_id, agent_started, now| {
                events.borrow_mut().push("quarantine");
                quarantine_orphan_vm_dir(vms_root, vm_id, agent_started, now)
            },
            &root,
            i64::MAX,
            7,
        );

        assert_eq!(
            events.into_inner(),
            vec!["journal", "liveness", "release", "quarantine"],
            "the stale map entry must be released only after the guards and immediately before the rename"
        );
        assert!(matches!(
            outcome.quarantined.as_slice(),
            [QuarantineOutcome::Moved { from, to }]
                if from == &root.join("vm-dead")
                    && to == &orphaned_root(&root).join("vm-dead-7")
        ));
        assert!(!root.join("vm-dead").exists());
    }

    /// Every protection class outranks dead-adopted reclamation. The release
    /// callback must not run for authority-known, retained-deleted,
    /// projected, live-adopted, journal-guarded, or liveness-unknown
    /// directories; a refused release leaves the directory in place.
    #[test]
    fn projectionless_dead_adopted_never_bypasses_a_protection_guard() {
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        let ids = [
            "vm-authority",
            "vm-retained",
            "vm-projected",
            "vm-adopted",
            "vm-journal",
            "vm-journal-error",
            "vm-live",
            "vm-liveness-unknown",
            "vm-release-refused",
            "vm-orphan",
        ];
        for id in ids {
            std::fs::create_dir_all(root.join(id)).unwrap();
        }
        let dead_adopted_vm_pids: BTreeMap<String, u32> = ids
            .iter()
            .filter(|id| **id != "vm-orphan")
            .enumerate()
            .map(|(index, id)| ((*id).to_string(), 5000 + index as u32))
            .collect();
        let protection = ProjectionlessProtection {
            projected_vm_ids: id_set(&["vm-projected"]),
            adopted_vm_ids: id_set(&["vm-adopted"]),
            dead_adopted_vm_pids,
            retained_deleted_vm_ids: id_set(&["vm-retained"]),
        };
        let released = std::cell::RefCell::new(Vec::new());

        let outcome = run_projectionless_reconcile_with_protection(
            &[vm("vm-authority")],
            &protection,
            |vm_id| match vm_id {
                "vm-journal" => Ok(true),
                "vm-journal-error" => Err(ChvError::Internal {
                    reason: "journal unavailable".to_string(),
                }),
                _ => Ok(false),
            },
            |path| match path.file_name().and_then(|name| name.to_str()) {
                Some("vm-live") => VmRuntimeLiveness::Found(4242),
                Some("vm-liveness-unknown") => {
                    VmRuntimeLiveness::Unreadable("proc hidden".to_string())
                }
                _ => VmRuntimeLiveness::None,
            },
            |vm_id, _pid| {
                released.borrow_mut().push(vm_id.to_string());
                vm_id != "vm-release-refused"
            },
            &root,
        );

        assert_eq!(
            released.into_inner(),
            vec!["vm-release-refused".to_string()],
            "no protected directory may reach the stale-map release"
        );
        for expected in [
            ProjectionlessSkip::AuthorityKnown {
                vm_id: "vm-authority".to_string(),
            },
            ProjectionlessSkip::RetainedAfterDelete {
                vm_id: "vm-retained".to_string(),
            },
            ProjectionlessSkip::AlreadyProjected {
                vm_id: "vm-projected".to_string(),
            },
            ProjectionlessSkip::Adopted {
                vm_id: "vm-adopted".to_string(),
            },
            ProjectionlessSkip::NonTerminalOperation {
                vm_id: "vm-journal".to_string(),
            },
            ProjectionlessSkip::AuthorityReadFailed {
                vm_id: "vm-journal-error".to_string(),
                error: ChvError::Internal {
                    reason: "journal unavailable".to_string(),
                }
                .to_string(),
            },
            ProjectionlessSkip::LiveVmm {
                vm_id: "vm-live".to_string(),
                pid: 4242,
            },
            ProjectionlessSkip::LivenessUnreadable {
                vm_id: "vm-liveness-unknown".to_string(),
                reason: "proc hidden".to_string(),
            },
            ProjectionlessSkip::StaleAdoptedEntry {
                vm_id: "vm-release-refused".to_string(),
                pid: *protection
                    .dead_adopted_vm_pids
                    .get("vm-release-refused")
                    .unwrap(),
            },
        ] {
            assert!(
                outcome.skipped.contains(&expected),
                "missing {expected:?} in {outcome:?}"
            );
        }
        assert!(matches!(
            outcome.quarantined.as_slice(),
            [QuarantineOutcome::Moved { from, .. }] if from == &root.join("vm-orphan")
        ));
        for id in ids {
            if id == "vm-orphan" {
                assert!(!root.join(id).exists());
            } else {
                assert!(root.join(id).is_dir(), "{id} must be left in place");
            }
        }
    }

    /// #1070 residual: the orphan shape the lab still had after #1077 — an
    /// empty runtime directory that was never projected and has no parseable
    /// `ch.pid`, so adoption skips it and fragment retirement cannot see it.
    #[test]
    fn projectionless_empty_runtime_dir_is_quarantined() {
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        std::fs::create_dir_all(root.join("vm-empty")).unwrap();

        let outcome = run_projectionless_reconcile(
            &[],
            &[],
            &[],
            |_| Ok(false),
            |_| VmRuntimeLiveness::None,
            &root,
        );

        assert_eq!(outcome.quarantined.len(), 1, "{outcome:?}");
        assert!(matches!(
            &outcome.quarantined[0],
            QuarantineOutcome::Moved { from, to }
                if from == &root.join("vm-empty")
                    && to.starts_with(orphaned_root(&root))
        ));
        assert!(!root.join("vm-empty").exists(), "the live path is gone");
        let entries: Vec<String> = std::fs::read_dir(orphaned_root(&root))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].starts_with("vm-empty-"), "{entries:?}");
    }

    /// The production wiring passes the real `/proc` scan, not a bare
    /// `Path::exists()`: an unowned directory is provably VMM-free.
    #[test]
    fn projectionless_real_proc_liveness_probe_allows_an_unowned_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        std::fs::create_dir_all(root.join("vm-empty")).unwrap();

        let outcome = run_projectionless_reconcile(
            &[],
            &[],
            &[],
            |_| Ok(false),
            chv_agent_runtime_ch::probe_vm_runtime_liveness,
            &root,
        );

        assert_eq!(outcome.quarantined.len(), 1, "{outcome:?}");
        assert!(!root.join("vm-empty").exists());
    }

    /// A live VMM (or an unreadable `/proc` scan) is a fail-closed refusal:
    /// the directory is left exactly where it was.
    #[test]
    fn projectionless_live_or_unreadable_vmm_is_left_alone() {
        for (probe, expected) in [
            (
                VmRuntimeLiveness::Found(4242),
                ProjectionlessSkip::LiveVmm {
                    vm_id: "vm-live".to_string(),
                    pid: 4242,
                },
            ),
            (
                VmRuntimeLiveness::Unreadable("hidepid".to_string()),
                ProjectionlessSkip::LivenessUnreadable {
                    vm_id: "vm-live".to_string(),
                    reason: "hidepid".to_string(),
                },
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = vms_root(&dir);
            std::fs::create_dir_all(root.join("vm-live")).unwrap();

            let outcome = run_projectionless_reconcile(
                &[],
                &[],
                &[],
                |_| Ok(false),
                |_| probe.clone(),
                &root,
            );

            assert!(outcome.quarantined.is_empty(), "{outcome:?}");
            assert_eq!(outcome.skipped, vec![expected]);
            assert!(root.join("vm-live").is_dir());
            assert!(!orphaned_root(&root).exists());
        }
    }

    /// Authority-known ids and ids whose non-terminal-operation query fails
    /// are both left alone. The latter is the "authority unreadable" half of
    /// the fail-closed contract.
    #[test]
    fn projectionless_authority_known_or_unreadable_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        std::fs::create_dir_all(root.join("vm-known")).unwrap();
        let outcome = run_projectionless_reconcile(
            &[vm("vm-known")],
            &[],
            &[],
            |_| Ok(false),
            |_| VmRuntimeLiveness::None,
            &root,
        );
        assert!(outcome.quarantined.is_empty(), "{outcome:?}");
        assert_eq!(
            outcome.skipped,
            vec![ProjectionlessSkip::AuthorityKnown {
                vm_id: "vm-known".to_string()
            }]
        );
        assert!(root.join("vm-known").is_dir());

        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        std::fs::create_dir_all(root.join("vm-unreadable")).unwrap();
        let outcome = run_projectionless_reconcile(
            &[],
            &[],
            &[],
            |_| {
                Err(ChvError::Internal {
                    reason: "core journal unavailable".to_string(),
                })
            },
            |_| VmRuntimeLiveness::None,
            &root,
        );
        assert!(outcome.quarantined.is_empty(), "{outcome:?}");
        assert!(matches!(
            outcome.skipped.as_slice(),
            [ProjectionlessSkip::AuthorityReadFailed { vm_id, .. }] if vm_id == "vm-unreadable"
        ));
        assert!(root.join("vm-unreadable").is_dir());
        assert!(!orphaned_root(&root).exists());
    }

    #[test]
    fn projectionless_non_terminal_operation_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        std::fs::create_dir_all(root.join("vm-pending")).unwrap();

        let outcome = run_projectionless_reconcile(
            &[],
            &[],
            &[],
            |vm_id| Ok(vm_id == "vm-pending"),
            |_| VmRuntimeLiveness::None,
            &root,
        );

        assert!(outcome.quarantined.is_empty(), "{outcome:?}");
        assert_eq!(
            outcome.skipped,
            vec![ProjectionlessSkip::NonTerminalOperation {
                vm_id: "vm-pending".to_string()
            }]
        );
        assert!(root.join("vm-pending").is_dir());
        assert!(!orphaned_root(&root).exists());
    }

    /// Adoption and the pre-rebuild projection own their directories; the
    /// projection-less pass must not race either of them.
    #[test]
    fn projectionless_adopted_and_projected_dirs_are_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        std::fs::create_dir_all(root.join("vm-adopted")).unwrap();
        std::fs::create_dir_all(root.join("vm-projected")).unwrap();

        let outcome = run_projectionless_reconcile(
            &[],
            &["vm-projected"],
            &["vm-adopted"],
            |_| Ok(false),
            |_| VmRuntimeLiveness::None,
            &root,
        );

        assert!(outcome.quarantined.is_empty(), "{outcome:?}");
        assert_eq!(
            outcome.skipped,
            vec![
                ProjectionlessSkip::Adopted {
                    vm_id: "vm-adopted".to_string()
                },
                ProjectionlessSkip::AlreadyProjected {
                    vm_id: "vm-projected".to_string()
                },
            ]
        );
        assert!(root.join("vm-adopted").is_dir());
        assert!(root.join("vm-projected").is_dir());
        assert!(!orphaned_root(&root).exists());
    }

    /// Invalid names, symlinks (including a symlinked `vms/` root), and
    /// non-directory entries are skipped without being followed.
    #[test]
    fn projectionless_invalid_symlink_and_non_directory_entries_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        std::fs::create_dir_all(&root).unwrap();
        let invalid = root.join("bad\\name");
        std::fs::create_dir_all(&invalid).unwrap();
        let outside = dir.path().join("outside-target");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("ch.pid"), b"1").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("vm-link")).unwrap();
        std::fs::write(root.join("vm-file"), b"not a directory").unwrap();

        let outcome = run_projectionless_reconcile(
            &[],
            &[],
            &[],
            |_| Ok(false),
            |_| VmRuntimeLiveness::None,
            &root,
        );

        assert!(outcome.quarantined.is_empty(), "{outcome:?}");
        assert_eq!(
            outcome.skipped,
            vec![
                ProjectionlessSkip::InvalidName {
                    name: "bad\\name".to_string()
                },
                ProjectionlessSkip::NotADirectory {
                    name: "vm-file".to_string()
                },
                ProjectionlessSkip::Symlink {
                    name: "vm-link".to_string()
                },
            ]
        );
        assert!(invalid.is_dir(), "the invalid name is not touched");
        assert!(outside.is_dir(), "the symlink target is not touched");
        assert_eq!(
            std::fs::read(outside.join("ch.pid")).unwrap(),
            b"1",
            "the symlink was not followed"
        );
        assert!(std::fs::symlink_metadata(root.join("vm-link"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(root.join("vm-file").is_file());
        assert!(!orphaned_root(&root).exists());
    }

    /// A symlinked `vms/` root would redirect enumeration outside the
    /// runtime root; it is refused, not followed.
    #[test]
    fn projectionless_symlinked_vms_root_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let real_root = dir.path().join("real-vms");
        std::fs::create_dir_all(real_root.join("vm-empty")).unwrap();
        let root = vms_root(&dir);
        std::os::unix::fs::symlink(&real_root, &root).unwrap();

        let outcome = run_projectionless_reconcile(
            &[],
            &[],
            &[],
            |_| Ok(false),
            |_| VmRuntimeLiveness::None,
            &root,
        );

        assert!(outcome.quarantined.is_empty(), "{outcome:?}");
        assert!(outcome.skipped.is_empty(), "{outcome:?}");
        assert!(real_root.join("vm-empty").is_dir());
        assert!(!orphaned_root(&root).exists());
    }

    #[test]
    fn projectionless_quarantine_failure_leaves_the_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        std::fs::create_dir_all(root.join("vm-fail")).unwrap();
        let injected = || ChvError::Internal {
            reason: "injected projection-less quarantine failure".to_string(),
        };

        let outcome = reconcile_projectionless_runtime_dirs_at_startup_with(
            &[],
            &ProjectionlessProtection::default(),
            |_| Ok(false),
            |_| VmRuntimeLiveness::None,
            |_, _| true,
            |_vms_root: &Path, vm_id: &str, _agent_started: i64, _now: i64| {
                assert_eq!(vm_id, "vm-fail");
                Err(injected())
            },
            &root,
            i64::MAX,
            1,
        );

        assert!(outcome.quarantined.is_empty(), "{outcome:?}");
        assert_eq!(
            outcome.skipped,
            vec![ProjectionlessSkip::QuarantineFailed {
                vm_id: "vm-fail".to_string(),
                error: injected().to_string(),
            }]
        );
        assert!(root.join("vm-fail").is_dir());
        assert!(!orphaned_root(&root).exists());
    }

    /// The mtime guard is the pending-create race protection: a directory
    /// created after the agent started is left for the next boot.
    #[test]
    fn projectionless_too_new_directory_is_left_for_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        std::fs::create_dir_all(root.join("vm-fresh")).unwrap();

        let outcome = reconcile_projectionless_runtime_dirs_at_startup_with(
            &[],
            &ProjectionlessProtection::default(),
            |_| Ok(false),
            |_| VmRuntimeLiveness::None,
            |_, _| true,
            quarantine_orphan_vm_dir,
            &root,
            0,
            1,
        );

        assert!(outcome.quarantined.is_empty(), "{outcome:?}");
        assert!(matches!(
            outcome.skipped.as_slice(),
            [ProjectionlessSkip::QuarantineSkipped {
                vm_id,
                outcome: QuarantineOutcome::SkippedTooNew { .. },
            }] if vm_id == "vm-fresh"
        ));
        assert!(root.join("vm-fresh").is_dir());
        assert!(!orphaned_root(&root).exists());
    }

    /// A second start sees no source directory and does nothing: no second
    /// quarantine entry, no warnings, no mutation.
    #[test]
    fn projectionless_reconciliation_is_idempotent_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let root = vms_root(&dir);
        std::fs::create_dir_all(root.join("vm-empty")).unwrap();

        let first = run_projectionless_reconcile(
            &[],
            &[],
            &[],
            |_| Ok(false),
            |_| VmRuntimeLiveness::None,
            &root,
        );
        assert_eq!(first.quarantined.len(), 1, "{first:?}");
        assert!(!root.join("vm-empty").exists());

        let second = run_projectionless_reconcile(
            &[],
            &[],
            &[],
            |_| Ok(false),
            |_| VmRuntimeLiveness::None,
            &root,
        );
        assert!(second.quarantined.is_empty(), "{second:?}");
        assert!(second.skipped.is_empty(), "{second:?}");
        let entries: Vec<_> = std::fs::read_dir(orphaned_root(&root))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(entries.len(), 1, "a restart must not re-quarantine");
    }
}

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
use std::path::{Path, PathBuf};
use tracing::warn;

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
    rebuild_projection_from_core_at_startup_with(
        cache,
        authority_vms,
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
async fn rebuild_projection_from_core_at_startup_with<A, L, Q>(
    cache: &mut NodeCache,
    authority_vms: &[VmDefinition],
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
        cache.rebuild_from_core(authority_vms);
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
    cache.rebuild_from_core(authority_vms);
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
    std::fs::create_dir_all(&orphaned).map_err(|error| ChvError::Io {
        path: orphaned.to_string_lossy().to_string(),
        source: error,
    })?;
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

/// A cache key must be a single path component: a copied/handwritten cache
/// must not be able to steer the quarantine rename outside the runtime root.
fn safe_vm_component(vm_id: &str) -> bool {
    !vm_id.is_empty()
        && vm_id != "."
        && vm_id != ".."
        && !vm_id.contains('/')
        && !vm_id.contains('\\')
        && !vm_id.contains('\0')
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
            id: VmId::new(id).unwrap(),
            name: id.to_string(),
            boot: BootSpec::new("/kernel").unwrap(),
            compute: ComputeSpec::new(1, 1024).unwrap(),
            storage: Vec::new(),
            networks: Vec::new(),
            requested_power_state: RequestedPowerState::Stopped,
            observed_power_state: ObservedPowerState::Unknown,
            resource_version: ResourceVersion::new(1).unwrap(),
            cloud_init_userdata: None,
            hypervisor_tuning: None,
            vsock: None,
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
}

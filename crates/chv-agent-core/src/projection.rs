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
    AuthorityHandle, CanonicalRequest, MutationCommand, OperationJournalEntry,
};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::warn;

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
    authority: std::sync::Mutex<Option<AuthorityHandle>>,
}

impl ProjectingCoreRuntime {
    pub fn new(
        inner: Arc<dyn CoreVmRuntime>,
        cache: Arc<Mutex<NodeCache>>,
        cache_path: PathBuf,
    ) -> Self {
        Self {
            inner,
            cache,
            cache_path,
            authority: std::sync::Mutex::new(None),
        }
    }

    fn bound_authority(&self) -> Option<AuthorityHandle> {
        match self.authority.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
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
    async fn authoritative_definition(
        &self,
        operation_id: &cellhv_core_types::OperationId,
        request_definition: &cellhv_core_types::VmDefinition,
    ) -> Option<cellhv_core_types::VmDefinition> {
        let authority = self.bound_authority()?;
        match authority.vm(request_definition.id.clone()).await {
            Ok(definition) => Some(definition),
            Err(error) => {
                warn!(
                    operation_id = %operation_id,
                    vm_id = %request_definition.id.as_str(),
                    error = %error,
                    "projection: authoritative VM definition could not be read after execution; falling back to request definition"
                );
                None
            }
        }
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
                let mut cache = self.cache.lock().await;
                let generation = legacy_generation
                    .unwrap_or_else(|| definition.resource_version.get().to_string());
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
                let mut cache = self.cache.lock().await;
                let generation = legacy_generation
                    .unwrap_or_else(|| definition.resource_version.get().to_string());
                cache.project_vm_update_with_generation(
                    &projected_definition,
                    generation,
                    updated_at,
                    updated_by,
                );
                true
            }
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
            | MutationCommand::MigrateVm { .. }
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
        BootSpec, ComputeSpec, IdempotencyKey, ObservedPowerState, Operation, OperationId,
        OperationKind, OperationRequestMetadata, OperationStatus, RequestedPowerState,
        ResourceVersion, VmDefinition, VmId,
    };
    use std::collections::VecDeque;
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

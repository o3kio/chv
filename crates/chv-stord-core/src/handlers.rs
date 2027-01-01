use crate::lease_witness::{self, LeaseGrant, LeaseWitness};
use crate::migration::journal::{JournalRecord, MigrationJournal};
use crate::migration::sender::{start_migration_to_peer, MigrationTlsConfig};
use crate::migration::task::{MigrationPhase, MigrationTask, MigrationTaskTable};
use crate::session::{Session, SessionTable};
use crate::volume_copy::{self, CopyRequest, VolumeCopyTable};
use chv_common::migration_auth::MigrationTokenCodec;
use chv_common::types::{BackendLocator, DevicePolicy};
use chv_errors::{ChvError, ErrorCode};
use chv_observability::{operation_span, Metrics};
use chv_stord_api::chv_stord_api as proto;
use chv_stord_backends::StorageBackend;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;
use tonic::{Request, Response, Status};

/// Bound on the source stord trigger's wait for the destination's initial
/// handshake/admission result (issue #663 follow-up).
///
/// The destination decides authorization and per-node admission *before* it
/// creates the receiving volume and before it sends response headers, so a
/// rejection (including `RESOURCE_EXHAUSTED`) normally arrives within one
/// network round trip. Awaiting it here lets the agent's bounded retry act
/// on a transient capacity rejection instead of seeing only an asynchronous
/// task failure. The bound protects the trigger RPC from a slow or wedged
/// destination: on timeout the migration is considered started (the
/// pre-existing behavior) and continues in the background.
const TRIGGER_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) trait ChvErrorProtoExt {
    fn to_proto_result(&self) -> proto::Result;
}

impl ChvErrorProtoExt for ChvError {
    fn to_proto_result(&self) -> proto::Result {
        // E08: a coded precondition puts the *contract* code in `error_code`,
        // the field the agent branches on. The generic `FAILED_PRECONDITION`
        // class stays in `status`, so an agent can still recognise the
        // transport class without string-matching `human_summary`.
        if let ChvError::Precondition { code, reason } = self {
            return proto::Result {
                status: chv_errors::ErrorCode::FAILED_PRECONDITION.to_string(),
                error_code: code.clone(),
                human_summary: reason.clone(),
            };
        }
        let (status, error_code, human_summary) = self.to_result_fields();
        proto::Result {
            status: status.to_string(),
            error_code: error_code.to_string(),
            human_summary,
        }
    }
}

pub(crate) fn contains_dot_components(path: &str) -> bool {
    path.split('/').any(|c| c == "." || c == "..")
}

/// #1003: classes whose volumes the file backend stores as
/// `{volume_id}.img` under its runtime dir. `local` is the canonical name;
/// `local-file` and `localdisk` are the legacy aliases the open allowlist
/// already accepts, so a recorded alias must keep the detached carrier
/// behaviour rather than look like a foreign class.
fn is_local_carrier_class(class: &str) -> bool {
    matches!(class, "local" | "local-file" | "localdisk")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpenOptionsReplayMatch {
    Exact,
    OmittedSeedFrom,
    Mismatch,
}

/// Canonicalize `path`, resolving symlinks. If the path does not exist
/// yet (the common case for not-yet-created volume files), canonicalize
/// the nearest existing ancestor and re-append the missing components
/// lexically — they cannot contain symlinks because they do not exist.
///
/// The fallback only triggers for `NotFound`; every other error (EACCES,
/// ELOOP, ...) is treated as a verification failure and returned as an
/// error so the allowlist check can never pass on a resolution failure.
pub(crate) fn canonicalize_or_ancestor(
    path: &std::path::Path,
) -> Result<std::path::PathBuf, ChvError> {
    match std::fs::canonicalize(path) {
        Ok(canonical) => Ok(canonical),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut suffix: Vec<std::ffi::OsString> = Vec::new();
            let mut cur = path;
            loop {
                match std::fs::canonicalize(cur) {
                    Ok(canonical) => {
                        let mut out = canonical;
                        for component in suffix.iter().rev() {
                            out.push(component);
                        }
                        return Ok(out);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        let name = cur.file_name().ok_or_else(|| ChvError::AccessDenied {
                            resource: path.to_string_lossy().to_string(),
                            reason: "path has no resolvable file name component".to_string(),
                        })?;
                        suffix.push(name.to_os_string());
                        let parent = cur.parent().ok_or_else(|| ChvError::AccessDenied {
                            resource: path.to_string_lossy().to_string(),
                            reason: "path has no resolvable parent".to_string(),
                        })?;
                        if parent == cur {
                            // Reached the root without finding an existing
                            // ancestor; nothing left to resolve.
                            return Err(ChvError::AccessDenied {
                                resource: path.to_string_lossy().to_string(),
                                reason: "no existing ancestor found to canonicalize".to_string(),
                            });
                        }
                        cur = parent;
                    }
                    Err(e) => {
                        return Err(ChvError::AccessDenied {
                            resource: path.to_string_lossy().to_string(),
                            reason: format!("cannot canonicalize path (fail closed): {}", e),
                        });
                    }
                }
            }
        }
        Err(e) => Err(ChvError::AccessDenied {
            resource: path.to_string_lossy().to_string(),
            reason: format!("cannot canonicalize path (fail closed): {}", e),
        }),
    }
}

pub struct StorageServiceImpl<B: StorageBackend> {
    backend: Arc<B>,
    sessions: Arc<SessionTable>,
    metrics: Arc<Metrics>,
    runtime_dir: std::path::PathBuf,
    backend_allowlist: Vec<String>,
    path_allowlist: Vec<std::path::PathBuf>,
    device_allowlist: Vec<String>,
    store: Option<Arc<crate::store::SessionStore>>,
    migration_tasks: Arc<MigrationTaskTable>,
    migration_journal: Arc<MigrationJournal>,
    migration_dest_allowlist: Vec<String>,
    migration_tls: Option<MigrationTlsConfig>,
    /// E08 offline local→nfs copies, keyed by `copy_id`. In-memory like the
    /// migration task table; a stord restart loses the task and the CP reaper
    /// reclaims the orphan temp.
    volume_copies: Arc<VolumeCopyTable>,
    /// Bound on awaiting the destination's initial handshake inside
    /// `TriggerDiskMigration`. Production default is
    /// [`TRIGGER_HANDSHAKE_TIMEOUT`]; tests can shorten it through
    /// [`StorageServiceImpl::with_trigger_handshake_timeout`].
    trigger_handshake_timeout: Duration,
}

impl<B: StorageBackend> StorageServiceImpl<B> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        backend: Arc<B>,
        sessions: Arc<SessionTable>,
        metrics: Arc<Metrics>,
        runtime_dir: std::path::PathBuf,
        backend_allowlist: Vec<String>,
        path_allowlist: Vec<std::path::PathBuf>,
        device_allowlist: Vec<String>,
        migration_dest_allowlist: Vec<String>,
        migration_tls: Option<MigrationTlsConfig>,
    ) -> Self {
        let migration_journal = Arc::new(MigrationJournal::for_runtime_dir(&runtime_dir));
        Self {
            backend,
            sessions,
            metrics,
            runtime_dir,
            backend_allowlist,
            path_allowlist,
            device_allowlist,
            store: None,
            migration_tasks: Arc::new(MigrationTaskTable::new()),
            migration_journal,
            migration_dest_allowlist,
            migration_tls,
            volume_copies: Arc::new(VolumeCopyTable::new()),
            trigger_handshake_timeout: TRIGGER_HANDSHAKE_TIMEOUT,
        }
    }

    /// Share one journal instance with the destination migration service and
    /// server startup recovery (tests keep the constructor default).
    pub fn with_migration_journal(mut self, journal: Arc<MigrationJournal>) -> Self {
        self.migration_journal = journal;
        self
    }

    /// Override the bounded wait for the destination's initial
    /// handshake/admission result. Tests use a short value so a deliberately
    /// silent destination does not stall the trigger path; production keeps
    /// [`TRIGGER_HANDSHAKE_TIMEOUT`].
    pub fn with_trigger_handshake_timeout(mut self, timeout: Duration) -> Self {
        self.trigger_handshake_timeout = timeout;
        self
    }

    pub fn sessions(&self) -> Arc<SessionTable> {
        self.sessions.clone()
    }

    /// #946: repopulate the backend's per-volume class registry from a
    /// hydrated session (or an already-open one) without reopening the
    /// volume. Default no-op for backends without a class registry.
    pub(crate) async fn note_hydrated_volume_class(&self, volume_id: &str, class: &str) {
        self.backend.note_volume_class(volume_id, class).await;
    }

    /// The E08 copy registry. Exposed for tests and for post-commit cleanup
    /// wiring; the RPC surface is the supported control path.
    pub fn volume_copies(&self) -> Arc<VolumeCopyTable> {
        self.volume_copies.clone()
    }

    pub fn set_store(&mut self, store: crate::store::SessionStore) {
        self.store = Some(Arc::new(store));
    }

    /// Rehydrate source migration tasks from the durable journal and fail
    /// active pre-restart transfers fast (issue #1057).
    ///
    /// - Absent journal directory: empty state, not an error.
    /// - Corrupt / unsupported-version / misnamed entry: error propagates so
    ///   startup fails loudly instead of silently dropping recovery ownership.
    /// - Active phase: converted to terminal `Failed` with a restart
    ///   explanation, persisted as the next generation, and inserted into the
    ///   task table so the agent's status poll observes `Failed` immediately
    ///   and resumes the paused source VM without waiting for the CP reaper.
    /// - Terminal phase: rehydrated as-is so status polling after a restart
    ///   still reports the recorded outcome (not `NotFound`).
    pub async fn recover_migrations(&self) -> Result<usize, ChvError> {
        let records = self.migration_journal.load_all().await?;
        let mut recovered = 0usize;
        for record in records {
            let JournalRecord::Source(record) = record else {
                continue;
            };
            let migration_id = record.migration_id.clone();
            if self.migration_tasks.get(&migration_id).is_some() {
                continue;
            }
            let was_active = !record.phase.is_terminal();
            let previous_phase = record.phase;
            let previous_generation = record.generation;
            let task = MigrationTask::from_source_record(record, self.migration_journal.clone());
            if was_active {
                let message = format!(
                    "stord restarted during disk migration (interrupted in phase \
                     {previous_phase:?} at generation {previous_generation}); migration \
                     aborted so the source VM can be resumed and the transfer retried"
                );
                task.fail(message).await.map_err(|e| ChvError::Internal {
                    reason: format!(
                        "failed to persist restart recovery for migration {migration_id}: {e}"
                    ),
                })?;
                tracing::warn!(
                    migration_id = %migration_id,
                    previous_phase = ?previous_phase,
                    "recovered interrupted disk migration as Failed after stord restart"
                );
            } else {
                tracing::info!(
                    migration_id = %migration_id,
                    previous_phase = ?previous_phase,
                    "rehydrated terminal disk migration state after stord restart"
                );
            }
            self.migration_tasks.insert(migration_id, task);
            recovered += 1;
        }
        Ok(recovered)
    }

    async fn persist_upsert(&self, session: &crate::session::Session) {
        if let Some(store) = &self.store {
            if let Err(e) = store.upsert(session).await {
                tracing::error!(error = %e, "failed to persist session to SQLite");
            }
        }
    }

    async fn persist_remove(&self, volume_id: &str, handle: &str) {
        if let Some(store) = &self.store {
            if let Err(e) = store.remove(volume_id, handle).await {
                tracing::error!(error = %e, "failed to remove session from SQLite");
            }
        }
    }

    fn create_volume_error_response(
        volume_id: &str,
        error: ChvError,
    ) -> proto::CreateVolumeResponse {
        proto::CreateVolumeResponse {
            result: Some(error.to_proto_result()),
            volume_id: volume_id.to_string(),
            export_kind: String::new(),
            export_path: String::new(),
            size_bytes: 0,
        }
    }

    fn create_volume_ok_response(
        volume_id: String,
        export_kind: String,
        export_path: String,
        size_bytes: u64,
    ) -> proto::CreateVolumeResponse {
        proto::CreateVolumeResponse {
            result: Some(Self::ok_result()),
            volume_id,
            export_kind,
            export_path,
            size_bytes,
        }
    }

    /// Canonical parameter digest binding an operation-scoped create claim to
    /// the exact volume id, backend class, locator, options, and size.
    fn create_volume_parameter_digest(
        volume_id: &str,
        locator: &BackendLocator,
        size_bytes: u64,
    ) -> String {
        fn feed(hasher: &mut Sha256, bytes: &[u8]) {
            hasher.update((bytes.len() as u64).to_le_bytes());
            hasher.update(bytes);
        }
        let mut hasher = Sha256::new();
        feed(&mut hasher, b"create");
        feed(&mut hasher, volume_id.as_bytes());
        feed(&mut hasher, locator.backend_class.as_bytes());
        feed(&mut hasher, locator.locator.as_bytes());
        feed(&mut hasher, &size_bytes.to_le_bytes());
        let mut options: Vec<_> = locator.options.iter().collect();
        options.sort_by_key(|(left, _)| *left);
        for (key, value) in options {
            feed(&mut hasher, key.as_bytes());
            feed(&mut hasher, value.as_bytes());
        }
        let digest = hasher.finalize();
        let mut out = String::with_capacity(digest.len() * 2);
        for byte in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "{byte:02x}");
        }
        out
    }

    /// Row 16 / B3: canonical parameter digest binding an operation-scoped
    /// resize claim to the exact volume id, backend class, locator, options,
    /// expected old size, new size, and (for attached resize) durable
    /// `attached_vm_id`. The attached field is fed only when non-empty so
    /// historical detached operation digests remain byte-identical.
    fn resize_volume_parameter_digest(
        volume_id: &str,
        attached_vm_id: Option<&str>,
        locator: &BackendLocator,
        expected_old_size_bytes: u64,
        new_size_bytes: u64,
        online: bool,
        attachment_id: Option<&str>,
    ) -> String {
        fn feed(hasher: &mut Sha256, bytes: &[u8]) {
            hasher.update((bytes.len() as u64).to_le_bytes());
            hasher.update(bytes);
        }
        let mut hasher = Sha256::new();
        feed(&mut hasher, b"resize");
        feed(&mut hasher, volume_id.as_bytes());
        if let Some(attached_vm_id) = attached_vm_id.filter(|id| !id.is_empty()) {
            feed(&mut hasher, b"attached_vm_id");
            feed(&mut hasher, attached_vm_id.as_bytes());
        }
        if online {
            feed(&mut hasher, b"online");
            feed(&mut hasher, b"true");
            feed(&mut hasher, b"attachment_id");
            feed(&mut hasher, attachment_id.unwrap_or_default().as_bytes());
        }
        feed(&mut hasher, locator.backend_class.as_bytes());
        feed(&mut hasher, locator.locator.as_bytes());
        feed(&mut hasher, &expected_old_size_bytes.to_le_bytes());
        feed(&mut hasher, &new_size_bytes.to_le_bytes());
        let mut options: Vec<_> = locator.options.iter().collect();
        options.sort_by_key(|(left, _)| *left);
        for (key, value) in options {
            feed(&mut hasher, key.as_bytes());
            feed(&mut hasher, value.as_bytes());
        }
        let digest = hasher.finalize();
        let mut out = String::with_capacity(digest.len() * 2);
        for byte in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "{byte:02x}");
        }
        out
    }

    fn is_core_restore_request(req: &proto::RestoreSnapshotRequest) -> bool {
        req.require_detached || req.require_exists || req.expected_generation != 0
    }

    /// Row 3 Core-managed operation-scoped restore body (caller holds the
    /// per-volume mutation gate). Qualified only for detached local volumes
    /// with a proven snapshot artifact identity and positive caller
    /// generation; legacy restore callers never enter this path.
    async fn restore_snapshot_core_locked(
        &self,
        req: &proto::RestoreSnapshotRequest,
    ) -> Result<Response<proto::Result>, Status> {
        if let Err(e) = Self::validate_snapshot_or_clone_name(&req.volume_id, "volume_id") {
            return Ok(Response::new(e.to_proto_result()));
        }
        if let Err(e) = Self::validate_snapshot_or_clone_name(&req.snapshot_name, "snapshot_name") {
            return Ok(Response::new(e.to_proto_result()));
        }
        if req.snapshot_name.len() > 255 {
            let e = ChvError::InvalidArgument {
                field: "snapshot_name".to_string(),
                reason: "Core snapshot restore requires snapshot_name at most 255 bytes"
                    .to_string(),
            };
            return Ok(Response::new(e.to_proto_result()));
        }
        if !req.require_detached {
            let e = ChvError::InvalidArgument {
                field: "require_detached".to_string(),
                reason: "Core snapshot restore requires require_detached=true".to_string(),
            };
            return Ok(Response::new(e.to_proto_result()));
        }
        if !req.require_exists {
            let e = ChvError::InvalidArgument {
                field: "require_exists".to_string(),
                reason: "Core snapshot restore requires require_exists=true".to_string(),
            };
            return Ok(Response::new(e.to_proto_result()));
        }
        if req.expected_generation == 0 || i64::try_from(req.expected_generation).is_err() {
            let e = ChvError::InvalidArgument {
                field: "expected_generation".to_string(),
                reason: format!(
                    "Core snapshot restore requires a positive expected_generation fitting the signed journal column (1..={})",
                    i64::MAX
                ),
            };
            return Ok(Response::new(e.to_proto_result()));
        }
        let operation_id = match req
            .meta
            .as_ref()
            .map(|meta| meta.operation_id.trim())
            .filter(|id| !id.is_empty())
        {
            Some(id) => id.to_string(),
            None => {
                let e = ChvError::InvalidArgument {
                    field: "meta.operation_id".to_string(),
                    reason: "Core snapshot restore requires a non-empty operation_id for durable idempotency"
                        .to_string(),
                };
                return Ok(Response::new(e.to_proto_result()));
            }
        };
        let store = self.store.as_ref().ok_or_else(|| {
            Status::failed_precondition(
                "Core snapshot restore requires durable stord operation storage",
            )
        })?;
        if !self.backend.supports_verified_snapshot_restore() {
            let e = ChvError::SnapshotUnsupportedBackend {
                volume_id: req.volume_id.clone(),
                backend: self.backend.backend_id().to_string(),
                reason: "this backend cannot verify snapshot identity before restore".to_string(),
            };
            return Ok(Response::new(e.to_proto_result()));
        }

        // Replay must not depend on mutable attach state. A committed
        // same-operation retry is already authoritative success even if the
        // volume or snapshot has since changed.
        let prior = match store
            .probe_snapshot_restore(
                &operation_id,
                &req.volume_id,
                &req.snapshot_name,
                req.expected_generation,
            )
            .await
        {
            Ok(claim) => claim,
            Err(e) => return Ok(Response::new(e.to_proto_result())),
        };
        let prior_pending_identity = prior
            .as_ref()
            .filter(|claim| claim.state == crate::store::SnapshotRestoreBegin::Pending)
            .map(|claim| claim.snapshot_identity.clone());
        if prior
            .as_ref()
            .is_some_and(|claim| claim.state == crate::store::SnapshotRestoreBegin::Committed)
        {
            return Ok(Response::new(Self::ok_result()));
        }

        let sessions: Vec<_> = self
            .sessions
            .list()
            .into_iter()
            .filter(|s| s.volume_id == req.volume_id)
            .collect();
        if !sessions.is_empty() {
            let e = ChvError::VolumeInUse {
                volume_id: req.volume_id.clone(),
                reason: format!(
                    "{} open stord session(s) remain; Core snapshot restore requires a detached volume",
                    sessions.len()
                ),
            };
            return Ok(Response::new(e.to_proto_result()));
        }

        let (volume_id, handle) = match self.detached_local_volume_handle(&req.volume_id).await {
            Some(handle) => (req.volume_id.clone(), handle),
            None => {
                let e = self
                    .sessionless_snapshot_refusal(&req.volume_id, "restore_snapshot")
                    .await;
                return Ok(Response::new(e.to_proto_result()));
            }
        };

        let observation = match self
            .backend
            .observe_snapshot(&volume_id, &handle, &req.snapshot_name)
            .await
        {
            Ok(observation) => observation,
            Err(e) => return Ok(Response::new(e.to_proto_result())),
        };
        if !observation.exists {
            let e = if prior_pending_identity.is_some() {
                // A pending restore claim named an artifact that has since
                // disappeared. Never infer success: the volume may or may not
                // have been overwritten, so this needs operator reconciliation.
                ChvError::Conflict {
                    resource: "snapshot".to_string(),
                    id: format!(
                        "{}/{} is missing while restore operation {operation_id} is pending",
                        req.volume_id, req.snapshot_name
                    ),
                }
            } else {
                ChvError::NotFound {
                    resource: "snapshot".to_string(),
                    id: format!("{}/{}", req.volume_id, req.snapshot_name),
                }
            };
            return Ok(Response::new(e.to_proto_result()));
        }
        let snapshot_identity = match observation.identity.filter(|id| !id.is_empty()) {
            Some(identity) => identity,
            None => {
                let e = ChvError::Conflict {
                    resource: "snapshot".to_string(),
                    id: format!(
                        "{}/{} exists but its artifact identity could not be proven",
                        req.volume_id, req.snapshot_name
                    ),
                };
                return Ok(Response::new(e.to_proto_result()));
            }
        };
        if let Some(expected_pending_identity) = prior_pending_identity.as_deref() {
            if expected_pending_identity != snapshot_identity {
                let e = ChvError::Conflict {
                    resource: "snapshot".to_string(),
                    id: format!(
                        "{}/{} artifact identity changed since the pending restore claim",
                        req.volume_id, req.snapshot_name
                    ),
                };
                return Ok(Response::new(e.to_proto_result()));
            }
        }

        let begin = match store
            .begin_snapshot_restore(
                &operation_id,
                &volume_id,
                &req.snapshot_name,
                req.expected_generation,
                &snapshot_identity,
            )
            .await
        {
            Ok(begin) => begin,
            Err(e) => return Ok(Response::new(e.to_proto_result())),
        };
        if begin == crate::store::SnapshotRestoreBegin::Committed {
            return Ok(Response::new(Self::ok_result()));
        }

        if let Err(e) = self
            .backend
            .restore_snapshot_verified(&volume_id, &handle, &req.snapshot_name, &snapshot_identity)
            .await
        {
            // Keep the pending row: the backend may have published the
            // restored carrier before a transport/IO error surfaced. Replay
            // re-proves the same snapshot identity and retries idempotently.
            return Ok(Response::new(e.to_proto_result()));
        }
        if let Err(e) = store.commit_snapshot_restore(&operation_id).await {
            // The carrier is already restored. Keeping the pending row makes
            // replay re-verify the same snapshot identity instead of treating
            // this uncommitted success as a fresh operation.
            return Ok(Response::new(e.to_proto_result()));
        }

        Ok(Response::new(Self::ok_result()))
    }

    fn is_core_resize_request(req: &proto::ResizeVolumeRequest) -> bool {
        req.backend.is_some()
            || req.expected_old_size_bytes != 0
            || req.expected_generation != 0
            || !req.owner_id.is_empty()
            || !req.volume_kind.is_empty()
            || !req.image_type.is_empty()
            || !req.attached_vm_id.is_empty()
            || req.online
            || !req.attachment_id.is_empty()
    }

    fn validate_core_resize_locator(
        volume_id: &str,
        locator: &BackendLocator,
        old_size_bytes: u64,
        new_size_bytes: u64,
    ) -> Result<(), ChvError> {
        if !chv_common::is_safe_filesystem_id(volume_id) {
            return Err(ChvError::InvalidArgument {
                field: "volume_id".to_string(),
                reason: format!(
                    "'{volume_id}' is not a safe volume id (must be a single path component)"
                ),
            });
        }
        let max = chv_hypervisor_api::resources::MAX_VOLUME_BYTES as u64;
        for (field, value) in [
            ("expected_old_size_bytes", old_size_bytes),
            ("new_size_bytes", new_size_bytes),
        ] {
            if value == 0 || value > max || i64::try_from(value).is_err() {
                return Err(ChvError::InvalidArgument {
                    field: field.to_string(),
                    reason: format!("{field} must be between 1 and {max} bytes"),
                });
            }
        }
        if new_size_bytes <= old_size_bytes {
            return Err(ChvError::InvalidArgument {
                field: "new_size_bytes".to_string(),
                reason: "core-managed volume resize is growth-only: new_size_bytes must be greater than expected_old_size_bytes"
                    .to_string(),
            });
        }
        if locator.backend_class != "local" {
            return Err(ChvError::InvalidArgument {
                field: "backend.backend_class".to_string(),
                reason: format!(
                    "core-managed volume resize only qualifies backend class local, got '{}'",
                    locator.backend_class
                ),
            });
        }
        let expected_locator = format!("{volume_id}.img");
        if locator.locator != expected_locator {
            return Err(ChvError::InvalidArgument {
                field: "backend.locator".to_string(),
                reason: format!(
                    "core-managed local volume resize requires canonical locator '{expected_locator}', got '{}'",
                    locator.locator
                ),
            });
        }
        for key in locator.options.keys() {
            if key.contains("nfs") {
                return Err(ChvError::InvalidArgument {
                    field: key.clone(),
                    reason: "local volume resize must not carry NFS export fields".to_string(),
                });
            }
            if !matches!(key.as_str(), "image_type" | "migratable") {
                return Err(ChvError::InvalidArgument {
                    field: key.clone(),
                    reason: format!(
                        "core-managed local volume resize does not accept option '{key}' (only image_type and migratable)"
                    ),
                });
            }
        }
        let image_type = match locator.options.get("image_type").map(|raw| raw.trim()) {
            None => "raw",
            Some(raw) => chv_hypervisor_api::resources::normalize_declared_image_type(raw)
                .map_err(|reason| ChvError::InvalidArgument {
                    field: "image_type".to_string(),
                    reason,
                })?,
        };
        if image_type != "raw" {
            return Err(ChvError::InvalidArgument {
                field: "image_type".to_string(),
                reason: "core-managed local volume resize only qualifies raw artifacts".to_string(),
            });
        }
        match locator.options.get("migratable").map(|raw| raw.trim()) {
            None | Some("true") | Some("false") => {}
            Some(_) => {
                return Err(ChvError::InvalidArgument {
                    field: "migratable".to_string(),
                    reason: "migratable must be 'true' or 'false'".to_string(),
                })
            }
        }
        Ok(())
    }

    fn create_volume_export_path(&self, locator: &str) -> String {
        let path = std::path::Path::new(locator);
        if path.is_absolute() {
            locator.to_string()
        } else {
            self.runtime_dir.join(path).to_string_lossy().into_owned()
        }
    }

    fn validate_core_create_locator(
        volume_id: &str,
        locator: &BackendLocator,
        size_bytes: u64,
    ) -> Result<(), ChvError> {
        if size_bytes == 0
            || size_bytes > chv_hypervisor_api::resources::MAX_VOLUME_BYTES as u64
            || i64::try_from(size_bytes).is_err()
        {
            return Err(ChvError::InvalidArgument {
                field: "size_bytes".to_string(),
                reason: format!(
                    "size_bytes must be between 1 and {} bytes",
                    chv_hypervisor_api::resources::MAX_VOLUME_BYTES
                ),
            });
        }
        if locator.backend_class != "local" {
            return Err(ChvError::InvalidArgument {
                field: "backend.backend_class".to_string(),
                reason: format!(
                    "core-managed volume create only qualifies backend class local, got '{}'",
                    locator.backend_class
                ),
            });
        }
        let expected_locator = format!("{volume_id}.img");
        if locator.locator != expected_locator {
            return Err(ChvError::InvalidArgument {
                field: "backend.locator".to_string(),
                reason: format!(
                    "core-managed local volume create requires canonical locator '{expected_locator}', got '{}'",
                    locator.locator
                ),
            });
        }
        for key in locator.options.keys() {
            if key.contains("nfs") {
                return Err(ChvError::InvalidArgument {
                    field: key.clone(),
                    reason: "local volume create must not carry NFS export fields".to_string(),
                });
            }
            if !matches!(key.as_str(), "image_type" | "migratable") {
                return Err(ChvError::InvalidArgument {
                    field: key.clone(),
                    reason: format!(
                        "core-managed local volume create does not accept option '{key}' (only image_type and migratable)"
                    ),
                });
            }
        }
        let image_type = match locator.options.get("image_type").map(|raw| raw.trim()) {
            None => "raw",
            Some(raw) => chv_hypervisor_api::resources::normalize_declared_image_type(raw)
                .map_err(|reason| ChvError::InvalidArgument {
                    field: "image_type".to_string(),
                    reason,
                })?,
        };
        if image_type != "raw" {
            return Err(ChvError::InvalidArgument {
                field: "image_type".to_string(),
                reason: "core-managed local volume create only provisions raw artifacts; declared qcow2 has no existing file and stord has no qcow2 writer"
                    .to_string(),
            });
        }
        match locator.options.get("migratable").map(|raw| raw.trim()) {
            None | Some("true") | Some("false") => {}
            Some(_) => {
                return Err(ChvError::InvalidArgument {
                    field: "migratable".to_string(),
                    reason: "migratable must be 'true' or 'false'".to_string(),
                })
            }
        }
        Ok(())
    }

    fn map_backend_locator(b: Option<proto::BackendLocator>) -> Result<BackendLocator, ChvError> {
        let b = b.ok_or_else(|| ChvError::InvalidArgument {
            field: "backend".to_string(),
            reason: "missing".to_string(),
        })?;
        Ok(BackendLocator {
            backend_class: b.backend_class,
            locator: b.locator,
            options: b.options.into_iter().collect(),
        })
    }

    fn map_device_policy(p: Option<proto::DevicePolicy>) -> DevicePolicy {
        p.map(|p| DevicePolicy {
            read_bps: p.read_bps,
            write_bps: p.write_bps,
            read_iops: p.read_iops,
            write_iops: p.write_iops,
            burst_allowed: p.burst_allowed,
            read_only: p.read_only,
            no_exec: p.no_exec,
            io_scheduler: p.io_scheduler,
            cache_mode: p.cache_mode,
        })
        .unwrap_or_default()
    }

    fn ok_result() -> proto::Result {
        proto::Result {
            status: ErrorCode::OK.to_string(),
            error_code: ErrorCode::OK.to_string(),
            human_summary: String::new(),
        }
    }

    /// Canonical replay identity of the requested backend locator/path.
    /// Local classes resolve relative locators against `runtime_dir` exactly
    /// like `LocalFileBackend::resolve_path`, then canonicalize the effective
    /// path. Non-path device classes compare their raw locator verbatim.
    fn canonical_replay_locator(&self, locator: &BackendLocator) -> Result<String, ChvError> {
        if is_local_carrier_class(&locator.backend_class) || locator.backend_class == "nfs" {
            let path = std::path::Path::new(&locator.locator);
            let effective = if path.is_absolute() {
                path.to_path_buf()
            } else {
                self.runtime_dir.join(path)
            };
            return Ok(canonicalize_or_ancestor(&effective)?
                .to_string_lossy()
                .into_owned());
        }
        Ok(locator.locator.clone())
    }

    fn canonical_open_options(options: &std::collections::HashMap<String, String>) -> String {
        let sorted: std::collections::BTreeMap<&str, &str> = options
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        serde_json::to_string(&sorted).unwrap_or_default()
    }

    /// Replay identity for `open_options`.
    ///
    /// Every option must match the stored session exactly, with one narrow
    /// compatibility rule for `seed_from`: it is an initial-materialization
    /// hint that is inert once the carrier exists, and a session originally
    /// created with `seed_from` is reopened by migration/standby replay with
    /// only the persisted volume identity and format/size options. Accept
    /// that omitted `seed_from` only when the request omits the key entirely,
    /// all other options match exactly, and the stored value was non-empty.
    /// An explicit different, empty, or newly added `seed_from` is still a
    /// Conflict. Callers must prove the carrier already exists before
    /// accepting the omitted-seed compatibility.
    fn open_options_replay_match(stored: &str, requested: &str) -> OpenOptionsReplayMatch {
        if stored.is_empty() {
            return OpenOptionsReplayMatch::Mismatch;
        }
        if stored == requested {
            return OpenOptionsReplayMatch::Exact;
        }
        let Ok(mut stored_options) =
            serde_json::from_str::<std::collections::BTreeMap<String, String>>(stored)
        else {
            return OpenOptionsReplayMatch::Mismatch;
        };
        let Ok(requested_options) =
            serde_json::from_str::<std::collections::BTreeMap<String, String>>(requested)
        else {
            return OpenOptionsReplayMatch::Mismatch;
        };
        if requested_options.contains_key("seed_from") {
            return OpenOptionsReplayMatch::Mismatch;
        }
        let Some(seed_from) = stored_options.remove("seed_from") else {
            return OpenOptionsReplayMatch::Mismatch;
        };
        if !seed_from.trim().is_empty() && stored_options == requested_options {
            OpenOptionsReplayMatch::OmittedSeedFrom
        } else {
            OpenOptionsReplayMatch::Mismatch
        }
    }

    fn carrier_file_exists(path: &str) -> bool {
        !path.is_empty()
            && std::fs::metadata(path)
                .map(|metadata| metadata.is_file())
                .unwrap_or(false)
    }

    fn session_targets_canonical_locator(
        session: &Session,
        backend_class: &str,
        canonical_locator: &str,
    ) -> bool {
        if !session.backend_locator.is_empty() && session.backend_locator == canonical_locator {
            return true;
        }
        if (is_local_carrier_class(backend_class) || backend_class == "nfs")
            && !session.export_path.is_empty()
        {
            return canonicalize_or_ancestor(std::path::Path::new(&session.export_path))
                .is_ok_and(|path| path.to_string_lossy().as_ref() == canonical_locator);
        }
        false
    }

    /// Find an existing session that a request omitting `seed_from` is
    /// replaying on the same volume/carrier/class. Any such request must not
    /// enter a backend create-on-open path: either its carrier is proven to
    /// exist and the backend is forced not to materialize, or the open is
    /// refused before the backend is called.
    fn omitted_seed_from_replay_session(
        &self,
        volume_id: &str,
        locator: &BackendLocator,
        canonical_locator: &str,
        requested_open_options: &str,
    ) -> Option<Session> {
        let requested = serde_json::from_str::<std::collections::BTreeMap<String, String>>(
            requested_open_options,
        )
        .ok()?;
        if requested.contains_key("seed_from") {
            return None;
        }
        self.sessions.list().into_iter().find(|session| {
            session.volume_id == volume_id
                && session.backend_class == locator.backend_class
                && Self::session_targets_canonical_locator(
                    session,
                    &locator.backend_class,
                    canonical_locator,
                )
                && serde_json::from_str::<std::collections::BTreeMap<String, String>>(
                    &session.open_options,
                )
                .is_ok_and(|stored| stored.contains_key("seed_from"))
        })
    }

    fn canonical_device_policy(policy: &DevicePolicy) -> String {
        serde_json::json!({
            "read_bps": policy.read_bps,
            "write_bps": policy.write_bps,
            "read_iops": policy.read_iops,
            "write_iops": policy.write_iops,
            "burst_allowed": policy.burst_allowed,
            "read_only": policy.read_only,
            "no_exec": policy.no_exec,
            "io_scheduler": policy.io_scheduler,
            "cache_mode": policy.cache_mode,
        })
        .to_string()
    }

    /// The export kind the requested backend will produce for this replay.
    /// The local backend (and class nfs on it) autodetects existing artifact
    /// content; device backends have fixed kind tokens.
    fn expected_replay_export_kind(
        &self,
        locator: &BackendLocator,
        canonical_locator: &str,
    ) -> Result<String, ChvError> {
        match locator.backend_class.as_str() {
            "local" | "local-file" | "localdisk" | "nfs" => Ok(
                chv_hypervisor_api::seed::detect_kind(std::path::Path::new(canonical_locator)),
            ),
            "lvm" | "block" => Ok("lvm".to_string()),
            "ceph" | "rbd" => Ok("rbd".to_string()),
            "iscsi" => Ok("iscsi".to_string()),
            other => Err(ChvError::Conflict {
                resource: "volume open replay".to_string(),
                id: format!("cannot verify replay export kind for backend class '{other}'"),
            }),
        }
    }

    /// Compare a cached session against the full replay identity requested by
    /// a new OpenVolume. Any mismatch is a typed Conflict. Pre-upgrade rows
    /// with all new replay-identity columns empty preserve the historical
    /// empty/absent-attachment_id replay contract, while explicit-id replays
    /// and rows carrying any new identity field are checked strictly. The
    /// only open-option compatibility is an omitted request `seed_from` for a
    /// stored non-empty initial seed source; every other option and any
    /// explicit conflicting/new `seed_from` remains strictly compared.
    #[allow(clippy::too_many_arguments)]
    fn validate_open_replay_identity(
        &self,
        session: &Session,
        volume_id: &str,
        attachment_id: &str,
        locator: &BackendLocator,
        canonical_locator: &str,
        open_options: &str,
        device_policy: &str,
        expected_export_kind: &str,
        expected_export_path: Option<&str>,
        expected_backend_handle: Option<&str>,
    ) -> Result<(), ChvError> {
        let conflict = |reason: String| ChvError::Conflict {
            resource: "volume open replay".to_string(),
            id: format!("volume {volume_id}: {reason}"),
        };
        if session.volume_id != volume_id {
            return Err(conflict(format!(
                "session volume '{}' does not match requested volume",
                session.volume_id
            )));
        }
        // A row migrated from before the O2b replay-identity columns has all
        // three fields empty. Preserve legacy OpenVolume replay only for an
        // empty/absent attachment_id; explicit-id replays still fail closed,
        // and any partially populated row goes through the strict path below.
        let legacy_identity_absent = session.backend_locator.is_empty()
            && session.open_options.is_empty()
            && session.device_policy.is_empty();
        if legacy_identity_absent {
            if !attachment_id.is_empty() {
                return Err(conflict(format!(
                    "pre-upgrade session lacks replay identity and cannot authorize explicit attachment_id '{}'",
                    attachment_id
                )));
            }
            if session.export_path.is_empty() {
                return Err(conflict("session has no carrier export path".to_string()));
            }
            if let Some(expected_backend_handle) = expected_backend_handle {
                if session.backend_handle() != expected_backend_handle {
                    return Err(conflict(format!(
                        "session backend handle '{}' does not match opened handle '{}'",
                        session.backend_handle(),
                        expected_backend_handle
                    )));
                }
            }
            if let Some(expected_export_path) = expected_export_path {
                if session.export_path != expected_export_path {
                    return Err(conflict(format!(
                        "session export path '{}' does not match opened path '{}'",
                        session.export_path, expected_export_path
                    )));
                }
            }
            return Ok(());
        }
        if session.backend_class != locator.backend_class {
            return Err(conflict(format!(
                "session backend class '{}' does not match requested class '{}'",
                session.backend_class, locator.backend_class
            )));
        }
        if session.backend_locator.is_empty() || session.backend_locator != canonical_locator {
            return Err(conflict(format!(
                "session canonical locator '{}' does not match requested '{}'",
                session.backend_locator, canonical_locator
            )));
        }
        let open_options_match = if session.open_options.is_empty() {
            OpenOptionsReplayMatch::Mismatch
        } else {
            Self::open_options_replay_match(&session.open_options, open_options)
        };
        if open_options_match == OpenOptionsReplayMatch::Mismatch {
            return Err(conflict(format!(
                "session open options '{}' do not match requested '{}'",
                session.open_options, open_options
            )));
        }
        if session.device_policy.is_empty() || session.device_policy != device_policy {
            return Err(conflict(format!(
                "session device policy '{}' does not match requested '{}'",
                session.device_policy, device_policy
            )));
        }
        if session.export_kind != expected_export_kind {
            return Err(conflict(format!(
                "session export kind '{}' does not match expected '{}'",
                session.export_kind, expected_export_kind
            )));
        }
        if session.copy_id.is_some() {
            return Err(conflict(
                "session is owned by a volume copy operation".to_string(),
            ));
        }
        if session.export_path.is_empty() {
            return Err(conflict("session has no carrier export path".to_string()));
        }
        if is_local_carrier_class(&session.backend_class) || session.backend_class == "nfs" {
            let export_canonical = canonicalize_or_ancestor(std::path::Path::new(
                &session.export_path,
            ))
            .map_err(|error| {
                conflict(format!(
                    "cannot canonicalize session carrier path '{}': {error}",
                    session.export_path
                ))
            })?;
            if export_canonical.to_string_lossy() != canonical_locator {
                return Err(conflict(format!(
                    "session carrier path '{}' resolves to '{}', not canonical locator '{}'",
                    session.export_path,
                    export_canonical.display(),
                    canonical_locator
                )));
            }
        }
        if open_options_match == OpenOptionsReplayMatch::OmittedSeedFrom {
            if !(is_local_carrier_class(&session.backend_class) || session.backend_class == "nfs") {
                return Err(conflict(format!(
                    "cannot prove carrier existence for omitted seed_from replay on backend class '{}'",
                    session.backend_class
                )));
            }
            if !Self::carrier_file_exists(&session.export_path) {
                return Err(conflict(format!(
                    "session carrier '{}' is missing; omitted seed_from replay requires an existing carrier",
                    session.export_path
                )));
            }
        }
        if session.attachment_handle.is_empty() {
            return Err(conflict(
                "session has an empty attachment handle".to_string(),
            ));
        }
        if attachment_id.is_empty() {
            if !session.backend_handle.is_empty()
                && session.backend_handle != session.attachment_handle
            {
                return Err(conflict(format!(
                    "legacy open replay cannot reuse explicit-id session handle '{}' with backend handle '{}'",
                    session.attachment_handle, session.backend_handle
                )));
            }
        } else if session.attachment_handle != attachment_id {
            return Err(conflict(format!(
                "session attachment handle '{}' does not match explicit attachment_id '{}'",
                session.attachment_handle, attachment_id
            )));
        }
        if let Some(expected_backend_handle) = expected_backend_handle {
            if session.backend_handle() != expected_backend_handle {
                return Err(conflict(format!(
                    "session backend handle '{}' does not match opened handle '{}'",
                    session.backend_handle(),
                    expected_backend_handle
                )));
            }
        }
        if let Some(expected_export_path) = expected_export_path {
            if session.export_path != expected_export_path {
                return Err(conflict(format!(
                    "session export path '{}' does not match opened path '{}'",
                    session.export_path, expected_export_path
                )));
            }
        }
        match session.runtime_status.as_str() {
            "open" => {
                if session
                    .vm_id
                    .as_deref()
                    .is_some_and(|vm_id| !vm_id.is_empty())
                {
                    return Err(conflict(format!(
                        "session is marked open but bound to VM '{}'",
                        session.vm_id.as_deref().unwrap_or_default()
                    )));
                }
            }
            "attached" => {
                if !session
                    .vm_id
                    .as_deref()
                    .is_some_and(|vm_id| !vm_id.is_empty())
                {
                    return Err(conflict(
                        "session is marked attached without a bound VM".to_string(),
                    ));
                }
            }
            other => {
                return Err(conflict(format!(
                    "session attachment state '{other}' is not replayable"
                )));
            }
        }
        Ok(())
    }

    fn check_allowlist(&self, backend_class: &str) -> Result<(), ChvError> {
        if self.backend_allowlist.is_empty() {
            return Ok(());
        }
        if self.backend_allowlist.iter().any(|b| b == backend_class) {
            return Ok(());
        }
        Err(ChvError::BackendUnavailable {
            backend: backend_class.to_string(),
            reason: format!("backend class '{}' not in allowlist", backend_class),
        })
    }

    fn check_migration_dest_allowlist(&self, dest_endpoint: &str) -> Result<(), ChvError> {
        if self.migration_dest_allowlist.is_empty() {
            return Ok(());
        }
        // Extract host from endpoint, e.g. "https://host:50052" -> "host"
        let host = dest_endpoint
            .trim_start_matches("http://")
            .trim_start_matches("https://")
            .split(':')
            .next()
            .unwrap_or(dest_endpoint);
        if self.migration_dest_allowlist.iter().any(|h| h == host) {
            return Ok(());
        }
        Err(ChvError::BackendUnavailable {
            backend: "migration".to_string(),
            reason: format!("migration destination '{}' not in allowlist", dest_endpoint),
        })
    }

    /// Threat model: this check hardens the API boundary against hostile
    /// API callers (control-plane / agent requests), not against hostile
    /// local users with write access to the runtime directories. It
    /// canonicalizes the path and then the backend opens it later, so
    /// there is a check-then-use window in which a local attacker could
    /// swap in a symlink. If that threat model ever changes, the next
    /// layer is an O_NOFOLLOW reopen at the backend level.
    fn check_path_allowlist(&self, locator: &str) -> Result<(), ChvError> {
        if self.path_allowlist.is_empty() {
            return Ok(());
        }

        // (a) Reject `.` and `..` components outright, before any resolution.
        if contains_dot_components(locator) {
            return Err(ChvError::AccessDenied {
                resource: locator.to_string(),
                reason: "locator contains '.' or '..' path components".to_string(),
            });
        }

        // Resolve the effective path exactly the way the local backend will:
        // absolute locators are used verbatim, relative ones are joined onto
        // runtime_dir (see LocalFileBackend::resolve_path).
        let locator_path = std::path::Path::new(locator);
        let effective = if locator_path.is_absolute() {
            locator_path.to_path_buf()
        } else {
            self.runtime_dir.join(locator_path)
        };

        // (b) Canonicalize the resolved path, resolving any symlinks in the
        // middle. If the file does not exist yet, canonicalize the parent and
        // re-append the file name. Any resolution error rejects.
        let canonical = canonicalize_or_ancestor(&effective)?;

        // (c) Verify containment: the canonical path must start with one of
        // the allowlisted prefixes, themselves canonicalized with the same
        // ancestor fallback (the prefix dir may not exist yet). A prefix that
        // cannot be verified never grants access.
        for allowed in &self.path_allowlist {
            let Ok(allowed_canonical) = canonicalize_or_ancestor(allowed) else {
                continue;
            };
            if canonical.starts_with(&allowed_canonical) {
                return Ok(());
            }
        }

        Err(ChvError::AccessDenied {
            resource: locator.to_string(),
            reason: format!(
                "path '{}' (resolved to '{}') not within allowed prefixes: {:?}",
                locator,
                canonical.display(),
                self.path_allowlist
            ),
        })
    }

    fn matches_device_pattern(path: &str, pattern: &str) -> bool {
        // Simple glob matching: only '*' wildcard is supported.
        let parts: Vec<&str> = pattern.split('*').collect();
        if parts.is_empty() {
            return true;
        }
        if !path.starts_with(parts[0]) {
            return false;
        }
        let mut rest = &path[parts[0].len()..];
        for &part in &parts[1..] {
            if part.is_empty() {
                continue;
            }
            match rest.find(part) {
                Some(i) => rest = &rest[i + part.len()..],
                None => return false,
            }
        }
        if !pattern.ends_with('*') && !rest.is_empty() {
            return false;
        }
        true
    }

    fn check_device_allowlist(&self, path: &str) -> Result<(), ChvError> {
        if self.device_allowlist.is_empty() {
            return Ok(());
        }
        for pattern in &self.device_allowlist {
            if Self::matches_device_pattern(path, pattern) {
                return Ok(());
            }
        }
        Err(ChvError::AccessDenied {
            resource: path.to_string(),
            reason: format!(
                "device path '{}' not in device_allowlist: {:?}",
                path, self.device_allowlist
            ),
        })
    }

    /// Snapshot and clone names become path components in backend filenames
    /// (snapshots compose `{volume_id}-{snapshot_name}.img`; clones embed as
    /// the carrier `{clone_id}.img`), so reject any name that is not a
    /// single safe component before it reaches the backend.
    fn validate_snapshot_or_clone_name(name: &str, field: &str) -> Result<(), ChvError> {
        if !chv_common::is_safe_filesystem_id(name) {
            return Err(ChvError::InvalidArgument {
                field: field.to_string(),
                reason: format!("'{name}' is not a safe id (must be a single path component)"),
            });
        }
        Ok(())
    }

    /// #967: resolve the source handle for a snapshot/clone of a detached
    /// standalone volume.
    ///
    /// An attached or stopped-VM volume has a session row and uses its
    /// recorded handle. A standalone volume that was created but never
    /// attached has no session, yet its canonical local carrier is
    /// `{volume_id}.img` under this runtime dir — the same relative locator
    /// the create/attach/destroy paths use. Only that EXISTING regular file
    /// is eligible: nothing is guessed, and a shared-storage volume (whose
    /// absolute locator is not recorded without a session) keeps the prior
    /// `NotFound` behavior.
    ///
    /// Gates (review round 1): only a backend whose carriers are local files
    /// answers `serves_detached_local_carrier`; the candidate goes through the
    /// same `path_allowlist` policy as the open path; and a symlink is refused
    /// (`symlink_metadata`, not `metadata`) so this fallback cannot copy a
    /// target outside the allowlisted runtime dir.
    ///
    /// The executor already holds the volume's single-writer lock for the
    /// operation, so there is no competing writer to fence here.
    async fn detached_local_volume_handle(&self, volume_id: &str) -> Option<String> {
        if !self.backend.serves_detached_local_carrier() {
            return None;
        }
        // #1003: one carrier-serving backend can cover several classes (the
        // local file backend serves `local`, its `local-file`/`localdisk`
        // aliases, and `nfs`). A recorded non-local class must never resolve
        // to the runtime-dir carrier — an `nfs` volume's artifact lives on its
        // export, and guessing a local file with the same id would act on the
        // wrong object.
        if self
            .backend
            .volume_class_hint(volume_id)
            .await
            .is_some_and(|class| !is_local_carrier_class(&class))
        {
            return None;
        }
        Self::validate_snapshot_or_clone_name(volume_id, "volume_id").ok()?;
        let locator = format!("{volume_id}.img");
        let candidate = self.runtime_dir.join(&locator);
        // Pass the relative locator, not the joined path: `check_path_allowlist`
        // performs the runtime_dir join itself for relative locators.
        self.check_path_allowlist(&locator).ok()?;
        match tokio::fs::symlink_metadata(&candidate).await {
            Ok(meta) if meta.file_type().is_file() => Some(format!("local-{volume_id}-{locator}")),
            _ => None,
        }
    }

    /// #1003: the honest refusal for a snapshot-family verb whose volume has
    /// no live session and no detached local carrier.
    ///
    /// Two different causes share the "no session" starting point and must
    /// not share an answer:
    ///
    /// - the selected backend does not serve a detached local carrier (a
    ///   network/device class): the volume cannot be reached without an
    ///   attachment, so the refusal is the typed capability code naming the
    ///   backend — never `NotFound` for an internal session that will never
    ///   exist;
    /// - the backend does serve one, but the recorded class is not `local`
    ///   (the local file backend also serves `nfs`): the same typed refusal,
    ///   naming the class, because the runtime-dir carrier cannot represent
    ///   that volume;
    /// - the backend does serve one and the class is `local` or unknown, but
    ///   the canonical carrier is absent (or is not a regular allowlisted
    ///   file): that is a real miss, so `NotFound` stays and names the
    ///   volume's artifact instead of the session. The
    ///   `detached_local_volume_handle` gates have already run, so this branch
    ///   cannot leak a path outside the allowlist.
    async fn sessionless_snapshot_refusal(&self, volume_id: &str, verb: &str) -> ChvError {
        if !self.backend.serves_detached_local_carrier() {
            let backend = self.backend.backend_id();
            return ChvError::SnapshotUnsupportedBackend {
                volume_id: volume_id.to_string(),
                backend: backend.to_string(),
                reason: format!(
                    "{verb} requires a live stord session and the {backend} backend does not \
                     serve a detached local carrier; attach the volume to a VM first"
                ),
            };
        }
        if let Some(class) = self
            .backend
            .volume_class_hint(volume_id)
            .await
            .filter(|class| !class.is_empty() && !is_local_carrier_class(class))
        {
            return ChvError::SnapshotUnsupportedBackend {
                volume_id: volume_id.to_string(),
                backend: class.clone(),
                reason: format!(
                    "{verb} requires a live stord session for the {class} class; this backend \
                     cannot serve a detached {class} carrier under the stord runtime dir; \
                     attach the volume to a VM first"
                ),
            };
        }
        ChvError::NotFound {
            resource: "volume".to_string(),
            id: format!("{volume_id}.img"),
        }
    }

    /// Row 16 / B3 Core-managed operation-scoped resize body (caller holds
    /// the per-volume mutation gate). Qualified for detached local raw data
    /// volumes and local raw data volumes attached to a VM proven Stopped in
    /// durable desired+observed state, growth-only, with durable operation
    /// claim replay. Never opens a session, hot-plugs, or calls
    /// `vm.resize-disk`; any open session still refuses the request.
    async fn resize_volume_core_locked(
        &self,
        req: &proto::ResizeVolumeRequest,
    ) -> Result<Response<proto::Result>, Status> {
        if !chv_common::is_safe_filesystem_id(&req.volume_id) {
            return Ok(Response::new(
                ChvError::InvalidArgument {
                    field: "volume_id".to_string(),
                    reason: format!(
                        "'{}' is not a safe id (must be a single path component)",
                        req.volume_id
                    ),
                }
                .to_proto_result(),
            ));
        }
        let operation_id = match req
            .meta
            .as_ref()
            .map(|meta| meta.operation_id.trim())
            .filter(|id| !id.is_empty())
        {
            Some(id) => id.to_string(),
            None => {
                return Ok(Response::new(
                    ChvError::InvalidArgument {
                        field: "meta.operation_id".to_string(),
                        reason: "Core volume resize requires a non-empty operation_id for durable idempotency"
                            .to_string(),
                    }
                    .to_proto_result(),
                ));
            }
        };
        if let Err(error) = Self::validate_core_resize_provenance(req) {
            return Ok(Response::new(error.to_proto_result()));
        }
        let locator = match Self::map_backend_locator(req.backend.clone()) {
            Ok(locator) => locator,
            Err(error) => return Ok(Response::new(error.to_proto_result())),
        };
        if let Err(error) = self.check_allowlist(&locator.backend_class) {
            return Ok(Response::new(error.to_proto_result()));
        }
        if let Err(error) = Self::validate_core_resize_locator(
            &req.volume_id,
            &locator,
            req.expected_old_size_bytes,
            req.new_size_bytes,
        ) {
            return Ok(Response::new(error.to_proto_result()));
        }
        if let Err(error) = self.check_path_allowlist(&locator.locator) {
            return Ok(Response::new(error.to_proto_result()));
        }
        if !self.backend.supports_locator_resize("local") {
            let error = ChvError::Unimplemented {
                reason: format!(
                    "backend {} cannot resize local volumes at a detached locator",
                    self.backend.backend_id()
                ),
            };
            return Ok(Response::new(error.to_proto_result()));
        }
        let store = self.store.as_ref().ok_or_else(|| {
            Status::failed_precondition(
                "Core volume resize requires durable stord operation storage",
            )
        })?;
        let attached_vm_id = if req.attached_vm_id.is_empty() {
            None
        } else {
            Some(req.attached_vm_id.as_str())
        };
        let attachment_id = if req.online {
            Some(req.attachment_id.as_str())
        } else {
            None
        };
        let parameter_digest = Self::resize_volume_parameter_digest(
            &req.volume_id,
            attached_vm_id,
            &locator,
            req.expected_old_size_bytes,
            req.new_size_bytes,
            req.online,
            attachment_id,
        );

        let prior = match store
            .probe_volume_mutation(
                &operation_id,
                &req.volume_id,
                crate::store::VOLUME_MUTATION_RESIZE,
                &parameter_digest,
            )
            .await
        {
            Ok(claim) => claim,
            Err(error) => return Ok(Response::new(error.to_proto_result())),
        };
        let mut pending_size = None;
        if let Some(claim) = prior {
            if claim.state == crate::store::VolumeMutationBegin::Committed {
                if req.online {
                    if let Err(error) = self.validate_online_resize_session(req, &locator) {
                        return Ok(Response::new(error.to_proto_result()));
                    }
                    let stat = match self.backend.stat_artifact(&req.volume_id, &locator).await {
                        Ok(stat) => stat,
                        Err(error) => return Ok(Response::new(error.to_proto_result())),
                    };
                    if !stat.exists
                        || stat.part_in_flight
                        || stat.size_bytes != claim.requested_size_bytes
                    {
                        let error = ChvError::Conflict {
                            resource: "volume resize operation".to_string(),
                            id: format!(
                                "{operation_id} is committed and the carrier for {} does not prove the exact resized size {} (exists={}, part_in_flight={}, size={})",
                                req.volume_id,
                                claim.requested_size_bytes,
                                stat.exists,
                                stat.part_in_flight,
                                stat.size_bytes
                            ),
                        };
                        return Ok(Response::new(error.to_proto_result()));
                    }
                }
                return Ok(Response::new(Self::ok_result()));
            }
            pending_size = Some(claim.requested_size_bytes);
        }

        match store
            .has_other_pending_volume_mutation(
                &operation_id,
                &req.volume_id,
                crate::store::VOLUME_MUTATION_RESIZE,
            )
            .await
        {
            Ok(false) => {}
            Ok(true) => {
                let error = ChvError::Conflict {
                    resource: "volume resize operation".to_string(),
                    id: format!(
                        "volume {} has another pending resize claim; inspect/resolve it before retrying",
                        req.volume_id
                    ),
                };
                return Ok(Response::new(error.to_proto_result()));
            }
            Err(error) => return Ok(Response::new(error.to_proto_result())),
        }

        if req.online {
            if let Err(error) = self.validate_online_resize_session(req, &locator) {
                return Ok(Response::new(error.to_proto_result()));
            }
        } else if let Err(error) = self.ensure_no_session_for_core_resize(&req.volume_id) {
            return Ok(Response::new(error.to_proto_result()));
        }

        if pending_size.is_none() {
            let stat = match self.backend.stat_artifact(&req.volume_id, &locator).await {
                Ok(stat) => stat,
                Err(error) => return Ok(Response::new(error.to_proto_result())),
            };
            if !stat.exists {
                let error = ChvError::NotFound {
                    resource: "volume carrier".to_string(),
                    id: format!("{}.img", req.volume_id),
                };
                return Ok(Response::new(error.to_proto_result()));
            }
            if stat.part_in_flight {
                let error = ChvError::Conflict {
                    resource: "volume carrier".to_string(),
                    id: format!("{}.img has an in-flight publish temp", req.volume_id),
                };
                return Ok(Response::new(error.to_proto_result()));
            }
            if stat.size_bytes != req.expected_old_size_bytes {
                let error = ChvError::Conflict {
                    resource: "volume resize operation".to_string(),
                    id: format!(
                        "carrier for {} has size {}, expected old size {}",
                        req.volume_id, stat.size_bytes, req.expected_old_size_bytes
                    ),
                };
                return Ok(Response::new(error.to_proto_result()));
            }
            match store
                .begin_volume_mutation(
                    &operation_id,
                    &req.volume_id,
                    crate::store::VOLUME_MUTATION_RESIZE,
                    &parameter_digest,
                    req.new_size_bytes,
                )
                .await
            {
                Ok(crate::store::VolumeMutationBegin::Started) => {}
                Ok(crate::store::VolumeMutationBegin::Committed) => {
                    return Ok(Response::new(Self::ok_result()));
                }
                Ok(crate::store::VolumeMutationBegin::Pending) => {
                    pending_size = Some(req.new_size_bytes);
                }
                Err(error) => return Ok(Response::new(error.to_proto_result())),
            }
        }

        if let Some(expected_new_size) = pending_size {
            // Pending crash recovery: the side effect is only provable when
            // the carrier is present, no publish temp exists, and its size is
            // exactly the requested new size. Anything else (including the
            // unchanged old size, i.e. crash before mutation) is ambiguous and
            // fails closed rather than mutating twice.
            if req.online {
                if let Err(error) = self.validate_online_resize_session(req, &locator) {
                    return Ok(Response::new(error.to_proto_result()));
                }
            } else if let Err(error) = self.ensure_no_session_for_core_resize(&req.volume_id) {
                return Ok(Response::new(error.to_proto_result()));
            }
            let stat = match self.backend.stat_artifact(&req.volume_id, &locator).await {
                Ok(stat) => stat,
                Err(error) => return Ok(Response::new(error.to_proto_result())),
            };
            if !stat.exists || stat.part_in_flight || stat.size_bytes != expected_new_size {
                let error = ChvError::Conflict {
                    resource: "volume resize operation".to_string(),
                    id: format!(
                        "{operation_id} is pending and the carrier for {} does not prove the exact resized size {expected_new_size} (exists={}, part_in_flight={}, size={})",
                        req.volume_id, stat.exists, stat.part_in_flight, stat.size_bytes
                    ),
                };
                return Ok(Response::new(error.to_proto_result()));
            }
            if let Err(error) = store.commit_volume_mutation(&operation_id).await {
                if req.online {
                    return Ok(Response::new(
                        Self::online_resize_commit_outcome_unknown(&operation_id, error)
                            .to_proto_result(),
                    ));
                }
                return Ok(Response::new(error.to_proto_result()));
            }
            return Ok(Response::new(Self::ok_result()));
        }

        if let Err(error) = self
            .backend
            .resize_at_locator(
                &req.volume_id,
                &locator,
                req.expected_old_size_bytes,
                req.new_size_bytes,
            )
            .await
        {
            // Reported backend failure: release the pending claim so a
            // replay/retry cannot later observe an unrelated size and promote
            // this failed operation to committed success.
            if let Err(abort_error) = store.abort_volume_mutation(&operation_id).await {
                tracing::warn!(
                    operation_id = %operation_id,
                    error = %abort_error,
                    "failed to release resize claim after backend failure"
                );
            }
            return Ok(Response::new(error.to_proto_result()));
        }
        if let Err(error) = store.commit_volume_mutation(&operation_id).await {
            // The carrier is already resized and the pending claim remains;
            // replay probes the exact new size and finalizes instead of
            // resizing twice.
            if req.online {
                return Ok(Response::new(
                    Self::online_resize_commit_outcome_unknown(&operation_id, error)
                        .to_proto_result(),
                ));
            }
            return Ok(Response::new(error.to_proto_result()));
        }
        Ok(Response::new(Self::ok_result()))
    }

    /// ADR-053 O2a: an online resize's carrier was already grown (or proven at
    /// the exact new size during pending recovery) but recording the committed
    /// claim failed. The pending claim stays in place; return an ambiguous
    /// outcome so the agent retains InspectRequired and never terminalizes the
    /// operation or blindly re-issues a destructive action. Offline callers
    /// keep the raw error unchanged.
    fn online_resize_commit_outcome_unknown(operation_id: &str, error: ChvError) -> ChvError {
        ChvError::OutcomeUnknown {
            operation: format!("resize volume operation {operation_id}"),
            reason: format!(
                "storage carrier resize was applied but recording the committed mutation claim failed; inspect/retry the same operation: {error}"
            ),
        }
    }

    fn validate_core_resize_provenance(req: &proto::ResizeVolumeRequest) -> Result<(), ChvError> {
        if req.expected_generation == 0 {
            return Err(ChvError::InvalidArgument {
                field: "expected_generation".to_string(),
                reason: "core-managed volume resize requires a positive expected_generation"
                    .to_string(),
            });
        }
        if !chv_common::is_safe_filesystem_id(&req.owner_id) {
            return Err(ChvError::InvalidArgument {
                field: "owner_id".to_string(),
                reason: format!("'{}' is not a safe owner id", req.owner_id),
            });
        }
        if req.volume_kind != "data" {
            return Err(ChvError::InvalidArgument {
                field: "volume_kind".to_string(),
                reason: format!(
                    "volume_kind must be 'data' for core-managed resize, got '{}'",
                    req.volume_kind
                ),
            });
        }
        if !req.attached_vm_id.is_empty() && !chv_common::is_safe_id(&req.attached_vm_id) {
            return Err(ChvError::InvalidArgument {
                field: "attached_vm_id".to_string(),
                reason: format!("'{}' is not a safe attached VM id", req.attached_vm_id),
            });
        }
        if req.online {
            if req.attached_vm_id.is_empty() {
                return Err(ChvError::InvalidArgument {
                    field: "attached_vm_id".to_string(),
                    reason: "online resize requires a non-empty safe attached_vm_id".to_string(),
                });
            }
            if req.attachment_id.is_empty() || !chv_common::is_safe_id(&req.attachment_id) {
                return Err(ChvError::InvalidArgument {
                    field: "attachment_id".to_string(),
                    reason: format!(
                        "'{}' is not a non-empty safe attachment id",
                        req.attachment_id
                    ),
                });
            }
        } else if !req.attachment_id.is_empty() {
            return Err(ChvError::InvalidArgument {
                field: "attachment_id".to_string(),
                reason: "attachment_id is only valid with explicit online=true resize intent"
                    .to_string(),
            });
        }
        if !req.image_type.is_empty() {
            let image_type =
                chv_hypervisor_api::resources::normalize_declared_image_type(req.image_type.trim())
                    .map_err(|reason| ChvError::InvalidArgument {
                        field: "image_type".to_string(),
                        reason,
                    })?;
            if image_type != "raw" {
                return Err(ChvError::InvalidArgument {
                    field: "image_type".to_string(),
                    reason: "core-managed local resize only qualifies raw artifacts".to_string(),
                });
            }
        }
        Ok(())
    }

    /// ADR-053 O2a: an online resize requires exactly one active ordinary
    /// session bound to `(volume_id, attachment_handle = attachment_id)` and
    /// `vm_id == attached_vm_id`, serving the canonical local raw carrier.
    /// The matching session is kept open by the resize; any extra/unbound/
    /// copy/wrong-path/wrong-class/ambiguous session fails closed.
    fn validate_online_resize_session(
        &self,
        req: &proto::ResizeVolumeRequest,
        locator: &BackendLocator,
    ) -> Result<(), ChvError> {
        let sessions: Vec<_> = self
            .sessions
            .list()
            .into_iter()
            .filter(|session| session.volume_id == req.volume_id)
            .collect();
        if sessions.len() != 1 {
            return Err(ChvError::Conflict {
                resource: "volume resize operation".to_string(),
                id: format!(
                    "online resize for {} requires exactly one active session, found {}",
                    req.volume_id,
                    sessions.len()
                ),
            });
        }
        let session = &sessions[0];
        if session.attachment_handle != req.attachment_id {
            return Err(ChvError::Conflict {
                resource: "volume resize operation".to_string(),
                id: format!(
                    "online resize attachment_id '{}' does not match active session handle '{}'",
                    req.attachment_id, session.attachment_handle
                ),
            });
        }
        if session.vm_id.as_deref() != Some(req.attached_vm_id.as_str()) {
            return Err(ChvError::Conflict {
                resource: "volume resize operation".to_string(),
                id: format!(
                    "online resize attached_vm_id '{}' does not match active session owner '{}'",
                    req.attached_vm_id,
                    session.vm_id.as_deref().unwrap_or("<unbound>")
                ),
            });
        }
        if session.export_kind != "raw" {
            return Err(ChvError::Conflict {
                resource: "volume resize operation".to_string(),
                id: format!(
                    "online resize requires an ordinary raw disk session, got export kind '{}'",
                    session.export_kind
                ),
            });
        }
        if session.backend_class != locator.backend_class || session.backend_class != "local" {
            return Err(ChvError::Conflict {
                resource: "volume resize operation".to_string(),
                id: format!(
                    "online resize session backend class '{}' does not match local resize class '{}'",
                    session.backend_class, locator.backend_class
                ),
            });
        }
        let expected_path = self.create_volume_export_path(&locator.locator);
        if session.export_path != expected_path {
            return Err(ChvError::Conflict {
                resource: "volume resize operation".to_string(),
                id: format!(
                    "online resize session export path '{}' is not canonical carrier path '{}'",
                    session.export_path, expected_path
                ),
            });
        }
        if !matches!(session.runtime_status.as_str(), "open" | "attached") {
            return Err(ChvError::Conflict {
                resource: "volume resize operation".to_string(),
                id: format!(
                    "online resize requires an active session, found status '{}'",
                    session.runtime_status
                ),
            });
        }
        if session.copy_id.is_some() {
            return Err(ChvError::Conflict {
                resource: "volume resize operation".to_string(),
                id: "online resize refuses an owning copy session".to_string(),
            });
        }
        Ok(())
    }

    fn ensure_no_session_for_core_resize(&self, volume_id: &str) -> Result<(), ChvError> {
        if self
            .sessions
            .list()
            .iter()
            .any(|session| session.volume_id == volume_id)
        {
            return Err(ChvError::VolumeInUse {
                volume_id: volume_id.to_string(),
                reason: "an open stord session exists; core-managed resize requires a session-free volume (no active handle)"
                    .to_string(),
            });
        }
        Ok(())
    }
}

/// E07.3: acquire the export witness for an `nfs` open before the backend can
/// open or create anything.
///
/// The CP `volume_lease` row is the arbiter (D-CL1); this witness only detects
/// that this host is running with a stale view of authority and leaves
/// forensic evidence. Non-`nfs` classes ignore the grant fields entirely, so
/// an old caller with no grant keeps its exact behavior.
async fn acquire_export_witness(
    locator: &BackendLocator,
    request: &proto::OpenVolumeRequest,
) -> Result<(), ChvError> {
    // E09: a standby open is an `nfs`-only, grant-less open that verifies the
    // source's live witness and leaves it untouched. Refuse it everywhere else
    // so the flag can never become a way around the write-lease gate.
    if request.standby {
        if locator.backend_class != "nfs" {
            return Err(ChvError::InvalidArgument {
                field: "standby".to_string(),
                reason: format!(
                    "NFS_LEASE_INVALID: standby is only valid for class nfs, got '{}'",
                    locator.backend_class
                ),
            });
        }
        if request.lease.as_ref().is_some_and(|grant| {
            grant.lease_epoch > 0 || !grant.lease_holder_node_id.trim().is_empty()
        }) {
            // Presenting `E+1` here would look like the next epoch to the
            // witness and fence the still-live source.
            return Err(ChvError::InvalidArgument {
                field: "standby".to_string(),
                reason: format!(
                    "NFS_LEASE_INVALID: standby open of volume {} must not present a lease \
                     grant; a standby create carries no epoch",
                    request.volume_id
                ),
            });
        }
        let witness = LeaseWitness::resolve(locator)?;
        witness.verify_standby(&request.volume_id).await?;
        return Ok(());
    }
    if locator.backend_class != "nfs" {
        return Ok(());
    }
    let grant = match request.lease.as_ref() {
        Some(grant) if grant.lease_epoch > 0 && !grant.lease_holder_node_id.trim().is_empty() => {
            grant
        }
        // No epoch/holder = no grant presented. There is nothing to compare
        // against and inventing epoch 1 would manufacture authority.
        _ => return Err(lease_witness::missing_grant(&request.volume_id)),
    };
    if grant.lease_operation_id.trim().is_empty() {
        return Err(ChvError::InvalidArgument {
            field: "lease.lease_operation_id".to_string(),
            reason: "NFS_LEASE_INVALID: class nfs open requires a non-empty lease operation id"
                .to_string(),
        });
    }

    let witness = LeaseWitness::resolve(locator)?;
    witness
        .acquire(
            &LeaseGrant {
                volume_id: request.volume_id.clone(),
                holder_node_id: grant.lease_holder_node_id.clone(),
                operation_id: grant.lease_operation_id.clone(),
                epoch: grant.lease_epoch,
                expires_unix_ms: grant.lease_expires_unix_ms,
            },
            chv_common::now_unix_ms(),
        )
        .await?;
    Ok(())
}

#[tonic::async_trait]
impl<B: StorageBackend> proto::storage_service_server::StorageService for StorageServiceImpl<B> {
    async fn open_volume(
        &self,
        request: Request<proto::OpenVolumeRequest>,
    ) -> Result<Response<proto::OpenVolumeResponse>, Status> {
        self.metrics.increment_counter("stord_open_volume_total");
        let mut req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));
        // Serialize session creation/removal/retargeting with Core-managed
        // destructive snapshot deletion's detached check-and-delete window
        // and operation-scoped create/provision for this volume only.
        let _mutation_guard = self.sessions.mutation_guard(&req.volume_id).await;

        if req.volume_id.is_empty() {
            return Ok(Response::new(proto::OpenVolumeResponse {
                result: Some(
                    ChvError::InvalidArgument {
                        field: "volume_id".to_string(),
                        reason: "volume_id must not be empty".to_string(),
                    }
                    .to_proto_result(),
                ),
                volume_id: req.volume_id,
                attachment_handle: String::new(),
                export_kind: String::new(),
                export_path: String::new(),
            }));
        }

        // ADR-053 O2b: an explicit attachment id (used by online disk attach)
        // must be a safe, non-empty id. Empty preserves the historical
        // backend-derived handle path byte-for-byte.
        if !req.attachment_id.is_empty() && !chv_common::is_safe_id(&req.attachment_id) {
            return Ok(Response::new(proto::OpenVolumeResponse {
                result: Some(
                    ChvError::InvalidArgument {
                        field: "attachment_id".to_string(),
                        reason: format!("'{}' is not a safe attachment id", req.attachment_id),
                    }
                    .to_proto_result(),
                ),
                volume_id: req.volume_id,
                attachment_handle: String::new(),
                export_kind: String::new(),
                export_path: String::new(),
            }));
        }

        // D-E08-6: the copy session stays live from admission through the
        // control plane's rename, so a racing attach/OpenVolume must fail
        // closed in the window between "temp verified" and "locator
        // switched". Refusing here (rather than returning the copy handle as
        // an idempotent open) prevents a guest from being pointed at a file
        // the CP is still committing. Check every session for the volume,
        // not just the first arbitrary entry, because a stale ordinary
        // session and a live copy session can coexist only transiently.
        if self.sessions.list().iter().any(|session| {
            session.volume_id == req.volume_id && session.export_kind == "volume-copy"
        }) {
            return Ok(Response::new(proto::OpenVolumeResponse {
                result: Some(
                    ChvError::Conflict {
                        resource: format!(
                            "{}: volume copy in progress",
                            volume_copy::IN_PROGRESS_CODE
                        ),
                        id: req.volume_id.clone(),
                    }
                    .to_proto_result(),
                ),
                volume_id: req.volume_id,
                attachment_handle: String::new(),
                export_kind: String::new(),
                export_path: String::new(),
            }));
        }

        let locator = match Self::map_backend_locator(req.backend.take()) {
            Ok(l) => l,
            Err(e) => {
                return Ok(Response::new(proto::OpenVolumeResponse {
                    result: Some(e.to_proto_result()),
                    volume_id: req.volume_id,
                    attachment_handle: String::new(),
                    export_kind: String::new(),
                    export_path: String::new(),
                }));
            }
        };

        if let Err(e) = self.check_allowlist(&locator.backend_class) {
            return Ok(Response::new(proto::OpenVolumeResponse {
                result: Some(e.to_proto_result()),
                volume_id: req.volume_id,
                attachment_handle: String::new(),
                export_kind: String::new(),
                export_path: String::new(),
            }));
        }

        // The path allowlist only makes sense for the local/filesystem
        // backend: lvm/ceph/iscsi locators are volume/device identifiers,
        // not filesystem paths, and treating them as paths would either
        // fail the check or wrongly resolve against runtime_dir.
        if matches!(
            locator.backend_class.as_str(),
            "local" | "local-file" | "localdisk"
        ) {
            if let Err(e) = self.check_path_allowlist(&locator.locator) {
                return Ok(Response::new(proto::OpenVolumeResponse {
                    result: Some(e.to_proto_result()),
                    volume_id: req.volume_id,
                    attachment_handle: String::new(),
                    export_kind: String::new(),
                    export_path: String::new(),
                }));
            }
        }

        if locator.backend_class == "lvm" || locator.backend_class == "block" {
            if let Err(e) = self.check_device_allowlist(&locator.locator) {
                return Ok(Response::new(proto::OpenVolumeResponse {
                    result: Some(e.to_proto_result()),
                    volume_id: req.volume_id,
                    attachment_handle: String::new(),
                    export_kind: String::new(),
                    export_path: String::new(),
                }));
            }
        }

        // E07.3: for class `nfs`, write/compare the export witness *before*
        // the backend opens or creates anything. The CP row is still the
        // arbiter; a higher witness epoch means this host's view is stale, so
        // the open is refused (NFS_LEASE_FENCED), never treated as free.
        if let Err(e) = acquire_export_witness(&locator, &req).await {
            return Ok(Response::new(proto::OpenVolumeResponse {
                result: Some(e.to_proto_result()),
                volume_id: req.volume_id,
                attachment_handle: String::new(),
                export_kind: String::new(),
                export_path: String::new(),
            }));
        }

        let policy = Self::map_device_policy(req.policy);
        let canonical_locator = match self.canonical_replay_locator(&locator) {
            Ok(locator) => locator,
            Err(e) => {
                return Ok(Response::new(proto::OpenVolumeResponse {
                    result: Some(e.to_proto_result()),
                    volume_id: req.volume_id,
                    attachment_handle: String::new(),
                    export_kind: String::new(),
                    export_path: String::new(),
                }));
            }
        };
        let open_options_identity = Self::canonical_open_options(&locator.options);
        let device_policy_identity = Self::canonical_device_policy(&policy);

        // Idempotency: if already open with same volume+path, return existing.
        // Every replay shortcut must prove the complete stored identity matches
        // the request or fail closed with Conflict (never return a different
        // open as if it were this request).
        // NFS lease-bearing opens must always reach the backend so a changed
        // witness epoch/owner is honored; they rely on the post-open lookup,
        // which validates the same full identity after backend.open.
        let lease_bearing_nfs = locator.backend_class == "nfs" && !req.standby;
        let precompute_path =
            if !lease_bearing_nfs && std::path::Path::new(&locator.locator).is_absolute() {
                locator.locator.clone()
            } else {
                // Relative locators skip the path shortcut and use the post-open
                // handle lookup, which validates the same identity fields below.
                String::new()
            };
        if !precompute_path.is_empty() {
            if let Some(s) = self
                .sessions
                .find_by_volume_and_path(&req.volume_id, &precompute_path)
            {
                let explicit_handle_matches =
                    req.attachment_id.is_empty() || req.attachment_id == s.attachment_handle;
                if explicit_handle_matches && !s.export_path.is_empty() {
                    let expected_export_kind =
                        match self.expected_replay_export_kind(&locator, &canonical_locator) {
                            Ok(kind) => kind,
                            Err(e) => {
                                return Ok(Response::new(proto::OpenVolumeResponse {
                                    result: Some(e.to_proto_result()),
                                    volume_id: req.volume_id,
                                    attachment_handle: String::new(),
                                    export_kind: String::new(),
                                    export_path: String::new(),
                                }));
                            }
                        };
                    if let Err(e) = self.validate_open_replay_identity(
                        &s,
                        &req.volume_id,
                        &req.attachment_id,
                        &locator,
                        &canonical_locator,
                        &open_options_identity,
                        &device_policy_identity,
                        &expected_export_kind,
                        None,
                        None,
                    ) {
                        return Ok(Response::new(proto::OpenVolumeResponse {
                            result: Some(e.to_proto_result()),
                            volume_id: req.volume_id,
                            attachment_handle: String::new(),
                            export_kind: String::new(),
                            export_path: String::new(),
                        }));
                    }
                    // #946: this shortcut returns before `backend.open`, so
                    // repopulate the class registry here too.
                    self.note_hydrated_volume_class(&s.volume_id, &s.backend_class)
                        .await;
                    return Ok(Response::new(proto::OpenVolumeResponse {
                        result: Some(Self::ok_result()),
                        volume_id: s.volume_id,
                        attachment_handle: s.attachment_handle,
                        export_kind: s.export_kind,
                        export_path: s.export_path,
                    }));
                }
            }
        }

        if !req.attachment_id.is_empty() {
            if let Some(existing) = self.sessions.get(&req.volume_id, &req.attachment_id) {
                if !existing.export_path.is_empty() {
                    let expected_export_kind =
                        match self.expected_replay_export_kind(&locator, &canonical_locator) {
                            Ok(kind) => kind,
                            Err(e) => {
                                return Ok(Response::new(proto::OpenVolumeResponse {
                                    result: Some(e.to_proto_result()),
                                    volume_id: req.volume_id,
                                    attachment_handle: String::new(),
                                    export_kind: String::new(),
                                    export_path: String::new(),
                                }));
                            }
                        };
                    if let Err(e) = self.validate_open_replay_identity(
                        &existing,
                        &req.volume_id,
                        &req.attachment_id,
                        &locator,
                        &canonical_locator,
                        &open_options_identity,
                        &device_policy_identity,
                        &expected_export_kind,
                        None,
                        None,
                    ) {
                        return Ok(Response::new(proto::OpenVolumeResponse {
                            result: Some(e.to_proto_result()),
                            volume_id: req.volume_id,
                            attachment_handle: String::new(),
                            export_kind: String::new(),
                            export_path: String::new(),
                        }));
                    }
                    self.note_hydrated_volume_class(&existing.volume_id, &existing.backend_class)
                        .await;
                    return Ok(Response::new(proto::OpenVolumeResponse {
                        result: Some(Self::ok_result()),
                        volume_id: existing.volume_id,
                        attachment_handle: existing.attachment_handle,
                        export_kind: existing.export_kind,
                        export_path: existing.export_path,
                    }));
                }
            }
            if self
                .sessions
                .list()
                .iter()
                .any(|session| session.volume_id == req.volume_id)
            {
                return Ok(Response::new(proto::OpenVolumeResponse {
                    result: Some(
                        ChvError::Conflict {
                            resource: "volume open".to_string(),
                            id: format!(
                                "volume {} already has an active session; explicit attachment_id '{}' requires a detached volume",
                                req.volume_id, req.attachment_id
                            ),
                        }
                        .to_proto_result(),
                    ),
                    volume_id: req.volume_id,
                    attachment_handle: String::new(),
                    export_kind: String::new(),
                    export_path: String::new(),
                }));
            }
        }

        let relaxed_seed_replay = self.omitted_seed_from_replay_session(
            &req.volume_id,
            &locator,
            &canonical_locator,
            &open_options_identity,
        );
        let mut backend_locator = locator.clone();
        if let Some(session) = &relaxed_seed_replay {
            if !Self::carrier_file_exists(&session.export_path) {
                let e = ChvError::Conflict {
                    resource: "volume open replay".to_string(),
                    id: format!(
                        "volume {}: session carrier '{}' is missing; omitted seed_from replay requires an existing carrier",
                        req.volume_id, session.export_path
                    ),
                };
                return Ok(Response::new(proto::OpenVolumeResponse {
                    result: Some(e.to_proto_result()),
                    volume_id: req.volume_id,
                    attachment_handle: String::new(),
                    export_kind: String::new(),
                    export_path: String::new(),
                }));
            }
            if is_local_carrier_class(&locator.backend_class) || locator.backend_class == "nfs" {
                // The carrier was proven to exist above. Keep a vanished
                // carrier race from falling into LocalFileBackend's sparse
                // create-on-open path; NotFound is translated to Conflict.
                backend_locator
                    .options
                    .insert("create_if_missing".to_string(), "false".to_string());
            }
        }
        let export = match self
            .backend
            .open(&req.volume_id, &backend_locator, &policy)
            .await
        {
            Ok(e) => e,
            Err(e) => {
                let e = if relaxed_seed_replay.is_some() && matches!(&e, ChvError::NotFound { .. })
                {
                    ChvError::Conflict {
                        resource: "volume open replay".to_string(),
                        id: format!(
                            "volume {}: session carrier '{}' is missing; omitted seed_from replay requires an existing carrier",
                            req.volume_id,
                            relaxed_seed_replay
                                .as_ref()
                                .map(|session| session.export_path.as_str())
                                .unwrap_or("<unknown>")
                        ),
                    }
                } else {
                    e
                };
                return Ok(Response::new(proto::OpenVolumeResponse {
                    result: Some(e.to_proto_result()),
                    volume_id: req.volume_id,
                    attachment_handle: String::new(),
                    export_kind: String::new(),
                    export_path: String::new(),
                }));
            }
        };

        // Post-open idempotency: same effective handle may already exist.
        let (session_attachment_handle, session_backend_handle) =
            if !req.attachment_id.is_empty() && req.attachment_id != export.attachment_handle {
                (req.attachment_id.clone(), export.attachment_handle.clone())
            } else {
                (export.attachment_handle.clone(), String::new())
            };
        if let Some(s) = self
            .sessions
            .get(&req.volume_id, &session_attachment_handle)
        {
            if !s.export_path.is_empty() {
                if let Err(e) = self.validate_open_replay_identity(
                    &s,
                    &req.volume_id,
                    &req.attachment_id,
                    &locator,
                    &canonical_locator,
                    &open_options_identity,
                    &device_policy_identity,
                    &export.export_kind,
                    Some(&export.export_path),
                    Some(&export.attachment_handle),
                ) {
                    return Ok(Response::new(proto::OpenVolumeResponse {
                        result: Some(e.to_proto_result()),
                        volume_id: req.volume_id,
                        attachment_handle: String::new(),
                        export_kind: String::new(),
                        export_path: String::new(),
                    }));
                }
                self.note_hydrated_volume_class(&s.volume_id, &s.backend_class)
                    .await;
                return Ok(Response::new(proto::OpenVolumeResponse {
                    result: Some(Self::ok_result()),
                    volume_id: s.volume_id,
                    attachment_handle: s.attachment_handle,
                    export_kind: s.export_kind,
                    export_path: s.export_path,
                }));
            }
        }

        // Enable dirty tracking for the freshly opened volume so that disk
        // migration dirty-sync rounds can always snapshot a bitmap (empty
        // when nothing was written yet). Read-only opens are skipped: a
        // read-only volume cannot be dirtied, so the bitmap would only
        // waste memory. Failures must not fail the open: the volume remains
        // usable, only dirty tracking is degraded.
        if !policy.read_only {
            match self
                .backend
                .volume_size(&req.volume_id, &export.attachment_handle)
                .await
            {
                Ok(size_bytes) => {
                    if let Err(e) = self
                        .backend
                        .enable_dirty_tracking(
                            &req.volume_id,
                            &export.attachment_handle,
                            size_bytes,
                        )
                        .await
                    {
                        tracing::warn!(
                            volume_id = %req.volume_id,
                            handle = %export.attachment_handle,
                            error = %e,
                            "failed to enable dirty tracking for opened volume"
                        );
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        volume_id = %req.volume_id,
                        handle = %export.attachment_handle,
                        error = %e,
                        "could not determine volume size; dirty tracking not enabled"
                    );
                }
            }
        }

        let session = Session {
            backend_handle: session_backend_handle,
            volume_id: req.volume_id.clone(),
            vm_id: None,
            attachment_handle: session_attachment_handle.clone(),
            copy_id: None,
            export_kind: export.export_kind.clone(),
            export_path: export.export_path.clone(),
            runtime_status: "open".to_string(),
            backend_class: locator.backend_class.clone(),
            backend_locator: canonical_locator.clone(),
            open_options: open_options_identity.clone(),
            device_policy: device_policy_identity.clone(),
        };
        self.sessions.upsert(session.clone());
        self.persist_upsert(&session).await;

        Ok(Response::new(proto::OpenVolumeResponse {
            result: Some(Self::ok_result()),
            volume_id: req.volume_id,
            attachment_handle: session_attachment_handle,
            export_kind: export.export_kind,
            export_path: export.export_path,
        }))
    }

    /// Row 1: operation-scoped standalone volume provision.
    ///
    /// Provisions the local carrier and commits a durable operation claim
    /// without creating any stord session, handle, or lease. Non-local classes
    /// are refused before any claim/artifact mutation. A committed replay is
    /// authoritative success; a pending replay probes the artifact and only
    /// commits on exact existence + expected size, failing closed when absent,
    /// ambiguous, or mismatched.
    async fn create_volume(
        &self,
        request: Request<proto::CreateVolumeRequest>,
    ) -> Result<Response<proto::CreateVolumeResponse>, Status> {
        self.metrics.increment_counter("stord_create_volume_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));

        if !chv_common::is_safe_filesystem_id(&req.volume_id) {
            let e = ChvError::InvalidArgument {
                field: "volume_id".to_string(),
                reason: format!(
                    "'{}' is not a safe id (must be a single path component)",
                    req.volume_id
                ),
            };
            return Ok(Response::new(Self::create_volume_error_response(
                &req.volume_id,
                e,
            )));
        }
        // Hold the per-volume mutation gate across validation, durable claim,
        // backend provisioning, and commit. Every session mutator and
        // snapshot/clone/destroy path takes the same gate, so a create cannot
        // interleave with attach/detach/open/snapshot/destroy on this volume.
        let _mutation_guard = self.sessions.mutation_guard(&req.volume_id).await;

        let operation_id = match req
            .meta
            .as_ref()
            .map(|meta| meta.operation_id.trim())
            .filter(|id| !id.is_empty())
        {
            Some(id) => id.to_string(),
            None => {
                let e = ChvError::InvalidArgument {
                    field: "meta.operation_id".to_string(),
                    reason: "Core volume create requires a non-empty operation_id for durable idempotency"
                        .to_string(),
                };
                return Ok(Response::new(Self::create_volume_error_response(
                    &req.volume_id,
                    e,
                )));
            }
        };

        let locator = match Self::map_backend_locator(req.backend.clone()) {
            Ok(locator) => locator,
            Err(error) => {
                return Ok(Response::new(Self::create_volume_error_response(
                    &req.volume_id,
                    error,
                )))
            }
        };
        if let Err(error) = self.check_allowlist(&locator.backend_class) {
            return Ok(Response::new(Self::create_volume_error_response(
                &req.volume_id,
                error,
            )));
        }
        if let Err(error) =
            Self::validate_core_create_locator(&req.volume_id, &locator, req.size_bytes)
        {
            return Ok(Response::new(Self::create_volume_error_response(
                &req.volume_id,
                error,
            )));
        }
        if let Err(error) = self.check_path_allowlist(&locator.locator) {
            return Ok(Response::new(Self::create_volume_error_response(
                &req.volume_id,
                error,
            )));
        }
        if !self.backend.supports_provision("local") {
            let e = ChvError::Unimplemented {
                reason: format!(
                    "backend {} cannot provision local volumes",
                    self.backend.backend_id()
                ),
            };
            return Ok(Response::new(Self::create_volume_error_response(
                &req.volume_id,
                e,
            )));
        }

        let store = self.store.as_ref().ok_or_else(|| {
            Status::failed_precondition(
                "Core volume create requires durable stord operation storage",
            )
        })?;
        let parameter_digest =
            Self::create_volume_parameter_digest(&req.volume_id, &locator, req.size_bytes);
        let export_path = self.create_volume_export_path(&locator.locator);

        // Committed replay is authoritative success before consulting mutable
        // session/artifact state. Parameter mismatch is a typed conflict.
        let prior = match store
            .probe_volume_mutation(
                &operation_id,
                &req.volume_id,
                crate::store::VOLUME_MUTATION_CREATE,
                &parameter_digest,
            )
            .await
        {
            Ok(claim) => claim,
            Err(error) => {
                return Ok(Response::new(Self::create_volume_error_response(
                    &req.volume_id,
                    error,
                )))
            }
        };
        let mut pending_expected_size = None;
        if let Some(claim) = prior {
            if claim.state == crate::store::VolumeMutationBegin::Committed {
                return Ok(Response::new(Self::create_volume_ok_response(
                    req.volume_id.clone(),
                    "raw".to_string(),
                    export_path.clone(),
                    req.size_bytes,
                )));
            }
            pending_expected_size = Some(claim.requested_size_bytes);
        }

        if pending_expected_size.is_none() {
            // First attempt: prove absence before writing the durable claim or
            // touching the backend.
            let stat = match self.backend.stat_artifact(&req.volume_id, &locator).await {
                Ok(stat) => stat,
                Err(error) => {
                    return Ok(Response::new(Self::create_volume_error_response(
                        &req.volume_id,
                        error,
                    )))
                }
            };
            if stat.exists {
                let e = ChvError::AlreadyExists {
                    resource: "volume carrier".to_string(),
                    id: format!("{}.img", req.volume_id),
                };
                return Ok(Response::new(Self::create_volume_error_response(
                    &req.volume_id,
                    e,
                )));
            }
            if stat.part_in_flight {
                let e = ChvError::Conflict {
                    resource: "volume carrier".to_string(),
                    id: format!("{}.img has an in-flight publish temp", req.volume_id),
                };
                return Ok(Response::new(Self::create_volume_error_response(
                    &req.volume_id,
                    e,
                )));
            }
            if self
                .sessions
                .list()
                .iter()
                .any(|session| session.volume_id == req.volume_id)
            {
                let e = ChvError::VolumeInUse {
                    volume_id: req.volume_id.clone(),
                    reason: "an open stord session exists; standalone create requires an unattached volume"
                        .to_string(),
                };
                return Ok(Response::new(Self::create_volume_error_response(
                    &req.volume_id,
                    e,
                )));
            }
            match store
                .begin_volume_mutation(
                    &operation_id,
                    &req.volume_id,
                    crate::store::VOLUME_MUTATION_CREATE,
                    &parameter_digest,
                    req.size_bytes,
                )
                .await
            {
                Ok(crate::store::VolumeMutationBegin::Started) => {}
                Ok(crate::store::VolumeMutationBegin::Committed) => {
                    return Ok(Response::new(Self::create_volume_ok_response(
                        req.volume_id.clone(),
                        "raw".to_string(),
                        export_path.clone(),
                        req.size_bytes,
                    )))
                }
                Ok(crate::store::VolumeMutationBegin::Pending) => {
                    pending_expected_size = Some(req.size_bytes);
                }
                Err(error) => {
                    return Ok(Response::new(Self::create_volume_error_response(
                        &req.volume_id,
                        error,
                    )))
                }
            }
        }

        if let Some(expected_size) = pending_expected_size {
            // Pending crash recovery: probe the carrier. Absent, in-flight,
            // non-exact size, or any concurrent session is ambiguous and fails
            // closed rather than re-provisioning or claiming success.
            if self
                .sessions
                .list()
                .iter()
                .any(|session| session.volume_id == req.volume_id)
            {
                let e = ChvError::VolumeInUse {
                    volume_id: req.volume_id.clone(),
                    reason: "an open stord session exists while reconciling a pending create claim"
                        .to_string(),
                };
                return Ok(Response::new(Self::create_volume_error_response(
                    &req.volume_id,
                    e,
                )));
            }
            let stat = match self.backend.stat_artifact(&req.volume_id, &locator).await {
                Ok(stat) => stat,
                Err(error) => {
                    return Ok(Response::new(Self::create_volume_error_response(
                        &req.volume_id,
                        error,
                    )))
                }
            };
            if !stat.exists {
                let e = ChvError::Conflict {
                    resource: "volume create operation".to_string(),
                    id: format!(
                        "{operation_id} is pending but the carrier for {} is absent; refusing to guess whether provisioning ran",
                        req.volume_id
                    ),
                };
                return Ok(Response::new(Self::create_volume_error_response(
                    &req.volume_id,
                    e,
                )));
            }
            if stat.part_in_flight {
                let e = ChvError::Conflict {
                    resource: "volume create operation".to_string(),
                    id: format!(
                        "{operation_id} is pending and an in-flight publish temp exists for {}",
                        req.volume_id
                    ),
                };
                return Ok(Response::new(Self::create_volume_error_response(
                    &req.volume_id,
                    e,
                )));
            }
            if stat.size_bytes != expected_size || stat.size_bytes != req.size_bytes {
                let e = ChvError::Conflict {
                    resource: "volume create operation".to_string(),
                    id: format!(
                        "{operation_id} expected size {expected_size} (request {}), found carrier size {} for {}",
                        req.size_bytes, stat.size_bytes, req.volume_id
                    ),
                };
                return Ok(Response::new(Self::create_volume_error_response(
                    &req.volume_id,
                    e,
                )));
            }
            if let Err(error) = store.commit_volume_mutation(&operation_id).await {
                return Ok(Response::new(Self::create_volume_error_response(
                    &req.volume_id,
                    error,
                )));
            }
            return Ok(Response::new(Self::create_volume_ok_response(
                req.volume_id.clone(),
                "raw".to_string(),
                export_path,
                req.size_bytes,
            )));
        }

        let export = match self
            .backend
            .provision(&req.volume_id, &locator, req.size_bytes)
            .await
        {
            Ok(export) => export,
            Err(error) => {
                // Provision returned a reported failure (not a cancelled
                // future), so release the pending claim. If a backend error
                // left an artifact behind despite failing, a same-operation
                // replay hits the first-attempt absence check and refuses
                // AlreadyExists rather than promoting the failed operation to
                // success; if no artifact remains, a retry can provision.
                if let Err(abort_error) = store.abort_volume_mutation(&operation_id).await {
                    tracing::warn!(
                        operation_id = %operation_id,
                        error = %abort_error,
                        "failed to release create claim after provision failure"
                    );
                }
                return Ok(Response::new(Self::create_volume_error_response(
                    &req.volume_id,
                    error,
                )));
            }
        };
        if let Err(error) = store.commit_volume_mutation(&operation_id).await {
            // The artifact exists and the pending claim remains; replay probes
            // exact existence/size and finalizes instead of provisioning twice.
            return Ok(Response::new(Self::create_volume_error_response(
                &req.volume_id,
                error,
            )));
        }
        Ok(Response::new(Self::create_volume_ok_response(
            req.volume_id.clone(),
            export.export_kind,
            export.export_path,
            req.size_bytes,
        )))
    }

    /// Close an open volume handle. This **never** releases lease authority:
    /// the export witness (and the CP `volume_lease` row) survive a close, so
    /// a later open is still fenced against the committed epoch. Detach and
    /// destroy paths call `ReleaseVolumeLease` explicitly.
    async fn close_volume(
        &self,
        request: Request<proto::CloseVolumeRequest>,
    ) -> Result<Response<proto::Result>, Status> {
        self.metrics.increment_counter("stord_close_volume_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));
        // Serialize session creation/removal/retargeting with Core-managed
        // destructive snapshot deletion's detached check-and-delete window
        // and operation-scoped create/provision for this volume only.
        let _mutation_guard = self.sessions.mutation_guard(&req.volume_id).await;

        if let Some(s) = self.sessions.get(&req.volume_id, &req.attachment_handle) {
            // Refuse while the session is still attached to a VM. The
            // cooperative callers close only after detaching (or after a
            // failed attach), so this is the defense that keeps a
            // list-then-close sweep from yanking a session that a
            // concurrent re-attach revived (#711 review).
            if s.vm_id.as_deref().is_some_and(|vm_id| !vm_id.is_empty()) {
                let vm_id = s.vm_id.clone().unwrap_or_default();
                return Ok(Response::new(
                    ChvError::InvalidArgument {
                        field: "attachment_handle".to_string(),
                        reason: format!(
                            "session for volume {} is attached to VM {}; detach it before closing",
                            req.volume_id, vm_id
                        ),
                    }
                    .to_proto_result(),
                ));
            }
            if let Err(e) = self.backend.close(&s.volume_id, s.backend_handle()).await {
                return Ok(Response::new(e.to_proto_result()));
            }
            self.sessions.remove(&req.volume_id, &req.attachment_handle);
            self.persist_remove(&req.volume_id, &req.attachment_handle)
                .await;
        }

        Ok(Response::new(Self::ok_result()))
    }

    async fn release_volume_lease(
        &self,
        request: Request<proto::ReleaseVolumeLeaseRequest>,
    ) -> Result<Response<proto::Result>, Status> {
        self.metrics
            .increment_counter("stord_release_volume_lease_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));

        if req.volume_id.is_empty() {
            return Ok(Response::new(
                ChvError::InvalidArgument {
                    field: "volume_id".to_string(),
                    reason: "volume_id must not be empty".to_string(),
                }
                .to_proto_result(),
            ));
        }

        let locator = match Self::map_backend_locator(req.backend) {
            Ok(locator) => locator,
            Err(e) => return Ok(Response::new(e.to_proto_result())),
        };
        // Only class `nfs` has an export witness; there is nothing to release
        // for a local/lvm/ceph/iscsi volume and guessing would be unsafe.
        if locator.backend_class != "nfs" {
            return Ok(Response::new(
                ChvError::InvalidArgument {
                    field: "backend.backend_class".to_string(),
                    reason: format!(
                        "NFS_LEASE_INVALID: only class nfs has an export witness, got '{}'",
                        locator.backend_class
                    ),
                }
                .to_proto_result(),
            ));
        }
        if let Err(e) = self.check_allowlist(&locator.backend_class) {
            return Ok(Response::new(e.to_proto_result()));
        }
        if req.holder_node_id.trim().is_empty() || req.epoch == 0 {
            return Ok(Response::new(
                ChvError::InvalidArgument {
                    field: "lease_holder_node_id/epoch".to_string(),
                    reason:
                        "NFS_LEASE_INVALID: release requires the holder node id and the held epoch"
                            .to_string(),
                }
                .to_proto_result(),
            ));
        }

        let witness = match LeaseWitness::resolve(&locator) {
            Ok(witness) => witness,
            Err(e) => return Ok(Response::new(e.to_proto_result())),
        };
        // A missing record is success; a higher witness epoch is fenced; an
        // epoch/holder mismatch is stale. The witness never deletes the file.
        match witness
            .release(
                &req.volume_id,
                &req.holder_node_id,
                req.epoch,
                &req.reason,
                chv_common::now_unix_ms(),
            )
            .await
        {
            Ok(()) => Ok(Response::new(Self::ok_result())),
            Err(e) => Ok(Response::new(e.to_proto_result())),
        }
    }

    async fn get_volume_health(
        &self,
        request: Request<proto::VolumeHealthRequest>,
    ) -> Result<Response<proto::VolumeHealthResponse>, Status> {
        let req = request.into_inner();

        let sessions = self.sessions.list();
        let session = sessions.into_iter().find(|s| s.volume_id == req.volume_id);

        let (status, backend_state, last_error) = if let Some(s) = session {
            match self.backend.health(&s.volume_id, s.backend_handle()).await {
                Ok(h) => (h.status, h.backend_state, h.last_error),
                Err(e) => ("unhealthy".to_string(), "error".to_string(), e.to_string()),
            }
        } else if let Some(h) = self.backend.degraded_health(&req.volume_id).await {
            // #983: a sessionless volume that recently refused a write for
            // capacity still surfaces `degraded` instead of the session-only
            // `unknown` fallback. A live session's own probe above wins; a
            // successful probe clears the observation in the backend.
            (h.status, h.backend_state, h.last_error)
        } else {
            ("unknown".to_string(), "closed".to_string(), String::new())
        };

        Ok(Response::new(proto::VolumeHealthResponse {
            result: Some(Self::ok_result()),
            volume_id: req.volume_id,
            health_status: status,
            backend_state,
            last_error,
        }))
    }

    async fn list_volume_sessions(
        &self,
        _request: Request<proto::ListVolumeSessionsRequest>,
    ) -> Result<Response<proto::ListVolumeSessionsResponse>, Status> {
        let sessions: Vec<proto::VolumeSession> = self
            .sessions
            .list()
            .into_iter()
            .map(|s| proto::VolumeSession {
                volume_id: s.volume_id,
                vm_id: s.vm_id.unwrap_or_default(),
                attachment_handle: s.attachment_handle,
                export_kind: s.export_kind,
                export_path: s.export_path,
                runtime_status: s.runtime_status,
            })
            .collect();

        Ok(Response::new(proto::ListVolumeSessionsResponse {
            sessions,
        }))
    }

    async fn attach_volume_to_vm(
        &self,
        request: Request<proto::AttachVolumeToVmRequest>,
    ) -> Result<Response<proto::AttachVolumeToVmResponse>, Status> {
        self.metrics.increment_counter("stord_attach_volume_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));
        // Serialize session creation/removal/retargeting with Core-managed
        // destructive snapshot deletion's detached check-and-delete window
        // and operation-scoped create/provision for this volume only.
        let _mutation_guard = self.sessions.mutation_guard(&req.volume_id).await;

        let Some(session) = self.sessions.get(&req.volume_id, &req.attachment_handle) else {
            let e = ChvError::NotFound {
                resource: "session".to_string(),
                id: format!("{}/{}", req.volume_id, req.attachment_handle),
            };
            return Ok(Response::new(proto::AttachVolumeToVmResponse {
                result: Some(e.to_proto_result()),
                volume_id: req.volume_id,
                vm_id: req.vm_id,
                export_kind: String::new(),
                export_path: String::new(),
            }));
        };
        let backend_handle = session.backend_handle().to_string();
        // ADR-053 O2b review: refuse rebinding an already-bound session to a
        // different VM before any backend mutation. Same-VM replay remains
        // idempotent through the normal backend attach path.
        if let Some(existing_vm) = session.vm_id.as_deref() {
            if existing_vm != req.vm_id {
                let e = ChvError::Conflict {
                    resource: "volume attachment".to_string(),
                    id: format!(
                        "volume {} session '{}' is already attached to VM '{}'; refusing re-attach to VM '{}'",
                        req.volume_id, req.attachment_handle, existing_vm, req.vm_id
                    ),
                };
                return Ok(Response::new(proto::AttachVolumeToVmResponse {
                    result: Some(e.to_proto_result()),
                    volume_id: req.volume_id,
                    vm_id: req.vm_id,
                    export_kind: String::new(),
                    export_path: String::new(),
                }));
            }
        }

        let export = match self
            .backend
            .attach(&req.volume_id, &backend_handle, &req.vm_id)
            .await
        {
            Ok(e) => e,
            Err(e) => {
                return Ok(Response::new(proto::AttachVolumeToVmResponse {
                    result: Some(e.to_proto_result()),
                    volume_id: req.volume_id,
                    vm_id: req.vm_id,
                    export_kind: String::new(),
                    export_path: String::new(),
                }));
            }
        };

        let updated = self.sessions.update_vm_id(
            &req.volume_id,
            &req.attachment_handle,
            Some(req.vm_id.clone()),
            "attached".to_string(),
        );

        if !updated {
            if let Err(e) = self
                .backend
                .detach(
                    &req.volume_id,
                    &backend_handle,
                    chv_common::AttachmentOwnership {
                        vm_id: req.vm_id.clone(),
                        operation_id: req.meta.as_ref().map(|m| m.operation_id.clone()),
                        requester: None,
                    },
                    false,
                )
                .await
            {
                tracing::warn!(
                    volume_id = %req.volume_id,
                    attachment_handle = %req.attachment_handle,
                    vm_id = %req.vm_id,
                    error = %e,
                    "rollback detach failed after concurrent session removal"
                );
            }
            let e = ChvError::NotFound {
                resource: "session".to_string(),
                id: format!("{}/{}", req.volume_id, req.attachment_handle),
            };
            return Ok(Response::new(proto::AttachVolumeToVmResponse {
                result: Some(e.to_proto_result()),
                volume_id: req.volume_id,
                vm_id: req.vm_id,
                export_kind: String::new(),
                export_path: String::new(),
            }));
        }

        if let Some(session) = self.sessions.get(&req.volume_id, &req.attachment_handle) {
            self.persist_upsert(&session).await;
        }

        Ok(Response::new(proto::AttachVolumeToVmResponse {
            result: Some(Self::ok_result()),
            volume_id: req.volume_id,
            vm_id: req.vm_id,
            export_kind: export.export_kind,
            export_path: export.export_path,
        }))
    }

    async fn detach_volume_from_vm(
        &self,
        request: Request<proto::DetachVolumeFromVmRequest>,
    ) -> Result<Response<proto::Result>, Status> {
        self.metrics.increment_counter("stord_detach_volume_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));
        // Serialize session creation/removal/retargeting with Core-managed
        // destructive snapshot deletion's detached check-and-delete window
        // and operation-scoped create/provision for this volume only.
        let _mutation_guard = self.sessions.mutation_guard(&req.volume_id).await;

        // TODO: add a secondary index or find_by_volume_and_vm method if this becomes a hot path.
        let sessions = self.sessions.list();
        let session = sessions
            .into_iter()
            .find(|s| s.volume_id == req.volume_id && s.vm_id.as_deref() == Some(&req.vm_id));

        if let Some(s) = session {
            if let Err(e) = self
                .backend
                .detach(
                    &req.volume_id,
                    s.backend_handle(),
                    chv_common::AttachmentOwnership {
                        vm_id: req.vm_id.clone(),
                        operation_id: req.meta.as_ref().map(|m| m.operation_id.clone()),
                        requester: None,
                    },
                    req.force,
                )
                .await
            {
                if !req.force {
                    return Ok(Response::new(e.to_proto_result()));
                }
                tracing::warn!(
                    volume_id = %req.volume_id,
                    vm_id = %req.vm_id,
                    error = %e,
                    "force detach swallowed backend error"
                );
            }

            let updated = self.sessions.update_vm_id(
                &req.volume_id,
                &s.attachment_handle,
                None,
                // Distinct from `open`: an opened-but-attach-pending session
                // is also `vm_id = None`, and the agent's post-delete sweep
                // must never close that live session (#711 review).
                "detached".to_string(),
            );

            if !updated {
                tracing::warn!(
                    volume_id = %req.volume_id,
                    vm_id = %req.vm_id,
                    "concurrent session removal detected during detach"
                );
            }

            if let Some(session) = self.sessions.get(&req.volume_id, &s.attachment_handle) {
                self.persist_upsert(&session).await;
            }
        }

        Ok(Response::new(Self::ok_result()))
    }

    async fn resize_volume(
        &self,
        request: Request<proto::ResizeVolumeRequest>,
    ) -> Result<Response<proto::Result>, Status> {
        self.metrics.increment_counter("stord_resize_volume_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));
        let _mutation_guard = self.sessions.mutation_guard(&req.volume_id).await;

        // Row 16: Core-managed operation-scoped resize. Legacy callers send
        // none of the additive fields and keep the session-first path below
        // byte-for-byte.
        if Self::is_core_resize_request(&req) {
            return self.resize_volume_core_locked(&req).await;
        }

        if req.new_size_bytes == 0 {
            return Ok(Response::new(
                ChvError::InvalidArgument {
                    field: "new_size_bytes".to_string(),
                    reason: "new_size_bytes must be > 0".to_string(),
                }
                .to_proto_result(),
            ));
        }

        let sessions = self.sessions.list();
        let session = sessions.into_iter().find(|s| s.volume_id == req.volume_id);

        let Some(s) = session else {
            let e = ChvError::NotFound {
                resource: "session".to_string(),
                id: req.volume_id.clone(),
            };
            return Ok(Response::new(e.to_proto_result()));
        };

        if let Err(e) = self
            .backend
            .resize(&s.volume_id, s.backend_handle(), req.new_size_bytes)
            .await
        {
            return Ok(Response::new(e.to_proto_result()));
        }

        Ok(Response::new(Self::ok_result()))
    }

    async fn prepare_snapshot(
        &self,
        request: Request<proto::PrepareSnapshotRequest>,
    ) -> Result<Response<proto::Result>, Status> {
        self.metrics
            .increment_counter("stord_prepare_snapshot_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));
        // Serialize snapshot artifact publication with Core-managed verified
        // deletion, operation-scoped create/provision, and session mutation
        // for this volume. Other volumes keep progressing while a large
        // snapshot copy runs.
        let _mutation_guard = self.sessions.mutation_guard(&req.volume_id).await;
        let sessions = self.sessions.list();
        let session = sessions.into_iter().find(|s| s.volume_id == req.volume_id);
        let (source_volume_id, source_handle, source_vm_id) = match session {
            Some(s) => {
                let handle = s.backend_handle().to_string();
                (s.volume_id, handle, s.vm_id.unwrap_or_default())
            }
            None => match self.detached_local_volume_handle(&req.volume_id).await {
                Some(handle) => (req.volume_id.clone(), handle, String::new()),
                None => {
                    let e = self
                        .sessionless_snapshot_refusal(&req.volume_id, "snapshot")
                        .await;
                    return Ok(Response::new(e.to_proto_result()));
                }
            },
        };

        if let Err(e) = Self::validate_snapshot_or_clone_name(&req.snapshot_name, "snapshot_name") {
            return Ok(Response::new(e.to_proto_result()));
        }

        if let Err(e) = self
            .backend
            .prepare_snapshot(
                &source_volume_id,
                &source_handle,
                chv_common::AttachmentOwnership {
                    vm_id: source_vm_id,
                    operation_id: req.meta.as_ref().map(|m| m.operation_id.clone()),
                    requester: None,
                },
                &req.snapshot_name,
            )
            .await
        {
            return Ok(Response::new(e.to_proto_result()));
        }

        Ok(Response::new(Self::ok_result()))
    }

    async fn prepare_clone(
        &self,
        request: Request<proto::PrepareCloneRequest>,
    ) -> Result<Response<proto::Result>, Status> {
        self.metrics.increment_counter("stord_prepare_clone_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));
        // Serialize clone publication with Core-managed verified deletion,
        // operation-scoped create/provision, and session mutation for the
        // source volume. Other volumes keep progressing while a large clone
        // copy runs.
        let _mutation_guard = self.sessions.mutation_guard(&req.volume_id).await;
        let sessions = self.sessions.list();
        let session = sessions.into_iter().find(|s| s.volume_id == req.volume_id);
        let (source_volume_id, source_handle, source_vm_id) = match session {
            Some(s) => {
                let handle = s.backend_handle().to_string();
                (s.volume_id, handle, s.vm_id.unwrap_or_default())
            }
            None => match self.detached_local_volume_handle(&req.volume_id).await {
                Some(handle) => (req.volume_id.clone(), handle, String::new()),
                None => {
                    let e = self
                        .sessionless_snapshot_refusal(&req.volume_id, "clone")
                        .await;
                    return Ok(Response::new(e.to_proto_result()));
                }
            },
        };

        if let Err(e) = Self::validate_snapshot_or_clone_name(&req.clone_name, "clone_name") {
            return Ok(Response::new(e.to_proto_result()));
        }

        if let Err(e) = self
            .backend
            .prepare_clone(
                &source_volume_id,
                &source_handle,
                chv_common::AttachmentOwnership {
                    vm_id: source_vm_id,
                    operation_id: req.meta.as_ref().map(|m| m.operation_id.clone()),
                    requester: None,
                },
                &req.clone_name,
            )
            .await
        {
            return Ok(Response::new(e.to_proto_result()));
        }

        Ok(Response::new(Self::ok_result()))
    }

    async fn restore_snapshot(
        &self,
        request: Request<proto::RestoreSnapshotRequest>,
    ) -> Result<Response<proto::Result>, Status> {
        self.metrics
            .increment_counter("stord_restore_snapshot_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));
        // Serialize restore's snapshot read with Core-managed deletion,
        // operation-scoped create/provision, and session mutation for this
        // volume. Other volumes keep progressing while a large restore copy
        // runs.
        let _mutation_guard = self.sessions.mutation_guard(&req.volume_id).await;

        // Row 3: Core-managed operation-scoped restore. Legacy callers leave
        // all additive fences false/zero and keep the session-first path below
        // byte-for-byte.
        if Self::is_core_restore_request(&req) {
            return self.restore_snapshot_core_locked(&req).await;
        }

        let sessions = self.sessions.list();
        let session = sessions.into_iter().find(|s| s.volume_id == req.volume_id);

        let (volume_id, handle) = match session {
            Some(s) => {
                let handle = s.backend_handle().to_string();
                (s.volume_id, handle)
            }
            None => match self.detached_local_volume_handle(&req.volume_id).await {
                Some(handle) => (req.volume_id.clone(), handle),
                None => {
                    let e = self
                        .sessionless_snapshot_refusal(&req.volume_id, "restore_snapshot")
                        .await;
                    return Ok(Response::new(e.to_proto_result()));
                }
            },
        };

        if let Err(e) = Self::validate_snapshot_or_clone_name(&req.snapshot_name, "snapshot_name") {
            return Ok(Response::new(e.to_proto_result()));
        }

        if let Err(e) = self
            .backend
            .restore_snapshot(&volume_id, &handle, &req.snapshot_name)
            .await
        {
            return Ok(Response::new(e.to_proto_result()));
        }

        Ok(Response::new(Self::ok_result()))
    }

    async fn delete_snapshot(
        &self,
        request: Request<proto::DeleteSnapshotRequest>,
    ) -> Result<Response<proto::Result>, Status> {
        self.metrics
            .increment_counter("stord_delete_snapshot_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));
        if let Err(e) = Self::validate_snapshot_or_clone_name(&req.volume_id, "volume_id") {
            return Ok(Response::new(e.to_proto_result()));
        }
        if let Err(e) = Self::validate_snapshot_or_clone_name(&req.snapshot_name, "snapshot_name") {
            return Ok(Response::new(e.to_proto_result()));
        }

        // Hold this volume's session-mutation gate across both the legacy and
        // Core destructive paths: open, close, attach, detach, create/provision
        // and snapshot publication for the volume take the same gate, so a
        // session cannot appear or a same-name snapshot be republished
        // mid-delete. Other volumes remain independent.
        let _mutation_guard = self.sessions.mutation_guard(&req.volume_id).await;

        if !req.require_detached && !req.require_exists {
            // Explicitly legacy path: preserve the historical idempotent
            // session-or-detached resolution byte-for-byte. Core-only
            // tombstones/flags are never consulted here.
            let sessions = self.sessions.list();
            let session = sessions.into_iter().find(|s| s.volume_id == req.volume_id);
            let (volume_id, handle) = match session {
                Some(s) => {
                    let handle = s.backend_handle().to_string();
                    (s.volume_id, handle)
                }
                None => match self.detached_local_volume_handle(&req.volume_id).await {
                    Some(handle) => (req.volume_id.clone(), handle),
                    None => {
                        let e = self
                            .sessionless_snapshot_refusal(&req.volume_id, "delete_snapshot")
                            .await;
                        return Ok(Response::new(e.to_proto_result()));
                    }
                },
            };
            if let Err(e) = self
                .backend
                .delete_snapshot(&volume_id, &handle, &req.snapshot_name)
                .await
            {
                return Ok(Response::new(e.to_proto_result()));
            }
            return Ok(Response::new(Self::ok_result()));
        }

        // Core-managed deletion runs under the shared mutation gate acquired
        // above, from detached resolution through the backend side effect.
        let operation_id = req
            .meta
            .as_ref()
            .map(|meta| meta.operation_id.as_str())
            .filter(|id| !id.is_empty())
            .ok_or_else(|| {
                Status::invalid_argument(
                    "Core snapshot deletion requires meta.operation_id for durable idempotency",
                )
            })?
            .to_string();
        if req.expected_generation == 0 {
            let e = ChvError::InvalidArgument {
                field: "expected_generation".to_string(),
                reason: "Core snapshot deletion requires a positive expected_generation"
                    .to_string(),
            };
            return Ok(Response::new(e.to_proto_result()));
        }
        let store = self.store.as_ref().ok_or_else(|| {
            Status::failed_precondition(
                "Core snapshot deletion requires durable stord operation storage",
            )
        })?;

        // Replay must not depend on mutable attach state. A committed
        // same-operation retry is already authoritative success even if the
        // volume has since been opened, detached, or removed.
        let prior = match store
            .probe_snapshot_delete(
                &operation_id,
                &req.volume_id,
                &req.snapshot_name,
                req.expected_generation,
            )
            .await
        {
            Ok(claim) => claim,
            Err(e) => return Ok(Response::new(e.to_proto_result())),
        };
        let prior_pending = matches!(
            prior.as_ref().map(|claim| claim.state),
            Some(crate::store::SnapshotDeleteBegin::Pending)
        );
        let prior_identity = prior
            .as_ref()
            .filter(|claim| claim.state == crate::store::SnapshotDeleteBegin::Pending)
            .map(|claim| claim.snapshot_identity.clone());
        if prior
            .as_ref()
            .is_some_and(|claim| claim.state == crate::store::SnapshotDeleteBegin::Committed)
        {
            return Ok(Response::new(Self::ok_result()));
        }

        // First-attempt and ambiguous-pending replays still fail closed while
        // an attachment exists. Holding the shared gate makes this check and
        // the backend side effect one session-mutation critical section.
        let sessions: Vec<_> = self
            .sessions
            .list()
            .into_iter()
            .filter(|s| s.volume_id == req.volume_id)
            .collect();
        if !sessions.is_empty() {
            let e = ChvError::VolumeInUse {
                volume_id: req.volume_id.clone(),
                reason: format!(
                    "{} open stord session(s) remain; Core snapshot deletion requires a detached volume",
                    sessions.len()
                ),
            };
            return Ok(Response::new(e.to_proto_result()));
        }

        let (volume_id, handle) = match self.detached_local_volume_handle(&req.volume_id).await {
            Some(handle) => (req.volume_id.clone(), handle),
            None => {
                let e = self
                    .sessionless_snapshot_refusal(&req.volume_id, "delete_snapshot")
                    .await;
                return Ok(Response::new(e.to_proto_result()));
            }
        };

        let observation = match self
            .backend
            .observe_snapshot(&volume_id, &handle, &req.snapshot_name)
            .await
        {
            Ok(observation) => observation,
            Err(e) => return Ok(Response::new(e.to_proto_result())),
        };

        if !observation.exists {
            if prior_pending {
                // A prior attempt wrote its claim after proving the snapshot
                // existed, then lost the response (possibly after unlinking
                // it). Missing is the expected post-delete state; sweep any
                // verified quarantine orphan left by a crash before commit.
                if let Some(expected_identity) = prior_identity.as_deref() {
                    if let Err(e) = self
                        .backend
                        .cleanup_snapshot_quarantine(
                            &volume_id,
                            &handle,
                            &req.snapshot_name,
                            expected_identity,
                        )
                        .await
                    {
                        return Ok(Response::new(e.to_proto_result()));
                    }
                }
                if let Err(e) = store.commit_snapshot_delete(&operation_id).await {
                    return Ok(Response::new(e.to_proto_result()));
                }
                return Ok(Response::new(Self::ok_result()));
            }
            // No claim was written for a never-existing snapshot. Keep it that
            // way: a later create must not turn replay into a surprise delete.
            let e = ChvError::NotFound {
                resource: "snapshot".to_string(),
                id: format!("{}/{}", req.volume_id, req.snapshot_name),
            };
            return Ok(Response::new(e.to_proto_result()));
        }
        let snapshot_identity = match observation.identity.filter(|id| !id.is_empty()) {
            Some(identity) => identity,
            None => {
                let e = ChvError::Conflict {
                    resource: "snapshot".to_string(),
                    id: format!(
                        "{}/{} exists but its artifact identity could not be proven",
                        req.volume_id, req.snapshot_name
                    ),
                };
                return Ok(Response::new(e.to_proto_result()));
            }
        };
        if let Some(expected_pending_identity) = prior_identity.as_deref() {
            if expected_pending_identity != snapshot_identity {
                // The pending claim names an artifact that no longer exists at
                // this name. A recreated same-name snapshot is a different
                // object and must never be deleted by replay.
                let e = ChvError::Conflict {
                    resource: "snapshot".to_string(),
                    id: format!(
                        "{}/{} artifact identity changed since the pending deletion claim",
                        req.volume_id, req.snapshot_name
                    ),
                };
                return Ok(Response::new(e.to_proto_result()));
            }
        }

        // Write the durable intent (with the observed identity and caller
        // generation) only after detached/existence preflight. A crash before
        // this point leaves no tombstone; a crash after it is exactly the
        // ambiguous window the pending state exists to reconcile.
        let begin = match store
            .begin_snapshot_delete(
                &operation_id,
                &volume_id,
                &req.snapshot_name,
                req.expected_generation,
                &snapshot_identity,
            )
            .await
        {
            Ok(begin) => begin,
            Err(e) => return Ok(Response::new(e.to_proto_result())),
        };
        if begin == crate::store::SnapshotDeleteBegin::Committed {
            return Ok(Response::new(Self::ok_result()));
        }

        if let Err(e) = self
            .backend
            .delete_snapshot_verified(&volume_id, &handle, &req.snapshot_name, &snapshot_identity)
            .await
        {
            // Keep the pending row: the backend may have completed before a
            // transport/IO error surfaced. Replay reconciles artifact state.
            return Ok(Response::new(e.to_proto_result()));
        }
        if let Err(e) = store.commit_snapshot_delete(&operation_id).await {
            // The artifact is already gone. Keeping the pending row makes the
            // retry idempotent instead of falsely reporting a missing new
            // snapshot.
            return Ok(Response::new(e.to_proto_result()));
        }

        Ok(Response::new(Self::ok_result()))
    }

    /// Read-only snapshot existence/ambiguity proof for the Core-managed
    /// delete path. Legacy `DeleteSnapshot` stays idempotent; this RPC is
    /// the separate observation that prevents a new Core operation from
    /// acknowledging a snapshot that never existed.
    ///
    /// Resolution mirrors `delete_snapshot` (the first session would be
    /// ambiguous when several rows match, so it is refused here), except a
    /// Core caller can require the detached path. No session, lease, or
    /// artifact is created, changed, or removed.
    async fn stat_snapshot(
        &self,
        request: Request<proto::StatSnapshotRequest>,
    ) -> Result<Response<proto::StatSnapshotResponse>, Status> {
        self.metrics.increment_counter("stord_stat_snapshot_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));

        let respond = |result: Result<bool, ChvError>| {
            let (result, exists) = match result {
                Ok(exists) => (Self::ok_result(), exists),
                Err(e) => (e.to_proto_result(), false),
            };
            Ok(Response::new(proto::StatSnapshotResponse {
                result: Some(result),
                exists,
            }))
        };

        if let Err(e) = Self::validate_snapshot_or_clone_name(&req.volume_id, "volume_id") {
            return respond(Err(e));
        }
        if let Err(e) = Self::validate_snapshot_or_clone_name(&req.snapshot_name, "snapshot_name") {
            return respond(Err(e));
        }

        // Match the deletion gate so an accept-time observation cannot be
        // interleaved with a session retarget for the same volume. This remains
        // read-only and does not block other volumes.
        let _mutation_guard = self.sessions.mutation_guard(&req.volume_id).await;
        let sessions: Vec<_> = self
            .sessions
            .list()
            .into_iter()
            .filter(|s| s.volume_id == req.volume_id)
            .collect();
        if sessions.len() > 1 {
            return respond(Err(ChvError::Conflict {
                resource: "snapshot resolution".to_string(),
                id: format!(
                    "{}/{} has {} matching stord sessions",
                    req.volume_id,
                    req.snapshot_name,
                    sessions.len()
                ),
            }));
        }
        if req.require_detached && !sessions.is_empty() {
            return respond(Err(ChvError::VolumeInUse {
                volume_id: req.volume_id.clone(),
                reason: "an open stord session remains; Core snapshot deletion requires a detached volume"
                    .to_string(),
            }));
        }

        let (volume_id, handle) = match sessions.into_iter().next() {
            Some(s) => {
                let handle = s.backend_handle().to_string();
                (s.volume_id, handle)
            }
            None => match self.detached_local_volume_handle(&req.volume_id).await {
                Some(handle) => (req.volume_id.clone(), handle),
                None => {
                    let e = self
                        .sessionless_snapshot_refusal(&req.volume_id, "stat_snapshot")
                        .await;
                    return respond(Err(e));
                }
            },
        };

        respond(
            self.backend
                .stat_snapshot(&volume_id, &handle, &req.snapshot_name)
                .await,
        )
    }

    /// #522 (DP3): the stord destroy primitive's API half — the first
    /// data-destroying RPC in this service. Session-checked and
    /// idempotent: the handler REFUSES while any open session exists
    /// for the volume (the agent's `DeleteVolume` node RPC is the
    /// cooperative close-then-destroy caller; this is the defense for
    /// every other caller), then delegates to
    /// [`StorageBackend::destroy`], whose contract makes an
    /// already-gone backing store a SUCCESS (crash-redrive and
    /// operator retry must be able to replay a delete — PR 2's
    /// accept-time story depends on it). The allowlist checks mirror
    /// `open_volume`'s exactly: a removal path deserves the same
    /// API-boundary hardening a write path gets, if not more.
    async fn destroy_volume(
        &self,
        request: Request<proto::DestroyVolumeRequest>,
    ) -> Result<Response<proto::Result>, Status> {
        self.metrics.increment_counter("stord_destroy_volume_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));
        let _mutation_guard = self.sessions.mutation_guard(&req.volume_id).await;

        if req.volume_id.is_empty() {
            return Ok(Response::new(
                ChvError::InvalidArgument {
                    field: "volume_id".to_string(),
                    reason: "volume_id must not be empty".to_string(),
                }
                .to_proto_result(),
            ));
        }

        // Session refusal (DP3): a volume with an open stord session is
        // not destroyable — a raw destroy under a live session would
        // strand the persisted session row and yank the backing store
        // out from under an attached VM. Close first.
        if self
            .sessions
            .list()
            .iter()
            .any(|s| s.volume_id == req.volume_id)
        {
            return Ok(Response::new(
                ChvError::VolumeInUse {
                    volume_id: req.volume_id.clone(),
                    reason: format!(
                        "an open session exists for volume {}; close it before destroying",
                        req.volume_id
                    ),
                }
                .to_proto_result(),
            ));
        }

        let locator = match Self::map_backend_locator(req.backend) {
            Ok(l) => l,
            Err(e) => return Ok(Response::new(e.to_proto_result())),
        };

        if let Err(e) = self.check_allowlist(&locator.backend_class) {
            return Ok(Response::new(e.to_proto_result()));
        }

        // Same class-conditional allowlist split as open_volume: the
        // path allowlist only means anything for filesystem locators,
        // the device allowlist for lvm/block ones.
        if matches!(
            locator.backend_class.as_str(),
            "local" | "local-file" | "localdisk"
        ) {
            if let Err(e) = self.check_path_allowlist(&locator.locator) {
                return Ok(Response::new(e.to_proto_result()));
            }
        }
        if locator.backend_class == "lvm" || locator.backend_class == "block" {
            if let Err(e) = self.check_device_allowlist(&locator.locator) {
                return Ok(Response::new(e.to_proto_result()));
            }
        }

        // E07 defense-in-depth: a live witness means some node may still hold
        // the write lease even when no local session row survived (agent
        // crash between grant and session persistence). Unlinking under a
        // held witness is the data-loss direction, so refuse. A released or
        // absent witness permits the destroy; a locator without a full nfs
        // identity keeps the historical (session-only) behavior rather than
        // inventing a new refusal for a legacy carrier.
        if locator.backend_class == "nfs" {
            match crate::lease_witness::LeaseWitness::resolve(&locator) {
                Ok(witness) => match witness.inspect(&req.volume_id).await {
                    Ok(Some(record))
                        if record.state == crate::lease_witness::WitnessState::Held =>
                    {
                        return Ok(Response::new(
                            ChvError::VolumeInUse {
                                volume_id: req.volume_id.clone(),
                                reason: format!(
                                    "NFS_LEASE_FENCED: volume {} still has a held lease witness \
                                     (epoch {}, node {}); release it before destroying",
                                    req.volume_id, record.epoch, record.owner_node
                                ),
                            }
                            .to_proto_result(),
                        ));
                    }
                    Ok(_) => {}
                    Err(e) => return Ok(Response::new(e.to_proto_result())),
                },
                Err(error) => {
                    tracing::warn!(
                        volume_id = %req.volume_id,
                        error = %error,
                        "nfs destroy locator lacks a full export identity; skipping the witness guard"
                    );
                }
            }
        }

        if let Err(e) = self.backend.destroy(&req.volume_id, &locator).await {
            return Ok(Response::new(e.to_proto_result()));
        }

        Ok(Response::new(Self::ok_result()))
    }

    /// #990: read-only carrier probe for the operator clone-target reclaim.
    ///
    /// No lease, no session, no cache/generation write. The backend stat is
    /// the authority: a refusal is a typed error (never `NOT_FOUND` for an
    /// unsupported class), and only a successful stat can report absence.
    async fn stat_volume(
        &self,
        request: Request<proto::StatVolumeRequest>,
    ) -> Result<Response<proto::StatVolumeResponse>, Status> {
        self.metrics.increment_counter("stord_stat_volume_total");
        let req = request.into_inner();
        let _span = operation_span(&req.volume_id);
        let _mutation_guard = self.sessions.mutation_guard(&req.volume_id).await;

        let failure = |error: ChvError| {
            Response::new(proto::StatVolumeResponse {
                result: Some(error.to_proto_result()),
                exists: false,
                part_in_flight: false,
                size_bytes: 0,
            })
        };

        if req.volume_id.is_empty() {
            return Ok(failure(ChvError::InvalidArgument {
                field: "volume_id".to_string(),
                reason: "volume_id must not be empty".to_string(),
            }));
        }

        let locator = BackendLocator {
            backend_class: req.backend_class,
            locator: req.locator,
            options: Default::default(),
        };

        if let Err(e) = self.check_allowlist(&locator.backend_class) {
            return Ok(failure(e));
        }
        if !self.backend.supports_artifact_stat(&locator.backend_class) {
            return Ok(failure(ChvError::InvalidArgument {
                field: "backend_class".to_string(),
                reason: format!(
                    "read-only artifact stat is not supported for class '{}' by the {} backend",
                    locator.backend_class,
                    self.backend.backend_id()
                ),
            }));
        }
        // #1014 review: the empty class is a local alias
        // (`LocalFileBackend::supports_artifact_stat` accepts it), so it must
        // take the same path-allowlist gate as the named aliases — otherwise a
        // `""` probe with an absolute locator would resolve verbatim in
        // `resolve_path` and inspect a path outside the allowlist.
        if matches!(
            locator.backend_class.as_str(),
            "" | "local" | "local-file" | "localdisk"
        ) {
            if let Err(e) = self.check_path_allowlist(&locator.locator) {
                return Ok(failure(e));
            }
        }

        let stat = match self.backend.stat_artifact(&req.volume_id, &locator).await {
            Ok(stat) => stat,
            Err(e) => return Ok(failure(e)),
        };

        Ok(Response::new(proto::StatVolumeResponse {
            result: Some(Self::ok_result()),
            exists: stat.exists,
            part_in_flight: stat.part_in_flight,
            size_bytes: stat.size_bytes,
        }))
    }

    async fn set_device_policy(
        &self,
        request: Request<proto::SetDevicePolicyRequest>,
    ) -> Result<Response<proto::Result>, Status> {
        self.metrics
            .increment_counter("stord_set_device_policy_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));

        let sessions = self.sessions.list();
        let session = sessions.into_iter().find(|s| s.volume_id == req.volume_id);

        let Some(s) = session else {
            let e = ChvError::NotFound {
                resource: "session".to_string(),
                id: req.volume_id.clone(),
            };
            return Ok(Response::new(e.to_proto_result()));
        };

        let policy = Self::map_device_policy(req.policy);

        if let Err(e) = self
            .backend
            .set_device_policy(&s.volume_id, s.backend_handle(), &policy)
            .await
        {
            return Ok(Response::new(e.to_proto_result()));
        }

        Ok(Response::new(Self::ok_result()))
    }

    async fn trigger_disk_migration(
        &self,
        request: Request<proto::TriggerDiskMigrationRequest>,
    ) -> Result<Response<proto::TriggerDiskMigrationResponse>, Status> {
        self.metrics
            .increment_counter("stord_trigger_disk_migration_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));

        if req.volume_id.is_empty() {
            return Ok(Response::new(proto::TriggerDiskMigrationResponse {
                result: Some(
                    ChvError::InvalidArgument {
                        field: "volume_id".to_string(),
                        reason: "volume_id must not be empty".to_string(),
                    }
                    .to_proto_result(),
                ),
                migration_id: String::new(),
                // No migration started — no mode to echo.
                pause_first: false,
            }));
        }

        if let Err(e) = self.check_migration_dest_allowlist(&req.dest_endpoint) {
            return Ok(Response::new(proto::TriggerDiskMigrationResponse {
                result: Some(e.to_proto_result()),
                migration_id: String::new(),
                // No migration started — no mode to echo.
                pause_first: false,
            }));
        }

        // Find the session for this volume+handle
        let session = self.sessions.get(&req.volume_id, &req.attachment_handle);
        let Some(session) = session else {
            return Ok(Response::new(proto::TriggerDiskMigrationResponse {
                result: Some(
                    ChvError::NotFound {
                        resource: "session".to_string(),
                        id: format!("{}/{}", req.volume_id, req.attachment_handle),
                    }
                    .to_proto_result(),
                ),
                migration_id: String::new(),
                // No migration started — no mode to echo.
                pause_first: false,
            }));
        };

        let backend_handle = session.backend_handle().to_string();
        // Verify volume health before starting migration
        match self
            .backend
            .health(&session.volume_id, &backend_handle)
            .await
        {
            Ok(h) if h.status == "error" => {
                return Ok(Response::new(proto::TriggerDiskMigrationResponse {
                    result: Some(
                        ChvError::BackendUnavailable {
                            backend: "stord".to_string(),
                            reason: format!(
                                "volume {} is unhealthy: {}",
                                req.volume_id, h.last_error
                            ),
                        }
                        .to_proto_result(),
                    ),
                    migration_id: String::new(),
                    // No migration started — no mode to echo.
                    pause_first: false,
                }));
            }
            Err(e) => {
                return Ok(Response::new(proto::TriggerDiskMigrationResponse {
                    result: Some(e.to_proto_result()),
                    migration_id: String::new(),
                    // No migration started — no mode to echo.
                    pause_first: false,
                }));
            }
            _ => {}
        }

        let migration_id = format!(
            "dm-{}-{}",
            req.volume_id,
            uuid::Uuid::new_v4()
                .to_string()
                .split('-')
                .next()
                .unwrap_or("x")
        );

        // The returned pause receiver is deliberately kept alive inside
        // the spawned sender future (see below): a tokio watch channel
        // with zero receivers is closed, and `pause_tx.send` from
        // `ResumeDiskMigration` would fail while the sender has not yet
        // reached its pause gate — the multi-volume staggered case
        // (issue #394 Option C review: the agent pauses and resumes ALL
        // volumes when the FIRST one requests the pause; a sibling still
        // connecting would abort the whole migration, and without a
        // latched value it would later deadlock at its own gate).
        // Holding one receiver open keeps `send` succeeding and the
        // value latched, so a sender that subscribes late sees the pause
        // already signaled and proceeds immediately.
        //
        // The guard drops when the sender future exits — by which point
        // the task is terminal (every non-panic exit sets
        // Completed/Failed before returning; a panicking future skips
        // the marking and leaves the pre-fix behavior: a loud resume
        // error) — and `resume_disk_migration` treats a failed send on
        // a terminal task as a benign no-op (#582).
        let (task, pause_rx) = MigrationTask::new_with_journal(
            req.volume_id.clone(),
            backend_handle.clone(),
            req.dest_endpoint.clone(),
            migration_id.clone(),
            req.pause_first,
            self.migration_journal.clone(),
        );

        // Update initial total_bytes from volume size
        let volume_size = match self
            .backend
            .volume_size(&req.volume_id, &backend_handle)
            .await
        {
            Ok(size) => size,
            Err(e) => {
                return Ok(Response::new(proto::TriggerDiskMigrationResponse {
                    result: Some(e.to_proto_result()),
                    migration_id: String::new(),
                    // No migration started — no mode to echo.
                    pause_first: false,
                }));
            }
        };
        // Issue #663 MEDIUM-2: best-effort source-side cross-check. The
        // destination is the authority (it verifies the HMAC), but decoding
        // the already-minted token here catches a size mismatch before we
        // open the peer stream and lets the operator see both numbers. The
        // claims are NOT trusted — this is diagnostics only.
        if !req.migration_authorization.is_empty() {
            match MigrationTokenCodec::decode_claims_unverified(&req.migration_authorization) {
                Ok(claims) if claims.size_bytes != volume_size => {
                    return Ok(Response::new(proto::TriggerDiskMigrationResponse {
                        result: Some(
                            ChvError::InvalidArgument {
                                field: "migration_authorization".to_string(),
                                reason: format!(
                                    "size mismatch for volume {}: token authorizes {} bytes, \
                                     source backend reports {} bytes; refusing to start a \
                                     migration the destination would reject",
                                    req.volume_id, claims.size_bytes, volume_size
                                ),
                            }
                            .to_proto_result(),
                        ),
                        migration_id: String::new(),
                        pause_first: false,
                    }));
                }
                Ok(claims) if claims.volume_id != req.volume_id => {
                    return Ok(Response::new(proto::TriggerDiskMigrationResponse {
                        result: Some(
                            ChvError::InvalidArgument {
                                field: "migration_authorization".to_string(),
                                reason: format!(
                                    "volume mismatch: token authorizes {:?}, trigger is for {:?}",
                                    claims.volume_id, req.volume_id
                                ),
                            }
                            .to_proto_result(),
                        ),
                        migration_id: String::new(),
                        pause_first: false,
                    }));
                }
                Ok(_) => {}
                Err(error) => {
                    // Malformed/older tokens are left for the destination's
                    // full verifier to reject with the authoritative error.
                    tracing::warn!(
                        volume_id = %req.volume_id,
                        error = %error,
                        "could not preflight-decode migration authorization; destination will verify"
                    );
                }
            }
        }

        if let Err(e) = task
            .checkpoint(|state| {
                state.total_bytes = volume_size;
            })
            .await
        {
            tracing::error!(
                migration_id = %migration_id,
                volume_id = %req.volume_id,
                error = %e,
                "failed to persist initial disk migration task state; refusing to start"
            );
            task.disable_journal();
            if let Err(remove_error) = self.migration_journal.remove_source(&migration_id).await {
                tracing::error!(
                    migration_id = %migration_id,
                    volume_id = %req.volume_id,
                    error = %remove_error,
                    "failed to remove initial disk migration journal record after checkpoint failure; startup recovery will handle any stale active record"
                );
            }
            return Ok(Response::new(proto::TriggerDiskMigrationResponse {
                result: Some(e.to_proto_result()),
                migration_id: String::new(),
                pause_first: false,
            }));
        }

        // Ensure dirty tracking is enabled before the sender reads the
        // bitmap. This also covers sessions hydrated from the SQLite store
        // after a stord restart (their trackers are not recreated by open).
        if let Err(e) = self
            .backend
            .enable_dirty_tracking(&req.volume_id, &backend_handle, volume_size)
            .await
        {
            tracing::warn!(
                volume_id = %req.volume_id,
                handle = %req.attachment_handle,
                error = %e,
                "failed to enable dirty tracking before migration"
            );
        }

        self.migration_tasks
            .insert(migration_id.clone(), task.clone());

        let backend = self.backend.clone();
        let tls_config = self.migration_tls.clone();
        let endpoint = req.dest_endpoint.clone();
        let volume_id = req.volume_id.clone();
        let handle = backend_handle.clone();
        let migration_authorization = req.migration_authorization.clone();
        let tasks = self.migration_tasks.clone();
        let mig_id = migration_id.clone();
        // Issue #394 Option C: the opt-in stop-the-world mode threads from
        // the trigger request into the sender.
        let req_pause_first = req.pause_first;
        // Surface the destination's initial handshake/admission result to
        // the agent synchronously (issue #663 follow-up). A rejected
        // admission never consumes the token, so the agent can retry the
        // same trigger after capacity frees.
        let (handshake_tx, handshake_rx) = tokio::sync::oneshot::channel();
        let task_for_spawn = task.clone();

        tokio::spawn(async move {
            // Keep the pause channel open for this migration's lifetime
            // (see the comment at the `MigrationTask::new` call): the
            // sender subscribes to `pause_tx` only when it reaches a
            // pause gate, and a resume arriving before that must latch,
            // not fail.
            let _pause_channel_guard = pause_rx;

            tracing::info!(
                migration_id = %mig_id,
                volume_id = %volume_id,
                dest_endpoint = %endpoint,
                "starting disk migration background task"
            );

            let task_clone = task_for_spawn.clone();
            let result = start_migration_to_peer(
                endpoint,
                volume_id.clone(),
                handle,
                backend,
                tls_config,
                Some(task_clone),
                migration_authorization,
                req_pause_first,
                Some(handshake_tx),
                // Default bound (30 s) for the FinalizeAck wait; operators
                // can tune it in a later config PR.
                None,
            )
            .await;

            if let Err(ref e) = result {
                tracing::error!(
                    migration_id = %mig_id,
                    volume_id = %volume_id,
                    error = %e,
                    "disk migration background task failed"
                );
                if let Err(persist_error) = task_for_spawn.fail(e.to_string()).await {
                    tracing::error!(
                        migration_id = %mig_id,
                        volume_id = %volume_id,
                        error = %persist_error,
                        "failed to persist terminal disk migration failure"
                    );
                }
            } else {
                tracing::info!(
                    migration_id = %mig_id,
                    volume_id = %volume_id,
                    "disk migration background task completed"
                );
            }

            // Keep the task record for a short while so status queries can read it.
            // A future enhancement could expire old entries.
            let _ = tasks;
        });

        // Wait for the destination's initial handshake: either the
        // receiving volume was authorized, admitted, and created
        // (`MigrationReady`), or the destination rejected the stream. The
        // rejection is returned as the gRPC status so the agent's
        // `RESOURCE_EXHAUSTED` retry can fire. Anything after readiness
        // remains asynchronous through the migration task, as before.
        match tokio::time::timeout(self.trigger_handshake_timeout, handshake_rx).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(status))) => {
                tracing::warn!(
                    migration_id = %migration_id,
                    volume_id = %req.volume_id,
                    code = ?status.code(),
                    %status,
                    "destination rejected the migration before readiness; returning the \
                     status synchronously so the agent can retry when appropriate"
                );
                // The agent never saw this migration id; do not leave a
                // phantom task/journal record behind for status queries or
                // restart recovery. Disable journal writes before removal so a
                // racing sender persist cannot resurrect the record.
                task.disable_journal();
                self.migration_tasks.remove(&migration_id);
                if let Err(e) = self.migration_journal.remove_source(&migration_id).await {
                    tracing::error!(
                        migration_id = %migration_id,
                        error = %e,
                        "failed to remove rejected migration journal record"
                    );
                }
                return Err(status);
            }
            Ok(Err(_)) => {
                tracing::error!(
                    migration_id = %migration_id,
                    volume_id = %req.volume_id,
                    "migration task ended before reporting the destination handshake result"
                );
                task.disable_journal();
                self.migration_tasks.remove(&migration_id);
                if let Err(e) = self.migration_journal.remove_source(&migration_id).await {
                    tracing::error!(
                        migration_id = %migration_id,
                        error = %e,
                        "failed to remove rejected migration journal record"
                    );
                }
                return Err(Status::internal(
                    "migration task ended before reporting the destination handshake result",
                ));
            }
            Err(_) => {
                // Bounded wait elapsed. The destination may still be
                // creating a large receiving volume or the path may be
                // slow. Preserve the prior semantics: report the migration
                // as started and let the background task finish. A later
                // admission failure then surfaces only as a failed task,
                // not as a synchronous retryable status.
                tracing::warn!(
                    migration_id = %migration_id,
                    volume_id = %req.volume_id,
                    timeout_secs = self.trigger_handshake_timeout.as_secs_f64(),
                    "destination handshake did not complete within the trigger bound; \
                     returning success and leaving the migration in the background"
                );
            }
        }

        Ok(Response::new(proto::TriggerDiskMigrationResponse {
            result: Some(Self::ok_result()),
            migration_id,
            // Issue #582 (T=0 skew guard): echo the requested mode so
            // the agent can detect a version-skewed stord that would
            // otherwise silently ignore `pause_first` (proto3 drops
            // unknown request fields).
            pause_first: req_pause_first,
        }))
    }

    async fn get_disk_migration_status(
        &self,
        request: Request<proto::GetDiskMigrationStatusRequest>,
    ) -> Result<Response<proto::GetDiskMigrationStatusResponse>, Status> {
        let req = request.into_inner();
        let task = self.migration_tasks.get(&req.migration_id);

        let Some(task) = task else {
            return Ok(Response::new(proto::GetDiskMigrationStatusResponse {
                result: Some(
                    ChvError::NotFound {
                        resource: "migration".to_string(),
                        id: req.migration_id.clone(),
                    }
                    .to_proto_result(),
                ),
                phase: proto::get_disk_migration_status_response::Phase::Pending as i32,
                convergence_round: 0,
                dirty_blocks_remaining: 0,
                bytes_transferred: 0,
                total_bytes: 0,
                needs_vm_pause: false,
                error_message: "migration not found".to_string(),
            }));
        };

        let state = task.state.read().await;
        let phase = match state.phase {
            MigrationPhase::Pending => proto::get_disk_migration_status_response::Phase::Pending,
            MigrationPhase::BulkCopy => proto::get_disk_migration_status_response::Phase::BulkCopy,
            MigrationPhase::DirtySync => {
                proto::get_disk_migration_status_response::Phase::DirtySync
            }
            MigrationPhase::PausedPreCopy => {
                proto::get_disk_migration_status_response::Phase::PausedPreCopy
            }
            MigrationPhase::PausedFinalSync => {
                proto::get_disk_migration_status_response::Phase::PausedFinalSync
            }
            MigrationPhase::Completed => {
                proto::get_disk_migration_status_response::Phase::Completed
            }
            MigrationPhase::Failed => proto::get_disk_migration_status_response::Phase::Failed,
        };

        Ok(Response::new(proto::GetDiskMigrationStatusResponse {
            result: Some(Self::ok_result()),
            phase: phase as i32,
            convergence_round: state.convergence_round,
            dirty_blocks_remaining: state.dirty_blocks_remaining,
            bytes_transferred: state.bytes_transferred,
            total_bytes: state.total_bytes,
            needs_vm_pause: state.needs_vm_pause,
            error_message: state.error_message.clone(),
        }))
    }

    async fn resume_disk_migration(
        &self,
        request: Request<proto::ResumeDiskMigrationRequest>,
    ) -> Result<Response<proto::ResumeDiskMigrationResponse>, Status> {
        let req = request.into_inner();
        let task = self.migration_tasks.get(&req.migration_id);

        let Some(task) = task else {
            return Ok(Response::new(proto::ResumeDiskMigrationResponse {
                result: Some(
                    ChvError::NotFound {
                        resource: "migration".to_string(),
                        id: req.migration_id.clone(),
                    }
                    .to_proto_result(),
                ),
            }));
        };

        if req.vm_paused {
            if let Err(e) = task.pause_tx.send(true) {
                // The pause channel's receiver lives exactly as long as
                // the spawned sender future (`_pause_channel_guard`,
                // #578), and every non-panic exit of that future sets a
                // terminal phase before it returns — so a failed send
                // means the migration already finished. A resume racing
                // completion is a benign no-op, not an error (#582
                // review residue): erroring here made the agent's
                // resume-all abort a migration that had in fact
                // succeeded. (A panicking future skips the terminal
                // marking; that resume then errors, as before.)
                let state = task.state.read().await;
                if matches!(
                    state.phase,
                    MigrationPhase::Completed | MigrationPhase::Failed
                ) {
                    tracing::info!(
                        migration_id = %req.migration_id,
                        phase = ?state.phase,
                        "resume for terminal migration treated as a no-op"
                    );
                    return Ok(Response::new(proto::ResumeDiskMigrationResponse {
                        result: Some(Self::ok_result()),
                    }));
                }
                tracing::warn!(
                    migration_id = %req.migration_id,
                    error = %e,
                    "failed to send vm_paused signal to migration task"
                );
                return Ok(Response::new(proto::ResumeDiskMigrationResponse {
                    result: Some(
                        ChvError::Internal {
                            reason: format!("failed to resume migration: {e}"),
                        }
                        .to_proto_result(),
                    ),
                }));
            }
            tracing::info!(
                migration_id = %req.migration_id,
                "sent vm_paused signal to migration task"
            );
        }

        Ok(Response::new(proto::ResumeDiskMigrationResponse {
            result: Some(Self::ok_result()),
        }))
    }

    /// E08: start the offline local→nfs copy. The expensive setup (source
    /// open, temp creation) runs before this returns so the caller sees typed
    /// refusals synchronously; the byte loop and digesting continue in the
    /// background and are polled through `GetVolumeCopyStatus`.
    async fn copy_volume(
        &self,
        request: Request<proto::CopyVolumeRequest>,
    ) -> Result<Response<proto::CopyVolumeResponse>, Status> {
        self.metrics.increment_counter("stord_copy_volume_total");
        let mut req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));

        // D-E08-6: hold the same per-volume mutation gate as OpenVolume/
        // DestroyVolume across the session check, witness acquisition, source
        // open, and copy-session insertion so a racing OpenVolume cannot slip
        // an ordinary session in between the check and the fence insert.
        let _mutation_guard = self.sessions.mutation_guard(&req.volume_id).await;

        let source = match Self::map_backend_locator(req.source.take()) {
            Ok(locator) => locator,
            Err(error) => return Ok(Response::new(copy_volume_error(&req, &error))),
        };
        let dest = match Self::map_backend_locator(req.dest.take()) {
            Ok(locator) => locator,
            Err(error) => return Ok(Response::new(copy_volume_error(&req, &error))),
        };

        if let Err(error) = self.check_allowlist(&source.backend_class) {
            return Ok(Response::new(copy_volume_error(&req, &error)));
        }
        if let Err(error) = self.check_allowlist(&dest.backend_class) {
            return Ok(Response::new(copy_volume_error(&req, &error)));
        }
        if matches!(
            source.backend_class.as_str(),
            "local" | "local-file" | "localdisk"
        ) {
            if let Err(error) = self.check_path_allowlist(&source.locator) {
                return Ok(Response::new(copy_volume_error(&req, &error)));
            }
        }

        // Idempotency first. A repeated copy_id reports the recorded status
        // and must not re-adjudicate sessions, lease authority, or freshness:
        // once the copy committed, the CP legitimately closes the copy session
        // and attaches the volume normally, so a lost-response retry would
        // otherwise hit the non-copy session gate below and turn a success
        // into `VOLUME_MIGRATION_IN_PROGRESS`.
        if let Some(existing) = self.volume_copies.get(&req.copy_id) {
            if existing.volume_id != req.volume_id {
                let error = ChvError::InvalidArgument {
                    field: "copy_id".to_string(),
                    reason: format!(
                        "copy_id '{}' belongs to volume '{}', not '{}'",
                        req.copy_id, existing.volume_id, req.volume_id
                    ),
                };
                return Ok(Response::new(copy_volume_error(&req, &error)));
            }
            return Ok(Response::new(volume_copy::copy_response(&existing).await));
        }

        // The CP detaches the volume before the copy; anything still open
        // under a non-copy session is a stale attach and must be resolved
        // before stord starts reading the source. Inspect every session for
        // the volume so an arbitrary iteration order cannot hide one.
        if let Some(session) = self.sessions.list().into_iter().find(|session| {
            session.volume_id == req.volume_id && session.export_kind != "volume-copy"
        }) {
            let error = ChvError::Conflict {
                resource: format!("{}: volume already open", volume_copy::IN_PROGRESS_CODE),
                id: format!("{} (handle {})", req.volume_id, session.attachment_handle),
            };
            return Ok(Response::new(copy_volume_error(&req, &error)));
        }

        if let Err(error) = acquire_copy_export_witness(
            &*self.backend,
            &dest,
            req.dest_lease.as_ref(),
            &req.volume_id,
        )
        .await
        {
            return Ok(Response::new(copy_volume_error(&req, &error)));
        }

        let copy_request = CopyRequest {
            volume_id: req.volume_id.clone(),
            copy_id: req.copy_id.clone(),
            source,
            dest,
            dest_lease: req.dest_lease.clone(),
            options: req.options.clone().unwrap_or_default(),
        };

        match volume_copy::start_copy(
            self.backend.clone(),
            self.sessions.clone(),
            self.volume_copies.clone(),
            &self.runtime_dir,
            copy_request,
        )
        .await
        {
            Ok(response) => Ok(Response::new(response)),
            Err(error) => Ok(Response::new(copy_volume_error(&req, &error))),
        }
    }

    async fn get_volume_copy_status(
        &self,
        request: Request<proto::GetVolumeCopyStatusRequest>,
    ) -> Result<Response<proto::GetVolumeCopyStatusResponse>, Status> {
        let req = request.into_inner();
        match volume_copy::get_status(&self.volume_copies, &req.copy_id).await {
            Some(status) => Ok(Response::new(proto::GetVolumeCopyStatusResponse {
                result: Some(Self::ok_result()),
                status: Some(status),
            })),
            None => {
                let error = ChvError::NotFound {
                    resource: "volume copy".to_string(),
                    id: req.copy_id,
                };
                Ok(Response::new(proto::GetVolumeCopyStatusResponse {
                    result: Some(error.to_proto_result()),
                    status: None,
                }))
            }
        }
    }

    async fn cancel_volume_copy(
        &self,
        request: Request<proto::CancelVolumeCopyRequest>,
    ) -> Result<Response<proto::Result>, Status> {
        let req = request.into_inner();
        match volume_copy::cancel_copy(&self.volume_copies, &req.copy_id).await {
            Ok(()) => Ok(Response::new(Self::ok_result())),
            Err(error) => Ok(Response::new(error.to_proto_result())),
        }
    }

    /// D-E08-9: the control plane asks stord to rename the verified temp into
    /// its final path. stord owns the export (ADR-004); the CP journals the
    /// locator switch only after this returns.
    async fn commit_volume_copy(
        &self,
        request: Request<proto::CommitVolumeCopyRequest>,
    ) -> Result<Response<proto::CommitVolumeCopyResponse>, Status> {
        let mut req = request.into_inner();
        let copy_id = req.copy_id.clone();
        let respond = |result: proto::Result, absolute_path: String| {
            Ok(Response::new(proto::CommitVolumeCopyResponse {
                result: Some(result),
                copy_id: copy_id.clone(),
                absolute_path,
            }))
        };
        let final_locator = match Self::map_backend_locator(req.final_dest.take()) {
            Ok(locator) => locator,
            Err(error) => return respond(error.to_proto_result(), String::new()),
        };
        if let Err(error) = self.check_allowlist(&final_locator.backend_class) {
            return respond(error.to_proto_result(), String::new());
        }
        match volume_copy::commit_copy(
            &*self.backend,
            &self.volume_copies,
            &copy_id,
            &final_locator,
            &req.volume_id,
            &req.temp_locator,
            &req.expected_digest,
        )
        .await
        {
            Ok(path) => respond(Self::ok_result(), path.to_string_lossy().into_owned()),
            Err(error) => respond(error.to_proto_result(), String::new()),
        }
    }

    /// E08 reaper: reclaim a copy's temp. The control plane journals the
    /// absolute locator the agent reported; stord validates it and unlinks.
    async fn destroy_volume_copy(
        &self,
        request: Request<proto::DestroyVolumeCopyRequest>,
    ) -> Result<Response<proto::Result>, Status> {
        let mut req = request.into_inner();
        let temp = match Self::map_backend_locator(req.temp.take()) {
            Ok(locator) => locator,
            Err(error) => return Ok(Response::new(error.to_proto_result())),
        };
        if let Err(error) = self.check_allowlist(&temp.backend_class) {
            return Ok(Response::new(error.to_proto_result()));
        }
        match volume_copy::destroy_copy_temp(
            &*self.backend,
            &self.volume_copies,
            &self.sessions,
            &req.volume_id,
            &req.copy_id,
            &temp,
        )
        .await
        {
            Ok(()) => Ok(Response::new(Self::ok_result())),
            Err(error) => Ok(Response::new(error.to_proto_result())),
        }
    }

    async fn import_image(
        &self,
        request: Request<tonic::Streaming<proto::ImportImageRequest>>,
    ) -> Result<Response<proto::ImportImageResponse>, Status> {
        self.metrics.increment_counter("stord_import_image_total");
        let stream = request.into_inner();
        let backend_id = self.backend.backend_id();
        match crate::image::import_image(
            backend_id,
            &self.runtime_dir,
            self.store.as_deref(),
            stream,
        )
        .await
        {
            Ok(imported) => Ok(Response::new(proto::ImportImageResponse {
                result: Some(Self::ok_result()),
                image_id: imported.image_id,
                format: imported.format,
                size_bytes: imported.size_bytes,
                sha256: imported.sha256,
                absolute_path: imported.absolute_path,
                replayed: imported.replayed,
            })),
            Err(error) => Ok(Response::new(proto::ImportImageResponse {
                result: Some(error.to_proto_result()),
                image_id: String::new(),
                format: String::new(),
                size_bytes: 0,
                sha256: String::new(),
                absolute_path: String::new(),
                replayed: false,
            })),
        }
    }

    async fn delete_image(
        &self,
        request: Request<proto::DeleteImageRequest>,
    ) -> Result<Response<proto::DeleteImageResponse>, Status> {
        self.metrics.increment_counter("stord_delete_image_total");
        let req = request.into_inner();
        let backend_id = self.backend.backend_id();
        match crate::image::delete_image(
            backend_id,
            &self.runtime_dir,
            self.store.as_deref(),
            req.meta.as_ref(),
            &req.image_id,
        )
        .await
        {
            Ok(deleted) => Ok(Response::new(proto::DeleteImageResponse {
                result: Some(Self::ok_result()),
                image_id: deleted.image_id,
                existed: deleted.existed,
                deleted: deleted.deleted,
                replayed: deleted.replayed,
                absolute_path: deleted.absolute_path,
            })),
            Err(error) => Ok(Response::new(proto::DeleteImageResponse {
                result: Some(error.to_proto_result()),
                image_id: req.image_id,
                existed: false,
                deleted: false,
                replayed: false,
                absolute_path: String::new(),
            })),
        }
    }
}

/// Refuse an `nfs` copy destination that carries no usable CP grant, then
/// write the export witness exactly like `OpenVolume` does (default mode).
/// The CP row remains the arbiter; the witness only fences a stale view.
async fn acquire_copy_export_witness<B: StorageBackend>(
    backend: &B,
    locator: &BackendLocator,
    grant: Option<&proto::VolumeLeaseGrant>,
    volume_id: &str,
) -> Result<(), ChvError> {
    if locator.backend_class != "nfs" {
        return Ok(());
    }
    // The witness lives on the export. Prove the mount is still the expected
    // one before writing `.chv/leases`, or a stale mount would record a lease
    // on the wrong filesystem.
    backend.verify_export(locator).await?;
    let grant = match grant {
        Some(grant) if grant.lease_epoch > 0 && !grant.lease_holder_node_id.trim().is_empty() => {
            grant
        }
        _ => return Err(lease_witness::missing_grant(volume_id)),
    };
    if grant.lease_operation_id.trim().is_empty() {
        return Err(ChvError::InvalidArgument {
            field: "dest_lease.lease_operation_id".to_string(),
            reason: "NFS_LEASE_INVALID: class nfs copy requires a non-empty lease operation id"
                .to_string(),
        });
    }

    let witness = LeaseWitness::resolve(locator)?;
    witness
        .acquire(
            &LeaseGrant {
                volume_id: volume_id.to_string(),
                holder_node_id: grant.lease_holder_node_id.clone(),
                operation_id: grant.lease_operation_id.clone(),
                epoch: grant.lease_epoch,
                expires_unix_ms: grant.lease_expires_unix_ms,
            },
            chv_common::now_unix_ms(),
        )
        .await?;
    Ok(())
}

fn copy_volume_error(
    req: &proto::CopyVolumeRequest,
    error: &ChvError,
) -> proto::CopyVolumeResponse {
    proto::CopyVolumeResponse {
        result: Some(error.to_proto_result()),
        copy_id: req.copy_id.clone(),
        volume_id: req.volume_id.clone(),
        attachment_handle: String::new(),
        status: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chv_stord_backends::LocalFileBackend;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn make_service(
        runtime_dir: &std::path::Path,
        allowlist: Vec<PathBuf>,
    ) -> StorageServiceImpl<LocalFileBackend> {
        let backend = Arc::new(LocalFileBackend::new(runtime_dir.to_path_buf()));
        StorageServiceImpl::new(
            backend,
            Arc::new(SessionTable::new()),
            Arc::new(Metrics::new()),
            runtime_dir.to_path_buf(),
            vec!["local".to_string()],
            allowlist,
            vec![],
            vec![],
            None,
        )
    }

    /// #967 review: production erases the selected backend to
    /// `Box<dyn StorageBackend>` before building the service. Direct
    /// construction would hide a missing forwarding impl, so this exercises
    /// the real `chv-stord` shape.
    fn make_boxed_service(
        runtime_dir: &std::path::Path,
        allowlist: Vec<PathBuf>,
    ) -> StorageServiceImpl<Box<dyn StorageBackend>> {
        let backend: Box<dyn StorageBackend> =
            Box::new(LocalFileBackend::new(runtime_dir.to_path_buf()));
        StorageServiceImpl::new(
            Arc::new(backend),
            Arc::new(SessionTable::new()),
            Arc::new(Metrics::new()),
            runtime_dir.to_path_buf(),
            vec!["local".to_string()],
            allowlist,
            vec![],
            vec![],
            None,
        )
    }

    /// #990: the read-only stat handler reports absence as a successful
    /// observation and creates nothing.
    #[tokio::test]
    async fn stat_volume_reports_absent_without_creating() {
        let dir = tempfile::tempdir().unwrap();
        let svc = make_service(dir.path(), vec![dir.path().to_path_buf()]);
        let resp = proto::storage_service_server::StorageService::stat_volume(
            &svc,
            Request::new(proto::StatVolumeRequest {
                volume_id: "vol-stat-absent".to_string(),
                locator: "vol-stat-absent.img".to_string(),
                backend_class: "local".to_string(),
            }),
        )
        .await
        .unwrap()
        .into_inner();
        assert!(!resp.exists);
        assert!(!resp.part_in_flight);
        assert_eq!(resp.size_bytes, 0);
        assert_eq!(resp.result.unwrap().error_code, ErrorCode::OK.to_string());
        assert!(
            std::fs::read_dir(dir.path()).unwrap().next().is_none(),
            "stat_volume must not create the carrier"
        );
    }

    /// #1014: production erases the selected backend to
    /// `Box<dyn StorageBackend>` (`chv-stord`). The blanket impl must forward
    /// both `supports_artifact_stat` and `stat_artifact`; otherwise the
    /// handler's capability gate refuses every local-class probe even though
    /// the concrete backend supports it.
    #[tokio::test]
    async fn stat_volume_reports_absent_through_a_boxed_backend() {
        let dir = tempfile::tempdir().unwrap();
        let svc = make_boxed_service(dir.path(), vec![dir.path().to_path_buf()]);
        let resp = proto::storage_service_server::StorageService::stat_volume(
            &svc,
            Request::new(proto::StatVolumeRequest {
                volume_id: "vol-stat-boxed".to_string(),
                locator: "vol-stat-boxed.img".to_string(),
                backend_class: "local".to_string(),
            }),
        )
        .await
        .unwrap()
        .into_inner();
        let result = resp.result.expect("a stat response carries a typed result");
        assert_eq!(
            result.error_code,
            ErrorCode::OK.to_string(),
            "the boxed production shape must not refuse a supported class: {}",
            result.human_summary
        );
        assert!(!resp.exists);
        assert!(!resp.part_in_flight);
        assert_eq!(resp.size_bytes, 0);
        assert!(
            std::fs::read_dir(dir.path()).unwrap().next().is_none(),
            "the boxed probe must not create the carrier"
        );
    }

    /// #1014 review: the empty class is a local alias for the concrete
    /// backend, so the handler must route it through the path allowlist too.
    /// Without that, a `""` probe with an absolute locator would resolve
    /// verbatim (`LocalFileBackend::resolve_path`) and inspect a file outside
    /// the allowlist.
    #[tokio::test]
    async fn stat_volume_empty_class_absolute_locator_hits_the_path_allowlist() {
        let dir = tempfile::tempdir().unwrap();
        // The empty backend allowlist mirrors a deployment that does not pin
        // classes: `check_allowlist` then accepts `""`, so only the path gate
        // stands between an absolute locator and an arbitrary file.
        let backend: Box<dyn StorageBackend> =
            Box::new(LocalFileBackend::new(dir.path().to_path_buf()));
        let svc = StorageServiceImpl::new(
            Arc::new(backend),
            Arc::new(SessionTable::new()),
            Arc::new(Metrics::new()),
            dir.path().to_path_buf(),
            vec![],
            vec![dir.path().to_path_buf()],
            vec![],
            vec![],
            None,
        );
        let outside = dir.path().parent().unwrap().join("outside-allowlist.img");
        let resp = proto::storage_service_server::StorageService::stat_volume(
            &svc,
            Request::new(proto::StatVolumeRequest {
                volume_id: "vol-stat-empty-class".to_string(),
                locator: outside.to_string_lossy().into_owned(),
                backend_class: String::new(),
            }),
        )
        .await
        .unwrap()
        .into_inner();
        let result = resp.result.expect("a stat response carries a typed result");
        assert_eq!(
            result.error_code,
            ErrorCode::ACCESS_DENIED.to_string(),
            "an empty-class absolute locator must be refused by the allowlist: {}",
            result.human_summary
        );
        assert!(!resp.exists);
        assert!(
            std::fs::read_dir(dir.path()).unwrap().next().is_none(),
            "the refused probe must not create the carrier"
        );
    }

    /// #990: a backend that does not implement artifact stat returns a typed
    /// capability refusal, never `NOT_FOUND`.
    #[tokio::test]
    async fn stat_volume_unsupported_class_is_a_typed_refusal_not_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, _backend) = make_witness_service(dir.path());
        let resp = proto::storage_service_server::StorageService::stat_volume(
            &svc,
            Request::new(proto::StatVolumeRequest {
                volume_id: "vol-stat-unsupported".to_string(),
                locator: "/definitely/not/local.img".to_string(),
                backend_class: "local".to_string(),
            }),
        )
        .await
        .unwrap()
        .into_inner();
        let result = resp.result.expect("a refusal carries a typed result");
        assert_ne!(result.error_code, ErrorCode::OK.to_string());
        assert_ne!(
            result.error_code,
            ErrorCode::NOT_FOUND.to_string(),
            "an unsupported backend is a capability refusal, not a missing artifact"
        );
        assert!(
            result.human_summary.contains("not supported"),
            "the refusal must name the unsupported capability: {}",
            result.human_summary
        );
        assert!(!resp.exists);
        assert!(!resp.part_in_flight);
    }

    /// #983: a sessionless `nfs` volume that recently refused a write for
    /// capacity reports `degraded` instead of the session-only `unknown`
    /// fallback; a volume with no observation keeps that fallback.
    #[tokio::test]
    async fn sessionless_volume_reports_a_recorded_capacity_degradation() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(LocalFileBackend::new(dir.path().to_path_buf()));
        let svc = StorageServiceImpl::new(
            backend.clone(),
            Arc::new(SessionTable::new()),
            Arc::new(Metrics::new()),
            dir.path().to_path_buf(),
            vec!["local".to_string(), "nfs".to_string()],
            vec![],
            vec![],
            vec![],
            None,
        );

        // Drive a real mid-copy ENOSPC through the backend: the source is a
        // local file, the `.part` destination is `/dev/full`, and the volume
        // is registered as the `nfs` class so the refusal carries the
        // contract's `NFS_CAPACITY_EXHAUSTED` code.
        std::fs::write(dir.path().join("vol.img"), b"tenant data").unwrap();
        let part = dir
            .path()
            .join(format!(".vol-1-snap1.img.{}.part", std::process::id()));
        std::os::unix::fs::symlink("/dev/full", &part).unwrap();
        backend.note_volume_class("vol-1", "nfs").await;
        let ownership = chv_common::AttachmentOwnership {
            vm_id: "vm-1".to_string(),
            operation_id: None,
            requester: None,
        };
        backend
            .prepare_snapshot("vol-1", "local-vol-1-vol.img", ownership, "snap1")
            .await
            .expect_err("the /dev/full copy must fail");

        let degraded = proto::storage_service_server::StorageService::get_volume_health(
            &svc,
            Request::new(proto::VolumeHealthRequest {
                volume_id: "vol-1".to_string(),
            }),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(degraded.health_status, "degraded");
        assert_eq!(degraded.backend_state, "degraded");
        assert!(degraded.last_error.contains("NFS_CAPACITY_EXHAUSTED:"));

        let unknown = proto::storage_service_server::StorageService::get_volume_health(
            &svc,
            Request::new(proto::VolumeHealthRequest {
                volume_id: "vol-2".to_string(),
            }),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(unknown.health_status, "unknown");
        assert_eq!(unknown.backend_state, "closed");
        assert!(unknown.last_error.is_empty());
    }

    #[test]
    fn empty_allowlist_passes_everything() {
        let dir = tempfile::tempdir().unwrap();
        let svc = make_service(dir.path(), vec![]);
        // No allowlist configured: the check is a no-op (existing behavior).
        assert!(svc.check_path_allowlist("../../etc/passwd").is_ok());
        assert!(svc.check_path_allowlist("vol.img").is_ok());
    }

    #[test]
    fn relative_locator_resolving_outside_allowlist_rejected() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("allowed")).unwrap();
        std::fs::create_dir_all(dir.path().join("other")).unwrap();
        let svc = make_service(dir.path(), vec![dir.path().join("allowed")]);
        // Previously relative locators skipped the allowlist entirely; they
        // must now resolve against runtime_dir and be verified.
        assert!(svc.check_path_allowlist("other/vol.img").is_err());
    }

    #[test]
    fn relative_locator_resolving_inside_allowlist_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let allowed = dir.path().join("allowed");
        std::fs::create_dir_all(&allowed).unwrap();
        let svc = make_service(dir.path(), vec![allowed]);
        assert!(svc.check_path_allowlist("allowed/vol.img").is_ok());
    }

    #[test]
    fn dot_dot_locator_rejected() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("allowed")).unwrap();
        let svc = make_service(dir.path(), vec![dir.path().to_path_buf()]);
        assert!(svc.check_path_allowlist("../escape.img").is_err());
        assert!(svc.check_path_allowlist("allowed/../escape.img").is_err());
        let abs = dir
            .path()
            .join("allowed/../escape.img")
            .to_string_lossy()
            .to_string();
        assert!(svc.check_path_allowlist(&abs).is_err());
    }

    #[test]
    fn dot_component_locator_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let svc = make_service(dir.path(), vec![dir.path().to_path_buf()]);
        assert!(svc.check_path_allowlist("./vol.img").is_err());
        assert!(svc.check_path_allowlist("sub/./vol.img").is_err());
    }

    #[test]
    fn absolute_locator_inside_allowlist_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let allowed = dir.path().join("allowed");
        std::fs::create_dir_all(&allowed).unwrap();
        let disk = allowed.join("disk.img");
        std::fs::write(&disk, b"disk").unwrap();
        let svc = make_service(dir.path(), vec![allowed]);
        assert!(svc.check_path_allowlist(disk.to_str().unwrap()).is_ok());
    }

    #[test]
    fn absolute_locator_outside_allowlist_rejected() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("allowed")).unwrap();
        std::fs::create_dir_all(dir.path().join("outside")).unwrap();
        let disk = dir.path().join("outside/disk.img");
        std::fs::write(&disk, b"disk").unwrap();
        let svc = make_service(dir.path(), vec![dir.path().join("allowed")]);
        assert!(svc.check_path_allowlist(disk.to_str().unwrap()).is_err());
    }

    #[test]
    fn symlink_escaping_allowlist_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let allowed = dir.path().join("allowed");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, allowed.join("link")).unwrap();
        std::fs::write(outside.join("disk.img"), b"disk").unwrap();
        let svc = make_service(dir.path(), vec![allowed.clone()]);
        let locator = allowed.join("link/disk.img");
        assert!(svc.check_path_allowlist(locator.to_str().unwrap()).is_err());
    }

    #[test]
    fn missing_file_with_parent_inside_allowlist_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let allowed = dir.path().join("allowed");
        std::fs::create_dir_all(&allowed).unwrap();
        let svc = make_service(dir.path(), vec![allowed.clone()]);
        // File does not exist yet; canonicalize must resolve the parent and
        // accept the not-yet-created volume file.
        let locator = allowed.join("new.img");
        assert!(svc.check_path_allowlist(locator.to_str().unwrap()).is_ok());
    }

    #[test]
    fn missing_file_with_missing_parent_inside_allowlist_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let allowed = dir.path().join("allowed");
        std::fs::create_dir_all(&allowed).unwrap();
        let svc = make_service(dir.path(), vec![allowed.clone()]);
        // Neither the file nor its parent directory exist yet.
        let locator = allowed.join("sub/new.img");
        assert!(svc.check_path_allowlist(locator.to_str().unwrap()).is_ok());
    }

    #[test]
    fn nonexistent_allowlist_prefix_uses_ancestor_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let allowed = dir.path().join("allowed").join("nested");
        // The allowlisted prefix itself does not exist yet; the check must
        // fall back to the canonical nearest ancestor and still accept.
        let svc = make_service(dir.path(), vec![allowed.clone()]);
        let locator = allowed.join("vol.img");
        assert!(svc.check_path_allowlist(locator.to_str().unwrap()).is_ok());
    }

    // ============================================================
    // #522 PR 1 (DP3) — the destroy primitive's API half
    // ============================================================

    fn destroy_request(volume_id: &str, locator: &str) -> proto::DestroyVolumeRequest {
        proto::DestroyVolumeRequest {
            meta: Some(proto::Meta {
                operation_id: "op-destroy".to_string(),
                request_unix_ms: 0,
            }),
            volume_id: volume_id.to_string(),
            backend: Some(proto::BackendLocator {
                backend_class: "local".to_string(),
                locator: locator.to_string(),
                options: Default::default(),
            }),
        }
    }

    fn prepare_snapshot_request(
        volume_id: &str,
        snapshot_name: &str,
    ) -> proto::PrepareSnapshotRequest {
        proto::PrepareSnapshotRequest {
            meta: Some(proto::Meta {
                operation_id: "op-snapshot".to_string(),
                request_unix_ms: 0,
            }),
            volume_id: volume_id.to_string(),
            snapshot_name: snapshot_name.to_string(),
        }
    }

    fn prepare_clone_request(volume_id: &str, clone_name: &str) -> proto::PrepareCloneRequest {
        proto::PrepareCloneRequest {
            meta: Some(proto::Meta {
                operation_id: "op-clone".to_string(),
                request_unix_ms: 0,
            }),
            volume_id: volume_id.to_string(),
            clone_name: clone_name.to_string(),
        }
    }

    fn restore_snapshot_request(
        volume_id: &str,
        snapshot_name: &str,
    ) -> proto::RestoreSnapshotRequest {
        proto::RestoreSnapshotRequest {
            meta: Some(proto::Meta {
                operation_id: "op-restore".to_string(),
                request_unix_ms: 0,
            }),
            volume_id: volume_id.to_string(),
            snapshot_name: snapshot_name.to_string(),
            require_detached: false,
            require_exists: false,
            expected_generation: 0,
        }
    }

    fn delete_snapshot_request(
        volume_id: &str,
        snapshot_name: &str,
    ) -> proto::DeleteSnapshotRequest {
        proto::DeleteSnapshotRequest {
            meta: Some(proto::Meta {
                operation_id: "op-delete-snapshot".to_string(),
                request_unix_ms: 0,
            }),
            volume_id: volume_id.to_string(),
            snapshot_name: snapshot_name.to_string(),
            require_detached: false,
            require_exists: false,
            expected_generation: 0,
        }
    }

    const CORE_SNAPSHOT_DELETE_GENERATION: u64 = 7;

    fn write_snapshot_artifact(path: &std::path::Path, bytes: &[u8]) -> String {
        use std::io::Write;
        use std::os::fd::AsRawFd;
        let mut file = std::fs::File::create(path).expect("create test snapshot");
        file.write_all(bytes).expect("write test snapshot");
        let identity = format!("v1:{}", uuid::Uuid::new_v4().simple());
        let value = identity.as_bytes();
        // SAFETY: live descriptor plus valid name/value buffers for this call.
        let rc = unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                c"user.chv.snapshot.identity".as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        };
        assert_eq!(
            rc,
            0,
            "attach snapshot identity xattr: {}",
            std::io::Error::last_os_error()
        );
        identity
    }

    fn rewrite_snapshot_artifact(path: &std::path::Path, bytes: &[u8], identity: &str) {
        use std::io::Write;
        use std::os::fd::AsRawFd;
        let mut file = std::fs::File::create(path).expect("rewrite test snapshot");
        file.write_all(bytes).expect("write test snapshot");
        let value = identity.as_bytes();
        // SAFETY: live descriptor plus valid name/value buffers for this call.
        let rc = unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                c"user.chv.snapshot.identity".as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        };
        assert_eq!(
            rc,
            0,
            "attach snapshot identity xattr: {}",
            std::io::Error::last_os_error()
        );
    }

    const CORE_SNAPSHOT_RESTORE_GENERATION: u64 = 7;

    fn core_restore_snapshot_request_with_generation(
        operation_id: &str,
        volume_id: &str,
        snapshot_name: &str,
        expected_generation: u64,
    ) -> proto::RestoreSnapshotRequest {
        proto::RestoreSnapshotRequest {
            meta: Some(proto::Meta {
                operation_id: operation_id.to_string(),
                request_unix_ms: 0,
            }),
            volume_id: volume_id.to_string(),
            snapshot_name: snapshot_name.to_string(),
            require_detached: true,
            require_exists: true,
            expected_generation,
        }
    }

    fn core_restore_snapshot_request(
        operation_id: &str,
        volume_id: &str,
        snapshot_name: &str,
    ) -> proto::RestoreSnapshotRequest {
        core_restore_snapshot_request_with_generation(
            operation_id,
            volume_id,
            snapshot_name,
            CORE_SNAPSHOT_RESTORE_GENERATION,
        )
    }

    async fn call_restore_snapshot(
        svc: &StorageServiceImpl<LocalFileBackend>,
        request: proto::RestoreSnapshotRequest,
    ) -> proto::Result {
        proto::storage_service_server::StorageService::restore_snapshot(svc, Request::new(request))
            .await
            .unwrap()
            .into_inner()
    }

    fn core_delete_snapshot_request_with_generation(
        operation_id: &str,
        volume_id: &str,
        snapshot_name: &str,
        expected_generation: u64,
    ) -> proto::DeleteSnapshotRequest {
        proto::DeleteSnapshotRequest {
            meta: Some(proto::Meta {
                operation_id: operation_id.to_string(),
                request_unix_ms: 0,
            }),
            volume_id: volume_id.to_string(),
            snapshot_name: snapshot_name.to_string(),
            require_detached: true,
            require_exists: true,
            expected_generation,
        }
    }

    fn core_delete_snapshot_request(
        operation_id: &str,
        volume_id: &str,
        snapshot_name: &str,
    ) -> proto::DeleteSnapshotRequest {
        core_delete_snapshot_request_with_generation(
            operation_id,
            volume_id,
            snapshot_name,
            CORE_SNAPSHOT_DELETE_GENERATION,
        )
    }

    fn stored_core_service(
        runtime_dir: &std::path::Path,
    ) -> (
        StorageServiceImpl<LocalFileBackend>,
        crate::store::SessionStore,
    ) {
        let db = runtime_dir.join("stord.db");
        let mut svc = make_service(runtime_dir, vec![runtime_dir.to_path_buf()]);
        let store = crate::store::SessionStore::new(&db).unwrap();
        svc.set_store(crate::store::SessionStore::new(&db).unwrap());
        (svc, store)
    }

    fn stored_core_service_with_classes(
        runtime_dir: &std::path::Path,
        classes: &[&str],
    ) -> (
        StorageServiceImpl<LocalFileBackend>,
        crate::store::SessionStore,
    ) {
        let db = runtime_dir.join("stord.db");
        let backend = Arc::new(LocalFileBackend::new(runtime_dir.to_path_buf()));
        let mut svc = StorageServiceImpl::new(
            backend,
            Arc::new(SessionTable::new()),
            Arc::new(Metrics::new()),
            runtime_dir.to_path_buf(),
            classes.iter().map(|class| (*class).to_string()).collect(),
            vec![runtime_dir.to_path_buf()],
            vec![],
            vec![],
            None,
        );
        let store = crate::store::SessionStore::new(&db).unwrap();
        svc.set_store(crate::store::SessionStore::new(&db).unwrap());
        (svc, store)
    }

    async fn call_delete_snapshot(
        svc: &StorageServiceImpl<LocalFileBackend>,
        request: proto::DeleteSnapshotRequest,
    ) -> proto::Result {
        proto::storage_service_server::StorageService::delete_snapshot(svc, Request::new(request))
            .await
            .unwrap()
            .into_inner()
    }

    fn result_fields(res: &proto::Result) -> (String, String, String) {
        (
            res.status.clone(),
            res.error_code.clone(),
            res.human_summary.clone(),
        )
    }

    #[tokio::test]
    async fn destroy_volume_removes_the_file_and_is_idempotent() {
        // #522 DP3: with no open session, the destroy removes the
        // backing file at the carrier locator and replays as a SUCCESS
        // on the absent artifact (the idempotency contract PR 2's
        // crash-redrive story depends on).
        let dir = tempfile::tempdir().unwrap();
        let svc = make_service(dir.path(), vec![dir.path().to_path_buf()]);
        let img = dir.path().join("vol-del.img");
        std::fs::write(&img, b"payload").unwrap();

        let resp = proto::storage_service_server::StorageService::destroy_volume(
            &svc,
            Request::new(destroy_request("vol-del", "vol-del.img")),
        )
        .await
        .unwrap();
        let (status, code, _) = result_fields(&resp.into_inner());
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "first destroy: {status} {code}"
        );
        assert!(!img.exists(), "the backing file must be unlinked");

        let resp = proto::storage_service_server::StorageService::destroy_volume(
            &svc,
            Request::new(destroy_request("vol-del", "vol-del.img")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&resp.into_inner());
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "replayed destroy must succeed: {status} {code} {summary}"
        );
        assert!(!img.exists());
    }

    /// #967: a detached standalone LOCAL volume has no stord session; its
    /// canonical carrier `{volume_id}.img` is still the artifact the create
    /// and destroy paths use. Snapshotting it must proceed (the executor
    /// contract says detached volumes do), not fail `NOT_FOUND`.
    #[tokio::test]
    async fn detached_local_volume_snapshot_without_session_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let svc = make_service(dir.path(), vec![dir.path().to_path_buf()]);
        let img = dir.path().join("vol-detached.img");
        std::fs::write(&img, vec![0u8; 4096]).unwrap();

        let resp = proto::storage_service_server::StorageService::prepare_snapshot(
            &svc,
            Request::new(prepare_snapshot_request("vol-detached", "snap1")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&resp.into_inner());
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "detached local snapshot must succeed: {status} {code} {summary}"
        );
        let snap = dir.path().join("vol-detached-snap1.img");
        assert!(snap.exists(), "the snapshot artifact must be published");
        assert_eq!(std::fs::metadata(&snap).unwrap().len(), 4096);
    }

    /// #967 review: the same flow through production's boxed-backend shape.
    /// `chv-stord` erases the selected backend to `Box<dyn StorageBackend>`,
    /// so a missing forwarding impl would disable the fallback in the field
    /// while direct construction kept passing.
    #[tokio::test]
    async fn detached_local_volume_snapshot_succeeds_through_a_boxed_backend() {
        let dir = tempfile::tempdir().unwrap();
        let svc = make_boxed_service(dir.path(), vec![dir.path().to_path_buf()]);
        std::fs::write(dir.path().join("vol-boxed.img"), vec![0u8; 4096]).unwrap();

        let resp = proto::storage_service_server::StorageService::prepare_snapshot(
            &svc,
            Request::new(prepare_snapshot_request("vol-boxed", "snap1")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&resp.into_inner());
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "the boxed production shape must resolve a detached local carrier: \
             {status} {code} {summary}"
        );
        assert!(dir.path().join("vol-boxed-snap1.img").exists());
    }

    /// #967: the fallback is not a guess. Without a session AND without the
    /// canonical local carrier, the prior `NotFound` stays.
    #[tokio::test]
    async fn snapshot_without_session_or_carrier_stays_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let svc = make_service(dir.path(), vec![dir.path().to_path_buf()]);

        let resp = proto::storage_service_server::StorageService::prepare_snapshot(
            &svc,
            Request::new(prepare_snapshot_request("vol-missing", "snap1")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&resp.into_inner());
        assert!(!status.eq_ignore_ascii_case("ok"), "{summary}");
        assert_eq!(code, "NOT_FOUND", "{summary}");
        // #1003: the miss names the volume artifact, not the internal session
        // (`resource: "session"` sent operators looking for a row that will
        // never exist on a detached volume).
        assert!(
            summary.contains("vol-missing.img"),
            "the miss must name the volume artifact: {summary}"
        );
        assert!(
            !dir.path().join("vol-missing-snap1.img").exists(),
            "no artifact may be created for an unknown volume"
        );
    }

    /// #967: the fallback is not a symlink primitive. A carrier that is a
    /// symlink (for example pointing outside the runtime dir) is refused,
    /// exactly as the open-path allowlist would refuse it.
    #[tokio::test]
    async fn snapshot_without_session_refuses_a_symlinked_carrier() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("vol.img");
        std::fs::write(&target, b"payload").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join("vol-link.img")).unwrap();

        let svc = make_service(dir.path(), vec![dir.path().to_path_buf()]);
        let resp = proto::storage_service_server::StorageService::prepare_snapshot(
            &svc,
            Request::new(prepare_snapshot_request("vol-link", "snap1")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&resp.into_inner());
        assert!(!status.eq_ignore_ascii_case("ok"), "{summary}");
        assert_eq!(code, "NOT_FOUND", "{summary}");
        assert!(
            !dir.path().join("vol-link-snap1.img").exists(),
            "no artifact may be created from a symlinked carrier"
        );
    }

    /// #967 review: the fallback enforces the same `path_allowlist` policy as
    /// the open path. A carrier inside a runtime dir the allowlist does not
    /// cover is not eligible.
    #[tokio::test]
    async fn snapshot_without_session_refuses_a_carrier_outside_the_allowlist() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("vol-1.img"), b"payload").unwrap();
        let allowed = tempfile::tempdir().unwrap();

        let svc = make_service(dir.path(), vec![allowed.path().to_path_buf()]);
        let resp = proto::storage_service_server::StorageService::prepare_snapshot(
            &svc,
            Request::new(prepare_snapshot_request("vol-1", "snap1")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&resp.into_inner());
        assert!(!status.eq_ignore_ascii_case("ok"), "{summary}");
        assert_eq!(code, "NOT_FOUND", "{summary}");
        assert!(!dir.path().join("vol-1-snap1.img").exists());
    }

    /// #967 review: only a regular file is a carrier. A directory named like
    /// one must not be copied.
    #[tokio::test]
    async fn snapshot_without_session_refuses_a_directory_carrier() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("vol-dir.img")).unwrap();

        let svc = make_service(dir.path(), vec![dir.path().to_path_buf()]);
        let resp = proto::storage_service_server::StorageService::prepare_snapshot(
            &svc,
            Request::new(prepare_snapshot_request("vol-dir", "snap1")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&resp.into_inner());
        assert!(!status.eq_ignore_ascii_case("ok"), "{summary}");
        assert_eq!(code, "NOT_FOUND", "{summary}");
        assert!(!dir.path().join("vol-dir-snap1.img").exists());
    }

    /// #967 review: the volume id must stay a single safe path component even
    /// on the no-session fallback.
    #[tokio::test]
    async fn snapshot_without_session_refuses_an_unsafe_volume_id() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("vol.img"), b"payload").unwrap();

        let svc = make_service(dir.path(), vec![dir.path().to_path_buf()]);
        let resp = proto::storage_service_server::StorageService::prepare_snapshot(
            &svc,
            Request::new(prepare_snapshot_request("../vol", "snap1")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&resp.into_inner());
        assert!(!status.eq_ignore_ascii_case("ok"), "{summary}");
        assert_eq!(code, "NOT_FOUND", "{summary}");
    }

    /// #967: clone uses the same detached-local source resolution.
    #[tokio::test]
    async fn detached_local_volume_clone_without_session_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let svc = make_service(dir.path(), vec![dir.path().to_path_buf()]);
        std::fs::write(dir.path().join("vol-source.img"), vec![0u8; 8192]).unwrap();

        let resp = proto::storage_service_server::StorageService::prepare_clone(
            &svc,
            Request::new(prepare_clone_request("vol-source", "vol-clone")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&resp.into_inner());
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "detached local clone must succeed: {status} {code} {summary}"
        );
        let clone = dir.path().join("vol-clone.img");
        assert!(clone.exists(), "the clone artifact must be published");
        assert_eq!(std::fs::metadata(&clone).unwrap().len(), 8192);
    }

    /// #1003: restore is the other half of the #967 detached lifecycle. A
    /// standalone local volume has no session, yet its snapshot must be
    /// restorable: the post-state is the snapshot's bytes on the carrier, not
    /// merely a `status == ok`.
    #[tokio::test]
    async fn detached_local_volume_restore_without_session_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let svc = make_service(dir.path(), vec![dir.path().to_path_buf()]);
        let carrier = dir.path().join("vol-detached.img");
        std::fs::write(&carrier, b"live-content").unwrap();
        let snap = dir.path().join("vol-detached-snap1.img");
        std::fs::write(&snap, b"snapshot-content").unwrap();

        let resp = proto::storage_service_server::StorageService::restore_snapshot(
            &svc,
            Request::new(restore_snapshot_request("vol-detached", "snap1")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&resp.into_inner());
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "detached local restore must succeed: {status} {code} {summary}"
        );
        assert_eq!(
            std::fs::read(&carrier).unwrap(),
            b"snapshot-content",
            "the carrier must hold the snapshot bytes after the restore"
        );
        assert!(
            snap.exists(),
            "restore keeps the snapshot artifact for a later restore/delete"
        );
    }

    /// #1057 snapshot-handle restart boundary: a detached local carrier's
    /// snapshot/clone/restore/delete lifecycle is resolved from the canonical
    /// runtime-dir artifact, not from a pre-restart in-memory handle, so all
    /// four verbs work after a stord restart with a fresh session table.
    #[tokio::test]
    async fn detached_local_snapshot_lifecycle_survives_service_restart() {
        let dir = tempfile::tempdir().unwrap();
        let carrier = dir.path().join("vol-restart-snap.img");
        std::fs::write(&carrier, b"before-snapshot").unwrap();

        let before_restart = make_service(dir.path(), vec![dir.path().to_path_buf()]);
        let resp = proto::storage_service_server::StorageService::prepare_snapshot(
            &before_restart,
            Request::new(prepare_snapshot_request("vol-restart-snap", "snap1")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&resp.into_inner());
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "pre-restart snapshot must succeed: {status} {code} {summary}"
        );
        let snap = dir.path().join("vol-restart-snap-snap1.img");
        assert!(snap.exists());
        drop(before_restart);

        // Simulated restart: fresh service/backend/session table over the
        // same runtime_dir; no pre-restart handles exist in memory.
        let after_restart = make_service(dir.path(), vec![dir.path().to_path_buf()]);

        let clone_resp = proto::storage_service_server::StorageService::prepare_clone(
            &after_restart,
            Request::new(prepare_clone_request("vol-restart-snap", "vol-clone")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&clone_resp.into_inner());
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "post-restart clone must succeed: {status} {code} {summary}"
        );
        assert_eq!(
            std::fs::read(dir.path().join("vol-clone.img")).unwrap(),
            b"before-snapshot"
        );

        std::fs::write(&carrier, b"modified-after-restart").unwrap();
        let restore_resp = proto::storage_service_server::StorageService::restore_snapshot(
            &after_restart,
            Request::new(restore_snapshot_request("vol-restart-snap", "snap1")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&restore_resp.into_inner());
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "post-restart restore must succeed: {status} {code} {summary}"
        );
        assert_eq!(std::fs::read(&carrier).unwrap(), b"before-snapshot");

        let delete_resp = proto::storage_service_server::StorageService::delete_snapshot(
            &after_restart,
            Request::new(delete_snapshot_request("vol-restart-snap", "snap1")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&delete_resp.into_inner());
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "post-restart delete-snapshot must succeed: {status} {code} {summary}"
        );
        assert!(!snap.exists());
    }

    /// #1003: deleting a detached local volume's snapshot needs no session
    /// either. The post-state is the artifact gone and the carrier untouched.
    #[tokio::test]
    async fn detached_local_volume_delete_snapshot_without_session_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let svc = make_service(dir.path(), vec![dir.path().to_path_buf()]);
        let carrier = dir.path().join("vol-detached.img");
        std::fs::write(&carrier, b"live-content").unwrap();
        let snap = dir.path().join("vol-detached-snap1.img");
        std::fs::write(&snap, b"snapshot-content").unwrap();

        let resp = proto::storage_service_server::StorageService::delete_snapshot(
            &svc,
            Request::new(delete_snapshot_request("vol-detached", "snap1")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&resp.into_inner());
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "detached local delete-snapshot must succeed: {status} {code} {summary}"
        );
        assert!(!snap.exists(), "the snapshot artifact must be removed");
        assert_eq!(
            std::fs::read(&carrier).unwrap(),
            b"live-content",
            "delete-snapshot must not touch the live carrier"
        );
    }

    #[tokio::test]
    async fn core_delete_snapshot_committed_replay_precedes_session_and_volume_checks() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, store) = stored_core_service(dir.path());
        let carrier = dir.path().join("vol-core.img");
        let snap = dir.path().join("vol-core-snap1.img");
        std::fs::write(&carrier, b"live-content").unwrap();
        write_snapshot_artifact(&snap, b"snapshot-content");
        let request = core_delete_snapshot_request("op-core-replay", "vol-core", "snap1");

        let first = call_delete_snapshot(&svc, request.clone()).await;
        let (status, code, summary) = result_fields(&first);
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "{status} {code} {summary}"
        );
        assert!(!snap.exists());

        // Model a retry after the volume was removed and the same id reopened.
        // The durable committed tombstone, not mutable attach state, is the
        // authority for this same-operation replay.
        std::fs::remove_file(&carrier).unwrap();
        svc.sessions().upsert(Session {
            backend_handle: String::new(),
            volume_id: "vol-core".to_string(),
            vm_id: Some("vm-after-delete".to_string()),
            attachment_handle: "local-vol-core-vol-core.img".to_string(),
            copy_id: None,
            export_kind: "raw".to_string(),
            export_path: carrier.to_string_lossy().to_string(),
            runtime_status: "open".to_string(),
            backend_class: "local".to_string(),

            backend_locator: String::new(),
            open_options: String::new(),
            device_policy: String::new(),
        });

        let replay = call_delete_snapshot(&svc, request).await;
        let (status, code, summary) = result_fields(&replay);
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "committed replay must not consult the open session or missing carrier: \
             {status} {code} {summary}"
        );
        assert_eq!(
            store
                .probe_snapshot_delete(
                    "op-core-replay",
                    "vol-core",
                    "snap1",
                    CORE_SNAPSHOT_DELETE_GENERATION,
                )
                .await
                .unwrap()
                .map(|claim| claim.state),
            Some(crate::store::SnapshotDeleteBegin::Committed)
        );
    }

    #[tokio::test]
    async fn core_delete_snapshot_never_existing_writes_no_claim_and_stays_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, store) = stored_core_service(dir.path());
        std::fs::write(dir.path().join("vol-core-missing.img"), b"live").unwrap();
        let request = core_delete_snapshot_request("op-core-missing", "vol-core-missing", "absent");

        let first = call_delete_snapshot(&svc, request.clone()).await;
        let (status, code, summary) = result_fields(&first);
        assert!(
            !status.eq_ignore_ascii_case("ok"),
            "{status} {code} {summary}"
        );
        assert_eq!(code, "NOT_FOUND", "{summary}");
        assert_eq!(
            store
                .probe_snapshot_delete(
                    "op-core-missing",
                    "vol-core-missing",
                    "absent",
                    CORE_SNAPSHOT_DELETE_GENERATION,
                )
                .await
                .unwrap()
                .map(|claim| claim.state),
            None,
            "a pre-side-effect NotFound must not leave a pending tombstone"
        );

        // Repeating the genuinely new request remains a terminal absence, not
        // an idempotent success manufactured by a stale claim.
        let replay = call_delete_snapshot(&svc, request).await;
        let (status, code, summary) = result_fields(&replay);
        assert!(
            !status.eq_ignore_ascii_case("ok"),
            "{status} {code} {summary}"
        );
        assert_eq!(code, "NOT_FOUND", "{summary}");

        // Once the snapshot actually exists, the same operation can proceed:
        // there was no prior intent to resurrect.
        write_snapshot_artifact(
            &dir.path().join("vol-core-missing-absent.img"),
            b"now-created",
        );
        let created = call_delete_snapshot(
            &svc,
            core_delete_snapshot_request("op-core-missing", "vol-core-missing", "absent"),
        )
        .await;
        let (status, code, summary) = result_fields(&created);
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "{status} {code} {summary}"
        );
    }

    #[tokio::test]
    async fn core_delete_snapshot_pending_replay_finalizes_missing_artifact() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, store) = stored_core_service(dir.path());
        std::fs::write(dir.path().join("vol-core-pending.img"), b"live").unwrap();
        assert_eq!(
            store
                .begin_snapshot_delete(
                    "op-core-pending",
                    "vol-core-pending",
                    "snap1",
                    CORE_SNAPSHOT_DELETE_GENERATION,
                    "pending-identity-before-unlink",
                )
                .await
                .unwrap(),
            crate::store::SnapshotDeleteBegin::Started
        );
        // The snapshot is absent: the prior attempt may have unlinked it and
        // lost the response before recording the commit.
        let replay = call_delete_snapshot(
            &svc,
            core_delete_snapshot_request("op-core-pending", "vol-core-pending", "snap1"),
        )
        .await;
        let (status, code, summary) = result_fields(&replay);
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "{status} {code} {summary}"
        );
        assert_eq!(
            store
                .probe_snapshot_delete(
                    "op-core-pending",
                    "vol-core-pending",
                    "snap1",
                    CORE_SNAPSHOT_DELETE_GENERATION,
                )
                .await
                .unwrap()
                .map(|claim| claim.state),
            Some(crate::store::SnapshotDeleteBegin::Committed)
        );
    }

    #[tokio::test]
    async fn core_delete_snapshot_pending_replay_sweeps_verified_quarantine_orphan() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, store) = stored_core_service(dir.path());
        std::fs::write(dir.path().join("vol-core-orphan.img"), b"live").unwrap();
        let snap = dir.path().join("vol-core-orphan-snap1.img");
        let pending_identity = write_snapshot_artifact(&snap, b"orphaned-snapshot-bytes");
        store
            .begin_snapshot_delete(
                "op-core-orphan",
                "vol-core-orphan",
                "snap1",
                CORE_SNAPSHOT_DELETE_GENERATION,
                &pending_identity,
            )
            .await
            .unwrap();

        // Model a crash after the quarantine rename but before unlink: the
        // canonical path is missing while the verified artifact sits in the
        // backend's private quarantine directory.
        let quarantine_dir = dir.path().join(".chv-snapshot-quarantine");
        std::fs::create_dir(&quarantine_dir).unwrap();
        std::fs::rename(&snap, quarantine_dir.join("crashed-delete.tmp")).unwrap();

        let replay = call_delete_snapshot(
            &svc,
            core_delete_snapshot_request("op-core-orphan", "vol-core-orphan", "snap1"),
        )
        .await;
        let (status, code, summary) = result_fields(&replay);
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "{status} {code} {summary}"
        );
        assert_eq!(
            std::fs::read_dir(&quarantine_dir).unwrap().count(),
            0,
            "pending replay must sweep the verified quarantine orphan"
        );
        assert_eq!(
            store
                .probe_snapshot_delete(
                    "op-core-orphan",
                    "vol-core-orphan",
                    "snap1",
                    CORE_SNAPSHOT_DELETE_GENERATION,
                )
                .await
                .unwrap()
                .map(|claim| claim.state),
            Some(crate::store::SnapshotDeleteBegin::Committed)
        );
    }

    #[tokio::test]
    async fn core_delete_snapshot_pending_replay_reexecutes_existing_artifact() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, store) = stored_core_service(dir.path());
        std::fs::write(dir.path().join("vol-core-pending-live.img"), b"live").unwrap();
        let snap = dir.path().join("vol-core-pending-live-snap1.img");
        let pending_identity = write_snapshot_artifact(&snap, b"snapshot");
        store
            .begin_snapshot_delete(
                "op-core-pending-live",
                "vol-core-pending-live",
                "snap1",
                CORE_SNAPSHOT_DELETE_GENERATION,
                &pending_identity,
            )
            .await
            .unwrap();

        let replay = call_delete_snapshot(
            &svc,
            core_delete_snapshot_request("op-core-pending-live", "vol-core-pending-live", "snap1"),
        )
        .await;
        let (status, code, summary) = result_fields(&replay);
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "{status} {code} {summary}"
        );
        assert!(!snap.exists(), "pending replay must finish the delete");
        assert_eq!(
            store
                .probe_snapshot_delete(
                    "op-core-pending-live",
                    "vol-core-pending-live",
                    "snap1",
                    CORE_SNAPSHOT_DELETE_GENERATION,
                )
                .await
                .unwrap()
                .map(|claim| claim.state),
            Some(crate::store::SnapshotDeleteBegin::Committed)
        );
    }

    #[tokio::test]
    async fn core_delete_snapshot_pending_replay_rejects_recreated_artifact_identity() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, store) = stored_core_service(dir.path());
        std::fs::write(dir.path().join("vol-core-recreated.img"), b"live").unwrap();
        let snap = dir.path().join("vol-core-recreated-snap1.img");
        let original_identity = write_snapshot_artifact(&snap, b"same-size-snapshot");
        store
            .begin_snapshot_delete(
                "op-core-recreated",
                "vol-core-recreated",
                "snap1",
                CORE_SNAPSHOT_DELETE_GENERATION,
                &original_identity,
            )
            .await
            .unwrap();

        // A same-size object recreated immediately at the same path can
        // reuse the inode and filesystem timestamp granularity; only the
        // per-creation identity token distinguishes it. Pending replay must
        // fail closed instead of deleting the replacement.
        std::fs::remove_file(&snap).unwrap();
        let replacement_identity = write_snapshot_artifact(&snap, b"same-size-snapshot");
        assert_ne!(original_identity, replacement_identity);

        let replay = call_delete_snapshot(
            &svc,
            core_delete_snapshot_request("op-core-recreated", "vol-core-recreated", "snap1"),
        )
        .await;
        let (status, code, summary) = result_fields(&replay);
        assert!(
            !status.eq_ignore_ascii_case("ok"),
            "recreated artifact replay must fail: {status} {code} {summary}"
        );
        assert_eq!(code, "CONFLICT", "{summary}");
        assert_eq!(
            std::fs::read(&snap).unwrap(),
            b"same-size-snapshot",
            "the recreated snapshot must not be touched"
        );
        assert_eq!(
            store
                .probe_snapshot_delete(
                    "op-core-recreated",
                    "vol-core-recreated",
                    "snap1",
                    CORE_SNAPSHOT_DELETE_GENERATION,
                )
                .await
                .unwrap()
                .map(|claim| claim.state),
            Some(crate::store::SnapshotDeleteBegin::Pending),
            "the pending claim must remain for operator reconciliation"
        );
    }

    #[tokio::test]
    async fn core_delete_snapshot_rejects_artifact_without_identity_token() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, store) = stored_core_service(dir.path());
        std::fs::write(dir.path().join("vol-core-no-token.img"), b"live").unwrap();
        let snap = dir.path().join("vol-core-no-token-snap1.img");
        // A snapshot created outside prepare_snapshot has no per-creation
        // identity token; Core deletion must fail closed and preserve it.
        std::fs::write(&snap, b"snapshot-without-token").unwrap();

        let replay = call_delete_snapshot(
            &svc,
            core_delete_snapshot_request("op-core-no-token", "vol-core-no-token", "snap1"),
        )
        .await;
        let (status, code, summary) = result_fields(&replay);
        assert!(
            !status.eq_ignore_ascii_case("ok"),
            "{status} {code} {summary}"
        );
        assert_eq!(code, "CONFLICT", "{summary}");
        assert_eq!(
            std::fs::read(&snap).unwrap(),
            b"snapshot-without-token",
            "an unproven artifact must not be unlinked"
        );
        assert_eq!(
            store
                .probe_snapshot_delete(
                    "op-core-no-token",
                    "vol-core-no-token",
                    "snap1",
                    CORE_SNAPSHOT_DELETE_GENERATION,
                )
                .await
                .unwrap()
                .map(|claim| claim.state),
            None,
            "an identity refusal happens before the durable pending claim"
        );
    }

    #[tokio::test]
    async fn core_delete_snapshot_rejects_mismatched_expected_generation() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, store) = stored_core_service(dir.path());
        std::fs::write(dir.path().join("vol-core-gen.img"), b"live").unwrap();
        let snap = dir.path().join("vol-core-gen-snap1.img");
        let identity = write_snapshot_artifact(&snap, b"snapshot");
        store
            .begin_snapshot_delete(
                "op-core-gen",
                "vol-core-gen",
                "snap1",
                CORE_SNAPSHOT_DELETE_GENERATION,
                &identity,
            )
            .await
            .unwrap();

        let replay = call_delete_snapshot(
            &svc,
            core_delete_snapshot_request_with_generation(
                "op-core-gen",
                "vol-core-gen",
                "snap1",
                CORE_SNAPSHOT_DELETE_GENERATION + 1,
            ),
        )
        .await;
        let (status, code, summary) = result_fields(&replay);
        assert!(
            !status.eq_ignore_ascii_case("ok"),
            "{status} {code} {summary}"
        );
        assert_eq!(code, "CONFLICT", "{summary}");
        assert!(
            snap.exists(),
            "a mismatched generation replay must not delete the artifact"
        );
    }

    #[tokio::test]
    async fn core_delete_snapshot_requires_positive_expected_generation() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, _store) = stored_core_service(dir.path());
        std::fs::write(dir.path().join("vol-core-zero.img"), b"live").unwrap();
        let snap = dir.path().join("vol-core-zero-snap1.img");
        write_snapshot_artifact(&snap, b"snapshot");

        let replay = call_delete_snapshot(
            &svc,
            core_delete_snapshot_request_with_generation(
                "op-core-zero",
                "vol-core-zero",
                "snap1",
                0,
            ),
        )
        .await;
        let (status, code, summary) = result_fields(&replay);
        assert!(
            !status.eq_ignore_ascii_case("ok"),
            "{status} {code} {summary}"
        );
        assert_eq!(code, "INVALID_ARGUMENT", "{summary}");
        assert!(snap.exists());
    }

    #[tokio::test]
    async fn core_delete_snapshot_first_attached_refusal_leaves_no_claim() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, store) = stored_core_service(dir.path());
        let carrier = dir.path().join("vol-core-attached.img");
        let snap = dir.path().join("vol-core-attached-snap1.img");
        std::fs::write(&carrier, b"live").unwrap();
        write_snapshot_artifact(&snap, b"snapshot");
        svc.sessions().upsert(Session {
            backend_handle: String::new(),
            volume_id: "vol-core-attached".to_string(),
            vm_id: None,
            attachment_handle: "local-vol-core-attached-vol-core-attached.img".to_string(),
            copy_id: None,
            export_kind: "raw".to_string(),
            export_path: carrier.to_string_lossy().to_string(),
            runtime_status: "open".to_string(),
            backend_class: "local".to_string(),

            backend_locator: String::new(),
            open_options: String::new(),
            device_policy: String::new(),
        });
        let request =
            core_delete_snapshot_request("op-core-attached", "vol-core-attached", "snap1");

        let refused = call_delete_snapshot(&svc, request.clone()).await;
        let (status, code, summary) = result_fields(&refused);
        assert!(
            !status.eq_ignore_ascii_case("ok"),
            "{status} {code} {summary}"
        );
        assert!(summary.contains("detached"), "{summary}");
        assert!(
            snap.exists(),
            "the refused delete must not touch the snapshot"
        );
        assert_eq!(
            store
                .probe_snapshot_delete(
                    "op-core-attached",
                    "vol-core-attached",
                    "snap1",
                    CORE_SNAPSHOT_DELETE_GENERATION,
                )
                .await
                .unwrap()
                .map(|claim| claim.state),
            None,
            "a pre-side-effect attachment refusal must not leave a claim"
        );

        svc.sessions().remove(
            "vol-core-attached",
            "local-vol-core-attached-vol-core-attached.img",
        );
        let retry = call_delete_snapshot(&svc, request).await;
        let (status, code, summary) = result_fields(&retry);
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "{status} {code} {summary}"
        );
        assert!(!snap.exists());
    }

    #[tokio::test]
    async fn core_delete_snapshot_pending_replay_still_refuses_an_attachment() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, store) = stored_core_service(dir.path());
        let carrier = dir.path().join("vol-core-pending-attached.img");
        std::fs::write(&carrier, b"live").unwrap();
        let pending_snap = dir.path().join("vol-core-pending-attached-snap1.img");
        let pending_identity = write_snapshot_artifact(&pending_snap, b"snapshot");
        store
            .begin_snapshot_delete(
                "op-core-pending-attached",
                "vol-core-pending-attached",
                "snap1",
                CORE_SNAPSHOT_DELETE_GENERATION,
                &pending_identity,
            )
            .await
            .unwrap();
        svc.sessions().upsert(Session {
            backend_handle: String::new(),
            volume_id: "vol-core-pending-attached".to_string(),
            vm_id: Some("vm-1".to_string()),
            attachment_handle: "local-vol-core-pending-attached-vol-core-pending-attached.img"
                .to_string(),
            copy_id: None,
            export_kind: "raw".to_string(),
            export_path: carrier.to_string_lossy().to_string(),
            runtime_status: "open".to_string(),
            backend_class: "local".to_string(),

            backend_locator: String::new(),
            open_options: String::new(),
            device_policy: String::new(),
        });

        let replay = call_delete_snapshot(
            &svc,
            core_delete_snapshot_request(
                "op-core-pending-attached",
                "vol-core-pending-attached",
                "snap1",
            ),
        )
        .await;
        let (status, code, summary) = result_fields(&replay);
        assert!(
            !status.eq_ignore_ascii_case("ok"),
            "{status} {code} {summary}"
        );
        assert!(summary.contains("detached"), "{summary}");
        assert_eq!(
            store
                .probe_snapshot_delete(
                    "op-core-pending-attached",
                    "vol-core-pending-attached",
                    "snap1",
                    CORE_SNAPSHOT_DELETE_GENERATION,
                )
                .await
                .unwrap()
                .map(|claim| claim.state),
            Some(crate::store::SnapshotDeleteBegin::Pending),
            "an ambiguous pending claim must survive a mutable-state refusal"
        );
    }

    #[tokio::test]
    async fn core_delete_snapshot_waits_for_the_same_volume_session_mutation_gate() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, _store) = stored_core_service(dir.path());
        std::fs::write(dir.path().join("vol-core-gate.img"), b"live").unwrap();
        write_snapshot_artifact(&dir.path().join("vol-core-gate-snap1.img"), b"snapshot");
        let sessions = svc.sessions();
        let gate = sessions.mutation_guard("vol-core-gate").await;
        let request = core_delete_snapshot_request("op-core-gate", "vol-core-gate", "snap1");

        let blocked = tokio::time::timeout(
            Duration::from_millis(50),
            call_delete_snapshot(&svc, request),
        )
        .await;
        assert!(
            blocked.is_err(),
            "Core deletion must wait for the same volume's session-mutation critical section"
        );
        drop(gate);

        let retry = call_delete_snapshot(
            &svc,
            core_delete_snapshot_request("op-core-gate", "vol-core-gate", "snap1"),
        )
        .await;
        let (status, code, summary) = result_fields(&retry);
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "{status} {code} {summary}"
        );
    }

    #[tokio::test]
    async fn core_delete_snapshot_is_not_blocked_by_another_volumes_gate() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, _store) = stored_core_service(dir.path());
        std::fs::write(dir.path().join("vol-core-free.img"), b"live").unwrap();
        write_snapshot_artifact(&dir.path().join("vol-core-free-snap1.img"), b"snapshot");
        let sessions = svc.sessions();
        let other_gate = sessions.mutation_guard("vol-unrelated").await;

        let result = tokio::time::timeout(
            Duration::from_secs(5),
            call_delete_snapshot(
                &svc,
                core_delete_snapshot_request("op-core-free", "vol-core-free", "snap1"),
            ),
        )
        .await
        .expect("another volume's gate must not block this delete");
        drop(other_gate);
        let (status, code, summary) = result_fields(&result);
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "{status} {code} {summary}"
        );
    }

    #[tokio::test]
    async fn prepare_snapshot_waits_for_its_volume_mutation_gate_and_releases() {
        let dir = tempfile::tempdir().unwrap();
        let svc = make_service(dir.path(), vec![dir.path().to_path_buf()]);
        std::fs::write(dir.path().join("vol-prep-gate.img"), b"payload").unwrap();
        std::fs::write(dir.path().join("vol-prep-other.img"), b"other-payload").unwrap();
        let sessions = svc.sessions();
        let gate = sessions.mutation_guard("vol-prep-gate").await;

        let blocked = tokio::time::timeout(
            Duration::from_millis(50),
            proto::storage_service_server::StorageService::prepare_snapshot(
                &svc,
                Request::new(prepare_snapshot_request("vol-prep-gate", "snap1")),
            ),
        )
        .await;
        assert!(
            blocked.is_err(),
            "prepare_snapshot must wait for its volume's mutation gate"
        );

        // A different volume remains independent while the first gate is held.
        let other = tokio::time::timeout(
            Duration::from_secs(5),
            proto::storage_service_server::StorageService::prepare_snapshot(
                &svc,
                Request::new(prepare_snapshot_request("vol-prep-other", "snap1")),
            ),
        )
        .await
        .expect("another volume's snapshot must not wait on this volume's gate")
        .unwrap();
        let (status, code, summary) = result_fields(&other.into_inner());
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "other volume snapshot must succeed: {status} {code} {summary}"
        );
        assert!(dir.path().join("vol-prep-other-snap1.img").exists());
        drop(gate);

        let resp = proto::storage_service_server::StorageService::prepare_snapshot(
            &svc,
            Request::new(prepare_snapshot_request("vol-prep-gate", "snap1")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&resp.into_inner());
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "prepare_snapshot must proceed after the gate is released: {status} {code} {summary}"
        );
        assert!(dir.path().join("vol-prep-gate-snap1.img").exists());
    }

    #[tokio::test]
    async fn core_restore_qualified_detached_local_succeeds_and_replays() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, store) = stored_core_service(dir.path());
        let carrier = dir.path().join("vol-core.img");
        let snap = dir.path().join("vol-core-snap1.img");
        std::fs::write(&carrier, b"live-content").unwrap();
        let identity = write_snapshot_artifact(&snap, b"snapshot-content");
        let request = core_restore_snapshot_request("op-core-restore", "vol-core", "snap1");

        let first = call_restore_snapshot(&svc, request.clone()).await;
        let (status, code, summary) = result_fields(&first);
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "core restore must succeed: {status} {code} {summary}"
        );
        assert_eq!(std::fs::read(&carrier).unwrap(), b"snapshot-content");
        assert!(snap.exists(), "restore must keep the snapshot artifact");
        assert!(
            !carrier.with_extension("img.restore-tmp").exists(),
            "successful core restore must remove its restore temp"
        );
        assert_eq!(
            store
                .probe_snapshot_restore(
                    "op-core-restore",
                    "vol-core",
                    "snap1",
                    CORE_SNAPSHOT_RESTORE_GENERATION,
                )
                .await
                .unwrap()
                .map(|claim| (claim.state, claim.snapshot_identity)),
            Some((
                crate::store::SnapshotRestoreBegin::Committed,
                identity.clone()
            ))
        );

        // Model a committed same-operation retry after the volume has since
        // been modified and reopened. The durable committed claim, not mutable
        // attach/carrier state, is authoritative for the replay.
        std::fs::write(&carrier, b"mutated-after-restore").unwrap();
        svc.sessions().upsert(Session {
            backend_handle: String::new(),
            volume_id: "vol-core".to_string(),
            vm_id: Some("vm-after-restore".to_string()),
            attachment_handle: "local-vol-core-vol-core.img".to_string(),
            copy_id: None,
            export_kind: "raw".to_string(),
            export_path: carrier.to_string_lossy().to_string(),
            runtime_status: "open".to_string(),
            backend_class: "local".to_string(),

            backend_locator: String::new(),
            open_options: String::new(),
            device_policy: String::new(),
        });
        let replay = call_restore_snapshot(&svc, request).await;
        let (status, code, summary) = result_fields(&replay);
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "committed replay must not consult open session or carrier state: \
             {status} {code} {summary}"
        );
        assert_eq!(
            std::fs::read(&carrier).unwrap(),
            b"mutated-after-restore",
            "committed replay must not perform a second restore"
        );
    }

    #[tokio::test]
    async fn core_restore_refuses_unqualified_fences_sessions_and_non_local_without_claim() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, store) = stored_core_service(dir.path());
        let carrier = dir.path().join("vol-core.img");
        let snap = dir.path().join("vol-core-snap1.img");
        std::fs::write(&carrier, b"live-content").unwrap();
        write_snapshot_artifact(&snap, b"snapshot-content");

        let mut no_detached = core_restore_snapshot_request("op-no-detached", "vol-core", "snap1");
        no_detached.require_detached = false;
        let mut no_exists = core_restore_snapshot_request("op-no-exists", "vol-core", "snap1");
        no_exists.require_exists = false;
        let zero_generation =
            core_restore_snapshot_request_with_generation("op-zero-gen", "vol-core", "snap1", 0);
        let too_large_generation = core_restore_snapshot_request_with_generation(
            "op-too-large-gen",
            "vol-core",
            "snap1",
            i64::MAX as u64 + 1,
        );
        let unsafe_volume = core_restore_snapshot_request("op-unsafe-vol", "../vol-core", "snap1");
        let unsafe_snapshot = core_restore_snapshot_request("op-unsafe-snap", "vol-core", "a/b");
        let empty_snapshot = core_restore_snapshot_request("op-empty-snap", "vol-core", "");
        let mut long_snapshot = core_restore_snapshot_request("op-long-snap", "vol-core", "snap1");
        long_snapshot.snapshot_name = "a".repeat(256);

        let cases = [
            ("require_detached=false", no_detached, "op-no-detached"),
            ("require_exists=false", no_exists, "op-no-exists"),
            ("expected_generation=0", zero_generation, "op-zero-gen"),
            (
                "expected_generation>i64::MAX",
                too_large_generation,
                "op-too-large-gen",
            ),
            ("unsafe volume_id", unsafe_volume, "op-unsafe-vol"),
            ("unsafe snapshot_name", unsafe_snapshot, "op-unsafe-snap"),
            ("empty snapshot_name", empty_snapshot, "op-empty-snap"),
            ("snapshot_name>255 bytes", long_snapshot, "op-long-snap"),
        ];
        for (label, request, operation_id) in cases {
            let result = call_restore_snapshot(&svc, request).await;
            let (status, code, summary) = result_fields(&result);
            assert!(
                !status.eq_ignore_ascii_case("ok"),
                "{label} must be refused: {status} {code} {summary}"
            );
            assert_eq!(code, "INVALID_ARGUMENT", "{label}: {summary}");
            assert_eq!(
                store
                    .probe_snapshot_restore(
                        operation_id,
                        "vol-core",
                        "snap1",
                        CORE_SNAPSHOT_RESTORE_GENERATION,
                    )
                    .await
                    .unwrap(),
                None,
                "{label} must not write a restore claim"
            );
        }
        assert_eq!(
            std::fs::read(&carrier).unwrap(),
            b"live-content",
            "refused fences must not touch the carrier"
        );

        // An open session means attached: Core restore refuses before writing
        // any claim or copying bytes.
        svc.sessions().upsert(Session {
            backend_handle: String::new(),
            volume_id: "vol-core".to_string(),
            vm_id: Some("vm-1".to_string()),
            attachment_handle: "local-vol-core-vol-core.img".to_string(),
            copy_id: None,
            export_kind: "raw".to_string(),
            export_path: carrier.to_string_lossy().to_string(),
            runtime_status: "open".to_string(),
            backend_class: "local".to_string(),

            backend_locator: String::new(),
            open_options: String::new(),
            device_policy: String::new(),
        });
        let attached = call_restore_snapshot(
            &svc,
            core_restore_snapshot_request("op-attached", "vol-core", "snap1"),
        )
        .await;
        let (status, code, summary) = result_fields(&attached);
        assert!(!status.eq_ignore_ascii_case("ok"), "{summary}");
        assert_eq!(code, "VOLUME_IN_USE", "{summary}");
        assert_eq!(
            store
                .probe_snapshot_restore(
                    "op-attached",
                    "vol-core",
                    "snap1",
                    CORE_SNAPSHOT_RESTORE_GENERATION,
                )
                .await
                .unwrap(),
            None
        );
        assert_eq!(std::fs::read(&carrier).unwrap(), b"live-content");

        // A non-local recorded class must not resolve to the local carrier.
        let nfs_carrier = dir.path().join("vol-net.img");
        let nfs_snap = dir.path().join("vol-net-snap1.img");
        std::fs::write(&nfs_carrier, b"live-nfs").unwrap();
        write_snapshot_artifact(&nfs_snap, b"snapshot-nfs");
        svc.backend.note_volume_class("vol-net", "nfs").await;
        let non_local = call_restore_snapshot(
            &svc,
            core_restore_snapshot_request("op-non-local", "vol-net", "snap1"),
        )
        .await;
        let (status, code, summary) = result_fields(&non_local);
        assert!(!status.eq_ignore_ascii_case("ok"), "{summary}");
        assert_eq!(code, "SNAPSHOT_UNSUPPORTED_BACKEND", "{summary}");
        assert_eq!(
            store
                .probe_snapshot_restore(
                    "op-non-local",
                    "vol-net",
                    "snap1",
                    CORE_SNAPSHOT_RESTORE_GENERATION,
                )
                .await
                .unwrap(),
            None
        );
        assert_eq!(std::fs::read(&nfs_carrier).unwrap(), b"live-nfs");
    }

    #[tokio::test]
    async fn core_restore_pending_replay_missing_or_changed_identity_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, store) = stored_core_service(dir.path());
        let carrier = dir.path().join("vol-pending.img");
        let snap = dir.path().join("vol-pending-snap1.img");
        std::fs::write(&carrier, b"live-content").unwrap();
        let original_identity = write_snapshot_artifact(&snap, b"snapshot-content");

        // Model a crash after the pending claim but before commit.
        assert_eq!(
            store
                .begin_snapshot_restore(
                    "op-pending",
                    "vol-pending",
                    "snap1",
                    CORE_SNAPSHOT_RESTORE_GENERATION,
                    &original_identity,
                )
                .await
                .unwrap(),
            crate::store::SnapshotRestoreBegin::Started
        );
        let request = core_restore_snapshot_request("op-pending", "vol-pending", "snap1");

        // The snapshot now carries a different identity: fail closed, never
        // infer success from the pending claim.
        rewrite_snapshot_artifact(&snap, b"snapshot-content", "v1:replacement");
        let changed = call_restore_snapshot(&svc, request.clone()).await;
        let (status, code, summary) = result_fields(&changed);
        assert!(!status.eq_ignore_ascii_case("ok"), "{summary}");
        assert_eq!(code, "CONFLICT", "{summary}");
        assert_eq!(
            std::fs::read(&carrier).unwrap(),
            b"live-content",
            "identity change must not touch the carrier"
        );
        assert_eq!(
            store
                .probe_snapshot_restore(
                    "op-pending",
                    "vol-pending",
                    "snap1",
                    CORE_SNAPSHOT_RESTORE_GENERATION,
                )
                .await
                .unwrap()
                .map(|claim| claim.state),
            Some(crate::store::SnapshotRestoreBegin::Pending)
        );

        // Missing snapshot while pending is also a conflict, not success.
        std::fs::remove_file(&snap).unwrap();
        let missing = call_restore_snapshot(&svc, request.clone()).await;
        let (status, code, summary) = result_fields(&missing);
        assert!(!status.eq_ignore_ascii_case("ok"), "{summary}");
        assert_eq!(code, "CONFLICT", "{summary}");
        assert_eq!(std::fs::read(&carrier).unwrap(), b"live-content");

        // Restoring the exact originally claimed identity allows the pending
        // operation to resume and commit.
        rewrite_snapshot_artifact(&snap, b"snapshot-content", &original_identity);
        let resumed = call_restore_snapshot(&svc, request).await;
        let (status, code, summary) = result_fields(&resumed);
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "{status} {code} {summary}"
        );
        assert_eq!(std::fs::read(&carrier).unwrap(), b"snapshot-content");
        assert_eq!(
            store
                .probe_snapshot_restore(
                    "op-pending",
                    "vol-pending",
                    "snap1",
                    CORE_SNAPSHOT_RESTORE_GENERATION,
                )
                .await
                .unwrap()
                .map(|claim| claim.state),
            Some(crate::store::SnapshotRestoreBegin::Committed)
        );
    }

    #[tokio::test]
    async fn core_restore_expired_committed_claim_is_treated_as_a_new_operation() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, store) = stored_core_service(dir.path());
        let carrier = dir.path().join("vol-expiry.img");
        let snap = dir.path().join("vol-expiry-snap1.img");
        std::fs::write(&carrier, b"live-content").unwrap();
        let _first_identity = write_snapshot_artifact(&snap, b"snapshot-v1");
        let request = core_restore_snapshot_request("op-expiry", "vol-expiry", "snap1");

        let first = call_restore_snapshot(&svc, request.clone()).await;
        let (status, code, summary) = result_fields(&first);
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "{status} {code} {summary}"
        );
        assert_eq!(std::fs::read(&carrier).unwrap(), b"snapshot-v1");

        let expired_at = chv_common::now_unix_ms() - 7 * 24 * 60 * 60 * 1000 - 1_000;
        let conn = rusqlite::Connection::open(dir.path().join("stord.db")).unwrap();
        conn.execute(
            "UPDATE snapshot_restores SET updated_unix_ms = ?1 WHERE operation_id = ?2",
            rusqlite::params![expired_at, "op-expiry"],
        )
        .unwrap();

        // Once expired, the committed row is no longer replay authority: a
        // replay must re-prove qualification, so a missing snapshot fails
        // instead of returning stale success.
        std::fs::remove_file(&snap).unwrap();
        let missing = call_restore_snapshot(&svc, request.clone()).await;
        let (status, code, summary) = result_fields(&missing);
        assert!(
            !status.eq_ignore_ascii_case("ok"),
            "{status} {code} {summary}"
        );
        assert_eq!(code, "NOT_FOUND", "{status} {code} {summary}");
        assert_eq!(std::fs::read(&carrier).unwrap(), b"snapshot-v1");

        let new_identity = write_snapshot_artifact(&snap, b"snapshot-v2");
        let fresh = call_restore_snapshot(&svc, request).await;
        let (status, code, summary) = result_fields(&fresh);
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "{status} {code} {summary}"
        );
        assert_eq!(std::fs::read(&carrier).unwrap(), b"snapshot-v2");
        assert_eq!(
            store
                .probe_snapshot_restore(
                    "op-expiry",
                    "vol-expiry",
                    "snap1",
                    CORE_SNAPSHOT_RESTORE_GENERATION,
                )
                .await
                .unwrap()
                .map(|claim| (claim.state, claim.snapshot_identity)),
            Some((crate::store::SnapshotRestoreBegin::Committed, new_identity)),
            "the expired operation id must be re-claimed with the new snapshot identity"
        );
    }

    #[tokio::test]
    async fn core_restore_rejects_missing_or_symlinked_snapshot_and_generation_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, store) = stored_core_service(dir.path());
        let carrier = dir.path().join("vol-hazard.img");
        let snap = dir.path().join("vol-hazard-snap1.img");
        std::fs::write(&carrier, b"live-content").unwrap();

        // Snapshot exists but has no identity token.
        std::fs::write(&snap, b"snapshot-content").unwrap();
        let no_identity = call_restore_snapshot(
            &svc,
            core_restore_snapshot_request("op-no-identity", "vol-hazard", "snap1"),
        )
        .await;
        let (status, code, summary) = result_fields(&no_identity);
        assert!(!status.eq_ignore_ascii_case("ok"), "{summary}");
        assert_eq!(code, "CONFLICT", "{summary}");
        assert_eq!(std::fs::read(&carrier).unwrap(), b"live-content");

        // A symlink at the canonical snapshot name is refused rather than
        // followed, and a symlink cannot smuggle in a valid-looking artifact.
        let real_source = dir.path().join("real-snapshot.img");
        let identity = write_snapshot_artifact(&real_source, b"snapshots");
        std::fs::remove_file(&snap).unwrap();
        std::os::unix::fs::symlink(&real_source, &snap).unwrap();
        let symlinked = call_restore_snapshot(
            &svc,
            core_restore_snapshot_request("op-symlink-snap", "vol-hazard", "snap1"),
        )
        .await;
        let (status, code, summary) = result_fields(&symlinked);
        assert!(!status.eq_ignore_ascii_case("ok"), "{summary}");
        assert_eq!(code, "CONFLICT", "{summary}");
        assert_eq!(std::fs::read(&carrier).unwrap(), b"live-content");
        assert_eq!(
            store
                .probe_snapshot_restore(
                    "op-symlink-snap",
                    "vol-hazard",
                    "snap1",
                    CORE_SNAPSHOT_RESTORE_GENERATION,
                )
                .await
                .unwrap(),
            None
        );

        // Replace the symlink with a genuine token-bearing snapshot and commit
        // one operation, then replay the same operation id at a different
        // generation: it must be a conflict, never a second restore.
        std::fs::remove_file(&snap).unwrap();
        rewrite_snapshot_artifact(&snap, b"snapshot-content", &identity);
        let first = call_restore_snapshot(
            &svc,
            core_restore_snapshot_request("op-gen", "vol-hazard", "snap1"),
        )
        .await;
        let (status, code, summary) = result_fields(&first);
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "{status} {code} {summary}"
        );
        assert_eq!(std::fs::read(&carrier).unwrap(), b"snapshot-content");
        std::fs::write(&carrier, b"later-live").unwrap();
        let mismatch = call_restore_snapshot(
            &svc,
            core_restore_snapshot_request_with_generation(
                "op-gen",
                "vol-hazard",
                "snap1",
                CORE_SNAPSHOT_RESTORE_GENERATION + 1,
            ),
        )
        .await;
        let (status, code, summary) = result_fields(&mismatch);
        assert!(!status.eq_ignore_ascii_case("ok"), "{summary}");
        assert_eq!(code, "CONFLICT", "{summary}");
        assert_eq!(std::fs::read(&carrier).unwrap(), b"later-live");
    }

    #[tokio::test]
    async fn core_restore_accepts_max_signed_generation_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, store) = stored_core_service(dir.path());
        let carrier = dir.path().join("vol-max.img");
        let snap = dir.path().join("vol-max-snap1.img");
        std::fs::write(&carrier, b"live-content").unwrap();
        let identity = write_snapshot_artifact(&snap, b"snapshot-max");
        let max_generation = i64::MAX as u64;
        let request = core_restore_snapshot_request_with_generation(
            "op-max-gen",
            "vol-max",
            "snap1",
            max_generation,
        );

        let result = call_restore_snapshot(&svc, request).await;
        let (status, code, summary) = result_fields(&result);
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "{status} {code} {summary}"
        );
        assert_eq!(std::fs::read(&carrier).unwrap(), b"snapshot-max");
        let claim = store
            .probe_snapshot_restore("op-max-gen", "vol-max", "snap1", max_generation)
            .await
            .unwrap()
            .expect("max generation claim is persisted");
        assert_eq!(claim.state, crate::store::SnapshotRestoreBegin::Committed);
        assert_eq!(claim.expected_generation, max_generation);
        assert_eq!(claim.snapshot_identity, identity);
    }

    #[tokio::test]
    async fn core_restore_refuses_backend_without_verified_restore_capability_without_claim() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("stord.db");
        let store = crate::store::SessionStore::new(&db).unwrap();
        let backend = Arc::new(WitnessMockBackend::default());
        let mut svc = StorageServiceImpl::new(
            backend,
            Arc::new(SessionTable::new()),
            Arc::new(Metrics::new()),
            dir.path().to_path_buf(),
            vec!["local".to_string()],
            vec![dir.path().to_path_buf()],
            vec![],
            vec![],
            None,
        );
        svc.set_store(crate::store::SessionStore::new(&db).unwrap());
        let response = proto::storage_service_server::StorageService::restore_snapshot(
            &svc,
            Request::new(core_restore_snapshot_request(
                "op-no-capability",
                "vol-no-capability",
                "snap1",
            )),
        )
        .await
        .expect("capability refusal is a typed proto result")
        .into_inner();
        let (status, code, summary) = result_fields(&response);
        assert!(!status.eq_ignore_ascii_case("ok"), "{summary}");
        assert_eq!(code, "SNAPSHOT_UNSUPPORTED_BACKEND", "{summary}");
        assert_eq!(
            store
                .probe_snapshot_restore(
                    "op-no-capability",
                    "vol-no-capability",
                    "snap1",
                    CORE_SNAPSHOT_RESTORE_GENERATION,
                )
                .await
                .unwrap(),
            None,
            "a backend capability refusal must not write a pending claim"
        );
    }

    #[tokio::test]
    async fn core_restore_commit_persistence_failure_keeps_pending_claim_and_replay_verifies() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, store) = stored_core_service(dir.path());
        let carrier = dir.path().join("vol-commit-fail.img");
        let snap = dir.path().join("vol-commit-fail-snap1.img");
        std::fs::write(&carrier, b"live-content").unwrap();
        let identity = write_snapshot_artifact(&snap, b"snapshot-content");
        let db = dir.path().join("stord.db");
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TRIGGER fail_snapshot_restore_commit \
                 BEFORE UPDATE ON snapshot_restores \
                 WHEN NEW.state = 'committed' \
                 BEGIN SELECT RAISE(ABORT, 'injected commit failure'); END;",
            )
            .expect("install commit failure trigger");
        }
        let request = core_restore_snapshot_request("op-commit-fail", "vol-commit-fail", "snap1");

        let failed = call_restore_snapshot(&svc, request.clone()).await;
        let (status, code, summary) = result_fields(&failed);
        assert!(!status.eq_ignore_ascii_case("ok"), "{summary}");
        assert_eq!(code, "INTERNAL_ERROR", "{summary}");
        assert_eq!(
            std::fs::read(&carrier).unwrap(),
            b"snapshot-content",
            "the carrier may already be published when commit persistence fails"
        );
        assert_eq!(
            store
                .probe_snapshot_restore(
                    "op-commit-fail",
                    "vol-commit-fail",
                    "snap1",
                    CORE_SNAPSHOT_RESTORE_GENERATION,
                )
                .await
                .unwrap()
                .map(|claim| claim.state),
            Some(crate::store::SnapshotRestoreBegin::Pending),
            "a commit persistence failure must keep the pending claim for verified replay"
        );

        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute_batch("DROP TRIGGER fail_snapshot_restore_commit;")
                .expect("drop commit failure trigger");
        }
        // While pending, a changed snapshot identity still fails closed.
        rewrite_snapshot_artifact(&snap, b"snapshot-replacement", "v1:replacement");
        let changed = call_restore_snapshot(&svc, request.clone()).await;
        let (status, code, summary) = result_fields(&changed);
        assert!(!status.eq_ignore_ascii_case("ok"), "{summary}");
        assert_eq!(code, "CONFLICT", "{summary}");
        assert_eq!(std::fs::read(&carrier).unwrap(), b"snapshot-content");
        assert_eq!(
            store
                .probe_snapshot_restore(
                    "op-commit-fail",
                    "vol-commit-fail",
                    "snap1",
                    CORE_SNAPSHOT_RESTORE_GENERATION,
                )
                .await
                .unwrap()
                .map(|claim| claim.state),
            Some(crate::store::SnapshotRestoreBegin::Pending)
        );

        // Restoring the originally claimed identity lets the pending
        // operation re-verify and commit idempotently.
        rewrite_snapshot_artifact(&snap, b"snapshot-content", &identity);
        let replay = call_restore_snapshot(&svc, request).await;
        let (status, code, summary) = result_fields(&replay);
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "{status} {code} {summary}"
        );
        assert_eq!(std::fs::read(&carrier).unwrap(), b"snapshot-content");
        assert_eq!(
            store
                .probe_snapshot_restore(
                    "op-commit-fail",
                    "vol-commit-fail",
                    "snap1",
                    CORE_SNAPSHOT_RESTORE_GENERATION,
                )
                .await
                .unwrap()
                .map(|claim| claim.state),
            Some(crate::store::SnapshotRestoreBegin::Committed)
        );
    }

    #[tokio::test]
    async fn core_restore_pending_claim_with_newly_opened_session_refuses_without_touching_carrier()
    {
        let dir = tempfile::tempdir().unwrap();
        let (svc, store) = stored_core_service(dir.path());
        let carrier = dir.path().join("vol-session-race.img");
        let snap = dir.path().join("vol-session-race-snap1.img");
        std::fs::write(&carrier, b"live-content").unwrap();
        let identity = write_snapshot_artifact(&snap, b"snapshot-content");
        assert_eq!(
            store
                .begin_snapshot_restore(
                    "op-session-race",
                    "vol-session-race",
                    "snap1",
                    CORE_SNAPSHOT_RESTORE_GENERATION,
                    &identity,
                )
                .await
                .unwrap(),
            crate::store::SnapshotRestoreBegin::Started
        );
        svc.sessions().upsert(Session {
            backend_handle: String::new(),
            volume_id: "vol-session-race".to_string(),
            vm_id: Some("vm-race".to_string()),
            attachment_handle: "local-vol-session-race-vol-session-race.img".to_string(),
            copy_id: None,
            export_kind: "raw".to_string(),
            export_path: carrier.to_string_lossy().to_string(),
            runtime_status: "open".to_string(),
            backend_class: "local".to_string(),

            backend_locator: String::new(),
            open_options: String::new(),
            device_policy: String::new(),
        });

        let result = call_restore_snapshot(
            &svc,
            core_restore_snapshot_request("op-session-race", "vol-session-race", "snap1"),
        )
        .await;
        let (status, code, summary) = result_fields(&result);
        assert!(!status.eq_ignore_ascii_case("ok"), "{summary}");
        assert_eq!(code, "VOLUME_IN_USE", "{summary}");
        assert_eq!(
            std::fs::read(&carrier).unwrap(),
            b"live-content",
            "an appearing session must prevent the pending restore from touching the carrier"
        );
        assert_eq!(
            store
                .probe_snapshot_restore(
                    "op-session-race",
                    "vol-session-race",
                    "snap1",
                    CORE_SNAPSHOT_RESTORE_GENERATION,
                )
                .await
                .unwrap()
                .map(|claim| claim.state),
            Some(crate::store::SnapshotRestoreBegin::Pending)
        );
    }

    /// #1003: a backend that does not serve a detached local carrier (a
    /// network/device class) is a capability refusal, not a missing internal
    /// session. Even a carrier-shaped file in the runtime dir must not be
    /// guessed at for such a class.
    #[tokio::test]
    async fn detached_non_local_restore_returns_typed_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, _backend) = make_witness_service(dir.path());
        std::fs::write(dir.path().join("vol-net.img"), b"payload").unwrap();

        let resp = proto::storage_service_server::StorageService::restore_snapshot(
            &svc,
            Request::new(restore_snapshot_request("vol-net", "snap1")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&resp.into_inner());
        assert!(!status.eq_ignore_ascii_case("ok"), "{summary}");
        assert_eq!(code, "SNAPSHOT_UNSUPPORTED_BACKEND", "{summary}");
        assert!(
            summary.contains("ceph"),
            "the refusal must name the backend that declined: {summary}"
        );
    }

    /// #1003: the delete twin of the typed refusal above.
    #[tokio::test]
    async fn detached_non_local_delete_snapshot_returns_typed_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, _backend) = make_witness_service(dir.path());
        std::fs::write(dir.path().join("vol-net.img"), b"payload").unwrap();

        let resp = proto::storage_service_server::StorageService::delete_snapshot(
            &svc,
            Request::new(delete_snapshot_request("vol-net", "snap1")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&resp.into_inner());
        assert!(!status.eq_ignore_ascii_case("ok"), "{summary}");
        assert_eq!(code, "SNAPSHOT_UNSUPPORTED_BACKEND", "{summary}");
        assert!(
            summary.contains("ceph"),
            "the refusal must name the backend that declined: {summary}"
        );
    }

    /// #1003: the local file backend serves `nfs` too, so the carrier flag
    /// alone cannot decide the refusal. A recorded non-local class must yield
    /// the typed refusal for all three sessionless verbs and must never act on
    /// a same-id runtime-dir file. Boxed because production erases the
    /// backend.
    #[tokio::test]
    async fn detached_nfs_class_refuses_all_snapshot_verbs_typed() {
        let dir = tempfile::tempdir().unwrap();
        // Production erases the backend to `Box<dyn StorageBackend>`, so this
        // also pins the new class-hint forwarding.
        let backend: Arc<Box<dyn StorageBackend>> =
            Arc::new(Box::new(LocalFileBackend::new(dir.path().to_path_buf())));
        backend.note_volume_class("vol-nfs", "nfs").await;
        // A stray same-id local file must not be mistaken for the nfs volume's
        // carrier once its class is known.
        std::fs::write(dir.path().join("vol-nfs.img"), b"wrong object").unwrap();
        let svc = StorageServiceImpl::new(
            backend,
            Arc::new(SessionTable::new()),
            Arc::new(Metrics::new()),
            dir.path().to_path_buf(),
            vec!["local".to_string(), "nfs".to_string()],
            vec![dir.path().to_path_buf()],
            vec![],
            vec![],
            None,
        );

        let snapshot = proto::storage_service_server::StorageService::prepare_snapshot(
            &svc,
            Request::new(prepare_snapshot_request("vol-nfs", "snap1")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&snapshot.into_inner());
        assert!(!status.eq_ignore_ascii_case("ok"), "{summary}");
        assert_eq!(code, "SNAPSHOT_UNSUPPORTED_BACKEND", "{summary}");
        assert!(
            summary.contains("nfs"),
            "the refusal must name the recorded class: {summary}"
        );
        assert!(
            !dir.path().join("vol-nfs-snap1.img").exists(),
            "a known nfs class must never snapshot a same-id runtime-dir file"
        );

        let restore = proto::storage_service_server::StorageService::restore_snapshot(
            &svc,
            Request::new(restore_snapshot_request("vol-nfs", "snap1")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&restore.into_inner());
        assert!(!status.eq_ignore_ascii_case("ok"), "{summary}");
        assert_eq!(code, "SNAPSHOT_UNSUPPORTED_BACKEND", "{summary}");
        assert!(summary.contains("nfs"), "{summary}");

        let delete = proto::storage_service_server::StorageService::delete_snapshot(
            &svc,
            Request::new(delete_snapshot_request("vol-nfs", "snap1")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&delete.into_inner());
        assert!(!status.eq_ignore_ascii_case("ok"), "{summary}");
        assert_eq!(code, "SNAPSHOT_UNSUPPORTED_BACKEND", "{summary}");
        assert!(summary.contains("nfs"), "{summary}");
        assert_eq!(
            std::fs::read(dir.path().join("vol-nfs.img")).unwrap(),
            b"wrong object",
            "a refused nfs verb must not touch the same-id local file"
        );
    }

    /// #1003 review: `local-file` and `localdisk` are the legacy aliases the
    /// open allowlist accepts for the same runtime-dir carrier. A recorded
    /// alias must keep the detached lifecycle, not be mistaken for a foreign
    /// class by the new class gate.
    #[tokio::test]
    async fn detached_legacy_local_aliases_keep_the_carrier_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let backend: Arc<Box<dyn StorageBackend>> =
            Arc::new(Box::new(LocalFileBackend::new(dir.path().to_path_buf())));
        let svc = StorageServiceImpl::new(
            backend.clone(),
            Arc::new(SessionTable::new()),
            Arc::new(Metrics::new()),
            dir.path().to_path_buf(),
            vec![
                "local".to_string(),
                "local-file".to_string(),
                "localdisk".to_string(),
            ],
            vec![dir.path().to_path_buf()],
            vec![],
            vec![],
            None,
        );

        for (volume_id, alias) in [
            ("vol-legacy-file", "local-file"),
            ("vol-legacy-disk", "localdisk"),
        ] {
            backend.note_volume_class(volume_id, alias).await;
            let carrier = dir.path().join(format!("{volume_id}.img"));
            std::fs::write(&carrier, b"original-bytes").unwrap();

            let snapshot = proto::storage_service_server::StorageService::prepare_snapshot(
                &svc,
                Request::new(prepare_snapshot_request(volume_id, "snap1")),
            )
            .await
            .unwrap();
            let (status, code, summary) = result_fields(&snapshot.into_inner());
            assert!(
                status.eq_ignore_ascii_case("ok"),
                "{alias} snapshot must stay on the detached carrier: {status} {code} {summary}"
            );

            std::fs::write(&carrier, b"drifted-bytes").unwrap();
            let restore = proto::storage_service_server::StorageService::restore_snapshot(
                &svc,
                Request::new(restore_snapshot_request(volume_id, "snap1")),
            )
            .await
            .unwrap();
            let (status, code, summary) = result_fields(&restore.into_inner());
            assert!(
                status.eq_ignore_ascii_case("ok"),
                "{alias} restore must stay on the detached carrier: {status} {code} {summary}"
            );
            assert_eq!(std::fs::read(&carrier).unwrap(), b"original-bytes");

            let delete = proto::storage_service_server::StorageService::delete_snapshot(
                &svc,
                Request::new(delete_snapshot_request(volume_id, "snap1")),
            )
            .await
            .unwrap();
            let (status, code, summary) = result_fields(&delete.into_inner());
            assert!(
                status.eq_ignore_ascii_case("ok"),
                "{alias} delete must stay on the detached carrier: {status} {code} {summary}"
            );
            assert!(!dir.path().join(format!("{volume_id}-snap1.img")).exists());
            assert_eq!(
                std::fs::read(&carrier).unwrap(),
                b"original-bytes",
                "delete must not touch the live carrier"
            );
        }
    }

    /// #1003: `prepare_snapshot` on a detached non-local class was the
    /// reported symptom (`NOT_FOUND` with `resource = "session"` for `nfs`);
    /// it now returns the same typed refusal as restore/delete.
    #[tokio::test]
    async fn detached_non_local_snapshot_returns_typed_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, _backend) = make_witness_service(dir.path());
        std::fs::write(dir.path().join("vol-net.img"), b"payload").unwrap();

        let resp = proto::storage_service_server::StorageService::prepare_snapshot(
            &svc,
            Request::new(prepare_snapshot_request("vol-net", "snap1")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&resp.into_inner());
        assert!(!status.eq_ignore_ascii_case("ok"), "{summary}");
        assert_eq!(code, "SNAPSHOT_UNSUPPORTED_BACKEND", "{summary}");
        assert!(
            summary.contains("ceph"),
            "the refusal must name the backend that declined: {summary}"
        );
    }

    #[tokio::test]
    async fn destroy_volume_refuses_while_a_session_is_open() {
        // #522 DP3: an open stord session blocks the destroy — the
        // agent is the cooperative close-then-destroy caller; stord is
        // the defense for every other caller. The backing file must
        // survive the refusal.
        let dir = tempfile::tempdir().unwrap();
        let svc = make_service(dir.path(), vec![dir.path().to_path_buf()]);
        let img = dir.path().join("vol-open.img");
        std::fs::write(&img, b"payload").unwrap();
        svc.sessions().upsert(Session {
            backend_handle: String::new(),
            volume_id: "vol-open".to_string(),
            vm_id: None,
            attachment_handle: "local-vol-open-vol-open.img".to_string(),
            copy_id: None,
            export_kind: "raw".to_string(),
            export_path: img.to_string_lossy().to_string(),
            runtime_status: "open".to_string(),
            backend_class: "local".to_string(),

            backend_locator: String::new(),
            open_options: String::new(),
            device_policy: String::new(),
        });

        let resp = proto::storage_service_server::StorageService::destroy_volume(
            &svc,
            Request::new(destroy_request("vol-open", "vol-open.img")),
        )
        .await
        .unwrap();
        let inner = resp.into_inner();
        let (status, code, summary) = result_fields(&inner);
        assert_ne!(status, "ok", "an open session must refuse the destroy");
        assert_eq!(
            code, "VOLUME_IN_USE",
            "an open session must surface the typed in-use refusal"
        );
        assert!(
            summary.contains("close it before destroying"),
            "the refusal must name the close-first path: {summary}"
        );
        assert!(
            img.exists(),
            "the backing file must survive a refused destroy"
        );
    }

    #[tokio::test]
    async fn destroy_volume_rejects_a_locator_outside_the_path_allowlist() {
        // The removal path runs the same allowlist hardening the open
        // path runs — a traversal locator on a destroy is worse than
        // on a write.
        let dir = tempfile::tempdir().unwrap();
        let allowed = dir.path().join("allowed");
        std::fs::create_dir_all(&allowed).unwrap();
        let svc = make_service(dir.path(), vec![allowed]);

        let resp = proto::storage_service_server::StorageService::destroy_volume(
            &svc,
            Request::new(destroy_request("vol-x", "../escape.img")),
        )
        .await
        .unwrap();
        let (status, _, _) = result_fields(&resp.into_inner());
        assert_ne!(status, "ok", "a traversal locator must be refused");
    }

    #[tokio::test]
    async fn destroy_volume_rejects_a_symlink_escaping_the_path_allowlist() {
        // A symlink inside the approved root that resolves outside it must not
        // turn the removal path into an arbitrary unlink.
        let dir = tempfile::tempdir().unwrap();
        let allowed = dir.path().join("allowed");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let target = outside.join("keep.img");
        std::fs::write(&target, b"keep").unwrap();
        std::os::unix::fs::symlink(&target, allowed.join("vol-link.img")).unwrap();
        let svc = make_service(dir.path(), vec![allowed.clone()]);

        let resp = proto::storage_service_server::StorageService::destroy_volume(
            &svc,
            Request::new(destroy_request("vol-link", "vol-link.img")),
        )
        .await
        .unwrap();
        let (status, code, summary) = result_fields(&resp.into_inner());
        assert_ne!(
            status, "ok",
            "a symlink escaping the allowlist must be refused"
        );
        assert!(
            !code.is_empty(),
            "the refusal must carry a typed code: {summary}"
        );
        assert!(target.exists(), "the symlink target must survive");
        assert!(
            allowed.join("vol-link.img").symlink_metadata().is_ok(),
            "the refused symlink itself must remain"
        );
    }

    // ============================================================
    // E07.3 — export lease witness handler wiring
    // ============================================================

    use std::sync::atomic::{AtomicUsize, Ordering};

    const WITNESS_FSID: &str = "0123456789abcdef";

    /// A backend whose `open` succeeds without a filesystem, so the handler
    /// gate (not an NFS fstype fence) is what the test observes. Every other
    /// method is unused by the open/release paths.
    #[derive(Default)]
    struct WitnessMockBackend {
        opens: AtomicUsize,
        attach_calls: AtomicUsize,
        provision_calls: AtomicUsize,
        /// Runtime root used to resolve relative locators exactly like the
        /// real local backend does, so replay identity checks see a carrier
        /// path consistent with the requested canonical locator.
        runtime_dir: Option<std::path::PathBuf>,
        opened_export_paths: std::sync::Mutex<std::collections::HashMap<String, String>>,
        /// When set, this mock advertises local provisioning and deliberately
        /// writes an exact-sized carrier before returning a typed failure.
        provision_failure_dir: Option<std::path::PathBuf>,
        provision_failure_leave_artifact: bool,
        provision_failure_resource_exhausted: bool,
    }

    impl WitnessMockBackend {
        fn opens(&self) -> usize {
            self.opens.load(Ordering::SeqCst)
        }

        fn attach_calls(&self) -> usize {
            self.attach_calls.load(Ordering::SeqCst)
        }

        fn provision_calls(&self) -> usize {
            self.provision_calls.load(Ordering::SeqCst)
        }

        fn export_path(&self, volume_id: &str, locator: &BackendLocator) -> String {
            let path = std::path::Path::new(&locator.locator);
            if path.is_absolute() {
                return path.to_string_lossy().to_string();
            }
            match &self.runtime_dir {
                Some(dir) => dir.join(path).to_string_lossy().to_string(),
                None => format!("/mock/{volume_id}.img"),
            }
        }
    }

    #[tonic::async_trait]
    impl StorageBackend for WitnessMockBackend {
        fn backend_id(&self) -> &'static str {
            // #1003: this mock serves no detached local carrier (the trait
            // default), exactly like a network class. Naming it lets the
            // sessionless snapshot refusals be asserted on the backend label.
            "ceph"
        }

        async fn open(
            &self,
            volume_id: &str,
            locator: &BackendLocator,
            _policy: &DevicePolicy,
        ) -> Result<chv_stord_backends::VolumeExport, ChvError> {
            self.opens.fetch_add(1, Ordering::SeqCst);
            let export_path = self.export_path(volume_id, locator);
            self.opened_export_paths
                .lock()
                .unwrap()
                .insert(volume_id.to_string(), export_path.clone());
            Ok(chv_stord_backends::VolumeExport {
                export_kind: "raw".to_string(),
                export_path,
                attachment_handle: format!("mock-{volume_id}"),
            })
        }

        async fn close(&self, _volume_id: &str, _handle: &str) -> Result<(), ChvError> {
            Ok(())
        }

        async fn attach(
            &self,
            volume_id: &str,
            handle: &str,
            _vm_id: &str,
        ) -> Result<chv_stord_backends::VolumeExport, ChvError> {
            self.attach_calls.fetch_add(1, Ordering::SeqCst);
            let export_path = self
                .opened_export_paths
                .lock()
                .unwrap()
                .get(volume_id)
                .cloned()
                .unwrap_or_else(|| format!("/mock/{volume_id}.img"));
            Ok(chv_stord_backends::VolumeExport {
                export_kind: "raw".to_string(),
                export_path,
                attachment_handle: handle.to_string(),
            })
        }

        async fn detach(
            &self,
            _volume_id: &str,
            _handle: &str,
            _ownership: chv_common::AttachmentOwnership,
            _force: bool,
        ) -> Result<(), ChvError> {
            Ok(())
        }

        async fn health(
            &self,
            _volume_id: &str,
            _handle: &str,
        ) -> Result<chv_stord_backends::BackendHealth, ChvError> {
            panic!("not needed for witness handler tests")
        }

        async fn resize(
            &self,
            _volume_id: &str,
            _handle: &str,
            _new_size_bytes: u64,
        ) -> Result<(), ChvError> {
            Ok(())
        }

        async fn prepare_snapshot(
            &self,
            _volume_id: &str,
            _handle: &str,
            _ownership: chv_common::AttachmentOwnership,
            _snapshot_name: &str,
        ) -> Result<(), ChvError> {
            panic!("not needed for witness handler tests")
        }

        async fn prepare_clone(
            &self,
            _volume_id: &str,
            _handle: &str,
            _ownership: chv_common::AttachmentOwnership,
            _clone_name: &str,
        ) -> Result<(), ChvError> {
            panic!("not needed for witness handler tests")
        }

        async fn restore_snapshot(
            &self,
            _volume_id: &str,
            _handle: &str,
            _snapshot_name: &str,
        ) -> Result<(), ChvError> {
            panic!("not needed for witness handler tests")
        }

        async fn delete_snapshot(
            &self,
            _volume_id: &str,
            _handle: &str,
            _snapshot_name: &str,
        ) -> Result<(), ChvError> {
            panic!("not needed for witness handler tests")
        }

        async fn destroy(
            &self,
            _volume_id: &str,
            locator: &BackendLocator,
        ) -> Result<(), ChvError> {
            // The hermetic harness has no real backend; model the unlink so
            // the destroy-guard tests can assert the file's fate.
            let _ = std::fs::remove_file(&locator.locator);
            Ok(())
        }

        async fn set_device_policy(
            &self,
            _volume_id: &str,
            _handle: &str,
            _policy: &DevicePolicy,
        ) -> Result<(), ChvError> {
            Ok(())
        }

        async fn read_block(
            &self,
            _volume_id: &str,
            _handle: &str,
            _offset: u64,
            length: u64,
        ) -> Result<Vec<u8>, ChvError> {
            Ok(vec![0u8; length as usize])
        }

        async fn write_block(
            &self,
            _volume_id: &str,
            _handle: &str,
            _offset: u64,
            _data: &[u8],
        ) -> Result<(), ChvError> {
            Ok(())
        }

        async fn sync_volume(&self, _volume_id: &str, _handle: &str) -> Result<(), ChvError> {
            Ok(())
        }

        async fn verify_export(&self, _locator: &BackendLocator) -> Result<(), ChvError> {
            Ok(())
        }

        async fn volume_size(&self, _volume_id: &str, _handle: &str) -> Result<u64, ChvError> {
            Ok(1024 * 1024)
        }

        async fn create_receiving_volume(
            &self,
            _volume_id: &str,
            _size_bytes: u64,
            _format: &str,
        ) -> Result<chv_stord_backends::VolumeExport, ChvError> {
            panic!("not needed for witness handler tests")
        }

        fn supports_provision(&self, backend_class: &str) -> bool {
            self.provision_failure_dir.is_some() && backend_class == "local"
        }

        async fn provision(
            &self,
            _volume_id: &str,
            locator: &BackendLocator,
            size_bytes: u64,
        ) -> Result<chv_stord_backends::VolumeExport, ChvError> {
            self.provision_calls.fetch_add(1, Ordering::SeqCst);
            let Some(dir) = &self.provision_failure_dir else {
                return Err(ChvError::InvalidArgument {
                    field: "backend_class".to_string(),
                    reason: "mock provisioning is not enabled".to_string(),
                });
            };
            if self.provision_failure_leave_artifact {
                let path = dir.join(&locator.locator);
                std::fs::write(&path, vec![0u8; size_bytes as usize]).map_err(|error| {
                    ChvError::BackendUnavailable {
                        backend: "local".to_string(),
                        reason: format!("failed to write mock carrier: {error}"),
                    }
                })?;
            }
            if self.provision_failure_resource_exhausted {
                Err(ChvError::ResourceExhausted {
                    reason: "injected pre-side-effect capacity refusal".to_string(),
                })
            } else {
                Err(ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: "injected provision failure after writing carrier".to_string(),
                })
            }
        }

        fn supports_artifact_stat(&self, backend_class: &str) -> bool {
            backend_class == "local" && self.provision_failure_dir.is_some()
        }

        async fn stat_artifact(
            &self,
            _volume_id: &str,
            locator: &BackendLocator,
        ) -> Result<chv_stord_backends::r#trait::ArtifactStat, ChvError> {
            let Some(dir) = &self.provision_failure_dir else {
                return Err(ChvError::InvalidArgument {
                    field: "backend_class".to_string(),
                    reason: "mock artifact stat is not enabled".to_string(),
                });
            };
            let path = dir.join(&locator.locator);
            match std::fs::metadata(&path) {
                Ok(meta) if meta.is_file() => Ok(chv_stord_backends::r#trait::ArtifactStat {
                    exists: true,
                    part_in_flight: false,
                    size_bytes: meta.len(),
                }),
                Ok(_) => Ok(chv_stord_backends::r#trait::ArtifactStat {
                    exists: false,
                    part_in_flight: false,
                    size_bytes: 0,
                }),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    Ok(chv_stord_backends::r#trait::ArtifactStat {
                        exists: false,
                        part_in_flight: false,
                        size_bytes: 0,
                    })
                }
                Err(error) => Err(ChvError::BackendUnavailable {
                    backend: "local".to_string(),
                    reason: format!("failed to stat mock carrier {}: {error}", path.display()),
                }),
            }
        }
    }

    fn create_volume_request(
        operation_id: &str,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        size_bytes: u64,
        options: &[(&str, &str)],
    ) -> proto::CreateVolumeRequest {
        proto::CreateVolumeRequest {
            meta: Some(proto::Meta {
                operation_id: operation_id.to_string(),
                request_unix_ms: 0,
            }),
            volume_id: volume_id.to_string(),
            backend: Some(proto::BackendLocator {
                backend_class: backend_class.to_string(),
                locator: locator.to_string(),
                options: options
                    .iter()
                    .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
                    .collect(),
            }),
            size_bytes,
        }
    }

    fn make_service_with_store(
        runtime_dir: &std::path::Path,
        allowlist: Vec<String>,
        store: crate::store::SessionStore,
    ) -> StorageServiceImpl<LocalFileBackend> {
        let mut svc = make_service(runtime_dir, vec![runtime_dir.to_path_buf()]);
        svc.backend_allowlist = allowlist;
        svc.set_store(store);
        svc
    }

    fn claim_count(db_path: &std::path::Path) -> i64 {
        let conn = rusqlite::Connection::open(db_path).unwrap();
        conn.query_row("SELECT COUNT(*) FROM volume_mutation_claims", [], |row| {
            row.get(0)
        })
        .unwrap()
    }

    fn create_digest(volume_id: &str, options: &[(&str, &str)], size_bytes: u64) -> String {
        let locator = BackendLocator {
            backend_class: "local".to_string(),
            locator: format!("{volume_id}.img"),
            options: options
                .iter()
                .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
                .collect(),
        };
        StorageServiceImpl::<LocalFileBackend>::create_volume_parameter_digest(
            volume_id, &locator, size_bytes,
        )
    }

    #[tokio::test]
    async fn create_volume_provisions_raw_carrier_without_session_and_replays_committed() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("stord.db");
        let store = crate::store::SessionStore::new(&db_path).unwrap();
        let svc = make_service_with_store(dir.path(), vec!["local".to_string()], store);
        let options = [("image_type", "raw"), ("migratable", "true")];
        let req = create_volume_request(
            "op-create-1",
            "vol-create",
            "local",
            "vol-create.img",
            4096,
            &options,
        );
        let resp =
            proto::storage_service_server::StorageService::create_volume(&svc, Request::new(req))
                .await
                .unwrap()
                .into_inner();
        let (status, code, summary) = result_fields(resp.result.as_ref().unwrap());
        assert_eq!(status, "OK", "{code} {summary}");
        assert_eq!(resp.volume_id, "vol-create");
        assert_eq!(resp.export_kind, "raw");
        assert_eq!(resp.size_bytes, 4096);
        assert_eq!(
            resp.export_path,
            dir.path().join("vol-create.img").to_string_lossy()
        );
        let path = dir.path().join("vol-create.img");
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 4096);
        assert!(
            svc.sessions().list().is_empty(),
            "standalone provision must leave no open session/handle"
        );
        assert!(
            !dir.path().join(".chv").exists(),
            "local provision must leave no lease/witness state"
        );
        assert_eq!(claim_count(&db_path), 1);

        // Committed replay is authoritative success without rewriting or
        // truncating the artifact, and still leaves no session.
        std::fs::write(&path, b"kept").unwrap();
        let replay = proto::storage_service_server::StorageService::create_volume(
            &svc,
            Request::new(create_volume_request(
                "op-create-1",
                "vol-create",
                "local",
                "vol-create.img",
                4096,
                &options,
            )),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            replay.result.as_ref().unwrap().error_code,
            ErrorCode::OK.to_string(),
            "committed replay must succeed: {}",
            replay.result.as_ref().unwrap().human_summary
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"kept");
        assert!(svc.sessions().list().is_empty());

        // Operation-ID reuse with different parameters is a typed conflict.
        for (label, req) in [
            (
                "different size",
                create_volume_request(
                    "op-create-1",
                    "vol-create",
                    "local",
                    "vol-create.img",
                    8192,
                    &options,
                ),
            ),
            (
                "different volume",
                create_volume_request(
                    "op-create-1",
                    "vol-other",
                    "local",
                    "vol-other.img",
                    4096,
                    &options,
                ),
            ),
        ] {
            let resp = proto::storage_service_server::StorageService::create_volume(
                &svc,
                Request::new(req),
            )
            .await
            .unwrap()
            .into_inner();
            assert_eq!(
                resp.result.as_ref().unwrap().error_code,
                ErrorCode::CONFLICT.to_string(),
                "{label} must conflict: {}",
                resp.result.as_ref().unwrap().human_summary
            );
            assert!(
                !dir.path().join("vol-other.img").exists(),
                "{label} must not provision a carrier"
            );
        }
        assert!(svc.sessions().list().is_empty());
    }

    #[tokio::test]
    async fn create_volume_refuses_invalid_inputs_before_claim_or_artifact() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("stord.db");
        let store = crate::store::SessionStore::new(&db_path).unwrap();
        let svc = make_service_with_store(
            dir.path(),
            vec![
                "local".to_string(),
                "lvm".to_string(),
                "nfs".to_string(),
                "ceph".to_string(),
            ],
            store,
        );
        let max_plus_one = chv_hypervisor_api::resources::MAX_VOLUME_BYTES as u64 + 1;
        let cases: Vec<(&str, proto::CreateVolumeRequest)> = vec![
            (
                "unsafe volume id",
                create_volume_request("op-bad-id", "../vol", "local", "../vol.img", 4096, &[]),
            ),
            (
                "empty operation id",
                create_volume_request("  ", "vol-bad", "local", "vol-bad.img", 4096, &[]),
            ),
            (
                "non-local lvm class",
                create_volume_request("op-bad-class", "vol-bad", "lvm", "vol-bad.img", 4096, &[]),
            ),
            (
                "non-local nfs class",
                create_volume_request("op-bad-class", "vol-bad", "nfs", "vol-bad.img", 4096, &[]),
            ),
            (
                "non-canonical locator",
                create_volume_request("op-bad-locator", "vol-bad", "local", "other.img", 4096, &[]),
            ),
            (
                "zero size",
                create_volume_request("op-bad-size", "vol-bad", "local", "vol-bad.img", 0, &[]),
            ),
            (
                "oversized",
                create_volume_request(
                    "op-bad-size",
                    "vol-bad",
                    "local",
                    "vol-bad.img",
                    max_plus_one,
                    &[],
                ),
            ),
            (
                "nfs option on local",
                create_volume_request(
                    "op-bad-nfs",
                    "vol-bad",
                    "local",
                    "vol-bad.img",
                    4096,
                    &[("nfs_mount_path", "/mnt/chv-shared")],
                ),
            ),
            (
                "unknown option",
                create_volume_request(
                    "op-bad-option",
                    "vol-bad",
                    "local",
                    "vol-bad.img",
                    4096,
                    &[("unexpected", "1")],
                ),
            ),
            (
                "qcow2 image",
                create_volume_request(
                    "op-bad-image",
                    "vol-bad",
                    "local",
                    "vol-bad.img",
                    4096,
                    &[("image_type", "qcow2")],
                ),
            ),
            (
                "invalid migratable",
                create_volume_request(
                    "op-bad-migratable",
                    "vol-bad",
                    "local",
                    "vol-bad.img",
                    4096,
                    &[("migratable", "maybe")],
                ),
            ),
        ];
        for (label, req) in cases {
            let resp = proto::storage_service_server::StorageService::create_volume(
                &svc,
                Request::new(req),
            )
            .await
            .unwrap()
            .into_inner();
            let result = resp.result.as_ref().expect("typed refusal");
            assert_ne!(
                result.error_code,
                ErrorCode::OK.to_string(),
                "{label} must be refused"
            );
            assert_eq!(
                result.error_code,
                ErrorCode::INVALID_ARGUMENT.to_string(),
                "{label} must be a typed invalid-argument refusal: {}",
                result.human_summary
            );
        }
        // Missing backend is refused too.
        let resp = proto::storage_service_server::StorageService::create_volume(
            &svc,
            Request::new(proto::CreateVolumeRequest {
                meta: Some(proto::Meta {
                    operation_id: "op-no-backend".to_string(),
                    request_unix_ms: 0,
                }),
                volume_id: "vol-bad".to_string(),
                backend: None,
                size_bytes: 4096,
            }),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            resp.result.as_ref().unwrap().error_code,
            ErrorCode::INVALID_ARGUMENT.to_string()
        );
        assert_eq!(claim_count(&db_path), 0);
        assert!(
            std::fs::read_dir(dir.path())
                .unwrap()
                .flatten()
                .all(|entry| {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    !name.contains(".img") && !name.ends_with(".part")
                }),
            "refused creates must not leave artifacts/markers"
        );
        assert!(svc.sessions().list().is_empty());
    }

    #[tokio::test]
    async fn create_volume_requires_durable_store() {
        let dir = tempfile::tempdir().unwrap();
        let svc = make_service(dir.path(), vec![dir.path().to_path_buf()]);
        let err = proto::storage_service_server::StorageService::create_volume(
            &svc,
            Request::new(create_volume_request(
                "op-no-store",
                "vol-no-store",
                "local",
                "vol-no-store.img",
                4096,
                &[],
            )),
        )
        .await
        .expect_err("durable operation storage is required");
        assert_eq!(err.code(), tonic::Code::FailedPrecondition);
        assert!(
            !dir.path().join("vol-no-store.img").exists(),
            "a service without durable claims must not provision"
        );
    }

    #[tokio::test]
    async fn create_volume_refuses_existing_artifact_and_open_session_without_claim() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("stord.db");
        let store = crate::store::SessionStore::new(&db_path).unwrap();
        let svc = make_service_with_store(dir.path(), vec!["local".to_string()], store);

        let existing = dir.path().join("vol-existing.img");
        std::fs::write(&existing, b"provenance").unwrap();
        let resp = proto::storage_service_server::StorageService::create_volume(
            &svc,
            Request::new(create_volume_request(
                "op-existing",
                "vol-existing",
                "local",
                "vol-existing.img",
                4096,
                &[],
            )),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            resp.result.as_ref().unwrap().error_code,
            ErrorCode::ALREADY_EXISTS.to_string(),
            "{}",
            resp.result.as_ref().unwrap().human_summary
        );
        assert_eq!(
            std::fs::read(&existing).unwrap(),
            b"provenance",
            "an existing artifact must never be truncated or overwritten"
        );
        assert_eq!(claim_count(&db_path), 0);

        // In-flight publish temp sibling is ambiguous/conflicting.
        let part = dir.path().join(".vol-part.img.1234.part");
        std::fs::write(&part, b"partial").unwrap();
        let resp = proto::storage_service_server::StorageService::create_volume(
            &svc,
            Request::new(create_volume_request(
                "op-part",
                "vol-part",
                "local",
                "vol-part.img",
                4096,
                &[],
            )),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            resp.result.as_ref().unwrap().error_code,
            ErrorCode::CONFLICT.to_string()
        );
        assert!(part.exists());
        assert_eq!(claim_count(&db_path), 0);

        // Any open session for the volume blocks create before claim/write.
        svc.sessions().upsert(Session {
            backend_handle: String::new(),
            volume_id: "vol-open".to_string(),
            vm_id: None,
            attachment_handle: "local-vol-open-vol-open.img".to_string(),
            copy_id: None,
            export_kind: "raw".to_string(),
            export_path: dir
                .path()
                .join("vol-open.img")
                .to_string_lossy()
                .into_owned(),
            runtime_status: "open".to_string(),
            backend_class: "local".to_string(),

            backend_locator: String::new(),
            open_options: String::new(),
            device_policy: String::new(),
        });
        let resp = proto::storage_service_server::StorageService::create_volume(
            &svc,
            Request::new(create_volume_request(
                "op-open",
                "vol-open",
                "local",
                "vol-open.img",
                4096,
                &[],
            )),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            resp.result.as_ref().unwrap().error_code,
            ErrorCode::VOLUME_IN_USE.to_string()
        );
        assert!(!dir.path().join("vol-open.img").exists());
        assert_eq!(claim_count(&db_path), 0);
    }

    #[tokio::test]
    async fn create_volume_failed_provision_releases_claim_and_refuses_leftover_artifact() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("stord.db");
        let store = crate::store::SessionStore::new(&db_path).unwrap();
        let backend = Arc::new(WitnessMockBackend {
            provision_failure_dir: Some(dir.path().to_path_buf()),
            provision_failure_leave_artifact: true,
            ..Default::default()
        });
        let mut svc = StorageServiceImpl::new(
            backend.clone(),
            Arc::new(SessionTable::new()),
            Arc::new(Metrics::new()),
            dir.path().to_path_buf(),
            vec!["local".to_string()],
            vec![],
            vec![],
            vec![],
            None,
        );
        svc.set_store(store);
        let options = [("image_type", "raw")];
        let request = || {
            create_volume_request(
                "op-provision-failure",
                "vol-provision-failure",
                "local",
                "vol-provision-failure.img",
                4096,
                &options,
            )
        };

        let resp = proto::storage_service_server::StorageService::create_volume(
            &svc,
            Request::new(request()),
        )
        .await
        .unwrap()
        .into_inner();
        assert_ne!(
            resp.result.as_ref().unwrap().error_code,
            ErrorCode::OK.to_string(),
            "the injected provision failure must be reported"
        );
        assert_eq!(
            backend.provision_calls(),
            1,
            "the handler must have attempted provisioning once"
        );
        assert_eq!(
            claim_count(&db_path),
            0,
            "a reported provision failure must release its pending claim"
        );
        let carrier = dir.path().join("vol-provision-failure.img");
        assert_eq!(
            std::fs::metadata(&carrier).unwrap().len(),
            4096,
            "the mock deliberately leaves a failed exact-sized carrier"
        );

        // Same-operation replay must fail closed on the leftover artifact and
        // must never promote the earlier reported failure to success.
        let replay = proto::storage_service_server::StorageService::create_volume(
            &svc,
            Request::new(request()),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            replay.result.as_ref().unwrap().error_code,
            ErrorCode::ALREADY_EXISTS.to_string(),
            "leftover carrier must be refused: {}",
            replay.result.as_ref().unwrap().human_summary
        );
        assert_eq!(backend.provision_calls(), 1);
        assert_eq!(claim_count(&db_path), 0);
        assert_eq!(std::fs::metadata(&carrier).unwrap().len(), 4096);
    }

    #[tokio::test]
    async fn create_volume_pre_side_effect_failure_releases_claim_for_retry() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("stord.db");
        let store = crate::store::SessionStore::new(&db_path).unwrap();
        let backend = Arc::new(WitnessMockBackend {
            provision_failure_dir: Some(dir.path().to_path_buf()),
            provision_failure_leave_artifact: false,
            provision_failure_resource_exhausted: true,
            ..Default::default()
        });
        let mut svc = StorageServiceImpl::new(
            backend.clone(),
            Arc::new(SessionTable::new()),
            Arc::new(Metrics::new()),
            dir.path().to_path_buf(),
            vec!["local".to_string()],
            vec![],
            vec![],
            vec![],
            None,
        );
        svc.set_store(store);
        let request = || {
            create_volume_request(
                "op-capacity-failure",
                "vol-capacity-failure",
                "local",
                "vol-capacity-failure.img",
                4096,
                &[],
            )
        };

        for attempt in 1..=2 {
            let resp = proto::storage_service_server::StorageService::create_volume(
                &svc,
                Request::new(request()),
            )
            .await
            .unwrap()
            .into_inner();
            assert_eq!(
                resp.result.as_ref().unwrap().error_code,
                ErrorCode::RESOURCE_EXHAUSTED.to_string(),
                "attempt {attempt}: {}",
                resp.result.as_ref().unwrap().human_summary
            );
            assert_eq!(
                backend.provision_calls(),
                attempt,
                "a pre-side-effect failure must release the claim so the same operation can retry"
            );
            assert_eq!(claim_count(&db_path), 0);
            assert!(
                !dir.path().join("vol-capacity-failure.img").exists(),
                "the failed pre-side-effect provision must leave no carrier"
            );
        }
    }

    #[tokio::test]
    async fn create_volume_pending_recovery_probes_artifact_and_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("stord.db");
        let store = crate::store::SessionStore::new(&db_path).unwrap();
        let digest = create_digest("vol-pending", &[], 4096);
        assert_eq!(
            store
                .begin_volume_mutation("op-pending", "vol-pending", "create", &digest, 4096)
                .await
                .unwrap(),
            crate::store::VolumeMutationBegin::Started
        );
        let svc = make_service_with_store(dir.path(), vec!["local".to_string()], store);
        let request = || {
            create_volume_request(
                "op-pending",
                "vol-pending",
                "local",
                "vol-pending.img",
                4096,
                &[],
            )
        };

        // Absent carrier under a pending claim is ambiguous -> conflict; the
        // handler must not guess or re-provision.
        let resp = proto::storage_service_server::StorageService::create_volume(
            &svc,
            Request::new(request()),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            resp.result.as_ref().unwrap().error_code,
            ErrorCode::CONFLICT.to_string(),
            "{}",
            resp.result.as_ref().unwrap().human_summary
        );
        assert!(!dir.path().join("vol-pending.img").exists());

        // Non-exact size also fails closed.
        let carrier = dir.path().join("vol-pending.img");
        std::fs::write(&carrier, vec![0u8; 1024]).unwrap();
        let resp = proto::storage_service_server::StorageService::create_volume(
            &svc,
            Request::new(request()),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            resp.result.as_ref().unwrap().error_code,
            ErrorCode::CONFLICT.to_string()
        );
        assert_eq!(std::fs::metadata(&carrier).unwrap().len(), 1024);

        // An open session while reconciling is ambiguous/in-use.
        svc.sessions().upsert(Session {
            backend_handle: String::new(),
            volume_id: "vol-pending".to_string(),
            vm_id: None,
            attachment_handle: "local-vol-pending-vol-pending.img".to_string(),
            copy_id: None,
            export_kind: "raw".to_string(),
            export_path: carrier.to_string_lossy().into_owned(),
            runtime_status: "open".to_string(),
            backend_class: "local".to_string(),

            backend_locator: String::new(),
            open_options: String::new(),
            device_policy: String::new(),
        });
        std::fs::write(&carrier, vec![0u8; 4096]).unwrap();
        let resp = proto::storage_service_server::StorageService::create_volume(
            &svc,
            Request::new(request()),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            resp.result.as_ref().unwrap().error_code,
            ErrorCode::VOLUME_IN_USE.to_string()
        );
        svc.sessions()
            .remove("vol-pending", "local-vol-pending-vol-pending.img");

        // Exact existence+size proves the prior attempt completed; recovery
        // commits the claim without re-provisioning.
        let resp = proto::storage_service_server::StorageService::create_volume(
            &svc,
            Request::new(request()),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            resp.result.as_ref().unwrap().error_code,
            ErrorCode::OK.to_string(),
            "{}",
            resp.result.as_ref().unwrap().human_summary
        );
        assert_eq!(resp.size_bytes, 4096);
        assert_eq!(resp.export_kind, "raw");
        // Commit happened: a later replay is on the committed fast path and
        // succeeds even if the carrier content changes.
        std::fs::write(&carrier, b"x").unwrap();
        let resp = proto::storage_service_server::StorageService::create_volume(
            &svc,
            Request::new(request()),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            resp.result.as_ref().unwrap().error_code,
            ErrorCode::OK.to_string()
        );
        assert_eq!(std::fs::read(&carrier).unwrap(), b"x");
        assert!(svc.sessions().list().is_empty());
    }

    #[tokio::test]
    async fn create_volume_serializes_concurrent_attempts_for_same_volume() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("stord.db");
        let store = crate::store::SessionStore::new(&db_path).unwrap();
        let svc = make_service_with_store(dir.path(), vec!["local".to_string()], store);
        let first = create_volume_request(
            "op-concurrent-a",
            "vol-race",
            "local",
            "vol-race.img",
            4096,
            &[],
        );
        let second = create_volume_request(
            "op-concurrent-b",
            "vol-race",
            "local",
            "vol-race.img",
            4096,
            &[],
        );
        let (a, b) = tokio::join!(
            proto::storage_service_server::StorageService::create_volume(&svc, Request::new(first)),
            proto::storage_service_server::StorageService::create_volume(
                &svc,
                Request::new(second)
            )
        );
        let a = a.unwrap().into_inner();
        let b = b.unwrap().into_inner();
        let ok_count = [&a, &b]
            .iter()
            .filter(|resp| resp.result.as_ref().unwrap().error_code == ErrorCode::OK)
            .count();
        assert_eq!(
            ok_count, 1,
            "the per-volume mutation gate must allow exactly one provisioning winner"
        );
        let loser = if a.result.as_ref().unwrap().error_code == ErrorCode::OK {
            &b
        } else {
            &a
        };
        assert_eq!(
            loser.result.as_ref().unwrap().error_code,
            ErrorCode::ALREADY_EXISTS.to_string()
        );
        assert_eq!(
            std::fs::metadata(dir.path().join("vol-race.img"))
                .unwrap()
                .len(),
            4096
        );
        assert_eq!(claim_count(&db_path), 1);
        assert!(svc.sessions().list().is_empty());
    }

    fn make_witness_service(
        runtime_dir: &std::path::Path,
    ) -> (
        StorageServiceImpl<WitnessMockBackend>,
        Arc<WitnessMockBackend>,
    ) {
        let backend = Arc::new(WitnessMockBackend {
            runtime_dir: Some(runtime_dir.to_path_buf()),
            ..Default::default()
        });
        let svc = StorageServiceImpl::new(
            backend.clone(),
            Arc::new(SessionTable::new()),
            Arc::new(Metrics::new()),
            runtime_dir.to_path_buf(),
            vec!["nfs".to_string(), "local".to_string()],
            vec![],
            vec![],
            vec![],
            None,
        );
        (svc, backend)
    }

    fn make_real_nfs_witness_service(
        runtime_dir: &std::path::Path,
    ) -> StorageServiceImpl<LocalFileBackend> {
        let backend = Arc::new(
            LocalFileBackend::new(runtime_dir.to_path_buf())
                .with_nfs_statfs(|_| Ok((0x6969_i64, 0x0123_4567_89ab_cdef_u64))),
        );
        StorageServiceImpl::new(
            backend,
            Arc::new(SessionTable::new()),
            Arc::new(Metrics::new()),
            runtime_dir.to_path_buf(),
            vec!["nfs".to_string(), "local".to_string()],
            vec![runtime_dir.to_path_buf()],
            vec![],
            vec![],
            None,
        )
    }

    fn nfs_locator(mount: &std::path::Path) -> proto::BackendLocator {
        proto::BackendLocator {
            backend_class: "nfs".to_string(),
            locator: mount.join("vol-1.img").to_string_lossy().to_string(),
            options: [
                (
                    "nfs_mount_path".to_string(),
                    mount.to_string_lossy().to_string(),
                ),
                ("nfs_fsid".to_string(), WITNESS_FSID.to_string()),
            ]
            .into_iter()
            .collect(),
        }
    }

    fn lease_grant(epoch: u64, holder: &str, operation: &str) -> proto::VolumeLeaseGrant {
        proto::VolumeLeaseGrant {
            lease_epoch: epoch,
            lease_holder_node_id: holder.to_string(),
            lease_operation_id: operation.to_string(),
            lease_expires_unix_ms: 1_700_000_030_000,
        }
    }

    fn nfs_open_request(
        mount: &std::path::Path,
        lease: Option<proto::VolumeLeaseGrant>,
    ) -> proto::OpenVolumeRequest {
        proto::OpenVolumeRequest {
            meta: Some(proto::Meta {
                operation_id: "op-open".to_string(),
                request_unix_ms: 0,
            }),
            volume_id: "vol-1".to_string(),
            backend: Some(nfs_locator(mount)),
            policy: None,
            lease,
            standby: false,
            attachment_id: String::new(),
        }
    }

    fn witness_path(mount: &std::path::Path) -> std::path::PathBuf {
        mount.join(".chv").join("leases").join("vol-1.lease")
    }

    fn read_witness(mount: &std::path::Path) -> crate::lease_witness::LeaseRecord {
        let bytes = std::fs::read(witness_path(mount)).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn nfs_open_without_a_grant_is_refused_before_creating_anything() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, backend) = make_witness_service(dir.path());

        let response = proto::storage_service_server::StorageService::open_volume(
            &svc,
            Request::new(nfs_open_request(dir.path(), None)),
        )
        .await
        .unwrap()
        .into_inner();
        let (status, _, summary) = result_fields(response.result.as_ref().unwrap());

        assert_ne!(status, "OK");
        assert!(
            summary.contains("NFS_LEASE_FENCED:"),
            "the refusal must carry the fenced code: {summary}"
        );
        assert_eq!(backend.opens(), 0, "the backend must not be opened");
        assert!(
            !dir.path().join("vol-1.img").exists(),
            "a refused nfs open must create no volume file"
        );
        assert!(
            !witness_path(dir.path()).exists(),
            "a refused open must not write a witness"
        );
    }

    #[tokio::test]
    async fn nfs_open_with_a_grant_writes_the_witness_then_opens() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, backend) = make_witness_service(dir.path());

        let response = proto::storage_service_server::StorageService::open_volume(
            &svc,
            Request::new(nfs_open_request(
                dir.path(),
                Some(lease_grant(1, "node-a", "op-open")),
            )),
        )
        .await
        .unwrap()
        .into_inner();
        let (status, _, summary) = result_fields(response.result.as_ref().unwrap());

        assert_eq!(status, "OK", "open should succeed: {summary}");
        assert_eq!(backend.opens(), 1);
        assert_eq!(
            response.export_path,
            dir.path().join("vol-1.img").to_string_lossy()
        );

        let record = read_witness(dir.path());
        assert_eq!(record.volume_id, "vol-1");
        assert_eq!(record.owner_node, "node-a");
        assert_eq!(record.epoch, 1);
        assert_eq!(record.state, crate::lease_witness::WitnessState::Held);
        assert_eq!(record.export_fsid, WITNESS_FSID);
    }

    #[tokio::test]
    async fn nfs_open_at_a_lower_epoch_is_fenced_and_does_not_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, backend) = make_witness_service(dir.path());

        let first = proto::storage_service_server::StorageService::open_volume(
            &svc,
            Request::new(nfs_open_request(
                dir.path(),
                Some(lease_grant(3, "node-a", "op-open")),
            )),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(first.result.as_ref().unwrap().status, "OK");
        assert_eq!(backend.opens(), 1);

        let stale = proto::storage_service_server::StorageService::open_volume(
            &svc,
            Request::new(nfs_open_request(
                dir.path(),
                Some(lease_grant(2, "node-b", "op-stale")),
            )),
        )
        .await
        .unwrap()
        .into_inner();
        let (status, _, summary) = result_fields(stale.result.as_ref().unwrap());

        assert_ne!(status, "OK");
        assert!(
            summary.contains("NFS_LEASE_FENCED:"),
            "a lower epoch must be fenced: {summary}"
        );
        assert_eq!(
            backend.opens(),
            1,
            "the fenced open must not reach the backend"
        );
        assert_eq!(read_witness(dir.path()).epoch, 3);
    }

    /// Issue #1395: after shared-storage migration activation the destination
    /// reconciles the export witness by replaying its lease-confirmed
    /// `OpenVolume` with the committed `E+1` grant. That must advance a live
    /// source witness at `E` to the destination holder, and same-epoch replays
    /// must require the exact committed operation id.
    #[tokio::test]
    async fn nfs_lease_confirmed_open_promotes_older_source_witness_to_destination_epoch() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, _backend) = make_witness_service(dir.path());

        let source = proto::storage_service_server::StorageService::open_volume(
            &svc,
            Request::new(nfs_open_request(
                dir.path(),
                Some(lease_grant(1, "node1", "op-source")),
            )),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            source.result.as_ref().unwrap().status,
            "OK",
            "source open: {}",
            source.result.as_ref().unwrap().human_summary
        );
        let record = read_witness(dir.path());
        assert_eq!(record.owner_node, "node1");
        assert_eq!(record.epoch, 1);
        assert_eq!(record.state, crate::lease_witness::WitnessState::Held);

        let promotion = proto::storage_service_server::StorageService::open_volume(
            &svc,
            Request::new(nfs_open_request(
                dir.path(),
                Some(lease_grant(2, "node2", "op-destination")),
            )),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            promotion.result.as_ref().unwrap().status,
            "OK",
            "destination witness promotion: {}",
            promotion.result.as_ref().unwrap().human_summary
        );
        let record = read_witness(dir.path());
        assert_eq!(
            record.owner_node, "node2",
            "the committed destination grant must own the witness"
        );
        assert_eq!(record.epoch, 2);
        assert_eq!(record.state, crate::lease_witness::WitnessState::Held);

        // Same-epoch replay with a different operation is refused as stale and
        // never rewrites the committed witness.
        let stale_replay = proto::storage_service_server::StorageService::open_volume(
            &svc,
            Request::new(nfs_open_request(
                dir.path(),
                Some(lease_grant(2, "node2", "op-wrong")),
            )),
        )
        .await
        .unwrap()
        .into_inner();
        let (status, _, summary) = result_fields(stale_replay.result.as_ref().unwrap());
        assert_ne!(status, "OK");
        assert!(
            summary.contains("NFS_LEASE_STALE:"),
            "same-epoch wrong operation must be refused stale: {summary}"
        );
        let record = read_witness(dir.path());
        assert_eq!(record.owner_node, "node2");
        assert_eq!(record.epoch, 2);

        // Exact same-epoch replay is idempotent and still leaves the witness at
        // the committed destination epoch.
        let exact_replay = proto::storage_service_server::StorageService::open_volume(
            &svc,
            Request::new(nfs_open_request(
                dir.path(),
                Some(lease_grant(2, "node2", "op-destination")),
            )),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            exact_replay.result.as_ref().unwrap().status,
            "OK",
            "idempotent witness replay: {}",
            exact_replay.result.as_ref().unwrap().human_summary
        );
        let record = read_witness(dir.path());
        assert_eq!(record.owner_node, "node2");
        assert_eq!(record.epoch, 2);
        assert_eq!(record.state, crate::lease_witness::WitnessState::Held);
    }

    #[tokio::test]
    async fn release_volume_lease_marks_the_witness_released_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, _backend) = make_witness_service(dir.path());

        proto::storage_service_server::StorageService::open_volume(
            &svc,
            Request::new(nfs_open_request(
                dir.path(),
                Some(lease_grant(1, "node-a", "op-open")),
            )),
        )
        .await
        .unwrap();

        let request = proto::ReleaseVolumeLeaseRequest {
            meta: None,
            volume_id: "vol-1".to_string(),
            backend: Some(nfs_locator(dir.path())),
            holder_node_id: "node-a".to_string(),
            epoch: 1,
            reason: "detach".to_string(),
        };
        let response = proto::storage_service_server::StorageService::release_volume_lease(
            &svc,
            Request::new(request.clone()),
        )
        .await
        .unwrap()
        .into_inner();
        let (status, _, summary) = result_fields(&response);
        assert_eq!(status, "OK", "release should succeed: {summary}");

        let record = read_witness(dir.path());
        assert_eq!(record.state, crate::lease_witness::WitnessState::Released);
        assert_eq!(record.epoch, 1);

        // Replay: still success, and the file is retained for the next epoch
        // comparison.
        let replay = proto::storage_service_server::StorageService::release_volume_lease(
            &svc,
            Request::new(request),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(replay.status, "OK");
        assert!(witness_path(dir.path()).exists());
    }

    /// E09: a standby open is grant-less, verifies the source's live witness,
    /// and leaves the witness untouched.
    #[tokio::test]
    async fn standby_open_accepts_a_live_witness_without_touching_it() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, _backend) = make_witness_service(dir.path());

        proto::storage_service_server::StorageService::open_volume(
            &svc,
            Request::new(nfs_open_request(
                dir.path(),
                Some(lease_grant(1, "node-a", "op-open")),
            )),
        )
        .await
        .unwrap();
        let before = std::fs::read(witness_path(dir.path())).unwrap();

        let standby = proto::OpenVolumeRequest {
            standby: true,
            attachment_id: String::new(),
            ..nfs_open_request(dir.path(), None)
        };
        let response =
            proto::storage_service_server::StorageService::open_volume(&svc, Request::new(standby))
                .await
                .unwrap()
                .into_inner();
        let (status, _, summary) = result_fields(response.result.as_ref().unwrap());
        assert_eq!(status, "OK", "standby open should succeed: {summary}");
        assert_eq!(
            std::fs::read(witness_path(dir.path())).unwrap(),
            before,
            "a standby open must not write, rewrite, or delete the witness"
        );
    }

    #[tokio::test]
    async fn standby_open_refuses_a_presented_grant() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, _backend) = make_witness_service(dir.path());
        let standby = proto::OpenVolumeRequest {
            standby: true,
            attachment_id: String::new(),
            ..nfs_open_request(dir.path(), Some(lease_grant(2, "node-dst", "op-dst")))
        };

        let response =
            proto::storage_service_server::StorageService::open_volume(&svc, Request::new(standby))
                .await
                .unwrap()
                .into_inner();
        let (status, _, summary) = result_fields(response.result.as_ref().unwrap());
        assert_ne!(status, "OK");
        assert!(
            summary.contains("NFS_LEASE_INVALID:"),
            "a standby open must refuse an epoch: {summary}"
        );
        assert!(
            !witness_path(dir.path()).exists(),
            "a refused standby open must not write a witness"
        );
    }

    #[tokio::test]
    async fn standby_open_refuses_without_a_live_witness() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, _backend) = make_witness_service(dir.path());
        let standby = proto::OpenVolumeRequest {
            standby: true,
            attachment_id: String::new(),
            ..nfs_open_request(dir.path(), None)
        };

        let response =
            proto::storage_service_server::StorageService::open_volume(&svc, Request::new(standby))
                .await
                .unwrap()
                .into_inner();
        let (status, _, summary) = result_fields(response.result.as_ref().unwrap());
        assert_ne!(status, "OK");
        assert!(
            summary.contains("NFS_LEASE_INVALID:"),
            "a standby open needs a live held witness: {summary}"
        );
    }

    #[tokio::test]
    async fn release_volume_lease_refuses_another_nodes_epoch() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, _backend) = make_witness_service(dir.path());

        proto::storage_service_server::StorageService::open_volume(
            &svc,
            Request::new(nfs_open_request(
                dir.path(),
                Some(lease_grant(1, "node-a", "op-open")),
            )),
        )
        .await
        .unwrap();

        let response = proto::storage_service_server::StorageService::release_volume_lease(
            &svc,
            Request::new(proto::ReleaseVolumeLeaseRequest {
                meta: None,
                volume_id: "vol-1".to_string(),
                backend: Some(nfs_locator(dir.path())),
                holder_node_id: "node-b".to_string(),
                epoch: 1,
                reason: "steal".to_string(),
            }),
        )
        .await
        .unwrap()
        .into_inner();
        let (status, _, summary) = result_fields(&response);

        assert_ne!(status, "OK");
        assert!(
            summary.contains("NFS_LEASE_STALE:"),
            "another node's epoch must be refused: {summary}"
        );
        assert_eq!(
            read_witness(dir.path()).state,
            crate::lease_witness::WitnessState::Held
        );
    }

    #[tokio::test]
    async fn non_nfs_open_still_works_without_the_new_fields() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, backend) = make_witness_service(dir.path());

        let response = proto::storage_service_server::StorageService::open_volume(
            &svc,
            Request::new(proto::OpenVolumeRequest {
                meta: None,
                volume_id: "vol-local".to_string(),
                backend: Some(proto::BackendLocator {
                    backend_class: "local".to_string(),
                    locator: "vol-local.img".to_string(),
                    options: Default::default(),
                }),
                policy: None,
                lease: None,
                standby: false,
                attachment_id: String::new(),
            }),
        )
        .await
        .unwrap()
        .into_inner();

        assert_eq!(response.result.unwrap().status, "OK");
        assert_eq!(backend.opens(), 1);
        assert!(
            !dir.path().join(".chv").exists(),
            "non-nfs classes must not touch the witness directory"
        );
    }

    // ---- E07 W2 hermetic single-node NFS harness --------------------------
    //
    // One loopback "export" (a temp dir) exercises the full witness contract
    // in-process: no network, no real NFS server, no `#[ignore]`. The 3-node
    // cross-host lane remains lab-only (recorded in the PR evidence).

    fn write_raw_witness(mount: &std::path::Path, record: &crate::lease_witness::LeaseRecord) {
        let path = witness_path(mount);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::to_vec(record).unwrap()).unwrap();
    }

    fn held_witness(fsid: &str) -> crate::lease_witness::LeaseRecord {
        crate::lease_witness::LeaseRecord {
            volume_id: "vol-1".to_string(),
            owner_node: "node-a".to_string(),
            epoch: 2,
            state: crate::lease_witness::WitnessState::Held,
            operation_id: "op-open".to_string(),
            export_fsid: fsid.to_string(),
            acquired_unix_ms: 1_700_000_000_000,
            expires_unix_ms: 1_700_000_030_000,
        }
    }

    fn nfs_destroy_request(
        volume_id: &str,
        mount: &std::path::Path,
    ) -> proto::DestroyVolumeRequest {
        proto::DestroyVolumeRequest {
            meta: Some(proto::Meta {
                operation_id: "op-destroy".to_string(),
                request_unix_ms: 0,
            }),
            volume_id: volume_id.to_string(),
            backend: Some(proto::BackendLocator {
                backend_class: "nfs".to_string(),
                locator: mount
                    .join(format!("{volume_id}.img"))
                    .to_string_lossy()
                    .to_string(),
                options: [
                    (
                        "nfs_mount_path".to_string(),
                        mount.to_string_lossy().to_string(),
                    ),
                    ("nfs_fsid".to_string(), WITNESS_FSID.to_string()),
                ]
                .into_iter()
                .collect(),
            }),
        }
    }

    #[tokio::test]
    async fn nfs_destroy_refuses_a_held_witness_with_no_session_row() {
        // The crash window: the grant committed and the witness is held, but
        // no session row survived. A destroy must still refuse — unlinking a
        // file another node may write is the data-loss direction.
        let dir = tempfile::tempdir().unwrap();
        let (svc, _backend) = make_witness_service(dir.path());
        write_raw_witness(dir.path(), &held_witness(WITNESS_FSID));
        let img = dir.path().join("vol-1.img");
        std::fs::write(&img, b"payload").unwrap();

        let response = proto::storage_service_server::StorageService::destroy_volume(
            &svc,
            Request::new(nfs_destroy_request("vol-1", dir.path())),
        )
        .await
        .unwrap()
        .into_inner();
        let (status, code, summary) = result_fields(&response);
        assert_ne!(status, "OK", "a held witness must refuse the destroy");
        assert_eq!(
            code, "VOLUME_IN_USE",
            "a held witness must surface the typed in-use refusal"
        );
        assert!(
            summary.contains("NFS_LEASE_FENCED:"),
            "the refusal must carry the fenced code: {summary}"
        );
        assert!(img.exists(), "the backing file must survive the refusal");
    }

    #[tokio::test]
    async fn nfs_destroy_allows_a_released_witness_with_no_session_row() {
        // The normal delete path: the agent released the lease after detach,
        // so the leftover witness is `released` and no longer blocks.
        let dir = tempfile::tempdir().unwrap();
        let (svc, _backend) = make_witness_service(dir.path());
        let mut released = held_witness(WITNESS_FSID);
        released.state = crate::lease_witness::WitnessState::Released;
        write_raw_witness(dir.path(), &released);
        let img = dir.path().join("vol-1.img");
        std::fs::write(&img, b"payload").unwrap();

        let response = proto::storage_service_server::StorageService::destroy_volume(
            &svc,
            Request::new(nfs_destroy_request("vol-1", dir.path())),
        )
        .await
        .unwrap()
        .into_inner();
        let (status, code, summary) = result_fields(&response);
        assert_eq!(
            status, "OK",
            "a released witness permits destroy: {code} {summary}"
        );
        assert!(!img.exists(), "the backing file must be unlinked");
    }

    #[tokio::test]
    async fn nfs_open_refuses_a_witness_with_a_different_export_identity() {
        // Witness-identity regression: the volume is shared by fsid. A
        // witness written against a different export must not be reused —
        // the node would otherwise fence/overwrite the wrong export's lease.
        let dir = tempfile::tempdir().unwrap();
        let (svc, backend) = make_witness_service(dir.path());
        write_raw_witness(dir.path(), &held_witness("ffffffffffffffff"));

        let response = proto::storage_service_server::StorageService::open_volume(
            &svc,
            Request::new(nfs_open_request(
                dir.path(),
                Some(lease_grant(3, "node-b", "op-open")),
            )),
        )
        .await
        .unwrap()
        .into_inner();
        let (status, _, summary) = result_fields(response.result.as_ref().unwrap());
        assert_ne!(status, "OK", "a different export identity must be refused");
        assert!(
            summary.contains("NFS_EXPORT_IDENTITY_MISMATCH:"),
            "the refusal must name the identity mismatch: {summary}"
        );
        assert_eq!(
            backend.opens(),
            0,
            "the identity-mismatched open must not reach the backend"
        );
    }

    #[tokio::test]
    async fn nfs_open_after_detach_release_succeeds_at_the_next_epoch() {
        // Detach releases the witness; the next owner's higher epoch opens
        // cleanly over the released record (the single-node detach cycle).
        let dir = tempfile::tempdir().unwrap();
        let (svc, backend) = make_witness_service(dir.path());

        let first = proto::storage_service_server::StorageService::open_volume(
            &svc,
            Request::new(nfs_open_request(
                dir.path(),
                Some(lease_grant(1, "node-a", "op-open")),
            )),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(first.result.as_ref().unwrap().status, "OK");

        let release = proto::storage_service_server::StorageService::release_volume_lease(
            &svc,
            Request::new(proto::ReleaseVolumeLeaseRequest {
                meta: None,
                volume_id: "vol-1".to_string(),
                backend: Some(nfs_locator(dir.path())),
                holder_node_id: "node-a".to_string(),
                epoch: 1,
                reason: "detach".to_string(),
            }),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(release.status, "OK");
        assert_eq!(
            read_witness(dir.path()).state,
            crate::lease_witness::WitnessState::Released
        );

        let next = proto::storage_service_server::StorageService::open_volume(
            &svc,
            Request::new(nfs_open_request(
                dir.path(),
                Some(lease_grant(2, "node-b", "op-next")),
            )),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            next.result.as_ref().unwrap().status,
            "OK",
            "a released witness permits the next epoch"
        );
        assert_eq!(backend.opens(), 2);
        let record = read_witness(dir.path());
        assert_eq!(record.owner_node, "node-b");
        assert_eq!(record.epoch, 2);
    }
    fn core_online_resize_request(
        operation_id: &str,
        volume_id: &str,
        attachment_id: &str,
        old_size: u64,
        new_size: u64,
    ) -> proto::ResizeVolumeRequest {
        let mut options = std::collections::HashMap::new();
        options.insert("image_type".to_string(), "raw".to_string());
        options.insert("migratable".to_string(), "true".to_string());
        proto::ResizeVolumeRequest {
            meta: Some(proto::Meta {
                operation_id: operation_id.to_string(),
                request_unix_ms: 0,
            }),
            volume_id: volume_id.to_string(),
            new_size_bytes: new_size,
            backend: Some(proto::BackendLocator {
                backend_class: "local".to_string(),
                locator: format!("{volume_id}.img"),
                options,
            }),
            expected_old_size_bytes: old_size,
            expected_generation: 1,
            owner_id: "u-operator".to_string(),
            volume_kind: "data".to_string(),
            image_type: "raw".to_string(),
            attached_vm_id: "vm-1".to_string(),
            attachment_id: attachment_id.to_string(),
            online: true,
        }
    }

    async fn call_online_resize(
        svc: &StorageServiceImpl<LocalFileBackend>,
        request: proto::ResizeVolumeRequest,
    ) -> proto::Result {
        proto::storage_service_server::StorageService::resize_volume(svc, Request::new(request))
            .await
            .unwrap()
            .into_inner()
    }

    /// ADR-053 O2a: online resize accepts only exactly one active ordinary raw
    /// session keyed by `(volume_id, attachment_handle = attachment_id)` and
    /// bound to the supplied VM, with canonical local/carrier path; every
    /// mismatch refuses before a claim or mutation and the valid claim keeps
    /// the matching session open.
    #[tokio::test]
    async fn core_resize_volume_online_requires_exact_matching_session() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, store) = stored_core_service(dir.path());
        let volume_id = "vol-online-session";
        let carrier = dir.path().join(format!("{volume_id}.img"));
        std::fs::write(&carrier, vec![0u8; 4096]).unwrap();
        let handle = "handle-online";
        let base_session = || Session {
            backend_handle: String::new(),
            volume_id: volume_id.to_string(),
            vm_id: Some("vm-1".to_string()),
            attachment_handle: handle.to_string(),
            copy_id: None,
            export_kind: "raw".to_string(),
            export_path: carrier.to_string_lossy().to_string(),
            runtime_status: "attached".to_string(),
            backend_class: "local".to_string(),

            backend_locator: String::new(),
            open_options: String::new(),
            device_policy: String::new(),
        };
        let request =
            || core_online_resize_request("op-online-session", volume_id, handle, 4096, 8192);

        let refused_cases: Vec<(&str, Vec<Session>)> = vec![
            ("missing session", vec![]),
            (
                "unbound vm",
                vec![Session {
                    backend_handle: String::new(),
                    vm_id: None,
                    ..base_session()
                }],
            ),
            (
                "wrong owner",
                vec![Session {
                    backend_handle: String::new(),
                    vm_id: Some("vm-2".to_string()),
                    ..base_session()
                }],
            ),
            (
                "qcow2 export kind",
                vec![Session {
                    backend_handle: String::new(),
                    export_kind: "qcow2".to_string(),
                    ..base_session()
                }],
            ),
            (
                "volume-copy export kind",
                vec![Session {
                    backend_handle: String::new(),
                    export_kind: "volume-copy".to_string(),
                    ..base_session()
                }],
            ),
            (
                "copy owner",
                vec![Session {
                    backend_handle: String::new(),
                    copy_id: Some("copy-1".to_string()),
                    ..base_session()
                }],
            ),
            (
                "wrong path",
                vec![Session {
                    backend_handle: String::new(),
                    export_path: dir.path().join("other.img").to_string_lossy().to_string(),
                    ..base_session()
                }],
            ),
            (
                "wrong class",
                vec![Session {
                    backend_handle: String::new(),
                    backend_class: "nfs".to_string(),
                    ..base_session()
                }],
            ),
            (
                "detached status",
                vec![Session {
                    backend_handle: String::new(),
                    runtime_status: "detached".to_string(),
                    ..base_session()
                }],
            ),
            (
                "closed status",
                vec![Session {
                    backend_handle: String::new(),
                    runtime_status: "closed".to_string(),
                    ..base_session()
                }],
            ),
            (
                "extra session",
                vec![
                    base_session(),
                    Session {
                        backend_handle: String::new(),
                        attachment_handle: "extra-handle".to_string(),
                        ..base_session()
                    },
                ],
            ),
        ];
        for (label, sessions) in refused_cases {
            svc.sessions().list().into_iter().for_each(|session| {
                svc.sessions()
                    .remove(&session.volume_id, &session.attachment_handle);
            });
            for session in sessions {
                svc.sessions().upsert(session);
            }
            let result = call_online_resize(&svc, request()).await;
            let (status, code, summary) = result_fields(&result);
            assert!(
                !status.eq_ignore_ascii_case("ok"),
                "{label} must be refused: {status} {code} {summary}"
            );
            assert_eq!(code, "CONFLICT", "{label}: {summary}");
            assert_eq!(std::fs::metadata(&carrier).unwrap().len(), 4096, "{label}");
            assert_eq!(
                store
                    .probe_volume_mutation(
                        "op-online-session",
                        volume_id,
                        crate::store::VOLUME_MUTATION_RESIZE,
                        "unused-digest",
                    )
                    .await
                    .unwrap(),
                None,
                "{label} must not write a claim"
            );
        }

        // Matching single active session succeeds and keeps session open.
        svc.sessions().list().into_iter().for_each(|session| {
            svc.sessions()
                .remove(&session.volume_id, &session.attachment_handle);
        });
        svc.sessions().upsert(base_session());
        let result = call_online_resize(&svc, request()).await;
        let (status, code, summary) = result_fields(&result);
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "matching online session must succeed: {status} {code} {summary}"
        );
        assert_eq!(std::fs::metadata(&carrier).unwrap().len(), 8192);
        let sessions = svc.sessions().list();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].attachment_handle, handle);
        assert_eq!(sessions[0].runtime_status, "attached");
    }

    /// ADR-053 O2b: an explicit `attachment_id` becomes the exact protocol
    /// session identity (`attachment_handle`) while the backend keeps using
    /// its own derived handle for open/attach/detach/close. Empty keeps the
    /// historical backend-derived handle byte-for-byte; unsafe ids and
    /// competing sessions on an explicitly attached volume fail closed.
    #[tokio::test]
    async fn open_volume_explicit_attachment_id_separates_protocol_and_backend_handles() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, store) = stored_core_service(dir.path());
        let volume_id = "vol-explicit";
        let locator = format!("{volume_id}.img");
        let open_request = |attachment_id: &str| proto::OpenVolumeRequest {
            meta: Some(proto::Meta {
                operation_id: "op-explicit-open".to_string(),
                request_unix_ms: 0,
            }),
            volume_id: volume_id.to_string(),
            backend: Some(proto::BackendLocator {
                backend_class: "local".to_string(),
                locator: locator.clone(),
                options: Default::default(),
            }),
            policy: None,
            lease: None,
            standby: false,
            attachment_id: attachment_id.to_string(),
        };
        let open = |request: proto::OpenVolumeRequest| {
            let svc = &svc;
            async move {
                proto::storage_service_server::StorageService::open_volume(
                    svc,
                    Request::new(request),
                )
                .await
                .unwrap()
                .into_inner()
            }
        };

        // Unsafe explicit ids are refused before the backend observes them.
        let bad = open(open_request("../disk")).await;
        assert_eq!(bad.result.as_ref().unwrap().error_code, "INVALID_ARGUMENT");
        assert!(bad.attachment_handle.is_empty());
        assert!(!dir.path().join(&locator).exists());
        assert!(svc.sessions().list().is_empty());

        // The explicit id is the session/protocol handle; the backend-derived
        // handle is retained separately and durably.
        let opened = open(open_request("disk-online-exact")).await;
        assert_eq!(opened.result.as_ref().unwrap().status, "OK");
        assert_eq!(opened.attachment_handle, "disk-online-exact");
        let sessions = svc.sessions().list();
        assert_eq!(sessions.len(), 1);
        let session = &sessions[0];
        assert_eq!(session.attachment_handle, "disk-online-exact");
        assert!(
            session.backend_handle.starts_with("local-vol-explicit-"),
            "backend handle must stay backend-derived: {:?}",
            session.backend_handle
        );
        assert_ne!(session.backend_handle, session.attachment_handle);
        assert_eq!(session.backend_handle(), session.backend_handle.as_str());
        let persisted = store.list().await.unwrap();
        assert_eq!(persisted.len(), 1);
        assert_eq!(persisted[0].attachment_handle, "disk-online-exact");
        assert_eq!(persisted[0].backend_handle, session.backend_handle);

        // Exact-id replay returns the same session and handle.
        let replay = open(open_request("disk-online-exact")).await;
        assert_eq!(replay.result.as_ref().unwrap().status, "OK");
        assert_eq!(replay.attachment_handle, "disk-online-exact");
        assert_eq!(svc.sessions().list().len(), 1);

        // A different explicit id on a volume with an active session conflicts.
        let conflict = open(open_request("disk-online-other")).await;
        assert_eq!(conflict.result.as_ref().unwrap().error_code, "CONFLICT");
        assert!(conflict.attachment_handle.is_empty());
        assert_eq!(svc.sessions().list().len(), 1);

        // Attach/detach/close address the session by exact id while the
        // backend receives its own handle (a wrong handle would be refused).
        let attached = proto::storage_service_server::StorageService::attach_volume_to_vm(
            &svc,
            Request::new(proto::AttachVolumeToVmRequest {
                meta: Some(proto::Meta {
                    operation_id: "op-explicit-attach".to_string(),
                    request_unix_ms: 0,
                }),
                volume_id: volume_id.to_string(),
                vm_id: "vm-online".to_string(),
                attachment_handle: "disk-online-exact".to_string(),
            }),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            attached.result.as_ref().unwrap().status,
            "OK",
            "{}",
            attached.result.as_ref().unwrap().human_summary
        );
        assert!(attached.export_path.ends_with(&locator));
        assert_eq!(svc.sessions().list()[0].runtime_status, "attached");

        let detached = proto::storage_service_server::StorageService::detach_volume_from_vm(
            &svc,
            Request::new(proto::DetachVolumeFromVmRequest {
                meta: Some(proto::Meta {
                    operation_id: "op-explicit-detach".to_string(),
                    request_unix_ms: 0,
                }),
                volume_id: volume_id.to_string(),
                vm_id: "vm-online".to_string(),
                force: false,
            }),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(detached.status, "OK", "{}", detached.human_summary);
        assert_eq!(svc.sessions().list()[0].runtime_status, "detached");

        let closed = proto::storage_service_server::StorageService::close_volume(
            &svc,
            Request::new(proto::CloseVolumeRequest {
                meta: Some(proto::Meta {
                    operation_id: "op-explicit-close".to_string(),
                    request_unix_ms: 0,
                }),
                volume_id: volume_id.to_string(),
                attachment_handle: "disk-online-exact".to_string(),
            }),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(closed.status, "OK", "{}", closed.human_summary);
        assert!(svc.sessions().list().is_empty());

        // Empty attachment_id keeps the historical derived handle path.
        let legacy_volume = "vol-legacy-empty";
        let legacy_locator = format!("{legacy_volume}.img");
        let legacy = open(proto::OpenVolumeRequest {
            meta: Some(proto::Meta {
                operation_id: "op-legacy-empty".to_string(),
                request_unix_ms: 0,
            }),
            volume_id: legacy_volume.to_string(),
            backend: Some(proto::BackendLocator {
                backend_class: "local".to_string(),
                locator: legacy_locator.clone(),
                options: Default::default(),
            }),
            policy: None,
            lease: None,
            standby: false,
            attachment_id: String::new(),
        })
        .await;
        assert_eq!(legacy.result.as_ref().unwrap().status, "OK");
        assert_eq!(
            legacy.attachment_handle,
            format!("local-{legacy_volume}-{legacy_locator}")
        );
        let legacy_session = svc
            .sessions()
            .list()
            .into_iter()
            .find(|session| session.volume_id == legacy_volume)
            .expect("legacy session");
        assert!(
            legacy_session.backend_handle.is_empty(),
            "absent online identity must not change the historical session shape"
        );
        assert_eq!(
            legacy_session.backend_handle(),
            legacy_session.attachment_handle
        );
    }

    /// Wave 8 L2: opening a volume with an explicit durable attachment id,
    /// attaching it to a VM, and then running online resize with that same id
    /// must succeed while preserving the protocol-vs-backend handle
    /// separation; a different resize attachment identity still fails closed
    /// without mutating the carrier or writing a claim.
    #[tokio::test]
    async fn explicit_open_attach_chain_matches_online_resize_without_backend_handle_leak() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, store) = stored_core_service(dir.path());
        let volume_id = "vol-explicit-chain";
        let handle = "disk-explicit-chain";
        let locator = format!("{volume_id}.img");
        let carrier = dir.path().join(&locator);
        std::fs::write(&carrier, vec![0u8; 4096]).unwrap();

        let mut open_options = std::collections::HashMap::new();
        open_options.insert("image_type".to_string(), "raw".to_string());
        let opened = proto::storage_service_server::StorageService::open_volume(
            &svc,
            Request::new(proto::OpenVolumeRequest {
                meta: Some(proto::Meta {
                    operation_id: "op-explicit-chain-open".to_string(),
                    request_unix_ms: 0,
                }),
                volume_id: volume_id.to_string(),
                backend: Some(proto::BackendLocator {
                    backend_class: "local".to_string(),
                    locator: locator.clone(),
                    options: open_options,
                }),
                policy: None,
                lease: None,
                standby: false,
                attachment_id: handle.to_string(),
            }),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            opened.result.as_ref().unwrap().status,
            "OK",
            "{}",
            opened.result.as_ref().unwrap().human_summary
        );
        assert_eq!(opened.attachment_handle, handle);

        let sessions = svc.sessions().list();
        assert_eq!(sessions.len(), 1);
        let backend_handle = sessions[0].backend_handle.clone();
        assert_eq!(sessions[0].attachment_handle, handle);
        assert!(
            backend_handle.starts_with(&format!("local-{volume_id}-")),
            "backend keeps its own derived handle: {backend_handle}"
        );
        assert_ne!(backend_handle, handle);
        assert_eq!(sessions[0].export_path, carrier.to_string_lossy());
        let persisted = store.list().await.unwrap();
        assert_eq!(persisted.len(), 1);
        assert_eq!(persisted[0].attachment_handle, handle);
        assert_eq!(persisted[0].backend_handle, backend_handle);

        let attached = proto::storage_service_server::StorageService::attach_volume_to_vm(
            &svc,
            Request::new(proto::AttachVolumeToVmRequest {
                meta: Some(proto::Meta {
                    operation_id: "op-explicit-chain-attach".to_string(),
                    request_unix_ms: 0,
                }),
                volume_id: volume_id.to_string(),
                vm_id: "vm-1".to_string(),
                attachment_handle: handle.to_string(),
            }),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            attached.result.as_ref().unwrap().status,
            "OK",
            "{}",
            attached.result.as_ref().unwrap().human_summary
        );
        assert!(attached.export_path.ends_with(&locator));
        assert_eq!(svc.sessions().list()[0].runtime_status, "attached");

        let result = call_online_resize(
            &svc,
            core_online_resize_request("op-explicit-chain-resize", volume_id, handle, 4096, 8192),
        )
        .await;
        let (status, code, summary) = result_fields(&result);
        assert!(
            status.eq_ignore_ascii_case("ok"),
            "online resize must match the explicit offline attachment identity: {status} {code} {summary}"
        );
        assert_eq!(std::fs::metadata(&carrier).unwrap().len(), 8192);
        let sessions = svc.sessions().list();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].attachment_handle, handle);
        assert_eq!(sessions[0].backend_handle, backend_handle);
        assert_eq!(sessions[0].runtime_status, "attached");

        let wrong = call_online_resize(
            &svc,
            core_online_resize_request(
                "op-explicit-chain-wrong",
                volume_id,
                "disk-other",
                8192,
                12288,
            ),
        )
        .await;
        let (status, code, summary) = result_fields(&wrong);
        assert!(!status.eq_ignore_ascii_case("ok"));
        assert_eq!(code, "CONFLICT", "{summary}");
        assert_eq!(
            std::fs::metadata(&carrier).unwrap().len(),
            8192,
            "mismatched identity must not mutate the carrier"
        );
        assert_eq!(
            store
                .probe_volume_mutation(
                    "op-explicit-chain-wrong",
                    volume_id,
                    crate::store::VOLUME_MUTATION_RESIZE,
                    "unused-digest",
                )
                .await
                .unwrap(),
            None,
            "mismatched identity must not write a claim"
        );
    }

    /// ADR-053 O2b P2 compatibility: a pre-upgrade session row auto-migrated
    /// with empty replay-identity columns must still support legacy
    /// empty/absent-attachment_id OpenVolume replay for both relative and
    /// absolute locators, while explicit-id replay of that row fails closed.
    #[tokio::test]
    async fn legacy_open_replay_accepts_pre_upgrade_hydrated_sessions() {
        use rusqlite::{params, Connection};

        for absolute in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let db = dir.path().join("stord.db");
            let volume_id = if absolute {
                "vol-pre-upgrade-abs"
            } else {
                "vol-pre-upgrade-rel"
            };
            let locator = format!("{volume_id}.img");
            let export_path = dir.path().join(&locator).to_string_lossy().to_string();
            let handle = format!("local-{volume_id}-{locator}");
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
                        backend_class TEXT NOT NULL DEFAULT 'local',
                        backend_handle TEXT NOT NULL DEFAULT '',
                        PRIMARY KEY (volume_id, attachment_handle)
                    )",
                    [],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO sessions (volume_id, attachment_handle, vm_id, export_kind, export_path, runtime_status, backend_class, backend_handle)
                     VALUES (?1, ?2, '', 'raw', ?3, 'open', 'local', '')",
                    params![volume_id, handle, export_path],
                )
                .unwrap();
            }

            // Opening the store performs the additive auto-migration and reads
            // back the pre-upgrade signature with empty new columns.
            let store = crate::store::SessionStore::new(&db).unwrap();
            let migrated = store.list().await.unwrap();
            assert_eq!(migrated.len(), 1);
            let hydrated = migrated[0].clone();
            assert_eq!(hydrated.attachment_handle, handle);
            assert_eq!(hydrated.export_path, export_path);
            assert!(hydrated.backend_locator.is_empty());
            assert!(hydrated.open_options.is_empty());
            assert!(hydrated.device_policy.is_empty());

            let mut svc = make_service(dir.path(), vec![dir.path().to_path_buf()]);
            svc.set_store(crate::store::SessionStore::new(&db).unwrap());
            svc.sessions().upsert(hydrated);

            let request = |attachment_id: String| proto::OpenVolumeRequest {
                meta: Some(proto::Meta {
                    operation_id: "op-legacy-pre-upgrade-replay".to_string(),
                    request_unix_ms: 0,
                }),
                volume_id: volume_id.to_string(),
                backend: Some(proto::BackendLocator {
                    backend_class: "local".to_string(),
                    locator: if absolute {
                        export_path.clone()
                    } else {
                        locator.clone()
                    },
                    options: Default::default(),
                }),
                policy: None,
                lease: None,
                standby: false,
                attachment_id,
            };
            let open = |attachment_id: String| {
                let svc = &svc;
                async move {
                    proto::storage_service_server::StorageService::open_volume(
                        svc,
                        Request::new(request(attachment_id)),
                    )
                    .await
                    .unwrap()
                    .into_inner()
                }
            };

            let replay = open(String::new()).await;
            let result = replay.result.as_ref().expect("replay result");
            assert_eq!(
                result.status, "OK",
                "absolute={absolute}: pre-upgrade legacy replay must succeed: {result:?}"
            );
            assert_eq!(replay.volume_id, volume_id);
            assert_eq!(replay.attachment_handle, handle);
            assert_eq!(replay.export_kind, "raw");
            assert_eq!(replay.export_path, export_path);
            assert_eq!(svc.sessions().list().len(), 1);
            let after = svc.sessions().list().pop().expect("session");
            assert!(after.backend_locator.is_empty());
            assert!(after.open_options.is_empty());
            assert!(after.device_policy.is_empty());

            // Explicit-id replay of the same pre-upgrade row remains strict
            // and fails closed even when it names the stored handle.
            let explicit = open(handle.clone()).await;
            let result = explicit.result.as_ref().expect("explicit result");
            assert_eq!(
                result.error_code,
                ErrorCode::CONFLICT,
                "absolute={absolute}: explicit-id replay of a pre-upgrade row must conflict: {result:?}"
            );
            assert!(explicit.attachment_handle.is_empty());
            assert_eq!(svc.sessions().list().len(), 1);
        }
    }

    /// #1396: a migration destination standby replay reopens a persisted nfs
    /// session whose stored `open_options` recorded the initial `seed_from`
    /// source, while the migration definition intentionally omits `seed_from`
    /// because the shared volume already exists. The hydrated session must
    /// accept the omitted key only while the carrier exists, return the stored
    /// session without calling backend.open, and leave both witness and stored
    /// identity untouched. A missing carrier must conflict and never recreate
    /// the file.
    #[tokio::test]
    async fn standby_migration_replay_accepts_omitted_seed_from_for_hydrated_session() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("stord.db");
        let mount = dir.path().to_string_lossy().to_string();
        let locator = dir.path().join("vol-1.img").to_string_lossy().to_string();
        let carrier = dir.path().join("vol-1.img");
        let seed = dir.path().join("lab-guest.qcow2");
        std::fs::write(&seed, b"seed-image").unwrap();
        let seed = seed.to_string_lossy().to_string();
        let base_options = || {
            std::collections::HashMap::from([
                ("image_type".to_string(), "raw".to_string()),
                ("migratable".to_string(), "true".to_string()),
                ("nfs_fsid".to_string(), WITNESS_FSID.to_string()),
                ("nfs_mount_path".to_string(), mount.clone()),
                ("seed_from".to_string(), seed.clone()),
                ("size_bytes".to_string(), "6442450944".to_string()),
                ("volume_id".to_string(), "vol-1".to_string()),
            ])
        };
        let request = |options: std::collections::HashMap<String, String>,
                       lease: Option<proto::VolumeLeaseGrant>,
                       standby: bool,
                       op: &str| proto::OpenVolumeRequest {
            meta: Some(proto::Meta {
                operation_id: op.to_string(),
                request_unix_ms: 0,
            }),
            volume_id: "vol-1".to_string(),
            backend: Some(proto::BackendLocator {
                backend_class: "nfs".to_string(),
                locator: locator.clone(),
                options,
            }),
            policy: None,
            lease,
            standby,
            attachment_id: String::new(),
        };

        let (mut creator, creator_backend) = make_witness_service(dir.path());
        creator.set_store(crate::store::SessionStore::new(&db).unwrap());
        let created = proto::storage_service_server::StorageService::open_volume(
            &creator,
            Request::new(request(
                base_options(),
                Some(lease_grant(1, "node-a", "op-create")),
                false,
                "op-create",
            )),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            created.result.as_ref().unwrap().status,
            "OK",
            "{:?}",
            created.result
        );
        assert_eq!(creator_backend.opens(), 1);
        // The mock backend models the already-materialized shared carrier.
        std::fs::write(&carrier, b"payload").unwrap();
        let handle = created.attachment_handle.clone();
        let export_path = created.export_path.clone();

        let stored = crate::store::SessionStore::new(&db)
            .unwrap()
            .list()
            .await
            .unwrap();
        assert_eq!(stored.len(), 1);
        assert!(
            stored[0].open_options.contains("\"seed_from\""),
            "initial session must persist seed_from: {}",
            stored[0].open_options
        );
        let stored_options = stored[0].open_options.clone();

        let (rehydrated, rehydrated_backend) = make_witness_service(dir.path());
        for session in stored {
            rehydrated.sessions().upsert(session);
        }
        let witness_before = std::fs::read(witness_path(dir.path())).unwrap();
        // Replay must not depend on the original seed source.
        std::fs::remove_file(&seed).unwrap();
        let mut replay_options = base_options();
        replay_options.remove("seed_from");
        let replayed = proto::storage_service_server::StorageService::open_volume(
            &rehydrated,
            Request::new(request(
                replay_options.clone(),
                None,
                true,
                "op-migration-standby",
            )),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            replayed.result.as_ref().unwrap().status,
            "OK",
            "standby migration replay must accept omitted seed_from: {:?}",
            replayed.result
        );
        assert_eq!(replayed.attachment_handle, handle);
        assert_eq!(replayed.export_path, export_path);
        assert_eq!(
            rehydrated_backend.opens(),
            0,
            "replay shortcut must not reopen the backend"
        );
        assert_eq!(
            std::fs::read(witness_path(dir.path())).unwrap(),
            witness_before,
            "standby replay must not rewrite the witness"
        );
        let sessions = rehydrated.sessions().list();
        assert_eq!(sessions.len(), 1);
        assert_eq!(
            sessions[0].open_options, stored_options,
            "replay must not rewrite the stored identity"
        );

        // An explicit conflicting seed_from on the same standby replay path
        // must still fail closed and leave the stored session untouched.
        let mut conflicting_options = base_options();
        conflicting_options.insert(
            "seed_from".to_string(),
            dir.path()
                .join("other-guest.qcow2")
                .to_string_lossy()
                .to_string(),
        );
        let refused = proto::storage_service_server::StorageService::open_volume(
            &rehydrated,
            Request::new(request(
                conflicting_options,
                None,
                true,
                "op-migration-standby-conflict",
            )),
        )
        .await
        .unwrap()
        .into_inner();
        let refused_result = refused.result.as_ref().expect("result");
        assert_eq!(refused_result.status, "error", "{refused_result:?}");
        assert_eq!(
            refused_result.error_code,
            ErrorCode::CONFLICT,
            "{refused_result:?}"
        );
        assert!(refused.attachment_handle.is_empty());
        assert_eq!(rehydrated_backend.opens(), 0);
        assert_eq!(
            std::fs::read(witness_path(dir.path())).unwrap(),
            witness_before,
            "refused standby replay must not rewrite the witness"
        );
        let sessions = rehydrated.sessions().list();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].open_options, stored_options);

        // A missing carrier is not proof the seed is inert: omitted seed_from
        // replay must refuse and must not create a replacement carrier.
        std::fs::remove_file(&carrier).unwrap();
        let missing = proto::storage_service_server::StorageService::open_volume(
            &rehydrated,
            Request::new(request(
                replay_options,
                None,
                true,
                "op-migration-standby-missing-carrier",
            )),
        )
        .await
        .unwrap()
        .into_inner();
        let missing_result = missing.result.as_ref().expect("result");
        assert_eq!(missing_result.status, "error", "{missing_result:?}");
        assert_eq!(
            missing_result.error_code,
            ErrorCode::CONFLICT,
            "{missing_result:?}"
        );
        assert!(missing.attachment_handle.is_empty());
        assert!(
            !carrier.exists(),
            "missing-carrier standby replay must not create a replacement carrier"
        );
        assert_eq!(rehydrated_backend.opens(), 0);
        assert_eq!(
            std::fs::read(witness_path(dir.path())).unwrap(),
            witness_before,
            "missing-carrier standby refusal must not rewrite the witness"
        );
        let sessions = rehydrated.sessions().list();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].open_options, stored_options);
    }

    /// #1396: a destination standby replay of a session created with an
    /// explicit durable attachment identity must succeed only when the replay
    /// carries the same explicit id. The stored protocol handle (the explicit
    /// id) and backend handle stay distinct; missing or mismatched ids remain
    /// fail-closed Conflicts without calling the backend or rewriting the
    /// witness/session.
    #[tokio::test]
    async fn standby_migration_replay_preserves_explicit_attachment_id_identity() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("stord.db");
        let mount = dir.path().to_string_lossy().to_string();
        let locator = dir.path().join("vol-1.img").to_string_lossy().to_string();
        let carrier = dir.path().join("vol-1.img");
        let seed = dir.path().join("lab-guest.qcow2");
        std::fs::write(&seed, b"seed-image").unwrap();
        let seed = seed.to_string_lossy().to_string();
        let base_options = || {
            std::collections::HashMap::from([
                ("image_type".to_string(), "raw".to_string()),
                ("migratable".to_string(), "true".to_string()),
                ("nfs_fsid".to_string(), WITNESS_FSID.to_string()),
                ("nfs_mount_path".to_string(), mount.clone()),
                ("seed_from".to_string(), seed.clone()),
                ("size_bytes".to_string(), "6442450944".to_string()),
                ("volume_id".to_string(), "vol-1".to_string()),
            ])
        };
        let attachment_id = "disk-shared-7";
        let request = |options: std::collections::HashMap<String, String>,
                       lease: Option<proto::VolumeLeaseGrant>,
                       standby: bool,
                       attachment_id: &str,
                       op: &str| proto::OpenVolumeRequest {
            meta: Some(proto::Meta {
                operation_id: op.to_string(),
                request_unix_ms: 0,
            }),
            volume_id: "vol-1".to_string(),
            backend: Some(proto::BackendLocator {
                backend_class: "nfs".to_string(),
                locator: locator.clone(),
                options,
            }),
            policy: None,
            lease,
            standby,
            attachment_id: attachment_id.to_string(),
        };

        let (mut creator, creator_backend) = make_witness_service(dir.path());
        creator.set_store(crate::store::SessionStore::new(&db).unwrap());
        let created = proto::storage_service_server::StorageService::open_volume(
            &creator,
            Request::new(request(
                base_options(),
                Some(lease_grant(1, "node-a", "op-create")),
                false,
                attachment_id,
                "op-create",
            )),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            created.result.as_ref().unwrap().status,
            "OK",
            "{:?}",
            created.result
        );
        assert_eq!(created.attachment_handle, attachment_id);
        assert_eq!(creator_backend.opens(), 1);
        std::fs::write(&carrier, b"payload").unwrap();
        let export_path = created.export_path.clone();

        let stored = crate::store::SessionStore::new(&db)
            .unwrap()
            .list()
            .await
            .unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].attachment_handle, attachment_id);
        assert!(
            !stored[0].backend_handle.is_empty() && stored[0].backend_handle != attachment_id,
            "explicit-id session must retain a distinct backend handle: {}",
            stored[0].backend_handle
        );
        let stored_options = stored[0].open_options.clone();
        let stored_backend_handle = stored[0].backend_handle.clone();

        let (rehydrated, rehydrated_backend) = make_witness_service(dir.path());
        for session in stored {
            rehydrated.sessions().upsert(session);
        }
        let witness_before = std::fs::read(witness_path(dir.path())).unwrap();
        std::fs::remove_file(&seed).unwrap();
        let mut replay_options = base_options();
        replay_options.remove("seed_from");
        let replayed = proto::storage_service_server::StorageService::open_volume(
            &rehydrated,
            Request::new(request(
                replay_options.clone(),
                None,
                true,
                attachment_id,
                "op-migration-standby",
            )),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            replayed.result.as_ref().unwrap().status,
            "OK",
            "explicit-id standby replay must succeed: {:?}",
            replayed.result
        );
        assert_eq!(replayed.attachment_handle, attachment_id);
        assert_eq!(replayed.export_path, export_path);
        assert_eq!(rehydrated_backend.opens(), 0);
        assert_eq!(
            std::fs::read(witness_path(dir.path())).unwrap(),
            witness_before,
            "standby explicit-id replay must not rewrite the witness"
        );
        let sessions = rehydrated.sessions().list();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].attachment_handle, attachment_id);
        assert_eq!(sessions[0].backend_handle, stored_backend_handle);
        assert_eq!(sessions[0].open_options, stored_options);

        // A mismatched explicit attachment id still fails closed without
        // touching the backend or stored session.
        let mismatched = proto::storage_service_server::StorageService::open_volume(
            &rehydrated,
            Request::new(request(
                replay_options.clone(),
                None,
                true,
                "disk-shared-other",
                "op-migration-standby-wrong-id",
            )),
        )
        .await
        .unwrap()
        .into_inner();
        let mismatched_result = mismatched.result.as_ref().expect("result");
        assert_eq!(mismatched_result.status, "error", "{mismatched_result:?}");
        assert_eq!(
            mismatched_result.error_code,
            ErrorCode::CONFLICT,
            "{mismatched_result:?}"
        );
        assert!(mismatched.attachment_handle.is_empty());
        assert_eq!(rehydrated_backend.opens(), 0);
        assert_eq!(
            std::fs::read(witness_path(dir.path())).unwrap(),
            witness_before
        );
        let sessions = rehydrated.sessions().list();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].attachment_handle, attachment_id);
        assert_eq!(sessions[0].backend_handle, stored_backend_handle);
        assert_eq!(sessions[0].open_options, stored_options);

        // A missing (empty) explicit id would be a legacy replay of an
        // explicit-id session and must fail closed the same way.
        let missing = proto::storage_service_server::StorageService::open_volume(
            &rehydrated,
            Request::new(request(
                replay_options,
                None,
                true,
                "",
                "op-migration-standby-missing-id",
            )),
        )
        .await
        .unwrap()
        .into_inner();
        let missing_result = missing.result.as_ref().expect("result");
        assert_eq!(missing_result.status, "error", "{missing_result:?}");
        assert_eq!(
            missing_result.error_code,
            ErrorCode::CONFLICT,
            "{missing_result:?}"
        );
        assert!(missing.attachment_handle.is_empty());
        assert_eq!(rehydrated_backend.opens(), 0);
        assert_eq!(
            std::fs::read(witness_path(dir.path())).unwrap(),
            witness_before
        );
        let sessions = rehydrated.sessions().list();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].attachment_handle, attachment_id);
        assert_eq!(sessions[0].backend_handle, stored_backend_handle);
        assert_eq!(sessions[0].open_options, stored_options);
    }

    /// #1396: a lease-bearing witness-promotion `OpenVolume` replay carrying
    /// the destination's explicit attachment id must reuse the attached
    /// explicit-id session (returning its explicit handle) and must never
    /// insert a second legacy backend-handle session.
    #[tokio::test]
    async fn lease_bearing_promote_replay_with_explicit_id_reuses_attached_session() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("stord.db");
        let mount = dir.path().to_string_lossy().to_string();
        let locator = dir.path().join("vol-1.img").to_string_lossy().to_string();
        let carrier = dir.path().join("vol-1.img");
        let seed = dir.path().join("lab-guest.qcow2");
        std::fs::write(&seed, b"seed-image").unwrap();
        let seed = seed.to_string_lossy().to_string();
        let base_options = || {
            std::collections::HashMap::from([
                ("image_type".to_string(), "raw".to_string()),
                ("migratable".to_string(), "true".to_string()),
                ("nfs_fsid".to_string(), WITNESS_FSID.to_string()),
                ("nfs_mount_path".to_string(), mount.clone()),
                ("seed_from".to_string(), seed.clone()),
                ("size_bytes".to_string(), "6442450944".to_string()),
                ("volume_id".to_string(), "vol-1".to_string()),
            ])
        };
        let attachment_id = "disk-shared-7";
        let request = |options: std::collections::HashMap<String, String>,
                       lease: Option<proto::VolumeLeaseGrant>,
                       attachment_id: &str,
                       op: &str| proto::OpenVolumeRequest {
            meta: Some(proto::Meta {
                operation_id: op.to_string(),
                request_unix_ms: 0,
            }),
            volume_id: "vol-1".to_string(),
            backend: Some(proto::BackendLocator {
                backend_class: "nfs".to_string(),
                locator: locator.clone(),
                options,
            }),
            policy: None,
            lease,
            standby: false,
            attachment_id: attachment_id.to_string(),
        };

        let (mut creator, creator_backend) = make_witness_service(dir.path());
        creator.set_store(crate::store::SessionStore::new(&db).unwrap());
        let created = proto::storage_service_server::StorageService::open_volume(
            &creator,
            Request::new(request(
                base_options(),
                Some(lease_grant(1, "node-a", "op-create")),
                attachment_id,
                "op-create",
            )),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            created.result.as_ref().unwrap().status,
            "OK",
            "{:?}",
            created.result
        );
        assert_eq!(created.attachment_handle, attachment_id);
        assert_eq!(creator_backend.opens(), 1);
        std::fs::write(&carrier, b"payload").unwrap();
        let export_path = created.export_path.clone();

        let attached = proto::storage_service_server::StorageService::attach_volume_to_vm(
            &creator,
            Request::new(proto::AttachVolumeToVmRequest {
                meta: Some(proto::Meta {
                    operation_id: "op-attach-destination".to_string(),
                    request_unix_ms: 0,
                }),
                volume_id: "vol-1".to_string(),
                vm_id: "vm-destination".to_string(),
                attachment_handle: attachment_id.to_string(),
            }),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            attached.result.as_ref().unwrap().status,
            "OK",
            "{:?}",
            attached.result
        );

        let stored = crate::store::SessionStore::new(&db)
            .unwrap()
            .list()
            .await
            .unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].attachment_handle, attachment_id);
        assert_eq!(stored[0].runtime_status, "attached");
        assert_eq!(stored[0].vm_id.as_deref(), Some("vm-destination"));
        assert!(
            !stored[0].backend_handle.is_empty() && stored[0].backend_handle != attachment_id,
            "explicit-id session must retain a distinct backend handle: {}",
            stored[0].backend_handle
        );
        let stored_backend_handle = stored[0].backend_handle.clone();

        let (rehydrated, rehydrated_backend) = make_witness_service(dir.path());
        for session in stored {
            rehydrated.sessions().upsert(session);
        }
        std::fs::remove_file(&seed).unwrap();
        let mut promote_options = base_options();
        promote_options.remove("seed_from");

        let promoted = proto::storage_service_server::StorageService::open_volume(
            &rehydrated,
            Request::new(request(
                promote_options,
                Some(lease_grant(2, "node-b", "op-promote")),
                attachment_id,
                "op-promote",
            )),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            promoted.result.as_ref().unwrap().status,
            "OK",
            "lease-bearing explicit-id promote replay must succeed: {:?}",
            promoted.result
        );
        assert_eq!(
            promoted.attachment_handle, attachment_id,
            "replay must return the explicit protocol handle"
        );
        assert_eq!(promoted.export_path, export_path);
        assert_eq!(
            rehydrated_backend.opens(),
            0,
            "explicit-id replay must reuse the attached session without reopening the backend"
        );
        let sessions = rehydrated.sessions().list();
        assert_eq!(
            sessions.len(),
            1,
            "replay must not insert a second legacy-handle session: {sessions:?}"
        );
        assert_eq!(sessions[0].attachment_handle, attachment_id);
        assert_eq!(sessions[0].backend_handle, stored_backend_handle);
        assert_eq!(sessions[0].runtime_status, "attached");
        assert_eq!(sessions[0].vm_id.as_deref(), Some("vm-destination"));
        let record = read_witness(dir.path());
        assert_eq!(record.owner_node, "node-b");
        assert_eq!(record.epoch, 2);
        assert_eq!(record.state, crate::lease_witness::WitnessState::Held);
    }

    /// #1396: the ordinary local replay path also accepts a request that
    /// omits the stored initial `seed_from` only while the carrier exists: it
    /// must not re-seed, depend on the original seed source, or recreate a
    /// missing carrier for either relative or absolute locators.
    #[tokio::test]
    async fn local_open_replay_accepts_omitted_seed_from_without_reseeding() {
        for absolute in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let svc = make_service(dir.path(), vec![dir.path().to_path_buf()]);
            let volume_id = if absolute {
                "vol-seed-replay-abs"
            } else {
                "vol-seed-replay-rel"
            };
            let relative_locator = format!("{volume_id}.img");
            let carrier = dir.path().join(&relative_locator);
            let locator = if absolute {
                carrier.to_string_lossy().to_string()
            } else {
                relative_locator
            };
            let seed = dir.path().join("base.img");
            std::fs::write(&seed, vec![0xAA; 4096]).unwrap();
            let seed = seed.to_string_lossy().to_string();
            let base_options = || {
                std::collections::HashMap::from([
                    ("image_type".to_string(), "raw".to_string()),
                    ("seed_from".to_string(), seed.clone()),
                    ("size_bytes".to_string(), "8192".to_string()),
                    ("volume_id".to_string(), volume_id.to_string()),
                ])
            };
            let request = |options: std::collections::HashMap<String, String>,
                           attachment_id: &str,
                           op: &str| proto::OpenVolumeRequest {
                meta: Some(proto::Meta {
                    operation_id: op.to_string(),
                    request_unix_ms: 0,
                }),
                volume_id: volume_id.to_string(),
                backend: Some(proto::BackendLocator {
                    backend_class: "local".to_string(),
                    locator: locator.clone(),
                    options,
                }),
                policy: None,
                lease: None,
                standby: false,
                attachment_id: attachment_id.to_string(),
            };

            let opened = proto::storage_service_server::StorageService::open_volume(
                &svc,
                Request::new(request(base_options(), "", "op-seed-initial")),
            )
            .await
            .unwrap()
            .into_inner();
            assert_eq!(
                opened.result.as_ref().unwrap().status,
                "OK",
                "absolute={absolute}: {:?}",
                opened.result
            );
            let handle = opened.attachment_handle.clone();
            {
                use std::io::{Seek, SeekFrom, Write};
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .open(&carrier)
                    .unwrap();
                file.seek(SeekFrom::Start(0)).unwrap();
                file.write_all(b"RESIDUE-MUST-SURVIVE").unwrap();
                file.flush().unwrap();
            }
            // Replay must not depend on the initial seed source at all.
            std::fs::remove_file(&seed).unwrap();

            let mut replay_options = base_options();
            replay_options.remove("seed_from");
            let replayed = proto::storage_service_server::StorageService::open_volume(
                &svc,
                Request::new(request(replay_options.clone(), "", "op-seed-replay")),
            )
            .await
            .unwrap()
            .into_inner();
            assert_eq!(
                replayed.result.as_ref().unwrap().status,
                "OK",
                "absolute={absolute}: local replay must accept omitted seed_from: {:?}",
                replayed.result
            );
            assert_eq!(replayed.attachment_handle, handle);
            let sessions = svc.sessions().list();
            assert_eq!(sessions.len(), 1);
            assert!(sessions[0].open_options.contains("\"seed_from\""));
            let stored_options = sessions[0].open_options.clone();
            let content = std::fs::read(&carrier).unwrap();
            assert_eq!(content.len(), 8192);
            assert!(content.starts_with(b"RESIDUE-MUST-SURVIVE"));

            // Once the carrier disappears, omitted seed_from replay is no
            // longer safe: refuse with CONFLICT and never create a new file.
            std::fs::remove_file(&carrier).unwrap();
            let missing = proto::storage_service_server::StorageService::open_volume(
                &svc,
                Request::new(request(replay_options, "", "op-seed-missing-carrier")),
            )
            .await
            .unwrap()
            .into_inner();
            let missing_result = missing.result.as_ref().expect("result");
            assert_eq!(
                missing_result.status, "error",
                "absolute={absolute}: {missing_result:?}"
            );
            assert_eq!(
                missing_result.error_code,
                ErrorCode::CONFLICT,
                "absolute={absolute}: {missing_result:?}"
            );
            assert!(missing.attachment_handle.is_empty());
            assert!(
                !carrier.exists(),
                "absolute={absolute}: missing-carrier replay must not recreate the carrier"
            );
            let sessions = svc.sessions().list();
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0].attachment_handle, handle);
            assert_eq!(sessions[0].open_options, stored_options);
        }
    }

    /// #1396: lease-bearing NFS opens still reach the backend to honor the
    /// witness, but omitted `seed_from` replay must require an existing
    /// carrier and force the backend away from create-on-open. This uses the
    /// real local backend with the NFS statfs seam so a missing carrier would
    /// actually be materialized if the guard regressed.
    #[tokio::test]
    async fn lease_bearing_nfs_replay_rejects_omitted_seed_from_when_carrier_missing() {
        let dir = tempfile::tempdir().unwrap();
        let svc = make_real_nfs_witness_service(dir.path());
        let mount = dir.path().to_string_lossy().to_string();
        let volume_id = "vol-1";
        let locator = dir.path().join("vol-1.img").to_string_lossy().to_string();
        let carrier = dir.path().join("vol-1.img");
        let seed = dir.path().join("base.img");
        std::fs::write(&seed, vec![0xAA; 4096]).unwrap();
        let seed = seed.to_string_lossy().to_string();
        let base_options = || {
            std::collections::HashMap::from([
                ("image_type".to_string(), "raw".to_string()),
                ("migratable".to_string(), "true".to_string()),
                ("nfs_fsid".to_string(), WITNESS_FSID.to_string()),
                ("nfs_mount_path".to_string(), mount.clone()),
                ("seed_from".to_string(), seed.clone()),
                ("size_bytes".to_string(), "8192".to_string()),
                ("volume_id".to_string(), volume_id.to_string()),
            ])
        };
        let request = |options: std::collections::HashMap<String, String>,
                       lease: Option<proto::VolumeLeaseGrant>,
                       op: &str| proto::OpenVolumeRequest {
            meta: Some(proto::Meta {
                operation_id: op.to_string(),
                request_unix_ms: 0,
            }),
            volume_id: volume_id.to_string(),
            backend: Some(proto::BackendLocator {
                backend_class: "nfs".to_string(),
                locator: locator.clone(),
                options,
            }),
            policy: None,
            lease,
            standby: false,
            attachment_id: String::new(),
        };

        let opened = proto::storage_service_server::StorageService::open_volume(
            &svc,
            Request::new(request(
                base_options(),
                Some(lease_grant(1, "node-a", "op-create")),
                "op-create",
            )),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            opened.result.as_ref().unwrap().status,
            "OK",
            "{:?}",
            opened.result
        );
        assert_eq!(std::fs::metadata(&carrier).unwrap().len(), 8192);
        let handle = opened.attachment_handle.clone();
        let stored_options = svc.sessions().list().pop().expect("session").open_options;
        assert!(stored_options.contains("\"seed_from\""));
        std::fs::remove_file(&seed).unwrap();

        let mut replay_options = base_options();
        replay_options.remove("seed_from");
        let replayed = proto::storage_service_server::StorageService::open_volume(
            &svc,
            Request::new(request(
                replay_options.clone(),
                Some(lease_grant(2, "node-a", "op-replay")),
                "op-replay",
            )),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(
            replayed.result.as_ref().unwrap().status,
            "OK",
            "lease-bearing replay with existing carrier must succeed: {:?}",
            replayed.result
        );
        assert_eq!(replayed.attachment_handle, handle);
        assert_eq!(std::fs::metadata(&carrier).unwrap().len(), 8192);
        let sessions = svc.sessions().list();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].open_options, stored_options);

        std::fs::remove_file(&carrier).unwrap();
        let refused = proto::storage_service_server::StorageService::open_volume(
            &svc,
            Request::new(request(
                replay_options,
                Some(lease_grant(3, "node-a", "op-replay-missing")),
                "op-replay-missing",
            )),
        )
        .await
        .unwrap()
        .into_inner();
        let refused_result = refused.result.as_ref().expect("result");
        assert_eq!(refused_result.status, "error", "{refused_result:?}");
        assert_eq!(
            refused_result.error_code,
            ErrorCode::CONFLICT,
            "{refused_result:?}"
        );
        assert!(refused.attachment_handle.is_empty());
        assert!(
            !carrier.exists(),
            "missing-carrier lease replay must not recreate the carrier"
        );
        let sessions = svc.sessions().list();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].open_options, stored_options);
    }

    /// #1396: omitted `seed_from` compatibility is narrow. Explicit
    /// conflicting/new/empty `seed_from`, missing, changed, or extra open
    /// options must still fail closed with CONFLICT and leave the stored
    /// session/carrier intact. The loop covers both relative post-open replay
    /// and absolute pre-open shortcut replay.
    #[tokio::test]
    async fn open_replay_rejects_explicit_seed_from_conflicts_and_other_option_mismatches() {
        for absolute in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let svc = make_service(dir.path(), vec![dir.path().to_path_buf()]);
            let volume_id = if absolute {
                "vol-seed-conflict-abs"
            } else {
                "vol-seed-conflict-rel"
            };
            let relative_locator = format!("{volume_id}.img");
            let carrier = dir.path().join(&relative_locator);
            let locator = if absolute {
                carrier.to_string_lossy().to_string()
            } else {
                relative_locator
            };
            let seed = dir.path().join("base.img");
            std::fs::write(&seed, vec![0xAA; 4096]).unwrap();
            let seed = seed.to_string_lossy().to_string();
            let other_seed = dir.path().join("other.img").to_string_lossy().to_string();
            let base_options = || {
                std::collections::HashMap::from([
                    ("image_type".to_string(), "raw".to_string()),
                    ("migratable".to_string(), "true".to_string()),
                    ("seed_from".to_string(), seed.clone()),
                    ("size_bytes".to_string(), "8192".to_string()),
                    ("volume_id".to_string(), volume_id.to_string()),
                ])
            };
            let request = |options: std::collections::HashMap<String, String>, op: &str| {
                proto::OpenVolumeRequest {
                    meta: Some(proto::Meta {
                        operation_id: op.to_string(),
                        request_unix_ms: 0,
                    }),
                    volume_id: volume_id.to_string(),
                    backend: Some(proto::BackendLocator {
                        backend_class: "local".to_string(),
                        locator: locator.clone(),
                        options,
                    }),
                    policy: None,
                    lease: None,
                    standby: false,
                    attachment_id: String::new(),
                }
            };

            let opened = proto::storage_service_server::StorageService::open_volume(
                &svc,
                Request::new(request(base_options(), "op-seed-conflict-initial")),
            )
            .await
            .unwrap()
            .into_inner();
            assert_eq!(opened.result.as_ref().unwrap().status, "OK");
            let handle = opened.attachment_handle.clone();
            {
                use std::io::{Seek, SeekFrom, Write};
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .open(&carrier)
                    .unwrap();
                file.seek(SeekFrom::Start(0)).unwrap();
                file.write_all(b"RESIDUE-MUST-SURVIVE").unwrap();
                file.flush().unwrap();
            }
            let before_session = svc.sessions().list().pop().expect("session");

            let explicit_conflict = {
                let mut options = base_options();
                options.insert("seed_from".to_string(), other_seed);
                options
            };
            let explicit_empty_seed = {
                let mut options = base_options();
                options.insert("seed_from".to_string(), String::new());
                options
            };
            let explicit_whitespace_seed = {
                let mut options = base_options();
                options.insert("seed_from".to_string(), "   ".to_string());
                options
            };
            let changed_size = {
                let mut options = base_options();
                options.remove("seed_from");
                options.insert("size_bytes".to_string(), "16384".to_string());
                options
            };
            let changed_format_option = {
                let mut options = base_options();
                options.remove("seed_from");
                options.insert("migratable".to_string(), "false".to_string());
                options
            };
            let extra_option = {
                let mut options = base_options();
                options.remove("seed_from");
                options.insert("unexpected_option".to_string(), "1".to_string());
                options
            };
            let missing_option = {
                let mut options = base_options();
                options.remove("seed_from");
                options.remove("migratable");
                options
            };

            for (label, options) in [
                ("explicit conflicting seed_from", explicit_conflict),
                ("explicit empty seed_from", explicit_empty_seed),
                ("explicit whitespace seed_from", explicit_whitespace_seed),
                ("changed size_bytes", changed_size),
                ("changed migratable", changed_format_option),
                ("extra open option", extra_option),
                ("missing non-seed_from option", missing_option),
            ] {
                let label = format!("absolute={absolute} {label}");
                let response = proto::storage_service_server::StorageService::open_volume(
                    &svc,
                    Request::new(request(options, "op-seed-conflict-refused")),
                )
                .await
                .unwrap()
                .into_inner();
                let result = response.result.as_ref().expect("result");
                assert_eq!(result.status, "error", "{label}: {result:?}");
                assert_eq!(
                    result.error_code,
                    ErrorCode::CONFLICT,
                    "{label}: {result:?}"
                );
                assert!(
                    response.attachment_handle.is_empty(),
                    "{label}: conflict must not return a handle"
                );
                let sessions = svc.sessions().list();
                assert_eq!(sessions.len(), 1, "{label}: conflict must not add sessions");
                assert_eq!(
                    sessions[0].open_options, before_session.open_options,
                    "{label}: conflict must not mutate stored identity"
                );
                let content = std::fs::read(&carrier).unwrap();
                assert_eq!(content.len(), 8192, "{label}: conflict must not resize");
                assert!(
                    content.starts_with(b"RESIDUE-MUST-SURVIVE"),
                    "{label}: conflict must not re-seed"
                );
            }

            // A request that explicitly repeats the stored seed_from still
            // matches exactly and must remain idempotent.
            let same_seed = proto::storage_service_server::StorageService::open_volume(
                &svc,
                Request::new(request(base_options(), "op-seed-same")),
            )
            .await
            .unwrap()
            .into_inner();
            assert_eq!(
                same_seed.result.as_ref().unwrap().status,
                "OK",
                "absolute={absolute}: {:?}",
                same_seed.result
            );
            assert_eq!(same_seed.attachment_handle, handle);
        }

        // Adding seed_from to a session originally opened without it is also
        // a conflicting new option and must fail closed.
        let dir2 = tempfile::tempdir().unwrap();
        let svc2 = make_service(dir2.path(), vec![dir2.path().to_path_buf()]);
        let volume_id2 = "vol-no-seed";
        let locator2 = format!("{volume_id2}.img");
        let seed2 = dir2.path().join("base.img");
        std::fs::write(&seed2, vec![0xAA; 4096]).unwrap();
        let seed2 = seed2.to_string_lossy().to_string();
        let request2 = |options: std::collections::HashMap<String, String>, op: &str| {
            proto::OpenVolumeRequest {
                meta: Some(proto::Meta {
                    operation_id: op.to_string(),
                    request_unix_ms: 0,
                }),
                volume_id: volume_id2.to_string(),
                backend: Some(proto::BackendLocator {
                    backend_class: "local".to_string(),
                    locator: locator2.clone(),
                    options,
                }),
                policy: None,
                lease: None,
                standby: false,
                attachment_id: String::new(),
            }
        };
        let baseline = std::collections::HashMap::from([
            ("size_bytes".to_string(), "8192".to_string()),
            ("volume_id".to_string(), volume_id2.to_string()),
        ]);
        let opened2 = proto::storage_service_server::StorageService::open_volume(
            &svc2,
            Request::new(request2(baseline.clone(), "op-no-seed-initial")),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(opened2.result.as_ref().unwrap().status, "OK");
        let mut added_seed = baseline;
        added_seed.insert("seed_from".to_string(), seed2);
        let refused2 = proto::storage_service_server::StorageService::open_volume(
            &svc2,
            Request::new(request2(added_seed, "op-no-seed-added")),
        )
        .await
        .unwrap()
        .into_inner();
        let result2 = refused2.result.as_ref().expect("result");
        assert_eq!(result2.status, "error", "{result2:?}");
        assert_eq!(result2.error_code, ErrorCode::CONFLICT, "{result2:?}");
        assert!(refused2.attachment_handle.is_empty());
        assert_eq!(svc2.sessions().list().len(), 1);
    }

    /// #1396: a stored empty/whitespace `seed_from` is not a usable seed
    /// source and must never authorize omitted-seed replay. The request must
    /// conflict and leave the existing carrier untouched.
    #[tokio::test]
    async fn open_replay_rejects_omitted_seed_from_when_stored_seed_was_blank() {
        for absolute in [false, true] {
            for (index, stored_seed) in ["", "   "].into_iter().enumerate() {
                let dir = tempfile::tempdir().unwrap();
                let svc = make_service(dir.path(), vec![dir.path().to_path_buf()]);
                let volume_id = format!("vol-blank-seed-{absolute}-{index}");
                let relative_locator = format!("{volume_id}.img");
                let carrier = dir.path().join(&relative_locator);
                let locator = if absolute {
                    carrier.to_string_lossy().to_string()
                } else {
                    relative_locator
                };
                let base_options = || {
                    std::collections::HashMap::from([
                        ("image_type".to_string(), "raw".to_string()),
                        ("seed_from".to_string(), stored_seed.to_string()),
                        ("size_bytes".to_string(), "4096".to_string()),
                        ("volume_id".to_string(), volume_id.clone()),
                    ])
                };
                let request = |options: std::collections::HashMap<String, String>, op: &str| {
                    proto::OpenVolumeRequest {
                        meta: Some(proto::Meta {
                            operation_id: op.to_string(),
                            request_unix_ms: 0,
                        }),
                        volume_id: volume_id.clone(),
                        backend: Some(proto::BackendLocator {
                            backend_class: "local".to_string(),
                            locator: locator.clone(),
                            options,
                        }),
                        policy: None,
                        lease: None,
                        standby: false,
                        attachment_id: String::new(),
                    }
                };
                let opened = proto::storage_service_server::StorageService::open_volume(
                    &svc,
                    Request::new(request(base_options(), "op-blank-seed-initial")),
                )
                .await
                .unwrap()
                .into_inner();
                assert_eq!(
                    opened.result.as_ref().unwrap().status,
                    "OK",
                    "absolute={absolute} stored_seed={stored_seed:?}: {:?}",
                    opened.result
                );
                assert_eq!(std::fs::metadata(&carrier).unwrap().len(), 4096);
                let before_session = svc.sessions().list().pop().expect("session");
                let mut replay_options = base_options();
                replay_options.remove("seed_from");
                let refused = proto::storage_service_server::StorageService::open_volume(
                    &svc,
                    Request::new(request(replay_options, "op-blank-seed-replay")),
                )
                .await
                .unwrap()
                .into_inner();
                let result = refused.result.as_ref().expect("result");
                assert_eq!(
                    result.status, "error",
                    "absolute={absolute} stored_seed={stored_seed:?}: {result:?}"
                );
                assert_eq!(
                    result.error_code,
                    ErrorCode::CONFLICT,
                    "absolute={absolute} stored_seed={stored_seed:?}: {result:?}"
                );
                assert!(refused.attachment_handle.is_empty());
                assert_eq!(std::fs::metadata(&carrier).unwrap().len(), 4096);
                let sessions = svc.sessions().list();
                assert_eq!(sessions.len(), 1);
                assert_eq!(sessions[0].open_options, before_session.open_options);
            }
        }
    }

    /// ADR-053 O2b review P1-1: every explicit-id OpenVolume replay shortcut
    /// must compare the full identity (class, canonical locator, options,
    /// device policy, export kind, carrier/handle identity, attachment state)
    /// for both relative and absolute locators and return typed Conflict
    /// without mutating the existing session.
    #[tokio::test]
    async fn open_volume_explicit_replay_rejects_conflicting_identity_for_relative_and_absolute_locators(
    ) {
        #[derive(Clone, Copy, Debug)]
        enum Mismatch {
            BackendClass,
            Locator,
            OpenOptions,
            DevicePolicy,
            ExportKind,
            CarrierIdentity,
            AttachmentState,
        }

        for absolute in [false, true] {
            for mismatch in [
                Mismatch::BackendClass,
                Mismatch::Locator,
                Mismatch::OpenOptions,
                Mismatch::DevicePolicy,
                Mismatch::ExportKind,
                Mismatch::CarrierIdentity,
                Mismatch::AttachmentState,
            ] {
                let dir = tempfile::tempdir().unwrap();
                let (svc, _store) =
                    stored_core_service_with_classes(dir.path(), &["local", "local-file"]);
                let volume_id = "vol-explicit-replay";
                let relative_locator = format!("{volume_id}.img");
                let absolute_locator = dir
                    .path()
                    .join(&relative_locator)
                    .to_string_lossy()
                    .to_string();
                let locator = if absolute {
                    absolute_locator.clone()
                } else {
                    relative_locator.clone()
                };
                let attachment_id = "disk-explicit-replay";
                let baseline_options = std::collections::HashMap::from([(
                    "size_bytes".to_string(),
                    "4096".to_string(),
                )]);
                let baseline_policy = proto::DevicePolicy {
                    read_bps: 1024,
                    ..Default::default()
                };
                let request = |backend_class: &str,
                               locator: String,
                               options: std::collections::HashMap<String, String>,
                               policy: Option<proto::DevicePolicy>| {
                    proto::OpenVolumeRequest {
                        meta: Some(proto::Meta {
                            operation_id: "op-explicit-replay".to_string(),
                            request_unix_ms: 0,
                        }),
                        volume_id: volume_id.to_string(),
                        backend: Some(proto::BackendLocator {
                            backend_class: backend_class.to_string(),
                            locator,
                            options,
                        }),
                        policy,
                        lease: None,
                        standby: false,
                        attachment_id: attachment_id.to_string(),
                    }
                };
                let open = |request: proto::OpenVolumeRequest| {
                    let svc = &svc;
                    async move {
                        proto::storage_service_server::StorageService::open_volume(
                            svc,
                            Request::new(request),
                        )
                        .await
                        .unwrap()
                        .into_inner()
                    }
                };

                let opened = open(request(
                    "local",
                    locator.clone(),
                    baseline_options.clone(),
                    Some(baseline_policy.clone()),
                ))
                .await;
                assert_eq!(
                    opened.result.as_ref().unwrap().status,
                    "OK",
                    "baseline explicit open must succeed: {:?}",
                    opened.result
                );
                assert_eq!(opened.attachment_handle, attachment_id);
                let session = svc.sessions().list().pop().expect("session");
                let carrier = dir.path().join(&relative_locator);

                // The equivalent alternate locator spelling (relative vs
                // absolute) must canonicalize to the same identity and replay
                // idempotently.
                let equivalent = if absolute {
                    relative_locator.clone()
                } else {
                    absolute_locator.clone()
                };
                let replay = open(request(
                    "local",
                    equivalent,
                    baseline_options.clone(),
                    Some(baseline_policy.clone()),
                ))
                .await;
                assert_eq!(
                    replay.result.as_ref().unwrap().status,
                    "OK",
                    "{mismatch:?} ({absolute}): equivalent canonical locator must replay: {:?}",
                    replay.result
                );
                assert_eq!(svc.sessions().list().len(), 1);

                let mut conflicting = request(
                    "local",
                    locator.clone(),
                    baseline_options.clone(),
                    Some(baseline_policy.clone()),
                );
                match mismatch {
                    Mismatch::BackendClass => {
                        conflicting.backend.as_mut().unwrap().backend_class =
                            "local-file".to_string();
                    }
                    Mismatch::Locator => {
                        let other = if absolute {
                            dir.path().join("other.img").to_string_lossy().to_string()
                        } else {
                            "other.img".to_string()
                        };
                        conflicting.backend.as_mut().unwrap().locator = other;
                    }
                    Mismatch::OpenOptions => {
                        conflicting
                            .backend
                            .as_mut()
                            .unwrap()
                            .options
                            .insert("size_bytes".to_string(), "8192".to_string());
                    }
                    Mismatch::DevicePolicy => {
                        conflicting.policy = Some(proto::DevicePolicy {
                            read_bps: 2048,
                            ..Default::default()
                        });
                    }
                    Mismatch::ExportKind => {
                        let mut qcow = vec![0u8; 4096];
                        qcow[..4].copy_from_slice(b"QFI\xfb");
                        std::fs::write(&carrier, qcow).unwrap();
                    }
                    Mismatch::CarrierIdentity => {
                        let mut tampered = session.clone();
                        tampered.export_path = dir
                            .path()
                            .join("tampered.img")
                            .to_string_lossy()
                            .to_string();
                        svc.sessions().upsert(tampered);
                    }
                    Mismatch::AttachmentState => {
                        let mut tampered = session.clone();
                        tampered.vm_id = Some("vm-tampered".to_string());
                        tampered.runtime_status = "open".to_string();
                        svc.sessions().upsert(tampered);
                    }
                }
                let before = svc.sessions().list().pop().expect("before session");
                let conflict = open(conflicting).await;
                let result = conflict.result.as_ref().expect("result");
                assert_eq!(
                    result.status, "error",
                    "{mismatch:?} ({absolute}): expected Conflict refusal: {result:?}"
                );
                assert_eq!(
                    result.error_code,
                    ErrorCode::CONFLICT,
                    "{mismatch:?} ({absolute}): expected CONFLICT: {result:?}"
                );
                assert!(
                    conflict.attachment_handle.is_empty(),
                    "{mismatch:?} ({absolute}): conflict must not return a handle"
                );
                let sessions = svc.sessions().list();
                assert_eq!(
                    sessions.len(),
                    1,
                    "{mismatch:?} ({absolute}): conflict must not create/replace sessions"
                );
                let after = &sessions[0];
                assert_eq!(
                    (before.vm_id.as_deref(), before.runtime_status.as_str()),
                    (after.vm_id.as_deref(), after.runtime_status.as_str()),
                    "{mismatch:?} ({absolute}): conflict must not mutate attachment state"
                );
                assert_eq!(
                    before.backend_locator, after.backend_locator,
                    "{mismatch:?} ({absolute}): conflict must not mutate replay identity"
                );
                assert_eq!(
                    before.export_path, after.export_path,
                    "{mismatch:?} ({absolute}): conflict must not mutate carrier path"
                );
                assert_eq!(
                    std::fs::metadata(&carrier).unwrap().len(),
                    4096,
                    "{mismatch:?} ({absolute}): conflict must not materialize/resize the carrier"
                );
            }
        }
    }

    /// ADR-053 O2b review P1-1: the relative-locator post-open replay shortcut
    /// validates the same full identity instead of returning any matching
    /// handle, including canonical locator, options, policy, opened export
    /// kind/path, carrier identity, and attachment state.
    #[tokio::test]
    async fn open_volume_post_open_replay_rejects_conflicting_identity() {
        #[derive(Clone, Copy, Debug)]
        enum Mismatch {
            BackendClass,
            Locator,
            OpenOptions,
            DevicePolicy,
            ExportKind,
            CarrierIdentity,
            AttachmentState,
        }

        for mismatch in [
            Mismatch::BackendClass,
            Mismatch::Locator,
            Mismatch::OpenOptions,
            Mismatch::DevicePolicy,
            Mismatch::ExportKind,
            Mismatch::CarrierIdentity,
            Mismatch::AttachmentState,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (svc, _store) =
                stored_core_service_with_classes(dir.path(), &["local", "local-file"]);
            let volume_id = "vol-post-open-replay";
            let locator = format!("{volume_id}.img");
            let baseline_options =
                std::collections::HashMap::from([("size_bytes".to_string(), "4096".to_string())]);
            let baseline_policy = proto::DevicePolicy {
                read_bps: 1024,
                ..Default::default()
            };
            let request =
                |backend_class: &str,
                 options: std::collections::HashMap<String, String>,
                 policy: Option<proto::DevicePolicy>| proto::OpenVolumeRequest {
                    meta: Some(proto::Meta {
                        operation_id: "op-post-open-replay".to_string(),
                        request_unix_ms: 0,
                    }),
                    volume_id: volume_id.to_string(),
                    backend: Some(proto::BackendLocator {
                        backend_class: backend_class.to_string(),
                        locator: locator.clone(),
                        options,
                    }),
                    policy,
                    lease: None,
                    standby: false,
                    attachment_id: String::new(),
                };
            let open = |request: proto::OpenVolumeRequest| {
                let svc = &svc;
                async move {
                    proto::storage_service_server::StorageService::open_volume(
                        svc,
                        Request::new(request),
                    )
                    .await
                    .unwrap()
                    .into_inner()
                }
            };

            let opened = open(request(
                "local",
                baseline_options.clone(),
                Some(baseline_policy.clone()),
            ))
            .await;
            assert_eq!(
                opened.result.as_ref().unwrap().status,
                "OK",
                "baseline post-open open must succeed: {:?}",
                opened.result
            );
            let session = svc.sessions().list().pop().expect("session");
            let carrier = dir.path().join(&locator);

            // Exact replay of the relative-locator request must pass through
            // backend.open and then the post-open shortcut idempotently.
            let replay = open(request(
                "local",
                baseline_options.clone(),
                Some(baseline_policy.clone()),
            ))
            .await;
            assert_eq!(
                replay.result.as_ref().unwrap().status,
                "OK",
                "{mismatch:?}: matching post-open replay must succeed: {:?}",
                replay.result
            );
            assert_eq!(replay.attachment_handle, opened.attachment_handle);
            assert_eq!(svc.sessions().list().len(), 1);

            let mut conflicting = request(
                "local",
                baseline_options.clone(),
                Some(baseline_policy.clone()),
            );
            match mismatch {
                Mismatch::BackendClass => {
                    conflicting.backend.as_mut().unwrap().backend_class = "local-file".to_string();
                }
                Mismatch::Locator => {
                    let mut tampered = session.clone();
                    tampered.backend_locator =
                        crate::handlers::canonicalize_or_ancestor(&dir.path().join("other.img"))
                            .unwrap()
                            .to_string_lossy()
                            .to_string();
                    svc.sessions().upsert(tampered);
                }
                Mismatch::OpenOptions => {
                    conflicting
                        .backend
                        .as_mut()
                        .unwrap()
                        .options
                        .insert("size_bytes".to_string(), "8192".to_string());
                }
                Mismatch::DevicePolicy => {
                    conflicting.policy = Some(proto::DevicePolicy {
                        read_bps: 2048,
                        ..Default::default()
                    });
                }
                Mismatch::ExportKind => {
                    let mut qcow = vec![0u8; 4096];
                    qcow[..4].copy_from_slice(b"QFI\xfb");
                    std::fs::write(&carrier, qcow).unwrap();
                }
                Mismatch::CarrierIdentity => {
                    let mut tampered = session.clone();
                    tampered.export_path = dir
                        .path()
                        .join("tampered.img")
                        .to_string_lossy()
                        .to_string();
                    svc.sessions().upsert(tampered);
                }
                Mismatch::AttachmentState => {
                    let mut tampered = session.clone();
                    tampered.runtime_status = "detached".to_string();
                    svc.sessions().upsert(tampered);
                }
            }
            let before = svc.sessions().list().pop().expect("before session");
            let conflict = open(conflicting).await;
            let result = conflict.result.as_ref().expect("result");
            assert_eq!(
                result.status, "error",
                "{mismatch:?}: expected Conflict refusal: {result:?}"
            );
            assert_eq!(
                result.error_code,
                ErrorCode::CONFLICT,
                "{mismatch:?}: expected CONFLICT: {result:?}"
            );
            assert!(conflict.attachment_handle.is_empty());
            let sessions = svc.sessions().list();
            assert_eq!(sessions.len(), 1);
            let after = &sessions[0];
            assert_eq!(
                (before.vm_id.as_deref(), before.runtime_status.as_str()),
                (after.vm_id.as_deref(), after.runtime_status.as_str()),
                "{mismatch:?}: conflict must not mutate attachment state"
            );
            assert_eq!(before.backend_locator, after.backend_locator);
            assert_eq!(before.export_path, after.export_path);
            assert_eq!(
                std::fs::metadata(&carrier).unwrap().len(),
                4096,
                "{mismatch:?}: conflict must not materialize/resize the carrier"
            );
        }
    }

    /// ADR-053 O2b review P1-2: an already-bound session refuses a rebind to
    /// a different VM with typed Conflict BEFORE calling backend.attach,
    /// while same-VM replay stays idempotent.
    #[tokio::test]
    async fn attach_volume_to_vm_refuses_different_vm_rebind_before_backend_attach() {
        let dir = tempfile::tempdir().unwrap();
        let (svc, backend) = make_witness_service(dir.path());
        let volume_id = "vol-rebind-guard";
        let opened = proto::storage_service_server::StorageService::open_volume(
            &svc,
            Request::new(proto::OpenVolumeRequest {
                meta: Some(proto::Meta {
                    operation_id: "op-rebind-open".to_string(),
                    request_unix_ms: 0,
                }),
                volume_id: volume_id.to_string(),
                backend: Some(proto::BackendLocator {
                    backend_class: "local".to_string(),
                    locator: format!("{volume_id}.img"),
                    options: Default::default(),
                }),
                policy: None,
                lease: None,
                standby: false,
                attachment_id: "disk-rebind-guard".to_string(),
            }),
        )
        .await
        .unwrap()
        .into_inner();
        assert_eq!(opened.result.as_ref().unwrap().status, "OK");
        let handle = opened.attachment_handle.clone();
        assert_eq!(handle, "disk-rebind-guard");

        let attach = |vm_id: String| {
            let svc = &svc;
            let handle = handle.clone();
            async move {
                proto::storage_service_server::StorageService::attach_volume_to_vm(
                    svc,
                    Request::new(proto::AttachVolumeToVmRequest {
                        meta: Some(proto::Meta {
                            operation_id: format!("op-rebind-attach-{vm_id}"),
                            request_unix_ms: 0,
                        }),
                        volume_id: volume_id.to_string(),
                        vm_id: vm_id.clone(),
                        attachment_handle: handle,
                    }),
                )
                .await
                .unwrap()
                .into_inner()
            }
        };

        let first = attach("vm-first".to_string()).await;
        assert_eq!(
            first.result.as_ref().unwrap().status,
            "OK",
            "first attach must succeed: {:?}",
            first.result
        );
        assert_eq!(backend.attach_calls(), 1);
        let bound = svc.sessions().list().pop().expect("bound session");
        assert_eq!(bound.vm_id.as_deref(), Some("vm-first"));
        assert_eq!(bound.runtime_status, "attached");

        // Different-VM rebind must fail closed before backend.attach and leave
        // both the session and the backend untouched.
        let refused = attach("vm-second".to_string()).await;
        let result = refused.result.as_ref().expect("result");
        assert_eq!(result.status, "error", "{result:?}");
        assert_eq!(result.error_code, ErrorCode::CONFLICT, "{result:?}");
        assert!(
            result.human_summary.contains("vm-first") && result.human_summary.contains("vm-second"),
            "refusal must name both VMs: {}",
            result.human_summary
        );
        assert!(refused.export_path.is_empty());
        assert_eq!(
            backend.attach_calls(),
            1,
            "different-VM conflict must not call backend.attach"
        );
        let after_refusal = svc.sessions().list().pop().expect("session");
        assert_eq!(
            after_refusal.vm_id.as_deref(),
            Some("vm-first"),
            "conflict must not mutate session VM ownership"
        );
        assert_eq!(after_refusal.runtime_status, "attached");
        assert_eq!(after_refusal.attachment_handle, handle);
        assert_eq!(after_refusal.backend_handle, bound.backend_handle);

        // Same-VM replay remains idempotent success.
        let same = attach("vm-first".to_string()).await;
        assert_eq!(
            same.result.as_ref().unwrap().status,
            "OK",
            "same-VM attach replay must stay idempotent: {:?}",
            same.result
        );
        assert_eq!(backend.attach_calls(), 2);
        let after_same = svc.sessions().list().pop().expect("session");
        assert_eq!(after_same.vm_id.as_deref(), Some("vm-first"));
        assert_eq!(after_same.runtime_status, "attached");
    }
}
